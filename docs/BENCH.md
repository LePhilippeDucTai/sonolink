# Sonolink benchmark: simulated phone-to-phone channel

**Simulation only.** The first real speaker-to-microphone transfers are
recorded in [FIELD-TEST.md](FIELD-TEST.md), section 6. The signal has the
default spectral tilt of `send` (-3 dB per octave). The channel model and its
assumptions are in
[CHANNEL-MODEL.md](CHANNEL-MODEL.md); the white-noise and room tables of the
test suite are in [RESULTS.md](RESULTS.md).

Regenerate with `tools/bench.sh`.

- **Restored**: transfers where the receiver rebuilt the file byte for byte.
- **Useful rate**: bytes of the original file per second, from the first
  frame heard to the frame that completes the file. Every overhead is
  included; compression helps on the text file.
- **Air time sent**: length of the whole transmission at the given
  redundancy. The receiver stops as soon as it has enough packets.
- **Codewords lost**: LDPC codewords the receiver could not decode.
- **Wrong file delivered**: transfers that returned a file different from the
  one sent. Must be 0.

Simulated phone-to-phone channel, fingerprint `4c44edfd538498ba`: sender at 48 kHz, receiver at 44.1 kHz, clock offset 100 ppm, reference SNR 30 dB, direct-to-reverberant ratio about 10 dB. 50 trials per row (seeds 1 to 50), peak level 0.8, redundancy 1.5, spectral tilt -3 dB per octave.

| Profile | File | Restored | Useful rate, median (B/s) | Decoded after, median (s) | Air time sent (s) | Codewords lost | Estimated SNR, median (dB) | Wrong file delivered |
|---|---|---:|---:|---:|---:|---:|---:|---:|
| robust | random, 4 kB | 50/50 | 160 | 25.6 | 43.5 | 0.0 % | 19.9 | 0 |
| robust | French text, 32 kB | 50/50 | 427 | 76.8 | 120.3 | 0.0 % | 19.4 | 0 |
| normal | random, 16 kB | 50/50 | 686 | 23.9 | 38.8 | 0.0 % | 18.1 | 0 |
| normal | French text, 32 kB | 50/50 | 1567 | 20.9 | 29.9 | 0.0 % | 18.4 | 0 |
| fast | random, 48 kB | 50/50 | 1662 | 29.6 | 42.7 | 0.6 % | 18.4 | 0 |
| fast | French text, 32 kB | 50/50 | 3325 | 9.9 | 13.1 | 0.7 % | 18.1 | 0 |
| turbo | random, 128 kB | 0/50 | - | - | 40.6 | 91.8 % | 17.8 | 0 |
| turbo | French text, 32 kB | 0/50 | - | - | 7.6 | 91.7 % | 17.9 | 0 |

The tables below use a small random file (1 to 24 kB) and 25 trials per cell.

### Success rate against the reference SNR

| Profile | SNR (dB) = 36 | SNR (dB) = 30 | SNR (dB) = 24 | SNR (dB) = 18 | SNR (dB) = 12 | SNR (dB) = 6 | SNR (dB) = 0 |
|---|---:|---:|---:|---:|---:|---:|---:|
| robust | 25/25 | 25/25 | 25/25 | 25/25 | 25/25 | 4/25 | 0/25 |
| normal | 25/25 | 25/25 | 25/25 | 21/25 | 0/25 | 0/25 | 0/25 |
| fast | 25/25 | 25/25 | 8/25 | 0/25 | 0/25 | 0/25 | 0/25 |
| turbo | 0/25 | 0/25 | 0/25 | 0/25 | 0/25 | 0/25 | 0/25 |

### Success rate against reverberation (direct energy over reverberant tail energy, RT60 0.3 s)

| Profile | DRR (dB) = 20 | DRR (dB) = 10 | DRR (dB) = 5 | DRR (dB) = 0 | DRR (dB) = -5 |
|---|---:|---:|---:|---:|---:|
| robust | 25/25 | 25/25 | 25/25 | 25/25 | 25/25 |
| normal | 25/25 | 25/25 | 25/25 | 25/25 | 25/25 |
| fast | 25/25 | 25/25 | 25/25 | 25/25 | 25/25 |
| turbo | 0/25 | 0/25 | 0/25 | 0/25 | 0/25 |

