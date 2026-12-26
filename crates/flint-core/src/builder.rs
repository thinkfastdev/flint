use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use rayon::prelude::*;

use crate::format::{
    BLOCK_SIZE, BlockFilter, ColdMeta, EntryRecord, FLAG_DIR, FLAG_HIDDEN, FLAG_NON_ASCII,
    FLAG_SYSTEM, Header, INDEX_MAGIC, INDEX_VERSION, ROOT_PARENT, SECTION_ALIGN, VOLUME_SHIFT,
    VolumeMeta, align_up, ascii_lower_byte, extract_extension, fold_unicode_lower,
};

/// Input record collected from an NTFS MFT scanner or directory walker.
#[derive(Clone, Debug)]
pub struct RawEntry {
    /// Index of the parent entry in the input `Vec<RawEntry>`, or `ROOT_PARENT` (`u32::MAX`) for volume roots.
    pub parent: u32,
    /// Basename (e.g., `"Cargo.toml"`, or `"C:"` for a volume root).
    pub name: String,
    pub volume_id: u8,
    pub is_dir: bool,
    pub is_hidden: bool,
    pub is_system: bool,
    pub size: u64,
    pub mtime_secs: i64,
}

/// Builds a compact, sorted, zero-copy `flint.idx` file from raw entries and volumes.
pub struct IndexBuilder {
    pub volumes: Vec<VolumeMeta>,
    pub entries: Vec<RawEntry>,
}

impl IndexBuilder {
    pub fn new() -> Self {
        Self {
            volumes: Vec::new(),
            entries: Vec::new(),
        }
    }

    pub fn with_capacity(entries: usize) -> Self {
        Self {
            volumes: Vec::new(),
            entries: Vec::with_capacity(entries),
        }
    }

    pub fn add_volume(&mut self, vol: VolumeMeta) -> u8 {
        let id = self.volumes.len() as u8;
        self.volumes.push(vol);
        id
    }

    pub fn push_entry(&mut self, entry: RawEntry) -> u32 {
        let idx = self.entries.len() as u32;
        self.entries.push(entry);
        idx
    }

