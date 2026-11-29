//! Audio restoration, spectral sculpting, and studio hall reverb plugins.

use crate::biquad::{Biquad, Coeffs, FilterType};
use crate::params::{Params, lin, log, toggle};
use crate::util::{DelayLine, Smoother, flush, frames_in, ms_to_samples, sane_channels, sane_sr};
use crate::{Category, ParamInfo, Plugin, PluginInfo, Unit, db_to_gain};
use rustfft::{Fft, FftPlanner, num_complex::Complex};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

// ─── De-Click ─────────────────────────────────────────────────────────────────────────────────

static DECLICK_PARAMS: [ParamInfo; 3] = [
    lin("sensitivity", "Sensitivity", 0.0, 100.0, 55.0, Unit::Percent),
    lin("width", "Max Click Width", 1.0, 24.0, 8.0, Unit::None),
    lin("strength", "Strength", 0.0, 100.0, 85.0, Unit::Percent),
];

pub static DECLICK_INFO: PluginInfo = PluginInfo {
    id: "declick",
    name: "De-Click",
    short_name: "DClk",
    category: Category::Dynamics,
    params: &DECLICK_PARAMS,
    is_instrument: false,
    audiosuite: true,
};

pub struct DeClick {
    p: Params,
    sr: f32,
    hist: Vec<[f32; 4]>,
    env: Vec<f32>,
    hold: Vec<usize>,
    anchor: Vec<f32>,
    repair_db: f32,
}

impl DeClick {
    pub fn new() -> Self {
        Self {
            p: Params::new(&DECLICK_PARAMS),
            sr: 48_000.0,
            hist: Vec::new(),
            env: Vec::new(),
            hold: Vec::new(),
            anchor: Vec::new(),
            repair_db: 0.0,
        }
    }
}

impl Default for DeClick {
    fn default() -> Self {
        Self::new()
    }
}

impl Plugin for DeClick {
    fn info(&self) -> &'static PluginInfo {
        &DECLICK_INFO
    }

    fn prepare(&mut self, sample_rate: f32, _max_block: usize, channels: usize) {
        self.sr = sane_sr(sample_rate);
        let ch = sane_channels(channels);
        self.hist = vec![[0.0; 4]; ch];
        self.env = vec![1e-4; ch];
        self.hold = vec![0; ch];
        self.anchor = vec![0.0; ch];
        self.reset();
    }

    fn reset(&mut self) {
        for h in &mut self.hist {
            *h = [0.0; 4];
        }
        self.env.fill(1e-4);
        self.hold.fill(0);
        self.anchor.fill(0.0);
        self.repair_db = 0.0;
    }

    fn set_param(&mut self, id: &str, value: f32) -> bool {
        self.p.set(id, value).is_some()
    }

    fn param(&self, id: &str) -> Option<f32> {
        self.p.get(id)
    }

    fn gain_reduction_db(&self) -> f32 {
        self.repair_db
    }

    fn process(&mut self, io: &mut [Vec<f32>], frames: usize) {
        let chs = io.len().min(self.hist.len());
        let n = frames_in(io, frames, chs);
        if n == 0 || chs == 0 {
            return;
        }
        let sens = self.p.v(0) / 100.0;
        let max_w = (self.p.v(1).round() as usize).clamp(1, 24);
        let wet = self.p.v(2) / 100.0;
        let ratio_thr = 9.0 - sens * 6.5;
        let env_c = (-1.0 / ms_to_samples(15.0, self.sr).max(1.0)).exp();
        let mut repaired = 0usize;

        for c in 0..chs {
            let h = &mut self.hist[c];
            let buf = &mut io[c];
            for sample in buf.iter_mut().take(n) {
                let x = *sample;
                let d2 = (x - 2.0 * h[3] + h[2]).abs();
                self.env[c] = env_c * self.env[c] + (1.0 - env_c) * (x.abs() + 1e-5);
                if self.hold[c] > 0 {
                    let interp = 0.5 * (self.anchor[c] + x);
                    *sample = flush(x * (1.0 - wet) + interp * wet);
                    self.hold[c] -= 1;
                    repaired += 1;
                } else if d2 > self.env[c] * ratio_thr && d2 > 0.004 {
                    self.anchor[c] = h[3];
                    self.hold[c] = max_w.min(6);
                    let interp = 0.5 * (h[3] + h[2]);
                    *sample = flush(x * (1.0 - wet) + interp * wet);
                    repaired += 1;
                }
                h[0] = h[1];
                h[1] = h[2];
                h[2] = h[3];
                h[3] = x;
            }
        }
        self.repair_db = if repaired > 0 { 12.0 } else { self.repair_db * 0.85 };
    }
}

