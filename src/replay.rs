//! Manual instant replay. No game detection: the user turns the buffer on
//! or off and saves a clip with a hotkey or `coldsteel replay save`.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::config::config_dir;
#[cfg(any(target_os = "linux", test))]
use crate::fsutil::now_ms;
use crate::fsutil::{find_in_path, home_dir, lock_file, read_for_update, write_atomic};

#[cfg(target_os = "linux")]
mod linux;

const DEFAULT_SECONDS: u32 = 30;
const DEFAULT_POST_SECONDS: u32 = 5;
const DEFAULT_FPS: u32 = 60;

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
        self.clip_dir()
            .ok()
            .flatten()
            .unwrap_or_else(|| videos_dir().join("ColdSteel"))
    }

    fn clip_dir(&self) -> Result<Option<PathBuf>, String> {
        let Some(dir) = self.dir.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
            return Ok(None);
        };
        if dir.contains('\0') {
            return Err("replay directory contains a NUL character".into());
        }
        let path = Path::new(dir);
        let expanded;
        let path = if let Ok(rest) = path.strip_prefix("~") {
            expanded = home_dir()
                .ok_or("cannot expand ~ without a home directory")?
                .join(rest);
            expanded.as_path()
        } else if dir.starts_with('~') {
            return Err(format!("unsupported replay directory: {dir:?}"));
        } else {
            path
        };
        std::path::absolute(path)
            .map(Some)
            .map_err(|e| format!("resolve replay directory {dir:?}: {e}"))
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
    read_config(&config_path()).unwrap_or_default()
}

fn read_config(path: &Path) -> Result<ReplayConfig, String> {
    let Some(bytes) = read_for_update(path)? else {
        return Ok(ReplayConfig::default());
    };
    let mut cfg: ReplayConfig = serde_json::from_slice(&bytes)
        .map_err(|e| format!("read {}: {e}", path.display()))?;
    cfg.clamp();
    Ok(cfg)
}

pub fn save_config(cfg: &ReplayConfig) -> Result<(), String> {
    let _lock = ReplayLock::acquire()?;
    save_config_at(&config_path(), cfg)
}

fn save_config_at(path: &Path, cfg: &ReplayConfig) -> Result<(), String> {
    let mut cfg = cfg.clone();
    cfg.clamp();
    cfg.dir = cfg
        .clip_dir()?
        .map(|path| path.into_os_string().into_string())
        .transpose()
        .map_err(|_| "replay directory is not valid UTF-8")?;
    let text = serde_json::to_string_pretty(&cfg).map_err(|e| e.to_string())?;
    write_atomic(path, text.as_bytes())
}

pub fn status() -> ReplayStatus {
    // Read-only: a GUI refresh must not race a writer by deleting stale files.
    let cfg = load_config();
    let backend = backend_name();
    let sock = ipc_path();
    let state = running_at(&config_dir(), &sock);
    let running = matches!(state, Ok(true));
    let ready = running && sock.exists();
    let available = backend.is_some();
    ReplayStatus {
        available,
        running,
        ready,
        enabled: cfg.enabled,
        seconds: cfg.seconds,
        post_seconds: cfg.post_seconds,
        dir: cfg.output_dir(),
        backend: backend.unwrap_or_else(|| "none".into()),
        error: if let Err(error) = state {
            Some(error)
        } else if !available {
            Some("install gpu-screen-recorder to use instant replay".into())
        } else if running && !ready {
            Some("Approve the screen capture prompt to start replay".into())
        } else {
            None
        },
    }
}

pub fn set_enabled(on: bool) -> Result<ReplayStatus, String> {
    let replay = ReplayLock::acquire()?;
    replay.set_enabled(on)?;
    Ok(status())
}

pub fn toggle() -> Result<ReplayStatus, String> {
    let replay = ReplayLock::acquire()?;
    replay.set_enabled(!running_at(&replay.dir, &replay.sock)?)?;
    Ok(status())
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
    let replay = ReplayLock::acquire()?;
    replay.configure(seconds, post_seconds, fps, audio, dir)?;
    Ok(status())
}

