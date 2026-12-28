//! Having another website pass some of its folders on to a site here.
//!
//! `example.com` stays where it is, and `/blog` and `/store` come from a site
//! on this platform. Whatever serves `example.com` has to pass those folders
//! on; [`code`] writes what to put there for the usual servers, and
//! [`Cloudflare`] sets it up by itself when the domain is at Cloudflare: a
//! Worker, and a route to it for every folder.
use pro_core::{ProError, Result};
use reqwest::{Method, StatusCode};
use serde_json::{json, Value};
use std::time::Duration;

use crate::forward::{KEY_HEADER, VISITOR_HEADER};

const WORKER: &str = include_str!("../assets/worker.js");

/// Everything the other website needs to know.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Passing {
    /// Its hostname: `www.example.com`.
    pub host: String,
    /// Where the site here is reached: `https://alice.sites.example.net`.
    pub origin: String,
    /// Folders that are the site's alone, without slashes: `blog`.
    pub own: Vec<String>,
    /// Folders it needs besides, where the other website may have files too.
    pub shared: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Server {
    Cloudflare,
    Nginx,
    Apache,
    Caddy,
}

impl Server {
    pub const ALL: [Server; 4] = [Server::Cloudflare, Server::Nginx, Server::Apache, Server::Caddy];

    pub fn slug(self) -> &'static str {
        match self {
            Server::Cloudflare => "cloudflare",
            Server::Nginx => "nginx",
            Server::Apache => "apache",
            Server::Caddy => "caddy",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Server::Cloudflare => "Cloudflare",
            Server::Nginx => "nginx",
            Server::Apache => "Apache",
            Server::Caddy => "Caddy",
        }
    }

    pub fn parse(slug: &str) -> Server {
        Server::ALL.into_iter().find(|s| s.slug() == slug).unwrap_or(Server::Cloudflare)
    }
}

impl Passing {
    fn all(&self) -> impl Iterator<Item = &String> {
        self.own.iter().chain(&self.shared)
    }

    /// The address patterns that go to the Worker. Cloudflare knows no “this
    /// folder and what is in it”, so `blog*` also catches `/blogging`; the
    /// Worker looks again and leaves that to the website.
    pub fn routes(&self) -> Vec<String> {
        let mut out: Vec<String> = self.all().map(|f| format!("{}/{f}*", self.host)).collect();
        out.push(format!("{}/sitemap-*", self.host));
        out
    }

    fn upstream(&self) -> &str {
        self.origin.split_once("://").map_or(self.origin.as_str(), |(_, host)| host)
    }

    /// `^/(blog|store)(/|$)`, for the servers that want an expression.
    fn expression(&self) -> String {
        let folders: Vec<String> = self.all().map(|f| f.replace('.', "\\.")).collect();
        format!("^/({})(/|$)", folders.join("|"))
    }
}

/// The Worker's script. Without a `key` it reads it from its secret,
/// `VUUUT_KEY`.
pub fn worker(p: &Passing, key: &str) -> String {
    // JSON is JavaScript, and its strings cannot end the line they are on.
    let put = |script: String, name: &str, value: Value| {
        let from = script.find(&format!("const {name} = ")).expect("the script has it");
        let to = from + script[from..].find(";\n").expect("and ends the line");
        format!("{}const {name} = {value}{}", &script[..from], &script[to..])
    };
    let script = put(WORKER.to_string(), "VUUUT", json!(p.origin));
    let script = put(script, "KEY", json!(key));
    let script = put(script, "FOLDERS", json!(p.own));
    put(script, "SHARED", json!(p.shared))
}

