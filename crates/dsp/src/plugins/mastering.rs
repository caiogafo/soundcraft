//! Mastering & level-riding processors: LKFS/True-Peak Meter, True-Peak Limiter, Vox Rider, Wave Rider.

use crate::meter::LoudnessMeter;
use crate::params::{Params, choice, lin, log, toggle};
use crate::util::{DelayLine, Smoother, flush, frames_in, ms_to_samples, sane_channels, sane_sr};
use crate::{Category, ParamInfo, Plugin, PluginInfo, Unit, db_to_gain, gain_to_db};
use std::sync::atomic::{AtomicU32, Ordering};

const LKFS_TARGETS: &[&str] = &["-24 LKFS", "-23 LUFS", "-16 LKFS", "-14 LKFS", "-12 LKFS"];

static LIVE_M: AtomicU32 = AtomicU32::new(0xC310_0000); // -144.0
static LIVE_S: AtomicU32 = AtomicU32::new(0xC310_0000);
static LIVE_I: AtomicU32 = AtomicU32::new(0xC310_0000);
static LIVE_TP: AtomicU32 = AtomicU32::new(0xC310_0000);
static LIVE_MAX_M: AtomicU32 = AtomicU32::new(0xC310_0000);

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
        for a in [&LIVE_M, &LIVE_S, &LIVE_I, &LIVE_TP, &LIVE_MAX_M] {
            a.store((-144.0f32).to_bits(), Ordering::Relaxed);
        }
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

pub struct TruePeakLimiter {
    p: Params,
    sr: f32,
    delays: Vec<DelayLine>,
    prev_in: Vec<f32>,
    env_gain: f32,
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
            prev_in: Vec::new(),
            env_gain: 1.0,
            gr_db: 0.0,
        }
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
        let max_la = (ms_to_samples(12.0, self.sr) as usize).max(16);
        self.delays = (0..ch)
            .map(|_| {
                let mut d = DelayLine::default();
                d.allocate(max_la);
                d
            })
            .collect();
        self.prev_in = vec![0.0; ch];
        self.drive_sm.set_time(10.0, self.sr);
        self.ceil_sm.set_time(10.0, self.sr);
        self.reset();
    }

    fn reset(&mut self) {
        for d in &mut self.delays {
            d.clear();
        }
        self.prev_in.fill(0.0);
        self.env_gain = 1.0;
        self.gr_db = 0.0;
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
        let la = ms_to_samples(self.p.v(3), self.sr).clamp(1.0, self.delays[0].max_delay());
        let rel_ms = self.p.v(2).max(5.0);
        let auto = self.p.v(4) >= 0.5;
        let att_c = (-1.0 / (la * 0.65).max(1.0)).exp();
        let base_rel_c = (-1.0 / ms_to_samples(rel_ms, self.sr).max(1.0)).exp();

        let mut max_gr = 0.0f32;
        for i in 0..n {
            let drv = self.drive_sm.next();
            let ceil = self.ceil_sm.next();
            let mut peak = 0.0f32;
            for c in 0..chs {
                let x = io[c][i] * drv;
                let prev = self.prev_in[c];
                let mid = 0.5 * (prev + x);
                let tp = x.abs().max(mid.abs()).max((0.75 * x + 0.25 * prev).abs()).max((0.25 * x + 0.75 * prev).abs());
                self.prev_in[c] = x;
                peak = peak.max(tp);
                self.delays[c].push(x);
            }
            let target_gain = if peak > ceil && peak > 1e-9 { ceil / peak } else { 1.0 };
            if target_gain < self.env_gain {
                self.env_gain = att_c * self.env_gain + (1.0 - att_c) * target_gain;
            } else {
                let rel_c = if auto && self.env_gain < 0.7 { base_rel_c.sqrt() } else { base_rel_c };
                self.env_gain = rel_c * self.env_gain + (1.0 - rel_c) * target_gain;
            }
            let g = self.env_gain.clamp(0.001, 1.0);
            max_gr = max_gr.max(-gain_to_db(g));
            for c in 0..chs {
                let delayed = self.delays[c].read(la);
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

pub struct LevelRider {
    info: &'static PluginInfo,
    p: Params,
    sr: f32,
    rms_sq: f32,
    gain_db: f32,
    out_sm: Smoother,
}

impl LevelRider {
    pub fn vox() -> Self {
        let p = Params::new(&VOX_RIDER_PARAMS);
        Self { info: &VOX_RIDER_INFO, out_sm: Smoother::new(db_to_gain(p.v(4))), p, sr: 48_000.0, rms_sq: 0.0, gain_db: 0.0 }
    }

    pub fn wave() -> Self {
        let p = Params::new(&WAVE_RIDER_PARAMS);
        Self { info: &WAVE_RIDER_INFO, out_sm: Smoother::new(db_to_gain(p.v(4))), p, sr: 48_000.0, rms_sq: 0.0, gain_db: 0.0 }
    }
}

impl Plugin for LevelRider {
    fn info(&self) -> &'static PluginInfo {
        self.info
    }

    fn prepare(&mut self, sample_rate: f32, _max_block: usize, _channels: usize) {
        self.sr = sane_sr(sample_rate);
        self.out_sm.set_time(10.0, self.sr);
        self.reset();
    }

    fn reset(&mut self) {
        self.rms_sq = 0.0;
        self.gain_db = 0.0;
    }

    fn set_param(&mut self, id: &str, value: f32) -> bool {
        self.p.set(id, value).is_some()
    }

    fn param(&self, id: &str) -> Option<f32> {
        self.p.get(id)
    }

    fn gain_reduction_db(&self) -> f32 {
        self.gain_db.abs()
    }

    fn process(&mut self, io: &mut [Vec<f32>], frames: usize) {
        let chs = io.len();
        let n = frames_in(io, frames, chs);
        if n == 0 || chs == 0 {
            return;
        }
        let target_db = self.p.v(0);
        let range_db = self.p.v(1);
        let speed_ms = self.p.v(2).max(5.0);
        let floor_db = self.p.v(3);
        self.out_sm.set(db_to_gain(self.p.v(4)));

        let rms_c = (-1.0 / ms_to_samples(35.0, self.sr).max(1.0)).exp();
        let ride_c = (-1.0 / ms_to_samples(speed_ms, self.sr).max(1.0)).exp();

        for i in 0..n {
            let mut sum_sq = 0.0f32;
            for c in io.iter().take(chs) {
                let s = c[i];
                sum_sq += s * s;
            }
            let mono_sq = sum_sq / chs as f32;
            self.rms_sq = rms_c * self.rms_sq + (1.0 - rms_c) * mono_sq;
            let level_db = gain_to_db(self.rms_sq.sqrt().max(1e-7));
            let want_db = if level_db > floor_db { (target_db - level_db).clamp(-range_db, range_db) } else { 0.0 };
            self.gain_db = ride_c * self.gain_db + (1.0 - ride_c) * want_db;
            let g = db_to_gain(self.gain_db) * self.out_sm.next();
            for c in io.iter_mut().take(chs) {
                c[i] = flush(c[i] * g);
            }
        }
    }
}
