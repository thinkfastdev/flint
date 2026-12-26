//! Zero-bloat GitHub Releases updater for FLINT (`fl`, `flint`, `flint-svc`).
//!
//! Security properties:
//! - HTTPS-only via Windows native WinHTTP (`api.github.com` / `github.com` allowlist).
//! - Mandatory SHA-256 verification against `SHA256SUMS.txt` published in the same release.
//! - Atomic Windows `.exe` self-swap (`exe` -> `exe.old`, `exe.new` -> `exe`, auto-cleaned next launch).

pub mod http;
pub mod sha256;

use std::cmp::Ordering;
use std::io;
use std::path::{Path, PathBuf};

/// Compile-time default GitHub repository (`owner/repo`).
/// Override at build time via `FLINT_GITHUB_REPO=yourname/flint` or at runtime via `FLINT_REPO` / `--repo`.
pub const DEFAULT_GITHUB_REPO: &str = match option_env!("FLINT_GITHUB_REPO") {
    Some(v) => v,
    None => "thinkfastdev/flint",
};

pub fn resolve_repo(cli_override: Option<&str>) -> String {
    if let Some(r) = cli_override
        && !r.trim().is_empty()
    {
        return r.trim().to_owned();
    }
    if let Ok(env_r) = std::env::var("FLINT_REPO")
        && !env_r.trim().is_empty()
    {
        return env_r.trim().to_owned();
    }
    DEFAULT_GITHUB_REPO.to_owned()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SemVer {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
}

impl SemVer {
    pub fn parse(raw: &str) -> Option<Self> {
        let s = raw.trim().trim_start_matches(['v', 'V']);
        let core = s.split(['-', '+']).next()?;
        let mut parts = core.split('.');
        let major = parts.next()?.parse().ok()?;
        let minor = parts.next()?.parse().ok()?;
        let patch = parts.next().unwrap_or("0").parse().ok()?;
        Some(Self {
            major,
            minor,
            patch,
        })
    }
}

impl Ord for SemVer {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch).cmp(&(other.major, other.minor, other.patch))
    }
}

impl PartialOrd for SemVer {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl std::fmt::Display for SemVer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseAsset {
    pub name: String,
    pub download_url: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseInfo {
    pub tag_name: String,
    pub version: SemVer,
    pub html_url: String,
    pub assets: Vec<ReleaseAsset>,
}

#[derive(Clone, Debug)]
pub enum UpdateCheck {
    UpToDate {
        current: SemVer,
        latest: SemVer,
    },
    Available {
        current: SemVer,
        release: ReleaseInfo,
    },
}

/// Validates `owner/repo` format to prevent URL injection.
pub fn validate_repo_slug(repo: &str) -> io::Result<(&str, &str)> {
    let (owner, name) = repo.split_once('/').ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid GitHub repo '{repo}', expected 'owner/repo'"),
        )
    })?;
    let valid_part = |s: &str| {
        !s.is_empty()
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    };
    if !valid_part(owner) || !valid_part(name) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid characters in GitHub repo '{repo}'"),
        ));
    }
    Ok((owner, name))
}

/// Queries GitHub Releases `/releases/latest` over HTTPS and compares against `current_version`.
pub fn check_for_update(repo: &str, current_version: &str) -> io::Result<UpdateCheck> {
    let (owner, name) = validate_repo_slug(repo)?;
    let current = SemVer::parse(current_version)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid current SemVer"))?;
    let url = format!("https://api.github.com/repos/{owner}/{name}/releases/latest");
    let raw = http::https_get(&url, "application/vnd.github+json")?;
    let text = String::from_utf8(raw)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "non-UTF8 GitHub API response"))?;
    let release = parse_github_release_json(&text)?;

    if release.version > current {
        Ok(UpdateCheck::Available { current, release })
    } else {
        Ok(UpdateCheck::UpToDate {
            current,
            latest: release.version,
        })
    }
}

