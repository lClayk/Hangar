//! Open Cloud for Hangar's host: stored API keys and the calls made with them.
//!
//! Keys belong to the account and agents never see one. The host is the only user of this crate:
//!
//! 1. When the user pastes a key, wrap it in [`ApiKey::new`], call [`Client::introspect`] to fill in
//!    its name, expiry and the experiences it reaches ([`KeyInfo::reach`]), then save it with
//!    [`secrets::store`] under an id the host picks. Only the id and the introspected facts go in
//!    Hangar's settings, never the secret.
//! 2. When an agent asks for a keyed action, the host picks a key that reaches the experience and
//!    applies the game's rule first. Once the action is allowed, it loads the key with
//!    [`secrets::load`] and makes the call on one shared [`Client`] (data stores and memory stores,
//!    Luau, publishing and place versions, assets and who may use them, developer products, game
//!    passes and badges, experience settings and secrets, bans, MessagingService). The agent gets
//!    the result, never the key.
//! 3. Removing a key from Hangar calls [`secrets::delete`].
//!
//! Calls block, so the host runs them off the UI thread. They retry 429s (and 5xx on anything but
//! POST) a few times, honouring `Retry-After`, and fail with a typed [`Error`]. [`ApiKey`] has a
//! redacted Debug and no Display or Serialize, and no [`Error`] carries the key, so neither can end up
//! in a log by accident.
//!
//! When a key is added or re-checked, the host also names what it reaches from Roblox's public web
//! APIs, which take no key: [`Client::experiences`], [`Client::user_name`], [`Client::group_name`],
//! and [`key_owner`] to say whose key it is. [`Client::place_universe`] finds a place's experience
//! the same way.
//!
//! [`Github`] reads skill files from GitHub for skill imports and update checks, with an optional
//! token the app gets from the GitHub CLI, held in an [`ApiKey`] like a key.

mod assets;
mod client;
mod datastores;
mod experience;
mod github;
mod keys;
mod luau;
mod memory;
mod names;
mod places;
mod products;
pub mod secrets;
mod universes;

pub use assets::{AssetChange, AssetType, Creator, GrantError, Granted, NewAsset, Uploaded};
pub use client::{Client, Error, Page, ROBLOX_API};
pub use datastores::{Entry, Ordered, Revision, Store};
pub use experience::Ban;
pub use github::{Fetched, Github, GithubError};
pub use keys::{KeyInfo, KeyScope, Reach, UniverseDatastore};
pub use luau::{LuauFailure, LuauRun, STILL_RUNNING};
pub use memory::{MAX_TTL_SECS, SortKey};
pub use names::{Experience, Owner, clean, key_owner};
pub use places::{PlaceFormat, VersionType};
pub use products::{Item, ItemKind, ItemUpdate};
pub use secrets::ApiKey;

#[cfg(test)]
mod tests;
