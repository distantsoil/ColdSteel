//! Ctrl+C and termination handling for the foreground daemons.

use std::sync::atomic::{AtomicBool, Ordering};

static STOP: AtomicBool = AtomicBool::new(false);

/// Install process-wide handlers and return the flag they set.
pub fn on_terminate() -> &'static AtomicBool {
    STOP.store(false, Ordering::Relaxed);
    #[cfg(unix)]
    {
        extern "C" fn handle(_sig: libc::c_int) {
            STOP.store(true, Ordering::Relaxed);
        }
        let handler = handle as *const () as libc::sighandler_t;
        for signal in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
            unsafe { libc::signal(signal, handler) };
        }
    }
    #[cfg(windows)]
    crate::native::on_console_close(&STOP);
    &STOP
}
