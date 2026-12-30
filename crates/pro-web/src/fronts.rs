//! A site in folders of another website.
//!
//! `example.com` is WordPress, or anything else, on somebody else's server.
//! `example.com/blog` and `example.com/store` are one site here, with one
//! admin. The other website passes those folders on to the site's address on
//! this platform, together with a key; the edge takes a request with that key
//! as one for `example.com` ([`at_the_door`]) and sends everybody who comes
//! without it there.
//!
//! The site moves only when every folder has been seen to arrive ([`look`]).
//! Until then it stays where it was, so nothing is broken while somebody is
//! still working on their server.
use axum::body::Body;
use axum::extract::{Path, Query, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use hmac::{Hmac, Mac};
use pro_core::secret_box::SecretBox;
use pro_core::{ids, ProError, Result, StaffRole, Tenant};
use pro_db::fronts::{self as rows, Front};
use pro_proxy::forward::{KEY_HEADER, VISITOR_HEADER};
use pro_proxy::passing_on::{self, Cloudflare, Made, Passing, Server};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use crate::client_ip::ClientAddr;
use crate::here::{Fields, Here, Side};
use crate::owner_site::Part;
use crate::reply::{self, redirect_with};
use crate::state::{AppState, News};
use crate::view::{self, attr, esc, BannerKind, Flash};

/// Asked for in every folder, to see whether it arrives. Answered by the edge.
const CHECK: &str = "/.vuuut-check";
/// The same for the folder a site with a password is unlocked in.
pub const CHECK_UNLOCK: &str = "/.vuuut/.vuuut-check";

// ---------------------------------------------------------------------------
// At the edge
// ---------------------------------------------------------------------------

/// What a request turns out to be, for a site that is or will be in another
/// website.
pub enum Door {
    /// From the other website: it is for this hostname.
    Through(String),
    Answer(Response),
    /// Nothing to do with it.
    Usual,
}

fn inside(path: &str, folder: &str) -> bool {
    path.strip_prefix('/').and_then(|p| p.strip_prefix(folder)).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// Proof that a check was answered here, to somebody who knew the key.
fn answer_to(key_hash: &str, nonce: &str) -> String {
    let mut mac = Hmac::<sha2::Sha256>::new_from_slice(key_hash.as_bytes()).expect("any length of key");
    mac.update(nonce.as_bytes());
    hex::encode(mac.finalize().into_bytes())
}

pub async fn at_the_door(state: &AppState, tenant: &Tenant, request: &mut Request, client: &mut ClientAddr) -> Result<Door> {
    // Copied out first: a `&Request` held across an await is not `Send`.
    let (key, visitor) = {
        let text = |name: &str| request.headers().get(name).and_then(|v| v.to_str().ok()).map(str::trim).unwrap_or("").to_string();
        (text(KEY_HEADER), text(VISITOR_HEADER))
    };
    let uri = request.uri().clone();
    let reads = matches!(*request.method(), axum::http::Method::GET | axum::http::Method::HEAD);

    let Some(front) = rows::get(&state.db, &tenant.id).await? else { return Ok(Door::Usual) };
    let checking = uri.path().ends_with(CHECK);
    if key.is_empty() && !checking {
        return Ok(if front.is_live { Door::Answer(send_there(state, &front, &uri, reads)) } else { Door::Usual });
    }
    if !ids::constant_time_eq(&ids::sha256_hex(&key), &front.key_hash) {
        // Not sent there: that is where it comes from, and it would go round
        // for ever.
        let said = "The key that came with this request is not the one of this site. Copy the code from the dashboard again.\n";
        return Ok(Door::Answer((StatusCode::FORBIDDEN, [("x-vuuut-check", "key"), ("cache-control", "no-store")], said).into_response()));
    }
    if checking {
        let nonce = uri.query().and_then(|q| q.strip_prefix("n=")).unwrap_or("").to_string();
        return Ok(Door::Answer(([("cache-control", "no-store")], answer_to(&front.key_hash, &nonce)).into_response()));
    }

    // From here on it is a visitor of the other website, at the address it
    // says. Written where the edge reads it from, whether or not something
    // stands in front of the edge.
    let headers = request.headers_mut();
    for name in ["x-forwarded-for", "x-real-ip", "forwarded"] {
        headers.remove(name);
    }
    if let Ok(ip) = visitor.parse::<IpAddr>() {
        client.0 = Some(SocketAddr::new(ip, 0));
        if let Ok(value) = HeaderValue::from_str(&ip.to_string()) {
            headers.insert("x-forwarded-for", value);
        }
    }
    let scheme = if state.config.public_tls() { "https" } else { "http" };
    headers.insert("x-forwarded-proto", HeaderValue::from_static(scheme));
    Ok(Door::Through(state.config.public_authority(&front.host)))
}

/// To the same page on the other website. An address from before the blog
/// moved into its folder is found in it.
fn send_there(state: &AppState, front: &Front, uri: &axum::http::Uri, reads: bool) -> Response {
    let folders = Folders::of(&front.folders);
    let path = uri.path();
    let known = folders.own.iter().chain(&folders.shared).any(|f| inside(path, f));
    let path = match front.wanted["blog"].as_str() {
        _ if known => path.to_string(),
        Some(blog) => format!("/{blog}{path}"),
        None => start_of(front),
    };
    let query = uri.query().map(|q| format!("?{q}")).unwrap_or_default();
    // For now, not for good: this can be turned off again.
    let status = if reads { StatusCode::FOUND } else { StatusCode::TEMPORARY_REDIRECT };
    let to = format!("{}{path}{query}", state.config.public_origin(&front.host));
    match HeaderValue::from_str(&to) {
        Ok(to) => (status, [(header::LOCATION, to)], Body::empty()).into_response(),
        Err(_) => StatusCode::BAD_REQUEST.into_response(),
    }
}

/// The first page of the site in the other website.
fn start_of(front: &Front) -> String {
    let first = front.folders["own"][0].as_str().unwrap_or("");
    if first.is_empty() { "/".into() } else { format!("/{first}/") }
}

/// Where a site begins: `/`, or its first folder in another website.
pub async fn start(state: &AppState, tenant: &Tenant) -> String {
    match rows::get(&state.db, &tenant.id).await {
        Ok(Some(front)) if front.is_live => start_of(&front),
        _ => "/".into(),
    }
}

// ---------------------------------------------------------------------------
// The folders
// ---------------------------------------------------------------------------

/// What somebody chose.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Wanted {
    /// The blog's folder, when it is shown at all.
    blog: Option<String>,
    /// Each chosen app's folder.
    apps: BTreeMap<String, String>,
    /// Single pages, such as `about`.
    pages: Vec<String>,
}

/// What the other website has to pass on.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Folders {
    own: Vec<String>,
    shared: Vec<String>,
}

