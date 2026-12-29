//! macOS audio (Core Audio) and process discovery. Per-app volume uses process
//! taps: the app is muted at the source and replayed, scaled, by ColdSteel.

use std::collections::{BTreeMap, HashMap};
use std::ffi::{c_void, CStr};
use std::mem::{size_of, MaybeUninit};
use std::ptr::{null, NonNull};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::{Arc, Mutex, Weak};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use objc2::rc::autoreleasepool;
use objc2::runtime::AnyClass;
use objc2::{available, AnyThread};
use objc2_app_kit::{NSApplicationActivationPolicy, NSWorkspace};
use objc2_core_audio::*;
use objc2_core_audio_types::{
    kAudioFormatFlagIsFloat, kAudioFormatLinearPCM, AudioBuffer, AudioBufferList,
    AudioStreamBasicDescription, AudioTimeStamp,
};
use objc2_core_foundation::{CFArray, CFBoolean, CFDictionary, CFRetained, CFString, CFType};
use objc2_foundation::{NSArray, NSNumber, NSString};

use super::Endpoint;
use crate::mixer::StreamInfo;

type Address = AudioObjectPropertyAddress;

const SYSTEM: AudioObjectID = kAudioObjectSystemObject as AudioObjectID;
const GLOBAL: u32 = kAudioObjectPropertyScopeGlobal;
const INPUT: u32 = kAudioObjectPropertyScopeInput;
const OUTPUT: u32 = kAudioObjectPropertyScopeOutput;
/// kAudioHardwareServiceDeviceProperty_VirtualMainVolume (AudioToolbox).
const VIRTUAL_MAIN_VOLUME: u32 = u32::from_be_bytes(*b"vmvc");
/// Name prefix of our private aggregate devices, hidden from device lists.
const OWN_PREFIX: &str = "ColdSteel";

// ------------------------------------------------------ property access

fn address(selector: u32, scope: u32) -> Address {
    Address { mSelector: selector, mScope: scope, mElement: kAudioObjectPropertyElementMain }
}

/// OSStatus values are usually four-character codes such as `!obj`.
fn status_text(status: i32) -> String {
    let code = status.to_be_bytes();
    if code.iter().all(|b| (0x20..0x7f).contains(b)) {
        format!("'{}'", String::from_utf8_lossy(&code))
    } else {
        status.to_string()
    }
}

fn check(status: i32, action: &str) -> Result<(), String> {
    match status {
        0 => Ok(()),
        _ => Err(format!("could not {action}: Core Audio error {}", status_text(status))),
    }
}

/// `T` must be the plain C type Apple documents for the property.
fn get<T: Copy>(object: AudioObjectID, mut address: Address) -> Result<T, String> {
    let action = format!("read {}", status_text(address.mSelector as i32));
    let mut value = MaybeUninit::<T>::zeroed();
    let mut size = size_of::<T>() as u32;
    let data = NonNull::from(&mut value).cast();
    // SAFETY: `size` bounds the write into `value`.
    let status = unsafe {
        AudioObjectGetPropertyData(object, NonNull::from(&mut address), 0, null(), NonNull::from(&mut size), data)
    };
    check(status, &action)?;
    if size as usize != size_of::<T>() {
        return Err(format!("could not {action}: unexpected size {size}"));
    }
    // SAFETY: the property filled all of `value`.
    Ok(unsafe { value.assume_init() })
}

/// Object lists; an object that lacks the property is an error.
fn get_ids(object: AudioObjectID, mut address: Address) -> Result<Vec<AudioObjectID>, String> {
    let action = format!("list {}", status_text(address.mSelector as i32));
    let (addr, mut size) = (NonNull::from(&mut address), 0u32);
    // SAFETY: `size` bounds the write into `ids`, also if the list grew in between.
    unsafe {
        check(AudioObjectGetPropertyDataSize(object, addr, 0, null(), NonNull::from(&mut size)), &action)?;
        let mut ids = vec![0; size as usize / size_of::<AudioObjectID>()];
        if ids.is_empty() {
            return Ok(ids);
        }
        let data = NonNull::from(ids.as_mut_slice()).cast();
        check(
            AudioObjectGetPropertyData(object, addr, 0, null(), NonNull::from(&mut size), data),
            &action,
        )?;
        ids.truncate(size as usize / size_of::<AudioObjectID>());
        Ok(ids)
    }
}

fn get_string(object: AudioObjectID, selector: u32) -> Result<CFRetained<CFString>, String> {
    let string: *mut CFString = get(object, address(selector, GLOBAL))?;
    let string = NonNull::new(string).ok_or("Core Audio returned an empty string")?;
    // SAFETY: the caller owns CFStrings returned by AudioObjectGetPropertyData.
    Ok(unsafe { CFRetained::from_raw(string) })
}

fn set<T: Copy>(object: AudioObjectID, mut address: Address, value: &[T]) -> Result<(), String> {
    let action = format!("set {}", status_text(address.mSelector as i32));
    let size = size_of_val(value) as u32;
    // SAFETY: Core Audio only reads `size` bytes from `value`.
    let status = unsafe {
        AudioObjectSetPropertyData(object, NonNull::from(&mut address), 0, null(), size, NonNull::from(value).cast())
    };
    check(status, &action)
}

