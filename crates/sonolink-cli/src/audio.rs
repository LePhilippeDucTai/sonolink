//! Sound-card access through cpal (ALSA/PipeWire on Linux, CoreAudio on macOS).

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, Sample, SampleFormat, SampleRate, SizedSample, SupportedStreamConfig};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, SyncSender, TryRecvError};
use std::sync::Arc;

const PREFERRED_RATE: u32 = 48_000;

fn err<E: std::fmt::Display>(context: &str) -> impl Fn(E) -> String + '_ {
    move |e| format!("{context}: {e}")
}

pub fn list_devices() -> Result<(), String> {
    let host = cpal::default_host();
    println!("Audio host: {}", host.id().name());
    let default_out = host.default_output_device().and_then(|d| d.name().ok());
    let default_in = host.default_input_device().and_then(|d| d.name().ok());
    println!("\nOutput devices:");
    for device in host.output_devices().map_err(err("cannot list output devices"))? {
        let name = device.name().unwrap_or_else(|_| "?".into());
        let config = device
            .default_output_config()
            .map(|c| format!("{} Hz, {} ch, {:?}", c.sample_rate().0, c.channels(), c.sample_format()))
            .unwrap_or_else(|e| format!("unavailable ({e})"));
        let mark = if Some(&name) == default_out.as_ref() { "*" } else { " " };
        println!(" {mark} {name}  [{config}]");
    }
    println!("\nInput devices:");
    for device in host.input_devices().map_err(err("cannot list input devices"))? {
        let name = device.name().unwrap_or_else(|_| "?".into());
        let config = device
            .default_input_config()
            .map(|c| format!("{} Hz, {} ch, {:?}", c.sample_rate().0, c.channels(), c.sample_format()))
            .unwrap_or_else(|e| format!("unavailable ({e})"));
        let mark = if Some(&name) == default_in.as_ref() { "*" } else { " " };
        println!(" {mark} {name}  [{config}]");
    }
    println!("\n* = default device");
    Ok(())
}

fn find_device(input: bool, wanted: Option<&str>) -> Result<cpal::Device, String> {
    let host = cpal::default_host();
    let kind = if input { "input" } else { "output" };
    match wanted {
        None => if input { host.default_input_device() } else { host.default_output_device() }
            .ok_or_else(|| format!("no default audio {kind} device")),
        Some(wanted) => {
            let devices: Vec<cpal::Device> = if input {
                host.input_devices().map_err(err("cannot list input devices"))?.collect()
            } else {
                host.output_devices().map_err(err("cannot list output devices"))?.collect()
            };
            let needle = wanted.to_lowercase();
            devices
                .into_iter()
                .find(|d| d.name().map(|n| n.to_lowercase().contains(&needle)).unwrap_or(false))
                .ok_or_else(|| format!("no {kind} device matching '{wanted}' (see `sonolink devices`)"))
        }
    }
}

/// Use the device default configuration, moved to 48 kHz when the device
/// supports it with the same format and channel count.
fn prefer_48k(
    default: SupportedStreamConfig,
    ranges: Vec<cpal::SupportedStreamConfigRange>,
) -> SupportedStreamConfig {
    if default.sample_rate().0 == PREFERRED_RATE {
        return default;
    }
    ranges
        .into_iter()
        .find(|r| {
            r.channels() == default.channels()
                && r.sample_format() == default.sample_format()
                && r.min_sample_rate().0 <= PREFERRED_RATE
                && r.max_sample_rate().0 >= PREFERRED_RATE
        })
        .map(|r| r.with_sample_rate(SampleRate(PREFERRED_RATE)))
        .unwrap_or(default)
}

/// A running capture stream delivering mono `f32` chunks (first channel).
pub struct Capture {
    _stream: cpal::Stream,
    pub rate: u32,
    pub device_name: String,
    pub chunks: Receiver<Vec<f32>>,
    /// Set when the stream reports an error.
    pub failed: Arc<AtomicBool>,
}

fn capture_stream<T>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    tx: Sender<Vec<f32>>,
    failed: Arc<AtomicBool>,
) -> Result<cpal::Stream, cpal::BuildStreamError>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    let channels = config.channels as usize;
    device.build_input_stream(
        config,
        move |data: &[T], _: &cpal::InputCallbackInfo| {
            let mono: Vec<f32> = data.chunks(channels).map(|f| f32::from_sample(f[0])).collect();
            let _ = tx.send(mono);
        },
        move |e| {
            eprintln!("\nsonolink: audio input error: {e}");
            failed.store(true, Ordering::Relaxed);
        },
        None,
    )
}

