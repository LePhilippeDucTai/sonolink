<div align="center">

# 🔊 Sonolink

**Send a file from one device to another through the air, as sound.**

No network, no pairing, no cable: a speaker, a microphone, and an
acoustic modem written from scratch in Rust.

[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
![Rust](https://img.shields.io/badge/rust-2021-orange.svg)
![Status](https://img.shields.io/badge/status-prototype-yellow.svg)
![Up to 1.7 kB/s](https://img.shields.io/badge/phone%20channel%20(simulated)-1.7%20kB%2Fs-brightgreen.svg)
![Over the air](https://img.shields.io/badge/over%20the%20air-Steam%20Deck%20%E2%86%92%20iPhone-brightgreen.svg)

</div>

```bash
sonolink recv --out ~/Downloads              # on the receiving device, first
sonolink send report.pdf --profile fast      # on the sending device
```

The sender plays the file on its speaker. The receiver listens, rebuilds the
file and checks its SHA-256 before writing anything. The link is one-way:
there is no acknowledgement, so reliability comes from error-correcting codes
only.

> [!IMPORTANT]
> **Status: prototype.** It works in simulation, in WAV loopback, and in a
> first real test: files up to 39 kB went from a Steam Deck speaker to an
> iPhone at close range with `robust`, `normal` and `fast`
> ([docs/FIELD-TEST.md](docs/FIELD-TEST.md), section 6). Only one of those
> runs has recorded figures, so **every figure below still comes from a
> simulated channel.**

## Highlights

- **Home-made physical layer.** OFDM with 8192-point symbols (171 ms), built
  to survive room reverberation. No libquiet, ggwave or minimodem.
- **Two layers of error correction.** LDPC (CCSDS codes) inside each packet,
  RaptorQ fountain code across packets: any sufficient set of packets
  rebuilds the file, whichever frames were lost.
- **Start listening at any time.** Every frame stands alone. With `--loop`
  the sender repeats forever and a late receiver still completes.
- **Clock recovery.** Two sound cards never run at the same rate; the
  receiver measures the offset on each frame and resamples (100 ppm is
  routine, about 300 ppm is the limit).
- **Never a wrong file.** SHA-256 over the original file; on a mismatch
  nothing is written. Zero wrong files in every benchmark run.
- **Transparent compression.** zstd when it saves at least 3 %.
- **A browser receiver.** The modem compiles to WebAssembly: a phone opens a
  page, listens, decodes on the device and shows the file.
- **A sound you can live with.** The preamble is noise-like and the spectrum
  falls by 3 dB per octave, so a transfer is one steady, soft hiss.
- **Honest benchmarks.** A separate channel simulator, with frozen
  parameters and no code shared with the modem.

## How it works

```mermaid
flowchart LR
    subgraph Sender
        A[File] --> B[SHA-256<br/>zstd]
        B --> C[RaptorQ<br/>fountain code]
        C --> D[128-byte packets<br/>CRC-32]
        D --> E[LDPC<br/>scramble, interleave]
        E --> F[OFDM frames<br/>noise-like preamble]
    end
    F -. "speaker → air → microphone" .-> G
    subgraph Receiver
        G[Preamble detection<br/>timing] --> H[Channel estimate<br/>clock recovery]
        H --> I[Equalise<br/>soft demapping]
        I --> J[LDPC decode<br/>CRC-32]
        J --> K[RaptorQ decode<br/>unzstd]
        K --> L[SHA-256 check<br/>File]
    end
```

The dominant impairment in a room is not noise but echo. Echo that arrives
after the cyclic prefix lands in the next symbol and acts as noise that grows
with the signal, so turning the volume up does not help. Sonolink therefore
uses very long symbols and a 43 to 64 ms cyclic prefix: worth 7 to 10 dB in a
reverberant room, at no cost in rate. The full reasoning, with figures, is in
[docs/DESIGN.md](docs/DESIGN.md).

## Profiles

| Profile | Modulation | Inner code | Band | Minimum SNR | Intended use |
|---|---|---|---|---:|---|
| `robust` | BPSK | LDPC 1/2 | 1.0-6.0 kHz | 0.5 dB | Far, quiet volume, noisy room |
| `normal` | QPSK | LDPC 2/3 | 0.8-8.0 kHz | 5.0 dB | 1 to 3 m in a room |
| `fast` | 16-QAM | LDPC 2/3 | 0.6-10.6 kHz | 10.5 dB | About 1 m, good hardware |
| `turbo` | 64-QAM | LDPC 4/5 | 0.5-12.0 kHz | 18.5 dB | Cable, or an echo-free path |

Minimum SNR is the in-band figure measured in white noise. The receiver
recognises the profile from the preamble; nothing to configure on that side.

## Benchmarks

All figures are **simulated**. Two independent channel models are used, and
both are reproducible from fixed seeds.

### Phone-to-phone channel

`sonolink bench` runs the modem through `sonolink-sim`: two phones on a
table, 15 to 20 cm apart. The model includes speaker distortion and
clipping, a limiter, uneven speaker and microphone responses, a table
bounce, early reflections, a reverberant tail (RT60 0.3 s), a 100 ppm clock
offset with drift, a 48 kHz to 44.1 kHz conversion, pink and white noise,
and 16-bit quantisation. Its assumptions are written down and frozen in
[docs/CHANNEL-MODEL.md](docs/CHANNEL-MODEL.md).

50 transfers per row, one seed each, default settings (noise-like preamble,
spectrum tilted by 3 dB per octave):

| Profile | File | Restored | Useful rate | Decoded after | Codewords lost |
|---|---|---:|---:|---:|---:|
| `robust` | 4 kB random | 50/50 | 160 B/s | 25.6 s | 0.0 % |
| `robust` | 32 kB text | 50/50 | 427 B/s | 76.8 s | 0.0 % |
| `normal` | 16 kB random | 50/50 | 686 B/s | 23.9 s | 0.0 % |
| `normal` | 32 kB text | 50/50 | 1567 B/s | 20.9 s | 0.0 % |
| `fast` | 48 kB random | 50/50 | **1662 B/s** | 29.6 s | 0.6 % |
| `fast` | 32 kB text | 50/50 | **3325 B/s** | 9.9 s | 0.7 % |
| `turbo` | 128 kB random | 0/50 | - | - | 91.8 % |
| `turbo` | 32 kB text | 0/50 | - | - | 91.7 % |

Useful rate is bytes of the original file per second, from the first frame
heard to the frame that completes the file, every overhead included. The
text file is French prose that zstd shrinks by a factor of 2.5.

`robust`, `normal` and `fast` also restore **100 transfers out of 100 on
fresh seeds** (101 to 200) for both files, and no run has ever delivered a
wrong file.

`turbo` does not survive this channel: the receiver sees about 18 dB of SNR,
just under what 64-QAM needs, and its short cyclic prefix does not absorb
the echo. It stays a cable profile.

How far each profile can be pushed, one parameter at a time (25 transfers
per cell):

| Reference SNR | 36 dB | 30 dB (nominal) | 24 dB | 18 dB | 12 dB | 6 dB | 0 dB |
|---|---:|---:|---:|---:|---:|---:|---:|
| `robust` | 25/25 | 25/25 | 25/25 | 25/25 | 25/25 | 4/25 | 0/25 |
| `normal` | 25/25 | 25/25 | 25/25 | 21/25 | 0/25 | 0/25 | 0/25 |
| `fast` | 25/25 | 25/25 | 8/25 | 0/25 | 0/25 | 0/25 | 0/25 |

| Direct-to-reverberant ratio | 20 dB | 10 dB (nominal) | 5 dB | 0 dB | -5 dB |
|---|---:|---:|---:|---:|---:|
| `robust`, `normal`, `fast` | 25/25 | 25/25 | 25/25 | 25/25 | 25/25 |

| Total clock offset | 0 ppm | 100 ppm (nominal) | 300 ppm | 1000 ppm |
|---|---:|---:|---:|---:|
| `robust`, `normal`, `fast` | 25/25 | 25/25 | 25/25 | 0/25 |

Reading: reverberation is handled; `fast` has less than 6 dB of noise margin
in this model, `normal` has about 12 dB (21/25 at that point) and `robust` at
least 18 dB. The softer sound has a price: with the former chirp preamble and
a flat spectrum, `robust` restored 21/25 at 6 dB and `fast` 12/25 at 24 dB.
`fast` also stops working when the speaker is driven 10 dB into distortion
(0/25).
The reference SNR is defined for a full-scale sine; the receiver measures
about 10 dB less on the actual signal. The complete tables, including the
drive-level sweep and the "which impairment limits the link" breakdown, are
in [docs/BENCH.md](docs/BENCH.md).

### White noise and rooms

The test suite uses a second, simpler channel that isolates one impairment
at a time with an exact in-band SNR.

| Profile | Raw rate | Useful rate, random file | Useful rate, source code | Minimum SNR |
|---|---:|---:|---:|---:|
| `robust` | 3.9 kbit/s | 164 B/s | 655 B/s | 0.5 dB |
| `normal` | 11.2 kbit/s | 670 B/s | 2526 B/s | 5.0 dB |
| `fast` | 28.2 kbit/s | 1826 B/s | 6890 B/s | 10.5 dB |
| `turbo` | 62.9 kbit/s | 4727 B/s | 17833 B/s | 18.5 dB |

| Simulated room | `robust` | `normal` | `fast` | `turbo` |
|---|:---:|:---:|:---:|:---:|
| Near field (RT60 0.3 s, DRR +20 dB) | ✅ | ✅ | ✅ | ✅ |
| Damped room, close (RT60 0.3 s, DRR +6 dB) | ✅ | ✅ | ✅ | ❌ |
| Living room, about 1 m (RT60 0.5 s, DRR 0 dB) | ✅ | ✅ | ✅ | ❌ |
| Living room, about 2 m (RT60 0.5 s, DRR -6 dB) | ✅ | ✅ | ❌ | ❌ |
| Live room, about 3 m (RT60 0.6 s, DRR -10 dB) | ✅ | ✅ | ❌ | ❌ |

A 1 MB file goes through a WAV round trip in 213 s with `turbo`
(4917 B/s). Clock offsets of ±100 ppm, 44.1 kHz devices, a 7 kHz
microphone low-pass and impulsive noise are covered too: see
[docs/RESULTS.md](docs/RESULTS.md).

### Reproduce

```bash
cargo test --workspace     # unit tests, both channels, WAV round trips (about 1 min)
tools/make-results.sh      # rewrites docs/RESULTS.md from the test output
tools/bench.sh             # rewrites docs/BENCH.md (about 25 min on 8 cores)

sonolink bench --quick --trials 100 --first-seed 101    # fresh seeds, main table only
```

## Install

```bash
git clone https://github.com/LePhilippeDucTai/sonolink.git
cd sonolink
cargo build --release      # binary: target/release/sonolink
```

Requirements: a recent stable Rust toolchain. Linux also needs a C compiler,
`pkg-config` and the ALSA development files (Debian or Ubuntu:
`sudo apt install build-essential pkg-config libasound2-dev`). On SteamOS,
which ships none of them, `.cargo/config.toml` points to the shims in
`tools/steamos/`; on other systems the shims defer to the system tools.
macOS support comes from CoreAudio through `cpal` and is untested.

## Usage

| Command | Purpose |
|---|---|
| `sonolink send <file> [--profile robust\|normal\|fast\|turbo] [--volume 0.8]` | Play the file on the default output |
| `sonolink send <file> --loop` | Repeat until Ctrl-C; the receiver can start at any time |
| `sonolink send <file> --redundancy 2.0` | Send twice the minimum number of packets (default 1.5) |
| `sonolink send <file> --tilt 0` | Flat spectrum: harsher sound, slightly more margin (default 3 dB per octave, softer) |
| `sonolink send <file> --wav out.wav [--rate 44100]` | Write the signal to a WAV file instead |
| `sonolink recv [--out <dir>] [--timeout 60]` | Listen on the default input, write the verified file |
| `sonolink recv --wav in.wav` | Decode a recording |
| `sonolink bench [--trials 50] [--quick] [--profile fast] [--tilt 3]` | Benchmark through the simulated phone channel |
| `sonolink devices` / `sonolink profiles` | List audio devices / profiles |

Exit codes of `recv`: 0 file written and verified, 1 transfer incomplete,
2 integrity error (nothing written), 3 usage or I/O error.

Tips for a first try: start the receiver first, keep both devices still on a
table, disable microphone effects (noise suppression, echo cancellation,
automatic gain), and begin with `normal`. At the end of a reception, `recv`
prints the estimated SNR per 1 kHz band, which tells which profile the real
channel allows.

## Browser receiver

`web/` is a receiver that runs in a phone browser: it captures the
microphone, decodes with the same Rust modem compiled to WebAssembly, and
shows the received file (text, image, audio and video preview; open, save,
share). Nothing leaves the phone. It can also decode a recording file.

```bash
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli --version 0.2.127
tools/build-web.sh         # writes web/pkg
tools/serve-web.py         # https://<local address>:8443/, self-signed certificate
```

Browsers give microphone access to HTTPS pages only. `serve-web.py` creates a
self-signed certificate, which the phone must accept once. Behind a proxy
that already provides a trusted certificate, serve plain HTTP instead, for
example with Tailscale:

```bash
tools/serve-web.py --http --bind 127.0.0.1 --port 8771
tailscale serve --bg --https=8446 http://127.0.0.1:8771
```

The page is in French. It was tested on an iPhone (Safari) through the
Tailscale setup only: on that network the phone did not reach the sender
over the local address, so the self-signed setup is untested on a phone. In the browser build, zstd payloads are decoded by a
pure-Rust implementation.

## Repository layout

| Path | Role |
|---|---|
| `crates/sonolink-core` | The modem: OFDM physical layer, LDPC, RaptorQ session layer. Pure, no I/O. |
| `crates/sonolink-cli` | The `sonolink` binary: sound card through `cpal`, WAV through `hound`, benchmark. |
| `crates/sonolink-sim` | Phone-to-phone channel simulator. Shares no code with the modem. |
| `crates/sonolink-web` | WebAssembly bindings of the receiver. |
| `web/` | Browser receiver page (uses `web/pkg`, built by `tools/build-web.sh`). |
| `docs/DESIGN.md` | Every design choice, with figures, and ways to gain throughput. |
| `docs/RESULTS.md`, `docs/BENCH.md` | Generated result tables. |
| `docs/CHANNEL-MODEL.md` | Assumptions of the phone channel simulator. |
| `docs/FIELD-TEST.md` | Step-by-step real-world test, with the table to fill. |
| `refs/` | Reference file for the benchmark (public-domain text). |

## Limits and roadmap

- **Barely tested on real hardware.** One device pair, one room, close
  range, files up to 39 kB. The 1 m and 2-3 m tests are still to do; the
  simulators can be wrong in both directions.
- Both devices must stay still: a frame lasts about 3 s and the channel is
  estimated once per frame.
- The band of each profile is fixed. Nothing adapts to a device that cuts
  part of it.
- One file at a time, no encryption, no resume across sessions.

Next candidates: an intermediate profile between `fast` and `turbo` (the
receiver measures about 18 dB in the phone channel, far above what `fast`
needs in white noise and just short of what `turbo` needs),
and a sender in the browser, for phone-to-phone transfers. More ideas,
ranked by expected gain, are in
[docs/DESIGN.md](docs/DESIGN.md#12-ways-to-gain-throughput): a wider band,
bit loading per sub-band, decision-directed channel re-estimation.

## License

[MIT](LICENSE)
