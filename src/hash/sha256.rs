//! SHA-256 compatibility for artifact seals and existing cache formats.

use std::fmt;
use std::io::{self, Read};
use std::path::Path;

/// Canonical SHA-256 bytes, without implementation-crate types.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct Sha256Digest([u8; 32]);

impl Sha256Digest {
    /// Borrow the fixed-width digest encoding.
    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// Render lower-case hexadecimal, preserving leading zeroes.
    pub fn to_hex(self) -> String {
        let mut output = String::with_capacity(64);
        const HEX: &[u8; 16] = b"0123456789abcdef";
        for byte in self.0 {
            output.push(HEX[usize::from(byte >> 4)] as char);
            output.push(HEX[usize::from(byte & 15)] as char);
        }
        output
    }
}

impl AsRef<[u8]> for Sha256Digest {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

impl AsRef<[u8; 32]> for Sha256Digest {
    fn as_ref(&self) -> &[u8; 32] {
        &self.0
    }
}

impl std::borrow::Borrow<[u8]> for Sha256Digest {
    fn borrow(&self) -> &[u8] {
        &self.0
    }
}

impl std::ops::Deref for Sha256Digest {
    type Target = [u8; 32];

    fn deref(&self) -> &[u8; 32] {
        &self.0
    }
}

impl From<Sha256Digest> for [u8; 32] {
    fn from(digest: Sha256Digest) -> Self {
        digest.0
    }
}

impl From<[u8; 32]> for Sha256Digest {
    /// Wrap bytes already known to be a SHA-256 digest (for example, decoded
    /// from a stored seal). No hashing is performed.
    fn from(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }
}

impl PartialEq<[u8; 32]> for Sha256Digest {
    fn eq(&self, other: &[u8; 32]) -> bool {
        self.0 == *other
    }
}

impl fmt::LowerHex for Sha256Digest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.to_hex())
    }
}

impl fmt::Display for Sha256Digest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.to_hex())
    }
}

#[derive(Clone)]
struct Sha256State {
    state: [u32; 8],
    buffer: [u8; 64],
    buffered: usize,
    total_bytes: u64,
}

impl Default for Sha256State {
    fn default() -> Self {
        Self {
            state: SHA256_IV,
            buffer: [0; 64],
            buffered: 0,
            total_bytes: 0,
        }
    }
}

/// Constant-memory incremental SHA-256 state (FIPS 180-4).
#[derive(Clone, Default)]
pub struct Sha256Hasher(Sha256State);

impl Sha256Hasher {
    /// Start an empty message.
    pub fn new() -> Self {
        Self::default()
    }

    /// Add bytes without retaining the input.
    pub fn update(&mut self, bytes: impl AsRef<[u8]>) {
        self.update_with(bytes.as_ref(), compress_blocks);
    }

    fn update_with(&mut self, mut slice: &[u8], compress: Compress) {
        self.0.total_bytes = self.0.total_bytes.wrapping_add(slice.len() as u64);
        if self.0.buffered > 0 {
            let needed = 64 - self.0.buffered;
            let take = needed.min(slice.len());
            self.0.buffer[self.0.buffered..self.0.buffered + take].copy_from_slice(&slice[..take]);
            self.0.buffered += take;
            slice = &slice[take..];
            if self.0.buffered == 64 {
                compress(&mut self.0.state, std::slice::from_ref(&self.0.buffer));
                self.0.buffered = 0;
            }
        }
        let (blocks, tail) = slice.as_chunks::<64>();
        if !blocks.is_empty() {
            compress(&mut self.0.state, blocks);
        }
        if !tail.is_empty() {
            self.0.buffer[..tail.len()].copy_from_slice(tail);
            self.0.buffered = tail.len();
        }
    }

    /// Finish this message and consume the state.
    pub fn finalize(self) -> Sha256Digest {
        self.finalize_with(compress_blocks)
    }

    fn finalize_with(mut self, compress: Compress) -> Sha256Digest {
        let bit_len = self.0.total_bytes.wrapping_mul(8);
        self.0.buffer[self.0.buffered] = 0x80;
        self.0.buffered += 1;
        if self.0.buffered > 56 {
            self.0.buffer[self.0.buffered..64].fill(0);
            compress(&mut self.0.state, std::slice::from_ref(&self.0.buffer));
            self.0.buffer.fill(0);
        } else {
            self.0.buffer[self.0.buffered..56].fill(0);
        }
        self.0.buffer[56..64].copy_from_slice(&bit_len.to_be_bytes());
        compress(&mut self.0.state, std::slice::from_ref(&self.0.buffer));
        let mut out = [0u8; 32];
        for (i, word) in self.0.state.iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
        }
        Sha256Digest(out)
    }

    /// Hash one in-memory message.
    pub fn digest(bytes: impl AsRef<[u8]>) -> Sha256Digest {
        sha256_bytes(bytes.as_ref())
    }
}

