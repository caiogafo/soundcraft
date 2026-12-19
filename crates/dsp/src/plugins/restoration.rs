//! Audio restoration, spectral sculpting, and studio hall reverb plugins.

use crate::biquad::{Biquad, Biquad64, Coeffs, Coeffs64, FilterType};
use crate::params::{Params, lin, log, toggle};
use crate::util::{DelayLine, Smoother, flush, frames_in, ms_to_samples, sane_channels, sane_sr, time_coef};
use crate::{Category, ParamInfo, Plugin, PluginInfo, Unit, db_to_gain, gain_to_db};
use rustfft::{Fft, FftPlanner, num_complex::Complex};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

/// Cubic Hermite interpolation bridging `(y_m1, y0)` before a click and `(y1, y2)` after it.
#[inline]
fn hermite_bridge(y_m1: f32, y0: f32, y1: f32, y2: f32, t: f32) -> f32 {
    let m0 = (y0 - y_m1).clamp(-0.5, 0.5);
    let m1 = (y2 - y1).clamp(-0.5, 0.5);
    let t2 = t * t;
    let t3 = t2 * t;
    let h00 = 2.0 * t3 - 3.0 * t2 + 1.0;
    let h10 = t3 - 2.0 * t2 + t;
    let h01 = -2.0 * t3 + 3.0 * t2;
    let h11 = t3 - t2;
    h00 * y0 + h10 * m0 + h01 * y1 + h11 * m1
}

// ─── De-Click (Lookahead Click-Span Detector + Cubic Hermite Interpolation) ───────────────────

const DECLICK_LA: usize = 32;
const DECLICK_BUF: usize = 64; // power of two > DECLICK_LA + 4

