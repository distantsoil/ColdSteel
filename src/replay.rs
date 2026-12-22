//! Manual instant replay. No game detection: the user turns the buffer on
//! or off and saves a clip with a hotkey or `coldsteel replay save`.

use std::env;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::config::config_dir;

const DEFAULT_SECONDS: u32 = 30;
const DEFAULT_POST_SECONDS: u32 = 5;
const DEFAULT_FPS: u32 = 60;
/// Extra time past the post-roll delay for the detached save command (8s timeout + slack).
const PENDING_MARKER_GRACE_MS: u64 = 12_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReplayConfig {
    pub enabled: bool,
    pub seconds: u32,
    pub post_seconds: u32,
    pub fps: u32,
    pub audio: bool,
    pub dir: Option<String>,
}

impl Default for ReplayConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            seconds: DEFAULT_SECONDS,
            post_seconds: DEFAULT_POST_SECONDS,
            fps: DEFAULT_FPS,
            audio: true,
            dir: None,
        }
    }
}

impl ReplayConfig {
    fn clamp(&mut self) {
        self.seconds = self.seconds.clamp(5, 300);
        self.post_seconds = self.post_seconds.clamp(0, 30);
        self.fps = self.fps.clamp(15, 144);
    }

    pub fn output_dir(&self) -> PathBuf {
        if let Some(dir) = &self.dir {
            if !dir.is_empty() {
                return PathBuf::from(dir);
            }
        }
        videos_dir().join("ColdSteel")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplayStatus {
    pub available: bool,
    pub running: bool,
    pub ready: bool,
    pub enabled: bool,
    pub seconds: u32,
    pub post_seconds: u32,
    pub dir: PathBuf,
    pub backend: String,
    pub error: Option<String>,
}

pub fn config_path() -> PathBuf {
    config_dir().join("replay.json")
}

pub fn load_config() -> ReplayConfig {
    let mut cfg: ReplayConfig = fs::read_to_string(config_path())
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default();
    cfg.clamp();
    cfg
}

pub fn save_config(cfg: &ReplayConfig) -> Result<(), String> {
    save_config_at(&config_path(), cfg)
}

fn save_config_at(path: &Path, cfg: &ReplayConfig) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
    }
    let mut cfg = cfg.clone();
    cfg.clamp();
    let text = serde_json::to_string_pretty(&cfg).map_err(|e| e.to_string())?;
    let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
    fs::write(&tmp, text).map_err(|e| format!("write {}: {e}", tmp.display()))?;
    if let Err(first) = fs::rename(&tmp, path) {
        // Windows cannot replace an existing destination with rename; retry.
        if fs::remove_file(path).is_ok() {
            fs::rename(&tmp, path).map_err(|e| {
                let _ = fs::remove_file(&tmp);
                format!("replace {}: {e}", path.display())
            })
        } else {
            let _ = fs::remove_file(&tmp);
            Err(format!("replace {}: {first}", path.display()))
        }
    } else {
        Ok(())
    }
}

pub fn status() -> ReplayStatus {
    cleanup_stale_pending_marker();
    let cfg = load_config();
    let backend = backend_name();
    let running = recorder_pid().is_some();
    let ready = running && ipc_path().exists();
    ReplayStatus {
        available: backend.is_some(),
        running,
        ready,
        enabled: cfg.enabled,
        seconds: cfg.seconds,
        post_seconds: cfg.post_seconds,
        dir: cfg.output_dir(),
        backend: backend.unwrap_or_else(|| "none".into()),
        error: if backend_name().is_none() {
            Some("install gpu-screen-recorder to use instant replay".into())
        } else if running && !ready {
            Some("Approve the screen capture prompt to start replay".into())
        } else {
            None
        },
    }
}

pub fn set_enabled(on: bool) -> Result<ReplayStatus, String> {
    let mut cfg = load_config();
    if on {
        start()?;
        cfg.enabled = true;
        if let Err(e) = save_config(&cfg) {
            let _ = stop();
            return Err(e);
        }
    } else {
        cfg.enabled = false;
        save_config(&cfg)?;
        stop()?;
    }
    Ok(status())
}

