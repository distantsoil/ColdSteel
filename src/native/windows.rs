//! Windows audio (WASAPI) and process discovery.

use std::cell::Cell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::c_void;
use std::mem::ManuallyDrop;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Once, OnceLock};
use std::thread::{self, LocalKey};
use std::time::{Duration, Instant};

use windows::core::{w, Interface, BOOL, GUID, HRESULT, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::{
    CloseHandle, ERROR_NO_MORE_FILES, HANDLE, HWND, LPARAM, LRESULT, S_OK, WPARAM,
};
use windows::Win32::Media::Audio::Endpoints::{IAudioEndpointVolume, IAudioMeterInformation};
use windows::Win32::Media::Audio::{
    eCapture, eCommunications, eConsole, eMultimedia, eRender, AudioSessionStateExpired, EDataFlow,
    ERole, IAudioSessionControl2, IAudioSessionManager2, IMMDevice, IMMDeviceEnumerator,
    ISimpleAudioVolume, MMDeviceEnumerator, DEVICE_STATE_ACTIVE,
};
use windows::Win32::System::Com::StructuredStorage::PropVariantToStringAlloc;
use windows::Win32::System::Com::{
    CoCreateInstance, CoIncrementMTAUsage, CoTaskMemFree, CLSCTX_ALL, STGM_READ,
};
use windows::Win32::System::Console::{
    SetConsoleCtrlHandler, CTRL_CLOSE_EVENT, CTRL_LOGOFF_EVENT, CTRL_SHUTDOWN_EVENT,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, EnumWindows, GetMessageW, GetWindowLongW,
    GetWindowTextLengthW, GetWindowThreadProcessId, IsWindowVisible, RegisterClassW, GWL_EXSTYLE,
    MSG, WINDOW_EX_STYLE, WM_CLOSE, WM_ENDSESSION, WNDCLASSW, WS_EX_TOOLWINDOW, WS_OVERLAPPED,
};

use super::Endpoint;
use crate::config::MixerState;
use crate::mixer::StreamInfo;

// ------------------------------------------------------------ helpers

fn text(e: windows::core::Error) -> String {
    format!("Windows audio: {e}")
}

/// Copy and free a string the system allocated for us.
fn take_string(s: PWSTR) -> String {
    if s.is_null() {
        return String::new();
    }
    unsafe {
        let owned = String::from_utf16_lossy(s.as_wide());
        CoTaskMemFree(Some(s.0 as *const c_void));
        owned
    }
}

/// `name`, or "name (2)", "name (3)"... when it is already in `used`.
fn unique_name(name: String, used: &[String]) -> String {
    let mut unique = name.clone();
    let mut n = 2;
    while used.contains(&unique) {
        unique = format!("{name} ({n})");
        n += 1;
    }
    unique
}

fn to_percent(scalar: f32) -> u8 {
    (scalar * 100.0).round().clamp(0.0, 100.0) as u8
}

fn to_scalar(percent: u8) -> f32 {
    f32::from(percent.min(100)) / 100.0
}

fn exe_stem(exe: &str) -> &str {
    match exe.len().checked_sub(4).and_then(|at| exe.split_at_checked(at)) {
        Some((stem, ext)) if !stem.is_empty() && ext.eq_ignore_ascii_case(".exe") => stem,
        _ => exe,
    }
}

struct Handle(HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// Executable file name such as "Discord.exe"; None for processes we may not query.
fn process_exe(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
    let mut path = [0u16; 1024];
    let mut len = path.len() as u32;
    unsafe {
        let process = Handle(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?);
        let buffer = PWSTR(path.as_mut_ptr());
        QueryFullProcessImageNameW(process.0, PROCESS_NAME_WIN32, buffer, &mut len).ok()?;
    }
    let path = String::from_utf16_lossy(path.get(..len as usize)?);
    Some(Path::new(&path).file_name()?.to_str()?.to_string())
}

// ------------------------------------------------------------ devices

fn enumerator() -> Result<IMMDeviceEnumerator, String> {
    // Keeps a process-wide MTA alive, which every thread without its own
    // apartment uses. Unlike CoInitializeEx this never claims the calling
    // thread, so winit can still make the UI thread single-threaded.
    static COM: Once = Once::new();
    COM.call_once(|| {
        let _ = unsafe { CoIncrementMTAUsage() };
    });
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }.map_err(text)
}

fn device_id(device: &IMMDevice) -> Option<String> {
    unsafe { device.GetId() }.ok().map(take_string)
}

fn friendly_name(device: &IMMDevice) -> windows::core::Result<String> {
    unsafe {
        let store = device.OpenPropertyStore(STGM_READ)?;
        let value = store.GetValue(&PKEY_Device_FriendlyName)?;
        PropVariantToStringAlloc(&value).map(take_string)
    }
}

/// Active devices with unique names, in system order.
fn devices(flow: EDataFlow) -> Result<(Vec<String>, Vec<IMMDevice>), String> {
    let enumerator = enumerator()?;
    let (mut names, mut found) = (Vec::new(), Vec::new());
    unsafe {
        let all = enumerator.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE).map_err(text)?;
        for i in 0..all.GetCount().map_err(text)? {
            // A device unplugged since the enumeration is simply left out.
            let Ok(device) = all.Item(i) else { continue };
            let Ok(name) = friendly_name(&device) else { continue };
            names.push(unique_name(name, &names));
            found.push(device);
        }
    }
    Ok((names, found))
}

