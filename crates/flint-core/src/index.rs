use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io;
use std::path::Path;

use memmap2::Mmap;

use crate::format::{
    BlockFilter, ColdMeta, EntryRecord, Header, INDEX_MAGIC, INDEX_VERSION, ROOT_PARENT, VolumeMeta,
};

/// Live in-memory overlay for USN Journal events arriving after the last `flint.idx` snapshot.
/// Keeps background RAM tiny (a few KB) while reflecting real-time file creates/renames/deletes.
#[derive(Clone, Debug)]
pub struct DeltaEntry {
    pub full_path: String,
    pub name: String,
    pub ext_lower: String,
    pub is_dir: bool,
    pub size: u64,
    pub mtime_secs: i64,
}

#[derive(Clone, Debug, Default)]
pub struct DeltaOverlay {
    pub added: Vec<DeltaEntry>,
    pub deleted_indices: HashSet<u32>,
    /// Case-insensitive full paths deleted live via USN Journal (for items not yet compacted).
    pub deleted_paths: HashSet<String>,
}

impl DeltaOverlay {
    pub fn record_add(&mut self, entry: DeltaEntry) {
        let lower_path = entry.full_path.to_ascii_lowercase();
        self.deleted_paths.remove(&lower_path);
        // Replace existing delta entry with same path if renamed/updated
        if let Some(existing) = self
            .added
            .iter_mut()
            .find(|e| e.full_path.eq_ignore_ascii_case(&entry.full_path))
        {
            *existing = entry;
            return;
        }
        self.added.push(entry);
    }

    pub fn record_delete(&mut self, entry_idx: u32) {
        self.deleted_indices.insert(entry_idx);
    }

    pub fn record_delete_path(&mut self, full_path: &str) {
        let lower = full_path.to_ascii_lowercase();
        self.added
            .retain(|e| !e.full_path.eq_ignore_ascii_case(full_path));
        self.deleted_paths.insert(lower);
    }

    pub fn is_path_deleted(&self, full_path: &str) -> bool {
        !self.deleted_paths.is_empty()
            && self.deleted_paths.contains(&full_path.to_ascii_lowercase())
    }

    pub fn len(&self) -> usize {
        self.added.len() + self.deleted_indices.len() + self.deleted_paths.len()
    }

    pub fn is_empty(&self) -> bool {
        self.added.is_empty() && self.deleted_indices.is_empty() && self.deleted_paths.is_empty()
    }
}

/// Zero-copy memory-mapped FLINT index.
/// Opening a 3M+ entry index takes < 1 ms and allocates near-zero Private Heap RAM.
pub struct FlintIndex {
    mmap: Mmap,
    header: Header,
    ext_lookup: HashMap<String, u16>,
    pub delta: DeltaOverlay,
}

#[derive(Clone, Debug)]
pub struct IndexStats {
    pub entry_count: u32,
    pub block_count: u32,
    pub volume_count: u32,
    pub ext_count: u32,
    pub file_bytes: u64,
    pub build_unix_secs: i64,
    pub volumes: Vec<(String, u32, bool)>,
}

