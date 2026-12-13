//! The Creator Store from the agent's side: search, an asset's details and its thumbnail, through
//! Roblox's public web APIs, which need no key. Previewing and inserting run in Studio (`studio`).

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;
use serde_json::Value;
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};

const TOOLBOX: &str = "https://apis.roblox.com/toolbox-service/v2";
const THUMBNAILS: &str = "https://thumbnails.roblox.com/v1/assets";
/// The Roblox account's user ID, for assets Roblox made.
const ROBLOX_USER: u64 = 1;
/// Characters of a description a search shows.
const SEARCH_DESCRIPTION: usize = 160;

/// `asset search`'s arguments.
#[derive(Deserialize)]
pub struct Search {
    pub query: Option<String>,
    #[serde(rename = "type", default)]
    pub kind: Option<String>,
    pub sort: Option<String>,
    #[serde(default)]
    pub roblox: bool,
    pub limit: Option<u32>,
    /// The next page, as an earlier search's answer names it.
    pub page: Option<String>,
}

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .user_agent("Hangar")
        .http_status_as_error(false)
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_recv_response(Some(Duration::from_secs(30)))
        .tls_config(
            TlsConfig::builder().provider(TlsProvider::NativeTls).root_certs(RootCerts::PlatformVerifier).build(),
        )
        .build()
        .into()
}

/// GET `url` with `query` and its JSON answer.
fn get(url: &str, query: &[(&str, String)]) -> Result<Value, String> {
    let mut request = agent().get(url);
    for (key, value) in query {
        request = request.query(key, value);
    }
    let mut response = request.call().map_err(|e| format!("Roblox did not answer: {e}"))?;
    let status = response.status();
    let body = response.body_mut().read_to_string().map_err(|e| format!("Roblox's answer did not arrive: {e}"))?;
    if status.as_u16() == 404 {
        return Err("Roblox has no such asset in the Creator Store: it is gone, private, or never was one.".into());
    }
    if !status.is_success() {
        let text: String = body.chars().take(200).collect();
        return Err(format!("Roblox answered {status}: {text}"));
    }
    serde_json::from_str(&body).map_err(|e| format!("Roblox's answer is not JSON: {e}"))
}

/// The Creator Store's name for a search type: Image searches decals, as the Toolbox does.
fn category(kind: &str) -> Result<&'static str, String> {
    Ok(match kind.to_ascii_lowercase().as_str() {
        "model" => "Model",
        "audio" => "Audio",
        "decal" | "image" => "Decal",
        "meshpart" | "mesh" => "MeshPart",
        "video" => "Video",
        "fontfamily" | "font" => "FontFamily",
        "plugin" => "Plugin",
        _ => return Err("type is model, audio, decal, image, meshpart, video, fontfamily or plugin".into()),
    })
}

fn sort(sort: &str) -> Result<&'static str, String> {
    Ok(match sort {
        "relevance" => "Relevance",
        "trending" => "Trending",
        "top" => "Top",
        "audio_duration" => "AudioDuration",
        "created" => "CreateTime",
        "updated" => "UpdatedTime",
        "ratings" => "Ratings",
        _ => return Err("sort is relevance, trending, top, audio_duration, created, updated or ratings".into()),
    })
}

/// Search the Creator Store: a line per asset, its id first, as insert and preview take it.
pub fn search(args: Search) -> Result<String, String> {
    let kind = category(args.kind.as_deref().unwrap_or("model"))?;
    let (size, page) = page_of(args.page, args.limit);
    let mut query = vec![("searchCategoryType", kind.to_string()), ("maxPageSize", size.to_string())];
    if let Some(text) = args.query.filter(|q| !q.trim().is_empty()) {
        query.push(("query", text));
    }
    if let Some(order) = &args.sort {
        query.push(("sortCategory", sort(order)?.to_string()));
    }
    if args.roblox {
        query.push(("userId", ROBLOX_USER.to_string()));
    }
    if let Some(page) = page {
        query.push(("pageToken", page));
    }
    Ok(search_text(&get(&format!("{TOOLBOX}/assets:search"), &query)?, size))
}

