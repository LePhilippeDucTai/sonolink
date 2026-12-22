//! Inner code: CCSDS LDPC (k = 1024 bits) with scrambler and interleaver.

use crate::packet::{Packet, PACKET_LEN};
use crate::util::{mix64, Rng};
use labrador_ldpc::LDPCCode;

/// Information bits per LDPC codeword (one packet).
pub const K_BITS: usize = PACKET_LEN * 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CodeRate {
    /// Rate 1/2, n = 2048.
    R12,
    /// Rate 2/3, n = 1536.
    R23,
    /// Rate 4/5, n = 1280.
    R45,
}

impl CodeRate {
    fn ldpc(self) -> LDPCCode {
        match self {
            CodeRate::R12 => LDPCCode::TM2048,
            CodeRate::R23 => LDPCCode::TM1536,
            CodeRate::R45 => LDPCCode::TM1280,
        }
    }

    /// Codeword length in bits.
    pub fn n(self) -> usize {
        match self {
            CodeRate::R12 => 2048,
            CodeRate::R23 => 1536,
            CodeRate::R45 => 1280,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            CodeRate::R12 => "1/2",
            CodeRate::R23 => "2/3",
            CodeRate::R45 => "4/5",
        }
    }

    pub fn as_f64(self) -> f64 {
        K_BITS as f64 / self.n() as f64
    }
}

/// Encode one packet into `rate.n() / 8` codeword bytes (systematic, MSB first).
pub fn encode(rate: CodeRate, packet: &Packet) -> Vec<u8> {
    let mut cw = vec![0u8; rate.n() / 8];
    rate.ldpc().copy_encode(packet, &mut cw);
    cw
}

/// Min-sum LDPC decoder with preallocated working memory.
pub struct LdpcDecoder {
    rate: CodeRate,
    working: Vec<f32>,
    working_u8: Vec<u8>,
    output: Vec<u8>,
}

impl LdpcDecoder {
    pub fn new(rate: CodeRate) -> Self {
        let code = rate.ldpc();
        LdpcDecoder {
            rate,
            working: vec![0.0; code.decode_ms_working_len()],
            working_u8: vec![0; code.decode_ms_working_u8_len()],
            output: vec![0; code.output_len()],
        }
    }

    /// Decode `rate.n()` LLRs (positive = bit 0). Returns the packet when
    /// every parity check is satisfied.
    pub fn decode(&mut self, llrs: &[f32], max_iters: usize) -> Option<Packet> {
        let (ok, _iters) = self.rate.ldpc().decode_ms(
            llrs,
            &mut self.output,
            &mut self.working,
            &mut self.working_u8,
            max_iters,
        );
        if !ok {
            return None;
        }
        let mut packet = [0u8; PACKET_LEN];
        packet.copy_from_slice(&self.output[..PACKET_LEN]);
        Some(packet)
    }
}

/// Pseudo-random permutation of codeword bit positions.
///
/// Codeword bit `i` is transmitted at position `perm[i]` of its codeword
/// slot. The permutation spreads neighbouring code bits over carriers and
/// over the reliability classes of the QAM bits.
pub fn interleaver(n: usize) -> Vec<u32> {
    let mut perm: Vec<u32> = (0..n as u32).collect();
    let mut rng = Rng::new(0x1A7E_0000 + n as u64);
    for i in (1..n).rev() {
        perm.swap(i, rng.below(i + 1));
    }
    perm
}

/// Scrambling sequence for codeword slot `slot` of a frame, as bits (0/1).
///
/// Whitening keeps the spectrum and crest factor independent of the data
/// (for instance long runs of zero padding).
pub fn scramble_bits(slot: usize, n: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(n);
    let mut word = 0u64;
    for i in 0..n {
        if i % 64 == 0 {
            word = mix64(((slot as u64) << 32) ^ (i as u64 / 64) ^ 0x5C4A_3B1E_0000_0000);
        }
        out.push((word & 1) as u8);
        word >>= 1;
    }
    out
}

/// Unpack bytes into bits, MSB first.
pub fn bytes_to_bits(bytes: &[u8]) -> Vec<u8> {
    let mut bits = Vec::with_capacity(bytes.len() * 8);
    for &b in bytes {
        for j in (0..8).rev() {
            bits.push((b >> j) & 1);
        }
    }
    bits
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interleaver_is_a_permutation() {
        for n in [1280usize, 1536, 2048] {
            let perm = interleaver(n);
            let mut seen = vec![false; n];
            for &p in &perm {
                assert!(!seen[p as usize]);
                seen[p as usize] = true;
            }
        }
    }

    #[test]
    fn ldpc_round_trip_with_noise() {
        let mut rng = Rng::new(7);
        for rate in [CodeRate::R12, CodeRate::R23, CodeRate::R45] {
            let mut packet = [0u8; PACKET_LEN];
            rng.fill_bytes(&mut packet);
            let cw = encode(rate, &packet);
            assert_eq!(&cw[..PACKET_LEN], &packet[..], "code must be systematic");
            let bits = bytes_to_bits(&cw);
            // BPSK over AWGN at a comfortable SNR for each rate.
            let sigma = match rate {
                CodeRate::R12 => 0.75f64,
                CodeRate::R23 => 0.55,
                CodeRate::R45 => 0.42,
            };
            let llrs: Vec<f32> = bits
                .iter()
                .map(|&b| {
                    let x = if b == 0 { 1.0 } else { -1.0 };
                    let y = x + sigma * rng.gaussian();
                    (2.0 * y / (sigma * sigma)) as f32
                })
                .collect();
            let mut dec = LdpcDecoder::new(rate);
            assert_eq!(dec.decode(&llrs, 100), Some(packet), "{rate:?}");
            // Pure noise must not decode.
            let noise: Vec<f32> = (0..rate.n()).map(|_| rng.gaussian() as f32).collect();
            assert_eq!(dec.decode(&noise, 30), None);
        }
    }
}