impl FlintIndex {
    pub fn open(path: &Path) -> io::Result<Self> {
        let file = File::open(path)?;
        let len = file.metadata()?.len() as usize;
        if len < std::mem::size_of::<Header>() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "flint index file is truncated",
            ));
        }

        // SAFETY: `flint.idx` is written atomically via temp-file + rename and opened read-only.
        let mmap = unsafe { Mmap::map(&file)? };

        // Copy header safely (unaligned read safe even if anything were misaligned).
        let header: Header = unsafe { std::ptr::read_unaligned(mmap.as_ptr().cast::<Header>()) };

        if header.magic != INDEX_MAGIC {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid flint index magic",
            ));
        }
        if header.version != INDEX_VERSION {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unsupported flint index version {}", header.version),
            ));
        }

        // Validate every section's bounds and alignment up front so slice accessors are infallible.
        validate_section::<VolumeMeta>(&mmap, header.volumes_offset, header.volume_count as usize)?;
        validate_section::<u32>(
            &mmap,
            header.ext_offsets_offset,
            header.ext_count as usize + 1,
        )?;
        validate_bytes(
            &mmap,
            header.ext_bytes_offset,
            header.ext_bytes_len as usize,
        )?;
        validate_section::<BlockFilter>(&mmap, header.blocks_offset, header.block_count as usize)?;
        validate_section::<EntryRecord>(&mmap, header.entries_offset, header.entry_count as usize)?;
        validate_bytes(&mmap, header.names_offset, header.names_len as usize)?;
        validate_section::<ColdMeta>(&mmap, header.meta_offset, header.entry_count as usize)?;

        let mut index = Self {
            mmap,
            header,
            ext_lookup: HashMap::new(),
            delta: DeltaOverlay::default(),
        };

        // Preload small extension lookup table (~10 KB) for O(1) `ext:` filtering.
        let ext_count = header.ext_count as usize;
        let mut ext_lookup = HashMap::with_capacity(ext_count);
        for id in 1..ext_count {
            let ext = index.ext_str(id as u16);
            if !ext.is_empty() {
                ext_lookup.insert(ext.to_owned(), id as u16);
            }
        }
        index.ext_lookup = ext_lookup;
        Ok(index)
    }

    #[inline]
    pub fn header(&self) -> &Header {
        &self.header
    }

    #[inline]
    pub fn entry_count(&self) -> usize {
        self.header.entry_count as usize
    }

    #[inline]
    pub fn volumes(&self) -> &[VolumeMeta] {
        // SAFETY: Validated for bounds and alignment in `FlintIndex::open`.
        unsafe {
            cast_slice(
                &self.mmap,
                self.header.volumes_offset,
                self.header.volume_count as usize,
            )
        }
    }

    #[inline]
    pub fn blocks(&self) -> &[BlockFilter] {
        // SAFETY: Validated for bounds and alignment in `FlintIndex::open`.
        unsafe {
            cast_slice(
                &self.mmap,
                self.header.blocks_offset,
                self.header.block_count as usize,
            )
        }
    }

    #[inline]
    pub fn entries(&self) -> &[EntryRecord] {
        // SAFETY: Validated for bounds and alignment in `FlintIndex::open`.
        unsafe {
            cast_slice(
                &self.mmap,
                self.header.entries_offset,
                self.header.entry_count as usize,
            )
        }
    }

    #[inline]
    pub fn cold_meta(&self) -> &[ColdMeta] {
        // SAFETY: Validated for bounds and alignment in `FlintIndex::open`.
        unsafe {
            cast_slice(
                &self.mmap,
                self.header.meta_offset,
                self.header.entry_count as usize,
            )
        }
    }

    #[inline]
    pub fn names_slab(&self) -> &[u8] {
        let start = self.header.names_offset as usize;
        let end = start + self.header.names_len as usize;
        &self.mmap[start..end]
    }

    #[inline]
    pub fn name_bytes(&self, entry: &EntryRecord) -> &[u8] {
        let slab = self.names_slab();
        let start = entry.name_off as usize;
        let end = (start + entry.name_len as usize).min(slab.len());
        &slab[start..end]
    }

    #[inline]
    pub fn name_str(&self, entry: &EntryRecord) -> &str {
        std::str::from_utf8(self.name_bytes(entry)).unwrap_or("")
    }

    #[inline]
    pub fn ext_id(&self, ext_lower: &str) -> Option<u16> {
        self.ext_lookup.get(ext_lower).copied()
    }

    pub fn ext_str(&self, id: u16) -> &str {
        let id = id as usize;
        if id == 0 || id >= self.header.ext_count as usize {
            return "";
        }
        // SAFETY: Validated for bounds and alignment in `FlintIndex::open`.
        let offsets: &[u32] = unsafe {
            cast_slice(
                &self.mmap,
                self.header.ext_offsets_offset,
                self.header.ext_count as usize + 1,
            )
        };
        let bytes_start = self.header.ext_bytes_offset as usize;
        let bytes_end = bytes_start + self.header.ext_bytes_len as usize;
        let slab = &self.mmap[bytes_start..bytes_end];
        let s = offsets[id] as usize;
        let e = offsets[id + 1] as usize;
        if e <= slab.len() && s <= e {
            std::str::from_utf8(&slab[s..e]).unwrap_or("")
        } else {
            ""
        }
    }

    /// Reconstructs the full Windows path (e.g. `E:\Coding\FileSearch\Cargo.toml`) for an entry
    /// on demand without storing full paths in RAM.
    pub fn full_path(&self, entry_idx: u32) -> String {
        let mut buf = String::with_capacity(128);
        self.write_full_path(entry_idx, &mut buf);
        buf
    }

    /// Reconstructs the parent directory path (e.g. `E:\Coding\FileSearch`) for an entry.
    pub fn parent_path(&self, entry_idx: u32) -> String {
        let entries = self.entries();
        let Some(e) = entries.get(entry_idx as usize) else {
            return String::new();
        };
        if e.parent == ROOT_PARENT {
            return String::new();
        }
        self.full_path(e.parent)
    }

    pub fn write_full_path(&self, entry_idx: u32, out: &mut String) {
        out.clear();
        let entries = self.entries();
        let mut chain = [0u32; 128];
        let mut len = 0usize;
        let mut cur = entry_idx;
        while cur != ROOT_PARENT && (cur as usize) < entries.len() && len < chain.len() {
            chain[len] = cur;
            len += 1;
            cur = entries[cur as usize].parent;
        }
        for i in (0..len).rev() {
            let part = self.name_str(&entries[chain[i] as usize]);
            if !out.is_empty() && !out.ends_with('\\') {
                out.push('\\');
            }
            out.push_str(part);
        }
    }

    pub fn stats(&self) -> IndexStats {
        let volumes = self
            .volumes()
            .iter()
            .map(|v| (v.root_str().to_owned(), v.entry_count, v.is_ntfs != 0))
            .collect();
        IndexStats {
            entry_count: self.header.entry_count,
            block_count: self.header.block_count,
            volume_count: self.header.volume_count,
            ext_count: self.header.ext_count,
            file_bytes: self.mmap.len() as u64,
            build_unix_secs: self.header.build_unix_secs,
            volumes,
        }
    }
}

fn validate_bytes(mmap: &Mmap, offset: u64, len: usize) -> io::Result<()> {
    let start = usize::try_from(offset)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "offset overflow"))?;
    let end = start
        .checked_add(len)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "section overflow"))?;
    if end > mmap.len() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "index section out of bounds",
        ));
    }
    Ok(())
}

fn validate_section<T>(mmap: &Mmap, offset: u64, count: usize) -> io::Result<()> {
    let byte_len = count
        .checked_mul(std::mem::size_of::<T>())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "section size overflow"))?;
    validate_bytes(mmap, offset, byte_len)?;
    let ptr = unsafe { mmap.as_ptr().add(offset as usize) };
    if !(ptr as usize).is_multiple_of(std::mem::align_of::<T>()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "index section is misaligned",
        ));
    }
    Ok(())
}

unsafe fn cast_slice<T>(mmap: &Mmap, offset: u64, count: usize) -> &[T] {
    if count == 0 {
        return &[];
    }
    let ptr = unsafe { mmap.as_ptr().add(offset as usize).cast::<T>() };
    unsafe { std::slice::from_raw_parts(ptr, count) }
}
