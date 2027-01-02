//! One Roblox Studio process, found through its bridge's connection: open it hidden, show or hide
//! its windows (with those of the playtest Studios it starts). On Windows a hidden Studio is muted
//! too, unless muting is turned off (studio_sound). Ported from Rojo Manager; macOS hiding is in
//! studio_process_macos.rs.
//!
//! A Studio opened hidden has its windows hidden as they show, but a starting Studio is too busy to
//! hide them for seconds, so they flash up and take the focus. On Windows it can instead run on a
//! desktop of Hangar's own (`Opening::Unseen` on `DESKTOP`, Settings > Labs), so it can never do
//! that or move the cursor, and it keeps drawing as any Studio behind other windows does. Windows
//! never lets a window change desktops, so such a Studio is `unseen` for as long as it runs, and
//! showing it takes opening it again (see `Engine::open_studio`).
//!
//! Studio draws as fast as it can, about 240 frames a second, whether or not anyone sees it, which
//! takes most of a processor core for each hidden Studio, and none of its settings change that. So
//! Windows holds a hidden one with nothing to do to a sliver of a core (`rest`) until it is next
//! asked something.

use std::io;

/// How long a Studio opened hidden has its new windows hidden: its splash and startup dialogs.
const STARTUP: std::time::Duration = std::time::Duration::from_secs(45);

#[cfg(target_os = "macos")]
#[path = "studio_process_macos.rs"]
mod platform;

