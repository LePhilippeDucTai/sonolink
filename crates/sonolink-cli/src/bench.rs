//! `sonolink bench`: the modem through the simulated phone-to-phone channel
//! of `sonolink-sim`, over many seeds. Prints Markdown on standard output.
//!
//! The simulator shares no signal-processing code with the modem and its
//! nominal parameters are frozen (see `docs/CHANNEL-MODEL.md`), so these
//! figures are harder to flatter than the white-noise tables of the test
//! suite.

use crate::Failure;
use sonolink_core::rx::Receiver;
use sonolink_core::session::TxSession;
use sonolink_core::tx::modulate_all_tilted;
use sonolink_core::util::Rng;
use sonolink_core::ProfileId;
use sonolink_sim::Params;
use std::fmt::Write as _;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

pub struct BenchArgs {
    pub trials: usize,
    pub first_seed: u64,
    pub quick: bool,
    pub volume: f32,
    pub redundancy: f32,
    pub tilt: f32,
    pub profiles: Vec<ProfileId>,
    pub jobs: usize,
}

/// Compressible reference file: the first 32 kB of a public-domain novel.
const TEXT: &[u8] = include_bytes!("../../../refs/verne-32k.txt");

/// Outcome of one transfer through the simulated channel.
#[derive(Clone, Debug, Default)]
struct Trial {
    ok: bool,
    /// A file was delivered and it differs from the one sent.
    wrong: bool,
    /// Seconds between the first good frame and completion.
    transfer_s: Option<f64>,
    codewords: u64,
    codewords_ok: u64,
    snr_db: f32,
    decoded_any: bool,
}

fn random_bytes(len: usize, seed: u64) -> Vec<u8> {
    let mut v = vec![0u8; len];
    Rng::new(seed).fill_bytes(&mut v);
    v
}

/// Incompressible file size for the main table: 25 to 35 s of air time each.
fn table_file_len(id: ProfileId) -> usize {
    match id {
        ProfileId::Robust => 4 << 10,
        ProfileId::Normal => 16 << 10,
        ProfileId::Fast => 48 << 10,
        ProfileId::Turbo => 128 << 10,
    }
}

/// Small file for the degradation curves: a handful of frames.
fn curve_file_len(id: ProfileId) -> usize {
    match id {
        ProfileId::Robust => 1 << 10,
        ProfileId::Normal => 4 << 10,
        ProfileId::Fast => 12 << 10,
        ProfileId::Turbo => 24 << 10,
    }
}

fn run_trial(audio: &[f32], data: &[u8], params: &Params, seed: u64) -> Trial {
    let out = sonolink_sim::run(audio, params, seed);
    let mut rx = Receiver::new(out.fs.round() as u32);
    for chunk in out.samples.chunks(4096) {
        rx.push(chunk);
        if rx.is_finished() {
            break;
        }
    }
    rx.finish();
    let stats = rx.stats().clone();
    let (ok, wrong) = match rx.take_result() {
        Some(Ok(file)) => (file.data == data, file.data != data),
        _ => (false, false),
    };
    Trial {
        ok,
        wrong,
        transfer_s: if ok { stats.transfer_time_s() } else { None },
        codewords: stats.codewords,
        codewords_ok: stats.codewords_ok,
        snr_db: stats.snr_db,
        decoded_any: stats.frames_good > 0,
    }
}

/// One cell of a table: a file sent with a profile through one channel, over all seeds.
struct Case {
    audio: Vec<f32>,
    data: Vec<u8>,
    params: Params,
}

impl Case {
    fn new(id: ProfileId, data: &[u8], params: Params, args: &BenchArgs) -> Case {
        let mut audio = modulate_all_tilted(
            TxSession::from_bytes("bench.bin", data),
            id,
            args.redundancy,
            args.tilt,
        );
        for s in audio.iter_mut() {
            *s *= args.volume;
        }
        Case { audio, data: data.to_vec(), params }
    }

    fn air_time_s(&self) -> f64 {
        self.audio.len() as f64 / 48_000.0 - 0.5
    }
}

/// Run every (case, seed) pair on `jobs` threads. Results keep the case order.
fn run_cases(cases: &[Case], seeds: &[u64], jobs: usize, label: &str) -> Vec<Vec<Trial>> {
    let total = cases.len() * seeds.len();
    let next = AtomicUsize::new(0);
    let results = Mutex::new(vec![vec![Trial::default(); seeds.len()]; cases.len()]);
    std::thread::scope(|scope| {
        for _ in 0..jobs.max(1) {
            scope.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                if i >= total {
                    break;
                }
                let (c, s) = (i / seeds.len(), i % seeds.len());
                let trial = run_trial(&cases[c].audio, &cases[c].data, &cases[c].params, seeds[s]);
                results.lock().unwrap()[c][s] = trial;
                if (i + 1).is_multiple_of(20) || i + 1 == total {
                    eprintln!("bench: {label} {}/{total}", i + 1);
                }
            });
        }
    });
    results.into_inner().unwrap()
}

