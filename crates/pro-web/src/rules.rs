//! What the edge does before a site is asked: blocked visitors, redirects, a
//! maintenance page and a password in front of the site.
//!
//! None of it needs the site to be running, which is the point: a site can be
//! closed for work, or shown to a few people only, while its process is
//! stopped, and somebody who is blocked never wakes it.
//!
//! A site's rules are one row of JSON. They are read once and kept in memory
//! until they are saved again, as every request goes past them.
use axum::extract::{Path, Query, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::Response;
use pro_core::secret_box::{site_secret, SecretBox};
use pro_core::{ids, ProError, Result, StaffRole, Tenant, TenantStatus};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, RwLock};

use crate::here::{Fields, Here, Side};
use crate::owner_site::Part;
use crate::reply::{self, redirect_with};
use crate::state::AppState;
use crate::view::{self, attr, esc, BannerKind, Flash};

/// Where the password is typed and a private link leads. Answered here; the
/// rest of `/.vuuut/` is refused to everybody outside.
pub const UNLOCK: &str = "/.vuuut/unlock";
const COOKIE: &str = "vuuut_door";
/// Entries in each list. A list much longer than this belongs in a firewall.
const MOST: usize = 500;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Rules {
    pub closed: bool,
    pub closed_title: String,
    pub closed_text: String,
    pub wall: bool,
    /// Sealed. Shown again to whoever set it, as it is meant to be passed on.
    pub password: String,
    pub blocked: Vec<String>,
    pub admin_from: Vec<String>,
    pub redirects: Vec<Redirect>,
    /// What a private link carries.
    pub pass: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Redirect {
    pub from: String,
    pub to: String,
    pub for_now: bool,
}

/// One address or a range of them.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Range(IpAddr, u8);

impl Range {
    pub fn parse(text: &str) -> Option<Self> {
        let (ip, bits) = match text.trim().split_once('/') {
            Some((ip, bits)) => (ip, Some(bits.trim().parse::<u8>().ok()?)),
            None => (text.trim(), None),
        };
        let ip = plain(ip.trim().parse().ok()?);
        let most = if ip.is_ipv4() { 32 } else { 128 };
        let bits = bits.unwrap_or(most);
        (bits <= most).then_some(Range(ip, bits))
    }

    pub fn has(&self, ip: IpAddr) -> bool {
        let same = |a: &[u8], b: &[u8]| {
            let (whole, rest) = (self.1 as usize / 8, self.1 % 8);
            a[..whole] == b[..whole] && (rest == 0 || (a[whole] ^ b[whole]) >> (8 - rest) == 0)
        };
        match (self.0, plain(ip)) {
            (IpAddr::V4(a), IpAddr::V4(b)) => same(&a.octets(), &b.octets()),
            (IpAddr::V6(a), IpAddr::V6(b)) => same(&a.octets(), &b.octets()),
            _ => false,
        }
    }
}

/// An IPv4 address that arrived over IPv6, as IPv4.
fn plain(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(ip),
        v4 => v4,
    }
}

/// Rules made ready to be held against a request.
struct Ready {
    rules: Rules,
    password: String,
    blocked: Vec<Range>,
    admin_from: Vec<Range>,
    /// What the cookie of somebody who may pass says.
    wall_tag: String,
    pass_tag: String,
}

/// Every site's rules, as they were last read.
#[derive(Default)]
pub struct Book(RwLock<HashMap<String, Option<Arc<Ready>>>>);

impl Book {
    async fn of(&self, state: &AppState, tenant_id: &str) -> Result<Option<Arc<Ready>>> {
        if let Some(known) = self.0.read().unwrap_or_else(|p| p.into_inner()).get(tenant_id) {
            return Ok(known.clone());
        }
        let rules = load(state, tenant_id).await?;
        let ready = if rules == Rules::default() {
            None
        } else {
            let secret = site_secret(&state.config.data_dir(), tenant_id)?;
            let password = open_password(state, tenant_id, &rules);
            Some(Arc::new(Ready {
                blocked: rules.blocked.iter().filter_map(|t| Range::parse(t)).collect(),
                admin_from: rules.admin_from.iter().filter_map(|t| Range::parse(t)).collect(),
                wall_tag: ids::sha256_hex(&format!("{secret}:wall:{password}")),
                pass_tag: ids::sha256_hex(&format!("{secret}:pass:{}", rules.pass)),
                password,
                rules,
            }))
        };
        self.0.write().unwrap_or_else(|p| p.into_inner()).insert(tenant_id.to_string(), ready.clone());
        Ok(ready)
    }

