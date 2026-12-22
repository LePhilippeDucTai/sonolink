//! End-to-end tests over the simulated acoustic channel.
//!
//! Each test sends a file through `sonolink_core::channel` and requires the
//! receiver to rebuild it byte for byte. Measured figures (throughput,
//! minimum SNR, room behaviour) are written to
//! `target/tmp/sonolink-results/*.md` and copied into `docs/RESULTS.md`.

mod common;

use common::*;
use sonolink_core::channel::{Channel, Room};
use sonolink_core::packet::Compression;
use sonolink_core::rx::Receiver;
use sonolink_core::session::TxSession;
use sonolink_core::tx::modulate_all;
use sonolink_core::util::Rng;
use sonolink_core::{Profile, ProfileId};
use std::fmt::Write;

/// In-band SNR at which each profile must still decode (regression bound,
/// about 1 dB above the measured minimum).
fn required_snr_db(id: ProfileId) -> f32 {
    match id {
        ProfileId::Robust => 1.0,
        ProfileId::Normal => 6.0,
        ProfileId::Fast => 12.5,
        ProfileId::Turbo => 21.0,
    }
}

#[test]
fn clean_channel_every_profile() {
    for id in ProfileId::ALL {
        let data = random_bytes(test_file_len(id), 1);
        let o = transfer(id, &data, 1.2, &Channel::clean());
        assert!(o.matches(&data), "{} failed on a clean channel", id.name());
        assert_eq!(o.stats.codewords_ok, o.stats.codewords, "{}", id.name());
        assert_eq!(o.stats.profile, Some(id));
    }
}

/// White noise at several SNRs: finds the minimum SNR of each profile and
/// records raw and useful throughput.
#[test]
fn awgn_minimum_snr_and_throughput() {
    let corpus = source_corpus();
    let mut table = String::new();
    writeln!(
        table,
        "| Profile | Band (Hz) | Constellation | LDPC rate | CP (ms) | Raw rate (bit/s) | After LDPC (bit/s) | Useful rate, incompressible file (B/s) | Useful rate, source code (B/s) | Minimum SNR (dB) |\n|---|---|---|---|---|---|---|---|---|---|"
    )
    .unwrap();
    for id in ProfileId::ALL {
        let p = id.profile();
        let data = random_bytes(test_file_len(id), 2);

        // Walk down in 0.5 dB steps until two consecutive failures.
        let mut snr = required_snr_db(id) + 3.0;
        let (mut min_snr, mut failures) = (f32::NAN, 0);
        while failures < 2 {
            let o = transfer(id, &data, 1.5, &Channel::awgn(snr, 0.0));
            if o.matches(&data) {
                min_snr = snr;
                failures = 0;
            } else {
                failures += 1;
            }
            snr -= 0.5;
        }
        assert!(
            min_snr <= required_snr_db(id),
            "{}: minimum SNR {min_snr} dB, expected at most {} dB",
            id.name(),
            required_snr_db(id)
        );

        // Throughput well above the threshold, on a file long enough to
        // amortise the first frame.
        let good = Channel::awgn(required_snr_db(id) + 8.0, 0.0);
        let data = random_bytes(throughput_file_len(id), 2);
        let o = transfer(id, &data, 1.5, &good);
        assert!(o.matches(&data));
        let goodput = o.goodput(data.len()).unwrap();
        assert!(
            goodput > 0.75 * p.nominal_payload_rate(),
            "{}: goodput {goodput:.0} B/s, nominal {:.0} B/s",
            id.name(),
            p.nominal_payload_rate()
        );
        let o = transfer(id, &corpus, 1.5, &good);
        assert!(o.matches(&corpus));
        let compressed_goodput = o.goodput(corpus.len()).unwrap();
        assert!(compressed_goodput > 2.0 * goodput, "{}: compression gain missing", id.name());

        writeln!(
            table,
            "| {} | {:.0}-{:.0} | {} | {} | {:.1} | {:.0} | {:.0} | {:.0} | {:.0} | {:.1} |",
            id.name(),
            p.f_lo_hz(),
            p.f_hi_hz(),
            p.modulation.name(),
            p.rate.label(),
            p.cp as f64 / 48.0,
            p.raw_bitrate(),
            p.coded_bitrate(),
            goodput,
            compressed_goodput,
            min_snr
        )
        .unwrap();
    }
    let ratio = {
        let tx = TxSession::from_bytes("corpus", &corpus);
        corpus.len() as f64 / tx.meta().payload_len as f64
    };
    writeln!(table, "\nSource-code corpus: {} bytes, zstd ratio {ratio:.2}.", corpus.len()).unwrap();
    record("awgn", &table);
}

