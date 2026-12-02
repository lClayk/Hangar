//! Installing the Rojo plugin that Hangar connects by itself: the official plugin of the installed
//! Rojo's version, from Rojo's releases, changed on this PC (see `hangar_server::rojo`).

use std::path::Path;
use std::time::Duration;

use hangar_places::install;

/// Far above Rojo's plugin, about 1 MB.
const MAX_PLUGIN: u64 = 32 * 1024 * 1024;

/// Downloads and installs the plugin; answers what to show. Blocks for the download.
pub fn install(data: &Path) -> Result<String, String> {
    let plugins = install::plugins_dir().ok_or("Studio has no plugins folder here")?;
    let rojo = hangar_core::find_tool("rojo")
        .ok_or("Rojo is not installed. Install it with Rokit: rokit add --global rojo-rbx/rojo")?;
    let output = crate::cli::run(&rojo, &["--version"], Duration::from_secs(20))?;
    let version =
        version(&output.stdout).ok_or_else(|| format!("Could not read Rojo's version: {}", output.message()))?;
    let url = format!("https://github.com/rojo-rbx/rojo/releases/download/v{version}/Rojo.rbxm");
    let failed = |e: String| format!("Could not download Rojo {version}'s plugin: {e}");
    let mut response = crate::updates::agent().get(&url).call().map_err(|e| failed(e.to_string()))?;
    if response.status().as_u16() != 200 {
        return Err(failed(format!("GitHub answered {}", response.status().as_u16())));
    }
    let plugin =
        response.body_mut().with_config().limit(MAX_PLUGIN).read_to_vec().map_err(|e| failed(e.to_string()))?;
    install::install_rojo(&plugins, data, &plugin, version)
}

/// The version in `rojo --version`'s "Rojo 7.7.1", also one like "7.7.0-rc.1".
fn version(output: &str) -> Option<&str> {
    let version = output.trim().strip_prefix("Rojo ")?;
    let plain = version.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-');
    (plain && version.starts_with(|c: char| c.is_ascii_digit())).then_some(version)
}

#[cfg(test)]
mod tests {
    use super::version;

    #[test]
    fn the_version_goes_into_a_url_only_when_it_is_one() {
        assert_eq!(version("Rojo 7.7.1\r\n"), Some("7.7.1"));
        assert_eq!(version("Rojo 7.7.0-rc.1"), Some("7.7.0-rc.1"));
        assert_eq!(version("Rojo ../../other"), None);
        assert_eq!(version("error: no such tool"), None);
    }
}