/// What to put into the other website's server.
pub fn code(server: Server, p: &Passing, key: &str) -> String {
    let (host, origin, upstream, folders) = (&p.host, &p.origin, p.upstream(), p.expression());
    match server {
        Server::Cloudflare => worker(p, key),
        Server::Nginx => format!(
            r#"# Inside the server {{ }} block of {host}, above its other location blocks.
location ~ "{folders}" {{
    proxy_pass {origin};
    proxy_http_version 1.1;
    proxy_ssl_server_name on;
    proxy_set_header Host {upstream};
    proxy_set_header {KEY_HEADER} "{key}";
    proxy_set_header {VISITOR_HEADER} $remote_addr;
    client_max_body_size 100m;
}}
"#
        ),
        Server::Apache => format!(
            r#"# Inside the <VirtualHost *:443> of {host}, above its other rewrite rules.
# Needs the modules: rewrite proxy proxy_http ssl headers
SSLProxyEngine On
ProxyPreserveHost Off
RewriteEngine On
RewriteRule "{folders}" "{origin}%{{REQUEST_URI}}" [P,L]
<LocationMatch "{folders}">
    RequestHeader set {KEY_HEADER} "{key}"
    RequestHeader set {VISITOR_HEADER} "expr=%{{REMOTE_ADDR}}"
</LocationMatch>
"#
        ),
        Server::Caddy => format!(
            r#"# Inside the {host} {{ }} block.
@vuuut path_regexp "{folders}"
handle @vuuut {{
    reverse_proxy {origin} {{
        header_up Host {upstream}
        header_up {KEY_HEADER} "{key}"
        header_up {VISITOR_HEADER} {{remote_host}}
    }}
}}
"#
        ),
    }
}

// ---------------------------------------------------------------------------
// Cloudflare
// ---------------------------------------------------------------------------

/// Cloudflare's page for making a token, with what is needed already chosen.
pub fn token_page() -> String {
    let permissions = json!([
        {"key": "workers_scripts", "type": "edit"},
        {"key": "workers_routes", "type": "edit"},
        {"key": "zone", "type": "read"},
        {"key": "dns", "type": "read"},
    ]);
    let encoded: String = form_urlencoded::Serializer::new(String::new())
        .append_pair("permissionGroupKeys", &permissions.to_string())
        .append_pair("accountId", "*")
        .append_pair("zoneId", "all")
        .append_pair("name", "Vuuut")
        .finish();
    format!("https://dash.cloudflare.com/profile/api-tokens?{encoded}")
}

/// What was made at Cloudflare, to change it or take it away again.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Made {
    pub account: String,
    pub zone: String,
    pub zone_name: String,
    pub script: String,
}

pub struct Cloudflare {
    base: String,
    token: String,
    client: reqwest::Client,
}

impl Cloudflare {
    pub fn new(token: &str) -> Result<Self> {
        Self::at("https://api.cloudflare.com/client/v4", token)
    }

