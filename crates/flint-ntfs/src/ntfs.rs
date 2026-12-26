//! Direct Win32 NTFS MFT enumeration (`FSCTL_ENUM_USN_DATA`) and live USN Journal monitoring
//! (`FSCTL_READ_USN_JOURNAL`). Requires Administrator privileges or `flint-svc`.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::io;
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::ptr::{null, null_mut};

use flint_core::format::ROOT_PARENT;
use flint_core::{RawEntry, VolumeMeta};
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_HANDLE_EOF, GENERIC_READ, GetLastError, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_SYSTEM,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_ID_DESCRIPTOR, FILE_ID_DESCRIPTOR_0, FILE_SHARE_DELETE,
    FILE_SHARE_READ, FILE_SHARE_WRITE, FileIdType, GetDriveTypeW, GetFinalPathNameByHandleW,
    GetLogicalDrives, GetVolumeInformationW, OPEN_EXISTING, OpenFileById,
};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Ioctl::{
    FSCTL_ENUM_USN_DATA, FSCTL_QUERY_USN_JOURNAL, FSCTL_READ_USN_JOURNAL, MFT_ENUM_DATA_V0,
    READ_USN_JOURNAL_DATA_V0, USN_JOURNAL_DATA_V0, USN_REASON_CLOSE, USN_REASON_FILE_CREATE,
    USN_REASON_FILE_DELETE, USN_REASON_RENAME_NEW_NAME, USN_REASON_RENAME_OLD_NAME, USN_RECORD_V2,
};

use crate::filetime_to_unix_secs;

const DRIVE_FIXED: u32 = 3;
/// NTFS Root Directory always has MFT record number 5.
const NTFS_ROOT_FRN: u64 = 5;
const FRN_MASK: u64 = 0x0000_FFFF_FFFF_FFFF;

pub struct ScannedNtfsVolume {
    pub meta: VolumeMeta,
    pub entries: Vec<RawEntry>,
}

/// Returns all fixed local NTFS drive letters (e.g. `['C', 'D', 'E']`).
pub fn list_fixed_ntfs_drives() -> Vec<char> {
    let mut drives = Vec::new();
    // SAFETY: `GetLogicalDrives` takes no pointers and returns a 26-bit drive mask.
    let mask = unsafe { GetLogicalDrives() };
    for bit in 0..26u32 {
        if (mask & (1 << bit)) == 0 {
            continue;
        }
        let letter = (b'A' + bit as u8) as char;
        let root_w = to_wide_null(&format!("{letter}:\\"));
        // SAFETY: `root_w` is NUL-terminated UTF-16.
        let dtype = unsafe { GetDriveTypeW(root_w.as_ptr()) };
        if dtype != DRIVE_FIXED {
            continue;
        }
        let mut fs_name = [0u16; 32];
        // SAFETY: Output buffer length matches `fs_name.len()`.
        let ok = unsafe {
            GetVolumeInformationW(
                root_w.as_ptr(),
                null_mut(),
                0,
                null_mut(),
                null_mut(),
                null_mut(),
                fs_name.as_mut_ptr(),
                fs_name.len() as u32,
            )
        };
        if ok != 0 {
            let end = fs_name
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(fs_name.len());
            let fs = String::from_utf16_lossy(&fs_name[..end]);
            if fs.eq_ignore_ascii_case("NTFS") {
                drives.push(letter);
            }
        }
    }
    drives
}

pub(crate) struct OwnedHandle(pub(crate) HANDLE);
// SAFETY: Win32 file/volume handles are process-global kernel handles safe to move across threads.
unsafe impl Send for OwnedHandle {}
impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
            // SAFETY: Valid Win32 handle owned exclusively by this guard.
            unsafe { CloseHandle(self.0) };
        }
    }
}

fn open_volume_handle(drive: char) -> io::Result<OwnedHandle> {
    let path = to_wide_null(&format!(r"\\.\{drive}:"));
    // SAFETY: `path` is a NUL-terminated UTF-16 volume device path opened read-only.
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
    Ok(OwnedHandle(h))
}

