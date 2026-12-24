//! Check GitHub Releases and install a published binary for this platform.
//!
//! Headset hardware is not required. Self-update replaces a writable local
//! binary (for example `~/.local/bin/coldsteel` or a build checkout). Installs
//! owned by the system package manager (`/usr/bin/coldsteel`) are refused so
//! the updater never shadows the packaged binary with a stray `~/.local/bin`.

use std::env;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;

use minisign_verify::{PublicKey, Signature};
use serde_json::Value;

pub const REPO: &str = "distantsoil/ColdSteel";
const USER_AGENT: &str = "coldsteel-updater";
const MINISIGN_PUBLIC_KEY: &str = include_str!("../packaging/coldsteel-minisign.pub");
#[cfg(test)]
const TEST_SIGNATURE: &str = "untrusted comment: signature from minisign secret key\nRUTw0FNzt8fug8uK8qa0XOF/V7t5dXOD5LHHYN922XjY/P+rN1Sx0Beyp5TXimdEwd1rc2wzZFSEEi8c6jzq2wylVRDfqKTfXAE=\ntrusted comment: timestamp:1797917584\tfile:test.bin\thashed\nQII8iDPfAPtIigwSr9lqlZxjFMNYyeRdtSFAIKb68rY5OkSVdX5PnmruHbKtc1w+ExHxpxhrXbWXe0kRAMZTCg==\n";

fn update_exe_extension() -> &'static str {
    if cfg!(windows) {
        ".exe"
    } else {
        ""
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseInfo {
    pub version: String,
    pub notes: String,
    pub asset_name: String,
    pub asset_url: String,
    /// `browser_download_url` of the release's `SHA256SUMS` asset, or the
    /// GitHub latest-release URL when the asset entry is absent.
    pub checksum_url: String,
    pub sha256: Option<String>,
    pub newer: bool,
}

pub fn current_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

pub fn asset_name() -> String {
    format!(
        "coldsteel-{}-{}{}",
        env::consts::OS,
        env::consts::ARCH,
        update_exe_extension()
    )
}

pub fn check() -> Result<ReleaseInfo, String> {
    let url = format!("https://api.github.com/repos/{REPO}/releases/latest");
    check_from(&url)
}

/// Check a GitHub latest-release API URL and resolve the matching binary
/// checksum from its `SHA256SUMS` asset.
pub fn check_from(api_url: &str) -> Result<ReleaseInfo, String> {
    let body = http_get(api_url)?;
    let mut release = parse_release(&body, current_version(), &asset_name())?;
    let sums = http_get(&release.checksum_url).map_err(|e| {
        if e == "no GitHub release is published yet" {
            format!("release {} has no SHA256SUMS asset", release.version)
        } else {
            format!("could not fetch SHA256SUMS: {e}")
        }
    })?;
    attach_checksum(&mut release, &sums);
    if release.sha256.is_none() {
        return Err(format!(
            "SHA256SUMS has no entry for {}",
            release.asset_name
        ));
    }
    Ok(release)
}

fn latest_checksum_url() -> String {
    format!("https://github.com/{REPO}/releases/latest/download/SHA256SUMS")
}

pub fn install(release: &ReleaseInfo) -> Result<String, String> {
    if !release.newer {
        return Ok(format!("already on {}", current_version()));
    }
    let dest = install_path()?;
    install_to(release, &dest, true)
}

/// Download, verify and install `release` to `dest`. `restart_service` tries
/// to restart the mixer user service after replacing the binary.
pub fn install_to(
    release: &ReleaseInfo,
    dest: &Path,
    restart_service: bool,
) -> Result<String, String> {
    if !release.newer {
        return Ok(format!("already on {}", current_version()));
    }
    let expected = release
        .sha256
        .as_deref()
        .ok_or_else(|| "release is missing a SHA256SUMS entry for this binary".to_string())?;
    let cache = cache_dir()?;
    fs::create_dir_all(&cache).map_err(|e| format!("create {}: {e}", cache.display()))?;
    let download = cache.join(&release.asset_name);
    let signature = cache.join(format!("{}.minisig", release.asset_name));
    http_download(&release.asset_url, &download)
        .map_err(|e| format!("could not download release binary: {e}"))?;
    if let Err(e) = http_download(&format!("{}.minisig", release.asset_url), &signature) {
        let _ = fs::remove_file(&download);
        let _ = fs::remove_file(&signature);
        return Err(format!("could not download minisign signature: {e}"));
    }
    let actual = match sha256_file(&download) {
        Ok(hash) => hash,
        Err(e) => {
            let _ = fs::remove_file(&download);
            let _ = fs::remove_file(&signature);
            return Err(e);
        }
    };
    if !actual.eq_ignore_ascii_case(expected) {
        let _ = fs::remove_file(&download);
        let _ = fs::remove_file(&signature);
        return Err("downloaded update failed SHA-256 verification".into());
    }
    if let Err(e) = verify_minisign(&download, &signature) {
        let _ = fs::remove_file(&download);
        let _ = fs::remove_file(&signature);
        return Err(e);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = fs::metadata(&download)
            .map_err(|e| format!("stat {}: {e}", download.display()))?
            .permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&download, perms)
            .map_err(|e| format!("chmod {}: {e}", download.display()))?;
    }
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
    }
    replace_file(&download, dest)?;
    let _ = fs::remove_file(&download);
    let _ = fs::remove_file(&signature);
    if let Some(bundle) = app_bundle(dest) {
        resign_bundle(bundle).map_err(|e| {
            format!(
                "installed {}, but could not re-sign {}: {e}. If ColdSteel does not start again, reinstall it from the DMG",
                release.version,
                bundle.display()
            )
        })?;
    }
    if restart_service {
        restart_mixer_service();
    }
    Ok(format!(
        "installed {} to {}. Restart ColdSteel to run it.",
        release.version,
        dest.display()
    ))
}

