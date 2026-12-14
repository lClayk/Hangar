//! The sound of hidden Studios, ported from Rojo Manager: their audio sessions, on every speaker, are
//! muted while `studio_process::muted` says so and muting is on (`set_enabled`), and unmuted after. Only sessions muted here are unmuted, so a
//! running Studio the user muted in Windows' volume mixer stays muted.
//!
//! Windows saves each mute as it is set and starts every new Studio session with the last one set
//! on any Studio. So while that was a hidden Studio's mute, a marker file says so, and a new Studio
//! that should be heard is unmuted as it starts, even after Hangar restarts.
//!
//! A Studio being recorded behind other windows plays `hush`ed: turned down so far in the volume mixer
//! that the user hears nothing, while the video turns it up again. Windows saves a volume as it does
//! a mute, so a marker file stands for that too, until it is `lift`ed.
//!
//! One thread holds the audio objects and waits for `sync` calls; Windows reports new audio
//! sessions, such as a playtest client's, to the callback below. It starts when a Studio is first
//! hidden.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use windows::Win32::Media::Audio::{
    DEVICE_STATE_ACTIVE, IAudioSessionControl, IAudioSessionControl2, IAudioSessionManager2, IAudioSessionNotification,
    IAudioSessionNotification_Impl, IMMDeviceEnumerator, ISimpleAudioVolume, MMDeviceEnumerator, eRender,
};
use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx};
use windows::core::{Interface, Ref, Result, implement};

/// The processes whose sessions are muted here.
static MUTED: Mutex<Vec<u32>> = Mutex::new(Vec::new());
/// Studio sessions Windows reported as new. Its list of sessions may never include them, so they
/// are kept here until their process exits.
static CREATED: Mutex<Vec<Created>> = Mutex::new(Vec::new());

struct Created(IAudioSessionControl);
// SAFETY: audio objects are free-threaded among multithreaded-apartment threads, which are the only
// ones that use them: the audio thread and Windows' callback threads.
unsafe impl Send for Created {}
/// Whether hidden Studios are muted.
static ENABLED: AtomicBool = AtomicBool::new(true);
/// The marker file's folder: Hangar's data folder, set by the first engine.
static DATA_DIR: OnceLock<PathBuf> = OnceLock::new();

/// How loud a hushed Studio plays, of its volume in the mixer. Nobody sets one so low by hand, so it
/// also tells a hushed session.
const HUSHED: f32 = 0.001;
/// The Studios hushed now, once for each video recording one.
static HUSHES: Mutex<Vec<u32>> = Mutex::new(Vec::new());

/// Keep the marker files in `data_dir`. The first call wins.
pub fn set_data_dir(data_dir: &std::path::Path) {
    let _ = DATA_DIR.set(data_dir.to_path_buf());
}

/// Mute the sessions of hidden Studios and unmute those shown since. Returns at once.
pub fn sync() {
    let _ = work().send(None);
}

/// Unmute every Studio session muted or hushed here and stop muting, waiting (2 s at most) until done,
/// so the last Studio mute Windows records is not a hidden Studio's. Hangar calls it as it quits.
pub fn release() {
    ENABLED.store(false, Ordering::Relaxed);
    let muted = !MUTED.lock().unwrap_or_else(|p| p.into_inner()).is_empty();
    HUSHES.lock().unwrap_or_else(|p| p.into_inner()).clear();
    if !muted && !marker().exists() && !hushed_marker().exists() {
        return;
    }
    let (done, wait) = channel();
    if work().send(Some(done)).is_ok() {
        let _ = wait.recv_timeout(Duration::from_secs(2));
    }
}

/// The audio thread's queue: each message applies the mutes, then answers on the sender it holds.
fn work() -> &'static Sender<Option<Sender<()>>> {
    static WORK: OnceLock<Sender<Option<Sender<()>>>> = OnceLock::new();
    WORK.get_or_init(|| {
        let (send, receive) = channel::<Option<Sender<()>>>();
        std::thread::spawn(move || {
            // SAFETY: COM is set up once for this thread, which keeps every audio object it makes.
            let Ok(managers) = (unsafe { start() }) else { return };
            for done in receive {
                apply(&managers);
                if let Some(done) = done {
                    let _ = done.send(());
                }
            }
        });
        send
    })
}

/// Turn muting hidden Studios on or off, as Hangar starts and when its setting changes. At the start, while
/// a hidden Studio's mute, or the hush of a video Hangar never finished, would carry over to new
/// Studios, they are watched for.
pub fn set_enabled(on: bool) {
    if ENABLED.swap(on, Ordering::Relaxed) != on || marker().exists() || hushed_marker().exists() {
        sync();
    }
}

