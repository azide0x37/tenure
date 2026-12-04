//! BLAKE3, portable and pure Rust.
//!
//! The analyzer only uses BLAKE3 to fingerprint its disk index (`Hasher`, `hash`, `to_hex`,
//! `update_rayon`). The crates.io `blake3` crate always compiles C/assembly through `cc`, which
//! the Windows cross-build cannot do, so this crate provides the same subset of its API.
//!
//! The compression function, chunk state and chaining-value stack follow the BLAKE3 reference
//! implementation (<https://github.com/BLAKE3-team/BLAKE3>, `reference_impl`, CC0-1.0 /
//! Apache-2.0). `update_rayon` hashes whole chunks in parallel and merges their chaining values
//! in order, which yields exactly the serial result.

use rayon::prelude::*;
use std::fmt;

const OUT_LEN: usize = 32;
const BLOCK_LEN: usize = 64;
const CHUNK_LEN: usize = 1024;

const CHUNK_START: u32 = 1 << 0;
const CHUNK_END: u32 = 1 << 1;
const PARENT: u32 = 1 << 2;
const ROOT: u32 = 1 << 3;

const IV: [u32; 8] = [0x6A09E667, 0xBB67AE85, 0x3C6EF372, 0xA54FF53A, 0x510E527F, 0x9B05688C, 0x1F83D9AB, 0x5BE0CD19];
const MSG_PERMUTATION: [usize; 16] = [2, 6, 3, 10, 7, 0, 4, 13, 1, 11, 12, 5, 9, 14, 15, 8];

#[inline(always)]
fn g(state: &mut [u32; 16], a: usize, b: usize, c: usize, d: usize, mx: u32, my: u32) {
    state[a] = state[a].wrapping_add(state[b]).wrapping_add(mx);
    state[d] = (state[d] ^ state[a]).rotate_right(16);
    state[c] = state[c].wrapping_add(state[d]);
    state[b] = (state[b] ^ state[c]).rotate_right(12);
    state[a] = state[a].wrapping_add(state[b]).wrapping_add(my);
    state[d] = (state[d] ^ state[a]).rotate_right(8);
    state[c] = state[c].wrapping_add(state[d]);
    state[b] = (state[b] ^ state[c]).rotate_right(7);
}

#[inline(always)]
fn round(state: &mut [u32; 16], m: &[u32; 16]) {
    g(state, 0, 4, 8, 12, m[0], m[1]);
    g(state, 1, 5, 9, 13, m[2], m[3]);
    g(state, 2, 6, 10, 14, m[4], m[5]);
    g(state, 3, 7, 11, 15, m[6], m[7]);
    g(state, 0, 5, 10, 15, m[8], m[9]);
    g(state, 1, 6, 11, 12, m[10], m[11]);
    g(state, 2, 7, 8, 13, m[12], m[13]);
    g(state, 3, 4, 9, 14, m[14], m[15]);
}

#[inline(always)]
fn permute(m: &mut [u32; 16]) {
    let mut permuted = [0; 16];
    for i in 0..16 {
        permuted[i] = m[MSG_PERMUTATION[i]];
    }
    *m = permuted;
}

fn compress(chaining_value: &[u32; 8], block_words: &[u32; 16], counter: u64, block_len: u32, flags: u32) -> [u32; 16] {
    let mut state = [
        chaining_value[0],
        chaining_value[1],
        chaining_value[2],
        chaining_value[3],
        chaining_value[4],
        chaining_value[5],
        chaining_value[6],
        chaining_value[7],
        IV[0],
        IV[1],
        IV[2],
        IV[3],
        counter as u32,
        (counter >> 32) as u32,
        block_len,
        flags,
    ];
    let mut block = *block_words;
    for r in 0..7 {
        round(&mut state, &block);
        if r < 6 {
            permute(&mut block);
        }
    }
    for i in 0..8 {
        state[i] ^= state[i + 8];
        state[i + 8] ^= chaining_value[i];
    }
    state
}

fn first_8_words(words: [u32; 16]) -> [u32; 8] {
    words[..8].try_into().unwrap()
}

fn words_from_le_bytes(bytes: &[u8], words: &mut [u32]) {
    for (four, word) in bytes.chunks_exact(4).zip(words.iter_mut()) {
        *word = u32::from_le_bytes(four.try_into().unwrap());
    }
}

struct Output {
    input_chaining_value: [u32; 8],
    block_words: [u32; 16],
    counter: u64,
    block_len: u32,
    flags: u32,
}

impl Output {
    fn chaining_value(&self) -> [u32; 8] {
        first_8_words(compress(&self.input_chaining_value, &self.block_words, self.counter, self.block_len, self.flags))
    }