fn settable(object: AudioObjectID, mut address: Address) -> bool {
    let (addr, mut settable) = (NonNull::from(&mut address), 0u8);
    // SAFETY: both pointers are valid for the calls.
    unsafe {
        AudioObjectHasProperty(object, addr)
            && AudioObjectIsPropertySettable(object, addr, NonNull::from(&mut settable)) == 0
            && settable != 0
    }
}

// -------------------------------------------------------------- devices

fn streams(device: AudioObjectID, scope: u32) -> Vec<AudioObjectID> {
    get_ids(device, address(kAudioDevicePropertyStreams, scope)).unwrap_or_default()
}

/// Append " (2)", " (3)"... to repeated names.
fn unique_names(names: Vec<String>) -> Vec<String> {
    let mut unique: Vec<String> = Vec::with_capacity(names.len());
    for name in names {
        let mut candidate = name.clone();
        let mut n = 2;
        while unique.contains(&candidate) {
            candidate = format!("{name} ({n})");
            n += 1;
        }
        unique.push(candidate);
    }
    unique
}

fn devices(scope: u32) -> Result<Vec<(AudioObjectID, String)>, String> {
    let (ids, names): (Vec<_>, Vec<_>) = get_ids(SYSTEM, address(kAudioHardwarePropertyDevices, GLOBAL))?
        .into_iter()
        .filter(|&id| !streams(id, scope).is_empty())
        .filter_map(|id| Some((id, get_string(id, kAudioObjectPropertyName).ok()?.to_string())))
        .filter(|(_, name)| !name.starts_with(OWN_PREFIX))
        .unzip();
    Ok(ids.into_iter().zip(unique_names(names)).collect())
}

fn device_names(scope: u32) -> Result<Vec<String>, String> {
    Ok(devices(scope)?.into_iter().map(|(_, name)| name).collect())
}

fn find_device(name: &str, scope: u32) -> Result<AudioObjectID, String> {
    devices(scope)?
        .into_iter()
        .find_map(|(id, n)| (n == name).then_some(id))
        .ok_or_else(|| format!("audio device not found: {name}"))
}

fn default_address(scope: u32) -> Address {
    let selector = match scope {
        INPUT => kAudioHardwarePropertyDefaultInputDevice,
        _ => kAudioHardwarePropertyDefaultOutputDevice,
    };
    address(selector, GLOBAL)
}

fn get_default(scope: u32) -> Option<String> {
    let id: AudioObjectID = get(SYSTEM, default_address(scope)).ok()?;
    devices(scope).ok()?.into_iter().find_map(|(d, name)| (d == id).then_some(name))
}

fn set_default(name: &str, scope: u32) -> Result<(), String> {
    let id = find_device(name, scope)?;
    if !settable(SYSTEM, default_address(scope)) {
        return Err("macOS does not allow changing the default audio device".into());
    }
    set(SYSTEM, default_address(scope), &[id])
}

/// The properties that together control a device's volume; empty when it has none.
fn volume_controls(device: AudioObjectID, scope: u32) -> Vec<Address> {
    let scalar = |channel| Address {
        mElement: channel,
        ..address(kAudioDevicePropertyVolumeScalar, scope)
    };
    [vec![address(VIRTUAL_MAIN_VOLUME, scope)], vec![scalar(0)], vec![scalar(1), scalar(2)]]
        .into_iter()
        .map(|group| group.into_iter().filter(|&a| settable(device, a)).collect::<Vec<_>>())
        .find(|group| !group.is_empty())
        .unwrap_or_default()
}

impl Endpoint {
    fn scope(self) -> u32 {
        match self {
            Self::Output => OUTPUT,
            Self::Mic => INPUT,
        }
    }

    pub(crate) fn levels(self, name: &str) -> (Option<u8>, Option<bool>) {
        let scope = self.scope();
        let Ok(device) = find_device(name, scope) else { return (None, None) };
        let mute = address(kAudioDevicePropertyMute, scope);
        let muted = settable(device, mute)
            .then(|| get::<u32>(device, mute).ok().map(|flag| flag != 0))
            .flatten();
        (device_volume(device, scope), muted)
    }

    pub(crate) fn set_mute(self, name: &str, muted: bool) -> Result<(), String> {
        let scope = self.scope();
        let device = find_device(name, scope)?;
        set(device, address(kAudioDevicePropertyMute, scope), &[u32::from(muted)])
    }
}

fn get_volume(name: &str, scope: u32) -> Option<u8> {
    device_volume(find_device(name, scope).ok()?, scope)
}

fn device_volume(device: AudioObjectID, scope: u32) -> Option<u8> {
    let volume: f32 = get(device, *volume_controls(device, scope).first()?).ok()?;
    Some((volume.clamp(0.0, 1.0) * 100.0).round() as u8)
}

fn set_volume(name: &str, scope: u32, percent: u8) -> Result<(), String> {
    let device = find_device(name, scope)?;
    let controls = volume_controls(device, scope);
    if controls.is_empty() {
        return Err(format!("{name} has no software volume control"));
    }
    let volume = f32::from(percent.min(100)) / 100.0;
    controls.into_iter().try_for_each(|control| set(device, control, &[volume]))
}

/// Output device names. Unique; duplicates get a " (2)" suffix.
pub fn list_sinks() -> Result<Vec<String>, String> {
    device_names(OUTPUT)
}

pub fn get_default_sink() -> Option<String> {
    get_default(OUTPUT)
}

pub fn set_default_sink(name: &str) -> Result<(), String> {
    set_default(name, OUTPUT)
}

