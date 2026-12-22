# Sonolink design

Sonolink sends a file from a speaker to a microphone. The link is one-way: no
acknowledgement, no rate adaptation. Everything the receiver needs comes from
forward error correction.

This document explains each choice and lists measured or computed figures.
Simulation results are in [RESULTS.md](RESULTS.md). The real-world test
procedure is in [FIELD-TEST.md](FIELD-TEST.md); it has not been run yet.

## 1. Pipeline

```
file ─ SHA-256 + zstd ─ RaptorQ symbols ─ packets (128 B, CRC-32)
     ─ LDPC codewords ─ scramble + interleave ─ BPSK/QPSK/QAM on OFDM carriers
     ─ frames (preamble + payload symbols) ─ speaker
                                  ~ air ~
microphone ─ resample to 48 kHz ─ high-pass ─ preamble detection + timing
     ─ channel estimate ─ clock-offset estimate + resampling ─ equalise
     ─ soft demapping ─ LDPC decode ─ CRC ─ RaptorQ decode ─ unzstd ─ SHA-256
```

Code map (`crates/sonolink-core/src`):

| Module | Role |
|---|---|
| `profile.rs` | Numerology of each profile |
| `ofdm.rs` | FFT engine, constellations, soft demapper, training symbol |
| `fec.rs` | LDPC wrapper, scrambler, interleaver |
| `tx.rs` | Frame modulator, transmission scheduler |
| `rx.rs` | Streaming demodulator and complete receiver |
| `packet.rs`, `session.rs` | Packet formats, session header, compression, RaptorQ |
| `resample.rs` | Windowed-sinc fractional resampler |
| `channel.rs` | Simulated channel (tests only) |

A second, independent channel model lives in `crates/sonolink-sim`: two
phones on a table, with speaker distortion, uneven responses, pink noise and
clock drift. It shares no code with the modem and backs `sonolink bench`
([CHANNEL-MODEL.md](CHANNEL-MODEL.md), [BENCH.md](BENCH.md)).

Home-made: the whole physical layer (framing, preamble, synchronisation,
channel estimation, equalisation, clock recovery, soft demapping, resampler).
Generic crates: `rustfft` (FFT), `labrador-ldpc` (CCSDS LDPC codes),
`raptorq` (fountain code), `zstd`, `sha2`, `cpal` (sound card), `hound` (WAV).
No libquiet, ggwave or minimodem.

## 2. Modulation: OFDM with long symbols

### Band

Small speakers roll off below a few hundred hertz. Room noise (fans, hum,
traffic) is concentrated at low frequencies. Laptop microphones are flat to
at least 8 kHz; some apply voice processing that cuts above that. The
receiver therefore high-passes its input at 300 Hz (4th-order Butterworth)
and the profiles use these bands:

| Profile | Band | Reason |
|---|---|---|
| robust | 1.0-6.0 kHz | The band every speaker and microphone passes well |
| normal | 0.8-8.0 kHz | Still inside a telephone-grade "wideband" microphone |
| fast | 0.6-10.6 kHz | Needs full-band transducers |
| turbo | 0.5-12.0 kHz | Cable or very short range |

These bands must be confirmed by measurement. `sonolink recv` prints the
estimated SNR per 1 kHz band at the end of every reception for that purpose.
The simulation shows what a wrong guess costs: behind a 7 kHz low-pass,
`robust` and `normal` lose nothing while `fast` loses 43 % of its codewords.

### Why 171 ms symbols

All profiles use a 48 kHz internal rate and an 8192-point FFT: carrier
spacing 5.86 Hz, symbol body 170.7 ms.

The dominant impairment in a room is not noise but reverberation. Echo that
arrives after the cyclic prefix (CP) lands in the next symbol and behaves like
noise that grows with the signal: raising the volume does not help.

Model: the reverberant energy decays exponentially with time constant
`tau = RT60 / 13.8` (36 ms for RT60 = 0.5 s). A path arriving `d` after the
end of the CP contributes a fraction `1 - (1 - d/N)^2` of its energy as
interference (`N` = symbol body). With direct energy 1 and reverberant energy
`R`, the signal-to-interference ratio is:

| FFT size | Body | CP | SIR at R = 1 (about 1 m) | SIR at R = 4 (about 2 m) | SIR at R = 10 (about 3 m) |
|---|---|---|---|---|---|
| 2048 | 43 ms | 16 ms | 5.4 dB | 2.5 dB | 1.6 dB |
| 4096 | 85 ms | 32 ms | 9.3 dB | 6.9 dB | 6.3 dB |
| 8192 | 171 ms | 43 ms | 12.8 dB | 10.6 dB | 10.0 dB |
| 8192 | 171 ms | 64 ms | 15.4 dB | 12.3 dB | 11.6 dB |

