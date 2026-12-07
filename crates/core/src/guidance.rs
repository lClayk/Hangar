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

const HANGAR: &str = "Hangar runs this Roblox game for the user (places, Studio, Open Cloud, skills) and shows \
them what you do here.
- Hangar lists you once you name a task: when you start work on the game, task title; at the end, task outcome \
with a summary. Work that never touches the game needs none.
- lane open gives you a Studio for a place, where the Studio tools work: in the game folder itself, the place's own \
Studio, the user's, opened if they have not, synced or not (file edits reach it only while its sync runs: sync start \
starts it); otherwise your lane, the place's folder in your working copy synced into a Studio of its own, shared with \
sessions in the same working copy. separate true gives you a Studio of your own; studio with a number from sync \
status puts you in another open Studio, such as a baseplate. Subagents sharing your connection share your lane unless \
each passes its own owner (a short key) on every lane and Studio call; with separate true each owner gets a Studio. \
Before a lane's Studio closes (lane close, the user, idle close, quitting), Hangar saves each instance there that no \
file holds, made with instance, run_luau or by hand, as models in .hangar/unsaved in the lane's folder, and Terrain \
as TerrainRegions when anything changed it (Luau, a plugin, a Terrain tool). Its Studio closes only when \
every edit there is accounted for: written to a file by two-way sync, saved that way, or overwritten by the files. \
Anything else keeps it open, naming the first such edit: a service property or attribute changed in Studio (set \
that value on the service in the project, $properties or $attributes, so it syncs), an edit the files do not hold \
(make it in the files; one made while two-way sync was off goes once it is on), or in a published lane an edit to \
the published place's own instances (keep it with \
instance save or a copy, File > Save to File As, never by publishing a lane's Studio; Ctrl+S saves only Hangar's \
copy, which the next lane open replaces). When Hangar cannot save or tell, the Studio stays open; lane close with \
discard true closes it anyway, losing that. A lane's journal outlives it; when it keeps a file \
two-way sync deleted, the close reply says where. A Rojo, Argon or unsynced lane closes the same way, its files read \
with that tool's rules (Rojo writes no Studio edit to files: take one there with sync rojo pull, or make it in the \
files); only one a custom command syncs closes saving nothing. \
sync status shows what synced and which files failed to load; check, listed when luau-lsp is installed, type checks them. \
A lane's Studio opens a place built from the files alone: it holds only what the files hold, so a map, UI or assets \
kept only in the published place are missing. Where places says a place's lanes start from the published place, its \
lanes open a local copy of that place instead, the files served in as Rojo does, so the rest of the place is there. \
Either way DataStores and other services that need a published place fail in a lane's playtests. \
lane save saves the place in your Studio as File > Save does, through Roblox's Studio MCP, and never publishes: a \
place from Roblox (the place's own Studio) as a new version, a place file to its file, once that Studio has your file \
edits. A lane's place is built again from the files on every open, so it has nothing to save.
- places open opens a place in a Studio the user sees, when they ask to see it, or a temporary baseplate or a place \
file to try something in. places add adds a place to the game, and places link gives a place or the game an ID it \
lacks; the user may have to approve either. setup says what is installed when Studio cannot reach Hangar, and \
installs its plugin.
- cloud runs Open Cloud actions on the game's experiences, listed below with their rules. Without env it uses test, \
or the game's only experience; changing a live-only game needs env live. While it says waiting or running, call \
wait with its approval; asking again would run it twice. publish replaces the whole place with what the files hold, \
as a lane built from the files holds it, so it takes replace true only when the files hold everything. \
Hangar holds the keys; never ask for one.
- skill reads a skill by name; read the ones that fit your work. Only the user updates skills, in Hangar.";

const NO_GAME: &str = "Your folder is in no game in Hangar. To work on a game, name it: pass game (its name; places \
lists the games and their places) on lane open, task or places open. You then work in that game as if from its \
folder: its lanes, sync, tasks and Open Cloud, and your file edits go to its folder, which the reply names; the \
files tools take are in it, and relative ones start there. With one game in Hangar, a call that needs a game gets it \
without the name. You work in one game at a time; naming another switches once your lanes are closed and no other \
call is running. Subagents sharing your connection work in the game you named with no setup: each \
passes its own owner on lane and Studio calls; one on a connection of its own names the game itself. Without a game \
you work in Studio itself with the Studio tools, in a Studio connected to Hangar. With one connected, the tools use \
it; with several, they list them and you pick one with lane open (studio takes its number, place its name or place \
ID). You stay in the Studio you work in until it closes. What you change lives in its place: lane save saves it, or \
the user saves it in Studio. In a Studio of a game in Hangar you join that game while you work there: the user sees \
what you do under it and can revert your Studio changes, and subagents sharing your connection stay in that game. \
places open opens a published place, a temporary baseplate or a place file in your folder.";

const STUDIO: &str = "Studio tools work on the connected Studio's place. Instances are named by their path from the \
DataModel, Workspace/Map/Door, as tree and search show them (Studio's dotted Workspace.Map.Door works too; a / or \\ \
in a name is escaped with \\, HP\\/MP); inspect's values go back into instance set as they are. Every Studio tool and \
run_luau in Edit mode first waits until Studio has your latest file edits; while sync cannot finish, a change is \
refused and anything else runs with a note saying so. Use tree, search and inspect to look, instance and script to \
change, run_luau for anything else. Batch changes: instance ops, create with children, set and move on paths. \
profile microprofiler shows what slow frames spend their time on; render seconds shows motion as a storyboard, \
and on Windows render video records a shown Studio's viewport to an MP4. \
playtest run plays, waits for its players to load, runs your code in the server and clients, stops, and returns the \
Output in one call; studio_output returns only lines since your last read, and with level error only errors. In \
Output, once a playtest prints, each run of lines starts with [edit], [server] or [client], and a client's lines with \
[its player's name]; (x5) is one line 5 times in a row. While a playtest runs (yours or one the user started), pass \
context server to work in its server, or context client (player picks whose) to work in a client, where render and \
input see and play as that player.";

const SYNC: &str = "Files and Studio stay in step both ways (Hangar Sync). Edit the project's files: each save \
reaches Studio. tree, search and inspect name the file each synced instance comes from. A change you make in Studio \
(instance, run_luau) to an instance synced from files is written to those files, and the reply names them; script \
edits on a synced script go to its file. A new instance under one the project marks $ignoreUnknownInstances stays \
in Studio only, as in Rojo. Read a file again before you edit it after such a change. In a roblox-ts game, what \
rbxtsc compiles names no file and is never written: edit the .ts sources. A Studio on a place the project's \
servePlaceIds or blockedPlaceIds refuses takes tools but does not sync. Where Studio and \
the files disagree (sync status lists them with their keys), Studio's edits are held until resolved; sync resolve settles them.";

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
