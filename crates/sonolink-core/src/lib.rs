//! Sonolink core: a home-made acoustic OFDM modem with LDPC + RaptorQ FEC.
//!
//! Layering, bottom to top:
//! - [`ofdm`]: FFT engine, constellations, preamble training symbol.
//! - [`fec`]: inner LDPC code, scrambler, interleaver.
//! - [`tx`] / [`rx`]: frame modulator and streaming demodulator.
//! - [`packet`] / [`session`]: packets, session metadata, compression, RaptorQ.
//! - [`resample`]: windowed-sinc resampler (44.1 kHz devices, clock drift).
//! - [`channel`]: simulated acoustic channel used by the tests.

pub mod channel;
pub mod fec;
pub mod ofdm;
pub mod packet;
pub mod profile;
pub mod resample;
pub mod rx;
pub mod session;
pub mod tx;
pub mod util;

pub use profile::{Profile, ProfileId, NFFT, SAMPLE_RATE};