/// Start the detached replay recorder. The recorder runs in its own process
/// group (`process_group(0)`) on purpose: it must survive the GUI exiting so
/// desktop shortcuts and the replay buffer keep working; stop it explicitly
/// with [`stop`] / `coldsteel replay off`.
pub fn start() -> Result<(), String> {
    ReplayLock::acquire()?.start()
}

pub fn stop() -> Result<(), String> {
    ReplayLock::acquire()?.stop()
}

#[cfg(target_os = "linux")]
pub fn save() -> Result<String, String> {
    // A detached CLI helper waits *outside* the lock, so off can cancel it.
    let helper = linux::wait_for_post_roll()?;
    let replay = ReplayLock::acquire()?;
    linux::save_locked(&replay, helper)
}

#[cfg(not(target_os = "linux"))]
pub fn save() -> Result<String, String> {
    Err("instant replay requires Linux".into())
}

fn running_at(dir: &Path, sock: &Path) -> Result<bool, String> {
    #[cfg(target_os = "linux")]
    {
        Ok(linux::recorder(dir, sock)?.is_some())
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (dir, sock);
        Ok(false)
    }
}

/// One lock spans each complete read/modify/write and recorder transition,
/// including CLI requests, GUI requests and the post-roll trigger.
struct ReplayLock {
    _lock: fs::File,
    dir: PathBuf,
    sock: PathBuf,
}

impl ReplayLock {
    fn acquire() -> Result<Self, String> {
        Self::at(config_dir(), ipc_path())
    }

    fn at(dir: PathBuf, sock: PathBuf) -> Result<Self, String> {
        Ok(Self {
            _lock: lock_file(&dir.join("replay.lock"))?,
            dir,
            sock,
        })
    }

    fn set_enabled(&self, on: bool) -> Result<(), String> {
        let path = self.dir.join("replay.json");
        let persist = || {
            let mut cfg = read_config(&path)?;
            cfg.enabled = on;
            save_config_at(&path, &cfg)
        };
        if !on {
            return combine(self.stop(), persist());
        }
        self.start()?;
        if let Err(error) = persist() {
            return combine(Err(error), self.stop());
        }
        Ok(())
    }

    fn configure(
        &self,
        seconds: Option<u32>,
        post_seconds: Option<u32>,
        fps: Option<u32>,
        audio: Option<bool>,
        dir: Option<String>,
    ) -> Result<(), String> {
        let path = self.dir.join("replay.json");
        let cfg = apply_config(read_config(&path)?, seconds, post_seconds, fps, audio, dir);
        save_config_at(&path, &cfg)?;
        if running_at(&self.dir, &self.sock)? {
            self.stop()?;
            self.start()?;
        }
        Ok(())
    }

