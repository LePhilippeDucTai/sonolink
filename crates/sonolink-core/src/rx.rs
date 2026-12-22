//! Receiver: sample stream -> preamble detection -> timing -> channel
//! estimation -> clock-drift correction -> soft demapping -> LDPC -> packets.
//!
//! Every frame is self-contained: it is detected, synchronised and equalised
//! from its own preamble and pilots. A receiver that starts late simply
//! locks onto the next preamble.

use crate::fec::{self, bytes_to_bits, LdpcDecoder};
use crate::ofdm::{pilot_value, training_values, OfdmEngine};
use crate::packet::Packet;
use crate::profile::{profiles, Profile, ProfileId, NFFT, PREAMBLE_BOOST, SAMPLE_RATE};
use crate::resample::{Resampler, SincKernel};
use crate::session::{PacketOutcome, ReceivedFile, RxError, RxSession};
use rustfft::num_complex::Complex32;
use rustfft::{Fft, FftPlanner};
use std::sync::Arc;

/// Normalised preamble correlation above which a frame is attempted (0..1).
const DETECT_THRESHOLD: f32 = 0.02;
/// Frames detected above this metric are trusted enough to skip their whole length.
const CONFIDENT_METRIC: f32 = 0.10;
/// Input high-pass corner: removes hum and rumble below the modem band.
const HIGHPASS_HZ: f64 = 300.0;
const CORR_FFT: usize = 2 * NFFT;
/// Samples kept before the scan position (timing refinement looks back).
const HISTORY: usize = 2 * NFFT + 1024;
/// Extra samples needed past a frame (drift, interpolation kernel).
const PAD: usize = 256;
const LDPC_ITERS: usize = 50;
const LLR_CLAMP: f32 = 24.0;
/// Half width, in carriers, of the per-symbol local noise estimate.
const LOCAL_NOISE_HALF_WIDTH: usize = 24;
/// Clock-offset search range when nothing is known yet.
const MAX_DRIFT: f64 = 300e-6;
/// Search range around the tracked clock offset.
const TRACK_DRIFT: f64 = 30e-6;

#[derive(Clone, Copy)]
struct Biquad {
    b: [f64; 3],
    a: [f64; 2],
    z: [f64; 2],
}

impl Biquad {
    fn highpass(fc: f64, q: f64) -> Self {
        let w0 = 2.0 * std::f64::consts::PI * fc / SAMPLE_RATE as f64;
        let alpha = w0.sin() / (2.0 * q);
        let cos = w0.cos();
        let a0 = 1.0 + alpha;
        Biquad {
            b: [(1.0 + cos) / 2.0 / a0, -(1.0 + cos) / a0, (1.0 + cos) / 2.0 / a0],
            a: [-2.0 * cos / a0, (1.0 - alpha) / a0],
            z: [0.0; 2],
        }
    }

    #[inline]
    fn step(&mut self, x: f64) -> f64 {
        let y = self.b[0] * x + self.z[0];
        self.z[0] = self.b[1] * x - self.a[0] * y + self.z[1];
        self.z[1] = self.b[2] * x - self.a[1] * y;
        y
    }
}

struct ProfRx {
    p: &'static Profile,
    enabled: bool,
    training: Vec<Complex32>,
    /// Conjugate spectrum of the zero-padded training symbol.
    template: Vec<Complex32>,
    template_energy: f32,
    perm: Vec<u32>,
    scramble: Vec<Vec<u8>>,
    decoder: LdpcDecoder,
}

#[derive(Clone, Copy, Debug)]
struct Pending {
    prof: usize,
    /// Buffer index of the FFT window of the first training symbol.
    body0: usize,
    /// Buffer index of the correlation peak.
    peak: usize,
    metric: f32,
}

