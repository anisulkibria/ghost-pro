//! Phase 6, end to end through the real router: two steps and passkeys,
//! teams, giving a site away, what staff may open, requests for help, notices
//! and the status page, the API and webhooks, the automatic emails, and
//! leaving.
use axum::body::Body;
use axum::http::{header, HeaderMap, Request, StatusCode};
use pro_core::{two_step as codes, Account, Config, StaffRole, Tenant};
use pro_db::sessions::Subject;
use pro_web::two_step::b64;
use ring::signature::KeyPair;
use serde_json::{json, Value};
use std::sync::Arc;
use tower::ServiceExt;

const LOCAL: &str = "localhost:8080";
const PUBLIC: &str = "pro.example.com";
const PASSWORD: &str = "a-long-enough-password";

struct Dir(std::path::PathBuf);
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Site {
    state: pro_web::AppState,
    host: &'static str,
    origin: String,
    _dir: Dir,
}

async fn platform(host: &'static str) -> Site {
    let dir = Dir(std::env::temp_dir().join(format!("pro-people-{}", pro_core::ids::object_id())));
    std::fs::create_dir_all(&dir.0).unwrap();
    let origin = if host == PUBLIC { format!("https://{host}") } else { format!("http://{host}") };
    let mut config: Config = serde_json::from_value(json!({
        "url": origin, "subdomainBase": if host == PUBLIC { "sites.example.net" } else { "localhost" },
        "paths": { "vuuutBinary": "/bin/sh", "dataDir": dir.0.to_str().unwrap() },
        "ssl": { "enabled": false }, "mail": { "transport": "log" }, "billing": { "provider": "none" },
    }))
    .unwrap();
    config.plans = pro_core::plans::default_plans();
    let config = Arc::new(config);
    let db = pro_db::pool::open_in_memory().await.unwrap();
    let settings = Arc::new(pro_db::SettingsStore::load(&db, config.clone()).await.unwrap());
    // Nothing here may look for answers on the internet.
    settings.save(&db, &[("support.places".into(), Some(json!("")))], StaffRole::Owner, "system").await.unwrap();
    let state = pro_web::AppState {
        db,
        settings,
        supervisor: Arc::new(pro_supervisor::Supervisor::new(config.clone()).unwrap()),
        hosts: Arc::new(pro_proxy::Router::new(config.host(), config.subdomain_base.clone())),
        config,
        forwarder: pro_proxy::Forwarder::new(),
        throttle: Default::default(),
        proxies: Default::default(),
        certs: Default::default(),
        metering: Default::default(),
        tools: Default::default(),
        role: Default::default(),
    };
    Site { state, host, origin, _dir: dir }
}

/// A browser: it keeps its cookies.
struct Browser<'a> {
    site: &'a Site,
    cookies: Vec<(String, String)>,
}

struct Answer {
    status: StatusCode,
    headers: HeaderMap,
    body: String,
}

impl Answer {
    fn to(&self) -> &str {
        self.headers.get(header::LOCATION).and_then(|v| v.to_str().ok()).unwrap_or("")
    }
    /// The message it leaves on the next page.
    fn said(&self) -> String {
        let q = self.to().split_once('?').map(|(_, q)| q).unwrap_or("");
        form_urlencoded_parse(q).into_iter().find(|(k, _)| matches!(k.as_str(), "ok" | "err" | "error" | "warn")).map(|(_, v)| v).unwrap_or_default()
    }
    fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or_else(|_| panic!("not JSON: {}", self.body))
    }
}

fn form_urlencoded_parse(q: &str) -> Vec<(String, String)> {
    form_urlencoded::parse(q.as_bytes()).into_owned().collect()
}

impl Browser<'_> {
    fn new(site: &Site) -> Browser<'_> {
        Browser { site, cookies: Vec::new() }
    }

    async fn send(&mut self, method: &str, path: &str, form: Option<&[(&str, &str)]>) -> Answer {
        let mut r = Request::builder().method(method).uri(path).header(header::HOST, self.site.host).header("origin", &self.site.origin);
        if !self.cookies.is_empty() {
            r = r.header(header::COOKIE, self.cookies.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("; "));
        }
        let body = match form {
            Some(f) => {
                r = r.header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
                Body::from(form_urlencoded::Serializer::new(String::new()).extend_pairs(f).finish())
            }
            None => Body::empty(),
        };
        let response = pro_web::entry(self.site.state.clone()).oneshot(r.body(body).unwrap()).await.unwrap();
        let (status, headers) = (response.status(), response.headers().clone());
        for c in headers.get_all(header::SET_COOKIE) {
            let (name, value) = c.to_str().unwrap().split(';').next().unwrap().split_once('=').unwrap();
            self.cookies.retain(|(n, _)| n != name);
            if !value.is_empty() {
                self.cookies.push((name.into(), value.into()));
            }
        }
        let body = String::from_utf8_lossy(&axum::body::to_bytes(response.into_body(), 8 << 20).await.unwrap()).into_owned();
        Answer { status, headers, body }
    }
    async fn get(&mut self, path: &str) -> Answer {
        self.send("GET", path, None).await
    }
    async fn post(&mut self, path: &str, form: &[(&str, &str)]) -> Answer {
        self.send("POST", path, Some(form)).await
    }
    async fn page(&mut self, path: &str) -> String {
        let a = self.get(path).await;
        assert_eq!(a.status, StatusCode::OK, "{path}: {}", a.to());
        a.body
    }
}

async fn customer(site: &Site, email: &str, name: &str) -> Account {
    let hash = pro_db::accounts::hash_password(PASSWORD).unwrap();
    let a = pro_db::accounts::create(&site.state.db, email, name, &hash).await.unwrap();
    pro_db::accounts::mark_verified(&site.state.db, &a.id).await.unwrap();
    a
}

async fn signed_in<'a>(site: &'a Site, email: &str) -> Browser<'a> {
    let mut b = Browser::new(site);
    let a = b.post("/dashboard/signin", &[("email", email), ("password", PASSWORD)]).await;
    assert_eq!(a.to(), "/dashboard", "{}", a.body);
    b
}

async fn staff<'a>(site: &'a Site, email: &str, role: StaffRole) -> (String, Browser<'a>) {
    let s = pro_db::staff::create(&site.state.db, email, "Grace Hopper", PASSWORD, role).await.unwrap();
    let mut b = Browser::new(site);
    let a = b.post("/owner/signin", &[("email", email), ("password", PASSWORD)]).await;
    assert_eq!(a.to(), "/owner/dashboard", "{}", a.body);
    (s.id, b)
}