pub fn parse_release(body: &str, current: &str, want_asset: &str) -> Result<ReleaseInfo, String> {
    let value: Value =
        serde_json::from_str(body).map_err(|_| "GitHub release JSON was invalid".to_string())?;
    if value.get("message").and_then(Value::as_str) == Some("Not Found") {
        return Err("no GitHub release is published yet".into());
    }
    let tag = value
        .get("tag_name")
        .and_then(Value::as_str)
        .ok_or_else(|| "release is missing tag_name".to_string())?;
    let version = tag.trim_start_matches('v').to_string();
    let notes = value
        .get("body")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let assets = value
        .get("assets")
        .and_then(Value::as_array)
        .ok_or_else(|| "release has no assets".to_string())?;
    let asset = assets
        .iter()
        .find(|asset| asset.get("name").and_then(Value::as_str) == Some(want_asset))
        .ok_or_else(|| format!("release {version} has no {want_asset} binary"))?;
    let asset_url = asset
        .get("browser_download_url")
        .and_then(Value::as_str)
        .ok_or_else(|| "release asset is missing a download URL".to_string())?
        .to_string();
    let checksum_url = assets
        .iter()
        .find(|asset| asset.get("name").and_then(Value::as_str) == Some("SHA256SUMS"))
        .and_then(|asset| asset.get("browser_download_url"))
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(latest_checksum_url);
    Ok(ReleaseInfo {
        newer: version_newer(&version, current),
        version,
        notes,
        asset_name: want_asset.to_string(),
        asset_url,
        checksum_url,
        sha256: None,
    })
}

pub fn attach_checksum(release: &mut ReleaseInfo, sums: &str) {
    release.sha256 = checksum_for(sums, &release.asset_name);
}

pub fn version_newer(latest: &str, current: &str) -> bool {
    compare_versions(&parse_version(latest), &parse_version(current)) == std::cmp::Ordering::Greater
}

pub fn checksum_for(sums: &str, asset: &str) -> Option<String> {
    for line in sums.lines() {
        let mut parts = line.split_whitespace();
        let Some(hash) = parts.next() else { continue };
        let Some(name) = parts.next() else { continue };
        let name = name.trim_start_matches('*');
        if name == asset && hash.len() == 64 && hash.chars().all(|c| c.is_ascii_hexdigit()) {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

/// Semver precedence key: numeric core (zero-padded) plus optional numeric or
/// alphanumeric prerelease identifiers, compared per SemVer 2.0.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum PreId {
    Num(u64),
    Text(String),
}

fn parse_version(text: &str) -> (Vec<u64>, Option<Vec<PreId>>) {
    let text = text.trim().trim_start_matches('v');
    let text = text.split('+').next().unwrap_or(text);
    let (core, pre) = match text.split_once('-') {
        Some((core, pre)) => (core, Some(pre)),
        None => (text, None),
    };
    let nums = core
        .split('.')
        .map(|part| part.trim().parse().unwrap_or(0))
        .collect();
    let pre = pre.map(|pre| {
        pre.split('.')
            .map(|id| {
                if !id.is_empty() && id.chars().all(|c| c.is_ascii_digit()) {
                    PreId::Num(id.parse().unwrap_or(0))
                } else {
                    PreId::Text(id.to_string())
                }
            })
            .collect()
    });
    (nums, pre)
}

fn compare_versions(a: &(Vec<u64>, Option<Vec<PreId>>), b: &(Vec<u64>, Option<Vec<PreId>>)) -> std::cmp::Ordering {
    let len = a.0.len().max(b.0.len());
    for i in 0..len {
        let x = a.0.get(i).copied().unwrap_or(0);
        let y = b.0.get(i).copied().unwrap_or(0);
        match x.cmp(&y) {
            std::cmp::Ordering::Equal => {}
            other => return other,
        }
    }
    match (&a.1, &b.1) {
        (None, None) => std::cmp::Ordering::Equal,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (Some(_), None) => std::cmp::Ordering::Less,
        (Some(x), Some(y)) => {
            // Vec order is lexicographic; a shorter prefix has lower precedence.
            // Num < Text matches SemVer's numeric-vs-alphanumeric rule.
            x.cmp(y)
        }
    }
}

fn home_dir() -> Result<PathBuf, String> {
    #[cfg(windows)]
    let key = env::var("USERPROFILE")
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| env::var("HOME").ok().filter(|s| !s.is_empty()))
        .ok_or_else(|| "USERPROFILE/HOME is not set".to_string())?;
    #[cfg(not(windows))]
    let key = env::var("HOME")
        .ok()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "HOME is not set".to_string())?;
    Ok(PathBuf::from(key))
}

