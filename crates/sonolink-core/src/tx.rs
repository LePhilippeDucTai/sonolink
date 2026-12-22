//! Transmitter: packets -> LDPC codewords -> OFDM frames -> samples.

use crate::fec::{self, bytes_to_bits};
use crate::ofdm::{data_scale, pilot_value, training_values, OfdmEngine};
use crate::packet::Packet;
use crate::profile::{Profile, ProfileId, NFFT, PREAMBLE_BOOST, SAMPLE_RATE};
use crate::session::TxSession;
use crate::util::mix64;
use rustfft::num_complex::Complex32;

/// Turns the packets of one frame into audio samples.
pub struct Modulator {
    profile: &'static Profile,
    engine: OfdmEngine,
    training: Vec<Complex32>,
    perm: Vec<u32>,
    /// Amplitude weight of every active carrier (spectral tilt), or `None` for a flat spectrum.
    weights: Option<Vec<f32>>,
}

/// Carrier weights of a spectrum falling by `db_per_octave` from the lowest
/// carrier upwards, normalised to keep the signal power unchanged.
fn tilt_weights(profile: &Profile, db_per_octave: f32) -> Option<Vec<f32>> {
    if db_per_octave == 0.0 {
        return None;
    }
    let first = profile.carriers[0] as f32;
    let mut w: Vec<f32> = profile
        .carriers
        .iter()
        .map(|&k| 10f32.powf(-db_per_octave * (k as f32 / first).log2() / 20.0))
        .collect();
    let mean_power = w.iter().map(|x| x * x).sum::<f32>() / w.len() as f32;
    let norm = 1.0 / mean_power.sqrt();
    w.iter_mut().for_each(|x| *x *= norm);
    Some(w)
}

impl Modulator {
    pub fn new(id: ProfileId) -> Self {
        let profile = id.profile();
        Modulator {
            profile,
            engine: OfdmEngine::new(),
            training: training_values(profile),
            perm: fec::interleaver(profile.rate.n()),
            weights: None,
        }
    }

    /// Attenuate the high frequencies by `db_per_octave` (0 = flat, 3 = the
    /// slope of pink noise). The sound gets softer; the upper carriers lose
    /// signal-to-noise ratio and the lower ones gain some. The preamble is
    /// tilted the same way, so the receiver sees the tilt as part of the
    /// channel and needs no setting.
    pub fn set_tilt(&mut self, db_per_octave: f32) {
        self.weights = tilt_weights(self.profile, db_per_octave);
        self.training = training_values(self.profile);
        if let Some(w) = &self.weights {
            for (t, w) in self.training.iter_mut().zip(w) {
                *t *= *w;
            }
        }
    }

    pub fn profile(&self) -> &'static Profile {
        self.profile
    }

    /// Modulate one frame. `packets` must hold exactly
    /// `profile.codewords_per_frame` packets. Output: `profile.frame_len`
    /// samples at 48 kHz, peak at most 1.0.
    pub fn modulate_frame(&mut self, packets: &[Packet]) -> Vec<f32> {
        let p = self.profile;
        assert_eq!(packets.len(), p.codewords_per_frame);
        let n = p.rate.n();

        // Coded, scrambled, interleaved bit stream of the frame.
        let total_bits = p.payload_symbols * p.bits_per_symbol;
        let mut stream = vec![0u8; total_bits];
        for (slot, packet) in packets.iter().enumerate() {
            let bits = bytes_to_bits(&fec::encode(p.rate, packet));
            let scramble = fec::scramble_bits(slot, n);
            for i in 0..n {
                stream[slot * n + self.perm[i] as usize] = bits[i] ^ scramble[i];
            }
        }
        for (i, bit) in stream.iter_mut().enumerate().skip(packets.len() * n) {
            *bit = (mix64(i as u64 ^ 0xFA_D000_0000) & 1) as u8;
        }

        let scale = data_scale(p);
        let mut out = Vec::with_capacity(p.frame_len);

        // Preamble: cyclic prefix + two identical training symbols.
        let mut train = Vec::with_capacity(NFFT);
        self.engine.synth(&p.carriers, &self.training, scale * PREAMBLE_BOOST, 0, &mut train);
        out.extend_from_slice(&train[NFFT - p.cp..]);
        out.extend_from_slice(&train);
        out.extend_from_slice(&train);

        // Payload symbols.
        let bps = p.modulation.bits();
        let mut values = vec![Complex32::default(); p.carriers.len()];
        for m in 0..p.payload_symbols {
            let sym_bits = &stream[m * p.bits_per_symbol..(m + 1) * p.bits_per_symbol];
            for (j, &pos) in p.pilot_pos.iter().enumerate() {
                values[pos] = Complex32::new(pilot_value(m, j), 0.0);
            }
            for (j, &pos) in p.data_pos.iter().enumerate() {
                values[pos] = p.modulation.map(&sym_bits[j * bps..(j + 1) * bps]);
            }
            if let Some(w) = &self.weights {
                for (v, w) in values.iter_mut().zip(w) {
                    *v *= *w;
                }
            }
            self.engine.synth(&p.carriers, &values, scale, p.symbol_cp(m), &mut out);
        }
        for s in out.iter_mut() {
            *s = s.clamp(-1.0, 1.0);
        }
        debug_assert_eq!(out.len(), p.frame_len);
        out
    }
}

