//! Sonolink: send a file from one device to another through the air, as sound.

mod audio;
mod bench;
mod recv;
mod send;

use clap::{Parser, Subcommand};
use sonolink_core::profile::profiles;
use sonolink_core::ProfileId;
use std::path::PathBuf;
use std::process::ExitCode;

#[derive(Parser)]
#[command(name = "sonolink", version, about = "Transfer a file over sound (speaker to microphone)")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Play a file through the default audio output (or write it to a WAV file)
    Send {
        /// File to send
        file: PathBuf,
        /// Transmission profile: robust, normal, fast or turbo
        #[arg(long, default_value = "normal", value_parser = parse_profile)]
        profile: ProfileId,
        /// Peak output level, 0.0 to 1.0 (the system volume applies on top)
        #[arg(long, default_value_t = 0.8)]
        volume: f32,
        /// Write the signal to this WAV file instead of playing it
        #[arg(long)]
        wav: Option<PathBuf>,
        /// Sample rate of the WAV file (48000 or 44100)
        #[arg(long, default_value_t = 48_000)]
        rate: u32,
        /// Packets sent, as a multiple of the minimum needed (1.5 tolerates about 30 % loss)
        #[arg(long, default_value_t = 1.5)]
        redundancy: f32,
        /// Soften the sound: attenuate high frequencies by this many dB per
        /// octave (0 = flat and harsher, 3 = pink-noise slope). A steeper slope
        /// costs margin on the upper band.
        #[arg(long, default_value_t = 3.0)]
        tilt: f32,
        /// Keep sending until interrupted (the receiver can start at any time)
        #[arg(long = "loop")]
        looping: bool,
        /// Output device name (substring); see `sonolink devices`
        #[arg(long)]
        device: Option<String>,
        /// Play on every output channel instead of the first one only
        #[arg(long)]
        stereo: bool,
    },
    /// Listen on the default audio input (or read a WAV file) and rebuild the file
    Recv {
        /// Directory where the received file is written
        #[arg(long, default_value = ".")]
        out: PathBuf,
        /// Read the signal from this WAV file instead of the microphone
        #[arg(long)]
        wav: Option<PathBuf>,
        /// Give up after this many seconds without a decodable frame, once a
        /// transmission has been heard (0 = never)
        #[arg(long, default_value_t = 60.0)]
        timeout: f64,
        /// Only accept this profile (default: detect automatically)
        #[arg(long, value_parser = parse_profile)]
        profile: Option<ProfileId>,
        /// Input device name (substring); see `sonolink devices`
        #[arg(long)]
        device: Option<String>,
    },
    /// Measure every profile through the simulated phone-to-phone channel (Markdown output)
    Bench {
        /// Transfers per table row, one seed each
        #[arg(long, default_value_t = 50)]
        trials: usize,
        /// First seed; seeds are consecutive
        #[arg(long, default_value_t = 1)]
        first_seed: u64,
        /// Main table only, without the degradation curves
        #[arg(long)]
        quick: bool,
        /// Peak level of the transmitted signal, as in `send`
        #[arg(long, default_value_t = 0.8)]
        volume: f32,
        /// Packets sent, as a multiple of the minimum needed
        #[arg(long, default_value_t = 1.5)]
        redundancy: f32,
        /// Spectral tilt of the transmitted signal in dB per octave, as in `send`
        #[arg(long, default_value_t = 3.0)]
        tilt: f32,
        /// Only measure this profile (repeatable; default: all four)
        #[arg(long, value_parser = parse_profile)]
        profile: Vec<ProfileId>,
        /// Worker threads (default: one per CPU)
        #[arg(long)]
        jobs: Option<usize>,
    },
    /// List audio devices
    Devices,
    /// List transmission profiles
    Profiles,
}

fn parse_profile(s: &str) -> Result<ProfileId, String> {
    ProfileId::from_name(s).ok_or_else(|| format!("unknown profile '{s}' (robust, normal, fast, turbo)"))
}

/// Exit codes: 0 success, 1 transfer incomplete, 2 integrity failure, 3 usage or I/O error.
pub enum Failure {
    Incomplete(String),
    Integrity(String),
    Other(String),
}

fn print_profiles() {
    println!(
        "{:8} {:14} {:8} {:5} {:>8} {:>9} {:>14}",
        "profile", "band (Hz)", "constel.", "LDPC", "CP (ms)", "frame (s)", "payload (B/s)"
    );
    for p in profiles() {
        println!(
            "{:8} {:14} {:8} {:5} {:>8.1} {:>9.2} {:>14.0}",
            p.name(),
            format!("{:.0}-{:.0}", p.f_lo_hz(), p.f_hi_hz()),
            p.modulation.name(),
            p.rate.label(),
            p.cp as f64 / 48.0,
            p.frame_duration_s(),
            p.nominal_payload_rate()
        );
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let result = match cli.command {
        Command::Send { file, profile, volume, wav, rate, redundancy, tilt, looping, device, stereo } => {
            send::run(send::SendArgs { file, profile, volume, wav, rate, redundancy, tilt, looping, device, stereo })
        }
        Command::Recv { out, wav, timeout, profile, device } => {
            recv::run(recv::RecvArgs { out, wav, timeout, profile, device })
        }
        Command::Bench { trials, first_seed, quick, volume, redundancy, tilt, profile, jobs } => {
            bench::run(bench::BenchArgs {
                trials,
                first_seed,
                quick,
                volume,
                redundancy,
                tilt,
                profiles: if profile.is_empty() { ProfileId::ALL.to_vec() } else { profile },
                jobs: jobs
                    .unwrap_or_else(|| std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1)),
            })
        }
        Command::Devices => audio::list_devices().map_err(Failure::Other),
        Command::Profiles => {
            print_profiles();
            Ok(())
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(Failure::Incomplete(msg)) => {
            eprintln!("sonolink: {msg}");
            ExitCode::from(1)
        }
        Err(Failure::Integrity(msg)) => {
            eprintln!("sonolink: {msg}");
            ExitCode::from(2)
        }
        Err(Failure::Other(msg)) => {
            eprintln!("sonolink: {msg}");
            ExitCode::from(3)
        }
    }
}