fn cache_dir() -> Result<PathBuf, String> {
    #[cfg(windows)]
    let base = env::var("LOCALAPPDATA")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().map(|h| h.join("AppData").join("Local")).unwrap_or_default());
    #[cfg(not(windows))]
    let base = env::var("XDG_CACHE_HOME")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().map(|h| h.join(".cache")).unwrap_or_default());
    if base.as_os_str().is_empty() {
        return Err("no cache directory available".into());
    }
    Ok(base.join("coldsteel").join("updates"))
}

fn install_path() -> Result<PathBuf, String> {
    let current = env::current_exe().map_err(|e| format!("current exe: {e}"))?;
    let home = home_dir()?;
    let writable = dir_writable(current.parent().unwrap_or(Path::new(".")));
    install_dest(&current, writable, Path::new(&home))
}

fn install_dest(
    current: &Path,
    current_dir_writable: bool,
    home: &Path,
) -> Result<PathBuf, String> {
    let text = current.to_string_lossy();
    if text.starts_with("/usr/bin/")
        || text.starts_with("/usr/lib/")
        || text.starts_with("/usr/share/")
        || text.starts_with("/opt/coldsteel/")
    {
        return Err(format!(
            "ColdSteel at {} is managed by the system package manager; update it with your package manager (for example `sudo pacman -Syu coldsteel`) instead of self-updating",
            current.display()
        ));
    }
    if current_dir_writable {
        return Ok(current.to_path_buf());
    }
    // Run from the DMG, or from the read-only copy macOS makes of a downloaded
    // app that was not moved; a stray ~/.local/bin binary would not help.
    if let Some(bundle) = app_bundle(current) {
        return Err(format!(
            "cannot update {} in place; move ColdSteel to the Applications folder, open it from there and try again",
            bundle.display()
        ));
    }
    #[cfg(windows)]
    {
        return Ok(home
            .join("AppData")
            .join("Local")
            .join("Programs")
            .join("ColdSteel")
            .join("coldsteel.exe"));
    }
    #[cfg(not(windows))]
    {
        Ok(home.join(".local/bin/coldsteel"))
    }
}

/// The enclosing `X.app` when `exe` is `X.app/Contents/MacOS/<name>`.
fn app_bundle(exe: &Path) -> Option<&Path> {
    let bundle = exe.ancestors().nth(3)?;
    let inside = exe.parent()? == bundle.join("Contents").join("MacOS");
    (inside && bundle.extension()? == "app").then_some(bundle)
}

