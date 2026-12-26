//! Native Windows HTTPS GET client built on `winhttp.dll`.
//! Inherits OS TLS 1.3, root certificates, and system proxy with zero external crates.

use std::ffi::OsStr;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Networking::WinHttp::{
    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_FLAG_SECURE, WINHTTP_QUERY_FLAG_NUMBER,
    WINHTTP_QUERY_STATUS_CODE, WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest,
    WinHttpQueryDataAvailable, WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse,
    WinHttpSendRequest,
};

const MAX_RESPONSE_BYTES: usize = 32 * 1024 * 1024; // 32 MiB hard safety cap

const ALLOWED_HOSTS: &[&str] = &[
    "api.github.com",
    "github.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
];

struct WinHttpHandle(*mut std::ffi::c_void);
impl Drop for WinHttpHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: Valid WinHTTP handle owned exclusively by this guard.
            unsafe { WinHttpCloseHandle(self.0) };
        }
    }
}

/// Performs a strictly HTTPS GET request against an allowlisted GitHub host.
pub fn https_get(url: &str, accept: &str) -> io::Result<Vec<u8>> {
    let (host, port, path) = parse_https_url(url)?;
    if !ALLOWED_HOSTS.iter().any(|&h| host.eq_ignore_ascii_case(h)) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("refusing download from non-GitHub host '{host}'"),
        ));
    }

    let ua = wide_null(concat!(
        "FLINT-Updater/",
        env!("CARGO_PKG_VERSION"),
        " (+https://github.com/thinkfastdev/flint)"
    ));
    // SAFETY: NUL-terminated user-agent string.
    let session = unsafe {
        WinHttpOpen(
            ua.as_ptr(),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            null(),
            null(),
            0,
        )
    };
    if session.is_null() {
        return Err(io::Error::last_os_error());
    }
    let session = WinHttpHandle(session);

    let host_w = wide_null(&host);
    // SAFETY: `session` is valid and `host_w` is NUL-terminated.
    let conn = unsafe { WinHttpConnect(session.0, host_w.as_ptr(), port, 0) };
    if conn.is_null() {
        return Err(io::Error::last_os_error());
    }
    let conn = WinHttpHandle(conn);

    let method_w = wide_null("GET");
    let path_w = wide_null(&path);
    // SAFETY: Enforces TLS (`WINHTTP_FLAG_SECURE`).
    let req = unsafe {
        WinHttpOpenRequest(
            conn.0,
            method_w.as_ptr(),
            path_w.as_ptr(),
            null(),
            null(),
            null(),
            WINHTTP_FLAG_SECURE,
        )
    };
    if req.is_null() {
        return Err(io::Error::last_os_error());
    }
    let req = WinHttpHandle(req);

    let headers_w = wide_null(&format!(
        "Accept: {accept}\r\nX-GitHub-Api-Version: 2022-11-28\r\n"
    ));
    let ok = unsafe {
        WinHttpSendRequest(
            req.0,
            headers_w.as_ptr(),
            (headers_w.len() - 1) as u32,
            null(),
            0,
            0,
            0,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }

    if unsafe { WinHttpReceiveResponse(req.0, null_mut()) } == 0 {
        return Err(io::Error::last_os_error());
    }

    let mut status_code: u32 = 0;
    let mut status_len = std::mem::size_of::<u32>() as u32;
    let qok = unsafe {
        WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            null(),
            (&mut status_code as *mut u32).cast(),
            &mut status_len,
            null_mut(),
        )
    };
    if qok == 0 {
        return Err(io::Error::last_os_error());
    }
    if status_code != 200 {
        return Err(io::Error::other(format!(
            "GitHub returned HTTP {status_code} for {url}"
        )));
    }

    let mut body = Vec::new();
    loop {
        let mut avail: u32 = 0;
        if unsafe { WinHttpQueryDataAvailable(req.0, &mut avail) } == 0 {
            return Err(io::Error::last_os_error());
        }
        if avail == 0 {
            break;
        }
        if body.len().saturating_add(avail as usize) > MAX_RESPONSE_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "release asset exceeds 32 MiB safety cap",
            ));
        }
        let start = body.len();
        body.resize(start + avail as usize, 0);
        let mut read: u32 = 0;
        if unsafe { WinHttpReadData(req.0, body[start..].as_mut_ptr().cast(), avail, &mut read) }
            == 0
        {
            return Err(io::Error::last_os_error());
        }
        body.truncate(start + read as usize);
        if read == 0 {
            break;
        }
    }

    Ok(body)
}

/// Strictly parses `https://host[:port]/path`, rejecting `http://` or malformed URLs.
pub fn parse_https_url(url: &str) -> io::Result<(String, u16, String)> {
    let rest = url.strip_prefix("https://").ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "only HTTPS URLs are permitted for updates",
        )
    })?;
    let (authority, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    let (host, port) = match authority.split_once(':') {
        Some((h, p)) => {
            let port = p
                .parse::<u16>()
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid URL port"))?;
            (h, port)
        }
        None => (authority, 443),
    };
    if host.is_empty() || host.contains('@') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid host in HTTPS URL",
        ));
    }
    Ok((host.to_owned(), port, path.to_owned()))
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
    fn url_parser_enforces_https_and_rejects_spoofing() {
        let (h, p, path) =
            parse_https_url("https://api.github.com/repos/ygzdo/flint/releases/latest").unwrap();
        assert_eq!(h, "api.github.com");
        assert_eq!(p, 443);
        assert_eq!(path, "/repos/ygzdo/flint/releases/latest");

        assert!(parse_https_url("http://api.github.com/repos/a/b").is_err());
        assert!(parse_https_url("https://evil.com@api.github.com/x").is_err());
    }
}
