//! Direct read-only raw NTFS `$MFT` parser.
//!
//! Unlike `FSCTL_ENUM_USN_DATA` (which leaves file size and LastWriteTime at 0),
//! streaming `$MFT` extents directly yields **real file sizes** AND **real modification
//! timestamps** for millions of files in a single sequential pass, enabling instant
//! `size:>10mb`, `dm:today`, real bottom-up folder sizes, and zero per-row `stat()` calls.

use std::collections::HashMap;
use std::io;
use std::mem::size_of;
use std::ptr::{null, null_mut};

use flint_core::format::ROOT_PARENT;
use flint_core::{RawEntry, VolumeMeta};
use windows_sys::Win32::Foundation::{GENERIC_READ, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_SYSTEM,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING, ReadFile,
    SetFilePointerEx,
};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Ioctl::{
    FSCTL_GET_NTFS_VOLUME_DATA, FSCTL_QUERY_USN_JOURNAL, NTFS_VOLUME_DATA_BUFFER,
    USN_JOURNAL_DATA_V0,
};

use crate::filetime_to_unix_secs;
use crate::ntfs::{OwnedHandle, ScannedNtfsVolume, to_wide_null};

const NTFS_ROOT_FRN: u64 = 5;
const FRN_MASK: u64 = 0x0000_FFFF_FFFF_FFFF;

const ATTR_STANDARD_INFORMATION: u32 = 0x10;
const ATTR_FILE_NAME: u32 = 0x30;
const ATTR_DATA: u32 = 0x80;
const ATTR_END: u32 = 0xFFFF_FFFF;

