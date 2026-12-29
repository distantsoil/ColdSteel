//! Linux pidfds pin the recorder through validation, stop escalation and post-roll.

use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::CommandExt;

use super::*;

const POST_ROLL: &str = "COLDSTEEL_REPLAY_POST_ROLL";

pub(super) struct Recorder {
    pid: i32,
    fd: OwnedFd,
}

pub(super) fn recorder(dir: &Path, sock: &Path) -> Result<Option<Recorder>, String> {
    let Some(bytes) = read_for_update(&dir.join("replay.pid"))? else {
        return Ok(None);
    };
    let Ok(pid) = String::from_utf8_lossy(&bytes).trim().parse::<i32>() else {
        return Ok(None);
    };
    identify(pid, sock)
}

pub(super) fn identify(pid: i32, sock: &Path) -> Result<Option<Recorder>, String> {
    if pid <= 1 {
        return Ok(None);
    }
    // Open before checking /proc: a subsequent PID reuse cannot retarget the fd.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
    if fd < 0 {
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::ESRCH) {
            return Ok(None);
        }
        return Err(format!("open replay recorder pidfd: {error}"));
    }
    // SAFETY: successful pidfd_open returned a new, exclusively owned descriptor.
    let fd = unsafe { OwnedFd::from_raw_fd(fd as RawFd) };
    let cmdline = match fs::read(format!("/proc/{pid}/cmdline")) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("identify replay recorder: {e}")),
    };
    let mut args = cmdline.split(|b| *b == 0);
    let exe = args.next().unwrap_or_default().rsplit(|b| *b == b'/').next();
    if exe != Some(b"gpu-screen-recorder".as_slice())
        || !args.any(|arg| arg == b"-ipc")
        || args.next() != Some(sock.as_os_str().as_bytes())
        || exited(fd.as_raw_fd(), 0)?
    {
        return Ok(None);
    }
    Ok(Some(Recorder { pid, fd }))
}

fn exited(fd: RawFd, timeout_ms: i32) -> Result<bool, String> {
    let mut descriptor = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: one initialized pollfd is writable for the duration of poll.
    match unsafe { libc::poll(&mut descriptor, 1, timeout_ms) } {
        -1 => Err(format!(
            "wait for replay recorder: {}",
            io::Error::last_os_error()
        )),
        0 => Ok(false),
        _ => Ok(true),
    }
}

impl Recorder {
    fn signal(&self, signal: i32) -> io::Result<()> {
        // SAFETY: the fd stays open, and a null siginfo requests kernel defaults.
        let rc = unsafe {
            libc::syscall(
                libc::SYS_pidfd_send_signal,
                self.fd.as_raw_fd(),
                signal,
                std::ptr::null::<libc::siginfo_t>(),
                0,
            )
        };
        if rc == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    pub(super) fn stop(&self) -> Result<(), String> {
        for (signal, timeout) in [(libc::SIGINT, 1000), (libc::SIGTERM, 500), (libc::SIGKILL, 500)] {
            if let Err(error) = self.signal(signal) {
                if error.raw_os_error() == Some(libc::ESRCH) {
                    return Ok(());
                }
                return Err(format!("stop replay recorder: {error}"));
            }
            if exited(self.fd.as_raw_fd(), timeout)? {
                return Ok(());
            }
        }
        Err("replay recorder did not exit".into())
    }
}

pub(super) fn wait_for_post_roll() -> Result<Option<u32>, String> {
    let Ok(delay) = env::var(POST_ROLL) else {
        return Ok(None);
    };
    let delay = delay
        .parse::<i32>()
        .ok()
        .filter(|s| (1..=30).contains(s))
        .ok_or("invalid replay post-roll delay")?;
    // The detached helper inherits the original recorder's pidfd as stdin.
    // Stopping the recorder wakes it immediately, even if its PID is reused.
    if exited(libc::STDIN_FILENO, delay * 1000)? {
        return Err("replay save cancelled".into());
    }
    Ok(Some(std::process::id()))
}

pub(super) fn save_locked(replay: &ReplayLock, helper: Option<u32>) -> Result<String, String> {
    let recorder = recorder(&replay.dir, &replay.sock)?.ok_or("instant replay is off")?;
    let path = replay.dir.join("replay.pending");
    let now = now_ms();
    pending_save(&path, now, recorder.pid, helper)?;
    if helper.is_some() {
        // Recheck after acquiring the lock and opening the current pidfd. Both
        // must refer to the same live recorder before using its IPC socket.
        remove_file(&path)?;
        if exited(libc::STDIN_FILENO, 0)? {
            return Err("replay save cancelled".into());
        }
        return trigger_save(&recorder, &replay.sock);
    }
    if !replay.sock.exists() {
        return Err("replay is waiting for screen-capture permission".into());
    }
    let delay = read_config(&replay.dir.join("replay.json"))?.post_seconds;
    if delay == 0 {
        return trigger_save(&recorder, &replay.sock);
    }
    let child = Command::new("/proc/self/exe")
        .args(["replay", "save"])
        .env(POST_ROLL, delay.to_string())
        .stdin(Stdio::from(recorder.fd))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .map_err(|e| format!("start delayed save: {e}"))?;
    let marker = PendingMarker {
        owner_pid: child.id(),
        target_pid: recorder.pid,
        created_ms: now,
        timeout_ms: u64::from(delay) * 1000 + 12_000,
    };
    let body = serde_json::to_vec(&marker).expect("pending marker contains only integer fields");
    publish_child(child, &path, &body)?;
    Ok(format!("Saving clip in {delay}s…"))
}

fn trigger_save(recorder: &Recorder, sock: &Path) -> Result<String, String> {
    // Never hold replay.lock across an unbounded IPC request.
    if let Some((cli, timeout)) = find_command("gsr-cli")
        .filter(|_| sock.exists())
        .zip(find_command("timeout"))
    {
        let output = Command::new(timeout)
            .args(["-k", "1", "8"])
            .arg(cli)
            .arg("-ipc")
            .arg(sock)
            .arg("save-replay")
            .output()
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
    recorder
        .signal(libc::SIGUSR1)
        .map_err(|e| format!("could not signal the replay recorder: {e}"))?;
    Ok("replay save requested".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fsutil::TempDir;

    #[test]
    fn disable_wakes_post_roll_even_when_the_settings_file_is_unwritable() {
        let dir = TempDir::new("replay-post-roll");
        let sock = dir.join("replay.sock");
        let replay = ReplayLock::at(dir.to_path_buf(), sock.clone()).unwrap();
        // Wait until exec has replaced the inherited /proc cmdline before checking identity.
        use std::io::Read;
        let mut child = Command::new("/bin/sh")
            .arg0("gpu-screen-recorder")
            .args(["-c", "printf R; read -r line", "reader", "-ipc"])
            .arg(&sock)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .process_group(0)
            .spawn()
            .unwrap();
        let mut ready = [0];
        child.stdout.take().unwrap().read_exact(&mut ready).unwrap();
        let pid = child.id();
        fs::write(dir.join("replay.pid"), pid.to_string()).unwrap();
        fs::create_dir(dir.join("replay.json")).unwrap();
        let target = recorder(&dir, &sock).unwrap().unwrap();
        let fd = target.fd.as_raw_fd();
        assert!(!exited(fd, 0).unwrap());
        let result = replay.set_enabled(false);
        let woke = exited(fd, 0).unwrap();
        let status = child.wait().unwrap();
        assert!(result.unwrap_err().contains("replay.json"));
        assert!(woke && !status.success());
        assert!(!dir.join("replay.pid").exists());
    }
}
