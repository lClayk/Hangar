//! Running other tools' command lines: finding one on PATH and running it without a console
//! window, with a time limit. The editor links, the GitHub CLI and Connect an agent use it.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// `name` on PATH as the system runs it: name.exe, name.cmd or name.bat on Windows, name itself on
/// macOS. Also looks where CLI installers put their commands (`~/.local/bin`, npm's global folder),
/// since Hangar's PATH was inherited before a CLI installed since put them on the user's.
pub fn on_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).map(PathBuf::from);
    let npm = std::env::var_os("APPDATA").map(|appdata| PathBuf::from(appdata).join("npm"));
    let installers = [home.map(|home| home.join(".local").join("bin")), npm].into_iter().flatten();
    let files: Vec<String> = match cfg!(windows) {
        true => ["exe", "cmd", "bat"].iter().map(|ext| format!("{name}.{ext}")).collect(),
        false => vec![name.to_string()],
    };
    let mut dirs = std::env::split_paths(&path).chain(installers);
    dirs.find_map(|dir| files.iter().map(|file| dir.join(file)).find(|file| file.is_file()))
}

/// Opens Terminal running `body` as the shell script `script`, for the user to follow and finish
/// there; the script is written and made executable first. Returns once Terminal is asked.
#[cfg(target_os = "macos")]
pub fn terminal(script: &Path, body: &str) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::write(script, body)?;
    std::fs::set_permissions(script, std::fs::Permissions::from_mode(0o755))?;
    let mut open = hidden(Command::new("open").arg("-a").arg("Terminal").arg(script)).spawn()?;
    std::thread::spawn(move || open.wait());
    Ok(())
}

/// `text` as one shell word, in single quotes.
#[cfg(target_os = "macos")]
pub fn quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

/// What a finished command printed.
pub struct Output {
    pub ok: bool,
    pub stdout: String,
    pub stderr: String,
}

impl Output {
    /// The first line that says something, for showing a failure in one line.
    pub fn message(&self) -> String {
        [&self.stderr, &self.stdout]
            .iter()
            .flat_map(|text| text.lines())
            .map(str::trim)
            .find(|line| !line.is_empty())
            .unwrap_or("It failed without saying why")
            .to_string()
    }
}

/// Keeps a command from flashing a console window (a .cmd launcher would), and from inheriting
/// this process's standard handles: the window's are its pipes to the host.
pub fn hidden(command: &mut Command) -> &mut Command {
    command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

/// Runs `program` with `args` without a console window and waits up to `limit`; a command still
/// running then is stopped and counts as failed. Blocks, so callers run it off the UI thread.
pub fn run(program: &Path, args: &[&str], limit: Duration) -> Result<Output, String> {
    run_in(program, args, limit, None)
}

/// `run`, in folder `dir` when given: a tool Rokit pins per project answers for that project there.
pub fn run_in(program: &Path, args: &[&str], limit: Duration, dir: Option<&Path>) -> Result<Output, String> {
    let name = program.file_stem().and_then(|s| s.to_str()).unwrap_or("The command").to_string();
    let mut command = Command::new(program);
    if let Some(dir) = dir {
        command.current_dir(dir);
    }
    let mut child = hidden(command.args(args))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("Could not run {name}: {error}"))?;
    let read = |pipe: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            if let Some(mut pipe) = pipe {
                let _ = pipe.read_to_end(&mut bytes);
            }
            String::from_utf8_lossy(&bytes).into_owned()
        })
    };
    let stdout = read(child.stdout.take().map(|p| Box::new(p) as Box<dyn Read + Send>));
    let stderr = read(child.stderr.take().map(|p| Box::new(p) as Box<dyn Read + Send>));
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if start.elapsed() < limit => std::thread::sleep(Duration::from_millis(30)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{name} did not answer within {} s", limit.as_secs()));
            }
            Err(error) => return Err(format!("{name} failed: {error}")),
        }
    };
    Ok(Output {
        ok: status.success(),
        stdout: stdout.join().unwrap_or_default(),
        stderr: stderr.join().unwrap_or_default(),
    })
}
