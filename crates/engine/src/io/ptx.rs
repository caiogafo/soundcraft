//! Clean-room Pro Tools `.ptx` session importer.
//!
//! Reads the 4 KiB-paged XOR-obfuscated `0x5a` chunk tree of Pro Tools v10+ `.ptx`
//! files and maps sample rate, audio tracks/clips at their exact timeline positions,
//! video tracks/files, and memory-location markers onto a [`Session`].

use super::import::available_sample_budget;
use super::session::{DecodedFiles, decode_file_with_budget};
use super::{MAX_IMPORT_SAMPLES, file_key, relink_videos, stored_path};
use crate::{Engine, EngineError, Result};
use soundcraft_model::{ChannelFormat, Clip, ClipContent, FileFormat, MarkerKind, Session, Source, SourceId, TrackKind, VideoSource};
use soundcraft_time::{SampleRate, Samples};
use std::collections::HashMap;
use std::ffi::OsStr;
use std::path::Path;
use std::sync::Arc;

const PTX_MAGIC: &[u8] = b"\x030010111100101011";
const MAX_ITEMS: usize = 100_000;

/// Open a `.ptx` session file into `e`, keeping audio clips in position, video, and markers.
pub fn open_ptx(e: &mut Engine, path: &Path) -> Result<Vec<String>> {
    let raw = super::read_file(path)?;
    let mut s = parse_ptx(&raw, path)?;
    let dir = path.parent().map(Path::to_path_buf).unwrap_or_default();
    let mut missing = Vec::new();
    let mut files = DecodedFiles::new();
    let mut remaining_budget = available_sample_budget().min(MAX_IMPORT_SAMPLES);

    for src in &mut s.sources {
        let key_path = stored_path(&src.path, path).map_err(|why| format!("{}: {why}", src.path));
        let decoded = key_path.and_then(|p| {
            let key = file_key(&p);
            let already_cached = files.contains_key(&key);
            let budget = remaining_budget.min(available_sample_budget());
            let audio = decode_file_with_budget(&mut files, &p, s.sample_rate.hz(), budget)?;
            if !already_cached {
                let used = audio.frames().saturating_mul(usize::from(audio.buffer.num_channels()));
                remaining_budget = remaining_budget.saturating_sub(used);
            }
            Ok(audio)
        });
        match decoded {
            Ok(audio) => {
                src.channels = audio.buffer.num_channels();
                src.frames = audio.frames() as u64;
                s.pool.insert(src.id, audio);
            }
            Err(err) => missing.push(err),
        }
    }

    // Clamp clip lengths to decoded audio length so out-of-range offsets never exceed source frames.
    for tr in &mut s.tracks {
        for pl in &mut tr.playlists {
            for c in &mut pl.clips {
                if let ClipContent::Audio { source, offset } = c.content
                    && let Some(audio) = s.pool.get(source)
                {
                    let total = i64::try_from(audio.frames()).unwrap_or(i64::MAX);
                    let avail = total.saturating_sub(offset).max(1);
                    if c.length > avail {
                        c.length = avail;
                    }
                }
            }
        }
    }

    missing.extend(relink_videos(&mut s, path));
    probe_relinked_videos(&mut s);
    s.folder = Some(dir);
    e.replace_session(s);
    // Do not point `e.path` at the `.ptx` file so saving writes a `.scraft` session instead.
    e.path = None;
    for m in &missing {
        e.message(format!("missing media: {m}"));
    }
    Ok(missing)
}

fn probe_relinked_videos(s: &mut Session) {
    let sr = s.sample_rate.as_f64();
    let mut durations: HashMap<SourceId, Samples> = HashMap::new();
    for v in &mut s.videos {
        if v.offline.is_none()
            && let Ok(bytes) = super::read_file(&v.path)
            && let Ok(movie) = soundcraft_video::Movie::open(Arc::<[u8]>::from(bytes))
        {
            let info = movie.info().clone();
            v.width = info.width;
            v.height = info.height;
            v.frame_rate = info.frame_rate;
            v.duration = info.duration;
            v.codec = info.codec;
            let len = (info.duration * sr).round();
            if len.is_finite() && len >= 1.0 {
                durations.insert(v.id, (len as Samples).clamp(1, sr as Samples * 3600 * 48));
            }
        }
    }
    for tr in &mut s.tracks {
        if tr.kind == TrackKind::Video {
            for pl in &mut tr.playlists {
                for c in &mut pl.clips {
                    if let ClipContent::Video { source, .. } = c.content
                        && let Some(&len) = durations.get(&source)
                    {
                        c.length = len;
                    }
                }
            }
        }
    }
}

