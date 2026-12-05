//! Standard data stores through Open Cloud v2.
//! Docs: create.roblox.com/docs/cloud/reference/features/storage (Cloud_ListDataStores,
//! Cloud_ListDataStoreEntries, Cloud_GetDataStoreEntry, Cloud_UpdateDataStoreEntry,
//! Cloud_DeleteDataStoreEntry, Cloud_ListDataStoreEntryRevisions).

use serde::{Deserialize, Serialize};
use serde_json::Value;
use ureq::http::Method;

use crate::client::{Auth, Error, Page, enc, token};
use crate::{ApiKey, Client};

/// A data store in an experience, optionally narrowed to one scope. Without a scope, entries
/// live in the default `global` scope.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Store<'a> {
    pub universe_id: u64,
    pub name: &'a str,
    pub scope: Option<&'a str>,
}

impl<'a> Store<'a> {
    pub fn new(universe_id: u64, name: &'a str) -> Self {
        Store { universe_id, name, scope: None }
    }

    pub fn scope(self, scope: &'a str) -> Self {
        Store { scope: Some(scope), ..self }
    }

    fn entries_path(&self) -> String {
        let mut path = format!("/cloud/v2/universes/{}/data-stores/{}", self.universe_id, enc(self.name));
        if let Some(scope) = self.scope {
            path.push_str(&format!("/scopes/{}", enc(scope)));
        }
        path.push_str("/entries");
        path
    }
}

/// One entry with its value.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    pub id: String,
    #[serde(default)]
    pub value: Value,
    #[serde(default)]
    pub etag: Option<String>,
    #[serde(default)]
    pub revision_id: Option<String>,
    /// User resource paths, `users/{id}`.
    #[serde(default)]
    pub users: Vec<String>,
    #[serde(default)]
    pub attributes: Option<Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListStores {
    #[serde(default)]
    data_stores: Vec<Id>,
    next_page_token: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListEntries {
    #[serde(default)]
    data_store_entries: Vec<Id>,
    next_page_token: Option<String>,
}

#[derive(Deserialize)]
struct Id {
    id: String,
}

/// One revision of an entry, without its value (`get_revision` reads that).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Revision {
    #[serde(default)]
    pub revision_id: String,
    /// RFC 3339.
    #[serde(default)]
    pub revision_create_time: String,
    /// `ACTIVE`, or `DELETED` for a revision that deleted the entry.
    #[serde(default)]
    pub state: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListRevisions {
    #[serde(default)]
    data_store_entries: Vec<Revision>,
    next_page_token: Option<String>,
}

#[derive(Serialize)]
struct EntryWrite<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    etag: Option<&'a str>,
    value: &'a Value,
    users: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    attributes: Option<&'a Value>,
}

/// `&maxPageSize=..&pageToken=..&filter=id.startsWith("prefix")` for a list call.
fn list_query(page_size: u32, page_token: Option<&str>, prefix: Option<&str>) -> String {
    let mut query = format!("?maxPageSize={page_size}");
    if let Some(page_token) = page_token {
        query.push_str(&format!("&pageToken={}", enc(page_token)));
    }
    if let Some(prefix) = prefix {
        let quoted = prefix.replace('\\', "\\\\").replace('"', "\\\"");
        query.push_str(&format!("&filter={}", enc(&format!("id.startsWith(\"{quoted}\")"))));
    }
    query
}

impl Client {
    /// The names of an experience's data stores, up to 100 per page.
    pub fn list_data_stores(
        &self,
        key: &ApiKey,
        universe_id: u64,
        prefix: Option<&str>,
        page_token: Option<&str>,
    ) -> Result<Page<String>, Error> {
        let path = format!("/cloud/v2/universes/{universe_id}/data-stores{}", list_query(100, page_token, prefix));
        let list: ListStores = self.get(key, &path)?;
        Ok(Page {
            items: list.data_stores.into_iter().map(|s| s.id).collect(),
            next_page_token: token(list.next_page_token),
        })
    }

    /// Entry IDs in a store, up to 256 per page. Scope `-` lists every scope.
    pub fn list_entries(
        &self,
        key: &ApiKey,
        store: &Store,
        prefix: Option<&str>,
        page_token: Option<&str>,
    ) -> Result<Page<String>, Error> {
        let path = format!("{}{}", store.entries_path(), list_query(256, page_token, prefix));
        let list: ListEntries = self.get(key, &path)?;
        Ok(Page {
            items: list.data_store_entries.into_iter().map(|e| e.id).collect(),
            next_page_token: token(list.next_page_token),
        })
    }

    /// The latest revision of one entry.
    pub fn get_entry(&self, key: &ApiKey, store: &Store, entry_id: &str) -> Result<Entry, Error> {
        // Roblox reads the text after the last `@` as a revision, so IDs with one ask for `@latest`.
        let suffix = if entry_id.contains('@') { "@latest" } else { "" };
        self.get(key, &format!("{}/{}{suffix}", store.entries_path(), enc(entry_id)))
    }

    /// Writes an entry, creating it if missing. Roblox has no partial update: `users` and
    /// `attributes` are replaced too, so pass the ones to keep. With `etag` (from a read), Roblox
    /// refuses the write if the entry changed since.
    #[allow(clippy::too_many_arguments)]
    pub fn set_entry(
        &self,
        key: &ApiKey,
        store: &Store,
        entry_id: &str,
        value: &Value,
        users: &[u64],
        attributes: Option<&Value>,
        etag: Option<&str>,
    ) -> Result<Entry, Error> {
        let path = format!("{}/{}?allowMissing=true", store.entries_path(), enc(entry_id));
        let users = users.iter().map(|id| format!("users/{id}")).collect();
        let body = EntryWrite { etag, value, users, attributes };
        self.send_json(key, Method::PATCH, &path, &body)
    }

    /// Deletes an entry. Roblox keeps its revisions for 30 days, so `list_revisions` still finds it.
    pub fn delete_entry(&self, key: &ApiKey, store: &Store, entry_id: &str) -> Result<(), Error> {
        self.send(key, Auth::Header, Method::DELETE, &format!("{}/{}", store.entries_path(), enc(entry_id)), None)?;
        Ok(())
    }

    /// An entry's revisions, newest first, up to 100 per page.
    pub fn list_revisions(
        &self,
        key: &ApiKey,
        store: &Store,
        entry_id: &str,
        page_token: Option<&str>,
    ) -> Result<Page<Revision>, Error> {
        let mut path = format!("{}/{}:listRevisions?maxPageSize=100", store.entries_path(), enc(entry_id));
        if let Some(page_token) = page_token {
            path.push_str(&format!("&pageToken={}", enc(page_token)));
        }
        let list: ListRevisions = self.get(key, &path)?;
        Ok(Page { items: list.data_store_entries, next_page_token: token(list.next_page_token) })
    }

    /// An entry as it was at `revision`, an ID from `list_revisions`.
    pub fn get_revision(&self, key: &ApiKey, store: &Store, entry_id: &str, revision: &str) -> Result<Entry, Error> {
        self.get(key, &format!("{}/{}@{}", store.entries_path(), enc(entry_id), enc(revision)))
    }
}
