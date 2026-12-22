//! Transmission profiles: numerology, constellation and code rate.
//!
//! All profiles share the 48 kHz internal rate and an 8192-point FFT
//! (5.86 Hz carrier spacing, 171 ms symbols). Long symbols are what makes
//! the modem tolerate room reverberation: see `docs/DESIGN.md`. Profiles
//! differ by band, cyclic prefix, constellation and LDPC rate. The preamble chirp of each profile is
//! distinct, so the receiver identifies the profile from the preamble alone.

use crate::fec::CodeRate;
use crate::ofdm::Modulation;
use std::sync::OnceLock;

/// Internal modem sample rate. Devices at other rates are resampled.
pub const SAMPLE_RATE: u32 = 48_000;
/// FFT size of every OFDM symbol.
pub const NFFT: usize = 8192;
/// Target number of payload symbols per frame (sets the frame duration).
pub const TARGET_SYMBOLS: usize = 12;
/// One pilot every `PILOT_SPACING` active carriers.
pub const PILOT_SPACING: usize = 32;
/// Amplitude ratio of the preamble over payload symbols (RMS).
pub const PREAMBLE_BOOST: f32 = 1.5;
/// Payload peak-to-RMS clipping ratio: payload RMS is `1 / CLIP_RATIO` of full scale.
pub const CLIP_RATIO: f32 = 3.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ProfileId {
    Robust,
    Normal,
    Fast,
    Turbo,
}

impl ProfileId {
    pub const ALL: [ProfileId; 4] =
        [ProfileId::Robust, ProfileId::Normal, ProfileId::Fast, ProfileId::Turbo];

    pub fn name(self) -> &'static str {
        match self {
            ProfileId::Robust => "robust",
            ProfileId::Normal => "normal",
            ProfileId::Fast => "fast",
            ProfileId::Turbo => "turbo",
        }
    }

    pub fn from_name(name: &str) -> Option<ProfileId> {
        ProfileId::ALL.into_iter().find(|p| p.name() == name)
    }

    pub fn index(self) -> usize {
        self as usize
    }

    pub fn profile(self) -> &'static Profile {
        &profiles()[self.index()]
    }
}

/// A fully derived profile.
#[derive(Debug)]
pub struct Profile {
    pub id: ProfileId,
    /// First and last active carrier index (inclusive).
    pub k_lo: usize,
    pub k_hi: usize,
    /// Cyclic prefix length in samples (payload symbols and preamble).
    pub cp: usize,
    pub modulation: Modulation,
    pub rate: CodeRate,
    /// Sweep direction of the preamble chirp (+1 or -1).
    pub chirp_sign: f32,
    /// A session metadata packet replaces the first codeword every `meta_period` frames.
    pub meta_period: usize,

    // ---- derived ----
    /// FFT bin of every active carrier, ascending.
    pub carriers: Vec<usize>,
    /// For every active carrier: true if it carries a pilot.
    pub is_pilot: Vec<bool>,
    /// Indices (into `carriers`) of pilots and of data carriers.
    pub pilot_pos: Vec<usize>,
    pub data_pos: Vec<usize>,
    pub bits_per_symbol: usize,
    pub codewords_per_frame: usize,
    pub payload_symbols: usize,
    /// Frame length in samples at 48 kHz: preamble + payload.
    pub frame_len: usize,
}

impl Profile {
    #[allow(clippy::too_many_arguments)]
    fn build(
        id: ProfileId,
        f_lo: f32,
        f_hi: f32,
        cp: usize,
        modulation: Modulation,
        rate: CodeRate,
        chirp_sign: f32,
        meta_period: usize,
    ) -> Profile {
        let df = SAMPLE_RATE as f32 / NFFT as f32;
        let k_lo = (f_lo / df).ceil() as usize;
        let k_hi = (f_hi / df).floor() as usize;
        let carriers: Vec<usize> = (k_lo..=k_hi).collect();
        let is_pilot: Vec<bool> =
            (0..carriers.len()).map(|i| i % PILOT_SPACING == PILOT_SPACING / 2).collect();
        let pilot_pos: Vec<usize> = (0..carriers.len()).filter(|&i| is_pilot[i]).collect();
        let data_pos: Vec<usize> = (0..carriers.len()).filter(|&i| !is_pilot[i]).collect();
        let bits_per_symbol = data_pos.len() * modulation.bits();
        let codewords_per_frame = (TARGET_SYMBOLS * bits_per_symbol / rate.n()).max(1);
        let payload_symbols = (codewords_per_frame * rate.n()).div_ceil(bits_per_symbol);
        // The first payload symbol has a double cyclic prefix (see `first_cp`).
        let frame_len = cp + 2 * NFFT + payload_symbols * (NFFT + cp) + cp;
        Profile {
            id,
            k_lo,
            k_hi,
            cp,
            modulation,
            rate,
            chirp_sign,
            meta_period,
            carriers,
            is_pilot,
            pilot_pos,
            data_pos,
            bits_per_symbol,
            codewords_per_frame,
            payload_symbols,
            frame_len,
        }
    }

