//! macOS: starting at sign-in through a LaunchAgent in ~/Library/LaunchAgents, which launchd runs
//! once when the user logs in. Its whole plist is the entry `startup` compares. Ported from Rojo
//! Manager.

use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};

use super::BACKGROUND;

const LABEL: &str = "com.lclayk.hangar";

/// The agent's file; None when this profile cannot start at sign-in (an isolated profile).
pub fn target() -> Option<PathBuf> {
    if std::env::var_os("HANGAR_DATA_DIR").is_some_and(|dir| !dir.is_empty()) {
        return None;
    }
    Some(std::env::home_dir()?.join("Library/LaunchAgents").join(format!("{LABEL}.plist")))
}

/// The agent that starts `exe` with --background.
pub fn command(exe: &Path) -> OsString {
    let escape = |text: &str| text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    let exe = escape(&exe.to_string_lossy());
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key><string>{LABEL}</string>
    <key>ProgramArguments</key><array><string>{exe}</string><string>{BACKGROUND}</string></array>
    <key>RunAtLoad</key><true/>
    <key>ProcessType</key><string>Interactive</string>
</dict>
</plist>
"#
    )
    .into()
}

pub fn read(agent: &Path) -> Option<OsString> {
    std::fs::read_to_string(agent).ok().map(OsString::from)
}

/// Writes the agent, or removes it when None.
pub fn write(agent: &Path, plist: Option<&OsStr>) -> io::Result<()> {
    match plist {
        Some(plist) => {
            if let Some(folder) = agent.parent() {
                std::fs::create_dir_all(folder)?;
            }
            std::fs::write(agent, plist.as_encoded_bytes())
        }
        None => match std::fs::remove_file(agent) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_agent_runs_the_executable_in_the_background_and_round_trips() {
        let text = command(Path::new("/Applications/Tools & Co/Hangar.app/Contents/MacOS/Hangar"));
        let wanted = "<array><string>/Applications/Tools &amp; Co/Hangar.app/Contents/MacOS/Hangar</string>\
                      <string>--background</string></array>";
        assert!(text.to_string_lossy().contains(wanted));
        // A scratch folder, so the real LaunchAgents folder is never touched.
        let folder = tempfile::tempdir().unwrap();
        let agent = folder.path().join("LaunchAgents").join("test.plist");
        write(&agent, Some(&text)).unwrap();
        assert_eq!(read(&agent), Some(text));
        write(&agent, None).unwrap();
        assert_eq!(read(&agent), None);
        write(&agent, None).unwrap(); // already off
    }
}
