//! Processes and local ports: who listens where, who owns a loopback connection, process names and
//! parents, and a job that every Rojo server runs in, so stopping it ends what it started too. On
//! Windows the job is kill-on-close, so none outlives Hangar; on macOS (procs_macos.rs) it is a
//! process group.

use std::process::Command;

/// Hides the console window a GUI process would otherwise flash when it starts a console program.
#[cfg(windows)]
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Run a console program without a console window.
pub fn no_window(command: &mut Command) {
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(command, CREATE_NO_WINDOW);
    #[cfg(not(windows))]
    let _ = command;
}

#[cfg(windows)]
pub use platform::{
    Job, children, clients_of, connection_owner, each_process, end_studios, listeners, parent_process, process_name,
    studio_pids, wait_exit,
};

#[cfg(target_os = "macos")]
#[path = "procs_macos.rs"]
mod platform;
#[cfg(target_os = "macos")]
pub use platform::{
    Job, clients_of, connection_owner, end_studios, listeners, parent_process, pids, process_name, wait_exit,
};

/// The running processes `pid` started, even after it exited.
#[cfg(target_os = "macos")]
pub fn children(pid: u32) -> Vec<u32> {
    pids().unwrap_or_default().into_iter().filter(|child| parent_process(*child) == Some(pid)).collect()
}

/// Whether `pid` is a running Roblox Studio.
pub fn is_studio(pid: u32) -> bool {
    process_name(pid).is_some_and(|name| studio_name(&name))
}

/// Whether an executable file name is Roblox Studio's.
fn studio_name(name: &str) -> bool {
    name.to_lowercase().starts_with("robloxstudio")
}

/// The running Roblox Studios, in any session of this user.
#[cfg(target_os = "macos")]
pub fn studio_pids() -> Vec<u32> {
    pids().unwrap_or_default().into_iter().filter(|pid| is_studio(*pid)).collect()
}

#[cfg(windows)]
mod platform {
    use super::CREATE_NO_WINDOW;
    use std::collections::HashMap;
    use std::io;
    use std::os::windows::io::AsRawHandle;
    use std::path::Path;
    use std::process::{Child, Command};
    use std::time::{Duration, Instant};

