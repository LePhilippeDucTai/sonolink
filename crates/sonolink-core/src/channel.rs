//! Simulated acoustic channel for automated tests.
//!
//! Chain: room impulse response -> transducer low-pass -> sample-rate
//! conversion and clock drift -> gain -> leading/trailing silence ->
//! additive white Gaussian noise -> periodic noise bursts.

use crate::resample::{resample, SincKernel};
use crate::util::Rng;
use rustfft::num_complex::Complex32;
use rustfft::FftPlanner;

/// Parameters of a synthetic room impulse response.
#[derive(Clone, Copy, Debug)]
pub struct Room {
    /// Reverberation time (decay by 60 dB) in seconds.
    pub rt60_s: f32,
    /// Direct-to-reverberant energy ratio in dB (higher = drier).
    pub drr_db: f32,
    pub seed: u64,
}

impl Room {
    /// Impulse response at `rate` Hz: unit direct path, a few early
    /// reflections, then an exponentially decaying diffuse tail.
    pub fn impulse_response(&self, rate: u32) -> Vec<f32> {
        let mut rng = Rng::new(self.seed);
        let fs = rate as f32;
        let len = (self.rt60_s * fs) as usize;
        let mut h = vec![0f32; len.max(1)];
        // Early reflections between 1 and 20 ms.
        for _ in 0..6 {
            let delay = ((0.001 + 0.019 * rng.uniform() as f32) * fs) as usize;
            let amp = 0.2 + 0.4 * rng.uniform() as f32;
            let sign = if rng.uniform() < 0.5 { -1.0 } else { 1.0 };
            if delay < h.len() {
                h[delay] += sign * amp;
            }
        }
        // Diffuse tail from 5 ms on: Gaussian noise with a 60 dB decay over rt60.
        let start = (0.005 * fs) as usize;
        let decay = 6.9078 / (self.rt60_s * fs);
        for (i, tap) in h.iter_mut().enumerate().skip(start) {
            *tap += 0.3 * rng.gaussian() as f32 * (-decay * i as f32).exp();
        }
        // Scale reflections and tail to the requested direct-to-reverberant ratio.
        let reverb_energy: f32 = h.iter().map(|x| x * x).sum();
        let gain = (10f32.powf(-self.drr_db / 10.0) / reverb_energy.max(1e-12)).sqrt();
        for tap in h.iter_mut() {
            *tap *= gain;
        }
        h[0] += 1.0;
        h
    }
}

#[derive(Clone, Debug)]
pub struct Channel {
    /// Sample rate of the transmitting device (rate of the input samples).
    pub tx_rate: u32,
    /// Sample rate of the receiving device (rate of the output samples).
    pub rx_rate: u32,
    /// Receiver clock error in parts per million (positive = receiver clock fast).
    pub ppm: f64,
    pub room: Option<Room>,
    /// Low-pass corner in Hz modelling a band-limited microphone or speaker.
    pub lowpass_hz: Option<f32>,
    /// Noise bursts (clicks, keystrokes): `(period s, duration s, RMS level
    /// relative to the signal RMS)`.
    pub bursts: Option<(f32, f32, f32)>,
    /// In-band SNR in dB: mean signal power over the noise power falling in
    /// `noise_band_hz`. `None` disables the noise.
    pub snr_db: Option<f32>,
    /// Bandwidth used by the SNR definition (the profile bandwidth).
    pub noise_band_hz: f32,
    /// Linear gain applied to the signal (models a low playback volume).
    pub gain: f32,
    /// Noise-only time before and after the signal, in seconds.
    pub lead_s: f32,
    pub tail_s: f32,
    pub seed: u64,
}

impl Channel {
    /// A transparent 48 kHz channel.
    pub fn clean() -> Self {
        Channel {
            tx_rate: 48_000,
            rx_rate: 48_000,
            ppm: 0.0,
            room: None,
            lowpass_hz: None,
            bursts: None,
            snr_db: None,
            noise_band_hz: 5000.0,
            gain: 1.0,
            lead_s: 0.3,
            tail_s: 0.3,
            seed: 1,
        }
    }

    pub fn awgn(snr_db: f32, band_hz: f32) -> Self {
        Channel { snr_db: Some(snr_db), noise_band_hz: band_hz, ..Channel::clean() }
    }