static DECLICK_PARAMS: [ParamInfo; 4] = [
    lin("sensitivity", "Sensitivity", 0.0, 100.0, 55.0, Unit::Percent),
    lin("width", "Max Click Width", 1.0, 24.0, 8.0, Unit::None),
    lin("strength", "Strength", 0.0, 100.0, 85.0, Unit::Percent),
    toggle("click_only", "Output Clicks Only", false),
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

struct DeClickChan {
    ring: [f32; DECLICK_BUF],
    write: usize,
    env: f32,
    prev1: f32,
    prev2: f32,
    span_len: usize,
    span_pos: usize,
    bridge: [f32; 4],
}

impl DeClickChan {
    fn new() -> Self {
        Self { ring: [0.0; DECLICK_BUF], write: 0, env: 1e-4, prev1: 0.0, prev2: 0.0, span_len: 0, span_pos: 0, bridge: [0.0; 4] }
    }

    fn reset(&mut self) {
        self.ring.fill(0.0);
        self.write = 0;
        self.env = 1e-4;
        self.prev1 = 0.0;
        self.prev2 = 0.0;
        self.span_len = 0;
        self.span_pos = 0;
        self.bridge = [0.0; 4];
    }

    #[inline]
    fn peek(&self, base: usize, offset: usize) -> f32 {
        self.ring[(base + offset) & (DECLICK_BUF - 1)]
    }
}

pub struct DeClick {
    p: Params,
    sr: f32,
    chans: Vec<DeClickChan>,
    repair_db: f32,
}

impl DeClick {
    pub fn new() -> Self {
        Self { p: Params::new(&DECLICK_PARAMS), sr: 48_000.0, chans: Vec::new(), repair_db: 0.0 }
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
        self.chans = (0..ch).map(|_| DeClickChan::new()).collect();
        self.reset();
    }

    fn reset(&mut self) {
        for c in &mut self.chans {
            c.reset();
        }
        self.repair_db = 0.0;
    }

    fn set_param(&mut self, id: &str, value: f32) -> bool {
        self.p.set(id, value).is_some()
    }

    fn param(&self, id: &str) -> Option<f32> {
        self.p.get(id)
    }

    fn latency(&self) -> usize {
        DECLICK_LA
    }

    fn gain_reduction_db(&self) -> f32 {
        self.repair_db
    }

    fn process(&mut self, io: &mut [Vec<f32>], frames: usize) {
        let chs = io.len().min(self.chans.len());
        let n = frames_in(io, frames, chs);
        if n == 0 || chs == 0 {
            return;
        }
        let sens = self.p.v(0) / 100.0;
        let max_w = (self.p.v(1).round() as usize).clamp(1, 24);
        let wet = self.p.v(2) / 100.0;
        let click_only = self.p.v(3) >= 0.5;
        let ratio_thr = 9.5 - sens * 6.8;
        let env_c = time_coef(18.0, self.sr);
        let mut repaired = 0usize;

        for c in 0..chs {
            let st = &mut self.chans[c];
            for sample in io[c].iter_mut().take(n) {
                let raw = *sample;
                st.ring[st.write] = if raw.is_finite() { raw } else { 0.0 };
                let read = st.write.wrapping_sub(DECLICK_LA) & (DECLICK_BUF - 1);
                st.write = (st.write + 1) & (DECLICK_BUF - 1);

                let x = st.ring[read];
                let d2 = (x - 2.0 * st.prev1 + st.prev2).abs();
                st.env = env_c * st.env + (1.0 - env_c) * (x.abs() + 1e-5);

                let out = if st.span_len > 0 {
                    st.span_pos += 1;
                    let t = st.span_pos as f32 / (st.span_len + 1) as f32;
                    let interp = hermite_bridge(st.bridge[0], st.bridge[1], st.bridge[2], st.bridge[3], t);
                    if st.span_pos >= st.span_len {
                        st.span_len = 0;
                    }
                    repaired += 1;
                    x * (1.0 - wet) + interp * wet
                } else if d2 > st.env * ratio_thr && d2 > 0.0035 {
                    // Scan the full max_w lookahead window to find the true end of the click
                    // (handles both sharp impulses and flat-topped / multi-sample burst clicks).
                    let mut span = 1usize;
                    let calm_thr = st.env * (ratio_thr * 0.45);
                    let slope = (st.prev1 - st.prev2).clamp(-0.25, 0.25);
                    let dev_thr = st.env * (ratio_thr * 0.55);
                    for k in 1..max_w {
                        let a = st.peek(read, k);
                        let b = st.peek(read, k + 1);
                        let c2 = st.peek(read, k + 2);
                        let local_d2 = (c2 - 2.0 * b + a).abs();
                        let pred = st.prev1 + slope * (k as f32);
                        if local_d2 > calm_thr || (a - pred).abs() > dev_thr {
                            span = (k + 1).min(max_w);
                        }
                    }
                    let y1 = st.peek(read, span);
                    let y2 = st.peek(read, span + 1);
                    st.bridge = [st.prev2, st.prev1, y1, y2];
                    st.span_len = span;
                    st.span_pos = 1;
                    let t = 1.0 / (span + 1) as f32;
                    let interp = hermite_bridge(st.bridge[0], st.bridge[1], st.bridge[2], st.bridge[3], t);
                    if span == 1 {
                        st.span_len = 0;
                    }
                    repaired += 1;
                    x * (1.0 - wet) + interp * wet
                } else {
                    x
                };

                // Feed the repaired clean signal back into history so we never re-trigger on a click.
                st.prev2 = st.prev1;
                st.prev1 = flush(out);
                *sample = flush(if click_only { x - out } else { out });
            }
        }
        self.repair_db = if repaired > 0 { 12.0 } else { self.repair_db * 0.85 };
    }
}

// ─── Spectral Sculptor (Double-Precision Surgical Frequency Cleaner / Isolator) ───────────────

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
    bands: Vec<[Biquad64; MAX_HARMONICS]>,
    solo_filters: Vec<Biquad64>,
    freq_sm: Smoother,
    q_sm: Smoother,
    gain_sm: Smoother,
}

impl SpectralSculptor {
    pub fn new() -> Self {
        let p = Params::new(&SPECTRAL_PARAMS);
        Self {
            freq_sm: Smoother::new(p.v(0)),
            q_sm: Smoother::new(p.v(1)),
            gain_sm: Smoother::new(p.v(2)),
            p,
            sr: 48_000.0,
            bands: Vec::new(),
            solo_filters: Vec::new(),
        }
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
        self.bands = vec![[Biquad64::default(); MAX_HARMONICS]; ch];
        self.solo_filters = vec![Biquad64::default(); ch];
        self.freq_sm.set_time(20.0, self.sr);
        self.q_sm.set_time(20.0, self.sr);
        self.gain_sm.set_time(20.0, self.sr);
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
        self.freq_sm.set(self.p.v(0));
        self.q_sm.set(self.p.v(1));
        self.gain_sm.set(self.p.v(2));
        self.freq_sm.snap();
        self.q_sm.snap();
        self.gain_sm.snap();
    }

    fn set_param(&mut self, id: &str, value: f32) -> bool {
        self.p.set(id, value).is_some()
    }

    fn param(&self, id: &str) -> Option<f32> {
        self.p.get(id)
    }