impl Folders {
    fn of(v: &Value) -> Folders {
        serde_json::from_value(v.clone()).unwrap_or_default()
    }

    /// From what the site says it uses (`GET /.vuuut/platform/folders`).
    fn made_of(site: &Value, w: &Wanted) -> Result<Folders> {
        let shared: Vec<String> = strings(&site["shared"]).into_iter().chain([".vuuut".to_string()]).collect();
        let mut own: Vec<String> = Vec::new();
        let mut add = |folder: String| -> Result<()> {
            if let Some(s) = shared.iter().find(|s| inside(&format!("/{folder}"), s) || inside(&format!("/{s}"), &folder)) {
                return Err(ProError::BadRequest(format!("Vuuut needs the folder “{s}” for itself. Choose another one than “{folder}”.")));
            }
            if own.contains(&folder) {
                return Err(ProError::BadRequest(format!("“{folder}” is chosen twice. Each needs a folder of its own.")));
            }
            own.push(folder);
            Ok(())
        };
        if let Some(blog) = &w.blog {
            add(blog.clone())?;
        }
        for app in site["apps"].as_array().into_iter().flatten() {
            let Some(folder) = app["key"].as_str().and_then(|k| w.apps.get(k)) else { continue };
            let now = strings(&app["folders"]);
            if app["can_move"] == true {
                add(folder.clone())?;
                // The products can be outside the store. When they are in it,
                // they move with it, and the site does not list them.
                for more in now.into_iter().skip(1) {
                    add(more)?;
                }
            } else {
                for f in now {
                    add(f)?;
                }
            }
        }
        for page in &w.pages {
            add(page.clone())?;
        }
        if own.is_empty() {
            return Err(ProError::BadRequest("Choose the blog or at least one app.".into()));
        }
        // What is in a folder that is passed on already need not be said.
        let whole = own.clone();
        own.retain(|f| !whole.iter().any(|w| w != f && inside(&format!("/{f}"), w)));
        // The admin's own folder and the APIs' are never the other website's.
        let (admin, shared): (Vec<String>, Vec<String>) = {
            let first = shared[0].clone();
            shared.into_iter().partition(|s| *s == first || s == "vuuut")
        };
        own.extend(admin);
        Ok(Folders { own, shared })
    }
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array().into_iter().flatten().filter_map(|s| s.as_str().map(str::to_string)).collect()
}

/// A folder as typed: `/Blog/` is `blog`.
fn folder(typed: &str) -> Result<String> {
    let clean = typed.trim().trim_matches('/').to_lowercase();
    let fine = !clean.is_empty()
        && clean.len() <= 80
        && clean.split('/').count() <= 3
        && clean.split('/').all(|s| !s.is_empty() && !s.starts_with('-') && s.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'));
    if fine {
        return Ok(clean);
    }
    Err(ProError::BadRequest(format!("“{}” cannot be a folder. Use letters, numbers and dashes, such as blog or company/news.", typed.trim())))
}

fn wanted_from(form: &Fields, site: &Value) -> Result<Wanted> {
    let mut w = Wanted::default();
    if form.has("blog") {
        w.blog = Some(folder(&form.get("blog_at"))?);
    }
    for app in apps_on(site) {
        let key = app["key"].as_str().unwrap_or("");
        if form.has(&format!("app_{key}")) {
            let at = if app["can_move"] == true { folder(&form.get(&format!("at_{key}")))? } else { String::new() };
            w.apps.insert(key.into(), at);
        }
    }
    for page in form.get("pages").split(|c: char| c.is_whitespace() || c == ',').filter(|p| !p.is_empty()) {
        let page = folder(page)?;
        if !w.pages.contains(&page) {
            w.pages.push(page);
        }
    }
    if w.pages.len() > 30 {
        return Err(ProError::BadRequest("At most 30 pages can be added.".into()));
    }
    Ok(w)
}

fn apps_on(site: &Value) -> impl Iterator<Item = &Value> {
    site["apps"].as_array().into_iter().flatten().filter(|a| a["on"] == true)
}

/// The other website's hostname, however it was typed.
async fn host_from(state: &AppState, typed: &str) -> Result<String> {
    let typed = typed.trim();
    let typed = typed.split_once("://").map_or(typed, |(_, rest)| rest);
    let host = pro_db::domains::validate_hostname(typed.split(['/', '?', '#']).next().unwrap_or(""))?;
    let here = host == state.config.host() || state.hosts.is_tenant_zone(&host);
    let known = pro_db::domains::find_by_host(&state.db, &host).await?.is_some_and(|d| d.status == pro_core::DomainStatus::Active);
    if here || known {
        return Err(ProError::BadRequest(format!(
            "{host} is on this platform already. This is for a website on another server. To use {host} for this site alone, add it as a domain."
        )));
    }
    Ok(host)
}

// ---------------------------------------------------------------------------
// Looking whether it works
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Report {
    pub asked: usize,
    /// The folders that do not arrive, and what happens instead.
    pub wrong: Vec<(String, String)>,
}

impl Report {
    fn is_fine(&self) -> bool {
        self.asked > 0 && self.wrong.is_empty()
    }

    fn of(front: &Front) -> Report {
        serde_json::from_value(front.report.clone()).unwrap_or_default()
    }
}

/// Ask the other website for a page in every folder, and see which arrive.
async fn look(state: &AppState, front: &Front) -> Result<Report> {
    use futures::StreamExt;
    let folders = Folders::of(&front.folders);
    let all: Vec<String> = folders.own.into_iter().chain(folders.shared).collect();
    let origin = state.config.public_origin(&front.host);
    // The address was typed by a customer: see `hooks`.
    let url = crate::hooks::parse(state, &origin)?;
    let to = crate::hooks::look_up(state, &url).await?;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(12))
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .resolve_to_addrs(url.host_str().unwrap_or(""), &to)
        .build()
        .map_err(ProError::internal)?;
    let asked = all.len();
    let found: Vec<(String, Option<String>)> = futures::stream::iter(all)
        .map(|folder| {
            let (client, front, origin) = (&client, front, &origin);
            async move {
                let why = one(client, front, origin, &folder).await.err();
                (folder, why)
            }
        })
        .buffered(8)
        .collect()
        .await;
    Ok(Report { asked, wrong: found.into_iter().filter_map(|(f, why)| Some((f, why?))).collect() })
}

