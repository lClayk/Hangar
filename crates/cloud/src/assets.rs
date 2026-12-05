//! Asset uploads.
//! Docs: create.roblox.com/docs/cloud/reference/features/assets (Assets_CreateAsset,
//! Assets_GetOperation) and create.roblox.com/docs/cloud/guides/usage-assets (types and limits).

use std::time::Duration;

use serde::{Deserialize, Serialize};
use ureq::http::Method;

use crate::client::{Auth, Error, Part, enc, multipart};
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
    response: Option<Asset>,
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
    fn finished(self) -> Result<Option<Uploaded>, Error> {
        if !self.done {
            return Ok(None);
        }
        if let Some(error) = self.error {
            return Err(Error::Failed(error.message));
        }
        let asset = self.response.and_then(|asset| {
            let moderation = asset.moderation_result.and_then(|result| result.moderation_state);
            Some(Uploaded { id: asset.asset_id.parse().ok()?, moderation })
        });
        asset.map(Some).ok_or_else(|| Error::InvalidResponse("a finished upload without an asset ID".into()))
    }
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
        let operation_path = format!("/assets/v1/operations/{}", enc(&operation.operation_id));
        let mut first = Some(operation);
        self.poll(UPLOAD_LIMIT, || match first.take() {
            Some(operation) => operation.finished(),
            None => self.get::<Operation>(key, &operation_path)?.finished(),
        })
    }
}
