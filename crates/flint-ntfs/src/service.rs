//! Native Win32 Service Control Manager (SCM) lifecycle for `FlintIndexService`.
//! Uses `OpenSCManagerW` / `CreateServiceW` / `StartServiceW` directly — zero `sc.exe` quoting bugs.

use std::ffi::OsStr;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::ERROR_SERVICE_ALREADY_RUNNING;
use windows_sys::Win32::System::Services::{
    CloseServiceHandle, ControlService, CreateServiceW, DeleteService, OpenSCManagerW,
    OpenServiceW, SC_MANAGER_ALL_ACCESS, SERVICE_ALL_ACCESS, SERVICE_AUTO_START,
    SERVICE_CONTROL_STOP, SERVICE_ERROR_NORMAL, SERVICE_STATUS, SERVICE_WIN32_OWN_PROCESS,
    StartServiceW,
};

pub const SERVICE_NAME: &str = "FlintIndexService";
pub const SERVICE_DISPLAY_NAME: &str = "FLINT NTFS Index Service";

struct ScHandle(*mut std::ffi::c_void);
impl Drop for ScHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: Valid SCM or service handle owned exclusively by this guard.
            unsafe { CloseServiceHandle(self.0) };
        }
    }
}

fn wide_null(s: &str) -> Vec<u16> {
    OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

/// Properly quotes the executable path for Windows SCM `lpBinaryPathName`.
fn quote_service_path(exe_path: &Path) -> String {
    let raw = exe_path.to_string_lossy();
    let trimmed = raw.trim().trim_matches('"');
    format!("\"{trimmed}\"")
}

/// Installs (or updates if already absent after delete) and starts `FlintIndexService` as LocalSystem.
pub fn install_and_start_service(svc_exe: &Path) -> io::Result<()> {
    if !svc_exe.exists() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("service binary not found: {}", svc_exe.display()),
        ));
    }

    // SAFETY: Connecting to local SCM database with all access (requires Administrator).
    let scm = unsafe { OpenSCManagerW(null(), null(), SC_MANAGER_ALL_ACCESS) };
    if scm.is_null() {
        return Err(io::Error::last_os_error());
    }
    let scm = ScHandle(scm);

    let name_w = wide_null(SERVICE_NAME);
    let display_w = wide_null(SERVICE_DISPLAY_NAME);
    let bin_path_w = wide_null(&quote_service_path(svc_exe));

    // SAFETY: All strings are NUL-terminated UTF-16 and valid for `CreateServiceW`.
    let svc_raw = unsafe {
        CreateServiceW(
            scm.0,
            name_w.as_ptr(),
            display_w.as_ptr(),
            SERVICE_ALL_ACCESS,
            SERVICE_WIN32_OWN_PROCESS,
            SERVICE_AUTO_START,
            SERVICE_ERROR_NORMAL,
            bin_path_w.as_ptr(),
            null(),
            null_mut(),
            null(),
            null(),
            null(),
        )
    };
    let svc = if svc_raw.is_null() {
        let err = io::Error::last_os_error();
        // If already exists (1073), open and start it.
        if err.raw_os_error() == Some(1073) {
            let existing = unsafe { OpenServiceW(scm.0, name_w.as_ptr(), SERVICE_ALL_ACCESS) };
            if existing.is_null() {
                return Err(io::Error::last_os_error());
            }
            ScHandle(existing)
        } else {
            return Err(err);
        }
    } else {
        ScHandle(svc_raw)
    };

    // SAFETY: Starting the service handle with zero extra arguments.
    if unsafe { StartServiceW(svc.0, 0, null()) } == 0 {
        let err = io::Error::last_os_error();
        if err.raw_os_error() != Some(ERROR_SERVICE_ALREADY_RUNNING as i32) {
            return Err(err);
        }
    }
    Ok(())
}

/// Stops (if running) and deletes `FlintIndexService` from Windows SCM.
pub fn uninstall_service() -> io::Result<()> {
    let scm = unsafe { OpenSCManagerW(null(), null(), SC_MANAGER_ALL_ACCESS) };
    if scm.is_null() {
        return Err(io::Error::last_os_error());
    }
    let scm = ScHandle(scm);

    let name_w = wide_null(SERVICE_NAME);
    let svc = unsafe { OpenServiceW(scm.0, name_w.as_ptr(), SERVICE_ALL_ACCESS) };
    if svc.is_null() {
        return Err(io::Error::last_os_error());
    }
    let svc = ScHandle(svc);

    let mut status: SERVICE_STATUS = unsafe { std::mem::zeroed() };
    // Best-effort stop (service may already be stopped).
    unsafe {
        let _ = ControlService(svc.0, SERVICE_CONTROL_STOP, &mut status);
    }

    if unsafe { DeleteService(svc.0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_service_path_without_leading_space_or_double_quotes() {
        let p = Path::new(r"C:\Program Files\FLINT\flint-svc.exe");
        assert_eq!(
            quote_service_path(p),
            r#""C:\Program Files\FLINT\flint-svc.exe""#
        );
    }
}