/// Outcome of one detected frame.
#[derive(Clone, Debug)]
pub struct FrameReport {
    pub profile: ProfileId,
    /// Position of the frame in the 48 kHz input stream, in samples.
    pub sample_pos: u64,
    /// Normalised preamble correlation (0..1).
    pub metric: f32,
    /// Estimated in-band SNR in dB (includes echo beyond the cyclic prefix).
    pub snr_db: f32,
    /// Estimated receiver clock offset in ppm.
    pub ppm: f32,
    pub codewords: usize,
    pub codewords_ok: usize,
    /// Channel bit errors in the decoded codewords (pre-FEC), and bits compared.
    pub bit_errors: u64,
    pub bits_checked: u64,
    /// Estimated SNR per active carrier, in dB.
    pub carrier_snr_db: Vec<f32>,
    pub packets: Vec<Packet>,
}

/// Streaming demodulator working at 48 kHz.
pub struct Demodulator {
    profs: Vec<ProfRx>,
    engine: OfdmEngine,
    corr_fwd: Arc<dyn Fft<f32>>,
    corr_inv: Arc<dyn Fft<f32>>,
    kernel: SincKernel,
    highpass: [Biquad; 2],
    /// High-passed input; `buf[0]` has absolute index `base`.
    buf: Vec<f32>,
    /// Prefix sums of `buf` squared (`cum.len() == buf.len() + 1`).
    cum: Vec<f64>,
    /// Correlation with each profile's training symbol, per lag.
    corr: Vec<Vec<f32>>,
    corr_len: usize,
    base: u64,
    scan: usize,
    pending: Option<Pending>,
    /// Smoothed clock offset from past good frames.
    drift_track: Option<f64>,
    drift_misses: u32,
}

impl Default for Demodulator {
    fn default() -> Self {
        Self::new()
    }
}

impl Demodulator {
    pub fn new() -> Self {
        let mut planner = FftPlanner::<f32>::new();
        let corr_fwd = planner.plan_fft_forward(CORR_FFT);
        let corr_inv = planner.plan_fft_inverse(CORR_FFT);
        let mut engine = OfdmEngine::new();
        let profs: Vec<ProfRx> = profiles()
            .iter()
            .map(|p| {
                let training = training_values(p);
                let mut t = Vec::with_capacity(NFFT);
                engine.synth(&p.carriers, &training, 1.0, 0, &mut t);
                let template_energy = t.iter().map(|x| x * x).sum();
                let mut template: Vec<Complex32> = t.iter().map(|&x| Complex32::new(x, 0.0)).collect();
                template.resize(CORR_FFT, Complex32::default());
                corr_fwd.process(&mut template);
                for v in template.iter_mut() {
                    *v = v.conj();
                }
                let n = p.rate.n();
                ProfRx {
                    p,
                    enabled: true,
                    training,
                    template,
                    template_energy,
                    perm: fec::interleaver(n),
                    scramble: (0..p.codewords_per_frame).map(|s| fec::scramble_bits(s, n)).collect(),
                    decoder: LdpcDecoder::new(p.rate),
                }
            })
            .collect();
        let corr = vec![Vec::new(); profs.len()];
        Demodulator {
            profs,
            engine,
            corr_fwd,
            corr_inv,
            kernel: SincKernel::new(0.9),
            // 4th-order Butterworth high-pass as two biquads.
            highpass: [Biquad::highpass(HIGHPASS_HZ, 0.541_196_1), Biquad::highpass(HIGHPASS_HZ, 1.306_563)],
            buf: Vec::new(),
            cum: vec![0.0],
            corr,
            corr_len: 0,
            base: 0,
            scan: 0,
            pending: None,
            drift_track: None,
            drift_misses: 0,
        }
    }

    /// Only look for one profile (`None` = all profiles).
    pub fn restrict(&mut self, only: Option<ProfileId>) {
        for prof in self.profs.iter_mut() {
            prof.enabled = only.map_or(true, |id| id == prof.p.id);
        }
    }

    /// Number of 48 kHz samples consumed so far.
    pub fn samples_seen(&self) -> u64 {
        self.base + self.buf.len() as u64
    }