    fn process(&mut self, io: &mut [Vec<f32>], frames: usize) {
        const CHUNK: usize = 32;
        let chs = io.len().min(self.bands.len());
        let n = frames_in(io, frames, chs);
        if n == 0 || chs == 0 {
            return;
        }
        self.freq_sm.set(self.p.v(0));
        self.q_sm.set(self.p.v(1));
        self.gain_sm.set(self.p.v(2));
        let harmonics = (self.p.v(3).round() as usize).clamp(1, MAX_HARMONICS);
        let solo = self.p.v(4) >= 0.5;

        let mut pos = 0usize;
        while pos < n {
            let len = CHUNK.min(n - pos);
            let base_f = self.freq_sm.advance(len);
            let q = self.q_sm.advance(len);
            let gain_db = self.gain_sm.advance(len);
            if solo {
                let bp = Coeffs64::design(FilterType::BandPass, base_f, q.min(20.0), 0.0, self.sr);
                for c in 0..chs {
                    let filt = &mut self.solo_filters[c];
                    filt.coeffs = bp;
                    for s in io[c].iter_mut().skip(pos).take(len) {
                        *s = filt.process_sample(*s);
                    }
                }
            } else {
                let mut coeffs = [Coeffs64::IDENTITY; MAX_HARMONICS];
                for (h_idx, slot) in coeffs.iter_mut().enumerate().take(harmonics) {
                    let f = base_f * (h_idx + 1) as f32;
                    if f < self.sr * 0.48 {
                        let atten = if h_idx == 0 { gain_db } else { gain_db * (0.7f32).powi(h_idx as i32) };
                        *slot = Coeffs64::design(FilterType::Peak, f, q, atten, self.sr);
                    }
                }
                for c in 0..chs {
                    let ch_bands = &mut self.bands[c];
                    for (h_idx, b) in ch_bands.iter_mut().enumerate().take(harmonics) {
                        b.coeffs = coeffs[h_idx];
                    }
                    for s in io[c].iter_mut().skip(pos).take(len) {
                        let mut x = *s;
                        for b in ch_bands.iter_mut().take(harmonics) {
                            x = b.process_sample(x);
                        }
                        *s = flush(x);
                    }
                }
            }
            pos += len;
        }
    }
}

// ─── Studio Hall Reverb (Stereo Input Diffusion + Exact-RT60 8-Line Householder FDN) ──────────

const HALL_LINES: usize = 8;
const ER_TAPS: [f32; 6] = [7.3, 13.1, 19.7, 27.4, 34.9, 43.2];
const HALL_DELAYS_MS: [f32; HALL_LINES] = [31.7, 37.3, 43.1, 49.9, 56.3, 63.7, 71.9, 79.3];
const HALL_DIFF_MS: [f32; 4] = [4.1, 6.7, 10.3, 14.9];

#[derive(Clone, Default)]
struct HallAllpass {
    buf: Vec<f32>,
    pos: usize,
}

impl HallAllpass {
    fn allocate(&mut self, len: usize) {
        self.buf = vec![0.0; len.max(1)];
        self.pos = 0;
    }

    fn clear(&mut self) {
        self.buf.fill(0.0);
        self.pos = 0;
    }

    #[inline]
    fn process(&mut self, x: f32, g: f32) -> f32 {
        let Some(slot) = self.buf.get_mut(self.pos) else { return x };
        let d = *slot;
        let v = flush(x + g * d);
        *slot = v;
        self.pos += 1;
        if self.pos >= self.buf.len() {
            self.pos = 0;
        }
        flush(d - g * v)
    }
}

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
    pre: [DelayLine; 2],
    diff: [[HallAllpass; 4]; 2],
    er: [DelayLine; 2],
    lines: Vec<DelayLine>,
    damp: [Biquad; HALL_LINES],
    hpf: [Biquad; 2],
    lfo_phase: f32,
    mix_sm: Smoother,
    er_sm: Smoother,
    pre_sm: Smoother,
    width_sm: Smoother,
}

