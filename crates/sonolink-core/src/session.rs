//! Session layer: compression, session header, RaptorQ fountain code.
//!
//! The sender turns a file into an endless stream of packets (source
//! symbols first, then repair symbols). The receiver accepts packets in any
//! order, with any losses, and rebuilds the file once it holds slightly more
//! symbols than the payload contains.

use crate::packet::{
    data_packet, data_packet_valid, fit_name, Compression, Meta, Packet, META_MARKER, SYMBOL_LEN,
};
use raptorq::{Decoder, Encoder, EncodingPacket, ObjectTransmissionInformation};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::io::{self, Read};

/// Largest RaptorQ source block, in symbols. Bounds the decoding time.
pub const MAX_BLOCK_SYMBOLS: u64 = 8192;
/// zstd level. The modem is far slower than any zstd level, so favour ratio.
pub const ZSTD_LEVEL: i32 = 19;
/// Compression is kept only when it saves at least this fraction.
pub const MIN_COMPRESSION_GAIN: f64 = 0.03;
/// Largest payload the format can carry (255 blocks of 8192 symbols).
pub const MAX_PAYLOAD_LEN: u64 = 255 * MAX_BLOCK_SYMBOLS * SYMBOL_LEN as u64;
const REPAIR_BATCH: u32 = 64;
const MAX_STASH: usize = 16384;