    /// Feed samples at 48 kHz; returns one report per frame processed.
    pub fn push(&mut self, samples: &[f32]) -> Vec<FrameReport> {
        let mut total = *self.cum.last().unwrap();
        for &s in samples {
            let x = if s.is_finite() { s as f64 } else { 0.0 };
            let stage = self.highpass[0].step(x);
            let y = self.highpass[1].step(stage) as f32;
            self.buf.push(y);
            total += (y as f64) * (y as f64);
            self.cum.push(total);
        }
        let mut reports = Vec::new();
        loop {
            self.extend_correlation();
            if let Some(pending) = self.pending {
                let p = self.profs[pending.prof].p;
                if self.buf.len() < pending.body0 + p.span() + PAD {
                    break;
                }
                reports.push(self.decode_frame(pending));
                self.pending = None;
                continue;
            }
            match self.scan_preamble() {
                Some(pending) => self.pending = Some(pending),
                None => break,
            }
        }
        self.compact();
        reports
    }

    fn extend_correlation(&mut self) {
        let mut block = vec![Complex32::default(); CORR_FFT];
        let mut prod = vec![Complex32::default(); CORR_FFT];
        while self.corr_len + CORR_FFT <= self.buf.len() {
            let start = self.corr_len;
            for (b, &s) in block.iter_mut().zip(&self.buf[start..start + CORR_FFT]) {
                *b = Complex32::new(s, 0.0);
            }
            self.corr_fwd.process(&mut block);
            for (j, prof) in self.profs.iter().enumerate() {
                if !prof.enabled {
                    self.corr[j].resize(start + NFFT, 0.0);
                    continue;
                }
                for ((o, b), t) in prod.iter_mut().zip(&block).zip(&prof.template) {
                    *o = b * t;
                }
                self.corr_inv.process(&mut prod);
                let norm = 1.0 / CORR_FFT as f32;
                self.corr[j].extend(prod[..NFFT].iter().map(|v| v.re * norm));
            }
            self.corr_len += NFFT;
        }
    }

    /// Normalised detection metric of profile `j` at lag `n`: share of the
    /// received energy explained by two consecutive training symbols.
    ///
    /// Both symbols must correlate, with the same sign: the weaker of the two
    /// correlations counts twice. A lone match (one symbol too early or too
    /// late, or a preamble preceded by silence) therefore scores low.
    #[inline]
    fn metric(&self, j: usize, n: usize) -> f32 {
        let (a, b) = (self.corr[j][n], self.corr[j][n + NFFT]);
        if a * b <= 0.0 {
            return 0.0;
        }
        let energy = (self.cum[n + 2 * NFFT] - self.cum[n]) as f32;
        if energy < 1e-9 * (2 * NFFT) as f32 {
            return 0.0;
        }
        2.0 * (a * a).min(b * b) / (self.profs[j].template_energy * energy)
    }

    fn scan_preamble(&mut self) -> Option<Pending> {
        loop {
            let n = self.scan;
            if n + NFFT >= self.corr_len {
                return None;
            }
            let hit = (0..self.profs.len())
                .any(|j| self.profs[j].enabled && self.metric(j, n) > DETECT_THRESHOLD);
            if !hit {
                self.scan += 1;
                continue;
            }
            // The first crossing can be up to two symbols and a cyclic prefix
            // before the true peak (a preamble preceded by silence crosses the
            // threshold as soon as it enters the window): search three symbols.
            if self.corr_len < n + 5 * NFFT + 1 {
                return None;
            }
            let (mut best_j, mut best_n, mut best_m) = (0, n, 0f32);
            for j in 0..self.profs.len() {
                if !self.profs[j].enabled {
                    continue;
                }
                for i in n..n + 3 * NFFT {
                    let m = self.metric(j, i);
                    if m > best_m {
                        (best_j, best_n, best_m) = (j, i, m);
                    }
                }
            }
            let body0 = self.refine_timing(best_j, best_n);
            return Some(Pending { prof: best_j, body0, peak: best_n, metric: best_m });
        }
    }

