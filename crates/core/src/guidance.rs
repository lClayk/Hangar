//! The guidance agents read when they connect: fixed blocks of advice around the facts Hangar
//! generates (the game, its places, experiences and rules). Users may rewrite any block in
//! Settings > Advanced; a rewrite remembers Hangar's text it started from, so when a later Hangar
//! changes that text the user is asked instead of the change being lost or silently applied.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// One block of guidance, and when agents get it.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Block {
    /// What Hangar does and its tools, for agents connected to the app.
    Hangar,
    /// Working in a connected Studio, for agents of the app whose folder is in no game.
    NoGame,
    /// How the Studio tools work, for every agent.
    Studio,
    /// Two-way Hangar Sync, for games with a place it syncs.
    Sync,
    /// One-way Rojo sync, for games with a Rojo place.
    Rojo,
    /// Try on test before live, for games with both experiences.
    TestFirst,
}

impl Block {
    pub const ALL: [Block; 6] =
        [Block::Hangar, Block::NoGame, Block::Studio, Block::Sync, Block::Rojo, Block::TestFirst];

    pub fn label(self) -> &'static str {
        match self {
            Block::Hangar => "Hangar and its tools",
            Block::NoGame => "Outside a game",
            Block::Studio => "Studio tools",
            Block::Sync => "Hangar Sync",
            Block::Rojo => "Rojo places",
            Block::TestFirst => "Test first",
        }
    }

    /// Which agents read it.
    pub fn when(self) -> &'static str {
        match self {
            Block::Hangar => "Every agent connected to Hangar in a game's folder.",
            Block::NoGame => "Agents connected to Hangar in a folder of no game.",
            Block::Studio => "Every agent, wherever it connects.",
            Block::Sync => "Agents on a game with a place Hangar syncs.",
            Block::Rojo => "Agents on a game with a Rojo place.",
            Block::TestFirst => "Agents on a game with both a live and a test experience.",
        }
    }

    /// Hangar's own text.
    pub fn default_text(self) -> &'static str {
        match self {
            Block::Hangar => HANGAR,
            Block::NoGame => NO_GAME,
            Block::Studio => STUDIO,
            Block::Sync => SYNC,
            Block::Rojo => ROJO,
            Block::TestFirst => TEST_FIRST,
        }
    }
}

/// A block the user rewrote, with Hangar's text it was rewritten from.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Custom {
    pub text: String,
    pub base: String,
}

impl Custom {
    /// Whether Hangar's text for `block` changed since the user rewrote it, so they should pick.
    pub fn outdated(&self, block: Block) -> bool {
        self.base != block.default_text()
    }
}

/// The blocks the user rewrote. Blocks left out read Hangar's text.
pub type Guidance = BTreeMap<Block, Custom>;

/// What agents read for `block`: the user's text, else Hangar's.
pub fn text(guidance: &Guidance, block: Block) -> &str {
    guidance.get(&block).map_or(block.default_text(), |custom| &custom.text)
}

/// `guidance` after the user's text for `block` became `text`: Hangar's own text drops the
/// rewrite; otherwise it keeps the base it had, or takes Hangar's current text as its base.
pub fn rewrite(guidance: &mut Guidance, block: Block, text: &str) {
    let text = text.trim();
    if text == block.default_text() {
        guidance.remove(&block);
        return;
    }
    let base = guidance.get(&block).map_or_else(|| block.default_text().to_string(), |c| c.base.clone());
    guidance.insert(block, Custom { text: text.to_string(), base });
}

const HANGAR: &str = "Hangar runs this Roblox game for the user and shows them what you do here.
- Name your work: task title (and goal) when you start on the game, task outcome with a summary when you finish. \
Work that never touches the game needs no task.
- lane open gives you a Studio for a place, where the Studio tools work. In the game folder itself that is the \
place's own Studio, the user's; elsewhere it is your lane, a Studio synced from your working copy, shared with \
sessions in the same copy (separate true: one of your own). Edit the files in the folder the reply names.
- Studios are what this computer runs out of: each takes 3 to 5 GB of memory, and every client of a multiplayer \
playtest is one more. Share a lane; pass separate only to playtest while another agent playtests the same files. Open \
it hidden unless the user wants to watch. Close it before long work that needs no Studio, such as waiting on CI: \
opening it again builds it from the files.
- A lane's Studio holds only what the files hold: a map, UI or assets kept only in the published place are missing \
unless places says its lanes start from the published place. DataStores and other services that need a published \
place fail in a lane's playtests.
- Keep your work in files. Closing a lane saves instances no file holds to .hangar/unsaved, and a lane will not close \
while an edit lives only in Studio.
- Subagents sharing your connection share your lane, unless each passes its own owner on every lane and Studio call.
- For anything else, open Studio with places open: a published place, a local file or a temporary baseplate. \
Launch Studio yourself only if the user asks: Hangar cannot close a window it did not open.
- A file or baseplate preview does not sync, and you have one at a time: pick its number with lane open, and lane \
close it when done.
- setup checks the install when Studio cannot reach Hangar.
- app shows and changes Hangar itself: its settings, and this game's rules, page and places' sync. Use it when the \
user asks for a change there, instead of telling them where to click.
- cloud runs Open Cloud actions under the rules below; docs cloud explains each. Hangar holds the keys: never ask \
for one.
- skill reads the game's skills; read the ones that fit your work.";