impl HallReverb {
    pub fn new() -> Self {
        let p = Params::new(&HALL_PARAMS);
        Self {
            mix_sm: Smoother::new(p.v(0) / 100.0),
            pre_sm: Smoother::new(p.v(1)),
            er_sm: Smoother::new(p.v(3) / 100.0),
            width_sm: Smoother::new(p.v(6) / 100.0),
            p,
            sr: 48_000.0,
            pre: [DelayLine::default(), DelayLine::default()],
            diff: [std::array::from_fn(|_| HallAllpass::default()), std::array::from_fn(|_| HallAllpass::default())],
            er: [DelayLine::default(), DelayLine::default()],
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
        let pre_len = (ms_to_samples(210.0, self.sr) as usize).max(32);
        let er_len = (ms_to_samples(55.0, self.sr) as usize).max(32);
        for side in 0..2 {
            self.pre[side].allocate(pre_len);
            self.er[side].allocate(er_len);
            let spread = if side == 0 { 1.0 } else { 1.073 };
            for (ap, ms) in self.diff[side].iter_mut().zip(HALL_DIFF_MS) {
                ap.allocate((ms_to_samples(ms * spread, self.sr) as usize).max(8));
            }
        }
        self.lines = HALL_DELAYS_MS
            .iter()
            .map(|&ms| {
                let mut d = DelayLine::default();
                d.allocate((ms_to_samples(ms * 1.4 + 6.0, self.sr) as usize).max(32));
                d
            })
            .collect();
        self.mix_sm.set_time(20.0, self.sr);
        self.er_sm.set_time(20.0, self.sr);
        self.pre_sm.set_time(80.0, self.sr);
        self.width_sm.set_time(20.0, self.sr);
        self.reset();
    }

    fn reset(&mut self) {
        for side in 0..2 {
            self.pre[side].clear();
            self.er[side].clear();
            for ap in &mut self.diff[side] {
                ap.clear();
            }
        }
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
        self.mix_sm.snap();
        self.er_sm.snap();
        self.pre_sm.snap();
        self.width_sm.snap();
    }

    fn set_param(&mut self, id: &str, value: f32) -> bool {
        self.p.set(id, value).is_some()
    }

    fn param(&self, id: &str) -> Option<f32> {
        self.p.get(id)
    }

    fn tail_samples(&self) -> usize {
        ms_to_samples(self.p.v(2) * 1200.0 + self.p.v(1) + 100.0, self.sr).max(0.0) as usize
    }

    fn process(&mut self, io: &mut [Vec<f32>], frames: usize) {
        let chs = io.len();
        let n = frames_in(io, frames, chs);
        if n == 0 || chs == 0 || self.lines.len() < HALL_LINES {
            return;
        }
        self.mix_sm.set(self.p.v(0) / 100.0);
        self.pre_sm.set(self.p.v(1));
        self.er_sm.set(self.p.v(3) / 100.0);
        self.width_sm.set(self.p.v(6) / 100.0);
        let decay_s = self.p.v(2).max(0.2);

        let lp_c = Coeffs::design(FilterType::LowPass1, self.p.v(4), 0.707, 0.0, self.sr);
        for d in &mut self.damp {
            d.coeffs = lp_c;
        }
        let hp_c = Coeffs::design(FilterType::HighPass, self.p.v(5), 0.707, 0.0, self.sr);
        for h in &mut self.hpf {
            h.coeffs = hp_c;
        }

        // Exact RT60 formula: 10^(-3 * t / RT60) reaches -60 dB at t = decay_s.
        let mut line_gains = [0.0f32; HALL_LINES];
        for (i, &ms) in HALL_DELAYS_MS.iter().enumerate() {
            let t = ms / 1000.0;
            line_gains[i] = 10f32.powf(-3.0 * t / decay_s).min(0.995);
        }
        let er_delays: [f32; 6] = ER_TAPS.map(|ms| ms_to_samples(ms, self.sr));
        let lfo_inc = std::f32::consts::TAU * 0.65 / self.sr;
        let mod_depth = ms_to_samples(0.45, self.sr);
        let base_delays: [f32; HALL_LINES] = HALL_DELAYS_MS.map(|ms| ms_to_samples(ms, self.sr));

        #[allow(clippy::needless_range_loop)]
        for i in 0..n {
            let mix = self.mix_sm.next();
            let er_lvl = self.er_sm.next();
            let pre_samp = ms_to_samples(self.pre_sm.next(), self.sr);
            let width = self.width_sm.next();

            let raw_l = io[0][i];
            let in_l = if raw_l.is_finite() { raw_l } else { 0.0 };
            let raw_r = if chs > 1 { io[1][i] } else { in_l };
            let in_r = if raw_r.is_finite() { raw_r } else { 0.0 };

            let mut pre_lr = [in_l, in_r];
            for (side, s) in pre_lr.iter_mut().enumerate() {
                self.pre[side].push(*s);
                let delayed = if pre_samp >= 1.0 { self.pre[side].read(pre_samp) } else { *s };
                self.er[side].push(delayed);
                let mut diff_v = delayed;
                for ap in &mut self.diff[side] {
                    diff_v = ap.process(diff_v, 0.58);
                }
                *s = diff_v;
            }

            // Stereo early reflections with natural cross-wall bleed.
            let er_l = 0.30 * self.er[0].read(er_delays[0]) + 0.22 * self.er[0].read(er_delays[2]) + 0.16 * self.er[1].read(er_delays[4]);
            let er_r = 0.28 * self.er[1].read(er_delays[1]) + 0.22 * self.er[1].read(er_delays[3]) + 0.16 * self.er[0].read(er_delays[5]);

            let mut taps = [0.0f32; HALL_LINES];
            for k in 0..HALL_LINES {
                let lfo = (self.lfo_phase + k as f32 * std::f32::consts::FRAC_PI_4).sin() * mod_depth;
                let d = (base_delays[k] + lfo).max(2.0);
                taps[k] = self.damp[k].process_sample(self.lines[k].read_cubic(d)) * line_gains[k];
            }
            self.lfo_phase = (self.lfo_phase + lfo_inc) % std::f32::consts::TAU;

            let sum_all: f32 = taps.iter().sum();
            let fb_scale = 0.25;
            for (k, &tap) in taps.iter().enumerate() {
                let inj = if k % 2 == 0 { pre_lr[0] } else { pre_lr[1] };
                let fb = sum_all * fb_scale - tap;
                self.lines[k].push(flush(inj * 0.28 + fb));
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
                    let dry = if c[i].is_finite() { c[i] } else { 0.0 };
                    c[i] = flush(dry * (1.0 - mix) + mid * mix);
                }
            }
        }
    }
}