pub fn set_sink_volume(sink: &str, percent: u8) -> Result<(), String> {
    set_volume(sink, OUTPUT, percent)
}

pub fn get_sink_volume(sink: &str) -> Option<u8> {
    get_volume(sink, OUTPUT)
}

/// Microphone and line-in device names, unique like [`list_sinks`].
pub fn list_sources() -> Result<Vec<String>, String> {
    device_names(INPUT)
}

pub fn get_default_source() -> Option<String> {
    get_default(INPUT)
}

pub fn set_default_source(name: &str) -> Result<(), String> {
    set_default(name, INPUT)
}

pub fn set_source_volume(source: &str, percent: u8) -> Result<(), String> {
    set_volume(source, INPUT, percent)
}

pub fn get_source_volume(source: &str) -> Option<u8> {
    get_volume(source, INPUT)
}

// ------------------------------------------------------------ processes

fn basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// "Google Chrome" for anything inside /Applications/Google Chrome.app/.
fn bundle_name(path: &str) -> Option<&str> {
    let (folders, _) = path.rsplit_once('/')?;
    folders
        .split('/')
        .find_map(|part| part.strip_suffix(".app").filter(|name| !name.is_empty()))
}

fn pid_path(pid: i32) -> Option<String> {
    let mut buffer = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: the buffer and its size match.
    let len = unsafe { libc::proc_pidpath(pid, buffer.as_mut_ptr().cast(), buffer.len() as u32) };
    let path = buffer.get(..usize::try_from(len).ok()?)?;
    (!path.is_empty()).then(|| String::from_utf8_lossy(path).into_owned())
}

fn symbol(name: &CStr) -> Option<NonNull<c_void>> {
    // SAFETY: a lookup by NUL-terminated name in the loaded images.
    NonNull::new(unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr()) })
}

/// The app behind a system helper. Safari plays through a WebKit XPC service
/// outside its bundle, and only this private (hence optional) call links them.
fn responsible_pid(pid: i32) -> Option<i32> {
    let symbol = symbol(c"responsibility_get_pid_responsible_for_pid")?;
    // SAFETY: the function has had this signature since macOS 10.14.
    let lookup: unsafe extern "C" fn(i32) -> i32 = unsafe { std::mem::transmute(symbol) };
    Some(unsafe { lookup(pid) }).filter(|&owner| owner > 0 && owner != pid)
}

fn app_name(pid: i32) -> Option<String> {
    let path = pid_path(pid)?;
    if let Some(name) = bundle_name(&path) {
        return Some(name.into());
    }
    let owner = path.contains(".xpc/").then(|| pid_path(responsible_pid(pid)?)).flatten();
    let name = owner.as_deref().and_then(bundle_name).unwrap_or(basename(&path));
    Some(name.into())
}

/// The audio processes of one app.
#[derive(Default)]
struct AudioApp {
    pid: i32,
    objects: Vec<AudioObjectID>,
    playing: bool,
}

fn audio_apps() -> Result<BTreeMap<String, AudioApp>, String> {
    let mut apps = BTreeMap::<String, AudioApp>::new();
    if !available!(macos = 14.2) {
        return Ok(apps);
    }
    for object in get_ids(SYSTEM, address(kAudioHardwarePropertyProcessObjectList, GLOBAL))? {
        // A process may exit at any point here.
        let Ok(pid) = get::<i32>(object, address(kAudioProcessPropertyPID, GLOBAL)) else {
            continue;
        };
        if pid == std::process::id() as i32 {
            continue;
        }
        let Some(name) = app_name(pid) else { continue };
        let playing = get::<u32>(object, address(kAudioProcessPropertyIsRunningOutput, GLOBAL));
        let app = apps.entry(name).or_default();
        if playing.is_ok_and(|p| p != 0) {
            app.pid = if app.playing { app.pid.min(pid) } else { pid };
            app.playing = true;
        }
        app.objects.push(object);
    }
    for app in apps.values_mut() {
        app.objects.sort_unstable();
    }
    Ok(apps)
}

/// Apps with an audio session, one entry per `app_key`. `channel` is left
/// `None`; `mixer::check_state` fills it from the saved routes.
pub fn list_playback_streams() -> Result<Vec<StreamInfo>, String> {
    let apps = audio_apps()?;
    let sink = get_default_sink().unwrap_or_default();
    Ok(apps
        .into_iter()
        .filter(|(_, app)| app.playing)
        .map(|(name, app)| StreamInfo {
            index: app.pid as u32,
            sink: sink.clone(),
            channel: None,
            name: name.clone(),
            app_key: Some(name),
        })
        .collect())
}

fn sorted(mut names: Vec<String>) -> Vec<String> {
    names.sort();
    names.dedup();
    names
}

/// Lowercase executable names of apps with a visible window, for setup rules.
///
/// `runningApplications` is documented as callable from any thread, but only
/// refreshes while the main run loop runs, as it does in the GUI, its caller.
pub fn running_app_names() -> Result<Vec<String>, String> {
    let names = autoreleasepool(|_| {
        NSWorkspace::sharedWorkspace()
            .runningApplications()
            .iter()
            .filter(|app| app.activationPolicy() == NSApplicationActivationPolicy::Regular)
            .filter_map(|app| {
                let path = app.executableURL().and_then(|url| url.path());
                let name = path.map(|path| basename(&path.to_string()).to_lowercase());
                name.or_else(|| Some(app.localizedName()?.to_string().to_lowercase()))
            })
            .filter(|name| !name.starts_with("coldsteel") && name != "finder")
            .collect()
    });
    Ok(sorted(names))
}

