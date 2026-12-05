//! Client tests against a local server that answers with canned responses.

use std::collections::BTreeSet;
use std::sync::mpsc;
use std::thread;

use serde_json::{Value, json};

use crate::{ApiKey, AssetType, Client, Creator, Error, NewAsset, Reach, Store};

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
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let port = server.server_addr().to_ip().unwrap().port();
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

    let entry =
        client.set_entry(&ApiKey::new(FAKE_KEY), &store, "Player_1", &json!({ "coins": 5 }), &[1], None).unwrap();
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
        json!({ "value": { "coins": 5 }, "users": ["users/1"] })
    );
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
    let (client, _seen) = serve(vec![(400, vec![], echo)]);
    let key = ApiKey::new(FAKE_KEY);

    let error = client.get_entry(&key, &Store::new(123456, "PlayerData"), "Player_1").unwrap_err();
    assert!(matches!(&error, Error::Http { status: 400, message } if message == "bad key [key]"));
    for text in [error.to_string(), format!("{error:?}"), format!("{key:?}")] {
        assert!(!text.contains(FAKE_KEY), "{text}");
    }
}

#[test]
fn upload_asset_sends_a_multipart_form_and_polls_the_operation() {
    let (mut client, seen) = serve(vec![
        (200, vec![], json!({ "path": "operations/op1", "operationId": "op1", "done": false }).to_string()),
        (200, vec![], json!({ "operationId": "op1", "done": true, "response": { "assetId": "777" } }).to_string()),
    ]);
    client.poll_interval = std::time::Duration::ZERO;
    let asset =
        NewAsset { asset_type: AssetType::Decal, display_name: "Logo", description: "", creator: Creator::Group(42) };

    let id = client.upload_asset(&ApiKey::new(FAKE_KEY), &asset, "logo.png", "image/png", b"PNGDATA").unwrap();
    assert_eq!(id, 777);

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
    assert_eq!(client.group_name(7), Err(Error::NotFound));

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