pub fn toggle() -> Result<ReplayStatus, String> {
    if recorder_pid().is_some() {
        set_enabled(false)
    } else {
        set_enabled(true)
    }
}

fn apply_config(
    mut cfg: ReplayConfig,
    seconds: Option<u32>,
    post_seconds: Option<u32>,
    fps: Option<u32>,
    audio: Option<bool>,
    dir: Option<String>,
) -> ReplayConfig {
    if let Some(seconds) = seconds {
        cfg.seconds = seconds;
    }
    if let Some(post_seconds) = post_seconds {
        cfg.post_seconds = post_seconds;
    }
    if let Some(fps) = fps {
        cfg.fps = fps;
    }
    if let Some(audio) = audio {
        cfg.audio = audio;
    }
    if let Some(dir) = dir {
        let dir = dir.trim();
        cfg.dir = if dir.is_empty() {
            None
        } else {
            Some(dir.to_string())
        };
    }
    cfg.clamp();
    cfg
}

pub fn configure(
    seconds: Option<u32>,
    post_seconds: Option<u32>,
    fps: Option<u32>,
    audio: Option<bool>,
    dir: Option<String>,
) -> Result<ReplayStatus, String> {
    let cfg = apply_config(load_config(), seconds, post_seconds, fps, audio, dir);
    save_config(&cfg)?;
    cleanup_stale_pending_marker();
    if recorder_pid().is_some() {
        stop()?;
        start()?;
    }
    Ok(status())
}

/// Start the detached replay recorder. The recorder runs in its own process
/// group (`process_group(0)`) on purpose: it must survive the GUI exiting so
/// desktop shortcuts and the replay buffer keep working; stop it explicitly
/// with [`stop`] / `coldsteel replay off`.
pub fn start() -> Result<(), String> {
    if recorder_pid().is_some() && ipc_path().exists() {
        return Ok(());
    }
    if recorder_pid().is_some() {
        stop()?;
    }
    let backend = backend_name().ok_or_else(|| {
        "gpu-screen-recorder is not installed. On Arch: sudo pacman -S gpu-screen-recorder".to_string()
    })?;
    let mut cfg = load_config();
    cfg.clamp();
    let dir = cfg.output_dir();
    fs::create_dir_all(&dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    let log_path = config_dir().join("replay.log");
    if let Some(parent) = log_path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
    }
    let log = fs::File::create(&log_path).map_err(|e| format!("create {}: {e}", log_path.display()))?;
    let sock = ipc_path();
    let _ = fs::remove_file(&sock);
    let mut last_error = String::new();
    for capture in capture_targets(&backend) {
        match spawn_recorder(&backend, &cfg, &dir, &sock, capture, &log) {
            Ok(pid) => {
                let pid_i32 = pid as i32;
                if *capture == "portal" {
                    // Wait briefly for the portal request to launch without blocking on approval.
                    let deadline = std::time::Instant::now() + Duration::from_millis(400);
                    while std::time::Instant::now() < deadline {
                        if !process_alive(pid_i32) || sock.exists() {
                            break;
                        }
                        thread::sleep(Duration::from_millis(25));
                    }
                    if process_alive(pid_i32) {
                        fs::write(pid_path(), pid.to_string())
                            .map_err(|e| format!("write replay pid: {e}"))?;
                        return Ok(());
                    }
                    last_error = "portal capture did not start".into();
                    continue;
                }
                fs::write(pid_path(), pid.to_string())
                    .map_err(|e| format!("write replay pid: {e}"))?;
                if wait_until_ready(pid_i32, &sock, Duration::from_secs(3)) {
                    return Ok(());
                }
                kill_pid(pid_i32);
                let _ = fs::remove_file(pid_path());
                let _ = fs::remove_file(&sock);
                last_error = format!("{backend} did not become ready with -w {capture}");
            }
            Err(e) => last_error = e,
        }
    }
    Err(if last_error.is_empty() {
        "could not start instant replay".into()
    } else {
        last_error
    })
}