/// Whether this process should make no sound.
fn quiet(pid: u32) -> bool {
    ENABLED.load(Ordering::Relaxed) && crate::studio_process::muted(pid)
}

/// The marker file that is there while the last Studio mute set was a hidden Studio's.
fn marker() -> PathBuf {
    DATA_DIR.get().cloned().or_else(crate::data_dir).unwrap_or_default().join("studio-muted")
}

/// The marker file that is there while a Studio is hushed.
fn hushed_marker() -> PathBuf {
    marker().with_file_name("studio-hushed")
}

/// A hushed Studio, until this drops.
pub struct Hush(u32);

/// Turn Studio `pid` and the playtest Studios it started down to HUSHED, and what they play first
/// while this lasts, as Windows starts a Studio's session at the volume last set on one.
pub fn hush(pid: u32) -> Hush {
    crate::video::mta();
    let mut hushes = HUSHES.lock().unwrap_or_else(|p| p.into_inner());
    hushes.push(pid);
    let _ = std::fs::write(hushed_marker(), "");
    let family = crate::procs::children(pid);
    // SAFETY: plain COM calls; an engine thread is in the multithreaded apartment `mta` keeps.
    for session in unsafe { managers() }.iter().flatten().flat_map(sessions) {
        if process(&session).is_ok_and(|of| of == pid || family.contains(&of)) {
            scale(&session, |volume| (volume > HUSHED).then_some(volume * HUSHED));
        }
    }
    Hush(pid)
}

impl Hush {
    /// What to multiply a hushed Studio's sound by to have it as it was.
    pub const GAIN: f32 = 1.0 / HUSHED;

    /// Whether no other video records this Studio hushed.
    pub fn last(&self) -> bool {
        HUSHES.lock().unwrap_or_else(|p| p.into_inner()).iter().filter(|pid| **pid == self.0).count() <= 1
    }
}

impl Drop for Hush {
    fn drop(&mut self) {
        let mut hushes = HUSHES.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(at) = hushes.iter().position(|pid| *pid == self.0) {
            hushes.swap_remove(at);
        }
        if hushes.is_empty() {
            // SAFETY: as in `hush`.
            lift(unsafe { managers() }.iter().flatten().flat_map(sessions));
            // That Studio closed, so the next one, which starts hushed, is watched for.
            if hushed_marker().exists() {
                sync();
            }
        }
    }
}

/// Turn the hushed Studio sessions among `sessions` up again, any Studio's, as one opened meanwhile
/// started hushed too. With HUSHES held and empty.
fn lift(sessions: impl Iterator<Item = IAudioSessionControl>) {
    let hushed = |volume: f32| (volume > 0.0 && volume <= HUSHED).then_some((volume / HUSHED).min(1.0));
    let studios = sessions.filter(|session| process(session).is_ok_and(crate::procs::is_studio));
    // Until one is lifted, a new Studio would still start hushed.
    if studios.filter(|session| scale(session, hushed)).count() > 0 {
        let _ = std::fs::remove_file(hushed_marker());
    }
}

/// Set a session's volume in the mixer to what `to` makes of it, if anything; answers whether it did.
fn scale(session: &IAudioSessionControl, to: impl Fn(f32) -> Option<f32>) -> bool {
    // SAFETY: plain COM calls on a live session.
    unsafe {
        let Ok(volume) = session.cast::<ISimpleAudioVolume>() else { return false };
        let wanted = volume.GetMasterVolume().ok().and_then(to);
        wanted.is_some_and(|wanted| volume.SetMasterVolume(wanted, std::ptr::null()).is_ok())
    }
}

/// Record the last mute set on a Studio session.
fn set_last(mute: bool) {
    let _ = match mute {
        true => std::fs::write(marker(), ""),
        false => std::fs::remove_file(marker()),
    };
}

/// The session managers of the speakers active now, each reporting new sessions.
unsafe fn start() -> Result<Vec<IAudioSessionManager2>> {
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        let created: IAudioSessionNotification = Creations.into();
        let managers = managers()?;
        for manager in &managers {
            // Windows reports new sessions only to a manager whose sessions were listed once.
            let _ = manager.GetSessionEnumerator();
            let _ = manager.RegisterSessionNotification(&created);
        }
        Ok(managers)
    }
}

/// The session managers of the speakers active now. Needs COM on its thread.
unsafe fn managers() -> Result<Vec<IAudioSessionManager2>> {
    unsafe {
        let devices = CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL)?
            .EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
        let mut managers = Vec::new();
        for index in 0..devices.GetCount()? {
            let Ok(manager) = devices.Item(index)?.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None) else {
                continue;
            };
            managers.push(manager);
        }
        Ok(managers)
    }
}