    /// Computes bottom-up folder sizes, sorts entries by lowercase filename (so adjacent blocks share
    /// trigrams and give ~99%+ filter selectivity), remaps parent links, and writes `flint.idx` atomically.
    pub fn build_to_file(mut self, target_path: &Path) -> io::Result<BuildSummary> {
        let n = self.entries.len();
        if n > u32::MAX as usize - 1 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "index exceeds u32 entry capacity",
            ));
        }

        // 1. Propagate file sizes up to parent directories (bounded depth to guard against cycles).
        let mut dir_sizes = vec![0u64; n];
        for e in self.entries.iter() {
            if !e.is_dir && e.size > 0 {
                let mut cur = e.parent;
                let mut depth = 0u32;
                while cur != ROOT_PARENT && (cur as usize) < n && depth < 128 {
                    dir_sizes[cur as usize] = dir_sizes[cur as usize].saturating_add(e.size);
                    cur = self.entries[cur as usize].parent;
                    depth += 1;
                }
            }
            let vid = e.volume_id as usize;
            if let Some(v) = self.volumes.get_mut(vid) {
                v.entry_count = v.entry_count.saturating_add(1);
            }
        }
        for (i, e) in self.entries.iter_mut().enumerate() {
            if e.is_dir && e.size == 0 {
                e.size = dir_sizes[i];
            }
        }
        drop(dir_sizes);

        // 2. Sort permutation by ASCII-lowercased basename so adjacent 32-entry blocks share trigrams.
        let mut order: Vec<u32> = (0..n as u32).collect();
        let entries_ref = &self.entries;
        order.par_sort_unstable_by(|&a, &b| {
            cmp_ascii_lower(
                entries_ref[a as usize].name.as_bytes(),
                entries_ref[b as usize].name.as_bytes(),
            )
            .then_with(|| a.cmp(&b))
        });

        // Build inverse mapping old_idx -> new_idx so parent pointers stay valid after sort.
        let mut old_to_new = vec![0u32; n];
        for (new_idx, &old_idx) in order.iter().enumerate() {
            old_to_new[old_idx as usize] = new_idx as u32;
        }

        // 3. Intern extensions (0 = none/dir) & build contiguous name slab, records, cold meta, blocks.
        let mut ext_map: HashMap<String, u16> = HashMap::with_capacity(1024);
        let mut ext_list: Vec<String> = vec![String::new()]; // id 0 = empty

        let total_name_bytes: usize = self.entries.iter().map(|e| e.name.len()).sum();
        if total_name_bytes > u32::MAX as usize {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "total filename bytes exceed 4 GiB slab limit",
            ));
        }

        let block_count = n.div_ceil(BLOCK_SIZE);
        let mut blocks = vec![BlockFilter::empty(); block_count];
        let mut records = Vec::with_capacity(n);
        let mut metas = Vec::with_capacity(n);
        let mut names = Vec::with_capacity(total_name_bytes);

        for (new_idx, &old_idx) in order.iter().enumerate() {
            let e = &self.entries[old_idx as usize];
            let new_parent = if e.parent == ROOT_PARENT || (e.parent as usize) >= n {
                ROOT_PARENT
            } else {
                old_to_new[e.parent as usize]
            };

            let ext_id = match extract_extension(&e.name, e.is_dir) {
                Some(ext) => {
                    if let Some(&id) = ext_map.get(&ext) {
                        id
                    } else if ext_list.len() < u16::MAX as usize {
                        let id = ext_list.len() as u16;
                        ext_list.push(ext.clone());
                        ext_map.insert(ext, id);
                        id
                    } else {
                        0
                    }
                }
                None => 0,
            };

            let name_bytes = e.name.as_bytes();
            let name_off = names.len() as u32;
            let name_len = name_bytes.len().min(u16::MAX as usize) as u16;
            names.extend_from_slice(&name_bytes[..name_len as usize]);

            let mut flags = (e.volume_id as u32) << VOLUME_SHIFT;
            if e.is_dir {
                flags |= FLAG_DIR;
            }
            if !e.name.is_ascii() {
                flags |= FLAG_NON_ASCII;
            }
            if e.is_hidden {
                flags |= FLAG_HIDDEN;
            }
            if e.is_system {
                flags |= FLAG_SYSTEM;
            }

            if e.name.is_ascii() {
                blocks[new_idx / BLOCK_SIZE].insert_name_bytes(&name_bytes[..name_len as usize]);
            } else {
                let folded = fold_unicode_lower(&e.name);
                blocks[new_idx / BLOCK_SIZE].insert_name_bytes(folded.as_bytes());
            }

            records.push(EntryRecord {
                parent: new_parent,
                name_off,
                name_len,
                ext_id,
                flags,
            });
            metas.push(ColdMeta {
                size: e.size,
                mtime_secs: e.mtime_secs,
            });
        }

        // Release raw entries before writing to keep peak RAM low.
        drop(order);
        drop(old_to_new);
        drop(ext_map);
        self.entries.clear();
        self.entries.shrink_to_fit();

        // 4. Pack extension table.
        let ext_count = ext_list.len() as u32;
        let mut ext_offsets = Vec::with_capacity(ext_list.len() + 1);
        let mut ext_bytes = Vec::new();
        for ext in &ext_list {
            ext_offsets.push(ext_bytes.len() as u32);
            ext_bytes.extend_from_slice(ext.as_bytes());
        }
        ext_offsets.push(ext_bytes.len() as u32);

        // 5. Compute 64-byte-aligned section offsets.
        let mut cursor = align_up(std::mem::size_of::<Header>(), SECTION_ALIGN);
        let volumes_offset = cursor as u64;
        cursor = align_up(
            cursor + self.volumes.len() * std::mem::size_of::<VolumeMeta>(),
            SECTION_ALIGN,
        );

        let ext_offsets_offset = cursor as u64;
        cursor = align_up(
            cursor + ext_offsets.len() * std::mem::size_of::<u32>(),
            SECTION_ALIGN,
        );

        let ext_bytes_offset = cursor as u64;
        let ext_bytes_len = ext_bytes.len() as u64;
        cursor = align_up(cursor + ext_bytes.len(), SECTION_ALIGN);

        let blocks_offset = cursor as u64;
        cursor = align_up(
            cursor + blocks.len() * std::mem::size_of::<BlockFilter>(),
            SECTION_ALIGN,
        );

        let entries_offset = cursor as u64;
        cursor = align_up(
            cursor + records.len() * std::mem::size_of::<EntryRecord>(),
            SECTION_ALIGN,
        );

        let names_offset = cursor as u64;
        let names_len = names.len() as u64;
        cursor = align_up(cursor + names.len(), SECTION_ALIGN);

        let meta_offset = cursor as u64;
        let final_size = align_up(
            cursor + metas.len() * std::mem::size_of::<ColdMeta>(),
            SECTION_ALIGN,
        );

        let build_unix_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);

        let header = Header {
            magic: INDEX_MAGIC,
            version: INDEX_VERSION,
            flags: 0,
            entry_count: n as u32,
            block_count: block_count as u32,
            volume_count: self.volumes.len() as u32,
            ext_count,
            build_unix_secs,
            volumes_offset,
            ext_offsets_offset,
            ext_bytes_offset,
            ext_bytes_len,
            blocks_offset,
            entries_offset,
            names_offset,
            names_len,
            meta_offset,
            reserved: [0; 2],
        };

        // 6. Atomic write to temp file in same directory, then rename.
        if let Some(parent) = target_path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        let tmp_path = target_path.with_extension("idx.tmp");
        {
            let file = File::create(&tmp_path)?;
            let mut w = BufWriter::with_capacity(4 * 1024 * 1024, file);
            let mut written = 0usize;

            write_pod(&mut w, &header, &mut written)?;
            pad_to(&mut w, volumes_offset as usize, &mut written)?;
            write_slice_pod(&mut w, &self.volumes, &mut written)?;

            pad_to(&mut w, ext_offsets_offset as usize, &mut written)?;
            write_slice_pod(&mut w, &ext_offsets, &mut written)?;

            pad_to(&mut w, ext_bytes_offset as usize, &mut written)?;
            w.write_all(&ext_bytes)?;
            written += ext_bytes.len();

            pad_to(&mut w, blocks_offset as usize, &mut written)?;
            write_slice_pod(&mut w, &blocks, &mut written)?;

            pad_to(&mut w, entries_offset as usize, &mut written)?;
            write_slice_pod(&mut w, &records, &mut written)?;

            pad_to(&mut w, names_offset as usize, &mut written)?;
            w.write_all(&names)?;
            written += names.len();

            pad_to(&mut w, meta_offset as usize, &mut written)?;
            write_slice_pod(&mut w, &metas, &mut written)?;

            pad_to(&mut w, final_size, &mut written)?;
            w.flush()?;
        }

        // Swap safely via `.idx.old` so a failed rename never deletes the previous index.
        let old_path = target_path.with_extension("idx.old");
        if old_path.exists() {
            let _ = std::fs::remove_file(&old_path);
        }
        let had_target = target_path.exists();
        if had_target && let Err(e) = std::fs::rename(target_path, &old_path) {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(e);
        }
        if let Err(e) = std::fs::rename(&tmp_path, target_path) {
            if had_target && old_path.exists() {
                let _ = std::fs::rename(&old_path, target_path);
            }
            let _ = std::fs::remove_file(&tmp_path);
            return Err(e);
        }
        if old_path.exists() {
            let _ = std::fs::remove_file(&old_path);
        }

        Ok(BuildSummary {
            entry_count: n as u32,
            block_count: block_count as u32,
            ext_count,
            file_bytes: final_size as u64,
        })
    }
}

