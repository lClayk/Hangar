//! Key introspection: what a pasted key is called, who made it, and what it reaches.
//! Docs: create.roblox.com/docs/cloud/auth/api-keys ("Introspect API keys").
//!
//! Parsing is tolerant, since the response is only partly documented: every field has a default,
//! IDs may come as strings or numbers, and the resource lists also take snake_case and shorter
//! names (`universes`).

use std::collections::BTreeSet;
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Deserializer, Serialize};
use ureq::http::Method;
use zeroize::Zeroize;

use crate::client::{Auth, Error};
use crate::{ApiKey, Client};

/// What Roblox reports about a key.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KeyInfo {
    pub name: String,
    /// The user who last generated the key's secret.
    #[serde(alias = "authorized_user_id", deserialize_with = "optional_id")]
    pub authorized_user_id: Option<u64>,
    /// False when the key is turned off in Creator Hub; a missing flag counts as on.
    #[serde(default = "on")]
    pub enabled: bool,
    pub expired: bool,
    /// RFC 3339, e.g. `2026-01-01T12:00:00.000Z`. `None` when the key never expires.
    #[serde(alias = "expiration_time_utc")]
    pub expiration_time_utc: Option<String>,
    #[serde(deserialize_with = "or_default")]
    pub scopes: Vec<KeyScope>,
}

/// One scope, e.g. `universe-datastores.objects` with operations `read`, `update`.
/// Resource lists hold IDs as strings; `*` means every resource of that kind.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KeyScope {
    pub name: String,
    #[serde(deserialize_with = "or_default")]
    pub operations: Vec<String>,
    #[serde(alias = "universe_ids", alias = "universes", deserialize_with = "ids")]
    pub universe_ids: Vec<String>,
    #[serde(alias = "universe_datastores", deserialize_with = "or_default")]
    pub universe_datastores: Vec<UniverseDatastore>,
    #[serde(alias = "user_ids", deserialize_with = "ids")]
    pub user_ids: Vec<String>,
    #[serde(alias = "group_ids", deserialize_with = "ids")]
    pub group_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UniverseDatastore {
    #[serde(alias = "universe_id", deserialize_with = "id")]
    pub universe_id: String,
    #[serde(alias = "datastore_name")]
    pub datastore_name: String,
}

/// An ID sent as a string or a number, as text.
#[derive(Deserialize)]
#[serde(untagged)]
enum Id {
    Text(String),
    Number(u64),
}

impl Id {
    fn text(self) -> String {
        match self {
            Id::Text(text) => text,
            Id::Number(number) => number.to_string(),
        }
    }
}

fn id<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    Ok(Option::<Id>::deserialize(d)?.map(Id::text).unwrap_or_default())
}

fn ids<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    Ok(Option::<Vec<Id>>::deserialize(d)?.unwrap_or_default().into_iter().map(Id::text).collect())
}

fn optional_id<'de, D: Deserializer<'de>>(d: D) -> Result<Option<u64>, D::Error> {
    Ok(Option::<Id>::deserialize(d)?.and_then(|id| id.text().parse().ok()))
}

fn on() -> bool {
    true
}

/// A null list is an empty one.
fn or_default<'de, D: Deserializer<'de>, T: Deserialize<'de> + Default>(d: D) -> Result<T, D::Error> {
    Ok(Option::<T>::deserialize(d)?.unwrap_or_default())
}

/// The experiences a key or scope reaches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reach {
    All,
    Universes(BTreeSet<u64>),
}

impl KeyScope {
    pub fn reach(&self) -> Reach {
        let ids = self.universe_ids.iter().chain(self.universe_datastores.iter().map(|store| &store.universe_id));
        let mut universes = BTreeSet::new();
        for id in ids {
            if id == "*" {
                return Reach::All;
            }
            if let Ok(id) = id.parse() {
                universes.insert(id);
            }
        }
        Reach::Universes(universes)
    }

