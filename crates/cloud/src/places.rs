//! Place publishing.
//! Docs: create.roblox.com/docs/cloud/reference/features/places (Places_CreatePlaceVersionApiKey)
//! and create.roblox.com/docs/cloud/guides/usage-place-publishing.

use std::path::Path;

use serde::Deserialize;
use ureq::http::Method;

use crate::client::{Auth, Error};
use crate::{ApiKey, Client};

/// A place file's format, which sets the upload's content type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaceFormat {
    /// `.rbxl`
    Binary,
    /// `.rbxlx`
    Xml,
}

impl PlaceFormat {
    /// The format a file's extension names, if it is a place file.
    pub fn from_path(path: &Path) -> Option<Self> {
        let extension = path.extension()?.to_str()?.to_ascii_lowercase();
        match extension.as_str() {
            "rbxl" => Some(PlaceFormat::Binary),
            "rbxlx" => Some(PlaceFormat::Xml),
            _ => None,
        }
    }

    fn content_type(self) -> &'static str {
        match self {
            PlaceFormat::Binary => "application/octet-stream",
            PlaceFormat::Xml => "application/xml",
        }
    }
}

/// `Saved` keeps the new version unpublished; `Published` also makes it live.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VersionType {
    Saved,
    Published,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Created {
    version_number: u64,
}

impl Client {
    /// Uploads a place file as a new version and returns its version number.
    pub fn publish_place(
        &self,
        key: &ApiKey,
        universe_id: u64,
        place_id: u64,
        format: PlaceFormat,
        file: &[u8],
        version_type: VersionType,
    ) -> Result<u64, Error> {
        let version_type = match version_type {
            VersionType::Saved => "Saved",
            VersionType::Published => "Published",
        };
        let path = format!("/universes/v1/{universe_id}/places/{place_id}/versions?versionType={version_type}");
        let body = self.send(key, Auth::Header, Method::POST, &path, Some((format.content_type(), file)))?;
        let created: Created =
            serde_json::from_slice(&body).map_err(|error| Error::InvalidResponse(error.to_string()))?;
        Ok(created.version_number)
    }
}
