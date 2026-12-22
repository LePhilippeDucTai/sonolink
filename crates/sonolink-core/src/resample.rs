//! Windowed-sinc fractional resampler.
//!
//! Used for three things: converting between the 48 kHz modem rate and a
//! 44.1 kHz device, undoing the clock drift measured on a frame, and
//! simulating both effects in the test channel.

const HALF_WIDTH: usize = 32;
const PHASES: usize = 512;
const KAISER_BETA: f64 = 9.0;

fn bessel_i0(x: f64) -> f64 {
    let (mut sum, mut term, mut k) = (1.0, 1.0, 1.0);
    while term > 1e-12 * sum {
        term *= (x / (2.0 * k)) * (x / (2.0 * k));
        sum += term;
        k += 1.0;
    }
    sum
}

/// Interpolation kernel: Kaiser-windowed sinc, tabulated per fractional phase.
#[derive(Clone)]
pub struct SincKernel {
    /// `(PHASES + 1)` rows of `2 * HALF_WIDTH` taps.
    table: Vec<f32>,
}

impl SincKernel {
    /// `cutoff` is the low-pass corner as a fraction of the input Nyquist
    /// frequency (0 < cutoff <= 1).
    pub fn new(cutoff: f64) -> Self {
        let taps = 2 * HALF_WIDTH;
        let mut table = vec![0f32; (PHASES + 1) * taps];
        let i0_beta = bessel_i0(KAISER_BETA);
        for phase in 0..=PHASES {
            let frac = phase as f64 / PHASES as f64;
            let row = &mut table[phase * taps..(phase + 1) * taps];
            let mut sum = 0.0;
            let mut vals = [0f64; 2 * HALF_WIDTH];
            for (j, v) in vals.iter_mut().enumerate() {
                // Tap j multiplies x[i + j - HALF_WIDTH + 1]; distance to the
                // interpolation point i + frac:
                let u = j as f64 - (HALF_WIDTH as f64 - 1.0) - frac;
                let r = u / HALF_WIDTH as f64;
                let window = if r.abs() >= 1.0 {
                    0.0
                } else {
                    bessel_i0(KAISER_BETA * (1.0 - r * r).sqrt()) / i0_beta
                };
                let x = std::f64::consts::PI * cutoff * u;
                let sinc = if x.abs() < 1e-9 { 1.0 } else { x.sin() / x };
                *v = cutoff * sinc * window;
                sum += *v;
            }
            // Unit DC gain for every phase.
            for (o, v) in row.iter_mut().zip(vals) {
                *o = (v / sum) as f32;
            }
        }
        SincKernel { table }
    }

    /// Kernel for converting `in_rate` to `out_rate` (anti-aliasing when decimating).
    pub fn for_rates(in_rate: f64, out_rate: f64) -> Self {
        Self::new(0.9 * (out_rate / in_rate).min(1.0))
    }

    /// Number of input samples needed on each side of the interpolation point.
    pub const fn half_width() -> usize {
        HALF_WIDTH
    }

    /// Value of the signal at fractional index `pos`. Samples outside `x` count as zero.
    #[inline]
    pub fn interp(&self, x: &[f32], pos: f64) -> f32 {
        let taps = 2 * HALF_WIDTH;
        let base = pos.floor();
        let frac = pos - base;
        let pf = frac * PHASES as f64;
        let p0 = pf as usize;
        let w1 = (pf - p0 as f64) as f32;
        let w0 = 1.0 - w1;
        let row0 = &self.table[p0 * taps..(p0 + 1) * taps];
        let row1 = &self.table[(p0 + 1) * taps..(p0 + 2) * taps];
        let first = base as i64 - (HALF_WIDTH as i64 - 1);
        let mut acc = 0f32;
        if first >= 0 && (first as usize + taps) <= x.len() {
            let xs = &x[first as usize..first as usize + taps];
            for j in 0..taps {
                acc += xs[j] * (w0 * row0[j] + w1 * row1[j]);
            }
        } else {
            for j in 0..taps {
                let idx = first + j as i64;
                if idx >= 0 && (idx as usize) < x.len() {
                    acc += x[idx as usize] * (w0 * row0[j] + w1 * row1[j]);
                }
            }
        }
        acc
    }
}