/// Downloads `asset_name` (e.g., `"flint.exe"` or `"fl.exe"`), verifies its SHA-256 against
/// `SHA256SUMS.txt` from the release, and atomically replaces `target_exe`.
pub fn download_and_install(
    release: &ReleaseInfo,
    asset_name: &str,
    target_exe: &Path,
    allow_unverified: bool,
) -> io::Result<InstallOutcome> {
    let asset = release
        .assets
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case(asset_name))
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!(
                    "asset '{asset_name}' not found in release {}",
                    release.tag_name
                ),
            )
        })?;

    // Fetch SHA256SUMS.txt unless explicitly waived.
    let expected_hash = match release
        .assets
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case("SHA256SUMS.txt"))
    {
        Some(sum_asset) => {
            let sum_bytes = http::https_get(&sum_asset.download_url, "application/octet-stream")?;
            let sum_text = String::from_utf8_lossy(&sum_bytes);
            parse_sha256sums(&sum_text, asset_name)
        }
        None => None,
    };

    if expected_hash.is_none() && !allow_unverified {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "release {} has no SHA256SUMS.txt entry for {asset_name}; refusing unverified install",
                release.tag_name
            ),
        ));
    }

    let bin_bytes = http::https_get(&asset.download_url, "application/octet-stream")?;
    let actual_hash = sha256::sha256_hex(&bin_bytes);

    if let Some(ref exp) = expected_hash
        && !actual_hash.eq_ignore_ascii_case(exp)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("SHA-256 mismatch for {asset_name}: expected {exp}, got {actual_hash}"),
        ));
    }

    atomic_replace_exe(target_exe, &bin_bytes)?;
    Ok(InstallOutcome {
        version: release.version,
        bytes: bin_bytes.len(),
        sha256: actual_hash,
        verified: expected_hash.is_some(),
    })
}

#[derive(Clone, Debug)]
pub struct InstallOutcome {
    pub version: SemVer,
    pub bytes: usize,
    pub sha256: String,
    pub verified: bool,
}

/// Performs a Windows-safe atomic self-replacement of a possibly running executable:
/// 1. Write new bytes to `<exe>.new`
/// 2. Rename running `<exe>` -> `<exe>.old`
/// 3. Rename `<exe>.new` -> `<exe>` (rollback if step 3 fails)
pub fn atomic_replace_exe(target_exe: &Path, new_bytes: &[u8]) -> io::Result<()> {
    let new_path = with_appended_ext(target_exe, "new");
    let old_path = with_appended_ext(target_exe, "old");

    if old_path.exists() {
        let _ = std::fs::remove_file(&old_path);
    }
    std::fs::write(&new_path, new_bytes)?;

    if target_exe.exists()
        && let Err(e) = std::fs::rename(target_exe, &old_path)
    {
        let _ = std::fs::remove_file(&new_path);
        return Err(e);
    }

    if let Err(e) = std::fs::rename(&new_path, target_exe) {
        // Roll back so the user is never left without a binary.
        if old_path.exists() {
            let _ = std::fs::rename(&old_path, target_exe);
        }
        let _ = std::fs::remove_file(&new_path);
        return Err(e);
    }
    Ok(())
}

/// Removes any leftover `<current_exe>.old` staged by a previous self-update.
/// Safe and silent to call on every startup.
pub fn cleanup_old_binary() {
    if let Ok(exe) = std::env::current_exe() {
        let old = with_appended_ext(&exe, "old");
        if old.exists() {
            let _ = std::fs::remove_file(old);
        }
    }
}

fn with_appended_ext(path: &Path, suffix: &str) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(".");
    os.push(suffix);
    PathBuf::from(os)
}

/// Parses `SHA256SUMS.txt` (`<hex>  <filename>` or `<hex> *<filename>`).
pub fn parse_sha256sums(text: &str, asset_name: &str) -> Option<String> {
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let hash = parts.next()?;
        let file = parts.next()?.trim_start_matches('*');
        if hash.len() == 64
            && hash.bytes().all(|b| b.is_ascii_hexdigit())
            && file.eq_ignore_ascii_case(asset_name)
        {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

/// Minimal, zero-dependency parser for GitHub `/releases/latest` JSON payload.
pub fn parse_github_release_json(json: &str) -> io::Result<ReleaseInfo> {
    let tag_name = extract_json_string(json, "tag_name").ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "missing 'tag_name' in GitHub release JSON",
        )
    })?;
    let version = SemVer::parse(&tag_name).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("unparseable SemVer tag '{tag_name}'"),
        )
    })?;
    let html_url = extract_json_string(json, "html_url").unwrap_or_default();

    let mut assets = Vec::new();
    if let Some(assets_start) = json.find("\"assets\"")
        && let Some(bracket) = json[assets_start..].find('[')
    {
        let mut slice = &json[assets_start + bracket..];
        while let Some(url_key) = slice.find("\"browser_download_url\"") {
            let before = &slice[..url_key];
            let name = extract_last_json_string(before, "name").unwrap_or_default();
            let after_key = &slice[url_key..];
            let download_url =
                extract_json_string(after_key, "browser_download_url").unwrap_or_default();
            if !name.is_empty() && !download_url.is_empty() {
                assets.push(ReleaseAsset { name, download_url });
            }
            slice = &slice[url_key + "\"browser_download_url\"".len()..];
        }
    }

    Ok(ReleaseInfo {
        tag_name,
        version,
        html_url,
        assets,
    })
}

fn extract_json_string(src: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\"");
    let pos = src.find(&needle)?;
    parse_string_after_colon(&src[pos + needle.len()..])
}

fn extract_last_json_string(src: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\"");
    let pos = src.rfind(&needle)?;
    parse_string_after_colon(&src[pos + needle.len()..])
}