/// Room impulse responses from dry to very reverberant.
#[test]
fn room_reverberation() {
    // (label, RT60 s, direct-to-reverberant ratio dB, profiles that must pass)
    let rooms: [(&str, f32, f32, &[ProfileId]); 5] = [
        ("near field (RT60 0.3 s, DRR +20 dB)", 0.3, 20.0, &ProfileId::ALL),
        ("damped room, close (RT60 0.3 s, DRR +6 dB)", 0.3, 6.0, &[ProfileId::Robust, ProfileId::Normal, ProfileId::Fast]),
        ("living room ~1 m (RT60 0.5 s, DRR 0 dB)", 0.5, 0.0, &[ProfileId::Robust, ProfileId::Normal, ProfileId::Fast]),
        ("living room ~2 m (RT60 0.5 s, DRR -6 dB)", 0.5, -6.0, &[ProfileId::Robust, ProfileId::Normal]),
        ("live room ~3 m (RT60 0.6 s, DRR -10 dB)", 0.6, -10.0, &[ProfileId::Robust, ProfileId::Normal]),
    ];
    let mut table = String::from("| Room | Profile | Decoded | Estimated SNR (dB) | Codewords lost | Useful rate (B/s) |\n|---|---|---|---|---|---|\n");
    for (label, rt60_s, drr_db, must_pass) in rooms {
        for id in ProfileId::ALL {
            let data = random_bytes(test_file_len(id), 3);
            let room = Room { rt60_s, drr_db, seed: 5 };
            // 30 dB of ambient SNR: the echo, not the noise, is the limit.
            let o = transfer(id, &data, 1.5, &Channel { room: Some(room), ..Channel::awgn(30.0, 0.0) });
            let ok = o.matches(&data);
            writeln!(
                table,
                "| {label} | {} | {} | {:.1} | {:.0} % | {:.0} |",
                id.name(),
                if ok { "yes" } else { "no" },
                o.stats.snr_db,
                100.0 * o.stats.codeword_error_rate(),
                o.goodput(data.len()).unwrap_or(0.0)
            )
            .unwrap();
            if must_pass.contains(&id) {
                assert!(ok, "{} must decode in: {label}", id.name());
            }
        }
    }
    record("rooms", &table);
}

/// Sound-card clock error of +-100 ppm, with noise.
#[test]
fn clock_drift_100_ppm() {
    let mut table = String::from("| Profile | True offset (ppm) | Estimated (ppm) | Decoded | Codewords lost |\n|---|---|---|---|---|\n");
    for id in ProfileId::ALL {
        let data = random_bytes(test_file_len(id), 4);
        for ppm in [-100.0, 100.0] {
            let ch = Channel { ppm, ..Channel::awgn(required_snr_db(id) + 4.0, 0.0) };
            let o = transfer(id, &data, 1.5, &ch);
            writeln!(
                table,
                "| {} | {ppm:+.0} | {:+.1} | {} | {:.0} % |",
                id.name(),
                o.stats.ppm,
                if o.matches(&data) { "yes" } else { "no" },
                100.0 * o.stats.codeword_error_rate()
            )
            .unwrap();
            assert!(o.matches(&data), "{} at {ppm} ppm", id.name());
            assert!((o.stats.ppm as f64 - ppm).abs() < 3.0, "{}: estimated {} ppm for {ppm}", id.name(), o.stats.ppm);
            assert!(o.stats.codeword_error_rate() < 0.1, "{} at {ppm} ppm", id.name());
        }
    }
    record("drift", &table);
}

/// Devices running at 44.1 kHz on either or both sides.
#[test]
fn sample_rates_44k1_and_48k() {
    let mut table = String::from("| Profile | Sender rate | Receiver rate | Decoded |\n|---|---|---|---|\n");
    for id in ProfileId::ALL {
        let data = random_bytes(test_file_len(id), 5);
        for (tx_rate, rx_rate) in [(44_100, 48_000), (48_000, 44_100), (44_100, 44_100)] {
            let ch = Channel { tx_rate, rx_rate, ..Channel::awgn(required_snr_db(id) + 4.0, 0.0) };
            let o = transfer(id, &data, 1.5, &ch);
            writeln!(table, "| {} | {tx_rate} | {rx_rate} | {} |", id.name(), if o.matches(&data) { "yes" } else { "no" }).unwrap();
            assert!(o.matches(&data), "{} {tx_rate}->{rx_rate}", id.name());
        }
    }
    record("rates", &table);
}

