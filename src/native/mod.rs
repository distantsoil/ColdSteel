//! Operating-system audio and process access. Every platform module exports
//! the same functions; device names are the strings the OS shows to users
//! (PipeWire node names on Linux).

#[cfg(target_os = "linux")]
#[path = "linux.rs"]
mod imp;
#[cfg(target_os = "macos")]
#[path = "macos.rs"]
mod imp;
#[cfg(windows)]
#[path = "windows.rs"]
mod imp;

pub use imp::*;

#[derive(Clone, Copy)]
pub(crate) enum Endpoint {
    Output,
    Mic,
}
