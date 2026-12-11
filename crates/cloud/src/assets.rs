//! Assets: uploads, new versions, reading one and its versions, rollback, archiving, and letting an
//! experience use one.
//! Docs: create.roblox.com/docs/cloud/reference/features/assets (Assets_CreateAsset,
//! Assets_UpdateAsset, Assets_GetAsset, Assets_ListAssetVersions, Assets_RollbackAssetVersion,
//! Assets_ArchiveAsset, Assets_RestoreAsset, Assets_GetOperation, and the asset permissions API's
//! batch grant) and create.roblox.com/docs/cloud/guides/usage-assets (types and limits).

use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use ureq::http::Method;

use crate::client::{Auth, Error, Page, Part, enc, multipart, token};
use crate::{ApiKey, Client};

/// How long an upload may stay in processing before we stop polling.
const UPLOAD_LIMIT: Duration = Duration::from_secs(300);

/// The asset types Open Cloud accepts uploads for, each with its own file formats:
/// Animation (`model/x-rbxm`), Audio (`audio/mpeg`, `audio/ogg`, `audio/wav`, `audio/flac`),
/// Decal and Image (`image/png`, `image/jpeg`, `image/bmp`, `image/tga`),
/// Mesh (`model/x-file-mesh-data`, only data from Asset Delivery), Model (`model/fbx`,
/// `model/gltf+json`, `model/gltf-binary`, `model/x-rbxm`), Video (`video/mp4`, `video/mov`).
/// `.rbxmx` files go as `model/x-rbxm` too. Files are at most 20 MB.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum AssetType {
    Animation,
    Audio,
    Decal,
    Image,
    Mesh,
    Model,
    Video,
}

/// A finished upload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Uploaded {
    pub id: u64,
    /// Roblox's moderation state (`Approved`, `Reviewing`, `Rejected`), when it sent one. An asset
    /// still in review shows blank in game.
    pub moderation: Option<String>,
}

/// Who will own the asset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Creator {
    User(u64),
    Group(u64),
}

/// The metadata of an asset to create.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NewAsset<'a> {
    pub asset_type: AssetType,
    pub display_name: &'a str,
    pub description: &'a str,
    pub creator: Creator,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CreateRequest<'a> {
    asset_type: AssetType,
    display_name: &'a str,
    description: &'a str,
    creation_context: CreationContext,
}