/// Decode the 4 KiB-paged XOR obfuscation and parse the `.ptx` chunk tree into a [`Session`].
pub(crate) fn parse_ptx(raw: &[u8], path: &Path) -> Result<Session> {
    if raw.len() < 24 || !raw.starts_with(PTX_MAGIC) {
        return Err(EngineError::Io(format!("{}: not a Pro Tools .ptx session", path.display())));
    }
    let step = u16::from(raw[18]) << 4;
    let dec: Vec<u8> = raw
        .iter()
        .enumerate()
        .map(|(i, &b)| {
            let page = ((i >> 12) as u16).wrapping_mul(step);
            b ^ ((page & 0xff) as u8)
        })
        .collect();

    if dec.get(20).copied() != Some(0x5a) {
        return Err(EngineError::Io(format!("{}: unsupported .ptx encryption or version", path.display())));
    }

    let name = path.file_stem().and_then(OsStr::to_str).unwrap_or("Untitled").to_string();
    let sample_rate = parse_sample_rate(&dec).unwrap_or(48_000);
    let mut s = Session::new(name, SampleRate::new(sample_rate).unwrap_or(SampleRate::HZ_48000));

    let audio_names = parse_media_names(&dec, 0x1004, &["wav", "aif", "aiff", "flac", "mp3", "m4a", "ogg"]);
    let video_names = parse_media_names(&dec, 0x1006, &["mov", "mp4", "m4v", "mkv", "avi", "mxf"]);
    let regions = parse_regions(&dec);
    let placements = parse_track_placements(&dec);
    let markers = parse_markers(&dec);

    // Add video track at the top if any video file was referenced.
    for vname in &video_names {
        let vid = SourceId(s.alloc());
        let stem = Path::new(vname).file_stem().and_then(OsStr::to_str).unwrap_or("Video").to_string();
        s.videos.push(VideoSource {
            id: vid,
            name: vname.clone(),
            path: format!("Video Files/{vname}"),
            width: 0,
            height: 0,
            frame_rate: 24.0,
            duration: 0.0,
            codec: String::new(),
            offline: None,
        });
        let track = s.add_track(TrackKind::Video, ChannelFormat::Mono, Some(&stem));
        let cid = s.new_clip_id();
        let default_vlen = s.sample_rate.samples(1.0).max(1);
        crate::edit::place_clip(&mut s, track, Clip::video(cid, stem, vid, 0, 0, default_vlen));
    }

    // Create audio sources only for files referenced by placed clips (keeps opening fast on large sessions).
    let mut source_map: HashMap<usize, SourceId> = HashMap::new();
    for tr in placements {
        let tid = s.add_track(TrackKind::Audio, ChannelFormat::Mono, Some(&tr.name));
        for pl in tr.clips {
            let Some(reg) = regions.get(pl.region_idx) else { continue };
            let Some(fname) = audio_names.get(reg.source_idx) else { continue };
            let src_id = *source_map.entry(reg.source_idx).or_insert_with(|| {
                let id = SourceId(s.alloc());
                let stem = Path::new(fname).file_stem().and_then(OsStr::to_str).unwrap_or(fname).to_string();
                let format = match Path::new(fname).extension().and_then(OsStr::to_str).map(str::to_ascii_lowercase).as_deref() {
                    Some("aif" | "aiff") => FileFormat::Aiff,
                    Some("flac") => FileFormat::Flac,
                    Some("mp3") => FileFormat::Mp3,
                    Some("ogg") => FileFormat::Ogg,
                    _ => FileFormat::Wav,
                };
                s.sources.push(Source {
                    id,
                    name: stem,
                    path: format!("Audio Files/{fname}"),
                    channels: 1,
                    sample_rate: s.sample_rate.hz(),
                    frames: 0,
                    format,
                    time_reference: 0,
                    unsaved: false,
                });
                id
            });
            let cid = s.new_clip_id();
            let start = i64::try_from(pl.start).unwrap_or(0).clamp(0, crate::cmd::MAX_POSITION);
            let offset = i64::try_from(reg.offset).unwrap_or(0).clamp(0, crate::cmd::MAX_POSITION);
            let length = i64::try_from(reg.length).unwrap_or(1).clamp(1, crate::cmd::MAX_POSITION);
            crate::edit::place_clip(&mut s, tid, Clip::audio(cid, reg.name.clone(), src_id, offset, start, length));
        }
    }

    for m in markers {
        let a = i64::try_from(m.start).unwrap_or(0).clamp(0, crate::cmd::MAX_POSITION);
        let b = i64::try_from(m.end).unwrap_or(a).clamp(a, crate::cmd::MAX_POSITION);
        let kind = if b > a { MarkerKind::Selection } else { MarkerKind::Marker };
        s.add_marker(&m.name, kind, a, b);
    }

    for key in ["edit_view.inserts_ae", "edit_view.sends_ae", "edit_view.io"] {
        s.edit.flags.insert(key.to_string());
    }
    Ok(s)
}