/// Replacing the executable breaks the bundle's signature; seal it again ad hoc.
fn resign_bundle(bundle: &Path) -> Result<(), String> {
    let output = Command::new("codesign")
        .args(["--force", "--sign", "-"])
        .arg(bundle)
        .output()
        .map_err(|e| format!("codesign: {e}"))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(format!(
            "codesign failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ))
    }
}

fn dir_writable(dir: &Path) -> bool {
    let probe = dir.join(".coldsteel-write-test");
    match fs::write(&probe, b"ok") {
        Ok(()) => {
            let _ = fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

fn replace_file(src: &Path, dest: &Path) -> Result<(), String> {
    let tmp = dest.with_file_name(format!(
        ".{}.new",
        dest.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "coldsteel".into())
    ));
    fs::copy(src, &tmp).map_err(|e| format!("copy update to {}: {e}", tmp.display()))?;
    let first_error = match fs::rename(&tmp, dest) {
        Ok(()) => return Ok(()),
        Err(e) => e,
    };
    // Windows cannot atomically rename over a running/loaded executable; move
    // the old binary aside first, then install the new one.
    #[cfg(windows)]
    {
        let backup = dest.with_file_name(format!(
            ".{}.old",
            dest.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "coldsteel.exe".into())
        ));
        // Left by the previous update, whose process has normally exited by now.
        let _ = fs::remove_file(&backup);
        if fs::rename(dest, &backup).is_ok() {
            match fs::rename(&tmp, dest) {
                Ok(()) => {
                    // Fails while the old binary still runs; the next update removes it.
                    let _ = fs::remove_file(&backup);
                    return Ok(());
                }
                Err(e) => {
                    let _ = fs::rename(&backup, dest);
                    let _ = fs::remove_file(&tmp);
                    return Err(format!("replace {}: {e}", dest.display()));
                }
            }
        }
    }
    let _ = fs::remove_file(&tmp);
    Err(format!("replace {}: {first_error}", dest.display()))
}

fn restart_mixer_service() {
    #[cfg(target_os = "linux")]
    {
        let _ = Command::new("systemctl")
            .args(["--user", "try-restart", "coldsteel-mixer.service"])
            .status();
    }
}

fn http_get(url: &str) -> Result<String, String> {
    let mut cmd = curl()?;
    cmd.args([
        "-fsSL",
        "-A",
        USER_AGENT,
        "-H",
        "Accept: application/vnd.github+json",
    ]);
    if url.starts_with("https://") {
        cmd.args(["--proto", "=https", "--proto-redir", "=https"]);
    }
    let output = cmd
        .arg("--")
        .arg(url)
        .output()
        .map_err(|e| format!("curl: {e}"))?;
    if !output.status.success() {
        let err = String::from_utf8_lossy(&output.stderr);
        if err.contains("404") || err.contains("Not Found") {
            return Err("no GitHub release is published yet".into());
        }
        return Err(format!("download failed: {}", err.trim()));
    }
    String::from_utf8(output.stdout).map_err(|_| "GitHub returned non-UTF8 data".into())
}

fn http_download(url: &str, dest: &Path) -> Result<(), String> {
    let mut cmd = curl()?;
    cmd.args(["-fsSL", "-A", USER_AGENT, "-o"]).arg(dest);
    if url.starts_with("https://") {
        cmd.args(["--proto", "=https", "--proto-redir", "=https"]);
    }
    let status = cmd
        .arg("--")
        .arg(url)
        .status()
        .map_err(|e| format!("curl: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err("could not download release asset".into())
    }
}

fn curl() -> Result<Command, String> {
    let mut cmd = Command::new("curl");
    cmd.arg("--retry")
        .arg("2")
        .arg("--connect-timeout")
        .arg("10")
        .arg("--max-time")
        .arg("300");
    Ok(cmd)
}

fn verify_minisign(file: &Path, signature_path: &Path) -> Result<(), String> {
    let public_key = PublicKey::decode(MINISIGN_PUBLIC_KEY)
        .map_err(|e| format!("invalid embedded minisign public key: {e}"))?;
    let text = fs::read_to_string(signature_path)
        .map_err(|e| format!("read {}: {e}", signature_path.display()))?;
    let signature =
        Signature::decode(&text).map_err(|e| format!("invalid minisign signature: {e}"))?;
    let mut verifier = public_key
        .verify_stream(&signature)
        .map_err(|e| format!("downloaded update failed minisign signature verification: {e}"))?;
    let mut input = File::open(file).map_err(|e| format!("open {}: {e}", file.display()))?;
    let mut buffer = [0u8; 8192];
    loop {
        let read = input
            .read(&mut buffer)
            .map_err(|e| format!("read {}: {e}", file.display()))?;
        if read == 0 {
            break;
        }
        verifier.update(&buffer[..read]);
    }
    verifier
        .finalize()
        .map_err(|e| format!("downloaded update failed minisign signature verification: {e}"))
}

fn sha256_file(path: &Path) -> Result<String, String> {
    let mut last_error = String::new();
    let mut candidates: Vec<Command> = vec![Command::new("sha256sum")];
    let mut shasum = Command::new("shasum");
    shasum.args(["-a", "256"]);
    candidates.push(shasum);
    if cfg!(windows) {
        let mut certutil = Command::new("certutil");
        certutil.args(["-hashfile"]);
        certutil.arg(path);
        certutil.arg("SHA256");
        let output = certutil.output().map_err(|e| format!("sha256: {e}"))?;
        if output.status.success() {
            let text = String::from_utf8_lossy(&output.stdout);
            for line in text.lines() {
                let trimmed = line.trim();
                if trimmed.is_empty()
                    || !trimmed
                        .chars()
                        .all(|c| c.is_ascii_hexdigit() || c.is_ascii_whitespace())
                {
                    continue;
                }
                let compact: String = trimmed
                    .chars()
                    .filter(|c| !c.is_ascii_whitespace())
                    .collect();
                if compact.len() == 64 {
                    return Ok(compact.to_ascii_lowercase());
                }
            }
            last_error = "certutil returned no SHA-256 line".into();
        } else {
            last_error = "certutil failed to hash the downloaded update".into();
        }
    }
    for mut cmd in candidates {
        let output = match cmd.arg(path).output() {
            Ok(output) => output,
            Err(e) => {
                last_error = format!("sha256: {e}");
                continue;
            }
        };
        if !output.status.success() {
            last_error = "could not hash the downloaded update".into();
            continue;
        }
        let text = String::from_utf8_lossy(&output.stdout);
        if let Some(hash) = text
            .split_whitespace()
            .find(|token| token.len() == 64 && token.chars().all(|c| c.is_ascii_hexdigit()))
        {
            return Ok(hash.to_ascii_lowercase());
        }
        last_error = "sha256 output was empty".into();
    }
    Err(last_error)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_compare_and_checksum_line() {
        assert!(version_newer("0.2.1", "0.2.0"));
        assert!(version_newer("v1.0.0", "0.9.9"));
        assert!(!version_newer("0.2.0", "0.2.0"));
        assert!(!version_newer("0.2.0", "0.3.0"));
        assert!(version_newer("1.0.0", "1.0.0-rc.1"));
        assert!(version_newer("0.3.0", "0.3.0-rc1"));
        assert!(!version_newer("0.3.0-rc1", "0.3.0"));
        assert!(!version_newer("1.0.0-alpha", "1.0.0-alpha.1"));
        assert!(version_newer("1.0.0-alpha.1", "1.0.0-alpha"));
        assert!(version_newer("1.0.0-alpha.beta", "1.0.0-alpha.1"));
        assert!(version_newer("1.0.0-beta.2", "1.0.0-beta"));
        assert!(version_newer("1.0.0-beta.11", "1.0.0-beta.2"));
        assert!(version_newer("1.0.0-rc.1", "1.0.0-beta.11"));
        assert!(!version_newer("1.0.0-rc.2", "1.0.0-rc.10"));
        assert!(!version_newer("1.0.0", "1.0.0+build.5"));
        assert!(!version_newer("1.0.0+build.5", "1.0.0"));
        assert!(!version_newer("1.0.0-rc.1", "1.0.0-rc.1"));
        assert!(!version_newer("0.3", "0.3.0"));
        let sums = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa  coldsteel-linux-x86_64\n";
        assert_eq!(
            checksum_for(sums, "coldsteel-linux-x86_64").as_deref(),
            Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
        );
        assert!(checksum_for(sums, "other").is_none());
    }

    #[test]
    fn sha256_file_hashes_download_cross_platform() {
        let path = std::env::temp_dir().join(format!(
            "coldsteel-update-hash-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::write(&path, b"abc").unwrap();
        assert_eq!(
            sha256_file(&path).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn minisign_signature_verifies_and_rejects_tamper() {
        let dir = std::env::temp_dir().join(format!(
            "coldsteel-update-signature-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("asset");
        let sig = dir.join("asset.minisig");
        fs::write(&file, b"test").unwrap();
        fs::write(&sig, TEST_SIGNATURE).unwrap();
        verify_minisign(&file, &sig).unwrap();
        fs::write(&file, b"tampered").unwrap();
        let err = verify_minisign(&file, &sig).unwrap_err();
        assert!(err.contains("minisign signature"), "{err}");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn replace_file_overwrites_existing_destination() {
        let dir = std::env::temp_dir().join(format!(
            "coldsteel-update-replace-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("download");
        let dest = dir.join("coldsteel.exe");
        std::fs::write(&src, b"new-binary").unwrap();
        std::fs::write(&dest, b"old-binary").unwrap();
        replace_file(&src, &dest).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"new-binary");
        assert_eq!(std::fs::read(&src).unwrap(), b"new-binary");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Two updates in a row, each while the installed exe runs: the backup of
    /// the first must not block the second.
    #[cfg(windows)]
    #[test]
    fn replace_file_handles_running_exe_repeatedly() {
        let dir = std::env::temp_dir().join(format!("coldsteel-update-running-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let src = PathBuf::from(env::var("ComSpec").unwrap());
        let dest = dir.join("coldsteel.exe");
        fs::copy(&src, &dest).unwrap();
        for _ in 0..2 {
            // cmd.exe waits for input for as long as its stdin pipe is open.
            let mut child = Command::new(&dest)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap();
            replace_file(&src, &dest).unwrap();
            assert!(child.try_wait().unwrap().is_none(), "exe was not running");
            assert_eq!(fs::read(&dest).unwrap(), fs::read(&src).unwrap());
            child.kill().unwrap();
            child.wait().unwrap();
        }
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn app_bundle_is_detected_only_around_its_executable() {
        let exe = Path::new("/Applications/ColdSteel.app/Contents/MacOS/coldsteel");
        assert_eq!(app_bundle(exe), Some(Path::new("/Applications/ColdSteel.app")));
        for other in [
            "/usr/local/bin/coldsteel",
            "/x/ColdSteel/Contents/MacOS/coldsteel",
            "/x/ColdSteel.app/Contents/Resources/coldsteel",
            "coldsteel",
        ] {
            assert_eq!(app_bundle(Path::new(other)), None, "{other}");
        }

        let home = Path::new("/Users/user");
        assert_eq!(install_dest(exe, true, home).unwrap(), exe);
        let err = install_dest(exe, false, home).unwrap_err();
        assert!(err.contains("Applications folder"), "{err}");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn resign_bundle_restores_the_seal_after_replacing_the_binary() {
        let dir = std::env::temp_dir().join(format!("coldsteel-update-resign-{}", std::process::id()));
        let bundle = dir.join("ColdSteel.app");
        let exe = bundle.join("Contents/MacOS/coldsteel");
        fs::create_dir_all(exe.parent().unwrap()).unwrap();
        fs::write(
            bundle.join("Contents/Info.plist"),
            include_str!("../packaging/macos/Info.plist"),
        )
        .unwrap();
        let verified = || {
            Command::new("codesign")
                .args(["--verify", "--strict"])
                .arg(&bundle)
                .status()
                .unwrap()
                .success()
        };
        fs::copy(env::current_exe().unwrap(), &exe).unwrap();
        resign_bundle(&bundle).unwrap();
        assert!(verified());
        replace_file(&env::current_exe().unwrap(), &exe).unwrap();
        resign_bundle(&bundle).unwrap();
        assert!(verified());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn parse_release_picks_matching_asset() {
        let body = r#"{
            "tag_name": "v0.3.0",
            "body": "notes",
            "assets": [
                {"name": "coldsteel-linux-x86_64", "browser_download_url": "https://example.test/bin"},
                {"name": "SHA256SUMS", "browser_download_url": "https://example.test/SHA256SUMS"}
            ]
        }"#;
        let release = parse_release(body, "0.2.0", "coldsteel-linux-x86_64").unwrap();
        assert_eq!(release.version, "0.3.0");
        assert!(release.newer);
        assert_eq!(release.asset_url, "https://example.test/bin");
        assert_eq!(release.checksum_url, "https://example.test/SHA256SUMS");
        assert!(release.sha256.is_none());
    }

    #[test]
    fn parse_release_falls_back_to_latest_checksum_url() {
        let body = r#"{
            "tag_name": "v0.3.0",
            "assets": [
                {"name": "coldsteel-linux-x86_64", "browser_download_url": "https://example.test/bin"}
            ]
        }"#;
        let release = parse_release(body, "0.2.0", "coldsteel-linux-x86_64").unwrap();
        assert_eq!(
            release.checksum_url,
            format!("https://github.com/{REPO}/releases/latest/download/SHA256SUMS")
        );
        let not_found = parse_release(r#"{"message":"Not Found"}"#, "0.2.0", "x").unwrap_err();
        assert_eq!(not_found, "no GitHub release is published yet");
    }

    #[test]
    fn install_dest_blocks_package_managed_and_falls_back() {
        let home = Path::new("/home/user");
        let err = install_dest(Path::new("/usr/bin/coldsteel"), false, home).unwrap_err();
        assert!(err.contains("package manager"), "{err}");
        assert!(err.contains("/usr/bin/coldsteel"), "{err}");
        assert_eq!(
            install_dest(Path::new("/home/user/.local/bin/coldsteel"), true, home).unwrap(),
            Path::new("/home/user/.local/bin/coldsteel")
        );
        assert_eq!(
            install_dest(Path::new("/home/user/coldsteel/target/release/coldsteel"), true, home)
                .unwrap(),
            Path::new("/home/user/coldsteel/target/release/coldsteel")
        );
        let fallback = install_dest(Path::new("/srv/readonly/coldsteel"), false, home).unwrap();
        #[cfg(windows)]
        assert_eq!(
            fallback,
            home.join("AppData")
                .join("Local")
                .join("Programs")
                .join("ColdSteel")
                .join("coldsteel.exe")
        );
        #[cfg(not(windows))]
        assert_eq!(fallback, home.join(".local/bin/coldsteel"));
    }

    #[test]
    fn asset_name_matches_release_artifacts() {
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        assert_eq!(asset_name(), "coldsteel-linux-x86_64");
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        assert_eq!(asset_name(), "coldsteel-linux-aarch64");
        #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
        assert_eq!(asset_name(), "coldsteel-windows-x86_64.exe");
        #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
        assert_eq!(asset_name(), "coldsteel-macos-x86_64");
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        assert_eq!(asset_name(), "coldsteel-macos-aarch64");
        #[cfg(not(windows))]
        assert!(!asset_name().ends_with(".exe"));
    }
}

#[cfg(all(test, unix))]
mod server_tests {
    use super::*;
    use serde_json::json;
    use std::collections::HashMap;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex, MutexGuard};
    use std::thread;
    use std::time::Duration;
    use tiny_http::{Header, Response, Server};

    static ENV_LOCK: Mutex<()> = Mutex::new(());
    static NEXT_ID: AtomicUsize = AtomicUsize::new(0);

    struct TestEnv {
        _lock: MutexGuard<'static, ()>,
        old_cache: Option<std::ffi::OsString>,
        root: PathBuf,
    }

    impl TestEnv {
        fn new(tag: &str) -> Self {
            let lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let mut root = env::temp_dir();
            root.push(format!(
                "coldsteel-update-{tag}-{}-{}",
                std::process::id(),
                NEXT_ID.fetch_add(1, Ordering::SeqCst)
            ));
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(&root).unwrap();
            let old_cache = env::var_os("XDG_CACHE_HOME");
            let cache = root.join("cache");
            env::set_var("XDG_CACHE_HOME", &cache);
            TestEnv {
                _lock: lock,
                old_cache,
                root,
            }
        }

        fn path(&self, name: &str) -> PathBuf {
            self.root.join(name)
        }

        fn download_path(&self, asset: &str) -> PathBuf {
            self.root.join("cache").join("coldsteel").join("updates").join(asset)
        }
    }

    impl Drop for TestEnv {
        fn drop(&mut self) {
            match &self.old_cache {
                Some(value) => env::set_var("XDG_CACHE_HOME", value),
                None => env::remove_var("XDG_CACHE_HOME"),
            }
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    type Routes = Arc<Mutex<HashMap<String, (u16, Vec<u8>)>>>;

    struct Fixture {
        base: String,
        routes: Routes,
        hits: Arc<Mutex<Vec<String>>>,
        stop: Arc<AtomicBool>,
        thread: Option<thread::JoinHandle<()>>,
    }

    impl Fixture {
        fn start() -> Self {
            let server = Arc::new(Server::http("127.0.0.1:0").unwrap());
            let port = server.server_addr().to_ip().unwrap().port();
            let routes: Routes = Arc::new(Mutex::new(HashMap::new()));
            let hits = Arc::new(Mutex::new(Vec::new()));
            let stop = Arc::new(AtomicBool::new(false));
            let thread_routes = Arc::clone(&routes);
            let thread_hits = Arc::clone(&hits);
            let thread_stop = Arc::clone(&stop);
            let thread = thread::spawn(move || loop {
                if thread_stop.load(Ordering::SeqCst) {
                    break;
                }
                match server.recv_timeout(Duration::from_millis(20)) {
                    Ok(Some(req)) => {
                        let path = req.url().split('?').next().unwrap_or("").to_string();
                        thread_hits.lock().unwrap().push(path.clone());
                        let found = thread_routes.lock().unwrap().get(&path).cloned();
                        let response = match found {
                            Some((status, body)) => {
                                let ct = if path.ends_with(".json") {
                                    "application/json"
                                } else {
                                    "application/octet-stream"
                                };
                                let header =
                                    Header::from_bytes(&b"Content-Type"[..], ct.as_bytes())
                                        .unwrap();
                                Response::from_data(body)
                                    .with_status_code(status)
                                    .with_header(header)
                            }
                            None => Response::from_data(Vec::new()).with_status_code(404),
                        };
                        let _ = req.respond(response);
                    }
                    Ok(None) => {}
                    Err(_) => break,
                }
            });
            Fixture {
                base: format!("http://127.0.0.1:{port}"),
                routes,
                hits,
                stop,
                thread: Some(thread),
            }
        }

        fn route(&self, path: &str, status: u16, body: Vec<u8>) {
            self.routes
                .lock()
                .unwrap()
                .insert(path.to_string(), (status, body));
        }

        fn release_json(&self, tag: &str, asset: &str, sums_url: &str) {
            let body = json!({
                "tag_name": tag,
                "body": "notes",
                "assets": [
                    {"name": asset, "browser_download_url": format!("{}/bin", self.base)},
                    {"name": "SHA256SUMS", "browser_download_url": sums_url},
                ]
            });
            self.route("/release.json", 200, body.to_string().into_bytes());
        }

        fn hits(&self) -> Vec<String> {
            self.hits.lock().unwrap().clone()
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::SeqCst);
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }

    fn sha256_hex(bytes: &[u8], dir: &Path) -> String {
        let path = dir.join("hash-input.bin");
        fs::write(&path, bytes).unwrap();
        sha256_file(&path).unwrap()
    }

    #[test]
    fn check_from_install_happy_path() {
        let env = TestEnv::new("happy");
        let fixture = Fixture::start();
        let asset = asset_name();
        let binary = b"test".to_vec();
        let hash = sha256_hex(&binary, &env.root);
        fixture.route("/SHA256SUMS", 200, format!("{hash}  {asset}\n").into_bytes());
        fixture.route("/bin", 200, binary.clone());
        fixture.route("/bin.minisig", 200, TEST_SIGNATURE.as_bytes().to_vec());
        fixture.release_json("v9.9.9", &asset, &format!("{}/SHA256SUMS", fixture.base));

        let release = check_from(&format!("{}/release.json", fixture.base)).unwrap();
        assert_eq!(release.version, "9.9.9");
        assert!(release.newer);
        assert_eq!(release.asset_name, asset);
        assert_eq!(release.sha256.as_deref(), Some(hash.as_str()));

        let dest = env.path("coldsteel");
        fs::write(&dest, b"old-binary").unwrap();
        let message = install_to(&release, &dest, false).unwrap();
        assert!(message.contains("installed 9.9.9"), "{message}");
        assert!(message.contains(&dest.display().to_string()), "{message}");
        assert_eq!(fs::read(&dest).unwrap(), binary);
        assert_ne!(fs::metadata(&dest).unwrap().permissions().mode() & 0o111, 0);
        assert!(!env.download_path(&asset).exists());
        assert!(!env.download_path(&format!("{asset}.minisig")).exists());
        assert!(fixture.hits().iter().any(|hit| hit == "/bin"));
        assert!(fixture.hits().iter().any(|hit| hit == "/bin.minisig"));
    }

    #[test]
    fn install_rejects_wrong_minisign_signature() {
        let env = TestEnv::new("badsig");
        let fixture = Fixture::start();
        let asset = asset_name();
        let binary = b"tampered-binary".to_vec();
        let hash = sha256_hex(&binary, &env.root);
        fixture.route("/SHA256SUMS", 200, format!("{hash}  {asset}\n").into_bytes());
        fixture.route("/bin", 200, binary);
        fixture.route("/bin.minisig", 200, TEST_SIGNATURE.as_bytes().to_vec());
        fixture.release_json("v9.9.9", &asset, &format!("{}/SHA256SUMS", fixture.base));

        let release = check_from(&format!("{}/release.json", fixture.base)).unwrap();
        let dest = env.path("coldsteel");
        fs::write(&dest, b"old-binary").unwrap();
        let err = install_to(&release, &dest, false).unwrap_err();
        assert!(err.contains("minisign signature"), "{err}");
        assert_eq!(fs::read(&dest).unwrap(), b"old-binary");
        assert!(!env.download_path(&asset).exists());
        assert!(!env.download_path(&format!("{asset}.minisig")).exists());
    }

    #[test]
    fn install_requires_minisign_signature() {
        let env = TestEnv::new("nosig");
        let fixture = Fixture::start();
        let asset = asset_name();
        let binary = b"test".to_vec();
        let hash = sha256_hex(&binary, &env.root);
        fixture.route("/SHA256SUMS", 200, format!("{hash}  {asset}\n").into_bytes());
        fixture.route("/bin", 200, binary);
        fixture.release_json("v9.9.9", &asset, &format!("{}/SHA256SUMS", fixture.base));

        let release = check_from(&format!("{}/release.json", fixture.base)).unwrap();
        let dest = env.path("coldsteel");
        fs::write(&dest, b"old-binary").unwrap();
        let err = install_to(&release, &dest, false).unwrap_err();
        assert!(err.contains("minisign signature"), "{err}");
        assert_eq!(fs::read(&dest).unwrap(), b"old-binary");
        assert!(!env.download_path(&asset).exists());
    }

    #[test]
    fn install_checksum_mismatch_keeps_dest() {
        let env = TestEnv::new("mismatch");
        let fixture = Fixture::start();
        let asset = asset_name();
        let expected_bytes = b"expected-binary";
        let hash = sha256_hex(expected_bytes, &env.root);
        fixture.route("/SHA256SUMS", 200, format!("{hash}  {asset}\n").into_bytes());
        fixture.route("/bin", 200, b"tampered-binary".to_vec());
        fixture.route("/bin.minisig", 200, TEST_SIGNATURE.as_bytes().to_vec());
        fixture.release_json("v9.9.9", &asset, &format!("{}/SHA256SUMS", fixture.base));

        let release = check_from(&format!("{}/release.json", fixture.base)).unwrap();
        let dest = env.path("coldsteel");
        fs::write(&dest, b"old-binary").unwrap();
        let err = install_to(&release, &dest, false).unwrap_err();
        assert!(err.contains("SHA-256"), "{err}");
        assert_eq!(fs::read(&dest).unwrap(), b"old-binary");
        assert!(!env.download_path(&asset).exists());
    }

    #[test]
    fn missing_checksum_fails_before_download() {
        let env = TestEnv::new("nochecksum");
        let fixture = Fixture::start();
        let asset = asset_name();
        let body = json!({
            "tag_name": "v9.9.9",
            "assets": [
                {"name": asset, "browser_download_url": format!("{}/bin", fixture.base)}
            ]
        });
        fixture.route("/bin", 200, b"new-binary".to_vec());
        let release = parse_release(&body.to_string(), "0.2.0", &asset).unwrap();
        assert!(release.sha256.is_none());

        let dest = env.path("coldsteel");
        fs::write(&dest, b"old-binary").unwrap();
        let err = install_to(&release, &dest, false).unwrap_err();
        assert!(err.contains("SHA256SUMS"), "{err}");
        assert!(!fixture.hits().iter().any(|hit| hit == "/bin"));
        assert_eq!(fs::read(&dest).unwrap(), b"old-binary");
    }

    #[test]
    fn check_from_errors_when_sha256sums_missing_or_incomplete() {
        let fixture = Fixture::start();
        let asset = asset_name();
        fixture.release_json("v9.9.9", &asset, &format!("{}/missing-sums", fixture.base));
        let err = check_from(&format!("{}/release.json", fixture.base)).unwrap_err();
        assert!(err.contains("SHA256SUMS"), "{err}");

        fixture.route("/SHA256SUMS", 200, b"deadbeef  some-other-file\n".to_vec());
        fixture.release_json("v9.9.9", &asset, &format!("{}/SHA256SUMS", fixture.base));
        let err = check_from(&format!("{}/release.json", fixture.base)).unwrap_err();
        assert!(err.contains("SHA256SUMS has no entry"), "{err}");
    }

    #[test]
    fn install_is_noop_when_not_newer() {
        let env = TestEnv::new("nonewer");
        let fixture = Fixture::start();
        let asset = asset_name();
        let hash = sha256_hex(b"binary", &env.root);
        fixture.route("/SHA256SUMS", 200, format!("{hash}  {asset}\n").into_bytes());
        fixture.route("/bin", 200, b"binary".to_vec());
        fixture.release_json("v0.0.1", &asset, &format!("{}/SHA256SUMS", fixture.base));

        let release = check_from(&format!("{}/release.json", fixture.base)).unwrap();
        assert!(!release.newer);
        let dest = env.path("coldsteel");
        fs::write(&dest, b"old-binary").unwrap();
        let message = install_to(&release, &dest, false).unwrap();
        assert!(message.contains("already on"), "{message}");
        assert_eq!(fs::read(&dest).unwrap(), b"old-binary");
        assert!(!fixture.hits().iter().any(|hit| hit == "/bin"));
    }

    #[test]
    fn check_from_maps_404_to_no_release() {
        let fixture = Fixture::start();
        let err = check_from(&format!("{}/release.json", fixture.base)).unwrap_err();
        assert_eq!(err, "no GitHub release is published yet");
    }
}
