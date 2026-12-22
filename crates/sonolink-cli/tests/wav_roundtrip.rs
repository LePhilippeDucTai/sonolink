//! Acceptance test of the command-line tool: `send --wav` then `recv --wav`
//! must restore the file byte for byte (same SHA-256).

use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn sonolink(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_sonolink")).args(args).output().expect("cannot run sonolink")
}

fn workdir(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("wav-roundtrip").join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("out")).unwrap();
    dir
}

/// Deterministic pseudo-random bytes (xorshift).
fn random_bytes(len: usize, mut seed: u64) -> Vec<u8> {
    let mut out = Vec::with_capacity(len + 8);
    while out.len() < len {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        out.extend_from_slice(&seed.to_le_bytes());
    }
    out.truncate(len);
    out
}

/// Text-like data: words drawn from a skewed vocabulary. Compresses about 3:1.
fn text_bytes(len: usize, seed: u64) -> Vec<u8> {
    let noise = random_bytes(4 * len, seed);
    let vocabulary: Vec<String> = (0..3000u32)
        .map(|i| {
            let n = 2 + (i % 9) as usize;
            (0..n).map(|j| (b'a' + noise[(i as usize * 11 + j) % noise.len()] % 26) as char).collect()
        })
        .collect();
    let mut out = Vec::with_capacity(len + 16);
    let mut i = 0;
    while out.len() < len {
        let r = u16::from_le_bytes([noise[i], noise[i + 1]]) as usize;
        i += 2;
        // Squaring skews the draw towards the first words.
        let idx = (r * r / 65536) * vocabulary.len() / 65536;
        out.extend_from_slice(vocabulary[idx].as_bytes());
        out.push(if r % 17 == 0 { b'\n' } else { b' ' });
    }
    out.truncate(len);
    out
}

fn sha256(data: &[u8]) -> String {
    Sha256::digest(data).iter().map(|b| format!("{b:02x}")).collect()
}

/// Send `data` to a WAV file and receive it back; returns the receiver output.
fn round_trip(name: &str, data: &[u8], send_extra: &[&str]) -> String {
    let dir = workdir(name);
    let input = dir.join("input.bin");
    let wav = dir.join("signal.wav");
    std::fs::write(&input, data).unwrap();

    let mut args = vec!["send", input.to_str().unwrap(), "--wav", wav.to_str().unwrap()];
    args.extend_from_slice(send_extra);
    let sent = sonolink(&args);
    assert!(sent.status.success(), "send failed: {}", String::from_utf8_lossy(&sent.stderr));

    let received = sonolink(&["recv", "--wav", wav.to_str().unwrap(), "--out", dir.join("out").to_str().unwrap()]);
    let stdout = String::from_utf8_lossy(&received.stdout).into_owned();
    assert!(
        received.status.success(),
        "recv failed for {name}: {}\n{stdout}",
        String::from_utf8_lossy(&received.stderr)
    );
    let restored = std::fs::read(dir.join("out").join("input.bin")).expect("no output file");
    assert_eq!(restored.len(), data.len(), "{name}: size differs");
    assert_eq!(sha256(&restored), sha256(data), "{name}: SHA-256 differs");
    assert!(stdout.contains(&format!("{} (verified)", sha256(data))), "{name}: {stdout}");
    let _ = std::fs::remove_file(&wav);
    stdout
}

#[test]
fn empty_file_every_profile() {
    for profile in ["robust", "normal", "fast", "turbo"] {
        round_trip(&format!("empty-{profile}"), &[], &["--profile", profile]);
    }
}

#[test]
fn one_kilobyte_every_profile() {
    let data = random_bytes(1000, 0x1234_5678_9ABC_DEF1);
    for profile in ["robust", "normal", "fast", "turbo"] {
        round_trip(&format!("1k-{profile}"), &data, &["--profile", profile]);
    }
}

#[test]
fn one_megabyte_incompressible() {
    let data = random_bytes(1 << 20, 0x0BAD_5EED_0BAD_5EED);
    let out = round_trip("1m-random", &data, &["--profile", "turbo", "--redundancy", "1.05"]);
    assert!(out.contains("sent raw"), "{out}");
    println!("{out}");
}

#[test]
fn one_megabyte_text_at_44100_hz() {
    let data = text_bytes(1 << 20, 0x7E57_7E57_7E57_7E57);
    let out = round_trip(
        "1m-text",
        &data,
        &["--profile", "fast", "--redundancy", "1.05", "--rate", "44100"],
    );
    assert!(out.contains("zstd"), "{out}");
    println!("{out}");
}

#[test]
fn truncated_recording_is_reported_incomplete() {
    let dir = workdir("truncated");
    let input = dir.join("input.bin");
    let wav = dir.join("signal.wav");
    let cut = dir.join("cut.wav");
    std::fs::write(&input, random_bytes(20_000, 99)).unwrap();
    assert!(sonolink(&["send", input.to_str().unwrap(), "--wav", wav.to_str().unwrap(), "--profile", "normal"])
        .status
        .success());

    // Keep the first third of the samples.
    let mut reader = hound::WavReader::open(&wav).unwrap();
    let spec = reader.spec();
    let samples: Vec<i16> = reader.samples::<i16>().map(|s| s.unwrap()).collect();
    let mut writer = hound::WavWriter::create(&cut, spec).unwrap();
    for &s in &samples[..samples.len() / 3] {
        writer.write_sample(s).unwrap();
    }
    writer.finalize().unwrap();

    let out_dir = dir.join("out");
    let received = sonolink(&["recv", "--wav", cut.to_str().unwrap(), "--out", out_dir.to_str().unwrap()]);
    assert_eq!(received.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&received.stderr);
    assert!(stderr.contains("TRANSFER INCOMPLETE"), "{stderr}");
    assert_eq!(std::fs::read_dir(&out_dir).unwrap().count(), 0, "no file may be written");
}

#[test]
fn recording_without_signal_is_reported() {
    let dir = workdir("silence");
    let wav = dir.join("silence.wav");
    let spec = hound::WavSpec { channels: 2, sample_rate: 44_100, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
    let mut writer = hound::WavWriter::create(&wav, spec).unwrap();
    for i in 0..(44_100i64 * 2 * 5) {
        writer.write_sample(((i * 7919) % 200) as i16 - 100).unwrap();
    }
    writer.finalize().unwrap();
    let received = sonolink(&["recv", "--wav", wav.to_str().unwrap(), "--out", dir.join("out").to_str().unwrap()]);
    assert_eq!(received.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&received.stderr).contains("no Sonolink signal"));
}

#[test]
fn existing_files_are_never_overwritten() {
    let dir = workdir("no-overwrite");
    let input = dir.join("note.txt");
    let wav = dir.join("signal.wav");
    let out_dir = dir.join("out");
    std::fs::write(&input, b"second version").unwrap();
    std::fs::write(out_dir.join("note.txt"), b"first version").unwrap();
    assert!(sonolink(&["send", input.to_str().unwrap(), "--wav", wav.to_str().unwrap(), "--profile", "fast"])
        .status
        .success());
    assert!(sonolink(&["recv", "--wav", wav.to_str().unwrap(), "--out", out_dir.to_str().unwrap()])
        .status
        .success());
    assert_eq!(std::fs::read(out_dir.join("note.txt")).unwrap(), b"first version");
    assert_eq!(std::fs::read(out_dir.join("note-1.txt")).unwrap(), b"second version");
}