impl Default for IndexBuilder {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone, Copy, Debug)]
pub struct BuildSummary {
    pub entry_count: u32,
    pub block_count: u32,
    pub ext_count: u32,
    pub file_bytes: u64,
}

#[inline]
fn cmp_ascii_lower(a: &[u8], b: &[u8]) -> std::cmp::Ordering {
    let min_len = a.len().min(b.len());
    for i in 0..min_len {
        let ca = ascii_lower_byte(a[i]);
        let cb = ascii_lower_byte(b[i]);
        if ca != cb {
            return ca.cmp(&cb);
        }
    }
    a.len().cmp(&b.len())
}

fn pad_to<W: Write>(w: &mut W, target: usize, written: &mut usize) -> io::Result<()> {
    debug_assert!(target >= *written);
    let pad = target - *written;
    if pad > 0 {
        const ZEROS: [u8; 64] = [0u8; 64];
        let mut rem = pad;
        while rem > 0 {
            let chunk = rem.min(ZEROS.len());
            w.write_all(&ZEROS[..chunk])?;
            rem -= chunk;
        }
        *written = target;
    }
    Ok(())
}

fn write_pod<W: Write, T: Copy>(w: &mut W, val: &T, written: &mut usize) -> io::Result<()> {
    let size = std::mem::size_of::<T>();
    // SAFETY: `T` is a plain `#[repr(C)]` POD struct with no references or drop glue;
    // reading its initialized bytes for serialization is sound.
    let bytes = unsafe { std::slice::from_raw_parts((val as *const T).cast::<u8>(), size) };
    w.write_all(bytes)?;
    *written += size;
    Ok(())
}

fn write_slice_pod<W: Write, T: Copy>(
    w: &mut W,
    slice: &[T],
    written: &mut usize,
) -> io::Result<()> {
    if slice.is_empty() {
        return Ok(());
    }
    let size = std::mem::size_of_val(slice);
    // SAFETY: `slice` holds initialized `#[repr(C)]` POD records contiguous in memory.
    let bytes = unsafe { std::slice::from_raw_parts(slice.as_ptr().cast::<u8>(), size) };
    w.write_all(bytes)?;
    *written += size;
    Ok(())
}