// ─── Spectral Sculptor (Surgical Frequency Cleaner / Isolator) ────────────────────────────────

static SPECTRAL_PARAMS: [ParamInfo; 5] = [
    log("freq", "Frequency", 20.0, 20000.0, 1000.0, Unit::Hz),
    log("q", "Precision (Q)", 0.5, 40.0, 8.0, Unit::None),
    lin("gain", "Attenuation", -48.0, 12.0, -18.0, Unit::Db),
    lin("harmonics", "Harmonics", 1.0, 5.0, 1.0, Unit::None),
    toggle("solo_band", "Solo Frequency", false),
];

pub static SPECTRAL_INFO: PluginInfo = PluginInfo {
    id: "spectral_sculptor",
    name: "Spectral Sculptor",
    short_name: "Spec",
    category: Category::Eq,
    params: &SPECTRAL_PARAMS,
    is_instrument: false,
    audiosuite: true,
};

const MAX_HARMONICS: usize = 5;

pub struct SpectralSculptor {
    p: Params,
    sr: f32,
    bands: Vec<[Biquad; MAX_HARMONICS]>,
    solo_filters: Vec<Biquad>,
}

impl SpectralSculptor {
    pub fn new() -> Self {
        Self { p: Params::new(&SPECTRAL_PARAMS), sr: 48_000.0, bands: Vec::new(), solo_filters: Vec::new() }
    }
}

impl Default for SpectralSculptor {
    fn default() -> Self {
        Self::new()
    }
}

impl Plugin for SpectralSculptor {
    fn info(&self) -> &'static PluginInfo {
        &SPECTRAL_INFO
    }

    fn prepare(&mut self, sample_rate: f32, _max_block: usize, channels: usize) {
        self.sr = sane_sr(sample_rate);
        let ch = sane_channels(channels);
        self.bands = vec![[Biquad::default(); MAX_HARMONICS]; ch];
        self.solo_filters = vec![Biquad::default(); ch];
        self.reset();
    }

    fn reset(&mut self) {
        for ch in &mut self.bands {
            for b in ch {
                b.reset();
            }
        }
        for b in &mut self.solo_filters {
            b.reset();
        }
    }

    fn set_param(&mut self, id: &str, value: f32) -> bool {
        self.p.set(id, value).is_some()
    }

    fn param(&self, id: &str) -> Option<f32> {
        self.p.get(id)
    }

    fn process(&mut self, io: &mut [Vec<f32>], frames: usize) {
        let chs = io.len().min(self.bands.len());
        let n = frames_in(io, frames, chs);
        if n == 0 || chs == 0 {
            return;
        }
        let base_f = self.p.v(0);
        let q = self.p.v(1);
        let gain_db = self.p.v(2);
        let harmonics = (self.p.v(3).round() as usize).clamp(1, MAX_HARMONICS);
        let solo = self.p.v(4) >= 0.5;

        if solo {
            let bp = Coeffs::design(FilterType::BandPass, base_f, q.min(20.0), 0.0, self.sr);
            for c in 0..chs {
                let filt = &mut self.solo_filters[c];
                filt.coeffs = bp;
                for s in io[c].iter_mut().take(n) {
                    *s = flush(filt.process_sample(*s));
                }
            }
            return;
        }

        let mut coeffs = [Coeffs::IDENTITY; MAX_HARMONICS];
        for (h_idx, slot) in coeffs.iter_mut().enumerate().take(harmonics) {
            let f = base_f * (h_idx + 1) as f32;
            if f < self.sr * 0.48 {
                let atten = if h_idx == 0 { gain_db } else { gain_db * (0.7f32).powi(h_idx as i32) };
                *slot = Coeffs::design(FilterType::Peak, f, q, atten, self.sr);
            }
        }
        for c in 0..chs {
            let ch_bands = &mut self.bands[c];
            for (h_idx, b) in ch_bands.iter_mut().enumerate().take(harmonics) {
                b.coeffs = coeffs[h_idx];
            }
            for s in io[c].iter_mut().take(n) {
                let mut x = *s;
                for b in ch_bands.iter_mut().take(harmonics) {
                    x = b.process_sample(x);
                }
                *s = flush(x);
            }
        }
    }
}

