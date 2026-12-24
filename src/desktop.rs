//! Desktop integration settings: tray autostart entry and desktop config file.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
#[cfg(windows)]
use std::process::Command;

use serde::{Deserialize, Serialize};

use crate::config::config_dir;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DesktopConfig {
    pub tray_enabled: bool,
    pub autostart_enabled: bool,
    pub gamesense_enabled: bool,
    pub gamesense_port: u16,
    pub chatmix_reporting: bool,
    pub sonar_icon: bool,
}

impl Default for DesktopConfig {
    fn default() -> Self {
        Self {
            tray_enabled: true,
            autostart_enabled: false,
            gamesense_enabled: false,
            gamesense_port: 27301,
            chatmix_reporting: true,
            sonar_icon: true,
        }
    }
}

fn config_path() -> PathBuf {
    config_dir().join("desktop.json")
}

pub fn load_config() -> DesktopConfig {
    fs::read_to_string(config_path())
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

fn write_atomic(path: &Path, body: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
    }
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "desktop.json".into());
    let tmp = path.with_file_name(format!(".{name}.{}.tmp", std::process::id()));
    fs::write(&tmp, body).map_err(|e| format!("write {}: {e}", tmp.display()))?;
    if let Err(first) = fs::rename(&tmp, path) {
        // Windows cannot replace an existing destination with rename; retry.
        if fs::remove_file(path).is_ok() {
            fs::rename(&tmp, path).map_err(|e| format!("write {}: {e}", path.display()))?;
        } else {
            let _ = fs::remove_file(&tmp);
            return Err(format!("write {}: {first}", path.display()));
        }
    }
    Ok(())
}

pub fn save_config(cfg: &DesktopConfig) -> Result<(), String> {
    let mut body = serde_json::to_string_pretty(cfg).map_err(|e| e.to_string())?;
    body.push('\n');
    write_atomic(&config_path(), body.as_bytes())
}

#[cfg_attr(windows, allow(dead_code))]
fn home_dir() -> PathBuf {
    #[cfg(windows)]
    {
        env::var("USERPROFILE")
            .ok()
            .filter(|s| !s.is_empty())
            .or_else(|| env::var("HOME").ok().filter(|s| !s.is_empty()))
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."))
    }
    #[cfg(not(windows))]
    {
        env::var("HOME")
            .ok()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."))
    }
}

pub fn autostart_path() -> PathBuf {
    #[cfg(target_os = "linux")]
    {
        // Ignore COLDSTEEL_CONFIG_DIR here: desktops only read the standard
        // XDG autostart directory next to the real config home.
        let base = env::var("XDG_CONFIG_HOME")
            .ok()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home_dir().join(".config"));
        base.join("autostart").join("coldsteel.desktop")
    }
    #[cfg(windows)]
    {
        PathBuf::from(r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run\ColdSteel")
    }
    #[cfg(target_os = "macos")]
    {
        home_dir()
            .join("Library")
            .join("LaunchAgents")
            .join("com.coldsteel.app.plist")
    }
    #[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
    {
        config_dir().join("autostart").join("coldsteel.desktop")
    }
}

fn quote_exec(arg: &str) -> String {
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    for c in arg.chars() {
        match c {
            '"' | '`' | '$' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            '%' => out.push_str("%%"),
            _ => out.push(c),
        }
    }
    out.push('"');
    out
}

pub fn autostart_entry(exe: &Path) -> String {
    format!(
        "[Desktop Entry]\nType=Application\nName=ColdSteel\nExec={} gui --tray\nIcon=coldsteel\nTerminal=false\nX-GNOME-Autostart-enabled=true\n",
        quote_exec(&exe.to_string_lossy())
    )
}

#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
pub fn windows_autostart_entry(exe: &Path) -> String {
    // HKCU Run value; reg.exe is Unicode-aware so non-ASCII install paths work.
    format!("\"{}\" gui --tray", exe.to_string_lossy())
}

fn xml_escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn macos_autostart_entry(exe: &Path) -> String {
    let exe = xml_escape(&exe.to_string_lossy());
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
<plist version=\"1.0\">\n<dict>\n\
  <key>Label</key><string>com.coldsteel.app</string>\n\
  <key>ProgramArguments</key>\n  <array>\n    <string>{exe}</string>\n    <string>gui</string>\n    <string>--tray</string>\n  </array>\n\
  <key>RunAtLoad</key><true/>\n\
</dict>\n</plist>\n"
    )
}

#[cfg_attr(windows, allow(dead_code))]
fn autostart_content(exe: &Path) -> String {
    #[cfg(windows)]
    {
        windows_autostart_entry(exe)
    }
    #[cfg(target_os = "macos")]
    {
        macos_autostart_entry(exe)
    }
    #[cfg(any(target_os = "linux", not(any(target_os = "linux", windows, target_os = "macos"))))]
    {
        autostart_entry(exe)
    }
}

pub fn set_autostart(enabled: bool) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| format!("current executable: {e}"))?;
    #[cfg(windows)]
    {
        return windows_set_autostart(&exe, enabled);
    }
    #[cfg(not(windows))]
    {
        set_autostart_at(&autostart_path(), &exe, enabled)
    }
}