    /// Place the FFT window from the channel impulse response seen in the
    /// correlation: keep as much path energy as possible inside the cyclic
    /// prefix, with a small margin before the first path.
    fn refine_timing(&self, j: usize, peak: usize) -> usize {
        let cp = self.profs[j].p.cp;
        let c = &self.corr[j];
        let power = |i: usize| (c[i] * c[i] + c[i + NFFT] * c[i + NFFT]) as f64;
        let lo = peak.saturating_sub(NFFT / 2);
        let hi = peak.saturating_sub(cp);
        let floor = if hi > lo + 16 {
            (lo..hi).map(power).sum::<f64>() / (hi - lo) as f64
        } else {
            0.0
        };
        let threshold = (4.0 * floor).max(0.02 * power(peak));
        let significant = |i: usize| {
            let v = power(i);
            if v > threshold {
                v
            } else {
                0.0
            }
        };
        let s_min = peak.saturating_sub(cp - 1);
        let mut energy: f64 = (s_min..s_min + cp).map(significant).sum();
        let mut energies = vec![energy];
        for s in s_min + 1..=peak {
            energy += significant(s + cp - 1) - significant(s - 1);
            energies.push(energy);
        }
        let max = energies.iter().cloned().fold(0.0, f64::max);
        let last = energies.iter().rposition(|&e| e >= 0.98 * max).unwrap_or(energies.len() - 1);
        (s_min + last).saturating_sub(cp.min(128) / 4)
    }