fn find_device(flow: EDataFlow, name: &str) -> Result<IMMDevice, String> {
    let (names, devices) = devices(flow)?;
    names
        .iter()
        .zip(devices)
        .find_map(|(n, device)| (n == name).then_some(device))
        .ok_or_else(|| format!("audio device not found: {name}"))
}

fn default_device(flow: EDataFlow) -> Option<IMMDevice> {
    unsafe { enumerator().ok()?.GetDefaultAudioEndpoint(flow, eConsole) }.ok()
}

fn default_name(flow: EDataFlow) -> Option<String> {
    let id = device_id(&default_device(flow)?)?;
    let (names, devices) = devices(flow).ok()?;
    let at = devices.iter().position(|d| device_id(d).as_ref() == Some(&id))?;
    names.into_iter().nth(at)
}

/// Undocumented interface behind the Sound control panel; Windows has no
/// public way to change the default device.
#[repr(transparent)]
#[derive(Clone)]
struct IPolicyConfig(windows::core::IUnknown);

#[repr(C)]
struct IPolicyConfigVtbl {
    base: windows::core::IUnknown_Vtbl,
    other_methods: [usize; 10],
    set_default_endpoint: unsafe extern "system" fn(*mut c_void, PCWSTR, ERole) -> HRESULT,
}

unsafe impl Interface for IPolicyConfig {
    type Vtable = IPolicyConfigVtbl;
    const IID: GUID = GUID::from_u128(0xf8679f50_850a_41cf_9c72_430f290290c8);
}

const POLICY_CONFIG_CLIENT: GUID = GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9);

fn set_default(flow: EDataFlow, name: &str) -> Result<(), String> {
    let device = find_device(flow, name)?;
    let id = HSTRING::from(device_id(&device).ok_or("audio device has no id")?);
    unsafe {
        let policy: IPolicyConfig =
            CoCreateInstance(&POLICY_CONFIG_CLIENT, None, CLSCTX_ALL).map_err(text)?;
        for role in [eConsole, eMultimedia, eCommunications] {
            (policy.vtable().set_default_endpoint)(policy.as_raw(), PCWSTR(id.as_ptr()), role)
                .ok()
                .map_err(text)?;
        }
    }
    Ok(())
}

fn endpoint_volume(flow: EDataFlow, name: &str) -> Result<IAudioEndpointVolume, String> {
    unsafe { find_device(flow, name)?.Activate(CLSCTX_ALL, None) }.map_err(text)
}

impl Endpoint {
    fn flow(self) -> EDataFlow {
        match self {
            Self::Output => eRender,
            Self::Mic => eCapture,
        }
    }

    pub(crate) fn levels(self, name: &str) -> (Option<u8>, Option<bool>) {
        let Ok(volume) = endpoint_volume(self.flow(), name) else {
            return (None, None);
        };
        unsafe {
            (
                volume.GetMasterVolumeLevelScalar().ok().map(to_percent),
                volume.GetMute().ok().map(|flag| flag.as_bool()),
            )
        }
    }