#[cfg(windows)]
mod platform {
    use std::collections::HashMap;
    use std::io;
    use std::sync::{Mutex, MutexGuard};
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    use windows::Win32::Foundation::{
        CloseHandle, DUPLICATE_SAME_ACCESS, DuplicateHandle, ERROR_FILE_NOT_FOUND, ERROR_NO_ASSOCIATION,
        ERROR_PATH_NOT_FOUND, FILETIME, GENERIC_ALL, HANDLE, HWND, INVALID_HANDLE_VALUE, LPARAM, WPARAM,
    };
    use windows::Win32::System::IO::{CreateIoCompletionPort, GetQueuedCompletionStatus, OVERLAPPED};
    use windows::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, IsProcessInJob, JOB_OBJECT_CPU_RATE_CONTROL,
        JOB_OBJECT_CPU_RATE_CONTROL_ENABLE, JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP, JOB_OBJECT_LIMIT_BREAKAWAY_OK,
        JOBOBJECT_ASSOCIATE_COMPLETION_PORT, JOBOBJECT_BASIC_LIMIT_INFORMATION, JOBOBJECT_CPU_RATE_CONTROL_INFORMATION,
        JOBOBJECT_CPU_RATE_CONTROL_INFORMATION_0, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JobObjectAssociateCompletionPortInformation, JobObjectCpuRateControlInformation,
        JobObjectExtendedLimitInformation, OpenJobObjectW, SetInformationJobObject,
    };
    use windows::Win32::System::StationsAndDesktops::{
        CreateDesktopW, DESKTOP_CONTROL_FLAGS, EnumDesktopWindows, HDESK, OpenDesktopW,
    };
    use windows::Win32::System::Threading::{
        CreateProcessW, GetCurrentProcess, GetProcessId, GetProcessTimes, INFINITE, OpenProcess,
        PROCESS_CREATION_FLAGS, PROCESS_DUP_HANDLE, PROCESS_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION,
        PROCESS_SET_QUOTA, PROCESS_TERMINATE, STARTUPINFOW,
    };
    use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
    use windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
    use windows::Win32::UI::Shell::{
        ASSOCF_INIT_IGNOREUNKNOWN, ASSOCF_IS_PROTOCOL, ASSOCSTR_COMMAND, AssocQueryStringW, SEE_MASK_NOCLOSEPROCESS,
        SHELLEXECUTEINFOW, ShellExecuteExW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CHILDID_SELF, DispatchMessageW, EVENT_OBJECT_SHOW, EnumWindows, GW_OWNER, GWL_EXSTYLE, GWL_STYLE,
        GetForegroundWindow, GetWindow, GetWindowLongW, GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindow,
        IsWindowVisible, MSG, MsgWaitForMultipleObjects, OBJID_WINDOW, PM_REMOVE, PeekMessageW, PostMessageW,
        QS_ALLINPUT, RemovePropW, SMTO_ABORTIFHUNG, SW_HIDE, SW_RESTORE, SW_SHOW, SendMessageTimeoutW,
        SetForegroundWindow, SetPropW, ShowWindow, ShowWindowAsync, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS,
        WM_CLOSE, WM_KILLFOCUS, WM_NULL, WM_SETFOCUS, WS_CAPTION, WS_CHILD, WS_EX_TOOLWINDOW,
    };
    use windows::core::{BOOL, HSTRING, PCWSTR, PWSTR, w};

    /// The desktop Studios opened `Unseen` run on (see the module doc). It lasts while Hangar or a
    /// Studio on it runs, so a restarted Hangar finds the same one. What a Studio there starts, such as
    /// a multiplayer playtest's server and clients, runs there too.
    const DESKTOP: PCWSTR = w!("HangarStudios");

    /// Set on each window `hide` hid, so `show` brings back the same ones: REMEMBERED, or ASKED for
    /// one asked to hide while its Studio started, which may still have that in its queue. Windows
    /// keeps it with the window, so a Hangar that restarted meanwhile finds them too.
    const HIDDEN: PCWSTR = w!("HangarHidden");
    const REMEMBERED: usize = 1;
    const ASKED: usize = 2;
    /// Processes opened hidden that are still starting, each with when its hiding ends. `show` takes
    /// one out to end its hiding, and windows are only hidden under this lock, so a show is never undone.
    static STARTING: Mutex<Starting> = Mutex::new(Starting { processes: Vec::new(), hooked: false });
    /// Hidden Studios in a job of ours, by process, with the Studios they started since: a
    /// multiplayer playtest's server and clients.
    static FAMILIES: Mutex<Option<HashMap<u32, Family>>> = Mutex::new(None);
    /// Each Studio's main window as last found, by process, so every bridge poll asking whether it
    /// is hidden checks that one window instead of walking every window on the desktop.
    static MAIN: Mutex<Option<HashMap<u32, isize>>> = Mutex::new(None);
    /// The job that holds each Studio back while it rests (see `rest`), by process.
    static RESTS: Mutex<Option<HashMap<u32, isize>>> = Mutex::new(None);

    /// A resting Studio's share of one processor core, in hundredths of a percent. It still draws
    /// about 10 frames a second, so it hears a command within tens of milliseconds of being let go.
    const REST_SHARE: u32 = 500;

    struct Family {
        job: isize,
        members: Vec<u32>,
        /// Hidden by us and not shown since, so its sound is off.
        hidden: bool,
        /// Members shown on their own while it is hidden, which are heard.
        heard: Vec<u32>,
        /// The jobs (key, handle) of members watched on their own before this Studio claimed them.
        /// Windows keeps a process in its first job, so those jobs report here until they empty; a
        /// job reports only while a handle to it is open.
        adopted: Vec<(u32, isize)>,
    }

    struct Starting {
        processes: Vec<(u32, Instant)>,
        /// The `hide_as_shown` thread runs; it ends once no process is starting.
        hooked: bool,
    }

    // Job notifications, from winnt.h.
    const ACTIVE_PROCESS_ZERO: u32 = 4;
    const NEW_PROCESS: u32 = 6;
    const EXIT_PROCESS: u32 = 7;
    const ABNORMAL_EXIT_PROCESS: u32 = 8;

    fn families() -> MutexGuard<'static, Option<HashMap<u32, Family>>> {
        FAMILIES.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn starting() -> MutexGuard<'static, Starting> {
        STARTING.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// The Studios this one started that are still running.
    fn members(pid: u32) -> Vec<u32> {
        families().as_ref().and_then(|families| families.get(&pid)).map(|f| f.members.clone()).unwrap_or_default()
    }

    /// Private working set in bytes (Task Manager's Memory) of this Studio and the playtest Studios
    /// it started; None when the process cannot be read.
    pub fn memory(pid: u32) -> Option<u64> {
        use windows::Win32::System::ProcessStatus::{
            GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX2,
        };
        use windows::Win32::System::Threading::PROCESS_QUERY_LIMITED_INFORMATION;
        let read = |pid: u32| -> Option<u64> {
            // SAFETY: the counters are sized as passed, and the handle is closed after the read.
            unsafe {
                let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
                let mut counters = PROCESS_MEMORY_COUNTERS_EX2 {
                    cb: size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32,
                    ..Default::default()
                };
                let read =
                    GetProcessMemoryInfo(process, &mut counters as *mut _ as *mut PROCESS_MEMORY_COUNTERS, counters.cb);
                let _ = CloseHandle(process);
                read.ok().map(|()| counters.PrivateWorkingSetSize as u64)
            }
        };
        let own = read(pid)?;
        Some(own + members(pid).into_iter().filter_map(read).sum::<u64>())
    }

    /// The Studio a playtest process belongs to: the hidden Studio that started it, else itself.
    pub fn root(pid: u32) -> u32 {
        let families = families();
        let found = families.iter().flatten().find(|(_, family)| family.members.contains(&pid));
        found.map_or(pid, |(root, _)| *root)
    }

    /// Whether a process should make no sound: a Studio we hid, or a playtest Studio it started,
    /// until it is shown. A playtest Studio shown on its own is heard.
    pub fn muted(pid: u32) -> bool {
        families().iter().flatten().any(|(root, family)| {
            family.hidden && (*root == pid || family.members.contains(&pid) && !family.heard.contains(&pid))
        })
    }

    /// Mark a Studio we watch, or a playtest Studio of one, as hidden or shown, and mute or unmute
    /// it to match.
    fn set_family_hidden(pid: u32, hidden: bool) {
        if let Some(families) = families().as_mut() {
            if let Some(family) = families.get_mut(&pid) {
                family.hidden = hidden;
                family.heard.clear();
            } else if let Some(family) = families.values_mut().find(|family| family.members.contains(&pid)) {
                family.heard.retain(|member| *member != pid);
                if !hidden {
                    family.heard.push(pid);
                }
            }
        }
        crate::studio_sound::sync();
    }

    /// The completion port every job reports to, and the thread that waits on it, made on first use.
    fn port() -> Option<HANDLE> {
        static PORT: std::sync::OnceLock<Option<isize>> = std::sync::OnceLock::new();
        let port = PORT.get_or_init(|| {
            // SAFETY: a new port, not tied to a file; it lives as long as the app.
            let port = unsafe { CreateIoCompletionPort(INVALID_HANDLE_VALUE, None, 0, 1) }.ok()?;
            let raw = port.0 as isize;
            std::thread::spawn(move || follow_jobs(HANDLE(raw as *mut _)));
            Some(raw)
        });
        port.map(|raw| HANDLE(raw as *mut _))
    }

    /// Put a hidden Studio, or one being hidden, in a job of ours, so the Studios it starts, such as
    /// a multiplayer playtest's server and clients, are reported as they start and hidden with it.
    /// Waits on Windows, so it costs nothing until then. Repeat calls do nothing.
    pub fn watch(pid: u32) {
        let mut families = families();
        let families = families.get_or_insert_default();
        if families.contains_key(&pid) || families.values().any(|family| family.members.contains(&pid)) {
            return;
        }
        let Some(port) = port() else { return };
        // A child that asks to leave the job may, so Studio's own process launches never fail.
        let basic =
            JOBOBJECT_BASIC_LIMIT_INFORMATION { LimitFlags: JOB_OBJECT_LIMIT_BREAKAWAY_OK, ..Default::default() };
        let limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION { BasicLimitInformation: basic, ..Default::default() };
        let link = JOBOBJECT_ASSOCIATE_COMPLETION_PORT { CompletionKey: pid as usize as *mut _, CompletionPort: port };
        // SAFETY: plain Win32 calls with structs that outlive them; every handle is closed on failure.
        // No kill-on-close limit: the job ends with its processes, never the other way round.
        unsafe {
            let Ok(job) = CreateJobObjectW(None, PCWSTR::null()) else { return };
            let set = |class, info: *const std::ffi::c_void, size: usize| {
                SetInformationJobObject(job, class, info, size as u32).is_ok()
            };
            let joined = set(JobObjectExtendedLimitInformation, &limits as *const _ as _, size_of_val(&limits))
                && set(JobObjectAssociateCompletionPortInformation, &link as *const _ as _, size_of_val(&link))
                && OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, false, pid).is_ok_and(|process| {
                    let assigned = AssignProcessToJobObject(job, process).is_ok();
                    let _ = CloseHandle(process);
                    assigned
                });
            if !joined {
                let _ = CloseHandle(job);
                return;
            }
            // A playtest already running, as after a restart of Hangar or when a shown Studio is
            // hidden: its Studios join too, so they show and hide with it and report the clients they add.
            // One still loading has no window yet for a hide to find, so it is hidden as it starts.
            let (members, mut adopted) = (descendants(pid), Vec::new());
            for member in &members {
                if let Ok(process) = OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, false, *member) {
                    let _ = AssignProcessToJobObject(job, process);
                    let _ = CloseHandle(process);
                }
                if hidden(*member).is_none() && !unseen(pid) {
                    hide_while_starting(*member, Instant::now() + super::STARTUP);
                }
                // Watched on its own first, as when it reached a restarted Hangar before
                // this Studio did: it belongs to this family alone now.
                if let Some(own) = families.remove(member) {
                    adopted.push((*member, own.job));
                    adopted.extend(own.adopted);
                }
            }
            families.insert(pid, Family { job: job.0 as isize, members, hidden: true, heard: Vec::new(), adopted });
        }
        // One that rested when Hangar crashed is still held back.
        wake(pid);
        crate::studio_sound::sync();
    }

    /// Hold a hidden Studio Hangar `watch`es to a sliver of a core until `wake`; whether it is. Not one
    /// whose playtest runs in Studios of their own, which would be held back with it.
    pub fn rest(pid: u32) -> bool {
        // Held throughout, so one shown meanwhile is let go after this.
        let families = families();
        if !families.iter().flatten().any(|(root, f)| *root == pid && f.hidden && f.members.is_empty()) {
            return false;
        }
        let mut jobs = RESTS.lock().unwrap_or_else(|p| p.into_inner());
        let jobs = jobs.get_or_insert_default();
        let job = jobs.get(&pid).copied().or_else(|| rest_job(pid, true));
        let Some(job) = job else { return false };
        jobs.insert(pid, job);
        hold_back(job, true)
    }

    /// Let a Studio that rests run freely again, one a Hangar that crashed left resting too.
    pub fn wake(pid: u32) {
        let mut jobs = RESTS.lock().unwrap_or_else(|p| p.into_inner());
        let jobs = jobs.get_or_insert_default();
        if let Some(job) = jobs.get(&pid).copied().or_else(|| rest_job(pid, false)) {
            jobs.insert(pid, job);
            hold_back(job, false);
        }
    }

    /// The job `rest` holds a Studio back through; with `make`, made and joined when there is none.
    /// It is apart from its family's, and has a name and a handle in the Studio itself, so it can be
    /// found while the Studio runs: only a job's handle lifts its limit, and a Hangar that crashed
    /// takes its own along.
    fn rest_job(pid: u32, make: bool) -> Option<isize> {
        let since = started(pid)?.duration_since(UNIX_EPOCH).ok()?.as_nanos();
        let name = HSTRING::from(format!("Local\\HangarRest-{pid}-{since}"));
        const JOB_OBJECT_ALL_ACCESS: u32 = 0x1F_003F;
        // SAFETY: plain Win32 calls; each handle is closed here unless it is the job answered.
        unsafe {
            if let Ok(job) = OpenJobObjectW(JOB_OBJECT_ALL_ACCESS, false, &name) {
                return Some(job.0 as isize);
            }
            if !make {
                return None;
            }
            let access = PROCESS_SET_QUOTA | PROCESS_TERMINATE | PROCESS_DUP_HANDLE | PROCESS_QUERY_LIMITED_INFORMATION;
            let studio = OpenProcess(access, false, pid).ok()?;
            let job = CreateJobObjectW(None, &name).ok().filter(|job| {
                let basic = JOBOBJECT_BASIC_LIMIT_INFORMATION {
                    LimitFlags: JOB_OBJECT_LIMIT_BREAKAWAY_OK,
                    ..Default::default()
                };
                let limits =
                    JOBOBJECT_EXTENDED_LIMIT_INFORMATION { BasicLimitInformation: basic, ..Default::default() };
                let (class, size) = (JobObjectExtendedLimitInformation, size_of_val(&limits) as u32);
                let (here, same) = (GetCurrentProcess(), DUPLICATE_SAME_ACCESS);
                let mut joined = BOOL(0);
                let made = SetInformationJobObject(*job, class, &limits as *const _ as _, size).is_ok()
                    && DuplicateHandle(here, *job, studio, std::ptr::null_mut(), 0, false, same).is_ok()
                    && AssignProcessToJobObject(*job, studio).is_ok()
                    && IsProcessInJob(studio, Some(*job), &mut joined).is_ok()
                    && joined.as_bool();
                if !made {
                    let _ = CloseHandle(*job);
                }
                made
            });
            let _ = CloseHandle(studio);
            job.map(|job| job.0 as isize)
        }
    }

    /// Limit what runs in a job to REST_SHARE of a core, or lift that; whether it is limited now.
    fn hold_back(job: isize, on: bool) -> bool {
        // Windows counts the share of the whole machine.
        let cores = std::thread::available_parallelism().map_or(1, |n| n.get() as u32);
        let flags = match on {
            true => JOB_OBJECT_CPU_RATE_CONTROL_ENABLE | JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP,
            false => JOB_OBJECT_CPU_RATE_CONTROL(0),
        };
        let rate = JOBOBJECT_CPU_RATE_CONTROL_INFORMATION_0 { CpuRate: (REST_SHARE / cores).max(1) };
        let limit = JOBOBJECT_CPU_RATE_CONTROL_INFORMATION { ControlFlags: flags, Anonymous: rate };
        // SAFETY: the handle stays open while its Studio runs, and the struct outlives the call.
        let set = unsafe {
            let info = &limit as *const _ as *const std::ffi::c_void;
            SetInformationJobObject(
                HANDLE(job as *mut _),
                JobObjectCpuRateControlInformation,
                info,
                size_of_val(&limit) as u32,
            )
        };
        on && set.is_ok()
    }

    /// The running Studios a process started, at any depth.
    fn descendants(root: u32) -> Vec<u32> {
        let mut processes = Vec::new(); // (process, parent)
        crate::procs::each_process(|entry| {
            processes.push((entry.th32ProcessID, entry.th32ParentProcessID));
            false
        });
        let mut found = vec![root];
        let mut next = 0;
        while let Some(&parent) = found.get(next) {
            let children: Vec<u32> = processes
                .iter()
                .filter(|(pid, of)| *of == parent && *pid != parent && !found.contains(pid))
                .map(|(pid, _)| *pid)
                .collect();
            found.extend(children);
            next += 1;
        }
        found.retain(|pid| *pid != root && crate::procs::is_studio(*pid));
        found
    }

    /// Wait for job notifications: a Studio started by a watched one is hidden while it starts, if
    /// that one is still hidden, and remembered until it exits.
    fn follow_jobs(port: HANDLE) {
        loop {
            let (mut message, mut key, mut overlapped) = (0u32, 0usize, std::ptr::null_mut::<OVERLAPPED>());
            // SAFETY: all three are valid out pointers. A job's "overlapped" is the process ID it is about.
            let waited = unsafe { GetQueuedCompletionStatus(port, &mut message, &mut key, &mut overlapped, INFINITE) };
            if waited.is_err() {
                return; // the port itself failed
            }
            let (key, pid) = (key as u32, overlapped as usize as u32);
            let owner = |(root, family): (&u32, &Family)| {
                (*root == key || family.adopted.iter().any(|(adopted, _)| *adopted == key)).then_some(*root)
            };
            let root = families().iter().flatten().find_map(owner).unwrap_or(key);
            match message {
                // An adopted job emptied; the family it reported to lives on.
                ACTIVE_PROCESS_ZERO if key != root => {
                    if let Some(family) = families().as_mut().and_then(|families| families.get_mut(&root)) {
                        for (_, job) in family.adopted.extract_if(.., |(adopted, _)| *adopted == key) {
                            // SAFETY: the job handle came from CreateJobObjectW and is closed once.
                            let _ = unsafe { CloseHandle(HANDLE(job as *mut _)) };
                        }
                    }
                }
                NEW_PROCESS if pid != root && crate::procs::is_studio(pid) => {
                    // A running Studio `watch` added is reported too; it is not starting. Hidden
                    // under the lock `show` takes first, so a playtest starting as it runs stays shown.
                    let mut families = families();
                    let Some(family) = families.as_mut().and_then(|families| families.get_mut(&root)) else {
                        continue;
                    };
                    if family.members.contains(&pid) {
                        continue;
                    }
                    family.members.push(pid);
                    if family.hidden && hidden(root) != Some(false) && !unseen(root) {
                        hide_while_starting(pid, Instant::now() + super::STARTUP);
                    }
                    drop(families);
                    crate::studio_sound::sync(); // in case its sound started before this
                }
                EXIT_PROCESS | ABNORMAL_EXIT_PROCESS if pid != root => {
                    if let Some(family) = families().as_mut().and_then(|families| families.get_mut(&root)) {
                        family.members.retain(|member| *member != pid);
                        family.heard.retain(|member| *member != pid);
                    }
                    forget_process(pid);
                }
                // The family ends with its Studio, whose process number may be reused, even when a
                // process it started (such as an updater relaunching Studio) lives on.
                EXIT_PROCESS | ABNORMAL_EXIT_PROCESS | ACTIVE_PROCESS_ZERO => {
                    forget_process(root);
                    if let Some(family) = families().as_mut().and_then(|families| families.remove(&root)) {
                        for job in family.adopted.iter().map(|(_, job)| *job).chain([family.job]) {
                            // SAFETY: each job handle came from CreateJobObjectW and is closed once.
                            let _ = unsafe { CloseHandle(HANDLE(job as *mut _)) };
                        }
                    }
                }
                _ => {}
            }
        }
    }

    /// Drop what was kept of a process that exited: its main window, and the job it rested in.
    fn forget_process(pid: u32) {
        if let Some(job) = RESTS.lock().unwrap_or_else(|p| p.into_inner()).as_mut().and_then(|jobs| jobs.remove(&pid)) {
            // SAFETY: the handle came from `rest_job` and is closed once.
            let _ = unsafe { CloseHandle(HANDLE(job as *mut _)) };
        }
        MAIN.lock().unwrap_or_else(|p| p.into_inner()).as_mut().map(|main| main.remove(&pid));
    }

    fn owner(window: HWND) -> u32 {
        let mut pid = 0u32;
        // SAFETY: `pid` is a valid out pointer.
        unsafe { GetWindowThreadProcessId(window, Some(&mut pid)) };
        pid
    }

    /// The callback of the two below: adds each window to the Vec<HWND> whose address `found` is.
    unsafe extern "system" fn add_window(window: HWND, found: LPARAM) -> BOOL {
        // SAFETY: `found` is the Vec passed to the enumeration, alive for the whole call.
        unsafe { (*(found.0 as *mut Vec<HWND>)).push(window) };
        BOOL(1)
    }

    /// Every top-level window of a process on the user's desktop.
    fn windows_of(pid: u32) -> Vec<HWND> {
        let mut windows: Vec<HWND> = Vec::new();
        // SAFETY: the callback only pushes to `windows`, which outlives the call.
        let _ = unsafe { EnumWindows(Some(add_window), LPARAM(&mut windows as *mut Vec<HWND> as isize)) };
        windows.retain(|window| owner(*window) == pid);
        windows
    }

    /// Every top-level window of a process on `DESKTOP`.
    fn unseen_windows(pid: u32) -> Vec<HWND> {
        let mut windows: Vec<HWND> = Vec::new();
        if let Ok(desktop) = desktop(false) {
            let found = LPARAM(&mut windows as *mut Vec<HWND> as isize);
            // SAFETY: the callback only pushes to `windows`, which outlives the call.
            let _ = unsafe { EnumDesktopWindows(Some(desktop), Some(add_window), found) };
            windows.retain(|window| owner(*window) == pid);
        }
        windows
    }

    /// `DESKTOP`, kept open once it is; with `make`, made when there is none.
    fn desktop(make: bool) -> windows::core::Result<HDESK> {
        static OPEN: Mutex<Option<isize>> = Mutex::new(None);
        let mut open = OPEN.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(raw) = *open {
            return Ok(HDESK(raw as *mut _));
        }
        let none = DESKTOP_CONTROL_FLAGS(0);
        // SAFETY: plain calls with a static name; the handle stays open as long as Hangar runs.
        let desktop = unsafe {
            match make {
                true => CreateDesktopW(DESKTOP, None, None, none, GENERIC_ALL.0, None),
                false => OpenDesktopW(DESKTOP, none, false, GENERIC_ALL.0),
            }
        }?;
        *open = Some(desktop.0 as isize);
        Ok(desktop)
    }

    /// Whether this Studio runs on `DESKTOP`, where nothing can show it.
    /// False until it made its first window, a moment after it started.
    pub fn unseen(pid: u32) -> bool {
        !unseen_windows(pid).is_empty()
    }

    fn visible(window: HWND) -> bool {
        // SAFETY: a plain query; a closed window reads as not visible.
        unsafe { IsWindowVisible(window) }.as_bool()
    }

    pub(super) fn title(window: HWND) -> String {
        let mut text = [0u16; 2048];
        // SAFETY: `text` is a writable buffer of its own length.
        let length = unsafe { GetWindowTextW(window, &mut text) };
        String::from_utf16_lossy(&text[..length.max(0) as usize])
    }

    fn owned(window: HWND) -> bool {
        // SAFETY: a plain query.
        unsafe { GetWindow(window, GW_OWNER) }.is_ok_and(|owner| !owner.is_invalid())
    }

    /// Studio's main window: the unowned one titled "<place> - Roblox Studio". The one found last
    /// is checked first, as a window handle may outlive its window or name another one later.
    pub fn main_window(pid: u32) -> Option<HWND> {
        let is_main = |window: HWND| {
            // SAFETY: a plain query; a destroyed window reads as not a window.
            let alive = unsafe { IsWindow(Some(window)) }.as_bool();
            alive && owner(window) == pid && !owned(window) && title(window).ends_with(" - Roblox Studio")
        };
        let mut main = MAIN.lock().unwrap_or_else(|p| p.into_inner());
        let main = main.get_or_insert_default();
        if let Some(window) = main.get(&pid).map(|window| HWND(*window as *mut _)).filter(|window| is_main(*window)) {
            return Some(window);
        }
        let found = windows_of(pid).into_iter().chain(unseen_windows(pid)).find(|window| is_main(*window));
        match found {
            Some(window) => main.insert(pid, window.0 as isize),
            None => main.remove(&pid),
        };
        found
    }

    /// The hidden windows of a Studio that has no main window, as one stuck on a sign-in or error
    /// window while it started hidden: unowned, titled, with a title bar, and not tool windows.
    fn startup_windows(pid: u32) -> Vec<HWND> {
        let window_like = |window: &HWND| {
            // SAFETY: plain queries; a closed window reads as having no style.
            let (style, extended) =
                unsafe { (GetWindowLongW(*window, GWL_STYLE) as u32, GetWindowLongW(*window, GWL_EXSTYLE) as u32) };
            !visible(*window)
                && !owned(*window)
                && style & WS_CAPTION.0 == WS_CAPTION.0
                && extended & WS_EX_TOOLWINDOW.0 == 0
                && !title(*window).is_empty()
        };
        windows_of(pid).into_iter().filter(window_like).collect()
    }

    /// What opening a file or link failed with: nothing registered to open it, or its program gone
    /// (Studio not installed), is `NotFound`.
    fn not_opened(error: windows::core::Error) -> io::Error {
        let missing = [ERROR_NO_ASSOCIATION, ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND].map(|code| code.to_hresult());
        match missing.contains(&error.code()) {
            true => io::Error::new(io::ErrorKind::NotFound, error),
            false => io::Error::other(error),
        }
    }

    /// The command line that opens `target`, a file or a link, as Windows has it registered.
    fn open_command(target: &str) -> windows::core::Result<String> {
        let extension = std::path::Path::new(target).extension().map(|e| format!(".{}", e.to_string_lossy()));
        let (kind, flags) = match target.split_once(':') {
            // A drive letter is no scheme.
            Some((scheme, _)) if scheme.len() > 1 => (scheme.to_string(), ASSOCF_IS_PROTOCOL),
            _ => (extension.unwrap_or_default(), ASSOCF_INIT_IGNOREUNKNOWN),
        };
        let mut command = [0u16; 2048];
        let mut length = command.len() as u32;
        // SAFETY: `command` is a writable buffer of `length` characters, and the strings outlive the call.
        unsafe {
            let out = Some(PWSTR(command.as_mut_ptr()));
            AssocQueryStringW(flags, ASSOCSTR_COMMAND, &HSTRING::from(kind), w!("open"), out, &mut length).ok()?;
        }
        let command = String::from_utf16_lossy(&command[..(length as usize).saturating_sub(1)]);
        Ok(command.replace("%1", target))
    }

    /// `launch` on `DESKTOP`, which only starting its program by its own command line can name.
    /// Answers the process it started.
    pub fn launch_unseen(target: &str) -> io::Result<u32> {
        let command = open_command(target).map_err(not_opened)?;
        desktop(true).map_err(io::Error::other)?;
        let mut command: Vec<u16> = command.encode_utf16().chain([0]).collect();
        let startup = STARTUPINFOW {
            cb: size_of::<STARTUPINFOW>() as u32,
            lpDesktop: PWSTR(DESKTOP.as_ptr().cast_mut()), // only read
            ..Default::default()
        };
        let mut started = PROCESS_INFORMATION::default();
        // SAFETY: `command` is writable and ends in a zero, as CreateProcessW asks; it and the structs
        // outlive the call, and both handles it answers are closed here.
        unsafe {
            let command = Some(PWSTR(command.as_mut_ptr()));
            let flags = PROCESS_CREATION_FLAGS(0);
            CreateProcessW(None, command, None, None, false, flags, None, None, &startup, &mut started)
                .map_err(not_opened)?;
            let _ = CloseHandle(started.hThread);
            let _ = CloseHandle(started.hProcess);
        }
        Ok(started.dwProcessId)
    }

    /// Open a file or link, without showing its window when `hidden`; answers the process it started,
    /// if it started one.
    pub fn launch(target: &str, hidden: bool) -> io::Result<Option<u32>> {
        let target = HSTRING::from(target);
        let mut info = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS,
            lpVerb: w!("open"),
            lpFile: PCWSTR(target.as_ptr()),
            nShow: if hidden { SW_HIDE.0 } else { SW_SHOW.0 },
            ..Default::default()
        };
        // SAFETY: `info` is fully set up and its strings outlive the call.
        unsafe { ShellExecuteExW(&mut info) }.map_err(not_opened)?;
        if info.hProcess.is_invalid() {
            return Ok(None);
        }
        // SAFETY: the handle came from ShellExecuteExW and is closed here.
        let pid = unsafe { GetProcessId(info.hProcess) };
        let _ = unsafe { CloseHandle(info.hProcess) };
        Ok((pid != 0).then_some(pid))
    }

    /// Whether Studio's main window is hidden; None while it has none.
    pub fn hidden(pid: u32) -> Option<bool> {
        main_window(pid).map(|window| !visible(window) || unseen(pid))
    }

    /// Hide the process's visible windows. With `remember`, `show` brings the same ones back, and the
    /// windows are hidden when this returns, unless the process is frozen; without, a starting Studio
    /// is not waited for, as it is busy then, so all its windows are asked at once.
    pub fn hide(pid: u32, remember: bool) {
        let shown: Vec<HWND> = windows_of(pid).into_iter().filter(|window| visible(*window)).collect();
        let waits = remember && shown.first().is_some_and(|window| answers(*window));
        for window in shown {
            // SAFETY: plain calls; a window closed meanwhile is ignored. The mark is a number, not memory.
            unsafe {
                if remember {
                    let _ = SetPropW(window, HIDDEN, Some(HANDLE(std::ptr::without_provenance_mut(REMEMBERED))));
                    let _ = match waits {
                        true => ShowWindow(window, SW_HIDE),
                        false => ShowWindowAsync(window, SW_HIDE),
                    };
                } else {
                    ask_to_hide(window);
                }
            }
        }
    }

    /// Whether the window's thread handles messages within a second. `ShowWindow` waits for it to, for
    /// good when it is frozen.
    fn answers(window: HWND) -> bool {
        // SAFETY: a plain call that sends nothing to act on; a window closed meanwhile does not answer.
        unsafe { SendMessageTimeoutW(window, WM_NULL, WPARAM(0), LPARAM(0), SMTO_ABORTIFHUNG, 1000, None) }.0 != 0
    }

    /// Ask a window of a starting Studio to hide, without waiting for it (see ASKED).
    fn ask_to_hide(window: HWND) {
        // SAFETY: plain calls; a window closed meanwhile is ignored. The mark is a number, not memory.
        unsafe {
            let _ = SetPropW(window, HIDDEN, Some(HANDLE(std::ptr::without_provenance_mut(ASKED))));
            let _ = ShowWindowAsync(window, SW_HIDE);
        }
    }

    /// Hide a Studio and the playtest Studios it started, so `show` brings them all back.
    pub fn hide_family(pid: u32) {
        watch(pid);
        for member in members(pid) {
            // Still loading: its window does not exist yet for the hide to find.
            if hidden(member).is_none() {
                hide_while_starting(member, Instant::now() + super::STARTUP);
            }
            hide(member, true);
        }
        hide(pid, true);
        set_family_hidden(pid, true);
    }

    /// The hidden dialogs of a process that still wait for an answer. Studio's dialogs are modal, so
    /// one that is open has a disabled owner; the closed ones Studio keeps hidden have an enabled one.
    fn waiting_dialogs(pid: u32) -> Vec<HWND> {
        // SAFETY: plain queries; a window closed meanwhile reads as unowned or disabled.
        let enabled = |window: HWND| unsafe { IsWindowEnabled(window) }.as_bool();
        let waiting = |window: &HWND| {
            let owned_by = unsafe { GetWindow(*window, GW_OWNER) }.ok().filter(|o| !o.is_invalid());
            !visible(*window) && enabled(*window) && owned_by.is_some_and(|o| !enabled(o) && owner(o) == pid)
        };
        windows_of(pid).into_iter().filter(waiting).collect()
    }

    /// Show Studio's main window and the windows `hide` hid, with those of the playtest Studios it
    /// started, and any dialog of theirs that waits for an answer, and bring it to the front. A
    /// Studio with no main window yet shows the windows it started with instead.
    pub fn show(pid: u32) {
        // First, so a playtest that starts meanwhile is not hidden, nor the Studio put to rest.
        set_family_hidden(pid, false);
        wake(pid);
        let mut front = None;
        for member in members(pid).into_iter().chain([pid]) {
            let was_starting = {
                let mut starting = starting();
                let before = starting.processes.len();
                starting.processes.retain(|(starting, _)| *starting != member);
                starting.processes.len() != before
            };
            // One asked to hide that still shows has not got to it yet; one that did, Studio may have
            // hidden itself since.
            let ours = |window: &HWND| {
                // SAFETY: a plain call; a closed window has no mark.
                let mark = unsafe { RemovePropW(*window, HIDDEN) }.map_or(0, |mark| mark.0.addr());
                mark == REMEMBERED || mark == ASKED && visible(*window)
            };
            let remembered: Vec<HWND> = windows_of(member).into_iter().filter(ours).collect();
            let main = main_window(member);
            let started = if main.is_none() { startup_windows(member) } else { Vec::new() };
            // Hidden while Studio started, which is not remembered, or opened by a hidden window.
            let dialogs = waiting_dialogs(member);
            front = dialogs.last().copied().or(main).or(started.last().copied());
            let windows: Vec<HWND> = remembered.into_iter().chain(main).chain(started).chain(dialogs).collect();
            // Hides a starting Studio was too busy for still wait in its queue, and would undo a show that
            // did not queue behind them.
            let waits = !was_starting && windows.first().is_some_and(|window| answers(*window));
            for window in windows {
                // SAFETY: plain calls; a window that is gone or belongs to another process now is skipped.
                unsafe {
                    if !IsWindow(Some(window)).as_bool() || owner(window) != member {
                        continue;
                    }
                    // One minimized before it was hidden would come back as a taskbar button only.
                    let how = if IsIconic(window).as_bool() { SW_RESTORE } else { SW_SHOW };
                    let _ = match waits {
                        true => ShowWindow(window, how),
                        false => ShowWindowAsync(window, how),
                    };
                }
            }
        }
        if let Some(front) = front {
            // SAFETY: a plain call; Windows may refuse, which only leaves the window behind others.
            let _ = unsafe { SetForegroundWindow(front) };
        }
    }

    /// Ask Studio's main window to close, as its close button does; whether it had one to ask.
    pub fn request_close(pid: u32) -> bool {
        let Some(window) = main_window(pid) else { return false };
        wake(pid);
        // SAFETY: a plain call; a window closed meanwhile only makes it fail.
        unsafe { PostMessageW(Some(window), WM_CLOSE, WPARAM(0), LPARAM(0)) }.is_ok()
    }

    /// Runs `check` while this process has a window called `title`, on `DESKTOP` with `unseen`, as a
    /// Studio opened `Unseen` has. Its thread handles messages meanwhile, as reading a title in one's
    /// own process asks. One at a time, as a Studio has one main window.
    #[cfg(test)]
    pub(super) fn with_window(title: &str, unseen: bool, check: impl FnOnce(HWND)) {
        static ONE: Mutex<()> = Mutex::new(());
        let _one = ONE.lock().unwrap_or_else(|p| p.into_inner());
        use windows::Win32::System::StationsAndDesktops::SetThreadDesktop;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
        };
        let (made, is_made) = std::sync::mpsc::channel();
        let (checked, is_checked) = std::sync::mpsc::channel::<()>();
        std::thread::scope(|scope| {
            scope.spawn(move || {
                let (style, title) = (WS_OVERLAPPEDWINDOW | WS_VISIBLE, HSTRING::from(title));
                // SAFETY: a new thread, so it has no windows to keep it from changing desktops; the
                // window is destroyed by the thread that made it.
                unsafe {
                    if unseen {
                        SetThreadDesktop(desktop(true).unwrap()).unwrap();
                    }
                    let (extended, class) = (WINDOW_EX_STYLE(0), w!("Static"));
                    let window =
                        CreateWindowExW(extended, class, &title, style, 0, 0, 200, 100, None, None, None, None);
                    made.send(window.as_ref().unwrap().0 as isize).unwrap();
                    let mut message = MSG::default();
                    while is_checked.try_recv() == Err(std::sync::mpsc::TryRecvError::Empty) {
                        while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                            DispatchMessageW(&message);
                        }
                        std::thread::sleep(Duration::from_millis(1));
                    }
                    DestroyWindow(window.unwrap()).unwrap();
                }
            });
            check(HWND(is_made.recv().unwrap() as *mut _));
            drop(checked);
        });
    }

    /// Whether a Studio's rest job limits it now, found by its name as a new Hangar does.
    #[cfg(test)]
    pub(super) fn held_back(pid: u32) -> bool {
        use windows::Win32::System::JobObjects::QueryInformationJobObject;
        let job = HANDLE(rest_job(pid, false).unwrap() as *mut _);
        let mut limit = JOBOBJECT_CPU_RATE_CONTROL_INFORMATION::default();
        let (info, size) = (&mut limit as *mut _ as *mut std::ffi::c_void, size_of_val(&limit) as u32);
        // SAFETY: `limit` is writable and sized as passed; the handle is closed after.
        unsafe {
            QueryInformationJobObject(Some(job), JobObjectCpuRateControlInformation, info, size, None).unwrap();
            let _ = CloseHandle(job);
        }
        limit.ControlFlags.contains(JOB_OBJECT_CPU_RATE_CONTROL_ENABLE)
    }

    /// Lose this process's own handle to a Studio's rest job, as Hangar does when it crashes.
    #[cfg(test)]
    pub(super) fn crash(pid: u32) {
        let job = RESTS.lock().unwrap().as_mut().unwrap().remove(&pid).unwrap();
        // SAFETY: the handle came from `rest_job` and is closed once.
        unsafe { CloseHandle(HANDLE(job as *mut _)) }.unwrap();
    }

    pub fn started(pid: u32) -> Option<SystemTime> {
        let mut times = [FILETIME::default(); 4];
        let [created, exited, kernel, user] = &mut times;
        // SAFETY: the handle is closed below, and the four times are valid out pointers.
        let read = unsafe {
            let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
            let read = GetProcessTimes(process, created, exited, kernel, user);
            let _ = CloseHandle(process);
            read
        };
        // Counted in 100 ns from 1601, which is this many seconds before 1970.
        let ticks = u64::from(created.dwHighDateTime) << 32 | u64::from(created.dwLowDateTime);
        let since_1970 = Duration::from_nanos(ticks.checked_mul(100)?).checked_sub(Duration::from_secs(11_644_473_600));
        read.ok().and(Some(UNIX_EPOCH + since_1970?))
    }

    /// Whether the user is in one of this process's windows. A hidden window can stay the
    /// foreground one, such as a dialog of a Studio opened hidden, and nobody is in that.
    pub fn foreground(pid: u32) -> bool {
        // SAFETY: a plain query.
        let window = unsafe { GetForegroundWindow() };
        !window.is_invalid() && visible(window) && owner(window) == pid
    }

    /// Have a Studio the user is not in settle whether it plays sound without the focus, which it does
    /// only as the focus comes or goes: tell it of both at once. The focus itself stays where it is.
    pub fn refocus(pid: u32) {
        if foreground(pid) {
            return;
        }
        let Some(window) = main_window(pid) else { return };
        for message in [WM_SETFOCUS, WM_KILLFOCUS] {
            // SAFETY: a plain post; a window closed meanwhile is ignored.
            let _ = unsafe { PostMessageW(Some(window), message, WPARAM(0), LPARAM(0)) };
        }
    }

    /// Hide the windows a Studio opened hidden shows while it starts, the moment they show: until
    /// `until`, or until it is shown. One that exits just expires. A call while the process is being
    /// hidden does nothing.
    pub fn hide_while_starting(pid: u32, until: Instant) {
        let mut starting = starting();
        if starting.processes.iter().any(|(other, _)| *other == pid) {
            return; // already being hidden
        }
        starting.processes.push((pid, until));
        if !std::mem::replace(&mut starting.hooked, true) {
            std::thread::spawn(hide_as_shown);
        }
        // The windows it already shows. Not remembered: Studio hides most of these itself, and a
        // later show would bring those back as stray windows.
        hide(pid, false);
    }

    /// Runs while any process is starting, so it costs nothing at rest: hooks the showing of every
    /// window on the desktop, and unhooks once the last starting process expires or is shown.
    fn hide_as_shown() {
        // SAFETY: an out-of-context hook; its callback runs on this thread while it pumps messages below.
        let hook = unsafe {
            SetWinEventHook(
                EVENT_OBJECT_SHOW,
                EVENT_OBJECT_SHOW,
                None,
                Some(on_show),
                0,
                0,
                WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
            )
        };
        // Windows shown after `hide_while_starting` looked but before the hook was in place.
        let starting_now = starting();
        for (pid, _) in &starting_now.processes {
            hide(*pid, false);
        }
        drop(starting_now);
        loop {
            let wait = {
                let mut starting = starting();
                let now = Instant::now();
                starting.processes.retain(|(_, until)| *until > now);
                let Some(wait) = starting.processes.iter().map(|(_, until)| *until - now).min() else {
                    starting.hooked = false;
                    break;
                };
                wait
            };
            let mut message = MSG::default();
            // SAFETY: waits on no handles, only for this thread's messages, which deliver the hook's
            // events; `message` is a valid out pointer.
            unsafe {
                MsgWaitForMultipleObjects(None, false, wait.as_millis() as u32 + 1, QS_ALLINPUT);
                while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                    DispatchMessageW(&message);
                }
            }
        }
        // SAFETY: the hook made above, removed once.
        let _ = unsafe { UnhookWinEvent(hook) };
    }

    /// The hook's callback. It runs for every window shown on the desktop while hooked, so it is cheap
    /// for windows not ours: a top-level window of a starting process is hidden at once.
    unsafe extern "system" fn on_show(_: HWINEVENTHOOK, _: u32, window: HWND, object: i32, child: i32, _: u32, _: u32) {
        if object != OBJID_WINDOW.0 || child != CHILDID_SELF as i32 {
            return;
        }
        // SAFETY: a plain query; a closed window reads as having no style.
        if unsafe { GetWindowLongW(window, GWL_STYLE) } as u32 & WS_CHILD.0 != 0 {
            return;
        }
        let pid = owner(window);
        let starting = starting();
        if starting.processes.iter().any(|(starting, until)| *starting == pid && *until > Instant::now()) {
            ask_to_hide(window);
        }
    }
}