async fn one(client: &reqwest::Client, front: &Front, origin: &str, folder: &str) -> std::result::Result<(), String> {
    let nonce = ids::secret_token();
    let mut answer = client
        .get(format!("{origin}/{folder}{CHECK}?n={nonce}"))
        .header("user-agent", "Mozilla/5.0 (compatible; Vuuut-Pro; folder check)")
        .header("cache-control", "no-cache")
        .send()
        .await
        .map_err(|e| if e.is_timeout() { "no answer in 12 seconds".to_string() } else { "could not connect".to_string() })?;
    let status = answer.status().as_u16();
    if answer.headers().get("x-vuuut-check").is_some() {
        return Err("the key is wrong or missing".into());
    }
    if let Some(to) = answer.headers().get(header::LOCATION).and_then(|v| v.to_str().ok()) {
        let elsewhere = to.split_once("://").and_then(|(_, rest)| rest.split(['/', '?']).next()).filter(|h| *h != front.host);
        return Err(match elsewhere {
            Some(h) => format!("the website sends visitors on to {h}"),
            None => "the website sends visitors on to another page".into(),
        });
    }
    let expected = answer_to(&front.key_hash, &nonce);
    let mut said: Vec<u8> = Vec::new();
    while let Ok(Some(piece)) = answer.chunk().await {
        said.extend_from_slice(&piece);
        if said.len() > 200 {
            break;
        }
    }
    if status == 200 && std::str::from_utf8(&said).is_ok_and(|s| ids::constant_time_eq(s.trim(), &expected)) {
        return Ok(());
    }
    Err(format!("your website answered itself ({status}), so nothing passes it on yet"))
}

/// Look, and keep what was found. `tries` is for a change that takes a moment
/// to be everywhere, as at Cloudflare.
async fn look_and_keep(state: &AppState, front: &mut Front, tries: usize) -> Result<Report> {
    let mut report = look(state, front).await?;
    for _ in 1..tries {
        if report.is_fine() {
            break;
        }
        tokio::time::sleep(Duration::from_secs(3)).await;
        report = look(state, front).await?;
    }
    front.report = serde_json::to_value(&report)?;
    // The column holds a few thousand characters. Many wrong folders have the
    // same reason anyway.
    if front.report.to_string().len() > 4000 {
        front.report = serde_json::to_value(Report { asked: report.asked, wrong: report.wrong.iter().take(20).cloned().collect() })?;
    }
    front.checked_at = Some(pro_core::now_iso());
    rows::save(&state.db, front).await?;
    Ok(report)
}

/// For the health of a site: what is wrong, or `None` when it is not in
/// another website.
pub async fn health(state: &AppState, tenant: &Tenant) -> Result<Option<(String, String)>> {
    let Some(mut front) = rows::get(&state.db, &tenant.id).await?.filter(|f| f.is_live) else { return Ok(None) };
    let wrong = match look_and_keep(state, &mut front, 1).await {
        Ok(report) => summary(&report),
        Err(e) => e.public_message(),
    };
    Ok(Some((front.host, wrong)))
}

/// What is wrong, in a sentence, or nothing.
fn summary(report: &Report) -> String {
    let Some((_, why)) = report.wrong.first() else { return String::new() };
    let same: Vec<&str> = report.wrong.iter().filter(|(_, w)| w == why).map(|(f, _)| f.as_str()).collect();
    let some = same.iter().take(4).map(|f| format!("/{f}")).collect::<Vec<_>>().join(", ");
    let more = if same.len() > 4 { format!(" and {} more", same.len() - 4) } else { String::new() };
    let rest = report.wrong.len() - same.len();
    format!("{some}{more}: {why}.{}", if rest > 0 { format!(" {rest} others are wrong too.") } else { String::new() })
}

// ---------------------------------------------------------------------------
// Changing it
// ---------------------------------------------------------------------------

fn aad(tenant_id: &str, what: &str) -> String {
    format!("front:{tenant_id}:{what}")
}

fn sealed(state: &AppState, tenant_id: &str, what: &str, value: &str) -> Result<String> {
    SecretBox::load_or_create(&state.config.data_dir())?.seal(value, &aad(tenant_id, what))
}

fn opened(state: &AppState, tenant_id: &str, what: &str, value: &str) -> Result<Option<String>> {
    Ok(SecretBox::load_or_create(&state.config.data_dir())?.open(value, &aad(tenant_id, what)))
}

fn new_key(state: &AppState, front: &mut Front) -> Result<()> {
    let key = ids::secret_token();
    front.secret = sealed(state, &front.tenant_id, "key", &key)?;
    front.key_hash = ids::sha256_hex(&key);
    Ok(())
}

fn key_of(state: &AppState, front: &Front) -> Result<String> {
    opened(state, &front.tenant_id, "key", &front.secret)?
        .ok_or_else(|| ProError::Unavailable("The key of this connection cannot be read any more. Make a new one.".into()))
}