const FILE_RECORD_IN_USE: u16 = 0x0001;
const FILE_RECORD_IS_DIR: u16 = 0x0002;
const FILENAME_NAMESPACE_DOS: u8 = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DataRun {
    pub lcn: u64,
    pub clusters: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedMftRecord {
    pub parent_frn: u64,
    pub name: String,
    pub is_dir: bool,
    pub is_hidden: bool,
    pub is_system: bool,
    pub size: u64,
    pub mtime_secs: i64,
}

/// Scans an NTFS volume by reading its `$MFT` directly for full size + timestamp fidelity.
pub fn scan_raw_mft_volume(drive: char) -> io::Result<ScannedNtfsVolume> {
    let path = to_wide_null(&format!(r"\\.\{drive}:"));
    let h = unsafe {
        CreateFileW(
            path.as_ptr(),
            GENERIC_READ,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            null(),
            OPEN_EXISTING,
            0,
            null_mut(),
        )
    };
    if h == INVALID_HANDLE_VALUE || h.is_null() {
        return Err(io::Error::last_os_error());
    }
    let handle = OwnedHandle(h);

    // 1. Query NTFS geometry
    let mut vdata: NTFS_VOLUME_DATA_BUFFER = unsafe { std::mem::zeroed() };
    let mut returned = 0u32;
    let ok = unsafe {
        DeviceIoControl(
            handle.0,
            FSCTL_GET_NTFS_VOLUME_DATA,
            null(),
            0,
            (&mut vdata as *mut NTFS_VOLUME_DATA_BUFFER).cast(),
            size_of::<NTFS_VOLUME_DATA_BUFFER>() as u32,
            &mut returned,
            null_mut(),
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }

    let bytes_per_sector = vdata.BytesPerSector as usize;
    let bytes_per_cluster = vdata.BytesPerCluster as u64;
    let record_size = vdata.BytesPerFileRecordSegment as usize;
    let mft_start_lcn = vdata.MftStartLcn as u64;
    let mft_valid_len = vdata.MftValidDataLength as u64;

    if bytes_per_sector == 0
        || bytes_per_cluster == 0
        || record_size < 512
        || !record_size.is_multiple_of(bytes_per_sector)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unsupported NTFS geometry",
        ));
    }

    // 2. Query USN journal metadata so live tracking attaches at the exact tail.
    let mut journal: USN_JOURNAL_DATA_V0 = unsafe { std::mem::zeroed() };
    let mut q_ret = 0u32;
    let q_ok = unsafe {
        DeviceIoControl(
            handle.0,
            FSCTL_QUERY_USN_JOURNAL,
            null(),
            0,
            (&mut journal as *mut USN_JOURNAL_DATA_V0).cast(),
            size_of::<USN_JOURNAL_DATA_V0>() as u32,
            &mut q_ret,
            null_mut(),
        )
    };
    let (journal_id, next_usn) = if q_ok != 0 {
        (journal.UsnJournalID, journal.NextUsn)
    } else {
        (0, 0)
    };

    // 3. Read `$MFT` record 0 (sector-aligned) and decode its non-resident `$DATA` runlist.
    let read0_len = record_size.max(bytes_per_sector);
    let mut rec0 = vec![0u8; read0_len];
    seek_and_read(handle.0, mft_start_lcn * bytes_per_cluster, &mut rec0)?;
    let rec0_slice = &mut rec0[..record_size];
    if !apply_usa_fixup(rec0_slice, bytes_per_sector) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "$MFT record 0 fixup failed",
        ));
    }
    let runs = extract_mft_data_runs(rec0_slice).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "could not decode $MFT data runs",
        )
    })?;

    // 4. Stream through every `$MFT` extent in 4 MiB aligned chunks.
    let est_records = (mft_valid_len / record_size as u64) as usize;
    let mut frn_to_idx: HashMap<u64, u32> = HashMap::with_capacity(est_records.min(2_500_000));
    let mut parent_frns: Vec<u64> = Vec::with_capacity(est_records.min(2_500_000));
    let mut entries: Vec<RawEntry> = Vec::with_capacity(est_records.min(2_500_000));

    let root_name = format!("{drive}:");
    frn_to_idx.insert(NTFS_ROOT_FRN, 0);
    parent_frns.push(NTFS_ROOT_FRN);
    entries.push(RawEntry {
        parent: ROOT_PARENT,
        name: root_name.clone(),
        volume_id: 0,
        is_dir: true,
        is_hidden: false,
        is_system: false,
        size: 0,
        mtime_secs: 0,
    });

    let chunk_cap = ((4 * 1024 * 1024) / record_size) * record_size;
    let mut buf = vec![0u8; chunk_cap];
    let mut cur_frn: u64 = 0;
    let max_records = mft_valid_len / record_size as u64;

    for run in runs {
        if cur_frn >= max_records {
            break;
        }
        let run_bytes = run.clusters.saturating_mul(bytes_per_cluster);
        let mut run_off = 0u64;
        let base_disk_off = run.lcn.saturating_mul(bytes_per_cluster);

        while run_off < run_bytes && cur_frn < max_records {
            let rem = run_bytes - run_off;
            let to_read = (rem.min(chunk_cap as u64) as usize / record_size) * record_size;
            if to_read < record_size {
                break;
            }
            let got = seek_and_read(handle.0, base_disk_off + run_off, &mut buf[..to_read])?;
            let usable = (got / record_size) * record_size;
            if usable == 0 {
                break;
            }

            let mut off = 0usize;
            while off < usable && cur_frn < max_records {
                let frn = cur_frn;
                cur_frn += 1;
                let rec_slice = &mut buf[off..off + record_size];
                off += record_size;

                // Skip internal metafiles ($MFT, $LogFile, etc.) except root directory (5).
                if frn < 16 || frn == NTFS_ROOT_FRN {
                    continue;
                }
                if let Some(parsed) = parse_mft_record(rec_slice, bytes_per_sector) {
                    let idx = entries.len() as u32;
                    frn_to_idx.insert(frn, idx);
                    parent_frns.push(parsed.parent_frn);
                    entries.push(RawEntry {
                        parent: ROOT_PARENT,
                        name: parsed.name,
                        volume_id: 0,
                        is_dir: parsed.is_dir,
                        is_hidden: parsed.is_hidden,
                        is_system: parsed.is_system,
                        size: parsed.size,
                        mtime_secs: parsed.mtime_secs,
                    });
                }
            }
            run_off += usable as u64;
        }
    }

    // 5. Wire parent pointers in one linear pass.
    for i in 1..entries.len() {
        entries[i].parent = frn_to_idx.get(&parent_frns[i]).copied().unwrap_or(0);
    }

    let mut meta = VolumeMeta::new(&root_name, drive as u8, true);
    meta.usn_journal_id = journal_id;
    meta.next_usn = next_usn;

    Ok(ScannedNtfsVolume { meta, entries })
}