#[cfg(windows)]
fn windows_set_autostart(exe: &Path, enabled: bool) -> Result<(), String> {
    const KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
    if enabled {
        let value = windows_autostart_entry(exe);
        let output = Command::new("reg")
            .args(["add", KEY, "/v", "ColdSteel", "/t", "REG_SZ", "/d", &value, "/f"])
            .output()
            .map_err(|e| format!("reg add: {e}"))?;
        if output.status.success() {
            Ok(())
        } else {
            Err(format!(
                "reg add failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ))
        }
    } else {
        let output = Command::new("reg")
            .args(["delete", KEY, "/v", "ColdSteel", "/f"])
            .output()
            .map_err(|e| format!("reg delete: {e}"))?;
        if output.status.success() {
            return Ok(());
        }
        let stderr = String::from_utf8_lossy(&output.stderr).to_ascii_lowercase();
        if stderr.contains("unable to find") || stderr.contains("not exist") {
            Ok(())
        } else {
            Err(format!("reg delete failed: {}", stderr.trim()))
        }
    }
}

#[cfg_attr(windows, allow(dead_code))]
fn set_autostart_at(path: &Path, exe: &Path, enabled: bool) -> Result<(), String> {
    if enabled {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
        }
        fs::write(path, autostart_content(exe))
            .map_err(|e| format!("write {}: {e}", path.display()))
    } else {
        match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(format!("remove {}: {e}", path.display())),
        }
    }
}

pub fn autostart_enabled(path: &Path) -> bool {
    path.exists()
}

/// Platform-aware check used by Settings; on Windows the Run value is in the registry.
pub fn autostart_is_enabled() -> bool {
    #[cfg(windows)]
    {
        Command::new("reg")
            .args([
                "query",
                r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run",
                "/v",
                "ColdSteel",
            ])
            .output()
            .map(|output| output.status.success())
            .unwrap_or(false)
    }
    #[cfg(not(windows))]
    {
        autostart_enabled(&autostart_path())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::env;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let dir = env::temp_dir().join(format!(
                "coldsteel-desktop-{}-{}-{}",
                std::process::id(),
                name,
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl std::ops::Deref for TempDir {
        type Target = Path;
        fn deref(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn temp_dir(name: &str) -> TempDir {
        TempDir::new(name)
    }

    #[test]
    fn autostart_entry_quotes_exec() {
        let entry = autostart_entry(Path::new("/opt/Cold Steel/coldsteel"));
        assert!(entry.starts_with("[Desktop Entry]\nType=Application\nName=ColdSteel\n"));
        assert!(entry.contains("Exec=\"/opt/Cold Steel/coldsteel\" gui --tray\n"));
        assert!(entry.contains("Icon=coldsteel\n"));
        assert!(entry.contains("Terminal=false\n"));
        assert!(entry.contains("X-GNOME-Autostart-enabled=true\n"));

        let escaped = autostart_entry(Path::new(r#"/x/a"b$c`d\e%f"#));
        assert!(escaped.contains(r#"Exec="/x/a\"b\$c\`d\\e%%f" gui --tray"#));
    }

    #[test]
    fn windows_and_macos_autostart_entries_escape_paths() {
        let win = windows_autostart_entry(Path::new(r"C:\Program Files\Cold Steel\coldsteel.exe"));
        assert_eq!(
            win,
            r#""C:\Program Files\Cold Steel\coldsteel.exe" gui --tray"#
        );
        let mac = macos_autostart_entry(Path::new("/Applications/Cold & Steel/coldsteel"));
        assert!(mac.contains("<string>/Applications/Cold &amp; Steel/coldsteel</string>"));
        assert!(mac.contains("<string>gui</string>\n    <string>--tray</string>"));
        assert!(mac.contains("<key>RunAtLoad</key><true/>"));
    }

    #[test]
    fn desktop_config_missing_chatmix_fields_defaults_true() {
        let old: DesktopConfig =
            serde_json::from_str(r#"{"tray_enabled":false,"gamesense_port":1234}"#).unwrap();
        assert!(!old.tray_enabled);
        assert_eq!(old.gamesense_port, 1234);
        assert!(old.chatmix_reporting);
        assert!(old.sonar_icon);

        let new: DesktopConfig =
            serde_json::from_str(r#"{"chatmix_reporting":false,"sonar_icon":false}"#).unwrap();
        assert!(!new.chatmix_reporting);
        assert!(!new.sonar_icon);
        assert_eq!(new.gamesense_port, 27301);
    }

    #[test]
    fn set_autostart_at_creates_and_removes() {
        let dir = temp_dir("autostart");
        let path = dir.join("autostart").join("coldsteel.desktop");
        let exe = Path::new("/opt/cold steel/coldsteel");
        assert!(!autostart_enabled(&path));

        set_autostart_at(&path, exe, true).unwrap();
        assert!(autostart_enabled(&path));
        assert_eq!(fs::read_to_string(&path).unwrap(), autostart_content(exe));

        set_autostart_at(&path, exe, false).unwrap();
        assert!(!autostart_enabled(&path));
        set_autostart_at(&path, exe, false).unwrap();
    }
}