#[derive(Serialize)]
struct CreationContext {
    creator: CreatorJson,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
enum CreatorJson {
    UserId(String),
    GroupId(String),
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Operation {
    #[serde(default)]
    operation_id: String,
    #[serde(default)]
    done: bool,
    error: Option<Status>,
    response: Option<Value>,
}

#[derive(Deserialize)]
struct Status {
    #[serde(default)]
    message: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Asset {
    asset_id: String,
    moderation_result: Option<Moderation>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Moderation {
    moderation_state: Option<String>,
}

impl Operation {
    /// The asset once the operation is done, `None` while it runs.
    fn finished(self) -> Result<Option<Value>, Error> {
        if !self.done {
            return Ok(None);
        }
        if let Some(error) = self.error {
            return Err(Error::Failed(error.message));
        }
        self.response.map(Some).ok_or_else(|| Error::InvalidResponse("a finished operation without an asset".into()))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Versions {
    #[serde(default)]
    asset_versions: Vec<Value>,
    next_page_token: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Grant {
    subject_type: &'static str,
    subject_id: String,
    action: &'static str,
    requests: Vec<GrantOne>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct GrantOne {
    asset_id: u64,
    grant_to_dependencies: bool,
}

/// What a grant did: the assets the experience may now use, and Roblox's code for each one it
/// refused.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Granted {
    #[serde(default)]
    pub success_asset_ids: Vec<u64>,
    #[serde(default)]
    pub errors: Vec<GrantError>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GrantError {
    #[serde(default)]
    pub asset_id: u64,
    #[serde(default)]
    pub code: String,
}

/// An asset's new name, description or file, for `update_asset`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AssetChange<'a> {
    pub display_name: Option<&'a str>,
    pub description: Option<&'a str>,
    /// (file name, content type, bytes): a new version. Roblox takes new files of models only.
    pub file: Option<(&'a str, &'a str, &'a [u8])>,
}

impl Client {
    /// Creates an asset from `file` and waits for Roblox to process it. `content_type` is one of
    /// the formats listed on [`AssetType`].
    pub fn upload_asset(
        &self,
        key: &ApiKey,
        asset: &NewAsset,
        file_name: &str,
        content_type: &str,
        file: &[u8],
    ) -> Result<Uploaded, Error> {
        let creator = match asset.creator {
            Creator::User(id) => CreatorJson::UserId(id.to_string()),
            Creator::Group(id) => CreatorJson::GroupId(id.to_string()),
        };
        let request = CreateRequest {
            asset_type: asset.asset_type,
            display_name: asset.display_name,
            description: asset.description,
            creation_context: CreationContext { creator },
        };
        let request = serde_json::to_vec(&request).map_err(|error| Error::InvalidResponse(error.to_string()))?;
        let (content, body) = multipart(&[
            Part { name: "request", file: None, data: &request },
            Part { name: "fileContent", file: Some((file_name, content_type)), data: file },
        ]);
        let created = self.send(key, Auth::Header, Method::POST, "/assets/v1/assets", Some((&content, &body)))?;
        let operation: Operation =
            serde_json::from_slice(&created).map_err(|error| Error::InvalidResponse(error.to_string()))?;
        let asset: Asset = serde_json::from_value(self.finish(key, operation)?)
            .map_err(|error| Error::InvalidResponse(error.to_string()))?;
        let moderation = asset.moderation_result.and_then(|result| result.moderation_state);
        let id = asset.asset_id.parse().map_err(|_| Error::InvalidResponse("an upload without an asset ID".into()))?;
        Ok(Uploaded { id, moderation })
    }

    /// Polls an asset operation until Roblox has processed it, and returns the asset.
    fn finish(&self, key: &ApiKey, operation: Operation) -> Result<Value, Error> {
        let operation_path = format!("/assets/v1/operations/{}", enc(&operation.operation_id));
        let mut first = Some(operation);
        self.poll(UPLOAD_LIMIT, || match first.take() {
            Some(operation) => operation.finished(),
            None => self.get::<Operation>(key, &operation_path)?.finished(),
        })
    }

    /// An asset as Roblox describes it: type, name, description, owner, moderation, state
    /// (`Active` or `Archived`) and latest revision.
    pub fn get_asset(&self, key: &ApiKey, asset_id: u64) -> Result<Value, Error> {
        self.get(key, &format!("/assets/v1/assets/{asset_id}"))
    }

    /// An asset's versions, newest first, up to 50 per page; each with its path
    /// (`assets/{id}/versions/{n}`), time and moderation.
    pub fn list_asset_versions(
        &self,
        key: &ApiKey,
        asset_id: u64,
        page_token: Option<&str>,
    ) -> Result<Page<Value>, Error> {
        let mut path = format!("/assets/v1/assets/{asset_id}/versions?maxPageSize=50");
        if let Some(page_token) = page_token {
            path.push_str(&format!("&pageToken={}", enc(page_token)));
        }
        let list: Versions = self.get(key, &path)?;
        Ok(Page { items: list.asset_versions, next_page_token: token(list.next_page_token) })
    }

    /// Changes an asset's name or description, or uploads a new version of its file, and waits
    /// for Roblox to process it. Returns the asset.
    pub fn update_asset(&self, key: &ApiKey, asset_id: u64, change: &AssetChange) -> Result<Value, Error> {
        let mut request = json!({"assetId": asset_id});
        let mut mask = Vec::new();
        if let Some(name) = change.display_name {
            request["displayName"] = json!(name);
            mask.push("displayName");
        }
        if let Some(description) = change.description {
            request["description"] = json!(description);
            mask.push("description");
        }
        let request = serde_json::to_vec(&request).map_err(|error| Error::InvalidResponse(error.to_string()))?;
        let mut parts = vec![Part { name: "request", file: None, data: &request }];
        if let Some((file_name, content_type, data)) = change.file {
            parts.push(Part { name: "fileContent", file: Some((file_name, content_type)), data });
        }
        let (content, body) = multipart(&parts);
        let mut path = format!("/assets/v1/assets/{asset_id}");
        if !mask.is_empty() {
            path.push_str(&format!("?updateMask={}", enc(&mask.join(","))));
        }
        let sent = self.send(key, Auth::Header, Method::PATCH, &path, Some((&content, &body)))?;
        let operation: Operation =
            serde_json::from_slice(&sent).map_err(|error| Error::InvalidResponse(error.to_string()))?;
        self.finish(key, operation)
    }

    /// Makes `version` the asset's latest again, as a new version. Returns that version.
    pub fn rollback_asset(&self, key: &ApiKey, asset_id: u64, version: u64) -> Result<Value, Error> {
        let path = format!("/assets/v1/assets/{asset_id}/versions:rollback");
        let body = json!({"assetVersion": format!("assets/{asset_id}/versions/{version}")});
        self.send_json(key, Method::POST, &path, &body)
    }

    /// Archives an asset, so it stops loading in experiences and leaves the Creator Store, or with
    /// `restore`, brings an archived one back. Returns the asset.
    pub fn archive_asset(&self, key: &ApiKey, asset_id: u64, restore: bool) -> Result<Value, Error> {
        let verb = if restore { "restore" } else { "archive" };
        self.send_json(key, Method::POST, &format!("/assets/v1/assets/{asset_id}:{verb}"), &json!({}))
    }

    /// Lets the experience use `assets`, which the key's owner must own or be allowed to share.
    /// Roblox never takes a grant to an experience back. Sent 50 at a time, the most one request takes.
    pub fn grant_asset_use(&self, key: &ApiKey, universe_id: u64, assets: &[u64]) -> Result<Granted, Error> {
        let mut all = Granted::default();
        for batch in assets.chunks(50) {
            let grant = Grant {
                subject_type: "Universe",
                subject_id: universe_id.to_string(),
                action: "Use",
                requests: batch.iter().map(|&asset_id| GrantOne { asset_id, grant_to_dependencies: false }).collect(),
            };
            let granted: Granted =
                self.send_json(key, Method::PATCH, "/asset-permissions-api/v1/assets/permissions", &grant)?;
            all.success_asset_ids.extend(granted.success_asset_ids);
            all.errors.extend(granted.errors);
        }
        Ok(all)
    }
}