/// How long ago a Studio log may have been started for `refused` to read it, and the most of it read:
/// Studio refuses within seconds of starting, while its log is a few dozen KB.
#[cfg(windows)]
const REFUSAL_LOGS: std::time::Duration = std::time::Duration::from_secs(300);
#[cfg(windows)]
const REFUSAL_LOG_BYTES: u64 = 256 * 1024;

/// How many Studios Studio counted, itself included, when it refused to open another window in
/// process `pid`, as it does once as many run as it allows. Roblox documents no number, and it
/// depends on the machine; every Studio process counts, a multiplayer playtest's server and each
/// client too. Read from Studio's own log, since its message box cannot be read: a Studio notes the
/// count as it starts and, refusing, ends its link to the other Studios (its UIThreadNotifier) at
/// once, which one that opens keeps until it closes. None when its log says no such thing.
#[cfg(windows)]
pub fn refused(pid: u32) -> Option<u32> {
    let now = std::time::SystemTime::now();
    studio_logs(now.checked_sub(REFUSAL_LOGS)?, now)
        .filter(|log| log.metadata().is_ok_and(|meta| meta.len() <= REFUSAL_LOG_BYTES))
        .find_map(|log| refusal(&read_log(&log)?, pid))
}

/// The logs of the Studios that started between `from` and `to`: each Studio writes one of its own,
/// made as it starts.
#[cfg(windows)]
fn studio_logs(from: std::time::SystemTime, to: std::time::SystemTime) -> impl Iterator<Item = std::fs::DirEntry> {
    let logs = std::env::var_os("LOCALAPPDATA").map(|local| std::path::Path::new(&local).join("Roblox").join("logs"));
    let entries = logs.and_then(|logs| std::fs::read_dir(logs).ok()).into_iter().flatten().flatten();
    entries.filter(move |entry| {
        let made = entry.metadata().and_then(|meta| meta.created());
        entry.file_name().to_string_lossy().contains("_Studio_") && made.is_ok_and(|made| from <= made && made <= to)
    })
}

