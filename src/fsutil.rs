//! Small file, path and clock helpers shared by the modules that persist state.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use std::{env, fs, thread};

/// Replace `path` with `body`, or fail leaving the previous file as it was.
pub fn write_atomic(path: &Path, body: &[u8]) -> Result<(), String> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    create_parent(path)?;
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let tmp = path.with_file_name(format!(
        ".{name}.{}-{}.tmp",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let result = fs::write(&tmp, body)
        .map_err(|e| format!("write {}: {e}", tmp.display()))
        .and_then(|()| replace(&tmp, path).map_err(|e| format!("write {}: {e}", path.display())));
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

/// `rename` replaces an existing file on every OS. Windows refuses while another
/// program (a virus scanner, say) has the file open, so give it a moment there.
/// Never delete `path` to make room: a second failure would lose it.
fn replace(tmp: &Path, path: &Path) -> std::io::Result<()> {
    for _ in 0..if cfg!(windows) { 10 } else { 0 } {
        match fs::rename(tmp, path) {
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                thread::sleep(Duration::from_millis(20));
            }
            result => return result,
        }
    }
    fs::rename(tmp, path)
}

/// Read a file that is about to be changed and saved again. Only a missing file
/// counts as empty: treating other errors that way would save defaults over it.
pub fn read_for_update(path: &Path) -> Result<Option<Vec<u8>>, String> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("read {}: {e}", path.display())),
    }
}

/// Keep an unparsable file for recovery before a later save replaces it.
pub fn back_up_corrupt(path: &Path, bytes: &[u8]) {
    if !bytes.is_empty() {
        let _ = fs::write(path.with_extension("json.corrupt.bak"), bytes);
    }
}

fn create_parent(path: &Path) -> Result<(), String> {
    match path.parent() {
        Some(parent) => fs::create_dir_all(parent)
            .map_err(|e| format!("create {}: {e}", parent.display())),
        None => Ok(()),
    }
}

/// Open (creating it if needed) a file used only for its lock.
pub fn open_lock_file(path: &Path) -> Result<fs::File, String> {
    create_parent(path)?;
    fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)
        .map_err(|e| format!("open {}: {e}", path.display()))
}

/// Wait for an exclusive lock on `path`; dropping the file releases it.
pub fn lock_file(path: &Path) -> Result<fs::File, String> {
    let file = open_lock_file(path)?;
    file.lock()
        .map_err(|e| format!("lock {}: {e}", path.display()))?;
    Ok(file)
}

pub fn home_dir() -> Option<PathBuf> {
    let keys: &[&str] = if cfg!(windows) { &["USERPROFILE", "HOME"] } else { &["HOME"] };
    keys.iter()
        .filter_map(env::var_os)
        .find(|value| !value.is_empty())
        .map(PathBuf::from)
}

pub fn find_in_path(name: &str) -> Option<PathBuf> {
    env::split_paths(&env::var_os("PATH")?)
        .map(|dir| dir.join(name))
        .find(|path| path.is_file())
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// A directory for one test, removed when dropped.
#[cfg(test)]
pub struct TempDir(PathBuf);

#[cfg(test)]
impl TempDir {
    pub fn new(name: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = env::temp_dir().join(format!(
            "coldsteel-test-{}-{}-{}-{name}",
            std::process::id(),
            now_ms(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

#[cfg(test)]
impl std::ops::Deref for TempDir {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.0
    }
}

#[cfg(test)]
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(dir: &Path) -> Vec<String> {
        fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn write_atomic_creates_parents_and_replaces() {
        let dir = TempDir::new("write");
        let path = dir.join("nested").join("mixer.json");
        write_atomic(&path, b"one").unwrap();
        write_atomic(&path, b"two").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"two");
        assert_eq!(names(path.parent().unwrap()), ["mixer.json"]);
    }

    #[test]
    fn only_a_missing_file_reads_as_empty() {
        let dir = TempDir::new("read");
        assert_eq!(read_for_update(&dir.join("missing.json")).unwrap(), None);
        assert!(read_for_update(&dir).is_err());
    }

    #[test]
    fn failed_write_leaves_no_temp_file() {
        let dir = TempDir::new("write-fail");
        // A directory in the way makes the final rename fail on every OS.
        let path = dir.join("mixer.json");
        fs::create_dir(&path).unwrap();
        assert!(write_atomic(&path, b"new").is_err());
        assert!(path.is_dir());
        assert_eq!(names(&dir), ["mixer.json"]);
    }

    /// Windows refuses to replace a file that is open without delete sharing.
    #[cfg(windows)]
    #[test]
    fn failed_replace_keeps_the_old_file() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = TempDir::new("write-locked");
        let path = dir.join("mixer.json");
        write_atomic(&path, b"old").unwrap();
        let open = fs::OpenOptions::new().read(true).share_mode(1).open(&path).unwrap();
        assert!(write_atomic(&path, b"new").is_err());
        drop(open);
        assert_eq!(fs::read(&path).unwrap(), b"old");
        assert_eq!(names(&dir), ["mixer.json"]);
    }
}
