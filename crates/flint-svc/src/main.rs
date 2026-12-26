//! `flint-svc`: Minimal, read-only privileged NTFS indexing helper (~300 KB, < 4 MB idle RAM).
//!
//! Runs either as a native Windows Service (`StartServiceCtrlDispatcherW`, installed via
//! `fl service install`) or in foreground console mode (`flint-svc --console`).
//!
//! Security boundary:
//! - Zero HTTP/FTP/ETP servers, zero network sockets.
//! - Local Named Pipe (`\\.\pipe\FlintIndexPipe`) with explicit SDDL DACL.
//! - `ImpersonateNamedPipeClient` verifies caller write access on target `.idx` paths (blocks LPE).

use std::ffi::OsStr;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, Ordering};

use flint_ntfs::build_index_for_targets;
use flint_ntfs::memory::trim_working_set;
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_PIPE_CONNECTED, GetLastError, HANDLE, INVALID_HANDLE_VALUE, LocalFree,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::{RevertToSelf, SECURITY_ATTRIBUTES};
use windows_sys::Win32::Storage::FileSystem::{
    FlushFileBuffers, PIPE_ACCESS_DUPLEX, ReadFile, WriteFile,
};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, ImpersonateNamedPipeClient,
    PIPE_READMODE_MESSAGE, PIPE_TYPE_MESSAGE, PIPE_WAIT,
};
use windows_sys::Win32::System::Services::{
    RegisterServiceCtrlHandlerW, SERVICE_ACCEPT_SHUTDOWN, SERVICE_ACCEPT_STOP,
    SERVICE_CONTROL_SHUTDOWN, SERVICE_CONTROL_STOP, SERVICE_RUNNING, SERVICE_START_PENDING,
    SERVICE_STATUS, SERVICE_STATUS_HANDLE, SERVICE_STOP_PENDING, SERVICE_STOPPED,
    SERVICE_TABLE_ENTRYW, SERVICE_WIN32_OWN_PROCESS, SetServiceStatus, StartServiceCtrlDispatcherW,
};

pub const SERVICE_NAME: &str = "FlintIndexService";
pub const PIPE_NAME: &str = r"\\.\pipe\FlintIndexPipe";
// SYSTEM (GA), Builtin Admins (GRGW), Interactive Users (GRGW) — strictly local!
const PIPE_SDDL: &str = "D:(A;;GA;;;SY)(A;;GRGW;;;BA)(A;;GRGW;;;IU)";

static STOP_REQUESTED: AtomicBool = AtomicBool::new(false);
static mut SVC_STATUS_HANDLE: SERVICE_STATUS_HANDLE = null_mut();

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!("flint-svc — minimal read-only NTFS MFT helper for FLINT");
        println!("Usage:");
        println!("  flint-svc                         Run as Windows Service (SCM)");
        println!("  flint-svc --console               Run foreground Named Pipe server");
        println!("  flint-svc --oneshot <output.idx>  Build NTFS index once and exit");
        return;
    }

    if let Some(pos) = args.iter().position(|a| a == "--oneshot") {
        let out = args
            .get(pos + 1)
            .map(PathBuf::from)
            .unwrap_or_else(default_index_path);
        match build_index_for_targets(&[], &out) {
            Ok(rep) => println!(
                "OK entries={} blocks={} exts={} bytes={} scan_ms={} build_ms={} mft={}",
                rep.entry_count,
                rep.block_count,
                rep.ext_count,
                rep.file_bytes,
                rep.scan_ms,
                rep.build_ms,
                rep.used_ntfs_mft
            ),
            Err(e) => {
                eprintln!("ERR {e}");
                std::process::exit(1);
            }
        }
        return;
    }

    if args.iter().any(|a| a == "--console") {
        if let Err(e) = serve_pipe() {
            eprintln!("flint-svc fatal: {e}");
            std::process::exit(1);
        }
        return;
    }

    // Default: try Windows Service Control Manager; if invoked interactively, fall back to console.
    let mut name_w = wide_null(SERVICE_NAME);
    let table = [
        SERVICE_TABLE_ENTRYW {
            lpServiceName: name_w.as_mut_ptr(),
            lpServiceProc: Some(service_main),
        },
        SERVICE_TABLE_ENTRYW {
            lpServiceName: null_mut(),
            lpServiceProc: None,
        },
    ];
    // SAFETY: Null-terminated service table passed to SCM.
    if unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) } == 0
        && let Err(e) = serve_pipe()
    {
        eprintln!("flint-svc fatal: {e}");
        std::process::exit(1);
    }
}