pub fn stop() -> Result<(), String> {
    #[cfg(unix)]
    {
        let marker = pending_marker_path();
        if let Ok(bytes) = fs::read(&marker) {
            if let Ok(pending) = serde_json::from_slice::<PendingMarker>(&bytes) {
                // Delayed helpers run as their own process group; cancel the
                // whole group so a stale helper cannot SIGUSR1 a recycled PID.
                if pending.owner_pid > 1
                    && pending.owner_pid <= i32::MAX as u32
                    && marker_owner_alive(pending.owner_pid)
                {
                    unsafe {
                        libc::kill(-(pending.owner_pid as i32), libc::SIGTERM);
                    }
                }
            }
        }
        let _ = fs::remove_file(&marker);
    }
    if let Some(pid) = recorder_pid() {
        kill_pid(pid);
    }
    let _ = fs::remove_file(pid_path());
    let _ = fs::remove_file(ipc_path());
    Ok(())
}

pub fn save() -> Result<String, String> {
    cleanup_stale_pending_marker();
    let pid = recorder_pid().ok_or_else(|| "instant replay is off".to_string())?;
    let sock = ipc_path();
    if !sock.exists() {
        return Err("replay is waiting for screen-capture permission".into());
    }
    let post_seconds = load_config().post_seconds;
    if post_seconds == 0 {
        return trigger_save(pid, &sock);
    }
    // Cross-process guard: a marker file so concurrent CLI/GUI saves cannot stack.
    let marker = pending_marker_path();
    let now_ms = now_unix_ms();
    let initial = PendingMarker {
        owner_pid: std::process::id(),
        target_pid: pid,
        created_ms: now_ms,
        timeout_ms: u64::from(post_seconds) * 1000 + PENDING_MARKER_GRACE_MS,
    };
    let mut created = create_pending_marker(&marker, &initial)?;
    if !created {
        let _ = cleanup_stale_pending_marker_at(&marker, now_ms);
        created = create_pending_marker(&marker, &initial)?;
        if !created {
            return Err("a clip save is already pending".into());
        }
    }
    #[cfg(unix)]
    {
        // The helper must outlive a short-lived CLI process, so run it detached.
        let child_pid = match spawn_delayed_save(pid, &sock, post_seconds, &marker) {
            Ok(child_pid) => child_pid,
            Err(error) => {
                let _ = fs::remove_file(&marker);
                return Err(error);
            }
        };
        // The marker now belongs to the detached helper so a crash is detected promptly.
        let owned = PendingMarker {
            owner_pid: child_pid,
            ..initial
        };
        if let Err(error) = update_pending_marker_owner(&marker, &owned) {
            kill_pid(child_pid as i32);
            let _ = fs::remove_file(&marker);
            return Err(error);
        }
        Ok(format!("Saving clip in {post_seconds}s…"))
    }
    #[cfg(not(unix))]
    {
        thread::spawn(move || {
            thread::sleep(Duration::from_secs(post_seconds as u64));
            if let Err(error) = trigger_save(pid, &sock) {
                eprintln!("coldsteel: replay save failed: {error}");
            }
            let _ = fs::remove_file(&marker);
        });
        Ok(format!("Saving clip in {post_seconds}s…"))
    }
}

