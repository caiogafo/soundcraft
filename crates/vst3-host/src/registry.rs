//! The process-wide VST3 registry: scan cache, leaked `PluginInfo`s, instantiation.

use crate::cache::{BundleStamp, CacheEntry, DiskCache, probe_subprocess};
use crate::ffi::{Bundle, Instance, PARAM_BYPASS, PARAM_HIDDEN, PARAM_READ_ONLY, RawParam};
use crate::plugin::Vst3Plugin;
use crate::scan as paths;
use crate::{AUDIO_MODULE_CLASS, Vst3Descriptor, Vst3Error, parse_id};
use soundcraft_dsp::{ParamInfo, Plugin, PluginInfo, Taper, Unit};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};

/// Most labels read for a stepped parameter (more steps are shown as a plain range).
const MAX_CHOICES: i32 = 128;

#[derive(Default)]
struct Registry {
    scanned: Option<Vec<Vst3Descriptor>>,
    extra_dirs: Vec<PathBuf>,
    probe_exe: Option<PathBuf>,
    cache_path: Option<PathBuf>,
    disk_cache: DiskCache,
    /// One leaked `PluginInfo` per plugin type that was actually instantiated (bounded by the
    /// number of distinct installed plugins).
    infos: HashMap<String, &'static PluginInfo>,
    /// Ids that failed to instantiate (not retried every UI frame).
    failed: HashSet<String>,
}

fn registry() -> &'static Mutex<Registry> {
    static R: OnceLock<Mutex<Registry>> = OnceLock::new();
    R.get_or_init(|| Mutex::new(Registry::default()))
}

/// Descriptors of every audio module class in one `.vst3`.
/// Reads static `moduleinfo.json` first so bundles with manifests are listed without loading code.
pub fn load_bundle(path: &Path) -> Result<Vec<Vst3Descriptor>, Vst3Error> {
    if let Some(ds) = paths::read_moduleinfo(path) {
        return Ok(ds);
    }
    let b = Bundle::load(path)?;
    Ok(b.classes()
        .into_iter()
        .filter(|c| c.category == AUDIO_MODULE_CLASS)
        .map(|c| {
            let subs = paths::split_sub_categories(&c.sub_categories);
            let class_id = crate::ffi::hex(&c.cid);
            Vst3Descriptor {
                id: format!("{}{class_id}", crate::ID_PREFIX),
                category: paths::category_from_sub_categories(&subs),
                is_instrument: paths::is_instrument(&subs),
                class_id,
                name: if c.name.is_empty() { "VST3 plugin".to_string() } else { c.name },
                vendor: c.vendor,
                version: c.version,
                sdk_version: c.sdk_version,
                sub_categories: subs,
                path: path.to_path_buf(),
            }
        })
        .collect())
}

/// Scans `dirs` (uncached). Unloadable files are logged and skipped; the first plugin with a
/// given id wins.
pub fn scan_paths(dirs: &[PathBuf]) -> Vec<Vst3Descriptor> {
    let mut out: Vec<Vst3Descriptor> = Vec::new();
    for path in paths::find_bundles(dirs) {
        match load_bundle(&path) {
            Ok(ds) => {
                for d in ds {
                    if !out.iter().any(|o| o.id == d.id) {
                        out.push(d);
                    }
                }
            }
            Err(e) => log::warn!("{e}"),
        }
    }
    out.sort_by_key(|d| d.name.to_lowercase());
    out
}