fn median(mut v: Vec<f64>) -> Option<f64> {
    if v.is_empty() {
        return None;
    }
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    Some(v[v.len() / 2])
}

fn successes(trials: &[Trial]) -> usize {
    trials.iter().filter(|t| t.ok).count()
}

fn lost_pct(trials: &[Trial]) -> f64 {
    let total: u64 = trials.iter().map(|t| t.codewords).sum();
    let ok: u64 = trials.iter().map(|t| t.codewords_ok).sum();
    if total == 0 {
        100.0
    } else {
        100.0 * (1.0 - ok as f64 / total as f64)
    }
}

fn median_snr(trials: &[Trial]) -> String {
    match median(trials.iter().filter(|t| t.decoded_any).map(|t| t.snr_db as f64).collect()) {
        Some(s) => format!("{s:.1}"),
        None => "-".into(),
    }
}

fn main_table(args: &BenchArgs, seeds: &[u64], out: &mut String) {
    let nominal = Params::nominal();
    let mut cases = Vec::new();
    let mut rows = Vec::new();
    for &id in &args.profiles {
        let random = random_bytes(table_file_len(id), 7);
        for (label, data) in [
            (format!("random, {} kB", random.len() >> 10), random.as_slice()),
            (format!("French text, {} kB", TEXT.len() >> 10), TEXT),
        ] {
            cases.push(Case::new(id, data, nominal.clone(), args));
            rows.push((id, label, data.len()));
        }
    }
    let results = run_cases(&cases, seeds, args.jobs, "main table");
    writeln!(
        out,
        "| Profile | File | Restored | Useful rate, median (B/s) | Decoded after, median (s) | Air time sent (s) | Codewords lost | Estimated SNR, median (dB) | Wrong file delivered |\n|---|---|---:|---:|---:|---:|---:|---:|---:|"
    )
    .unwrap();
    for ((id, label, len), (case, trials)) in rows.iter().zip(cases.iter().zip(&results)) {
        let time = median(trials.iter().filter_map(|t| t.transfer_s).collect());
        let (rate, after) = match time {
            Some(t) => (format!("{:.0}", *len as f64 / t), format!("{t:.1}")),
            None => ("-".into(), "-".into()),
        };
        writeln!(
            out,
            "| {} | {} | {}/{} | {} | {} | {:.1} | {:.1} % | {} | {} |",
            id.name(),
            label,
            successes(trials),
            trials.len(),
            rate,
            after,
            case.air_time_s(),
            lost_pct(trials),
            median_snr(trials),
            trials.iter().filter(|t| t.wrong).count()
        )
        .unwrap();
    }
}

/// Success rate of each profile when one channel parameter moves away from nominal.
fn curve(
    args: &BenchArgs,
    seeds: &[u64],
    out: &mut String,
    title: &str,
    column: &str,
    values: &[f64],
    set: impl Fn(&mut Params, f64),
) {
    let mut cases = Vec::new();
    for &id in &args.profiles {
        let data = random_bytes(curve_file_len(id), 11);
        for &v in values {
            let mut params = Params::nominal();
            set(&mut params, v);
            cases.push(Case::new(id, &data, params, args));
        }
    }
    let results = run_cases(&cases, seeds, args.jobs, column);
    writeln!(out, "\n### {title}\n").unwrap();
    write!(out, "| Profile |").unwrap();
    for v in values {
        write!(out, " {column} = {v} |").unwrap();
    }
    write!(out, "\n|---|").unwrap();
    for _ in values {
        write!(out, "---:|").unwrap();
    }
    writeln!(out).unwrap();
    for (p, id) in args.profiles.iter().enumerate() {
        write!(out, "| {} |", id.name()).unwrap();
        for v in 0..values.len() {
            let trials = &results[p * values.len() + v];
            write!(out, " {}/{} |", successes(trials), trials.len()).unwrap();
        }
        writeln!(out).unwrap();
    }
}