/// Where the other website passes the folders on to: the site's own address
/// on this platform, which is there whatever its domains do.
fn passing(state: &AppState, tenant: &Tenant, front: &Front) -> Passing {
    let folders = Folders::of(&front.folders);
    Passing {
        host: front.host.clone(),
        origin: state.config.public_origin(&state.config.tenant_host(&tenant.slug)),
        own: folders.own,
        shared: folders.shared,
    }
}

fn wanted(front: &Front) -> Wanted {
    serde_json::from_value(front.wanted.clone()).unwrap_or_default()
}

/// The question that moves the blog and the apps to where they are wanted,
/// and those no longer wanted back to where they were.
fn moves(site: &Value, to: &Wanted, was_at: &Value) -> Value {
    let mut apps = serde_json::Map::new();
    for app in site["apps"].as_array().into_iter().flatten().filter(|a| a["can_move"] == true) {
        let key = app["key"].as_str().unwrap_or("");
        if let Some(at) = to.apps.get(key).cloned().or_else(|| was_at["apps"][key].as_str().map(str::to_string)) {
            apps.insert(key.into(), json!(at));
        }
    }
    // In another website the top of the address is not this site's, so pages
    // such as an app's `/contact/` stay in the app's folder.
    let mut out = json!({ "apps": apps, "pages_on_top": *to == Wanted::default() });
    if let Some(blog) = to.blog.as_deref().or_else(|| was_at["blog"].as_str()) {
        out["blog"] = json!(blog);
    }
    out
}

/// Where the blog and the chosen apps are now, on top of what is known of
/// before.
fn remember_places(site: &Value, w: &Wanted, was_at: &mut Value) {
    if !was_at.is_object() {
        *was_at = json!({});
    }
    if w.blog.is_some() && was_at["blog"].is_null() {
        was_at["blog"] = site["blog"].clone();
    }
    for app in site["apps"].as_array().into_iter().flatten().filter(|a| a["can_move"] == true) {
        let key = app["key"].as_str().unwrap_or("");
        if w.apps.contains_key(key) && was_at["apps"][key].is_null() {
            was_at["apps"][key] = app["folders"][0].clone();
        }
    }
}

async fn folders_of_site(state: &AppState, tenant: &Tenant) -> Result<Value> {
    crate::site::read(state, tenant, "folders").await
}

async fn tell_site(state: &AppState, tenant: &Tenant, what: &Value) -> Result<Value> {
    crate::site::tell(state, tenant, "folders", what.to_string().into_bytes()).await
}

/// Move the site into the other website.
async fn go_live(state: &AppState, here: &Here, front: &mut Front) -> Result<()> {
    let tenant = &here.tenant;
    let site = folders_of_site(state, tenant).await?;
    let w = wanted(front);
    remember_places(&site, &w, &mut front.was_at);
    tell_site(state, tenant, &moves(&site, &w, &front.was_at)).await?;
    front.is_live = true;
    rows::save(&state.db, front).await?;
    if let Err(e) = crate::agent::update_primary_domain(state, tenant).await {
        front.is_live = false;
        rows::save(&state.db, front).await?;
        let _ = tell_site(state, tenant, &moves(&site, &Wanted::default(), &front.was_at)).await;
        return Err(e);
    }
    state.tell(News::Hosts);
    here.note(state, "tenant.front_on", json!({"host": front.host})).await;
    Ok(())
}

async fn cloudflare(state: &AppState, tenant: &Tenant, front: &mut Front, token: &str) -> Result<()> {
    let made = Cloudflare::new(token)?
        .set_up(&passing(state, tenant, front), &key_of(state, front)?, &format!("vuuut-{}", tenant.slug))
        .await?;
    front.cloudflare = serde_json::to_value(made)?;
    Ok(())
}

fn token_of(state: &AppState, front: &Front) -> Result<Option<String>> {
    match &front.token {
        Some(t) => opened(state, &front.tenant_id, "token", t),
        None => Ok(None),
    }
}

/// Look, move in when that was all that was missing, and say how it went.
async fn finish(state: &AppState, here: &Here, front: &mut Front, tries: usize) -> Result<Flash> {
    let report = look_and_keep(state, front, tries).await?;
    if !report.is_fine() {
        return Ok(Flash::warn(format!("Not all folders reach this site yet. {}", summary(&report))));
    }
    if front.is_live {
        return Ok(Flash::ok(format!("All {} folders reach this site.", report.asked)));
    }
    go_live(state, here, front).await?;
    Ok(Flash::ok(format!("Done. This site is now at {}{}.", state.config.public_authority(&front.host), start_of(front))))
}