`R = 1` (direct-to-reverberant ratio 0 dB) is realistic at about 1 m: the
critical distance of a living room is 0.6 to 1 m for a small speaker.

The first prototype used 2048-point symbols. In the simulated living room
(RT60 0.5 s, DRR 0 dB) it measured an effective SNR of 4.4 dB, and only the
BPSK profile decoded. The same room with 8192-point symbols measures 11.6 dB
(CP 43 ms) and 15.0 dB (CP 64 ms). The model and the simulation agree within
about 1 dB. Long symbols are worth 7 to 10 dB in a reverberant room, at no
cost in rate: the CP overhead even drops (25 % instead of 37 %).

Costs of long symbols, and how they are handled:

- Clock offset. 100 ppm at 10 kHz is 1 Hz, 17 % of the carrier spacing: fatal
  if uncorrected. The receiver measures the offset on each frame and resamples
  it (section 5).
- Motion. A device moving at 0.1 m/s shifts a 10 kHz carrier by 2.9 Hz, half
  the spacing. Both devices must rest on a table. A hand-held mode would need
  short symbols and would lose the reverberation tolerance.
- Latency. A frame lasts 2.5 to 3.3 s; a receiver that starts late waits at
  most one frame.

### Cyclic prefix

| Profile | CP | Reason |
|---|---|---|
| robust, normal | 2048 samples (42.7 ms) | Enough for QPSK at 3 m in the simulated rooms |
| fast | 3072 samples (64 ms) | 16-QAM needs about 14 dB in a room; +2.5 dB of SIR for 9 % of rate |
| turbo | 512 samples (10.7 ms) | Cable or near field: no echo to absorb |

The first payload symbol of each frame has a double CP. It dates from the
first preamble, a chirp 3.5 dB louder than the payload, whose echo was
concentrated on one band edge when the first payload symbol started: the
first codeword of every frame (the session header in the `fast` profile) was
lost in reverberant rooms while every other codeword decoded. The preamble is
now noise-like and at payload level (section 3); the double CP is kept and
could be re-evaluated.

### Pilots

One carrier in 32 is a pilot with a known pseudo-random sign (3 % overhead).
Pilots do not estimate the channel; the preamble does. They serve the clock
recovery and the per-symbol tracking (section 5).

## 3. Frame

```
| CP | training | training | 2*CP | symbol 0 | CP | symbol 1 | ... | CP | symbol M-1 |
```

- Preamble: one cyclic prefix and two identical training symbols. The
  training symbol has unit-magnitude carriers with pseudo-random quaternary
  phases, from a fixed seed per profile chosen for a low crest factor (3.1 to
  3.2). In the time domain it is noise-like and sent at the payload level, so
  a listener hears one steady hiss instead of a sweep every frame. The first
  design was a chirp (Schroeder phases, crest factor 1.9) sent 3.5 dB louder:
  better for channel estimation, but clearly audible and unpleasant. Measured
  cost of the change in the phone-channel simulator: about 0.8 dB of estimated
  SNR, no change at the nominal point, less margin at the edges (`robust` at
  6 dB reference SNR 9/13 to 4/13, `fast` at 24 dB 6/13 to 3/13).
- Payload: `M` = 10 to 12 OFDM symbols carrying a whole number of LDPC
  codewords, padded with pseudo-random bits.
- There is no frame header. The profile is identified by the preamble itself:
  each profile has its own band and phase sequence, and the receiver
  correlates against all four. The session is identified inside the packets
  (section 7). This saves one symbol per frame and removes a point of failure.

| Profile | Carriers | Symbol with CP | Payload symbols | Codewords per frame | Frame |
|---|---|---|---|---|---|
| robust | 854 | 213 ms | 10 | 4 | 2.56 s |
| normal | 1229 | 213 ms | 12 | 18 | 2.99 s |
| fast | 1707 | 235 ms | 12 | 51 | 3.29 s |
| turbo | 1963 | 181 ms | 12 | 106 | 2.54 s |

The channel is estimated once per frame, so it must stay still for about 3 s.
That holds for two devices on a table in a calm room.

## 4. Synchronisation and channel estimation

- Detection. The receiver cross-correlates the input with each training
  symbol (FFT-based, blocks of 16384 samples). The metric at lag `n` is
  `2 * min(c[n]^2, c[n+N]^2) / (E_training * E_received)`, and zero when the
  two correlations have opposite signs. It is the share of received energy
  explained by two consecutive training symbols, between 0 and 1. Requiring
  both symbols removes the false plateaux one symbol before and after the
  true position. Threshold: 0.02; noise alone gives about 0.0005.