fn parse_string_after_colon(s: &str) -> Option<String> {
    let colon = s.find(':')?;
    let rest = s[colon + 1..].trim_start();
    let mut chars = rest.chars();
    if chars.next()? != '"' {
        return None;
    }
    let mut out = String::new();
    let mut escaped = false;
    while let Some(ch) = chars.next() {
        if escaped {
            match ch {
                '"' => out.push('"'),
                '\\' => out.push('\\'),
                '/' => out.push('/'),
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                'u' => {
                    if let Some(c) = parse_unicode_escape(&mut chars) {
                        out.push(c);
                    }
                }
                other => out.push(other),
            }
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if ch == '"' {
            return Some(out);
        } else {
            out.push(ch);
        }
    }
    None
}

fn parse_unicode_escape(chars: &mut std::str::Chars<'_>) -> Option<char> {
    let read_hex4 = |it: &mut std::str::Chars<'_>| -> Option<u16> {
        let mut val = 0u16;
        for _ in 0..4 {
            let d = it.next()?.to_digit(16)? as u16;
            val = (val << 4) | d;
        }
        Some(val)
    };
    let u1 = read_hex4(chars)?;
    if (0xD800..=0xDBFF).contains(&u1) {
        let mut peek = chars.clone();
        if peek.next() == Some('\\')
            && peek.next() == Some('u')
            && let Some(u2) = read_hex4(&mut peek)
            && (0xDC00..=0xDFFF).contains(&u2)
        {
            *chars = peek;
            let cp = 0x10000 + (((u1 - 0xD800) as u32) << 10) + ((u2 - 0xDC00) as u32);
            return char::from_u32(cp);
        }
        return None;
    }
    char::from_u32(u1 as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_ordering_and_prefixes() {
        let v010 = SemVer::parse("v0.1.0").unwrap();
        let v011 = SemVer::parse("0.1.1").unwrap();
        let v020 = SemVer::parse("v0.2.0-beta.1").unwrap();
        let v100 = SemVer::parse("V1.0.0").unwrap();
        assert!(v010 < v011);
        assert!(v011 < v020);
        assert!(v020 < v100);
        assert!(SemVer::parse("not-a-version").is_none());
    }

    #[test]
    fn parses_real_github_release_payload_and_sha256sums() {
        let sample = r#"{
          "tag_name": "v0.2.0",
          "html_url": "https://github.com/ygzdo/flint/releases/tag/v0.2.0",
          "name": "FLINT v0.2.0",
          "assets": [
            {
              "name": "flint.exe",
              "browser_download_url": "https://github.com/ygzdo/flint/releases/download/v0.2.0/flint.exe"
            },
            {
              "name": "fl.exe",
              "browser_download_url": "https://github.com/ygzdo/flint/releases/download/v0.2.0/fl.exe"
            },
            {
              "name": "SHA256SUMS.txt",
              "browser_download_url": "https://github.com/ygzdo/flint/releases/download/v0.2.0/SHA256SUMS.txt"
            }
          ]
        }"#;

        let rel = parse_github_release_json(sample).unwrap();
        assert_eq!(rel.tag_name, "v0.2.0");
        assert_eq!(rel.version, SemVer::parse("0.2.0").unwrap());
        assert_eq!(rel.assets.len(), 3);
        assert_eq!(rel.assets[0].name, "flint.exe");
        assert!(rel.assets[0].download_url.ends_with("/flint.exe"));

        let sums = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad  flint.exe\n\
                    e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855 *fl.exe\n";
        assert_eq!(
            parse_sha256sums(sums, "flint.exe").as_deref(),
            Some("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
        );
        assert_eq!(
            parse_sha256sums(sums, "fl.exe").as_deref(),
            Some("e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855")
        );
        assert!(parse_sha256sums(sums, "missing.exe").is_none());
    }

    #[test]
    fn repo_slug_validation_blocks_injection() {
        assert!(validate_repo_slug("thinkfastdev/flint").is_ok());
        assert!(validate_repo_slug("org-1/flint.rs").is_ok());
        assert!(validate_repo_slug("no-slash").is_err());
        assert!(validate_repo_slug("a/b/c").is_err());
        assert!(validate_repo_slug("a/b?x=1").is_err());
    }

    #[test]
    fn atomic_replace_swaps_and_leaves_old_backup() {
        let dir = std::env::temp_dir().join(format!("flint_upd_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("flint.exe");
        std::fs::write(&exe, b"old-v010").unwrap();

        atomic_replace_exe(&exe, b"new-v020").unwrap();
        assert_eq!(std::fs::read(&exe).unwrap(), b"new-v020");
        assert_eq!(
            std::fs::read(dir.join("flint.exe.old")).unwrap(),
            b"old-v010"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
