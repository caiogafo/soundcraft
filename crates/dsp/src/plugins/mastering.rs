//! Mastering & level-riding processors: LKFS/True-Peak Meter, True-Peak Limiter, Vox Rider, Wave Rider.

use crate::biquad::{Biquad, Coeffs, FilterType};
use crate::meter::{LoudnessMeter, TruePeakDetector};
use crate::params::{Params, choice, lin, log, toggle};
use crate::util::{DelayLine, Smoother, WindowMin, flush, frames_in, ms_to_samples, sane_channels, sane_sr, time_coef};
use crate::{Category, ParamInfo, Plugin, PluginInfo, Unit, db_to_gain, gain_to_db};
use std::sync::atomic::{AtomicU32, Ordering};

const LKFS_TARGETS: &[&str] = &["-24 LKFS", "-23 LUFS", "-16 LKFS", "-14 LKFS", "-12 LKFS"];

static LIVE_M: AtomicU32 = AtomicU32::new(0xC310_0000); // -144.0
static LIVE_S: AtomicU32 = AtomicU32::new(0xC310_0000);
static LIVE_I: AtomicU32 = AtomicU32::new(0xC310_0000);
static LIVE_TP: AtomicU32 = AtomicU32::new(0xC310_0000);
static LIVE_MAX_M: AtomicU32 = AtomicU32::new(0xC310_0000);
static LIVE_LRA: AtomicU32 = AtomicU32::new(0x0000_0000); // 0.0 LU
static LIVE_MAX_S: AtomicU32 = AtomicU32::new(0xC310_0000);

/// Latest lock-free loudness telemetry from the active LKFS Meter (`[M, S, I, TP_dBTP, MaxM]`).
pub fn live_lkfs() -> [f32; 5] {
    [
        f32::from_bits(LIVE_M.load(Ordering::Relaxed)),
        f32::from_bits(LIVE_S.load(Ordering::Relaxed)),
        f32::from_bits(LIVE_I.load(Ordering::Relaxed)),
        f32::from_bits(LIVE_TP.load(Ordering::Relaxed)),
        f32::from_bits(LIVE_MAX_M.load(Ordering::Relaxed)),
    ]
}

/// Extended lock-free loudness telemetry (`[M, S, I, TP_dBTP, MaxM, LRA_LU, MaxS]`).
pub fn live_lkfs_ext() -> [f32; 7] {
    [
        f32::from_bits(LIVE_M.load(Ordering::Relaxed)),
        f32::from_bits(LIVE_S.load(Ordering::Relaxed)),
        f32::from_bits(LIVE_I.load(Ordering::Relaxed)),
        f32::from_bits(LIVE_TP.load(Ordering::Relaxed)),
        f32::from_bits(LIVE_MAX_M.load(Ordering::Relaxed)),
        f32::from_bits(LIVE_LRA.load(Ordering::Relaxed)),
        f32::from_bits(LIVE_MAX_S.load(Ordering::Relaxed)),
    ]
}

// ─── LKFS / True-Peak Meter ───────────────────────────────────────────────────────────────────

static LKFS_PARAMS: [ParamInfo; 2] = [choice("target", "Target", LKFS_TARGETS, 0), toggle("reset", "Reset", false)];

pub static LKFS_INFO: PluginInfo = PluginInfo {
    id: "lkfs_meter",
    name: "LKFS Meter",
    short_name: "LKFS",
    category: Category::Other,
    params: &LKFS_PARAMS,
    is_instrument: false,
    audiosuite: false,
};

pub struct LkfsMeter {
    p: Params,
    meter: LoudnessMeter,
    sr: f32,
    channels: usize,
}

impl LkfsMeter {
    pub fn new() -> Self {
        Self { p: Params::new(&LKFS_PARAMS), meter: LoudnessMeter::new(48_000.0, 2), sr: 48_000.0, channels: 2 }
    }
}

impl Default for LkfsMeter {
    fn default() -> Self {
        Self::new()
    }
}

