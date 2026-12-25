//! High-speed parallel Win32 directory walker using `FindFirstFileExW` with
//! `FindExInfoBasic` + `FIND_FIRST_EX_LARGE_FETCH`.
//! Used for non-NTFS volumes, explicit subdirectories, or non-elevated runs.

use std::io;
use std::path::{Path, PathBuf};
use std::ptr::null;
use std::sync::Mutex;

use flint_core::format::ROOT_PARENT;
use flint_core::{RawEntry, VolumeMeta};
use rayon::prelude::*;
use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_REPARSE_POINT,
    FILE_ATTRIBUTE_SYSTEM, FIND_FIRST_EX_LARGE_FETCH, FindClose, FindExInfoBasic,
    FindExSearchNameMatch, FindFirstFileExW, FindNextFileW, WIN32_FIND_DATAW,
};

use crate::filetime_to_unix_secs;
use crate::ntfs::{ScannedNtfsVolume, to_wide_null};

pub fn scan_directory_tree(root: &Path, drive_letter: u8) -> io::Result<ScannedNtfsVolume> {
    let root_clean = root
        .to_string_lossy()
        .trim_end_matches(['\\', '/'])
        .to_owned();

    let entries = Mutex::new(Vec::<RawEntry>::with_capacity(65_536));
    {
        let mut guard = entries.lock().unwrap();
        guard.push(RawEntry {
            parent: ROOT_PARENT,
            name: root_clean.clone(),
            volume_id: 0,
            is_dir: true,
            is_hidden: false,
            is_system: false,
            size: 0,
            mtime_secs: 0,
        });
    }

    // BFS level-by-level with Rayon parallelism per level (zero recursive stack overflow,
    // full 12-thread utilization, clean parent_idx assignment).
    let mut frontier: Vec<(u32, PathBuf)> = vec![(0, PathBuf::from(&root_clean))];

    while !frontier.is_empty() {
        let batch_results: Vec<Vec<(u32, RawEntry, Option<PathBuf>)>> = frontier
            .par_iter()
            .map(|(parent_idx, dir_path)| read_dir_win32(*parent_idx, dir_path))
            .collect();

        let mut next_frontier = Vec::new();
        let mut guard = entries.lock().unwrap();
        for dir_items in batch_results {
            for (_p, entry, maybe_sub) in dir_items {
                let idx = guard.len() as u32;
                guard.push(entry);
                if let Some(sub_path) = maybe_sub {
                    next_frontier.push((idx, sub_path));
                }
            }
        }
        frontier = next_frontier;
    }

    let entries = entries.into_inner().unwrap();
    let meta = VolumeMeta::new(&root_clean, drive_letter, false);
    Ok(ScannedNtfsVolume { meta, entries })
}

fn read_dir_win32(parent_idx: u32, dir: &Path) -> Vec<(u32, RawEntry, Option<PathBuf>)> {
    let mut pattern = dir.to_string_lossy().into_owned();
    if !pattern.ends_with('\\') {
        pattern.push('\\');
    }
    pattern.push('*');
    let wide = to_wide_null(&pattern);

    let mut data: WIN32_FIND_DATAW = unsafe { std::mem::zeroed() };
    // SAFETY: `wide` is NUL-terminated UTF-16 and `data` is zero-initialized.
    let handle = unsafe {
        FindFirstFileExW(
            wide.as_ptr(),
            FindExInfoBasic,
            (&mut data as *mut WIN32_FIND_DATAW).cast(),
            FindExSearchNameMatch,
            null(),
            FIND_FIRST_EX_LARGE_FETCH,
        )
    };
    if handle == INVALID_HANDLE_VALUE || handle.is_null() {
        return Vec::new();
    }

    let mut out = Vec::with_capacity(32);
    loop {
        let name_end = data
            .cFileName
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(data.cFileName.len());
        let name_slice = &data.cFileName[..name_end];

        // Skip "." and ".."
        let is_dot = (name_slice.len() == 1 && name_slice[0] == b'.' as u16)
            || (name_slice.len() == 2
                && name_slice[0] == b'.' as u16
                && name_slice[1] == b'.' as u16);

        if !is_dot && !name_slice.is_empty() {
            let name = String::from_utf16_lossy(name_slice);
            let attrs = data.dwFileAttributes;
            let is_dir = (attrs & FILE_ATTRIBUTE_DIRECTORY) != 0;
            let is_reparse = (attrs & FILE_ATTRIBUTE_REPARSE_POINT) != 0;
            let size = ((data.nFileSizeHigh as u64) << 32) | (data.nFileSizeLow as u64);
            let ft = ((data.ftLastWriteTime.dwHighDateTime as u64) << 32)
                | (data.ftLastWriteTime.dwLowDateTime as u64);
            let mtime_secs = filetime_to_unix_secs(ft);

            let maybe_sub = if is_dir && !is_reparse {
                Some(dir.join(&name))
            } else {
                None
            };

            out.push((
                parent_idx,
                RawEntry {
                    parent: parent_idx,
                    name,
                    volume_id: 0,
                    is_dir,
                    is_hidden: (attrs & FILE_ATTRIBUTE_HIDDEN) != 0,
                    is_system: (attrs & FILE_ATTRIBUTE_SYSTEM) != 0,
                    size,
                    mtime_secs,
                },
                maybe_sub,
            ));
        }

        // SAFETY: `handle` is valid and `data` is writable.
        let more = unsafe { FindNextFileW(handle, &mut data) };
        if more == 0 {
            break;
        }
    }

    // SAFETY: `handle` came from `FindFirstFileExW`.
    unsafe { FindClose(handle) };
    out
}
