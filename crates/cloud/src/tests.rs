//! Client tests against a local server that answers with canned responses.

use std::collections::BTreeSet;
use std::sync::mpsc;
use std::thread;

use serde_json::{Value, json};

use crate::{ApiKey, AssetType, Ban, Client, Creator, Error, ItemKind, ItemUpdate, NewAsset, Reach, Store};

const FAKE_KEY: &str = "FAKE-KEY-0123456789abcdef";

/// A request the server saw.
struct Seen {
    method: String,
    url: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Seen {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(key, _)| key.eq_ignore_ascii_case(name)).map(|(_, value)| value.as_str())
    }
}

/// A canned response: status, extra headers, body.
type Canned = (u16, Vec<(&'static str, &'static str)>, String);

/// Serves `responses` in order, one per request, and reports each request it saw.
/// Returns a client pointed at it.
fn serve(responses: Vec<Canned>) -> (Client, mpsc::Receiver<Seen>) {
    serve_at(|_| responses)
}

/// `serve`, with responses made from the server's port, for answers that name its URL.
fn serve_at(responses: impl FnOnce(u16) -> Vec<Canned>) -> (Client, mpsc::Receiver<Seen>) {
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let port = server.server_addr().to_ip().unwrap().port();
    let responses = responses(port);
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        for (status, headers, body) in responses {
            let mut request = server.recv().unwrap();
            let mut bytes = Vec::new();
            request.as_reader().read_to_end(&mut bytes).unwrap();
            sender
                .send(Seen {
                    method: request.method().to_string(),
                    url: request.url().to_owned(),
                    headers: request.headers().iter().map(|h| (h.field.to_string(), h.value.to_string())).collect(),
                    body: bytes,
                })
                .unwrap();
            let mut response = tiny_http::Response::from_string(body).with_status_code(status);
            for (name, value) in headers {
                response.add_header(tiny_http::Header::from_bytes(name, value).unwrap());
            }
            request.respond(response).unwrap();
        }
    });
    (Client::with_base_url(format!("http://127.0.0.1:{port}")), receiver)
}

#[test]
fn introspect_reads_the_key_and_what_it_reaches() {
    let answer = json!({
        "name": "Hangar key",
        "authorizedUserId": 234,
        "scopes": [
            { "name": "universe-datastores.objects", "operations": ["read", "update"],
              "universeDatastores": [{ "universeId": "123456", "datastoreName": "PlayerData" }] },
            { "name": "universe-places", "operations": ["write"], "universeIds": ["654321"] },
            { "name": "asset", "operations": ["write"], "userIds": ["*"] }
        ],
        "enabled": true,
        "expired": false,
        "expirationTimeUtc": "2026-01-01T12:00:00.000Z"
    });
    let (client, seen) = serve(vec![(200, vec![], answer.to_string())]);

    let info = client.introspect(&ApiKey::new(FAKE_KEY)).unwrap();
    assert_eq!(info.name, "Hangar key");
    assert_eq!(info.authorized_user_id, Some(234));
    assert!(info.enabled && !info.expired);
    assert_eq!(info.expiration_time_utc.as_deref(), Some("2026-01-01T12:00:00.000Z"));
    assert_eq!(info.scopes[0].operations, ["read", "update"]);
    assert_eq!(info.reach(), Reach::Universes(BTreeSet::from([123456, 654321])));

    // The key travels in the body here, and only there.
    let request = seen.recv().unwrap();
    assert_eq!((request.method.as_str(), request.url.as_str()), ("POST", "/api-keys/v1/introspect"));
    assert_eq!(request.header("x-api-key"), None);
    assert_eq!(serde_json::from_slice::<Value>(&request.body).unwrap(), json!({ "apiKey": FAKE_KEY }));
}

#[test]
fn set_entry_sends_the_documented_request() {
    let answer = json!({ "id": "Player_1", "value": { "coins": 5 }, "etag": "e1", "revisionId": "r1" });
    let (client, seen) = serve(vec![(200, vec![], answer.to_string())]);
    let store = Store::new(123456, "Player Data").scope("global");

    let key = ApiKey::new(FAKE_KEY);
    let entry = client.set_entry(&key, &store, "Player_1", &json!({ "coins": 5 }), &[1], None, Some("e0")).unwrap();
    assert_eq!(entry.value, json!({ "coins": 5 }));

    let request = seen.recv().unwrap();
    assert_eq!(request.method, "PATCH");
    assert_eq!(
        request.url,
        "/cloud/v2/universes/123456/data-stores/Player%20Data/scopes/global/entries/Player_1?allowMissing=true"
    );
    assert_eq!(request.header("x-api-key"), Some(FAKE_KEY));
    assert_eq!(request.header("content-type"), Some("application/json"));
    assert_eq!(
        serde_json::from_slice::<Value>(&request.body).unwrap(),
        json!({ "etag": "e0", "value": { "coins": 5 }, "users": ["users/1"] })
    );
}