/// Streaming zstd compressor. The C library does not build for WebAssembly,
/// so a wasm sender transmits the payload raw (the format allows both).
#[cfg(not(target_arch = "wasm32"))]
struct Compressor(zstd::stream::Encoder<'static, Vec<u8>>);

#[cfg(not(target_arch = "wasm32"))]
impl Compressor {
    fn new() -> io::Result<Self> {
        Ok(Self(zstd::stream::Encoder::new(Vec::new(), ZSTD_LEVEL)?))
    }

    fn write(&mut self, chunk: &[u8]) -> io::Result<()> {
        use std::io::Write;
        self.0.write_all(chunk)
    }

    fn finish(self) -> io::Result<Option<Vec<u8>>> {
        self.0.finish().map(Some)
    }
}

#[cfg(target_arch = "wasm32")]
struct Compressor;

#[cfg(target_arch = "wasm32")]
impl Compressor {
    fn new() -> io::Result<Self> {
        Ok(Self)
    }

    fn write(&mut self, _chunk: &[u8]) -> io::Result<()> {
        Ok(())
    }

    fn finish(self) -> io::Result<Option<Vec<u8>>> {
        Ok(None)
    }
}

/// Inflate a zstd payload, reading at most `limit` bytes of output.
fn decompress(payload: &[u8], limit: u64) -> Result<Vec<u8>, String> {
    #[cfg(not(target_arch = "wasm32"))]
    let decoder = zstd::stream::Decoder::new(payload).map_err(|e| e.to_string())?;
    #[cfg(target_arch = "wasm32")]
    let decoder =
        ruzstd::decoding::StreamingDecoder::new(payload).map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    decoder.take(limit).read_to_end(&mut out).map_err(|e| e.to_string())?;
    Ok(out)
}

fn oti(payload_len: u64, source_blocks: u8) -> ObjectTransmissionInformation {
    ObjectTransmissionInformation::new(payload_len, SYMBOL_LEN as u16, source_blocks, 1, 8)
}

fn block_count(payload_len: u64) -> u64 {
    payload_len.div_ceil(SYMBOL_LEN as u64).div_ceil(MAX_BLOCK_SYMBOLS).max(1)
}

struct BlockTx {
    source: Vec<EncodingPacket>,
    repair: Vec<EncodingPacket>,
    repair_start: u32,
}

/// Sender side of a session.
pub struct TxSession {
    meta: Meta,
    meta_packet: Packet,
    nonce: [u8; 4],
    encoder: Option<Encoder>,
    blocks: Vec<BlockTx>,
    next_esi: u32,
    next_block: usize,
}

impl TxSession {
    /// Read a whole stream, hashing and compressing it in a single pass.
    pub fn from_reader<R: Read>(name: &str, mut reader: R) -> io::Result<TxSession> {
        let mut hasher = Sha256::new();
        let mut raw = Vec::new();
        let mut zenc = Compressor::new()?;
        let mut chunk = vec![0u8; 64 * 1024];
        loop {
            let n = reader.read(&mut chunk)?;
            if n == 0 {
                break;
            }
            hasher.update(&chunk[..n]);
            zenc.write(&chunk[..n])?;
            raw.extend_from_slice(&chunk[..n]);
        }
        let compressed = zenc.finish()?;
        let sha256: [u8; 32] = hasher.finalize().into();
        let file_size = raw.len() as u64;
        let (compression, payload) = match compressed {
            Some(compressed)
                if (compressed.len() as f64)
                    < raw.len() as f64 * (1.0 - MIN_COMPRESSION_GAIN) =>
            {
                (Compression::Zstd, compressed)
            }
            _ => (Compression::None, raw),
        };
        if payload.len() as u64 > MAX_PAYLOAD_LEN {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("payload too large: {} bytes (max {MAX_PAYLOAD_LEN})", payload.len()),
            ));
        }
        let source_blocks = block_count(payload.len() as u64) as u8;
        let meta = Meta {
            compression,
            source_blocks,
            file_size,
            payload_len: payload.len() as u64,
            sha256,
            name: fit_name(name),
        };
        let (encoder, blocks) = if payload.is_empty() {
            (None, Vec::new())
        } else {
            let encoder = Encoder::new(&payload, oti(meta.payload_len, source_blocks));
            let blocks = encoder
                .get_block_encoders()
                .iter()
                .map(|b| BlockTx { source: b.source_packets(), repair: Vec::new(), repair_start: 0 })
                .collect();
            (Some(encoder), blocks)
        };
        Ok(TxSession {
            meta_packet: meta.to_packet(),
            nonce: meta.nonce(),
            meta,
            encoder,
            blocks,
            next_esi: 0,
            next_block: 0,
        })
    }

    pub fn from_bytes(name: &str, data: &[u8]) -> TxSession {
        Self::from_reader(name, data).expect("in-memory read cannot fail")
    }

    pub fn meta(&self) -> &Meta {
        &self.meta
    }

    pub fn meta_packet(&self) -> Packet {
        self.meta_packet
    }

    /// Number of source symbols of the payload (0 for an empty file).
    pub fn source_symbols(&self) -> u64 {
        self.blocks.iter().map(|b| b.source.len() as u64).sum()
    }

    /// Next data packet of the fountain: all source symbols first, then
    /// repair symbols without end, round-robin over the source blocks.
    /// Returns `None` only for an empty payload.
    pub fn next_data_packet(&mut self) -> Option<Packet> {
        let encoder = self.encoder.as_ref()?;
        let block_idx = self.next_block;
        let esi = self.next_esi;
        self.next_block += 1;
        if self.next_block == self.blocks.len() {
            self.next_block = 0;
            self.next_esi += 1;
        }
        let block = &mut self.blocks[block_idx];
        let k = block.source.len() as u32;
        let serialized = if esi < k {
            block.source[esi as usize].serialize()
        } else {
            let r = esi - k;
            if r < block.repair_start || r >= block.repair_start + block.repair.len() as u32 {
                block.repair_start = r;
                block.repair = encoder.get_block_encoders()[block_idx].repair_packets(r, REPAIR_BATCH);
            }
            block.repair[(r - block.repair_start) as usize].serialize()
        };
        Some(data_packet(&self.nonce, &serialized))
    }
}

/// A file rebuilt and verified by the receiver.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReceivedFile {
    pub name: String,
    pub data: Vec<u8>,
    pub sha256: [u8; 32],
    pub compression: Compression,
    pub payload_len: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RxError {
    /// The rebuilt file does not match the announced SHA-256.
    ShaMismatch { expected: [u8; 32], actual: [u8; 32] },
    /// The payload could not be decompressed.
    Decompress(String),
    /// The session header announces something the format does not allow.
    BadHeader(String),
}

impl std::fmt::Display for RxError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RxError::ShaMismatch { expected, actual } => write!(
                f,
                "SHA-256 mismatch: expected {}, got {}",
                hex(expected),
                hex(actual)
            ),
            RxError::Decompress(e) => write!(f, "decompression failed: {e}"),
            RxError::BadHeader(e) => write!(f, "invalid session header: {e}"),
        }
    }
}

impl std::error::Error for RxError {}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// What happened to a packet handed to [`RxSession::push_packet`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PacketOutcome {
    /// Valid session header; `new_session` when it starts (or replaces) a session.
    Meta { new_session: bool },
    /// Valid data packet; `new` when it had not been received before.
    Data { new: bool },
    /// Data packet kept until a session header arrives.
    Stashed,
    /// CRC failure, foreign session or malformed packet.
    Rejected,
    /// Session already finished; packet ignored.
    Ignored,
}

