//! Zero-copy, 64-byte-aligned Structure-of-Arrays (SoA) binary index format (`flint.idx`).
//!
//! Layout on disk (all sections padded to 64-byte boundaries):
//! - `Header` (128 bytes)
//! - `[VolumeMeta; volume_count]`
//! - Extension table: `[u32; ext_count + 1]` offsets + UTF-8 bytes
//! - `[BlockFilter; block_count]` (32 bytes each — 256-bit trigram Bloom per 32 sorted entries)
//! - `[EntryRecord; entry_count]` (16 bytes each)
//! - `[u8; names_len]` (contiguous UTF-8 basenames)
//! - `[ColdMeta; entry_count]` (16 bytes each — size & mtime; cold mmap section)

pub const INDEX_MAGIC: [u8; 8] = *b"FLINTIDX";
pub const INDEX_VERSION: u32 = 2;
pub const BLOCK_SIZE: usize = 16;
pub const SECTION_ALIGN: usize = 64;

pub const FLAG_DIR: u32 = 1 << 0;
pub const FLAG_NON_ASCII: u32 = 1 << 1;
pub const FLAG_HIDDEN: u32 = 1 << 2;
pub const FLAG_SYSTEM: u32 = 1 << 3;
pub const VOLUME_SHIFT: u32 = 8;
pub const VOLUME_MASK: u32 = 0xFF;

pub const ROOT_PARENT: u32 = u32::MAX;

#[inline]
pub const fn align_up(value: usize, align: usize) -> usize {
    (value + align - 1) & !(align - 1)
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Header {
    pub magic: [u8; 8],
    pub version: u32,
    pub flags: u32,
    pub entry_count: u32,
    pub block_count: u32,
    pub volume_count: u32,
    pub ext_count: u32,
    pub build_unix_secs: i64,
    pub volumes_offset: u64,
    pub ext_offsets_offset: u64,
    pub ext_bytes_offset: u64,
    pub ext_bytes_len: u64,
    pub blocks_offset: u64,
    pub entries_offset: u64,
    pub names_offset: u64,
    pub names_len: u64,
    pub meta_offset: u64,
    pub reserved: [u64; 2],
}

const _: () = assert!(std::mem::size_of::<Header>() == 128);

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct VolumeMeta {
    pub root_utf8: [u8; 32],
    pub root_len: u8,
    pub drive_letter: u8,
    pub is_ntfs: u8,
    pub _pad: u8,
    pub entry_count: u32,
    pub usn_journal_id: u64,
    pub next_usn: i64,
}

const _: () = assert!(std::mem::size_of::<VolumeMeta>() == 56);

impl VolumeMeta {
    pub fn new(root: &str, drive_letter: u8, is_ntfs: bool) -> Self {
        let mut root_utf8 = [0u8; 32];
        let bytes = root.as_bytes();
        let len = bytes.len().min(32);
        root_utf8[..len].copy_from_slice(&bytes[..len]);
        Self {
            root_utf8,
            root_len: len as u8,
            drive_letter,
            is_ntfs: u8::from(is_ntfs),
            _pad: 0,
            entry_count: 0,
            usn_journal_id: 0,
            next_usn: 0,
        }
    }

    pub fn root_str(&self) -> &str {
        std::str::from_utf8(&self.root_utf8[..self.root_len as usize]).unwrap_or("")
    }
}

/// 256-bit trigram Bloom filter for a contiguous block of `BLOCK_SIZE` (32) sorted entries.
/// Fits 32 bytes cleanly into a single AVX2 register / half cache line.
#[repr(C, align(32))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BlockFilter {
    pub bits: [u64; 4],
}

const _: () = assert!(std::mem::size_of::<BlockFilter>() == 32);

impl BlockFilter {
    #[inline]
    pub const fn empty() -> Self {
        Self { bits: [0; 4] }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        (self.bits[0] | self.bits[1] | self.bits[2] | self.bits[3]) == 0
    }

    #[inline]
    pub fn set_bit(&mut self, bit: u8) {
        let word = (bit >> 6) as usize;
        let shift = bit & 63;
        self.bits[word] |= 1u64 << shift;
    }

    #[inline]
    pub fn insert_trigram(&mut self, b0: u8, b1: u8, b2: u8) {
        self.set_bit(trigram_bit(b0, b1, b2));
    }