// ─── Studio Hall Reverb ───────────────────────────────────────────────────────────────────────

const HALL_LINES: usize = 8;
const ER_TAPS: [f32; 6] = [7.3, 13.1, 19.7, 27.4, 34.9, 43.2];
const HALL_DELAYS_MS: [f32; HALL_LINES] = [31.7, 37.3, 43.1, 49.9, 56.3, 63.7, 71.9, 79.3];

static HALL_PARAMS: [ParamInfo; 7] = [
    lin("mix", "Mix", 0.0, 100.0, 28.0, Unit::Percent),
    lin("pre_delay", "Pre-Delay", 0.0, 200.0, 22.0, Unit::Ms),
    log("decay", "Decay", 0.3, 20.0, 2.4, Unit::Seconds),
    lin("er_level", "Early Refl", 0.0, 100.0, 45.0, Unit::Percent),
    log("damping", "HF Damping", 1000.0, 20000.0, 6500.0, Unit::Hz),
    log("low_cut", "Low Cut", 20.0, 600.0, 90.0, Unit::Hz),
    lin("width", "Width", 0.0, 100.0, 100.0, Unit::Percent),
];

pub static HALL_INFO: PluginInfo = PluginInfo {
    id: "hall_reverb",
    name: "Studio Hall",
    short_name: "Hall",
    category: Category::Reverb,
    params: &HALL_PARAMS,
    is_instrument: false,
    audiosuite: true,
};

pub struct HallReverb {
    p: Params,
    sr: f32,
    pre: DelayLine,
    er: DelayLine,
    lines: Vec<DelayLine>,
    damp: [Biquad; HALL_LINES],
    hpf: [Biquad; 2],
    lfo_phase: f32,
    mix_sm: Smoother,
    er_sm: Smoother,
}

impl HallReverb {
    pub fn new() -> Self {
        let p = Params::new(&HALL_PARAMS);
        Self {
            mix_sm: Smoother::new(p.v(0) / 100.0),
            er_sm: Smoother::new(p.v(3) / 100.0),
            p,
            sr: 48_000.0,
            pre: DelayLine::default(),
            er: DelayLine::default(),
            lines: Vec::new(),
            damp: [Biquad::default(); HALL_LINES],
            hpf: [Biquad::default(); 2],
            lfo_phase: 0.0,
        }
    }
}

impl Default for HallReverb {
    fn default() -> Self {
        Self::new()
    }
}