const SHA256_IV: [u32; 8] = [
    0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
];

const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

/// A block compression function: the hardware path or the portable one.
type Compress = fn(&mut [u32; 8], &[[u8; 64]]);

/// Use the CPU's SHA-256 instructions, else the portable loop.
fn compress_blocks(state: &mut [u32; 8], blocks: &[[u8; 64]]) {
    if !crate::host_sha256_compress_accelerated(state, blocks) {
        compress_scalar(state, blocks);
    }
}

fn compress_scalar(state: &mut [u32; 8], blocks: &[[u8; 64]]) {
    for block in blocks {
        compress_block(state, block);
    }
}

fn compress_block(state: &mut [u32; 8], block: &[u8; 64]) {
    let mut w = [0u32; 64];
    for i in 0..16 {
        w[i] = u32::from_be_bytes([
            block[i * 4],
            block[i * 4 + 1],
            block[i * 4 + 2],
            block[i * 4 + 3],
        ]);
    }
    for i in 16..64 {
        let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
        let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
        w[i] = w[i - 16]
            .wrapping_add(s0)
            .wrapping_add(w[i - 7])
            .wrapping_add(s1);
    }
    let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
    for i in 0..64 {
        let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
        let ch = (e & f) ^ ((!e) & g);
        let t1 = h
            .wrapping_add(s1)
            .wrapping_add(ch)
            .wrapping_add(SHA256_K[i])
            .wrapping_add(w[i]);
        let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
        let maj = (a & b) ^ (a & c) ^ (b & c);
        let t2 = s0.wrapping_add(maj);
        h = g;
        g = f;
        f = e;
        e = d.wrapping_add(t1);
        d = c;
        c = b;
        b = a;
        a = t1.wrapping_add(t2);
    }
    state[0] = state[0].wrapping_add(a);
    state[1] = state[1].wrapping_add(b);
    state[2] = state[2].wrapping_add(c);
    state[3] = state[3].wrapping_add(d);
    state[4] = state[4].wrapping_add(e);
    state[5] = state[5].wrapping_add(f);
    state[6] = state[6].wrapping_add(g);
    state[7] = state[7].wrapping_add(h);
}

/// Feed written bytes into the hash, so `std::io::copy(reader, &mut hasher)`
/// works. Writes always consume the whole buffer and never fail; there is no
/// byte limit, unlike [`sha256_reader`].
impl io::Write for Sha256Hasher {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.update(bytes);
        Ok(bytes.len())
    }

    fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.update(bytes);
        Ok(())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Hash one in-memory message.
pub fn sha256_bytes(bytes: &[u8]) -> Sha256Digest {
    let mut hasher = Sha256Hasher::new();
    hasher.update(bytes);
    hasher.finalize()
}

/// Hash at most `max_bytes`, using a fixed 64 KiB buffer.
///
/// Retries interrupted reads and propagates other I/O errors. Reads at most
/// one byte beyond the limit to distinguish exact-length input from overflow;
/// overflow returns `InvalidData`, never a digest of a truncated message.
pub fn sha256_reader(mut reader: impl Read, max_bytes: u64) -> io::Result<Sha256Digest> {
    let mut hasher = Sha256Hasher::new();
    let mut remaining = max_bytes;
    let mut buffer = [0; 64 * 1024];
    loop {
        let capacity = remaining.saturating_add(1).min(buffer.len() as u64) as usize;
        let count = match reader.read(&mut buffer[..capacity]) {
            Ok(0) => return Ok(hasher.finalize()),
            Ok(count) => count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        if count as u64 > remaining {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "SHA-256 input exceeds byte limit",
            ));
        }
        hasher.update(&buffer[..count]);
        remaining -= count as u64;
    }
}

/// Open and stream a file under the same limit as [`sha256_reader`].
pub fn sha256_file(path: impl AsRef<Path>, max_bytes: u64) -> io::Result<Sha256Digest> {
    sha256_reader(std::fs::File::open(path)?, max_bytes)
}

#[cfg(test)]
mod tests;
