pub mod memory;
pub mod mft;
pub mod ntfs;
pub mod service;
pub mod walker;

use std::ffi::OsStr;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::ptr::{null, null_mut};

use flint_core::IndexBuilder;
use rayon::prelude::*;
use windows_sys::Win32::Foundation::{
    CloseHandle, GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Storage::FileSystem::{CreateFileW, OPEN_EXISTING, ReadFile, WriteFile};

pub const SERVICE_PIPE_NAME: &str = r"\\.\pipe\FlintIndexPipe";

/// Attempts to ask a running elevated `flint-svc` over its local Named Pipe to perform a
/// full NTFS MFT scan into `output_idx`. Returns `None` if the service is not running.
pub fn try_service_scan(output_idx: &Path) -> Option<io::Result<ScanReport>> {
    let pipe_w: Vec<u16> = OsStr::new(SERVICE_PIPE_NAME)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: NUL-terminated UTF-16 local pipe name.
    let h = unsafe {
        CreateFileW(
            pipe_w.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            0,
            null(),
            OPEN_EXISTING,
            0,
            null_mut(),
        )
    };
    if h == INVALID_HANDLE_VALUE || h.is_null() {
        return None;
    }

    let cmd = format!("SCAN {}\n", output_idx.display());
    let mut written = 0u32;
    let wok = unsafe { WriteFile(h, cmd.as_ptr(), cmd.len() as u32, &mut written, null_mut()) };
    if wok == 0 {
        let err = io::Error::last_os_error();
        unsafe { CloseHandle(h) };
        return Some(Err(err));
    }

    let mut resp_buf = [0u8; 512];
    let mut read = 0u32;
    let rok = unsafe {
        ReadFile(
            h,
            resp_buf.as_mut_ptr(),
            resp_buf.len() as u32,
            &mut read,
            null_mut(),
        )
    };
    unsafe { CloseHandle(h) };

    if rok == 0 || read == 0 {
        return Some(Err(io::Error::other("empty response from flint-svc")));
    }

    let line = String::from_utf8_lossy(&resp_buf[..read as usize])
        .trim()
        .to_owned();
    if let Some(rest) = line.strip_prefix("OK ") {
        let mut rep = ScanReport {
            used_ntfs_mft: true,
            entry_count: 0,
            block_count: 0,
            ext_count: 0,
            file_bytes: 0,
            scan_ms: 0,
            build_ms: 0,
        };
        for kv in rest.split_whitespace() {
            if let Some((k, v)) = kv.split_once('=') {
                match k {
                    "entries" => rep.entry_count = v.parse().unwrap_or(0),
                    "blocks" => rep.block_count = v.parse().unwrap_or(0),
                    "exts" => rep.ext_count = v.parse().unwrap_or(0),
                    "bytes" => rep.file_bytes = v.parse().unwrap_or(0),
                    "scan_ms" => rep.scan_ms = v.parse().unwrap_or(0),
                    "build_ms" => rep.build_ms = v.parse().unwrap_or(0),
                    "mft" => rep.used_ntfs_mft = v == "true",
                    _ => {}
                }
            }
        }
        return Some(Ok(rep));
    }
    Some(Err(io::Error::other(line)))
}

/// Opens lightweight 64 KiB `UsnReader`s for every NTFS volume recorded in `flint.idx`.
/// Returns an empty vec silently if the process is not elevated (never fails or crashes).
pub fn open_usn_readers(volumes: &[flint_core::VolumeMeta]) -> Vec<ntfs::UsnReader> {
    let mut readers = Vec::new();
    for v in volumes {
        if v.is_ntfs != 0
            && v.usn_journal_id != 0
            && v.drive_letter.is_ascii_alphabetic()
            && let Ok(r) =
                ntfs::UsnReader::open(v.drive_letter as char, v.usn_journal_id, v.next_usn)
        {
            readers.push(r);
        }
    }
    readers
}

/// Checks if `flint-svc` is currently reachable over `\\.\pipe\FlintIndexPipe`.
pub fn ping_service() -> bool {
    let pipe_w: Vec<u16> = OsStr::new(SERVICE_PIPE_NAME)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let h = unsafe {
        CreateFileW(
            pipe_w.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            0,
            null(),
            OPEN_EXISTING,
            0,
            null_mut(),
        )
    };
    if h == INVALID_HANDLE_VALUE || h.is_null() {
        return false;
    }
    let mut written = 0u32;
    let ok = unsafe { WriteFile(h, b"PING\n".as_ptr(), 5, &mut written, null_mut()) } != 0;
    let mut buf = [0u8; 32];
    let mut read = 0u32;
    let rok = ok && unsafe { ReadFile(h, buf.as_mut_ptr(), 32, &mut read, null_mut()) } != 0;
    unsafe { CloseHandle(h) };
    rok && buf[..read as usize].starts_with(b"PONG")
}

/// Scans all fixed NTFS volumes using MFT enumeration when elevated (or via `flint-svc` if running);
/// if access is denied, falls back cleanly to parallel `FindFirstFileExW` scanning.
pub fn build_index_for_targets(targets: &[String], output_idx: &Path) -> io::Result<ScanReport> {
    if targets.is_empty()
        && let Some(Ok(rep)) = try_service_scan(output_idx)
    {
        return Ok(rep);
    }
    let start = std::time::Instant::now();
    let mut used_ntfs_mft = false;
    let mut builder = IndexBuilder::with_capacity(256_000);

    if targets.is_empty() {
        let drives = ntfs::list_fixed_ntfs_drives();
        let results: Vec<(char, io::Result<ntfs::ScannedNtfsVolume>)> = drives
            .par_iter()
            .map(|&d| {
                // Prefer raw $MFT parsing (real file sizes + real LastWriteTime timestamps);
                // fall back transparently to FSCTL_ENUM_USN_DATA if raw $MFT fails.
                let res = mft::scan_raw_mft_volume(d).or_else(|_| ntfs::scan_ntfs_volume(d));
                (d, res)
            })
            .collect();

        let any_ok = results.iter().any(|(_, r)| r.is_ok());
        if any_ok {
            used_ntfs_mft = true;
            for (drive, res) in results {
                match res {
                    Ok(vol) => append_scanned_volume(&mut builder, vol),
                    Err(e) => {
                        eprintln!(
                            "warning: NTFS scan failed for {drive}: ({e}); falling back to walker"
                        );
                        let root = format!("{drive}:\\");
                        if let Ok(wvol) = walker::scan_directory_tree(Path::new(&root), drive as u8)
                        {
                            append_scanned_volume(&mut builder, wvol);
                        }
                    }
                }
            }
        } else {
            // Standard user without admin rights: scan the drives with fast FindFirstFileExW walker.
            let walked: Vec<io::Result<ntfs::ScannedNtfsVolume>> = drives
                .par_iter()
                .map(|&d| {
                    let root = format!("{d}:\\");
                    walker::scan_directory_tree(Path::new(&root), d as u8)
                })
                .collect();
            for res in walked.into_iter().flatten() {
                append_scanned_volume(&mut builder, res);
            }
        }
    } else {
        // Explicit drive letters (e.g. "C:" or "E:") attempt NTFS MFT first; folder paths use walker.
        let scanned: Vec<(bool, io::Result<ntfs::ScannedNtfsVolume>)> = targets
            .par_iter()
            .map(|t| {
                let trimmed = t.trim().trim_end_matches(['\\', '/']);
                if trimmed.len() == 2 && trimmed.as_bytes()[1] == b':' {
                    let d = trimmed.as_bytes()[0].to_ascii_uppercase() as char;
                    if let Ok(vol) =
                        mft::scan_raw_mft_volume(d).or_else(|_| ntfs::scan_ntfs_volume(d))
                    {
                        return (true, Ok(vol));
                    }
                    let root = format!("{d}:\\");
                    return (
                        false,
                        walker::scan_directory_tree(Path::new(&root), d as u8),
                    );
                }
                let p = Path::new(trimmed);
                let dl = trimmed
                    .as_bytes()
                    .first()
                    .copied()
                    .unwrap_or(b'0')
                    .to_ascii_uppercase();
                (false, walker::scan_directory_tree(p, dl))
            })
            .collect();

        for (is_mft, res) in scanned {
            if is_mft {
                used_ntfs_mft = true;
            }
            if let Ok(vol) = res {
                append_scanned_volume(&mut builder, vol);
            }
        }
    }

    let scan_ms = start.elapsed().as_millis() as u64;
    let build_start = std::time::Instant::now();
    let summary = builder.build_to_file(output_idx)?;
    let build_ms = build_start.elapsed().as_millis() as u64;

    Ok(ScanReport {
        used_ntfs_mft,
        entry_count: summary.entry_count,
        block_count: summary.block_count,
        ext_count: summary.ext_count,
        file_bytes: summary.file_bytes,
        scan_ms,
        build_ms,
    })
}

fn append_scanned_volume(builder: &mut IndexBuilder, vol: ntfs::ScannedNtfsVolume) {
    let base_offset = builder.entries.len() as u32;
    let vol_id = builder.add_volume(vol.meta);
    for mut e in vol.entries {
        e.volume_id = vol_id;
        if e.parent != flint_core::format::ROOT_PARENT {
            e.parent += base_offset;
        }
        builder.entries.push(e);
    }
}

#[derive(Clone, Copy, Debug)]
pub struct ScanReport {
    pub used_ntfs_mft: bool,
    pub entry_count: u32,
    pub block_count: u32,
    pub ext_count: u32,
    pub file_bytes: u64,
    pub scan_ms: u64,
    pub build_ms: u64,
}

/// Returns the current Windows local UTC offset in seconds (e.g. `+10800` for UTC+3).
pub fn local_utc_offset_secs() -> i64 {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::Storage::FileSystem::FileTimeToLocalFileTime;

    const EPOCH_DIFF_100NS: u64 = 116_444_736_000_000_000;
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let u = now_secs
        .saturating_mul(10_000_000)
        .saturating_add(EPOCH_DIFF_100NS);
    let utc = FILETIME {
        dwLowDateTime: (u & 0xFFFF_FFFF) as u32,
        dwHighDateTime: (u >> 32) as u32,
    };
    let mut local = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    if unsafe { FileTimeToLocalFileTime(&utc, &mut local) } == 0 {
        return 0;
    }
    let l = ((local.dwHighDateTime as u64) << 32) | local.dwLowDateTime as u64;
    ((l as i64).saturating_sub(u as i64)) / 10_000_000
}

/// Converts a Windows FILETIME (100-ns intervals since 1601-01-01 UTC) to Unix seconds.
#[inline]
pub const fn filetime_to_unix_secs(ft: u64) -> i64 {
    const EPOCH_DIFF_100NS: i64 = 116_444_736_000_000_000;
    ((ft as i64).saturating_sub(EPOCH_DIFF_100NS)) / 10_000_000
}

#[cfg(test)]
mod tests {
    use super::*;
    use flint_core::{FlintIndex, RawEntry, SearchOptions, VolumeMeta};

    #[test]
    fn types_are_send() {
        fn is_send<T: Send>() {}
        is_send::<RawEntry>();
        is_send::<VolumeMeta>();
    }

    #[test]
    fn filetime_conversion_matches_unix_epoch_and_2026() {
        assert_eq!(filetime_to_unix_secs(116_444_736_000_000_000), 0);
        // 2026-01-01T00:00:00Z = 1_767_225_600 unix secs
        let ft_2026 = (1_767_225_600u64 * 10_000_000) + 116_444_736_000_000_000;
        assert_eq!(filetime_to_unix_secs(ft_2026), 1_767_225_600);
    }

    #[test]
    fn walker_scan_build_and_search_roundtrip() {
        let base = std::env::temp_dir().join(format!("flint_ntfs_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("sub")).unwrap();
        std::fs::write(base.join("alpha.rs"), b"fn main() {}").unwrap();
        std::fs::write(base.join("sub").join("İstanbul.md"), b"# merhaba").unwrap();

        let idx_path = base.join("out.idx");
        let rep = build_index_for_targets(&[base.to_string_lossy().into_owned()], &idx_path)
            .expect("walker build");
        assert!(rep.entry_count >= 4);

        let idx = FlintIndex::open(&idx_path).expect("open built index");
        let r1 = idx
            .search("alpha ext:rs", SearchOptions::default())
            .unwrap();
        assert_eq!(r1.hits.len(), 1);
        assert_eq!(r1.hits[0].size, 12);

        let r2 = idx.search("istanbul", SearchOptions::default()).unwrap();
        assert_eq!(r2.hits.len(), 1);
        assert_eq!(r2.hits[0].name, "İstanbul.md");

        let mem = memory::current_process_memory();
        assert!(mem.private_bytes > 0);

        drop(idx);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn live_usn_journal_resolves_created_file_when_elevated() {
        let Ok(mut reader) = ntfs::UsnReader::open_live('E') else {
            return; // Not elevated or no E: NTFS volume — skip cleanly
        };
        let probe = std::path::PathBuf::from(format!(
            r"E:\Coding\FileSearch\.flint_usn_probe_{}.tmp",
            std::process::id()
        ));
        if std::fs::write(&probe, b"usn-live").is_err() {
            return;
        }
        let mut found_path = None;
        for _ in 0..5 {
            if let Ok(evs) = reader.poll_events() {
                for ev in evs {
                    if let Some(ref p) = ev.full_path
                        && p.eq_ignore_ascii_case(&probe.to_string_lossy())
                    {
                        found_path = Some(p.clone());
                    }
                }
            }
            if found_path.is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(30));
        }
        let _ = std::fs::remove_file(&probe);
        assert!(
            found_path.is_some(),
            "expected live USN Journal + OpenFileById to detect {:?}",
            probe
        );
    }
}