#[cfg(windows)]
fn read_log(log: &std::fs::DirEntry) -> Option<String> {
    Some(String::from_utf8_lossy(&std::fs::read(log.path()).ok()?).into_owned())
}

/// Off Windows, where Studio's logs are not read, never known.
#[cfg(not(windows))]
pub fn refused(_pid: u32) -> Option<u32> {
    None
}

/// The Studio count in a Studio log that says process `pid` refused to open (see `refused`).
#[cfg(windows)]
fn refusal(log: &str, pid: u32) -> Option<u32> {
    if !log.contains(&format!("Destructing UIThreadNotifier for process '{pid}'")) {
        return None;
    }
    log.lines().find_map(|line| line.split_once("Running instance count at launch ")?.1.trim().parse().ok())
}

/// How long after its process a Studio's log may appear.
#[cfg(windows)]
const LOG_DELAY: std::time::Duration = std::time::Duration::from_secs(60);

/// Delete the recovery files that Studio process `pid`, ended since, saved for its place file called
/// `file`; it started at `started`. Studio deletes them itself when it closes normally; a left one
/// has it ask, the next time that file opens, whether to review it, which blocks that Studio. Their
/// names leave out part of the place file's (see `is_recovery`), so only one written as this Studio's
/// log says it saved goes: another Studio's, or one from before a crash, stays for the user.
#[cfg(windows)]
pub fn drop_recovery(pid: u32, file: &str, started: std::time::SystemTime) {
    let Some(local) = std::env::var_os("LOCALAPPDATA") else { return };
    let saves = studio_logs(started, started + LOG_DELAY).find_map(|log| autosaves(&read_log(&log)?, pid));
    let folder = std::path::Path::new(&local).join("Roblox").join("RobloxStudio").join("AutoSaves");
    drop_saved(&folder, file, &saves.unwrap_or_default());
}