impl Plugin for LkfsMeter {
    fn info(&self) -> &'static PluginInfo {
        &LKFS_INFO
    }

    fn prepare(&mut self, sample_rate: f32, _max_block: usize, channels: usize) {
        self.sr = sane_sr(sample_rate);
        self.channels = sane_channels(channels);
        self.meter = LoudnessMeter::new(self.sr, self.channels);
    }

    fn reset(&mut self) {
        self.meter.reset();
        for a in [&LIVE_M, &LIVE_S, &LIVE_I, &LIVE_TP, &LIVE_MAX_M, &LIVE_MAX_S] {
            a.store((-144.0f32).to_bits(), Ordering::Relaxed);
        }
        LIVE_LRA.store(0.0f32.to_bits(), Ordering::Relaxed);
    }

    fn set_param(&mut self, id: &str, value: f32) -> bool {
        if id == "reset" && value >= 0.5 {
            self.reset();
        }
        self.p.set(id, value).is_some()
    }

    fn param(&self, id: &str) -> Option<f32> {
        self.p.get(id)
    }

    fn process(&mut self, io: &mut [Vec<f32>], frames: usize) {
        let chs = io.len().min(self.channels);
        let n = frames_in(io, frames, chs);
        if n == 0 || chs == 0 {
            return;
        }
        self.meter.process(&io[..chs], n);
        LIVE_M.store(self.meter.momentary_lufs().to_bits(), Ordering::Relaxed);
        LIVE_S.store(self.meter.short_term_lufs().to_bits(), Ordering::Relaxed);
        LIVE_I.store(self.meter.integrated_lufs().to_bits(), Ordering::Relaxed);
        LIVE_TP.store(self.meter.true_peak_db().to_bits(), Ordering::Relaxed);
        LIVE_MAX_M.store(self.meter.max_momentary_lufs().to_bits(), Ordering::Relaxed);
        LIVE_LRA.store(self.meter.loudness_range_lu().to_bits(), Ordering::Relaxed);
        LIVE_MAX_S.store(self.meter.max_short_term_lufs().to_bits(), Ordering::Relaxed);
    }
}

// ─── True-Peak Mastering Limiter ──────────────────────────────────────────────────────────────

static TPL_PARAMS: [ParamInfo; 5] = [
    lin("drive", "Drive", 0.0, 24.0, 0.0, Unit::Db),
    lin("ceiling", "Ceiling", -12.0, 0.0, -1.0, Unit::Db),
    log("release", "Release", 10.0, 1000.0, 100.0, Unit::Ms),
    lin("lookahead", "Lookahead", 0.5, 10.0, 2.5, Unit::Ms),
    toggle("auto_release", "Auto Release", true),
];

pub static TPL_INFO: PluginInfo = PluginInfo {
    id: "true_peak_limiter",
    name: "True-Peak Limiter",
    short_name: "TPL",
    category: Category::Dynamics,
    params: &TPL_PARAMS,
    is_instrument: false,
    audiosuite: true,
};

/// ITU-R BS.1770 4× sinc true-peak lookahead mastering limiter with O(1) min-hold window,
/// boxcar gain smoothing (zero hard-clipping on transients), and dual-stage auto-release.
pub struct TruePeakLimiter {
    p: Params,
    sr: f32,
    delays: Vec<DelayLine>,
    tp: TruePeakDetector,
    win_min: WindowMin,
    smooth: Vec<f32>,
    smooth_idx: usize,
    smooth_sum: f64,
    smooth_len: usize,
    fast_gain: f32,
    slow_gain: f32,
    gr_db: f32,
    drive_sm: Smoother,
    ceil_sm: Smoother,
}

impl TruePeakLimiter {
    pub fn new() -> Self {
        let p = Params::new(&TPL_PARAMS);
        Self {
            drive_sm: Smoother::new(db_to_gain(p.v(0))),
            ceil_sm: Smoother::new(db_to_gain(p.v(1))),
            p,
            sr: 48_000.0,
            delays: Vec::new(),
            tp: TruePeakDetector::new(2),
            win_min: WindowMin::new(16),
            smooth: vec![1.0; 16],
            smooth_idx: 0,
            smooth_sum: 16.0,
            smooth_len: 16,
            fast_gain: 1.0,
            slow_gain: 1.0,
            gr_db: 0.0,
        }
    }

    fn lookahead_samples(&self) -> usize {
        let max = self.delays.first().map(|d| d.max_delay() as usize).unwrap_or(16).saturating_sub(2).max(1);
        (ms_to_samples(self.p.v(3), self.sr).round().max(1.0) as usize).min(max)
    }

    fn reset_smooth(&mut self, len: usize) {
        let l = len.clamp(1, self.smooth.len().max(1));
        self.smooth_len = l;
        self.smooth_idx = 0;
        for v in self.smooth.iter_mut().take(l) {
            *v = 1.0;
        }
        self.smooth_sum = l as f64;
    }
}