/// A session's process; Err for one shared by several processes, which is left alone.
fn process(session: &IAudioSessionControl) -> Result<u32> {
    // SAFETY: plain COM calls on a live session.
    unsafe { session.cast::<IAudioSessionControl2>()?.GetProcessId() }
}

/// Mute or unmute a session, unless it already is; answers whether it changed.
fn set_mute(session: &IAudioSessionControl, mute: bool) -> bool {
    // SAFETY: plain COM calls on a live session.
    unsafe {
        let Ok(volume) = session.cast::<ISimpleAudioVolume>() else { return false };
        volume.GetMute().is_ok_and(|now| now.as_bool() != mute) && volume.SetMute(mute, std::ptr::null()).is_ok()
    }
}

/// Mute or unmute one session to match its process, with MUTED held; answers the mute it set, if
/// it changed one. A `new` session starts with the last mute set on any Studio.
fn settle(session: &IAudioSessionControl, pid: u32, quiet: bool, muted: &mut Vec<u32>, new: bool) -> Option<bool> {
    if quiet {
        let changed = set_mute(session, true);
        // One muted already is ours only when that came from a hidden Studio's mute.
        if (changed || marker().exists()) && !muted.contains(&pid) {
            muted.push(pid);
        }
        return changed.then_some(true);
    }
    let inherited = new && marker().exists() && crate::procs::is_studio(pid);
    ((muted.contains(&pid) || inherited) && set_mute(session, false)).then_some(false)
}

/// Mute or unmute every session to match its process.
fn apply(managers: &[IAudioSessionManager2]) {
    let mut muted = MUTED.lock().unwrap_or_else(|p| p.into_inner());
    let mut created = CREATED.lock().unwrap_or_else(|p| p.into_inner());
    created.retain(|session| process(&session.0).is_ok_and(crate::procs::is_studio));
    let created = created.iter().map(|session| session.0.clone());
    let (mut kept, mut last) = (Vec::new(), None);
    for session in managers.iter().flat_map(sessions).chain(created) {
        let Ok(pid) = process(&session) else { continue };
        // Judged once, so a Studio shown meanwhile stays ours for the sync that show queues.
        let quiet = quiet(pid);
        if quiet {
            kept.push(pid);
        }
        last = settle(&session, pid, quiet, &mut muted, false).or(last);
    }
    // Unmuted now, or exited with their sessions.
    muted.retain(|pid| kept.contains(pid));
    if let Some(mute) = last {
        set_last(mute);
    }
    // Hushed by a video Hangar never finished.
    let hushes = HUSHES.lock().unwrap_or_else(|p| p.into_inner());
    if hushes.is_empty() && hushed_marker().exists() {
        lift(managers.iter().flat_map(sessions));
    }
}

/// A manager's sessions, live or not yet playing.
fn sessions(manager: &IAudioSessionManager2) -> Vec<IAudioSessionControl> {
    // SAFETY: plain COM calls on a live manager.
    unsafe {
        let Ok(sessions) = manager.GetSessionEnumerator() else { return Vec::new() };
        let count = sessions.GetCount().unwrap_or(0);
        (0..count).filter_map(|index| sessions.GetSession(index).ok()).collect()
    }
}

/// Told by Windows of each new audio session, on a thread of its own.
#[implement(IAudioSessionNotification)]
struct Creations;

impl IAudioSessionNotification_Impl for Creations_Impl {
    fn OnSessionCreated(&self, session: Ref<IAudioSessionControl>) -> Result<()> {
        // Settled here, as Windows' list of sessions may not have this one yet. MUTED is held
        // across the marker update, so a mute and its marker are never seen apart.
        let mut muted = MUTED.lock().unwrap_or_else(|p| p.into_inner());
        let Some(session) = session.as_ref() else { return Ok(()) };
        let Ok(pid) = process(session) else { return Ok(()) };
        if crate::procs::is_studio(pid) {
            let mut created = CREATED.lock().unwrap_or_else(|p| p.into_inner());
            created.retain(|session| process(&session.0).is_ok_and(crate::procs::is_studio));
            created.push(Created(session.clone()));
        }
        if let Some(mute) = settle(session, pid, quiet(pid), &mut muted, true) {
            set_last(mute);
        }
        let hushes = HUSHES.lock().unwrap_or_else(|p| p.into_inner());
        if hushes.is_empty() && hushed_marker().exists() {
            lift(std::iter::once(session.clone()));
        }
        Ok(())
    }
}