/// Lowercase executable names of all running processes, plus their app names.
pub fn running_process_names() -> Result<Vec<String>, String> {
    // SAFETY: a null buffer asks for the number of processes.
    let count = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
    let mut pids = vec![0i32; usize::try_from(count).unwrap_or(0) + 64];
    let size = size_of_val(pids.as_slice()) as i32;
    // SAFETY: the buffer and its size match.
    let count = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), size) };
    if count <= 0 {
        return Err(format!("could not list processes: {}", std::io::Error::last_os_error()));
    }
    pids.truncate(count as usize);
    let mut names = Vec::new();
    for pid in pids {
        if let Some(path) = pid_path(pid) {
            names.push(basename(&path).to_lowercase());
            names.extend(bundle_name(&path).map(str::to_lowercase));
        } else {
            let mut buffer = [0u8; 256];
            // SAFETY: the buffer and its size match.
            let len = unsafe { libc::proc_name(pid, buffer.as_mut_ptr().cast(), buffer.len() as u32) };
            if let Some(name) = buffer.get(..len.max(0) as usize).filter(|n| !n.is_empty()) {
                names.push(String::from_utf8_lossy(name).to_lowercase());
            }
        }
    }
    Ok(sorted(names))
}

// -------------------------------------------------------- audio callback

/// Every channel in a buffer list as (first sample, stride, frames), whether
/// the buffers are interleaved or not. Disabled streams have no frames.
fn channels(buffers: &[AudioBuffer]) -> impl Iterator<Item = (*mut f32, usize, usize)> + '_ {
    buffers.iter().flat_map(|b| {
        let stride = b.mNumberChannels as usize;
        let samples = if b.mData.is_null() { 0 } else { b.mDataByteSize as usize / size_of::<f32>() };
        (0..stride).map(move |c| (b.mData.cast::<f32>().wrapping_add(c), stride, samples / stride))
    })
}

/// Play the first two input channels on the first two output channels, moving
/// the gain linearly between `gains`, and silence everything else. Returns the
/// input's peak before gain.
///
/// # Safety
/// Non-null buffers must be valid f32 memory for their `mDataByteSize`.
unsafe fn mix(input: &[AudioBuffer], output: &[AudioBuffer], gains: (f32, f32)) -> f32 {
    for b in output.iter().filter(|b| !b.mData.is_null()) {
        b.mData.cast::<u8>().write_bytes(0, b.mDataByteSize as usize);
    }
    let mut inputs = channels(input);
    let Some(left) = inputs.next() else { return 0.0 };
    let right = inputs.next().unwrap_or(left);
    let sample = |(data, stride, _): (*mut f32, usize, usize), i: usize| *data.add(i * stride);
    let frames = left.2.min(right.2);
    let peak = (0..frames).fold(0f32, |peak, i| {
        peak.max(sample(left, i).abs()).max(sample(right, i).abs())
    });
    let mono = channels(output).nth(1).is_none();
    for (side, (data, stride, out_frames)) in [left, right].into_iter().zip(channels(output)) {
        let step = (gains.1 - gains.0) / out_frames.max(1) as f32;
        for i in 0..frames.min(out_frames) {
            let value = if mono { (sample(left, i) + sample(right, i)) / 2.0 } else { sample(side, i) };
            *data.add(i * stride) = value * (gains.0 + step * (i + 1) as f32);
        }
    }
    peak
}

/// Shared with the realtime callback, so atomics only. Floats are stored as bits.
struct Context {
    target_gain: AtomicU32,
    gain: AtomicU32,
    peak: AtomicU32,
    /// Callback count, to notice a device that stopped.
    ticks: AtomicU32,
    /// The tap has delivered something other than silence.
    heard: AtomicBool,
}

/// # Safety
/// `list` must point to a valid AudioBufferList.
unsafe fn buffers<'a>(list: NonNull<AudioBufferList>) -> &'a [AudioBuffer] {
    let list = list.as_ptr();
    let first = (&raw const (*list).mBuffers).cast::<AudioBuffer>();
    std::slice::from_raw_parts(first, (*list).mNumberBuffers as usize)
}

unsafe extern "C-unwind" fn io_proc(
    _device: AudioObjectID,
    _now: NonNull<AudioTimeStamp>,
    input: NonNull<AudioBufferList>,
    _input_time: NonNull<AudioTimeStamp>,
    output: NonNull<AudioBufferList>,
    _output_time: NonNull<AudioTimeStamp>,
    context: *mut c_void,
) -> i32 {
    let context = &*context.cast::<Context>();
    let input = buffers(input);
    // Each stream has one buffer and taps follow the device's own microphone,
    // which must never reach the output.
    let tap = &input[input.len().saturating_sub(1)..];
    let target = context.target_gain.load(Relaxed);
    let gains = (f32::from_bits(context.gain.swap(target, Relaxed)), f32::from_bits(target));
    let peak = mix(tap, buffers(output), gains);
    if peak > 0.0 {
        context.heard.store(true, Relaxed);
    }
    // Decay, so a meter reading less often than this runs still sees peaks.
    let held = f32::from_bits(context.peak.load(Relaxed)) * 0.85;
    context.peak.store(peak.max(held).min(1.0).to_bits(), Relaxed);
    context.ticks.fetch_add(1, Relaxed);
    0
}