impl Default for TruePeakLimiter {
    fn default() -> Self {
        Self::new()
    }
}

impl Plugin for TruePeakLimiter {
    fn info(&self) -> &'static PluginInfo {
        &TPL_INFO
    }

    fn prepare(&mut self, sample_rate: f32, _max_block: usize, channels: usize) {
        self.sr = sane_sr(sample_rate);
        let ch = sane_channels(channels);
        let max_la = (ms_to_samples(12.0, self.sr).ceil() as usize).max(16);
        self.delays = (0..ch)
            .map(|_| {
                let mut d = DelayLine::default();
                d.allocate(max_la + 8);
                d
            })
            .collect();
        self.tp = TruePeakDetector::new(ch);
        self.win_min = WindowMin::new(max_la + 4);
        self.smooth = vec![1.0; max_la + 4];
        self.drive_sm.set_time(10.0, self.sr);
        self.ceil_sm.set_time(10.0, self.sr);
        self.reset();
    }

    fn reset(&mut self) {
        for d in &mut self.delays {
            d.clear();
        }
        self.tp.reset();
        self.win_min.reset();
        let la = self.lookahead_samples();
        self.reset_smooth(la);
        self.fast_gain = 1.0;
        self.slow_gain = 1.0;
        self.gr_db = 0.0;
        self.drive_sm.snap();
        self.ceil_sm.snap();
    }

    fn set_param(&mut self, id: &str, value: f32) -> bool {
        self.p.set(id, value).is_some()
    }

    fn param(&self, id: &str) -> Option<f32> {
        self.p.get(id)
    }

    fn latency(&self) -> usize {
        ms_to_samples(self.p.v(3), self.sr).round().max(1.0) as usize
    }

    fn gain_reduction_db(&self) -> f32 {
        self.gr_db
    }

    fn process(&mut self, io: &mut [Vec<f32>], frames: usize) {
        let chs = io.len().min(self.delays.len());
        let n = frames_in(io, frames, chs);
        if n == 0 || chs == 0 {
            return;
        }
        self.drive_sm.set(db_to_gain(self.p.v(0)));
        self.ceil_sm.set(db_to_gain(self.p.v(1)));
        let la = self.lookahead_samples();
        if la != self.smooth_len {
            // Re-seed moving average with current gain so changing lookahead never jumps to 1.0.
            let g_cur = self.fast_gain.min(self.slow_gain);
            self.smooth_len = la.min(self.smooth.len().max(1)).max(1);
            self.smooth_idx = 0;
            for v in self.smooth.iter_mut().take(self.smooth_len) {
                *v = g_cur;
            }
            self.smooth_sum = f64::from(g_cur) * self.smooth_len as f64;
        }
        let rel_ms = self.p.v(2).max(5.0);
        let auto = self.p.v(4) >= 0.5;
        let fast_rel_c = time_coef((rel_ms * 0.35).max(5.0), self.sr);
        let slow_rel_c = time_coef((rel_ms * 2.5).min(2500.0), self.sr);
        let base_rel_c = time_coef(rel_ms, self.sr);
        let slow_att_c = time_coef(35.0, self.sr);
        // 4× sinc interpolator has ~5.5-sample group delay; align audio delay to match lookahead + detector.
        let delay_tap = la.saturating_add(1);
        let inv_smooth = 1.0 / self.smooth_len as f64;

        let mut max_gr = 0.0f32;
        for i in 0..n {
            let drv = self.drive_sm.next();
            let ceil = self.ceil_sm.next();
            let mut peak = 0.0f32;
            for c in 0..chs {
                let raw = io[c][i];
                let x = if raw.is_finite() { raw * drv } else { 0.0 };
                // Genuine ITU-R BS.1770 4× polyphase sinc inter-sample true-peak detection.
                let tp = self.tp.sample(c, x);
                peak = peak.max(tp);
                self.delays[c].push(x);
            }
            // Small safety margin (-0.05 dB) absorbs filter-edge rounding on extreme full-scale ISPs.
            let target_gain = if peak > ceil && peak > 1e-9 { (ceil * 0.994 / peak).clamp(0.001, 1.0) } else { 1.0 };
            let held = self.win_min.push(target_gain, la);

            // Smooth dual-stage program-dependent release (no discontinuous jumps).
            if auto {
                self.fast_gain = if held < self.fast_gain { held } else { held + (self.fast_gain - held) * fast_rel_c };
                self.slow_gain =
                    if held < self.slow_gain { held + (self.slow_gain - held) * slow_att_c } else { held + (self.slow_gain - held) * slow_rel_c };
            } else {
                self.fast_gain = if held < self.fast_gain { held } else { held + (self.fast_gain - held) * base_rel_c };
                self.slow_gain = self.fast_gain;
            }
            let env_g = self.fast_gain.min(self.slow_gain).clamp(0.001, 1.0);

            // Equal-length boxcar moving average ramps gain smoothly ahead of each transient.
            let old = self.smooth.get(self.smooth_idx).copied().unwrap_or(1.0);
            if let Some(slot) = self.smooth.get_mut(self.smooth_idx) {
                *slot = env_g;
            }
            self.smooth_idx += 1;
            if self.smooth_idx >= self.smooth_len {
                self.smooth_idx = 0;
            }
            self.smooth_sum = (self.smooth_sum + f64::from(env_g) - f64::from(old)).max(0.0);
            let g = ((self.smooth_sum * inv_smooth) as f32).min(env_g).clamp(0.001, 1.0);

            max_gr = max_gr.max(-gain_to_db(g));
            for c in 0..chs {
                let delayed = self.delays[c].tap(delay_tap);
                let out = (delayed * g).clamp(-ceil, ceil);
                io[c][i] = flush(out);
            }
        }
        self.gr_db = max_gr.max(0.0);
    }
}

