//! Copies to a bucket and back, against a small store in this process.
use axum::body::Bytes;
use axum::extract::{Query, State};
use axum::http::{Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use pro_provision::offsite::Bucket;
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct Store {
    files: BTreeMap<String, Vec<u8>>,
    parts: BTreeMap<u32, Vec<u8>>,
    /// Refuse this many requests first, as a busy store does.
    busy: u32,
}

type Shared = Arc<Mutex<Store>>;

async fn handle(State(s): State<Shared>, method: Method, uri: Uri, Query(q): Query<HashMap<String, String>>, headers: axum::http::HeaderMap, body: Bytes) -> Response {
    let mut s = s.lock().unwrap();
    if s.busy > 0 {
        s.busy -= 1;
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    if !headers["authorization"].to_str().unwrap().contains("Credential=good/") {
        return (StatusCode::FORBIDDEN, "<Error><Code>InvalidAccessKeyId</Code></Error>").into_response();
    }
    let Some(key) = uri.path().strip_prefix("/backups") else {
        return (StatusCode::NOT_FOUND, "<Error><Code>NoSuchBucket</Code></Error>").into_response();
    };
    let key = key.trim_start_matches('/').to_string();
    match (method, q.contains_key("uploads"), q.get("uploadId")) {
        (Method::POST, true, _) => "<R><UploadId>u1</UploadId></R>".into_response(),
        (Method::PUT, _, Some(_)) => {
            let n: u32 = q["partNumber"].parse().unwrap();
            s.parts.insert(n, body.to_vec());
            ([("etag", format!("\"{n}\""))], "").into_response()
        }
        (Method::POST, _, Some(_)) => {
            let whole = std::mem::take(&mut s.parts).into_values().flatten().collect();
            s.files.insert(key, whole);
            "<R></R>".into_response()
        }
        (Method::PUT, ..) => {
            s.files.insert(key, body.to_vec());
            StatusCode::OK.into_response()
        }
        (Method::DELETE, ..) => {
            s.files.remove(&key);
            StatusCode::NO_CONTENT.into_response()
        }
        (Method::GET, ..) if key.is_empty() => {
            let prefix = q.get("prefix").cloned().unwrap_or_default();
            s.files.keys().filter(|k| k.starts_with(&prefix)).map(|k| format!("<Contents><Key>{k}</Key></Contents>")).collect::<String>().into_response()
        }
        (Method::GET, ..) => match s.files.get(&key) {
            Some(f) => f.clone().into_response(),
            None => (StatusCode::NOT_FOUND, "<Error><Code>NoSuchKey</Code></Error>").into_response(),
        },
        _ => StatusCode::METHOD_NOT_ALLOWED.into_response(),
    }
}

async fn world() -> (Bucket, Shared, std::path::PathBuf) {
    let store = Shared::default();
    let app = axum::Router::new().fallback(handle).with_state(store.clone()).layer(axum::extract::DefaultBodyLimit::disable());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let dir = std::env::temp_dir().join(format!("pro-offsite-{}", pro_core::ids::object_id()));
    std::fs::create_dir_all(&dir).unwrap();
    let bucket = Bucket { endpoint, bucket: "backups".into(), region: "auto".into(), access_key: "good".into(), secret_key: "s".into() };
    (bucket, store, dir)
}

#[tokio::test]
async fn a_copy_comes_back_the_same_and_is_unreadable_in_between() {
    let (b, store, dir) = world().await;
    let file = dir.join("site.zip");
    std::fs::write(&file, b"members: ada@example.com").unwrap();
    store.lock().unwrap().busy = 1;
    b.put_file("sites/a/1.vbk", &file, "pass").await.unwrap();
    let kept = store.lock().unwrap().files["sites/a/1.vbk"].clone();
    assert!(!kept.windows(3).any(|w| w == b"ada"), "readable by whoever holds the bucket");

    let back = dir.join("back.zip");
    b.get_file("sites/a/1.vbk", &back, "pass").await.unwrap();
    assert_eq!(std::fs::read(&back).unwrap(), b"members: ada@example.com");
    std::fs::remove_file(&back).unwrap();
    assert!(b.get_file("sites/a/1.vbk", &back, "wrong").await.unwrap_err().to_string().contains("password"));
    assert!(!back.exists(), "nothing half-opened is left behind");

    assert_eq!(b.list("sites/").await.unwrap(), ["sites/a/1.vbk"]);
    b.delete("sites/a/1.vbk").await.unwrap();
    assert!(b.list("").await.unwrap().is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn a_large_copy_goes_in_parts() {
    let (b, store, dir) = world().await;
    let file = dir.join("big.zip");
    let plain: Vec<u8> = (0..70 * 1024 * 1024u32).map(|i| (i % 249) as u8).collect();
    std::fs::write(&file, &plain).unwrap();
    let size = b.put_file("sites/a/big.vbk", &file, "pass").await.unwrap();
    assert_eq!(store.lock().unwrap().files["sites/a/big.vbk"].len() as u64, size);
    let back = dir.join("back.zip");
    b.get_file("sites/a/big.vbk", &back, "pass").await.unwrap();
    assert!(std::fs::read(&back).unwrap() == plain);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn the_connection_test_says_what_is_wrong() {
    let (b, store, dir) = world().await;
    b.check("pass", &dir).await.unwrap();
    assert!(store.lock().unwrap().files.is_empty(), "it cleans up after itself");
    let wrong = Bucket { access_key: "bad".into(), ..b.clone() };
    assert!(wrong.check("pass", &dir).await.unwrap_err().to_string().contains("refused the keys"));
    let missing = Bucket { bucket: "nowhere".into(), ..b };
    assert!(missing.check("pass", &dir).await.unwrap_err().to_string().contains("no bucket called nowhere"));
    let _ = std::fs::remove_dir_all(&dir);
}