    /// The experiences this scope is limited to: None when it is not limited to some (a wildcard,
    /// or a scope that is not about experiences, such as `asset`).
    pub fn universes(&self) -> Option<Vec<u64>> {
        match self.reach() {
            Reach::Universes(ids) if !ids.is_empty() => Some(ids.into_iter().collect()),
            _ => None,
        }
    }
}

impl KeyInfo {
    /// When the key expires, from `expiration_time_utc`; None when it never does or the time
    /// does not parse.
    pub fn expires_at(&self) -> Option<SystemTime> {
        rfc3339(self.expiration_time_utc.as_deref()?)
    }

    /// Every experience any of the key's scopes reaches.
    pub fn reach(&self) -> Reach {
        let mut universes = BTreeSet::new();
        for scope in &self.scopes {
            match scope.reach() {
                Reach::All => return Reach::All,
                Reach::Universes(ids) => universes.extend(ids),
            }
        }
        Reach::Universes(universes)
    }
}

/// `YYYY-MM-DDTHH:MM:SS[.fff](Z|±HH:MM)` as a time, to the second.
fn rfc3339(text: &str) -> Option<SystemTime> {
    let number = |range: std::ops::Range<usize>| text.get(range)?.parse::<i64>().ok();
    let (year, month, day) = (number(0..4)?, number(5..7)?, number(8..10)?);
    let (hour, minute, second) = (number(11..13)?, number(14..16)?, number(17..19)?);
    let zone = text[19..].trim_start_matches(|c: char| c == '.' || c.is_ascii_digit());
    let offset = match zone.as_bytes().first() {
        Some(b'Z' | b'z') => 0,
        Some(sign @ (b'+' | b'-')) => {
            let minutes = zone.get(1..3)?.parse::<i64>().ok()? * 60 + zone.get(4..6)?.parse::<i64>().ok()?;
            if *sign == b'+' { minutes * 60 } else { -minutes * 60 }
        }
        _ => return None,
    };
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    // Days since 1970-01-01 (Howard Hinnant's days_from_civil).
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let secs = days * 86_400 + hour * 3_600 + minute * 60 + second - offset;
    Some(SystemTime::UNIX_EPOCH + Duration::from_secs(u64::try_from(secs).ok()?))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct IntrospectRequest<'a> {
    api_key: &'a str,
}

impl Client {
    /// Asks Roblox about `key`. The key goes in the body here, not the `x-api-key` header.
    pub fn introspect(&self, key: &ApiKey) -> Result<KeyInfo, Error> {
        let mut body = serde_json::to_vec(&IntrospectRequest { api_key: key.expose() })
            .map_err(|error| Error::InvalidResponse(error.to_string()))?;
        let result =
            self.send(key, Auth::InBody, Method::POST, "/api-keys/v1/introspect", Some(("application/json", &body)));
        body.zeroize();
        serde_json::from_slice(&result?).map_err(|error| Error::InvalidResponse(error.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn odd_responses_still_parse() {
        // Numbers for IDs, snake_case names, nulls and missing fields.
        let info: KeyInfo = serde_json::from_value(serde_json::json!({
            "name": "Hangar key",
            "authorized_user_id": "234",
            "scopes": [
                {"name": "universe-places", "operations": null, "universes": [654321]},
                {"name": "universe-datastores.objects", "universe_datastores": [{"universe_id": 123456}]},
                {"name": "universe.place.luau-execution-session", "universeIds": null, "extra": true}
            ],
            "expirationTimeUtc": "2026-01-01T13:30:00.250+01:30"
        }))
        .unwrap();
        assert_eq!(info.authorized_user_id, Some(234));
        assert!(info.enabled, "a missing flag defaults to on instead of failing");
        assert_eq!(info.reach(), Reach::Universes(BTreeSet::from([123456, 654321])));
        assert_eq!(info.expires_at(), Some(SystemTime::UNIX_EPOCH + Duration::from_secs(1_767_268_800)));
        assert_eq!(rfc3339("2026-01-01T12:00:00Z"), info.expires_at());
        assert_eq!(rfc3339("not a time"), None);
    }
}
