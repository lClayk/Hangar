//! Memory stores through Open Cloud v2: sorted maps, queues, and flushing them all.
//! Docs: create.roblox.com/docs/cloud/reference/features/storage (the MemoryStoreSortedMapItem,
//! MemoryStoreQueueItem and Cloud_FlushMemoryStore calls).

use serde::Deserialize;
use serde_json::{Map, Value, json};
use ureq::http::Method;

use crate::client::{Auth, Error, Page, enc, token};
use crate::{ApiKey, Client};

/// The longest an item may live, 45 days.
pub const MAX_TTL_SECS: u64 = 3_888_000;

/// A sorted map item's sort key: Roblox orders by it before the item's key.
#[derive(Debug, Clone, PartialEq)]
pub enum SortKey {
    Text(String),
    Number(f64),
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListItems {
    #[serde(default, alias = "items")]
    memory_store_sorted_map_items: Vec<Value>,
    next_page_token: Option<String>,
}

fn map_path(universe_id: u64, map: &str) -> String {
    format!("/cloud/v2/universes/{universe_id}/memory-store/sorted-maps/{}/items", enc(map))
}

fn queue_path(universe_id: u64, queue: &str) -> String {
    format!("/cloud/v2/universes/{universe_id}/memory-store/queues/{}/items", enc(queue))
}

impl Client {
    /// A sorted map's items in order (descending reverses it), up to 200 per page; each with its
    /// `id`, `value`, sort key, `etag` and `expireTime`.
    pub fn list_sorted_map(
        &self,
        key: &ApiKey,
        universe_id: u64,
        map: &str,
        descending: bool,
        page_token: Option<&str>,
    ) -> Result<Page<Value>, Error> {
        let mut path = format!("{}?maxPageSize=200", map_path(universe_id, map));
        if descending {
            path.push_str("&orderBy=desc");
        }
        if let Some(page_token) = page_token {
            path.push_str(&format!("&pageToken={}", enc(page_token)));
        }
        let list: ListItems = self.get(key, &path)?;
        Ok(Page { items: list.memory_store_sorted_map_items, next_page_token: token(list.next_page_token) })
    }

    pub fn get_sorted_map_item(&self, key: &ApiKey, universe_id: u64, map: &str, item: &str) -> Result<Value, Error> {
        self.get(key, &format!("{}/{}", map_path(universe_id, map), enc(item)))
    }

    /// Sets an item, creating it if missing, to expire `ttl_secs` from now.
    #[allow(clippy::too_many_arguments)]
    pub fn set_sorted_map_item(
        &self,
        key: &ApiKey,
        universe_id: u64,
        map: &str,
        item: &str,
        value: &Value,
        ttl_secs: u64,
        sort_key: Option<&SortKey>,
    ) -> Result<Value, Error> {
        let mut body = Map::new();
        body.insert("value".into(), value.clone());
        body.insert("ttl".into(), json!(format!("{ttl_secs}s")));
        match sort_key {
            Some(SortKey::Text(text)) => _ = body.insert("stringSortKey".into(), json!(text)),
            Some(SortKey::Number(number)) => _ = body.insert("numericSortKey".into(), json!(number)),
            None => {}
        }
        let path = format!("{}/{}?allowMissing=true", map_path(universe_id, map), enc(item));
        self.send_json(key, Method::PATCH, &path, &body)
    }

    pub fn delete_sorted_map_item(&self, key: &ApiKey, universe_id: u64, map: &str, item: &str) -> Result<(), Error> {
        self.send(key, Auth::Header, Method::DELETE, &format!("{}/{}", map_path(universe_id, map), enc(item)), None)?;
        Ok(())
    }

    /// Adds an item to a queue; a higher `priority` goes nearer the front. Returns the item.
    pub fn add_queue_item(
        &self,
        key: &ApiKey,
        universe_id: u64,
        queue: &str,
        data: &Value,
        ttl_secs: Option<u64>,
        priority: Option<f64>,
    ) -> Result<Value, Error> {
        let mut body = Map::new();
        body.insert("data".into(), data.clone());
        if let Some(ttl) = ttl_secs {
            body.insert("ttl".into(), json!(format!("{ttl}s")));
        }
        if let Some(priority) = priority {
            body.insert("priority".into(), json!(priority));
        }
        self.send_json(key, Method::POST, &queue_path(universe_id, queue), &body)
    }

    /// Reads up to `count` items from the front of a queue and hides them from other readers for
    /// `invisible_secs`; discarding them with the read's `id` removes them, else they come back.
    pub fn read_queue(
        &self,
        key: &ApiKey,
        universe_id: u64,
        queue: &str,
        count: u32,
        invisible_secs: Option<u64>,
    ) -> Result<Value, Error> {
        let mut path = format!("{}:read?count={}", queue_path(universe_id, queue), count.clamp(1, 100));
        if let Some(secs) = invisible_secs {
            path.push_str(&format!("&invisibilityWindow={secs}s"));
        }
        self.get(key, &path)
    }

    /// Removes the items a `read_queue` returned, by its read ID.
    pub fn discard_queue_items(&self, key: &ApiKey, universe_id: u64, queue: &str, read_id: &str) -> Result<(), Error> {
        let path = format!("{}:discard", queue_path(universe_id, queue));
        let body = serde_json::to_vec(&json!({"readId": read_id})).unwrap_or_default();
        self.send(key, Auth::Header, Method::POST, &path, Some(("application/json", &body)))?;
        Ok(())
    }

    /// Deletes every sorted map and queue of the experience's live servers. Returns Roblox's
    /// operation, which says whether it is `done`.
    pub fn flush_memory_store(&self, key: &ApiKey, universe_id: u64) -> Result<Value, Error> {
        self.send_json(key, Method::POST, &format!("/cloud/v2/universes/{universe_id}/memory-store:flush"), &json!({}))
    }
}