#[test]
fn deletes_and_revisions_address_the_entry() {
    let revisions = json!({ "dataStoreEntries": [
        { "id": "Player_1@r2", "revisionId": "r2", "revisionCreateTime": "2026-01-02T00:00:00Z", "state": "ACTIVE" }
    ], "nextPageToken": "next" });
    let (client, seen) = serve(vec![
        (200, vec![], String::new()),
        (200, vec![], revisions.to_string()),
        (200, vec![], json!({ "id": "Player_1@r2", "value": 3 }).to_string()),
    ]);
    let (key, store) = (ApiKey::new(FAKE_KEY), Store::new(123456, "PlayerData"));

    client.delete_entry(&key, &store, "Player 1").unwrap();
    let page = client.list_revisions(&key, &store, "Player_1", None).unwrap();
    assert_eq!((page.items[0].revision_id.as_str(), page.next_page_token.as_deref()), ("r2", Some("next")));
    assert_eq!(client.get_revision(&key, &store, "Player_1", "r2").unwrap().value, json!(3));

    let urls: Vec<_> = seen.try_iter().map(|s| format!("{} {}", s.method, s.url)).collect();
    let entries = "/cloud/v2/universes/123456/data-stores/PlayerData/entries";
    assert_eq!(
        urls,
        [
            format!("DELETE {entries}/Player%201"),
            format!("GET {entries}/Player_1:listRevisions?maxPageSize=100"),
            format!("GET {entries}/Player_1@r2"),
        ]
    );
}

#[test]
fn products_and_passes_share_one_shape() {
    let passes = json!({ "gamePasses": [
        { "gamePassId": 9, "name": "VIP", "iconAssetId": 0, "isForSale": true,
          "priceInformation": { "defaultPriceInRobux": 100 }, "isManagedPricingEnabled": false }
    ]});
    let created = json!({ "productId": 7, "name": "Gems", "iconImageAssetId": 55, "isManagedPricingEnabled": true });
    let (client, seen) = serve(vec![(200, vec![], passes.to_string()), (200, vec![], created.to_string())]);
    let key = ApiKey::new(FAKE_KEY);

    let page = client.list_items(&key, 123456, ItemKind::Pass, None).unwrap();
    let pass = &page.items[0];
    assert_eq!((pass.id, pass.price_in_robux, pass.icon_asset_id), (9, Some(100), None), "0 is no icon");
    let fields = ItemUpdate {
        name: Some("Gems".into()),
        price_in_robux: Some(25),
        icon: Some(("gem.png", "image/png", b"PNG")),
        ..ItemUpdate::default()
    };
    let product = client.create_item(&key, 123456, ItemKind::Product, &fields).unwrap();
    assert_eq!((product.id, product.icon_asset_id, product.managed_pricing), (7, Some(55), true));

    let list = seen.recv().unwrap();
    assert_eq!(list.url, "/game-passes/v1/universes/123456/game-passes/creator?pageSize=50");
    let create = seen.recv().unwrap();
    assert_eq!(
        (create.method.as_str(), create.url.as_str()),
        ("POST", "/developer-products/v2/universes/123456/developer-products")
    );
    let body = String::from_utf8(create.body).unwrap();
    for part in [
        "name=\"name\"\r\n\r\nGems\r\n",
        "name=\"price\"\r\n\r\n25\r\n",
        "name=\"imageFile\"; filename=\"gem.png\"\r\nContent-Type: image/png\r\n\r\nPNG\r\n",
    ] {
        assert!(body.contains(part), "{part:?} in {body}");
    }
    assert!(!body.contains("isForSale"), "fields left out are not sent");
}

#[test]
fn a_name_is_looked_for_on_every_page() {
    let first = json!({ "developerProducts": [{ "productId": 1, "name": "Coins" }], "nextPageToken": "p2" });
    let second = json!({ "developerProducts": [{ "productId": 2, "name": "Gems" }] });
    let (client, seen) = serve(vec![(200, vec![], first.to_string()), (200, vec![], second.to_string())]);
    let key = ApiKey::new(FAKE_KEY);

    let found = client.item_named(&key, 123456, ItemKind::Product, "gems").unwrap();
    assert_eq!(found.map(|item| item.id), Some(2));
    assert!(seen.iter().nth(1).unwrap().url.ends_with("&pageToken=p2"));
}