/// Resample a whole buffer. `step` is the input-sample advance per output
/// sample (`in_rate / out_rate`, times `1 + ppm * 1e-6` to model a fast
/// input clock).
pub fn resample(x: &[f32], step: f64, kernel: &SincKernel) -> Vec<f32> {
    let n = (x.len() as f64 / step).floor() as usize;
    (0..n).map(|i| kernel.interp(x, i as f64 * step)).collect()
}

/// Streaming fixed-ratio resampler.
pub struct Resampler {
    kernel: SincKernel,
    step: f64,
    /// Input history; `buf[0]` has absolute input index `base`.
    buf: Vec<f32>,
    base: u64,
    /// Absolute input position of the next output sample.
    pos: f64,
}

impl Resampler {
    pub fn new(in_rate: u32, out_rate: u32) -> Self {
        Resampler {
            kernel: SincKernel::for_rates(in_rate as f64, out_rate as f64),
            step: in_rate as f64 / out_rate as f64,
            buf: Vec::new(),
            base: 0,
            pos: 0.0,
        }
    }

    /// Feed input samples, append the output samples that are now computable.
    pub fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        self.buf.extend_from_slice(input);
        let end = self.base as f64 + self.buf.len() as f64 - HALF_WIDTH as f64 - 1.0;
        while self.pos < end {
            out.push(self.kernel.interp(&self.buf, self.pos - self.base as f64));
            self.pos += self.step;
        }
        let keep_from = (self.pos.floor() as u64).saturating_sub(HALF_WIDTH as u64 + 1);
        if keep_from > self.base + 8192 {
            self.buf.drain(..(keep_from - self.base) as usize);
            self.base = keep_from;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(freq: f64, rate: f64, n: usize) -> Vec<f32> {
        (0..n).map(|i| (2.0 * std::f64::consts::PI * freq * i as f64 / rate).sin() as f32).collect()
    }

    fn rms_error(a: &[f32], b: &[f32], skip: usize) -> f64 {
        let n = a.len().min(b.len());
        let e: f64 = (skip..n - skip).map(|i| ((a[i] - b[i]) as f64).powi(2)).sum();
        (e / (n - 2 * skip) as f64).sqrt()
    }

    #[test]
    fn rate_conversion_preserves_in_band_tones() {
        for (fin, fout) in [(48000.0, 44100.0), (44100.0, 48000.0)] {
            let kernel = SincKernel::for_rates(fin, fout);
            for freq in [500.0, 3000.0, 9000.0, 12000.0] {
                let x = tone(freq, fin, 8000);
                let y = resample(&x, fin / fout, &kernel);
                let want = tone(freq, fout, y.len());
                let err = rms_error(&y, &want, 100);
                assert!(err < 2e-4, "{fin}->{fout} at {freq} Hz: rms error {err}");
            }
        }
    }

    #[test]
    fn streaming_matches_one_shot() {
        let x = tone(4000.0, 44100.0, 30_000);
        let kernel = SincKernel::for_rates(44100.0, 48000.0);
        let whole = resample(&x, 44100.0 / 48000.0, &kernel);
        let mut rs = Resampler::new(44100, 48000);
        let mut out = Vec::new();
        for chunk in x.chunks(777) {
            rs.process(chunk, &mut out);
        }
        assert!(out.len() > whole.len() - 100);
        for i in 0..out.len() {
            assert!((out[i] - whole[i]).abs() < 1e-5, "sample {i}");
        }
    }

    #[test]
    fn small_drift_is_reversible() {
        let x = tone(7000.0, 48000.0, 20_000);
        let kernel = SincKernel::new(0.9);
        let stretched = resample(&x, 1.0 + 150e-6, &kernel);
        let back = resample(&stretched, 1.0 / (1.0 + 150e-6), &kernel);
        assert!(rms_error(&back, &x, 200) < 5e-4);
    }
}