/// How long the sender keeps transmitting.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Duration {
    /// Stop once `redundancy` times the source symbols were sent (>= 1.0).
    Redundancy(f32),
    /// Never stop (carousel); the receiver can join at any time.
    Forever,
}

/// Drives a [`TxSession`] through a [`Modulator`], frame by frame.
pub struct Transmitter {
    session: TxSession,
    modulator: Modulator,
    duration: Duration,
    frame_idx: u64,
    data_sent: u64,
    data_target: u64,
    finished: bool,
}

/// Minimum number of frames of any transmission (covers tiny and empty files).
pub const MIN_FRAMES: u64 = 3;

impl Transmitter {
    pub fn new(session: TxSession, profile: ProfileId, duration: Duration) -> Self {
        let k = session.source_symbols();
        let data_target = match duration {
            Duration::Redundancy(r) => (k as f64 * r.max(1.0) as f64).ceil() as u64 + 8,
            Duration::Forever => u64::MAX,
        };
        Transmitter {
            session,
            modulator: Modulator::new(profile),
            duration,
            frame_idx: 0,
            data_sent: 0,
            data_target,
            finished: false,
        }
    }

    /// See [`Modulator::set_tilt`]. Call before the first frame.
    pub fn set_tilt(&mut self, db_per_octave: f32) {
        self.modulator.set_tilt(db_per_octave);
    }

    pub fn profile(&self) -> &'static Profile {
        self.modulator.profile()
    }

    pub fn session(&self) -> &TxSession {
        &self.session
    }

    fn frame_has_meta(&self, frame_idx: u64) -> bool {
        frame_idx < 2 || frame_idx % self.profile().meta_period as u64 == 0
    }

    /// Total number of frames, or `None` for an endless transmission.
    pub fn total_frames(&self) -> Option<u64> {
        if self.duration == Duration::Forever {
            return None;
        }
        if self.session.source_symbols() == 0 {
            return Some(MIN_FRAMES);
        }
        let c = self.profile().codewords_per_frame as u64;
        let (mut frames, mut sent) = (0u64, 0u64);
        while sent < self.data_target || frames < MIN_FRAMES {
            sent += if self.frame_has_meta(frames) { c - 1 } else { c };
            frames += 1;
        }
        Some(frames)
    }

    /// Total air time in seconds, or `None` for an endless transmission.
    pub fn total_duration_s(&self) -> Option<f64> {
        self.total_frames().map(|f| f as f64 * self.profile().frame_duration_s())
    }

    pub fn frames_sent(&self) -> u64 {
        self.frame_idx
    }

    /// Next frame of samples (48 kHz, peak <= 1.0), or `None` when done.
    pub fn next_frame(&mut self) -> Option<Vec<f32>> {
        if self.finished {
            return None;
        }
        let c = self.profile().codewords_per_frame;
        let empty = self.session.source_symbols() == 0;
        let mut packets = Vec::with_capacity(c);
        if empty || self.frame_has_meta(self.frame_idx) {
            packets.push(self.session.meta_packet());
        }
        while packets.len() < c {
            match self.session.next_data_packet() {
                Some(packet) => {
                    packets.push(packet);
                    self.data_sent += 1;
                }
                // Empty file: the header is the whole message.
                None => packets.push(self.session.meta_packet()),
            }
        }
        self.frame_idx += 1;
        let enough = empty || self.data_sent >= self.data_target;
        if self.duration != Duration::Forever && enough && self.frame_idx >= MIN_FRAMES {
            self.finished = true;
        }
        Some(self.modulator.modulate_frame(&packets))
    }
}

