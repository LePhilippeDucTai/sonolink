//! `sonolink recv`: microphone or WAV file -> receiver -> verified file.

use crate::audio;
use crate::Failure;
use sonolink_core::packet::Compression;
use sonolink_core::rx::Receiver;
use sonolink_core::session::{hex, ReceivedFile};
use sonolink_core::ProfileId;
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

pub struct RecvArgs {
    pub out: PathBuf,
    pub wav: Option<PathBuf>,
    pub timeout: f64,
    pub profile: Option<ProfileId>,
    pub device: Option<String>,
}

/// Seconds without a decodable frame before a "signal lost" warning.
const STALL_WARNING_S: f64 = 10.0;

/// Progress display: one line rewritten in place on a terminal, plain
/// lines at a slower pace otherwise.
struct Status {
    tty: bool,
    last: Instant,
    dirty: bool,
}

impl Status {
    fn new() -> Self {
        Status { tty: std::io::stderr().is_terminal(), last: Instant::now() - Duration::from_secs(60), dirty: false }
    }

    fn show(&mut self, line: &str, force: bool) {
        let period = if self.tty { 0.2 } else { 2.0 };
        if !force && self.last.elapsed().as_secs_f64() < period {
            return;
        }
        self.last = Instant::now();
        if self.tty {
            eprint!("\r{line:<110}");
            let _ = std::io::stderr().flush();
            self.dirty = true;
        } else {
            eprintln!("{line}");
        }
    }

    /// Print a message on its own line, without breaking the status line.
    fn note(&mut self, msg: &str) {
        if self.dirty {
            eprintln!();
            self.dirty = false;
        }
        eprintln!("{msg}");
    }
}

fn status_line(rx: &Receiver, level_db: Option<f32>) -> String {
    let stats = rx.stats();
    let t = rx.elapsed_s();
    let Some(profile) = stats.profile else {
        let level = match level_db {
            Some(l) if l < -100.0 => ", input is digital silence: is the microphone muted?".to_string(),
            Some(l) => format!(", input level {l:.0} dBFS"),
            None => String::new(),
        };
        let seen = if stats.frames > 0 {
            format!(", {} frame(s) detected but not decodable", stats.frames)
        } else {
            String::new()
        };
        return format!("[{t:6.1} s] listening{level}{seen}");
    };
    let (received, needed) = rx.session().progress();
    let progress = match rx.session().meta() {
        Some(_) if needed > 0 => {
            format!("packets {received}/{needed} ({:.0} %)", 100.0 * (received as f64 / needed as f64).min(1.0))
        }
        Some(_) => "packets 0/0".to_string(),
        None => format!("packets {received} (waiting for the session header)"),
    };
    format!(
        "[{t:6.1} s] {} | frames {} ({} lost) | {progress} | cw err {:.1} % | BER {:.1e} | SNR {:.1} dB | clock {:+.1} ppm",
        profile.name(),
        stats.frames_good,
        stats.frames - stats.frames_good,
        100.0 * stats.codeword_error_rate(),
        stats.bit_error_rate(),
        stats.snr_db,
        stats.ppm
    )
}

pub fn run(args: RecvArgs) -> Result<(), Failure> {
    if !args.out.is_dir() {
        return Err(Failure::Other(format!("{} is not a directory", args.out.display())));
    }
    match &args.wav {
        Some(path) => run_wav(&args, path),
        None => run_live(&args),
    }
}

