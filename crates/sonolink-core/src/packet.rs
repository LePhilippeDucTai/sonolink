//! Packet formats. One packet is the payload of one LDPC codeword.
//!
//! Data packet (128 bytes):
//! `[RaptorQ payload id: SBN (1) + ESI (3)] [symbol: 120] [CRC-32: 4]`.
//! The CRC covers the 4-byte session nonce followed by the first 124 bytes,
//! so packets of another session never validate.
//!
//! Metadata packet (128 bytes): first byte `0xFF`, see [`Meta`].

use crate::util::crc32;
use sha2::{Digest, Sha256};

pub const PACKET_LEN: usize = 128;
/// RaptorQ symbol size carried by one data packet.
pub const SYMBOL_LEN: usize = 120;
pub const META_MARKER: u8 = 0xFF;
pub const FORMAT_VERSION: u8 = 1;
pub const MAX_NAME_LEN: usize = 71;
const META_CRC_PREFIX: &[u8] = b"SLNK";

pub type Packet = [u8; PACKET_LEN];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Compression {
    None = 0,
    Zstd = 1,
}

/// Session header: everything the receiver needs besides the payload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Meta {
    pub compression: Compression,
    /// Number of RaptorQ source blocks.
    pub source_blocks: u8,
    /// Size of the original file in bytes.
    pub file_size: u64,
    /// Size of the transmitted payload (compressed or raw) in bytes.
    pub payload_len: u64,
    /// SHA-256 of the original file.
    pub sha256: [u8; 32],
    /// File name (no directory), at most [`MAX_NAME_LEN`] UTF-8 bytes.
    pub name: String,
}

impl Meta {
    pub fn to_packet(&self) -> Packet {
        let mut p = [0u8; PACKET_LEN];
        p[0] = META_MARKER;
        p[1] = FORMAT_VERSION;
        p[2] = self.compression as u8;
        p[3] = self.source_blocks;
        p[4..12].copy_from_slice(&self.file_size.to_le_bytes());
        p[12..20].copy_from_slice(&self.payload_len.to_le_bytes());
        p[20..52].copy_from_slice(&self.sha256);
        let name = self.name.as_bytes();
        assert!(name.len() <= MAX_NAME_LEN, "name must be truncated first");
        p[52] = name.len() as u8;
        p[53..53 + name.len()].copy_from_slice(name);
        let crc = crc32(&[META_CRC_PREFIX, &p[..124]]);
        p[124..].copy_from_slice(&crc.to_le_bytes());
        p
    }

    pub fn from_packet(p: &Packet) -> Option<Meta> {
        if p[0] != META_MARKER || p[1] != FORMAT_VERSION {
            return None;
        }
        let crc = u32::from_le_bytes(p[124..].try_into().unwrap());
        if crc != crc32(&[META_CRC_PREFIX, &p[..124]]) {
            return None;
        }
        let compression = match p[2] {
            0 => Compression::None,
            1 => Compression::Zstd,
            _ => return None,
        };
        let name_len = p[52] as usize;
        if name_len > MAX_NAME_LEN {
            return None;
        }
        let name = std::str::from_utf8(&p[53..53 + name_len]).ok()?.to_string();
        Some(Meta {
            compression,
            source_blocks: p[3],
            file_size: u64::from_le_bytes(p[4..12].try_into().unwrap()),
            payload_len: u64::from_le_bytes(p[12..20].try_into().unwrap()),
            sha256: p[20..52].try_into().unwrap(),
            name,
        })
    }

    /// Session nonce mixed into the CRC of every data packet. Derived from
    /// the header, so re-sending the same file resumes the same session.
    pub fn nonce(&self) -> [u8; 4] {
        let digest = Sha256::digest(&self.to_packet()[..124]);
        digest[..4].try_into().unwrap()
    }
}

/// Truncate a file name to [`MAX_NAME_LEN`] bytes on a character boundary,
/// keeping the extension when there is one.
pub fn fit_name(name: &str) -> String {
    if name.len() <= MAX_NAME_LEN {
        return name.to_string();
    }
    let ext = match name.rfind('.') {
        Some(dot) if name.len() - dot <= 12 && dot > 0 => &name[dot..],
        _ => "",
    };
    let mut cut = MAX_NAME_LEN - ext.len();
    while !name.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}{}", &name[..cut], ext)
}

/// Build a data packet from a serialised RaptorQ packet (4 + 120 bytes).
pub fn data_packet(nonce: &[u8; 4], raptorq_packet: &[u8]) -> Packet {
    assert_eq!(raptorq_packet.len(), 4 + SYMBOL_LEN);
    assert_ne!(raptorq_packet[0], META_MARKER, "source block 255 is reserved");
    let mut p = [0u8; PACKET_LEN];
    p[..124].copy_from_slice(raptorq_packet);
    let crc = crc32(&[nonce, &p[..124]]);
    p[124..].copy_from_slice(&crc.to_le_bytes());
    p
}

/// Check the CRC of a data packet against a session nonce.
pub fn data_packet_valid(nonce: &[u8; 4], p: &Packet) -> bool {
    p[0] != META_MARKER && u32::from_le_bytes(p[124..].try_into().unwrap()) == crc32(&[nonce, &p[..124]])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Meta {
        Meta {
            compression: Compression::Zstd,
            source_blocks: 2,
            file_size: 1_048_576,
            payload_len: 400_123,
            sha256: [7; 32],
            name: "rapport été.pdf".into(),
        }
    }

    #[test]
    fn meta_round_trip_and_corruption() {
        let m = sample();
        let p = m.to_packet();
        assert_eq!(Meta::from_packet(&p), Some(m));
        for i in 0..PACKET_LEN {
            let mut q = p;
            q[i] ^= 0x10;
            assert_eq!(Meta::from_packet(&q), None, "flip at byte {i}");
        }
    }

    #[test]
    fn data_packet_bound_to_session() {
        let nonce = sample().nonce();
        let mut raw = [3u8; 124];
        raw[0] = 0;
        let p = data_packet(&nonce, &raw);
        assert!(data_packet_valid(&nonce, &p));
        assert!(!data_packet_valid(&[0, 0, 0, 0], &p));
        let mut q = p;
        q[60] ^= 1;
        assert!(!data_packet_valid(&nonce, &q));
    }

    #[test]
    fn long_names_are_truncated_on_char_boundaries() {
        let long = format!("{}.tar.gz", "é".repeat(80));
        let fitted = fit_name(&long);
        assert!(fitted.len() <= MAX_NAME_LEN);
        assert!(fitted.ends_with(".gz"));
        assert_eq!(fit_name("a.txt"), "a.txt");
    }
}
