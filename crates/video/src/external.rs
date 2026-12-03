//! Native fallback video probing and frame decoding when a movie container or picture codec is
//! outside the built-in pure-Rust ISO-BMFF + H.264 / ProRes / MJPEG path (for example HEVC/H.265,
//! DNxHD/DNxHR, 10-bit or 4:2:2 H.264, interlaced H.264, MKV, MXF, AVI, WebM, MPEG).
//!
//! Resolution order on native targets:
//! 1. `ffmpeg` / `ffprobe` (searching common macOS Homebrew/MacPorts paths as well as `PATH`,
//!    because macOS `.app` bundles launched from Finder have a minimal `PATH`).
//! 2. On macOS when `ffmpeg` is not installed: Apple's built-in `/usr/bin/avconvert` hardware
//!    VideoToolbox transcoder into a cached 8-bit H.264 `.mp4` proxy opened by [`crate::Movie`].

use crate::movie::{Frame, MovieInfo, fit_size};
use crate::{Result, VideoError};
use std::path::{Path, PathBuf};

/// Maximum dimensions decoded by the external fallback so RGBA buffers stay bounded (~8 MiB/frame).
const MAX_FALLBACK_W: u32 = 1920;
const MAX_FALLBACK_H: u32 = 1080;
/// Number of consecutive frames decoded per playback burst (~1 s at 24 fps).
const BURST_FRAMES: usize = 24;

#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Clone)]
pub(crate) struct ExternalDecoder {
    ffmpeg: PathBuf,
    path: PathBuf,
    out_w: u32,
    out_h: u32,
    fps: f64,
}

#[cfg(target_arch = "wasm32")]
#[derive(Debug, Clone)]
pub(crate) struct ExternalDecoder;

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn find_executable(name: &str) -> Option<PathBuf> {
    let candidates = [
        format!("/opt/homebrew/bin/{name}"),
        format!("/usr/local/bin/{name}"),
        format!("/opt/local/bin/{name}"),
        format!("/usr/bin/{name}"),
        format!("/bin/{name}"),
    ];
    for c in candidates {
        let p = PathBuf::from(c);
        if p.is_file() {
            return Some(p);
        }
    }
    let ok = std::process::Command::new(name)
        .arg("-version")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    ok.then(|| PathBuf::from(name))
}

#[cfg(not(target_arch = "wasm32"))]
fn read_bounded(mut r: impl std::io::Read, limit: u64) -> std::io::Result<Vec<u8>> {
    use std::io::Read as _;
    let mut buf = Vec::new();
    r.by_ref().take(limit).read_to_end(&mut buf)?;
    Ok(buf)
}

#[cfg(not(target_arch = "wasm32"))]
fn run_text_bounded(cmd: &mut std::process::Command, max_bytes: u64) -> Option<(bool, String, String)> {
    cmd.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped());
    let mut child = cmd.spawn().ok()?;
    let out = child.stdout.take().and_then(|s| read_bounded(s, max_bytes).ok()).unwrap_or_default();
    let err = child.stderr.take().and_then(|s| read_bounded(s, max_bytes).ok()).unwrap_or_default();
    let status = child.wait().ok()?;
    Some((status.success(), String::from_utf8_lossy(&out).into_owned(), String::from_utf8_lossy(&err).into_owned()))
}

#[cfg(not(target_arch = "wasm32"))]
fn parse_ratio(s: &str) -> Option<f64> {
    let s = s.trim();
    if let Some((a, b)) = s.split_once('/') {
        let num: f64 = a.trim().parse().ok()?;
        let den: f64 = b.trim().parse().ok()?;
        if den > 0.0 && num > 0.0 && (num / den).is_finite() {
            return Some(num / den);
        }
        return None;
    }
    let v: f64 = s.parse().ok()?;
    (v > 0.0 && v.is_finite()).then_some(v)
}

#[cfg(not(target_arch = "wasm32"))]
fn parse_hms_duration(text: &str) -> Option<f64> {
    let idx = text.find("Duration:")?;
    let rest = text.get(idx + "Duration:".len()..)?.trim_start();
    let token = rest.split([',', ' ', '\r', '\n']).next()?;
    let mut parts = token.split(':');
    let h: f64 = parts.next()?.parse().ok()?;
    let m: f64 = parts.next()?.parse().ok()?;
    let s: f64 = parts.next()?.parse().ok()?;
    let total = h * 3600.0 + m * 60.0 + s;
    (total > 0.0 && total.is_finite()).then_some(total)
}

