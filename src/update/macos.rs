//! Install the complete signed app. Changing even just its executable breaks its seal.
use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::process::{Command, Output};

pub(super) fn install(dmg: &Path, installed: &Path, version: &str) -> Result<(), String> {
    let parent = installed.parent().ok_or("missing application directory")?;
    let work = super::stage_dir(parent)?;
    let mount = work.path().join("image");
    std::fs::create_dir(&mount).map_err(|e| format!("create mount point: {e}"))?;
    let staged = work.path().join("ColdSteel.app");
    run(Command::new("/usr/bin/hdiutil")
        .args(["attach", "-readonly", "-nobrowse", "-mountpoint"])
        .arg(&mount)
        .arg(dmg))?;
    let copy = run(Command::new("/usr/bin/ditto")
        .arg(mount.join("ColdSteel.app"))
        .arg(&staged));
    let detach = run(Command::new("/usr/bin/hdiutil").arg("detach").arg(&mount));
    copy?;
    detach?;

    let requirement = "=identifier \"com.coldsteel.app\" and anchor apple generic and certificate leaf[field.1.2.840.113635.100.6.1.13] exists";
    run(Command::new("/usr/bin/codesign")
        .args(["--verify", "--strict", "--deep", "-R", requirement])
        .arg(&staged))?;
    if team(&staged)? != team(installed)? {
        return Err("ColdSteel update was signed by a different developer".into());
    }
    let plist = run(Command::new("/usr/libexec/PlistBuddy")
        .args(["-c", "Print :CFBundleShortVersionString"])
        .arg(staged.join("Contents/Info.plist")))?;
    if String::from_utf8_lossy(&plist.stdout).trim() != version {
        return Err("ColdSteel DMG does not match the requested version".into());
    }
    run(Command::new("/usr/sbin/spctl")
        .args(["--assess", "--type", "execute"])
        .arg(&staged))?;
    exchange(&staged, installed)
}

fn team(app: &Path) -> Result<String, String> {
    let info = run(Command::new("/usr/bin/codesign")
        .args(["--display", "--verbose=4"])
        .arg(app))?;
    String::from_utf8_lossy(&info.stderr)
        .lines()
        .find_map(|line| line.strip_prefix("TeamIdentifier="))
        .filter(|id| !id.is_empty() && *id != "not set")
        .map(str::to_owned)
        .ok_or_else(|| "Install ColdSteel from the signed DMG before updating".into())
}

fn run(command: &mut Command) -> Result<Output, String> {
    let output = command
        .output()
        .map_err(|e| format!("{}: {e}", command.get_program().to_string_lossy()))?;
    if !output.status.success() {
        return Err(format!(
            "{}: {}",
            command.get_program().to_string_lossy(),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(output)
}

fn exchange(staged: &Path, installed: &Path) -> Result<(), String> {
    let staged = CString::new(staged.as_os_str().as_bytes()).map_err(|e| e.to_string())?;
    let installed = CString::new(installed.as_os_str().as_bytes()).map_err(|e| e.to_string())?;
    // Both paths live through the call. Swap atomically so the old app stays put on failure.
    if unsafe { libc::renamex_np(staged.as_ptr(), installed.as_ptr(), libc::RENAME_SWAP) } != 0 {
        return Err(format!(
            "replace ColdSteel.app: {}",
            std::io::Error::last_os_error()
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::{install_target, lock_update};
    use super::*;
    use crate::fsutil::TempDir;
    use std::fs;

    #[test]
    fn exchange_preserves_whole_bundles_and_failure_leaves_install_intact() {
        let dir = TempDir::new("app swap");
        let installed = dir.join("ColdSteel.app");
        let staged = dir.join("staged.app");
        fs::create_dir(&installed).unwrap();
        fs::write(installed.join("old"), "old").unwrap();
        let exe = installed.join("Contents/MacOS/coldsteel");
        let _lock = lock_update(install_target(&exe)).unwrap();
        assert!(exchange(&staged, &installed).is_err());
        assert!(installed.join("old").exists());
        fs::create_dir(&staged).unwrap();
        fs::write(staged.join("new"), "new").unwrap();
        exchange(&staged, &installed).unwrap();
        let err = lock_update(install_target(&exe)).unwrap_err();
        assert!(err.contains("already in progress"), "{err}");
        assert!(installed.join("new").exists());
        assert!(!installed.join("old").exists());
        assert!(staged.join("old").exists());
    }

    #[test]
    fn ad_hoc_update_cannot_replace_installed_app() {
        let dir = TempDir::new("untrusted update");
        let installed = dir.join("ColdSteel.app");
        let contents = dir.join("image/ColdSteel.app/Contents");
        fs::create_dir(&installed).unwrap();
        fs::write(installed.join("old"), "keep").unwrap();
        fs::create_dir_all(contents.join("MacOS")).unwrap();
        let plist = include_str!("../../packaging/macos/Info.plist").replace("@VERSION@", "1.2.3");
        fs::write(contents.join("Info.plist"), plist).unwrap();
        fs::copy(std::env::current_exe().unwrap(), contents.join("MacOS/coldsteel")).unwrap();
        run(Command::new("/usr/bin/codesign")
            .args(["--force", "--sign", "-"])
            .arg(contents.parent().unwrap()))
        .unwrap();
        let dmg = dir.join("test.dmg");
        run(Command::new("/usr/bin/hdiutil")
            .args(["create", "-srcfolder"])
            .arg(dir.join("image"))
            .arg(&dmg))
        .unwrap();
        let err = install(&dmg, &installed, "1.2.3").unwrap_err();
        assert!(err.contains("codesign"), "{err}");
        assert_eq!(fs::read(installed.join("old")).unwrap(), b"keep");
    }
}
