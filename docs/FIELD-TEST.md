# Field test procedure

Goal: measure the real useful throughput from the Steam Deck (speaker) to a
laptop (microphone), at about 1 m and then at 2-3 m, in a quiet room.

Status: **partly run.** First real transfers, from the Steam Deck speaker to
an iPhone, are recorded in section 6. The laptop table at 1 m and 2-3 m is
still empty; every figure in `RESULTS.md` and `BENCH.md` is a simulation.

## 1. Build on both devices

On the Steam Deck:

```bash
export PATH="$HOME/.cargo/bin:$PATH"
cd sonolink
cargo build --release
```

On the laptop:

1. Install Rust (https://rustup.rs).
2. Linux only: install a C compiler, `pkg-config` and the ALSA headers
   (Debian/Ubuntu: `sudo apt install build-essential pkg-config libasound2-dev`).
3. Copy the `sonolink` folder to the laptop (without `target/`).
4. Run `cargo build --release` in that folder.

The binary is `target/release/sonolink` on both devices. The commands below
assume you run them from the `sonolink` folder.

## 2. Prepare the test files

On the Deck:

```bash
mkdir -p ~/sonolink-test && cd ~/sonolink-test
head -c 10000  /dev/urandom > t10k.bin     # for robust
head -c 50000  /dev/urandom > t50k.bin     # for normal
head -c 150000 /dev/urandom > t150k.bin    # for fast and turbo
sha256sum t*.bin
```

Random files do not compress, so the measured rate is the raw modem rate.
`sonolink send` also prints the SHA-256 of the file it sends.

## 3. Check each device alone

1. On the Deck, run `target/release/sonolink devices`. Check that a default
   output device is listed (marked `*`).
2. On the laptop, run `target/release/sonolink devices`. Check that a default
   input device is listed.
3. On the laptop, run `target/release/sonolink recv --out /tmp`.
4. Speak near the laptop. The status line shows `input level` in dBFS. It
   must be low in silence and rise clearly when you speak. If it says `input is digital silence`, the microphone is muted
   or the wrong input is selected: fix that first.
5. On macOS, allow microphone access for the terminal when asked.
6. Stop with Ctrl-C.
7. Disable every microphone effect on the laptop: noise suppression, echo
   cancellation, "voice enhancement", automatic gain.

## 4. Set up the room

1. Choose a quiet room. Close the windows. Turn off music, TV and fans.
2. Put both devices on a table. They must not move during a transfer.
3. Point the Deck speakers towards the laptop. With the default settings the
   sound comes from the left speaker only.
4. Put the laptop 1 m from the Deck, with a clear line of sight.
5. Set the Deck volume to about 70 %. The sound must be clearly audible but
   not distorted.
6. Do not walk between or around the devices during a transfer.

## 5. Run one transfer

Repeat these steps for each row of the table.

1. On the laptop, start the receiver:
   ```bash
   target/release/sonolink recv --out ~/sonolink-received
   ```
   (Create the folder first: `mkdir -p ~/sonolink-received`.)
2. Wait for the line `Listening`.
3. On the Deck, start the sender with the profile of the row:
   ```bash
   target/release/sonolink send ~/sonolink-test/t50k.bin --profile normal --loop
   ```
   `--loop` repeats until you stop it, so the receiver always gets enough.
4. Watch the laptop. The status line shows the packets received, the codeword
   error rate (`cw err`), the SNR and the clock offset.
5. When the laptop prints `Received ...`, stop the sender with Ctrl-C.
6. Copy these lines from the laptop into the table:
   - `SHA-256 ... (verified)`: write OK. Any integrity error: write FAILED.
   - `Rate ... B/s useful (... s; ...)`: the useful rate and the duration.
   - `Link ...`: codeword errors and SNR.
7. Keep the `Estimated SNR per band` block of at least one run per distance.
   It shows which part of the band the hardware really passes.
8. If nothing is received after 2 minutes, stop both sides with Ctrl-C. Write
   "no decode" in the row and note what the status line said (no frame
   detected, frames detected but not decodable, or packets stuck at some
   percentage).

Profile and file for each run:

| Profile | File | Expected duration if all goes well |
|---|---|---|
| robust | `t10k.bin` | about 1 min |
| normal | `t50k.bin` | about 1 min 15 s |
| fast | `t150k.bin` | about 1 min 25 s |
| turbo | `t150k.bin` | about 30 s (expected to work only within about 10 cm) |

## 6. Results

### First real transfers: Steam Deck to iPhone (2026-12-22)

Sender: Steam Deck internal speaker, system volume 70 %, `--volume 0.8`.
Receiver: iPhone on the same table at close range (distance not measured),
quiet room. Run 1 was recorded with Voice Memos (lossless) and decoded with
`sonolink recv --wav`. Runs 2 to 6 were decoded live on the iPhone by the
browser receiver (`web/`, Safari); for those, only the outcome was written
down, not the link figures shown by the page.

| # | Profile | File | Sender settings | Outcome | Useful rate (B/s) | Codeword errors | SNR (dB) | Clock (ppm) |
|---|---|---|---|---|---|---|---|---|
| 1 | robust | 4 kB random | chirp preamble, flat | verified | 174 (23.0 s) | 0.0 % | 10.4 | +33 |
| 2 | robust | 14 kB WebP | chirp preamble, flat, redundancy 2 | verified | not recorded | | | |
| 3 | normal | 14 kB WebP | chirp preamble, flat, redundancy 2 | verified | not recorded | | | |
| 4 | fast | 39 kB WebP | chirp preamble, flat, redundancy 2.5 | verified | not recorded | | | |
| 5 | fast | 39 kB WebP | noise-like preamble, flat, redundancy 2.5 | verified | not recorded | | | |
| 6 | fast | 39 kB WebP | noise-like preamble, tilt 3 dB per octave, redundancy 1.5 | verified | not recorded | | | |

Runs 1 to 4 used the first preamble (a chirp, 3.5 dB louder than the
payload); runs 5 and 6 use the current noise-like preamble.

Estimated SNR per band of run 1:

```
   1000-2000  Hz   12.0 dB
   2000-3000  Hz   12.6 dB
   3000-4000  Hz    6.5 dB
   4000-5000  Hz    3.3 dB
   5000-6000  Hz    2.8 dB
   6000-7000  Hz    4.2 dB
```

In run 1 the channel falls off above 3 kHz. Whether that comes from the
speaker, the microphone or the placement is not known. The recording peaked
at -10.5 dBFS.

A recording compressed by Voice Memos (AAC) is expected to cap the SNR near
7.5 dB (measured in loopback with AAC at 64 kbit/s): enough for `robust` and
`normal`, not for `fast`. Use the lossless setting.

### Laptop table (to fill)

Room: ____________________  Laptop model: ____________________  Date: __________

| # | Profile | Distance | Duration (s) | Useful rate (B/s) | Codeword errors (%) | SNR (dB) | SHA-256 OK |
|---|---|---|---|---|---|---|---|
| 1 | robust | 1 m | | | | | |
| 2 | normal | 1 m | | | | | |
| 3 | fast | 1 m | | | | | |
| 4 | turbo | 10 cm | | | | | |
| 5 | robust | 2-3 m | | | | | |
| 6 | normal | 2-3 m | | | | | |
| 7 | fast | 2-3 m | | | | | |

Estimated SNR per band, copied from one run at 1 m and one run at 2-3 m:

```
(paste here)
```

## 7. If a run fails

| Symptom on the laptop | Likely cause | Try |
|---|---|---|
| `input is digital silence` | Microphone muted or wrong input | Unmute; pick the input with `--device` |
| `listening`, level does not rise when the Deck plays | Wrong input device, or Deck volume at zero | Check both volumes |
| `frame(s) detected but not decodable` | Signal too weak, too reverberant or distorted | Move closer; change the volume (lower it if the sound is harsh); use a more robust profile |
| Packets advance slowly, many codeword errors | Profile too fast for this distance | Use the next more robust profile |
| SNR is high but codeword errors stay high | Microphone processing or speaker distortion | Disable microphone effects; lower the Deck volume |
| SNR per band collapses above some frequency | The microphone or speaker cuts there | Use a profile whose band stays below it |
| Clock offset above ±150 ppm, or changing between frames | Resampling inside the audio stack | Note it in the table; try `--device` with a hardware device |

Optional extra runs, once the table is filled:

- Add `--stereo` on the Deck and compare the rate with run 2.
- Send a real document (text, PDF) with `normal` and note the rate: zstd
  compression is reported in the `Rate` line.
- Start the receiver 20 s after the sender (with `--loop`) and check that it
  still completes.