/// Delete the recovery files in `folder` of the place file called `file` written at one of `saves`,
/// in seconds since 1970.
#[cfg(windows)]
fn drop_saved(folder: &std::path::Path, file: &str, saves: &[u64]) {
    for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        let written = entry.metadata().and_then(|meta| meta.modified()).ok();
        let written = written.and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok()).map(|at| at.as_secs());
        // Studio logs a save within a moment of writing the file.
        let saved = written.is_some_and(|written| saves.iter().any(|save| save.abs_diff(written) <= 1));
        if saved && is_recovery(&entry.file_name().to_string_lossy(), file) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// When the Studio whose log this is saved a recovery file, in seconds since 1970. None when the log
/// is not of process `pid`.
#[cfg(windows)]
fn autosaves(log: &str, pid: u32) -> Option<Vec<u64>> {
    if !log.contains(&format!("UIThreadNotifier for process '{pid}'")) {
        return None;
    }
    let saves = log.lines().filter(|line| line.contains("[FLog::DataModelAutoSaver] Auto-saving finished"));
    Some(saves.filter_map(|line| hangar_core::parse_time(line.split(',').next()?)).collect())
}

/// Off Windows, where Studio keeps them is not known, nor is `started`.
#[cfg(not(windows))]
pub fn drop_recovery(_pid: u32, _file: &str, _started: std::time::SystemTime) {}