    pub(crate) fn set_mute(self, name: &str, muted: bool) -> Result<(), String> {
        let volume = endpoint_volume(self.flow(), name)?;
        unsafe { volume.SetMute(muted, std::ptr::null()) }.map_err(text)
    }
}

fn set_volume(flow: EDataFlow, name: &str, percent: u8) -> Result<(), String> {
    let volume = endpoint_volume(flow, name)?;
    unsafe { volume.SetMasterVolumeLevelScalar(to_scalar(percent), std::ptr::null()) }.map_err(text)
}

fn get_volume(flow: EDataFlow, name: &str) -> Option<u8> {
    let volume = endpoint_volume(flow, name).ok()?;
    unsafe { volume.GetMasterVolumeLevelScalar() }.ok().map(to_percent)
}

/// Output device names. Unique; duplicates get a " (2)" suffix.
pub fn list_sinks() -> Result<Vec<String>, String> {
    Ok(devices(eRender)?.0)
}

pub fn get_default_sink() -> Option<String> {
    default_name(eRender)
}

pub fn set_default_sink(name: &str) -> Result<(), String> {
    set_default(eRender, name)
}

pub fn set_sink_volume(sink: &str, percent: u8) -> Result<(), String> {
    set_volume(eRender, sink, percent)
}

pub fn get_sink_volume(sink: &str) -> Option<u8> {
    get_volume(eRender, sink)
}

/// Microphone and line-in device names, unique like [`list_sinks`].
pub fn list_sources() -> Result<Vec<String>, String> {
    Ok(devices(eCapture)?.0)
}

pub fn get_default_source() -> Option<String> {
    default_name(eCapture)
}

pub fn set_default_source(name: &str) -> Result<(), String> {
    set_default(eCapture, name)
}

pub fn set_source_volume(source: &str, percent: u8) -> Result<(), String> {
    set_volume(eCapture, source, percent)
}

pub fn get_source_volume(source: &str) -> Option<u8> {
    get_volume(eCapture, source)
}

// ------------------------------------------------------------ app sessions

struct Session {
    control: IAudioSessionControl2,
    pid: u32,
    exe: String,
    sink: String,
}

/// Other apps' live sessions on every active output.
fn sessions() -> Result<Vec<Session>, String> {
    let (names, devices) = devices(eRender)?;
    let mut found = Vec::new();
    for (sink, device) in names.iter().zip(&devices) {
        let list = unsafe {
            device
                .Activate::<IAudioSessionManager2>(CLSCTX_ALL, None)
                .and_then(|manager| manager.GetSessionEnumerator())
        };
        let Ok(list) = list else { continue };
        for i in 0..unsafe { list.GetCount() }.unwrap_or(0) {
            let session = unsafe { list.GetSession(i) }.and_then(|s| s.cast());
            found.extend(session.ok().and_then(|control| open_session(control, sink)));
        }
    }
    Ok(found)
}

fn open_session(control: IAudioSessionControl2, sink: &str) -> Option<Session> {
    let pid = unsafe {
        if control.GetState().ok()? == AudioSessionStateExpired
            || control.IsSystemSoundsSession() == S_OK
        {
            return None;
        }
        control.GetProcessId().ok()?
    };
    if pid == std::process::id() {
        return None;
    }
    let exe = process_exe(pid)?;
    Some(Session { control, pid, exe, sink: sink.to_string() })
}

/// Apps with an audio session, one entry per `app_key`. `channel` is left
/// `None`; `mixer::check_state` fills it from the saved routes.
pub fn list_playback_streams() -> Result<Vec<StreamInfo>, String> {
    let mut sessions = sessions()?;
    sessions.sort_by_key(|s| s.pid);
    let mut apps = BTreeMap::new();
    for Session { control, pid, exe, sink } in sessions {
        apps.entry(exe).or_insert_with_key(|exe| {
            let display = unsafe { control.GetDisplayName() }.map(take_string).unwrap_or_default();
            // "@file.dll,-123" is a resource reference, not a name.
            let named = !display.trim().is_empty() && !display.starts_with('@');
            StreamInfo {
                index: pid,
                sink,
                channel: None,
                name: if named { display } else { exe_stem(exe).to_string() },
                app_key: Some(exe.clone()),
            }
        });
    }
    Ok(apps.into_values().collect())
}