    use windows::Win32::Foundation::{
        CloseHandle, ERROR_INSUFFICIENT_BUFFER, HANDLE, NO_ERROR, WAIT_ABANDONED, WAIT_OBJECT_0,
    };
    use windows::Win32::NetworkManagement::IpHelper::{
        GetExtendedTcpTable, TCP_TABLE_CLASS, TCP_TABLE_OWNER_PID_CONNECTIONS, TCP_TABLE_OWNER_PID_LISTENER,
    };
    use windows::Win32::Networking::WinSock::{ADDRESS_FAMILY, AF_INET, AF_INET6};
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
        TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
    };
    use windows::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_BASIC_LIMIT_INFORMATION, JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject, TerminateJobObject,
    };
    use windows::Win32::System::Threading::{
        CREATE_SUSPENDED, CreateMutexW, GetExitCodeProcess, INFINITE, OpenProcess, OpenThread, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, QueryFullProcessImageNameW,
        ReleaseMutex, ResumeThread, THREAD_SUSPEND_RESUME, TerminateProcess, WaitForSingleObject,
    };
    use windows::core::{HSTRING, PWSTR};

    /// One row of a TCP table. Ports are in host byte order.
    struct Row {
        local: u16,
        remote: u16,
        pid: u32,
    }

    /// Every row of one TCP table and address family.
    fn table(family: ADDRESS_FAMILY, class: TCP_TABLE_CLASS) -> io::Result<Vec<Row>> {
        // u32 words keep the buffer aligned for the table, whose fields are all whole words.
        let mut buffer: Vec<u32> = Vec::new();
        let mut size = 0u32;
        // The table can grow between the size query and the read, hence the retries.
        for _ in 0..5 {
            let pointer = (!buffer.is_empty()).then(|| buffer.as_mut_ptr().cast());
            // SAFETY: `pointer` is None or points at `buffer`, which holds at least `size` bytes.
            let result = unsafe { GetExtendedTcpTable(pointer, &mut size, false, u32::from(family.0), class, 0) };
            if result == NO_ERROR.0 {
                return parse_table(&buffer, family);
            }
            if result != ERROR_INSUFFICIENT_BUFFER.0 {
                return Err(io::Error::from_raw_os_error(result as i32));
            }
            buffer.resize((size as usize).div_ceil(4), 0);
        }
        Err(io::Error::other("GetExtendedTcpTable kept growing"))
    }

    /// Read MIB_TCPTABLE_OWNER_PID (6 words a row) or MIB_TCP6TABLE_OWNER_PID (14 words a row).
    fn parse_table(words: &[u32], family: ADDRESS_FAMILY) -> io::Result<Vec<Row>> {
        let Some((&count, rows)) = words.split_first() else { return Ok(Vec::new()) };
        let width = if family == AF_INET { 6 } else { 14 };
        let rows = rows.get(..count as usize * width).ok_or_else(|| io::Error::other("Truncated TCP table"))?;
        // Ports sit in the low 16 bits of their word, in network byte order.
        let port = |word: u32| u16::from_be(word as u16);
        Ok(rows
            .chunks_exact(width)
            .map(|row| match family {
                AF_INET => Row { local: port(row[2]), remote: port(row[4]), pid: row[5] },
                _ => Row { local: port(row[5]), remote: port(row[11]), pid: row[13] },
            })
            .collect())
    }

    /// {listening port: owning pid}, IPv4 and IPv6.
    pub fn listeners() -> io::Result<HashMap<u16, u32>> {
        let mut listening = HashMap::new();
        for family in [AF_INET, AF_INET6] {
            for row in table(family, TCP_TABLE_OWNER_PID_LISTENER)? {
                listening.entry(row.local).or_insert(row.pid);
            }
        }
        Ok(listening)
    }

    /// The process at the client end of a loopback connection: the one whose socket has local port
    /// `client` and is connected to `server`. None when an IPv4 and an IPv6 connection of two
    /// processes share both ports, since either could be the one asked about.
    pub fn connection_owner(client: u16, server: u16) -> Option<u32> {
        let mut owners = [AF_INET, AF_INET6].into_iter().filter_map(|family| {
            let rows = table(family, TCP_TABLE_OWNER_PID_CONNECTIONS).ok()?;
            rows.iter().find(|row| row.local == client && row.remote == server).map(|row| row.pid)
        });
        let owner = owners.next()?;
        owners.all(|other| other == owner).then_some(owner)
    }

    /// The processes with a connection to one of `ports`, at the client end, IPv4 and IPv6.
    pub fn clients_of(ports: &[u16]) -> io::Result<Vec<u32>> {
        let mut clients = Vec::new();
        for family in [AF_INET, AF_INET6] {
            let rows = table(family, TCP_TABLE_OWNER_PID_CONNECTIONS)?;
            clients.extend(rows.iter().filter(|row| ports.contains(&row.remote)).map(|row| row.pid));
        }
        Ok(clients)
    }

    /// Executable file name of a running process, or None.
    pub fn process_name(pid: u32) -> Option<String> {
        // SAFETY: a plain Win32 call; the handle is closed below.
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
        let mut path = vec![0u16; 32768];
        let mut size = path.len() as u32;
        // SAFETY: `path` holds `size` UTF-16 units.
        let queried =
            unsafe { QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, PWSTR(path.as_mut_ptr()), &mut size) };
        close(handle);
        queried.ok()?;
        let path = String::from_utf16_lossy(&path[..size as usize]);
        Path::new(&path).file_name().map(|name| name.to_string_lossy().into_owned())
    }

    /// Walk one snapshot of the running processes until `visit` answers true.
    pub fn each_process(mut visit: impl FnMut(&PROCESSENTRY32W) -> bool) {
        // SAFETY: a snapshot read with a correctly sized entry, closed below.
        unsafe {
            let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return };
            let mut entry = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
            let mut more = Process32FirstW(snapshot, &mut entry).is_ok();
            while more && !visit(&entry) {
                more = Process32NextW(snapshot, &mut entry).is_ok();
            }
            close(snapshot);
        }
    }

    /// The running Roblox Studios, by the image names in one process snapshot.
    pub fn studio_pids() -> Vec<u32> {
        let mut found = Vec::new();
        each_process(|entry| {
            let length = entry.szExeFile.iter().position(|c| *c == 0).unwrap_or(entry.szExeFile.len());
            if super::studio_name(&String::from_utf16_lossy(&entry.szExeFile[..length])) {
                found.push(entry.th32ProcessID);
            }
            false
        });
        found
    }

    /// The process that started a running one, or None.
    pub fn parent_process(pid: u32) -> Option<u32> {
        let mut parent = None;
        each_process(|entry| {
            if entry.th32ProcessID == pid {
                parent = Some(entry.th32ParentProcessID);
            }
            parent.is_some()
        });
        parent
    }

    /// The running processes `pid` started. Windows keeps a process's parent ID after the parent
    /// exits, so this finds them even then.
    pub fn children(pid: u32) -> Vec<u32> {
        let mut children = Vec::new();
        each_process(|entry| {
            if entry.th32ParentProcessID == pid && entry.th32ProcessID != pid {
                children.push(entry.th32ProcessID);
            }
            false
        });
        children
    }

    /// Studio's locks around refreshing and storing the sign-in credential every Studio on this
    /// computer shares, in the order Studio takes them. Roblox replaces that credential on each
    /// refresh, which any Studio makes as it nears expiry (a playtest's server in its first second
    /// too), so a Studio ended mid refresh takes the only valid one with it and every Studio is signed
    /// out. Studio holds them only while it refreshes.
    const CREDENTIAL_LOCKS: [&str; 2] =
        ["www.roblox.com-RefreshingAccessTokenMutex-Studio", "www.roblox.com-oauth2RefreshToken-Studio"];
    /// How long ending Studios waits for those locks, and then for the Studios to exit.
    const CREDENTIAL_WAIT: Duration = Duration::from_secs(30);
    const EXIT_WAIT: Duration = Duration::from_secs(10);

    /// Force-end Studio `pid` and the playtest Studios in `children`, holding Studio's credential
    /// locks until they exited, so none is ended mid refresh. Ends nothing when the locks stay taken.
    /// Callers check first that these are Studios Hangar started; `pid` ending decides the answer.
    pub fn end_studios(pid: u32, children: &[u32]) -> io::Result<()> {
        let mut held = Vec::new();
        let ended = take_credential_locks(&mut held).and_then(|()| {
            let mut ending = Vec::new();
            let mut ended = Ok(());
            for each in children.iter().copied().chain([pid]) {
                // SAFETY: plain Win32 calls; each handle opened is closed below.
                let killed =
                    unsafe { OpenProcess(PROCESS_TERMINATE | PROCESS_SYNCHRONIZE, false, each) }.and_then(|handle| {
                        ending.push(handle);
                        unsafe { TerminateProcess(handle, 1) }
                    });
                if each == pid {
                    ended = killed.map_err(io::Error::from);
                }
            }
            let until = Instant::now() + EXIT_WAIT;
            for handle in ending {
                // SAFETY: a live process handle, closed right after.
                unsafe { WaitForSingleObject(handle, millis(until)) };
                close(handle);
            }
            ended
        });
        for lock in held.into_iter().rev() {
            // SAFETY: a mutex this thread holds, closed once released.
            let _ = unsafe { ReleaseMutex(lock) };
            close(lock);
        }
        ended
    }

    /// Take Studio's credential locks in order into `held`, waiting up to CREDENTIAL_WAIT in all. A
    /// lock whose holder ended without letting it go counts as taken.
    fn take_credential_locks(held: &mut Vec<HANDLE>) -> io::Result<()> {
        let until = Instant::now() + CREDENTIAL_WAIT;
        for name in CREDENTIAL_LOCKS {
            // SAFETY: opens Studio's mutex, or makes it while no Studio has; the caller closes it.
            let lock = unsafe { CreateMutexW(None, false, &HSTRING::from(name)) }?;
            // SAFETY: a live mutex handle.
            if !matches!(unsafe { WaitForSingleObject(lock, millis(until)) }, WAIT_OBJECT_0 | WAIT_ABANDONED) {
                close(lock);
                return Err(io::Error::new(io::ErrorKind::TimedOut, "a Studio kept refreshing its sign-in"));
            }
            held.push(lock);
        }
        Ok(())
    }

    /// Milliseconds left until `until`, for a wait.
    fn millis(until: Instant) -> u32 {
        u32::try_from(until.saturating_duration_since(Instant::now()).as_millis()).unwrap_or(u32::MAX - 1)
    }

    /// Block until the process exits, answering its exit code; at once with None when it cannot be
    /// opened (already gone).
    pub fn wait_exit(pid: u32) -> Option<u32> {
        // SAFETY: plain Win32 calls; `code` is a valid out pointer, and the handle is closed below.
        let access = PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION;
        let handle = unsafe { OpenProcess(access, false, pid) }.ok()?;
        unsafe { WaitForSingleObject(handle, INFINITE) };
        let mut code = 0u32;
        let read = unsafe { GetExitCodeProcess(handle, &mut code) }.is_ok();
        close(handle);
        read.then_some(code)
    }

    fn close(handle: HANDLE) {
        // SAFETY: `handle` came from a Win32 call that opened it and is not used afterwards.
        let _ = unsafe { CloseHandle(handle) };
    }

    /// A kill-on-close job holding one spawned program and everything it starts, such as the real
    /// rojo.exe behind Rokit's shim. Terminating or dropping it ends them all, so nothing is orphaned
    /// even when Hangar itself crashes.
    pub struct Job(isize);

    // SAFETY: a job handle is a kernel handle, usable from any thread.
    unsafe impl Send for Job {}
    unsafe impl Sync for Job {}

    impl Job {
        /// Spawn `command` suspended, put it in a new job, then let it run, so not even its first
        /// child can start outside the job. Hidden console. The job is None when Windows refused it;
        /// the child then runs on its own.
        pub fn spawn(command: &mut Command) -> io::Result<(Child, Option<Job>)> {
            std::os::windows::process::CommandExt::creation_flags(command, CREATE_NO_WINDOW | CREATE_SUSPENDED.0);
            let child = command.spawn()?;
            let job = Job::new().filter(|job| {
                // SAFETY: both handles are live: the job's is ours and the child's belongs to `child`.
                unsafe { AssignProcessToJobObject(HANDLE(job.0 as *mut _), HANDLE(child.as_raw_handle())) }.is_ok()
            });
            resume(child.id());
            Ok((child, job))
        }

        fn new() -> Option<Job> {
            let basic = JOBOBJECT_BASIC_LIMIT_INFORMATION {
                LimitFlags: JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
                ..Default::default()
            };
            let limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION { BasicLimitInformation: basic, ..Default::default() };
            // SAFETY: plain Win32 calls with a struct that outlives them; the handle is closed on failure.
            unsafe {
                let job = CreateJobObjectW(None, windows::core::PCWSTR::null()).ok()?;
                let info = &limits as *const _ as *const std::ffi::c_void;
                if SetInformationJobObject(job, JobObjectExtendedLimitInformation, info, size_of_val(&limits) as u32)
                    .is_err()
                {
                    close(job);
                    return None;
                }
                Some(Job(job.0 as isize))
            }
        }

        /// End every process in the job.
        pub fn terminate(&self) {
            // SAFETY: the handle is live until drop.
            let _ = unsafe { TerminateJobObject(HANDLE(self.0 as *mut _), 1) };
        }
    }

    impl Drop for Job {
        fn drop(&mut self) {
            close(HANDLE(self.0 as *mut _));
        }
    }

    /// Resume every thread of a process started suspended.
    fn resume(pid: u32) {
        // SAFETY: a snapshot read with a correctly sized entry; every handle is closed.
        unsafe {
            let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) else { return };
            let mut entry = THREADENTRY32 { dwSize: size_of::<THREADENTRY32>() as u32, ..Default::default() };
            let mut more = Thread32First(snapshot, &mut entry).is_ok();
            while more {
                if entry.th32OwnerProcessID == pid
                    && let Ok(thread) = OpenThread(THREAD_SUSPEND_RESUME, false, entry.th32ThreadID)
                {
                    ResumeThread(thread);
                    close(thread);
                }
                more = Thread32Next(snapshot, &mut entry).is_ok();
            }
            close(snapshot);
        }
    }
}
