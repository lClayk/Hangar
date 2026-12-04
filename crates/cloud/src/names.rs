//! Names for Roblox IDs, from the public web APIs that need no key: users, groups and experiences.
//! The host calls these only when a key is added or re-checked, never on a timer. Everything here
//! is untrusted text: `clean` trims a name, drops control characters and caps its length, and an
//! entry that does not parse is skipped rather than failing the rest.

use std::collections::BTreeMap;

use serde::Deserialize;

use crate::client::Error;
use crate::{Client, KeyInfo};

/// The most IDs one games request asks for.
const GAMES_PER_REQUEST: usize = 50;
/// The longest name kept, in characters; Roblox's own limits are shorter.
const MAX_NAME: usize = 60;

/// Who owns something on Roblox.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Owner {
    User(u64),
    Group(u64),
}

/// An experience as the games API names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Experience {
    pub name: String,
    /// Who owns it, with their name when Roblox sent one.
    pub creator: Option<(Owner, Option<String>)>,
}

#[derive(Deserialize)]
struct Named {
    #[serde(default)]
    name: String,
}

#[derive(Deserialize)]
struct Games {
    #[serde(default)]
    data: Vec<serde_json::Value>,
}

#[derive(Deserialize)]
struct Game {
    id: u64,
    #[serde(default)]
    name: String,
    creator: Option<GameCreator>,
}

#[derive(Deserialize)]
struct GameCreator {
    id: u64,
    #[serde(default)]
    name: String,
    #[serde(rename = "type", default)]
    kind: String,
}

/// A name from Roblox fit to show: trimmed, without control characters, at most `MAX_NAME`
/// characters. None when nothing is left.
pub fn clean(name: &str) -> Option<String> {
    let name: String = name.chars().filter(|c| !c.is_control()).collect();
    let name = name.trim();
    match name.char_indices().nth(MAX_NAME) {
        _ if name.is_empty() => None,
        Some((cut, _)) => Some(format!("{}...", name[..cut].trim_end())),
        None => Some(name.to_owned()),
    }
}

impl Client {
    /// User `id`'s username, from users.roblox.com.
    pub fn user_name(&self, id: u64) -> Result<String, Error> {
        let user: Named = self.get_public("users", &format!("/v1/users/{id}"))?;
        clean(&user.name).ok_or_else(|| Error::InvalidResponse("no name".into()))
    }

    /// Group `id`'s name, from groups.roblox.com.
    pub fn group_name(&self, id: u64) -> Result<String, Error> {
        let group: Named = self.get_public("groups", &format!("/v1/groups/{id}"))?;
        clean(&group.name).ok_or_else(|| Error::InvalidResponse("no name".into()))
    }

    /// The experiences among `universes` that games.roblox.com knows, by universe ID. Ones it
    /// leaves out, or sends in a shape this does not read, are missing from the answer.
    pub fn experiences(&self, universes: &[u64]) -> Result<BTreeMap<u64, Experience>, Error> {
        let mut found = BTreeMap::new();
        for chunk in universes.chunks(GAMES_PER_REQUEST) {
            let ids: Vec<String> = chunk.iter().map(u64::to_string).collect();
            let games: Games = self.get_public("games", &format!("/v1/games?universeIds={}", ids.join(",")))?;
            for game in games.data.into_iter().filter_map(|value| serde_json::from_value::<Game>(value).ok()) {
                let (Some(name), true) = (clean(&game.name), chunk.contains(&game.id)) else { continue };
                let creator = game.creator.and_then(|c| {
                    let owner = match c.kind.as_str() {
                        "User" => Owner::User(c.id),
                        "Group" => Owner::Group(c.id),
                        _ => return None,
                    };
                    Some((owner, clean(&c.name)))
                });
                found.insert(game.id, Experience { name, creator });
            }
        }
        Ok(found)
    }
}

/// Who a key belongs to: a group when its scopes name one or an experience it reaches is a
/// group's (group experiences take a group's key), else the user who made it. None when Roblox
/// said neither.
pub fn key_owner(info: &KeyInfo, experiences: &BTreeMap<u64, Experience>) -> Option<Owner> {
    let scoped = info.scopes.iter().flat_map(|s| &s.group_ids).find_map(|id| id.parse().ok()).map(Owner::Group);
    let owned = experiences.values().find_map(|e| match e.creator {
        Some((group @ Owner::Group(_), _)) => Some(group),
        _ => None,
    });
    scoped.or(owned).or(info.authorized_user_id.map(Owner::User))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::KeyScope;

    #[test]
    fn names_from_roblox_are_cleaned() {
        assert_eq!(clean("  Obby\u{7}\nRush "), Some("ObbyRush".into()));
        assert_eq!(clean(" \t "), None);
        let long = clean(&"a".repeat(200)).unwrap();
        assert_eq!(long.chars().count(), MAX_NAME + 3, "cut, with an ellipsis");
    }

    #[test]
    fn a_key_belongs_to_a_group_its_scopes_or_experiences_name() {
        let user = KeyInfo { authorized_user_id: Some(123456), ..KeyInfo::default() };
        let game = |creator| BTreeMap::from([(1, Experience { name: "MyGame".into(), creator })]);
        let mine = game(Some((Owner::User(123456), Some("Builder".into()))));
        assert_eq!(key_owner(&user, &mine), Some(Owner::User(123456)));
        assert_eq!(key_owner(&user, &game(Some((Owner::Group(7), None)))), Some(Owner::Group(7)));

        let scoped = KeyScope { name: "asset".into(), group_ids: vec!["*".into(), "8".into()], ..KeyScope::default() };
        let group_key = KeyInfo { scopes: vec![scoped], ..user };
        assert_eq!(key_owner(&group_key, &mine), Some(Owner::Group(8)), "a wildcard is no group");
        assert_eq!(key_owner(&KeyInfo::default(), &BTreeMap::new()), None);
    }
}