fn scan_with_cache(dirs: &[PathBuf], probe_exe: Option<&Path>, cache: &mut DiskCache) -> (Vec<Vst3Descriptor>, bool) {
    let mut out: Vec<Vst3Descriptor> = Vec::new();
    let mut dirty = false;
    for path in paths::find_bundles(dirs) {
        // Fast path: static `moduleinfo.json` never needs native code execution.
        if let Some(ds) = paths::read_moduleinfo(&path) {
            for d in ds {
                if !out.iter().any(|o| o.id == d.id) {
                    out.push(d);
                }
            }
            continue;
        }
        let stamp = BundleStamp::for_path(&path);
        if let (Some(st), Some(entry)) = (stamp, cache.entries.get(&path))
            && entry.stamp == st
        {
            if let Some(reason) = &entry.quarantine_reason {
                log::debug!("vst3: skipping quarantined bundle {} ({reason})", path.display());
            } else {
                for d in &entry.plugins {
                    if !out.iter().any(|o| o.id == d.id) {
                        out.push(d.clone());
                    }
                }
            }
            continue;
        }
        let probed = match probe_exe {
            Some(exe) => probe_subprocess(exe, &path),
            None => load_bundle(&path).map_err(|e| e.to_string()),
        };
        match probed {
            Ok(ds) => {
                if let Some(st) = stamp {
                    cache.entries.insert(path.clone(), CacheEntry { stamp: st, plugins: ds.clone(), quarantine_reason: None });
                    dirty = true;
                }
                for d in ds {
                    if !out.iter().any(|o| o.id == d.id) {
                        out.push(d);
                    }
                }
            }
            Err(reason) => {
                log::warn!("vst3 scan quarantined {}: {reason}", path.display());
                if probe_exe.is_some()
                    && let Some(st) = stamp
                {
                    cache.entries.insert(path.clone(), CacheEntry { stamp: st, plugins: Vec::new(), quarantine_reason: Some(reason) });
                    dirty = true;
                }
            }
        }
    }
    out.sort_by_key(|d| d.name.to_lowercase());
    (out, dirty)
}

pub fn configure_scanner(probe_exe: Option<PathBuf>, cache_dir: Option<PathBuf>) {
    let mut r = registry().lock().unwrap_or_else(PoisonError::into_inner);
    r.probe_exe = probe_exe;
    r.cache_path = cache_dir.map(|d| d.join("vst3-scan-cache.json"));
    if let Some(p) = r.cache_path.clone() {
        r.disk_cache = DiskCache::load(&p);
    }
}

pub fn quarantined() -> Vec<(PathBuf, String)> {
    registry().lock().unwrap_or_else(PoisonError::into_inner).disk_cache.quarantined()
}

pub fn clear_quarantine() {
    let mut r = registry().lock().unwrap_or_else(PoisonError::into_inner);
    let changed = r.disk_cache.clear_quarantine();
    if changed && let Some(p) = r.cache_path.clone() {
        r.disk_cache.save(&p);
    }
    r.scanned = None;
    r.failed.clear();
}

pub fn extra_search_dirs() -> Vec<PathBuf> {
    registry().lock().unwrap_or_else(PoisonError::into_inner).extra_dirs.clone()
}

pub fn remove_search_dir(dir: &Path) {
    let mut r = registry().lock().unwrap_or_else(PoisonError::into_inner);
    r.extra_dirs.retain(|d| d != dir);
    r.scanned = None;
}

fn ensure_scanned(r: &mut Registry) -> &Vec<Vst3Descriptor> {
    if r.scanned.is_none() {
        let mut dirs = paths::default_search_paths();
        dirs.extend(r.extra_dirs.iter().cloned());
        let probe = r.probe_exe.clone();
        let cache_path = r.cache_path.clone();
        let (found, dirty) = scan_with_cache(&dirs, probe.as_deref(), &mut r.disk_cache);
        if dirty && let Some(p) = cache_path {
            r.disk_cache.save(&p);
        }
        r.scanned = Some(found);
    }
    r.scanned.get_or_insert_with(Vec::new)
}

pub fn scan() -> Vec<Vst3Descriptor> {
    let mut r = registry().lock().unwrap_or_else(PoisonError::into_inner);
    ensure_scanned(&mut r).clone()
}

static SCANNING: AtomicBool = AtomicBool::new(false);

struct ScanGuard;

impl Drop for ScanGuard {
    fn drop(&mut self) {
        SCANNING.store(false, Ordering::Release);
    }
}

pub fn is_scanning() -> bool {
    SCANNING.load(Ordering::Acquire)
}