unsafe extern "system" fn service_main(_argc: u32, _argv: *mut *mut u16) {
    let name_w = wide_null(SERVICE_NAME);
    let handle =
        unsafe { RegisterServiceCtrlHandlerW(name_w.as_ptr(), Some(service_ctrl_handler)) };
    if handle.is_null() {
        return;
    }
    unsafe { SVC_STATUS_HANDLE = handle };
    report_service_status(SERVICE_START_PENDING, 0);
    report_service_status(SERVICE_RUNNING, 0);
    let _ = serve_pipe();
    report_service_status(SERVICE_STOPPED, 0);
}

unsafe extern "system" fn service_ctrl_handler(ctrl: u32) {
    if ctrl == SERVICE_CONTROL_STOP || ctrl == SERVICE_CONTROL_SHUTDOWN {
        STOP_REQUESTED.store(true, Ordering::SeqCst);
        report_service_status(SERVICE_STOP_PENDING, 0);
        // Wake blocking ConnectNamedPipe cleanly by opening a dummy connection.
        let _ = flint_ntfs::ping_service();
    }
}

fn report_service_status(state: u32, exit_code: u32) {
    let handle = unsafe { SVC_STATUS_HANDLE };
    if handle.is_null() {
        return;
    }
    let controls = if state == SERVICE_RUNNING {
        SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN
    } else {
        0
    };
    let status = SERVICE_STATUS {
        dwServiceType: SERVICE_WIN32_OWN_PROCESS,
        dwCurrentState: state,
        dwControlsAccepted: controls,
        dwWin32ExitCode: exit_code,
        dwServiceSpecificExitCode: 0,
        dwCheckPoint: 0,
        dwWaitHint: 0,
    };
    unsafe { SetServiceStatus(handle, &status) };
}

fn serve_pipe() -> io::Result<()> {
    let pipe_w = wide_null(PIPE_NAME);
    let sddl_w = wide_null(PIPE_SDDL);

    let mut sd = null_mut();
    let ok = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl_w.as_ptr(),
            SDDL_REVISION_1,
            &mut sd,
            null_mut(),
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }

    let sa = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: sd,
        bInheritHandle: 0,
    };

    let _ = trim_working_set();

    while !STOP_REQUESTED.load(Ordering::SeqCst) {
        let pipe = unsafe {
            CreateNamedPipeW(
                pipe_w.as_ptr(),
                PIPE_ACCESS_DUPLEX,
                PIPE_TYPE_MESSAGE | PIPE_READMODE_MESSAGE | PIPE_WAIT,
                4,
                4096,
                4096,
                0,
                &sa,
            )
        };
        if pipe == INVALID_HANDLE_VALUE || pipe.is_null() {
            unsafe { LocalFree(sd) };
            return Err(io::Error::last_os_error());
        }

        let connected = unsafe { ConnectNamedPipe(pipe, null_mut()) } != 0
            || unsafe { GetLastError() } == ERROR_PIPE_CONNECTED;

        if connected && !STOP_REQUESTED.load(Ordering::SeqCst) {
            let mut req_buf = [0u8; 1024];
            let mut read = 0u32;
            let rok = unsafe {
                ReadFile(
                    pipe,
                    req_buf.as_mut_ptr(),
                    req_buf.len() as u32,
                    &mut read,
                    null_mut(),
                )
            };
            if rok != 0 && read > 0 {
                let cmd = String::from_utf8_lossy(&req_buf[..read as usize])
                    .trim()
                    .to_owned();
                let resp = handle_command(pipe, &cmd);
                let mut written = 0u32;
                unsafe {
                    WriteFile(
                        pipe,
                        resp.as_ptr(),
                        resp.len() as u32,
                        &mut written,
                        null_mut(),
                    );
                    // Wait until client reads the response so DisconnectNamedPipe doesn't drop it.
                    FlushFileBuffers(pipe);
                }
            }
            unsafe { DisconnectNamedPipe(pipe) };
        }
        unsafe { CloseHandle(pipe) };
        let _ = trim_working_set();
    }

    unsafe { LocalFree(sd) };
    Ok(())
}

