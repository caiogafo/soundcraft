//! Persistent scan cache, crash quarantine, and out-of-process plugin probing for VST3 bundles.

use crate::Vst3Descriptor;
use crate::scan as paths;
use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, UNIX_EPOCH};

const CACHE_VERSION: u32 = 1;
const MAX_CACHE_BYTES: u64 = 16 << 20;
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct BundleStamp {
    pub mtime_secs: u64,
    pub size: u64,
}

impl BundleStamp {
    pub fn for_path(path: &Path) -> Option<Self> {
        let target = paths::bundle_binary(path).unwrap_or_else(|| path.to_path_buf());
        let md = std::fs::metadata(&target).or_else(|_| std::fs::metadata(path)).ok()?;
        let mtime_secs = md.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs());
        Some(BundleStamp { mtime_secs, size: md.len() })
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct CacheEntry {
    pub stamp: BundleStamp,
    pub plugins: Vec<Vst3Descriptor>,
    #[serde(default)]
    pub quarantine_reason: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct DiskCache {
    pub version: u32,
    pub entries: HashMap<PathBuf, CacheEntry>,
}

impl Default for DiskCache {
    fn default() -> Self {
        Self { version: CACHE_VERSION, entries: HashMap::new() }
    }
}

impl DiskCache {
    pub fn load(path: &Path) -> Self {
        let Ok(md) = std::fs::metadata(path) else { return Self::default() };
        if md.len() > MAX_CACHE_BYTES {
            return Self::default();
        }
        let Ok(bytes) = std::fs::read(path) else { return Self::default() };
        match serde_json::from_slice::<Self>(&bytes) {
            Ok(c) if c.version == CACHE_VERSION => c,
            _ => Self::default(),
        }
    }

    pub fn save(&self, path: &Path) {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let Ok(bytes) = serde_json::to_vec(self) else { return };
        let tmp = path.with_extension("json.tmp");
        if std::fs::write(&tmp, bytes).is_ok() {
            let _ = std::fs::rename(&tmp, path);
        }
    }

    pub fn quarantined(&self) -> Vec<(PathBuf, String)> {
        let mut out: Vec<(PathBuf, String)> =
            self.entries.iter().filter_map(|(p, e)| e.quarantine_reason.as_ref().map(|r| (p.clone(), r.clone()))).collect();
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    pub fn clear_quarantine(&mut self) -> bool {
        let before = self.entries.len();
        self.entries.retain(|_, e| e.quarantine_reason.is_none());
        self.entries.len() < before
    }
}

/// Probes one `.vst3` bundle inside an isolated child process (`<exe> --probe-plugin vst3 <path>`).
/// A crashing or hanging plugin kills only the child process and returns `Err(reason)` for quarantine.
pub(crate) fn probe_subprocess(exe: &Path, bundle: &Path) -> Result<Vec<Vst3Descriptor>, String> {
    let mut child = Command::new(exe)
        .arg("--probe-plugin")
        .arg("vst3")
        .arg(bundle)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot launch probe: {e}"))?;

    let deadline = Instant::now() + PROBE_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("plugin scan timed out (>10s)".into());
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("probe wait failed: {e}"));
            }
        }
    };

    let mut stdout = Vec::new();
    if let Some(out) = child.stdout.take() {
        let _ = out.take(MAX_CACHE_BYTES).read_to_end(&mut stdout);
    }
    let mut stderr = String::new();
    if let Some(err) = child.stderr.take() {
        let _ = err.take(4096).read_to_string(&mut stderr);
    }

    if !status.success() {
        let msg = stderr.trim();
        let why = if !msg.is_empty() { msg.to_string() } else { format!("probe process crashed or exited abnormally ({status})") };
        return Err(why);
    }
    serde_json::from_slice::<Vec<Vst3Descriptor>>(&stdout).map_err(|e| format!("invalid probe output: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use soundcraft_dsp::Category;

    #[test]
    fn disk_cache_round_trips_and_manages_quarantine() {
        let d = std::env::temp_dir().join(format!("soundcraft-vst3-cache-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let cache_file = d.join("vst3-scan-cache.json");
        let mut cache = DiskCache::default();
        let good = PathBuf::from("/plugins/Good.vst3");
        let bad = PathBuf::from("/plugins/Bad.vst3");
        cache.entries.insert(
            good.clone(),
            CacheEntry {
                stamp: BundleStamp { mtime_secs: 100, size: 4096 },
                plugins: vec![Vst3Descriptor {
                    id: "vst3:00112233445566778899AABBCCDDEEFF".into(),
                    class_id: "00112233445566778899AABBCCDDEEFF".into(),
                    name: "Good".into(),
                    vendor: "Acme".into(),
                    version: "1.0".into(),
                    sdk_version: "VST 3.7".into(),
                    sub_categories: vec!["Fx".into()],
                    category: Category::Other,
                    is_instrument: false,
                    path: good.clone(),
                }],
                quarantine_reason: None,
            },
        );
        cache.entries.insert(
            bad.clone(),
            CacheEntry { stamp: BundleStamp { mtime_secs: 200, size: 1234 }, plugins: Vec::new(), quarantine_reason: Some("SIGSEGV".into()) },
        );
        cache.save(&cache_file);

        let mut loaded = DiskCache::load(&cache_file);
        assert_eq!(loaded.entries.len(), 2);
        assert_eq!(loaded.quarantined(), vec![(bad.clone(), "SIGSEGV".to_string())]);
        assert!(loaded.clear_quarantine());
        assert!(loaded.quarantined().is_empty());
        assert!(loaded.entries.contains_key(&good));
        let _ = std::fs::remove_dir_all(&d);
    }
}