    fn decode_frame(&mut self, pending: Pending) -> FrameReport {
        let prof = &mut self.profs[pending.prof];
        let p = prof.p;
        let k = p.carriers.len();
        let symbols = p.payload_symbols;
        let span = p.span();
        let body0 = pending.body0;

        // Pass 1: nominal timing, coarse clock-offset estimate from the pilots.
        let (mut h, mut ys) =
            demod_segment(&mut self.engine, &self.buf[body0..body0 + span], p, &prof.training);
        let (center, range) = match self.drift_track {
            Some(track) => (track, TRACK_DRIFT),
            None => (0.0, MAX_DRIFT),
        };
        let coarse = estimate_drift(p, &h, &ys, center, range, 2e-6);
        let mut drift = 0.0;
        if coarse.abs() > 1e-6 {
            // Pass 2: resample the frame on the corrected time base. The
            // middle of the preamble stays fixed.
            let origin = body0 as f64 + NFFT as f64 / 2.0;
            let seg: Vec<f32> = (0..span)
                .map(|u| {
                    let t = u as f64 - NFFT as f64 / 2.0;
                    self.kernel.interp(&self.buf, origin + t * (1.0 + coarse))
                })
                .collect();
            (h, ys) = demod_segment(&mut self.engine, &seg, p, &prof.training);
            drift = coarse;
        }
        // Residual offset: fine estimate, removed as a phase ramp.
        let fine = estimate_drift(p, &h, &ys, 0.0, 12e-6, 0.5e-6);
        derotate(p, &mut ys, fine);
        drift += fine;

        // Per-symbol tracking from the pilots: a complex gain (AGC, common
        // phase) and a residual timing offset (clock wander), both smoothed
        // over three symbols.
        let pilot_power: f32 = p.pilot_pos.iter().map(|&i| h[i].norm_sqr()).sum::<f32>().max(1e-30);
        let k_mean: f32 = p.pilot_pos.iter().map(|&i| h[i].norm_sqr() * p.carriers[i] as f32).sum::<f32>()
            / pilot_power;
        let mut raw_gain = Vec::with_capacity(symbols);
        let mut raw_slope = Vec::with_capacity(symbols);
        for m in 0..symbols {
            let z: Vec<Complex32> = p
                .pilot_pos
                .iter()
                .enumerate()
                .map(|(jp, &pos)| ys[m * k + pos] * h[pos].conj() * pilot_value(m, jp))
                .collect();
            let g = z.iter().sum::<Complex32>() / pilot_power;
            let unit = g.conj() / g.norm().max(1e-30);
            let (mut num, mut den) = (0f32, 0f32);
            for (zv, &pos) in z.iter().zip(&p.pilot_pos) {
                let dk = p.carriers[pos] as f32 - k_mean;
                let w = zv * unit;
                num += dk * w.im;
                den += dk * dk * w.re;
            }
            raw_gain.push(g);
            // Phase slope in radians per carrier; zero when the pilots are too noisy.
            raw_slope.push(if den > 0.0 { (num / den).clamp(-0.01, 0.01) } else { 0.0 });
        }
        let smooth = |m: usize| (m.saturating_sub(1), (m + 2).min(symbols));
        let gain: Vec<Complex32> = (0..symbols)
            .map(|m| {
                let (lo, hi) = smooth(m);
                raw_gain[lo..hi].iter().sum::<Complex32>() / (hi - lo) as f32
            })
            .collect();
        for m in 0..symbols {
            let (lo, hi) = smooth(m);
            let slope = raw_slope[lo..hi].iter().sum::<f32>() / (hi - lo) as f32;
            for i in 0..k {
                let phase = -slope * (p.carriers[i] as f32 - k_mean);
                ys[m * k + i] *= Complex32::new(phase.cos(), phase.sin());
            }
        }

        // Decision-directed noise estimate per carrier.
        let mut pilot_idx = vec![usize::MAX; k];
        for (jp, &pos) in p.pilot_pos.iter().enumerate() {
            pilot_idx[pos] = jp;
        }
        let mut err = vec![0f32; symbols * k];
        let mut noise = vec![0f32; k];
        for m in 0..symbols {
            for i in 0..k {
                let hg = h[i] * gain[m];
                let y = ys[m * k + i];
                let reference = if p.is_pilot[i] {
                    Complex32::new(pilot_value(m, pilot_idx[i]), 0.0)
                } else {
                    p.modulation.hard(y * hg.conj() / hg.norm_sqr().max(1e-30))
                };
                let e = (y - hg * reference).norm_sqr();
                err[m * k + i] = e;
                noise[i] += e;
            }
        }
        let noise: Vec<f32> = (0..k)
            .map(|i| {
                let lo = i.saturating_sub(8);
                let hi = (i + 9).min(k);
                (noise[lo..hi].iter().sum::<f32>() / ((hi - lo) * symbols) as f32).max(1e-30)
            })
            .collect();
        // Local estimate around each (symbol, carrier): catches what the
        // frame average hides, such as a click, a short tone or the echo of
        // the preamble chirp on the first symbol. The larger of the two wins.
        let mut local = vec![0f32; symbols * k];
        for m in 0..symbols {
            let row = &err[m * k..(m + 1) * k];
            let mut prefix = Vec::with_capacity(k + 1);
            prefix.push(0f64);
            for &e in row {
                prefix.push(prefix.last().unwrap() + e as f64);
            }
            for i in 0..k {
                let lo = i.saturating_sub(LOCAL_NOISE_HALF_WIDTH);
                let hi = (i + LOCAL_NOISE_HALF_WIDTH + 1).min(k);
                local[m * k + i] = ((prefix[hi] - prefix[lo]) / (hi - lo) as f64) as f32;
            }
        }

        // Soft demapping.
        let bps = p.modulation.bits();
        let mut llr = vec![0f32; symbols * p.bits_per_symbol];
        for m in 0..symbols {
            for (jd, &pos) in p.data_pos.iter().enumerate() {
                let hg = h[pos] * gain[m];
                let power = hg.norm_sqr().max(1e-30);
                let y = ys[m * k + pos] * hg.conj() / power;
                let var_axis = noise[pos].max(local[m * k + pos]) / (2.0 * power);
                let out = &mut llr[m * p.bits_per_symbol + jd * bps..][..bps];
                p.modulation.llrs(y, var_axis, out);
            }
        }
        for v in llr.iter_mut() {
            *v = if v.is_finite() { v.clamp(-LLR_CLAMP, LLR_CLAMP) } else { 0.0 };
        }

        // Deinterleave, descramble, decode.
        let n = p.rate.n();
        let mut packets = Vec::new();
        let (mut bit_errors, mut bits_checked) = (0u64, 0u64);
        let mut cw = vec![0f32; n];
        for slot in 0..p.codewords_per_frame {
            let scramble = &prof.scramble[slot];
            for i in 0..n {
                let v = llr[slot * n + prof.perm[i] as usize];
                cw[i] = if scramble[i] == 1 { -v } else { v };
            }
            if let Some(packet) = prof.decoder.decode(&cw, LDPC_ITERS) {
                let bits = bytes_to_bits(&fec::encode(p.rate, &packet));
                bit_errors += bits.iter().zip(&cw).filter(|(&b, &l)| (l < 0.0) != (b == 1)).count() as u64;
                bits_checked += n as u64;
                packets.push(packet);
            }
        }

        let signal: f32 = p.data_pos.iter().map(|&i| h[i].norm_sqr()).sum();
        let noise_sum: f32 = p.data_pos.iter().map(|&i| noise[i]).sum();
        let snr_db = 10.0 * (signal / noise_sum.max(1e-30)).max(1e-12).log10();
        let carrier_snr_db: Vec<f32> =
            (0..k).map(|i| 10.0 * (h[i].norm_sqr() / noise[i]).max(1e-12).log10()).collect();

        if !packets.is_empty() {
            self.drift_track = Some(match self.drift_track {
                Some(track) => 0.7 * track + 0.3 * drift,
                None => drift,
            });
            self.drift_misses = 0;
        } else if self.drift_track.is_some() {
            self.drift_misses += 1;
            if self.drift_misses >= 4 {
                self.drift_track = None;
            }
        }

        // A confirmed frame is skipped entirely; a doubtful detection only
        // moves the scan past its peak.
        self.scan = if !packets.is_empty() || pending.metric > CONFIDENT_METRIC {
            body0 + p.frame_len - NFFT / 2
        } else {
            pending.peak + NFFT
        };

        FrameReport {
            profile: p.id,
            sample_pos: self.base + body0 as u64,
            metric: pending.metric,
            snr_db,
            ppm: (drift * 1e6) as f32,
            codewords: p.codewords_per_frame,
            codewords_ok: packets.len(),
            bit_errors,
            bits_checked,
            carrier_snr_db,
            packets,
        }
    }