/// Modulate a whole transmission into memory, with silence around it.
/// Meant for tests and WAV output of small files.
pub fn modulate_all(session: TxSession, profile: ProfileId, redundancy: f32) -> Vec<f32> {
    modulate_all_tilted(session, profile, redundancy, 0.0)
}

/// [`modulate_all`] with a spectral tilt in dB per octave (see [`Modulator::set_tilt`]).
pub fn modulate_all_tilted(
    session: TxSession,
    profile: ProfileId,
    redundancy: f32,
    tilt_db_per_octave: f32,
) -> Vec<f32> {
    let mut tx = Transmitter::new(session, profile, Duration::Redundancy(redundancy));
    tx.set_tilt(tilt_db_per_octave);
    let pad = SAMPLE_RATE as usize / 4;
    let mut out = vec![0f32; pad];
    while let Some(frame) = tx.next_frame() {
        out.extend_from_slice(&frame);
    }
    out.extend(std::iter::repeat(0f32).take(pad));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profile::CLIP_RATIO;

    #[test]
    fn a_tilted_spectrum_decodes_without_any_receiver_setting() {
        let data: Vec<u8> = (0..6000u32).map(|i| (mix64(i as u64) & 0xff) as u8).collect();
        for id in ProfileId::ALL {
            let samples = modulate_all_tilted(TxSession::from_bytes("tilt.bin", &data), id, 1.5, 3.0);
            let mut rx = crate::rx::Receiver::new(SAMPLE_RATE);
            rx.push(&samples);
            rx.finish();
            let file = rx.take_result().expect("no result").expect("rejected");
            assert_eq!(file.data, data, "{}", id.name());
        }
    }

    #[test]
    fn tilt_weights_keep_the_power_and_follow_the_slope() {
        let p = ProfileId::Fast.profile();
        assert!(tilt_weights(p, 0.0).is_none());
        let w = tilt_weights(p, 3.0).unwrap();
        let power = w.iter().map(|x| x * x).sum::<f32>() / w.len() as f32;
        assert!((power - 1.0).abs() < 1e-4);
        // One octave above the first carrier: 3 dB down.
        let octave = p.carriers.iter().position(|&k| k >= 2 * p.carriers[0]).unwrap();
        let drop_db = 20.0 * (w[0] / w[octave]).log10();
        assert!((drop_db - 3.0).abs() < 0.05, "{drop_db}");
    }

    #[test]
    fn frames_have_the_expected_length_and_level() {
        for id in ProfileId::ALL {
          for tilt in [0.0, 3.0] {
            let data = vec![0u8; 3000];
            let mut tx =
                Transmitter::new(TxSession::from_bytes("zeros", &data), id, Duration::Redundancy(1.2));
            tx.set_tilt(tilt);
            let total = tx.total_frames().unwrap();
            let mut frames = 0;
            while let Some(frame) = tx.next_frame() {
                let p = id.profile();
                assert_eq!(frame.len(), p.frame_len);
                let payload = &frame[p.cp + 2 * NFFT..];
                assert_eq!(p.payload_offset(p.payload_symbols - 1) + NFFT, p.span());
                let rms = (payload.iter().map(|x| x * x).sum::<f32>() / payload.len() as f32).sqrt();
                assert!((rms * CLIP_RATIO - 1.0).abs() < 0.08, "{} payload rms {rms}", p.name());
                assert!(frame.iter().all(|s| s.abs() <= 1.0));
                frames += 1;
            }
            assert_eq!(frames, total);
            assert!(frames >= MIN_FRAMES);
          }
        }
    }
}