fn pending_marker_path() -> PathBuf {
    config_dir().join("replay.pending")
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct PendingMarker {
    /// PID of the process responsible for removing the marker (helper, or this process on Windows).
    owner_pid: u32,
    /// Replay recorder PID the delayed save will target.
    target_pid: i32,
    created_ms: u64,
    timeout_ms: u64,
}

fn now_unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

fn marker_owner_alive(owner_pid: u32) -> bool {
    #[cfg(unix)]
    {
        if owner_pid == 0 || owner_pid > i32::MAX as u32 {
            return false;
        }
        process_alive(owner_pid as i32)
    }
    #[cfg(not(unix))]
    {
        // No portable PID probe here; expiration bounds stale markers on non-Unix.
        let _ = owner_pid;
        true
    }
}

fn pending_marker_stale_bytes(bytes: &[u8], now_ms: u64) -> bool {
    let Ok(marker) = serde_json::from_slice::<PendingMarker>(bytes) else {
        return true;
    };
    let expires_ms = marker.created_ms.saturating_add(marker.timeout_ms);
    marker.target_pid <= 0
        || now_ms >= expires_ms
        || !marker_owner_alive(marker.owner_pid)
}

fn create_pending_marker(path: &Path, marker: &PendingMarker) -> Result<bool, String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
    }
    let mut file = match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
    {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => return Ok(false),
        Err(e) => return Err(format!("create {}: {e}", path.display())),
    };
    let body = serde_json::to_vec(marker).map_err(|e| e.to_string())?;
    if let Err(e) = file.write_all(&body) {
        let _ = fs::remove_file(path);
        return Err(format!("write {}: {e}", path.display()));
    }
    Ok(true)
}

#[cfg(unix)]
fn update_pending_marker_owner(path: &Path, marker: &PendingMarker) -> Result<(), String> {
    let body = serde_json::to_vec(marker).map_err(|e| e.to_string())?;
    let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
    fs::write(&tmp, &body).map_err(|e| format!("write {}: {e}", tmp.display()))?;
    fs::rename(&tmp, path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("replace {}: {e}", path.display())
    })
}

/// Remove a pending-save marker when its timeout elapsed or its owner process is gone.
fn cleanup_stale_pending_marker_at(path: &Path, now_ms: u64) -> bool {
    let Ok(bytes) = fs::read(path) else {
        return false;
    };
    if bytes.is_empty() {
        // create_pending_marker claims the filename before writing JSON; do not
        // delete a just-created empty marker out from under a concurrent save.
        let mtime_ms = fs::metadata(path)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
            .unwrap_or(0);
        if now_ms.saturating_sub(mtime_ms) < 2_000 {
            return false;
        }
    }
    if !pending_marker_stale_bytes(&bytes, now_ms) {
        return false;
    }
    // Re-check before deleting so a marker just recreated by a concurrent save survives.
    if fs::read(path).ok().as_deref() != Some(bytes.as_slice()) {
        return false;
    }
    fs::remove_file(path).is_ok()
}

fn cleanup_stale_pending_marker() {
    let _ = cleanup_stale_pending_marker_at(&pending_marker_path(), now_unix_ms());
}

#[cfg(unix)]
fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

#[cfg(unix)]
fn spawn_delayed_save(pid: i32, sock: &Path, delay: u32, marker: &Path) -> Result<u32, String> {
    let fallback = format!(
        "[ -S {sock_arg} ] && kill -USR1 {pid}",
        sock_arg = shell_quote(&sock.to_string_lossy())
    );
    let save = match find_command("gsr-cli") {
        Some(cli) => format!(
            "{} -ipc {} save-replay || {{ {fallback}; }}",
            shell_quote(&cli.to_string_lossy()),
            shell_quote(&sock.to_string_lossy())
        ),
        None => fallback,
    };
    let save = if command_exists("timeout") {
        format!("timeout 8 sh -c {}", shell_quote(&save))
    } else {
        save
    };
    let script = format!(
        "sleep {delay} && ({save}); rm -f {}",
        shell_quote(&marker.to_string_lossy())
    );
    let mut cmd = Command::new("/bin/sh");
    cmd.args(["-c", &script])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("start delayed save: {e}"))?;
    let child_pid = child.id();
    thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(child_pid)
}