#[cfg(not(target_arch = "wasm32"))]
fn probe_via_ffprobe(path: &Path) -> Option<MovieInfo> {
    let ffprobe = find_executable("ffprobe")?;
    let (ok, stdout, _) = run_text_bounded(
        std::process::Command::new(&ffprobe)
            .args([
                "-v",
                "error",
                "-show_entries",
                "stream=codec_type,codec_name,width,height,r_frame_rate,avg_frame_rate,sample_aspect_ratio,duration:format=duration,format_name",
                "-of",
                "default=noprint_wrappers=1",
            ])
            .arg(path),
        64 * 1024,
    )?;
    if !ok {
        return None;
    }
    let mut width = 0u32;
    let mut height = 0u32;
    let mut codec = String::new();
    let mut fps: Option<f64> = None;
    let mut avg_fps: Option<f64> = None;
    let mut sar = 1.0f64;
    let mut duration: Option<f64> = None;
    let mut has_audio = false;
    let mut quicktime = path.extension().and_then(std::ffi::OsStr::to_str).is_some_and(|e| e.eq_ignore_ascii_case("mov"));
    let mut current_type = String::new();

    for line in stdout.lines() {
        let Some((k, v)) = line.split_once('=') else { continue };
        let (k, v) = (k.trim(), v.trim());
        match k {
            "codec_type" => {
                current_type = v.to_string();
                if v == "audio" {
                    has_audio = true;
                }
            }
            "codec_name" if current_type == "video" && codec.is_empty() => codec = v.to_string(),
            "width" if current_type == "video" && width == 0 => width = v.parse().unwrap_or(0),
            "height" if current_type == "video" && height == 0 => height = v.parse().unwrap_or(0),
            "avg_frame_rate" if current_type == "video" && avg_fps.is_none() => avg_fps = parse_ratio(v),
            "r_frame_rate" if current_type == "video" && fps.is_none() => fps = parse_ratio(v),
            "sample_aspect_ratio" if current_type == "video" => {
                if let Some((a, b)) = v.split_once(':')
                    && let (Ok(num), Ok(den)) = (a.parse::<f64>(), b.parse::<f64>())
                    && num > 0.0
                    && den > 0.0
                {
                    sar = num / den;
                }
            }
            "duration" => {
                if let Ok(d) = v.parse::<f64>()
                    && d > 0.0
                    && d.is_finite()
                {
                    duration = Some(duration.map_or(d, |prev| prev.max(d)));
                }
            }
            "format_name" if v.contains("mov") => quicktime = true,
            _ => {}
        }
    }
    if width == 0 || height == 0 {
        return None;
    }
    let frame_rate = avg_fps.or(fps).unwrap_or(24.0).clamp(1.0, 240.0);
    let duration = duration.unwrap_or(1.0 / frame_rate).max(1.0 / frame_rate);
    let frame_count = ((duration * frame_rate).round() as usize).max(1);
    let codec_short = if codec.is_empty() { "video".to_string() } else { codec };
    let codec_detail = format!("{} (FFmpeg)", codec_short.to_ascii_uppercase());
    Some(MovieInfo {
        width,
        height,
        pixel_aspect: sar,
        duration,
        frame_rate,
        frame_count,
        codec: codec_short,
        codec_detail,
        decodable: true,
        has_audio,
        quicktime,
    })
}

#[cfg(not(target_arch = "wasm32"))]
fn probe_via_ffmpeg_stderr(ffmpeg: &Path, path: &Path) -> Option<MovieInfo> {
    let (_, _, stderr) = run_text_bounded(std::process::Command::new(ffmpeg).args(["-nostdin", "-hide_banner", "-i"]).arg(path), 64 * 1024)?;
    let duration = parse_hms_duration(&stderr).unwrap_or(0.0);
    let has_audio = stderr.contains("Audio:");
    let mut width = 0u32;
    let mut height = 0u32;
    let mut fps = 24.0f64;
    let mut codec = "video".to_string();
    for line in stderr.lines() {
        let Some(idx) = line.find("Video:") else { continue };
        let after = line.get(idx + "Video:".len()..)?.trim_start();
        if let Some(first) = after.split([',', ' ', '(']).find(|s| !s.is_empty()) {
            codec = first.to_string();
        }
        for part in after.split(',') {
            let p = part.trim();
            if width == 0 {
                let dim_tok = p.split_whitespace().next().unwrap_or("");
                if let Some((w_s, h_s)) = dim_tok.split_once('x')
                    && let (Ok(w), Ok(h)) = (w_s.parse::<u32>(), h_s.parse::<u32>())
                    && w > 0
                    && h > 0
                {
                    width = w;
                    height = h;
                }
            }
            if let Some(fps_str) = p.strip_suffix("fps").or_else(|| p.strip_suffix("tbr"))
                && let Ok(r) = fps_str.trim().parse::<f64>()
                && r > 0.0
                && r.is_finite()
            {
                fps = r.clamp(1.0, 240.0);
            }
        }
        if width > 0 && height > 0 {
            break;
        }
    }
    if width == 0 || height == 0 {
        return None;
    }
    let duration = if duration > 0.0 { duration } else { 1.0 / fps };
    let frame_count = ((duration * fps).round() as usize).max(1);
    let quicktime = path.extension().and_then(std::ffi::OsStr::to_str).is_some_and(|e| e.eq_ignore_ascii_case("mov"));
    let codec_detail = format!("{} (FFmpeg)", codec.to_ascii_uppercase());
    Some(MovieInfo {
        width,
        height,
        pixel_aspect: 1.0,
        duration,
        frame_rate: fps,
        frame_count,
        codec,
        codec_detail,
        decodable: true,
        has_audio,
        quicktime,
    })
}

