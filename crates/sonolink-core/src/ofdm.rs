//! OFDM building blocks: FFT engine, constellations, training symbol.

use crate::profile::{Profile, NFFT};
use rustfft::num_complex::Complex32;
use rustfft::{Fft, FftPlanner};
use std::sync::Arc;

/// Constellation carried by every data carrier of a profile.
///
/// All constellations are Gray-coded PAM per axis and normalised to unit
/// average power. BPSK uses the in-phase axis only.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Modulation {
    Bpsk,
    Qpsk,
    Qam16,
    Qam64,
}

impl Modulation {
    /// Bits per carrier.
    pub fn bits(self) -> usize {
        match self {
            Modulation::Bpsk => 1,
            Modulation::Qpsk => 2,
            Modulation::Qam16 => 4,
            Modulation::Qam64 => 6,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Modulation::Bpsk => "BPSK",
            Modulation::Qpsk => "QPSK",
            Modulation::Qam16 => "16-QAM",
            Modulation::Qam64 => "64-QAM",
        }
    }

    fn axis_bits(self) -> usize {
        match self {
            Modulation::Bpsk | Modulation::Qpsk => 1,
            Modulation::Qam16 => 2,
            Modulation::Qam64 => 3,
        }
    }

    fn scale(self) -> f32 {
        match self {
            Modulation::Bpsk => 1.0,
            Modulation::Qpsk => std::f32::consts::FRAC_1_SQRT_2,
            Modulation::Qam16 => 1.0 / 10f32.sqrt(),
            Modulation::Qam64 => 1.0 / 42f32.sqrt(),
        }
    }

    /// Map `self.bits()` bits (0/1 values) to a constellation point.
    pub fn map(self, bits: &[u8]) -> Complex32 {
        let b = self.axis_bits();
        let s = self.scale();
        let i = pam_level(&bits[..b]) * s;
        if self == Modulation::Bpsk {
            return Complex32::new(i, 0.0);
        }
        let q = pam_level(&bits[b..2 * b]) * s;
        Complex32::new(i, q)
    }

    /// Nearest constellation point (hard decision).
    pub fn hard(self, y: Complex32) -> Complex32 {
        let b = self.axis_bits();
        let s = self.scale();
        let re = pam_slice(y.re / s, b) * s;
        if self == Modulation::Bpsk {
            return Complex32::new(re, 0.0);
        }
        Complex32::new(re, pam_slice(y.im / s, b) * s)
    }

    /// Max-log LLRs of the bits of one equalised symbol.
    ///
    /// `var_axis` is the noise variance per real axis of `y`. Positive LLR
    /// means bit 0 is more likely. Writes `self.bits()` values to `out`.
    pub fn llrs(self, y: Complex32, var_axis: f32, out: &mut [f32]) {
        let b = self.axis_bits();
        let s = self.scale();
        let inv = s * s / (2.0 * var_axis.max(1e-12));
        pam_llrs(y.re / s, b, inv, &mut out[..b]);
        if self != Modulation::Bpsk {
            pam_llrs(y.im / s, b, inv, &mut out[b..2 * b]);
        }
    }
}

fn gray_decode(g: usize) -> usize {
    let mut i = g;
    let mut s = g >> 1;
    while s != 0 {
        i ^= s;
        s >>= 1;
    }
    i
}

/// PAM level (odd integers -(L-1)..=(L-1)) for Gray-coded bits, MSB first.
fn pam_level(bits: &[u8]) -> f32 {
    let mut g = 0usize;
    for &bit in bits {
        g = (g << 1) | (bit & 1) as usize;
    }
    let levels = 1usize << bits.len();
    (2 * gray_decode(g)) as f32 - (levels - 1) as f32
}

fn pam_slice(v: f32, bits: usize) -> f32 {
    let levels = (1usize << bits) as f32;
    let idx = ((v + levels - 1.0) / 2.0).round().clamp(0.0, levels - 1.0);
    2.0 * idx - (levels - 1.0)
}