/// How long ending a Studio waits for it to finish signing in (see `settle_sign_in`), and then for
/// it to store what it got; how young a Studio may be and not have logged its sign-in yet.
#[cfg(windows)]
const SIGN_IN_WAIT: std::time::Duration = std::time::Duration::from_secs(15);
#[cfg(windows)]
const SIGN_IN_SETTLE: std::time::Duration = std::time::Duration::from_millis(1500);
#[cfg(windows)]
const SIGN_IN_YOUNG: std::time::Duration = std::time::Duration::from_secs(5);

/// Wait, up to SIGN_IN_WAIT, until Studio process `pid` is not signing in. Roblox can replace the
/// sign-in credential every Studio on the computer shares in its answer, which Studio stores just
/// after: a Studio ended in between leaves only a revoked one, and every Studio is signed out. A
/// Studio signs in within its first seconds, so this waits only on one just opened. Its log says.
#[cfg(windows)]
pub fn settle_sign_in(pid: u32) {
    let Some(started) = started(pid) else { return };
    let until = std::time::Instant::now() + SIGN_IN_WAIT;
    loop {
        let state = sign_in_of(pid, started);
        let young = started.elapsed().is_ok_and(|age| age < SIGN_IN_YOUNG);
        match state {
            Some(SignIn::Ended(at)) => {
                let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
                if now.as_secs().saturating_sub(at) < 2 {
                    std::thread::sleep(SIGN_IN_SETTLE);
                }
                return;
            }
            None if !young => return,
            _ if std::time::Instant::now() >= until => return,
            _ => std::thread::sleep(std::time::Duration::from_millis(250)),
        }
    }
}