- Timing. The correlation around the peak is an image of the channel impulse
  response. The receiver slides a CP-long window over the significant taps
  and places the FFT window so that the most path energy falls inside the
  CP, 32 samples before the first path.
- Channel. `H[k]` is the average of the two training symbols divided by the
  known values, on every carrier (no interpolation). The preamble is at
  payload level, so the estimation noise costs about 1.8 dB (0.9 dB with the
  former +3.5 dB boost).
- Noise. After equalisation the receiver measures the error to the nearest
  constellation point. It keeps two estimates per carrier: the frame average
  (smoothed over 17 carriers) and a local one per symbol (49 carriers). The
  larger one scales the LLRs. The local estimate catches clicks and short
  tones. The reported SNR includes echo and distortion, which is what
  matters.
- Demapping. Max-log LLRs, Gray-coded PAM per axis.

## 5. Clock offset between sound cards

Two sound cards differ by up to about 100 ppm. Over a 3 s frame that is 14
samples of drift and, per carrier, a frequency error proportional to the
carrier frequency.

1. Pass 1 demodulates the frame with nominal timing. The pilots give a
   maximum-likelihood estimate of the offset: the phase of pilot `k` in a
   symbol at time `t` rotates by `2*pi*k*offset*t/N`. A grid search over
   ±300 ppm (2 ppm steps) with parabolic refinement finds it. No phase
   unwrapping is involved, so it works at low SNR.
2. Pass 2 resamples the frame from the raw input with a windowed-sinc
   interpolator (64 taps, Kaiser beta 9) and demodulates again. This removes
   both the drift and the inter-carrier interference.
3. A fine estimate (±12 ppm, 0.5 ppm steps) is removed as a phase ramp.
4. Per symbol, the pilots give a complex gain and a residual phase slope,
   smoothed over three symbols. This tracks automatic gain control and slow
   clock wander.
5. Good frames update a tracked offset; later frames search ±30 ppm around
   it.

Measured in simulation at ±100 ppm: the estimate is within 0.5 ppm and no
codeword is lost, for every profile.

Devices that run at 44.1 kHz are handled by the same resampler: the sender
converts 48 kHz to the device rate, the receiver converts back.

## 6. Constellations and inner code

| Profile | Constellation | LDPC | Bits per carrier | Minimum SNR (simulation) |
|---|---|---|---|---|
| robust | BPSK | (2048, 1024), rate 1/2 | 0.5 | 0.0 dB |
| normal | QPSK | (1536, 1024), rate 2/3 | 1.33 | 4.5 dB |
| fast | 16-QAM | (1536, 1024), rate 2/3 | 2.67 | 10.5 dB |
| turbo | 64-QAM | (1280, 1024), rate 4/5 | 4.8 | 18.0 dB |

- The inner code is the CCSDS LDPC family with 1024 information bits, from
  the `labrador-ldpc` crate, decoded with min-sum (50 iterations) on soft
  LLRs. One codeword carries exactly one 128-byte packet.
- Each codeword is scrambled (so that padding does not create tones) and
  permuted by a fixed pseudo-random interleaver, which spreads neighbouring
  code bits over carriers and over the strong and weak bits of the QAM
  symbols. The interleaver stays inside one codeword on purpose: a noise
  burst then kills a few codewords completely instead of damaging all of
  them, and the fountain code repairs whole losses at no extra cost.
- The four operating points are 5 to 7 dB apart. `robust` trades rate for
  the lowest threshold; `turbo` is for a cable or a few centimetres.

## 7. Packets, session header, fountain code

Data packet, 128 bytes: RaptorQ payload id (source block 1 byte, symbol id 3
bytes), one 120-byte RaptorQ symbol, CRC-32. The CRC also covers a 4-byte
session nonce that is not transmitted, so a packet from another session never
validates.

Session header packet, 128 bytes, first byte `0xFF`: format version,
compression method, number of source blocks, file size, payload size, SHA-256
of the original file, file name (71 UTF-8 bytes at most, longer names are
truncated and keep their extension), CRC-32. The nonce is the first 4 bytes
of the SHA-256 of the header. The header replaces the first codeword of the
first two frames and then of one frame in 4 (robust), 2 (normal) or every
frame (fast, turbo): 1 to 6 % overhead.

Outer code: RaptorQ (RFC 6330, `raptorq` crate) over the payload, with
120-byte symbols and source blocks of at most 8192 symbols (983 kB), which
bounds the decoding time. The sender emits every source symbol, then repair
symbols without end, round-robin over the blocks. Consequences:

- Any set of slightly more than `K` distinct packets rebuilds the payload,
  whichever frames were lost.
- A receiver that starts late stores data packets until a header arrives,
  then validates them. It needs no packet from the beginning.
