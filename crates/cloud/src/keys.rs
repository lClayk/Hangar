//! Key introspection: what a pasted key is called, who made it, and what it reaches.
//! Docs: create.roblox.com/docs/cloud/auth/api-keys ("Introspect API keys").

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use ureq::http::Method;
use zeroize::Zeroize;

use crate::client::{Auth, Error};
use crate::{ApiKey, Client};

/// What Roblox reports about a key.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KeyInfo {
    pub name: String,
    /// The user who last generated the key's secret.
    #[serde(default)]
    pub authorized_user_id: Option<u64>,
    pub enabled: bool,
    pub expired: bool,
    /// RFC 3339, e.g. `2026-01-01T12:00:00.000Z`. `None` when the key never expires.
    #[serde(default)]
    pub expiration_time_utc: Option<String>,
    #[serde(default)]
    pub scopes: Vec<KeyScope>,
}

/// One scope, e.g. `universe-datastores.objects` with operations `read`, `update`.
/// Resource lists hold IDs as strings; `*` means every resource of that kind.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KeyScope {
    pub name: String,
    #[serde(default)]
    pub operations: Vec<String>,
    #[serde(default)]
    pub universe_ids: Vec<String>,
    #[serde(default)]
    pub universe_datastores: Vec<UniverseDatastore>,
    #[serde(default)]
    pub user_ids: Vec<String>,
    #[serde(default)]
    pub group_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UniverseDatastore {
    pub universe_id: String,
    pub datastore_name: String,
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
}

impl KeyInfo {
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
