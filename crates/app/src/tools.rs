//! Settings > Tools: the tools in Rokit's global manifest (~/.rokit/rokit.toml) as Rokit pinned
//! them, and the common Roblox tools it lacks. Installs and updates run through Rokit in a console
//! the user sees (`rojo::console`), which installs Rokit first when it is missing. A project's own
//! pins in its rokit.toml stay as they are.

use std::path::PathBuf;

/// A tool in Rokit's global manifest: its alias, and the repository and version Rokit pinned.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GlobalTool {
    pub alias: String,
    pub repository: String,
    pub version: String,
}

/// The tools Settings offers while the manifest lacks them, as Rojo Manager does: alias and
/// repository on GitHub.
const COMMON: [(&str, &str); 5] = [
    ("rojo", "rojo-rbx/rojo"),
    ("lune", "lune-org/lune"),
    ("wally", "UpliftGames/wally"),
    ("selene", "Kampfkarren/selene"),
    ("stylua", "JohnnyMorganz/StyLua"),
];

fn manifest() -> Option<PathBuf> {
    std::env::home_dir().map(|home| home.join(".rokit").join("rokit.toml"))
}

/// The tools in Rokit's global manifest; none when it is missing or unreadable. Read when Settings
/// shows them, never polled.
pub fn global_tools() -> Vec<GlobalTool> {
    let text = manifest().and_then(|path| std::fs::read_to_string(path).ok());
    text.map(|text| parse(&text)).unwrap_or_default()
}

/// The `[tools]` of a Rokit manifest, each `alias = "owner/repo@version"`. Entries that are not
/// plain names go, since their words go into a console's command line.
fn parse(text: &str) -> Vec<GlobalTool> {
    let Ok(manifest) = text.parse::<toml::Table>() else { return Vec::new() };
    let Some(tools) = manifest.get("tools").and_then(toml::Value::as_table) else { return Vec::new() };
    let tool = |(alias, spec): (&String, &toml::Value)| {
        let (repository, version) = spec.as_str()?.split_once('@')?;
        let (owner, name) = repository.split_once('/')?;
        let found = GlobalTool { alias: alias.clone(), repository: repository.into(), version: version.into() };
        [alias.as_str(), owner, name, version].into_iter().all(plain).then_some(found)
    };
    tools.iter().filter_map(tool).collect()
}

/// Letters, digits, `-`, `_` and `.`, and not empty.
fn plain(word: &str) -> bool {
    !word.is_empty() && word.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// The common tools `installed` lacks, as alias and repository.
pub fn missing(installed: &[GlobalTool]) -> Vec<(&'static str, &'static str)> {
    let has = |repository: &str| installed.iter().any(|t| t.repository.eq_ignore_ascii_case(repository));
    COMMON.into_iter().filter(|(_, repository)| !has(repository)).collect()
}

/// Opens a console that adds `repository`'s newest release to Rokit's global tools as `alias`.
pub fn install(alias: &str, repository: &str) -> Result<(), String> {
    crate::rojo::console(&[(None, &format!("rokit add --global {repository} {alias}"))])
}

/// Opens a console that updates `repository` in Rokit's global tools to its newest release.
pub fn update(repository: &str) -> Result<(), String> {
    crate::rojo::console(&[(None, &format!("rokit update --global {repository}"))])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_manifest_gives_plain_tools_and_the_common_ones_it_lacks() {
        let text = "[tools]\nrojo = \"rojo-rbx/rojo@7.4.4\"\nodd = \"a/b@1 & calc\"\nbare = \"lune-org/lune\"\n";
        let tools = parse(text);
        let rojo = GlobalTool { alias: "rojo".into(), repository: "rojo-rbx/rojo".into(), version: "7.4.4".into() };
        assert_eq!(tools, vec![rojo]);
        let lacking: Vec<&str> = missing(&tools).into_iter().map(|(alias, _)| alias).collect();
        assert_eq!(lacking, ["lune", "wally", "selene", "stylua"]);
        assert!(parse("not toml [").is_empty());
    }
}
