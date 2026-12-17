//! Developer products and game passes, whose APIs differ only in paths and field names.
//! Docs: create.roblox.com/docs/cloud/reference/features/developer-products
//! (DeveloperProducts_ListDeveloperProductConfigsByUniverseV2, DeveloperProducts_GetDeveloperProductConfigV2,
//! DeveloperProducts_CreateDeveloperProductV2, DeveloperProducts_UpdateDeveloperProductV2) and
//! create.roblox.com/docs/cloud/reference/features/game-passes (GamePasses_ListGamePassConfigsByUniverse,
//! GamePasses_GetGamePassConfig, GamePasses_CreateGamePass, GamePasses_UpdateGamePass).

use serde::Deserialize;
use ureq::http::Method;

use crate::client::{Auth, Error, Page, Part, multipart, parse, push_query, token};
use crate::{ApiKey, Client};

/// What an experience sells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemKind {
    Product,
    Pass,
}

impl ItemKind {
    fn collection(self, universe_id: u64) -> String {
        match self {
            ItemKind::Product => format!("/developer-products/v2/universes/{universe_id}/developer-products"),
            ItemKind::Pass => format!("/game-passes/v1/universes/{universe_id}/game-passes"),
        }
    }
}

/// A developer product or game pass as its creator sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub id: u64,
    pub name: String,
    pub description: String,
    pub icon_asset_id: Option<u64>,
    pub is_for_sale: bool,
    pub price_in_robux: Option<u64>,
    /// Roblox's price optimization sets the price.
    pub managed_pricing: bool,
}

/// The fields to set. `None` leaves a field as it is; creating needs `name`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ItemUpdate<'a> {
    pub name: Option<String>,
    pub description: Option<String>,
    pub price_in_robux: Option<u64>,
    pub is_for_sale: Option<bool>,
    pub managed_pricing: Option<bool>,
    /// A PNG, JPEG or BMP for its icon, as (file name, content type, bytes).
    pub icon: Option<(&'a str, &'a str, &'a [u8])>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct List {
    #[serde(default, alias = "gamePasses")]
    developer_products: Vec<ItemJson>,
    next_page_token: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ItemJson {
    #[serde(alias = "gamePassId")]
    product_id: u64,
    #[serde(default)]
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default, alias = "iconAssetId")]
    icon_image_asset_id: Option<u64>,
    #[serde(default)]
    is_for_sale: bool,
    price_information: Option<PriceJson>,
    #[serde(default)]
    is_managed_pricing_enabled: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PriceJson {
    default_price_in_robux: Option<u64>,
}

impl From<ItemJson> for Item {
    fn from(item: ItemJson) -> Item {
        Item {
            id: item.product_id,
            name: item.name,
            description: item.description,
            // Roblox sends 0 for an item without an icon.
            icon_asset_id: item.icon_image_asset_id.filter(|id| *id != 0),
            is_for_sale: item.is_for_sale,
            price_in_robux: item.price_information.and_then(|price| price.default_price_in_robux),
            managed_pricing: item.is_managed_pricing_enabled,
        }
    }
}

impl ItemUpdate<'_> {
    /// The multipart form create and update take: only the fields that are set.
    fn form(&self) -> (String, Vec<u8>) {
        let price = self.price_in_robux.map(|price| price.to_string());
        let for_sale = self.is_for_sale.map(|for_sale| for_sale.to_string());
        let managed = self.managed_pricing.map(|managed| managed.to_string());
        let fields = [
            ("name", self.name.as_deref()),
            ("description", self.description.as_deref()),
            ("price", price.as_deref()),
            ("isForSale", for_sale.as_deref()),
            ("isManagedPricingEnabled", managed.as_deref()),
        ];
        let mut parts: Vec<Part> = fields
            .into_iter()
            .filter_map(|(name, value)| Some(Part { name, file: None, data: value?.as_bytes() }))
            .collect();
        if let Some((file_name, content_type, data)) = self.icon {
            parts.push(Part { name: "imageFile", file: Some((file_name, content_type)), data });
        }
        multipart(&parts)
    }
}

impl Client {
    /// An experience's developer products or game passes, one page at a time.
    pub fn list_items(
        &self,
        key: &ApiKey,
        universe_id: u64,
        kind: ItemKind,
        page_token: Option<&str>,
    ) -> Result<Page<Item>, Error> {
        let mut path = format!("{}/creator?pageSize=50", kind.collection(universe_id));
        push_query(&mut path, "&pageToken", page_token);
        let list: List = self.get(key, &path)?;
        let items = list.developer_products.into_iter().map(Item::from).collect();
        Ok(Page { items, next_page_token: token(list.next_page_token) })
    }

    /// The developer product or game pass named `name` (any case), among the first 1000.
    pub fn item_named(
        &self,
        key: &ApiKey,
        universe_id: u64,
        kind: ItemKind,
        name: &str,
    ) -> Result<Option<Item>, Error> {
        let mut page_token = None;
        for _ in 0..20 {
            let Page { items, next_page_token } = self.list_items(key, universe_id, kind, page_token.as_deref())?;
            if let Some(item) = items.into_iter().find(|item| item.name.eq_ignore_ascii_case(name)) {
                return Ok(Some(item));
            }
            match next_page_token {
                Some(next) => page_token = Some(next),
                None => break,
            }
        }
        Ok(None)
    }

    /// One developer product or game pass.
    pub fn get_item(&self, key: &ApiKey, universe_id: u64, kind: ItemKind, id: u64) -> Result<Item, Error> {
        self.get::<ItemJson>(key, &format!("{}/{id}/creator", kind.collection(universe_id))).map(Item::from)
    }

    /// Creates a developer product or game pass from `fields`, which must name it. Returns it.
    pub fn create_item(
        &self,
        key: &ApiKey,
        universe_id: u64,
        kind: ItemKind,
        fields: &ItemUpdate,
    ) -> Result<Item, Error> {
        let (content_type, body) = fields.form();
        let path = kind.collection(universe_id);
        let created = self.send(key, Auth::Header, Method::POST, &path, Some((&content_type, &body)))?;
        parse::<ItemJson>(&created).map(Item::from)
    }

    /// Changes the given fields of one developer product or game pass; the rest stay as they are.
    pub fn update_item(
        &self,
        key: &ApiKey,
        universe_id: u64,
        kind: ItemKind,
        id: u64,
        update: &ItemUpdate,
    ) -> Result<(), Error> {
        let (content_type, body) = update.form();
        let path = format!("{}/{id}", kind.collection(universe_id));
        self.send(key, Auth::Header, Method::PATCH, &path, Some((&content_type, &body)))?;
        Ok(())
    }
}
