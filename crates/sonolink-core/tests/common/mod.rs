//! Shared harness: send a file through the simulated channel and receive it.
#![allow(dead_code)]

use sonolink_core::channel::Channel;
use sonolink_core::resample::{resample, SincKernel};
use sonolink_core::rx::{Receiver, RxStats};
use sonolink_core::session::{ReceivedFile, RxError, TxSession};
use sonolink_core::tx::modulate_all;
use sonolink_core::util::Rng;
use sonolink_core::ProfileId;

pub fn random_bytes(len: usize, seed: u64) -> Vec<u8> {
    let mut v = vec![0u8; len];
    Rng::new(seed).fill_bytes(&mut v);
    v
}

/// File size that takes a handful of frames with each profile.
pub fn test_file_len(id: ProfileId) -> usize {
    match id {
        ProfileId::Robust => 2_000,
        ProfileId::Normal => 8_000,
        ProfileId::Fast => 24_000,
        ProfileId::Turbo => 48_000,
    }
}

/// Larger file (about a minute of air time) for throughput measurements.
pub fn throughput_file_len(id: ProfileId) -> usize {
    4 * test_file_len(id)
}

pub struct Outcome {
    pub result: Option<Result<ReceivedFile, RxError>>,
    pub stats: RxStats,
    /// Seconds of audio the sender produced.
    pub air_time_s: f64,
}

impl Outcome {
    pub fn matches(&self, data: &[u8]) -> bool {
        matches!(&self.result, Some(Ok(f)) if f.data == data)
    }

    /// File bytes per second between the first frame and completion.
    pub fn goodput(&self, file_len: usize) -> Option<f64> {
        self.stats.transfer_time_s().map(|t| file_len as f64 / t)
    }
}

/// Modulate at 48 kHz, convert to the sender device rate, apply the channel,
/// then run the receiver at the receiver device rate.
pub fn transfer(id: ProfileId, data: &[u8], redundancy: f32, channel: &Channel) -> Outcome {
    transfer_from(id, data, redundancy, channel, 0.0)
}

/// Same as [`transfer`], with the receiver missing the first `skip_s` seconds.
pub fn transfer_from(
    id: ProfileId,
    data: &[u8],
    redundancy: f32,
    channel: &Channel,
    skip_s: f32,
) -> Outcome {
    let mut audio = modulate_all(TxSession::from_bytes("test.bin", data), id, redundancy);
    let air_time_s = audio.len() as f64 / 48_000.0;
    if channel.tx_rate != 48_000 {
        let kernel = SincKernel::for_rates(48_000.0, channel.tx_rate as f64);
        audio = resample(&audio, 48_000.0 / channel.tx_rate as f64, &kernel);
    }
    let channel = Channel { noise_band_hz: id.profile().bandwidth_hz(), ..channel.clone() };
    let received = channel.apply(&audio);
    let skip = ((skip_s * channel.rx_rate as f32) as usize).min(received.len());
    let mut rx = Receiver::new(channel.rx_rate);
    for chunk in received[skip..].chunks(4096) {
        rx.push(chunk);
        if rx.is_finished() {
            break;
        }
    }
    rx.finish();
    Outcome { stats: rx.stats().clone(), result: rx.take_result(), air_time_s }
}

/// Realistic compressible payload: this crate's own source code.
pub fn source_corpus() -> Vec<u8> {
    [
        include_str!("../../src/rx.rs"),
        include_str!("../../src/tx.rs"),
        include_str!("../../src/session.rs"),
        include_str!("../../src/ofdm.rs"),
        include_str!("../../src/channel.rs"),
        include_str!("../../src/resample.rs"),
    ]
    .concat()
    .into_bytes()
}

/// Append a section to the simulation report under `target/tmp/sonolink-results/`.
/// `docs/RESULTS.md` is written from these files.
pub fn record(section: &str, text: &str) {
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("sonolink-results");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(format!("{section}.md")), text).unwrap();
    println!("{text}");
}