/// Off Windows, where Studio's logs are not read, nothing to wait for.
#[cfg(not(windows))]
pub fn settle_sign_in(_pid: u32) {}

/// Wait until Studio process `pid`, just opened, begins to sign in, or ends. Two Studios signing in at
/// once each have Roblox replace the credential they share (see `settle_sign_in`): the one left with
/// the older is refused, and signs out. Signing in takes a second and the next Studio needs several to
/// get there, so it may open as this one begins.
#[cfg(windows)]
fn await_sign_in(pid: u32) {
    while let Some(started) = started(pid) {
        let late = started.elapsed().is_ok_and(|age| age >= SIGN_IN_WAIT);
        if late || sign_in_of(pid, started).is_some() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
}

/// Where the latest sign-in of Studio process `pid`, which started at `started`, stands, by its log.
#[cfg(windows)]
fn sign_in_of(pid: u32, started: std::time::SystemTime) -> Option<SignIn> {
    let mine = format!("UIThreadNotifier for process '{pid}'");
    let mut logs = studio_logs(started, started + LOG_DELAY).filter_map(|log| read_log(&log));
    sign_in(&logs.find(|log| log.contains(&mine))?)
}

/// Where a Studio's latest sign-in stands: under way, or ended at that second since 1970.
#[cfg(windows)]
#[derive(Debug, PartialEq, Eq)]
enum SignIn {
    Running,
    Ended(u64),
}

/// The latest sign-in a Studio log shows, if any.
#[cfg(windows)]
fn sign_in(log: &str) -> Option<SignIn> {
    let mut state = None;
    for line in log.lines().filter(|line| line.contains("[FLog::StudioKeyEvents] login")) {
        if line.contains("[start]") {
            state = Some(SignIn::Running);
        } else if line.contains("[end]") {
            let at = hangar_core::parse_time(line.split(',').next().unwrap_or_default());
            state = Some(SignIn::Ended(at.unwrap_or(0)));
        }
    }
    state
}

#[cfg(not(windows))]
pub fn started(_pid: u32) -> Option<std::time::SystemTime> {
    None
}

/// Whether `name` is a recovery file of the place file called `file`. Studio names it by what comes
/// before the first dot: `Lobby_AutoRecovery_0.rbxl` for `Lobby.v2.rbxlx`.
#[cfg(windows)]
fn is_recovery(name: &str, file: &str) -> bool {
    let place = file.split('.').next().unwrap_or(file);
    let number = name.strip_prefix(place).and_then(|rest| rest.strip_prefix("_AutoRecovery_")?.strip_suffix(".rbxl"));
    number.is_some_and(|number| number.parse::<u32>().is_ok())
}

/// How a Studio opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Opening {
    Shown,
    /// With no window (and muted, on Windows); its splash and startup dialogs are hidden too.
    Hidden,
    /// Hidden where nothing can show it, so `unseen`, and muted (see the module doc). Off Windows,
    /// as `Hidden`.
    Unseen,
}

/// Open `target`, a place file or a roblox-studio: link, in Studio. The answer is the process it
/// started, when it is known. One opened just after another waits for that one's sign-in to begin.
pub fn open(target: &str, opening: Opening) -> io::Result<Option<u32>> {
    static LAST: std::sync::Mutex<Option<u32>> = std::sync::Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(|p| p.into_inner());
    #[cfg(windows)]
    if let Some(pid) = last.take() {
        await_sign_in(pid);
    }
    *last = start(target, opening)?;
    Ok(*last)
}

fn start(target: &str, opening: Opening) -> io::Result<Option<u32>> {
    #[cfg(windows)]
    if opening == Opening::Unseen {
        let pid = platform::launch_unseen(target)?;
        platform::watch(pid);
        return Ok(Some(pid));
    }
    let hidden = opening != Opening::Shown;
    let pid = platform::launch(target, hidden)?;
    if let Some(pid) = pid {
        follow(pid, hidden);
    }
    Ok(pid)
}

/// A Studio process standing for one `open` started, such as the real Studio its launcher started:
/// opened `hidden`, its splash and startup dialogs are hidden too (and it is muted, on Windows). One
/// its launcher started `unseen` is so as well, and has none to hide.
pub fn follow(pid: u32, hidden: bool) {
    #[cfg(windows)]
    if hidden {
        platform::hide_while_starting(pid, std::time::Instant::now() + STARTUP);
        platform::watch(pid);
    }
    #[cfg(not(windows))]
    let _ = (pid, hidden);
}

#[cfg(windows)]
pub(crate) use platform::{muted, refocus};

/// When this running process started.
#[cfg(windows)]
pub use platform::started;

/// Studio's main window, as its raw handle, which a video records (see video); None while it has none.
#[cfg(windows)]
pub(crate) fn main_window(pid: u32) -> Option<isize> {
    platform::main_window(pid).map(|window| window.0 as isize)
}

/// The place a Studio's main window names ("<place> - Roblox Studio"); None while it has none.
#[cfg(windows)]
pub(crate) fn window_place(pid: u32) -> Option<String> {
    let title = platform::title(platform::main_window(pid)?);
    title.strip_suffix(" - Roblox Studio").map(str::to_string)
}

#[cfg(not(windows))]
pub(crate) fn window_place(_pid: u32) -> Option<String> {
    None
}

/// `hidden`: whether this Studio's main window is hidden, None when it has none yet. `watch`: keep
/// the playtest Studios a hidden Studio starts hidden too, such as after Hangar restarts; repeat
/// calls do nothing. `root`: the Studio whose window decides for a process, for a multiplayer
/// playtest's server or client the hidden Studio that started it, otherwise the process itself.
/// `foreground`: whether the user is working in this Studio right now. `request_close`: ask this
/// Studio to close as its own close button (or Quit, on macOS) does, so it asks to save what is
/// unsaved first and may stay open; it exits on its own; whether it could be asked, as a Studio
/// still loading has no window yet.
pub use platform::{foreground, hidden, request_close, root, watch};

/// Hide or show this Studio's windows, with the playtest Studios it started, and mute or unmute
/// them where that is supported. Showing also brings back a dialog that waits for an answer, or
/// the windows of a Studio stuck starting. An `unseen` one stays as it is.
pub fn set_hidden(pid: u32, hide: bool) {
    match hide {
        _ if unseen(pid) => {}
        true => platform::hide_family(pid),
        false => platform::show(pid),
    }
}

/// Whether this Studio runs where nothing can show it, on Hangar's own desktop, as one opened
/// `Opening::Unseen` does on Windows. It counts as `hidden`.
pub fn unseen(pid: u32) -> bool {
    #[cfg(windows)]
    return platform::unseen(pid);
    #[cfg(not(windows))]
    {
        let _ = pid;
        false
    }
}