/// Rapidly enumerates every file and folder on an NTFS volume via `FSCTL_ENUM_USN_DATA`
/// using a 4 MiB transfer buffer to minimize kernel transitions.
pub fn scan_ntfs_volume(drive: char) -> io::Result<ScannedNtfsVolume> {
    let handle = open_volume_handle(drive)?;

    // 1. Query USN journal metadata so we know `MaxUsn` and `UsnJournalID` for live tracking.
    let mut journal = USN_JOURNAL_DATA_V0 {
        UsnJournalID: 0,
        FirstUsn: 0,
        NextUsn: 0,
        LowestValidUsn: 0,
        MaxUsn: 0,
        MaximumSize: 0,
        AllocationDelta: 0,
    };
    let mut bytes_returned = 0u32;
    // SAFETY: `journal` is a valid mutable struct matching `FSCTL_QUERY_USN_JOURNAL`.
    let q_ok = unsafe {
        DeviceIoControl(
            handle.0,
            FSCTL_QUERY_USN_JOURNAL,
            null(),
            0,
            (&mut journal as *mut USN_JOURNAL_DATA_V0).cast(),
            size_of::<USN_JOURNAL_DATA_V0>() as u32,
            &mut bytes_returned,
            null_mut(),
        )
    };
    let high_usn = if q_ok != 0 { journal.NextUsn } else { i64::MAX };

    // 2. Enumerate all MFT entries in 4 MiB chunks.
    struct TempNode {
        frn: u64,
        parent_frn: u64,
        name: String,
        is_dir: bool,
        is_hidden: bool,
        is_system: bool,
        mtime_secs: i64,
    }

    let mut nodes: Vec<TempNode> = Vec::with_capacity(262_144);
    let mut utf16_scratch: Vec<u16> = Vec::with_capacity(256);
    let mut med = MFT_ENUM_DATA_V0 {
        StartFileReferenceNumber: 0,
        LowUsn: 0,
        HighUsn: high_usn,
    };
    let mut buf = vec![0u8; 4 * 1024 * 1024];

    loop {
        bytes_returned = 0;
        // SAFETY: `med` and `buf` are valid for the duration of `DeviceIoControl`.
        let ok = unsafe {
            DeviceIoControl(
                handle.0,
                FSCTL_ENUM_USN_DATA,
                (&med as *const MFT_ENUM_DATA_V0).cast(),
                size_of::<MFT_ENUM_DATA_V0>() as u32,
                buf.as_mut_ptr().cast(),
                buf.len() as u32,
                &mut bytes_returned,
                null_mut(),
            )
        };
        if ok == 0 {
            let err = unsafe { GetLastError() };
            if err == ERROR_HANDLE_EOF {
                break;
            }
            return Err(io::Error::from_raw_os_error(err as i32));
        }

        let total = bytes_returned as usize;
        if total <= 8 {
            break;
        }

        // First 8 bytes of output buffer contain the next StartFileReferenceNumber.
        med.StartFileReferenceNumber = u64::from_le_bytes(buf[0..8].try_into().unwrap());

        let mut offset = 8usize;
        while offset + size_of::<USN_RECORD_V2>() <= total {
            // SAFETY: Bounds verified above; unaligned read avoids any alignment UB.
            let rec: USN_RECORD_V2 =
                unsafe { std::ptr::read_unaligned(buf.as_ptr().add(offset).cast()) };
            if rec.RecordLength == 0 {
                break;
            }
            let rec_end = offset.saturating_add(rec.RecordLength as usize);
            if rec_end > total {
                break;
            }

            if rec.MajorVersion == 2 {
                let name_start = offset + rec.FileNameOffset as usize;
                let name_byte_len = rec.FileNameLength as usize;
                if name_start + name_byte_len <= rec_end && name_byte_len >= 2 {
                    let utf16_len = name_byte_len / 2;
                    utf16_scratch.clear();
                    for chunk in buf[name_start..name_start + utf16_len * 2].chunks_exact(2) {
                        utf16_scratch.push(u16::from_le_bytes([chunk[0], chunk[1]]));
                    }
                    let name = String::from_utf16_lossy(&utf16_scratch);
                    let attrs = rec.FileAttributes;
                    nodes.push(TempNode {
                        frn: rec.FileReferenceNumber & FRN_MASK,
                        parent_frn: rec.ParentFileReferenceNumber & FRN_MASK,
                        name,
                        is_dir: (attrs & FILE_ATTRIBUTE_DIRECTORY) != 0,
                        is_hidden: (attrs & FILE_ATTRIBUTE_HIDDEN) != 0,
                        is_system: (attrs & FILE_ATTRIBUTE_SYSTEM) != 0,
                        mtime_secs: filetime_to_unix_secs(rec.TimeStamp as u64),
                    });
                }
            }
            offset = rec_end;
        }
    }
    drop(buf);
    drop(utf16_scratch);

    // 3. Resolve FRN -> dense u32 entry index and move strings without cloning (halves peak RAM).
    let mut frn_to_idx: HashMap<u64, u32> = HashMap::with_capacity(nodes.len() + 1);
    let mut parent_frns: Vec<u64> = Vec::with_capacity(nodes.len() + 1);
    let mut entries: Vec<RawEntry> = Vec::with_capacity(nodes.len() + 1);

    // Entry 0 is the volume root (e.g. "C:") mapped to NTFS_ROOT_FRN (5).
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

    for node in nodes {
        if node.frn == NTFS_ROOT_FRN {
            continue;
        }
        let idx = entries.len() as u32;
        frn_to_idx.insert(node.frn, idx);
        parent_frns.push(node.parent_frn);
        entries.push(RawEntry {
            parent: ROOT_PARENT,
            name: node.name,
            volume_id: 0,
            is_dir: node.is_dir,
            is_hidden: node.is_hidden,
            is_system: node.is_system,
            size: 0,
            mtime_secs: node.mtime_secs,
        });
    }

    // Second pass: wire parent pointers using `frn_to_idx`.
    for i in 1..entries.len() {
        if let Some(&parent_idx) = frn_to_idx.get(&parent_frns[i]) {
            entries[i].parent = parent_idx;
        } else {
            entries[i].parent = 0;
        }
    }

    let mut meta = VolumeMeta::new(&root_name, drive as u8, true);
    meta.usn_journal_id = journal.UsnJournalID;
    meta.next_usn = journal.NextUsn;

    Ok(ScannedNtfsVolume { meta, entries })
}