struct Active {
    meta: Meta,
    nonce: [u8; 4],
    decoder: Option<Decoder>,
    seen: HashSet<u32>,
    needed: u64,
}

/// Receiver side of a session.
#[derive(Default)]
pub struct RxSession {
    active: Option<Active>,
    stash: Vec<Packet>,
    result: Option<Result<ReceivedFile, RxError>>,
    /// Number of times a different session header replaced an unfinished session.
    pub session_switches: u32,
}

impl RxSession {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn meta(&self) -> Option<&Meta> {
        self.active.as_ref().map(|a| &a.meta)
    }

    /// (unique data packets received, source symbols in the payload).
    pub fn progress(&self) -> (u64, u64) {
        match &self.active {
            Some(a) => (a.seen.len() as u64, a.needed),
            None => (self.stash.len() as u64, 0),
        }
    }

    pub fn is_finished(&self) -> bool {
        self.result.is_some()
    }

    pub fn result(&self) -> Option<&Result<ReceivedFile, RxError>> {
        self.result.as_ref()
    }

    pub fn take_result(&mut self) -> Option<Result<ReceivedFile, RxError>> {
        self.result.take()
    }

    pub fn push_packet(&mut self, packet: &Packet) -> PacketOutcome {
        if self.result.is_some() {
            return PacketOutcome::Ignored;
        }
        if packet[0] == META_MARKER {
            return match Meta::from_packet(packet) {
                Some(meta) => self.on_meta(meta),
                None => PacketOutcome::Rejected,
            };
        }
        if self.active.is_none() {
            if self.stash.len() < MAX_STASH {
                self.stash.push(*packet);
            }
            return PacketOutcome::Stashed;
        }
        self.on_data(packet)
    }

    fn on_meta(&mut self, meta: Meta) -> PacketOutcome {
        let nonce = meta.nonce();
        if let Some(active) = &self.active {
            if active.nonce == nonce {
                return PacketOutcome::Meta { new_session: false };
            }
            self.session_switches += 1;
        }
        let expected_blocks = block_count(meta.payload_len);
        if meta.payload_len > MAX_PAYLOAD_LEN || meta.source_blocks as u64 != expected_blocks {
            self.result = Some(Err(RxError::BadHeader(format!(
                "payload {} bytes in {} blocks",
                meta.payload_len, meta.source_blocks
            ))));
            return PacketOutcome::Rejected;
        }
        let needed = meta.payload_len.div_ceil(SYMBOL_LEN as u64);
        let decoder = (meta.payload_len > 0)
            .then(|| Decoder::new(oti(meta.payload_len, meta.source_blocks)));
        self.active = Some(Active { meta, nonce, decoder, seen: HashSet::new(), needed });
        if needed == 0 {
            self.finalize(Vec::new());
        } else {
            for packet in std::mem::take(&mut self.stash) {
                if self.result.is_some() {
                    break;
                }
                self.on_data(&packet);
            }
        }
        PacketOutcome::Meta { new_session: true }
    }

    fn on_data(&mut self, packet: &Packet) -> PacketOutcome {
        let active = self.active.as_mut().expect("session is active");
        if !data_packet_valid(&active.nonce, packet) || packet[0] >= active.meta.source_blocks {
            return PacketOutcome::Rejected;
        }
        let id = u32::from_be_bytes(packet[..4].try_into().unwrap());
        if !active.seen.insert(id) {
            return PacketOutcome::Data { new: false };
        }
        let decoder = active.decoder.as_mut().expect("non-empty payload has a decoder");
        if let Some(payload) = decoder.decode(EncodingPacket::deserialize(&packet[..4 + SYMBOL_LEN])) {
            self.finalize(payload);
        }
        PacketOutcome::Data { new: true }
    }

    fn finalize(&mut self, payload: Vec<u8>) {
        let meta = &self.active.as_ref().expect("session is active").meta;
        self.result = Some(rebuild(meta, payload));
    }
}