// ----------------------------------------------------------------- taps

static TAPPED: Mutex<Vec<(String, Weak<Context>)>> = Mutex::new(Vec::new());

/// Set once any tap has delivered sound, which proves the permission is granted.
static GRANTED: AtomicBool = AtomicBool::new(false);

const NO_PERMISSION: &str = "macOS delivers only silence, so its volume is left alone. If it is \
    playing sound, allow ColdSteel in System Settings > Privacy & Security > Screen & System \
    Audio Recording";

/// Current 0..1 peak per `app_key`; empty when unavailable.
pub fn app_peaks() -> HashMap<String, f32> {
    let tapped = TAPPED.lock().unwrap_or_else(|e| e.into_inner());
    tapped
        .iter()
        .filter_map(|(app, context)| {
            Some((app.clone(), f32::from_bits(context.upgrade()?.peak.load(Relaxed))))
        })
        .collect()
}

/// Current 0..1 peak of the default microphone.
pub fn mic_peak() -> f32 {
    0.0
}

/// Looked up at runtime so ColdSteel still launches on macOS 11 to 14.1.
#[derive(Clone, Copy)]
struct TapApi {
    create: unsafe extern "C-unwind" fn(*const CATapDescription, *mut AudioObjectID) -> i32,
    destroy: unsafe extern "C-unwind" fn(AudioObjectID) -> i32,
}

impl TapApi {
    fn load() -> Result<Self, String> {
        let symbols = (symbol(c"AudioHardwareCreateProcessTap"), symbol(c"AudioHardwareDestroyProcessTap"));
        match symbols {
            (Some(create), Some(destroy))
                if available!(macos = 14.4) && AnyClass::get(c"CATapDescription").is_some() =>
            {
                // SAFETY: the signatures match Apple's AudioHardwareTapping.h.
                Ok(unsafe {
                    Self { create: std::mem::transmute(create), destroy: std::mem::transmute(destroy) }
                })
            }
            _ => Err("needs macOS 14.4 or newer".into()),
        }
    }
}

/// An output device and its sample rate; a tap is rebuilt when either changes.
#[derive(Clone, Copy, PartialEq)]
struct Output {
    device: AudioObjectID,
    rate: f64,
}

impl Output {
    fn find(name: &str) -> Result<Self, String> {
        let device = find_device(name, OUTPUT)?;
        let rate = get(device, address(kAudioDevicePropertyNominalSampleRate, GLOBAL))?;
        Ok(Self { device, rate })
    }
}

fn dictionary(entries: &[(&CStr, &CFType)]) -> CFRetained<CFDictionary<CFString, CFType>> {
    let keys: Vec<_> = entries.iter().map(|(k, _)| CFString::from_str(&k.to_string_lossy())).collect();
    let keys: Vec<&CFString> = keys.iter().map(|k| &**k).collect();
    let values: Vec<&CFType> = entries.iter().map(|(_, v)| *v).collect();
    CFDictionary::from_slices(&keys, &values)
}

/// One app's replayed audio. Zero ids are parts that were never created, so
/// dropping a half-built tap cleans up exactly what exists.
struct Tap {
    api: TapApi,
    objects: Vec<AudioObjectID>,
    output: Output,
    /// A probe listens without muting the app or playing anything. It is used
    /// until sound proves the permission, since a denied tap is just silent.
    probe: bool,
    tap: AudioObjectID,
    aggregate: AudioObjectID,
    proc_id: AudioDeviceIOProcID,
    context: Arc<Context>,
}

impl Tap {
    /// May block for as long as macOS shows its permission prompt.
    fn start(app: &str, objects: Vec<AudioObjectID>, output: Output, gain: f32) -> Result<Self, String> {
        let probe = !GRANTED.load(Relaxed);
        let gain = if probe { 0.0 } else { gain }.to_bits();
        let mut this = Self {
            api: TapApi::load()?,
            objects,
            output,
            probe,
            tap: 0,
            aggregate: 0,
            proc_id: None,
            context: Arc::new(Context {
                target_gain: AtomicU32::new(gain),
                gain: AtomicU32::new(gain),
                peak: AtomicU32::new(0),
                ticks: AtomicU32::new(0),
                heard: AtomicBool::new(false),
            }),
        };
        let name = format!("{OWN_PREFIX} {app}");
        let uid = this.create_tap(&name)?;
        this.create_aggregate(&name, &uid)?;
        this.wait_for_streams()?;

        let context = Arc::as_ptr(&this.context).cast_mut().cast();
        // SAFETY: Drop stops the callback before `context` is freed.
        let status = unsafe {
            AudioDeviceCreateIOProcID(this.aggregate, Some(io_proc), context, NonNull::from(&mut this.proc_id))
        };
        check(status, "attach to the audio device")?;
        this.disable_microphone();
        // SAFETY: both ids were just created.
        check(unsafe { AudioDeviceStart(this.aggregate, this.proc_id) }, "start the audio device")?;

        let mut tapped = TAPPED.lock().unwrap_or_else(|e| e.into_inner());
        tapped.retain(|(_, context)| context.strong_count() > 0);
        tapped.push((app.into(), Arc::downgrade(&this.context)));
        Ok(this)
    }