/// Real-time NTFS USN change event emitted by `UsnReader`.
#[derive(Clone, Debug)]
pub struct UsnEvent {
    pub drive: char,
    pub frn: u64,
    pub parent_frn: u64,
    pub name: String,
    /// Full Windows path resolved on demand via `OpenFileById` + `GetFinalPathNameByHandleW`
    /// (zero permanent FRN-map RAM!).
    pub full_path: Option<String>,
    pub size: u64,
    pub is_dir: bool,
    pub created: bool,
    pub deleted: bool,
    pub renamed_new: bool,
    pub mtime_secs: i64,
}

/// Lightweight incremental USN Journal reader for live background delta updates.
/// Keeps only a 64 KiB buffer per volume — zero FRN hash tables in RAM!
pub struct UsnReader {
    drive: char,
    handle: OwnedHandle,
    journal_id: u64,
    next_usn: i64,
    buf: Vec<u8>,
}

impl UsnReader {
    pub fn open(drive: char, journal_id: u64, start_usn: i64) -> io::Result<Self> {
        let handle = open_volume_handle(drive)?;
        Ok(Self {
            drive,
            handle,
            journal_id,
            next_usn: start_usn,
            buf: vec![0u8; 64 * 1024], // Only 64 KiB buffer!
        })
    }