pub fn start_capture(wanted: Option<&str>) -> Result<Capture, String> {
    let device = find_device(true, wanted)?;
    let device_name = device.name().unwrap_or_else(|_| "?".into());
    let default = device.default_input_config().map_err(err("cannot query the input device"))?;
    let ranges = device.supported_input_configs().map(|r| r.collect()).unwrap_or_default();
    let supported = prefer_48k(default, ranges);
    let config: cpal::StreamConfig = supported.config();
    let (tx, chunks) = std::sync::mpsc::channel();
    let failed = Arc::new(AtomicBool::new(false));
    let f = failed.clone();
    let stream = match supported.sample_format() {
        SampleFormat::F32 => capture_stream::<f32>(&device, &config, tx, f),
        SampleFormat::I16 => capture_stream::<i16>(&device, &config, tx, f),
        SampleFormat::U16 => capture_stream::<u16>(&device, &config, tx, f),
        SampleFormat::I32 => capture_stream::<i32>(&device, &config, tx, f),
        SampleFormat::I8 => capture_stream::<i8>(&device, &config, tx, f),
        SampleFormat::U8 => capture_stream::<u8>(&device, &config, tx, f),
        other => return Err(format!("unsupported input sample format {other:?}")),
    }
    .map_err(err("cannot open the audio input"))?;
    stream.play().map_err(err("cannot start the audio input"))?;
    Ok(Capture { _stream: stream, rate: config.sample_rate.0, device_name, chunks, failed })
}

/// A running playback stream fed with mono `f32` chunks at the device rate.
pub struct Playback {
    /// Keeps the stream alive; dropping it stops the playback.
    pub stream: cpal::Stream,
    pub rate: u32,
    pub device_name: String,
    pub channels: u16,
    /// Bounded queue: `send` blocks while the sound card is busy playing.
    pub chunks: SyncSender<Vec<f32>>,
    /// Set by the audio thread once the queue is closed and fully played.
    pub drained: Arc<AtomicBool>,
    /// Samples the audio thread had to fill with silence because the queue was empty.
    pub underruns: Arc<AtomicU64>,
    pub failed: Arc<AtomicBool>,
}

struct PlaybackState {
    rx: Receiver<Vec<f32>>,
    current: Vec<f32>,
    pos: usize,
    started: bool,
    closed: bool,
    drained: Arc<AtomicBool>,
    underruns: Arc<AtomicU64>,
}

impl PlaybackState {
    fn next_sample(&mut self) -> f32 {
        while self.pos >= self.current.len() && !self.closed {
            match self.rx.try_recv() {
                Ok(chunk) => {
                    self.current = chunk;
                    self.pos = 0;
                    self.started = true;
                }
                Err(TryRecvError::Empty) => {
                    if self.started {
                        self.underruns.fetch_add(1, Ordering::Relaxed);
                    }
                    return 0.0;
                }
                Err(TryRecvError::Disconnected) => {
                    self.closed = true;
                    self.drained.store(true, Ordering::Relaxed);
                }
            }
        }
        if self.closed {
            return 0.0;
        }
        let s = self.current[self.pos];
        self.pos += 1;
        s
    }
}

fn playback_stream<T>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    mut state: PlaybackState,
    all_channels: bool,
    failed: Arc<AtomicBool>,
) -> Result<cpal::Stream, cpal::BuildStreamError>
where
    T: SizedSample + FromSample<f32>,
{
    let channels = config.channels as usize;
    device.build_output_stream(
        config,
        move |data: &mut [T], _: &cpal::OutputCallbackInfo| {
            for frame in data.chunks_mut(channels) {
                let sample = T::from_sample(state.next_sample());
                for (c, out) in frame.iter_mut().enumerate() {
                    *out = if c == 0 || all_channels { sample } else { T::EQUILIBRIUM };
                }
            }
        },
        move |e| {
            eprintln!("\nsonolink: audio output error: {e}");
            failed.store(true, Ordering::Relaxed);
        },
        None,
    )
}

pub fn start_playback(wanted: Option<&str>, all_channels: bool) -> Result<Playback, String> {
    let device = find_device(false, wanted)?;
    let device_name = device.name().unwrap_or_else(|_| "?".into());
    let default = device.default_output_config().map_err(err("cannot query the output device"))?;
    let ranges = device.supported_output_configs().map(|r| r.collect()).unwrap_or_default();
    let supported = prefer_48k(default, ranges);
    let config: cpal::StreamConfig = supported.config();
    let (chunks, rx) = std::sync::mpsc::sync_channel(4);
    let drained = Arc::new(AtomicBool::new(false));
    let underruns = Arc::new(AtomicU64::new(0));
    let failed = Arc::new(AtomicBool::new(false));
    let state = PlaybackState {
        rx,
        current: Vec::new(),
        pos: 0,
        started: false,
        closed: false,
        drained: drained.clone(),
        underruns: underruns.clone(),
    };
    let f = failed.clone();
    let stream = match supported.sample_format() {
        SampleFormat::F32 => playback_stream::<f32>(&device, &config, state, all_channels, f),
        SampleFormat::I16 => playback_stream::<i16>(&device, &config, state, all_channels, f),
        SampleFormat::U16 => playback_stream::<u16>(&device, &config, state, all_channels, f),
        SampleFormat::I32 => playback_stream::<i32>(&device, &config, state, all_channels, f),
        SampleFormat::I8 => playback_stream::<i8>(&device, &config, state, all_channels, f),
        SampleFormat::U8 => playback_stream::<u8>(&device, &config, state, all_channels, f),
        other => return Err(format!("unsupported output sample format {other:?}")),
    }
    .map_err(err("cannot open the audio output"))?;
    stream.play().map_err(err("cannot start the audio output"))?;
    Ok(Playback {
        stream,
        rate: config.sample_rate.0,
        device_name,
        channels: config.channels,
        chunks,
        drained,
        underruns,
        failed,
    })
}
