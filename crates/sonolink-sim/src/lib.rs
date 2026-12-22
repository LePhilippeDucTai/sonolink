//! Simulated acoustic channel between two phones lying on a table.
//!
//! This crate is independent from the modem on purpose: it has its own
//! filters, its own resampler and its own random generator, so the channel is
//! never the exact inverse of the modem code.
//!
//! Chain: volume -> slow gain wobble (limiter) -> speaker non-linearity ->
//! speaker response -> room (direct path, table bounce, early reflections,
//! reverberant tail) -> clocks (offset, drift, 44.1/48 kHz) -> path gain ->
//! microphone response -> noise -> microphone clipping -> 16-bit
//! quantisation, with an unknown amount of leading noise.
//!
//! The nominal values and their justification are in `docs/CHANNEL-MODEL.md`.
//! They are frozen: [`Params::fingerprint`] is printed with every benchmark
//! table, and a different fingerprint means every figure must be measured
//! again.
use rustfft::num_complex::Complex64 as C64;
use rustfft::FftPlanner;
use std::f64::consts::PI;

/// splitmix64 generator with Box-Muller Gaussian samples.
pub struct Rng {
    s: u64,
    spare: Option<f64>,
}

impl Rng {
    pub fn new(seed: u64) -> Self {
        Rng { s: seed ^ 0x1234_5678_9ABC_DEF0, spare: None }
    }
    pub fn u64(&mut self) -> u64 {
        self.s = self.s.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.s;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    pub fn uniform(&mut self) -> f64 {
        (self.u64() >> 11) as f64 / (1u64 << 53) as f64
    }
    pub fn range(&mut self, a: f64, b: f64) -> f64 {
        a + (b - a) * self.uniform()
    }
    pub fn gauss(&mut self) -> f64 {
        if let Some(v) = self.spare.take() {
            return v;
        }
        let u1 = self.uniform().max(1e-300);
        let u2 = self.uniform();
        let r = (-2.0 * u1.ln()).sqrt();
        self.spare = Some(r * (2.0 * PI * u2).sin());
        r * (2.0 * PI * u2).cos()
    }
}

/// Biquad (RBJ cookbook formulas), direct form I.
#[derive(Clone, Copy)]
pub struct Biquad {
    b: [f64; 3],
    a: [f64; 2],
}

impl Biquad {
    fn norm(b0: f64, b1: f64, b2: f64, a0: f64, a1: f64, a2: f64) -> Self {
        Biquad { b: [b0 / a0, b1 / a0, b2 / a0], a: [a1 / a0, a2 / a0] }
    }
    pub fn highpass(fs: f64, f: f64, q: f64) -> Self {
        let w = 2.0 * PI * f / fs;
        let al = w.sin() / (2.0 * q);
        let c = w.cos();
        Self::norm((1.0 + c) / 2.0, -(1.0 + c), (1.0 + c) / 2.0, 1.0 + al, -2.0 * c, 1.0 - al)
    }
    pub fn lowpass(fs: f64, f: f64, q: f64) -> Self {
        let w = 2.0 * PI * f / fs;
        let al = w.sin() / (2.0 * q);
        let c = w.cos();
        Self::norm((1.0 - c) / 2.0, 1.0 - c, (1.0 - c) / 2.0, 1.0 + al, -2.0 * c, 1.0 - al)
    }
    pub fn peaking(fs: f64, f: f64, q: f64, gain_db: f64) -> Self {
        let a = 10f64.powf(gain_db / 40.0);
        let w = 2.0 * PI * f / fs;
        let al = w.sin() / (2.0 * q);
        let c = w.cos();
        Self::norm(1.0 + al * a, -2.0 * c, 1.0 - al * a, 1.0 + al / a, -2.0 * c, 1.0 - al / a)
    }
    pub fn run(&self, x: &mut [f64]) {
        let (mut x1, mut x2, mut y1, mut y2) = (0.0, 0.0, 0.0, 0.0);
        for v in x.iter_mut() {
            let y = self.b[0] * *v + self.b[1] * x1 + self.b[2] * x2 - self.a[0] * y1 - self.a[1] * y2;
            x2 = x1;
            x1 = *v;
            y2 = y1;
            y1 = y;
            *v = y;
        }
    }
    /// |H(f)|
    pub fn mag(&self, fs: f64, f: f64) -> f64 {
        let w = 2.0 * PI * f / fs;
        let z1 = C64::from_polar(1.0, -w);
        let z2 = z1 * z1;
        let num = self.b[0] + self.b[1] * z1 + self.b[2] * z2;
        let den = 1.0 + self.a[0] * z1 + self.a[1] * z2;
        (num / den).norm()
    }
}

/// Explicit channel parameters. `nominal()` returns the frozen nominal conditions.
#[derive(Clone, Debug)]
pub struct Params {
    pub fs_tx: f64,
    pub fs_rx: f64,
    /// Clock offset of the sender and of the receiver (ppm).
    pub ppm_tx: f64,
    pub ppm_rx: f64,
    /// Drift of the sender clock (ppm per second).
    pub drift_ppm_s: f64,
    /// Digital gain before the speaker (dB).
    pub volume_db: f64,
    /// Phone limiter/compressor: slow modulation of the gain.
    pub gain_wobble_db: f64,
    pub gain_wobble_hz: f64,
    /// Non-linearity: y = x + a2 x² - a3 x³, then soft clipping at `speaker_clip`.
    pub a2: f64,
    pub a3: f64,
    pub speaker_clip: f64,
    /// Speaker response.
    pub spk_hp_hz: f64,
    pub spk_hp_q: f64,
    pub spk_hp2_hz: f64,
    pub spk_lp_hz: f64,
    pub spk_peaks: Vec<(f64, f64, f64)>, // (f, q, gain dB)
    /// Number and depth of the random ripples (drawn from the seed).
    pub ripple_count: usize,
    pub ripple_db: f64,
    /// Room.
    pub table_delay_ms: f64,
    pub table_db: f64,
    pub early_count: usize,
    pub early_ms: (f64, f64),
    pub early_db: (f64, f64),
    pub drr_db: f64,
    pub rt60_s: f64,
    pub tail_start_ms: f64,
    /// Gain of the acoustic path to the microphone (dB).
    pub path_gain_db: f64,
    /// Microphone response.
    pub mic_hp_hz: f64,
    pub mic_peak: (f64, f64, f64),
    pub mic_lp_hz: f64,
    /// Reference SNR: power of a full-scale 2 kHz sine through the linear chain,
    /// divided by the noise power in the 500 Hz - 16 kHz band.
    pub snr_ref_db: f64,
    /// Share of pink noise (room) in the noise power; the rest is white (microphone).
    pub pink_fraction: f64,
    /// Microphone full scale (hard clipping).
    pub mic_clip: f64,
    pub quant_bits: u32,
    /// Noise-only lead-in before the transmission, drawn in this interval (s).
    pub lead_s: (f64, f64),
    pub tail_s: f64,
    /// Drops the start of the transmission (late receiver), in seconds of transmission.
    pub late_start_s: f64,
}

impl Params {
    pub fn nominal() -> Self {
        Params {
            fs_tx: 48000.0,
            fs_rx: 44100.0,
            ppm_tx: 60.0,
            ppm_rx: -40.0,
            drift_ppm_s: 0.5,
            volume_db: 0.0,
            gain_wobble_db: 1.5,
            gain_wobble_hz: 0.3,
            a2: 0.02,
            a3: 0.12,
            speaker_clip: 1.1,
            spk_hp_hz: 800.0,
            spk_hp_q: 0.9,
            spk_hp2_hz: 400.0,
            spk_lp_hz: 11000.0,
            spk_peaks: vec![(3000.0, 1.5, 5.0), (7500.0, 3.0, -6.0)],
            ripple_count: 6,
            ripple_db: 3.0,
            table_delay_ms: 0.35,
            table_db: -4.0,
            early_count: 6,
            early_ms: (1.0, 12.0),
            early_db: (-26.0, -18.0),
            drr_db: 11.0,
            rt60_s: 0.3,
            tail_start_ms: 4.0,
            path_gain_db: -10.0,
            mic_hp_hz: 100.0,
            mic_peak: (11000.0, 2.0, 3.0),
            mic_lp_hz: 15000.0,
            snr_ref_db: 30.0,
            pink_fraction: 0.7,
            mic_clip: 1.0,
            quant_bits: 16,
            lead_s: (0.3, 2.0),
            tail_s: 1.0,
            late_start_s: 0.0,
        }
    }