fn handle_command(pipe: HANDLE, cmd: &str) -> String {
    if cmd == "PING" {
        return "PONG\n".to_owned();
    }
    if let Some(target) = cmd.strip_prefix("SCAN ") {
        let out = PathBuf::from(target.trim());
        if let Err(reason) = validate_target_path(&out) {
            return format!("ERR {reason}\n");
        }
        if let Err(reason) = reject_reparse_points(&out) {
            return format!("ERR {reason}\n");
        }
        if let Err(e) = verify_caller_can_write(pipe, &out) {
            return format!("ERR access denied for target path: {e}\n");
        }
        return match build_index_for_targets(&[], &out) {
            Ok(rep) => format!(
                "OK entries={} blocks={} exts={} bytes={} scan_ms={} build_ms={} mft={}\n",
                rep.entry_count,
                rep.block_count,
                rep.ext_count,
                rep.file_bytes,
                rep.scan_ms,
                rep.build_ms,
                rep.used_ntfs_mft
            ),
            Err(e) => format!("ERR {e}\n"),
        };
    }
    "ERR unknown command\n".to_owned()
}

fn validate_target_path(path: &Path) -> Result<(), &'static str> {
    if !path.is_absolute() {
        return Err("target path must be absolute");
    }
    if path.extension().and_then(|e| e.to_str()) != Some("idx") {
        return Err("target path must end with .idx");
    }
    let raw = path.to_string_lossy();
    if raw.starts_with(r"\\") {
        return Err("UNC/network paths are not allowed");
    }
    for comp in path.components() {
        if matches!(comp, Component::ParentDir) {
            return Err("parent traversal '..' is not allowed");
        }
    }
    Ok(())
}

fn reject_reparse_points(path: &Path) -> Result<(), &'static str> {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;

    for candidate in [
        path.to_path_buf(),
        path.with_extension("idx.tmp"),
        path.with_extension("idx.old"),
    ] {
        if let Ok(meta) = std::fs::symlink_metadata(&candidate)
            && (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
        {
            return Err("reparse points/symlinks are not allowed for target index files");
        }
    }
    let mut cur = path.parent();
    while let Some(dir) = cur {
        if let Ok(meta) = std::fs::symlink_metadata(dir)
            && (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
        {
            return Err("reparse points/junctions are not allowed in target parent path");
        }
        cur = dir.parent();
    }
    Ok(())
}

fn verify_caller_can_write(pipe: HANDLE, out: &Path) -> io::Result<()> {
    if unsafe { ImpersonateNamedPipeClient(pipe) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let check_res = (|| -> io::Result<()> {
        if let Some(parent) = out.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let probe = out.with_extension("idx.probe");
        std::fs::File::create(&probe)?;
        let _ = std::fs::remove_file(&probe);
        Ok(())
    })();
    unsafe { RevertToSelf() };
    check_res
}

fn default_index_path() -> PathBuf {
    let base = std::env::var("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("."));
    base.join("Flint").join("flint.idx")
}

fn wide_null(s: &str) -> Vec<u16> {
    OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_path_validation_blocks_traversal_and_unc() {
        assert!(
            validate_target_path(Path::new(r"C:\Users\me\AppData\Local\Flint\flint.idx")).is_ok()
        );
        assert!(validate_target_path(Path::new(r"relative\flint.idx")).is_err());
        assert!(validate_target_path(Path::new(r"C:\Users\me\..\Windows\evil.idx")).is_err());
        assert!(validate_target_path(Path::new(r"\\attacker\share\flint.idx")).is_err());
        assert!(validate_target_path(Path::new(r"C:\Users\me\evil.exe")).is_err());
        assert!(
            reject_reparse_points(Path::new(r"C:\Windows\System32\nonexistent_flint.idx")).is_ok()
        );
    }
}