impl Plugin for HallReverb {
    fn info(&self) -> &'static PluginInfo {
        &HALL_INFO
    }

    fn prepare(&mut self, sample_rate: f32, _max_block: usize, _channels: usize) {
        self.sr = sane_sr(sample_rate);
        self.pre.allocate((ms_to_samples(210.0, self.sr) as usize).max(32));
        self.er.allocate((ms_to_samples(55.0, self.sr) as usize).max(32));
        self.lines = HALL_DELAYS_MS
            .iter()
            .map(|&ms| {
                let mut d = DelayLine::default();
                d.allocate((ms_to_samples(ms * 1.4 + 4.0, self.sr) as usize).max(32));
                d
            })
            .collect();
        self.mix_sm.set_time(15.0, self.sr);
        self.er_sm.set_time(15.0, self.sr);
        self.reset();
    }

    fn reset(&mut self) {
        self.pre.clear();
        self.er.clear();
        for l in &mut self.lines {
            l.clear();
        }
        for d in &mut self.damp {
            d.reset();
        }
        for h in &mut self.hpf {
            h.reset();
        }
        self.lfo_phase = 0.0;
    }

    fn set_param(&mut self, id: &str, value: f32) -> bool {
        self.p.set(id, value).is_some()
    }

    fn param(&self, id: &str) -> Option<f32> {
        self.p.get(id)
    }

    fn tail_samples(&self) -> usize {
        ms_to_samples(self.p.v(2) * 1000.0, self.sr).max(0.0) as usize
    }

    fn process(&mut self, io: &mut [Vec<f32>], frames: usize) {
        let chs = io.len();
        let n = frames_in(io, frames, chs);
        if n == 0 || chs == 0 || self.lines.len() < HALL_LINES {
            return;
        }
        self.mix_sm.set(self.p.v(0) / 100.0);
        self.er_sm.set(self.p.v(3) / 100.0);
        let pre_samp = ms_to_samples(self.p.v(1), self.sr).max(0.0);
        let decay_s = self.p.v(2).max(0.2);
        let width = self.p.v(6) / 100.0;

        let lp_c = Coeffs::design(FilterType::LowPass1, self.p.v(4), 0.707, 0.0, self.sr);
        for d in &mut self.damp {
            d.coeffs = lp_c;
        }
        let hp_c = Coeffs::design(FilterType::HighPass, self.p.v(5), 0.707, 0.0, self.sr);
        for h in &mut self.hpf {
            h.coeffs = hp_c;
        }

        let mut line_gains = [0.0f32; HALL_LINES];
        for (i, &ms) in HALL_DELAYS_MS.iter().enumerate() {
            let t = ms / 1000.0;
            line_gains[i] = (-3.0 * t / decay_s).exp().min(0.99);
        }
        let er_delays: [f32; 6] = ER_TAPS.map(|ms| ms_to_samples(ms, self.sr));
        let lfo_inc = std::f32::consts::TAU * 0.65 / self.sr;
        let mod_depth = ms_to_samples(0.35, self.sr);

        for i in 0..n {
            let mix = self.mix_sm.next();
            let er_lvl = self.er_sm.next();
            let in_l = io[0][i];
            let in_r = if chs > 1 { io[1][i] } else { in_l };
            let mono = 0.5 * (in_l + in_r);

            self.pre.push(mono);
            let pre_out = if pre_samp >= 1.0 { self.pre.read(pre_samp) } else { mono };
            self.er.push(pre_out);

            let er_l = 0.30 * self.er.read(er_delays[0]) + 0.24 * self.er.read(er_delays[2]) + 0.18 * self.er.read(er_delays[4]);
            let er_r = 0.28 * self.er.read(er_delays[1]) + 0.22 * self.er.read(er_delays[3]) + 0.16 * self.er.read(er_delays[5]);

            let mut taps = [0.0f32; HALL_LINES];
            for (k, &ms) in HALL_DELAYS_MS.iter().enumerate() {
                let lfo = (self.lfo_phase + k as f32 * 0.78).sin() * mod_depth;
                let d = (ms_to_samples(ms, self.sr) + lfo).max(1.0);
                taps[k] = self.damp[k].process_sample(self.lines[k].read(d)) * line_gains[k];
            }
            self.lfo_phase = (self.lfo_phase + lfo_inc) % std::f32::consts::TAU;

            let sum_all: f32 = taps.iter().sum();
            let fb_scale = 0.25;
            for k in 0..HALL_LINES {
                let fb = sum_all * fb_scale - taps[k];
                self.lines[k].push(flush(pre_out * 0.25 + fb));
            }

            let tail_l = self.hpf[0].process_sample(0.35 * (taps[0] + taps[2] - taps[4] + taps[6]));
            let tail_r = self.hpf[1].process_sample(0.35 * (taps[1] - taps[3] + taps[5] + taps[7]));

            let wet_l = tail_l + er_l * er_lvl;
            let wet_r = tail_r + er_r * er_lvl;
            let mid = 0.5 * (wet_l + wet_r);
            let side = 0.5 * (wet_l - wet_r) * width;
            let out_l = mid + side;
            let out_r = mid - side;

            if chs == 1 {
                io[0][i] = flush(in_l * (1.0 - mix) + mid * mix);
            } else {
                io[0][i] = flush(in_l * (1.0 - mix) + out_l * mix);
                io[1][i] = flush(in_r * (1.0 - mix) + out_r * mix);
                for c in io.iter_mut().take(chs).skip(2) {
                    c[i] = flush(c[i] * (1.0 - mix) + mid * mix);
                }
            }
        }
    }
}