fn seek_and_read(
    handle: windows_sys::Win32::Foundation::HANDLE,
    offset: u64,
    dst: &mut [u8],
) -> io::Result<usize> {
    let mut new_pos = 0i64;
    let sok = unsafe {
        SetFilePointerEx(handle, offset as i64, &mut new_pos, 0 /* FILE_BEGIN */)
    };
    if sok == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut total = 0usize;
    while total < dst.len() {
        let mut read = 0u32;
        let ok = unsafe {
            ReadFile(
                handle,
                dst[total..].as_mut_ptr(),
                (dst.len() - total) as u32,
                &mut read,
                null_mut(),
            )
        };
        if ok == 0 {
            if total > 0 {
                break;
            }
            return Err(io::Error::last_os_error());
        }
        if read == 0 {
            break;
        }
        total += read as usize;
    }
    Ok(total)
}

/// Applies the NTFS Update Sequence Array (USA) fixup to the end of each sector.
pub fn apply_usa_fixup(record: &mut [u8], sector_size: usize) -> bool {
    if record.len() < 48 || &record[0..4] != b"FILE" || sector_size < 2 {
        return false;
    }
    let usa_off = u16::from_le_bytes([record[4], record[5]]) as usize;
    let usa_count = u16::from_le_bytes([record[6], record[7]]) as usize;
    if usa_count < 2 || usa_off + usa_count * 2 > record.len() {
        return false;
    }
    let seq = [record[usa_off], record[usa_off + 1]];
    let sectors = (usa_count - 1).min(record.len() / sector_size);
    for s in 0..sectors {
        let end_off = (s + 1) * sector_size - 2;
        if end_off + 2 > record.len() {
            return false;
        }
        if record[end_off] != seq[0] || record[end_off + 1] != seq[1] {
            return false;
        }
        let orig_off = usa_off + 2 + s * 2;
        record[end_off] = record[orig_off];
        record[end_off + 1] = record[orig_off + 1];
    }
    true
}

/// Extracts non-resident `$DATA` runlist from `$MFT` record 0.
pub fn extract_mft_data_runs(record: &[u8]) -> Option<Vec<DataRun>> {
    if record.len() < 48 || &record[0..4] != b"FILE" {
        return None;
    }
    let mut off = u16::from_le_bytes([record[20], record[21]]) as usize;
    while off + 16 <= record.len() {
        let attr_type = u32::from_le_bytes(record[off..off + 4].try_into().ok()?);
        if attr_type == ATTR_END {
            break;
        }
        let attr_len = u32::from_le_bytes(record[off + 4..off + 8].try_into().ok()?) as usize;
        if attr_len < 16 || off + attr_len > record.len() {
            break;
        }
        let non_resident = record[off + 8];
        let name_len = record[off + 9];
        if attr_type == ATTR_DATA && non_resident != 0 && name_len == 0 && off + 34 <= record.len()
        {
            let run_off = u16::from_le_bytes([record[off + 32], record[off + 33]]) as usize;
            if run_off < attr_len {
                return Some(decode_data_runs(&record[off + run_off..off + attr_len]));
            }
        }
        off += attr_len;
    }
    None
}

