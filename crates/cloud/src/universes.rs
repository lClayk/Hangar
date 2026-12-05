//! Experience settings, MessagingService, and which experience a place belongs to.
//! Docs: create.roblox.com/docs/cloud/reference/features/universes (Cloud_GetUniverse,
//! Cloud_UpdateUniverse, Cloud_PublishUniverseMessage), create.roblox.com/docs/cloud/reference/features/places
//! (Cloud_GetPlace, Cloud_UpdatePlace).

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use ureq::http::Method;

use crate::client::{Auth, Error, enc};
use crate::{ApiKey, Client};

#[derive(Serialize)]
struct Message<'a> {
    topic: &'a str,
    message: &'a str,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PlaceUniverse {
    universe_id: Option<u64>,
}

/// `changes` as Open Cloud's PATCH wants it: the fields named in `updateMask`, and in the body
/// those that are not null. A field named in the mask but left out of the body is cleared, which
/// is how a private server price or a social link goes away.
fn patch(changes: &Map<String, Value>) -> (String, Map<String, Value>) {
    let mask: Vec<&str> = changes.keys().map(String::as_str).collect();
    let body = changes.iter().filter(|(_, value)| !value.is_null()).map(|(k, v)| (k.clone(), v.clone())).collect();
    (format!("?updateMask={}", enc(&mask.join(","))), body)
}

impl Client {
    /// An experience's settings as Roblox sends them (`displayName`, `voiceChatEnabled`,
    /// `privateServerPriceRobux`, `rootPlace`, the device and social link fields).
    pub fn get_universe(&self, key: &ApiKey, universe_id: u64) -> Result<Value, Error> {
        self.get(key, &format!("/cloud/v2/universes/{universe_id}"))
    }

    /// Changes an experience's settings, keyed by Roblox's field names (`voiceChatEnabled`,
    /// `desktopEnabled`, `discordSocialLink`, ...); null clears one. Its name and description are
    /// its root place's (`update_place`). Returns what Roblox sends back.
    pub fn update_universe(
        &self,
        key: &ApiKey,
        universe_id: u64,
        changes: &Map<String, Value>,
    ) -> Result<Value, Error> {
        let (query, body) = patch(changes);
        self.send_json(key, Method::PATCH, &format!("/cloud/v2/universes/{universe_id}{query}"), &body)
    }

    /// One place's settings as Roblox sends them (`displayName`, `description`, `serverSize`).
    pub fn get_place(&self, key: &ApiKey, universe_id: u64, place_id: u64) -> Result<Value, Error> {
        self.get(key, &format!("/cloud/v2/universes/{universe_id}/places/{place_id}"))
    }

    /// Changes a place's `displayName`, `description` or `serverSize`; the root place's name and
    /// description are the experience's. Returns what Roblox sends back.
    pub fn update_place(
        &self,
        key: &ApiKey,
        universe_id: u64,
        place_id: u64,
        changes: &Map<String, Value>,
    ) -> Result<Value, Error> {
        let (query, body) = patch(changes);
        let path = format!("/cloud/v2/universes/{universe_id}/places/{place_id}{query}");
        self.send_json(key, Method::PATCH, &path, &body)
    }

    /// Sends `message` (at most 1 kB) on `topic` to the experience's live servers, where
    /// MessagingService:SubscribeAsync hears it.
    pub fn publish_message(&self, key: &ApiKey, universe_id: u64, topic: &str, message: &str) -> Result<(), Error> {
        let body = serde_json::to_vec(&Message { topic, message })
            .map_err(|error| Error::InvalidResponse(error.to_string()))?;
        let path = format!("/cloud/v2/universes/{universe_id}:publishMessage");
        self.send(key, Auth::Header, Method::POST, &path, Some(("application/json", &body)))?;
        Ok(())
    }

    /// The experience a place belongs to, from Roblox's public API, which takes no key.
    pub fn place_universe(&self, place_id: u64) -> Result<u64, Error> {
        let path = format!("/universes/v1/places/{place_id}/universe");
        let body = self.send(&ApiKey::new(String::new()), Auth::Public, Method::GET, &path, None)?;
        let found: PlaceUniverse =
            serde_json::from_slice(&body).map_err(|error| Error::InvalidResponse(error.to_string()))?;
        found.universe_id.ok_or(Error::NotFound)
    }
}
