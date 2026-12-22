# Simulated phone-to-phone channel

`crates/sonolink-sim` models two phones lying on a table, 15 to 20 cm apart:
speaker, room, clocks and microphone. `sonolink bench` runs the modem through
it; the tables are in [BENCH.md](BENCH.md).

**No value below was measured on real phones.** They come from public orders
of magnitude (MEMS microphone data sheets, room acoustics, crystal
tolerances) and lean pessimistic. A field test will say whether they are too
harsh or too kind.

## Rules

- The simulator shares no signal-processing code with the modem. It has its
  own resampler (64 taps, Kaiser beta 10), its own filters and its own random
  generator. The 48 kHz to 44.1 kHz conversion is therefore not the exact
  inverse of the modem's.
- The nominal values are frozen. They are not tuned to make the modem pass.
- Every benchmark table prints the **fingerprint** of the parameters
  (`Params::fingerprint`). The nominal fingerprint is `4c44edfd538498ba`. If
  it changes, the simulator changed and every figure must be measured again.
- Every random element depends on the seed only, so a run is reproducible.

## Chain and nominal values

| Step | Nominal value | Reason |
|---|---|---|
| Sample rates | Sender 48 kHz, receiver 44.1 kHz | The two common device rates. The worst case forces a non-integer conversion. |
| Clock offset | Sender +60 ppm, receiver -40 ppm: 100 ppm in total | A consumer crystal is within ±20 to 50 ppm. Both ends take the top of the range, with opposite signs. |
| Clock drift | +0.5 ppm/s on the sender | The phone warms up while it plays: about 30 ppm in a minute, a pessimistic value. |
| Drive level | 0 dB (digital full scale) | The sender volume is at maximum. |
| Limiter | Slow gain wobble of ±1.5 dB at 0.3 Hz | Phones compress the speaker signal. The model is a gain that moves during a frame. |
| Speaker non-linearity | y = x + 0.02 x² - 0.12 x³, then soft clipping (tanh) at 1.1 | About 3 % harmonic distortion for a full-scale sine: a micro-speaker at maximum volume. |
| Speaker response | 2nd-order high-pass at 800 Hz (Q 0.9) and another at 400 Hz; 2nd-order low-pass at 11 kHz; +5 dB bump at 3 kHz; -6 dB dip at 7.5 kHz; 6 random ripples of ±3 dB between 600 Hz and 15 kHz (drawn from the seed) | A phone speaker (about 1 cm²) resonates near 700 to 1000 Hz and gives almost nothing below; the treble falls beyond 10 to 12 kHz. The curve is deliberately uneven. |
| Room: direct path | 0.5 ms (about 17 cm) | Phones close to each other. |
| Room: table | Reflection at +0.35 ms, -4 dB | Both phones lie on a table: the bounce is strong and almost simultaneous. |
| Room: early reflections | 6 reflections of -26 to -18 dB, between 1 and 12 ms | Nearby objects and walls. |
| Room: reverberation | Exponential tail from 4 ms; RT60 0.3 s; energy 11 dB below the direct path | With the early reflections, the direct-to-reverberant ratio is about 10 dB. The critical distance of a 40 m³ room with RT60 0.4 s is 0.057·√(V/RT60), about 0.57 m; at 15 cm that gives about 11 dB. |
| Path | Gain of -10 dB | No effect on the SNR: it only sets the level at the microphone (about -18 dBFS). |
| Microphone response | High-pass at 100 Hz; +3 dB bump at 11 kHz; low-pass at 15 kHz | MEMS phone microphone. |
| Noise | Reference SNR of **30 dB** (defined below); 70 % pink noise (room), 30 % white noise (microphone) | A speaker at about 80 dB SPL at 15 cm, a quiet room at 30 to 40 dBA and a microphone self-noise near 29 dBA give 40 to 50 dB. The model keeps 30 dB: 10 to 20 dB of pessimism. |
| Microphone clipping | Hard, at ±1 | Full scale of the capture chain. |
| Quantisation | 16 bits | Microphone converter. |
| Unknown start | 0.3 to 2 s of noise before the transmission (seed), 1 s after | The receiver does not know when the transmission starts. |

**Reference SNR.** It is the power that a full-scale 2 kHz sine would have at
the microphone after the linear chain (drive level, speaker, path,
microphone, without the room), divided by the noise power in the 500 Hz to
16 kHz band. The noise therefore has a fixed absolute level: a louder signal
has a better ratio, but it drives the speaker further into distortion. An
OFDM signal has a much lower mean power than a full-scale sine, so the SNR
the receiver measures is about 10 dB below the reference figure, before the
losses of the frequency response and of the reverberation.

**Seed.** It sets the noise, the ripples of the speaker response, the early
reflections, the reverberant tail, the phase of the limiter and the length
of the leading noise. Everything else is fixed.

## Degradation axes

`sonolink bench` moves one parameter at a time and leaves the others nominal:
reference SNR, total clock offset, direct-to-reverberant ratio, drive level.
It also removes the impairments one at a time to show which one limits the
link.

## What the model ignores

- Residual audio processing (echo cancellation or noise suppression left on).
- Impulsive noise (the test suite covers it with its own channel, see
  [RESULTS.md](RESULTS.md), section 7).
- Devices that move during the transfer.
- Interruptions by the operating system (call, notification).
- Speaker directivity.
- A low-pass near 10 kHz that some phone browsers are reported to apply to
  the microphone (unconfirmed). [RESULTS.md](RESULTS.md), section 6, shows
  what a 7 kHz cut costs each profile.

## Two channel models

The repository has two simulated channels, and they answer different
questions.

| | `sonolink_core::channel` | `sonolink-sim` |
|---|---|---|
| Used by | `cargo test`, [RESULTS.md](RESULTS.md) | `sonolink bench`, [BENCH.md](BENCH.md) |
| Purpose | One impairment at a time, with an exact in-band SNR: thresholds and regressions | Everything at once, as on real phones: reliability over many seeds |
| Speaker and microphone | Ideal (optional low-pass) | Uneven response, distortion, limiter, clipping, 16 bits |
| Noise | White, or bursts | Pink and white |
| Shares code with the modem | Yes (resampler) | No |