/// Decodes NTFS variable-length runlist bytes into absolute `(LCN, cluster_count)` extents.
pub fn decode_data_runs(data: &[u8]) -> Vec<DataRun> {
    let mut runs = Vec::new();
    let mut pos = 0usize;
    let mut cur_lcn: i64 = 0;

    while pos < data.len() {
        let header = data[pos];
        pos += 1;
        if header == 0 {
            break;
        }
        let len_size = (header & 0x0F) as usize;
        let off_size = ((header >> 4) & 0x0F) as usize;
        if len_size == 0 || pos + len_size + off_size > data.len() {
            break;
        }

        let mut clusters: u64 = 0;
        for i in 0..len_size {
            clusters |= (data[pos + i] as u64) << (i * 8);
        }
        pos += len_size;

        if off_size == 0 {
            // Sparse extent; skip
            continue;
        }

        let mut delta: i64 = 0;
        for i in 0..off_size {
            delta |= (data[pos + i] as i64) << (i * 8);
        }
        // Sign-extend negative relative LCN offset
        if off_size < 8 && (data[pos + off_size - 1] & 0x80) != 0 {
            delta |= !0i64 << (off_size * 8);
        }
        pos += off_size;

        cur_lcn = cur_lcn.wrapping_add(delta);
        if cur_lcn >= 0 && clusters > 0 {
            runs.push(DataRun {
                lcn: cur_lcn as u64,
                clusters,
            });
        }
    }
    runs
}