- Sending the same file again produces the same nonce and the same symbols,
  so a second pass completes a partial reception.
- The sender chooses how long to transmit: `--redundancy 1.5` (default)
  sends 1.5 times the minimum and tolerates about 30 % loss; `--loop` never
  stops. The receiver stops as soon as it has enough.

An empty file has no data packet: the header alone carries it (three frames
of header packets). The maximum payload is 250 MB (255 blocks).

## 8. Compression

The sender reads the file once, in 64 kB chunks, feeding SHA-256 and a zstd
streaming encoder (level 19: the modem is thousands of times slower than
zstd, so only the ratio matters). If the compressed size saves less than 3 %,
the raw bytes are sent and the header says so. The receiver decompresses
with a hard limit at the announced size, then checks size and SHA-256. On a
mismatch it reports an integrity error, writes nothing and exits with code 2.

Limit of the "on the fly" requirement: compression runs as a stream but
finishes before the first sound, because the session header must announce
the payload size and the fountain code needs the whole payload to produce
repair symbols. Modulation itself is streamed frame by frame. For a 1 MB
file the compression pass takes well under a second.

## 9. Transmit level

Payload symbols are scaled to an RMS of 1/3 of full scale and clipped at
full scale (3 sigma: about 0.3 % of samples, distortion near -35 dB, measured
as a 36 dB SNR ceiling on a perfect channel). `--volume` scales the peak.
The signal is played on the first output channel only: two speakers playing
the same signal create position-dependent notches. `--stereo` overrides this.

## 10. Where the bits go

Budget of the `fast` profile, from modulation to file bytes:

| Step | Factor | Running total (bit/s per Hz) |
|---|---|---|
| 16-QAM | 4 bits per carrier | 4.00 |
| LDPC 2/3 | 0.667 | 2.67 |
| Cyclic prefix 64 ms on 171 ms | 0.727 | 1.94 |
| Pilots (1 in 32) | 0.969 | 1.88 |
| Preamble and double first CP | 0.857 | 1.61 |
| Padding to whole codewords | 0.987 | 1.59 |
| Packet id and CRC (8 of 128 bytes) | 0.938 | 1.49 |
| Session header (1 codeword in 51) | 0.980 | 1.46 |

1.46 bit/s/Hz over 10.0 kHz is 14.6 kbit/s, 1826 B/s. Shannon capacity at the
`fast` threshold (10.5 dB) is 3.6 bit/s/Hz: the profile reaches 40 % of it.

## 11. Known limits

- Not tested on real hardware yet. Speaker distortion, microphone
  processing (noise suppression, automatic gain) and real room responses are
  only approximated by the simulation.
- Both devices must be still. People walking nearby change the echo pattern
  during a frame; the cost is unknown until measured.
- The band of each profile is fixed. A device that cuts part of the band
  loses the corresponding carriers; nothing adapts.
- The sender cannot know when the receiver is done.
- macOS support comes from `cpal` (CoreAudio) and is untested.

## 12. Ways to gain throughput

Ordered by expected gain per unit of work. Figures are estimates unless
stated otherwise.

| Idea | Expected gain | Notes |
|---|---|---|
| Widen the band to 16 kHz when both devices pass it | +50 % carriers for fast and turbo | Needs the per-band SNR from a field test |
| Bit loading from a one-off probe (constellation per sub-band) | +20 to 40 % in rooms | Carrier SNR varies by ±10 dB in a room; the probe result would be passed by hand since there is no return channel |
| Time-domain equaliser to shorten the channel | CP 43-64 ms down to about 10 ms: +15 to 25 % | Most complex item |
| Decision-directed channel re-estimation (decode, re-encode, re-estimate) | Removes the 0.9 dB estimation loss and allows frames 2 to 3 times longer: preamble overhead 14 % down to 5 %, about +10 % | Also tracks slow channel changes |
| One training symbol instead of two | +6 % | Costs 1 dB of estimation noise unless combined with the previous item |
| 16-QAM rate 4/5 variant of `fast` | +20 %, needs about +2.5 dB | One line in `profile.rs` |
| Longer LDPC codes (k = 4096) and normalised min-sum | 0.5 to 1 dB, or one code-rate step in favourable cases | `labrador-ldpc` already ships the k = 4096 codes |
| 256-QAM profile for cable | +33 % over turbo | Needs about 25 dB; clipping ratio must rise |
| Peak reduction (tone reservation) | +2 dB of signal at equal peak | Helps when the speaker, not the room, is the limit |
| Cancel the preamble echo instead of doubling the first CP | +1.3 % | The channel estimate already resolves 171 ms of echo |
| Two speakers to two microphones (2x2 MIMO) | Up to 2x at short range | Research-grade; needs a stereo microphone |
