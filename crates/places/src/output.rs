//! Finding the scripts a Studio Output line names, so the window can open them: an error's
//! `ServerScriptService.Shop.Buy:12: attempt to index nil`, a stack line's
//! `Script 'ServerScriptService.Shop.Buy', Line 12`, and traceback lines inside a message. Studio names
//! scripts by GetFullName, so a playtest client's copies (`Players.Alex.PlayerScripts.Foo`) are
//! looked up where they come from too.

/// A script a line names, before anyone looked for its file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mention {
    /// The bytes of the text that name it.
    pub span: (usize, usize),
    /// Studio's name for it: "ServerScriptService.Shop.Buy".
    pub full_name: String,
    pub line: u32,
}

/// Every script `text` names, in order.
pub fn mentions(text: &str) -> Vec<Mention> {
    let mut found = Vec::new();
    let mut start = 0;
    for line in text.split_inclusive('\n') {
        if let Some(mention) = stack_line(line).or_else(|| located(line)) {
            found.push(Mention { span: (start + mention.span.0, start + mention.span.1), ..mention });
        }
        start += line.len();
    }
    found
}

/// `Script 'ServerScriptService.Main', Line 12` (and ` - function name` after it).
fn stack_line(line: &str) -> Option<Mention> {
    const OPEN: &str = "Script '";
    let at = line.find(OPEN)?;
    let name_start = at + OPEN.len();
    let name_len = line[name_start..].find("', Line ")?;
    let full_name = &line[name_start..name_start + name_len];
    let digits_start = name_start + name_len + "', Line ".len();
    let (number, digits) = leading_number(&line[digits_start..])?;
    Some(Mention { span: (at, digits_start + digits), full_name: full_name.into(), line: number })
}

/// `ServerScriptService.Main:12: message` or `ServerScriptService.Main:12 function foo`, from the
/// start of the line.
fn located(line: &str) -> Option<Mention> {
    let start = line.len() - line.trim_start().len();
    let rest = &line[start..];
    let colon = rest.find(':')?;
    let full_name = &rest[..colon];
    let (number, digits) = leading_number(&rest[colon + 1..])?;
    // Studio's full names always start at a service, so they hold a dot.
    if !full_name.contains('.') || full_name.ends_with('.') {
        return None;
    }
    Some(Mention { span: (start, start + colon + 1 + digits), full_name: full_name.into(), line: number })
}

/// The number `text` starts with and how many digits it took.
fn leading_number(text: &str) -> Option<(u32, usize)> {
    let digits = text.bytes().take_while(u8::is_ascii_digit).count();
    Some((text[..digits].parse().ok()?, digits))
}

/// Where to look for a script Studio names `full_name`: there, and for the copies a playtest makes
/// for each player, the container they come from.
pub fn candidates(full_name: &str) -> Vec<String> {
    let mut out = vec![full_name.to_string()];
    let mut parts = full_name.splitn(4, '.');
    match (parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some("Players"), Some(_), Some(container), Some(rest)) => {
            let from = match container {
                "PlayerScripts" => Some("StarterPlayer.StarterPlayerScripts"),
                "PlayerGui" => Some("StarterGui"),
                "Backpack" => Some("StarterPack"),
                _ => None,
            };
            out.extend(from.map(|from| format!("{from}.{rest}")));
        }
        // A character's scripts come from StarterCharacterScripts.
        (Some("Workspace"), Some(_), Some(first), rest) => {
            let rest = rest.map_or(first.to_string(), |rest| format!("{first}.{rest}"));
            out.push(format!("StarterPlayer.StarterCharacterScripts.{rest}"));
        }
        _ => {}
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn named(text: &str) -> Vec<(&str, String, u32)> {
        mentions(text).into_iter().map(|m| (&text[m.span.0..m.span.1], m.full_name, m.line)).collect()
    }

    #[test]
    fn errors_stack_lines_and_tracebacks_name_their_scripts() {
        assert_eq!(
            named("ServerScriptService.Shop.Buy:12: attempt to index nil with 'Coins'"),
            [("ServerScriptService.Shop.Buy:12", "ServerScriptService.Shop.Buy".into(), 12)]
        );
        assert_eq!(
            named("Script 'ServerScriptService.Shop Items.Buy', Line 7 - function give"),
            [("Script 'ServerScriptService.Shop Items.Buy', Line 7", "ServerScriptService.Shop Items.Buy".into(), 7)]
        );
        let traceback = "boom\nReplicatedStorage.Util:3 function f\n  ReplicatedStorage.Main:9\n";
        let found = named(traceback);
        assert_eq!(found[0], ("ReplicatedStorage.Util:3", "ReplicatedStorage.Util".into(), 3));
        assert_eq!(found[1], ("ReplicatedStorage.Main:9", "ReplicatedStorage.Main".into(), 9));
    }

    #[test]
    fn plain_prints_name_nothing() {
        for text in ["Coins: 12", "Stack Begin", "time 12:30", "Players.Alex:", "Lobby.:4: x"] {
            assert_eq!(mentions(text), [], "{text}");
        }
    }

    #[test]
    fn a_players_copies_are_looked_up_where_they_come_from() {
        assert_eq!(
            candidates("Players.Alex.PlayerScripts.Input.Keys"),
            ["Players.Alex.PlayerScripts.Input.Keys", "StarterPlayer.StarterPlayerScripts.Input.Keys"]
        );
        assert_eq!(candidates("Players.Alex.PlayerGui.Shop.Open")[1], "StarterGui.Shop.Open");
        assert_eq!(candidates("Workspace.Alex.Health")[1], "StarterPlayer.StarterCharacterScripts.Health");
        assert_eq!(candidates("ServerScriptService.Main"), ["ServerScriptService.Main"]);
    }
}