fn trigger_save(pid: i32, sock: &Path) -> Result<String, String> {
    if let Some(cli) = find_command("gsr-cli").filter(|_| sock.exists()) {
        let sock_arg = sock.to_str().unwrap_or("");
        let output = if command_exists("timeout") {
            Command::new("timeout")
                .arg("8")
                .arg(&cli)
                .args(["-ipc", sock_arg, "save-replay"])
                .output()
        } else {
            Command::new(&cli)
                .args(["-ipc", sock_arg, "save-replay"])
                .output()
        }
        .map_err(|e| format!("gsr-cli: {e}"))?;
        if output.status.success() {
            let path = String::from_utf8_lossy(&output.stdout).trim().to_string();
            return Ok(if path.is_empty() {
                "replay saved".into()
            } else {
                path
            });
        }
    }
    #[cfg(unix)]
    {
        let rc = unsafe { libc::kill(pid, libc::SIGUSR1) };
        if rc != 0 {
            return Err("could not signal the replay recorder".into());
        }
        return Ok("replay save requested".into());
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        Err("instant replay requires Linux".into())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedClip {
    pub path: PathBuf,
    pub name: String,
    pub size: u64,
    pub modified: u64,
}

pub fn list_clips() -> Vec<SavedClip> {
    list_clips_in(&load_config().output_dir())
}

fn list_clips_in(dir: &Path) -> Vec<SavedClip> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut clips: Vec<SavedClip> = entries
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| {
            let path = entry.path();
            let meta = fs::metadata(&path).ok()?;
            if !meta.is_file() {
                return None;
            }
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| e.to_ascii_lowercase())?;
            if !matches!(ext.as_str(), "mp4" | "mkv" | "mov" | "webm") {
                return None;
            }
            let modified = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0);
            Some(SavedClip {
                path,
                name: entry.file_name().to_string_lossy().into_owned(),
                size: meta.len(),
                modified,
            })
        })
        .collect();
    clips.sort_by(|a, b| b.modified.cmp(&a.modified).then_with(|| a.name.cmp(&b.name)));
    clips
}

pub fn open_path(path: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        let mut child = Command::new("xdg-open")
            .arg(path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("xdg-open {}: {e}", path.display()))?;
        thread::spawn(move || {
            let _ = child.wait();
        });
        Ok(())
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Err("opening files requires Linux".into())
    }
}

pub fn open_folder() -> Result<(), String> {
    open_path(&load_config().output_dir())
}

fn spawn_recorder(
    backend: &str,
    cfg: &ReplayConfig,
    dir: &Path,
    sock: &Path,
    capture: &str,
    log: &fs::File,
) -> Result<u32, String> {
    let backend_path = find_command(backend).unwrap_or_else(|| PathBuf::from(backend));
    let buffer = cfg.seconds.saturating_add(cfg.post_seconds);
    let mut cmd = Command::new(backend_path);
    apply_desktop_env(&mut cmd);
    cmd.args([
        "-w",
        capture,
        "-f",
        &cfg.fps.to_string(),
        "-c",
        "mp4",
        "-r",
        &buffer.to_string(),
        "-o",
    ])
    .arg(dir)
    .args(["-ipc", sock.to_str().unwrap_or("/tmp/coldsteel-replay.sock")])
    .stdin(Stdio::null())
    .stdout(Stdio::from(log.try_clone().map_err(|e| e.to_string())?))
    .stderr(Stdio::from(log.try_clone().map_err(|e| e.to_string())?));
    if capture == "portal" {
        let token = portal_token_path();
        cmd.args(["-restore-portal-session", "yes"]);
        if let Some(token) = token.to_str() {
            cmd.args(["-portal-session-token-filepath", token]);
        }
    }
    if cfg.audio {
        cmd.args(["-a", "default_output"]);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let child = cmd.spawn().map_err(|e| format!("start {backend}: {e}"))?;
    let pid = child.id();
    thread::spawn(move || {
        let mut child = child;
        let _ = child.wait();
    });
    Ok(pid)
}

fn capture_targets(backend: &str) -> &'static [&'static str] {
    let wayland = desktop_var("WAYLAND_DISPLAY").is_some()
        || desktop_var("XDG_SESSION_TYPE").as_deref() == Some("wayland");
    if wayland && !kms_helper_has_cap(backend) {
        &["portal", "screen"]
    } else {
        &["screen", "portal"]
    }
}