    /// Opens a live USN reader starting at the volume's current `NextUsn` tail.
    pub fn open_live(drive: char) -> io::Result<Self> {
        let handle = open_volume_handle(drive)?;
        let mut journal = USN_JOURNAL_DATA_V0 {
            UsnJournalID: 0,
            FirstUsn: 0,
            NextUsn: 0,
            LowestValidUsn: 0,
            MaxUsn: 0,
            MaximumSize: 0,
            AllocationDelta: 0,
        };
        let mut bytes_returned = 0u32;
        let ok = unsafe {
            DeviceIoControl(
                handle.0,
                FSCTL_QUERY_USN_JOURNAL,
                null(),
                0,
                (&mut journal as *mut USN_JOURNAL_DATA_V0).cast(),
                size_of::<USN_JOURNAL_DATA_V0>() as u32,
                &mut bytes_returned,
                null_mut(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            drive,
            handle,
            journal_id: journal.UsnJournalID,
            next_usn: journal.NextUsn,
            buf: vec![0u8; 64 * 1024],
        })
    }

    /// Resolves an NTFS 48-bit File Reference Number to its live Windows path (e.g. `E:\a\b.txt`)
    /// using `OpenFileById` + `GetFinalPathNameByHandleW` with zero in-memory FRN map.
    pub fn resolve_frn_path(&self, frn: u64) -> Option<String> {
        let desc = FILE_ID_DESCRIPTOR {
            dwSize: size_of::<FILE_ID_DESCRIPTOR>() as u32,
            Type: FileIdType,
            Anonymous: FILE_ID_DESCRIPTOR_0 { FileId: frn as i64 },
        };
        // SAFETY: `self.handle.0` is an open volume handle and `desc` is properly initialized.
        let fh = unsafe {
            OpenFileById(
                self.handle.0,
                &desc,
                0, // metadata-only access (no read/write lock conflict!)
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                null(),
                FILE_FLAG_BACKUP_SEMANTICS,
            )
        };
        if fh == INVALID_HANDLE_VALUE || fh.is_null() {
            return None;
        }
        let fh = OwnedHandle(fh);
        let mut path_buf = [0u16; 1024];
        // SAFETY: `fh.0` is a valid file handle; buffer length matches `path_buf.len()`.
        let len = unsafe {
            GetFinalPathNameByHandleW(fh.0, path_buf.as_mut_ptr(), path_buf.len() as u32, 0)
        };
        if len == 0 || len as usize >= path_buf.len() {
            return None;
        }
        let raw = String::from_utf16_lossy(&path_buf[..len as usize]);
        Some(raw.strip_prefix(r"\\?\").unwrap_or(&raw).to_owned())
    }

    /// Reads any new USN events since the previous poll without blocking.
    pub fn poll_events(&mut self) -> io::Result<Vec<UsnEvent>> {
        let rujd = READ_USN_JOURNAL_DATA_V0 {
            StartUsn: self.next_usn,
            ReasonMask: USN_REASON_FILE_CREATE
                | USN_REASON_FILE_DELETE
                | USN_REASON_RENAME_NEW_NAME
                | USN_REASON_RENAME_OLD_NAME
                | USN_REASON_CLOSE,
            ReturnOnlyOnClose: 0,
            Timeout: 0,
            BytesToWaitFor: 0,
            UsnJournalID: self.journal_id,
        };
        let mut bytes_returned = 0u32;
        // SAFETY: `rujd` and `self.buf` are valid for the duration of `DeviceIoControl`.
        let ok = unsafe {
            DeviceIoControl(
                self.handle.0,
                FSCTL_READ_USN_JOURNAL,
                (&rujd as *const READ_USN_JOURNAL_DATA_V0).cast(),
                size_of::<READ_USN_JOURNAL_DATA_V0>() as u32,
                self.buf.as_mut_ptr().cast(),
                self.buf.len() as u32,
                &mut bytes_returned,
                null_mut(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        let total = bytes_returned as usize;
        if total <= 8 {
            return Ok(Vec::new());
        }
        self.next_usn = i64::from_le_bytes(self.buf[0..8].try_into().unwrap());

        let mut events = Vec::new();
        let mut offset = 8usize;
        while offset + size_of::<USN_RECORD_V2>() <= total {
            let rec: USN_RECORD_V2 =
                unsafe { std::ptr::read_unaligned(self.buf.as_ptr().add(offset).cast()) };
            if rec.RecordLength == 0 {
                break;
            }
            let rec_end = offset.saturating_add(rec.RecordLength as usize);
            if rec_end > total {
                break;
            }
            if rec.MajorVersion == 2 {
                let ns = offset + rec.FileNameOffset as usize;
                let nl = rec.FileNameLength as usize;
                if ns + nl <= rec_end && nl >= 2 {
                    let mut utf16 = Vec::with_capacity(nl / 2);
                    for c in self.buf[ns..ns + (nl / 2) * 2].chunks_exact(2) {
                        utf16.push(u16::from_le_bytes([c[0], c[1]]));
                    }
                    let name = String::from_utf16_lossy(&utf16);
                    let reason = rec.Reason;
                    // Keep FULL 64-bit NTFS File Reference Numbers (48-bit record + 16-bit sequence)
                    // because `OpenFileById` validates the sequence number!
                    let frn = rec.FileReferenceNumber;
                    let parent_frn = rec.ParentFileReferenceNumber;
                    let deleted = (reason & USN_REASON_FILE_DELETE) != 0;
                    let created = (reason & USN_REASON_FILE_CREATE) != 0;
                    let renamed_new = (reason & USN_REASON_RENAME_NEW_NAME) != 0;

                    // Resolve full path with zero RAM overhead:
                    // - For created/renamed files: resolve `frn` directly (fallback `parent_frn\name`).
                    // - For deleted files: resolve `parent_frn` and join `name`!
                    let full_path = if deleted {
                        self.resolve_frn_path(parent_frn)
                            .map(|p| format!("{p}\\{name}"))
                    } else if created || renamed_new {
                        self.resolve_frn_path(frn).or_else(|| {
                            self.resolve_frn_path(parent_frn)
                                .map(|p| format!("{p}\\{name}"))
                        })
                    } else {
                        None
                    };

                    let size = if !deleted {
                        full_path
                            .as_deref()
                            .and_then(|p| std::fs::metadata(p).ok())
                            .map(|m| m.len())
                            .unwrap_or(0)
                    } else {
                        0
                    };

                    if created || deleted || renamed_new {
                        events.push(UsnEvent {
                            drive: self.drive,
                            frn,
                            parent_frn,
                            name,
                            full_path,
                            size,
                            is_dir: (rec.FileAttributes & FILE_ATTRIBUTE_DIRECTORY) != 0,
                            created,
                            deleted,
                            renamed_new,
                            mtime_secs: filetime_to_unix_secs(rec.TimeStamp as u64),
                        });
                    }
                }
            }
            offset = rec_end;
        }
        Ok(events)
    }
}

pub(crate) fn to_wide_null(s: &str) -> Vec<u16> {
    OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}