/// Everything at once: echo, noise, drift, rate conversion, low volume.
#[test]
fn combined_impairments() {
    let mut table = String::from("| Profile | Decoded | Estimated SNR (dB) | Estimated offset (ppm) | Codewords lost | Useful rate (B/s) |\n|---|---|---|---|---|---|\n");
    for id in [ProfileId::Robust, ProfileId::Normal, ProfileId::Fast] {
        let data = random_bytes(test_file_len(id), 6);
        let ch = Channel {
            tx_rate: 48_000,
            rx_rate: 44_100,
            ppm: 60.0,
            room: Some(Room { rt60_s: 0.4, drr_db: 3.0, seed: 9 }),
            gain: 0.02,
            ..Channel::awgn(20.0, 0.0)
        };
        let o = transfer(id, &data, 1.5, &ch);
        writeln!(
            table,
            "| {} | {} | {:.1} | {:+.1} | {:.0} % | {:.0} |",
            id.name(),
            if o.matches(&data) { "yes" } else { "no" },
            o.stats.snr_db,
            o.stats.ppm,
            100.0 * o.stats.codeword_error_rate(),
            o.goodput(data.len()).unwrap_or(0.0)
        )
        .unwrap();
        assert!(o.matches(&data), "{} under combined impairments", id.name());
    }
    record("combined", &table);
}

/// A microphone that cuts everything above 7 kHz: the profiles whose band
/// mostly fits below the cut must still decode, the wider ones may not.
#[test]
fn band_limited_microphone() {
    let mut table = String::from("| Profile | Decoded | Codewords lost |\n|---|---|---|\n");
    for id in ProfileId::ALL {
        let data = random_bytes(test_file_len(id), 14);
        let ch = Channel { lowpass_hz: Some(7000.0), ..Channel::awgn(25.0, 0.0) };
        let o = transfer(id, &data, 1.5, &ch);
        writeln!(
            table,
            "| {} | {} | {:.0} % |",
            id.name(),
            if o.matches(&data) { "yes" } else { "no" },
            100.0 * o.stats.codeword_error_rate()
        )
        .unwrap();
        if matches!(id, ProfileId::Robust | ProfileId::Normal) {
            assert!(o.matches(&data), "{} through a 7 kHz low-pass", id.name());
        }
    }
    record("lowpass", &table);
}

/// Loud 30 ms noise bursts every 1.3 s (clicks, keystrokes), 10 dB above the signal.
#[test]
fn impulsive_noise() {
    let mut table = String::from("| Profile | Decoded | Codewords lost |\n|---|---|---|\n");
    for id in [ProfileId::Robust, ProfileId::Normal, ProfileId::Fast] {
        let data = random_bytes(test_file_len(id), 15);
        let ch = Channel { bursts: Some((1.3, 0.03, 3.2)), ..Channel::awgn(required_snr_db(id) + 6.0, 0.0) };
        let o = transfer(id, &data, 2.0, &ch);
        writeln!(
            table,
            "| {} | {} | {:.0} % |",
            id.name(),
            if o.matches(&data) { "yes" } else { "no" },
            100.0 * o.stats.codeword_error_rate()
        )
        .unwrap();
        assert!(o.matches(&data), "{} with noise bursts", id.name());
    }
    record("bursts", &table);
}

/// The receiver starts in the middle of the transmission, in the middle of a frame.
#[test]
fn receiver_joins_late() {
    for (id, skip_s) in [(ProfileId::Robust, 21.3), (ProfileId::Normal, 13.7), (ProfileId::Fast, 9.1)] {
        let data = random_bytes(test_file_len(id), 7);
        let o = transfer_from(id, &data, 3.0, &Channel::awgn(required_snr_db(id) + 4.0, 0.0), skip_s);
        assert!(o.matches(&data), "{} joining after {skip_s} s", id.name());
        // It really missed the start: the first frame it saw is not the first sent.
        assert!(o.stats.frames < (o.air_time_s / id.profile().frame_duration_s()) as u64);
    }
}

