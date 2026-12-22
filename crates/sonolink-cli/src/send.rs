//! `sonolink send`: file -> session -> frames -> speaker or WAV file.

use crate::audio;
use crate::Failure;
use sonolink_core::packet::Compression;
use sonolink_core::resample::Resampler;
use sonolink_core::session::{hex, TxSession};
use sonolink_core::tx::{Duration, Transmitter};
use sonolink_core::{ProfileId, SAMPLE_RATE};
use std::fs::File;
use std::io::BufReader;
use std::path::PathBuf;
use std::sync::atomic::Ordering;

pub struct SendArgs {
    pub file: PathBuf,
    pub profile: ProfileId,
    pub volume: f32,
    pub wav: Option<PathBuf>,
    pub rate: u32,
    pub redundancy: f32,
    pub tilt: f32,
    pub looping: bool,
    pub device: Option<String>,
    pub stereo: bool,
}

/// Silence before and after the transmission, in seconds.
const PADDING_S: f64 = 0.5;

/// Produces the whole signal chunk by chunk at the output rate: leading
/// silence, frames, trailing silence.
struct Source {
    tx: Transmitter,
    resampler: Option<Resampler>,
    volume: f32,
    stage: u8,
}

impl Source {
    fn new(tx: Transmitter, out_rate: u32, volume: f32) -> Self {
        Source {
            tx,
            resampler: (out_rate != SAMPLE_RATE).then(|| Resampler::new(SAMPLE_RATE, out_rate)),
            volume,
            stage: 0,
        }
    }

    fn next_chunk(&mut self) -> Option<Vec<f32>> {
        let silence = || vec![0f32; (PADDING_S * SAMPLE_RATE as f64) as usize];
        let mut chunk = match self.stage {
            0 => {
                self.stage = 1;
                silence()
            }
            1 => match self.tx.next_frame() {
                Some(frame) => frame,
                None => {
                    self.stage = 2;
                    silence()
                }
            },
            _ => return None,
        };
        for s in chunk.iter_mut() {
            *s *= self.volume;
        }
        match self.resampler.as_mut() {
            Some(resampler) => {
                let mut out = Vec::with_capacity(chunk.len());
                resampler.process(&chunk, &mut out);
                Some(out)
            }
            None => Some(chunk),
        }
    }
}

pub fn run(args: SendArgs) -> Result<(), Failure> {
    let other = |e: String| Failure::Other(e);
    if !(0.0..=1.0).contains(&args.volume) {
        return Err(other("--volume must be between 0.0 and 1.0".into()));
    }
    if args.redundancy < 1.0 {
        return Err(other("--redundancy must be at least 1.0".into()));
    }
    if !(0.0..=6.0).contains(&args.tilt) {
        return Err(other("--tilt must be between 0 and 6 dB per octave".into()));
    }
    if args.looping && args.wav.is_some() {
        return Err(other("--loop cannot be combined with --wav".into()));
    }
    let name = args
        .file
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .ok_or_else(|| other(format!("{} is not a file", args.file.display())))?;
    let file = File::open(&args.file)
        .map_err(|e| other(format!("cannot open {}: {e}", args.file.display())))?;
    let session = TxSession::from_reader(&name, BufReader::new(file))
        .map_err(|e| other(format!("cannot read {}: {e}", args.file.display())))?;

    let meta = session.meta().clone();
    let p = args.profile.profile();
    println!("File      {} ({} bytes)", meta.name, meta.file_size);
    println!("SHA-256   {}", hex(&meta.sha256));
    match meta.compression {
        Compression::Zstd => println!(
            "Payload   {} bytes (zstd, ratio {:.2})",
            meta.payload_len,
            meta.file_size as f64 / meta.payload_len.max(1) as f64
        ),
        Compression::None => {
            println!("Payload   {} bytes (sent raw: compression gains less than 3 %)", meta.payload_len)
        }
    }
    println!(
        "Profile   {}: {}, LDPC {}, {:.0}-{:.0} Hz, about {:.0} B/s",
        p.name(),
        p.modulation.name(),
        p.rate.label(),
        p.f_lo_hz(),
        p.f_hi_hz(),
        p.nominal_payload_rate()
    );
    let duration = if args.looping { Duration::Forever } else { Duration::Redundancy(args.redundancy) };
    let mut tx = Transmitter::new(session, args.profile, duration);
    tx.set_tilt(args.tilt);
    if args.tilt > 0.0 {
        println!("Tilt      -{} dB per octave (softer sound)", args.tilt);
    }
    match tx.total_duration_s() {
        Some(seconds) => println!(
            "Air time  {:.1} s ({} frames, redundancy {:.2})",
            seconds + 2.0 * PADDING_S,
            tx.total_frames().unwrap_or(0),
            args.redundancy
        ),
        None => println!("Air time  endless (--loop); stop with Ctrl-C"),
    }

    match &args.wav {
        Some(path) => write_wav(tx, path, args.rate, args.volume),
        None => play(tx, &args),
    }
}