/// Remove the channel impairments one at a time: which one limits the link?
fn probe(args: &BenchArgs, seeds: &[u64], out: &mut String) {
    type Variant = (&'static str, fn(&mut Params));
    let variants: [Variant; 7] = [
        ("nominal", |_| {}),
        ("no noise", |p| p.snr_ref_db = 90.0),
        ("no reverberation", |p| {
            p.drr_db = 60.0;
            p.early_count = 0;
        }),
        ("no speaker non-linearity", |p| {
            p.a2 = 0.0;
            p.a3 = 0.0;
            p.speaker_clip = 100.0;
        }),
        ("no limiter", |p| p.gain_wobble_db = 0.0),
        ("no clock offset or drift", |p| {
            p.ppm_tx = 0.0;
            p.ppm_rx = 0.0;
            p.drift_ppm_s = 0.0;
        }),
        ("flat speaker and microphone", |p| {
            p.spk_hp_hz = 20.0;
            p.spk_hp2_hz = 20.0;
            p.spk_lp_hz = 20_000.0;
            p.spk_peaks.clear();
            p.ripple_count = 0;
            p.mic_peak.2 = 0.0;
            p.mic_lp_hz = 20_000.0;
        }),
    ];
    let mut cases = Vec::new();
    for (_, change) in &variants {
        for &id in &args.profiles {
            let data = random_bytes(curve_file_len(id), 11);
            let mut params = Params::nominal();
            change(&mut params);
            cases.push(Case::new(id, &data, params, args));
        }
    }
    let results = run_cases(&cases, seeds, args.jobs, "probe");
    writeln!(out, "\n### What limits the link\n").unwrap();
    writeln!(
        out,
        "One impairment is removed at a time. Each cell is the median SNR estimated by the receiver (dB), then the share of codewords lost.\n"
    )
    .unwrap();
    write!(out, "| Channel |").unwrap();
    for id in &args.profiles {
        write!(out, " {} |", id.name()).unwrap();
    }
    write!(out, "\n|---|").unwrap();
    for _ in &args.profiles {
        write!(out, "---:|").unwrap();
    }
    writeln!(out).unwrap();
    for (v, (name, _)) in variants.iter().enumerate() {
        write!(out, "| {name} |").unwrap();
        for p in 0..args.profiles.len() {
            let trials = &results[v * args.profiles.len() + p];
            write!(out, " {} dB, {:.0} % |", median_snr(trials), lost_pct(trials)).unwrap();
        }
        writeln!(out).unwrap();
    }
}

pub fn run(args: BenchArgs) -> Result<(), Failure> {
    if args.trials == 0 {
        return Err(Failure::Other("--trials must be at least 1".into()));
    }
    if !(0.0..=1.0).contains(&args.volume) {
        return Err(Failure::Other("--volume must be between 0.0 and 1.0".into()));
    }
    let seeds: Vec<u64> = (args.first_seed..args.first_seed + args.trials as u64).collect();
    let nominal = Params::nominal();
    let mut out = String::new();
    writeln!(
        out,
        "Simulated phone-to-phone channel, fingerprint `{}`: sender at 48 kHz, receiver at 44.1 kHz, clock offset 100 ppm, reference SNR {} dB, direct-to-reverberant ratio about 10 dB. {} trials per row (seeds {} to {}), peak level {}, redundancy {}{}.\n",
        nominal.fingerprint(),
        nominal.snr_ref_db,
        args.trials,
        args.first_seed,
        args.first_seed + args.trials as u64 - 1,
        args.volume,
        args.redundancy,
        if args.tilt > 0.0 { format!(", spectral tilt -{} dB per octave", args.tilt) } else { String::new() }
    )
    .unwrap();
    main_table(&args, &seeds, &mut out);
    if !args.quick {
        let few = &seeds[..seeds.len().min(seeds.len().div_ceil(2).max(8))];
        writeln!(out, "\nThe tables below use a small random file (1 to 24 kB) and {} trials per cell.", few.len())
            .unwrap();
        curve(
            &args,
            few,
            &mut out,
            "Success rate against the reference SNR",
            "SNR (dB)",
            &[36.0, 30.0, 24.0, 18.0, 12.0, 6.0, 0.0],
            |p, v| p.snr_ref_db = v,
        );
        curve(
            &args,
            few,
            &mut out,
            "Success rate against reverberation (direct energy over reverberant tail energy, RT60 0.3 s)",
            "DRR (dB)",
            &[20.0, 10.0, 5.0, 0.0, -5.0],
            |p, v| p.drr_db = v,
        );
        curve(
            &args,
            few,
            &mut out,
            "Success rate against the speaker drive level (above 0 dB the speaker distorts and clips)",
            "level (dB)",
            &[-12.0, -6.0, 0.0, 3.0, 6.0, 10.0],
            |p, v| p.volume_db = v,
        );
        curve(
            &args,
            few,
            &mut out,
            "Success rate against the total clock offset",
            "offset (ppm)",
            &[0.0, 100.0, 300.0, 1000.0],
            |p, v| {
                p.ppm_tx = 0.6 * v;
                p.ppm_rx = -0.4 * v;
            },
        );
        probe(&args, &few[..few.len().min(8)], &mut out);
    }
    print!("{out}");
    Ok(())
}