// ─── Mouth De-Click ───────────────────────────────────────────────────────────────────────────

static MOUTH_DECLICK_PARAMS: [ParamInfo; 3] = [
    lin("sensitivity", "Sensitivity", 0.0, 100.0, 60.0, Unit::Percent),
    log("freq", "Frequency Focus", 1000.0, 8000.0, 2500.0, Unit::Hz),
    lin("strength", "Strength", 0.0, 100.0, 85.0, Unit::Percent),
];

pub static MOUTH_DECLICK_INFO: PluginInfo = PluginInfo {
    id: "mouth_declick",
    name: "Mouth De-Click",
    short_name: "MClk",
    category: Category::Dynamics,
    params: &MOUTH_DECLICK_PARAMS,
    is_instrument: false,
    audiosuite: true,
};

pub struct MouthDeClick {
    p: Params,
    sr: f32,
    sc_hpf: Vec<Biquad>,
    hist: Vec<[f32; 4]>,
    env: Vec<f32>,
    hold: Vec<usize>,
    anchor: Vec<f32>,
    repair_db: f32,
}

impl MouthDeClick {
    pub fn new() -> Self {
        Self {
            p: Params::new(&MOUTH_DECLICK_PARAMS),
            sr: 48_000.0,
            sc_hpf: Vec::new(),
            hist: Vec::new(),
            env: Vec::new(),
            hold: Vec::new(),
            anchor: Vec::new(),
            repair_db: 0.0,
        }
    }
}

impl Default for MouthDeClick {
    fn default() -> Self {
        Self::new()
    }
}