/// gpu-screen-recorder uses gsr-kms-server for direct capture; without the
/// cap it triggers a polkit password prompt, so prefer the desktop portal.
fn kms_helper_has_cap(backend: &str) -> bool {
    let mut helpers = Vec::new();
    if let Some(dir) = Path::new(backend).parent() {
        helpers.push(dir.join("gsr-kms-server"));
    }
    if let Some(path) = find_command("gsr-kms-server") {
        helpers.push(path);
    }
    helpers.iter().any(|helper| {
        Command::new("getcap")
            .arg(helper)
            .output()
            .map(|out| String::from_utf8_lossy(&out.stdout).contains("cap_sys_admin"))
            .unwrap_or(false)
    })
}

fn apply_desktop_env(cmd: &mut Command) {
    for key in [
        "DISPLAY",
        "WAYLAND_DISPLAY",
        "XAUTHORITY",
        "XDG_RUNTIME_DIR",
        "XDG_CURRENT_DESKTOP",
        "XDG_SESSION_TYPE",
        "XDG_SESSION_DESKTOP",
        "DBUS_SESSION_BUS_ADDRESS",
    ] {
        let current = env::var(key).ok();
        let missing = current.as_deref().unwrap_or("").is_empty()
            || (key == "XDG_SESSION_TYPE" && current.as_deref() == Some("tty"));
        if missing {
            if let Some(value) = systemd_user_env().get(key).cloned() {
                cmd.env(key, value);
            }
        }
    }
}

fn desktop_var(key: &str) -> Option<String> {
    if let Ok(value) = env::var(key) {
        if !value.is_empty() {
            return Some(value);
        }
    }
    systemd_user_env().get(key).cloned()
}

fn systemd_user_env() -> std::collections::HashMap<String, String> {
    let mut map = std::collections::HashMap::new();
    let Ok(output) = Command::new("systemctl")
        .args(["--user", "show-environment"])
        .output()
    else {
        return map;
    };
    if !output.status.success() {
        return map;
    }
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        if let Some((key, value)) = line.split_once('=') {
            map.insert(key.to_string(), value.to_string());
        }
    }
    map
}

fn backend_name() -> Option<String> {
    find_command("gpu-screen-recorder").map(|path| path.to_string_lossy().into_owned())
}

fn command_exists(name: &str) -> bool {
    find_command(name).is_some()
}

fn find_command(name: &str) -> Option<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(paths) = env::var_os("PATH") {
        dirs.extend(env::split_paths(&paths));
    }
    if let Ok(home) = env::var("HOME") {
        dirs.push(PathBuf::from(home).join(".local/bin"));
    }
    dirs.push(PathBuf::from("/usr/bin"));
    dirs.into_iter()
        .map(|dir| dir.join(name))
        .find(|path| path.is_file())
}

fn portal_token_path() -> PathBuf {
    config_dir().join("replay-portal.token")
}

fn pid_path() -> PathBuf {
    config_dir().join("replay.pid")
}

fn ipc_path() -> PathBuf {
    env::var("XDG_RUNTIME_DIR")
        .ok()
        .filter(|s| !s.is_empty())
        .map(|dir| PathBuf::from(dir).join("coldsteel-replay.sock"))
        .unwrap_or_else(|| config_dir().join("replay.sock"))
}

fn recorder_pid() -> Option<i32> {
    let text = fs::read_to_string(pid_path()).ok()?;
    let pid: i32 = text.trim().parse().ok()?;
    if process_alive(pid) && is_recorder_process(pid) {
        Some(pid)
    } else {
        let _ = fs::remove_file(pid_path());
        None
    }
}

/// Guard against PID reuse: only treat a live PID as ours if it is actually
/// gpu-screen-recorder (otherwise `stop()` could kill an unrelated process).
fn is_recorder_process(pid: i32) -> bool {
    #[cfg(unix)]
    {
        let comm = fs::read_to_string(format!("/proc/{pid}/comm")).unwrap_or_default();
        if comm.trim().starts_with("gpu-screen-rec") {
            return true;
        }
        let cmdline = fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
        let first = cmdline.split(|b| *b == 0).next().unwrap_or_default();
        let first = String::from_utf8_lossy(first);
        Path::new(first.as_ref())
            .file_name()
            .map(|name| name == "gpu-screen-recorder")
            .unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        false
    }
}