// ------------------------------------------------------------ meters

const METER_REFRESH: Duration = Duration::from_secs(1);

/// Per-thread, so no COM object crosses apartments. Never dropped at thread
/// exit, when COM may already be shut down.
type MeterCache<T> = ManuallyDrop<Cell<Option<(Instant, T)>>>;

thread_local! {
    static APP_METERS: MeterCache<Vec<(String, IAudioMeterInformation)>> =
        const { ManuallyDrop::new(Cell::new(None)) };
    static MIC_METER: MeterCache<Option<IAudioMeterInformation>> =
        const { ManuallyDrop::new(Cell::new(None)) };
}

fn with_cached<T, R>(
    cache: &'static LocalKey<MeterCache<T>>,
    load: impl FnOnce() -> T,
    read: impl FnOnce(&T) -> R,
) -> R {
    cache.with(|cell| {
        let entry = cell
            .take()
            .filter(|(at, _)| at.elapsed() < METER_REFRESH)
            .unwrap_or_else(|| (Instant::now(), load()));
        let result = read(&entry.1);
        cell.set(Some(entry));
        result
    })
}

fn peak(meter: &IAudioMeterInformation) -> f32 {
    unsafe { meter.GetPeakValue() }.unwrap_or(0.0).clamp(0.0, 1.0)
}

/// Current 0..1 peak per `app_key`; empty when unavailable.
pub fn app_peaks() -> HashMap<String, f32> {
    let load = || {
        let sessions = sessions().unwrap_or_default();
        sessions.into_iter().filter_map(|s| Some((s.exe, s.control.cast().ok()?))).collect()
    };
    with_cached(&APP_METERS, load, |meters| {
        let mut peaks = HashMap::new();
        for (exe, meter) in meters {
            let max = peaks.entry(exe.clone()).or_insert(0.0f32);
            *max = max.max(peak(meter));
        }
        peaks
    })
}

/// Current 0..1 peak of the default microphone. Windows only meters a
/// microphone while some app is recording from it.
pub fn mic_peak() -> f32 {
    let load = || unsafe { default_device(eCapture)?.Activate(CLSCTX_ALL, None) }.ok();
    with_cached(&MIC_METER, load, |meter| meter.as_ref().map_or(0.0, peak))
}

// ------------------------------------------------------------ app volumes

/// Per-app volume control. Dropping it restores every app it touched.
///
/// Windows remembers session volumes across app restarts. If this process is
/// killed, or an app closes while routed and never returns, our level is what
/// Windows remembers for that app.
pub struct AppMixer {
    /// Keyed by session instance identifier.
    touched: HashMap<String, Touched>,
}

struct Touched {
    volume: ISimpleAudioVolume,
    exe: String,
    /// Session identifier: what Windows files the remembered volume under.
    /// Shared by successive and parallel instances of an app on one device.
    group: String,
    original: f32,
    last_set: f32,
    mute_owned: bool,
}

impl Touched {
    fn restore(&self) {
        unsafe {
            let _ = self.volume.SetMasterVolume(self.original, std::ptr::null());
            if self.mute_owned {
                let _ = self.volume.SetMute(false, std::ptr::null());
            }
        }
    }

    fn apply(&mut self, level: f32, muted: bool) -> windows::core::Result<()> {
        unsafe {
            // Silence first, but restore the requested level before removing our mute.
            if muted && !self.volume.GetMute()?.as_bool() {
                self.volume.SetMute(true, std::ptr::null())?;
                self.mute_owned = true;
            }
            if !same_volume(self.volume.GetMasterVolume()?, level) {
                self.volume.SetMasterVolume(level, std::ptr::null())?;
            }
            self.last_set = level;
            if !muted && self.mute_owned {
                self.volume.SetMute(false, std::ptr::null())?;
                self.mute_owned = false;
            }
        }
        Ok(())
    }
}

fn same_volume(a: f32, b: f32) -> bool {
    (a - b).abs() < 0.001
}