fn u16_le(b: &[u8], off: usize) -> Option<u16> {
    let bytes: [u8; 2] = b.get(off..off + 2)?.try_into().ok()?;
    Some(u16::from_le_bytes(bytes))
}

fn u32_le(b: &[u8], off: usize) -> Option<u32> {
    let bytes: [u8; 4] = b.get(off..off + 4)?.try_into().ok()?;
    Some(u32::from_le_bytes(bytes))
}

fn u64_le(b: &[u8], off: usize) -> Option<u64> {
    let bytes: [u8; 8] = b.get(off..off + 8)?.try_into().ok()?;
    Some(u64::from_le_bytes(bytes))
}

fn read_str(b: &[u8], off: usize) -> Option<(String, usize)> {
    let len = u32_le(b, off)? as usize;
    let end = off.checked_add(4)?.checked_add(len)?;
    let slice = b.get(off + 4..end)?;
    Some((String::from_utf8_lossy(slice).into_owned(), end))
}

/// Iterate top-level `0x5a` chunks starting at `start` up to `end`.
fn find_chunk<'a>(dec: &'a [u8], start: usize, end: usize, target_ctype: u16) -> Option<&'a [u8]> {
    let mut pos = start;
    while pos + 7 <= end {
        if dec.get(pos).copied() != Some(0x5a) {
            pos += 1;
            continue;
        }
        let Some(size) = u32_le(dec, pos + 3).map(|s| s as usize) else { break };
        if size < 2 || pos.saturating_add(7).saturating_add(size) > end {
            pos += 1;
            continue;
        }
        let body = &dec[pos + 7..pos + 7 + size];
        if u16_le(body, 0) == Some(target_ctype) {
            return Some(body);
        }
        pos += 7 + size;
    }
    None
}

fn parse_sample_rate(dec: &[u8]) -> Option<u32> {
    let chunk = find_chunk(dec, 20, dec.len(), 0x1028)?;
    let sr = u32_le(chunk, 11)?;
    (8_000..=384_000).contains(&sr).then_some(sr)
}

fn parse_media_names(dec: &[u8], container_ctype: u16, exts: &[&str]) -> Vec<String> {
    let Some(container) = find_chunk(dec, 20, dec.len(), container_ctype) else {
        return Vec::new();
    };
    let Some(tree) = find_chunk(container, 2, container.len(), 0x103a) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut i = 0;
    while i + 4 < tree.len() && out.len() < MAX_ITEMS {
        if let Some(len) = u32_le(tree, i).map(|n| n as usize)
            && (4..=512).contains(&len)
            && let Some(slice) = tree.get(i + 4..i + 4 + len)
            && slice.iter().all(|&c| (32..127).contains(&c) || c >= 0x80)
            && let Ok(s) = std::str::from_utf8(slice)
            && Path::new(s).extension().and_then(OsStr::to_str).is_some_and(|e| exts.iter().any(|x| e.eq_ignore_ascii_case(x)))
        {
            out.push(s.to_owned());
            i += 4 + len;
            continue;
        }
        i += 1;
    }
    out
}

struct PtxRegion {
    name: String,
    source_idx: usize,
    offset: u64,
    length: u64,
}

fn decode_var_samples(slice: &[u8]) -> u64 {
    if slice.is_empty() {
        return 0;
    }
    let bytes = if slice[0] == 0 && slice.len() > 1 { &slice[1..] } else { slice };
    let mut buf = [0u8; 8];
    let n = bytes.len().min(8);
    buf[..n].copy_from_slice(&bytes[..n]);
    u64::from_le_bytes(buf)
}

