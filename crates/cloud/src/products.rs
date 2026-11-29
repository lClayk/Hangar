//! Developer products.
//! Docs: create.roblox.com/docs/cloud/reference/features/developer-products
//! (DeveloperProducts_ListDeveloperProductConfigsByUniverseV2, DeveloperProducts_UpdateDeveloperProductV2).

use serde::Deserialize;
use ureq::http::Method;

use crate::client::{Auth, Error, Page, Part, enc, multipart, token};
use crate::{ApiKey, Client};

/// A developer product as its creator sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Product {
    pub product_id: u64,
    pub name: String,
    pub description: String,
    pub icon_image_asset_id: Option<u64>,
    pub is_for_sale: bool,
    pub price_in_robux: Option<u64>,
}

/// The fields to change. `None` leaves a field as it is.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProductUpdate {
    pub name: Option<String>,
    pub description: Option<String>,
    pub price_in_robux: Option<u64>,
    pub is_for_sale: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct List {
    #[serde(default)]
    developer_products: Vec<ProductJson>,
    next_page_token: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProductJson {
    product_id: u64,
    #[serde(default)]
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    icon_image_asset_id: Option<u64>,
    #[serde(default)]
    is_for_sale: bool,
    price_information: Option<PriceJson>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PriceJson {
    default_price_in_robux: Option<u64>,
}

impl Client {
    /// An experience's developer products, one page at a time.
    pub fn list_products(
        &self,
        key: &ApiKey,
        universe_id: u64,
        page_token: Option<&str>,
    ) -> Result<Page<Product>, Error> {
        let mut path = format!("/developer-products/v2/universes/{universe_id}/developer-products/creator?pageSize=50");
        if let Some(page_token) = page_token {
            path.push_str(&format!("&pageToken={}", enc(page_token)));
        }
        let list: List = self.get(key, &path)?;
        let items = list
            .developer_products
            .into_iter()
            .map(|product| Product {
                product_id: product.product_id,
                name: product.name,
                description: product.description,
                // Roblox sends 0 for a product without an icon.
                icon_image_asset_id: product.icon_image_asset_id.filter(|id| *id != 0),
                is_for_sale: product.is_for_sale,
                price_in_robux: product.price_information.and_then(|price| price.default_price_in_robux),
            })
            .collect();
        Ok(Page { items, next_page_token: token(list.next_page_token) })
    }

    /// Changes the given fields of one product; the rest stay as they are.
    pub fn update_product(
        &self,
        key: &ApiKey,
        universe_id: u64,
        product_id: u64,
        update: &ProductUpdate,
    ) -> Result<(), Error> {
        let price = update.price_in_robux.map(|price| price.to_string());
        let for_sale = update.is_for_sale.map(|for_sale| for_sale.to_string());
        let fields = [
            ("name", update.name.as_deref()),
            ("description", update.description.as_deref()),
            ("price", price.as_deref()),
            ("isForSale", for_sale.as_deref()),
        ];
        let parts: Vec<Part> = fields
            .into_iter()
            .filter_map(|(name, value)| Some(Part { name, file: None, data: value?.as_bytes() }))
            .collect();
        let (content_type, body) = multipart(&parts);
        let path = format!("/developer-products/v2/universes/{universe_id}/developer-products/{product_id}");
        self.send(key, Auth::Header, Method::PATCH, &path, Some((&content_type, &body)))?;
        Ok(())
    }
}