fn pam_llrs(v: f32, bits: usize, inv_two_var: f32, out: &mut [f32]) {
    let levels = 1usize << bits;
    for (j, o) in out.iter_mut().enumerate() {
        let shift = bits - 1 - j;
        let (mut d0, mut d1) = (f32::INFINITY, f32::INFINITY);
        for idx in 0..levels {
            let gray = idx ^ (idx >> 1);
            let lvl = (2 * idx) as f32 - (levels - 1) as f32;
            let d = (v - lvl) * (v - lvl);
            if (gray >> shift) & 1 == 0 {
                d0 = d0.min(d);
            } else {
                d1 = d1.min(d);
            }
        }
        *o = (d1 - d0) * inv_two_var;
    }
}

/// Forward and inverse FFT of size [`NFFT`] with reusable buffers.
pub struct OfdmEngine {
    fwd: Arc<dyn Fft<f32>>,
    inv: Arc<dyn Fft<f32>>,
    buf: Vec<Complex32>,
    scratch: Vec<Complex32>,
}

impl Default for OfdmEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl OfdmEngine {
    pub fn new() -> Self {
        let mut planner = FftPlanner::<f32>::new();
        let fwd = planner.plan_fft_forward(NFFT);
        let inv = planner.plan_fft_inverse(NFFT);
        let scratch_len = fwd.get_inplace_scratch_len().max(inv.get_inplace_scratch_len());
        OfdmEngine {
            fwd,
            inv,
            buf: vec![Complex32::default(); NFFT],
            scratch: vec![Complex32::default(); scratch_len],
        }
    }

    /// Synthesise one real OFDM symbol and append `cp + NFFT` samples to `out`.
    ///
    /// The sample RMS is `scale * sqrt(2 * sum |values|^2)`.
    pub fn synth(
        &mut self,
        carriers: &[usize],
        values: &[Complex32],
        scale: f32,
        cp: usize,
        out: &mut Vec<f32>,
    ) {
        self.buf.fill(Complex32::default());
        for (&k, &v) in carriers.iter().zip(values) {
            self.buf[k] = v;
            self.buf[NFFT - k] = v.conj();
        }
        self.inv.process_with_scratch(&mut self.buf, &mut self.scratch);
        out.extend(self.buf[NFFT - cp..].iter().map(|c| c.re * scale));
        out.extend(self.buf.iter().map(|c| c.re * scale));
    }

    /// Analyse `NFFT` samples and write the value of each carrier to `out`.
    ///
    /// Inverse of [`synth`](Self::synth): over an ideal channel `out = scale * values`.
    pub fn analyze(&mut self, samples: &[f32], carriers: &[usize], out: &mut [Complex32]) {
        debug_assert_eq!(samples.len(), NFFT);
        for (b, &s) in self.buf.iter_mut().zip(samples) {
            *b = Complex32::new(s, 0.0);
        }
        self.fwd.process_with_scratch(&mut self.buf, &mut self.scratch);
        let norm = 1.0 / NFFT as f32;
        for (o, &k) in out.iter_mut().zip(carriers) {
            *o = self.buf[k] * norm;
        }
    }
}

/// Carrier values of the training symbol: unit magnitude, quadratic
/// (Schroeder) phases. In the time domain this is a chirp sweeping the
/// profile band once per symbol, with a low crest factor.
pub fn training_values(p: &Profile) -> Vec<Complex32> {
    let k = p.carriers.len() as f64;
    (0..p.carriers.len())
        .map(|i| {
            let phase = p.chirp_sign as f64 * std::f64::consts::PI * (i * i) as f64 / k;
            Complex32::new(phase.cos() as f32, phase.sin() as f32)
        })
        .collect()
}

