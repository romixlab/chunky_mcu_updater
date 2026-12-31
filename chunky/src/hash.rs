//! The per-chunk hash: SHA-256 truncated to 8 bytes (MAN-2).
//!
//! It only decides what to transfer. Whether the result is the released image is decided by the full SHA-256 in
//! the signed image descriptor, never by this.

use sha2::{Digest, Sha256};

/// Bytes of a chunk hash.
pub const HASH_LEN: usize = chunky_format::CHUNK_HASH_LEN;

/// Truncated SHA-256 of one chunk.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, PartialOrd, Ord)]
pub struct ChunkHash(pub [u8; HASH_LEN]);

/// SHA-256 as this crate uses it. Out of line: `sha2` puts its block buffer into every place that calls it.
pub(crate) struct Hasher(Sha256);

impl Hasher {
    pub(crate) fn new() -> Self {
        Self(Sha256::new())
    }

    #[inline(never)]
    pub(crate) fn update(&mut self, data: &[u8]) {
        self.0.update(data);
    }

    #[inline(never)]
    pub(crate) fn finish(self) -> [u8; 32] {
        self.0.finalize().into()
    }
}

impl ChunkHash {
    /// Hash of `data`.
    pub fn of(data: &[u8]) -> Self {
        let mut sha = Hasher::new();
        sha.update(data);
        let full = sha.finish();
        let mut out = [0; HASH_LEN];
        out.copy_from_slice(&full[..HASH_LEN]);
        Self(out)
    }
}

/// True when every byte is erased flash.
pub fn is_blank(data: &[u8]) -> bool {
    data.iter().all(|&b| b == 0xFF)
}