    fn start(&self) -> Result<(), String> {
        if !cfg!(target_os = "linux") {
            return Err("instant replay requires Linux".into());
        }
        if running_at(&self.dir, &self.sock)? {
            // A portal request awaiting permission is already a running start.
            return Ok(());
        }
        let backend = backend_name().ok_or_else(|| {
            "gpu-screen-recorder is not installed. On Arch: sudo pacman -S gpu-screen-recorder".to_string()
        })?;
        let path = self.dir.join("replay.json");
        let cfg = read_config(&path)?;
        let dir = cfg
            .clip_dir()?
            .unwrap_or_else(|| videos_dir().join("ColdSteel"));
        if cfg
            .dir
            .as_deref()
            .is_some_and(|raw| Path::new(raw) != dir.as_path())
        {
            // Resolve legacy relative settings once, before a different client lists clips.
            save_config_at(&path, &cfg)?;
        }
        fs::create_dir_all(&dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
        let log_path = self.dir.join("replay.log");
        let log = fs::File::create(&log_path)
            .map_err(|e| format!("create {}: {e}", log_path.display()))?;
        remove_file(&self.dir.join("replay.pending"))?;
        remove_file(&self.dir.join("replay.pid"))?;
        let mut last_error = "could not start instant replay".to_string();
        for &capture in capture_targets(&backend) {
            remove_file(&self.sock)?;
            let mut child = match spawn_recorder(&backend, &cfg, &dir, &self.sock, capture, &log) {
                Ok(child) => child,
                Err(error) => {
                    last_error = error;
                    continue;
                }
            };
            match wait_until_ready(&mut child, &self.sock, capture == "portal") {
                Ok(true) => {
                    #[cfg(target_os = "linux")]
                    if let Err(error) = linux::identify(child.id() as i32, &self.sock)
                        .and_then(|r| r.ok_or_else(|| "cannot identify replay recorder".to_string()))
                    {
                        let cleanup = combine(terminate_child(&mut child), remove_file(&self.sock));
                        return combine(Err(error), cleanup);
                    }
                    let pid = child.id().to_string();
                    let result = publish_child(child, &self.dir.join("replay.pid"), pid.as_bytes());
                    if result.is_err() {
                        return combine(result, remove_file(&self.sock));
                    }
                    return Ok(());
                }
                Ok(false) => {
                    last_error = format!("{backend} did not become ready with -w {capture}")
                }
                Err(error) => last_error = error,
            }
            terminate_child(&mut child)?;
        }
        remove_file(&self.sock)?;
        Err(last_error)
    }

    fn stop(&self) -> Result<(), String> {
        // A marker is a cancellation token, never authority to signal a PID.
        let cancel = remove_file(&self.dir.join("replay.pending"));
        let stop = || {
            #[cfg(target_os = "linux")]
            if let Some(recorder) = linux::recorder(&self.dir, &self.sock)? {
                recorder.stop()?;
            }
            combine(
                remove_file(&self.dir.join("replay.pid")),
                remove_file(&self.sock),
            )
        };
        combine(cancel, stop())
    }
}

fn combine(first: Result<(), String>, second: Result<(), String>) -> Result<(), String> {
    match (first, second) {
        (Err(a), Err(b)) => Err(format!("{a}; {b}")),
        (Err(error), _) | (_, Err(error)) => Err(error),
        _ => Ok(()),
    }
}

fn remove_file(path: &Path) -> Result<(), String> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("remove {}: {error}", path.display())),
    }
}

fn terminate_child(child: &mut Child) -> Result<(), String> {
    child.kill().map_err(|e| format!("stop replay child: {e}"))?;
    child.wait().map_err(|e| format!("reap replay child: {e}"))?;
    Ok(())
}