#[cfg(not(target_arch = "wasm32"))]
fn even_dims(w: u32, h: u32) -> (u32, u32) {
    let (fw, fh) = fit_size(w, h, MAX_FALLBACK_W, MAX_FALLBACK_H);
    let ew = (fw.max(2) & !1).max(2);
    let eh = (fh.max(2) & !1).max(2);
    (ew, eh)
}

#[cfg(not(target_arch = "wasm32"))]
impl ExternalDecoder {
    /// Open an external `ffmpeg` decoder for `path`, optionally reusing container `known_info` when
    /// ISO-BMFF already parsed the header cleanly.
    pub(crate) fn open(path: &Path, known_info: Option<&MovieInfo>) -> Option<(Self, MovieInfo)> {
        let ffmpeg = find_executable("ffmpeg")?;
        let info = match known_info {
            Some(existing) if existing.width > 0 && existing.height > 0 && existing.duration > 0.0 => {
                MovieInfo { decodable: true, codec_detail: format!("{} (FFmpeg)", existing.codec_detail), ..existing.clone() }
            }
            _ => probe_via_ffprobe(path).or_else(|| probe_via_ffmpeg_stderr(&ffmpeg, path))?,
        };
        if u64::from(info.width) * u64::from(info.height) > crate::movie::MAX_PIXELS {
            return None;
        }
        let (out_w, out_h) = even_dims(info.width, info.height);
        let fps = info.frame_rate.clamp(1.0, 240.0);
        let dec = ExternalDecoder { ffmpeg, path: path.to_path_buf(), out_w, out_h, fps };
        Some((dec, info))
    }