#[test]
fn settings_patches_name_cleared_fields_in_the_mask() {
    let (client, seen) = serve(vec![
        (200, vec![], json!({ "voiceChatEnabled": true }).to_string()),
        (200, vec![], "{}".into()),
        (200, vec![], json!({ "universeId": 123456 }).to_string()),
    ]);
    let key = ApiKey::new(FAKE_KEY);
    let changes = json!({ "voiceChatEnabled": true, "privateServerPriceRobux": null });

    client.update_universe(&key, 123456, changes.as_object().unwrap()).unwrap();
    client.publish_message(&key, 123456, "Shutdown", "in 5").unwrap();
    assert_eq!(client.place_universe(654321).unwrap(), 123456);

    let patch = seen.recv().unwrap();
    let (path, mask) = patch.url.split_once("?updateMask=").unwrap();
    assert_eq!((patch.method.as_str(), path), ("PATCH", "/cloud/v2/universes/123456"));
    let mask: BTreeSet<&str> = mask.split("%2C").collect();
    assert_eq!(mask, BTreeSet::from(["voiceChatEnabled", "privateServerPriceRobux"]));
    // A null leaves the body, so Roblox clears the field the mask names.
    assert_eq!(serde_json::from_slice::<Value>(&patch.body).unwrap(), json!({ "voiceChatEnabled": true }));
    let message = seen.recv().unwrap();
    assert_eq!(message.url, "/cloud/v2/universes/123456:publishMessage");
    assert_eq!(
        serde_json::from_slice::<Value>(&message.body).unwrap(),
        json!({ "topic": "Shutdown", "message": "in 5" })
    );
    let lookup = seen.recv().unwrap();
    assert_eq!((lookup.url.as_str(), lookup.header("x-api-key")), ("/universes/v1/places/654321/universe", None));
}

#[test]
fn rate_limit_retries_then_succeeds() {
    let (client, seen) = serve(vec![
        (429, vec![("Retry-After", "0")], String::new()),
        (200, vec![], json!({ "dataStores": [{ "id": "PlayerData" }], "nextPageToken": "" }).to_string()),
    ]);

    let page = client.list_data_stores(&ApiKey::new(FAKE_KEY), 123456, None, None).unwrap();
    assert_eq!(page.items, ["PlayerData"]);
    assert_eq!(page.next_page_token, None);
    assert_eq!(seen.try_iter().count(), 2);
}

#[test]
fn errors_never_carry_the_key() {
    // A server that echoes the key back in its error message.
    let echo = json!({ "code": "INVALID_ARGUMENT", "message": format!("bad key {FAKE_KEY}") }).to_string();
    let denied = json!({ "code": "PERMISSION_DENIED", "message": format!("no access for {FAKE_KEY}") }).to_string();
    let (client, _seen) = serve(vec![(400, vec![], echo), (403, vec![], denied)]);
    let key = ApiKey::new(FAKE_KEY);

    let error = client.get_entry(&key, &Store::new(123456, "PlayerData"), "Player_1").unwrap_err();
    assert!(matches!(&error, Error::Http { status: 400, message } if message == "bad key [key]"));
    for text in [error.to_string(), format!("{error:?}"), format!("{key:?}")] {
        assert!(!text.contains(FAKE_KEY), "{text}");
    }
    // A 403 keeps what Roblox said failed, scrubbed the same way.
    let forbidden = client.get_entry(&key, &Store::new(123456, "PlayerData"), "Player_1").unwrap_err();
    assert_eq!(forbidden.to_string(), "The key lacks this permission or experience: no access for [key]");
    assert!(!forbidden.moderated());
    // A moderated owner is no key problem, so it is not told as one.
    let moderated = Error::Forbidden(r#"{"errors":[{"code":0,"message":"User is moderated"}]}"#.into());
    assert!(moderated.moderated() && moderated.to_string().starts_with("Roblox refuses the key's owner"));
}

#[test]
fn upload_asset_sends_a_multipart_form_and_polls_the_operation() {
    let done = json!({ "operationId": "op1", "done": true,
        "response": { "assetId": "777", "moderationResult": { "moderationState": "Reviewing" } } });
    let (mut client, seen) = serve(vec![
        (200, vec![], json!({ "path": "operations/op1", "operationId": "op1", "done": false }).to_string()),
        (200, vec![], done.to_string()),
    ]);
    client.poll_interval = std::time::Duration::ZERO;
    let asset =
        NewAsset { asset_type: AssetType::Decal, display_name: "Logo", description: "", creator: Creator::Group(42) };

    let uploaded = client.upload_asset(&ApiKey::new(FAKE_KEY), &asset, "logo.png", "image/png", b"PNGDATA").unwrap();
    assert_eq!((uploaded.id, uploaded.moderation.as_deref()), (777, Some("Reviewing")));

    let create = seen.recv().unwrap();
    assert_eq!((create.method.as_str(), create.url.as_str()), ("POST", "/assets/v1/assets"));
    let boundary = create.header("content-type").unwrap().strip_prefix("multipart/form-data; boundary=").unwrap();
    let body = String::from_utf8(create.body.clone()).unwrap();
    let request =
        r#"{"assetType":"Decal","displayName":"Logo","description":"","creationContext":{"creator":{"groupId":"42"}}}"#;
    assert_eq!(
        body,
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"request\"\r\n\r\n{request}\r\n\
             --{boundary}\r\nContent-Disposition: form-data; name=\"fileContent\"; filename=\"logo.png\"\r\n\
             Content-Type: image/png\r\n\r\nPNGDATA\r\n--{boundary}--\r\n"
        )
    );
    assert_eq!(seen.recv().unwrap().url, "/assets/v1/operations/op1");
}