// Windows remembers volume and mute independently. A live sibling's mute
// isn't evidence that we muted a newly opened session.
fn inherited_settings(
    current: f32,
    muted: bool,
    group: impl Iterator<Item = (f32, f32, bool)>,
) -> (f32, bool) {
    let mut original = None;
    let mut owned = false;
    for (last_set, previous, ended_with_our_mute) in group {
        if original.is_none() && same_volume(last_set, current) {
            original = Some(previous);
        }
        owned |= muted && ended_with_our_mute;
    }
    (original.unwrap_or(current), owned)
}

impl AppMixer {
    /// `target` is an output name from [`list_sinks`]. It is unused: sessions
    /// are controlled on whichever output the app plays to.
    pub fn start(_target: &str) -> Result<Self, String> {
        enumerator()?;
        Ok(Self { touched: HashMap::new() })
    }

    /// Restore sessions that leave the mixer. Never unmute a session muted elsewhere.
    pub fn apply(&mut self, state: &MixerState) -> Result<(), String> {
        let routes = &state.app_routes;
        self.touched.retain(|_, t| {
            let keep = routes.contains_key(&t.exe);
            if !keep {
                t.restore();
            }
            keep
        });
        if routes.is_empty() {
            return Ok(());
        }

        // Register every new session before writing, while `last_set` still
        // holds the level Windows would have given it.
        let mut live = HashSet::new();
        let mut new_sessions = Vec::new();
        let mut result = Ok(());
        for session in sessions()? {
            if routes.contains_key(&session.exe) {
                match unsafe { session.control.GetSessionInstanceIdentifier() } {
                    Ok(raw) => {
                        let id = take_string(raw);
                        if !self.touched.contains_key(&id) {
                            new_sessions.push((id.clone(), session));
                        }
                        live.insert(id);
                    }
                    Err(e) => result = Err(text(e)),
                }
            }
        }
        for (id, session) in new_sessions {
            if let Err(e) = self.register(id, session, &live) {
                result = Err(text(e));
            }
        }

        // An ended session is kept, for its original, until a successor has it.
        let groups: HashSet<String> =
            live.iter().filter_map(|id| Some(self.touched.get(id)?.group.clone())).collect();
        self.touched.retain(|id, t| live.contains(id) || !groups.contains(&t.group));

        for id in &live {
            let Some(touched) = self.touched.get_mut(id) else { continue };
            let Some(channel) = routes.get(&touched.exe) else { continue };
            let Some(level) = state.channels.get(channel) else { continue };
            if let Err(e) = touched.apply(to_scalar(level as u8), state.muted_channels.contains(channel)) {
                result = Err(text(e));
            }
        }
        result
    }

    fn register(
        &mut self,
        id: String,
        session: Session,
        live: &HashSet<String>,
    ) -> windows::core::Result<()> {
        let group = take_string(unsafe { session.control.GetSessionIdentifier() }?);
        let volume: ISimpleAudioVolume = session.control.cast()?;
        let current = unsafe { volume.GetMasterVolume() }?;
        let muted = unsafe { volume.GetMute() }?.as_bool();
        let previous = self.touched.iter().filter_map(|(key, t)| {
            (t.group == group).then(|| (t.last_set, t.original, t.mute_owned && !live.contains(key)))
        });
        let (original, mute_owned) = inherited_settings(current, muted, previous);
        let exe = session.exe;
        let touched = Touched { volume, exe, group, original, last_set: current, mute_owned };
        self.touched.insert(id, touched);
        Ok(())
    }
}

impl Drop for AppMixer {
    fn drop(&mut self) {
        self.touched.values().for_each(Touched::restore);
    }
}

// ------------------------------------------------------------ processes

fn sorted(mut names: Vec<String>) -> Vec<String> {
    names.sort();
    names.dedup();
    names
}

/// Windows' own window hosts, and ourselves.
const NOT_APPS: [&str; 7] = [
    "coldsteel",
    "explorer",
    "textinputhost",
    "applicationframehost",
    "systemsettings",
    "shellexperiencehost",
    "searchhost",
];