    /// Fingerprint of the parameters, printed with every benchmark table.
    pub fn fingerprint(&self) -> String {
        let s = format!("{self:?}");
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for b in s.bytes() {
            h ^= b as u64;
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
        format!("{h:016x}")
    }
}

pub struct Output {
    pub samples: Vec<f32>,
    pub fs: f64,
    /// Time (s, receiver clock) at which the transmission starts to arrive.
    pub emission_start_s: f64,
}

fn db(x: f64) -> f64 {
    10f64.powf(x / 20.0)
}

fn fft_convolve(x: &[f64], h: &[f64]) -> Vec<f64> {
    let n = (x.len() + h.len() - 1).next_power_of_two();
    let mut pl = FftPlanner::<f64>::new();
    let f = pl.plan_fft_forward(n);
    let fi = pl.plan_fft_inverse(n);
    let mut a: Vec<C64> = x.iter().map(|&v| C64::new(v, 0.0)).collect();
    a.resize(n, C64::new(0.0, 0.0));
    let mut b: Vec<C64> = h.iter().map(|&v| C64::new(v, 0.0)).collect();
    b.resize(n, C64::new(0.0, 0.0));
    f.process(&mut a);
    f.process(&mut b);
    for (p, q) in a.iter_mut().zip(b.iter()) {
        *p *= q;
    }
    fi.process(&mut a);
    a.truncate(x.len() + h.len() - 1);
    a.iter().map(|c| c.re / n as f64).collect()
}

/// Room impulse response at `fs`.
pub fn room_ir(p: &Params, fs: f64, rng: &mut Rng) -> Vec<f64> {
    let len = ((p.rt60_s * 1.2 + 0.02) * fs) as usize;
    let mut h = vec![0f64; len];
    let d0 = (0.0005 * fs) as usize; // direct path: about 17 cm
    h[d0] = 1.0;
    let td = d0 + (p.table_delay_ms * 1e-3 * fs).round() as usize;
    h[td] += db(p.table_db);
    for _ in 0..p.early_count {
        let t = d0 + (rng.range(p.early_ms.0, p.early_ms.1) * 1e-3 * fs) as usize;
        let s = if rng.uniform() < 0.5 { -1.0 } else { 1.0 };
        h[t] += s * db(rng.range(p.early_db.0, p.early_db.1));
    }
    let t0 = d0 + (p.tail_start_ms * 1e-3 * fs) as usize;
    let mut tail = vec![0f64; len];
    let mut e = 0.0;
    for (i, v) in tail.iter_mut().enumerate().skip(t0) {
        let t = (i - t0) as f64 / fs;
        *v = rng.gauss() * (-6.907755 * t / p.rt60_s).exp();
        e += *v * *v;
    }
    let target = 10f64.powf(-p.drr_db / 10.0); // direct energy = 1
    let g = (target / e.max(1e-30)).sqrt();
    for (a, b) in h.iter_mut().zip(tail.iter()) {
        *a += g * b;
    }
    h
}

fn speaker_filters(p: &Params, fs: f64, rng: &mut Rng) -> Vec<Biquad> {
    let mut v = vec![
        Biquad::highpass(fs, p.spk_hp_hz, p.spk_hp_q),
        Biquad::highpass(fs, p.spk_hp2_hz, 0.707),
        Biquad::lowpass(fs, p.spk_lp_hz, 0.707),
    ];
    for &(f, q, g) in &p.spk_peaks {
        v.push(Biquad::peaking(fs, f, q, g));
    }
    for _ in 0..p.ripple_count {
        let f = 10f64.powf(rng.range(600f64.log10(), 15000f64.log10()));
        v.push(Biquad::peaking(fs, f, rng.range(2.0, 6.0), rng.range(-p.ripple_db, p.ripple_db)));
    }
    v
}

fn mic_filters(p: &Params, fs: f64) -> Vec<Biquad> {
    vec![
        Biquad::highpass(fs, p.mic_hp_hz, 0.707),
        Biquad::peaking(fs, p.mic_peak.0, p.mic_peak.1, p.mic_peak.2),
        Biquad::lowpass(fs, p.mic_lp_hz, 0.707),
    ]
}

/// Resampling with clock errors: 64-tap windowed sinc (Kaiser beta = 10),
/// 1024-phase table with linear interpolation.
fn clock_resample(x: &[f64], p: &Params) -> Vec<f64> {
    const H: isize = 32;
    const PH: usize = 1024;
    let taps = 2 * H as usize;
    let frx = p.fs_rx * (1.0 + p.ppm_rx * 1e-6);
    let ftx = p.fs_tx * (1.0 + p.ppm_tx * 1e-6);
    let cutoff = (p.fs_rx / p.fs_tx).min(1.0) * 0.9;
    let i0 = |v: f64| {
        let mut s = 1.0;
        let mut t = 1.0;
        for k in 1..40 {
            t *= (v / (2.0 * k as f64)).powi(2);
            s += t;
        }
        s
    };
    let beta = 10.0;
    let ib = i0(beta);
    // table[ph][j]: coefficient of sample i + j - H + 1 for the fraction ph / PH
    let mut table = vec![0f64; (PH + 1) * taps];
    for ph in 0..=PH {
        let frac = ph as f64 / PH as f64;
        for j in 0..taps {
            let d = frac - (j as f64 - H as f64 + 1.0);
            let s = if d.abs() < 1e-12 { 1.0 } else { (PI * cutoff * d).sin() / (PI * cutoff * d) };
            let r = d / H as f64;
            let w = if r.abs() >= 1.0 { 0.0 } else { i0(beta * (1.0 - r * r).sqrt()) / ib };
            table[ph * taps + j] = cutoff * s * w;
        }
    }
    let dur = x.len() as f64 / ftx;
    let n_out = (dur * frx) as usize;
    let mut y = Vec::with_capacity(n_out);
    for m in 0..n_out {
        let t = m as f64 / frx;
        let pos = p.fs_tx * (t * (1.0 + p.ppm_tx * 1e-6) + 0.5 * p.drift_ppm_s * 1e-6 * t * t);
        let i = pos.floor() as isize;
        let fp = (pos - i as f64) * PH as f64;
        let ph = fp.floor() as usize;
        let a = fp - ph as f64;
        let r0 = &table[ph * taps..(ph + 1) * taps];
        let r1 = &table[(ph + 1) * taps..(ph + 2) * taps];
        let mut acc = 0.0;
        for j in 0..taps {
            let idx = i + j as isize - H + 1;
            if idx < 0 || idx as usize >= x.len() {
                continue;
            }
            acc += x[idx as usize] * (r0[j] + a * (r1[j] - r0[j]));
        }
        y.push(acc);
    }
    y
}

fn pink_noise(n: usize, rng: &mut Rng) -> Vec<f64> {
    // Paul Kellet's filter
    let (mut b0, mut b1, mut b2, mut b3, mut b4, mut b5, mut b6) = (0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
    (0..n)
        .map(|_| {
            let w = rng.gauss();
            b0 = 0.99886 * b0 + w * 0.0555179;
            b1 = 0.99332 * b1 + w * 0.0750759;
            b2 = 0.96900 * b2 + w * 0.1538520;
            b3 = 0.86650 * b3 + w * 0.3104856;
            b4 = 0.55000 * b4 + w * 0.5329522;
            b5 = -0.7616 * b5 - w * 0.0168980;
            let o = b0 + b1 + b2 + b3 + b4 + b5 + b6 + w * 0.5362;
            b6 = w * 0.115926;
            o
        })
        .collect()
}

fn band_power(x: &[f64], fs: f64, lo: f64, hi: f64) -> f64 {
    let n = x.len().min(1 << 18).next_power_of_two() / 2;
    let n = n.max(1024);
    let mut pl = FftPlanner::<f64>::new();
    let f = pl.plan_fft_forward(n);
    let mut acc = 0.0;
    let mut cnt = 0.0;
    for seg in x.chunks_exact(n).take(8) {
        let mut a: Vec<C64> = seg.iter().map(|&v| C64::new(v, 0.0)).collect();
        f.process(&mut a);
        let mut s = 0.0;
        for (k, c) in a.iter().enumerate().take(n / 2) {
            let fk = k as f64 * fs / n as f64;
            if fk >= lo && fk <= hi {
                s += 2.0 * c.norm_sqr();
            }
        }
        acc += s / (n as f64 * n as f64);
        cnt += 1.0;
    }
    acc / cnt
}

/// Runs `tx` (sampled at `p.fs_tx`) through the channel. Deterministic for a given seed.
pub fn run(tx: &[f32], p: &Params, seed: u64) -> Output {
    let mut rng = Rng::new(seed);
    let fs = p.fs_tx;
    let late = (p.late_start_s * fs) as usize;
    let tx = &tx[late.min(tx.len())..];
    // 1. volume, limiter, non-linearity
    let g = db(p.volume_db);
    let ph0 = rng.range(0.0, 2.0 * PI);
    let mut x: Vec<f64> = tx
        .iter()
        .enumerate()
        .map(|(n, &v)| {
            let t = n as f64 / fs;
            let w = db(p.gain_wobble_db * (2.0 * PI * p.gain_wobble_hz * t + ph0).sin());
            let u = v as f64 * g * w;
            let y = u + p.a2 * u * u - p.a3 * u * u * u;
            p.speaker_clip * (y / p.speaker_clip).tanh()
        })
        .collect();
    // 2. speaker response
    let spk = speaker_filters(p, fs, &mut rng);
    for b in &spk {
        b.run(&mut x);
    }
    // 3. room
    let ir = room_ir(p, fs, &mut rng);
    let x = fft_convolve(&x, &ir);
    // 4. clocks and sample-rate change
    let mut y = clock_resample(&x, p);
    // 5. path and microphone
    let pg = db(p.path_gain_db);
    for v in y.iter_mut() {
        *v *= pg;
    }
    let mic = mic_filters(p, p.fs_rx);
    for b in &mic {
        b.run(&mut y);
    }
    // 6. noise, set from the reference SNR
    let mut href = pg;
    for b in &spk[..3 + p.spk_peaks.len()] {
        href *= b.mag(fs, 2000.0);
    }
    for b in &mic {
        href *= b.mag(p.fs_rx, 2000.0);
    }
    let p_ref = 0.5 * href * href;
    let lead = (rng.range(p.lead_s.0, p.lead_s.1) * p.fs_rx) as usize;
    let tail = (p.tail_s * p.fs_rx) as usize;
    let n = lead + y.len() + tail;
    let pink = pink_noise(n, &mut rng);
    let white: Vec<f64> = (0..n).map(|_| rng.gauss()).collect();
    let pp = band_power(&pink, p.fs_rx, 500.0, 16000.0);
    let pw = band_power(&white, p.fs_rx, 500.0, 16000.0);
    let target = p_ref / 10f64.powf(p.snr_ref_db / 10.0);
    let kp = (target * p.pink_fraction / pp).sqrt();
    let kw = (target * (1.0 - p.pink_fraction) / pw).sqrt();
    let q = (1u64 << (p.quant_bits - 1)) as f64;
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let s = if i >= lead && i < lead + y.len() { y[i - lead] } else { 0.0 };
        let v = s + kp * pink[i] + kw * white[i];
        let v = v.clamp(-p.mic_clip, p.mic_clip);
        out.push(((v * q).round() / q) as f32);
    }
    Output { samples: out, fs: p.fs_rx, emission_start_s: lead as f64 / p.fs_rx }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn deterministic_and_noise_level() {
        let p = Params::nominal();
        let tx: Vec<f32> = (0..48000).map(|n| 0.0 * n as f32).collect();
        let a = run(&tx, &p, 1);
        let b = run(&tx, &p, 1);
        assert_eq!(a.samples, b.samples);
        let c = run(&tx, &p, 2);
        assert_ne!(a.samples, c.samples);
    }
    #[test]
    fn clock_offset_shifts_length() {
        let mut p = Params::nominal();
        p.fs_rx = 48000.0;
        p.ppm_tx = 0.0;
        p.ppm_rx = 1000.0;
        p.drift_ppm_s = 0.0;
        let x = vec![0.0; 48000];
        let y = clock_resample(&x, &p);
        assert!((y.len() as i64 - 48048).abs() <= 1, "{}", y.len());
    }
}
