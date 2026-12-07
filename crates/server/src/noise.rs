//! Output lines other Studio plugins print. Each lane's Studio loads the user's installed plugins,
//! so their errors would repeat in every read. Hangar marks them as they arrive
//! (`OutputLine::plugin`), and Hangar MCP leaves them out unless asked.

use crate::plugin::BRIDGE_PLUGIN;

/// For each of a batch of Output lines, oldest first, whether a plugin other than Hangar's bridge
/// printed it, as far as its text tells: a line that starts in a plugin's script
/// (`cloud_123.Tool.Main:4: ...`), HttpService refusing a plugin by its id, and an error whose stack
/// (Stack Begin to Stack End, right after it) starts in a plugin's script, with that stack.
pub fn other_plugins(texts: &[&str]) -> Vec<bool> {
    let bodies: Vec<&str> = texts.iter().map(|text| body(text)).collect();
    let mut marks = vec![false; bodies.len()];
    let mut at = 0;
    while at < bodies.len() {
        let end = match bodies[at] {
            "Stack Begin" => bodies[at..].iter().position(|text| *text == "Stack End").map(|offset| at + offset),
            _ => None,
        };
        if let Some(end) = end {
            let first = bodies[at + 1..end].first().map(|frame| frame.strip_prefix("Script '").unwrap_or(*frame));
            if first.is_some_and(in_plugin) {
                marks[at.saturating_sub(1)..=end].fill(true);
            }
            at = end + 1;
            continue;
        }
        marks[at] = in_plugin(bodies[at]) || refused(bodies[at]);
        at += 1;
    }
    marks
}

/// `text` without the `[Player1] ` a playtest client's lines start with.
fn body(text: &str) -> &str {
    text.strip_prefix('[').and_then(|rest| rest.split_once("] ")).map_or(text, |(_, body)| body)
}

/// Whether `text` starts with the name of another plugin's script: `cloud_<id>.` for one installed
/// from the Creator Store, `user_<file>.` for a local file.
fn in_plugin(text: &str) -> bool {
    if let Some(rest) = text.strip_prefix("cloud_") {
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        return digits > 0 && rest[digits..].starts_with('.');
    }
    let script = text.strip_prefix("user_").and_then(|rest| rest.split([' ', ':', '\'']).next()).unwrap_or_default();
    !script.starts_with(BRIDGE_PLUGIN) && [".rbxm", ".lua"].iter().any(|ext| script.contains(ext))
}

/// HttpService's "HttpService permission denied on domain ... for plugin 123." A Creator Store
/// plugin has an id; Hangar's bridge, a local file, has none.
fn refused(text: &str) -> bool {
    let id = text.strip_prefix("HttpService").and_then(|rest| rest.rsplit_once(" for plugin "));
    id.is_some_and(|(_, id)| {
        let id = id.trim_end_matches('.');
        !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marks_what_other_plugins_print_and_keeps_the_bridge_and_the_game() {
        let lines = [
            "HttpService permission denied on domain example.com for plugin 10366079803.",
            "The current thread cannot read 'Plugin' (lacking capability RobloxScript)",
            "Stack Begin",
            "Script 'cloud_6514761722.Tools.Main', Line 46",
            "Stack End",
            "cloud_6514761722.Tools.Main:12: attempt to index nil",
            "[Player1] user_Helper.rbxmx.Helper.Main:3: oops",
            "user_HangarBridge.rbxm.HangarBridge.Tools:9: a bridge error",
            "ServerScriptService.Shop:12: attempt to index nil",
            "Stack Begin",
            "Script 'ServerScriptService.Shop', Line 12",
            "Script 'cloud_6514761722.Tools.Main', Line 5",
            "Stack End",
            "[Data] user_ saved",
            "Stack Begin",
        ];
        let marked = [true, true, true, true, true, true, true, false, false, false, false, false, false, false, false];
        assert_eq!(other_plugins(&lines), marked);
    }
}