// ─── Mouth De-Click (Split-Band Lookahead Saliva/Lip-Smack Repair) ────────────────────────────

const MOUTH_LA: usize = 64;
const MOUTH_BUF: usize = 128; // power of two > MOUTH_LA + 4

static MOUTH_DECLICK_PARAMS: [ParamInfo; 4] = [
    lin("sensitivity", "Sensitivity", 0.0, 100.0, 60.0, Unit::Percent),
    log("freq", "Frequency Focus", 1000.0, 8000.0, 2500.0, Unit::Hz),
    lin("strength", "Strength", 0.0, 100.0, 85.0, Unit::Percent),
    toggle("click_only", "Output Clicks Only", false),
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

struct MouthChan {
    lp_split: Biquad,
    lf_ring: [f32; MOUTH_BUF],
    hf_ring: [f32; MOUTH_BUF],
    write: usize,
    env: f32,
    prev1: f32,
    prev2: f32,
    span_len: usize,
    span_pos: usize,
    bridge: [f32; 4],
}

impl MouthChan {
    fn new() -> Self {
        Self {
            lp_split: Biquad::default(),
            lf_ring: [0.0; MOUTH_BUF],
            hf_ring: [0.0; MOUTH_BUF],
            write: 0,
            env: 1e-4,
            prev1: 0.0,
            prev2: 0.0,
            span_len: 0,
            span_pos: 0,
            bridge: [0.0; 4],
        }
    }

    fn reset(&mut self) {
        self.lp_split.reset();
        self.lf_ring.fill(0.0);
        self.hf_ring.fill(0.0);
        self.write = 0;
        self.env = 1e-4;
        self.prev1 = 0.0;
        self.prev2 = 0.0;
        self.span_len = 0;
        self.span_pos = 0;
        self.bridge = [0.0; 4];
    }

    #[inline]
    fn peek_hf(&self, base: usize, offset: usize) -> f32 {
        self.hf_ring[(base + offset) & (MOUTH_BUF - 1)]
    }
}

/// Split-band dialogue mouth de-clicker: splits voice into low body + high crackle band so
/// vocal fundamentals stay 100% untouched while saliva/mouth clicks in the focus band are
/// bridged cleanly with lookahead cubic Hermite interpolation.
pub struct MouthDeClick {
    p: Params,
    sr: f32,
    chans: Vec<MouthChan>,
    repair_db: f32,
}

impl MouthDeClick {
    pub fn new() -> Self {
        Self { p: Params::new(&MOUTH_DECLICK_PARAMS), sr: 48_000.0, chans: Vec::new(), repair_db: 0.0 }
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
        self.chans = (0..ch).map(|_| MouthChan::new()).collect();
        self.reset();
    }

    fn reset(&mut self) {
        for c in &mut self.chans {
            c.reset();
        }
        self.repair_db = 0.0;
    }

    fn set_param(&mut self, id: &str, value: f32) -> bool {
        self.p.set(id, value).is_some()
    }

    fn param(&self, id: &str) -> Option<f32> {
        self.p.get(id)
    }

    fn latency(&self) -> usize {
        MOUTH_LA
    }

    fn gain_reduction_db(&self) -> f32 {
        self.repair_db
    }

    fn process(&mut self, io: &mut [Vec<f32>], frames: usize) {
        let chs = io.len().min(self.chans.len());
        let n = frames_in(io, frames, chs);
        if n == 0 || chs == 0 {
            return;
        }
        let sens = self.p.v(0) / 100.0;
        let focus = self.p.v(1);
        let wet = self.p.v(2) / 100.0;
        let click_only = self.p.v(3) >= 0.5;
        // Phase-complementary 1st-order crossover: LF + HF == exact original signal.
        let lp_c = Coeffs::design(FilterType::LowPass1, focus, 0.707, 0.0, self.sr);
        let thr_ratio = 12.5 - sens * 7.5;
        let env_c = time_coef(25.0, self.sr);
        let max_span = (ms_to_samples(1.1, self.sr).round() as usize).clamp(4, MOUTH_LA - 4);
        let mut repaired = 0usize;

        for c in 0..chs {
            let st = &mut self.chans[c];
            st.lp_split.coeffs = lp_c;
            for sample in io[c].iter_mut().take(n) {
                let raw = *sample;
                let x_in = if raw.is_finite() { raw } else { 0.0 };
                let lf_in = st.lp_split.process_sample(x_in);
                let hf_in = x_in - lf_in;
                st.lf_ring[st.write] = lf_in;
                st.hf_ring[st.write] = hf_in;
                let read = st.write.wrapping_sub(MOUTH_LA) & (MOUTH_BUF - 1);
                st.write = (st.write + 1) & (MOUTH_BUF - 1);

                let lf = st.lf_ring[read];
                let hf = st.hf_ring[read];
                let d2 = (hf - 2.0 * st.prev1 + st.prev2).abs();
                st.env = env_c * st.env + (1.0 - env_c) * (hf.abs() + 1e-5);

                let hf_out = if st.span_len > 0 {
                    st.span_pos += 1;
                    let t = st.span_pos as f32 / (st.span_len + 1) as f32;
                    let interp = hermite_bridge(st.bridge[0], st.bridge[1], st.bridge[2], st.bridge[3], t);
                    if st.span_pos >= st.span_len {
                        st.span_len = 0;
                    }
                    repaired += 1;
                    hf * (1.0 - wet) + interp * wet
                } else if hf.abs() > st.env * thr_ratio && d2 > st.env * (thr_ratio * 0.65) && hf.abs() > 0.008 {
                    let mut span = 2usize;
                    let calm_thr = st.env * (thr_ratio * 0.45);
                    let mut quiet_run = 0usize;
                    for k in 1..max_span {
                        let v = st.peek_hf(read, k).abs();
                        if v > calm_thr {
                            span = (k + 1).min(max_span);
                            quiet_run = 0;
                        } else {
                            quiet_run += 1;
                            if quiet_run >= 4 {
                                break;
                            }
                        }
                    }
                    let y1 = st.peek_hf(read, span);
                    let y2 = st.peek_hf(read, span + 1);
                    st.bridge = [st.prev2, st.prev1, y1, y2];
                    st.span_len = span;
                    st.span_pos = 1;
                    let t = 1.0 / (span + 1) as f32;
                    let interp = hermite_bridge(st.bridge[0], st.bridge[1], st.bridge[2], st.bridge[3], t);
                    repaired += 1;
                    hf * (1.0 - wet) + interp * wet
                } else {
                    hf
                };

                st.prev2 = st.prev1;
                st.prev1 = flush(hf_out);
                let clean = lf + hf_out;
                *sample = flush(if click_only { hf - hf_out } else { clean });
            }
        }
        self.repair_db = if repaired > 0 { 10.0 } else { self.repair_db * 0.85 };
    }
}

// ─── Spectral De-Noise (Learn Noise Profile + Ephraim-Malah MMSE STFT Overlap-Add) ────────────

const DENOISE_FFT: usize = 1024;
const DENOISE_HOP: usize = 256;
const DENOISE_BINS: usize = DENOISE_FFT / 2 + 1;

static NOISE_PROFILE: OnceLock<Mutex<Vec<f32>>> = OnceLock::new();

fn profile_lock() -> &'static Mutex<Vec<f32>> {
    NOISE_PROFILE.get_or_init(|| Mutex::new(Vec::new()))
}