/// Parses one in-use NTFS `FILE` record into `(parent_frn, name, flags, real_size, mtime)`.
pub fn parse_mft_record(record: &mut [u8], sector_size: usize) -> Option<ParsedMftRecord> {
    if !apply_usa_fixup(record, sector_size) {
        return None;
    }
    let flags = u16::from_le_bytes([record[22], record[23]]);
    if (flags & FILE_RECORD_IN_USE) == 0 {
        return None;
    }
    let is_dir = (flags & FILE_RECORD_IS_DIR) != 0;

    let mut off = u16::from_le_bytes([record[20], record[21]]) as usize;
    let mut std_mtime_ft: u64 = 0;
    let mut file_attrs: u32 = 0;
    let mut best_name: Option<(u8, u64, String, u64, u64)> = None; // (ns_rank, parent, name, size, mtime)
    let mut data_size: Option<u64> = None;

    while off + 16 <= record.len() {
        let attr_type = u32::from_le_bytes(record[off..off + 4].try_into().ok()?);
        if attr_type == ATTR_END {
            break;
        }
        let attr_len = u32::from_le_bytes(record[off + 4..off + 8].try_into().ok()?) as usize;
        if attr_len < 16 || off + attr_len > record.len() {
            break;
        }
        let non_resident = record[off + 8];
        let name_len = record[off + 9];

        match attr_type {
            ATTR_STANDARD_INFORMATION if non_resident == 0 && attr_len >= 24 => {
                let body_off = u16::from_le_bytes([record[off + 20], record[off + 21]]) as usize;
                let body_len = u32::from_le_bytes([
                    record[off + 16],
                    record[off + 17],
                    record[off + 18],
                    record[off + 19],
                ]) as usize;
                if body_len >= 36 && off + body_off + 36 <= off + attr_len {
                    let b = &record[off + body_off..];
                    std_mtime_ft = u64::from_le_bytes(b[8..16].try_into().unwrap());
                    file_attrs = u32::from_le_bytes(b[32..36].try_into().unwrap());
                }
            }
            ATTR_FILE_NAME if non_resident == 0 && attr_len >= 24 => {
                let body_off = u16::from_le_bytes([record[off + 20], record[off + 21]]) as usize;
                let body_len = u32::from_le_bytes([
                    record[off + 16],
                    record[off + 17],
                    record[off + 18],
                    record[off + 19],
                ]) as usize;
                if body_len >= 66 && off + body_off + body_len <= off + attr_len {
                    let b = &record[off + body_off..off + body_off + body_len];
                    let ns = b[65];
                    let nl = b[64] as usize;
                    let name_bytes_end = 66 + nl * 2;
                    if name_bytes_end <= b.len() && nl > 0 {
                        // Prefer Win32(1) / Win32&DOS(3) / POSIX(0) over DOS 8.3 alias(2)
                        let rank = if ns == FILENAME_NAMESPACE_DOS { 0 } else { 2 };
                        let take = best_name.as_ref().is_none_or(|(r, ..)| rank > *r);
                        if take {
                            let parent_frn =
                                u64::from_le_bytes(b[0..8].try_into().unwrap()) & FRN_MASK;
                            let fn_mtime_ft = u64::from_le_bytes(b[16..24].try_into().unwrap());
                            let fn_size = u64::from_le_bytes(b[48..56].try_into().unwrap());
                            let mut utf16 = Vec::with_capacity(nl);
                            for c in b[66..name_bytes_end].chunks_exact(2) {
                                utf16.push(u16::from_le_bytes([c[0], c[1]]));
                            }
                            let name = String::from_utf16_lossy(&utf16);
                            if name != "." {
                                best_name = Some((rank, parent_frn, name, fn_size, fn_mtime_ft));
                            }
                        }
                    }
                }
            }
            ATTR_DATA if name_len == 0 => {
                if non_resident == 0 && attr_len >= 24 {
                    let content_len = u32::from_le_bytes([
                        record[off + 16],
                        record[off + 17],
                        record[off + 18],
                        record[off + 19],
                    ]) as u64;
                    data_size = Some(content_len);
                } else if non_resident != 0 && attr_len >= 56 {
                    // For non-resident $DATA, DataSize (logical file size) is at offset +48.
                    let start_vcn = u64::from_le_bytes(record[off + 16..off + 24].try_into().ok()?);
                    if start_vcn == 0 {
                        let logical_size =
                            u64::from_le_bytes(record[off + 48..off + 56].try_into().ok()?);
                        data_size = Some(logical_size);
                    }
                }
            }
            _ => {}
        }

        off += attr_len;
    }

    let (_, parent_frn, name, fn_size, fn_mtime_ft) = best_name?;
    let mtime_ft = if std_mtime_ft != 0 {
        std_mtime_ft
    } else {
        fn_mtime_ft
    };
    let size = if is_dir {
        0
    } else {
        data_size.unwrap_or(fn_size)
    };

    Some(ParsedMftRecord {
        parent_frn,
        name,
        is_dir: is_dir || (file_attrs & FILE_ATTRIBUTE_DIRECTORY) != 0,
        is_hidden: (file_attrs & FILE_ATTRIBUTE_HIDDEN) != 0,
        is_system: (file_attrs & FILE_ATTRIBUTE_SYSTEM) != 0,
        size,
        mtime_secs: filetime_to_unix_secs(mtime_ft),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_positive_and_negative_data_runs() {
        // Run 1: header 0x32 -> len_size=2 (0x0100 = 256), off_size=3 (0x010000 = 65536)
        // Run 2: header 0x11 -> len_size=1 (16), off_size=1 (-16 = 0xF0)
        // End: 0x00
        let raw = [0x32, 0x00, 0x01, 0x00, 0x00, 0x01, 0x11, 0x10, 0xF0, 0x00];
        let runs = decode_data_runs(&raw);
        assert_eq!(runs.len(), 2);
        assert_eq!(
            runs[0],
            DataRun {
                lcn: 65536,
                clusters: 256
            }
        );
        assert_eq!(
            runs[1],
            DataRun {
                lcn: 65520,
                clusters: 16
            }
        );
    }

    #[test]
    fn parses_synthetic_mft_record_with_fixup_real_size_and_prefers_win32_name() {
        let mut rec = vec![0u8; 1024];
        rec[0..4].copy_from_slice(b"FILE");
        rec[4..6].copy_from_slice(&48u16.to_le_bytes()); // USA offset
        rec[6..8].copy_from_slice(&3u16.to_le_bytes()); // 1 seq + 2 sectors
        rec[20..22].copy_from_slice(&56u16.to_le_bytes()); // first attr offset
        rec[22..24].copy_from_slice(&FILE_RECORD_IN_USE.to_le_bytes());
        // USA sequence number 0x1234
        rec[48..50].copy_from_slice(&0x1234u16.to_le_bytes());
        rec[50..52].copy_from_slice(&0xAA55u16.to_le_bytes());
        rec[52..54].copy_from_slice(&0xBB66u16.to_le_bytes());
        rec[510..512].copy_from_slice(&0x1234u16.to_le_bytes());
        rec[1022..1024].copy_from_slice(&0x1234u16.to_le_bytes());

        let mut p = 56usize;
        // $STANDARD_INFORMATION (0x10)
        let ft_2026: u64 = 1_767_225_600u64 * 10_000_000 + 116_444_736_000_000_000;
        let si_attr_len = 24 + 48;
        rec[p..p + 4].copy_from_slice(&ATTR_STANDARD_INFORMATION.to_le_bytes());
        rec[p + 4..p + 8].copy_from_slice(&(si_attr_len as u32).to_le_bytes());
        rec[p + 16..p + 20].copy_from_slice(&48u32.to_le_bytes());
        rec[p + 20..p + 22].copy_from_slice(&24u16.to_le_bytes());
        rec[p + 24 + 8..p + 24 + 16].copy_from_slice(&ft_2026.to_le_bytes());
        p += si_attr_len;

        // DOS 8.3 $FILE_NAME (should be ignored in favor of Win32 long name)
        let dos_name: Vec<u16> = "PROGRA~1.TXT".encode_utf16().collect();
        let dos_body_len = 66 + dos_name.len() * 2;
        let dos_attr_len = (24 + dos_body_len + 7) & !7;
        rec[p..p + 4].copy_from_slice(&ATTR_FILE_NAME.to_le_bytes());
        rec[p + 4..p + 8].copy_from_slice(&(dos_attr_len as u32).to_le_bytes());
        rec[p + 16..p + 20].copy_from_slice(&(dos_body_len as u32).to_le_bytes());
        rec[p + 20..p + 22].copy_from_slice(&24u16.to_le_bytes());
        rec[p + 24..p + 32].copy_from_slice(&5u64.to_le_bytes());
        rec[p + 24 + 64] = dos_name.len() as u8;
        rec[p + 24 + 65] = FILENAME_NAMESPACE_DOS;
        for (i, ch) in dos_name.iter().enumerate() {
            rec[p + 24 + 66 + i * 2..p + 24 + 68 + i * 2].copy_from_slice(&ch.to_le_bytes());
        }
        p += dos_attr_len;

        // Win32 $FILE_NAME
        let long_name: Vec<u16> = "program_notes.txt".encode_utf16().collect();
        let fn_body_len = 66 + long_name.len() * 2;
        let fn_attr_len = (24 + fn_body_len + 7) & !7;
        rec[p..p + 4].copy_from_slice(&ATTR_FILE_NAME.to_le_bytes());
        rec[p + 4..p + 8].copy_from_slice(&(fn_attr_len as u32).to_le_bytes());
        rec[p + 16..p + 20].copy_from_slice(&(fn_body_len as u32).to_le_bytes());
        rec[p + 20..p + 22].copy_from_slice(&24u16.to_le_bytes());
        rec[p + 24..p + 32].copy_from_slice(&42u64.to_le_bytes());
        rec[p + 24 + 64] = long_name.len() as u8;
        rec[p + 24 + 65] = 1; // Win32 namespace
        for (i, ch) in long_name.iter().enumerate() {
            rec[p + 24 + 66 + i * 2..p + 24 + 68 + i * 2].copy_from_slice(&ch.to_le_bytes());
        }
        p += fn_attr_len;

        // Non-resident unnamed $DATA (logical size = 12_345_678 bytes)
        let data_attr_len = 64usize;
        rec[p..p + 4].copy_from_slice(&ATTR_DATA.to_le_bytes());
        rec[p + 4..p + 8].copy_from_slice(&(data_attr_len as u32).to_le_bytes());
        rec[p + 8] = 1; // non-resident
        rec[p + 48..p + 56].copy_from_slice(&12_345_678u64.to_le_bytes());
        p += data_attr_len;
        rec[p..p + 4].copy_from_slice(&ATTR_END.to_le_bytes());

        let parsed = parse_mft_record(&mut rec, 512).expect("parse record");
        assert_eq!(parsed.parent_frn, 42);
        assert_eq!(parsed.name, "program_notes.txt");
        assert_eq!(parsed.size, 12_345_678);
        assert_eq!(parsed.mtime_secs, 1_767_225_600);
        assert!(!parsed.is_dir);
        // Verify USA fixup restored original sector-end bytes
        assert_eq!(&rec[510..512], &0xAA55u16.to_le_bytes());
        assert_eq!(&rec[1022..1024], &0xBB66u16.to_le_bytes());
    }
}