// ─── Vox Rider & Wave Rider ───────────────────────────────────────────────────────────────────

static VOX_RIDER_PARAMS: [ParamInfo; 5] = [
    lin("target", "Target", -36.0, -6.0, -18.0, Unit::Db),
    lin("range", "Range", 0.0, 18.0, 9.0, Unit::Db),
    log("speed", "Speed", 10.0, 500.0, 55.0, Unit::Ms),
    lin("floor", "Silence Floor", -65.0, -24.0, -48.0, Unit::Db),
    lin("output", "Output", -12.0, 12.0, 0.0, Unit::Db),
];

static WAVE_RIDER_PARAMS: [ParamInfo; 5] = [
    lin("target", "Target", -36.0, -6.0, -20.0, Unit::Db),
    lin("range", "Range", 0.0, 18.0, 6.0, Unit::Db),
    log("speed", "Speed", 20.0, 1000.0, 180.0, Unit::Ms),
    lin("floor", "Silence Floor", -65.0, -24.0, -52.0, Unit::Db),
    lin("output", "Output", -12.0, 12.0, 0.0, Unit::Db),
];

pub static VOX_RIDER_INFO: PluginInfo = PluginInfo {
    id: "vox_rider",
    name: "Vox Rider",
    short_name: "VoxR",
    category: Category::Dynamics,
    params: &VOX_RIDER_PARAMS,
    is_instrument: false,
    audiosuite: true,
};

pub static WAVE_RIDER_INFO: PluginInfo = PluginInfo {
    id: "wave_rider",
    name: "Wave Rider",
    short_name: "WavR",
    category: Category::Dynamics,
    params: &WAVE_RIDER_PARAMS,
    is_instrument: false,
    audiosuite: true,
};

const RIDER_LOOKAHEAD_MS: f32 = 12.0;

/// Automatic vocal / dialogue / mix level rider with speech-weighted sidechain HPF, lookahead,
/// silence-floor hysteresis, and gentle idle gain hold (never pumps room noise during pauses).
pub struct LevelRider {
    info: &'static PluginInfo,
    p: Params,
    sr: f32,
    sc_hpf: Vec<Biquad>,
    delays: Vec<DelayLine>,
    la: usize,
    rms_sq: f32,
    gain_db: f32,
    active_gate: bool,
    out_sm: Smoother,
}

impl LevelRider {
    pub fn vox() -> Self {
        let p = Params::new(&VOX_RIDER_PARAMS);
        Self {
            info: &VOX_RIDER_INFO,
            out_sm: Smoother::new(db_to_gain(p.v(4))),
            p,
            sr: 48_000.0,
            sc_hpf: Vec::new(),
            delays: Vec::new(),
            la: 0,
            rms_sq: 0.0,
            gain_db: 0.0,
            active_gate: false,
        }
    }