    fn compact(&mut self) {
        let anchor = match self.pending {
            Some(p) => p.body0.min(self.scan),
            None => self.scan,
        };
        let drop = anchor.saturating_sub(HISTORY).min(self.corr_len);
        if drop < 65_536 {
            return;
        }
        self.buf.drain(..drop);
        self.cum.drain(..drop);
        for c in self.corr.iter_mut() {
            c.drain(..drop);
        }
        self.corr_len -= drop;
        self.scan -= drop;
        if let Some(p) = self.pending.as_mut() {
            p.body0 -= drop;
            p.peak -= drop;
        }
        self.base += drop as u64;
    }
}

/// Channel estimate and raw carrier values of one frame.
///
/// `seg[0]` is the first sample of the first training symbol window. The
/// returned channel is referenced to payload symbols: `Y = H * s`.
fn demod_segment(
    engine: &mut OfdmEngine,
    seg: &[f32],
    p: &Profile,
    training: &[Complex32],
) -> (Vec<Complex32>, Vec<Complex32>) {
    let k = p.carriers.len();
    let mut y1 = vec![Complex32::default(); k];
    let mut y2 = vec![Complex32::default(); k];
    engine.analyze(&seg[..NFFT], &p.carriers, &mut y1);
    engine.analyze(&seg[NFFT..2 * NFFT], &p.carriers, &mut y2);
    let scale = 0.5 / PREAMBLE_BOOST;
    let h: Vec<Complex32> = (0..k).map(|i| (y1[i] + y2[i]) * training[i].conj() * scale).collect();
    let mut ys = vec![Complex32::default(); p.payload_symbols * k];
    for m in 0..p.payload_symbols {
        let off = p.payload_offset(m);
        engine.analyze(&seg[off..off + NFFT], &p.carriers, &mut ys[m * k..(m + 1) * k]);
    }
    (h, ys)
}

/// Phase slope (radians per unit of clock offset) of carrier `carrier` in
/// payload symbol `m`, relative to the channel estimate. The estimate is the
/// mean of two windows starting at 0 and NFFT, hence the NFFT / 2 reference.
fn drift_slope(p: &Profile, m: usize, carrier: usize) -> f64 {
    let t = p.payload_offset(m) as f64 - NFFT as f64 / 2.0;
    2.0 * std::f64::consts::PI * carrier as f64 * t / NFFT as f64
}