    fn root_output_bytes(&self, out: &mut [u8]) {
        for (block_counter, out_block) in out.chunks_mut(2 * OUT_LEN).enumerate() {
            let words = compress(&self.input_chaining_value, &self.block_words, block_counter as u64, self.block_len, self.flags | ROOT);
            for (word, out_word) in words.iter().zip(out_block.chunks_mut(4)) {
                out_word.copy_from_slice(&word.to_le_bytes()[..out_word.len()]);
            }
        }
    }
}

#[derive(Clone)]
struct ChunkState {
    chaining_value: [u32; 8],
    chunk_counter: u64,
    block: [u8; BLOCK_LEN],
    block_len: u8,
    blocks_compressed: u8,
    flags: u32,
}

impl ChunkState {
    fn new(key_words: [u32; 8], chunk_counter: u64, flags: u32) -> Self {
        ChunkState { chaining_value: key_words, chunk_counter, block: [0; BLOCK_LEN], block_len: 0, blocks_compressed: 0, flags }
    }

    fn len(&self) -> usize {
        BLOCK_LEN * self.blocks_compressed as usize + self.block_len as usize
    }

    fn start_flag(&self) -> u32 {
        if self.blocks_compressed == 0 {
            CHUNK_START
        } else {
            0
        }
    }

    fn compress_block(&mut self, block: &[u8]) {
        let mut block_words = [0; 16];
        words_from_le_bytes(block, &mut block_words);
        self.chaining_value = first_8_words(compress(&self.chaining_value, &block_words, self.chunk_counter, BLOCK_LEN as u32, self.flags | self.start_flag()));
        self.blocks_compressed += 1;
    }

    fn update(&mut self, mut input: &[u8]) {
        while !input.is_empty() {
            // A full block is compressed only once more input arrives: the last block of a
            // chunk needs the CHUNK_END flag.
            if self.block_len as usize == BLOCK_LEN {
                let block = self.block;
                self.compress_block(&block);
                self.block = [0; BLOCK_LEN];
                self.block_len = 0;
            }
            // Whole blocks straight from the input, keeping at least one byte back.
            if self.block_len == 0 {
                while input.len() > BLOCK_LEN {
                    self.compress_block(&input[..BLOCK_LEN]);
                    input = &input[BLOCK_LEN..];
                }
            }
            let take = (BLOCK_LEN - self.block_len as usize).min(input.len());
            self.block[self.block_len as usize..][..take].copy_from_slice(&input[..take]);
            self.block_len += take as u8;
            input = &input[take..];
        }
    }

    fn output(&self) -> Output {
        let mut block_words = [0; 16];
        words_from_le_bytes(&self.block, &mut block_words);
        Output {
            input_chaining_value: self.chaining_value,
            block_words,
            counter: self.chunk_counter,
            block_len: self.block_len as u32,
            flags: self.flags | self.start_flag() | CHUNK_END,
        }
    }
}

fn parent_output(left: &[u32; 8], right: &[u32; 8], key_words: [u32; 8], flags: u32) -> Output {
    let mut block_words = [0; 16];
    block_words[..8].copy_from_slice(left);
    block_words[8..].copy_from_slice(right);
    Output { input_chaining_value: key_words, block_words, counter: 0, block_len: BLOCK_LEN as u32, flags: PARENT | flags }
}

/// A 32-byte BLAKE3 digest.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Hash([u8; OUT_LEN]);

impl Hash {
    pub fn as_bytes(&self) -> &[u8; OUT_LEN] {
        &self.0
    }

    /// Lowercase hexadecimal, as `blake3::Hash::to_hex`.
    pub fn to_hex(&self) -> String {
        let mut text = String::with_capacity(2 * OUT_LEN);
        for byte in self.0 {
            text.push_str(&format!("{byte:02x}"));
        }
        text
    }
}

impl fmt::Debug for Hash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Hash({})", self.to_hex())
    }
}

impl fmt::Display for Hash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

/// An incremental BLAKE3 hasher (default, unkeyed mode).
#[derive(Clone)]
pub struct Hasher {
    chunk_state: ChunkState,
    key_words: [u32; 8],
    cv_stack: Vec<[u32; 8]>,
    flags: u32,
}

impl Default for Hasher {
    fn default() -> Self {
        Self::new()
    }
}

impl Hasher {
    pub fn new() -> Self {
        Hasher { chunk_state: ChunkState::new(IV, 0, 0), key_words: IV, cv_stack: Vec::with_capacity(54), flags: 0 }
    }

    /// Merge a finished chunk into the tree. `total_chunks` counts chunks including this one;
    /// each trailing zero bit means a completed subtree that can be folded into its parent.
    fn add_chunk_chaining_value(&mut self, mut new_cv: [u32; 8], mut total_chunks: u64) {
        while total_chunks & 1 == 0 {
            let left = self.cv_stack.pop().expect("BLAKE3 stack underflow");
            new_cv = parent_output(&left, &new_cv, self.key_words, self.flags).chaining_value();
            total_chunks >>= 1;
        }
        self.cv_stack.push(new_cv);
    }