fn run_wav(args: &RecvArgs, path: &Path) -> Result<(), Failure> {
    let io = |e: hound::Error| Failure::Other(format!("cannot read {}: {e}", path.display()));
    let mut reader = hound::WavReader::open(path).map_err(io)?;
    let spec = reader.spec();
    let channels = spec.channels as usize;
    eprintln!(
        "Input     {} ({} Hz, {} channel{}, {:.1} s)",
        path.display(),
        spec.sample_rate,
        channels,
        if channels == 1 { "" } else { "s" },
        reader.duration() as f64 / spec.sample_rate as f64
    );
    if spec.sample_rate < 16_000 {
        return Err(Failure::Other(format!("sample rate {} Hz is too low", spec.sample_rate)));
    }
    let mut rx = Receiver::new(spec.sample_rate);
    rx.restrict(args.profile);
    let mut status = Status::new();
    // First channel only, converted to f32.
    let mut samples: Box<dyn Iterator<Item = Result<f32, hound::Error>>> = match spec.sample_format {
        hound::SampleFormat::Float => Box::new(reader.samples::<f32>().step_by(channels)),
        hound::SampleFormat::Int => {
            let scale = 1.0 / (1u64 << (spec.bits_per_sample - 1)) as f32;
            Box::new(reader.samples::<i32>().step_by(channels).map(move |s| s.map(|v| v as f32 * scale)))
        }
    };
    let mut chunk = Vec::with_capacity(16_384);
    loop {
        chunk.clear();
        for sample in samples.by_ref().take(16_384) {
            chunk.push(sample.map_err(io)?);
        }
        if chunk.is_empty() {
            break;
        }
        if !rx.push(&chunk).is_empty() {
            status.show(&status_line(&rx, None), false);
        }
        if rx.is_finished() {
            break;
        }
    }
    rx.finish();
    status.show(&status_line(&rx, None), true);
    status.note("");
    conclude(rx, &args.out, "the recording ended")
}

fn run_live(args: &RecvArgs) -> Result<(), Failure> {
    let capture = audio::start_capture(args.device.as_deref()).map_err(Failure::Other)?;
    eprintln!("Input     {} ({} Hz)", capture.device_name, capture.rate);
    eprintln!("Listening; start `sonolink send` on the other device. Stop with Ctrl-C.");
    let mut rx = Receiver::new(capture.rate);
    rx.restrict(args.profile);
    let mut status = Status::new();
    let mut level_db = None;
    let mut last_good_frames = 0;
    let mut last_good_at = Instant::now();
    let mut warned = false;
    while !rx.is_finished() {
        if capture.failed.load(Ordering::Relaxed) {
            return Err(Failure::Other("the audio input stopped".into()));
        }
        match capture.chunks.recv_timeout(Duration::from_millis(200)) {
            Ok(chunk) => {
                let power = chunk.iter().map(|s| s * s).sum::<f32>() / chunk.len().max(1) as f32;
                let db = 10.0 * power.max(1e-12).log10();
                level_db = Some(level_db.map_or(db, |l: f32| 0.8 * l + 0.2 * db));
                rx.push(&chunk);
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                return Err(Failure::Other("the audio input closed".into()));
            }
        }
        let good = rx.stats().frames_good;
        if good != last_good_frames {
            last_good_frames = good;
            last_good_at = Instant::now();
            warned = false;
        }
        status.show(&status_line(&rx, level_db), false);
        // Stall handling only once a transmission has been heard.
        let stalled = last_good_at.elapsed().as_secs_f64();
        if good > 0 && !warned && stalled > STALL_WARNING_S {
            warned = true;
            status.note(&format!(
                "No decodable frame for {STALL_WARNING_S:.0} s: the transmission ended, or the signal is too weak or too noisy. Still listening."
            ));
        }
        if good > 0 && args.timeout > 0.0 && stalled > args.timeout {
            status.note("");
            return conclude(rx, &args.out, &format!("no decodable frame for {:.0} s", args.timeout));
        }
    }
    status.show(&status_line(&rx, level_db), true);
    status.note("");
    conclude(rx, &args.out, "the session ended")
}

