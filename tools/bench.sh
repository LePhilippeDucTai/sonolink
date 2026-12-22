#!/usr/bin/env bash
# Rebuild docs/BENCH.md: every profile through the simulated phone-to-phone
# channel (crates/sonolink-sim). Deterministic: same seeds, same tables.
# Takes about 25 minutes on 8 cores. Extra arguments go to `sonolink bench`.
set -euo pipefail
cd "$(dirname "$0")/.."
cargo build --release
{
  cat <<'DOC'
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

DOC
  target/release/sonolink bench "$@"
  printf '\n## Fresh seeds\n\nSame channel, seeds that no earlier run has used, room profiles only.\n\n'
  target/release/sonolink bench --quick --trials 100 --first-seed 101 \
    --profile robust --profile normal --profile fast
} > docs/BENCH.md.tmp
mv docs/BENCH.md.tmp docs/BENCH.md
echo "wrote docs/BENCH.md"