impl Plugin for MouthDeClick {
    fn info(&self) -> &'static PluginInfo {
        &MOUTH_DECLICK_INFO
    }

    fn prepare(&mut self, sample_rate: f32, _max_block: usize, channels: usize) {
        self.sr = sane_sr(sample_rate);
        let ch = sane_channels(channels);
        self.sc_hpf = vec![Biquad::default(); ch];
        self.hist = vec![[0.0; 4]; ch];
        self.env = vec![1e-4; ch];
        self.hold = vec![0; ch];
        self.anchor = vec![0.0; ch];
        self.reset();
    }

    fn reset(&mut self) {
        for b in &mut self.sc_hpf {
            b.reset();
        }
        for h in &mut self.hist {
            *h = [0.0; 4];
        }
        self.env.fill(1e-4);
        self.hold.fill(0);
        self.anchor.fill(0.0);
        self.repair_db = 0.0;
    }

    fn set_param(&mut self, id: &str, value: f32) -> bool {
        self.p.set(id, value).is_some()
    }

    fn param(&self, id: &str) -> Option<f32> {
        self.p.get(id)
    }

    fn gain_reduction_db(&self) -> f32 {
        self.repair_db
    }

    fn process(&mut self, io: &mut [Vec<f32>], frames: usize) {
        let chs = io.len().min(self.hist.len());
        let n = frames_in(io, frames, chs);
        if n == 0 || chs == 0 {
            return;
        }
        let sens = self.p.v(0) / 100.0;
        let focus = self.p.v(1);
        let wet = self.p.v(2) / 100.0;
        let hp_c = Coeffs::design(FilterType::HighPass, focus, 0.9, 0.0, self.sr);
        let thr_ratio = 6.5 - sens * 4.5;
        let env_c = (-1.0 / ms_to_samples(18.0, self.sr).max(1.0)).exp();
        let mut repaired = 0usize;

        for c in 0..chs {
            self.sc_hpf[c].coeffs = hp_c;
            let h = &mut self.hist[c];
            for sample in io[c].iter_mut().take(n) {
                let x = *sample;
                let sc = self.sc_hpf[c].process_sample(x);
                self.env[c] = env_c * self.env[c] + (1.0 - env_c) * (sc.abs() + 1e-5);
                if self.hold[c] > 0 {
                    let interp = 0.5 * (self.anchor[c] + x);
                    *sample = flush(x * (1.0 - wet) + interp * wet);
                    self.hold[c] -= 1;
                    repaired += 1;
                } else if sc.abs() > self.env[c] * thr_ratio && sc.abs() > 0.0025 {
                    self.anchor[c] = h[3];
                    self.hold[c] = 8;
                    let interp = 0.5 * (h[3] + h[2]);
                    *sample = flush(x * (1.0 - wet) + interp * wet);
                    repaired += 1;
                }
                h[0] = h[1];
                h[1] = h[2];
                h[2] = h[3];
                h[3] = x;
            }
        }
        self.repair_db = if repaired > 0 { 10.0 } else { self.repair_db * 0.85 };
    }
}

// ─── Spectral De-Noise (Learn Noise Profile + STFT Overlap-Add) ───────────────────────────────

const DENOISE_FFT: usize = 1024;
const DENOISE_HOP: usize = 256;
const DENOISE_BINS: usize = DENOISE_FFT / 2 + 1;

static NOISE_PROFILE: OnceLock<Mutex<Vec<f32>>> = OnceLock::new();

fn profile_lock() -> &'static Mutex<Vec<f32>> {
    NOISE_PROFILE.get_or_init(|| Mutex::new(Vec::new()))
}

/// Analyze a mono audio excerpt (e.g. 2–30s of background noise) and store its average FFT
/// magnitude profile for [`SpectralDeNoise`]. Returns `(frames_analyzed, peak_db)`.
pub fn learn_noise_profile(samples: &[f32]) -> usize {
    if samples.len() < DENOISE_FFT {
        return 0;
    }
    let mut planner = FftPlanner::<f32>::new();
    let fft = planner.plan_fft_forward(DENOISE_FFT);
    let win: Vec<f32> = (0..DENOISE_FFT).map(|i| 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / DENOISE_FFT as f32).cos()).collect();
    let mut acc = vec![0.0f64; DENOISE_BINS];
    let mut buf = vec![Complex::new(0.0f32, 0.0); DENOISE_FFT];
    let mut count = 0usize;
    let mut pos = 0usize;
    while pos + DENOISE_FFT <= samples.len() {
        for i in 0..DENOISE_FFT {
            let x = samples[pos + i];
            buf[i] = Complex::new(if x.is_finite() { x * win[i] } else { 0.0 }, 0.0);
        }
        fft.process(&mut buf);
        for (k, c) in buf.iter().take(DENOISE_BINS).enumerate() {
            acc[k] += f64::from(c.norm());
        }
        count += 1;
        pos += DENOISE_HOP;
    }
    if count > 0 {
        let profile: Vec<f32> = acc.into_iter().map(|sum| (sum / count as f64) as f32).collect();
        *profile_lock().lock().unwrap_or_else(PoisonError::into_inner) = profile;
    }
    count
}