async fn a_site(site: &Site, account: &str, slug: &str) -> Tenant {
    let db = &site.state.db;
    let t = pro_db::tenants::create(db, account, slug, &format!("The {slug}"), "starter", &pro_core::now_iso(), 21_000, 28_999).await.unwrap();
    pro_db::tenants::set_status(db, &t.id, pro_core::TenantStatus::Active).await.unwrap();
    pro_db::domains::add(db, &t.id, &site.state.config.tenant_host(slug), pro_core::DomainKind::Subdomain, true).await.unwrap();
    pro_db::tenants::get(db, &t.id).await.unwrap()
}

/// What an authenticator app would show, read off the page like a person does.
fn secret_on(page: &str) -> String {
    let at = page.find("Or type it in: <code>").expect("the secret in letters") + 21;
    page[at..].split('<').next().unwrap().replace(' ', "")
}

fn code(secret: &str, later: i64) -> String {
    codes::code_at(secret, codes::step_of(chrono::Utc::now().timestamp()) + later).unwrap()
}

#[tokio::test]
async fn a_customer_sets_up_an_app_and_signs_in_with_it() {
    let site = platform(LOCAL).await;
    customer(&site, "ada@example.com", "Ada").await;
    let mut ada = signed_in(&site, "ada@example.com").await;
    let page = ada.page("/dashboard/account/two-step").await;
    let secret = secret_on(&page);
    assert!(page.contains("<svg viewBox") && page.contains("QR code"));
    assert_eq!(secret_on(&ada.page("/dashboard/account/two-step").await), secret, "reloading does not undo the scan");
    let wrong = ada.post("/dashboard/account/two-step", &[("code", "000000")]).await;
    assert!(wrong.said().contains("not right"), "{}", wrong.said());
    let used = code(&secret, 0);
    let on = ada.post("/dashboard/account/two-step", &[("code", &used)]).await;
    assert_eq!(on.status, StatusCode::OK);
    let recovery: Vec<String> = on.body.split(r#"<pre class="codes">"#).nth(1).unwrap().split("</pre>").next().unwrap().lines().map(String::from).collect();
    assert_eq!(recovery.len(), 10);
    assert!(ada.page("/dashboard/account").await.contains("10 recovery codes left"));

    // The password alone gives nothing.
    let mut again = Browser::new(&site);
    let a = again.post("/dashboard/signin", &[("email", "ada@example.com"), ("password", PASSWORD)]).await;
    assert_eq!(a.to(), "/dashboard/signin/step");
    assert_eq!(again.get("/dashboard").await.to(), "/dashboard/signin");
    assert!(again.page("/dashboard/signin/step").await.contains("ada@example.com"));
    // The code that turned it on has been used.
    assert!(again.post("/dashboard/signin/step", &[("code", &used)]).await.said().contains("not right"));
    let a = again.post("/dashboard/signin/step", &[("code", &code(&secret, 1))]).await;
    assert_eq!(a.to(), "/dashboard");
    assert!(!again.cookies.iter().any(|(n, _)| n == "pro_step"));
    again.page("/dashboard").await;

    // A recovery code, once.
    for (n, works) in [(1, true), (2, false)] {
        let mut lost = Browser::new(&site);
        lost.post("/dashboard/signin", &[("email", "ada@example.com"), ("password", PASSWORD)]).await;
        let a = lost.post("/dashboard/signin/step", &[("code", &recovery[3].to_uppercase())]).await;
        assert_eq!(a.to() == "/dashboard", works, "try {n}");
    }

    // Off again, with the password.
    assert!(ada.post("/dashboard/account/two-step/off", &[("password", "wrong")]).await.said().contains("not correct"));
    ada.post("/dashboard/account/two-step/off", &[("password", PASSWORD)]).await;
    signed_in(&site, "ada@example.com").await;
}

#[tokio::test]
async fn guessing_codes_is_stopped() {
    let site = platform(LOCAL).await;
    customer(&site, "ada@example.com", "Ada").await;
    let mut ada = signed_in(&site, "ada@example.com").await;
    let secret = secret_on(&ada.page("/dashboard/account/two-step").await);
    ada.post("/dashboard/account/two-step", &[("code", &code(&secret, 0))]).await;
    let mut b = Browser::new(&site);
    b.post("/dashboard/signin", &[("email", "ada@example.com"), ("password", PASSWORD)]).await;
    for _ in 0..6 {
        b.post("/dashboard/signin/step", &[("code", "123456")]).await;
    }
    let a = b.post("/dashboard/signin/step", &[("code", &code(&secret, 1))]).await;
    assert_ne!(a.to(), "/dashboard", "even the right one, now");
}

#[tokio::test]
async fn staff_have_to_use_two_steps_on_a_public_platform() {
    let site = platform(PUBLIC).await;
    let db = &site.state.db;
    let s = pro_db::staff::create(db, "ops@example.com", "Grace", PASSWORD, StaffRole::Owner).await.unwrap();
    // A session from before it was asked for.
    let old = pro_db::sessions::create(db, Subject::Staff, &s.id, None, None, false).await.unwrap();
    let mut b = Browser::new(&site);
    b.cookies.push(("__Host-pro_staff".into(), old));
    assert_eq!(b.get("/owner/dashboard").await.to(), "/owner/signin");

    let mut b = Browser::new(&site);
    let a = b.post("/owner/signin", &[("email", "ops@example.com"), ("password", PASSWORD)]).await;
    assert_eq!(a.to(), "/owner/signin/setup");
    let secret = secret_on(&b.page("/owner/signin/setup").await);
    let a = b.post("/owner/signin/setup", &[("code", &code(&secret, 0))]).await;
    assert_eq!(a.status, StatusCode::OK);
    assert!(a.body.contains("Keep these codes"));
    assert!(b.page("/owner/staff").await.contains("Two steps"));
    // It cannot be switched off while it is asked for.
    assert!(b.post("/owner/account/two-step/off", &[("password", PASSWORD)]).await.said().contains("two steps"));

    // And not at all on somebody's own computer.
    let local = platform(LOCAL).await;
    staff(&local, "ops@example.com", StaffRole::Owner).await;
}

/// Plays a phone or laptop with one passkey.
struct Key {
    pair: ring::signature::EcdsaKeyPair,
    counter: u32,
}

impl Key {
    fn new() -> Key {
        let rng = ring::rand::SystemRandom::new();
        let alg = &ring::signature::ECDSA_P256_SHA256_ASN1_SIGNING;
        let doc = ring::signature::EcdsaKeyPair::generate_pkcs8(alg, &rng).unwrap();
        Key { pair: ring::signature::EcdsaKeyPair::from_pkcs8(alg, doc.as_ref(), &rng).unwrap(), counter: 1 }
    }
    fn answer(&mut self, kind: &str, o: &Value, origin: &str) -> (String, Vec<u8>) {
        self.counter += 1;
        let client = json!({"type": kind, "challenge": b64(o["challenge"].as_str().unwrap().as_bytes()), "origin": origin}).to_string();
        let mut data = ring::digest::digest(&ring::digest::SHA256, o["host"].as_str().unwrap().as_bytes()).as_ref().to_vec();
        data.push(0b101);
        data.extend_from_slice(&self.counter.to_be_bytes());
        (client, data)
    }
    fn public(&self) -> Vec<u8> {
        let mut spki = vec![0x30, 0x59, 0x30, 0x13, 6, 7, 0x2a, 0x86, 0x48, 0xce, 0x3d, 2, 1, 6, 8, 0x2a, 0x86, 0x48, 0xce, 0x3d, 3, 1, 7, 3, 0x42, 0];
        spki.extend_from_slice(self.pair.public_key().as_ref());
        spki
    }
    async fn sign_in(&mut self, b: &mut Browser<'_>, side: &str, origin: &str) -> Answer {
        let o = b.post(&format!("{side}/signin/passkey/challenge"), &[]).await.json();
        let (client, data) = self.answer("webauthn.get", &o, origin);
        let mut said = data.clone();
        said.extend_from_slice(ring::digest::digest(&ring::digest::SHA256, client.as_bytes()).as_ref());
        let signature = self.pair.sign(&ring::rand::SystemRandom::new(), &said).unwrap();
        b.post(&format!("{side}/signin/passkey"), &[("id", "a2V5"), ("client", &b64(client.as_bytes())), ("data", &b64(&data)), ("signature", &b64(signature.as_ref()))]).await
    }
}

#[tokio::test]
async fn a_passkey_signs_in_without_a_password() {
    let site = platform(LOCAL).await;
    customer(&site, "ada@example.com", "Ada").await;
    let mut ada = signed_in(&site, "ada@example.com").await;
    let a = ada.get("/dashboard/account").await;
    let policy = a.headers["content-security-policy"].to_str().unwrap();
    assert!(policy.contains("script-src 'self'") && policy.contains("form-action 'self'"));
    assert_eq!(ada.get("/assets/passkey.js").await.status, StatusCode::OK);

    let mut key = Key::new();
    let o = ada.post("/dashboard/account/passkeys/challenge", &[]).await.json();
    let (client, data) = key.answer("webauthn.create", &o, &site.origin);
    let (client, data, public) = (b64(client.as_bytes()), b64(&data), b64(&key.public()));
    let new = [("id", "a2V5"), ("client", client.as_str()), ("data", &data), ("key", &public), ("alg", "-7"), ("name", "Laptop")];
    assert!(ada.post("/dashboard/account/passkeys", &new).await.said().contains("password"), "not with the session alone");
    let mut with = new.to_vec();
    with.push(("password", PASSWORD));
    assert!(ada.post("/dashboard/account/passkeys", &with).await.said().contains("added"));
    assert!(ada.post("/dashboard/account/passkeys", &with).await.said().contains("too long"), "each question is answered once");

    let mut b = Browser::new(&site);
    assert_eq!(key.sign_in(&mut b, "/dashboard", &site.origin).await.to(), "/dashboard");
    b.page("/dashboard").await;
    // Not for a page that looks like ours, not for the other dashboard.
    let mut b = Browser::new(&site);
    assert_ne!(key.sign_in(&mut b, "/dashboard", "http://localhost.evil.net").await.to(), "/dashboard");
    assert!(key.sign_in(&mut b, "/owner", &site.origin).await.said().contains("not known here"));
    // A copy of the key that counts from an earlier number.
    key.counter = 1;
    assert_ne!(key.sign_in(&mut b, "/dashboard", &site.origin).await.to(), "/dashboard");
    // With a passkey, the password asks for the second step too.
    let a = b.post("/dashboard/signin", &[("email", "ada@example.com"), ("password", PASSWORD)]).await;
    assert_eq!(a.to(), "/dashboard/signin/step");
}

fn token_in(text: &str) -> String {
    let at = text.find("token=").unwrap_or_else(|| panic!("no link in: {text}")) + 6;
    text[at..].chars().take_while(char::is_ascii_alphanumeric).collect()
}

#[tokio::test]
async fn people_in_a_team_do_what_they_were_let_in_for() {
    let site = platform(LOCAL).await;
    let ada = customer(&site, "ada@example.com", "Ada").await;
    customer(&site, "ben@example.com", "Ben").await;
    let (one, two) = (a_site(&site, &ada.id, "one").await, a_site(&site, &ada.id, "two").await);
    let mut owner = signed_in(&site, "ada@example.com").await;

    let a = owner.post("/dashboard/team", &[("email", "ben@example.com"), ("site", &one.id), ("role", "billing")]).await;
    assert!(a.said().contains("whole account"), "{}", a.said());
    let a = owner.post("/dashboard/team", &[("email", "ben@example.com"), ("site", &one.id), ("role", "viewer")]).await;
    let token = token_in(&a.said());

    // Somebody else with the link gets nothing.
    customer(&site, "eve@example.com", "Eve").await;
    let mut eve = signed_in(&site, "eve@example.com").await;
    assert!(eve.page(&format!("/join?token={token}")).await.contains("sent to ben@example.com"));
    assert!(eve.post("/join", &[("token", &token)]).await.said().contains("another address"));

    // Ben follows the link signed out, and comes back to it.
    let mut ben = Browser::new(&site);
    assert!(ben.page(&format!("/join?token={token}")).await.contains("Sign in as ben@example.com"));
    let a = ben.post("/dashboard/signin", &[("email", "ben@example.com"), ("password", PASSWORD)]).await;
    assert_eq!(a.to(), format!("/join?token={token}"));
    ben.post("/join", &[("token", &token)]).await;
    let list = ben.page("/dashboard").await;
    assert!(list.contains("The one") && !list.contains("The two"), "only the site he was let into");
    assert!(list.contains("Switch account") && !list.contains(r#"href="/dashboard/billing""#));

    // A viewer looks.
    let page = ben.page(&format!("/dashboard/sites/{}/settings", one.id)).await;
    assert!(page.contains(r#"<fieldset class="frozen" disabled>"#) && !page.contains("Delete this site"));
    assert_eq!(ben.get(&format!("/dashboard/sites/{}", two.id)).await.status, StatusCode::NOT_FOUND);
    assert_eq!(ben.get("/dashboard/billing").await.status, StatusCode::FORBIDDEN);
    for path in ["backup", "restart", "delete", "support", "update-hour", "staging/make"] {
        let a = ben.post(&format!("/dashboard/sites/{}/{path}", one.id), &[]).await;
        assert!(a.said().contains("viewer"), "{path}: {} {}", a.status, a.said());
    }
    for path in ["/dashboard/new", "/dashboard/team", "/dashboard/dns-providers", "/dashboard/api"] {
        assert_eq!(ben.get(path).await.status, StatusCode::FORBIDDEN, "{path}");
    }
    // His own things stay his: this is about Ben, wherever he works.
    let page = ben.page("/dashboard/account").await;
    assert!(page.contains("ben@example.com") && !page.contains("ada@example.com"));

    // A developer works.
    let m = pro_db::team::of_account(&site.state.db, &ada.id).await.unwrap().remove(0);
    owner.post(&format!("/dashboard/team/{}/role", m.id), &[("role", "developer")]).await;
    let a = ben.post(&format!("/dashboard/sites/{}/backup", one.id), &[]).await;
    assert!(a.said().contains("Backup started"), "{}", a.said());
    assert!(ben.post(&format!("/dashboard/sites/{}/delete", one.id), &[]).await.said().contains("more than that"));
    assert_eq!(ben.post(&format!("/dashboard/sites/{}/backup", two.id), &[]).await.said(), "No such site.");

    // An owner may make keys, and has none left once they are not one.
    let all = pro_db::team::invite(&site.state.db, &ada.id, None, "eve@example.com", pro_core::TeamRole::Owner, "").await.unwrap();
    let eve_id = pro_db::accounts::find_by_email(&site.state.db, "eve@example.com").await.unwrap().unwrap().id;
    pro_db::team::accept(&site.state.db, &all.id, &eve_id).await.unwrap();
    eve.post("/dashboard/accounts", &[("account", &ada.id)]).await;
    let key = shown_once(&eve.post("/dashboard/api/keys", &[("name", "x"), ("right-read", "1")]).await);
    assert_eq!(api(&site, "GET", "/sites", &key, None).await.1["sites"].as_array().unwrap().len(), 2);
    owner.post(&format!("/dashboard/team/{}/role", all.id), &[("role", "viewer")]).await;
    assert_eq!(api(&site, "GET", "/sites", &key, None).await.0, StatusCode::UNAUTHORIZED);

    // Back to his own, which is empty, and out for good.
    ben.post("/dashboard/accounts", &[("account", &pro_db::accounts::find_by_email(&site.state.db, "ben@example.com").await.unwrap().unwrap().id)]).await;
    assert!(!ben.page("/dashboard").await.contains("The one"));
    ben.post("/dashboard/accounts", &[("account", &ada.id)]).await;
    assert!(ben.page("/dashboard").await.contains("The one"));
    owner.post(&format!("/dashboard/team/{}/remove", m.id), &[]).await;
    assert!(!ben.page("/dashboard").await.contains("The one"), "the cookie alone opens nothing");
    assert!(owner.page("/dashboard/team").await.contains("Somebody removed from the team"));
}

#[tokio::test]
async fn a_site_is_given_to_somebody_who_says_yes() {
    let site = platform(LOCAL).await;
    let db = &site.state.db;
    let ada = customer(&site, "ada@example.com", "Ada").await;
    let t = a_site(&site, &ada.id, "one").await;
    let sub = |status: &'static str, ending: bool| pro_db::subscriptions::Upsert {
        account_id: "", tenant_id: None, provider: "stripe", provider_subscription_id: Some("sub_1"), status: Some(status), plan_slug: Some("starter"),
        cancel_at_period_end: Some(ending), ..Default::default()
    };
    let end = pro_core::days_from_now(20);
    pro_db::subscriptions::upsert(db, pro_db::subscriptions::Upsert { account_id: &ada.id, tenant_id: Some(&t.id), current_period_end: Some(&end), ..sub("active", false) }).await.unwrap();
    let mut owner = signed_in(&site, "ada@example.com").await;
    let give = |b: &'static str| [("email", "ben@example.com"), ("password", b)];
    let at = format!("/dashboard/sites/{}/transfer", t.id);
    assert!(owner.post(&at, &give(PASSWORD)).await.said().contains("Cancel what you pay"));
    pro_db::subscriptions::upsert(db, pro_db::subscriptions::Upsert { account_id: &ada.id, tenant_id: Some(&t.id), ..sub("active", true) }).await.unwrap();
    assert!(owner.post(&at, &give("wrong")).await.said().contains("not correct"));
    let token = token_in(&owner.post(&at, &give(PASSWORD)).await.said());

    // Ben makes an account for it, and is brought back to the offer.
    let mut ben = Browser::new(&site);
    ben.page(&format!("/join?token={token}")).await;
    let a = ben.post("/signup", &[("name", "Ben"), ("email", "ben@example.com"), ("password", PASSWORD)]).await;
    assert_eq!(a.to(), format!("/join?token={token}"));
    assert!(ben.page(&format!("/join?token={token}")).await.contains("Take the site"));
    let a = ben.post("/join", &[("token", &token)]).await;
    assert!(a.to().starts_with(&format!("/dashboard/sites/{}", t.id)), "{}", a.said());
    ben.page(&format!("/dashboard/sites/{}", t.id)).await;
    assert_eq!(owner.get(&format!("/dashboard/sites/{}", t.id)).await.status, StatusCode::NOT_FOUND);
    let new = pro_db::tenants::get(db, &t.id).await.unwrap();
    assert_ne!(new.account_id, ada.id);
    let old = pro_db::subscriptions::find_by_provider_id(db, "stripe", "sub_1").await.unwrap().unwrap();
    assert_eq!((old.account_id, old.tenant_id), (ada.id.clone(), None), "what Ada paid stays Ada's");
    assert!(ben.post("/join", &[("token", &token)]).await.said().contains("expired or already"));
}

#[tokio::test]
async fn staff_stay_out_of_what_is_closed_for_them() {
    let site = platform(LOCAL).await;
    let ada = customer(&site, "ada@example.com", "Ada").await;
    let (_, mut boss) = staff(&site, "boss@example.com", StaffRole::Owner).await;
    let (id, mut ops) = staff(&site, "ops@example.com", StaffRole::Admin).await;
    ops.page("/owner/revenue").await;
    boss.page(&format!("/owner/staff/{id}")).await;
    boss.post(&format!("/owner/staff/{id}"), &[("money", "none"), ("domains", "look"), ("sites", "change")]).await;
    for path in ["/owner/revenue", "/owner/plans", &format!("/owner/customers/{}/payments", ada.id)] {
        let a = ops.get(path).await;
        assert_eq!(a.status, StatusCode::FORBIDDEN, "{path}");
        assert!(a.body.contains("closed for you"));
    }
    let home = ops.page("/owner/dashboard").await;
    assert!(!home.contains(r#"href="/owner/revenue""#) && !home.contains("Monthly revenue"));
    assert!(!ops.page("/owner/search?q=coupons").await.contains("/owner/plans/coupons"));
    assert!(ops.page("/owner/domains").await.contains("Domains"));
    let a = ops.post("/owner/certificates/install", &[("name", "x")]).await;
    assert!(a.status == StatusCode::FORBIDDEN && a.body.contains("not change it"));
    ops.page("/owner/customers").await;
    assert!(boss.page("/owner/staff").await.contains("Revenue and plans: closed"));
    // Only an owner decides, and an owner is never shut out.
    assert_eq!(ops.get(&format!("/owner/staff/{id}")).await.status, StatusCode::FORBIDDEN);
    boss.page("/owner/revenue").await;
}

#[tokio::test]
async fn staff_say_why_they_open_a_customers_site() {
    let site = platform(LOCAL).await;
    let ada = customer(&site, "ada@example.com", "Ada").await;
    let t = a_site(&site, &ada.id, "one").await;
    let (_, mut ops) = staff(&site, "ops@example.com", StaffRole::Support).await;
    let at = format!("/owner/sites/{}/open", t.id);
    assert!(ops.get(&at).await.said().contains("not allowed support"));
    pro_db::tenants::set_support_until(&site.state.db, &t.id, Some(&pro_core::days_from_now(1))).await.unwrap();
    assert!(ops.page(&format!("{at}?reason=Request+%231001")).await.contains("Request #1001"));
    assert!(ops.post(&at, &[("reason", "x")]).await.said().contains("Say in a few words"));
    pro_db::audit::record(&site.state.db, "staff:gone", "tenant.admin_opened", Some(&t.id), Some(&ada.id), json!({"reason": "The menu was empty"})).await;
    let mut owner = signed_in(&site, "ada@example.com").await;
    assert!(owner.page(&format!("/dashboard/sites/{}/settings", t.id)).await.contains("The menu was empty"));
}

#[tokio::test]
async fn a_customer_asks_and_support_answers() {
    let site = platform(PUBLIC).await;
    let db = &site.state.db;
    site.state.settings.save(db, &[("signup.staffTwoStep".into(), Some(json!(false)))], StaffRole::Owner, "system").await.unwrap();
    let ada = customer(&site, "ada@example.com", "Ada").await;
    let t = a_site(&site, &ada.id, "one").await;
    let logs = site.state.config.log_dir();
    std::fs::create_dir_all(&logs).unwrap();
    std::fs::write(logs.join("one.log"), "2026-12-26T10:00:00Z ERROR could not send: refused\n2026-12-26T10:01:00Z INFO fine\n2026-12-26T10:02:00Z ERROR could not send: refused\n").unwrap();
    let mut b = signed_in(&site, "ada@example.com").await;
    b.page("/dashboard/support").await;
    assert!(b.page("/dashboard/support/new?subject=Slow").await.contains(r#"value="Slow""#));
    let a = b.post("/dashboard/support/new", &[("subject", "No emails"), ("site", &t.id), ("body", "Nothing <b>arrives</b>."), ("allow", "1")]).await;
    let at = a.to().split('?').next().unwrap().to_string();
    let r = pro_db::help::of_account(db, &ada.id).await.unwrap().remove(0);
    assert_eq!(r.facts["errors"].as_array().unwrap().len(), 1, "the same error once: {}", r.facts);
    assert!(pro_db::tenants::get(db, &t.id).await.unwrap().allows_support());

    let (_, mut ops) = staff(&site, "ops@example.com", StaffRole::Support).await;
    assert!(ops.page("/owner/dashboard").await.contains("1 request waits for an answer"));
    assert!(ops.page("/owner/support").await.contains("No emails"));
    let read = ops.page(&format!("/owner/support/{}", r.id)).await;
    assert!(read.contains("could not send: refused") && read.contains("&lt;b&gt;arrives") && read.contains("Open admin"));
    ops.post(&format!("/owner/support/{}", r.id), &[("what", "note"), ("body", "Looks like their key")]).await;
    ops.post(&format!("/owner/support/{}", r.id), &[("what", "answer"), ("body", "Please save the key again.")]).await;

    assert!(b.page("/dashboard").await.contains(r#"<span class="seg-count" title="New">1</span>"#));
    let page = b.page(&at).await;
    assert!(page.contains("Please save the key again.") && page.contains("Grace, support") && !page.contains("Looks like their key"));
    assert!(!b.page("/dashboard").await.contains(r#"title="New""#));
    let sent = pro_db::subscribers::emails(db, &ada.id, 50).await.unwrap();
    assert!(sent.iter().any(|e| e.subject.contains("Answer to #1001")), "{sent:?}");
    b.post(&format!("{at}/close"), &[]).await;
    b.post(&at, &[("body", "Still nothing")]).await;
    assert!(ops.page("/owner/support?q=1001").await.contains("Needs an answer"));

    customer(&site, "eve@example.com", "Eve").await;
    let mut eve = signed_in(&site, "eve@example.com").await;
    assert_eq!(eve.get(&at).await.status, StatusCode::NOT_FOUND);
    assert!(eve.post("/dashboard/support/new", &[("subject", "x"), ("site", &t.id), ("body", "y")]).await.said().contains("No such site"));
}

#[tokio::test]
async fn notices_reach_those_they_are_for() {
    let site = platform(PUBLIC).await;
    let db = &site.state.db;
    site.state.settings.save(db, &[("signup.staffTwoStep".into(), Some(json!(false)))], StaffRole::Owner, "system").await.unwrap();
    let ada = customer(&site, "ada@example.com", "Ada").await;
    let ben = customer(&site, "ben@example.com", "Ben").await;
    a_site(&site, &ada.id, "one").await;
    let (_, mut ops) = staff(&site, "ops@example.com", StaffRole::Admin).await;
    let a = ops.post("/owner/notices", &[("title", "Finish <setup>"), ("body", "First.\n\nSecond."), ("audience", "show=unfinished"), ("email", "1")]).await;
    assert!(a.said().contains("for 1 customer"), "{}", a.said());
    assert!(ops.post("/owner/notices", &[("title", "Late"), ("audience", "show=late")]).await.said().contains("Nobody"));
    pro_web::notices::send_emails(&site.state).await.unwrap();
    pro_web::notices::send_emails(&site.state).await.unwrap();
    assert_eq!(pro_db::subscribers::emails(db, &ben.id, 50).await.unwrap().len(), 1, "once");
    assert_eq!(pro_db::subscribers::emails(db, &ada.id, 50).await.unwrap().len(), 0);
    assert!(ops.page("/owner/notices").await.contains("Sent to 1"));

    let mut b = signed_in(&site, "ben@example.com").await;
    let page = b.page("/dashboard").await;
    assert!(page.contains("Finish &lt;setup&gt;") && page.contains("<p>Second.</p>"));
    let id = pro_db::notices::all(db).await.unwrap()[0].id.clone();
    b.post(&format!("/dashboard/notices/{id}/away"), &[]).await;
    assert!(!b.page("/dashboard").await.contains("Finish"));
    assert!(!signed_in(&site, "ada@example.com").await.page("/dashboard").await.contains("Finish"));

    // The status page, for anybody.
    let mut anybody = Browser::new(&site);
    assert!(anybody.page("/status").await.contains("Everything works."));
    assert!(ops.post("/owner/status", &[("title", "Slow"), ("body", "x")]).await.said().contains("what it touches"));
    ops.post("/owner/status", &[("title", "Emails are late"), ("body", "We are looking."), ("impact", "slow"), ("part-email", "1")]).await;
    let page = anybody.page("/status").await;
    assert!(page.contains("Emails are late") && page.contains("Slow") && !page.contains("Everything works."));
    assert_eq!(anybody.get("/status.json").await.json()["ok"], false);
    assert!(b.page("/dashboard").await.contains("Emails are late"));
    let id = pro_db::notices::incidents(db, 9).await.unwrap()[0].id.clone();
    ops.post(&format!("/owner/status/{id}"), &[("state", "solved"), ("body", "They arrive again.")]).await;
    let page = anybody.page("/status").await;
    assert!(page.contains("Everything works.") && page.contains("They arrive again."));
    assert!(!b.page("/dashboard").await.contains("Emails are late"));
}

async fn api(site: &Site, method: &str, path: &str, key: &str, body: Option<Value>) -> (StatusCode, Value) {
    let mut r = Request::builder().method(method).uri(format!("/api/v1{path}")).header(header::HOST, site.host);
    if !key.is_empty() {
        r = r.header(header::AUTHORIZATION, format!("Bearer {key}"));
    }
    let r = r.body(body.map(|b| Body::from(b.to_string())).unwrap_or_else(Body::empty)).unwrap();
    let a = pro_web::entry(site.state.clone()).oneshot(r).await.unwrap();
    let status = a.status();
    (status, serde_json::from_slice(&axum::body::to_bytes(a.into_body(), 1 << 20).await.unwrap()).unwrap_or_default())
}

fn shown_once(a: &Answer) -> String {
    a.body.split(r#"<pre class="codes">"#).nth(1).unwrap_or_else(|| panic!("{} {}", a.status, a.said())).split("</pre>").next().unwrap().to_string()
}

#[tokio::test]
async fn a_key_does_what_it_may_on_its_own_sites() {
    let site = platform(LOCAL).await;
    let db = &site.state.db;
    let ada = customer(&site, "ada@example.com", "Ada").await;
    let ben = customer(&site, "ben@example.com", "Ben").await;
    let (one, two, his) = (a_site(&site, &ada.id, "one").await, a_site(&site, &ada.id, "two").await, a_site(&site, &ben.id, "his").await);
    let mut b = signed_in(&site, "ada@example.com").await;
    b.page("/dashboard/api").await;
    let reads = shown_once(&b.post("/dashboard/api/keys", &[("name", "Reads"), ("right-read", "1"), ("days", "30")]).await);
    let works = shown_once(&b.post("/dashboard/api/keys", &[("name", "Works"), ("right-backups", "1"), ("right-domains", "1"), ("right-delete", "1"), ("days", "")]).await);
    let only = shown_once(&b.post("/dashboard/api/keys", &[("name", "One"), ("right-backups", "1"), ("site", &one.id)]).await);
    assert!(b.post("/dashboard/api/keys", &[("name", "x"), ("right-read", "1"), ("site", &his.id)]).await.said().contains("No such site"));
    assert!(!b.page("/dashboard/api").await.contains(&reads), "shown once");

    assert_eq!(api(&site, "GET", "/sites", "", None).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(api(&site, "GET", "/sites", "vp_nonsense", None).await.0, StatusCode::UNAUTHORIZED);
    let (_, v) = api(&site, "GET", "/sites", &reads, None).await;
    assert_eq!(v["sites"].as_array().unwrap().len(), 2);
    assert_eq!(api(&site, "GET", "/sites", &only, None).await.1["sites"].as_array().unwrap().len(), 1);
    assert_eq!(api(&site, "GET", "/sites/one", &reads, None).await.1["site"]["id"], json!(one.id));
    for (key, name) in [(&reads, his.id.as_str()), (&reads, "his"), (&only, "two")] {
        assert_eq!(api(&site, "GET", &format!("/sites/{name}"), key, None).await.0, StatusCode::NOT_FOUND);
    }
    let (status, v) = api(&site, "POST", "/sites/one/backups", &reads, None).await;
    assert!(status == StatusCode::FORBIDDEN && v["errors"][0]["message"].as_str().unwrap().contains("backups"));
    assert_eq!(api(&site, "POST", "/sites/one/backups", &only, None).await.1["started"], true);
    assert_eq!(api(&site, "POST", "/sites/one/backups", &works, None).await.1["started"], false, "one at a time");
    assert_eq!(api(&site, "POST", "/sites/one/restart", &works, None).await.0, StatusCode::FORBIDDEN);
    assert_eq!(api(&site, "GET", "/nothing", &reads, None).await.0, StatusCode::NOT_FOUND);

    pro_db::tenants::set_plan(db, &one.id, "creator", 1).await.unwrap();
    let (status, v) = api(&site, "POST", "/sites/one/domains", &works, Some(json!({"domain": "Blog.Example.org"}))).await;
    assert_eq!((status, v["domain"]["domain"].as_str()), (StatusCode::CREATED, Some("blog.example.org")), "{v}");
    assert!(!v["dns"].as_array().unwrap().is_empty());
    assert_eq!(api(&site, "DELETE", "/sites/one/domains/one.localhost", &works, None).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(api(&site, "DELETE", "/sites/one/domains/blog.example.org", &works, None).await.0, StatusCode::OK);
    let (status, v) = api(&site, "POST", "/sites/one/domains", &works, Some(json!({"domain": "example.org", "www": true}))).await;
    assert_eq!(status, StatusCode::CREATED, "{v}");
    assert!(v.to_string().contains("_vuuut-pro-challenge.www"), "the records of both: {v}");
    let (status, v) = api(&site, "POST", "/sites/one/domains/example.org/www", &works, Some(json!({"www": true}))).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert!(v["message"].as_str().unwrap().starts_with("www.example.org becomes the main address"), "{v}");
    assert_eq!(api(&site, "POST", "/sites/one/domains/example.org/www", &works, Some(json!({}))).await.0, StatusCode::BAD_REQUEST);
    let (_, v) = api(&site, "DELETE", "/sites/two", &works, None).await;
    assert_eq!(v["site"]["status"], "pending_deletion");
    assert_eq!(pro_db::tenants::get(db, &two.id).await.unwrap().status, pro_core::TenantStatus::PendingDeletion);

    // The owner's reach everybody's, for as long as the owner is one.
    let (id, mut boss) = staff(&site, "boss@example.com", StaffRole::Owner).await;
    let all = shown_once(&boss.post("/owner/api/keys", &[("name", "All"), ("right-read", "1")]).await);
    assert_eq!(api(&site, "GET", "/sites", &all, None).await.1["sites"].as_array().unwrap().len(), 3);
    sqlx::query("UPDATE staff SET role = 'admin' WHERE id = ?").bind(&id).execute(db).await.unwrap();
    assert_eq!(api(&site, "GET", "/sites", &all, None).await.0, StatusCode::UNAUTHORIZED);
    // And a blocked customer's keys stop with them.
    pro_db::accounts::set_status(db, &ada.id, "blocked").await.unwrap();
    assert_eq!(api(&site, "GET", "/sites", &reads, None).await.0, StatusCode::FORBIDDEN);
}

type Got = Arc<std::sync::Mutex<Vec<(HeaderMap, String)>>>;

#[tokio::test]
async fn a_webhook_is_signed_and_tried_again() {
    let site = platform(LOCAL).await;
    let db = &site.state.db;
    let ada = customer(&site, "ada@example.com", "Ada").await;
    let t = a_site(&site, &ada.id, "one").await;
    let got: Got = Default::default();
    let answers = Arc::new(std::sync::atomic::AtomicU16::new(500));
    let (g, status) = (got.clone(), answers.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/hook", listener.local_addr().unwrap());
    let app = axum::Router::new().route("/hook", axum::routing::post(move |h: HeaderMap, b: String| {
        g.lock().unwrap().push((h, b));
        let s = status.load(std::sync::atomic::Ordering::SeqCst);
        async move { StatusCode::from_u16(s).unwrap() }
    }));
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let mut b = signed_in(&site, "ada@example.com").await;
    let secret = shown_once(&b.post("/dashboard/api/hooks", &[("url", &url), ("event-site.suspended", "1")]).await);
    pro_db::audit::record(db, "staff:1", "tenant.suspended", Some(&t.id), None, json!({"reason": "Late"})).await;
    let hook = pro_db::api::hooks(db, Some(&ada.id)).await.unwrap().remove(0);
    let m = pro_db::api::hook_messages(db, &hook.id, 9).await.unwrap().remove(0);
    pro_web::hooks::send(&site.state, &m.id).await.unwrap();
    let after = pro_db::api::hook_message(db, &m.id).await.unwrap();
    assert_eq!((after.state.as_str(), after.answer.as_str(), after.attempts), ("waiting", "Answered 500", 1));
    answers.store(204, std::sync::atomic::Ordering::SeqCst);
    pro_web::hooks::send(&site.state, &m.id).await.unwrap();
    assert_eq!(pro_db::api::hook_message(db, &m.id).await.unwrap().state, "sent");
    pro_web::hooks::send(&site.state, &m.id).await.unwrap();
    let got = got.lock().unwrap().clone();
    assert_eq!(got.len(), 2, "not a third time");
    let (h, body) = &got[1];
    let signed = h["vuuut-signature"].to_str().unwrap();
    let at: i64 = signed.split(',').next().unwrap()[2..].parse().unwrap();
    assert_eq!(pro_web::hooks::signature(&secret, at, body), signed);
    let v: Value = serde_json::from_str(body).unwrap();
    assert_eq!((v["event"].as_str(), v["site"]["name"].as_str(), v["details"]["reason"].as_str()), (Some("site.suspended"), Some("The one"), Some("Late")));
    assert!(b.page(&format!("/dashboard/api/webhooks/{}", hook.id)).await.contains("Arrived"));

    // On a public platform nothing inside can be reached.
    let public = platform(PUBLIC).await;
    for bad in ["http://example.com/x", "https://127.0.0.1/x", "https://localhost/x", "https://[::1]/x", "https://169.254.169.254/latest", "https://u:p@example.com/", "ftp://example.com"] {
        assert!(pro_web::hooks::add(&public.state, Some("a"), bad, &["site.created".into()]).await.is_err(), "{bad}");
    }
}

#[tokio::test]
async fn emails_go_out_once_and_when_they_should() {
    let site = platform(PUBLIC).await;
    let db = &site.state.db;
    let ada = customer(&site, "ada@example.com", "Ada").await;
    let t = a_site(&site, &ada.id, "one").await;
    let subjects = async || -> Vec<String> { pro_db::subscribers::emails(db, &ada.id, 50).await.unwrap().into_iter().map(|e| e.subject).collect() };
    pro_web::lifecycle::round(&site.state).await.unwrap();
    assert!(subjects().await.is_empty(), "nothing on the first day");

    sqlx::query("UPDATE tenants SET created_at = ? WHERE id = ?").bind(pro_core::days_from_now(-3)).bind(&t.id).execute(db).await.unwrap();
    pro_db::subscriptions::upsert(db, pro_db::subscriptions::Upsert { account_id: &ada.id, tenant_id: Some(&t.id), plan_slug: Some("starter"), provider: "manual", status: Some("trialing"), trial_ends_at: Some(&pro_core::days_from_now(3)), ..Default::default() }).await.unwrap();
    pro_db::backups::record(db, &t.id, "/x", 1, "auto").await.unwrap();
    sqlx::query("UPDATE backups SET created_at = ?").bind(pro_core::days_from_now(-6)).execute(db).await.unwrap();
    for _ in 0..2 {
        pro_web::lifecycle::round(&site.state).await.unwrap();
    }
    let mut got = subjects().await;
    got.sort();
    assert_eq!(got, ["The one was not backed up lately", "The one: what to do next", "The trial of The one ends in 3 days"]);

    sqlx::query("UPDATE subscriptions SET trial_ends_at = ?").bind((chrono::Utc::now() + chrono::Duration::hours(20)).format("%Y-%m-%dT%H:%M:%SZ").to_string()).execute(db).await.unwrap();
    pro_web::lifecycle::round(&site.state).await.unwrap();
    assert!(subjects().await.contains(&"The trial of The one ends tomorrow".to_string()));

    // A yearly plan, and an email that is switched off.
    pro_db::subscriptions::upsert(db, pro_db::subscriptions::Upsert { account_id: &ada.id, tenant_id: Some(&t.id), plan_slug: Some("starter"), provider: "stripe", provider_subscription_id: Some("s"), status: Some("active"),
        current_period_end: Some(&pro_core::days_from_now(9)), amount: Some(9000), currency: Some("USD"), billing_interval: Some("year"), ..Default::default() }).await.unwrap();
    let off = |v: Value| [("emails.off".to_string(), Some(v))];
    site.state.settings.save(db, &off(json!(["renewal"])), StaffRole::Owner, "system").await.unwrap();
    pro_web::lifecycle::round(&site.state).await.unwrap();
    assert!(!subjects().await.iter().any(|s| s.contains("renews")));
    site.state.settings.save(db, &off(json!([])), StaffRole::Owner, "system").await.unwrap();
    pro_web::lifecycle::round(&site.state).await.unwrap();
    assert!(subjects().await.iter().any(|s| s.starts_with("The one renews on")));

    // Every one of them can be looked at, and nothing leaves a local install.
    for (key, _, _) in pro_web::lifecycle::EMAILS {
        assert!(pro_web::lifecycle::preview(&site.state, key).is_some_and(|m| !m.text.is_empty() && !m.subject.is_empty()), "{key}");
    }
    let local = platform(LOCAL).await;
    let a = customer(&local, "ada@example.com", "Ada").await;
    let t = a_site(&local, &a.id, "one").await;
    sqlx::query("UPDATE tenants SET created_at = ? WHERE id = ?").bind(pro_core::days_from_now(-3)).bind(&t.id).execute(&local.state.db).await.unwrap();
    pro_web::lifecycle::round(&local.state).await.unwrap();
    assert!(pro_db::subscribers::emails(&local.state.db, &a.id, 50).await.unwrap().is_empty());
    assert!(pro_db::notices::first_time(&local.state.db, &t.id, "first-steps").await.unwrap(), "nor is it noted as sent");
}

#[tokio::test]
async fn somebody_takes_their_data_and_leaves_and_comes_back() {
    let site = platform(LOCAL).await;
    let db = &site.state.db;
    let ada = customer(&site, "ada@example.com", "Ada").await;
    let t = a_site(&site, &ada.id, "one").await;
    pro_db::subscribers::add_note(db, &ada.id, "s", "A difficult one").await.unwrap();
    let mut b = signed_in(&site, "ada@example.com").await;
    let a = b.get("/dashboard/account/export").await;
    assert!(a.headers["content-disposition"].to_str().unwrap().contains("my-data.json"));
    let v = a.json();
    assert_eq!(v["sites"][0]["name"], "The one");
    assert!(!a.body.contains("A difficult one") && !a.body.contains("password_hash") && !a.body.contains("$2b$"));

    assert!(b.post("/dashboard/account/delete", &[("confirm", "ada@example.com"), ("password", "wrong")]).await.said().contains("not correct"));
    assert!(b.post("/dashboard/account/delete", &[("confirm", "eve@example.com"), ("password", PASSWORD)]).await.said().contains("exactly"));
    let a = b.post("/dashboard/account/delete", &[("confirm", "ada@example.com"), ("password", PASSWORD)]).await;
    assert_eq!(a.status, StatusCode::OK);
    let token = token_in(&a.body);
    assert_eq!(b.get("/dashboard").await.to(), "/dashboard/signin");
    assert_eq!(pro_db::tenants::get(db, &t.id).await.unwrap().status, pro_core::TenantStatus::PendingDeletion);
    let a = b.post("/dashboard/signin", &[("email", "ada@example.com"), ("password", PASSWORD)]).await;
    assert!(a.said().contains("being deleted"), "{}", a.said());

    b.page(&format!("/keep?token={token}")).await;
    assert_eq!(pro_db::accounts::get(db, &ada.id).await.unwrap().status, "closing", "looking at the link changes nothing");
    b.post("/keep", &[("token", &token)]).await;
    assert_eq!(pro_db::tenants::get(db, &t.id).await.unwrap().status, pro_core::TenantStatus::Active);
    signed_in(&site, "ada@example.com").await.page("/dashboard").await;
}

#[tokio::test]
async fn every_new_screen_renders() {
    let site = platform(LOCAL).await;
    let ada = customer(&site, "ada@example.com", "Ada").await;
    a_site(&site, &ada.id, "one").await;
    let mut b = signed_in(&site, "ada@example.com").await;
    for path in ["/dashboard/team", "/dashboard/accounts", "/dashboard/support", "/dashboard/support/new", "/dashboard/api", "/dashboard/api/webhooks", "/dashboard/api/guide", "/dashboard/account", "/dashboard/account/two-step", "/status", "/dashboard/search?q=passkey"] {
        let p = b.page(path).await;
        assert!(p.contains("</html>") && !p.contains("{}"), "{path}");
    }
    let (_, mut o) = staff(&site, "boss@example.com", StaffRole::Owner).await;
    for path in ["/owner/support", "/owner/notices", "/owner/status", "/owner/notices/emails", "/owner/notices/emails/welcome", "/owner/api", "/owner/api/webhooks", "/owner/api/guide", "/owner/modules", "/owner/modules?q=coupon", "/owner/modules?show=team", "/owner/account", "/owner/account/two-step", "/owner/settings/support", "/owner/staff", "/owner/search?q=status"] {
        o.page(path).await;
    }
}