/// A hidden Studio at rest (see `rest`), until this is dropped.
pub struct Resting(u32);

impl Drop for Resting {
    fn drop(&mut self) {
        wake(self.0);
    }
}

/// Have a hidden Studio with nothing to do rest: it draws on, at a sliver of the processor (see the
/// module doc). None where it is not hidden or runs a playtest, and off Windows, where nothing
/// holds a process back.
pub fn rest(pid: u32) -> Option<Resting> {
    #[cfg(windows)]
    return platform::rest(pid).then(|| Resting(pid));
    #[cfg(not(windows))]
    {
        let _ = pid;
        None
    }
}

/// Let a Studio that rests run freely, as before it ends or shows; any other is as it was.
pub fn wake(pid: u32) {
    #[cfg(windows)]
    platform::wake(pid);
    #[cfg(not(windows))]
    let _ = pid;
}

/// Memory in bytes this Studio uses, with its playtest Studios; None where it cannot be read (off
/// Windows). Read on demand only, never polled.
pub fn memory(pid: u32) -> Option<u64> {
    #[cfg(windows)]
    return platform::memory(pid);
    #[cfg(not(windows))]
    {
        let _ = pid;
        None
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn a_studio_opened_unseen_is_found_but_never_shown() {
        let pid = std::process::id();
        platform::with_window("Lobby - Roblox Studio", true, |_| {
            assert_eq!(hidden(pid), Some(true), "its window shows, but where nobody sees it");
            assert!(unseen(pid));
            assert_eq!(window_place(pid).as_deref(), Some("Lobby"));
            set_hidden(pid, false);
            assert_eq!(hidden(pid), Some(true), "nothing can show it");
        });
        assert!(!unseen(pid));
    }

    #[test]
    fn a_hidden_studio_comes_back_whole() {
        use windows::Win32::UI::WindowsAndMessaging::{IsIconic, IsWindowVisible, SW_MINIMIZE, ShowWindow};
        let pid = std::process::id();
        platform::with_window("Lobby - Roblox Studio", false, |window| {
            // SAFETY: plain calls on a window that lives until this returns, here and below.
            let visible = || unsafe { IsWindowVisible(window) }.as_bool();
            let minimized = || unsafe { IsIconic(window) }.as_bool();
            platform::hide(pid, true);
            assert!(!visible());
            platform::show(pid);
            assert!(visible());
            let _ = unsafe { ShowWindow(window, SW_MINIMIZE) };
            platform::hide(pid, true);
            platform::show(pid);
            assert!(visible() && !minimized(), "not as a taskbar button only");
            // Starting, its hides wait in its queue: the show comes after them.
            platform::hide_while_starting(pid, std::time::Instant::now() + STARTUP);
            platform::show(pid);
            std::thread::sleep(std::time::Duration::from_millis(300));
            assert!(visible(), "a show is never undone");
        });
        // A sign-in window, before there is a main one.
        platform::with_window("Sign in", false, |window| {
            // SAFETY: as above.
            let visible = || unsafe { IsWindowVisible(window) }.as_bool();
            platform::hide_while_starting(pid, std::time::Instant::now() + STARTUP);
            platform::show(pid);
            std::thread::sleep(std::time::Duration::from_millis(300));
            assert!(visible(), "nor that of a window Studio starts with");
        });
    }

    #[test]
    fn a_resting_studio_is_held_back_until_woken_even_by_a_later_hangar() {
        use std::os::windows::process::CommandExt;
        // Stands in for a hidden Studio.
        let mut ping = std::process::Command::new("ping");
        ping.args(["-n", "60", "127.0.0.1"]).stdout(std::process::Stdio::null()).creation_flags(0x0800_0000);
        let mut studio = ping.spawn().unwrap();
        let pid = studio.id();
        assert!(rest(pid).is_none(), "one Hangar does not hold");
        watch(pid);
        let resting = rest(pid).unwrap();
        assert!(platform::held_back(pid));
        drop(resting);
        assert!(!platform::held_back(pid));
        std::mem::forget(rest(pid).unwrap());
        platform::crash(pid);
        assert!(platform::held_back(pid), "nothing let it go");
        wake(pid);
        assert!(!platform::held_back(pid), "found again by the next Hangar");
        studio.kill().unwrap();
        studio.wait().unwrap();
    }

    #[test]
    fn a_refusal_is_read_from_the_studio_log_of_its_process() {
        let log = "1.2,6,Info Constructing UIThreadNotifier for process '42' with id 'Studio'\n\
                   1.3,6,Info [FLog::SystemCheck] Running instance count at launch 14\n";
        assert_eq!(refusal(log, 42), None, "a Studio that opens keeps its notifier");
        let refused = format!("{log}1.4,6,Info Destructing UIThreadNotifier for process '42'\n");
        assert_eq!(refusal(&refused, 42), Some(14));
        assert_eq!(refusal(&refused, 7), None, "another process's log");
    }

    #[test]
    fn a_sign_in_is_read_from_the_studio_log() {
        let started = "2026-12-17T06:47:43.557Z,1.5,9158,6,Info [FLog::UIThreadNotifier] Constructing UIThreadNotifier\n\
                       2026-12-17T06:47:50.193Z,8.1,9158,6,Info [FLog::StudioKeyEvents] login (automatic) [start]\n";
        assert_eq!(sign_in(started), Some(SignIn::Running));
        let ended =
            format!("{started}2026-12-17T06:47:50.841Z,8.8,9158,6,Info [FLog::StudioKeyEvents] login [end][success]\n");
        assert_eq!(sign_in(&ended), Some(SignIn::Ended(hangar_core::parse_time("2026-12-17T06:47:50.841Z").unwrap())));
        assert_eq!(sign_in("2026-12-17T06:47:52.1Z,9,1,6,Info [FLog::StudioKeyEvents] open place [start]\n"), None);
    }

    #[test]
    fn a_process_says_when_it_started() {
        let ran = started(std::process::id()).unwrap().elapsed().unwrap();
        assert!(ran < std::time::Duration::from_secs(600), "{ran:?}");
        assert_eq!(started(0), None);
    }

    #[test]
    fn only_the_recovery_files_of_that_place_are_dropped() {
        assert!(is_recovery("Lobby_AutoRecovery_0.rbxl", "Lobby.rbxl"));
        assert!(is_recovery("Lobby_AutoRecovery_12.rbxl", "Lobby.v2.rbxlx"));
        assert!(!is_recovery("Lobby 2_AutoRecovery_0.rbxl", "Lobby.rbxl"), "another place");
        assert!(!is_recovery("MyLobby_AutoRecovery_0.rbxl", "Lobby.rbxl"), "another place");
        assert!(!is_recovery("Lobby_AutoRecovery_0.rbxl.lock", "Lobby.rbxl"));
    }

    #[test]
    fn a_recovery_file_goes_only_when_the_log_of_the_ended_studio_says_it_saved_it() {
        let log = "2026-12-01T17:00:00.100Z,1.2,a,6,Info Constructing UIThreadNotifier for process '42' with id 'S'\n\
                   2026-12-01T17:05:00.904Z,300.9,a,6,Info [FLog::DataModelAutoSaver] Start auto-save\n\
                   2026-12-01T17:05:02.020Z,302.0,b,6,Info [FLog::DataModelAutoSaver] Auto-saving finished in 1116 ms\n";
        assert_eq!(autosaves(log, 7), None, "another process's log");
        let saves = autosaves(log, 42).unwrap();
        let at = hangar_core::parse_time("2026-12-01T17:05:02Z").unwrap();
        assert_eq!(saves, [at]);

        let dir = tempfile::tempdir().unwrap();
        let write = |name: &str, at: u64| {
            let file = std::fs::File::create(dir.path().join(name)).unwrap();
            file.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_millis(at * 1000 + 950)).unwrap();
        };
        write("Lobby_AutoRecovery_0.rbxl", at - 1);
        write("Lobby_AutoRecovery_1.rbxl", at + 40);
        write("Arena_AutoRecovery_0.rbxl", at - 1);
        drop_saved(dir.path(), "Lobby.preview.rbxl", &saves);
        let mut left: Vec<_> = std::fs::read_dir(dir.path()).unwrap().map(|e| e.unwrap().file_name()).collect();
        left.sort();
        assert_eq!(left, ["Arena_AutoRecovery_0.rbxl", "Lobby_AutoRecovery_1.rbxl"], "another Studio's stay");
    }
}