    pub fn wave() -> Self {
        let p = Params::new(&WAVE_RIDER_PARAMS);
        Self {
            info: &WAVE_RIDER_INFO,
            out_sm: Smoother::new(db_to_gain(p.v(4))),
            p,
            sr: 48_000.0,
            sc_hpf: Vec::new(),
            delays: Vec::new(),
            la: 0,
            rms_sq: 0.0,
            gain_db: 0.0,
            active_gate: false,
        }
    }
}

impl Plugin for LevelRider {
    fn info(&self) -> &'static PluginInfo {
        self.info
    }

    fn prepare(&mut self, sample_rate: f32, _max_block: usize, channels: usize) {
        self.sr = sane_sr(sample_rate);
        let ch = sane_channels(channels);
        let hp = Coeffs::design(FilterType::HighPass, 85.0, std::f32::consts::FRAC_1_SQRT_2, 0.0, self.sr);
        self.sc_hpf = vec![Biquad::new(hp); ch];
        self.la = (ms_to_samples(RIDER_LOOKAHEAD_MS, self.sr).round() as usize).max(1);
        self.delays = (0..ch)
            .map(|_| {
                let mut d = DelayLine::default();
                d.allocate(self.la + 4);
                d
            })
            .collect();
        self.out_sm.set_time(10.0, self.sr);
        self.reset();
    }

    fn reset(&mut self) {
        self.sc_hpf.iter_mut().for_each(Biquad::reset);
        self.delays.iter_mut().for_each(DelayLine::clear);
        self.rms_sq = 0.0;
        self.gain_db = 0.0;
        self.active_gate = false;
        self.out_sm.snap();
    }

    fn set_param(&mut self, id: &str, value: f32) -> bool {
        self.p.set(id, value).is_some()
    }

    fn param(&self, id: &str) -> Option<f32> {
        self.p.get(id)
    }

    fn latency(&self) -> usize {
        self.la
    }

    fn gain_reduction_db(&self) -> f32 {
        self.gain_db.abs()
    }

    fn process(&mut self, io: &mut [Vec<f32>], frames: usize) {
        let chs = io.len().min(self.delays.len());
        let n = frames_in(io, frames, chs);
        if n == 0 || chs == 0 {
            return;
        }
        let target_db = self.p.v(0);
        let range_db = self.p.v(1);
        let speed_ms = self.p.v(2).max(5.0);
        let floor_db = self.p.v(3);
        self.out_sm.set(db_to_gain(self.p.v(4)));

        let rms_c = time_coef(35.0, self.sr);
        let ride_c = time_coef(speed_ms, self.sr);
        // Gentle idle drift during pauses: holds vocal gain so room tone/breaths aren't pumped.
        let idle_c = time_coef(2000.0, self.sr);
        let tap = self.la + 1;

        for i in 0..n {
            let mut sum_sq = 0.0f32;
            for c in 0..chs {
                let raw = io[c][i];
                let x = if raw.is_finite() { raw } else { 0.0 };
                self.delays[c].push(x);
                let sc = self.sc_hpf[c].process_sample(x);
                sum_sq += sc * sc;
            }
            let mono_sq = sum_sq / chs as f32;
            self.rms_sq = flush(rms_c * self.rms_sq + (1.0 - rms_c) * mono_sq);
            let level_db = gain_to_db(self.rms_sq.sqrt().max(1e-7));
            // 3 dB silence-floor hysteresis stops breath/pause chattering.
            if self.active_gate {
                if level_db < floor_db - 1.5 {
                    self.active_gate = false;
                }
            } else if level_db > floor_db + 1.5 {
                self.active_gate = true;
            }
            if self.active_gate {
                let want_db = (target_db - level_db).clamp(-range_db, range_db);
                self.gain_db = ride_c * self.gain_db + (1.0 - ride_c) * want_db;
            } else {
                // Hold/gently drift toward 0 dB without ever boosting noise above 0 dB.
                let idle_target = self.gain_db.min(0.0) * 0.5;
                self.gain_db = idle_c * self.gain_db + (1.0 - idle_c) * idle_target;
            }
            if !self.gain_db.is_finite() {
                self.gain_db = 0.0;
            }
            let g = db_to_gain(self.gain_db) * self.out_sm.next();
            for c in 0..chs {
                let delayed = self.delays[c].tap(tap);
                io[c][i] = flush(delayed * g);
            }
        }
    }
}