/// Per-carrier time-domain scale of payload symbols for a profile.
pub fn data_scale(p: &Profile) -> f32 {
    1.0 / (crate::profile::CLIP_RATIO * (2.0 * p.carriers.len() as f32).sqrt())
}

/// Known pilot value (+1 or -1) for pilot `pilot_idx` of payload symbol `symbol`.
pub fn pilot_value(symbol: usize, pilot_idx: usize) -> f32 {
    let h = crate::util::mix64(((symbol as u64) << 20) ^ pilot_idx as u64 ^ 0x9117_0000_0000);
    if h & 1 == 0 {
        1.0
    } else {
        -1.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profile::profiles;
    use crate::util::Rng;

    const ALL: [Modulation; 4] =
        [Modulation::Bpsk, Modulation::Qpsk, Modulation::Qam16, Modulation::Qam64];

    #[test]
    fn constellations_have_unit_power_and_round_trip() {
        for m in ALL {
            let nb = m.bits();
            let mut power = 0.0;
            for v in 0..(1usize << nb) {
                let bits: Vec<u8> = (0..nb).map(|j| ((v >> (nb - 1 - j)) & 1) as u8).collect();
                let s = m.map(&bits);
                power += s.norm_sqr();
                assert!((m.hard(s * 1.01) - s).norm() < 1e-5);
                let mut llr = vec![0f32; nb];
                m.llrs(s, 0.05, &mut llr);
                for j in 0..nb {
                    assert_eq!(llr[j] < 0.0, bits[j] == 1, "{m:?} v={v} bit {j}");
                }
            }
            assert!((power / (1 << nb) as f32 - 1.0).abs() < 1e-4, "{m:?}");
        }
    }

    #[test]
    fn gray_mapping_neighbours_differ_by_one_bit() {
        for bits in 1..=3usize {
            let levels = 1usize << bits;
            let mut by_level = vec![0usize; levels];
            for g in 0..levels {
                let b: Vec<u8> = (0..bits).map(|j| ((g >> (bits - 1 - j)) & 1) as u8).collect();
                let idx = ((pam_level(&b) + (levels - 1) as f32) / 2.0) as usize;
                by_level[idx] = g;
            }
            for w in by_level.windows(2) {
                assert_eq!((w[0] ^ w[1]).count_ones(), 1);
            }
        }
    }

    #[test]
    fn synth_analyze_round_trip() {
        let mut eng = OfdmEngine::new();
        let mut rng = Rng::new(3);
        for p in profiles() {
            let vals: Vec<Complex32> = (0..p.carriers.len())
                .map(|_| Complex32::new(rng.gaussian() as f32, rng.gaussian() as f32))
                .collect();
            let mut out = Vec::new();
            eng.synth(&p.carriers, &vals, 0.01, p.cp, &mut out);
            assert_eq!(out.len(), p.cp + NFFT);
            assert_eq!(out[..p.cp], out[NFFT..]);
            let mut back = vec![Complex32::default(); vals.len()];
            eng.analyze(&out[p.cp..], &p.carriers, &mut back);
            for (a, b) in vals.iter().zip(&back) {
                assert!((a * 0.01 - b).norm() < 1e-5);
            }
        }
    }

    #[test]
    fn preamble_peak_stays_below_full_scale() {
        let mut eng = OfdmEngine::new();
        for p in profiles() {
            let t = training_values(p);
            let mut out = Vec::new();
            eng.synth(&p.carriers, &t, data_scale(p) * crate::profile::PREAMBLE_BOOST, 0, &mut out);
            let peak = out.iter().fold(0f32, |a, &b| a.max(b.abs()));
            let rms = (out.iter().map(|x| x * x).sum::<f32>() / out.len() as f32).sqrt();
            println!("{:7} preamble rms {:.3} peak {:.3} crest {:.2}", p.name(), rms, peak, peak / rms);
            assert!(peak < 1.0, "{} preamble clips: {peak}", p.name());
        }
    }
}