    fn at(base: &str, token: &str) -> Result<Self> {
        let token = token.trim();
        if token.is_empty() || token.len() > 300 || !token.chars().all(|c| c.is_ascii_graphic()) {
            return Err(ProError::BadRequest("Paste the token exactly as Cloudflare shows it.".into()));
        }
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(25))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(ProError::internal)?;
        Ok(Self { base: base.into(), token: token.into(), client })
    }

    fn call(&self, method: Method, path: &str) -> reqwest::RequestBuilder {
        self.client.request(method, format!("{}{path}", self.base)).bearer_auth(&self.token)
    }

    /// `may` is the permission a refusal is about.
    async fn send(&self, request: reqwest::RequestBuilder, may: &str) -> Result<Value> {
        let response = request
            .send()
            .await
            .map_err(|_| ProError::Unavailable("Could not reach Cloudflare. Try again in a moment.".into()))?;
        let status = response.status();
        let body: Value = response.json().await.unwrap_or_default();
        if status.is_success() {
            return Ok(body);
        }
        if matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) || body["errors"][0]["code"] == 6003 {
            return Err(ProError::BadRequest(format!(
                "Cloudflare did not accept this token. It needs the permission “{may}”. Make a new one with the link here, which has all of them chosen."
            )));
        }
        let why = body["errors"][0]["message"].as_str().unwrap_or("no reason given");
        tracing::warn!(%status, "Cloudflare: {}", body["errors"]);
        Err(ProError::BadRequest(format!("Cloudflare refused: {why}")))
    }

    /// The domain at Cloudflare that `host` is in: its id, name and account.
    async fn zone(&self, host: &str) -> Result<Made> {
        let labels: Vec<&str> = host.split('.').collect();
        for from in 0..labels.len().saturating_sub(1) {
            let name = labels[from..].join(".");
            let found = self.send(self.call(Method::GET, "/zones").query(&[("name", &name)]), "Zone: Read").await?;
            let zone = &found["result"][0];
            let (Some(id), Some(account)) = (zone["id"].as_str(), zone["account"]["id"].as_str()) else { continue };
            if zone["status"].as_str().is_some_and(|s| s != "active") {
                return Err(ProError::BadRequest(format!(
                    "{name} is in this Cloudflare account but not active yet. Change its nameservers to Cloudflare’s first."
                )));
            }
            return Ok(Made { account: account.into(), zone: id.into(), zone_name: name, script: String::new() });
        }
        Err(ProError::BadRequest(format!("This token does not reach {host}. Make it in the Cloudflare account that has the domain.")))
    }

    /// Whether visitors of `host` come through Cloudflare. Its Workers see
    /// nobody otherwise. The record is the customer's whole website, so it is
    /// for them to change.
    async fn comes_through(&self, made: &Made, host: &str) -> Result<()> {
        let path = format!("/zones/{}/dns_records", made.zone);
        let mut names = vec![host.to_string()];
        if let Some((_, rest)) = host.split_once('.') {
            names.push(format!("*.{rest}"));
        }
        let mut found = false;
        for name in &names {
            let records = self.send(self.call(Method::GET, &path).query(&[("name", name.as_str()), ("per_page", "100")]), "DNS: Read").await?;
            for r in records["result"].as_array().into_iter().flatten() {
                if matches!(r["type"].as_str(), Some("A" | "AAAA" | "CNAME")) {
                    found = true;
                    if r["proxied"] == true {
                        return Ok(());
                    }
                }
            }
            if found {
                break;
            }
        }
        Err(ProError::BadRequest(if found {
            format!("At Cloudflare, {host} is set to “DNS only”. Open DNS there, edit the record of {host}, switch it to “Proxied” (the orange cloud) and try again.")
        } else {
            format!("There is no DNS record for {host} at Cloudflare. Type the address your website really uses, with or without www.")
        }))
    }

    async fn routes(&self, made: &Made) -> Result<Vec<Value>> {
        let all = self.send(self.call(Method::GET, &format!("/zones/{}/workers/routes", made.zone)), "Workers Routes: Edit").await?;
        Ok(all["result"].as_array().cloned().unwrap_or_default())
    }

    /// Put the Worker there, or replace it, and point exactly these folders
    /// at it. Another Worker's routes are left alone.
    pub async fn set_up(&self, p: &Passing, key: &str, script: &str) -> Result<Made> {
        let mut made = self.zone(&p.host).await?;
        made.script = script.into();
        self.comes_through(&made, &p.host).await?;

        let wanted = p.routes();
        let now = self.routes(&made).await?;
        let taken: Vec<&str> = now
            .iter()
            .filter(|r| r["script"] != script)
            .filter_map(|r| r["pattern"].as_str())
            .filter(|r| wanted.iter().any(|w| w == r))
            .collect();
        if !taken.is_empty() {
            return Err(ProError::Conflict(format!(
                "Another Worker at Cloudflare already answers {}. Remove its route there, or choose another folder here.",
                taken.join(", ")
            )));
        }

        self.upload(&made, p, key).await?;
        // The new ones first, so that nothing is without a Worker in between.
        let missing: Vec<&String> = wanted.iter().filter(|w| !now.iter().any(|r| r["pattern"] == ***w)).collect();
        let path = format!("/zones/{}/workers/routes", made.zone);
        for some in missing.chunks(6) {
            futures::future::try_join_all(some.iter().map(|pattern| {
                self.send(self.call(Method::POST, &path).json(&json!({"pattern": pattern, "script": script})), "Workers Routes: Edit")
            }))
            .await?;
        }
        let ours = now.iter().filter(|r| r["script"] == script && !wanted.iter().any(|w| r["pattern"] == **w));
        self.drop_routes(&made, ours).await?;
        Ok(made)
    }

    async fn upload(&self, made: &Made, p: &Passing, key: &str) -> Result<()> {
        let about = json!({
            "main_module": "worker.js",
            "compatibility_date": "2026-12-01",
            "bindings": [{"type": "secret_text", "name": "VUUUT_KEY", "text": key}],
        });
        let line = format!("vuuut{}", pro_core::ids::secret_token());
        let body = format!(
            "--{line}\r\nContent-Disposition: form-data; name=\"metadata\"\r\nContent-Type: application/json\r\n\r\n{about}\r\n\
             --{line}\r\nContent-Disposition: form-data; name=\"worker.js\"; filename=\"worker.js\"\r\nContent-Type: application/javascript+module\r\n\r\n{}\r\n\
             --{line}--\r\n",
            worker(p, "")
        );
        let request = self
            .call(Method::PUT, &format!("/accounts/{}/workers/scripts/{}", made.account, made.script))
            .header("content-type", format!("multipart/form-data; boundary={line}"))
            .body(body);
        self.send(request, "Workers Scripts: Edit").await.map(|_| ())
    }

    async fn drop_routes(&self, made: &Made, routes: impl Iterator<Item = &Value>) -> Result<()> {
        for id in routes.filter_map(|r| r["id"].as_str()) {
            let request = self.call(Method::DELETE, &format!("/zones/{}/workers/routes/{id}", made.zone));
            self.send(request, "Workers Routes: Edit").await?;
        }
        Ok(())
    }

    /// Take away what [`Self::set_up`] made. The folders are the website's
    /// again at once.
    pub async fn take_down(&self, made: &Made) -> Result<()> {
        let routes = self.routes(made).await?;
        self.drop_routes(made, routes.iter().filter(|r| r["script"] == made.script.as_str())).await?;
        let request = self.call(Method::DELETE, &format!("/accounts/{}/workers/scripts/{}", made.account, made.script));
        self.send(request, "Workers Scripts: Edit").await.map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::extract::{Path, Query, State};
    use axum::routing::{delete, get, put};
    use axum::{Json, Router};
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    fn passing() -> Passing {
        Passing {
            host: "www.example.com".into(),
            origin: "https://alice.sites.example.net".into(),
            own: vec!["blog".into(), "vuuut".into()],
            shared: vec!["content".into(), "forms/api".into(), ".vuuut".into()],
        }
    }

    #[test]
    fn the_worker_carries_the_folders_and_the_key_only_when_asked() {
        let w = worker(&passing(), "s3cret");
        assert!(w.contains("const VUUUT = \"https://alice.sites.example.net\";\n"), "{w}");
        assert!(w.contains("const KEY = \"s3cret\";\n"));
        assert!(w.contains("const FOLDERS = [\"blog\",\"vuuut\"];\n"));
        assert!(w.contains("const SHARED = [\"content\",\"forms/api\",\".vuuut\"];\n"));
        assert!(w.contains("export default"));
        assert!(worker(&passing(), "").contains("const KEY = \"\";\n"));
    }

    #[test]
    fn every_server_gets_the_key_the_visitor_and_the_folders() {
        for server in Server::ALL {
            let c = code(server, &passing(), "s3cret");
            for needed in ["s3cret", "alice.sites.example.net", "blog", "forms/api"] {
                assert!(c.contains(needed), "{} lacks {needed}: {c}", server.name());
            }
            assert!(c.to_lowercase().contains(VISITOR_HEADER), "{}", server.name());
            assert_eq!(Server::parse(server.slug()), server);
        }
        assert!(code(Server::Nginx, &passing(), "k").contains(r"^/(blog|vuuut|content|forms/api|\.vuuut)(/|$)"));
    }

    #[test]
    fn the_token_page_has_the_permissions_chosen() {
        let page = token_page();
        assert!(page.starts_with("https://dash.cloudflare.com/profile/api-tokens?permissionGroupKeys=%5B%7B%22key%22%3A%22workers_scripts%22"), "{page}");
        assert!(page.contains("&accountId=*&zoneId=all&name=Vuuut"), "{page}");
    }

    #[derive(Default)]
    struct Fake {
        routes: Vec<Value>,
        script: Option<String>,
        proxied: bool,
        next: usize,
    }
    type Shared = Arc<Mutex<Fake>>;

    /// As much of Cloudflare's API as is used here.
    async fn cloudflare(fake: Shared) -> Cloudflare {
        let ok = |v: Value| Json(json!({"success": true, "result": v}));
        let app = Router::new()
            .route("/zones", get(move |Query(q): Query<HashMap<String, String>>| async move {
                ok(if q["name"] == "example.com" { json!([{"id": "z1", "status": "active", "account": {"id": "a1"}}]) } else { json!([]) })
            }))
            .route("/zones/z1/dns_records", get(move |State(f): State<Shared>, Query(q): Query<HashMap<String, String>>| async move {
                let proxied = f.lock().unwrap().proxied;
                ok(if q["name"] == "www.example.com" { json!([{"type": "A", "proxied": proxied}]) } else { json!([]) })
            }))
            .route("/zones/z1/workers/routes", get(move |State(f): State<Shared>| async move { ok(json!(f.lock().unwrap().routes)) })
                .post(move |State(f): State<Shared>, Json(mut r): Json<Value>| async move {
                    let mut f = f.lock().unwrap();
                    f.next += 1;
                    r["id"] = json!(format!("r{}", f.next));
                    f.routes.push(r);
                    ok(json!({}))
                }))
            .route("/zones/z1/workers/routes/{id}", delete(move |State(f): State<Shared>, Path(id): Path<String>| async move {
                f.lock().unwrap().routes.retain(|r| r["id"] != id.as_str());
                ok(json!({}))
            }))
            .route("/accounts/a1/workers/scripts/vuuut-alice", put(move |State(f): State<Shared>, body: String| async move {
                f.lock().unwrap().script = Some(body);
                ok(json!({}))
            }).delete(move |State(f): State<Shared>| async move {
                f.lock().unwrap().script = None;
                ok(json!({}))
            }))
            .with_state(fake);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Cloudflare::at(&base, "token").unwrap()
    }

    fn patterns(fake: &Shared, script: &str) -> Vec<String> {
        let mut out: Vec<String> =
            fake.lock().unwrap().routes.iter().filter(|r| r["script"] == script).map(|r| r["pattern"].as_str().unwrap().into()).collect();
        out.sort();
        out
    }

    #[tokio::test]
    async fn it_is_set_up_changed_and_taken_away_without_touching_another_worker() {
        let fake: Shared = Arc::new(Mutex::new(Fake {
            routes: vec![json!({"id": "x", "pattern": "www.example.com/api*", "script": "theirs"})],
            proxied: true,
            ..Default::default()
        }));
        let cf = cloudflare(fake.clone()).await;
        let made = cf.set_up(&passing(), "s3cret", "vuuut-alice").await.unwrap();
        assert_eq!((made.account.as_str(), made.zone.as_str(), made.zone_name.as_str()), ("a1", "z1", "example.com"));
        let mut wanted = passing().routes();
        wanted.sort();
        assert_eq!(patterns(&fake, "vuuut-alice"), wanted);
        let sent = fake.lock().unwrap().script.clone().unwrap();
        assert!(sent.contains(r#""text":"s3cret""#) && sent.contains("const KEY = \"\";"), "the key is a secret, not in the script");

        // One folder fewer, one more.
        let changed = Passing { own: vec!["store".into(), "vuuut".into()], ..passing() };
        cf.set_up(&changed, "s3cret", "vuuut-alice").await.unwrap();
        let now = patterns(&fake, "vuuut-alice");
        assert!(now.contains(&"www.example.com/store*".to_string()) && !now.contains(&"www.example.com/blog*".to_string()), "{now:?}");
        assert_eq!(now.len(), wanted.len(), "nothing twice");

        cf.take_down(&made).await.unwrap();
        assert!(patterns(&fake, "vuuut-alice").is_empty() && fake.lock().unwrap().script.is_none());
        assert_eq!(patterns(&fake, "theirs"), ["www.example.com/api*"]);
    }

    #[tokio::test]
    async fn it_says_what_is_in_the_way() {
        let fake: Shared = Default::default();
        let cf = cloudflare(fake.clone()).await;
        let why = |r: Result<Made>| r.unwrap_err().to_string();
        assert!(why(cf.set_up(&passing(), "k", "vuuut-alice").await).contains("DNS only"));
        let elsewhere = Passing { host: "example.org".into(), ..passing() };
        assert!(why(cf.set_up(&elsewhere, "k", "vuuut-alice").await).contains("does not reach example.org"));
        {
            let mut f = fake.lock().unwrap();
            f.proxied = true;
            f.routes = vec![json!({"id": "x", "pattern": "www.example.com/blog*", "script": "theirs"})];
        }
        assert!(why(cf.set_up(&passing(), "k", "vuuut-alice").await).contains("www.example.com/blog*"));
        assert!(fake.lock().unwrap().script.is_none(), "nothing was put there");
        assert!(Cloudflare::new("two words").is_err());
    }
}