/// Lowercase executable names of apps with a visible window, for setup rules.
pub fn running_app_names() -> Result<Vec<String>, String> {
    unsafe extern "system" fn collect(window: HWND, pids: LPARAM) -> BOOL {
        let pids = &mut *(pids.0 as *mut HashSet<u32>);
        let tool = GetWindowLongW(window, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0 != 0;
        if !tool && IsWindowVisible(window).as_bool() && GetWindowTextLengthW(window) > 0 {
            let mut pid = 0;
            GetWindowThreadProcessId(window, Some(&mut pid));
            pids.insert(pid);
        }
        true.into()
    }
    let mut pids: HashSet<u32> = HashSet::new();
    unsafe { EnumWindows(Some(collect), LPARAM(&mut pids as *mut _ as isize)) }
        .map_err(|e| format!("list windows: {e}"))?;
    let names = pids
        .into_iter()
        .filter_map(process_exe)
        .map(|exe| exe_stem(&exe).to_lowercase())
        .filter(|name| !NOT_APPS.contains(&name.as_str()));
    Ok(sorted(names.collect()))
}

fn any_process(mut matches: impl FnMut(&[u16]) -> bool) -> Result<bool, String> {
    let fail = |e| format!("list processes: {e}");
    unsafe {
        let snapshot =
            Handle(CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).map_err(fail)?);
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        Process32FirstW(snapshot.0, &mut entry).map_err(fail)?;
        loop {
            let exe = entry.szExeFile.split(|c| *c == 0).next().unwrap_or_default();
            if matches(exe) {
                return Ok(true);
            }
            if let Err(e) = Process32NextW(snapshot.0, &mut entry) {
                return if e.code() == ERROR_NO_MORE_FILES.to_hresult() {
                    Ok(false)
                } else {
                    Err(fail(e))
                };
            }
        }
    }
}

fn is_gg_process(exe: &[u16]) -> bool {
    // Compare the snapshot in place, without allocating a process list every two seconds.
    ["steelseriesgg.exe", "steelseriesggez.exe", "steelseriesengine.exe", "steelseriessonar.exe"]
        .iter()
        .any(|name| {
            name.len() == exe.len()
                && name.bytes().zip(exe).all(|(a, &b)| {
                    b == u16::from(a) || b == u16::from(a.to_ascii_uppercase())
                })
        })
}

pub(crate) fn dial_available() -> bool {
    // A failed snapshot isn't proof that GG has released the base station.
    matches!(any_process(is_gg_process), Ok(false))
}

/// Lowercase executable names of all running processes, with and without
/// ".exe" so setups shared with Linux ("cs2") match too.
pub fn running_process_names() -> Result<Vec<String>, String> {
    let mut names = Vec::new();
    any_process(|exe| {
        let exe = String::from_utf16_lossy(exe).to_lowercase();
        names.push(exe_stem(&exe).to_string());
        names.push(exe);
        false
    })?;
    Ok(sorted(names))
}

// ------------------------------------------------------------ shutdown

static STOP_FLAG: OnceLock<&'static AtomicBool> = OnceLock::new();

/// Windows ends the process as soon as a close or logoff handler returns, so
/// wait for the daemon to restore volumes and exit on its own.
fn stop_and_wait() {
    if let Some(flag) = STOP_FLAG.get() {
        flag.store(true, Ordering::Relaxed);
    }
    thread::sleep(Duration::from_secs(2));
}

/// Set `flag` on Ctrl+C, console close, logoff or shutdown.
pub fn on_console_close(flag: &'static AtomicBool) {
    unsafe extern "system" fn handle(event: u32) -> BOOL {
        if [CTRL_CLOSE_EVENT, CTRL_LOGOFF_EVENT, CTRL_SHUTDOWN_EVENT].contains(&event) {
            stop_and_wait();
        } else if let Some(flag) = STOP_FLAG.get() {
            flag.store(true, Ordering::Relaxed);
        }
        true.into()
    }
    if STOP_FLAG.set(flag).is_ok() {
        let _ = unsafe { SetConsoleCtrlHandler(Some(handle), true) };
        thread::spawn(watch_session_end);
    }
}