/// `POST …/sites/{id}/website/{what}`.
pub async fn act(side: Side, State(state): State<AppState>, headers: HeaderMap, Path((id, what)): Path<(String, String)>, body: String) -> Response {
    let back = format!("{}/website", side.site(&id));
    reply::or_redirect(&back, &state.chrome(&headers), async {
        let here = Here::act(&state, &headers, side, &id, StaffRole::Admin).await?;
        let form = Fields::parse(&body);
        let tenant = &here.tenant;
        let had = rows::get(&state.db, &id).await?;
        if what == "off" {
            let Some(front) = had else { return Ok(redirect_with(&back, Flash::ok("It is off."))) };
            return Ok(redirect_with(&back, turn_off(&state, &here, front).await?));
        }
        here.is_up()?;
        if what == "start" {
            allowed(&state, tenant)?;
            let host = host_from(&state, &form.get("host")).await?;
            let site = folders_of_site(&state, tenant).await?;
            let w = wanted_from(&form, &site)?;
            let folders = Folders::made_of(&site, &w)?;
            // What it cannot do is better said now than when the other server
            // is ready.
            let mut trial = moves(&site, &w, &json!({}));
            trial["try"] = json!(true);
            tell_site(&state, tenant, &trial).await?;
            let mut front = Front { tenant_id: id.clone(), host, wanted: serde_json::to_value(&w)?, folders: serde_json::to_value(folders)?, was_at: json!({}), cloudflare: json!({}), report: json!({}), ..Default::default() };
            if had.as_ref().is_some_and(|f| f.is_live) {
                return Err(ProError::BadRequest("This site is in another website already. Turn that off first.".into()));
            }
            match had {
                // Code that was copied already goes on working.
                Some(old) => (front.secret, front.key_hash) = (old.secret, old.key_hash),
                None => new_key(&state, &mut front)?,
            }
            rows::save(&state.db, &front).await?;
            here.note(&state, "tenant.front_started", json!({"host": front.host})).await;
            return Ok(redirect_with(&back, Flash::ok(format!("Now have {} pass the folders on.", front.host))));
        }

        let mut front = had.ok_or_else(|| ProError::BadRequest("Choose the website and its folders first.".into()))?;
        let flash = match what.as_str() {
            "cloudflare" => {
                let token = form.get("token");
                let token = if token.is_empty() { token_of(&state, &front)?.unwrap_or_default() } else { token };
                cloudflare(&state, tenant, &mut front, &token).await?;
                front.token = if form.has("keep") { Some(sealed(&state, &id, "token", token.trim())?) } else { None };
                rows::save(&state.db, &front).await?;
                here.note(&state, "tenant.front_cloudflare", json!({"host": front.host})).await;
                finish(&state, &here, &mut front, 6).await?
            }
            "check" => finish(&state, &here, &mut front, 1).await?,
            "folders" => {
                let site = folders_of_site(&state, tenant).await?;
                let w = wanted_from(&form, &site)?;
                let folders = serde_json::to_value(Folders::made_of(&site, &w)?)?;
                let changed = folders != front.folders;
                remember_places(&site, &w, &mut front.was_at);
                let to = moves(&site, &w, &front.was_at);
                let mut trial = to.clone();
                trial["try"] = json!(true);
                tell_site(&state, tenant, &trial).await?;
                front.wanted = serde_json::to_value(&w)?;
                front.folders = folders;
                let token = token_of(&state, &front)?;
                if let Some(token) = &token {
                    cloudflare(&state, tenant, &mut front, token).await?;
                }
                if front.is_live {
                    tell_site(&state, tenant, &to).await?;
                }
                rows::save(&state.db, &front).await?;
                here.note(&state, "tenant.front_folders", json!({"host": front.host})).await;
                match (token, changed) {
                    (Some(_), _) => finish(&state, &here, &mut front, 6).await?,
                    (None, true) => Flash::warn("Saved. Replace the code on your website’s server with the new one below, then check."),
                    (None, false) => Flash::ok("Saved."),
                }
            }
            "key" => {
                new_key(&state, &mut front)?;
                let token = token_of(&state, &front)?;
                if let Some(token) = &token {
                    cloudflare(&state, tenant, &mut front, token).await?;
                }
                rows::save(&state.db, &front).await?;
                here.note(&state, "tenant.front_key", json!({"host": front.host})).await;
                if token.is_some() { finish(&state, &here, &mut front, 6).await? } else { Flash::warn("There is a new key. Replace the code on your website’s server now: the old one no longer works.") }
            }
            _ => return Err(ProError::NotFound("No such page.".into())),
        };
        Ok(redirect_with(&back, flash))
    }.await)
}

/// It counts as a domain of one's own.
fn allowed(state: &AppState, tenant: &Tenant) -> Result<()> {
    if tenant.is_own() || state.live().plan_for(tenant).is_some_and(|p| p.max_custom_domains > 0) {
        return Ok(());
    }
    Err(ProError::plan_limit("Your plan has no domains of your own. Move to a plan that has them to use this site inside another website."))
}

async fn turn_off(state: &AppState, here: &Here, front: Front) -> Result<Flash> {
    let tenant = &here.tenant;
    if front.is_live {
        here.is_up()?;
        let site = folders_of_site(state, tenant).await?;
        tell_site(state, tenant, &moves(&site, &Wanted::default(), &front.was_at)).await?;
    }
    rows::remove(&state.db, &tenant.id).await?;
    if front.is_live {
        crate::agent::update_primary_domain(state, tenant).await?;
        state.tell(News::Hosts);
    }
    here.note(state, "tenant.front_off", json!({"host": front.host})).await;

    let made: Made = serde_json::from_value(front.cloudflare.clone()).unwrap_or_default();
    let by_hand = format!("Take the code out of the server of {} as well: its folders are still passed on.", front.host);
    if made.script.is_empty() {
        return Ok(if front.is_live { Flash::warn(format!("It is off, and the site is at its own address again. {by_hand}")) } else { Flash::ok("It is off.") });
    }
    let gone = match token_of(state, &front)? {
        Some(token) => match Cloudflare::new(&token) {
            Ok(cf) => cf.take_down(&made).await,
            Err(e) => Err(e),
        },
        None => Err(ProError::BadRequest("The token was not kept.".into())),
    };
    Ok(match gone {
        Ok(()) => Flash::ok("It is off. The Worker at Cloudflare is gone, and the site is at its own address again."),
        Err(e) => Flash::warn(format!("It is off, but the Worker is still at Cloudflare: {} Delete the Worker “{}” there.", e.public_message(), made.script)),
    })
}

// ---------------------------------------------------------------------------
// The screens
// ---------------------------------------------------------------------------

/// `GET …/sites/{id}/website`.
pub async fn page(side: Side, State(state): State<AppState>, headers: HeaderMap, Path(id): Path<String>, Query(query): Query<HashMap<String, String>>) -> Response {
    let result = async {
        let here = Here::look(&state, &headers, side, &id, StaffRole::Support).await?;
        let inner = part(&state, &here, &query).await?;
        here.page(&state, &headers, Part::Domains, &query, &inner).await
    }.await;
    crate::here::page_or_sign_in(&state, &headers, side, result)
}