/// Analyze a mono audio excerpt (e.g. 2–30s of background noise) and store its robust upper-envelope
/// FFT magnitude profile (`mean + 1.0 * std_dev`) for [`SpectralDeNoise`]. Returns frames analyzed.
pub fn learn_noise_profile(samples: &[f32]) -> usize {
    if samples.len() < DENOISE_FFT {
        return 0;
    }
    let mut planner = FftPlanner::<f32>::new();
    let fft = planner.plan_fft_forward(DENOISE_FFT);
    let win: Vec<f32> = (0..DENOISE_FFT).map(|i| 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / DENOISE_FFT as f32).cos()).collect();
    let mut acc = vec![0.0f64; DENOISE_BINS];
    let mut acc_sq = vec![0.0f64; DENOISE_BINS];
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
            let m = f64::from(c.norm());
            acc[k] += m;
            acc_sq[k] += m * m;
        }
        count += 1;
        pos += DENOISE_HOP;
    }
    if count > 0 {
        let inv = 1.0 / count as f64;
        // Mean + 1.0 * std_dev captures ~85% of Rayleigh noise peaks, suppressing watery musical noise.
        let profile: Vec<f32> = acc
            .into_iter()
            .zip(acc_sq)
            .map(|(s, s2)| {
                let mean = s * inv;
                let var = (s2 * inv - mean * mean).max(0.0);
                (mean + var.sqrt()) as f32
            })
            .collect();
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
    fft_buf: Vec<Complex<f32>>,
    in_pos: usize,
    out_pos: usize,
}