/// Report the outcome. Writes the file only when its SHA-256 was verified.
fn conclude(mut rx: Receiver, out_dir: &Path, why_stopped: &str) -> Result<(), Failure> {
    let stats = rx.stats().clone();
    let bands = rx.band_snr();
    if !bands.is_empty() {
        eprintln!("Estimated SNR per band (includes echo):");
        for (lo, hi, snr) in &bands {
            eprintln!("  {:>5.0}-{:<5.0} Hz  {:5.1} dB", lo, hi, snr);
        }
    }
    match rx.take_result() {
        Some(Ok(file)) => {
            let path = write_file(out_dir, &file)?;
            println!("Received  {} ({} bytes)", path.display(), file.data.len());
            println!("SHA-256   {} (verified)", hex(&file.sha256));
            if let Some(seconds) = stats.transfer_time_s() {
                let compression = match file.compression {
                    Compression::Zstd => format!(
                        "zstd, {} bytes on air, {:.0} B/s before decompression",
                        file.payload_len,
                        file.payload_len as f64 / seconds
                    ),
                    Compression::None => "sent raw".to_string(),
                };
                println!(
                    "Rate      {:.0} B/s useful ({:.1} s; {compression})",
                    file.data.len() as f64 / seconds,
                    seconds
                );
            }
            println!(
                "Link      {} | frames {} ({} lost) | codeword errors {:.1} % | BER {:.1e} | SNR {:.1} dB | clock {:+.1} ppm",
                stats.profile.map_or("?", |p| p.name()),
                stats.frames_good,
                stats.frames - stats.frames_good,
                100.0 * stats.codeword_error_rate(),
                stats.bit_error_rate(),
                stats.snr_db,
                stats.ppm
            );
            Ok(())
        }
        Some(Err(e)) => Err(Failure::Integrity(format!(
            "INTEGRITY ERROR, no file written: {e}"
        ))),
        None => {
            let (received, needed) = rx.session().progress();
            let detail = if stats.frames == 0 {
                "no Sonolink signal was detected (check the microphone, the volume and the distance)".to_string()
            } else if stats.frames_good == 0 {
                format!(
                    "{} frame(s) detected but none decodable: signal too weak, too noisy or too reverberant; try a more robust profile",
                    stats.frames
                )
            } else if rx.session().meta().is_none() {
                format!("{received} packet(s) received but no session header")
            } else {
                format!(
                    "{received} of {needed} packets received ({:.0} %); send again with a higher --redundancy, --loop or a more robust profile",
                    100.0 * received as f64 / needed.max(1) as f64
                )
            };
            Err(Failure::Incomplete(format!("TRANSFER INCOMPLETE ({why_stopped}): {detail}")))
        }
    }
}

/// Keep only a plain file name: no directories, no control characters.
fn sanitize(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or("");
    let clean: String = base.chars().filter(|c| !c.is_control()).collect();
    let clean = clean.trim().trim_start_matches('.').to_string();
    if clean.is_empty() {
        "sonolink-received.bin".to_string()
    } else {
        clean
    }
}

fn write_file(out_dir: &Path, file: &ReceivedFile) -> Result<PathBuf, Failure> {
    let name = sanitize(&file.name);
    let (stem, ext) = match name.rfind('.') {
        Some(dot) if dot > 0 => (&name[..dot], &name[dot..]),
        _ => (name.as_str(), ""),
    };
    // Never overwrite: add a numeric suffix when the name is taken.
    for n in 0..1000 {
        let candidate = if n == 0 { name.clone() } else { format!("{stem}-{n}{ext}") };
        let path = out_dir.join(candidate);
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut f) => {
                f.write_all(&file.data)
                    .map_err(|e| Failure::Other(format!("cannot write {}: {e}", path.display())))?;
                return Ok(path);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(Failure::Other(format!("cannot create {}: {e}", path.display()))),
        }
    }
    Err(Failure::Other(format!("too many files named like {name} in {}", out_dir.display())))
}

#[cfg(test)]
mod tests {
    use super::sanitize;

    #[test]
    fn received_names_cannot_escape_the_output_directory() {
        assert_eq!(sanitize("../../etc/passwd"), "passwd");
        assert_eq!(sanitize("C:\\Users\\x\\a.txt"), "a.txt");
        assert_eq!(sanitize(".bashrc"), "bashrc");
        assert_eq!(sanitize(""), "sonolink-received.bin");
        assert_eq!(sanitize("a\u{0}b\n.txt"), "ab.txt");
        assert_eq!(sanitize("été.pdf"), "été.pdf");
    }
}