/// Decompress the payload if needed and verify the SHA-256 of the result.
pub fn rebuild(meta: &Meta, payload: Vec<u8>) -> Result<ReceivedFile, RxError> {
    let payload_len = payload.len() as u64;
    let data = match meta.compression {
        Compression::None => payload,
        Compression::Zstd => {
            // Never inflate past the announced size (plus one byte to detect excess).
            decompress(&payload, meta.file_size.saturating_add(1)).map_err(RxError::Decompress)?
        }
    };
    let actual: [u8; 32] = Sha256::digest(&data).into();
    if data.len() as u64 != meta.file_size || actual != meta.sha256 {
        return Err(RxError::ShaMismatch { expected: meta.sha256, actual });
    }
    Ok(ReceivedFile {
        name: meta.name.clone(),
        data,
        sha256: actual,
        compression: meta.compression,
        payload_len,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::Rng;

    fn random(len: usize, seed: u64) -> Vec<u8> {
        let mut v = vec![0u8; len];
        Rng::new(seed).fill_bytes(&mut v);
        v
    }

    fn run(data: &[u8], loss: f64, skip: usize) -> ReceivedFile {
        let mut tx = TxSession::from_bytes("f.bin", data);
        let mut rx = RxSession::new();
        let mut rng = Rng::new(99);
        for _ in 0..skip {
            tx.next_data_packet();
        }
        // Data first, header late: the stash must hold early packets.
        let mut sent = 0;
        while !rx.is_finished() {
            if sent == 20 || tx.source_symbols() == 0 {
                rx.push_packet(&tx.meta_packet());
            }
            if let Some(p) = tx.next_data_packet() {
                if rng.uniform() >= loss {
                    rx.push_packet(&p);
                }
            }
            sent += 1;
            assert!(sent < 1_000_000, "fountain never completed");
        }
        rx.take_result().unwrap().unwrap()
    }

    #[test]
    fn empty_file() {
        let f = run(&[], 0.0, 0);
        assert!(f.data.is_empty());
    }

    #[test]
    fn tiny_file() {
        assert_eq!(run(b"x", 0.3, 0).data, b"x");
        let d = random(119, 1);
        assert_eq!(run(&d, 0.3, 0).data, d);
    }

    #[test]
    fn lossy_and_late_join() {
        let d = random(50_000, 2);
        assert_eq!(run(&d, 0.4, 0).data, d);
        // Joining after every source symbol went by: repair symbols only.
        assert_eq!(run(&d, 0.1, 1000).data, d);
    }

    #[test]
    fn multi_block_payload() {
        let d = random(MAX_BLOCK_SYMBOLS as usize * SYMBOL_LEN + 5000, 3);
        let tx = TxSession::from_bytes("big", &d);
        assert_eq!(tx.meta().source_blocks, 2);
        assert_eq!(run(&d, 0.2, 0).data, d);
    }

    #[test]
    fn compressible_data_uses_zstd_and_random_data_does_not() {
        let text = b"All work and no play makes Jack a dull boy.\n".repeat(500);
        let tx = TxSession::from_bytes("t.txt", &text);
        assert_eq!(tx.meta().compression, Compression::Zstd);
        assert!(tx.meta().payload_len < text.len() as u64 / 20);
        assert_eq!(run(&text, 0.2, 0).data, text);

        let noise = random(20_000, 4);
        let tx = TxSession::from_bytes("n.bin", &noise);
        assert_eq!(tx.meta().compression, Compression::None);
        assert_eq!(tx.meta().payload_len, 20_000);
    }

    #[test]
    fn sha_mismatch_is_reported_not_hidden() {
        let d = random(3000, 5);
        let tx = TxSession::from_bytes("f.bin", &d);
        let mut meta = tx.meta().clone();
        meta.sha256[0] ^= 1;
        match rebuild(&meta, d.clone()) {
            Err(RxError::ShaMismatch { .. }) => {}
            other => panic!("expected a SHA mismatch, got {other:?}"),
        }
        // Wrong size with the right bytes is also a mismatch.
        let mut meta = tx.meta().clone();
        meta.file_size += 1;
        assert!(matches!(rebuild(&meta, d), Err(RxError::ShaMismatch { .. })));
    }

    #[test]
    fn foreign_session_packets_are_rejected() {
        let a = random(4000, 6);
        let b = random(4000, 7);
        let mut tx_a = TxSession::from_bytes("a", &a);
        let mut tx_b = TxSession::from_bytes("b", &b);
        let mut rx = RxSession::new();
        rx.push_packet(&tx_a.meta_packet());
        assert_eq!(rx.push_packet(&tx_b.next_data_packet().unwrap()), PacketOutcome::Rejected);
        assert_eq!(
            rx.push_packet(&tx_a.next_data_packet().unwrap()),
            PacketOutcome::Data { new: true }
        );
    }
}