    /// Pass `signal` (at `tx_rate`) through the channel; returns samples at `rx_rate`.
    pub fn apply(&self, signal: &[f32]) -> Vec<f32> {
        let mut x = match &self.room {
            Some(room) => convolve(signal, &room.impulse_response(self.tx_rate)),
            None => signal.to_vec(),
        };
        if let Some(corner) = self.lowpass_hz {
            x = convolve(&x, &lowpass_fir(corner / self.tx_rate as f32, 255));
        }
        if self.tx_rate != self.rx_rate || self.ppm != 0.0 {
            // A receiver clock running fast takes more samples per second of sound.
            let rx_true = self.rx_rate as f64 * (1.0 + self.ppm * 1e-6);
            let kernel = SincKernel::for_rates(self.tx_rate as f64, rx_true);
            x = resample(&x, self.tx_rate as f64 / rx_true, &kernel);
        }
        for s in x.iter_mut() {
            *s *= self.gain;
        }
        let power = x.iter().map(|&s| (s as f64) * (s as f64)).sum::<f64>() / x.len().max(1) as f64;
        let lead = (self.lead_s * self.rx_rate as f32) as usize;
        let tail = (self.tail_s * self.rx_rate as f32) as usize;
        let mut out = vec![0f32; lead];
        out.extend_from_slice(&x);
        out.extend(std::iter::repeat(0f32).take(tail));
        if let Some(snr_db) = self.snr_db {
            // White noise over the whole Nyquist band; only the share inside
            // the signal band counts towards the SNR.
            let nyquist = self.rx_rate as f64 / 2.0;
            let in_band_noise = power / 10f64.powf(snr_db as f64 / 10.0);
            let sigma = (in_band_noise * nyquist / self.noise_band_hz as f64).sqrt();
            let mut rng = Rng::new(self.seed);
            for s in out.iter_mut() {
                *s += (sigma * rng.gaussian()) as f32;
            }
        }
        if let Some((period_s, duration_s, level)) = self.bursts {
            let mut rng = Rng::new(self.seed ^ 0xB0B0);
            let period = (period_s * self.rx_rate as f32) as usize;
            let duration = (duration_s * self.rx_rate as f32) as usize;
            let sigma = level as f64 * power.sqrt();
            let mut start = period / 3;
            while start + duration < out.len() {
                for s in out[start..start + duration].iter_mut() {
                    *s += (sigma * rng.gaussian()) as f32;
                }
                start += period;
            }
        }
        out
    }
}

/// Linear-phase low-pass FIR (Hamming-windowed sinc). `corner` is in cycles per sample.
pub fn lowpass_fir(corner: f32, taps: usize) -> Vec<f32> {
    let mid = (taps - 1) as f64 / 2.0;
    let fc = corner as f64;
    let mut h: Vec<f64> = (0..taps)
        .map(|i| {
            let t = i as f64 - mid;
            let sinc = if t.abs() < 1e-9 { 2.0 * fc } else { (2.0 * std::f64::consts::PI * fc * t).sin() / (std::f64::consts::PI * t) };
            let window = 0.54 - 0.46 * (2.0 * std::f64::consts::PI * i as f64 / (taps - 1) as f64).cos();
            sinc * window
        })
        .collect();
    let sum: f64 = h.iter().sum();
    for v in h.iter_mut() {
        *v /= sum;
    }
    h.into_iter().map(|v| v as f32).collect()
}

/// FFT overlap-add convolution of `x` with `h`. Output length: `x.len() + h.len() - 1`.
pub fn convolve(x: &[f32], h: &[f32]) -> Vec<f32> {
    let size = (2 * h.len()).next_power_of_two().max(4096);
    let hop = size - h.len() + 1;
    let mut planner = FftPlanner::<f32>::new();
    let fwd = planner.plan_fft_forward(size);
    let inv = planner.plan_fft_inverse(size);
    let mut hf: Vec<Complex32> = h.iter().map(|&v| Complex32::new(v, 0.0)).collect();
    hf.resize(size, Complex32::default());
    fwd.process(&mut hf);
    let mut out = vec![0f32; x.len() + h.len() - 1];
    let mut block = vec![Complex32::default(); size];
    let norm = 1.0 / size as f32;
    for (b, chunk) in x.chunks(hop).enumerate() {
        block.fill(Complex32::default());
        for (dst, &src) in block.iter_mut().zip(chunk) {
            *dst = Complex32::new(src, 0.0);
        }
        fwd.process(&mut block);
        for (v, hv) in block.iter_mut().zip(&hf) {
            *v *= hv;
        }
        inv.process(&mut block);
        let start = b * hop;
        for (i, v) in block.iter().enumerate() {
            if start + i < out.len() {
                out[start + i] += v.re * norm;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fft_convolution_matches_direct_form() {
        let mut rng = Rng::new(5);
        let x: Vec<f32> = (0..9000).map(|_| rng.gaussian() as f32).collect();
        let h: Vec<f32> = (0..700).map(|_| rng.gaussian() as f32).collect();
        let fast = convolve(&x, &h);
        for &n in &[0usize, 1, 699, 700, 4500, 8999, 9698] {
            let mut want = 0f64;
            for (j, &hv) in h.iter().enumerate() {
                if n >= j && n - j < x.len() {
                    want += hv as f64 * x[n - j] as f64;
                }
            }
            assert!((fast[n] as f64 - want).abs() < 1e-2, "n={n}: {} vs {want}", fast[n]);
        }
    }

    #[test]
    fn room_has_requested_direct_to_reverberant_ratio() {
        let room = Room { rt60_s: 0.3, drr_db: 6.0, seed: 3 };
        let h = room.impulse_response(48_000);
        let direct = h[0] * h[0];
        let reverb: f32 = h[1..].iter().map(|x| x * x).sum();
        let drr = 10.0 * (direct / reverb).log10();
        assert!((drr - 6.0).abs() < 0.5, "drr {drr}");
    }

    #[test]
    fn noise_level_matches_the_in_band_snr_definition() {
        let x: Vec<f32> = (0..48_000).map(|i| (i as f32 * 0.3).sin() * 0.5).collect();
        let ch = Channel { lead_s: 0.0, tail_s: 0.0, ..Channel::awgn(10.0, 6000.0) };
        let y = ch.apply(&x);
        let noise: f64 =
            y.iter().zip(&x).map(|(a, b)| ((a - b) as f64).powi(2)).sum::<f64>() / x.len() as f64;
        // Signal power 0.125; in-band noise 0.0125; band is a quarter of Nyquist.
        assert!((noise / 0.05 - 1.0).abs() < 0.05, "noise power {noise}");
    }
}
