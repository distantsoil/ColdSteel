//! HID transport for the Arctis Nova Pro Wireless base station.
//!
//! Linux talks to /dev/hidraw directly. Windows uses a small dynamic binding
//! to hid.dll/setupapi.dll so the binary has no import-library build step.
//! macOS talks to IOKit's HIDManager through framework FFI.

pub trait Transport: Send {
    fn write(&self, data: &[u8]) -> Result<(), String>;
    /// `Ok(None)` means the timeout elapsed with no report.
    fn read(&self, timeout_ms: u32) -> Result<Option<Vec<u8>>, String>;
    fn send_feature_report(&self, data: &[u8]) -> Result<(), String>;
    fn description(&self) -> String;
    fn path(&self) -> String;
    /// USB product id when the transport knows it (used by device detection).
    fn product_id(&self) -> Option<u16> {
        None
    }
}

pub fn open_device() -> Result<Box<dyn Transport>, String> {
    #[cfg(target_os = "linux")]
    {
        linux::open()
    }
    #[cfg(windows)]
    {
        windows::open()
    }
    #[cfg(target_os = "macos")]
    {
        macos::open()
    }
    #[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
    {
        Err("ColdSteel supports Linux, Windows and macOS only".into())
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use super::Transport;
    use crate::protocol::{PRODUCT_IDS, VENDOR_ID};
    use std::ffi::CString;
    use std::fs;
    use std::os::unix::ffi::OsStrExt;
    use std::path::{Path, PathBuf};

    pub struct HidrawTransport {
        fd: i32,
        path: String,
        description: String,
        pid: u16,
    }

    impl Drop for HidrawTransport {
        fn drop(&mut self) {
            if self.fd >= 0 {
                unsafe {
                    libc::close(self.fd);
                }
            }
        }
    }

    fn linux_candidates() -> Vec<(PathBuf, u16)> {
        let mut found = Vec::new();
        let root = Path::new("/sys/class/hidraw");
        let Ok(entries) = fs::read_dir(root) else {
            return found;
        };
        for entry in entries.flatten() {
            let dev_dir = entry.path().join("device");
            let Ok(uevent) = fs::read_to_string(dev_dir.join("uevent")) else {
                continue;
            };
            let mut ids = None;
            for line in uevent.lines() {
                if let Some(rest) = line.strip_prefix("HID_ID=") {
                    let parts: Vec<&str> = rest.trim().split(':').collect();
                    if parts.len() == 3 {
                        ids = Some((
                            u32::from_str_radix(parts[0], 16),
                            u32::from_str_radix(parts[1], 16),
                            u32::from_str_radix(parts[2], 16),
                        ));
                    }
                    break;
                }
            }
            let Some((Ok(bus), Ok(vid), Ok(pid))) = ids else {
                continue;
            };
            if bus != 3 || vid as u16 != VENDOR_ID || !PRODUCT_IDS.contains(&(pid as u16)) {
                continue;
            }
            let mut interface: Option<u16> = fs::read_to_string(dev_dir.join("..").join("bInterfaceNumber"))
                .ok()
                .and_then(|s| u16::from_str_radix(s.trim(), 16).ok());
            if interface.is_none() {
                if let Ok(real) = fs::canonicalize(entry.path()) {
                    if real.to_string_lossy().contains(":1.4") {
                        interface = Some(4);
                    }
                }
            }
            if interface != Some(4) {
                continue;
            }
            if let Some(name) = entry.file_name().to_str() {
                found.push((PathBuf::from("/dev").join(name), pid as u16));
            }
        }
        found.sort();
        found
    }

    pub fn open() -> Result<Box<dyn Transport>, String> {
        let (path, pid) = if let Ok(override_path) = std::env::var("COLDSTEEL_HIDRAW") {
            if override_path.is_empty() {
                return Err("COLDSTEEL_HIDRAW is set but empty".into());
            }
            (PathBuf::from(override_path), 0)
        } else {
            let candidates = linux_candidates();
            if candidates.is_empty() {
                return Err(format!(
                    "Arctis Nova Pro Wireless base station not found (USB {:04x}:{:04x}/{:04x}/{:04x}); is it plugged in and is the udev rule installed?",
                    VENDOR_ID, PRODUCT_IDS[0], PRODUCT_IDS[1], PRODUCT_IDS[2]
                ));
            }
            candidates.into_iter().next().unwrap()
        };
        let cpath = CString::new(path.as_os_str().as_bytes())
            .map_err(|_| format!("invalid hidraw path: {}", path.display()))?;
        let fd = unsafe {
            libc::open(
                cpath.as_ptr(),
                libc::O_RDWR | libc::O_NONBLOCK | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EACCES) {
                return Err(format!(
                    "permission denied opening {}; install packaging/udev/70-coldsteel.rules and re-login (or run udevadm control --reload-rules && udevadm trigger)",
                    path.display()
                ));
            }
            return Err(format!("open {}: {err}", path.display()));
        }
        Ok(Box::new(HidrawTransport {
            fd,
            path: path.to_string_lossy().into_owned(),
            description: "Arctis Nova Pro Wireless".into(),
            pid,
        }))
    }

    impl Transport for HidrawTransport {
        fn write(&self, data: &[u8]) -> Result<(), String> {
            loop {
                let written = unsafe { libc::write(self.fd, data.as_ptr() as *const _, data.len()) };
                if written < 0 {
                    let err = std::io::Error::last_os_error();
                    if err.kind() == std::io::ErrorKind::Interrupted {
                        continue;
                    }
                    return Err(format!("hidraw write: {err}"));
                }
                if written as usize != data.len() {
                    return Err(format!("short hidraw write: {written}/{} bytes", data.len()));
                }
                return Ok(());
            }
        }

        fn read(&self, timeout_ms: u32) -> Result<Option<Vec<u8>>, String> {
            let mut pfd = libc::pollfd {
                fd: self.fd,
                events: libc::POLLIN,
                revents: 0,
            };
            let timeout = timeout_ms.min(i32::MAX as u32) as i32;
            let rc = unsafe { libc::poll(&mut pfd, 1, timeout) };
            if rc < 0 {
                let err = std::io::Error::last_os_error();
                if err.kind() == std::io::ErrorKind::Interrupted {
                    return Ok(None);
                }
                return Err(format!("hidraw poll: {err}"));
            }
            if rc == 0 {
                return Ok(None);
            }
            if pfd.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0 {
                return Err("hidraw device disconnected".into());
            }
            let mut buf = [0u8; 64];
            loop {
                let n = unsafe { libc::read(self.fd, buf.as_mut_ptr() as *mut _, buf.len()) };
                if n > 0 {
                    return Ok(Some(buf[..n as usize].to_vec()));
                }
                if n == 0 {
                    return Err("hidraw device closed".into());
                }
                let err = std::io::Error::last_os_error();
                match err.kind() {
                    std::io::ErrorKind::Interrupted => continue,
                    std::io::ErrorKind::WouldBlock => return Ok(None),
                    _ => return Err(format!("hidraw read: {err}")),
                }
            }
        }

        fn send_feature_report(&self, data: &[u8]) -> Result<(), String> {
            // HIDIOCSFEATURE(len) = _IOC(_IOC_WRITE|_IOC_READ, 'H', 0x06, len)
            let request = 0xC000_0000u64 | ((data.len() as u64) << 16) | (('H' as u64) << 8) | 0x06;
            let mut buf = data.to_vec();
            let rc = unsafe { libc::ioctl(self.fd, request as _, buf.as_mut_ptr()) };
            if rc < 0 {
                return Err(format!(
                    "hidraw HIDIOCSFEATURE({}) failed: {}",
                    buf.len(),
                    std::io::Error::last_os_error()
                ));
            }
            Ok(())
        }

        fn description(&self) -> String {
            self.description.clone()
        }

        fn path(&self) -> String {
            self.path.clone()
        }

        fn product_id(&self) -> Option<u16> {
            Some(self.pid)
        }
    }
}

#[cfg(windows)]
mod windows {
    use super::Transport;
    use crate::protocol::{PRODUCT_IDS, VENDOR_ID};
    use libloading::{Library, Symbol};
    use std::ffi::c_void;
    use std::ptr;

    type Handle = *mut c_void;
    type Bool = i32;
    type Dword = u32;
    type Ulong = u32;
    type Ushort = u16;
    type Wchar = u16;
    type NtStatus = i32;

    const INVALID_HANDLE_VALUE: Handle = -1isize as Handle;
    const GENERIC_READ: Dword = 0x8000_0000;
    const GENERIC_WRITE: Dword = 0x4000_0000;
    const FILE_SHARE_READ: Dword = 0x0000_0001;
    const FILE_SHARE_WRITE: Dword = 0x0000_0002;
    const OPEN_EXISTING: Dword = 3;
    const FILE_ATTRIBUTE_NORMAL: Dword = 0x0000_0080;
    const FILE_FLAG_OVERLAPPED: Dword = 0x4000_0000;
    const DIGCF_PRESENT: Dword = 0x0000_0002;
    const DIGCF_DEVICEINTERFACE: Dword = 0x0000_0010;
    const ERROR_IO_PENDING: Dword = 997;
    const WAIT_OBJECT_0: Dword = 0;
    const HID_USAGE_PAGE_VENDOR_CONTROL: u16 = 0xFFC0;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Guid {
        data1: u32,
        data2: u16,
        data3: u16,
        data4: [u8; 8],
    }

    impl Guid {
        fn zero() -> Self {
            Self {
                data1: 0,
                data2: 0,
                data3: 0,
                data4: [0; 8],
            }
        }
    }

    #[repr(C)]
    struct SpDeviceInterfaceData {
        cb_size: Dword,
        interface_class_guid: Guid,
        flags: Dword,
        reserved: usize,
    }

    #[repr(C)]
    struct HidAttributes {
        size: Ulong,
        vendor_id: Ushort,
        product_id: Ushort,
        version_number: Ushort,
    }

    #[repr(C)]
    struct Overlapped {
        internal: usize,
        internal_high: usize,
        offset: Dword,
        offset_high: Dword,
        h_event: Handle,
    }

    type HidGetGuid = unsafe extern "system" fn(*mut Guid);
    type HidGetAttributes = unsafe extern "system" fn(Handle, *mut HidAttributes) -> Bool;
    type HidGetPreparsedData = unsafe extern "system" fn(Handle, *mut *mut c_void) -> Bool;
    type HidpGetCaps = unsafe extern "system" fn(*mut c_void, *mut c_void) -> NtStatus;
    type HidFreePreparsedData = unsafe extern "system" fn(*mut c_void) -> Bool;
    type HidSetFeature = unsafe extern "system" fn(Handle, *const u8, Ulong) -> Bool;
    type SetupDiGetClassDevsW =
        unsafe extern "system" fn(*const Guid, *const Wchar, Handle, Dword) -> Handle;
    type SetupDiEnumDeviceInterfaces = unsafe extern "system" fn(
        Handle,
        *mut c_void,
        *const Guid,
        Dword,
        *mut SpDeviceInterfaceData,
    ) -> Bool;
    type SetupDiGetDeviceInterfaceDetailW = unsafe extern "system" fn(
        Handle,
        *mut SpDeviceInterfaceData,
        *mut c_void,
        Dword,
        *mut Dword,
        *mut c_void,
    ) -> Bool;
    type SetupDiDestroyDeviceInfoList = unsafe extern "system" fn(Handle) -> Bool;

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateFileW(
            lp_file_name: *const Wchar,
            dw_desired_access: Dword,
            dw_share_mode: Dword,
            lp_security_attributes: *mut c_void,
            dw_creation_disposition: Dword,
            dw_flags_and_attributes: Dword,
            h_template_file: Handle,
        ) -> Handle;
        fn ReadFile(
            h_file: Handle,
            lp_buffer: *mut c_void,
            n_number_of_bytes_to_read: Dword,
            lp_number_of_bytes_read: *mut Dword,
            lp_overlapped: *mut Overlapped,
        ) -> Bool;
        fn WriteFile(
            h_file: Handle,
            lp_buffer: *const c_void,
            n_number_of_bytes_to_write: Dword,
            lp_number_of_bytes_written: *mut Dword,
            lp_overlapped: *mut Overlapped,
        ) -> Bool;
        fn CloseHandle(h_object: Handle) -> Bool;
        fn CreateEventW(
            lp_event_attributes: *mut c_void,
            b_manual_reset: Bool,
            b_initial_state: Bool,
            lp_name: *const Wchar,
        ) -> Handle;
        fn ResetEvent(h_event: Handle) -> Bool;
        fn WaitForSingleObject(h_handle: Handle, dw_milliseconds: Dword) -> Dword;
        fn CancelIoEx(h_file: Handle, lp_overlapped: *mut Overlapped) -> Bool;
        fn GetOverlappedResult(
            h_file: Handle,
            lp_overlapped: *mut Overlapped,
            lp_number_of_bytes_transferred: *mut Dword,
            b_wait: Bool,
        ) -> Bool;
        fn GetLastError() -> Dword;
    }

    fn last_error() -> String {
        std::io::Error::from_raw_os_error(unsafe { GetLastError() } as i32).to_string()
    }

    fn wide_cstr(path: &str) -> Vec<Wchar> {
        path.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn open_handle(path: &[Wchar], overlapped: bool) -> Result<Handle, String> {
        let flags = FILE_ATTRIBUTE_NORMAL | if overlapped { FILE_FLAG_OVERLAPPED } else { 0 };
        let handle = unsafe {
            CreateFileW(
                path.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                ptr::null_mut(),
                OPEN_EXISTING,
                flags,
                ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(format!("CreateFileW failed: {}", last_error()));
        }
        Ok(handle)
    }

    fn usage_page(handle: Handle, get_preparsed: &HidGetPreparsedData, get_caps: &HidpGetCaps, free_preparsed: &HidFreePreparsedData) -> Option<u16> {
        let mut preparsed: *mut c_void = ptr::null_mut();
        let ok = unsafe { get_preparsed(handle, &mut preparsed) };
        if ok == 0 || preparsed.is_null() {
            return None;
        }
        let mut caps = [0u8; 256];
        let status = unsafe { get_caps(preparsed, caps.as_mut_ptr() as *mut c_void) };
        unsafe {
            free_preparsed(preparsed);
        }
        if status < 0 {
            return None;
        }
        Some(u16::from_ne_bytes([caps[2], caps[3]]))
    }

    pub struct WindowsHid {
        write_handle: Handle,
        read_handle: Handle,
        read_event: Handle,
        path: String,
        hid_lib: Library,
        description: String,
        product_id: u16,
    }

    // Handles are kernel objects; access is serialized by the caller's Mutex.
    unsafe impl Send for WindowsHid {}

    impl Drop for WindowsHid {
        fn drop(&mut self) {
            unsafe {
                if self.write_handle != INVALID_HANDLE_VALUE && !self.write_handle.is_null() {
                    CloseHandle(self.write_handle);
                }
                if self.read_handle != INVALID_HANDLE_VALUE && !self.read_handle.is_null() {
                    CloseHandle(self.read_handle);
                }
                if self.read_event != INVALID_HANDLE_VALUE && !self.read_event.is_null() {
                    CloseHandle(self.read_event);
                }
            }
        }
    }

    pub fn open() -> Result<Box<dyn Transport>, String> {
        let hid_lib = unsafe { Library::new("hid.dll") }.map_err(|e| format!("load hid.dll: {e}"))?;
        let setupapi = unsafe { Library::new("setupapi.dll") }
            .map_err(|e| format!("load setupapi.dll: {e}"))?;

        let get_guid: Symbol<HidGetGuid> = unsafe { hid_lib.get(b"HidD_GetHidGuid\0") }
            .map_err(|e| format!("HidD_GetHidGuid: {e}"))?;
        let get_attributes: Symbol<HidGetAttributes> = unsafe { hid_lib.get(b"HidD_GetAttributes\0") }
            .map_err(|e| format!("HidD_GetAttributes: {e}"))?;
        let get_preparsed: Symbol<HidGetPreparsedData> =
            unsafe { hid_lib.get(b"HidD_GetPreparsedData\0") }
                .map_err(|e| format!("HidD_GetPreparsedData: {e}"))?;
        let get_caps: Symbol<HidpGetCaps> = unsafe { hid_lib.get(b"HidP_GetCaps\0") }
            .map_err(|e| format!("HidP_GetCaps: {e}"))?;
        let free_preparsed: Symbol<HidFreePreparsedData> =
            unsafe { hid_lib.get(b"HidD_FreePreparsedData\0") }
                .map_err(|e| format!("HidD_FreePreparsedData: {e}"))?;
        let get_class_devs: Symbol<SetupDiGetClassDevsW> =
            unsafe { setupapi.get(b"SetupDiGetClassDevsW\0") }
                .map_err(|e| format!("SetupDiGetClassDevsW: {e}"))?;
        let enum_interfaces: Symbol<SetupDiEnumDeviceInterfaces> =
            unsafe { setupapi.get(b"SetupDiEnumDeviceInterfaces\0") }
                .map_err(|e| format!("SetupDiEnumDeviceInterfaces: {e}"))?;
        let get_detail: Symbol<SetupDiGetDeviceInterfaceDetailW> =
            unsafe { setupapi.get(b"SetupDiGetDeviceInterfaceDetailW\0") }
                .map_err(|e| format!("SetupDiGetDeviceInterfaceDetailW: {e}"))?;
        let destroy_list: Symbol<SetupDiDestroyDeviceInfoList> =
            unsafe { setupapi.get(b"SetupDiDestroyDeviceInfoList\0") }
                .map_err(|e| format!("SetupDiDestroyDeviceInfoList: {e}"))?;

        let mut guid = Guid::zero();
        unsafe {
            get_guid(&mut guid);
        }
        let dev_info = unsafe {
            get_class_devs(
                &guid,
                ptr::null(),
                ptr::null_mut(),
                DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
            )
        };
        if dev_info == INVALID_HANDLE_VALUE {
            return Err(format!(
                "SetupDiGetClassDevsW failed: {}",
                last_error()
            ));
        }

        let mut found: Option<(Handle, String, u16)> = None;
        let mut index: Dword = 0;
        loop {
            let mut iface = SpDeviceInterfaceData {
                cb_size: std::mem::size_of::<SpDeviceInterfaceData>() as Dword,
                interface_class_guid: guid,
                flags: 0,
                reserved: 0,
            };
            let ok = unsafe {
                enum_interfaces(dev_info, ptr::null_mut(), &guid, index, &mut iface)
            };
            if ok == 0 {
                break;
            }
            index += 1;
            let mut needed: Dword = 0;
            unsafe {
                get_detail(
                    dev_info,
                    &mut iface,
                    ptr::null_mut(),
                    0,
                    &mut needed,
                    ptr::null_mut(),
                );
            }
            if needed == 0 {
                continue;
            }
            let mut buf = vec![0u8; needed as usize];
            // cbSize is 8 on 64-bit Windows, 6 on 32-bit; DevicePath is at offset 4.
            let cb_size: u32 = if std::mem::size_of::<usize>() == 8 { 8 } else { 6 };
            buf[..4].copy_from_slice(&cb_size.to_ne_bytes());
            let ok = unsafe {
                get_detail(
                    dev_info,
                    &mut iface,
                    buf.as_mut_ptr() as *mut c_void,
                    needed,
                    ptr::null_mut(),
                    ptr::null_mut(),
                )
            };
            if ok == 0 {
                continue;
            }
            let wide: Vec<u16> = buf[4..]
                .chunks_exact(2)
                .map(|c| u16::from_ne_bytes([c[0], c[1]]))
                .take_while(|&w| w != 0)
                .collect();
            if wide.is_empty() {
                continue;
            }
            let path = String::from_utf16_lossy(&wide);
            let open_path = wide_cstr(&path);
            let handle = match open_handle(&open_path, false) {
                Ok(h) => h,
                Err(e) => {
                    if std::env::var("COLDSTEEL_DEBUG").is_ok() {
                        eprintln!("{path}: {e}");
                    }
                    continue;
                }
            };
            let mut attrs = HidAttributes {
                size: std::mem::size_of::<HidAttributes>() as Ulong,
                vendor_id: 0,
                product_id: 0,
                version_number: 0,
            };
            let got_attrs = unsafe { get_attributes(handle, &mut attrs) } != 0;
            let is_ours = got_attrs
                && attrs.vendor_id == VENDOR_ID
                && PRODUCT_IDS.contains(&attrs.product_id);
            let page = if is_ours {
                usage_page(handle, &*get_preparsed, &*get_caps, &*free_preparsed)
            } else {
                None
            };
            let is_control = is_ours && page == Some(HID_USAGE_PAGE_VENDOR_CONTROL);
            if std::env::var("COLDSTEEL_DEBUG").is_ok() && is_ours {
                eprintln!(
                    "candidate {path}: attrs={got_attrs} vid={:04x} pid={:04x} page={page:?}",
                    attrs.vendor_id, attrs.product_id
                );
            }
            if is_control {
                found = Some((handle, path, attrs.product_id));
                break;
            }
            unsafe {
                CloseHandle(handle);
            }
        }
        unsafe {
            destroy_list(dev_info);
        }
        drop(setupapi);

        let Some((write_handle, path, product_id)) = found else {
            return Err(format!(
                "Arctis Nova Pro Wireless base station not found (USB {:04x}:{:04x}/{:04x}/{:04x})",
                VENDOR_ID, PRODUCT_IDS[0], PRODUCT_IDS[1], PRODUCT_IDS[2]
            ));
        };
        let wide = wide_cstr(&path);
        let read_handle = match open_handle(&wide, true) {
            Ok(h) => h,
            Err(e) => {
                unsafe {
                    CloseHandle(write_handle);
                }
                return Err(e);
            }
        };
        let read_event = unsafe { CreateEventW(ptr::null_mut(), 1, 0, ptr::null()) };
        if read_event == INVALID_HANDLE_VALUE || read_event.is_null() {
            let err = last_error();
            unsafe {
                CloseHandle(write_handle);
                CloseHandle(read_handle);
            }
            return Err(format!("CreateEventW failed: {err}"));
        }
        Ok(Box::new(WindowsHid {
            write_handle,
            read_handle,
            read_event,
            path,
            hid_lib,
            description: "Arctis Nova Pro Wireless".into(),
            product_id,
        }))
    }

    impl Transport for WindowsHid {
        fn write(&self, data: &[u8]) -> Result<(), String> {
            let mut written: Dword = 0;
            let ok = unsafe {
                WriteFile(
                    self.write_handle,
                    data.as_ptr() as *const c_void,
                    data.len() as Dword,
                    &mut written,
                    ptr::null_mut(),
                )
            };
            if ok == 0 || written as usize != data.len() {
                return Err(format!("HID write failed: {}", last_error()));
            }
            Ok(())
        }

        fn read(&self, timeout_ms: u32) -> Result<Option<Vec<u8>>, String> {
            let mut buf = [0u8; 64];
            let mut read: Dword = 0;
            let mut ov = Overlapped {
                internal: 0,
                internal_high: 0,
                offset: 0,
                offset_high: 0,
                h_event: self.read_event,
            };
            unsafe {
                ResetEvent(self.read_event);
            }
            let ok = unsafe {
                ReadFile(
                    self.read_handle,
                    buf.as_mut_ptr() as *mut c_void,
                    buf.len() as Dword,
                    &mut read,
                    &mut ov,
                )
            };
            if ok != 0 {
                return Ok(if read > 0 {
                    Some(buf[..read as usize].to_vec())
                } else {
                    None
                });
            }
            if unsafe { GetLastError() } != ERROR_IO_PENDING {
                return Err(format!("HID read failed: {}", last_error()));
            }
            let wait_ms = timeout_ms.min(i32::MAX as u32);
            let wait = unsafe { WaitForSingleObject(self.read_event, wait_ms) };
            if wait == WAIT_OBJECT_0 {
                let ok = unsafe {
                    GetOverlappedResult(self.read_handle, &mut ov, &mut read, 0)
                };
                if ok != 0 && read > 0 {
                    return Ok(Some(buf[..read as usize].to_vec()));
                }
                return Err(format!("HID read failed: {}", last_error()));
            }
            // Timed out (or failed): cancel and wait for the kernel to release
            // the overlapped structure and buffer before returning. A report
            // may still complete in this window; keep it if so.
            unsafe {
                CancelIoEx(self.read_handle, &mut ov);
                let ok = GetOverlappedResult(self.read_handle, &mut ov, &mut read, 1);
                if ok != 0 && read > 0 {
                    return Ok(Some(buf[..read as usize].to_vec()));
                }
            }
            Ok(None)
        }

        fn send_feature_report(&self, data: &[u8]) -> Result<(), String> {
            let set_feature: Symbol<HidSetFeature> = unsafe { self.hid_lib.get(b"HidD_SetFeature\0") }
                .map_err(|e| format!("HidD_SetFeature: {e}"))?;
            let ok = unsafe { set_feature(self.write_handle, data.as_ptr(), data.len() as Ulong) };
            if ok == 0 {
                return Err(format!("HID feature report failed: {}", last_error()));
            }
            Ok(())
        }

        fn description(&self) -> String {
            self.description.clone()
        }

        fn path(&self) -> String {
            self.path.clone()
        }

        fn product_id(&self) -> Option<u16> {
            Some(self.product_id)
        }
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use super::Transport;
    use crate::protocol::{PRODUCT_IDS, VENDOR_ID};
    use std::collections::VecDeque;
    use std::ffi::{c_char, c_void, CString};
    use std::ptr;
    use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
    use std::sync::{Arc, Condvar, Mutex};
    use std::thread::{self, JoinHandle};
    use std::time::{Duration, Instant};

    type CFAllocatorRef = *const c_void;
    type CFStringRef = *const c_void;
    type CFNumberRef = *const c_void;
    type CFTypeRef = *const c_void;
    type CFDictionaryRef = *const c_void;
    type CFMutableDictionaryRef = *mut c_void;
    type CFSetRef = *const c_void;
    type CFIndex = isize;
    type CFTypeID = usize;
    type CFStringEncoding = u32;
    type CFNumberType = i32;
    type Boolean = u8;
    type CFRunLoopRef = *mut c_void;
    type CFRunLoopMode = CFStringRef;
    type IOHIDManagerRef = *mut c_void;
    type IOHIDDeviceRef = *const c_void;
    type IOReturn = i32;
    type IOOptionBits = u32;
    type IOHIDReportType = u32;

    const CF_STRING_ENCODING_UTF8: CFStringEncoding = 0x0800_0100;
    const CF_NUMBER_SINT32: CFNumberType = 3;
    const IOHID_REPORT_OUTPUT: IOHIDReportType = 1;
    const IOHID_REPORT_FEATURE: IOHIDReportType = 2;
    const IO_RETURN_SUCCESS: IOReturn = 0;
    const HID_USAGE_PAGE_VENDOR_CONTROL: i32 = 0xFFC0;
    const MAX_REPORT_LEN: usize = 4096;

    // Function pointers are stored as usize so the extern statics are Sync.
    #[repr(C)]
    #[allow(dead_code)]
    struct CFDictionaryKeyCallBacks {
        version: isize,
        retain: usize,
        release: usize,
        copy_description: usize,
        equal: usize,
        hash: usize,
    }

    #[repr(C)]
    #[allow(dead_code)]
    struct CFDictionaryValueCallBacks {
        version: isize,
        retain: usize,
        release: usize,
        copy_description: usize,
        equal: usize,
    }

    type IOHIDReportCallback = unsafe extern "C" fn(
        context: *mut c_void,
        result: IOReturn,
        sender: *mut c_void,
        report_type: IOHIDReportType,
        report_id: u32,
        report: *mut u8,
        report_length: CFIndex,
    );
    type IOHIDRemovalCallback =
        unsafe extern "C" fn(context: *mut c_void, result: IOReturn, sender: *mut c_void);

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        static kCFTypeDictionaryKeyCallBacks: CFDictionaryKeyCallBacks;
        static kCFTypeDictionaryValueCallBacks: CFDictionaryValueCallBacks;
        static kCFRunLoopDefaultMode: usize;

        fn CFRelease(cf: CFTypeRef);
        fn CFRetain(cf: CFTypeRef) -> CFTypeRef;
        fn CFGetTypeID(cf: CFTypeRef) -> CFTypeID;
        fn CFStringGetTypeID() -> CFTypeID;
        fn CFNumberGetTypeID() -> CFTypeID;
        fn CFStringCreateWithCString(
            alloc: CFAllocatorRef,
            c_str: *const c_char,
            encoding: CFStringEncoding,
        ) -> CFStringRef;
        fn CFStringGetCString(
            the_string: CFStringRef,
            buffer: *mut c_char,
            buffer_size: CFIndex,
            encoding: CFStringEncoding,
        ) -> Boolean;
        fn CFNumberCreate(
            alloc: CFAllocatorRef,
            the_type: CFNumberType,
            value_ptr: *const c_void,
        ) -> CFNumberRef;
        fn CFNumberGetValue(
            number: CFNumberRef,
            the_type: CFNumberType,
            value_ptr: *mut c_void,
        ) -> Boolean;
        fn CFDictionaryCreateMutable(
            alloc: CFAllocatorRef,
            capacity: CFIndex,
            key_callbacks: *const CFDictionaryKeyCallBacks,
            value_callbacks: *const CFDictionaryValueCallBacks,
        ) -> CFMutableDictionaryRef;
        fn CFDictionarySetValue(dict: CFMutableDictionaryRef, key: *const c_void, value: *const c_void);
        fn CFSetGetCount(set: CFSetRef) -> CFIndex;
        fn CFSetGetValues(set: CFSetRef, values: *mut CFTypeRef);
        fn CFRunLoopGetCurrent() -> CFRunLoopRef;
        fn CFRunLoopRunInMode(
            mode: CFRunLoopMode,
            seconds: f64,
            return_after_source_handled: Boolean,
        ) -> i32;
    }

    #[link(name = "IOKit", kind = "framework")]
    extern "C" {
        fn IOHIDManagerCreate(alloc: CFAllocatorRef, options: IOOptionBits) -> IOHIDManagerRef;
        fn IOHIDManagerSetDeviceMatching(manager: IOHIDManagerRef, matching: CFDictionaryRef);
        fn IOHIDManagerOpen(manager: IOHIDManagerRef, options: IOOptionBits) -> IOReturn;
        fn IOHIDManagerClose(manager: IOHIDManagerRef, options: IOOptionBits) -> IOReturn;
        fn IOHIDManagerScheduleWithRunLoop(
            manager: IOHIDManagerRef,
            run_loop: CFRunLoopRef,
            mode: CFRunLoopMode,
        );
        fn IOHIDManagerUnscheduleFromRunLoop(
            manager: IOHIDManagerRef,
            run_loop: CFRunLoopRef,
            mode: CFRunLoopMode,
        );
        fn IOHIDManagerCopyDevices(manager: IOHIDManagerRef) -> CFSetRef;
        fn IOHIDDeviceOpen(device: IOHIDDeviceRef, options: IOOptionBits) -> IOReturn;
        fn IOHIDDeviceClose(device: IOHIDDeviceRef, options: IOOptionBits) -> IOReturn;
        fn IOHIDDeviceGetProperty(device: IOHIDDeviceRef, key: CFStringRef) -> CFTypeRef;
        fn IOHIDDeviceSetReport(
            device: IOHIDDeviceRef,
            report_type: IOHIDReportType,
            report_id: CFIndex,
            report: *const u8,
            report_length: CFIndex,
        ) -> IOReturn;
        fn IOHIDDeviceRegisterInputReportCallback(
            device: IOHIDDeviceRef,
            report: *mut u8,
            report_length: CFIndex,
            callback: Option<IOHIDReportCallback>,
            context: *mut c_void,
        );
        fn IOHIDDeviceRegisterRemovalCallback(
            device: IOHIDDeviceRef,
            callback: Option<IOHIDRemovalCallback>,
            context: *mut c_void,
        );
        fn IOHIDDeviceScheduleWithRunLoop(
            device: IOHIDDeviceRef,
            run_loop: CFRunLoopRef,
            mode: CFRunLoopMode,
        );
        fn IOHIDDeviceUnscheduleFromRunLoop(
            device: IOHIDDeviceRef,
            run_loop: CFRunLoopRef,
            mode: CFRunLoopMode,
        );
    }

    struct HidCandidate {
        device: IOHIDDeviceRef,
        pid: u16,
        location: i32,
        product: Option<String>,
        max_input_report_size: usize,
    }

    struct MacState {
        queue: Mutex<VecDeque<Vec<u8>>>,
        ready: Condvar,
        stop: AtomicBool,
        disconnected: AtomicBool,
        last_result: AtomicI32,
    }

    pub struct MacHid {
        manager: IOHIDManagerRef,
        device: IOHIDDeviceRef,
        input_buffer: Box<[u8]>,
        state: Arc<MacState>,
        thread: Option<JoinHandle<()>>,
        path: String,
        description: String,
        product_id: u16,
    }

    // IOKit device refs are thread-safe handles; reads are serialized by the
    // caller's device lock and the reader thread owns run-loop delivery.
    unsafe impl Send for MacHid {}

    unsafe fn default_run_loop_mode() -> CFRunLoopMode {
        kCFRunLoopDefaultMode as CFRunLoopMode
    }

    unsafe fn cf_string(text: &str) -> Option<CFStringRef> {
        let c = CString::new(text).ok()?;
        let value = CFStringCreateWithCString(ptr::null(), c.as_ptr(), CF_STRING_ENCODING_UTF8);
        if value.is_null() {
            None
        } else {
            Some(value)
        }
    }

    unsafe fn cf_i32(value: i32) -> Option<CFNumberRef> {
        let number = CFNumberCreate(
            ptr::null(),
            CF_NUMBER_SINT32,
            &value as *const i32 as *const c_void,
        );
        if number.is_null() {
            None
        } else {
            Some(number)
        }
    }

    unsafe fn property_i32(device: IOHIDDeviceRef, key: &str) -> Option<i32> {
        let key_ref = cf_string(key)?;
        let prop = IOHIDDeviceGetProperty(device, key_ref);
        CFRelease(key_ref);
        if prop.is_null() || CFGetTypeID(prop) != CFNumberGetTypeID() {
            return None;
        }
        let mut value = 0i32;
        let ok = CFNumberGetValue(
            prop,
            CF_NUMBER_SINT32,
            &mut value as *mut i32 as *mut c_void,
        );
        if ok != 0 {
            Some(value)
        } else {
            None
        }
    }

    unsafe fn property_string(device: IOHIDDeviceRef, key: &str) -> Option<String> {
        let key_ref = cf_string(key)?;
        let prop = IOHIDDeviceGetProperty(device, key_ref);
        CFRelease(key_ref);
        if prop.is_null() || CFGetTypeID(prop) != CFStringGetTypeID() {
            return None;
        }
        let mut buf = [0 as c_char; 256];
        let ok = CFStringGetCString(
            prop,
            buf.as_mut_ptr(),
            buf.len() as CFIndex,
            CF_STRING_ENCODING_UTF8,
        );
        if ok == 0 {
            return None;
        }
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let bytes = std::slice::from_raw_parts(buf.as_ptr() as *const u8, len);
        String::from_utf8(bytes.to_vec()).ok()
    }

    unsafe fn vendor_matching() -> Result<CFDictionaryRef, String> {
        let key = cf_string("VendorID").ok_or("create CFString for VendorID")?;
        let val = cf_i32(VENDOR_ID as i32).ok_or("create CFNumber for VendorID")?;
        let dict = CFDictionaryCreateMutable(
            ptr::null(),
            0,
            &kCFTypeDictionaryKeyCallBacks,
            &kCFTypeDictionaryValueCallBacks,
        );
        if dict.is_null() {
            CFRelease(key);
            CFRelease(val);
            return Err("CFDictionaryCreateMutable failed".into());
        }
        CFDictionarySetValue(dict, key, val);
        CFRelease(key);
        CFRelease(val);
        Ok(dict)
    }

    unsafe fn copy_devices(manager: IOHIDManagerRef) -> Vec<IOHIDDeviceRef> {
        let set = IOHIDManagerCopyDevices(manager);
        if set.is_null() {
            return Vec::new();
        }
        let count = CFSetGetCount(set);
        let mut devices = Vec::new();
        if count > 0 {
            let mut values: Vec<CFTypeRef> = vec![ptr::null(); count as usize];
            CFSetGetValues(set, values.as_mut_ptr());
            for value in values {
                if !value.is_null() {
                    CFRetain(value);
                    devices.push(value as IOHIDDeviceRef);
                }
            }
        }
        CFRelease(set);
        devices
    }

    /// Create a manager matching SteelSeries devices, schedule it briefly to
    /// let IOKit populate its device set, and return the retained devices.
    unsafe fn enumerate_raw() -> Result<(IOHIDManagerRef, CFRunLoopRef, Vec<IOHIDDeviceRef>), String> {
        let manager = IOHIDManagerCreate(ptr::null(), 0);
        if manager.is_null() {
            return Err("IOHIDManagerCreate failed".into());
        }
        let matching = match vendor_matching() {
            Ok(dict) => dict,
            Err(e) => {
                CFRelease(manager);
                return Err(e);
            }
        };
        IOHIDManagerSetDeviceMatching(manager, matching);
        CFRelease(matching);
        let run_loop = CFRunLoopGetCurrent();
        IOHIDManagerScheduleWithRunLoop(manager, run_loop, default_run_loop_mode());
        let open_rc = IOHIDManagerOpen(manager, 0);
        if open_rc != IO_RETURN_SUCCESS {
            IOHIDManagerUnscheduleFromRunLoop(manager, run_loop, default_run_loop_mode());
            CFRelease(manager);
            return Err(format!("IOHIDManagerOpen failed: IOReturn 0x{open_rc:08x}"));
        }
        let mut devices = Vec::new();
        for _ in 0..20 {
            CFRunLoopRunInMode(default_run_loop_mode(), 0.005, 0);
            devices = copy_devices(manager);
            if !devices.is_empty() {
                break;
            }
        }
        IOHIDManagerUnscheduleFromRunLoop(manager, run_loop, default_run_loop_mode());
        Ok((manager, run_loop, devices))
    }

    fn describe_device(device: IOHIDDeviceRef, pid: u16) -> HidCandidate {
        unsafe {
            let location = property_i32(device, "LocationID").unwrap_or(0);
            let product = property_string(device, "Product");
            let max_input_report_size = property_i32(device, "MaxInputReportSize")
                .map(|v| v.clamp(1, MAX_REPORT_LEN as i32) as usize)
                .unwrap_or(64);
            HidCandidate {
                device,
                pid,
                location,
                product,
                max_input_report_size,
            }
        }
    }

    pub(crate) fn enumerate_vendor_devices() -> Vec<(String, u16)> {
        unsafe {
            let (manager, _run_loop, devices) = match enumerate_raw() {
                Ok(value) => value,
                Err(_) => return Vec::new(),
            };
            let mut found = Vec::new();
            for device in devices {
                if let Some(pid) = property_i32(device, "ProductID") {
                    let pid = pid as u16;
                    let location = property_i32(device, "LocationID").unwrap_or(0);
                    let usage_page = property_i32(device, "PrimaryUsagePage").unwrap_or(0);
                    let path = format!(
                        "IOHIDDevice:{:04x}:{:04x}@0x{:08x}/usage=0x{:04x}",
                        VENDOR_ID, pid, location, usage_page
                    );
                    found.push((path, pid));
                }
                CFRelease(device);
            }
            IOHIDManagerClose(manager, 0);
            CFRelease(manager);
            found
        }
    }

    unsafe extern "C" fn input_report_callback(
        context: *mut c_void,
        result: IOReturn,
        _sender: *mut c_void,
        _report_type: IOHIDReportType,
        _report_id: u32,
        report: *mut u8,
        report_length: CFIndex,
    ) {
        if context.is_null() {
            return;
        }
        // SAFETY: context points at the Arc<MacState> held by MacHid until
        // the device callback is unregistered in Drop.
        let state = unsafe { &*(context as *const MacState) };
        if result != IO_RETURN_SUCCESS {
            state.last_result.store(result, Ordering::Relaxed);
            state.disconnected.store(true, Ordering::Release);
            state.ready.notify_all();
            return;
        }
        if report.is_null() || report_length <= 0 {
            return;
        }
        let len = (report_length as usize).min(MAX_REPORT_LEN);
        let frame = unsafe { std::slice::from_raw_parts(report, len) }.to_vec();
        let mut queue = match state.queue.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        if queue.len() >= 64 {
            queue.pop_front();
        }
        queue.push_back(frame);
        drop(queue);
        state.ready.notify_one();
    }

    unsafe extern "C" fn removal_callback(
        context: *mut c_void,
        _result: IOReturn,
        _sender: *mut c_void,
    ) {
        if context.is_null() {
            return;
        }
        // SAFETY: same lifetime guarantee as input_report_callback.
        let state = unsafe { &*(context as *const MacState) };
        state.disconnected.store(true, Ordering::Release);
        state.ready.notify_all();
    }

    pub fn open() -> Result<Box<dyn Transport>, String> {
        // IOKit enumeration pumps a CFRunLoop; keep it off the AppKit/egui main thread.
        thread::Builder::new()
            .name("coldsteel-macos-open".into())
            .spawn(open_inner)
            .map_err(|e| format!("spawn macOS HID open thread: {e}"))?
            .join()
            .map_err(|_| "macOS HID open thread panicked".to_string())?
    }

    fn open_inner() -> Result<Box<dyn Transport>, String> {
        unsafe {
            let (manager, _run_loop, devices) = enumerate_raw()?;
            let mut candidate: Option<HidCandidate> = None;
            for device in devices {
                let pid = property_i32(device, "ProductID").unwrap_or(0) as u16;
                let usage_page = property_i32(device, "PrimaryUsagePage").unwrap_or(0);
                let is_control = PRODUCT_IDS.contains(&pid)
                    && usage_page == HID_USAGE_PAGE_VENDOR_CONTROL;
                if is_control && candidate.is_none() {
                    candidate = Some(describe_device(device, pid));
                } else {
                    CFRelease(device);
                }
            }
            let Some(candidate) = candidate else {
                IOHIDManagerClose(manager, 0);
                CFRelease(manager);
                return Err(format!(
                    "Arctis Nova Pro Wireless base station not found on macOS (USB {:04x}:{:04x}/{:04x}/{:04x}, HID usage page 0xffc0)",
                    VENDOR_ID, PRODUCT_IDS[0], PRODUCT_IDS[1], PRODUCT_IDS[2]
                ));
            };
            let rc = IOHIDDeviceOpen(candidate.device, 0);
            if rc != IO_RETURN_SUCCESS {
                CFRelease(candidate.device);
                IOHIDManagerClose(manager, 0);
                CFRelease(manager);
                return Err(format!(
                    "IOHIDDeviceOpen failed for {:04x}:{:04x}: IOReturn 0x{:08x} (is SteelSeries GG using the device?)",
                    VENDOR_ID, candidate.pid, rc
                ));
            }
            let device = candidate.device;
            let buffer_len = candidate
                .max_input_report_size
                .saturating_add(1)
                .clamp(64, MAX_REPORT_LEN);
            let input_buffer = vec![0u8; buffer_len].into_boxed_slice();
            let state = Arc::new(MacState {
                queue: Mutex::new(VecDeque::new()),
                ready: Condvar::new(),
                stop: AtomicBool::new(false),
                disconnected: AtomicBool::new(false),
                last_result: AtomicI32::new(0),
            });
            let context = Arc::as_ptr(&state) as *mut c_void;
            IOHIDDeviceRegisterInputReportCallback(
                device,
                input_buffer.as_ptr() as *mut u8,
                input_buffer.len() as CFIndex,
                Some(input_report_callback),
                context,
            );
            IOHIDDeviceRegisterRemovalCallback(device, Some(removal_callback), context);
            let device_addr = device as usize;
            let thread_state = Arc::clone(&state);
            let thread = match thread::Builder::new()
                .name("coldsteel-macos-hid".into())
                .spawn(move || {
                    let device = device_addr as IOHIDDeviceRef;
                    let run_loop = CFRunLoopGetCurrent();
                    IOHIDDeviceScheduleWithRunLoop(device, run_loop, default_run_loop_mode());
                    while !thread_state.stop.load(Ordering::Acquire) {
                        let result = CFRunLoopRunInMode(default_run_loop_mode(), 0.025, 0);
                        // kCFRunLoopRunFinished: no sources; avoid spinning.
                        if result == 1 {
                            thread::sleep(Duration::from_millis(10));
                        }
                    }
                    IOHIDDeviceUnscheduleFromRunLoop(device, run_loop, default_run_loop_mode());
                })
            {
                Ok(handle) => handle,
                Err(e) => {
                    IOHIDDeviceRegisterInputReportCallback(
                        device,
                        input_buffer.as_ptr() as *mut u8,
                        input_buffer.len() as CFIndex,
                        None,
                        ptr::null_mut(),
                    );
                    IOHIDDeviceRegisterRemovalCallback(device, None, ptr::null_mut());
                    IOHIDDeviceClose(device, 0);
                    CFRelease(device);
                    IOHIDManagerClose(manager, 0);
                    CFRelease(manager);
                    return Err(format!("spawn macOS HID reader thread: {e}"));
                }
            };
            let path = format!(
                "IOHIDDevice:{:04x}:{:04x}@0x{:08x}",
                VENDOR_ID, candidate.pid, candidate.location
            );
            let description = candidate
                .product
                .unwrap_or_else(|| "Arctis Nova Pro Wireless".into());
            Ok(Box::new(MacHid {
                manager,
                device,
                input_buffer,
                state,
                thread: Some(thread),
                path,
                description,
                product_id: candidate.pid,
            }))
        }
    }

    fn set_report(
        device: IOHIDDeviceRef,
        report_type: IOHIDReportType,
        data: &[u8],
    ) -> Result<(), String> {
        if data.is_empty() {
            return Err("empty HID report".into());
        }
        let report_id = data[0];
        let (ptr_data, len) = if report_id == 0 {
            (data[1..].as_ptr(), data.len() - 1)
        } else {
            (data.as_ptr(), data.len())
        };
        let rc = unsafe {
            IOHIDDeviceSetReport(
                device,
                report_type,
                report_id as CFIndex,
                ptr_data,
                len as CFIndex,
            )
        };
        if rc != IO_RETURN_SUCCESS {
            return Err(format!("IOHIDDeviceSetReport failed: IOReturn 0x{rc:08x}"));
        }
        Ok(())
    }

    impl Transport for MacHid {
        fn write(&self, data: &[u8]) -> Result<(), String> {
            set_report(self.device, IOHID_REPORT_OUTPUT, data)
        }

        fn read(&self, timeout_ms: u32) -> Result<Option<Vec<u8>>, String> {
            let deadline = Instant::now() + Duration::from_millis(timeout_ms as u64);
            let mut queue = self
                .state
                .queue
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            loop {
                if let Some(frame) = queue.pop_front() {
                    return Ok(Some(frame));
                }
                if self.state.disconnected.load(Ordering::Acquire) {
                    let result = self.state.last_result.load(Ordering::Relaxed);
                    if result != IO_RETURN_SUCCESS {
                        return Err(format!(
                            "IOHIDDevice input report failed: IOReturn 0x{result:08x}"
                        ));
                    }
                    return Err("HID device disconnected".into());
                }
                let now = Instant::now();
                if now >= deadline {
                    return Ok(None);
                }
                let (guard, timed_out) = self
                    .state
                    .ready
                    .wait_timeout(queue, deadline - now)
                    .unwrap_or_else(|poison| poison.into_inner());
                queue = guard;
                if timed_out.timed_out() && queue.is_empty() {
                    return Ok(None);
                }
            }
        }

        fn send_feature_report(&self, data: &[u8]) -> Result<(), String> {
            set_report(self.device, IOHID_REPORT_FEATURE, data)
        }

        fn description(&self) -> String {
            self.description.clone()
        }

        fn path(&self) -> String {
            self.path.clone()
        }

        fn product_id(&self) -> Option<u16> {
            Some(self.product_id)
        }
    }

    impl Drop for MacHid {
        fn drop(&mut self) {
            self.state.stop.store(true, Ordering::Release);
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
            unsafe {
                IOHIDDeviceRegisterInputReportCallback(
                    self.device,
                    self.input_buffer.as_ptr() as *mut u8,
                    self.input_buffer.len() as CFIndex,
                    None,
                    ptr::null_mut(),
                );
                IOHIDDeviceRegisterRemovalCallback(self.device, None, ptr::null_mut());
                IOHIDDeviceClose(self.device, 0);
                CFRelease(self.device);
                IOHIDManagerClose(self.manager, 0);
                CFRelease(self.manager);
            }
        }
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn macos_hid_devices() -> Vec<(String, u16)> {
    macos::enumerate_vendor_devices()
}

#[cfg(test)]
mod tests {
    use crate::protocol::{PRODUCT_IDS, VENDOR_ID};

    #[test]
    fn vendored_products_are_listed() {
        assert_eq!(PRODUCT_IDS.len(), 3);
        assert_eq!(VENDOR_ID, 0x1038);
    }
}