/// The page size and Roblox's token for a search. A page Hangar named is `size:token`, as Roblox
/// refuses a token asked for with another page size; the size then wins over `limit`.
fn page_of(page: Option<String>, limit: Option<u32>) -> (u32, Option<String>) {
    let page = page.filter(|page| !page.is_empty());
    let named = page.as_deref().and_then(|page| page.split_once(':'));
    let (size, page) = match named.and_then(|(size, token)| Some((size.parse::<u32>().ok()?, token))) {
        Some((size, token)) => (Some(size), Some(token.to_string())),
        None => (limit, page),
    };
    (size.unwrap_or(20).clamp(1, 100), page)
}

fn search_text(found: &Value, size: u32) -> String {
    let assets = found["creatorStoreAssets"].as_array().map(Vec::as_slice).unwrap_or_default();
    if assets.is_empty() {
        return "Nothing found.".into();
    }
    let total = found["totalResults"].as_u64().unwrap_or(assets.len() as u64);
    let mut out = format!("{total} found, {} shown (id: name, by creator, votes):", assets.len());
    for entry in assets {
        let asset = &entry["asset"];
        let _ = write!(out, "\n{}: {}", asset["id"], text(&asset["name"]));
        if let Some(creator) = entry["creator"]["name"].as_str() {
            let _ = write!(out, ", by {creator}");
        }
        if let Some(votes) = votes(&entry["voting"]) {
            let _ = write!(out, ", {votes}");
        }
        if let Some(seconds) = asset["durationSeconds"].as_f64().filter(|s| *s > 0.0) {
            let _ = write!(out, ", {seconds:.1} s");
        }
        let description = text(&asset["description"]).split_whitespace().collect::<Vec<_>>().join(" ");
        if !description.is_empty() {
            let short: String = description.chars().take(SEARCH_DESCRIPTION).collect();
            let more = if short.len() < description.len() { "..." } else { "" };
            let _ = write!(out, "\n  {short}{more}");
        }
    }
    if let Some(next) = found["nextPageToken"].as_str().filter(|next| !next.is_empty()) {
        let _ = write!(out, "\nMore: search again with page {size}:{next}");
    }
    out
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}

/// "93% of 1200 votes", when the asset shows votes.
fn votes(voting: &Value) -> Option<String> {
    let count = voting["voteCount"].as_u64().filter(|count| *count > 0)?;
    let percent = voting["upVotePercent"].as_u64().unwrap_or(0);
    Some(format!("{percent}% of {count} votes"))
}

/// One asset's details: name, creator, type, when it was made and updated, votes, price, description.
pub fn details(asset: u64) -> Result<String, String> {
    Ok(details_text(&get(&format!("{TOOLBOX}/assets/{asset}"), &[])?))
}

fn details_text(found: &Value) -> String {
    let asset = &found["asset"];
    let mut out = format!("{}: {}", asset["id"], text(&asset["name"]));
    let creator = &found["creator"];
    if let Some(name) = creator["name"].as_str() {
        let verified = if creator["verified"].as_bool() == Some(true) { ", verified" } else { "" };
        let _ = write!(out, "\nCreator: {name}{verified}");
    }
    let fields =
        [("Type", &asset["categoryPath"]), ("Created", &asset["createTime"]), ("Updated", &asset["updateTime"])];
    for (label, value) in fields {
        if let Some(value) = value.as_str() {
            let _ = write!(out, "\n{label}: {value}");
        }
    }
    if let Some(votes) = votes(&found["voting"]) {
        let _ = write!(out, "\nVotes: {votes}");
    }
    if let Some(price) = price(&found["creatorStoreProduct"]) {
        let _ = write!(out, "\nPrice: {price}");
    }
    let description = text(&asset["description"]).trim();
    if !description.is_empty() {
        let _ = write!(out, "\nDescription: {description}");
    }
    out
}

