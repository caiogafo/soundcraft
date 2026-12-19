//! Clean-room Pro Tools `.ptx` / `.ptf` session importer.
//!
//! Reads the XOR-obfuscated `0x5a` chunk tree of Pro Tools v10+ `.ptx` (4 KiB paged XOR)
//! and legacy Pro Tools v5–9 `.ptf` (per-byte XOR) files and maps sample rate, audio
//! tracks/clips at their exact timeline positions, video tracks/files, and memory-location
//! markers onto a [`Session`].

use super::import::available_sample_budget;
use super::session::{DecodedFiles, decode_file_with_budget};
use super::{MAX_IMPORT_SAMPLES, file_found, file_key, relink_videos, stored_path};
use crate::{Engine, EngineError, Result};
use soundcraft_model::{ChannelFormat, Clip, ClipContent, FileFormat, MarkerKind, Session, Source, SourceId, TrackKind, VideoSource};
use soundcraft_time::{SampleRate, Samples};
use std::collections::HashMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

const PTX_MAGIC: &[u8] = b"\x030010111100101011";
const MAX_ITEMS: usize = 100_000;
const MAX_CHUNK_DEPTH: usize = 32;

/// Open a `.ptx` or `.ptf` session file into `e`, keeping audio clips in position, video, and markers.
pub fn open_ptx(e: &mut Engine, path: &Path) -> Result<Vec<String>> {
    let raw = super::read_file(path)?;
    let mut s = parse_ptx(&raw, path)?;
    let dir = path.parent().map(Path::to_path_buf).unwrap_or_default();
    let mut missing = Vec::new();
    let mut files = DecodedFiles::new();
    let mut remaining_budget = available_sample_budget().min(MAX_IMPORT_SAMPLES);

    for src in &mut s.sources {
        let resolved = resolve_ptx_audio_path(&src.path, path);
        let decoded = resolved.and_then(|p| {
            let key = file_key(&p);
            let already_cached = files.contains_key(&key);
            let budget = remaining_budget.min(available_sample_budget());
            let audio = decode_file_with_budget(&mut files, &p, s.sample_rate.hz(), budget)?;
            if !already_cached {
                let used = audio.frames().saturating_mul(usize::from(audio.buffer.num_channels()));
                remaining_budget = remaining_budget.saturating_sub(used);
            }
            Ok((p, audio))
        });
        match decoded {
            Ok((resolved_path, audio)) => {
                src.path = resolved_path.to_string_lossy().into_owned();
                src.channels = audio.buffer.num_channels();
                src.frames = audio.frames() as u64;
                s.pool.insert(src.id, audio);
            }
            Err(err) => missing.push(err),
        }
    }

    // Clamp clip lengths to decoded audio length and match track width to decoded stereo/multichannel audio.
    for tr in &mut s.tracks {
        let mut max_ch = 1u16;
        for pl in &mut tr.playlists {
            for c in &mut pl.clips {
                if let ClipContent::Audio { source, offset } = c.content
                    && let Some(audio) = s.pool.get(source)
                {
                    max_ch = max_ch.max(audio.buffer.num_channels());
                    let total = i64::try_from(audio.frames()).unwrap_or(i64::MAX);
                    let avail = total.saturating_sub(offset).max(1);
                    if c.length > avail {
                        c.length = avail;
                    }
                }
            }
        }
        if tr.kind == TrackKind::Audio && max_ch > 1 && tr.format == ChannelFormat::Mono {
            tr.format = format_for_channels(max_ch);
            tr.mixer.pan = soundcraft_model::Mixer::new(tr.format).pan;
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

fn format_for_channels(channels: u16) -> ChannelFormat {
    match channels {
        0 | 1 => ChannelFormat::Mono,
        2 => ChannelFormat::Stereo,
        3 => ChannelFormat::Lcr,
        4 => ChannelFormat::Quad,
        5 => ChannelFormat::Surround50,
        6 => ChannelFormat::Surround51,
        _ => ChannelFormat::Surround71,
    }
}

fn resolve_ptx_audio_path(raw_path: &str, session_path: &Path) -> std::result::Result<PathBuf, String> {
    let primary = stored_path(raw_path, session_path).map_err(|why| format!("{raw_path}: {why}"));
    if let Ok(found) = &primary
        && file_found(found)
    {
        return Ok(found.clone());
    }
    let session_dir = session_path.parent().unwrap_or(Path::new(""));
    let basename = raw_path.rsplit(['/', '\\', ':']).next().unwrap_or(raw_path);
    if !basename.is_empty() && !basename.contains("..") {
        let mut candidates = vec![
            session_dir.join("Audio Files").join(basename),
            session_dir.join(basename),
            session_dir.join("Audio").join(basename),
            session_dir.join("Bounced Files").join(basename),
        ];
        if let Some(parent) = session_dir.parent() {
            candidates.push(parent.join("Audio Files").join(basename));
            candidates.push(parent.join(basename));
        }
        if let Some(found) = candidates.into_iter().find(|c| file_found(c)) {
            return Ok(found);
        }
    }
    primary
}

fn probe_relinked_videos(s: &mut Session) {
    let sr = s.sample_rate.as_f64();
    let mut durations: HashMap<SourceId, Samples> = HashMap::new();
    for v in &mut s.videos {
        if v.offline.is_none()
            && super::open_file_read(Path::new(&v.path)).is_ok()
            && let Ok(movie) = soundcraft_video::Movie::open_path(&v.path)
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

/// Decode the XOR obfuscation (PT 10+ 4 KiB-paged XOR or PT 5–9 per-byte XOR) and parse the
/// `0x5a` chunk tree into a [`Session`].
pub(crate) fn parse_ptx(raw: &[u8], path: &Path) -> Result<Session> {
    if raw.len() < 24 || !raw.starts_with(PTX_MAGIC) {
        return Err(EngineError::Io(format!("{}: not a Pro Tools .ptx/.ptf session", path.display())));
    }
    let dec = deobfuscate(raw).ok_or_else(|| EngineError::Io(format!("{}: unsupported .ptx/.ptf encryption or version", path.display())))?;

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

/// Find `d in 0..=255` such that `d.wrapping_mul(mul) == seed`.
fn delta_for_mul(seed: u8, mul: u8) -> u8 {
    (0u8..=255).find(|&d| d.wrapping_mul(mul) == seed).unwrap_or(0)
}

/// Read one byte from `raw` under the 4 KiB page-based XOR scheme (`key[page] = page * delta`).
fn page_byte(raw: &[u8], i: usize, delta: u8) -> Option<u8> {
    let b = *raw.get(i)?;
    let key = ((i >> 12) as u8).wrapping_mul(delta);
    Some(b ^ key)
}

/// Read one byte from `raw` under the legacy per-byte XOR scheme (`key[i] = i * delta`).
fn stream_byte(raw: &[u8], i: usize, delta: u8) -> Option<u8> {
    let b = *raw.get(i)?;
    if i < 20 {
        return Some(b);
    }
    let key = (i as u8).wrapping_mul(delta);
    Some(b ^ key)
}

fn read_u32_with(raw: &[u8], off: usize, byte_at: impl Fn(&[u8], usize) -> Option<u8>) -> Option<u32> {
    Some(u32::from_le_bytes([byte_at(raw, off)?, byte_at(raw, off + 1)?, byte_at(raw, off + 2)?, byte_at(raw, off + 3)?]))
}

fn read_u16_with(raw: &[u8], off: usize, byte_at: impl Fn(&[u8], usize) -> Option<u8>) -> Option<u16> {
    Some(u16::from_le_bytes([byte_at(raw, off)?, byte_at(raw, off + 1)?]))
}

fn is_known_chunk_type(ctype: u16) -> bool {
    matches!(
        ctype,
        0x1004 | 0x1006 | 0x1008 | 0x100b | 0x1015 | 0x1028 | 0x103a | 0x1052 | 0x1054 | 0x2030 | 0x2067 | 0x2077 | 0x2519 | 0x2629 | 0x262a
    )
}

/// Score a candidate XOR decoder by walking top-level `0x5a` chunks from offset 20.
/// Returns `(clean_eof, chunks_beyond_page0, known_chunks, total_chunks)`.
fn score_chunk_walk(raw: &[u8], byte_at: impl Fn(&[u8], usize) -> Option<u8>) -> (bool, u32, u32, u32) {
    let mut pos = 20usize;
    let mut total = 0u32;
    let mut beyond_p0 = 0u32;
    let mut known = 0u32;
    while pos + 7 <= raw.len() && total < 10_000 {
        if byte_at(raw, pos) != Some(0x5a) {
            return (false, beyond_p0, known, total);
        }
        let Some(size) = read_u32_with(raw, pos + 3, &byte_at).map(|s| s as usize) else {
            return (false, beyond_p0, known, total);
        };
        let Some(next) = pos.checked_add(7).and_then(|p| p.checked_add(size)) else {
            return (false, beyond_p0, known, total);
        };
        if size < 2 || next > raw.len() {
            return (false, beyond_p0, known, total);
        }
        total += 1;
        if pos >= 4096 {
            beyond_p0 += 1;
        }
        if let Some(ct) = read_u16_with(raw, pos + 7, &byte_at)
            && is_known_chunk_type(ct)
        {
            known += 1;
        }
        pos = next;
    }
    (pos == raw.len() && total > 0, beyond_p0, known, total)
}

/// Deobfuscate either a PT 10+ 4 KiB-paged `.ptx` or a legacy PT 5–9 per-byte `.ptf`.
fn deobfuscate(raw: &[u8]) -> Option<Vec<u8>> {
    if raw.get(20).copied() == Some(0x5a) {
        if raw.len() <= 4096 {
            return Some(raw.to_vec());
        }
        let delta = resolve_page_delta(raw);
        let dec = raw.iter().enumerate().map(|(i, &b)| b ^ ((i >> 12) as u8).wrapping_mul(delta)).collect();
        return Some(dec);
    }

    // Legacy PT 5–9 per-byte XOR: byte 20 must decode to 0x5a.
    let delta = resolve_stream_delta(raw)?;
    let dec = raw.iter().enumerate().map(|(i, &b)| if i < 20 { b } else { b ^ (i as u8).wrapping_mul(delta) }).collect::<Vec<u8>>();
    (dec.get(20).copied() == Some(0x5a)).then_some(dec)
}

fn resolve_page_delta(raw: &[u8]) -> u8 {
    let b18 = raw.get(18).copied().unwrap_or(0);
    let b19 = raw.get(19).copied().unwrap_or(0);
    // Header-derived candidates first: PT 10+ standard (`0x13` seed with multiplier -11 / 11),
    // legacy soundcraft formula (`raw[18] << 4`), and unencrypted (`0`).
    let candidates = [
        delta_for_mul(b19, 245), // -11 mod 256
        delta_for_mul(b19, 11),
        b18.wrapping_shl(4),
        delta_for_mul(b18, 245),
        delta_for_mul(b18, 11),
        b19.wrapping_shl(4),
        0,
    ];
    let mut best_delta = candidates[0];
    let mut best_score = (false, 0u32, 0u32, 0u32);
    for d in candidates {
        let sc = score_chunk_walk(raw, |r, i| page_byte(r, i, d));
        if sc > best_score {
            best_score = sc;
            best_delta = d;
        }
        if sc.0 && sc.1 > 0 {
            return d;
        }
    }
    // Fall back to testing all 256 possible 8-bit page deltas so every PT version decodes cleanly.
    for d in 0u8..=255 {
        let sc = score_chunk_walk(raw, |r, i| page_byte(r, i, d));
        if sc > best_score {
            best_score = sc;
            best_delta = d;
        }
    }
    best_delta
}

fn resolve_stream_delta(raw: &[u8]) -> Option<u8> {
    let target = raw.get(20).copied()? ^ 0x5a;
    let b18 = raw.get(18).copied().unwrap_or(0);
    let b19 = raw.get(19).copied().unwrap_or(0);
    let preferred = [delta_for_mul(b19, 53), delta_for_mul(b18, 53)];
    let mut best: Option<(u8, (bool, u32, u32, u32))> = None;
    for d in preferred.into_iter().chain(0u8..=255) {
        if 20u8.wrapping_mul(d) != target {
            continue;
        }
        let sc = score_chunk_walk(raw, |r, i| stream_byte(r, i, d));
        if best.is_none_or(|(_, b)| sc > b) {
            best = Some((d, sc));
        }
        if sc.0 {
            return Some(d);
        }
    }
    best.map(|(d, _)| d)
}

fn decode_text(slice: &[u8]) -> String {
    match std::str::from_utf8(slice) {
        Ok(s) => s.to_owned(),
        // Pro Tools sessions on Windows/macOS often store accented names (e.g. Portuguese) in Latin-1/Windows-1252.
        Err(_) => slice.iter().map(|&b| char::from(b)).collect(),
    }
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
    Some((decode_text(slice), end))
}

/// Search `0x5a` chunks starting at `start` up to `end`, recursing into nested container chunks
/// up to [`MAX_CHUNK_DEPTH`] when not found at the current level.
fn find_chunk(dec: &[u8], start: usize, end: usize, target_ctype: u16) -> Option<&[u8]> {
    find_chunk_inner(dec, start, end, target_ctype, 0)
}

fn find_chunk_inner(dec: &[u8], start: usize, end: usize, target_ctype: u16, depth: usize) -> Option<&[u8]> {
    if depth >= MAX_CHUNK_DEPTH {
        return None;
    }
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
        if let Some(nested) = find_chunk_inner(body, 2, body.len(), target_ctype, depth + 1) {
            return Some(nested);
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
    let tree = find_chunk(container, 2, container.len(), 0x103a).unwrap_or(container);
    let mut out = Vec::new();
    let mut i = 0;
    while i + 4 < tree.len() && out.len() < MAX_ITEMS {
        if let Some(len) = u32_le(tree, i).map(|n| n as usize)
            && (4..=512).contains(&len)
            && let Some(slice) = tree.get(i + 4..i + 4 + len)
            && slice.iter().all(|&c| (32..127).contains(&c) || c >= 0x80)
        {
            let s = decode_text(slice);
            if Path::new(&s).extension().and_then(OsStr::to_str).is_some_and(|e| exts.iter().any(|x| e.eq_ignore_ascii_case(x))) {
                out.push(s);
                i += 4 + len;
                continue;
            }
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

    fn chunk(ctype: u16, payload: &[u8]) -> Vec<u8> {
        let mut body = Vec::with_capacity(2 + payload.len());
        body.extend_from_slice(&ctype.to_le_bytes());
        body.extend_from_slice(payload);
        let mut out = Vec::with_capacity(7 + body.len());
        out.push(0x5a);
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&(body.len() as u32).to_le_bytes());
        out.extend_from_slice(&body);
        out
    }

    fn ptx_str(bytes: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(4 + bytes.len());
        out.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
        out.extend_from_slice(bytes);
        out
    }

    fn sample_ptx_body(audio_name: &[u8], track_name: &str, pad_past_page0: bool) -> Vec<u8> {
        let mut body = Vec::new();
        // 0x1028 sample rate = 48000 at offset 11 in body (so offset 9 in payload after 2-byte ctype).
        let mut sr_payload = vec![0u8; 16];
        sr_payload[9..13].copy_from_slice(&48_000u32.to_le_bytes());
        body.extend_from_slice(&chunk(0x1028, &sr_payload));

        // Optional padding chunk to force media/regions/tracks past the 4 KiB page boundary.
        if pad_past_page0 {
            body.extend_from_slice(&chunk(0x0001, &vec![0u8; 4200]));
        }

        // 0x1004 audio file list wrapped in a container chunk (tests nested chunk search too).
        let tree = chunk(0x103a, &ptx_str(audio_name));
        let audio_chunk = chunk(0x1004, &tree);
        body.extend_from_slice(&chunk(0x0002, &audio_chunk));

        // 0x262a regions container -> 0x2629 region entry (offset=0, length=48000, src_idx=0).
        let mut reg_payload = Vec::new();
        reg_payload.extend_from_slice(&[0x28, 0x26]);
        reg_payload.extend_from_slice(&ptx_str(b"Fala 01"));
        reg_payload.push(0); // flag
        reg_payload.push(0x00); // lens[0]=0
        reg_payload.push(0x40); // lens[1]=4, lens[2]=0
        reg_payload.push(0x00); // lens[3]=0, lens[4]=0
        reg_payload.extend_from_slice(&48_000u32.to_le_bytes()); // length
        reg_payload.extend_from_slice(&0u32.to_le_bytes()); // src_idx = 0
        reg_payload.extend_from_slice(&0u32.to_le_bytes()); // trailing 4 bytes so src_idx is at len-8
        let mut regions_payload = vec![0u8; 4];
        regions_payload.extend_from_slice(&chunk(0x2629, &reg_payload));
        body.extend_from_slice(&chunk(0x262a, &regions_payload));

        // 0x1054 track placements -> 0x1052 track -> placement with 0x104f marker.
        let mut pl_payload = vec![0u8; 2];
        pl_payload.extend_from_slice(&[0x4f, 0x10, 0, 0]);
        pl_payload.extend_from_slice(&0u32.to_le_bytes()); // region_idx = 0
        pl_payload.extend_from_slice(&[0, 0]);
        pl_payload.extend_from_slice(&96_000u64.to_le_bytes()); // start = 2s at 48kHz
        let mut tr_payload = ptx_str(track_name.as_bytes());
        tr_payload.extend_from_slice(&[0u8; 4]);
        tr_payload.extend_from_slice(&chunk(0x1053, &pl_payload));
        let mut tracks_payload = vec![0u8; 4];
        tracks_payload.extend_from_slice(&chunk(0x1052, &tr_payload));
        body.extend_from_slice(&chunk(0x1054, &tracks_payload));
        body
    }

    #[test]
    fn non_ptx_bytes_return_error_without_panic() {
        let err = parse_ptx(b"not a ptx", Path::new("bad.ptx")).unwrap_err().to_string();
        assert!(err.contains("not a Pro Tools .ptx/.ptf session"));
    }

    #[test]
    fn pt10_multipage_xor_and_nested_chunks_parse_cleanly() {
        // Use a real PT10+ header layout (0x11=0x00, 0x12=0x05, 0x13=seed) with a non-multiple-of-16 delta.
        let delta: u8 = 0x37;
        let seed: u8 = delta.wrapping_mul(245); // -11 mod 256
        let mut plain = Vec::new();
        plain.extend_from_slice(PTX_MAGIC);
        plain.extend_from_slice(&[0x00, 0x05, seed]);
        // Include Latin-1 accented Portuguese filename ("Pérola_01.wav").
        plain.extend_from_slice(&sample_ptx_body(b"P\xe9rola_01.wav", "Dialogo", true));
        let raw: Vec<u8> = plain.iter().enumerate().map(|(i, &b)| b ^ ((i >> 12) as u8).wrapping_mul(delta)).collect();

        let s = parse_ptx(&raw, Path::new("Unidub_Ep01.ptx")).unwrap();
        assert_eq!(s.sample_rate.hz(), 48_000);
        assert_eq!(s.tracks.len(), 1);
        assert_eq!(s.tracks[0].name, "Dialogo");
        assert_eq!(s.tracks[0].clips().len(), 1);
        assert_eq!(s.tracks[0].clips()[0].start, 96_000);
        assert_eq!(s.sources.len(), 1);
        assert_eq!(s.sources[0].path, "Audio Files/Pérola_01.wav");
    }

    #[test]
    fn legacy_ptf_byte_xor_parses_cleanly() {
        let delta: u8 = 0x2b;
        let seed: u8 = delta.wrapping_mul(53);
        let mut plain = Vec::new();
        plain.extend_from_slice(PTX_MAGIC);
        plain.extend_from_slice(&[0x00, 0x01, seed]);
        plain.extend_from_slice(&sample_ptx_body("EPISÓDIO_01.wav".as_bytes(), "Voz", false));
        let raw: Vec<u8> = plain.iter().enumerate().map(|(i, &b)| if i < 20 { b } else { b ^ (i as u8).wrapping_mul(delta) }).collect();

        let s = parse_ptx(&raw, Path::new("Desenho.ptf")).unwrap();
        assert_eq!(s.tracks.len(), 1);
        assert_eq!(s.tracks[0].name, "Voz");
        assert_eq!(s.sources[0].path, "Audio Files/EPISÓDIO_01.wav");
    }

    #[test]
    fn open_ptx_stereo_track_upgrade_resets_mixer_pan_to_stereo_pair() {
        let dir = std::env::temp_dir().join(format!("soundcraft-ptx-stereo-pan-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("Audio Files")).unwrap();
        let wav_path = dir.join("Audio Files").join("StereoVox.wav");
        let wav = craft_audio::encode(&craft_audio::AudioBuffer::new(48_000, 2, 4800), &craft_audio::EncodeOptions::default()).unwrap();
        std::fs::write(&wav_path, wav).unwrap();

        let mut plain = Vec::new();
        plain.extend_from_slice(PTX_MAGIC);
        plain.extend_from_slice(&[0x00, 0x05, 0x00]);
        plain.extend_from_slice(&sample_ptx_body(b"StereoVox.wav", "Vox", false));
        let ptx_path = dir.join("StereoTest.ptx");
        std::fs::write(&ptx_path, plain).unwrap();

        let mut e = Engine::default();
        let missing = open_ptx(&mut e, &ptx_path).unwrap();
        assert!(missing.is_empty(), "{missing:?}");
        let tr = &e.session().tracks[0];
        assert_eq!(tr.format, ChannelFormat::Stereo);
        assert_eq!(tr.mixer.pan, vec![-1.0, 1.0]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