#[test]
fn grants_bans_and_ordered_entries_send_the_documented_requests() {
    let granted = json!({ "successAssetIds": [5], "errors": [{ "assetId": 6, "code": "PermissionDenied" }] });
    let (client, seen) = serve(vec![
        (200, vec![], granted.to_string()),
        (200, vec![], json!({ "gameJoinRestriction": { "active": true } }).to_string()),
        (200, vec![], json!({ "path": "x", "id": "ann", "value": 12.0 }).to_string()),
    ]);
    let key = ApiKey::new(FAKE_KEY);

    let grant = client.grant_asset_use(&key, 99, &[5, 6]).unwrap();
    assert_eq!((grant.success_asset_ids, grant.errors[0].asset_id), (vec![5], 6));
    let sent = seen.recv().unwrap();
    assert_eq!((sent.method.as_str(), sent.url.as_str()), ("PATCH", "/asset-permissions-api/v1/assets/permissions"));
    let body: Value = serde_json::from_slice(&sent.body).unwrap();
    assert_eq!(
        body,
        json!({ "subjectType": "Universe", "subjectId": "99", "action": "Use", "requests": [
            { "assetId": 5, "grantToDependencies": false }, { "assetId": 6, "grantToDependencies": false }] })
    );

    let ban =
        Ban { duration_secs: Some(3600), display_reason: "Cheating", private_reason: "Speed hack", ..Ban::default() };
    client.set_ban(&key, 99, 7, Some(&ban)).unwrap();
    let sent = seen.recv().unwrap();
    assert_eq!(sent.url, "/cloud/v2/universes/99/user-restrictions/7?updateMask=gameJoinRestriction");
    let body: Value = serde_json::from_slice(&sent.body).unwrap();
    assert_eq!(
        body["gameJoinRestriction"],
        json!({ "active": true, "duration": "3600s", "displayReason": "Cheating", "privateReason": "Speed hack",
            "excludeAltAccounts": false })
    );

    // An ordered entry's scope is always named, and its value comes back whole.
    let entry = client.increment_ordered(&key, &Store::new(99, "Wins"), "ann", 2).unwrap();
    assert_eq!(entry.value, 12);
    let sent = seen.recv().unwrap();
    assert_eq!(sent.url, "/cloud/v2/universes/99/ordered-data-stores/Wins/scopes/global/entries/ann:increment");
    assert_eq!(sent.body, br#"{"amount":2}"#);
}

#[test]
fn a_grant_of_more_than_fifty_assets_goes_in_batches_roblox_takes() {
    let (client, seen) = serve(vec![
        (200, vec![], json!({ "successAssetIds": [1] }).to_string()),
        (200, vec![], json!({ "successAssetIds": [51] }).to_string()),
    ]);
    let assets: Vec<u64> = (1..=51).collect();
    let grant = client.grant_asset_use(&ApiKey::new(FAKE_KEY), 99, &assets).unwrap();
    assert_eq!(grant.success_asset_ids, vec![1, 51]);
    let sizes: Vec<usize> = (0..2)
        .map(|_| {
            serde_json::from_slice::<Value>(&seen.recv().unwrap().body).unwrap()["requests"].as_array().unwrap().len()
        })
        .collect();
    assert_eq!(sizes, vec![50, 1]);
}

#[test]
fn a_secret_is_sealed_and_created_when_missing() {
    let secret = crypto_box::SecretKey::generate(&mut crypto_box::aead::OsRng);
    let public = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, secret.public_key().as_bytes());
    let (client, seen) = serve(vec![
        (200, vec![], json!({ "id": "public-key", "secret": public, "key_id": "k1" }).to_string()),
        (404, vec![], json!({ "title": "Not Found" }).to_string()),
        (201, vec![], json!({ "id": "API_TOKEN", "domain": "*.example.com" }).to_string()),
    ]);
    client.set_secret(&ApiKey::new(FAKE_KEY), 99, "API_TOKEN", "hunter2", Some("*.example.com")).unwrap();

    assert_eq!(seen.recv().unwrap().url, "/cloud/v2/universes/99/secrets/public-key");
    let update = seen.recv().unwrap();
    assert_eq!((update.method.as_str(), update.url.as_str()), ("PATCH", "/cloud/v2/universes/99/secrets/API_TOKEN"));
    let create = seen.recv().unwrap();
    assert_eq!((create.method.as_str(), create.url.as_str()), ("POST", "/cloud/v2/universes/99/secrets"));
    let body: Value = serde_json::from_slice(&create.body).unwrap();
    assert_eq!(
        (&body["id"], &body["key_id"], &body["domain"]),
        (&json!("API_TOKEN"), &json!("k1"), &json!("*.example.com"))
    );
    // Only the experience's private key opens the value.
    let sealed =
        base64::Engine::decode(&base64::engine::general_purpose::STANDARD, body["secret"].as_str().unwrap()).unwrap();
    assert_eq!(secret.unseal(&sealed).unwrap(), b"hunter2");
}