    fn finish_full_chunk(&mut self) {
        let chunk_cv = self.chunk_state.output().chaining_value();
        let total_chunks = self.chunk_state.chunk_counter + 1;
        self.add_chunk_chaining_value(chunk_cv, total_chunks);
        self.chunk_state = ChunkState::new(self.key_words, total_chunks, self.flags);
    }

    pub fn update(&mut self, mut input: &[u8]) -> &mut Self {
        while !input.is_empty() {
            // A full chunk is finalised only once more input arrives: the last chunk may be
            // the root.
            if self.chunk_state.len() == CHUNK_LEN {
                self.finish_full_chunk();
            }
            let take = (CHUNK_LEN - self.chunk_state.len()).min(input.len());
            self.chunk_state.update(&input[..take]);
            input = &input[take..];
        }
        self
    }

    /// Same result as [`Hasher::update`]; whole chunks are hashed on the current rayon pool.
    pub fn update_rayon(&mut self, mut input: &[u8]) -> &mut Self {
        let partial = self.chunk_state.len() % CHUNK_LEN;
        if partial != 0 {
            let take = (CHUNK_LEN - partial).min(input.len());
            self.update(&input[..take]);
            input = &input[take..];
        }
        if input.is_empty() {
            return self;
        }
        if self.chunk_state.len() == CHUNK_LEN {
            self.finish_full_chunk();
        }
        // Leave 1..=CHUNK_LEN bytes for the serial path: the last chunk may be the root.
        let whole = (input.len() - 1) / CHUNK_LEN;
        if whole > 0 {
            let first = self.chunk_state.chunk_counter;
            let (key_words, flags) = (self.key_words, self.flags);
            let cvs: Vec<[u32; 8]> = input[..whole * CHUNK_LEN]
                .par_chunks(CHUNK_LEN)
                .enumerate()
                .map(|(i, chunk)| {
                    let mut state = ChunkState::new(key_words, first + i as u64, flags);
                    state.update(chunk);
                    state.output().chaining_value()
                })
                .collect();
            for (i, cv) in cvs.into_iter().enumerate() {
                self.add_chunk_chaining_value(cv, first + i as u64 + 1);
            }
            self.chunk_state = ChunkState::new(self.key_words, first + whole as u64, self.flags);
            input = &input[whole * CHUNK_LEN..];
        }
        self.update(input)
    }

    pub fn finalize(&self) -> Hash {
        let mut output = self.chunk_state.output();
        for left in self.cv_stack.iter().rev() {
            output = parent_output(left, &output.chaining_value(), self.key_words, self.flags);
        }
        let mut bytes = [0; OUT_LEN];
        output.root_output_bytes(&mut bytes);
        Hash(bytes)
    }
}

/// Hash a slice in one call.
pub fn hash(input: &[u8]) -> Hash {
    let mut hasher = Hasher::new();
    hasher.update(input);
    hasher.finalize()
}

#[cfg(test)]
mod tests {
    use super::*;

    // Official test vectors use input bytes i % 251.
    fn input(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i % 251) as u8).collect()
    }

    #[test]
    fn known_vectors() {
        assert_eq!(hash(b"").to_hex(), "af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262");
        assert_eq!(hash(b"abc").to_hex(), "6437b3ac38465133ffb63b75273a8db548c558465d79db03fd359c6cd5bd9d85");
        // From the official test_vectors.json (default hash, first 32 bytes).
        assert_eq!(hash(&input(1)).to_hex(), "2d3adedff11b61f14c886e35afa036736dcd87a74d27b5c1510225d0f592e213");
        assert_eq!(hash(&input(1024)).to_hex(), "42214739f095a406f3fc83deb889744ac00df831c10daa55189b5d121c855af7");
        assert_eq!(hash(&input(1025)).to_hex(), "d00278ae47eb27b34faecf67b4fe263f82d5412916c1ffd97c8cb7fb814b8444");
    }

    #[test]
    fn incremental_and_parallel_updates_agree_with_one_shot() {
        for len in [0, 1, 63, 64, 65, 1023, 1024, 1025, 2048, 2049, 3 * 1024 + 7, 64 * 1024, 64 * 1024 + 1, 200_001] {
            let data = input(len);
            let expected = hash(&data);
            for split in [0, 1, 64, 1000, 1024, 1500, 4096] {
                let split = split.min(len);
                let mut serial = Hasher::new();
                serial.update(&data[..split]).update(&data[split..]);
                assert_eq!(serial.finalize(), expected, "serial {len} split {split}");
                let mut parallel = Hasher::new();
                parallel.update_rayon(&data[..split]).update_rayon(&data[split..]);
                assert_eq!(parallel.finalize(), expected, "parallel {len} split {split}");
                let mut mixed = Hasher::new();
                mixed.update(&data[..split]).update_rayon(&data[split..]);
                assert_eq!(mixed.finalize(), expected, "mixed {len} split {split}");
            }
        }
    }
}