const NO_GAME: &str = "Your folder is in no game in Hangar.
- To work on a game, pass game (a name places lists) to lane open, task or places open. You then work as if from \
that game's folder: relative file paths start there. With one game in Hangar, calls use it unnamed. You work in one \
game at a time; switching needs your lanes closed.
- places add_game adds a Roblox project Hangar lacks as a game, by its folder. Do that yourself, also for a project \
you just made; never ask the user to.
- Without a game, the Studio tools use a Studio connected to Hangar. With several, pick one with lane open: studio \
takes its number, place its name or place ID. Your changes live in that place: lane save saves it.
- Working in a Studio of a game in Hangar joins you to that game, so the user sees your work there and can revert it.
- Subagents sharing your connection work where you do; each passes its own owner on lane and Studio calls.
- Open Studio with places open: a published place, a local file (file=Lobby.rbxl) or a temporary baseplate \
(baseplate=true). Launch Studio yourself only if the user asks: Hangar cannot close a window it did not open.
- A file or baseplate preview does not sync, and you have one at a time: pick its number with lane open, and lane \
close it when done.";

const STUDIO: &str = "Studio tools:
- tree, search and inspect look; instance and script change; run_luau does anything else. Batch changes with \
instance ops, or create with children.
- Paths start at the DataModel: Workspace/Map/Door (Workspace.Map.Door works too). Escape a / or \\ in a name with \\: \
HP\\/MP. Siblings sharing a name are Door[1], Door[2].
- Values inspect shows go back into instance set as they are.
- In Edit mode every call first waits until Studio has your latest file edits. While sync is stuck, changes are \
refused and other calls run with a note saying so.
- playtest run plays, runs your code in the server and clients, stops, and returns the Output, all in one call. Use \
start only to work in the game over several calls, and stop it when you are done: a playtest left running keeps \
Studio busy. While a playtest runs (yours or the user's), pass context server or client (player picks whose) to work there; changes \
there end with the playtest. Changes in edit stay in the place, so fix a bug without stopping the playtest.
- studio_output returns the lines since your last read; level error returns only errors. Lines start with [edit], \
[server] or [client], and (x5) is one line 5 times in a row.
- render shows the viewport, render seconds shows motion as a storyboard, and profile microprofiler shows what slow \
frames spend their time on.";

const SYNC: &str = "Hangar Sync keeps files and Studio in step both ways.
- Edit the project's files; each save reaches Studio. tree, search and inspect name the file behind each instance.
- Your Studio changes to synced instances (instance, script, run_luau) are written to their files, and the reply \
names them. Read a file again before you edit it after that.
- A new instance under one marked $ignoreUnknownInstances stays in Studio only. In a roblox-ts game, edit the .ts \
sources: compiled output is never written.
- Where Studio and the files disagree, sync status lists the divergences, and Studio's edits there wait until sync \
resolve settles them.
- File edits keep reaching Studio while a playtest runs. The running game keeps its own copy unless sync status \
shows playtest sync on; then they reach its server too, though running scripts keep their old code.
- A Studio on a place that servePlaceIds or blockedPlaceIds refuses gets the tools but no sync.";

const ROJO: &str =
    "Rojo places sync files into Studio one way: a change made in Studio reaches the files only with sync rojo pull.";

const TEST_FIRST: &str = "Try changes on test first; take them to live once they work there, or when the user asks.";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_rewrite_keeps_its_base_until_hangar_changes_and_resets_to_hangars_text() {
        let mut guidance = Guidance::new();
        rewrite(&mut guidance, Block::Rojo, "  Pull after Studio edits.  ");
        let custom = &guidance[&Block::Rojo];
        assert_eq!((custom.text.as_str(), custom.base.as_str()), ("Pull after Studio edits.", ROJO));
        assert!(!custom.outdated(Block::Rojo));
        assert_eq!(text(&guidance, Block::Rojo), "Pull after Studio edits.");
        assert_eq!(text(&guidance, Block::Studio), STUDIO);

        // Hangar's text moved on: the rewrite is outdated, and editing it again keeps the old base.
        guidance.get_mut(&Block::Rojo).unwrap().base = "Older text".into();
        assert!(guidance[&Block::Rojo].outdated(Block::Rojo));
        rewrite(&mut guidance, Block::Rojo, "Pull often.");
        assert_eq!(guidance[&Block::Rojo].base, "Older text");

        rewrite(&mut guidance, Block::Rojo, ROJO);
        assert!(guidance.is_empty(), "Hangar's own text is no rewrite");
    }

    #[test]
    fn rewrites_save_by_block_name() {
        let mut guidance = Guidance::new();
        rewrite(&mut guidance, Block::TestFirst, "Live only when asked.");
        let json = serde_json::to_value(&guidance).unwrap();
        assert_eq!(json["test_first"]["text"], "Live only when asked.");
        assert_eq!(serde_json::from_value::<Guidance>(json).unwrap(), guidance);
    }
}