fn publish_child(mut child: Child, path: &Path, data: &[u8]) -> Result<(), String> {
    if let Err(error) = write_atomic(path, data) {
        return combine(Err(error), terminate_child(&mut child));
    }
    thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

#[cfg(any(target_os = "linux", test))]
#[derive(Debug, Serialize, Deserialize)]
struct PendingMarker {
    owner_pid: u32,
    target_pid: i32,
    created_ms: u64,
    timeout_ms: u64,
}

#[cfg(any(target_os = "linux", test))]
fn pending_save(path: &Path, now: u64, pid: i32, helper: Option<u32>) -> Result<(), String> {
    let marker = read_for_update(path)?
        .and_then(|bytes| serde_json::from_slice::<PendingMarker>(&bytes).ok());
    let active = marker.filter(|m| {
        m.target_pid > 1
            && m.owner_pid > 1
            && now < m.created_ms.saturating_add(m.timeout_ms)
            && (!cfg!(target_os = "linux") || Path::new(&format!("/proc/{}", m.owner_pid)).exists())
    });
    match (helper, active) {
        (Some(owner), Some(m)) if owner == m.owner_pid && pid == m.target_pid => Ok(()),
        (Some(_), _) => Err("replay save cancelled".into()),
        (None, Some(_)) => Err("a clip save is already pending".into()),
        (None, None) => remove_file(path),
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
    let opener = if cfg!(windows) {
        "explorer"
    } else if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    let mut child = Command::new(opener)
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("{opener} {}: {e}", path.display()))?;
    thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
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
) -> Result<Child, String> {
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
    .arg("-ipc")
    .arg(sock)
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
    cmd.spawn().map_err(|e| format!("start {backend}: {e}"))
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

fn find_command(name: &str) -> Option<PathBuf> {
    find_in_path(name).or_else(|| {
        home_dir()
            .map(|home| home.join(".local/bin"))
            .into_iter()
            .chain([PathBuf::from("/usr/bin")])
            .map(|dir| dir.join(name))
            .find(|path| path.is_file())
    })
}

fn portal_token_path() -> PathBuf {
    config_dir().join("replay-portal.token")
}

fn ipc_path() -> PathBuf {
    env::var("XDG_RUNTIME_DIR")
        .ok()
        .filter(|s| !s.is_empty())
        .map(|dir| PathBuf::from(dir).join("coldsteel-replay.sock"))
        .unwrap_or_else(|| config_dir().join("replay.sock"))
}

fn wait_until_ready(child: &mut Child, sock: &Path, portal: bool) -> Result<bool, String> {
    let timeout = if portal {
        Duration::from_millis(400)
    } else {
        Duration::from_secs(3)
    };
    let start = std::time::Instant::now();
    loop {
        if child
            .try_wait()
            .map_err(|e| format!("check replay recorder: {e}"))?
            .is_some()
        {
            return Ok(false);
        }
        if sock.exists() {
            return Ok(true);
        }
        if start.elapsed() >= timeout {
            // Portal permission may still be awaiting the user.
            return Ok(portal);
        }
        thread::sleep(Duration::from_millis(25));
    }
}

fn videos_dir() -> PathBuf {
    if let Ok(dir) = env::var("XDG_VIDEOS_DIR") {
        if !dir.is_empty() {
            return PathBuf::from(dir);
        }
    }
    home_dir().unwrap_or_default().join("Videos")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fsutil::TempDir;

    #[test]
    fn clip_paths_are_persisted_without_depending_on_the_next_working_directory() {
        let dir = TempDir::new("clip-path");
        let path = dir.join("replay.json");
        for (input, expected) in [
            ("clips", Some(env::current_dir().unwrap().join("clips"))),
            ("~/My Clips", home_dir().map(|home| home.join("My Clips"))),
        ] {
            let cfg = ReplayConfig {
                dir: Some(input.into()),
                ..Default::default()
            };
            let Some(expected) = expected else {
                assert!(save_config_at(&path, &cfg).is_err());
                continue;
            };
            save_config_at(&path, &cfg).unwrap();
            let saved: ReplayConfig = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            assert_eq!(saved.dir.as_deref(), expected.to_str());
            assert_eq!(cfg.output_dir(), expected);
        }
    }

    #[test]
    fn concurrent_config_changes_preserve_both_settings() {
        let dir = TempDir::new("replay-writers");
        let barrier = std::sync::Barrier::new(2);
        thread::scope(|scope| {
            for (seconds, fps) in [(Some(47), None), (None, Some(96))] {
                let dir = &dir;
                let barrier = &barrier;
                scope.spawn(move || {
                    barrier.wait();
                    let replay = ReplayLock::at(dir.to_path_buf(), dir.join("sock")).unwrap();
                    replay.configure(seconds, None, fps, None, None).unwrap();
                });
            }
        });
        let saved = read_config(&dir.join("replay.json")).unwrap();
        assert_eq!((saved.seconds, saved.fps), (47, 96));
    }

    #[test]
    fn disabling_cancels_pending_save_even_if_settings_cannot_be_written() {
        let dir = TempDir::new("replay-disable");
        let sock = dir.join("sock");
        let marker = dir.join("replay.pending");
        fs::create_dir(dir.join("replay.json")).unwrap();
        fs::write(&marker, b"stale").unwrap();
        fs::write(&sock, b"").unwrap();
        let replay = ReplayLock::at(dir.to_path_buf(), sock.clone()).unwrap();
        let error = replay.set_enabled(false).unwrap_err();
        assert!(error.contains("replay.json"));
        assert!(!marker.exists());
        assert!(!sock.exists());
    }

    #[test]
    fn disable_reports_both_stop_and_persistence_errors() {
        let dir = TempDir::new("replay-errors");
        let sock = dir.join("replay.sock");
        fs::create_dir(&sock).unwrap();
        let path = dir.join("replay.json");
        fs::write(&path, br#"{"enabled":true,"dir":"~other/clips"}"#).unwrap();
        let replay = ReplayLock::at(dir.to_path_buf(), sock).unwrap();
        let error = replay.set_enabled(false).unwrap_err();
        assert!(error.contains("replay.sock") && error.contains("~other/clips"));
        assert!(read_config(&path).unwrap().enabled);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn stopping_does_not_signal_a_recycled_marker_owner_or_recorder_pid() {
        use std::os::unix::process::CommandExt;

        let dir = TempDir::new("replay-stale");
        let replay = ReplayLock::at(dir.to_path_buf(), dir.join("sock")).unwrap();
        let mut unrelated = Command::new("/bin/cat")
            .arg0("gpu-screen-recorder")
            .stdin(Stdio::piped())
            .process_group(0)
            .spawn()
            .unwrap();
        let pid = unrelated.id();
        fs::write(dir.join("replay.pid"), pid.to_string()).unwrap();
        let marker = PendingMarker {
            owner_pid: pid,
            target_pid: pid as i32,
            created_ms: now_ms(),
            timeout_ms: 10_000,
        };
        let path = dir.join("replay.pending");
        fs::write(&path, serde_json::to_vec(&marker).unwrap()).unwrap();
        replay.stop().unwrap();
        // wait closes the pipe. An untouched cat exits normally on EOF.
        assert!(unrelated.wait().unwrap().success());
        assert!(!path.exists());
        assert!(!dir.join("replay.pid").exists());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn failed_pid_publication_terminates_and_reaps_the_child() {
        let dir = TempDir::new("replay-publication");
        let child = Command::new("/bin/sleep").arg("10").spawn().unwrap();
        let pid = child.id();
        assert!(publish_child(child, &dir, pid.to_string().as_bytes()).is_err());
        assert!(!Path::new(&format!("/proc/{pid}")).exists());
    }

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
        assert_eq!(saved.output_dir(), std::path::absolute("/tmp/clips").unwrap());
        let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
        assert!(!tmp.exists());
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn cancelled_helper_cannot_save_or_remove_a_newer_request() {
        let dir = TempDir::new("replay-pending");
        let path = dir.join("replay.pending");
        let now = now_ms();
        let marker = PendingMarker {
            owner_pid: std::process::id(),
            target_pid: 1234,
            created_ms: now,
            timeout_ms: 5_000,
        };
        fs::write(&path, serde_json::to_vec(&marker).unwrap()).unwrap();
        assert!(pending_save(&path, now, 1234, None).is_err());
        assert!(pending_save(&path, now, 1234, Some(marker.owner_pid + 1)).is_err());
        assert!(pending_save(&path, now, 2345, Some(marker.owner_pid)).is_err());
        assert!(path.exists());
        pending_save(&path, now, 1234, Some(marker.owner_pid)).unwrap();
        fs::remove_file(&path).unwrap();
        assert!(pending_save(&path, now, 1234, Some(marker.owner_pid)).is_err());
    }

    #[test]
    fn expired_or_corrupt_pending_markers_do_not_block_another_save() {
        let dir = TempDir::new("replay-expired");
        let path = dir.join("replay.pending");
        let marker = PendingMarker {
            owner_pid: std::process::id(),
            target_pid: 1234,
            created_ms: 10_000,
            timeout_ms: 2_000,
        };
        for bytes in [
            serde_json::to_vec(&marker).unwrap(),
            Vec::new(),
            b"not-json".to_vec(),
        ] {
            fs::write(&path, bytes).unwrap();
            pending_save(&path, 12_000, 1234, None).unwrap();
            assert!(!path.exists());
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn pending_marker_with_dead_owner_is_stale() {
        let dir = TempDir::new("replay-dead");
        let path = dir.join("replay.pending");
        let marker = PendingMarker {
            owner_pid: i32::MAX as u32,
            target_pid: 1234,
            created_ms: 10_000,
            timeout_ms: 60_000,
        };
        fs::write(&path, serde_json::to_vec(&marker).unwrap()).unwrap();
        pending_save(&path, 12_000, 1234, None).unwrap();
        assert!(!path.exists());
    }
}