    /// Decode up to [`BURST_FRAMES`] consecutive frames starting at presentation `start_index`.
    pub(crate) fn decode_burst(&self, start_index: usize, times: &[f64]) -> Result<Vec<(usize, Frame)>> {
        let start_secs = times.get(start_index).copied().unwrap_or_else(|| start_index as f64 / self.fps).max(0.0);
        let frame_bytes = (self.out_w as usize)
            .checked_mul(self.out_h as usize)
            .and_then(|px| px.checked_mul(4))
            .ok_or_else(|| VideoError::Decode("picture size overflow".into()))?;
        let max_total = (frame_bytes.saturating_mul(BURST_FRAMES) as u64).saturating_add(4096);
        let vf = format!("scale={}:{},fps={:.6}", self.out_w, self.out_h, self.fps);
        let mut child = std::process::Command::new(&self.ffmpeg)
            .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-ss"])
            .arg(format!("{start_secs:.6}"))
            .arg("-i")
            .arg(&self.path)
            .args(["-frames:v", &BURST_FRAMES.to_string(), "-vf", &vf, "-f", "rawvideo", "-pix_fmt", "rgba", "-"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .map_err(|e| VideoError::Decode(format!("ffmpeg failed to start: {e}")))?;

        let raw = child
            .stdout
            .take()
            .map(|s| read_bounded(s, max_total))
            .transpose()
            .map_err(|e| VideoError::Decode(format!("ffmpeg read failed: {e}")))?
            .unwrap_or_default();
        let err_bytes = child.stderr.take().and_then(|s| read_bounded(s, 16 * 1024).ok()).unwrap_or_default();
        let _ = child.wait();

        let mut frames = Vec::new();
        for (offset, chunk) in raw.chunks_exact(frame_bytes).enumerate() {
            let idx = start_index.saturating_add(offset);
            let time = times.get(idx).copied().unwrap_or_else(|| idx as f64 / self.fps);
            frames.push((idx, Frame { width: self.out_w, height: self.out_h, rgba: chunk.to_vec(), index: idx, time }));
        }
        if frames.is_empty() {
            let detail = String::from_utf8_lossy(&err_bytes).trim().to_string();
            return Err(VideoError::Decode(if detail.is_empty() { "ffmpeg produced no video frame".into() } else { detail }));
        }
        Ok(frames)
    }

    /// Decode a single thumbnail around `secs` fitted to `max_h`.
    pub(crate) fn decode_thumbnail(&self, secs: f64, index: usize, max_h: u32) -> Result<Frame> {
        let max_h = max_h.clamp(4, 1080);
        let aspect = f64::from(self.out_w) / f64::from(self.out_h.max(1));
        let tw = (((f64::from(max_h) * aspect).round() as u32).clamp(2, 4096) & !1).max(2);
        let th = (max_h.max(2) & !1).max(2);
        let frame_bytes = (tw as usize)
            .checked_mul(th as usize)
            .and_then(|px| px.checked_mul(4))
            .ok_or_else(|| VideoError::Decode("thumbnail size overflow".into()))?;
        let vf = format!("scale={tw}:{th}");
        let mut child = std::process::Command::new(&self.ffmpeg)
            .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-ss"])
            .arg(format!("{:.6}", secs.max(0.0)))
            .arg("-i")
            .arg(&self.path)
            .args(["-frames:v", "1", "-vf", &vf, "-f", "rawvideo", "-pix_fmt", "rgba", "-"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|e| VideoError::Decode(format!("ffmpeg thumbnail failed: {e}")))?;

        let raw = child
            .stdout
            .take()
            .map(|s| read_bounded(s, (frame_bytes as u64).saturating_add(1024)))
            .transpose()
            .map_err(|e| VideoError::Decode(e.to_string()))?
            .unwrap_or_default();
        let _ = child.wait();
        let Some(slice) = raw.get(..frame_bytes) else {
            return Err(VideoError::Decode("ffmpeg produced no thumbnail".into()));
        };
        Ok(Frame { width: tw, height: th, rgba: slice.to_vec(), index, time: secs.max(0.0) })
    }
}

/// On macOS when `ffmpeg` is not installed, use Apple's built-in `/usr/bin/avconvert` (VideoToolbox)
/// to transcode unsupported QuickTime / MP4 / HEVC movies into a cached 8-bit H.264 `.mp4` proxy.
#[cfg(target_os = "macos")]
pub(crate) fn macos_avconvert_proxy(path: &Path) -> Option<PathBuf> {
    use std::hash::{Hash, Hasher};
    let avconvert = Path::new("/usr/bin/avconvert");
    if !avconvert.is_file() {
        return None;
    }
    let meta = std::fs::metadata(path).ok()?;
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    path.hash(&mut hasher);
    meta.len().hash(&mut hasher);
    if let Ok(modified) = meta.modified()
        && let Ok(dur) = modified.duration_since(std::time::UNIX_EPOCH)
    {
        dur.as_nanos().hash(&mut hasher);
    }
    let key = hasher.finish();
    let cache_dir = std::env::temp_dir().join("soundcraft-video-proxy");
    std::fs::create_dir_all(&cache_dir).ok()?;
    let dest = cache_dir.join(format!("proxy-{key:016x}.mp4"));
    if dest.is_file() && std::fs::metadata(&dest).is_ok_and(|m| m.len() > 256) {
        return Some(dest);
    }
    let tmp = cache_dir.join(format!("proxy-{key:016x}-{}.tmp.mp4", std::process::id()));
    for preset in ["Preset1920x1080", "Preset1280x720", "PresetHighestQuality"] {
        let _ = std::fs::remove_file(&tmp);
        let ok = std::process::Command::new(avconvert)
            .arg("--source")
            .arg(path)
            .arg("--dest")
            .arg(&tmp)
            .args(["--preset", preset, "--replace"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if ok && tmp.is_file() {
            if std::fs::rename(&tmp, &dest).is_ok() {
                return Some(dest);
            }
            return Some(tmp);
        }
    }
    let _ = std::fs::remove_file(&tmp);
    None
}

#[cfg(all(not(target_os = "macos"), not(target_arch = "wasm32")))]
pub(crate) fn macos_avconvert_proxy(_path: &Path) -> Option<PathBuf> {
    None
}

#[cfg(target_arch = "wasm32")]
impl ExternalDecoder {
    pub(crate) fn open(_path: &Path, _known_info: Option<&MovieInfo>) -> Option<(Self, MovieInfo)> {
        None
    }

    pub(crate) fn decode_burst(&self, _start_index: usize, _times: &[f64]) -> Result<Vec<(usize, Frame)>> {
        Err(VideoError::Unsupported("external decoder unavailable on web".into()))
    }

    pub(crate) fn decode_thumbnail(&self, _secs: f64, _index: usize, _max_h: u32) -> Result<Frame> {
        Err(VideoError::Unsupported("external decoder unavailable on web".into()))
    }
}