/// Console handlers get no logoff or shutdown event in a process that loads
/// user32.dll, as this one does; a hidden top-level window does.
fn watch_session_end() {
    unsafe extern "system" fn proc(window: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        // The installer sends WM_CLOSE here before it ends the process.
        if (msg == WM_ENDSESSION && wp.0 != 0) || msg == WM_CLOSE {
            stop_and_wait();
        }
        DefWindowProcW(window, msg, wp, lp)
    }
    let name = w!("ColdSteelSessionEnd");
    let class = WNDCLASSW { lpfnWndProc: Some(proc), lpszClassName: name, ..Default::default() };
    let style = WINDOW_EX_STYLE::default();
    unsafe {
        RegisterClassW(&class);
        let window =
            CreateWindowExW(style, name, name, WS_OVERLAPPED, 0, 0, 0, 0, None, None, None, None);
        let mut msg = MSG::default();
        while window.is_ok() && GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            DispatchMessageW(&msg);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duplicate_names_are_numbered() {
        let mut names: Vec<String> = Vec::new();
        for name in ["Speakers", "Speakers (2)", "Speakers", "Mic", "Speakers"] {
            names.push(unique_name(name.into(), &names));
        }
        assert_eq!(names, ["Speakers", "Speakers (2)", "Speakers (3)", "Mic", "Speakers (4)"]);
    }

    #[test]
    fn restarted_session_can_inherit_mute_without_inheriting_volume() {
        let ended = [(0.25, 0.8, true)];
        assert_eq!(inherited_settings(0.6, true, ended.into_iter()), (0.6, true));
        assert_eq!(inherited_settings(0.25, false, ended.into_iter()), (0.8, false));
        let foreign = [(0.25, 0.8, false)];
        assert_eq!(inherited_settings(0.25, true, foreign.into_iter()), (0.8, false));
    }

    #[test]
    fn volume_percent_round_trips() {
        for percent in 0..=100 {
            assert_eq!(to_percent(to_scalar(percent)), percent);
        }
        assert_eq!(to_percent(0.496), 50);
        assert_eq!(to_percent(1.5), 100);
        assert_eq!(to_percent(f32::NAN), 0);
        assert_eq!(to_scalar(200), 1.0);
    }

    #[test]
    fn exe_stem_strips_only_the_extension() {
        assert_eq!(exe_stem("Discord.exe"), "Discord");
        assert_eq!(exe_stem("GAME.EXE"), "GAME");
        assert_eq!(exe_stem("Game.x64.exe"), "Game.x64");
        for other in ["System", ".exe", "", "a€b", "€"] {
            assert_eq!(exe_stem(other), other);
        }
    }

    #[test]
    fn gg_detection_matches_only_active_control_components() {
        for name in [
            "SteelSeriesGG.exe", "steelseriesSONAR.EXE", "SteelSeriesEngine.exe", "SteelSeriesGGEZ.exe",
        ] {
            assert!(is_gg_process(&name.encode_utf16().collect::<Vec<_>>()));
        }
        for name in [
            "SteelSeriesGGUpdateService.exe", "SteelSeriesMoments.exe", "coldsteel.exe", "GG.exe",
        ] {
            assert!(!is_gg_process(&name.encode_utf16().collect::<Vec<_>>()));
        }
    }

    #[test]
    fn processes_include_this_test() {
        let exe = std::env::current_exe().unwrap();
        let exe = exe.file_name().unwrap().to_str().unwrap().to_lowercase();
        assert_eq!(process_exe(std::process::id()).unwrap().to_lowercase(), exe);
        let names = running_process_names().unwrap();
        assert!(names.contains(&exe));
        assert!(names.contains(&exe_stem(&exe).to_string()));
        assert!(names.is_sorted());
        assert_eq!(process_exe(0), None);
    }

    /// The machine may have no audio device or service, so only calls are checked.
    #[test]
    fn read_only_calls_do_not_panic() {
        let _ = running_app_names();
        let _ = (get_default_sink(), get_default_source());
        for sink in list_sinks().unwrap_or_default() {
            let _ = get_sink_volume(&sink);
        }
        for source in list_sources().unwrap_or_default() {
            let _ = get_source_volume(&source);
        }
        let _ = list_playback_streams();
        for _ in 0..2 {
            assert!(app_peaks().values().all(|p| (0.0..=1.0).contains(p)));
            assert!((0.0..=1.0).contains(&mic_peak()));
        }
        assert_eq!(get_sink_volume("no such device"), None);
        assert!(set_sink_volume("no such device", 50).is_err());
        assert!(set_default_source("no such device").is_err());
        if let Ok(mut mixer) = AppMixer::start("") {
            assert!(mixer.apply(&MixerState::default()).is_ok());
        }
    }
}