fn write_wav(tx: Transmitter, path: &PathBuf, rate: u32, volume: f32) -> Result<(), Failure> {
    let io = |e: hound::Error| Failure::Other(format!("cannot write {}: {e}", path.display()));
    if !(8_000..=192_000).contains(&rate) || rate < 26_000 {
        return Err(Failure::Other(format!(
            "--rate {rate} is too low: the widest profile needs 12 kHz of bandwidth (use 44100 or 48000)"
        )));
    }
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: rate,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut writer = hound::WavWriter::create(path, spec).map_err(io)?;
    let mut source = Source::new(tx, rate, volume);
    let mut samples = 0u64;
    while let Some(chunk) = source.next_chunk() {
        for s in chunk {
            writer.write_sample((s.clamp(-1.0, 1.0) * 32767.0).round() as i16).map_err(io)?;
        }
        samples = writer.len() as u64;
    }
    writer.finalize().map_err(io)?;
    println!("Wrote     {} ({:.1} s at {rate} Hz)", path.display(), samples as f64 / rate as f64);
    Ok(())
}

fn play(tx: Transmitter, args: &SendArgs) -> Result<(), Failure> {
    let playback =
        audio::start_playback(args.device.as_deref(), args.stereo).map_err(Failure::Other)?;
    println!(
        "Output    {} ({} Hz, {} channel{}, playing on {})",
        playback.device_name,
        playback.rate,
        playback.channels,
        if playback.channels == 1 { "" } else { "s" },
        if args.stereo || playback.channels == 1 { "all channels" } else { "the first channel" }
    );
    let total = tx.total_frames();
    let frame_s = tx.profile().frame_duration_s();
    let mut source = Source::new(tx, playback.rate, args.volume);
    let mut sent = 0u64;
    while let Some(chunk) = source.next_chunk() {
        // Blocks while the queue is full: the sound card sets the pace.
        if playback.chunks.send(chunk).is_err() || playback.failed.load(Ordering::Relaxed) {
            return Err(Failure::Other("the audio output stopped".into()));
        }
        sent += 1;
        let frames = sent.saturating_sub(1);
        match total {
            Some(total) => eprint!(
                "\rQueued frame {}/{} ({:.0} s of {:.0} s)   ",
                frames.min(total),
                total,
                frames.min(total) as f64 * frame_s,
                total as f64 * frame_s
            ),
            None => eprint!("\rQueued frame {frames} ({:.0} s)   ", frames as f64 * frame_s),
        }
    }
    // Close the queue and wait until the audio thread has played everything.
    let audio::Playback { chunks, drained, underruns, failed, stream, .. } = playback;
    drop(chunks);
    while !drained.load(Ordering::Relaxed) && !failed.load(Ordering::Relaxed) {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    std::thread::sleep(std::time::Duration::from_millis(400));
    drop(stream);
    eprintln!();
    let missed = underruns.load(Ordering::Relaxed);
    if missed > 0 {
        eprintln!(
            "Warning: the audio queue ran empty for {missed} samples; the receiver may have lost frames."
        );
    }
    println!("Done.");
    Ok(())
}