/// "Free", "2.99 USD" or "not for sale", from a Creator Store product (its price is a significand
/// and a power of ten).
fn price(product: &Value) -> Option<String> {
    let purchasable = product["purchasable"].as_bool()?;
    let price = &product["purchasePrice"];
    let quantity = &price["quantity"];
    Some(match (purchasable, quantity["significand"].as_i64().unwrap_or(0)) {
        (false, _) => "not for sale".into(),
        (true, 0) => "Free".into(),
        (true, significand) => {
            let amount = significand as f64 * 10f64.powi(quantity["exponent"].as_i64().unwrap_or(0) as i32);
            format!("{amount:.2} {}", text(&price["currencyCode"]))
        }
    })
}

/// The asset's thumbnail, `size` 150x150, 420x420 (default) or 768x432, saved as a PNG in `folder`.
pub fn thumbnail(asset: u64, size: Option<&str>, folder: &Path) -> Result<PathBuf, String> {
    let size = size.unwrap_or("420x420");
    if !["150x150", "420x420", "768x432"].contains(&size) {
        return Err("size is 150x150, 420x420 or 768x432".into());
    }
    let query = [("assetIds", asset.to_string()), ("size", size.to_string()), ("format", "Png".to_string())];
    let found = get(THUMBNAILS, &query)?;
    let entry = &found["data"][0];
    let url = match (entry["state"].as_str(), entry["imageUrl"].as_str()) {
        (Some("Completed"), Some(url)) => url.to_string(),
        (state, _) => return Err(format!("Roblox has no thumbnail for {asset} ({})", state.unwrap_or("none"))),
    };
    let mut response = agent().get(&url).call().map_err(|e| format!("The thumbnail did not download: {e}"))?;
    let png = response.body_mut().read_to_vec().map_err(|e| format!("The thumbnail did not download: {e}"))?;
    std::fs::create_dir_all(folder).map_err(|e| format!("Could not make {}: {e}", folder.display()))?;
    let path = folder.join(format!("asset-{asset}-{size}.png"));
    std::fs::write(&path, png).map_err(|e| format!("Could not write {}: {e}", path.display()))?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn search_results_read_as_a_line_per_asset_with_its_id_first() {
        let found = json!({"totalResults": 40, "nextPageToken": "abc", "creatorStoreAssets": [{
            "asset": {"id": 123456, "name": "Wooden Door", "description": "A door.\nOpens  both ways."},
            "creator": {"name": "MyStudio"},
            "voting": {"voteCount": 200, "upVotePercent": 91}}]});
        assert_eq!(
            search_text(&found, 15),
            "40 found, 1 shown (id: name, by creator, votes):\n123456: Wooden Door, by MyStudio, 91% of 200 votes\n  \
             A door. Opens both ways.\nMore: search again with page 15:abc"
        );
        // The next page keeps the size its token was made for, whatever limit comes with it.
        assert_eq!(page_of(Some("15:MV8x_5e".into()), Some(40)), (15, Some("MV8x_5e".into())));
        assert_eq!(page_of(Some("MV8x_5e".into()), Some(40)), (40, Some("MV8x_5e".into())));
        assert_eq!(page_of(Some(String::new()), None), (20, None));
        assert_eq!(category("Image").unwrap(), "Decal");
        assert!(sort("newest").is_err());
    }

    #[test]
    fn details_tell_a_free_asset_from_a_paid_one() {
        let details = |significand: i64, exponent: i64| {
            let quantity = json!({"significand": significand, "exponent": exponent});
            details_text(&json!({"asset": {"id": 123456, "name": "Wooden Door"}, "creatorStoreProduct": {
                "purchasable": true, "purchasePrice": {"currencyCode": "USD", "quantity": quantity}}}))
        };
        assert_eq!(details(0, 0), "123456: Wooden Door\nPrice: Free");
        assert_eq!(details(2_990_000_000, -9), "123456: Wooden Door\nPrice: 2.99 USD");
    }
}