    pub fn forget(&self) {
        self.0.write().unwrap_or_else(|p| p.into_inner()).clear();
    }
}

pub async fn load(state: &AppState, tenant_id: &str) -> Result<Rules> {
    Ok(pro_db::toolbox::rules(&state.db, tenant_id)
        .await?
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default())
}

pub async fn save(state: &AppState, tenant_id: &str, rules: &Rules) -> Result<()> {
    let value = serde_json::to_value(rules)?;
    if value.to_string().chars().count() > 15_000 {
        return Err(ProError::BadRequest("That is more than fits. Use ranges of addresses, or redirects that end with *.".into()));
    }
    pro_db::toolbox::save_rules(&state.db, tenant_id, &value).await?;
    state.tell(crate::state::News::Rules);
    Ok(())
}

pub fn seal_password(state: &AppState, tenant_id: &str, password: &str) -> Result<String> {
    SecretBox::load_or_create(&state.config.data_dir())?.seal(password, &format!("wall:{tenant_id}"))
}

pub fn open_password(state: &AppState, tenant_id: &str, rules: &Rules) -> String {
    SecretBox::load_or_create(&state.config.data_dir())
        .ok()
        .and_then(|b| b.open(&rules.password, &format!("wall:{tenant_id}")))
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------
// At the edge
// ---------------------------------------------------------------------------

/// Whether a path is the admin's, for letting it through a closed door. Taken
/// as it was sent: something odd is not let through.
fn is_admin(path: &str) -> bool {
    ["/vuuut", "/ghost"].iter().any(|a| {
        path.strip_prefix(a).is_some_and(|rest| {
            (rest.is_empty() || rest.starts_with('/')) && !rest.starts_with("/api/content/") && rest != "/api/content"
        })
    })
}

/// The same for keeping people out of it, so written the other way around:
/// `//Vuuut` and `/%76uuut` count.
fn could_be_admin(path: &str) -> bool {
    let decoded = percent_encoding::percent_decode_str(path).decode_utf8_lossy().to_lowercase();
    let mut tidy = String::from("/");
    for part in decoded.split(['/', '\\']).filter(|p| !p.is_empty() && *p != ".") {
        if tidy.len() > 1 {
            tidy.push('/');
        }
        tidy.push_str(part);
    }
    is_admin(&tidy) || (decoded.contains("..") && (decoded.contains("vuuut") || decoded.contains("ghost")))
}

/// Payment messages must not bounce off a closed door: the money has moved
/// whether or not the site is being worked on.
fn is_payment_message(method: &Method, path: &str) -> bool {
    method == Method::POST && path.contains("/webhooks/")
}

/// A path on this same site, and nowhere else.
fn local(path: &str) -> Option<&str> {
    let ok = path.starts_with('/') && !path.starts_with("//") && !path.contains(['\\', '\r', '\n']);
    ok.then_some(path)
}

/// Where a request is sent instead, if anywhere.
fn redirected(rules: &Rules, path: &str, query: Option<&str>) -> Option<(String, bool)> {
    let path = percent_encoding::percent_decode_str(path).decode_utf8_lossy();
    let bare = |p: &str| if p.len() > 1 { p.trim_end_matches('/').to_string() } else { p.to_string() };
    for r in &rules.redirects {
        let to = match r.from.strip_suffix('*') {
            Some(start) => match path.strip_prefix(start) {
                Some(rest) => r.to.replacen('*', &percent_encoding::utf8_percent_encode(rest, PATH).to_string(), 1),
                None => continue,
            },
            None if bare(&r.from) == bare(&path) => r.to.clone(),
            None => continue,
        };
        // A rule that leads to itself would never end.
        if bare(&to) == bare(&path) {
            continue;
        }
        return Some((
            match query {
                Some(q) if !to.contains('?') && !q.is_empty() => format!("{to}?{q}"),
                _ => to,
            },
            r.for_now,
        ));
    }
    None
}

/// What has to be written differently inside a path.
const PATH: &percent_encoding::AsciiSet =
    &percent_encoding::CONTROLS.add(b' ').add(b'"').add(b'#').add(b'<').add(b'>').add(b'?').add(b'`').add(b'%').add(b'\\');

/// Hold a request against its site's rules. `Ok` gives it back to go on to
/// the site; `Err` is the answer.
pub async fn guard(state: &AppState, tenant: &Tenant, ip: Option<IpAddr>, request: Request) -> std::result::Result<Request, Response> {
    match hold(state, tenant, ip, request).await {
        Ok(kept) => kept,
        Err(e) => {
            tracing::error!(tenant = %tenant.slug, "its rules could not be read: {e}");
            Err(door(StatusCode::SERVICE_UNAVAILABLE, &tenant.name, "Back in a moment", "Something went wrong here. Please try again shortly.", ""))
        }
    }
}

async fn hold(state: &AppState, tenant: &Tenant, ip: Option<IpAddr>, request: Request) -> Result<std::result::Result<Request, Response>> {
    let path = request.uri().path().to_string();
    let Some(ready) = state.tools.rules.of(state, &tenant.id).await? else {
        return Ok(if path == UNLOCK { Err(reply::redirect("/")) } else { Ok(request) });
    };
    let rules = &ready.rules;
    if ip.is_some_and(|ip| ready.blocked.iter().any(|r| r.has(ip))) {
        return Ok(Err(door(StatusCode::FORBIDDEN, &tenant.name, "Not available", "This site is not available to you.", "")));
    }
    if path == UNLOCK {
        return unlock(state, tenant, &ready, ip, request).await.map(Err);
    }
    if !ready.admin_from.is_empty() && could_be_admin(&path) && !ip.is_some_and(|ip| ready.admin_from.iter().any(|r| r.has(ip))) {
        return Ok(Err(door(StatusCode::FORBIDDEN, &tenant.name, "Not from here", "The admin of this site can only be reached from certain places.", "")));
    }
    let reading = matches!(*request.method(), Method::GET | Method::HEAD);
    if reading && !is_admin(&path) {
        if let Some((to, for_now)) = redirected(rules, &path, request.uri().query()) {
            let status = if for_now { StatusCode::FOUND } else { StatusCode::MOVED_PERMANENTLY };
            if let Ok(to) = HeaderValue::from_str(&to) {
                let mut answer = Response::new(axum::body::Body::empty());
                *answer.status_mut() = status;
                answer.headers_mut().insert(header::LOCATION, to);
                // Taken away again, it should be gone from browsers within a day.
                answer.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("max-age=3600"));
                return Ok(Err(answer));
            }
        }
    }
    if !(rules.closed || rules.wall) || is_admin(&path) || is_payment_message(request.method(), &path) {
        return Ok(Ok(request));
    }
    let shown = crate::auth::cookie(request.headers(), COOKIE).unwrap_or_default();
    if !rules.pass.is_empty() && ids::constant_time_eq(&shown, &ready.pass_tag) {
        return Ok(Ok(request));
    }
    if rules.closed {
        let or = |text: &str, other: &str| if text.trim().is_empty() { other.to_string() } else { text.to_string() };
        let mut answer = door(
            StatusCode::SERVICE_UNAVAILABLE,
            &tenant.name,
            &or(&rules.closed_title, "Back soon"),
            &or(&rules.closed_text, "This site is closed for a little while for maintenance."),
            "",
        );
        answer.headers_mut().insert(header::RETRY_AFTER, HeaderValue::from_static("3600"));
        return Ok(Err(answer));
    }
    if ids::constant_time_eq(&shown, &ready.wall_tag) {
        return Ok(Ok(request));
    }
    let to = request.uri().path_and_query().map(|p| p.as_str()).unwrap_or("/");
    Ok(Err(ask(tenant, if reading { to } else { "/" }, "")))
}