#[test]
fn empty_tiny_and_boundary_file_sizes() {
    for len in [0usize, 1, 119, 120, 121, 1000] {
        let data = random_bytes(len, 8 + len as u64);
        for id in [ProfileId::Robust, ProfileId::Fast] {
            let o = transfer(id, &data, 1.5, &Channel::awgn(required_snr_db(id) + 4.0, 0.0));
            assert!(o.matches(&data), "{} bytes with {}", len, id.name());
        }
    }
}

/// Compressible data goes through zstd and comes back identical.
#[test]
fn compressible_file_is_sent_compressed() {
    let corpus = source_corpus();
    let tx = TxSession::from_bytes("corpus.rs", &corpus);
    assert_eq!(tx.meta().compression, Compression::Zstd);
    let o = transfer(ProfileId::Fast, &corpus, 1.3, &Channel::awgn(18.0, 0.0));
    assert!(o.matches(&corpus));
    let file = o.result.unwrap().unwrap();
    assert_eq!(file.compression, Compression::Zstd);
    assert!(file.payload_len < corpus.len() as u64 / 2);
}

/// Noise, silence, garbage and hopeless SNR: no panic, no file, clear state.
#[test]
fn degrades_without_crashing() {
    // Pure noise and pure silence.
    let mut rng = Rng::new(10);
    let noise: Vec<f32> = (0..48_000 * 12).map(|_| 0.2 * rng.gaussian() as f32).collect();
    for input in [noise, vec![0f32; 48_000 * 6]] {
        let mut rx = Receiver::new(48_000);
        for chunk in input.chunks(5000) {
            rx.push(chunk);
        }
        rx.finish();
        assert!(rx.take_result().is_none());
        assert_eq!(rx.stats().frames_good, 0);
    }

    // Non-finite and out-of-range samples.
    let mut rx = Receiver::new(44_100);
    let garbage: Vec<f32> = (0..200_000)
        .map(|i| match i % 7 {
            0 => f32::NAN,
            1 => f32::INFINITY,
            2 => -1e30,
            _ => (i as f32 * 0.37).sin() * 5.0,
        })
        .collect();
    rx.push(&garbage);
    rx.finish();
    assert!(rx.take_result().is_none());

    // Signal far below the threshold: frames may be detected, nothing decodes.
    let id = ProfileId::Normal;
    let data = random_bytes(4000, 11);
    let o = transfer(id, &data, 1.5, &Channel::awgn(-6.0, 0.0));
    assert!(o.result.is_none());
    assert_eq!(o.stats.codewords_ok, 0);

    // Transmission cut short: progress is partial and reported as such.
    let audio = modulate_all(TxSession::from_bytes("cut.bin", &data), id, 1.5);
    let mut rx = Receiver::new(48_000);
    rx.push(&audio[..audio.len() / 3]);
    rx.finish();
    assert!(rx.take_result().is_none());
    let (received, needed) = rx.session().progress();
    assert!(needed > 0 && received > 0 && received < needed, "{received}/{needed}");
}

/// A second file sent right after the first does not corrupt the first.
#[test]
fn finished_session_ignores_what_follows() {
    let id = ProfileId::Fast;
    let first = random_bytes(5000, 12);
    let second = random_bytes(5000, 13);
    let mut audio = modulate_all(TxSession::from_bytes("first", &first), id, 1.5);
    audio.extend(modulate_all(TxSession::from_bytes("second", &second), id, 1.5));
    let mut rx = Receiver::new(48_000);
    for chunk in audio.chunks(4096) {
        rx.push(chunk);
    }
    let file = rx.take_result().unwrap().unwrap();
    assert_eq!(file.name, "first");
    assert_eq!(file.data, first);
}

#[test]
fn profile_summary_is_recorded() {
    let mut table = String::from("| Profile | Carriers | Symbol (ms) | Frame (s) | Codewords per frame | Nominal payload rate (B/s) |\n|---|---|---|---|---|---|\n");
    for id in ProfileId::ALL {
        let p: &Profile = id.profile();
        writeln!(
            table,
            "| {} | {} | {:.0} | {:.2} | {} | {:.0} |",
            id.name(),
            p.carriers.len(),
            p.symbol_len() as f64 / 48.0,
            p.frame_duration_s(),
            p.codewords_per_frame,
            p.nominal_payload_rate()
        )
        .unwrap();
    }
    record("profiles", &table);
}