#[test]
fn experiences_and_names_come_from_the_public_apis_without_a_key() {
    let games = json!({ "data": [
        { "id": 123456, "name": "MyGame", "creator": { "id": 7, "name": "Studio Group", "type": "Group" } },
        { "id": 654321, "name": " \n" },
        { "id": 999, "name": "Not asked for" },
        { "name": "No id" }
    ]});
    let (client, seen) = serve(vec![
        (200, vec![], games.to_string()),
        (200, vec![], json!({ "id": 234, "name": "Builder", "displayName": "B" }).to_string()),
        (404, vec![], String::new()),
    ]);

    let found = client.experiences(&[123456, 654321]).unwrap();
    assert_eq!(found.keys().copied().collect::<Vec<_>>(), [123456], "nameless and unasked entries are skipped");
    assert_eq!(found[&123456].creator, Some((crate::Owner::Group(7), Some("Studio Group".into()))));
    assert_eq!(client.user_name(234).unwrap(), "Builder");
    assert_eq!(client.group_name(7), Err(Error::NotFound(String::new())));

    let urls: Vec<_> = seen.try_iter().map(|s| (s.url.clone(), s.header("x-api-key").map(String::from))).collect();
    assert_eq!(
        urls,
        [
            ("/games/v1/games?universeIds=123456,654321".to_string(), None),
            ("/users/v1/users/234".into(), None),
            ("/groups/v1/groups/7".into(), None)
        ]
    );
}

#[test]
fn download_place_follows_the_location_without_the_key() {
    let (client, seen) = serve_at(|port| {
        let location = json!({ "location": format!("http://127.0.0.1:{port}/cdn/abc") });
        vec![(200, vec![], location.to_string()), (200, vec![], "<roblox!place".into())]
    });

    let place = client.download_place(&ApiKey::new(FAKE_KEY), 123456, Some(7)).unwrap();
    assert_eq!(place, b"<roblox!place");
    let urls: Vec<_> = seen.try_iter().map(|s| (s.url.clone(), s.header("x-api-key").map(String::from))).collect();
    assert_eq!(
        urls,
        [
            ("/asset-delivery-api/v1/assetId/123456/version/7".to_string(), Some(FAKE_KEY.to_string())),
            ("/cdn/abc".into(), None)
        ]
    );

    // The CDN may send it gzipped.
    let mut zipped = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    std::io::Write::write_all(&mut zipped, b"<roblox!place").unwrap();
    assert_eq!(crate::places::gunzip(zipped.finish().unwrap()).unwrap(), b"<roblox!place");
}