/// The way there from the Domains tab.
pub async fn row(state: &AppState, tenant: &Tenant, base: &str) -> Result<String> {
    if tenant.is_staging() || !tenant.status.is_routable() {
        return Ok(String::new());
    }
    let front = rows::get(&state.db, &tenant.id).await?;
    let (tint, title, detail, button) = match &front {
        Some(f) if f.is_live => {
            let wrong = summary(&Report::of(f));
            let at = format!("{}{}", state.config.public_authority(&f.host), start_of(f));
            if wrong.is_empty() {
                ("green", format!("In use at {}", f.host), format!("Visitors find this site at {}.", esc(&at)), "Manage")
            } else {
                ("amber", format!("Something is wrong at {}", f.host), esc(&wrong), "Look at it")
            }
        }
        Some(f) => ("amber", format!("Being set up for {}", f.host), "The site stays at its present address until the folders arrive.".into(), "Continue"),
        None => (
            "blue",
            "Use this site inside another website".into(),
            "For a website that stays on another server, such as WordPress. This site then answers in folders of it: <code>example.com/blog</code>, <code>example.com/store</code>.".into(),
            "Set up",
        ),
    };
    let link = format!(r#"<a class="btn outlined small" href="{}/website">{button}</a>"#, attr(base));
    Ok(format!("{}{}", view::section("Another website"), view::rows(&view::row("globe", tint, &title, &detail, &link))))
}

async fn part(state: &AppState, here: &Here, query: &HashMap<String, String>) -> Result<String> {
    let base = here.base();
    let mut out = format!(r#"<p class="hint"><a href="{base}/domains">Back to the domains</a></p>"#);
    let front = rows::get(&state.db, here.id()).await?;
    let can = here.can(StaffRole::Admin);
    if let Err(e) = here.is_up() {
        out.push_str(&view::banner(BannerKind::Info, &esc(&e.public_message())));
        return Ok(out);
    }
    let site = match folders_of_site(state, &here.tenant).await {
        Ok(site) => site,
        Err(e) => {
            out.push_str(&view::banner(BannerKind::Warn, &format!("The site could not say which folders it uses. {}", esc(&e.public_message()))));
            return Ok(out);
        }
    };
    let Some(front) = front else {
        out.push_str(&view::section("Use this site inside another website"));
        out.push_str(r#"<div class="card padded"><p>Your website stays on its own server, whatever it is made with. This site answers in the folders you choose, with one admin for all of them.</p>
<ol class="steps"><li>Say which website it is, and choose the folders.</li><li>Your website passes those folders on. For a domain at Cloudflare this is done for you.</li><li>Vuuut Pro checks every folder, and moves the site when all of them arrive.</li></ol></div>"#);
        if let Err(e) = allowed(state, &here.tenant) {
            out.push_str(&view::banner(BannerKind::Info, &esc(&e.public_message())));
            return Ok(out);
        }
        let host = query.get("host").map(String::as_str).unwrap_or("");
        out.push_str(&folder_form(&base, "start", "Continue", &site, &first_choice(&site), Some(host), can));
        return Ok(out);
    };

    let report = Report::of(&front);
    let checked = view::when(front.checked_at.as_deref());
    let server = Server::parse(query.get("server").map(String::as_str).unwrap_or(""));
    let made: Made = serde_json::from_value(front.cloudflare.clone()).unwrap_or_default();
    let check = view::action_button(&format!("{base}/website/check"), "Check now", if front.is_live { "outlined small" } else { "small" }, None);

    // How it stands.
    out.push_str(&view::section(&front.host));
    let mut rows = String::new();
    if front.is_live {
        let to = format!("{}{}", state.config.public_origin(&front.host), start_of(&front));
        rows.push_str(&view::row("check", "green", "This site is inside your website", &format!(
            r#"Visitors find it at <a href="{to}" target="_blank" rel="noopener">{}</a>. Its own address leads there."#, esc(&to), to = attr(&to)), ""));
    } else {
        rows.push_str(&view::row("clock", "amber", "Not in use yet", "The site stays at its present address. It moves as soon as every folder arrives here.", ""));
    }
    rows.push_str(&if front.checked_at.is_none() {
        view::row("dns", "slate", "Not checked yet", "Do this when your website passes the folders on.", &check)
    } else if report.is_fine() {
        view::row("dns", "green", "Every folder arrives", &format!("All {}. Checked {}.", report.asked, esc(&checked)), &check)
    } else {
        view::row("warn", "red", &format!("{} of {} folders do not arrive", report.wrong.len(), report.asked), &format!("{} Checked {}.", esc(&summary(&report)), esc(&checked)), &check)
    });
    out.push_str(&view::rows(&rows));
    let now = Folders::made_of(&site, &wanted(&front)).ok();
    if front.is_live && now.is_some_and(|n| n != Folders::of(&front.folders)) {
        out.push_str(&view::banner(BannerKind::Warn, "The site’s admin has changed some of its folders since. Save the folders below once more so that your website passes on the right ones."));
    }

    // Having them passed on.
    out.push_str(&view::section("Pass the folders on"));
    let tabs: Vec<(String, String, Option<i64>, bool)> =
        Server::ALL.iter().map(|s| (format!("{base}/website?server={}", s.slug()), s.name().to_string(), None, *s == server)).collect();
    out.push_str(&view::seg_bar(&tabs));
    let passing = passing(state, &here.tenant, &front);
    if server == Server::Cloudflare {
        out.push_str(&cloudflare_card(&base, &front, &made, can));
    } else {
        out.push_str(&format!(r#"<div class="card padded"><p>Put this into the settings of {} on the server of {}, and reload it. Then come back and check.</p>"#, server.name(), esc(&front.host)));
    }
    let code = if can { passing_on::code(server, &passing, &key_of(state, &front)?) } else { "Only somebody who may change the site sees the code: it has the key in it.".into() };
    let snippet = format!(r#"<pre class="snippet" tabindex="0">{}</pre>"#, esc(&code));
    if server == Server::Cloudflare {
        let routes = passing.routes().iter().map(|r| esc(r)).collect::<Vec<_>>().join("\n");
        out.push_str(&format!(
            r#"<details class="card padded by-hand"><summary>Or do it by hand at Cloudflare</summary>
<ol class="steps"><li>At Cloudflare, open <strong>DNS</strong> for your domain. The record of {host} has to be <strong>Proxied</strong> (the orange cloud).</li>
<li>Open <strong>Compute (Workers)</strong> and create a Worker. Name it <code>{script}</code>.</li>
<li>Choose <strong>Edit code</strong>, replace everything with this, and deploy it.{snippet}</li>
<li>In the Worker’s settings, under <strong>Domains &amp; Routes</strong>, add a route for each of these lines.<pre class="snippet" tabindex="0">{routes}</pre></li>
<li>Come back here and choose <strong>Check now</strong>.</li></ol></details>"#,
            host = esc(&front.host), script = esc(&format!("vuuut-{}", here.tenant.slug)),
        ));
    } else {
        out.push_str(&snippet);
        if server == Server::Apache {
            out.push_str(r#"<p class="hint">This belongs into the server’s own settings. Most shared hosting does not allow it in <code>.htaccess</code>; put the domain at Cloudflare then.</p>"#);
        }
        out.push_str(&format!(r#"<p class="hint">From then on these folders are answered by this site: {}. If your website has files of its own in one of them, use Cloudflare, where they go on working.</p></div>"#,
            passing.shared.iter().filter(|f| !f.contains('/') && !f.starts_with('.')).map(|f| format!("<code>/{}</code>", esc(f))).collect::<Vec<_>>().join(", ")));
    }

    // Changing it.
    out.push_str(&view::section("Folders"));
    out.push_str(&if front.is_live {
        folder_form(&base, "folders", "Save", &site, &wanted(&front), None, can)
    } else {
        folder_form(&base, "start", "Save", &site, &wanted(&front), Some(&front.host), can)
    });
    if can {
        out.push_str(&view::section("More"));
        out.push_str(&view::rows(&format!("{}{}",
            view::row("key", "slate", "New key", "If somebody saw the code who should not have it.",
                &view::action_button(&format!("{base}/website/key"), "New key", "outlined small", Some("Make a new key?|The code on your website’s server stops working until you replace it. At Cloudflare this is done for you when the token was kept."))),
            view::row("delete", "red", if front.is_live { "Turn it off" } else { "Stop setting it up" }, "The site goes back to its own address, and the blog and the apps to where they were.",
                &view::action_button(&format!("{base}/website/off"), if front.is_live { "Turn off" } else { "Stop" }, "danger small", Some(if front.is_live {
                    "Take this site out of your website?|Visitors no longer find it in these folders."
                } else {
                    "Stop setting it up?|Your website’s server should not pass the folders on any more."
                }))),
        )));
    }
    Ok(out)
}

fn cloudflare_card(base: &str, front: &Front, made: &Made, can: bool) -> String {
    let off = view::flag("disabled", !can);
    let kept = front.token.is_some();
    let state = if made.script.is_empty() {
        String::new()
    } else {
        view::banner(BannerKind::Ok, &format!("The Worker <strong>{}</strong> is set up for {} at Cloudflare.{}", esc(&made.script), esc(&made.zone_name),
            if kept { " When you change the folders here, it is changed too." } else { "" }))
    };
    format!(
        r#"{state}<div class="card padded"><h3>{title}</h3>
<ol class="steps"><li><a href="{page}" target="_blank" rel="noopener noreferrer">Make a token at Cloudflare</a>. What it needs is chosen already: choose <strong>Continue to summary</strong>, then <strong>Create Token</strong>, and copy it.</li><li>Paste it here.</li></ol>
<form method="post" action="{base}/website/cloudflare"><div class="inline-form">{field}<button class="btn" type="submit"{off}>{button}</button></div>
<label class="hint keep"><input type="checkbox" name="keep" value="1" checked> Keep the token, encrypted, so that changing the folders and turning this off work by themselves</label></form>
<p class="hint">Vuuut Pro adds one Worker and a route to it for each folder. It changes nothing else: not your DNS, and no other Worker. Cloudflare’s free plan has 100,000 Worker requests a day; only the folders of this site count.</p></div>"#,
        title = if made.script.is_empty() { "Set it up for me" } else { "Set it up again" },
        page = attr(&passing_on::token_page()),
        field = view::field_full("token", if kept { "Cloudflare token (empty uses the one that was kept)" } else { "Cloudflare token" }, "password", "", None,
            if kept { r#" autocomplete="off" spellcheck="false""# } else { r#" required autocomplete="off" spellcheck="false""# }),
        button = if made.script.is_empty() { "Set up" } else { "Set up again" },
    )
}

/// The blog in `/blog`, and each app that is on where it is now.
fn first_choice(site: &Value) -> Wanted {
    let blog = site["blog"].as_str().filter(|b| !b.is_empty()).unwrap_or("blog");
    Wanted {
        blog: Some(blog.into()),
        apps: apps_on(site).filter_map(|a| Some((a["key"].as_str()?.to_string(), a["folders"][0].as_str()?.to_string()))).collect(),
        pages: Vec::new(),
    }
}

fn folder_form(base: &str, action: &str, button: &str, site: &Value, w: &Wanted, host: Option<&str>, can: bool) -> String {
    let choice = |icon: &str, tint: &str, title: &str, detail: &str, switch: &str, on: bool, at: Option<(&str, &str)>| {
        let input = at
            .map(|(name, value)| format!(
                r#"<span class="folder-at"><span>/</span><input type="text" name="{}" value="{}" aria-label="Folder of {}" maxlength="80" autocapitalize="none" spellcheck="false"></span>"#,
                attr(name), attr(value), attr(title)))
            .unwrap_or_default();
        view::row(icon, tint, title, &esc(detail), &format!("{input}{}", view::switch(switch, on, !can, title)))
    };
    let mut rows = choice("sites", "blue", "Blog", "Posts, tags and authors.", "blog", w.blog.is_some(), Some(("blog_at", w.blog.as_deref().unwrap_or("blog"))));
    for app in apps_on(site) {
        let (key, name) = (app["key"].as_str().unwrap_or(""), app["name"].as_str().unwrap_or(""));
        let now = strings(&app["folders"]);
        let (switch, at) = (format!("app_{key}"), format!("at_{key}"));
        let chosen = w.apps.get(key).map(String::as_str);
        rows.push_str(&if app["can_move"] == true {
            let detail = if now.len() > 1 { format!("Also uses {}.", now[1..].iter().map(|f| format!("/{f}")).collect::<Vec<_>>().join(", ")) } else { String::new() };
            choice("grid", "purple", name, &detail, &switch, chosen.is_some(), Some((&at, chosen.unwrap_or(now.first().map_or("", String::as_str)))))
        } else {
            let all = now.iter().map(|f| format!("/{f}")).collect::<Vec<_>>().join(", ");
            choice("grid", "purple", name, &format!("At {all}. Change this in the site’s admin."), &switch, chosen.is_some(), None)
        });
    }
    let host = host
        .map(|h| format!(r#"<div class="card padded">{}</div>"#, view::field_full("host", "Address of your website", "text", h,
            Some("Such as www.example.com, exactly as visitors see it, with www or without."), r#" required autocapitalize="none" spellcheck="false""#)))
        .unwrap_or_default();
    format!(
        r#"<form method="post" action="{base}/website/{action}">{host}<div class="card"><div class="rows settings folders">{rows}</div><div class="card-in">{pages}<button class="btn" type="submit"{off}>{button}</button></div></div>
<p class="hint">Only apps that are switched on are listed. Switch others on in the site’s admin, under Apps.</p></form>"#,
        pages = view::field_full("pages", "Other pages of this site", "text", &w.pages.join(", "), Some("Such as contact, our-team. A page made in this site’s admin is only found in your website when it is listed here."), r#" autocapitalize="none" spellcheck="false""#),
        off = view::flag("disabled", !can),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn site() -> Value {
        json!({
            "blog": "",
            "apps": [
                {"key": "ecom", "name": "Store", "on": true, "folders": ["shop", "p2"], "can_move": true},
                {"key": "events", "name": "Events", "on": true, "folders": ["events"], "can_move": true},
                {"key": "jobs", "name": "Jobs", "on": false, "folders": ["jobs"], "can_move": true},
                {"key": "docs", "name": "Docs", "on": true, "folders": ["docs", "help"], "can_move": false},
            ],
            "shared": ["desk", "vuuut", "content", "assets", "forms/api"],
        })
    }

    fn want(blog: Option<&str>, apps: &[(&str, &str)], pages: &[&str]) -> Wanted {
        Wanted { blog: blog.map(Into::into), apps: apps.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(), pages: pages.iter().map(|p| p.to_string()).collect() }
    }

    #[test]
    fn the_folders_are_the_chosen_ones_and_the_admin() {
        let f = Folders::made_of(&site(), &want(Some("blog"), &[("ecom", "store"), ("docs", "")], &["about", "blog/x"])).unwrap();
        assert_eq!(f.own, ["blog", "store", "p2", "docs", "help", "about", "desk", "vuuut"]);
        assert_eq!(f.shared, ["content", "assets", "forms/api", ".vuuut"]);
        for (bad, why) in [
            (want(None, &[], &[]), "at least one app"),
            (want(Some("store"), &[("ecom", "store")], &[]), "chosen twice"),
            (want(Some("content"), &[], &[]), "for itself"),
            (want(Some("forms"), &[], &[]), "for itself"),
            (want(Some("vuuut/blog"), &[], &[]), "for itself"),
        ] {
            assert!(Folders::made_of(&site(), &bad).unwrap_err().to_string().contains(why), "{bad:?}");
        }
    }

    #[test]
    fn folders_are_taken_as_people_type_them() {
        assert_eq!(folder(" /Blog/ ").unwrap(), "blog");
        assert_eq!(folder("company/news").unwrap(), "company/news");
        for bad in ["", "/", "a b", "../x", "a//b", "a/b/c/d", "blog?x", "-x", "ä"] {
            assert!(folder(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn everything_goes_back_to_where_it_was() {
        let (mut was, w) = (json!({}), want(Some("blog"), &[("ecom", "store"), ("docs", "")], &[]));
        remember_places(&site(), &w, &mut was);
        assert_eq!(was, json!({"blog": "", "apps": {"ecom": "shop"}}));
        assert_eq!(moves(&site(), &w, &was), json!({"blog": "blog", "apps": {"ecom": "store"}, "pages_on_top": false}));
        // A second change does not take the new place for the old one.
        let mut moved = site();
        moved["blog"] = json!("blog");
        moved["apps"][0]["folders"] = json!(["store"]);
        remember_places(&moved, &want(Some("news"), &[("events", "whats-on")], &[]), &mut was);
        assert_eq!(was, json!({"blog": "", "apps": {"ecom": "shop", "events": "events"}}));
        assert_eq!(moves(&moved, &Wanted::default(), &was), json!({"blog": "", "apps": {"ecom": "shop", "events": "events"}, "pages_on_top": true}));
    }

    #[test]
    fn what_is_wrong_is_said_once() {
        assert_eq!(summary(&Report::default()), "");
        let r = Report { asked: 9, wrong: ["a", "b", "c", "d", "e"].iter().map(|f| (f.to_string(), "no".to_string())).chain([("z".to_string(), "other".to_string())]).collect() };
        assert_eq!(summary(&r), "/a, /b, /c, /d and 1 more: no. 1 others are wrong too.");
    }

    #[test]
    fn a_folder_holds_its_pages_and_not_its_neighbours() {
        assert!(inside("/blog", "blog") && inside("/blog/x/", "blog") && inside("/a/b/c", "a/b"));
        assert!(!inside("/blogging/", "blog") && !inside("/", "blog") && !inside("/x/blog", "blog"));
    }
}