    /// Returns the tap's UID.
    fn create_tap(&mut self, name: &str) -> Result<String, String> {
        let objects: Vec<_> = self.objects.iter().map(|&id| NSNumber::new_u32(id)).collect();
        // SAFETY: TapApi::load checked that the class exists.
        unsafe {
            let description = CATapDescription::initStereoMixdownOfProcesses(
                CATapDescription::alloc(),
                &NSArray::from_retained_slice(&objects),
            );
            description.setName(&NSString::from_str(name));
            description.setPrivate(true);
            description.setMuteBehavior(match self.probe {
                true => CATapMuteBehavior::Unmuted,
                false => CATapMuteBehavior::MutedWhenTapped,
            });
            check((self.api.create)(&*description, &mut self.tap), "tap the app's audio")?;
            Ok(description.UUID().UUIDString().to_string())
        }
    }

    fn create_aggregate(&mut self, name: &str, tap_uid: &str) -> Result<(), String> {
        let device_uid = get_string(self.output.device, kAudioDevicePropertyDeviceUID)?;
        let transport: u32 =
            get(self.output.device, address(kAudioDevicePropertyTransportType, GLOBAL)).unwrap_or(0);
        // Over Bluetooth the tap already follows the output's clock, and
        // correcting it again crackles.
        let drift = ![kAudioDeviceTransportTypeBluetooth, kAudioDeviceTransportTypeBluetoothLE]
            .contains(&transport);
        let tap_uid = CFString::from_str(tap_uid);
        let sub_device = dictionary(&[(kAudioSubDeviceUIDKey, &device_uid)]);
        let sub_tap = dictionary(&[
            (kAudioSubTapUIDKey, &tap_uid),
            (kAudioSubTapDriftCompensationKey, CFBoolean::new(drift)),
        ]);
        let description = dictionary(&[
            (kAudioAggregateDeviceNameKey, &CFString::from_str(name)),
            (kAudioAggregateDeviceUIDKey, &CFString::from_str(&format!("{OWN_PREFIX}-{tap_uid}"))),
            (kAudioAggregateDeviceIsPrivateKey, CFBoolean::new(true)),
            (kAudioAggregateDeviceIsStackedKey, CFBoolean::new(false)),
            (kAudioAggregateDeviceTapAutoStartKey, CFBoolean::new(false)),
            (kAudioAggregateDeviceMainSubDeviceKey, &device_uid),
            (kAudioAggregateDeviceSubDeviceListKey, &CFArray::from_objects(&[&*sub_device])),
            (kAudioAggregateDeviceTapListKey, &CFArray::from_objects(&[&*sub_tap])),
        ]);
        // SAFETY: the dictionary holds the value types Apple documents per key.
        let status = unsafe {
            AudioHardwareCreateAggregateDevice(description.as_opaque(), NonNull::from(&mut self.aggregate))
        };
        check(status, "create the app's audio device")
    }

    /// A new aggregate gains its streams asynchronously.
    fn wait_for_streams(&self) -> Result<(), String> {
        let inputs = streams(self.output.device, INPUT).len() + 1;
        for _ in 0..100 {
            let (input, output) = (streams(self.aggregate, INPUT), streams(self.aggregate, OUTPUT));
            if input.len() >= inputs && !output.is_empty() {
                return input[input.len() - 1..].iter().chain(&output).try_for_each(|&stream| {
                    let format: AudioStreamBasicDescription =
                        get(stream, address(kAudioStreamPropertyVirtualFormat, GLOBAL))?;
                    let float = format.mFormatID == kAudioFormatLinearPCM
                        && format.mFormatFlags & kAudioFormatFlagIsFloat != 0
                        && format.mBitsPerChannel == 32;
                    float.then_some(()).ok_or_else(|| "unsupported audio format".into())
                });
            }
            thread::sleep(Duration::from_millis(10));
        }
        Err("this output cannot be used for app volumes (aggregate and multi-output devices are not \
             supported)"
            .into())
    }

    /// Keep a headset's microphone off; only the tap, the last input, is read.
    fn disable_microphone(&self) {
        let count = streams(self.aggregate, INPUT).len();
        let id = self.proc_id.map_or(0, |id| id as usize as u64);
        // AudioHardwareIOProcStreamUsage: pointer, count, one flag per stream.
        let mut usage = vec![id as u32, (id >> 32) as u32, count as u32];
        usage.extend((1..=count).map(|stream| u32::from(stream == count)));
        // On failure macOS merely shows the microphone as in use.
        let _ = set(self.aggregate, address(kAudioDevicePropertyIOProcStreamUsage, INPUT), &usage);
    }
}

impl Drop for Tap {
    fn drop(&mut self) {
        // SAFETY: each id is destroyed once, dependents first.
        unsafe {
            if self.proc_id.is_some() {
                AudioDeviceStop(self.aggregate, self.proc_id);
                if AudioDeviceDestroyIOProcID(self.aggregate, self.proc_id) != 0 {
                    // The callback might still run: leak its context instead of freeing it.
                    std::mem::forget(self.context.clone());
                }
            }
            if self.aggregate != 0 {
                AudioHardwareDestroyAggregateDevice(self.aggregate);
            }
            if self.tap != 0 {
                (self.api.destroy)(self.tap);
            }
        }
    }
}

// ---------------------------------------------------------------- mixer