fn parse_regions(dec: &[u8]) -> Vec<PtxRegion> {
    let Some(container) = find_chunk(dec, 20, dec.len(), 0x262a) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut pos = 6usize;
    while pos + 7 <= container.len() && out.len() < MAX_ITEMS {
        if container.get(pos).copied() != Some(0x5a) {
            pos += 1;
            continue;
        }
        let Some(size) = u32_le(container, pos + 3).map(|s| s as usize) else { break };
        if size < 2 || pos.saturating_add(7).saturating_add(size) > container.len() {
            pos += 1;
            continue;
        }
        let rb = &container[pos + 7..pos + 7 + size];
        if u16_le(rb, 0) == Some(0x2629)
            && let Some(p28) = rb.windows(2).position(|w| w == [0x28, 0x26])
            && let Some((name, off_p)) = read_str(rb, p28 + 2)
            && let Some(&flag) = rb.get(off_p)
            && let (Some(&b1), Some(&b2), Some(&b3)) = (rb.get(off_p + 1), rb.get(off_p + 2), rb.get(off_p + 3))
        {
            let mut pos_f = off_p + if flag == 1 { 5 } else { 4 };
            let lens = [usize::from(b1 >> 4), usize::from(b2 >> 4), usize::from(b2 & 0x0f), usize::from(b3 >> 4), usize::from(b3 & 0x0f)];
            let mut vals = [0u64; 5];
            for (slot, &l) in vals.iter_mut().zip(&lens) {
                if l > 0
                    && let Some(sl) = rb.get(pos_f..pos_f + l)
                {
                    *slot = decode_var_samples(sl);
                    pos_f += l;
                }
            }
            let src_idx = rb.len().checked_sub(8).and_then(|o| u32_le(rb, o)).unwrap_or(0) as usize;
            out.push(PtxRegion { name, source_idx: src_idx, offset: vals[0], length: vals[1].max(1) });
        }
        pos += 7 + size;
    }
    out
}

struct PtxPlacement {
    region_idx: usize,
    start: u64,
}

struct PtxTrack {
    name: String,
    clips: Vec<PtxPlacement>,
}

fn parse_track_placements(dec: &[u8]) -> Vec<PtxTrack> {
    let Some(container) = find_chunk(dec, 20, dec.len(), 0x1054) else {
        return Vec::new();
    };
    let mut tracks = Vec::new();
    let mut pos = 6usize;
    while pos + 7 <= container.len() && tracks.len() < MAX_ITEMS {
        if container.get(pos).copied() != Some(0x5a) {
            pos += 1;
            continue;
        }
        let Some(size) = u32_le(container, pos + 3).map(|s| s as usize) else { break };
        if size < 2 || pos.saturating_add(7).saturating_add(size) > container.len() {
            pos += 1;
            continue;
        }
        let tb = &container[pos + 7..pos + 7 + size];
        if u16_le(tb, 0) == Some(0x1052)
            && let Some((name, after_name)) = read_str(tb, 2)
        {
            let mut clips = Vec::new();
            let mut cur = after_name + 4;
            while cur + 7 <= tb.len() && clips.len() < MAX_ITEMS {
                if tb.get(cur).copied() != Some(0x5a) {
                    cur += 1;
                    continue;
                }
                let Some(s3) = u32_le(tb, cur + 3).map(|s| s as usize) else { break };
                if s3 < 2 || cur.saturating_add(7).saturating_add(s3) > tb.len() {
                    cur += 1;
                    continue;
                }
                let pb = &tb[cur + 7..cur + 7 + s3];
                if let Some(p4f) = pb.windows(2).position(|w| w == [0x4f, 0x10])
                    && let Some(region_idx) = u32_le(pb, p4f + 4)
                    && let Some(raw_start) = u64_le(pb, p4f + 10)
                {
                    // Byte 7 of the 8-byte slot is a trailing tag (e.g. 0x03); keep the 48-bit sample position.
                    let start = raw_start & 0x0000_ffff_ffff_ffff;
                    clips.push(PtxPlacement { region_idx: region_idx as usize, start });
                }
                cur += 7 + s3;
            }
            tracks.push(PtxTrack { name, clips });
        }
        pos += 7 + size;
    }
    tracks
}

struct PtxMarker {
    name: String,
    start: u64,
    end: u64,
}

fn parse_markers(dec: &[u8]) -> Vec<PtxMarker> {
    let Some(container) = find_chunk(dec, 20, dec.len(), 0x2030) else {
        return Vec::new();
    };
    let count = u32_le(container, 2).unwrap_or(0) as usize;
    let mut out = Vec::new();
    let mut pos = 6usize;
    while pos + 7 <= container.len() && out.len() < count.min(MAX_ITEMS) {
        if container.get(pos).copied() != Some(0x5a) {
            pos += 1;
            continue;
        }
        let Some(size) = u32_le(container, pos + 3).map(|s| s as usize) else { break };
        if size < 2 || pos.saturating_add(7).saturating_add(size) > container.len() {
            pos += 1;
            continue;
        }
        let mb = &container[pos + 7..pos + 7 + size];
        if u16_le(mb, 0) == Some(0x2077)
            && let Some((name, after_name)) = read_str(mb, 8)
            && let Some(start) = u64_le(mb, after_name + 1)
            && let Some(end) = u64_le(mb, after_name + 9)
        {
            out.push(PtxMarker { name, start, end });
        }
        pos += 7 + size;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn non_ptx_bytes_return_error_without_panic() {
        let err = parse_ptx(b"not a ptx", Path::new("bad.ptx")).unwrap_err().to_string();
        assert!(err.contains("not a Pro Tools .ptx session"));
    }
}