/// Starts a background scan if the registry has not scanned yet, without blocking the UI thread.
pub fn start_scan() {
    let (dirs, probe_exe, cache_path, mut cache) = {
        let r = registry().lock().unwrap_or_else(PoisonError::into_inner);
        if r.scanned.is_some() {
            return;
        }
        let mut dirs = paths::default_search_paths();
        dirs.extend(r.extra_dirs.iter().cloned());
        (dirs, r.probe_exe.clone(), r.cache_path.clone(), r.disk_cache.clone())
    };
    if SCANNING.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_err() {
        return;
    }
    let spawned = std::thread::Builder::new().name("vst3-scan".into()).spawn(move || {
        let _guard = ScanGuard;
        let (found, dirty) = scan_with_cache(&dirs, probe_exe.as_deref(), &mut cache);
        if dirty && let Some(p) = &cache_path {
            cache.save(p);
        }
        let mut r = registry().lock().unwrap_or_else(PoisonError::into_inner);
        r.disk_cache = cache;
        if r.scanned.is_none() {
            r.scanned = Some(found);
        }
    });
    if spawned.is_err() {
        SCANNING.store(false, Ordering::Release);
    }
}

pub fn cached() -> Option<Vec<Vst3Descriptor>> {
    registry().lock().unwrap_or_else(PoisonError::into_inner).scanned.clone()
}

pub fn rescan() -> Vec<Vst3Descriptor> {
    let mut r = registry().lock().unwrap_or_else(PoisonError::into_inner);
    r.scanned = None;
    r.failed.clear();
    ensure_scanned(&mut r).clone()
}

pub fn add_search_dir(dir: &Path) -> usize {
    let mut r = registry().lock().unwrap_or_else(PoisonError::into_inner);
    if !r.extra_dirs.iter().any(|d| d == dir) {
        r.extra_dirs.push(dir.to_path_buf());
    }
    let found = scan_paths(&[dir.to_path_buf()]);
    let n = found.len();
    let list = r.scanned.get_or_insert_with(Vec::new);
    for d in found {
        if !list.iter().any(|o| o.id == d.id) {
            list.push(d);
        }
    }
    n
}

fn leak(s: String) -> &'static str {
    Box::leak(s.into_boxed_str())
}

/// Maps a VST3 unit label to a SoundCraft display unit.
pub(crate) fn unit_from_label(units: &str) -> Unit {
    match units.trim().to_ascii_lowercase().as_str() {
        "db" => Unit::Db,
        "hz" => Unit::Hz,
        "ms" => Unit::Ms,
        "%" => Unit::Percent,
        "s" | "sec" | "secs" | "seconds" => Unit::Seconds,
        "st" | "semi" | "semitones" => Unit::Semitones,
        "ct" | "cent" | "cents" => Unit::Cents,
        _ => Unit::None,
    }
}

fn param_info(inst: &Instance, p: &RawParam) -> ParamInfo {
    let name = if p.title.is_empty() { format!("Param {}", p.id) } else { p.title.clone() };
    let base = ParamInfo {
        id: leak(p.id.to_string()),
        name: leak(name),
        min: 0.0,
        max: 1.0,
        default: 0.0,
        unit: Unit::None,
        taper: Taper::Linear,
        choices: &[],
    };
    if p.step_count == 1 {
        return ParamInfo { unit: Unit::Toggle, default: p.default_normalized.round() as f32, ..base };
    }
    if (2..=MAX_CHOICES).contains(&p.step_count) {
        let steps = f64::from(p.step_count);
        let labels: Vec<&'static str> =
            (0..=p.step_count).map(|i| leak(inst.value_text(p.id, f64::from(i) / steps).unwrap_or_else(|| i.to_string()))).collect();
        return ParamInfo {
            max: p.step_count as f32,
            default: (p.default_normalized * steps).round() as f32,
            unit: Unit::Choice,
            choices: Box::leak(labels.into_boxed_slice()),
            ..base
        };
    }
    // Continuous (or too many steps for a menu): plain range from the controller.
    let unit = unit_from_label(&p.units);
    match (inst.to_plain(p.id, 0.0), inst.to_plain(p.id, 1.0)) {
        (Some(lo), Some(hi)) if hi > lo && (lo as f32).is_finite() && (hi as f32).is_finite() && (hi as f32) > (lo as f32) => {
            let default = inst.to_plain(p.id, p.default_normalized).map_or(lo, |d| d.clamp(lo, hi));
            // A logarithmic plugin mapping (frequency knobs) shows its geometric mean at mid travel.
            let taper = match inst.to_plain(p.id, 0.5) {
                Some(mid)
                    if lo > 0.0
                        && ((mid - (lo * hi).sqrt()).abs() <= 0.01 * (lo * hi).sqrt())
                        && (mid - (lo + hi) / 2.0).abs() > 0.01 * (hi - lo) =>
                {
                    Taper::Log
                }
                _ => Taper::Linear,
            };
            ParamInfo { min: lo as f32, max: hi as f32, default: default as f32, unit, taper, ..base }
        }
        _ => ParamInfo { default: p.default_normalized as f32, unit, ..base },
    }
}