    pub fn name(&self) -> &'static str {
        self.id.name()
    }

    pub fn carrier_spacing_hz() -> f32 {
        SAMPLE_RATE as f32 / NFFT as f32
    }

    pub fn f_lo_hz(&self) -> f32 {
        self.k_lo as f32 * Self::carrier_spacing_hz()
    }

    pub fn f_hi_hz(&self) -> f32 {
        self.k_hi as f32 * Self::carrier_spacing_hz()
    }

    /// Occupied bandwidth in Hz (number of carriers times spacing).
    pub fn bandwidth_hz(&self) -> f32 {
        self.carriers.len() as f32 * Self::carrier_spacing_hz()
    }

    pub fn symbol_len(&self) -> usize {
        NFFT + self.cp
    }

    /// Cyclic prefix of the first payload symbol: twice the normal one. The
    /// preamble is louder than the payload and its chirp ends on one band
    /// edge, so its echo is the strongest and most coloured interference of
    /// the frame; the longer guard lets it decay.
    pub fn first_cp(&self) -> usize {
        2 * self.cp
    }

    /// Cyclic prefix of payload symbol `m`.
    pub fn symbol_cp(&self, m: usize) -> usize {
        if m == 0 {
            self.first_cp()
        } else {
            self.cp
        }
    }

    /// Offset of the FFT window of payload symbol `m`, counted from the
    /// first sample of the first training symbol.
    pub fn payload_offset(&self, m: usize) -> usize {
        2 * NFFT + self.first_cp() + m * (NFFT + self.cp)
    }

    /// Samples from the first training symbol to the end of the frame.
    pub fn span(&self) -> usize {
        self.frame_len - self.cp
    }

    pub fn frame_duration_s(&self) -> f64 {
        self.frame_len as f64 / SAMPLE_RATE as f64
    }

    /// Coded bits per second during payload symbols (no preamble overhead).
    pub fn raw_bitrate(&self) -> f64 {
        self.bits_per_symbol as f64 * SAMPLE_RATE as f64 / self.symbol_len() as f64
    }

    /// LDPC information bits per second, preamble overhead included.
    pub fn coded_bitrate(&self) -> f64 {
        (self.codewords_per_frame * crate::fec::K_BITS) as f64 / self.frame_duration_s()
    }

    /// Upper bound of the file payload rate in bytes per second: packet
    /// headers, CRC and periodic metadata packets removed, no fountain overhead.
    pub fn nominal_payload_rate(&self) -> f64 {
        let slots = self.codewords_per_frame as f64 - 1.0 / self.meta_period as f64;
        slots * crate::packet::SYMBOL_LEN as f64 / self.frame_duration_s()
    }
}

pub fn profiles() -> &'static [Profile] {
    static PROFILES: OnceLock<Vec<Profile>> = OnceLock::new();
    PROFILES.get_or_init(|| {
        use CodeRate::*;
        use Modulation::*;
        vec![
            Profile::build(ProfileId::Robust, 1000.0, 6000.0, 2048, Bpsk, R12, 1.0, 4),
            Profile::build(ProfileId::Normal, 800.0, 8000.0, 2048, Qpsk, R23, -1.0, 2),
            Profile::build(ProfileId::Fast, 600.0, 10600.0, 3072, Qam16, R23, 1.0, 1),
            Profile::build(ProfileId::Turbo, 500.0, 12000.0, 512, Qam64, R45, -1.0, 1),
        ]
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profiles_are_consistent() {
        for p in profiles() {
            assert_eq!(p.carriers.len(), p.pilot_pos.len() + p.data_pos.len());
            assert!(p.payload_symbols * p.bits_per_symbol >= p.codewords_per_frame * p.rate.n());
            assert!(p.k_hi < NFFT / 2);
            assert!(p.frame_duration_s() < 4.0, "{} frame too long", p.name());
            assert_eq!(ProfileId::from_name(p.name()), Some(p.id));
            println!(
                "{:7} carriers {:3} ({:.0}-{:.0} Hz) cp {:4} {:6} r{:?} cw/frame {:2} symbols {:2} frame {:.3} s raw {:.0} bit/s payload {:.0} B/s",
                p.name(),
                p.carriers.len(),
                p.f_lo_hz(),
                p.f_hi_hz(),
                p.cp,
                p.modulation.name(),
                p.rate,
                p.codewords_per_frame,
                p.payload_symbols,
                p.frame_duration_s(),
                p.raw_bitrate(),
                p.nominal_payload_rate()
            );
        }
    }
}
