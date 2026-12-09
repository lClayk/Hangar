//! An experience's bans, secrets and badges, and a place's version history.
//! Docs: create.roblox.com/docs/cloud/reference/features/bans-and-blocks (Cloud_ListUserRestrictions,
//! Cloud_GetUserRestriction, Cloud_UpdateUserRestriction, Cloud_ListUserRestrictionLogs),
//! create.roblox.com/docs/cloud/guides/secrets-store and the universes reference (the secrets
//! calls), create.roblox.com/docs/cloud/reference/features/badges (UpdateBadge) with the public
//! badges.roblox.com list, and create.roblox.com/docs/cloud/reference/features/places
//! (place-version-history-api).

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use ureq::http::Method;

use crate::client::{Auth, Error, Page, enc, token};
use crate::{ApiKey, Client};

/// A ban from joining the experience, as `set_ban` sends it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Ban<'a> {
    /// None: until lifted.
    pub duration_secs: Option<u64>,
    /// What the player sees, at most 400 characters.
    pub display_reason: &'a str,
    /// What the experience's moderators see, at most 1000 characters.
    pub private_reason: &'a str,
    /// Leave the player's other accounts unbanned.
    pub exclude_alt_accounts: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Restrictions {
    #[serde(default)]
    user_restrictions: Vec<Value>,
    next_page_token: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Logs {
    #[serde(default)]
    logs: Vec<Value>,
    next_page_token: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Secrets {
    #[serde(default)]
    secrets: Vec<Value>,
    next_page_cursor: Option<String>,
}

/// The experience's key for sealing secret values.
#[derive(Deserialize)]
struct PublicKey {
    secret: String,
    key_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Badges {
    #[serde(default)]
    data: Vec<Value>,
    next_page_cursor: Option<String>,
}

/// `value` sealed to the experience's public key (`public_key`, base64), base64 again, as the
/// secrets store takes it: a libsodium sealed box, which only Roblox can open.
pub(crate) fn seal(public_key: &str, value: &str) -> Result<String, Error> {
    let bytes = STANDARD.decode(public_key.trim()).map_err(|error| Error::InvalidResponse(error.to_string()))?;
    let bytes: [u8; 32] =
        bytes.try_into().map_err(|_| Error::InvalidResponse("a public key that is not 32 bytes".into()))?;
    let sealed = crypto_box::PublicKey::from(bytes)
        .seal(&mut crypto_box::aead::OsRng, value.as_bytes())
        .map_err(|_| Error::InvalidResponse("could not seal the secret".into()))?;
    Ok(STANDARD.encode(sealed))
}

impl Client {
    /// The experience's bans, up to 100 per page, each with the player and its `gameJoinRestriction`.
    pub fn list_bans(&self, key: &ApiKey, universe_id: u64, page_token: Option<&str>) -> Result<Page<Value>, Error> {
        let mut path = format!("/cloud/v2/universes/{universe_id}/user-restrictions?maxPageSize=100");
        if let Some(page_token) = page_token {
            path.push_str(&format!("&pageToken={}", enc(page_token)));
        }
        let list: Restrictions = self.get(key, &path)?;
        Ok(Page { items: list.user_restrictions, next_page_token: token(list.next_page_token) })
    }

    /// One player's ban state in the experience.
    pub fn get_ban(&self, key: &ApiKey, universe_id: u64, user_id: u64) -> Result<Value, Error> {
        self.get(key, &format!("/cloud/v2/universes/{universe_id}/user-restrictions/{user_id}"))
    }

    /// Who banned and unbanned whom, newest first, up to 100 per page; only `user`'s when given.
    pub fn list_ban_logs(
        &self,
        key: &ApiKey,
        universe_id: u64,
        user_id: Option<u64>,
        page_token: Option<&str>,
    ) -> Result<Page<Value>, Error> {
        let mut path = format!("/cloud/v2/universes/{universe_id}/user-restrictions:listLogs?maxPageSize=100");
        if let Some(user) = user_id {
            path.push_str(&format!("&filter={}", enc(&format!("user == 'users/{user}'"))));
        }
        if let Some(page_token) = page_token {
            path.push_str(&format!("&pageToken={}", enc(page_token)));
        }
        let list: Logs = self.get(key, &path)?;
        Ok(Page { items: list.logs, next_page_token: token(list.next_page_token) })
    }

    /// Bans a player from the experience, or with None lifts their ban. Returns the new state.
    pub fn set_ban(&self, key: &ApiKey, universe_id: u64, user_id: u64, ban: Option<&Ban>) -> Result<Value, Error> {
        let restriction = match ban {
            None => json!({"active": false}),
            Some(ban) => {
                let mut restriction = json!({"active": true, "displayReason": ban.display_reason,
                    "privateReason": ban.private_reason, "excludeAltAccounts": ban.exclude_alt_accounts});
                if let Some(secs) = ban.duration_secs {
                    restriction["duration"] = json!(format!("{secs}s"));
                }
                restriction
            }
        };
        let path =
            format!("/cloud/v2/universes/{universe_id}/user-restrictions/{user_id}?updateMask=gameJoinRestriction");
        self.send_json(key, Method::PATCH, &path, &json!({"gameJoinRestriction": restriction}))
    }

    /// The experience's secrets, without their values, which Roblox never sends back; up to 500
    /// per page.
    pub fn list_secrets(&self, key: &ApiKey, universe_id: u64, cursor: Option<&str>) -> Result<Page<Value>, Error> {
        let mut path = format!("/cloud/v2/universes/{universe_id}/secrets?limit=500");
        if let Some(cursor) = cursor {
            path.push_str(&format!("&cursor={}", enc(cursor)));
        }
        let list: Secrets = self.get(key, &path)?;
        Ok(Page { items: list.secrets, next_page_token: token(list.next_page_cursor) })
    }

    /// Sets a secret that the experience's servers read with HttpService:GetSecret, creating it if
    /// missing. `domain` limits where it may be sent (`*.example.com`, `*` anywhere); None keeps a
    /// new one private, and an existing one's as it was.
    pub fn set_secret(
        &self,
        key: &ApiKey,
        universe_id: u64,
        id: &str,
        value: &str,
        domain: Option<&str>,
    ) -> Result<Value, Error> {
        let public: PublicKey = self.get(key, &format!("/cloud/v2/universes/{universe_id}/secrets/public-key"))?;
        let mut body = Map::new();
        body.insert("secret".into(), json!(seal(&public.secret, value)?));
        body.insert("key_id".into(), json!(public.key_id));
        if let Some(domain) = domain {
            body.insert("domain".into(), json!(domain));
        }
        let path = format!("/cloud/v2/universes/{universe_id}/secrets/{}", enc(id));
        match self.send_json(key, Method::PATCH, &path, &body) {
            Err(Error::NotFound(_)) => {
                body.insert("id".into(), json!(id));
                self.send_json(key, Method::POST, &format!("/cloud/v2/universes/{universe_id}/secrets"), &body)
            }
            updated => updated,
        }
    }

    /// Deletes a secret for good.
    pub fn delete_secret(&self, key: &ApiKey, universe_id: u64, id: &str) -> Result<(), Error> {
        let path = format!("/cloud/v2/universes/{universe_id}/secrets/{}", enc(id));
        self.send(key, Auth::Header, Method::DELETE, &path, None)?;
        Ok(())
    }

    /// The experience's badges, up to 100 per page, from Roblox's public badges API, which takes
    /// no key.
    pub fn list_badges(&self, universe_id: u64, cursor: Option<&str>) -> Result<Page<Value>, Error> {
        let mut path = format!("/v1/universes/{universe_id}/badges?limit=100&sortOrder=Asc");
        if let Some(cursor) = cursor {
            path.push_str(&format!("&cursor={}", enc(cursor)));
        }
        let list: Badges = self.get_public("badges", &path)?;
        Ok(Page { items: list.data, next_page_token: token(list.next_page_cursor) })
    }

    /// Changes a badge's name, description or whether players can earn it (`enabled`).
    pub fn update_badge(
        &self,
        key: &ApiKey,
        badge_id: u64,
        name: Option<&str>,
        description: Option<&str>,
        enabled: Option<bool>,
    ) -> Result<(), Error> {
        let mut body = Map::new();
        let fields = [("name", name.map(|n| json!(n))), ("description", description.map(|d| json!(d)))];
        body.extend(fields.into_iter().filter_map(|(field, value)| Some((field.to_string(), value?))));
        if let Some(enabled) = enabled {
            body.insert("enabled".into(), json!(enabled));
        }
        let body = serde_json::to_vec(&body).map_err(|error| Error::InvalidResponse(error.to_string()))?;
        let path = format!("/legacy-badges/v1/badges/{badge_id}");
        self.send(key, Auth::Header, Method::PATCH, &path, Some(("application/json", &body)))?;
        Ok(())
    }

    /// A place's saved and published versions, newest first, with who made each; `cursor` is the
    /// previous page's `nextCursor`.
    pub fn place_versions(&self, key: &ApiKey, place_id: u64, cursor: Option<&str>) -> Result<Value, Error> {
        let mut path = format!("/place-version-history-api/v1/{place_id}/history");
        if let Some(cursor) = cursor {
            path.push_str(&format!("?cursor={}", enc(cursor)));
        }
        self.get(key, &path)
    }
}