/// How long a playing app's tap may misbehave before it is torn down.
const GRACE: Duration = Duration::from_secs(5);
/// Keep the tap of an app that paused, so it resumes at the right volume, but
/// not forever: a running device prevents the Mac from sleeping.
const IDLE: Duration = Duration::from_secs(30);

/// Wait 5, 10, 20, then 40 s after consecutive failures.
fn retry_delay(failures: u32) -> Duration {
    Duration::from_secs(5 << failures.saturating_sub(1).min(3))
}

/// Same cubic curve as PipeWire volumes on Linux.
fn fader_gain(percent: u8) -> f32 {
    (f32::from(percent.min(100)) / 100.0).powi(3)
}

struct App {
    tap: Option<Tap>,
    /// Taps start on their own thread: the permission prompt blocks the call.
    /// If abandoned, the thread's finished tap is dropped with its result.
    starting: Option<JoinHandle<Result<Tap, String>>>,
    last_played: Instant,
    healthy_at: Instant,
    ticks: u32,
    retry_at: Instant,
    failures: u32,
    error: String,
}

impl App {
    fn new() -> Self {
        let now = Instant::now();
        Self {
            tap: None,
            starting: None,
            last_played: now,
            healthy_at: now,
            ticks: 0,
            retry_at: now,
            failures: 0,
            error: String::new(),
        }
    }

    /// Give the app its own audio back; only a new kind of failure is an error.
    fn fail(&mut self, error: String) -> Result<(), String> {
        self.tap = None;
        self.failures += 1;
        self.retry_at = Instant::now() + retry_delay(self.failures);
        if self.error == error {
            return Ok(());
        }
        self.error.clone_from(&error);
        Err(error)
    }

    fn update(&mut self, name: &str, gain: f32, audio: &AudioApp, output: Output) -> Result<(), String> {
        let now = Instant::now();
        if audio.playing {
            self.last_played = now;
        }
        if let Some(thread) = self.starting.take_if(|thread| thread.is_finished()) {
            match thread.join().unwrap_or_else(|_| Err("the audio tap crashed".into())) {
                Ok(tap) => self.tap = Some(tap),
                Err(e) => return self.fail(e),
            }
            (self.healthy_at, self.ticks) = (now, 0);
        }
        if let Some(tap) = &self.tap {
            if tap.context.heard.load(Relaxed) {
                GRANTED.store(true, Relaxed);
            }
            let outdated = tap.objects != audio.objects
                || tap.output != output
                || (tap.probe && GRANTED.load(Relaxed));
            if outdated || self.last_played.elapsed() > IDLE {
                self.tap = None;
            } else {
                let ticks = tap.context.ticks.load(Relaxed);
                if !tap.probe {
                    tap.context.target_gain.store(gain.to_bits(), Relaxed);
                }
                if !audio.playing {
                    self.healthy_at = now;
                } else if !tap.probe && ticks != self.ticks {
                    self.healthy_at = now;
                    self.failures = 0;
                    self.error.clear();
                } else if self.healthy_at.elapsed() > GRACE {
                    let reason = if tap.probe && ticks != 0 { NO_PERMISSION } else { "the audio device stopped" };
                    return self.fail(reason.into());
                }
                self.ticks = ticks;
            }
        }
        if self.tap.is_none() && self.starting.is_none() && audio.playing && now >= self.retry_at {
            let (name, objects) = (name.to_string(), audio.objects.clone());
            let start = move || autoreleasepool(|_| Tap::start(&name, objects, output, gain));
            match thread::Builder::new().name("audio-tap".into()).spawn(start) {
                Ok(thread) => self.starting = Some(thread),
                Err(e) => return self.fail(format!("could not start a thread: {e}")),
            }
        }
        Ok(())
    }
}

/// Per-app volume control. Dropping it restores every app it touched.
pub struct AppMixer {
    target: String,
    apps: HashMap<String, App>,
    error: String,
}

impl AppMixer {
    /// `target` is an output name from [`list_sinks`].
    pub fn start(target: &str) -> Result<Self, String> {
        TapApi::load()?;
        Output::find(target)?;
        Ok(Self { target: target.into(), apps: HashMap::new(), error: String::new() })
    }