fn wait_until_ready(pid: i32, sock: &Path, timeout: Duration) -> bool {
    let start = std::time::Instant::now();
    while start.elapsed() < timeout {
        if sock.exists() && process_alive(pid) {
            return true;
        }
        if !process_alive(pid) {
            return false;
        }
        thread::sleep(Duration::from_millis(50));
    }
    sock.exists() && process_alive(pid)
}

fn kill_pid(pid: i32) {
    #[cfg(unix)]
    {
        unsafe {
            libc::kill(pid, libc::SIGINT);
        }
        for _ in 0..20 {
            if !process_alive(pid) {
                return;
            }
            thread::sleep(Duration::from_millis(50));
        }
        unsafe {
            libc::kill(pid, libc::SIGTERM);
        }
        for _ in 0..10 {
            if !process_alive(pid) {
                return;
            }
            thread::sleep(Duration::from_millis(50));
        }
        unsafe {
            libc::kill(pid, libc::SIGKILL);
        }
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
    }
}

fn process_alive(pid: i32) -> bool {
    #[cfg(unix)]
    {
        unsafe { libc::kill(pid, 0) == 0 }
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        false
    }
}

fn videos_dir() -> PathBuf {
    if let Ok(dir) = env::var("XDG_VIDEOS_DIR") {
        if !dir.is_empty() {
            return PathBuf::from(dir);
        }
    }
    let home = env::var("HOME").unwrap_or_else(|_| ".".into());
    PathBuf::from(home).join("Videos")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replay_config_clamps_and_defaults() {
        let mut cfg = ReplayConfig {
            enabled: true,
            seconds: 1,
            post_seconds: 99,
            fps: 5,
            audio: true,
            dir: None,
        };
        cfg.clamp();
        assert_eq!(cfg.seconds, 5);
        assert_eq!(cfg.post_seconds, 30);
        assert_eq!(cfg.fps, 15);
        assert_eq!(ReplayConfig::default().post_seconds, 5);
        assert!(ReplayConfig::default().output_dir().ends_with("ColdSteel"));
    }

    #[test]
    fn configure_applies_values_and_clamps() {
        let base = ReplayConfig::default();
        let cfg = apply_config(
            base.clone(),
            Some(1),
            Some(31),
            Some(500),
            Some(false),
            Some(" /tmp/clips ".into()),
        );
        assert_eq!(cfg.seconds, 5);
        assert_eq!(cfg.post_seconds, 30);
        assert_eq!(cfg.fps, 144);
        assert!(!cfg.audio);
        assert_eq!(cfg.dir.as_deref(), Some("/tmp/clips"));

        let cfg = apply_config(
            base.clone(),
            Some(999),
            Some(0),
            Some(1),
            None,
            Some("   ".into()),
        );
        assert_eq!(cfg.seconds, 300);
        assert_eq!(cfg.post_seconds, 0);
        assert_eq!(cfg.fps, 15);
        assert!(cfg.audio);
        assert_eq!(cfg.dir, None);
        assert!(cfg.output_dir().ends_with("ColdSteel"));

        let mut base = base;
        base.dir = Some("/tmp/old".into());
        let cfg = apply_config(base, None, None, None, None, Some(String::new()));
        assert_eq!(cfg.dir, None);
        assert_eq!(cfg.seconds, DEFAULT_SECONDS);
        assert_eq!(cfg.post_seconds, DEFAULT_POST_SECONDS);
        assert_eq!(cfg.fps, DEFAULT_FPS);
    }

    #[test]
    fn list_clips_filters_and_sorts() {
        let dir = std::env::temp_dir().join(format!(
            "coldsteel-clips-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("dir.mp4")).unwrap();
        for (name, bytes, secs) in [
            ("a.mp4", 1u64, 100u64),
            ("b.MKV", 2, 200),
            ("c.mov", 3, 200),
            ("d.webm", 4, 50),
            ("notes.txt", 5, 300),
        ] {
            let path = dir.join(name);
            fs::write(&path, vec![0u8; bytes as usize]).unwrap();
            let file = fs::File::options()
                .write(true)
                .truncate(false)
                .open(&path)
                .unwrap();
            file.set_modified(UNIX_EPOCH + Duration::from_secs(secs))
                .unwrap();
        }
        let clips = list_clips_in(&dir);
        let names: Vec<&str> = clips.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["b.MKV", "c.mov", "a.mp4", "d.webm"]);
        assert_eq!(clips[0].size, 2);
        assert_eq!(clips[0].modified, 200);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_config_is_atomic_and_round_trips() {
        let path = std::env::temp_dir().join(format!(
            "coldsteel-replay-test-{}.json",
            std::process::id()
        ));
        let _ = fs::remove_file(&path);
        let cfg = ReplayConfig {
            enabled: true,
            seconds: 900,
            post_seconds: 31,
            fps: 1,
            audio: false,
            dir: Some("/tmp/clips".into()),
        };
        save_config_at(&path, &cfg).unwrap();
        let saved: ReplayConfig =
            serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(saved.seconds, 300);
        assert_eq!(saved.post_seconds, 30);
        assert_eq!(saved.fps, 15);
        assert!(!saved.audio);
        assert!(saved.enabled);
        assert_eq!(saved.dir.as_deref(), Some("/tmp/clips"));
        let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
        assert!(!tmp.exists());
        let _ = fs::remove_file(&path);
    }

    fn temp_marker(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "coldsteel-replay-{name}-{}-{}.pending",
            std::process::id(),
            now_unix_ms()
        ))
    }

    #[test]
    fn active_pending_marker_blocks_double_save() {
        let path = temp_marker("active");
        let _ = fs::remove_file(&path);
        let now = now_unix_ms();
        let marker = PendingMarker {
            owner_pid: std::process::id(),
            target_pid: 1234,
            created_ms: now,
            timeout_ms: 5_000,
        };
        assert!(create_pending_marker(&path, &marker).unwrap());
        assert!(!create_pending_marker(&path, &marker).unwrap());
        assert!(!cleanup_stale_pending_marker_at(&path, now + 1_000));
        assert!(path.exists());
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn expired_pending_marker_is_removed_and_recreated() {
        let path = temp_marker("expired");
        let _ = fs::remove_file(&path);
        let marker = PendingMarker {
            owner_pid: std::process::id(),
            target_pid: 1234,
            created_ms: 10_000,
            timeout_ms: 2_000,
        };
        assert!(create_pending_marker(&path, &marker).unwrap());
        assert!(cleanup_stale_pending_marker_at(&path, 12_000));
        assert!(!path.exists());
        assert!(create_pending_marker(&path, &marker).unwrap());
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn legacy_or_corrupt_pending_marker_is_stale() {
        let path = temp_marker("legacy");
        let now = now_unix_ms();
        fs::write(&path, b"").unwrap();
        assert!(!cleanup_stale_pending_marker_at(&path, now));
        assert!(path.exists());
        assert!(cleanup_stale_pending_marker_at(&path, now + 3_000));
        assert!(!path.exists());

        fs::write(&path, b"not-json").unwrap();
        assert!(cleanup_stale_pending_marker_at(&path, now));
        assert!(!path.exists());
    }

    #[cfg(unix)]
    #[test]
    fn pending_marker_with_dead_owner_is_stale() {
        let path = temp_marker("dead-owner");
        let _ = fs::remove_file(&path);
        let now = now_unix_ms();
        let mut child = std::process::Command::new("true").spawn().unwrap();
        let dead_pid = child.id();
        let _ = child.wait();
        let marker = PendingMarker {
            owner_pid: dead_pid,
            target_pid: 1234,
            created_ms: now,
            timeout_ms: 60_000,
        };
        assert!(create_pending_marker(&path, &marker).unwrap());
        assert!(cleanup_stale_pending_marker_at(&path, now));
        assert!(!path.exists());
    }
}