/// Maximum-likelihood clock offset from all pilots of a frame: grid search
/// around `center`, then parabolic interpolation.
fn estimate_drift(
    p: &Profile,
    h: &[Complex32],
    ys: &[Complex32],
    center: f64,
    range: f64,
    step: f64,
) -> f64 {
    let k = p.carriers.len();
    let mut terms: Vec<(f64, f64, f64)> = Vec::with_capacity(p.payload_symbols * p.pilot_pos.len());
    for m in 0..p.payload_symbols {
        for (jp, &pos) in p.pilot_pos.iter().enumerate() {
            let z = ys[m * k + pos] * h[pos].conj() * pilot_value(m, jp);
            terms.push((z.re as f64, z.im as f64, drift_slope(p, m, p.carriers[pos])));
        }
    }
    let metric = |d: f64| -> f64 {
        terms.iter().map(|&(re, im, f)| {
            let (s, c) = (d * f).sin_cos();
            re * c - im * s
        }).sum()
    };
    let steps = (range / step).round() as i64;
    let (mut best, mut best_v) = (0i64, f64::NEG_INFINITY);
    for i in -steps..=steps {
        let v = metric(center + i as f64 * step);
        if v > best_v {
            (best, best_v) = (i, v);
        }
    }
    let d0 = center + best as f64 * step;
    let (lo, hi) = (metric(d0 - step), metric(d0 + step));
    let curvature = lo - 2.0 * best_v + hi;
    if curvature < 0.0 {
        d0 + step * 0.5 * (lo - hi) / curvature
    } else {
        d0
    }
}

fn derotate(p: &Profile, ys: &mut [Complex32], drift: f64) {
    let k = p.carriers.len();
    for m in 0..p.payload_symbols {
        for i in 0..k {
            let phase = drift * drift_slope(p, m, p.carriers[i]);
            ys[m * k + i] *= Complex32::new(phase.cos() as f32, phase.sin() as f32);
        }
    }
}

/// Running totals of a reception.
#[derive(Clone, Debug, Default)]
pub struct RxStats {
    pub frames: u64,
    /// Frames with at least one decoded codeword.
    pub frames_good: u64,
    pub codewords: u64,
    pub codewords_ok: u64,
    /// Decoded packets rejected by the session layer (CRC or foreign session).
    pub packets_rejected: u64,
    pub bit_errors: u64,
    pub bits_checked: u64,
    /// Values of the last good frame.
    pub snr_db: f32,
    pub ppm: f32,
    pub profile: Option<ProfileId>,
    /// Start of the first good frame and end of the last good frame, in seconds of input.
    pub first_frame_s: Option<f64>,
    pub last_frame_s: Option<f64>,
    /// End of the frame that completed the file, in seconds of input.
    pub complete_s: Option<f64>,
}

impl RxStats {
    /// Share of codewords the LDPC decoder could not recover.
    pub fn codeword_error_rate(&self) -> f64 {
        if self.codewords == 0 {
            0.0
        } else {
            1.0 - self.codewords_ok as f64 / self.codewords as f64
        }
    }

    /// Channel bit error rate measured on decoded codewords.
    pub fn bit_error_rate(&self) -> f64 {
        if self.bits_checked == 0 {
            0.0
        } else {
            self.bit_errors as f64 / self.bits_checked as f64
        }
    }

    /// Seconds between the first good frame and completion.
    pub fn transfer_time_s(&self) -> Option<f64> {
        Some(self.complete_s? - self.first_frame_s?)
    }
}

/// Complete receiver: device-rate samples in, verified file out.
pub struct Receiver {
    resampler: Option<Resampler>,
    demod: Demodulator,
    session: RxSession,
    stats: RxStats,
    scratch: Vec<f32>,
    /// Per profile: per-carrier SNR sum (dB) and frame count.
    carrier_snr: Vec<(Vec<f64>, u64)>,
}

impl Receiver {
    /// `input_rate` is the sample rate of the samples given to [`push`](Self::push).
    pub fn new(input_rate: u32) -> Self {
        Receiver {
            resampler: (input_rate != SAMPLE_RATE).then(|| Resampler::new(input_rate, SAMPLE_RATE)),
            demod: Demodulator::new(),
            session: RxSession::new(),
            stats: RxStats::default(),
            scratch: Vec::new(),
            carrier_snr: profiles().iter().map(|p| (vec![0.0; p.carriers.len()], 0)).collect(),
        }
    }