    /// Set each app's fader (0..=100, keyed by `app_key`). Called every 500 ms
    /// and on each fader move, so it must be cheap and idempotent. Apps that
    /// left the map get their original volume back.
    pub fn apply(&mut self, faders: &HashMap<String, u8>) -> Result<(), String> {
        let lowered = |app: &str| faders.get(app).copied().filter(|&percent| percent < 100);
        self.apps.retain(|app, _| lowered(app).is_some());
        if !faders.values().any(|&percent| percent < 100) {
            return Ok(());
        }
        let found = Output::find(&self.target).and_then(|output| Ok((output, audio_apps()?)));
        let (output, audio) = match found {
            Ok(found) => found,
            Err(e) => {
                self.apps.clear();
                let new = self.error != e;
                self.error.clone_from(&e);
                return if new { Err(e) } else { Ok(()) };
            }
        };
        self.error.clear();
        let mut errors = Vec::new();
        for (name, &percent) in faders.iter().filter(|(_, &percent)| percent < 100) {
            let silent = AudioApp::default();
            let audio = audio.get(name).unwrap_or(&silent);
            let app = self.apps.entry(name.clone()).or_insert_with(App::new);
            if let Err(e) = app.update(name, fader_gain(percent), audio, output) {
                errors.push(format!("{name}: {e}"));
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors.join("; "))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn buffer(channels: u32, samples: &mut [f32]) -> AudioBuffer {
        AudioBuffer {
            mNumberChannels: channels,
            mDataByteSize: size_of_val(samples) as u32,
            mData: samples.as_mut_ptr().cast(),
        }
    }

    #[test]
    fn mix_interleaved_to_planar_silences_extra_channels() {
        let mut input = [0.5, -1.0, 0.25, 0.5];
        let (mut left, mut right, mut extra) = ([9.0; 2], [9.0; 2], [9.0; 2]);
        let output = [buffer(1, &mut left), buffer(1, &mut right), buffer(1, &mut extra)];
        let peak = unsafe { mix(&[buffer(2, &mut input)], &output, (0.5, 0.5)) };
        assert_eq!((peak, left, right, extra), (1.0, [0.25, 0.125], [-0.5, 0.25], [0.0; 2]));
    }

    #[test]
    fn mix_planar_to_interleaved_ramps_and_stays_in_bounds() {
        // Two input frames, but room for three output frames of four channels
        // plus a guard outside mDataByteSize.
        let (mut left, mut right) = ([1.0f32; 2], [0.5f32; 2]);
        let mut out = [9.0f32; 13];
        let output = [buffer(4, &mut out[..12])];
        unsafe { mix(&[buffer(1, &mut left), buffer(1, &mut right)], &output, (0.0, 0.75)) };
        let expected = [0.25, 0.125, 0.0, 0.0, 0.5, 0.25, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 9.0];
        assert_eq!(out, expected);
    }

    #[test]
    fn mix_converts_between_mono_and_stereo() {
        let (mut stereo, mut mono) = ([1.0, 0.5], [0.0]);
        unsafe { mix(&[buffer(2, &mut stereo)], &[buffer(1, &mut mono)], (1.0, 1.0)) };
        assert_eq!(mono, [0.75]);
        unsafe { mix(&[buffer(1, &mut mono)], &[buffer(2, &mut stereo)], (1.0, 1.0)) };
        assert_eq!(stereo, [0.75, 0.75]);
    }

    #[test]
    fn mix_survives_missing_buffers() {
        let null = AudioBuffer { mNumberChannels: 2, mDataByteSize: 64, mData: std::ptr::null_mut() };
        let empty = AudioBuffer { mNumberChannels: 0, ..null };
        let mut out = [9.0f32; 4];
        unsafe {
            assert_eq!(mix(&[], &[buffer(2, &mut out)], (1.0, 1.0)), 0.0);
            assert_eq!(out, [0.0; 4]);
            out = [9.0; 4];
            assert_eq!(mix(&[null], &[empty, null, buffer(2, &mut out)], (1.0, 1.0)), 0.0);
            assert_eq!(out, [0.0; 4]);
            mix(&[buffer(2, &mut out)], &[null], (1.0, 1.0));
            mix(&[empty], &[], (1.0, 1.0));
        }
    }

    #[test]
    fn bundle_name_is_the_outermost_app() {
        let helper = "/Applications/Google Chrome.app/Contents/Frameworks/X.framework/\
                      Helpers/Google Chrome Helper.app/Contents/MacOS/Google Chrome Helper";
        assert_eq!(bundle_name(helper), Some("Google Chrome"));
        assert_eq!(basename(helper), "Google Chrome Helper");
        assert_eq!(bundle_name("/opt/homebrew/bin/mpv"), None);
        assert_eq!(bundle_name("/tmp/tool.app"), None);
        assert_eq!(bundle_name(""), None);
        assert_eq!(basename("mpv"), "mpv");
    }

    #[test]
    fn repeated_device_names_get_a_suffix() {
        let names = ["DAC", "DAC (2)", "DAC", "DAC"].map(String::from).to_vec();
        assert_eq!(unique_names(names), ["DAC", "DAC (2)", "DAC (3)", "DAC (4)"]);
    }

    #[test]
    fn small_helpers() {
        assert_eq!(status_text(i32::from_be_bytes(*b"!obj")), "'!obj'");
        assert_eq!(status_text(-50), "-50");
        assert_eq!((fader_gain(0), fader_gain(50), fader_gain(100)), (0.0, 0.125, 1.0));
        assert_eq!([1, 2, 4, 99].map(|n| retry_delay(n).as_secs()), [5, 10, 40, 40]);
    }

    /// CI machines may have no audio device, so only the absence of panics
    /// and lookups of unknown devices are certain.
    #[test]
    fn read_only_calls_work_on_this_machine() {
        for name in list_sinks().unwrap_or_default() {
            get_sink_volume(&name);
        }
        for name in list_sources().unwrap_or_default() {
            get_source_volume(&name);
        }
        let _ = (get_default_sink(), get_default_source(), list_playback_streams());
        assert!(running_app_names().is_ok());
        assert_eq!(get_sink_volume("no such device"), None);
        assert!(set_default_source("no such device").is_err());
        assert!(AppMixer::start("no such device").is_err());
        assert!(app_peaks().is_empty());
        assert_eq!(mic_peak(), 0.0);
    }

    #[test]
    fn process_names_include_this_test() {
        let exe = std::env::current_exe().unwrap();
        let name = exe.file_name().unwrap().to_string_lossy().to_lowercase();
        assert!(running_process_names().unwrap().contains(&name));
    }
}