/// Current learned noise profile bin magnitudes (empty if none learned yet).
pub fn noise_profile_snapshot() -> Vec<f32> {
    profile_lock().lock().unwrap_or_else(PoisonError::into_inner).clone()
}

static DENOISE_PARAMS: [ParamInfo; 4] = [
    lin("threshold", "Threshold", -12.0, 24.0, 3.0, Unit::Db),
    lin("reduction", "Reduction", 0.0, 36.0, 16.0, Unit::Db),
    lin("smoothing", "Smoothing", 0.0, 100.0, 45.0, Unit::Percent),
    toggle("diff_only", "Output Noise Only", false),
];

pub static DENOISE_INFO: PluginInfo = PluginInfo {
    id: "spectral_denoise",
    name: "Spectral De-Noise",
    short_name: "DeNs",
    category: Category::Dynamics,
    params: &DENOISE_PARAMS,
    is_instrument: false,
    audiosuite: true,
};

struct DenoiseChannel {
    in_ring: Vec<f32>,
    out_ring: Vec<f32>,
    in_pos: usize,
    out_pos: usize,
    hop_fill: usize,
    prev_gains: Vec<f32>,
}

impl DenoiseChannel {
    fn new() -> Self {
        Self {
            in_ring: vec![0.0; DENOISE_FFT],
            out_ring: vec![0.0; DENOISE_FFT * 2],
            in_pos: 0,
            out_pos: 0,
            hop_fill: 0,
            prev_gains: vec![1.0; DENOISE_BINS],
        }
    }

    fn reset(&mut self) {
        self.in_ring.fill(0.0);
        self.out_ring.fill(0.0);
        self.in_pos = 0;
        self.out_pos = 0;
        self.hop_fill = 0;
        self.prev_gains.fill(1.0);
    }
}

pub struct SpectralDeNoise {
    p: Params,
    sr: f32,
    fwd: Arc<dyn Fft<f32>>,
    inv: Arc<dyn Fft<f32>>,
    win: Vec<f32>,
    scratch: Vec<Complex<f32>>,
    gains: Vec<f32>,
    chans: Vec<DenoiseChannel>,
    profile_cache: Vec<f32>,
    gr_db: f32,
}

impl SpectralDeNoise {
    pub fn new() -> Self {
        let mut planner = FftPlanner::<f32>::new();
        let fwd = planner.plan_fft_forward(DENOISE_FFT);
        let inv = planner.plan_fft_inverse(DENOISE_FFT);
        let win: Vec<f32> = (0..DENOISE_FFT).map(|i| 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / DENOISE_FFT as f32).cos()).collect();
        Self {
            p: Params::new(&DENOISE_PARAMS),
            sr: 48_000.0,
            fwd,
            inv,
            win,
            scratch: vec![Complex::new(0.0, 0.0); DENOISE_FFT],
            gains: vec![1.0; DENOISE_BINS],
            chans: Vec::new(),
            profile_cache: Vec::new(),
            gr_db: 0.0,
        }
    }
}

impl Default for SpectralDeNoise {
    fn default() -> Self {
        Self::new()
    }
}