/// Builds and leaks the `PluginInfo` for one plugin type. Called at most once per id (cached).
fn build_info(d: &Vst3Descriptor, inst: &Instance) -> &'static PluginInfo {
    let params: Vec<ParamInfo> =
        inst.params().iter().filter(|p| p.flags & (PARAM_HIDDEN | PARAM_READ_ONLY | PARAM_BYPASS) == 0).map(|p| param_info(inst, p)).collect();
    let short: String = d.name.chars().take(8).collect();
    Box::leak(Box::new(PluginInfo {
        id: leak(d.id.clone()),
        name: leak(d.name.clone()),
        short_name: leak(short),
        category: d.category,
        params: Box::leak(params.into_boxed_slice()),
        is_instrument: d.is_instrument,
        audiosuite: false,
    }))
}

/// Finds the descriptor, loads its binary and creates an instance plus its (cached) info.
fn instantiate_raw(id: &str) -> Result<(Instance, &'static PluginInfo), Vst3Error> {
    let cid = parse_id(id).ok_or_else(|| Vst3Error::NotFound(id.to_string()))?;
    let desc = {
        let mut r = registry().lock().unwrap_or_else(PoisonError::into_inner);
        if r.failed.contains(id) {
            return Err(Vst3Error::Instantiate(id.to_string(), "failed before".into()));
        }
        ensure_scanned(&mut r).iter().find(|d| d.id == id).cloned().ok_or_else(|| Vst3Error::NotFound(id.to_string()))?
    };
    let made = Bundle::load(&desc.path).and_then(|b| b.instantiate(&cid).or_else(|_| b.instantiate(&paths::swap_com_uid(&cid))));
    let mut r = registry().lock().unwrap_or_else(PoisonError::into_inner);
    match made {
        Ok(inst) => {
            let info = match r.infos.get(id) {
                Some(i) => *i,
                None => {
                    let i = build_info(&desc, &inst);
                    r.infos.insert(id.to_string(), i);
                    i
                }
            };
            Ok((inst, info))
        }
        Err(e) => {
            r.failed.insert(id.to_string());
            Err(e)
        }
    }
}

pub fn instantiate(id: &str) -> Result<Box<dyn Plugin>, Vst3Error> {
    Ok(Box::new(instantiate_plugin(id)?))
}

pub fn instantiate_plugin(id: &str) -> Result<Vst3Plugin, Vst3Error> {
    let (inst, info) = instantiate_raw(id)?;
    let mut p = Vst3Plugin::new(inst, info);
    p.prepare(48_000.0, 1024, 2);
    Ok(p)
}

pub fn plugin_info(id: &str) -> Option<&'static PluginInfo> {
    parse_id(id)?;
    {
        let r = registry().lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(i) = r.infos.get(id) {
            return Some(*i);
        }
        if r.failed.contains(id) {
            return None;
        }
    }
    // Instantiate once to learn the parameters (VST3 exposes them only on a live controller).
    instantiate_raw(id).ok().map(|(_, info)| info)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unit_labels_map() {
        assert_eq!(unit_from_label("dB"), Unit::Db);
        assert_eq!(unit_from_label(" Hz "), Unit::Hz);
        assert_eq!(unit_from_label("%"), Unit::Percent);
        assert_eq!(unit_from_label("ms"), Unit::Ms);
        assert_eq!(unit_from_label("sec"), Unit::Seconds);
        assert_eq!(unit_from_label("cents"), Unit::Cents);
        assert_eq!(unit_from_label("st"), Unit::Semitones);
        assert_eq!(unit_from_label("furlongs"), Unit::None);
    }
}