impl DenoiseChannel {
    fn new() -> Self {
        Self {
            in_ring: vec![0.0; DENOISE_FFT],
            out_ring: vec![0.0; DENOISE_FFT * 2],
            fft_buf: vec![Complex::new(0.0, 0.0); DENOISE_FFT],
            in_pos: 0,
            out_pos: 0,
        }
    }

    fn reset(&mut self) {
        self.in_ring.fill(0.0);
        self.out_ring.fill(0.0);
        self.fft_buf.fill(Complex::new(0.0, 0.0));
        self.in_pos = 0;
        self.out_pos = 0;
    }
}

pub struct SpectralDeNoise {
    p: Params,
    sr: f32,
    fwd: Arc<dyn Fft<f32>>,
    inv: Arc<dyn Fft<f32>>,
    win: Vec<f32>,
    gains: Vec<f32>,
    prev_gains: Vec<f32>,
    prev_post_snr: Vec<f32>,
    hop_fill: usize,
    chans: Vec<DenoiseChannel>,
    profile_cache: Vec<f32>,
    has_profile: bool,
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
            gains: vec![1.0; DENOISE_BINS],
            prev_gains: vec![1.0; DENOISE_BINS],
            prev_post_snr: vec![1.0; DENOISE_BINS],
            hop_fill: 0,
            chans: Vec::new(),
            profile_cache: vec![0.0; DENOISE_BINS],
            has_profile: false,
            gr_db: 0.0,
        }
    }

    fn sync_profile(&mut self) {
        if let Ok(guard) = profile_lock().try_lock()
            && guard.len() == DENOISE_BINS
        {
            // Fixed-size pre-allocated slice copy: zero allocation on the audio thread.
            self.profile_cache.copy_from_slice(&guard);
            self.has_profile = true;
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
        if self.profile_cache.len() != DENOISE_BINS {
            self.profile_cache = vec![0.0; DENOISE_BINS];
        }
        self.has_profile = false;
        self.sync_profile();
        self.reset();
    }

    fn reset(&mut self) {
        for c in &mut self.chans {
            c.reset();
        }
        self.gains.fill(1.0);
        self.prev_gains.fill(1.0);
        self.prev_post_snr.fill(1.0);
        self.hop_fill = 0;
        self.sync_profile();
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
        self.sync_profile();
        let thr_mul = db_to_gain(self.p.v(0));
        let floor_g = db_to_gain(-self.p.v(1));
        let smooth = (self.p.v(2) / 100.0).clamp(0.0, 0.95);
        let diff_only = self.p.v(3) >= 0.5;
        let has_prof = self.has_profile;
        let norm_scale = 2.0 / (3.0 * DENOISE_FFT as f32);
        let out_mask = self.chans[0].out_ring.len() - 1;
        // Decision-directed weighting (Ephraim-Malah): higher alpha suppresses musical noise.
        let alpha_dd = 0.80 + 0.16 * smooth;
        let att_sm = smooth * 0.25; // Fast attack preserves speech consonants.
        let rel_sm = smooth * 0.78; // Smooth release prevents chatter.
        let mut hop_gr_sum = 0.0f32;
        let mut hops = 0usize;

        #[allow(clippy::needless_range_loop)]
        for i in 0..n {
            for c in 0..chs {
                let ch = &mut self.chans[c];
                let raw = io[c][i];
                let x = if raw.is_finite() { raw } else { 0.0 };
                ch.in_ring[ch.in_pos] = x;
                ch.in_pos = (ch.in_pos + 1) & (DENOISE_FFT - 1);

                let y = ch.out_ring[ch.out_pos];
                ch.out_ring[ch.out_pos] = 0.0;
                ch.out_pos = (ch.out_pos + 1) & out_mask;
                io[c][i] = flush(y);
            }
            self.hop_fill += 1;

            if self.hop_fill >= DENOISE_HOP {
                self.hop_fill = 0;
                for ch in self.chans.iter_mut().take(chs) {
                    for j in 0..DENOISE_FFT {
                        let idx = (ch.in_pos + j) & (DENOISE_FFT - 1);
                        ch.fft_buf[j] = Complex::new(ch.in_ring[idx] * self.win[j], 0.0);
                    }
                    self.fwd.process(&mut ch.fft_buf);
                }

                if has_prof {
                    let mut energy_in = 0.0f32;
                    let mut energy_out = 0.0f32;
                    // Stereo-linked Ephraim-Malah decision-directed spectral gain estimation.
                    for k in 0..DENOISE_BINS {
                        let mut max_pow = 0.0f32;
                        for ch in self.chans.iter().take(chs) {
                            let c = ch.fft_buf[k];
                            max_pow = max_pow.max(c.re * c.re + c.im * c.im);
                        }
                        let noise_mag = (self.profile_cache[k] * thr_mul).max(1e-9);
                        let noise_pow = noise_mag * noise_mag;
                        let post_snr = (max_pow / noise_pow).clamp(0.0, 1e6);
                        let prev_g = self.prev_gains[k];
                        let priori_snr = alpha_dd * (prev_g * prev_g) * self.prev_post_snr[k] + (1.0 - alpha_dd) * (post_snr - 1.0).max(0.0);
                        self.prev_post_snr[k] = post_snr;

                        let mmse_g = (priori_snr / (1.0 + priori_snr)).clamp(floor_g, 1.0);
                        let coef = if mmse_g > prev_g { att_sm } else { rel_sm };
                        let g = prev_g * coef + mmse_g * (1.0 - coef);
                        self.prev_gains[k] = g;
                        self.gains[k] = if diff_only { 1.0 - g } else { g };
                        energy_in += max_pow;
                        energy_out += max_pow * g * g;
                    }

                    // 3-bin frequency smoothing eliminates residual isolated spectral peaks.
                    let freq_mix = smooth * 0.55;
                    for ch in self.chans.iter_mut().take(chs) {
                        ch.fft_buf[0] *= self.gains[0];
                        ch.fft_buf[DENOISE_BINS - 1] *= self.gains[DENOISE_BINS - 1];
                        for k in 1..DENOISE_BINS - 1 {
                            let sg = 0.22 * self.gains[k - 1] + 0.56 * self.gains[k] + 0.22 * self.gains[k + 1];
                            let g = self.gains[k] * (1.0 - freq_mix) + sg * freq_mix;
                            ch.fft_buf[k] *= g;
                            ch.fft_buf[DENOISE_FFT - k] *= g;
                        }
                    }
                    if energy_in > 1e-12 {
                        let ratio = (energy_out / energy_in).sqrt().clamp(floor_g, 1.0);
                        hop_gr_sum += (-gain_to_db(ratio)).clamp(0.0, 36.0);
                    }
                    hops += 1;
                }

                for ch in self.chans.iter_mut().take(chs) {
                    self.inv.process(&mut ch.fft_buf);
                    for j in 0..DENOISE_FFT {
                        let oidx = (ch.out_pos + j) & out_mask;
                        ch.out_ring[oidx] += ch.fft_buf[j].re * self.win[j] * norm_scale;
                    }
                }
            }
        }
        if hops > 0 {
            self.gr_db = (hop_gr_sum / hops as f32).clamp(0.0, 36.0);
        }
    }
}