    /// Inserts all ASCII-lowercased trigrams of a filename into this block filter.
    #[inline]
    pub fn insert_name_bytes(&mut self, name: &[u8]) {
        if name.len() < 3 {
            return;
        }
        let mut b0 = ascii_lower_byte(name[0]);
        let mut b1 = ascii_lower_byte(name[1]);
        for &raw in &name[2..] {
            let b2 = ascii_lower_byte(raw);
            self.insert_trigram(b0, b1, b2);
            b0 = b1;
            b1 = b2;
        }
    }

    /// Builds a query mask from a lowercase ASCII byte slice.
    #[inline]
    pub fn from_query_bytes(needle_lower: &[u8]) -> Self {
        let mut mask = Self::empty();
        if needle_lower.len() < 3 {
            return mask;
        }
        for w in needle_lower.windows(3) {
            mask.insert_trigram(w[0], w[1], w[2]);
        }
        mask
    }

    /// Branchless 256-bit subset test: returns true iff every 1-bit in `mask` is present in `self`.
    #[inline]
    pub fn contains_all(&self, mask: &Self) -> bool {
        let diff = ((self.bits[0] & mask.bits[0]) ^ mask.bits[0])
            | ((self.bits[1] & mask.bits[1]) ^ mask.bits[1])
            | ((self.bits[2] & mask.bits[2]) ^ mask.bits[2])
            | ((self.bits[3] & mask.bits[3]) ^ mask.bits[3]);
        diff == 0
    }

    #[inline]
    pub fn merge_or(&mut self, other: &Self) {
        self.bits[0] |= other.bits[0];
        self.bits[1] |= other.bits[1];
        self.bits[2] |= other.bits[2];
        self.bits[3] |= other.bits[3];
    }
}

#[inline]
pub const fn ascii_lower_byte(b: u8) -> u8 {
    if b >= b'A' && b <= b'Z' { b + 32 } else { b }
}

/// Fast, well-distributed 8-bit hash for a 3-byte lowercase trigram.
#[inline]
pub const fn trigram_bit(b0: u8, b1: u8, b2: u8) -> u8 {
    let mut h: u32 = (b0 as u32) | ((b1 as u32) << 8) | ((b2 as u32) << 16);
    h ^= h >> 11;
    h = h.wrapping_mul(0x9E37_79B1);
    h ^= h >> 16;
    (h & 0xFF) as u8
}

/// Hot entry record: 16 bytes, naturally aligned, power-of-two stride.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct EntryRecord {
    pub parent: u32,
    pub name_off: u32,
    pub name_len: u16,
    pub ext_id: u16,
    pub flags: u32,
}

const _: () = assert!(std::mem::size_of::<EntryRecord>() == 16);

impl EntryRecord {
    #[inline]
    pub const fn is_dir(&self) -> bool {
        (self.flags & FLAG_DIR) != 0
    }

    #[inline]
    pub const fn is_non_ascii(&self) -> bool {
        (self.flags & FLAG_NON_ASCII) != 0
    }

    #[inline]
    pub const fn volume_id(&self) -> u8 {
        ((self.flags >> VOLUME_SHIFT) & VOLUME_MASK) as u8
    }
}

/// Cold entry metadata: 16 bytes, stored in a separate mmap section so normal name searches
/// never fault these pages into physical RAM.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct ColdMeta {
    /// File size in bytes (for directories, aggregated subtree size in bytes).
    pub size: u64,
    /// Last modification timestamp in Unix seconds (negative for pre-1970).
    pub mtime_secs: i64,
}

const _: () = assert!(std::mem::size_of::<ColdMeta>() == 16);

/// Lowercases a string with Turkish dotted/dotless-I awareness (`İ` -> `i`) for reliable matching.
pub fn fold_unicode_lower(s: &str) -> String {
    if s.is_ascii() {
        return s.to_ascii_lowercase();
    }
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\u{0130}' => out.push('i'), // Turkish İ -> i (without combining dot)
            _ => {
                for lc in ch.to_lowercase() {
                    out.push(lc);
                }
            }
        }
    }
    out
}

/// Extracts lowercase ASCII extension (without leading dot), or `None` for directories / no ext.
pub fn extract_extension(name: &str, is_dir: bool) -> Option<String> {
    if is_dir {
        return None;
    }
    let dot = name.rfind('.')?;
    if dot == 0 || dot + 1 >= name.len() {
        return None;
    }
    let ext = &name[dot + 1..];
    if ext.len() > 16 {
        return None;
    }
    Some(fold_unicode_lower(ext))
}