fn ask(tenant: &Tenant, to: &str, problem: &str) -> Response {
    door(
        StatusCode::UNAUTHORIZED,
        &tenant.name,
        &tenant.name,
        "Enter the password to see this site.",
        &format!(
            r#"<form method="post" action="{UNLOCK}"><input type="hidden" name="to" value="{}">{}<label for="p">Password</label>
<input id="p" type="password" name="password" autocomplete="current-password" required autofocus><button type="submit">Continue</button></form>"#,
            attr(to),
            if problem.is_empty() { String::new() } else { format!(r#"<p class="bad" role="alert">{}</p>"#, esc(problem)) },
        ),
    )
}

async fn unlock(state: &AppState, tenant: &Tenant, ready: &Ready, ip: Option<IpAddr>, request: Request) -> Result<Response> {
    let let_in = |tag: &str, to: &str| {
        // A month, for as long as the password or the link stays the same.
        reply::redirect_with_cookie(local(to).unwrap_or("/"), &crate::auth::set_cookie(COOKIE, tag, state.secure_cookies(), 30))
    };
    if request.method() == Method::POST {
        let body = axum::body::to_bytes(request.into_body(), 8 * 1024).await.unwrap_or_default();
        let fields = Fields::parse(&String::from_utf8_lossy(&body));
        let (to, given) = (fields.get("to"), fields.get("password"));
        let keys = crate::throttle::ip_keys(&format!("wall:{}", tenant.id), ip, crate::throttle::WALL_IP);
        if let Err(e) = state.throttle.check(&keys) {
            return Ok(ask(tenant, &to, &e.public_message()));
        }
        if ready.rules.wall && !ready.password.is_empty() && ids::constant_time_eq(&given, ready.password.trim()) {
            return Ok(let_in(&ready.wall_tag, &to));
        }
        state.throttle.count(&keys);
        return Ok(ask(tenant, &to, "That password is not right."));
    }
    let asked = Fields::parse(request.uri().query().unwrap_or(""));
    let (pass, to) = (asked.get("pass"), asked.get("to"));
    if !ready.rules.pass.is_empty() && ids::constant_time_eq(&pass, &ready.rules.pass) {
        return Ok(let_in(&ready.pass_tag, &to));
    }
    Ok(reply::redirect("/"))
}

/// The page a visitor sees instead of the site. It is the site's, so nothing
/// on it names this platform.
fn door(status: StatusCode, site: &str, heading: &str, text: &str, extra: &str) -> Response {
    let body = format!(
        r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<meta name="robots" content="noindex"><title>{site}</title><style>
:root{{color-scheme:light dark;--bg:#f6f7f9;--card:#fff;--ink:#16181d;--soft:#5b6170;--line:#c9cdd6;--bad:#b3261e}}
@media(prefers-color-scheme:dark){{:root{{--bg:#101216;--card:#191c22;--ink:#eceef2;--soft:#a4abb8;--line:#3b414d;--bad:#ffb4ab}}}}
*{{box-sizing:border-box}}body{{margin:0;min-height:100vh;display:grid;place-items:center;padding:24px;background:var(--bg);color:var(--ink);font:16px/1.6 system-ui,-apple-system,"Segoe UI",Roboto,sans-serif}}
main{{width:100%;max-width:440px;background:var(--card);border-radius:20px;padding:40px 36px;box-shadow:0 1px 2px rgba(0,0,0,.06),0 12px 40px rgba(0,0,0,.07)}}
h1{{margin:0 0 10px;font-size:26px;line-height:1.25;font-weight:650;text-wrap:balance;overflow-wrap:anywhere}}p{{margin:0;color:var(--soft);white-space:pre-line;overflow-wrap:anywhere}}
form{{margin-top:26px;display:grid;gap:8px}}label{{font-size:14px;font-weight:600}}input{{width:100%;height:48px;padding:0 14px;font:inherit;color:inherit;background:transparent;border:1px solid var(--line);border-radius:12px}}
input:focus-visible,button:focus-visible{{outline:2px solid var(--ink);outline-offset:2px}}button{{height:48px;margin-top:10px;border:0;border-radius:12px;background:var(--ink);color:var(--card);font:inherit;font-weight:600;cursor:pointer}}
.bad{{color:var(--bad);font-size:14px}}</style></head><body><main><h1>{heading}</h1><p>{text}</p>{extra}</main></body></html>"#,
        site = esc(site),
        heading = esc(heading),
        text = esc(text),
    );
    let mut answer = reply::html_status(status, body);
    answer.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    answer.headers_mut().insert("x-robots-tag", HeaderValue::from_static("noindex"));
    answer
}

/// An address that lets its owner past the maintenance page and the password.
/// The bare address when there is neither.
pub async fn way_in(state: &AppState, tenant: &Tenant, origin: &str, to: &str) -> Result<String> {
    let mut rules = load(state, &tenant.id).await?;
    if !(rules.closed || rules.wall) {
        return Ok(format!("{origin}{to}"));
    }
    if rules.pass.is_empty() {
        rules.pass = ids::secret_token();
        save(state, &tenant.id, &rules).await?;
    }
    Ok(format!("{origin}{UNLOCK}?pass={}&to={}", view::urlencode(&rules.pass), view::urlencode(to)))
}

// ---------------------------------------------------------------------------
// The Security tab
// ---------------------------------------------------------------------------

pub async fn part(state: &AppState, here: &Here, ip: Option<IpAddr>) -> Result<String> {
    let t = &here.tenant;
    let rules = load(state, &t.id).await?;
    let base = here.base();
    let can = here.can(StaffRole::Admin);
    let off = view::flag("disabled", !can);
    let mut out = String::new();

    if t.status == TenantStatus::Suspended {
        out.push_str(&view::banner(BannerKind::Info, "This site is closed to the public already. What you set here counts again once it is open."));
    }
    if rules.closed || rules.wall {
        let origin = state.config.public_origin(&crate::own::host_of(state, t).await?);
        out.push_str(&view::section("Seeing it yourself"));
        out.push_str(&view::rows(&view::row(
            "open", "blue", if rules.closed { "Visitors see the maintenance page" } else { "Visitors are asked for the password" },
            &if rules.pass.is_empty() {
                "“Look at the site” takes you past it, on this browser, for a month.".to_string()
            } else {
                format!(
                    r#"“Look at the site” takes you past it. Somebody else can use this private link: <code class="long">{}</code>"#,
                    esc(&way_in(state, t, &origin, "/").await?)
                )
            },
            &format!(
                r#"<a class="btn small" href="{base}/look" target="_blank" rel="noopener">Look at the site</a>{}"#,
                if can && !rules.pass.is_empty() {
                    view::action_button(&format!("{base}/security/link"), "New link", "text small", Some("Make a new private link?|The old one stops working, also for people who used it already."))
                } else { String::new() }
            ),
        )));
    }

    out.push_str(&view::section("Maintenance page"));
    out.push_str(&format!(
        r#"<form method="post" action="{base}/security/closed"><div class="card"><div class="rows settings">{switch}</div><div class="card-in">{title}{text}<button class="btn" type="submit"{off}>Save</button></div></div></form>"#,
        switch = crate::own::switch_row("closed", "Close the site to visitors", "They see the page below. You can still reach the admin, and search engines are told to come back later.", rules.closed),
        title = view::field_full("title", "Heading", "text", &rules.closed_title, None, r#" maxlength="120""#),
        text = view::area("text", "Text", &rules.closed_text, 3, "Empty fields get a plain “Back soon”."),
    ));

    out.push_str(&view::section("Password"));
    out.push_str(&format!(
        r#"<form method="post" action="{base}/security/wall"><div class="card"><div class="rows settings">{switch}</div><div class="card-in">{password}<button class="btn" type="submit"{off}>Save</button></div></div></form>"#,
        switch = crate::own::switch_row("wall", "Ask visitors for a password", "One password for everybody you show the site to. The admin keeps its own sign-in.", rules.wall),
        password = view::field_full("password", "Password for visitors", "text", &open_password(state, &t.id, &rules),
            Some("Changing it asks everybody again."), r#" maxlength="100" autocomplete="off" autocapitalize="none" spellcheck="false""#),
    ));

    let yours = ip.map(|ip| plain(ip).to_string()).unwrap_or_default();
    out.push_str(&view::section("Blocked visitors"));
    out.push_str(&format!(
        r#"<form method="post" action="{base}/security/blocked"><div class="card padded">{}<button class="btn" type="submit"{off}>Save</button></div></form>"#,
        view::area("list", "Addresses that cannot see the site", &rules.blocked.join("\n"), 4,
            "One per line: an address such as 203.0.113.7, or a range such as 203.0.113.0/24. The visitor log shows who has been here."),
    ));

    out.push_str(&view::section("Admin"));
    out.push_str(&format!(
        r#"<form method="post" action="{base}/security/admin"><div class="card padded">{}<button class="btn" type="submit"{off}>Save</button></div></form>"#,
        view::area("list", "Only let these addresses reach the admin", &rules.admin_from.join("\n"), 3,
            &format!("Leave it empty to allow it from anywhere.{}", if yours.is_empty() { String::new() } else { format!(" Your address right now is {yours}.") })),
    ));

    out.push_str(&view::section("Redirects"));
    let rows: String = rules
        .redirects
        .iter()
        .enumerate()
        .map(|(n, r)| format!(
            r#"<tr><td class="mono wrap">{}</td><td class="mono wrap">{}</td><td class="muted">{}</td><td class="end">{}</td></tr>"#,
            esc(&r.from), esc(&r.to), if r.for_now { "For now" } else { "For good" },
            if can { view::action_button(&format!("{base}/security/unredirect?n={n}&from={}", view::urlencode(&r.from)), "Remove", "text danger small", None) } else { String::new() },
        ))
        .collect();
    if !rows.is_empty() {
        out.push_str(&view::table(&["From", "To", "Kind", "end:"], &rows));
    }
    if can {
        out.push_str(&format!(
            r#"<form method="post" action="{base}/security/redirect"><div class="card padded"><div class="inline-form">{}{}{}<button class="btn" type="submit">Add</button></div>
<p class="hint">End both with <code>*</code> to move everything below a folder: <code>/blog/*</code> to <code>/articles/*</code>.</p></div></form>"#,
            view::field_full("from", "Old path, such as /about-us", "text", "", None, r#" required autocapitalize="none" spellcheck="false""#),
            view::field_full("to", "New path or web address", "text", "", None, r#" required autocapitalize="none" spellcheck="false""#),
            view::select("kind", "Kind", r#"<option value="good">For good (301)</option><option value="now">For now (302)</option>"#, None, false),
        ));
    }
    Ok(out)
}

/// The lines of a list of addresses, checked.
fn addresses(text: &str) -> Result<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    for word in text.split(|c: char| c.is_whitespace() || c == ',').filter(|w| !w.is_empty()) {
        if Range::parse(word).is_none() {
            return Err(ProError::BadRequest(format!("“{word}” is not an address or a range of addresses.")));
        }
        if !out.iter().any(|o| o == word) {
            out.push(word.to_string());
        }
    }
    if out.len() > MOST {
        return Err(ProError::BadRequest(format!("At most {MOST} addresses fit in this list.")));
    }
    Ok(out)
}

/// A redirect as somebody typed it. A whole address of this site is fine.
fn redirect_from(from: &str, to: &str, for_now: bool, hosts: &[String]) -> Result<Redirect> {
    let bad = |m: &str| Err(ProError::BadRequest(m.to_string()));
    let own_path = |text: &str| -> String {
        let rest = text.strip_prefix("https://").or_else(|| text.strip_prefix("http://"));
        match rest.map(|r| r.split_once('/').unwrap_or((r, ""))) {
            Some((host, path)) if hosts.iter().any(|h| *h == pro_core::normalize_host(host)) => format!("/{path}"),
            _ => text.to_string(),
        }
    };
    let (from, to) = (own_path(from), own_path(to));
    if local(&from).is_none() || from.contains(['?', '#']) {
        return bad("The old path starts with / and is a page of this site.");
    }
    if from == "/" || from == "/*" {
        return bad("That would send the whole site away. To move a site, connect its new domain under Domains.");
    }
    if could_be_admin(&from) || from.starts_with(crate::site::PRIVATE_PREFIX) {
        return bad("The admin’s own pages cannot be redirected.");
    }
    if from.trim_end_matches('*').contains('*') || to.matches('*').count() > 1 {
        return bad("A * can only stand at the end.");
    }
    if to.contains('*') && !from.ends_with('*') {
        return bad("End the old path with * as well.");
    }
    let elsewhere = to.starts_with("https://") || to.starts_with("http://");
    if !elsewhere && local(&to).is_none() || to.chars().any(|c| c.is_control() || c == ' ') {
        return bad("The new address is a path starting with /, or a whole address starting with https://.");
    }
    if from.trim_end_matches('/') == to.trim_end_matches('/') {
        return bad("Both are the same page.");
    }
    Ok(Redirect { from, to, for_now })
}

/// `POST …/sites/{id}/security/{what}`.
pub async fn change(
    side: Side,
    State(state): State<AppState>,
    client: crate::client_ip::ClientAddr,
    headers: HeaderMap,
    Path((id, what)): Path<(String, String)>,
    Query(query): Query<HashMap<String, String>>,
    body: String,
) -> Response {
    let back = format!("{}/security", side.site(&id));
    reply::or_redirect(&back, &state.chrome(&headers), async {
        let here = Here::act(&state, &headers, side, &id, StaffRole::Admin).await?;
        let form = Fields::parse(&body);
        let mut rules = load(&state, &id).await?;
        let mut done = Flash::ok("Saved.");
        match what.as_str() {
            "closed" => {
                rules.closed = form.has("closed");
                rules.closed_title = form.get("title").chars().take(120).collect();
                rules.closed_text = form.get("text").chars().take(1000).collect();
                done = Flash::ok(if rules.closed { "The site is closed. Visitors see the maintenance page." } else { "The site is open." });
            }
            "wall" => {
                let password = form.get("password");
                rules.wall = form.has("wall");
                if rules.wall && password.chars().count() < 4 {
                    return Err(ProError::BadRequest("Choose a password of at least 4 characters.".into()));
                }
                rules.password = if password.is_empty() { String::new() } else { seal_password(&state, &id, &password)? };
                done = Flash::ok(if rules.wall { "Visitors are asked for the password now." } else { "No password is asked for." });
            }
            "blocked" => rules.blocked = addresses(&form.get("list"))?,
            "admin" => {
                rules.admin_from = addresses(&form.get("list"))?;
                let mine = state.visitor_ip(&headers, client);
                let allowed = rules.admin_from.is_empty() || mine.is_some_and(|ip| rules.admin_from.iter().filter_map(|t| Range::parse(t)).any(|r| r.has(ip)));
                if !allowed {
                    done = Flash::warn("Saved. Your own address is not in the list, so you cannot open the admin from here.");
                }
            }
            "redirect" => {
                if rules.redirects.len() >= MOST {
                    return Err(ProError::BadRequest(format!("At most {MOST} redirects fit in this list.")));
                }
                let hosts: Vec<String> = pro_db::domains::list_for_tenant(&state.db, &id).await?.into_iter().map(|d| pro_core::normalize_host(&d.domain)).collect();
                let new = redirect_from(&form.get("from"), &form.get("to"), form.get("kind") == "now", &hosts)?;
                rules.redirects.retain(|r| r.from != new.from);
                done = Flash::ok(format!("{} now leads to {}.", new.from, new.to));
                rules.redirects.push(new);
            }
            "unredirect" => {
                let n: usize = query.get("n").and_then(|n| n.parse().ok()).unwrap_or(usize::MAX);
                // By its place and its path: the list may have changed since.
                if rules.redirects.get(n).is_some_and(|r| Some(&r.from) == query.get("from")) {
                    rules.redirects.remove(n);
                }
                done = Flash::ok("Removed.");
            }
            "link" => {
                rules.pass = ids::secret_token();
                done = Flash::ok("The old private link no longer works.");
            }
            _ => return Err(ProError::NotFound("No such page.".into())),
        }
        save(&state, &id, &rules).await?;
        here.note(&state, "tenant.security_changed", serde_json::json!({"what": what})).await;
        Ok(redirect_with(&back, done))
    }.await)
}

/// `GET …/sites/{id}/look`: the site as visitors would see it, past its own
/// maintenance page or password.
pub async fn look(side: Side, State(state): State<AppState>, headers: HeaderMap, Path(id): Path<String>) -> Response {
    reply::or_redirect(&side.site(&id), &state.chrome(&headers), async {
        crate::access::from_here(&headers)?;
        let here = Here::any(&state, &headers, side, &id, StaffRole::Support).await?;
        let origin = state.config.public_origin(&crate::own::host_of(&state, &here.tenant).await?);
        Ok(reply::redirect(&way_in(&state, &here.tenant, &origin, "/").await?))
    }.await)
}

/// `GET …/sites/{id}/security`.
pub async fn page(side: Side, State(state): State<AppState>, client: crate::client_ip::ClientAddr, headers: HeaderMap, Path(id): Path<String>, Query(query): Query<HashMap<String, String>>) -> Response {
    let result = async {
        let here = Here::look(&state, &headers, side, &id, StaffRole::Support).await?;
        let inner = part(&state, &here, state.visitor_ip(&headers, client)).await?;
        here.page(&state, &headers, Part::Security, &query, &inner).await
    }.await;
    crate::here::page_or_sign_in(&state, &headers, side, result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_range_holds_exactly_its_addresses() {
        let ip = |s: &str| s.parse::<IpAddr>().unwrap();
        let r = Range::parse("203.0.113.64/26").unwrap();
        assert!(r.has(ip("203.0.113.64")) && r.has(ip("203.0.113.127")));
        assert!(!r.has(ip("203.0.113.63")) && !r.has(ip("203.0.113.128")) && !r.has(ip("2001:db8::1")));
        assert!(Range::parse("203.0.113.7").unwrap().has(ip("::ffff:203.0.113.7")), "the same visitor over IPv6");
        assert!(Range::parse("2001:db8::/33").unwrap().has(ip("2001:db8:7fff::1")));
        assert!(!Range::parse("2001:db8::/33").unwrap().has(ip("2001:db8:8000::1")));
        assert!(Range::parse("0.0.0.0/0").unwrap().has(ip("8.8.8.8")));
        for bad in ["", "x", "1.2.3", "1.2.3.4/33", "::1/129", "1.2.3.4/"] {
            assert!(Range::parse(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn the_admin_is_recognised_however_it_is_written() {
        for yes in ["/vuuut", "/vuuut/posts/", "/ghost/", "//Vuuut/", "/%76uuut/signin", "/./ghost/x", "/x/../vuuut/"] {
            assert!(could_be_admin(yes), "{yes}");
        }
        for no in ["/", "/ghostwriting/", "/vuuutish", "/vuuut/api/content/posts/", "/about/vuuut/"] {
            assert!(!could_be_admin(no), "{no}");
        }
        assert!(!is_admin("//vuuut/"), "an odd one is not let past the maintenance page");
    }

    #[test]
    fn redirects_keep_the_query_and_never_go_round() {
        let r = |from: &str, to: &str| Redirect { from: from.into(), to: to.into(), for_now: false };
        let rules = Rules { redirects: vec![r("/old/", "/new/"), r("/blog/*", "/articles/*"), r("/shop/*", "https://shop.example.com/")], ..Default::default() };
        let to = |p: &str, q: Option<&str>| redirected(&rules, p, q).map(|(t, _)| t);
        assert_eq!(to("/old", Some("a=1")).unwrap(), "/new/?a=1");
        assert_eq!(to("/blog/2026/a%20b/", None).unwrap(), "/articles/2026/a%20b/");
        assert_eq!(to("/shop/x", None).unwrap(), "https://shop.example.com/");
        assert_eq!(to("/new/", None), None);
        let loops = Rules { redirects: vec![r("/a/*", "/a/*")], ..Default::default() };
        assert_eq!(redirected(&loops, "/a/b", None), None);
    }

    #[test]
    fn a_redirect_is_checked_when_it_is_typed() {
        let hosts = vec!["example.com".to_string()];
        let ok = |f: &str, t: &str| redirect_from(f, t, false, &hosts);
        assert_eq!(ok("https://example.com/a", "/b").unwrap().from, "/a");
        assert_eq!(ok("/a", "https://example.com/b").unwrap().to, "/b");
        assert!(ok("/a/*", "https://other.com/*").is_ok());
        for (f, t) in [("a", "/b"), ("/", "/b"), ("/a", "javascript:x"), ("/a", "//evil.com"), ("/vuuut/", "/b"), ("/a", "/a/"), ("/a", "/b/*"), ("/a", "/b\\c d")] {
            assert!(ok(f, t).is_err(), "{f} {t}");
        }
    }
}