    pub fn restrict(&mut self, only: Option<ProfileId>) {
        self.demod.restrict(only);
    }

    pub fn stats(&self) -> &RxStats {
        &self.stats
    }

    pub fn session(&self) -> &RxSession {
        &self.session
    }

    pub fn is_finished(&self) -> bool {
        self.session.is_finished()
    }

    pub fn take_result(&mut self) -> Option<Result<ReceivedFile, RxError>> {
        self.session.take_result()
    }

    /// Seconds of input consumed so far.
    pub fn elapsed_s(&self) -> f64 {
        self.demod.samples_seen() as f64 / SAMPLE_RATE as f64
    }

    /// Feed input samples. Returns the frames processed by this call.
    pub fn push(&mut self, samples: &[f32]) -> Vec<FrameReport> {
        if self.session.is_finished() {
            return Vec::new();
        }
        let reports = match self.resampler.as_mut() {
            Some(resampler) => {
                self.scratch.clear();
                resampler.process(samples, &mut self.scratch);
                self.demod.push(&self.scratch)
            }
            None => self.demod.push(samples),
        };
        for report in &reports {
            self.account(report);
        }
        reports
    }

    /// Flush the frame in progress at the end of a finite input (a WAV file).
    pub fn finish(&mut self) -> Vec<FrameReport> {
        let longest = profiles().iter().map(|p| p.frame_len).max().unwrap_or(0);
        let rate = self.resampler.as_ref().map_or(1.0, |_| 0.92);
        let silence = vec![0f32; ((longest + 8 * NFFT) as f64 / rate) as usize];
        self.push(&silence)
    }

    fn account(&mut self, report: &FrameReport) {
        if self.session.is_finished() {
            return;
        }
        let p = report.profile.profile();
        let stats = &mut self.stats;
        stats.frames += 1;
        stats.codewords += report.codewords as u64;
        stats.codewords_ok += report.codewords_ok as u64;
        stats.bit_errors += report.bit_errors;
        stats.bits_checked += report.bits_checked;
        if report.codewords_ok == 0 {
            return;
        }
        let start_s = report.sample_pos as f64 / SAMPLE_RATE as f64;
        let end_s = start_s + p.frame_duration_s();
        stats.frames_good += 1;
        stats.snr_db = report.snr_db;
        stats.ppm = report.ppm;
        stats.profile = Some(report.profile);
        stats.first_frame_s.get_or_insert(start_s);
        stats.last_frame_s = Some(end_s);
        let (sums, count) = &mut self.carrier_snr[report.profile.index()];
        for (s, &v) in sums.iter_mut().zip(&report.carrier_snr_db) {
            *s += v as f64;
        }
        *count += 1;
        for packet in &report.packets {
            if self.session.push_packet(packet) == PacketOutcome::Rejected {
                stats.packets_rejected += 1;
            }
            if self.session.is_finished() {
                stats.complete_s = Some(end_s);
                break;
            }
        }
    }

    /// Mean estimated SNR per 1 kHz band for the profile received, as
    /// `(band start Hz, band end Hz, SNR dB)`. Helps choosing a band on real hardware.
    pub fn band_snr(&self) -> Vec<(f32, f32, f32)> {
        let Some(id) = self.stats.profile else {
            return Vec::new();
        };
        let p = id.profile();
        let (sums, count) = &self.carrier_snr[id.index()];
        if *count == 0 {
            return Vec::new();
        }
        let df = Profile::carrier_spacing_hz();
        let mut bands: Vec<(f32, f32, f64, u32)> = Vec::new();
        for (i, &carrier) in p.carriers.iter().enumerate() {
            let band = (carrier as f32 * df / 1000.0).floor();
            let snr = sums[i] / *count as f64;
            match bands.last_mut() {
                Some(last) if last.0 == band * 1000.0 => {
                    last.2 += snr;
                    last.3 += 1;
                }
                _ => bands.push((band * 1000.0, (band + 1.0) * 1000.0, snr, 1)),
            }
        }
        bands.into_iter().map(|(lo, hi, sum, n)| (lo, hi, (sum / n as f64) as f32)).collect()
    }
}
