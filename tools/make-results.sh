#!/usr/bin/env bash
# Rebuild docs/RESULTS.md from the tables written by `cargo test`
# (target/tmp/sonolink-results/*.md). Run `cargo test` first.
set -euo pipefail
cd "$(dirname "$0")/.."
r=target/tmp/sonolink-results
for f in profiles awgn rooms drift rates combined lowpass bursts; do
  [ -f "$r/$f.md" ] || { echo "missing $r/$f.md: run cargo test first" >&2; exit 1; }
done

cat > docs/RESULTS.md <<DOC
# Sonolink results

**Everything on this page is simulation or WAV loopback.** The first real
speaker-to-microphone transfers are recorded in
[FIELD-TEST.md](FIELD-TEST.md), section 6.

This page isolates one impairment at a time, with an exact in-band SNR. The
harsher phone-to-phone channel, where everything happens at once, is in
[BENCH.md](BENCH.md).

The tables are produced by the test suite and copied here by
\`tools/make-results.sh\`. To regenerate:

\`\`\`bash
cargo test                 # writes target/tmp/sonolink-results/*.md
tools/make-results.sh      # rewrites this file
\`\`\`

Definitions:

- **SNR** is in-band: mean signal power divided by the noise power that falls
  inside the band of the profile. The noise is white over 0-24 kHz. The mean
  signal power includes the preamble, which is sent at the payload level.
  These tables use a flat spectrum (\`send --tilt 0\`).
- **Raw rate**: coded bits per second on the data carriers during payload
  symbols.
- **After LDPC**: information bits per second out of the LDPC decoder, frame
  overhead (preamble, cyclic prefixes, pilots) included.
- **Useful rate**: bytes of the original file per second of air time, from
  the start of the first frame to the frame that completes the file. It
  includes every overhead: packet headers, CRC, session headers and the
  fountain code.
- **Minimum SNR**: lowest SNR, in 0.5 dB steps, at which the file is restored
  byte for byte with the default redundancy of 1.5.

## 1. Throughput and minimum SNR per profile

White Gaussian noise, no echo, no clock offset. The incompressible file is
random data (8 kB to 192 kB depending on the profile). The compressible file
is the Rust source code of the modem.

$(cat $r/awgn.md)

Frame structure behind these figures:

$(cat $r/profiles.md)

"Nominal payload rate" is the rate with no loss and no fountain overhead. The
measured useful rate is lower by the fountain overhead and by the frame that
completes the file being counted in full.

## 2. Room echo

Synthetic room impulse response: direct path, six early reflections within
20 ms, then a diffuse tail with the given reverberation time (RT60). DRR is
the direct-to-reverberant energy ratio; the distance labels are indicative
(critical distance of 0.6 to 1 m). Ambient noise is 30 dB below the signal,
so the echo is the limit. Redundancy 1.5.

$(cat $r/rooms.md)

The estimated SNR is what the receiver measures after equalisation: echo
beyond the cyclic prefix counts as noise. An estimated SNR of 0.0 means that
no frame was decoded.

## 3. Sound-card clock offset

$(cat $r/drift.md)

## 4. Sample rates

Sender device, receiver device, or both at 44.1 kHz. The modem runs at 48 kHz
internally and resamples.

$(cat $r/rates.md)

## 5. Combined impairments

Room (RT60 0.4 s, DRR +3 dB), in-band SNR 20 dB, clock offset +60 ppm, sender
at 48 kHz, receiver at 44.1 kHz, signal attenuated by 34 dB (low volume).

$(cat $r/combined.md)

## 6. Band-limited microphone

A 7 kHz low-pass on the channel, in-band SNR 25 dB, redundancy 1.5. Profiles
whose band extends far above the cut lose the corresponding carriers.

$(cat $r/lowpass.md)

## 7. Impulsive noise

Noise bursts of 30 ms every 1.3 s, 10 dB above the signal, on top of white
noise 6 dB above each profile's threshold. Redundancy 2.0.

$(cat $r/bursts.md)

## 8. WAV round trip with the command-line tool

\`sonolink send --wav\` then \`sonolink recv --wav\`, checked by
\`crates/sonolink-cli/tests/wav_roundtrip.rs\`. Every case restores the file
with the same SHA-256.

| File | Profile | WAV rate | Result | Useful rate |
|---|---|---|---|---|
| 0 bytes | robust, normal, fast, turbo | 48 kHz | identical | - |
| 1 kB random | robust, normal, fast, turbo | 48 kHz | identical | - |
| 1 MB random | turbo | 48 kHz | identical | 4917 B/s (213 s of audio) |
| 1 MB text-like (zstd ratio 3.08) | fast | 44.1 kHz | identical | 5599 B/s (187 s of audio; 1820 B/s before decompression) |

Other cases covered by the tests: a truncated recording (reported as
incomplete, exit code 1, no file written), a recording without signal, an
existing file with the same name (never overwritten), a receiver that starts
mid-transmission, files of 0, 1, 119, 120 and 121 bytes, noise only, silence,
non-finite samples, and a SHA-256 mismatch (reported, never written).

## 9. Reading these results

- In white noise the four profiles need 0, 4.5, 10.5 and 18 dB.
- In a room the echo sets the ceiling. With 171 ms symbols and a 43 ms
  cyclic prefix the simulated living room leaves about 12 dB at 1 m and 8 to
  10 dB at 2-3 m (15 dB and 12 to 14 dB with the 64 ms prefix of \`fast\`).
  That is enough for \`normal\` everywhere and for \`fast\` at about 1 m.
- \`turbo\` needs a nearly echo-free path: a cable or a few centimetres.
- These are predictions from a synthetic room. Real speakers distort, real
  microphones filter, and real rooms differ. The field test decides.
DOC
echo "wrote docs/RESULTS.md"