### Success rate against the speaker drive level (above 0 dB the speaker distorts and clips)

| Profile | level (dB) = -12 | level (dB) = -6 | level (dB) = 0 | level (dB) = 3 | level (dB) = 6 | level (dB) = 10 |
|---|---:|---:|---:|---:|---:|---:|
| robust | 25/25 | 25/25 | 25/25 | 25/25 | 25/25 | 25/25 |
| normal | 24/25 | 25/25 | 25/25 | 25/25 | 25/25 | 25/25 |
| fast | 0/25 | 21/25 | 25/25 | 25/25 | 25/25 | 0/25 |
| turbo | 0/25 | 0/25 | 0/25 | 0/25 | 0/25 | 0/25 |

### Success rate against the total clock offset

| Profile | offset (ppm) = 0 | offset (ppm) = 100 | offset (ppm) = 300 | offset (ppm) = 1000 |
|---|---:|---:|---:|---:|
| robust | 25/25 | 25/25 | 25/25 | 0/25 |
| normal | 25/25 | 25/25 | 25/25 | 0/25 |
| fast | 25/25 | 25/25 | 25/25 | 0/25 |
| turbo | 0/25 | 0/25 | 0/25 | 0/25 |

### What limits the link

One impairment is removed at a time. Each cell is the median SNR estimated by the receiver (dB), then the share of codewords lost.

| Channel | robust | normal | fast | turbo |
|---|---:|---:|---:|---:|
| nominal | 20.3 dB, 0 % | 19.7 dB, 0 % | 17.7 dB, 0 % | 16.5 dB, 92 % |
| no noise | 22.0 dB, 0 % | 21.9 dB, 0 % | 20.6 dB, 0 % | 17.6 dB, 62 % |
| no reverberation | 21.3 dB, 0 % | 20.2 dB, 0 % | 17.7 dB, 0 % | 17.7 dB, 79 % |
| no speaker non-linearity | 23.0 dB, 0 % | 22.2 dB, 0 % | 20.2 dB, 0 % | 17.3 dB, 81 % |
| no limiter | 19.9 dB, 0 % | 18.7 dB, 0 % | 18.3 dB, 0 % | 18.0 dB, 91 % |
| no clock offset or drift | 20.4 dB, 0 % | 19.8 dB, 0 % | 17.7 dB, 0 % | 16.6 dB, 92 % |
| flat speaker and microphone | 19.9 dB, 0 % | 19.3 dB, 0 % | 17.8 dB, 0 % | 16.5 dB, 88 % |

## Fresh seeds

Same channel, seeds that no earlier run has used, room profiles only.

Simulated phone-to-phone channel, fingerprint `4c44edfd538498ba`: sender at 48 kHz, receiver at 44.1 kHz, clock offset 100 ppm, reference SNR 30 dB, direct-to-reverberant ratio about 10 dB. 100 trials per row (seeds 101 to 200), peak level 0.8, redundancy 1.5, spectral tilt -3 dB per octave.

| Profile | File | Restored | Useful rate, median (B/s) | Decoded after, median (s) | Air time sent (s) | Codewords lost | Estimated SNR, median (dB) | Wrong file delivered |
|---|---|---:|---:|---:|---:|---:|---:|---:|
| robust | random, 4 kB | 100/100 | 160 | 25.6 | 43.5 | 0.0 % | 19.5 | 0 |
| robust | French text, 32 kB | 100/100 | 427 | 76.8 | 120.3 | 0.0 % | 20.0 | 0 |
| normal | random, 16 kB | 100/100 | 686 | 23.9 | 38.8 | 0.0 % | 18.5 | 0 |
| normal | French text, 32 kB | 100/100 | 1567 | 20.9 | 29.9 | 0.0 % | 18.5 | 0 |
| fast | random, 48 kB | 100/100 | 1662 | 29.6 | 42.7 | 0.4 % | 18.4 | 0 |
| fast | French text, 32 kB | 100/100 | 3325 | 9.9 | 13.1 | 0.4 % | 18.4 | 0 |