impl Plugin for SpectralDeNoise {
    fn info(&self) -> &'static PluginInfo {
        &DENOISE_INFO
    }

    fn prepare(&mut self, sample_rate: f32, _max_block: usize, channels: usize) {
        self.sr = sane_sr(sample_rate);
        let ch = sane_channels(channels);
        self.chans = (0..ch).map(|_| DenoiseChannel::new()).collect();
        self.profile_cache = noise_profile_snapshot();
        self.reset();
    }

    fn reset(&mut self) {
        for c in &mut self.chans {
            c.reset();
        }
        self.profile_cache = noise_profile_snapshot();
        self.gr_db = 0.0;
    }

    fn set_param(&mut self, id: &str, value: f32) -> bool {
        self.p.set(id, value).is_some()
    }

    fn param(&self, id: &str) -> Option<f32> {
        self.p.get(id)
    }

    fn latency(&self) -> usize {
        DENOISE_FFT
    }

    fn gain_reduction_db(&self) -> f32 {
        self.gr_db
    }

    fn process(&mut self, io: &mut [Vec<f32>], frames: usize) {
        let chs = io.len().min(self.chans.len());
        let n = frames_in(io, frames, chs);
        if n == 0 || chs == 0 {
            return;
        }
        if let Ok(guard) = profile_lock().try_lock()
            && guard.len() == DENOISE_BINS
        {
            self.profile_cache.clone_from(&guard);
        }
        let thr_mul = db_to_gain(self.p.v(0));
        let floor_g = db_to_gain(-self.p.v(1));
        let smooth = (self.p.v(2) / 100.0).clamp(0.0, 0.95);
        let diff_only = self.p.v(3) >= 0.5;
        let has_prof = self.profile_cache.len() == DENOISE_BINS;
        let norm_scale = 2.0 / (3.0 * DENOISE_FFT as f32);
        let out_mask = self.chans[0].out_ring.len() - 1;
        let mut avg_atten = 0.0f32;
        let mut hops = 0usize;

        for c in 0..chs {
            let ch = &mut self.chans[c];
            let buf = &mut io[c];
            for sample in buf.iter_mut().take(n) {
                let x = *sample;
                ch.in_ring[ch.in_pos] = x;
                ch.in_pos = (ch.in_pos + 1) & (DENOISE_FFT - 1);
                ch.hop_fill += 1;

                let y = ch.out_ring[ch.out_pos];
                ch.out_ring[ch.out_pos] = 0.0;
                ch.out_pos = (ch.out_pos + 1) & out_mask;
                *sample = flush(y);

                if ch.hop_fill >= DENOISE_HOP {
                    ch.hop_fill = 0;
                    for i in 0..DENOISE_FFT {
                        let idx = (ch.in_pos + i) & (DENOISE_FFT - 1);
                        self.scratch[i] = Complex::new(ch.in_ring[idx] * self.win[i], 0.0);
                    }
                    self.fwd.process(&mut self.scratch);

                    if has_prof {
                        for k in 0..DENOISE_BINS {
                            let mag = self.scratch[k].norm().max(1e-9);
                            let noise = self.profile_cache[k] * thr_mul;
                            let ratio = (noise / mag).min(1.0);
                            let raw_g = (1.0 - ratio * ratio).max(floor_g);
                            let g = ch.prev_gains[k] * (smooth * 0.7) + raw_g * (1.0 - smooth * 0.7);
                            ch.prev_gains[k] = g;
                            self.gains[k] = if diff_only { 1.0 - g } else { g };
                        }
                        // Frequency-bin smoothing to reduce musical noise.
                        for k in 1..DENOISE_BINS - 1 {
                            let sg = 0.2 * self.gains[k - 1] + 0.6 * self.gains[k] + 0.2 * self.gains[k + 1];
                            let g = self.gains[k] * (1.0 - smooth * 0.5) + sg * (smooth * 0.5);
                            self.scratch[k] *= g;
                            self.scratch[DENOISE_FFT - k] *= g;
                        }
                        self.scratch[0] *= self.gains[0];
                        self.scratch[DENOISE_BINS - 1] *= self.gains[DENOISE_BINS - 1];
                        avg_atten += 1.0 - self.gains[DENOISE_BINS / 8];
                        hops += 1;
                    }

                    self.inv.process(&mut self.scratch);
                    for i in 0..DENOISE_FFT {
                        let oidx = (ch.out_pos + i) & out_mask;
                        ch.out_ring[oidx] += self.scratch[i].re * self.win[i] * norm_scale;
                    }
                }
            }
        }
        if hops > 0 {
            self.gr_db = ((avg_atten / hops as f32) * self.p.v(1)).clamp(0.0, 36.0);
        }
    }
}
