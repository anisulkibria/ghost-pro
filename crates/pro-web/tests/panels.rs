//! End-to-end tests for the two panels.
//!
//! The unit tests in `view` prove each component renders what it should. These
//! prove the *pages* do: that every screen a customer or an operator can reach
//! returns 200, draws the Material 3 shell, and carries the things that screen
//! exists to show. That is the coverage the redesign most needed — a page that
//! compiles but panics on a `None`, or quietly loses its nav rail, is exactly
//! the kind of break a `cargo build` cannot see.
//!
//! Everything runs against an in-memory database and a supervisor pointed at
//! `/bin/sh`, so no Vuuut binary and no network are involved. The requests go
//! through the real router, so the host gate, the cookies and the
//! post-redirect-get flow are all genuinely exercised.

use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use pro_core::{Config, StaffRole};
use std::sync::Arc;
use tower::ServiceExt;

const HOST: &str = "localhost:8080";
/// The one script there is, on the pages that ask the browser for a passkey.
const PASSKEYS: &str = r#"<script src="/assets/passkey.js" defer></script>"#;

#[tokio::test]
async fn old_console_urls_redirect_to_owner_without_losing_queries_or_post_methods() {
    let (state, _dir) = platform().await;
    for (old, new) in [
        ("/console", "/owner/dashboard"),
        ("/console/", "/owner/dashboard"),
        ("/console?theme=dark", "/owner/dashboard?theme=dark"),
        ("/console/signin", "/owner/signin"),
        ("/console/customers?page=2", "/owner/customers?page=2"),
        ("/console/sites/site-id/suspend", "/owner/sites/site-id/suspend"),
    ] {
        for method in ["GET", "POST"] {
            let (status, headers, _) = send(&state, method, old, None, None).await;
            assert_eq!(status, StatusCode::PERMANENT_REDIRECT, "{method} {old}");
            assert_eq!(headers[header::LOCATION], new);
        }
    }
    let (status, headers, _) = send(&state, "GET", "/owner/dashboard", None, None).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(headers[header::LOCATION], "/owner/signin");
    let (status, body) = get(&state, "/owner/signin", None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains(r#"action="/owner/signin""#));
    assert!(!body.contains("/console"));
}

/// A platform with one plan catalogue, in a temporary directory.
async fn platform() -> (pro_web::AppState, tempdir::Dir) {
    let dir = tempdir::Dir::new();
    let mut config: Config = serde_json::from_value(serde_json::json!({
        "url": format!("http://{HOST}"),
        "subdomainBase": "localhost",
        // Every platform has /bin/sh, so the supervisor constructs without a
        // Vuuut build present. Nothing in these tests starts a tenant.
        "paths": { "vuuutBinary": "/bin/sh", "dataDir": dir.path().to_str().unwrap() },
        "ssl": { "enabled": false },
        "mail": { "transport": "log" },
        "billing": { "provider": "none" },
    }))
    .unwrap();
    config.plans = pro_core::plans::default_plans();
    let config = Arc::new(config);

    let db = pro_db::pool::open_in_memory().await.unwrap();
    let settings = Arc::new(pro_db::SettingsStore::load(&db, config.clone()).await.unwrap());
    let supervisor = Arc::new(pro_supervisor::Supervisor::new(config.clone()).unwrap());
    let hosts = Arc::new(pro_proxy::Router::new(
        config.host(),
        config.subdomain_base.clone(),
    ));

    let state = pro_web::AppState {
        db,
        config,
        settings,
        supervisor,
        hosts,
        forwarder: pro_proxy::Forwarder::new(),
        throttle: Arc::new(pro_web::throttle::Throttle::default()),
        proxies: Default::default(),
        certs: Arc::new(pro_certs::CertStore::default()),
        metering: Default::default(),
        tools: Default::default(),
        role: Default::default(),
    };
    (state, dir)
}

/// One request through the real router, with the platform's own `Host` so the
/// host gate lets it reach a panel rather than proxying it to a tenant.
async fn send(
    state: &pro_web::AppState,
    method: &str,
    path: &str,
    cookie: Option<&str>,
    form: Option<&str>,
) -> (StatusCode, axum::http::HeaderMap, String) {
    let mut builder = Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, HOST)
        // Same-origin, which every state-changing POST is checked for.
        .header("origin", format!("http://{HOST}"));
    if let Some(c) = cookie {
        builder = builder.header(header::COOKIE, c);
    }
    let request = match form {
        Some(body) => builder
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from(body.to_string()))
            .unwrap(),
        None => builder.body(Body::empty()).unwrap(),
    };

    let response = pro_web::entry(state.clone()).oneshot(request).await.unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = axum::body::to_bytes(response.into_body(), 4 * 1024 * 1024).await.unwrap();
    (status, headers, String::from_utf8_lossy(&bytes).to_string())
}

async fn get(state: &pro_web::AppState, path: &str, cookie: Option<&str>) -> (StatusCode, String) {
    let (status, _, body) = send(state, "GET", path, cookie, None).await;
    (status, body)
}

/// The `name=value` pair out of a `Set-Cookie`, ready to send back.
fn session_from(headers: &axum::http::HeaderMap) -> String {
    headers
        .get(header::SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .expect("a sign-in must set a session cookie")
        .to_string()
}

/// Sign a customer in through the real form, and hand back their cookie.
async fn as_customer(state: &pro_web::AppState) -> (pro_core::Account, String) {
    let hash = pro_db::accounts::hash_password("a-long-enough-password").unwrap();
    let account = pro_db::accounts::create(&state.db, "owner@example.com", "Ada Lovelace", &hash)
        .await
        .unwrap();
    pro_db::accounts::mark_verified(&state.db, &account.id).await.unwrap();

    let (status, headers, _) = send(
        state,
        "POST",
        "/dashboard/signin",
        None,
        Some("email=owner@example.com&password=a-long-enough-password"),
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER, "a good password signs in");
    (account, session_from(&headers))
}

/// Sign an operator in through the real form, and hand back their cookie.
async fn as_operator(state: &pro_web::AppState, role: StaffRole) -> String {
    pro_db::staff::create(
        &state.db,
        "ops@example.com",
        "Grace Hopper",
        "a-very-long-operator-password",
        role,
    )
    .await
    .unwrap();

    let (status, headers, _) = send(
        state,
        "POST",
        "/owner/signin",
        None,
        Some("email=ops@example.com&password=a-very-long-operator-password"),
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER, "a good password signs in");
    assert_eq!(headers[header::LOCATION], "/owner/dashboard");
    session_from(&headers)
}

/// A site on this account, without running a Vuuut process for it.
async fn seed_site(state: &pro_web::AppState, account_id: &str, slug: &str) -> pro_core::Tenant {
    let tenant = pro_db::tenants::create(
        &state.db,
        account_id,
        slug,
        "Ada's Journal",
        "starter",
        &pro_core::now_iso(),
        21_000,
        28_999,
    )
    .await
    .unwrap();
    pro_db::tenants::set_status(&state.db, &tenant.id, pro_core::TenantStatus::Active)
        .await
        .unwrap();
    pro_db::domains::add(
        &state.db,
        &tenant.id,
        &format!("{slug}.localhost"),
        pro_core::DomainKind::Subdomain,
        true,
    )
    .await
    .unwrap();
    pro_db::tenants::get(&state.db, &tenant.id).await.unwrap()
}

/// Everything the first form that posts to `action` would send as it stands,
/// the way a browser reads it.
fn form_as_shown(page: &str, action: &str) -> Vec<(String, String)> {
    let start = page.find(&format!(r#"action="{action}""#)).unwrap_or_else(|| panic!("no form for {action}"));
    let form = &page[start..start + page[start..].find("</form>").unwrap()];
    let of = |tag: &str, name: &str| {
        let key = format!(r#"{name}=""#);
        let at = tag.find(&format!(" {key}"))? + key.len() + 1;
        Some(tag[at..].split('"').next().unwrap().replace("&amp;", "&").replace("&#39;", "'").replace("&quot;", "\""))
    };
    let mut out = Vec::new();
    for piece in form.split('<').skip(1) {
        let tag = piece.split('>').next().unwrap();
        match tag.split(char::is_whitespace).next().unwrap() {
            "input" => {
                let kind = of(tag, "type").unwrap_or_default();
                if !matches!(kind.as_str(), "checkbox" | "radio") || tag.contains(" checked") {
                    out.push((of(tag, "name").unwrap(), of(tag, "value").unwrap_or_default()));
                }
            }
            "select" => out.push((of(tag, "name").unwrap(), String::new())),
            "option" if tag.contains(" selected") => out.last_mut().unwrap().1 = of(tag, "value").unwrap(),
            "textarea" => out.push((of(tag, "name").unwrap(), piece.split('>').nth(1).unwrap_or("").to_string())),
            _ => {}
        }
    }
    out
}

/// Open a plan, change some fields, and save it. `-name` takes a tick away.
async fn change_plan(state: &pro_web::AppState, cookie: &str, slug: &str, changes: &[(&str, &str)]) -> String {
    let at = format!("/owner/plans/{slug}");
    let (status, page) = get(state, &at, Some(cookie)).await;
    assert_eq!(status, StatusCode::OK);
    let mut fields = form_as_shown(&page, &at);
    for (name, value) in changes {
        match name.strip_prefix('-') {
            Some(gone) => fields.retain(|(k, _)| k != gone),
            None => match fields.iter_mut().find(|(k, _)| k == name) {
                Some(f) => f.1 = value.to_string(),
                None => fields.push((name.to_string(), value.to_string())),
            },
        }
    }
    let body = fields.iter().map(|(k, v)| format!("{k}={}", v.replace('%', "%25").replace('&', "%26").replace('+', "%2B").replace(' ', "+"))).collect::<Vec<_>>().join("&");
    let (_, headers, _) = send(state, "POST", &at, Some(cookie), Some(&body)).await;
    flash(&headers).replace("%20", " ")
}

/// What makes a page the Material 3 shell rather than a bare document.
fn assert_m3_shell(body: &str, where_: &str) {
    assert!(body.contains(r#"<aside class="rail">"#), "{where_}: no nav rail");
    assert!(body.contains("--primary: #984059"), "{where_}: no tonal palette");
    assert!(body.contains(".shell::before") && body.contains("--glass-blur"), "{where_}: no glass surfaces");
    assert!(body.contains(r#"aria-current="page""#), "{where_}: no current navigation link");
    assert!(body.contains(r#"class="page-head"#), "{where_}: no app bar");
    // The whole design system is script-free on purpose: these pages are
    // served under `default-src 'none'`, which would block one anyway.
    assert!(!body.replace(PASSKEYS, "").to_lowercase().contains("<script"), "{where_}: a script crept in");
    // And the appearance switcher is there to switch with.
    assert!(body.contains(r#"action="/appearance""#), "{where_}: no appearance menu");
}

// ---------------------------------------------------------------------------
// The customer dashboard
// ---------------------------------------------------------------------------

#[tokio::test]
async fn every_dashboard_page_renders() {
    let (state, _dir) = platform().await;
    let (account, cookie) = as_customer(&state).await;
    let tenant = seed_site(&state, &account.id, "adas-journal").await;
    let builtin = pro_db::domains::primary_for_tenant(&state.db, &tenant.id).await.unwrap().unwrap();

    for path in [
        "/dashboard",
        "/dashboard/sites",
        "/dashboard/new",
        "/dashboard/billing",
        "/dashboard/account",
        "/dashboard/domains",
        &format!("/dashboard/sites/{}", tenant.id),
        &format!("/dashboard/domains/{}", builtin.id),
    ] {
        let (status, body) = get(&state, path, Some(&cookie)).await;
        assert_eq!(status, StatusCode::OK, "{path} did not render");
        assert_m3_shell(&body, path);
        // The rail's own entries, so a page cannot lose its navigation.
        assert!(body.contains(r#"href="/dashboard/billing""#), "{path}: no Billing link");
        assert!(body.contains(r#"href="/dashboard/account""#), "{path}: no Account link");
        assert!(body.contains(r#"href="/dashboard/domains""#), "{path}: no Domains link");
    }
}

/// Guessing at a password is refused after a few tries, on both doors, and
/// the right password is refused with it until the wait is over.
#[tokio::test]
async fn password_guessing_is_stopped_on_both_sign_in_forms() {
    let (state, _dir) = platform().await;
    as_customer(&state).await;
    as_operator(&state, StaffRole::Owner).await;

    for (path, email, password) in [
        ("/dashboard/signin", "owner@example.com", "a-long-enough-password"),
        ("/owner/signin", "ops@example.com", "a-very-long-operator-password"),
    ] {
        let wrong = format!("email={email}&password=wrong");
        for _ in 0..pro_web::throttle::SIGNIN_PAIR.max {
            send(&state, "POST", path, None, Some(&wrong)).await;
        }
        let right = format!("email={email}&password={password}");
        let (_, headers, _) = send(&state, "POST", path, None, Some(&right)).await;
        assert!(headers.get(header::SET_COOKIE).is_none(), "{path}: signed in anyway");
        let back = headers[header::LOCATION].to_str().unwrap();
        assert!(back.starts_with(path) && back.contains("Too+many") || back.contains("Too%20many"), "{path}: {back}");
    }
}

/// The sites list is the dashboard's front door, and it has two completely
/// different shapes depending on whether there is anything in it.
#[tokio::test]
async fn the_sites_list_has_both_of_its_shapes() {
    let (state, _dir) = platform().await;
    let (account, cookie) = as_customer(&state).await;

    let (_, home) = get(&state, "/dashboard", Some(&cookie)).await;
    assert!(home.contains("Welcome, Ada") && home.contains("Install your first site"), "greeted by first name");
    let (status, empty) = get(&state, "/dashboard/sites", Some(&cookie)).await;
    assert_eq!(status, StatusCode::OK);
    assert!(empty.contains("Install your first site"), "the empty state");
    assert!(!empty.contains("<table"), "nothing to tabulate yet");

    seed_site(&state, &account.id, "adas-journal").await;
    let (_, home) = get(&state, "/dashboard", Some(&cookie)).await;
    assert!(home.contains("Ada&#39;s Journal") && home.contains("Page views this week") && home.contains(r#"href="/dashboard/sites""#));
    assert!(!home.contains(r#"class="tbl""#), "the list is a page of its own");
    let (_, headers, _) = send(&state, "GET", "/sites", Some(&cookie), None).await;
    assert_eq!(headers[header::LOCATION], "/dashboard/sites");
    let (status, filled) = get(&state, "/dashboard/sites", Some(&cookie)).await;
    assert_eq!(status, StatusCode::OK);
    assert!(filled.contains("Ada&#39;s Journal"), "the site's name, escaped");
    assert!(filled.contains("adas-journal.localhost"), "its address");
    assert!(filled.contains(r#"class="tbl""#), "as a table");
    assert!(filled.contains("1 site"), "counted in the singular");
    assert!(!filled.contains("Install your first site"));
}

/// A site page has to survive a site with no usage sample, no custom domain
/// and no subscription — which is every site for its first day.
#[tokio::test]
async fn a_brand_new_site_page_renders() {
    let (state, _dir) = platform().await;
    let (account, cookie) = as_customer(&state).await;
    let tenant = seed_site(&state, &account.id, "fresh").await;

    let (status, body) = get(&state, &format!("/dashboard/sites/{}", tenant.id), Some(&cookie)).await;
    assert_eq!(status, StatusCode::OK);
    assert_m3_shell(&body, "site page");
    // The meters fall back to "unlimited"/"of N" rather than dividing by a
    // missing sample.
    assert!(body.contains(r#"class="tile""#), "the usage tiles");
    assert!(body.contains("Usage is measured daily"), "says why the figures are empty");
    assert!(body.contains("no subscription"), "and that nothing is paying for it yet");

    for (part, shows) in [("domains", "fresh.localhost"), ("backups", "Back up now"), ("settings", "Help from support")] {
        let path = format!("/dashboard/sites/{}/{part}", tenant.id);
        let (status, body) = get(&state, &path, Some(&cookie)).await;
        assert_eq!(status, StatusCode::OK, "{path}");
        assert_m3_shell(&body, &path);
        assert!(body.contains(shows), "{path}: no “{shows}”");
    }
}

/// Every link to a tenant goes through the same edge as the panel itself, so
/// it has to carry that edge's port. On this platform — and on any development
/// machine — that port is 8080, and a link to `http://fresh.localhost/vuuut/`
/// reaches nothing at all: the customer clicks "Open admin" and the browser
/// fails to connect. The address shown beside the link is the same promise in
/// text, so it carries the port too.
#[tokio::test]
async fn links_to_a_site_carry_the_edge_port() {
    let (state, _dir) = platform().await;
    let (account, cookie) = as_customer(&state).await;
    let tenant = seed_site(&state, &account.id, "fresh").await;
    let operator = as_operator(&state, StaffRole::Owner).await;
    let builtin = pro_db::domains::primary_for_tenant(&state.db, &tenant.id).await.unwrap().unwrap();

    for (path, who) in [
        ("/dashboard".to_string(), &cookie),
        (format!("/dashboard/sites/{}", tenant.id), &cookie),
        (format!("/dashboard/domains/{}", builtin.id), &cookie),
        ("/owner/sites".to_string(), &operator),
        (format!("/owner/sites/{}", tenant.id), &operator),
        (format!("/owner/domains/{}", builtin.id), &operator),
    ] {
        let (status, body) = get(&state, &path, Some(who)).await;
        assert_eq!(status, StatusCode::OK, "{path} did not render");
        assert!(body.contains("fresh.localhost:8080"), "{path}: the port is missing");
        // Not one url anywhere on the page keeps the portless spelling. The
        // bare domain on its own is fine and expected — it is a DNS name in
        // the domains table and in the records to add — so this looks only at
        // what follows a scheme.
        for portless in ["://fresh.localhost/", "://fresh.localhost\"", "://fresh.localhost<"] {
            assert!(!body.contains(portless), "{path}: a url drops the port ({portless})");
        }
    }

    // And the button itself. The customer is signed in on the way; an
    // operator the customer has not let in gets the site's own sign-in page.
    let (_, body) = get(&state, &format!("/dashboard/sites/{}", tenant.id), Some(&cookie)).await;
    assert!(body.contains(&format!(r#"href="/dashboard/sites/{}/open""#, tenant.id)));
    let (_, body) = get(&state, &format!("/owner/sites/{}", tenant.id), Some(&operator)).await;
    assert!(body.contains(r#"href="http://fresh.localhost:8080/vuuut/""#), "Open admin does not point at the admin");
}

/// Another customer's site id must be a 404, not somebody else's dashboard.
#[tokio::test]
async fn one_customer_cannot_open_anothers_site() {
    let (state, _dir) = platform().await;
    let (_, cookie) = as_customer(&state).await;

    let hash = pro_db::accounts::hash_password("another-long-password").unwrap();
    let other = pro_db::accounts::create(&state.db, "other@example.com", "Someone Else", &hash)
        .await
        .unwrap();
    let theirs = seed_site(&state, &other.id, "theirs").await;

    let (status, body) = get(&state, &format!("/dashboard/sites/{}", theirs.id), Some(&cookie)).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "404, so ids cannot be probed");
    assert!(!body.contains("Ada&#39;s Journal"));
}

#[tokio::test]
async fn a_signed_out_visitor_is_sent_to_sign_in() {
    let (state, _dir) = platform().await;
    for path in ["/dashboard", "/dashboard/billing", "/dashboard/account"] {
        let (status, _) = get(&state, path, None).await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{path} must detour, not 401");
    }
    for path in ["/owner/dashboard", "/owner/sites", "/owner/settings"] {
        let (status, _) = get(&state, path, None).await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{path} must detour, not 401");
    }
}

// ---------------------------------------------------------------------------
// The operator console
// ---------------------------------------------------------------------------

#[tokio::test]
async fn every_console_page_renders() {
    let (state, _dir) = platform().await;
    let cookie = as_operator(&state, StaffRole::Owner).await;
    let hash = pro_db::accounts::hash_password("a-long-enough-password").unwrap();
    let account = pro_db::accounts::create(&state.db, "cust@example.com", "A Customer", &hash)
        .await
        .unwrap();
    let tenant = seed_site(&state, &account.id, "somebodys-site").await;
    let builtin = pro_db::domains::primary_for_tenant(&state.db, &tenant.id).await.unwrap().unwrap();

    for path in [
        "/owner/dashboard",
        "/owner/sites",
        "/owner/domains",
        &format!("/owner/domains/{}", builtin.id),
        "/owner/customers",
        "/owner/settings",
        "/owner/staff",
        "/owner/activity",
        "/owner/account",
        &format!("/owner/sites/{}", tenant.id),
        &format!("/owner/customers/{}", account.id),
    ] {
        let (status, body) = get(&state, path, Some(&cookie)).await;
        assert_eq!(status, StatusCode::OK, "{path} did not render");
        assert_m3_shell(&body, path);
        // The tag that tells an operator which panel they are in. This is the
        // one piece of chrome that must never go missing: the console and the
        // dashboard otherwise look alike, and one of them has Suspend in it.
        assert!(body.contains(r#"class="tag">Console"#), "{path}: untagged as the console");
    }
}

/// Vuuut Click on the owner's screen and on a site's Settings tab: nothing of
/// it without a Click, how each site stands with one, and the switch.
#[tokio::test]
async fn sites_counted_by_click_are_shown_and_can_be_switched_off() {
    let (mut state, _dir) = platform().await;
    let cookie = as_operator(&state, StaffRole::Owner).await;
    let (account, customer) = as_customer(&state).await;
    let tenant = seed_site(&state, &account.id, "counted").await;
    let settings = format!("/owner/sites/{}/settings", tenant.id);

    let (status, body) = get(&state, "/owner/analytics", Some(&cookie)).await;
    assert_eq!(status, StatusCode::OK);
    assert_m3_shell(&body, "/owner/analytics");
    assert!(body.contains("Vuuut Click is not set up here"));
    assert!(!get(&state, &settings, Some(&cookie)).await.1.contains("Vuuut Click"));

    let mut config = (*state.config).clone();
    config.click = serde_json::json!({
        "baseUrl": "https://click.example.com",
        "platformKey": "a-platform-key-of-at-least-32-characters",
        "defaultPlan": "pro",
        "consentRequired": false,
    });
    state.config = Arc::new(config);
    let stands = |to: &'static str| {
        let (db, id) = (state.db.clone(), tenant.id.clone());
        async move {
            sqlx::query("UPDATE click_sync SET state = ? WHERE tenant_id = ?").bind(to).bind(id).execute(&db).await.unwrap();
        }
    };

    stands("synced").await;
    let (_, body) = get(&state, "/owner/analytics", Some(&cookie)).await;
    assert!(body.contains("https://click.example.com") && body.contains("counted.localhost") && body.contains("Counted by Click"));
    assert!(!body.contains("a-platform-key"), "the platform's key never reaches a page");

    // The site's owner sees the same as the operator, and may switch it off.
    let theirs = format!("/dashboard/sites/{}/settings", tenant.id);
    for (path, who) in [(&settings, &cookie), (&theirs, &customer)] {
        let (_, body) = get(&state, path, Some(who)).await;
        assert!(body.contains("Visitors are counted by Vuuut Click"), "{path}");
        assert!(body.contains("https://db-ip.com"), "{path}: the country data asks for its credit");
    }
    let (status, _, _) = send(&state, "POST", &format!("/dashboard/sites/{}/click/disconnect", tenant.id), Some(&customer), Some("")).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    stands("synced").await;
    assert!(get(&state, &theirs, Some(&customer)).await.1.contains("The site counts its own visitors"));

    // Somebody else's site is not theirs to switch, and a demo is not counted.
    let (_, other) = someone_else(&state).await;
    send(&state, "POST", &format!("/dashboard/sites/{}/click/disconnect", other.id), Some(&customer), Some("")).await;
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT enabled FROM click_sync WHERE tenant_id = ?").bind(&other.id).fetch_one(&state.db).await.unwrap(),
        1
    );
    sqlx::query("UPDATE tenants SET purpose = 'demo', billing_mode = 'internal' WHERE id = ?").bind(&tenant.id).execute(&state.db).await.unwrap();
    assert!(!get(&state, &settings, Some(&cookie)).await.1.contains("Vuuut Click"));
    assert!(!get(&state, "/owner/analytics", Some(&cookie)).await.1.contains("counted.localhost"));
}

/// Every registered field belongs to a focused page; the directory only links to them.
#[tokio::test]
async fn settings_directory_and_pages_cover_the_registry() {
    let (state, _dir) = platform().await;
    let cookie = as_operator(&state, StaffRole::Owner).await;
    let (status, directory) = get(&state, "/owner/settings", Some(&cookie)).await;
    assert_eq!(status, StatusCode::OK);
    assert!(directory.contains("Search all settings"));
    assert!(directory.contains(r#"href="/owner/staff""#));
    assert!(directory.contains(r#"href="/owner/plans""#));
    let mut preview = Vec::new();
    for (slug, group) in [
        ("general", "Platform"), ("signup", "Signup"), ("billing", "Billing"),
        ("email", "Mail"),
    ] {
        let path = format!("/owner/settings/{slug}");
        assert!(directory.contains(&format!(r#"href="{path}""#)));
        let (status, page) = get(&state, &path, Some(&cookie)).await;
        assert_eq!(status, StatusCode::OK, "{path}");
        assert!(page.contains(&format!(r#"action="{path}""#)));
        assert!(page.contains("Back to settings"));
        assert!(page.contains(r#"form="settings-form""#));
        for def in pro_core::settings::REGISTRY {
            let field = format!(r#"name="{}""#, def.key);
            assert!(!directory.contains(&field), "the directory must not contain editable fields");
            let belongs = (def.group == group
                || (slug == "billing" && def.key.starts_with("billing."))
                || (slug == "email" && def.key.starts_with("mail.")))
                && !matches!(def.kind, pro_core::settings::Kind::Managed);
            assert_eq!(page.contains(&field), belongs, "{} is on the wrong page: {slug}", def.key);
        }
        preview.push((slug.to_string(), page));
    }
    let old_pages = pro_core::config::BILLING_PROVIDERS.iter().map(|provider| ("billing", *provider))
        .chain([("email", "ses"), ("email", "mailgun")]);
    for (section, provider) in old_pages {
        let path = format!("/owner/settings/{provider}");
        assert!(!directory.contains(&format!(r#"href="{path}""#)));
        let destination = format!("/owner/settings/{section}?provider={provider}#{section}-{provider}");
        for method in ["GET", "POST"] {
            let (status, headers, _) = send(&state, method, &path, Some(&cookie), None).await;
            assert_eq!(status, StatusCode::PERMANENT_REDIRECT);
            assert_eq!(headers[header::LOCATION], destination);
        }
    }
    // Optional local artifacts contain fixture data only and no real account sessions.
    if let Some(dir) = std::env::var_os("VUUUT_SETTINGS_PREVIEW_DIR") {
        let dir = std::path::PathBuf::from(dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("settings.html"), directory).unwrap();
        for (slug, html) in preview { std::fs::write(dir.join(format!("{slug}.html")), html).unwrap(); }
    }
}

#[tokio::test]
async fn settings_search_finds_fields_and_escapes_the_query() {
    let (state, _dir) = platform().await;
    let cookie = as_operator(&state, StaffRole::Owner).await;
    let (status, body) = get(&state, "/owner/settings?q=SMTP%20password", Some(&cookie)).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("/owner/settings/email?provider=ses#setting-mail_ses_pass"));
    assert!(body.contains("/owner/settings/email#setting-mail_pass"));
    assert!(!body.contains("provider=stripe"));
    let (_, body) = get(&state, "/owner/settings?q=Mailgun%20API%20key", Some(&cookie)).await;
    assert!(body.contains("/owner/settings/email?provider=mailgun#setting-mail_mailgun_apiKey"));
    let (_, body) = get(&state, "/owner/settings/email?provider=mailgun", Some(&cookie)).await;
    assert!(body.contains(r#"<details id="email-mailgun" open>"#));
    let (_, body) = get(&state, "/owner/settings?q=Polar%20access%20token", Some(&cookie)).await;
    assert!(body.contains("/owner/settings/billing?provider=polar#setting-billing_polar_accessToken"));
    let (_, body) = get(&state, "/owner/settings/billing?provider=polar", Some(&cookie)).await;
    assert!(body.contains(r#"<details id="billing-polar" open>"#));
    let (_, body) = get(&state, "/owner/settings?q=%3Cscript%3E", Some(&cookie)).await;
    assert!(body.contains("Nothing matches"));
    assert!(body.contains("&lt;script&gt;"));
    assert!(!body.contains("<script>"));
}

#[tokio::test]
async fn section_saves_stay_on_the_page_and_cannot_write_other_sections() {
    let (state, _dir) = platform().await;
    let cookie = as_operator(&state, StaffRole::Owner).await;
    let (status, headers, _) = send(&state, "POST", "/owner/settings/general", Some(&cookie), Some("platform.name=Acme")).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert!(headers["location"].to_str().unwrap().starts_with("/owner/settings/general?"));
    assert_eq!(state.live().platform_name(), "Acme");
    assert!(state.live().signup_enabled());
    let (_, headers, _) = send(&state, "POST", "/owner/settings/general", Some(&cookie), Some("platform.name=MustNotSave&__present.signup.enabled=1")).await;
    assert!(headers["location"].to_str().unwrap().starts_with("/owner/settings/general?"));
    assert_eq!(state.live().platform_name(), "Acme", "a forged cross-section submission must be atomic");
    assert!(state.live().signup_enabled());
    let (_, headers, _) = send(&state, "POST", "/owner/settings/signup", Some(&cookie), Some("__present.signup.enabled=1")).await;
    assert!(headers["location"].to_str().unwrap().starts_with("/owner/settings/signup?"));
    assert!(!state.live().signup_enabled());
    let (_, headers, _) = send(&state, "POST", "/owner/settings/signup", Some(&cookie), Some("__present.signup.enabled=1&signup.enabled=1")).await;
    assert!(headers["location"].to_str().unwrap().starts_with("/owner/settings/signup?"));
    assert!(state.live().signup_enabled());
    let (status, _) = get(&state, "/owner/settings/not-a-section", Some(&cookie)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn section_secrets_are_write_only_and_survive_blank_saves() {
    let (state, _dir) = platform().await;
    let cookie = as_operator(&state, StaffRole::Admin).await;
    let path = "/owner/settings/email";
    let (status, headers, _) = send(&state, "POST", path, Some(&cookie), Some(concat!(
        "mail.tenantProvider=ses&mail.fromAddress=delivery%40example.com",
        "&mail.ses.region=us-east-1&mail.ses.user=ses-private-user",
        "&mail.ses.pass=ses-private-password",
        "&mail.ses.endpoint=example.fips.region.mail-manager-smtp.amazonaws.com",
    ))).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert!(headers[header::LOCATION].to_str().unwrap().starts_with("/owner/settings/email?"));
    let (_, html) = get(&state, path, Some(&cookie)).await;
    assert!(html.contains(r#"<details id="email-ses" open>"#));
    assert_eq!(state.live().mail().tenant_provider, "ses");
    assert!(!html.contains("ses-private-user"));
    assert!(!html.contains("ses-private-password"));
    assert!(html.contains("example.fips.region.mail-manager-smtp.amazonaws.com"));
    assert_eq!(state.live().mail().ses_smtp_host().as_deref(), Some("example.fips.region.mail-manager-smtp.amazonaws.com"));
    let _ = send(&state, "POST", path, Some(&cookie), Some("mail.ses.user=&mail.ses.pass=&mail.ses.region=eu-west-1")).await;
    assert_eq!(state.live().mail().ses.pass.as_deref(), Some("ses-private-password"));
    assert_eq!(state.live().mail().ses.region.as_deref(), Some("eu-west-1"));
    let (_, headers, _) = send(&state, "POST", path, Some(&cookie), Some(concat!(
        "mail.tenantProvider=mailgun&mail.mailgun.domain=mg.example.com",
        "&mail.mailgun.apiKey=mailgun-private-key&mail.mailgun.webhookSigningKey=mailgun-private-signing-key",
    ))).await;
    assert!(headers[header::LOCATION].to_str().unwrap().starts_with("/owner/settings/email?"));
    let (_, html) = get(&state, path, Some(&cookie)).await;
    assert!(html.contains(r#"<details id="email-mailgun" open>"#));
    assert!(!html.contains("mailgun-private-key"));
    assert!(!html.contains("mailgun-private-signing-key"));
    assert_eq!(state.live().mail().tenant_provider, "mailgun");
    assert_eq!(state.live().mail().ses.pass.as_deref(), Some("ses-private-password"));
    let (_, html) = get(&state, "/owner/settings/billing", Some(&cookie)).await;
    assert!(!html.contains(r#"form="settings-form""#), "admin must not receive an owner-only Save button");
    assert!(html.contains("Owner only"));
}

#[tokio::test]
async fn billing_saves_provider_and_credentials_together() {
    let (state, _dir) = platform().await;
    let owner = as_operator(&state, StaffRole::Owner).await;
    let path = "/owner/settings/billing";

    let (status, headers, _) = send(&state, "POST", path, Some(&owner), Some(concat!(
        "billing.provider=polar&billing.polar.accessToken=fixture-token",
        "&billing.polar.webhookSecret=fixture-secret",
        "&__present.billing.polar.sandbox=1&billing.polar.sandbox=1",
        "&__present.billing.paddle.sandbox=1",
    ))).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert!(headers[header::LOCATION].to_str().unwrap().starts_with("/owner/settings/billing?ok="));
    assert_eq!(state.live().billing_provider(), "polar");
    assert!(state.live().polar().sandbox);
    assert!(!state.live().is_overridden("billing.paddle.sandbox"));

    let (_, page) = get(&state, path, Some(&owner)).await;
    assert!(page.contains(r#"<details id="billing-polar" open>"#));
    assert!(page.contains(r#"<details id="billing-stripe">"#));
    assert!(!page.contains("fixture-token"));
    assert!(!page.contains("fixture-secret"));

    let _ = send(&state, "POST", path, Some(&owner), Some(concat!(
        "billing.provider=polar&billing.polar.accessToken=&billing.polar.webhookSecret=",
        "&__present.billing.polar.sandbox=1&billing.polar.sandbox=1",
    ))).await;
    assert!(state.live().provider_is_configured("polar"));

    let _ = send(&state, "POST", path, Some(&owner), Some(
        "billing.polar.accessToken=should-not-save&platform.name=should-not-save",
    )).await;
    assert_eq!(state.live().polar().access_token.as_deref(), Some("fixture-token"));
}

/// The screen that makes a platform able to charge.
///
/// A plan's product id at a provider is created in that provider's dashboard,
/// often after this platform is already running — so it has to be settable
/// without editing `pro.json` and restarting. This is that path end to end.
#[tokio::test]
async fn plan_product_ids_are_settable_without_a_restart() {
    let (state, _dir) = platform().await;
    let cookie = as_operator(&state, StaffRole::Owner).await;

    // Polar selected, with credentials but no product ids: the state a
    // platform is in on its first day.
    state
        .settings
        .save(
            &state.db,
            &[
                ("billing.polar.accessToken".into(), Some(serde_json::json!("polar_oat_test"))),
                ("billing.polar.webhookSecret".into(), Some(serde_json::json!("polar_whs_test"))),
                ("billing.provider".into(), Some(serde_json::json!("polar"))),
            ],
            StaffRole::Owner,
            "test",
        )
        .await
        .unwrap();

    assert_eq!(
        state.live().purchasable_plans().len(),
        0,
        "nothing can be bought until a product id is set"
    );

    let (status, body) = get(&state, "/owner/plans", Some(&cookie)).await;
    assert_eq!(status, StatusCode::OK);
    assert_m3_shell(&body, "/owner/plans");
    assert!(body.contains("Nothing can be bought yet"), "it says that it cannot sell");
    let (_, body) = get(&state, "/owner/plans/starter", Some(&cookie)).await;
    assert!(body.contains(r#"name="id.polar""#) && body.contains("Product ID"), "in Polar's own words");
    let (_, body) = get(&state, "/owner/plans/webhooks", Some(&cookie)).await;
    assert!(body.contains("/webhooks/polar") && body.contains("subscription.created, subscription.updated"));

    let id = "07521167-2b19-420a-9714-754d4b1d84ac";
    let said = change_plan(&state, &cookie, "starter", &[("id.polar", id)]).await;
    assert!(said.contains("ok=Saved"), "{said}");
    // Live immediately, without a restart.
    let live = state.live();
    assert_eq!(live.plan("starter").unwrap().price_id("polar"), Some(id));
    assert_eq!(live.purchasable_plans().len(), 1, "and that plan is now on sale");
    assert_eq!(live.plan("creator").unwrap().price_id("polar"), None);
    assert_eq!(live.plan("starter").unwrap().version, 1, "an ID alone is not another plan");
    // A renewal finds its plan by that product.
    assert_eq!(pro_billing::plan_for_price(&live.sold(), "polar", id).map(|p| p.slug.as_str()), Some("starter"));
    let (_, body) = get(&state, "/owner/plans", Some(&cookie)).await;
    assert!(!body.contains("Nothing can be bought yet") && body.contains("On sale"));

    // Another product from now on: who pays for the first is still known.
    let next = "2f0c6c5e-0000-4000-8000-000000000000";
    change_plan(&state, &cookie, "starter", &[("id.polar", next)]).await;
    let live = state.live();
    for id in [id, next] {
        assert_eq!(pro_billing::plan_for_price(&live.sold(), "polar", id).map(|p| p.slug.as_str()), Some("starter"));
    }
    change_plan(&state, &cookie, "starter", &[("id.polar", "")]).await;
    assert_eq!(state.live().plan("starter").unwrap().price_id("polar"), None);
}

/// Product ids are billing credentials in all but name, so they are the
/// owner's alone — and the check is the handler's, not the disabled attribute
/// the page happens to render.
#[tokio::test]
async fn only_an_owner_may_change_a_plan() {
    let (state, _dir) = platform().await;
    let cookie = as_operator(&state, StaffRole::Admin).await;
    let (status, body) = get(&state, "/owner/plans/starter", Some(&cookie)).await;
    assert_eq!(status, StatusCode::OK, "an admin may look");
    assert!(body.contains("can only be changed by the Owner"), "and is told why not");
    let said = change_plan(&state, &cookie, "starter", &[("price", "1"), ("id.polar", "x")]).await;
    assert!(said.contains("err="), "{said}");
    for (path, body) in [("/owner/plans", "name=X"), ("/owner/plans/starter/retire", ""), ("/owner/plans/extras", "name=X"), ("/owner/plans/coupons", "code=X")] {
        let (_, headers, _) = send(&state, "POST", path, Some(&cookie), Some(body)).await;
        assert!(flash(&headers).contains("err="), "{path}");
    }
    assert_eq!(state.live().plan("starter").unwrap().price_cents, 900);
    assert!(pro_db::plans::load(&state.db).await.unwrap().is_none(), "nothing was written");
}

/// A plan is changed for new customers. Whoever bought it keeps it, until the
/// owner decides otherwise.
#[tokio::test]
async fn a_changed_plan_leaves_those_who_bought_it_alone() {
    let (state, _dir) = platform().await;
    let (account, _) = as_customer(&state).await;
    let cookie = as_operator(&state, StaffRole::Owner).await;
    let site = seed_site(&state, &account.id, "journal").await;
    let of = async |id: &str| state.live().plan_for(&pro_db::tenants::get(&state.db, id).await.unwrap()).unwrap();

    // Saving what is there changes nothing at all.
    change_plan(&state, &cookie, "starter", &[]).await;
    assert_eq!((state.live().plan("starter").unwrap().version, state.live().old_plans().len()), (1, 0));

    let said = change_plan(&state, &cookie, "starter", &[("price", "12"), ("staff", "5"), ("traffic", "100"), ("-app.lms", ""), ("-staging", "")]).await;
    assert!(said.contains("keep it as it was"), "{said}");
    let now = state.live().plan("starter").unwrap();
    assert_eq!((now.version, now.price_cents, now.max_staff, now.max_traffic_bytes, now.staging), (2, 1200, Some(5), Some(100 << 30), false));
    assert_eq!(now.apps.as_ref().map(Vec::len), Some(pro_core::plans::APPS.len() - 1));
    let theirs = of(&site.id).await;
    assert_eq!((theirs.version, theirs.price_cents, theirs.max_staff, theirs.max_traffic_bytes, theirs.staging), (1, 900, Some(3), None, true));
    // The yearly one went along, at its own price.
    let yearly = state.live().plan("starter-yearly").unwrap();
    assert_eq!((yearly.max_staff, yearly.price_cents, yearly.interval.as_str()), (Some(5), 8400, "year"));

    // A new site gets today's.
    let (_, page) = get(&state, "/", None).await;
    assert!(page.contains("100 GB traffic / month"));
    let (_, page) = get(&state, "/owner/plans/starter", Some(&cookie)).await;
    assert!(page.contains("On an earlier version") && page.contains(&format!("move?site={}", site.id)));

    // For everybody: the limits, never the price.
    change_plan(&state, &cookie, "starter", &[("staff", "6"), ("who", "all"), ("-twin", "")]).await;
    let theirs = of(&site.id).await;
    assert_eq!((theirs.version, theirs.price_cents, theirs.max_staff), (1, 900, Some(6)));
    assert_eq!(state.live().plan("starter").unwrap().version, 2, "no third version for that");
    assert_eq!(state.live().plan("starter-yearly").unwrap().max_staff, Some(5));
    assert!(pro_db::jobs::is_queued(&state.db, "apply_tenant_mail", &site.id).await.unwrap(), "and the site is told");

    send(&state, "POST", &format!("/owner/plans/starter/move?site={}", site.id), Some(&cookie), Some("")).await;
    assert_eq!(of(&site.id).await.version, 2);

    // Not sold any more, and still theirs.
    send(&state, "POST", "/owner/plans/starter/retire", Some(&cookie), Some("")).await;
    assert!(state.live().plan("starter").is_none());
    assert_eq!(of(&site.id).await.max_staff, Some(6));
    let (_, page) = get(&state, "/owner/plans", Some(&cookie)).await;
    assert!(page.contains("which is no longer sold"));

    let mut fields = form_as_shown(&get(&state, "/owner/plans/new?like=creator", Some(&cookie)).await.1, "/owner/plans");
    for (k, v) in &mut fields {
        match k.as_str() { "name" => *v = "Studio".into(), "price" => *v = "29.50".into(), _ => {} }
    }
    let body = fields.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("&");
    let (_, headers, _) = send(&state, "POST", "/owner/plans", Some(&cookie), Some(&body)).await;
    assert!(flash(&headers).starts_with("/owner/plans/studio?ok="), "{}", flash(&headers));
    let studio = state.live().plan("studio").unwrap();
    assert_eq!((studio.price_cents, studio.max_staff, studio.memory_mb), (2950, Some(7), Some(1536)));
}

/// Saving the settings form must round-trip through the console and change the
/// live settings without a restart — including switching a boolean *off*,
/// which is the case an absent checkbox makes dangerous.
#[tokio::test]
async fn settings_save_and_take_effect_immediately() {
    let (state, _dir) = platform().await;
    let cookie = as_operator(&state, StaffRole::Owner).await;

    assert!(state.live().signup_enabled(), "signups are on by default");

    // The switch is off, so the browser sends only the companion.
    let (status, _, _) = send(
        &state,
        "POST",
        "/owner/settings",
        Some(&cookie),
        Some("__present.signup.enabled=1"),
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert!(!state.live().signup_enabled(), "the switch turned signups off");

    // And on again, with the checkbox present.
    let (status, _, _) = send(
        &state,
        "POST",
        "/owner/settings",
        Some(&cookie),
        Some("__present.signup.enabled=1&signup.enabled=1"),
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert!(state.live().signup_enabled());

    // A submission mentioning neither leaves it exactly as it was — this is
    // the guard against a partial POST reading as "every switch off".
    let (status, _, _) =
        send(&state, "POST", "/owner/settings", Some(&cookie), Some("platform.name=Acme")).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert!(state.live().signup_enabled(), "an unmentioned switch must not flip");
    assert_eq!(state.live().platform_name(), "Acme", "and the named field saved");
}

/// A support operator sees the console but may not act in it. The screens must
/// withhold the controls rather than offering buttons that refuse.
#[tokio::test]
async fn a_support_operator_is_shown_no_controls_they_cannot_use() {
    let (state, _dir) = platform().await;
    let cookie = as_operator(&state, StaffRole::Support).await;
    let hash = pro_db::accounts::hash_password("a-long-enough-password").unwrap();
    let account = pro_db::accounts::create(&state.db, "cust@example.com", "A Customer", &hash)
        .await
        .unwrap();
    let tenant = seed_site(&state, &account.id, "somebodys-site").await;

    let (status, body) = get(&state, &format!("/owner/sites/{}/settings", tenant.id), Some(&cookie)).await;
    assert_eq!(status, StatusCode::OK);
    assert!(!body.contains("/suspend"), "suspend is Admin and above");
    assert!(!body.contains("/hand-over") && !body.contains("Apply plan"), "so are plans and owners");
    assert!(body.contains("disabled"), "the options are shown but locked");

    // And the handler refuses regardless of what the page offered.
    let (status, _, _) = send(
        &state,
        "POST",
        &format!("/owner/sites/{}/suspend", tenant.id),
        Some(&cookie),
        Some("reason=because"),
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER, "refused, back to the page");
    let tenant = pro_db::tenants::get(&state.db, &tenant.id).await.unwrap();
    assert_eq!(tenant.status, pro_core::TenantStatus::Active, "still running");

    // Staff management is an owner's, so the invite form is not drawn.
    let (status, staff) = get(&state, "/owner/staff", Some(&cookie)).await;
    assert_eq!(status, StatusCode::OK);
    assert!(!staff.contains("Add a staff login"));
}

/// A customer's session must not open the console, and an operator's must not
/// open the dashboard. They are different populations in different tables.
#[tokio::test]
async fn the_two_panels_do_not_share_sessions() {
    let (state, _dir) = platform().await;
    let (_, customer) = as_customer(&state).await;
    let operator = as_operator(&state, StaffRole::Owner).await;

    let (status, _) = get(&state, "/owner/dashboard", Some(&customer)).await;
    assert_eq!(status, StatusCode::SEE_OTHER, "a customer cookie is no operator");

    let (status, _) = get(&state, "/dashboard", Some(&operator)).await;
    assert_eq!(status, StatusCode::SEE_OTHER, "and the reverse");
}

// ---------------------------------------------------------------------------
// Public pages, appearance and the host gate
// ---------------------------------------------------------------------------

/// `/`, `/features` and `/pricing` are deliberately absent from these lists.
/// They are the pages for the public, hand-authored documents rather than
/// something `view` builds, with their own palette, stylesheet and one script,
/// so none of these assertions hold for them. What *should* hold is in
/// `the_landing_page_is_served_at_the_root` below.
#[tokio::test]
async fn every_public_page_renders() {
    let (state, _dir) = platform().await;
    for path in ["/signup", "/dashboard/signin", "/forgot", "/reset"] {
        let (status, body) = get(&state, path, None).await;
        assert_eq!(status, StatusCode::OK, "{path} did not render");
        assert!(body.contains("--primary: #984059"), "{path}: no tonal palette");
        assert!(!body.replace(PASSKEYS, "").to_lowercase().contains("<script"), "{path}: a script crept in");
    }

    // The sales page shows the catalogue.
    let (_, pricing) = get(&state, "/pricing", None).await;
    for plan in pro_core::plans::default_plans() {
        assert!(pricing.contains(&plan.name), "{} is not on the pricing page", plan.name);
    }

    // The password screens are the centred auth surface, not the rail.
    let (_, signin) = get(&state, "/dashboard/signin", None).await;
    assert!(signin.contains(r#"<div class="auth">"#));
    assert!(!signin.contains(r#"<aside class="rail">"#));
}

/// The landing page, and the things that are true of it instead.
///
/// It is the first thing anybody sees on the domain, and it is the one page
/// here that is allowed a script — so the two properties worth pinning are
/// that it actually is the root, and that its own stylesheet and script are
/// reachable. The `style=` check is the load-bearing one: the page's policy
/// deliberately omits `'unsafe-inline'`, so a stray inline style attribute
/// would be silently dropped by the browser and the stagger would go with it.
#[tokio::test]
async fn the_landing_page_is_served_at_the_root() {
    let (state, _dir) = platform().await;

    let (status, body) = get(&state, "/", None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("hosted and looked after"), "the landing headline is missing");
    assert!(body.contains(r#"href="/assets/landing.css""#), "no stylesheet link");
    assert!(body.contains(r#"href="/signup""#), "the landing page has to sell something");
    assert!(
        !body.contains("style=\""),
        "an inline style attribute: the landing CSP has no 'unsafe-inline' for styles, \
         so this would not apply — put it in landing.css"
    );

    // Both assets are served, and as themselves rather than as HTML.
    for (path, kind, needle) in [
        ("/assets/landing.css", "text/css", "--paper:"),
        ("/assets/landing.js", "text/javascript", "IntersectionObserver"),
    ] {
        let (status, headers, body) = send(&state, "GET", path, None, None).await;
        assert_eq!(status, StatusCode::OK, "{path}");
        let ct = headers.get(header::CONTENT_TYPE).unwrap().to_str().unwrap();
        assert!(ct.starts_with(kind), "{path} served as {ct}");
        assert!(body.contains(needle), "{path} is not the file it should be");
    }

    // The price list stays where people who came to compare will look.
    let (status, _) = get(&state, "/pricing", None).await;
    assert_eq!(status, StatusCode::OK, "/pricing still serves the catalogue");
}

#[tokio::test]
async fn yearly_pricing_defaults_to_monthly_equivalents_with_annual_billing() {
    let (state, _dir) = platform().await;
    let (_, home) = get(&state, "/", None).await;
    let (_, yearly) = get(&state, "/pricing", None).await;
    assert!(home.contains("$7 / month"));
    for page in [&home, &yearly] {
        assert!(page.contains(r#"id="bill-yearly" checked"#) && !page.contains(r#"id="bill-monthly" checked"#));
    }
    for (slug, monthly, annual) in [("starter", "7", "84"), ("creator", "11", "132"), ("business", "33", "396")] {
        assert!([&home, &yearly].iter().all(|p| p.contains(&format!(r#"{monthly}<span class="per">/month</span>"#))));
        assert!([&home, &yearly].iter().all(|p| p.contains(&format!("${annual} billed yearly"))));
        assert!([&home, &yearly].iter().all(|p| p.contains(&format!("/signup?plan={slug}-yearly"))));
    }

    // Both prices are on the page; the address only says which is chosen.
    let (_, monthly) = get(&state, "/pricing?billing=month", None).await;
    assert!(monthly.contains(r#"id="bill-monthly" checked"#));
    for (slug, price) in [("starter", "9"), ("creator", "15"), ("business", "49")] {
        assert!(monthly.contains(&format!(r#"</span>{price}<span class="per">/month</span>"#)));
        assert!(monthly.contains(&format!(r#"href="/signup?plan={slug}""#)));
    }
    // Line by line, and without anything left to fill in.
    assert!(monthly.contains("Backups kept") && monthly.contains("$9 a month, $84 a year"));
    let (status, features) = get(&state, "/features", None).await;
    assert_eq!(status, StatusCode::OK);
    for page in [&home, &yearly, &features] {
        assert!(!page.contains("{{") && !page.contains("style=\""));
    }
    let (status, headers, _) = send(&state, "GET", "/assets/shots/site.webp", None, None).await;
    assert!(status == StatusCode::OK && headers[header::CONTENT_TYPE] == "image/webp");
    assert_eq!(get(&state, "/assets/shots/no.webp", None).await.0, StatusCode::NOT_FOUND);
    assert_eq!(get(&state, "/assets/designs/no-such", None).await.0, StatusCode::NOT_FOUND);
}

/// Being a customer does not take the front page away from you.
///
/// The root used to redirect anybody with a session to `/dashboard`, so the
/// homepage was unreachable for the people most likely to send somebody a
/// link to it. It is served to everybody now, and the redirect moved to the
/// two doors that only make sense signed out — which is what keeps the
/// landing page's single "Start free trial" button correct for both visitors
/// and customers.
#[tokio::test]
async fn a_signed_in_customer_still_gets_the_landing_page() {
    let (state, _dir) = platform().await;
    let (_account, cookie) = as_customer(&state).await;

    let (status, body) = get(&state, "/", Some(&cookie)).await;
    assert_eq!(status, StatusCode::OK, "the homepage redirected a signed-in customer away");
    assert!(body.contains("hosted and looked after"), "signed in, but not the landing page");

    // Signup and sign-in send them on to their sites instead.
    for path in ["/signup", "/dashboard/signin"] {
        let (status, headers, _) = send(&state, "GET", path, Some(&cookie), None).await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{path} did not redirect a signed-in customer");
        assert_eq!(headers.get(header::LOCATION).unwrap(), "/dashboard", "{path}");
    }

    // Signed out, both still render their forms.
    for path in ["/signup", "/dashboard/signin"] {
        let (status, _) = get(&state, path, None).await;
        assert_eq!(status, StatusCode::OK, "{path} broke for a signed-out visitor");
    }
}

/// A colour scheme has to be rendered into `<html>` server-side, because there
/// is no script to put it there — that is the whole reason it is a cookie.
#[tokio::test]
async fn the_appearance_choice_round_trips() {
    let (state, _dir) = platform().await;

    let (status, headers, _) =
        send(&state, "POST", "/appearance", None, Some("theme=dark&next=/pricing")).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(headers.get(header::LOCATION).unwrap(), "/pricing");
    let cookie = session_from(&headers);
    assert!(cookie.contains("pro_theme=dark"));

    let (_, body) = get(&state, "/pricing", Some(&cookie)).await;
    assert!(body.contains(r#"class="dark""#), "dark paints on the first frame");

    // `system` is the one choice the server cannot settle, so it defers to the
    // stylesheet's media query.
    let (_, headers, _) =
        send(&state, "POST", "/appearance", None, Some("theme=system&next=/pricing")).await;
    let (_, body) = get(&state, "/pricing", Some(&session_from(&headers))).await;
    assert!(body.contains(r#"class="system""#));
    let (_, body) = get(&state, "/signup", None).await;
    assert!(body.contains("prefers-color-scheme: dark"));
}

/// `next` is a destination taken from a form, so it has to be a path on this
/// platform and nothing else.
#[tokio::test]
async fn the_appearance_switcher_is_not_an_open_redirect() {
    let (state, _dir) = platform().await;
    for hostile in [
        "https://evil.example/x",
        "//evil.example/x",
        "http://evil.example",
    ] {
        let (status, headers, _) = send(
            &state,
            "POST",
            "/appearance",
            None,
            Some(&format!("theme=dark&next={hostile}")),
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        assert_eq!(
            headers.get(header::LOCATION).unwrap(),
            "/",
            "{hostile} must not be followed"
        );
    }
}

/// Switching the scheme must not cost the page you were reading.
///
/// The rail and the top bar are rendered once per panel, so the form's hidden
/// `next` can only ever name that panel's root — it would throw a visitor off
/// a site's detail page, or out of a half-filled sign-in form. The `Referer`
/// is the page they were actually on, and under this platform's
/// `Referrer-Policy` only a same-origin request carries one with a path.
#[tokio::test]
async fn the_switcher_comes_back_to_the_page_it_was_used_on() {
    let (state, _dir) = platform().await;

    // A deep page, and one with a query string, which must survive intact.
    for (referer, expected) in [
        ("/dashboard/sites/abc", "/dashboard/sites/abc"),
        ("/owner/customers?page=2", "/owner/customers?page=2"),
        ("/dashboard/signin", "/dashboard/signin"),
        // A fragment is the browser's business, not the server's.
        ("/pricing#plans", "/pricing"),
    ] {
        let (status, headers, _) =
            appearance_from(&state, &format!("http://{HOST}{referer}"), "theme=dark&next=/").await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        assert_eq!(
            headers.get(header::LOCATION).unwrap(),
            expected,
            "a switch on {referer} must come back to it"
        );
    }
}

/// The `Referer` is a header, so it is attacker-controlled in exactly the way
/// the `next` field is — and it gets exactly the same treatment. A path only
/// comes back out of it when the header names this platform's own host.
#[tokio::test]
async fn a_referer_from_elsewhere_is_not_followed() {
    let (state, _dir) = platform().await;

    for hostile in [
        "https://evil.example/dashboard",
        "http://evil.example:8080/owner/dashboard",
        // A host that merely *starts* with ours is a different host.
        "http://localhost.evil.example/owner/dashboard",
        "not-a-url",
    ] {
        let (status, headers, _) =
            appearance_from(&state, hostile, "theme=dark&next=/pricing").await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        // Falls back to the form's own `next`, validated as it always was.
        assert_eq!(
            headers.get(header::LOCATION).unwrap(),
            "/pricing",
            "{hostile} must not be followed"
        );
    }

    // And a hostile `Referer` cannot smuggle a destination past the `next`
    // check either: both have to fail closed at once.
    let (_, headers, _) =
        appearance_from(&state, "https://evil.example/x", "theme=dark&next=//evil.example").await;
    assert_eq!(headers.get(header::LOCATION).unwrap(), "/");
}

/// One POST to the switcher, carrying a `Referer`.
///
/// `send` deliberately sends none, which is what covers the fallback; this is
/// the same request with the header a browser would actually attach.
async fn appearance_from(
    state: &pro_web::AppState,
    referer: &str,
    form: &str,
) -> (StatusCode, axum::http::HeaderMap, String) {
    let request = Request::builder()
        .method("POST")
        .uri("/appearance")
        .header(header::HOST, HOST)
        .header("origin", format!("http://{HOST}"))
        .header(header::REFERER, referer)
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from(form.to_string()))
        .unwrap();
    let response = pro_web::entry(state.clone()).oneshot(request).await.unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    (status, headers, String::from_utf8_lossy(&bytes).to_string())
}

/// A signed-out visitor only ever sees the public pages and the centred auth
/// pages. A switcher missing from those is a switcher they do not have, which
/// is what made dark mode unreachable before signing in.
#[tokio::test]
async fn a_signed_out_visitor_can_reach_the_switcher_everywhere() {
    let (state, _dir) = platform().await;

        for path in ["/", "/features", "/pricing"] {
        assert!(get(&state, path, None).await.1.contains(r#"class="px-look" method="post" action="/appearance""#), "{path}");
    }
    for path in ["/signup", "/dashboard/signin", "/owner/signin", "/forgot"] {
        let (status, body) = get(&state, path, None).await;
        assert_eq!(status, StatusCode::OK, "{path}");
        assert!(
            body.contains(r#"<details class="theme-menu">"#),
            "{path} has no appearance switcher"
        );
        assert!(body.contains(r#"action="/appearance""#), "{path}");
    }

    // And the choice actually paints, on the auth surface as much as the
    // public one — the cookie is read the same way on every page.
    let (_, headers, _) =
        send(&state, "POST", "/appearance", None, Some("theme=dark&next=/")).await;
    let cookie = session_from(&headers);
    for path in ["/", "/dashboard/signin", "/signup"] {
        let (_, body) = get(&state, path, Some(&cookie)).await;
        assert!(
            body.contains(r#"<html lang="en" class="dark" data-theme="dark">"#),
            "{path} did not render dark"
        );
    }
}

/// The console must not be *addressable* from a hostname a customer controls:
/// that is enough to host a convincing copy of its sign-in page on a domain
/// their own visitors already trust.
#[tokio::test]
async fn a_customers_hostname_cannot_reach_the_console() {
    let (state, _dir) = platform().await;
    let request = Request::builder()
        .method("GET")
        .uri("/owner/signin")
        .header(header::HOST, "a-customers-domain.com")
        .body(Body::empty())
        .unwrap();
    let response = pro_web::entry(state.clone()).oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let body = axum::body::to_bytes(response.into_body(), 1 << 20).await.unwrap();
    let body = String::from_utf8_lossy(&body);
    assert!(!body.contains("Operator sign in"), "no console on a foreign host");
    assert!(body.contains("Domain not connected"), "and it says what to do instead");
}

/// An operator changes their own password from the console. It needs the
/// current password, a matching repeat and the staff minimum; a change signs
/// the login out everywhere, and only the new password signs back in.
#[tokio::test]
async fn an_operator_changes_their_own_password() {
    let (state, _dir) = platform().await;
    let cookie = as_operator(&state, StaffRole::Support).await;
    let old = "a-very-long-operator-password";
    let new = "a-brand-new-operator-password";

    // Reachable from the rail's name block, for every role.
    let (status, body) = get(&state, "/owner/account", Some(&cookie)).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains(r#"href="/owner/account""#), "the rail links to the page");
    assert!(body.contains(r#"action="/owner/account/password""#));
    assert!(body.contains("ops@example.com"));

    let attempt = |current: &str, new_password: &str, confirm: &str| {
        format!("current={current}&new_password={new_password}&confirm_password={confirm}")
    };
    for (form, message) in [
        (attempt("wrong-password-entirely", new, new), "current password is not correct"),
        (attempt(old, new, "a-brand-new-typo-password"), "do not match"),
        (attempt(old, "too-short", "too-short"), "at least 12 characters"),
        (attempt(old, old, old), "different from the current one"),
    ] {
        let (status, headers, _) =
            send(&state, "POST", "/owner/account/password", Some(&cookie), Some(&form)).await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        let back = headers[header::LOCATION].to_str().unwrap().to_string();
        assert!(back.starts_with("/owner/account"), "refused back to the form: {back}");
        let (_, page) = get(&state, &back, Some(&cookie)).await;
        assert!(page.contains(message), "expected {message:?} after {form}");
    }
    assert!(pro_db::staff::authenticate(&state.db, "ops@example.com", old).await.is_ok());

    // Without a session nothing changes.
    send(&state, "POST", "/owner/account/password", None, Some(&attempt(old, new, new))).await;
    assert!(pro_db::staff::authenticate(&state.db, "ops@example.com", old).await.is_ok());

    let (status, headers, _) = send(
        &state,
        "POST",
        "/owner/account/password",
        Some(&cookie),
        Some(&attempt(old, new, new)),
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert!(headers[header::LOCATION].to_str().unwrap().starts_with("/owner/signin"));

    // Signed out everywhere, this session included.
    let (status, _) = get(&state, "/owner/account", Some(&cookie)).await;
    assert_ne!(status, StatusCode::OK, "the old session must not survive");
    assert!(pro_db::staff::authenticate(&state.db, "ops@example.com", old).await.is_err());
    assert!(pro_db::staff::authenticate(&state.db, "ops@example.com", new).await.is_ok());
}

/// A site answers on its primary domain only. Its built-in subdomain — and any
/// other hostname it owns — redirects there permanently, path and query
/// intact, so sign-in cookies and the members API live on one origin.
#[tokio::test]
async fn a_secondary_hostname_redirects_to_the_primary_domain() {
    let (state, _dir) = platform().await;
    let (account, _) = as_customer(&state).await;
    let tenant = seed_site(&state, &account.id, "drip").await;
    let custom = pro_db::domains::add(
        &state.db,
        &tenant.id,
        "drip-example.com",
        pro_core::DomainKind::Custom,
        false,
    )
    .await
    .unwrap();
    pro_db::domains::set_status(&state.db, &custom.id, pro_core::DomainStatus::Active, None)
        .await
        .unwrap();
    pro_db::domains::set_primary(&state.db, &tenant.id, &custom.id).await.unwrap();

    let hit = |method: &str, host: &str| {
        Request::builder()
            .method(method)
            .uri("/members/signup/?ref=nav")
            .header(header::HOST, host)
            .body(Body::empty())
            .unwrap()
    };

    let response = pro_web::entry(state.clone()).oneshot(hit("GET", "drip.localhost")).await.unwrap();
    assert_eq!(response.status(), StatusCode::MOVED_PERMANENTLY);
    let location = response.headers()[header::LOCATION].to_str().unwrap();
    assert!(location.starts_with("http://drip-example.com"), "{location}");
    assert!(location.ends_with("/members/signup/?ref=nav"), "path and query kept: {location}");

    // A form POST stays a POST.
    let response = pro_web::entry(state.clone()).oneshot(hit("POST", "drip.localhost")).await.unwrap();
    assert_eq!(response.status(), StatusCode::PERMANENT_REDIRECT);

    // And the other way round once the subdomain is primary again.
    let builtin = pro_db::domains::find_by_host(&state.db, "drip.localhost").await.unwrap().unwrap();
    pro_db::domains::set_primary(&state.db, &tenant.id, &builtin.id).await.unwrap();
    state.hosts.invalidate_all();
    let response = pro_web::entry(state.clone()).oneshot(hit("GET", "drip-example.com")).await.unwrap();
    assert_eq!(response.status(), StatusCode::MOVED_PERMANENTLY);
    assert!(response.headers()[header::LOCATION].to_str().unwrap().starts_with("http://drip.localhost"));
}

/// HTTP/2 — what every browser negotiates over TLS — sends no `Host` header;
/// the hostname arrives as the URI's authority. The platform has to recognise
/// itself from that too, or a browser sees "Domain not connected" everywhere.
#[tokio::test]
async fn an_http2_request_with_only_an_authority_reaches_the_platform() {
    let (state, _dir) = platform().await;
    let request = Request::builder()
        .method("GET")
        .uri(format!("http://{HOST}/owner/signin"))
        .version(axum::http::Version::HTTP_2)
        .body(Body::empty())
        .unwrap();
    assert!(request.headers().get(header::HOST).is_none());
    let response = pro_web::entry(state.clone()).oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), 1 << 20).await.unwrap();
    assert!(String::from_utf8_lossy(&body).contains("Operator sign in"));
}

/// Over HTTP/2 Chrome sends each cookie as its own `cookie` header once there
/// is more than one. A sign-in cookie that is not the first of them must still
/// be seen, or signing in just reloads the sign-in page.
#[tokio::test]
async fn a_session_cookie_in_a_second_http2_cookie_header_still_signs_in() {
    let (state, _dir) = platform().await;
    let operator = as_operator(&state, StaffRole::Owner).await;
    let request = Request::builder()
        .method("GET")
        .uri(format!("http://{HOST}/owner/dashboard"))
        .version(axum::http::Version::HTTP_2)
        .header(header::COOKIE, "pro_theme=dark")
        .header(header::COOKIE, operator)
        .body(Body::empty())
        .unwrap();
    let response = pro_web::entry(state.clone()).oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK, "the second cookie header was ignored");
}

/// Every page carries the policy that makes the script-free design system a
/// security property rather than a style choice.
#[tokio::test]
async fn every_page_is_hardened() {
    let (state, _dir) = platform().await;
    let (_, headers, _) = send(&state, "GET", "/pricing", None, None).await;
    let csp = headers.get("content-security-policy").unwrap().to_str().unwrap();
    assert!(csp.contains("default-src 'none'"));
    assert!(csp.contains("frame-ancestors 'none'"));
    assert_eq!(headers.get("x-frame-options").unwrap(), "DENY");
    assert_eq!(headers.get("x-content-type-options").unwrap(), "nosniff");
}

/// A destructive action asks first, and the question is a `<details>` rather
/// than a `confirm()` the policy above would block outright.
#[tokio::test]
async fn destructive_actions_ask_before_acting() {
    let (state, _dir) = platform().await;
    let (account, cookie) = as_customer(&state).await;
    let tenant = seed_site(&state, &account.id, "adas-journal").await;

    let (_, body) = get(&state, &format!("/dashboard/sites/{}/settings", tenant.id), Some(&cookie)).await;
    assert!(body.contains(r#"<details class="confirm">"#), "no confirmation step");
    assert!(body.contains("Delete this site?"));
    assert!(!body.contains("onsubmit"), "an inline handler would be blocked by the CSP");

    // The POST itself still works — the confirmation is a UI step, not the
    // authorisation.
    let (status, _, _) = send(
        &state,
        "POST",
        &format!("/dashboard/sites/{}/delete", tenant.id),
        Some(&cookie),
        Some(""),
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let tenant = pro_db::tenants::get(&state.db, &tenant.id).await.unwrap();
    assert_eq!(tenant.status, pro_core::TenantStatus::PendingDeletion);
    assert!(tenant.delete_after.is_some(), "with a grace period, not at once");

    // And the site page then offers the way back.
    let (_, body) = get(&state, &format!("/dashboard/sites/{}", tenant.id), Some(&cookie)).await;
    assert!(body.contains("Keep this site"));
    assert!(body.contains("Scheduled for deletion"));
}

/// A customer's own site title reaches an operator's console, so it is the
/// obvious injection path between the two populations.
#[tokio::test]
async fn a_hostile_site_title_cannot_attack_the_console() {
    let (state, _dir) = platform().await;
    let hash = pro_db::accounts::hash_password("a-long-enough-password").unwrap();
    let account = pro_db::accounts::create(&state.db, "cust@example.com", "A Customer", &hash)
        .await
        .unwrap();
    let tenant = pro_db::tenants::create(
        &state.db,
        &account.id,
        "hostile",
        r#"<img src=x onerror="alert(1)">"#,
        "starter",
        &pro_core::now_iso(),
        21_000,
        28_999,
    )
    .await
    .unwrap();

    let cookie = as_operator(&state, StaffRole::Owner).await;
    for path in ["/owner/sites", &format!("/owner/sites/{}", tenant.id)] {
        let (status, body) = get(&state, path, Some(&cookie)).await;
        assert_eq!(status, StatusCode::OK);
        assert!(!body.contains("<img src=x"), "{path}: the tag survived unescaped");
        assert!(body.contains("&lt;img src=x"), "{path}: escaped instead");
        assert!(!body.contains(r#"onerror="alert(1)""#), "{path}: a handler got through");
    }
}

/// A tiny temporary directory, so these tests leave nothing behind.
///
/// Written out rather than taken from a crate: `dev-dependencies` for four
/// lines of `std::fs` is a dependency to audit and upgrade forever, and the
/// only requirement here is a unique path that is removed on drop.
mod tempdir {
    use std::path::{Path, PathBuf};

    pub struct Dir(PathBuf);

    impl Dir {
        pub fn new() -> Self {
            // Not the clock: two tests starting together read the same time, and the
            // first to finish deleted the other's directory.
            let unique = pro_core::ids::object_id();
            let path = std::env::temp_dir().join(format!("pro-web-test-{unique}"));
            std::fs::create_dir_all(&path).unwrap();
            Dir(path)
        }

        pub fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

#[tokio::test]
async fn console_managed_mail_updates_existing_sites_and_releases_them() {
    use serde_json::json;
    let (state, _dir) = platform().await;
    let cookie = as_operator(&state, StaffRole::Admin).await;
    let account = pro_db::accounts::create(&state.db, "tenant@example.test", "Tenant", "fixture-hash").await.unwrap();
    let tenant = pro_db::tenants::create(&state.db, &account.id, "mail-site", "Mail site", "starter", "2026-01-01", 31000, 31100).await.unwrap();
    pro_db::tenants::set_status(&state.db, &tenant.id, pro_core::TenantStatus::Active).await.unwrap();
    let dir = state.config.tenant_dir(&tenant.id);
    tokio::fs::create_dir_all(&dir).await.unwrap();
    let body = pro_provision::config_file::build("https://mail-site.example.test", tenant.port, &state.config.plans[0], "2026-01-01", "https://billing", &Default::default(), &pro_provision::config_file::database_block(None));
    pro_provision::config_file::write(&dir, &state.config.tenants.env, &body).await.unwrap();

    let (status, _, _) = send(&state, "POST", "/owner/settings", Some(&cookie), Some("mail.tenantProvider=ses&mail.ses.region=us-east-1&mail.ses.user=console-ses-user&mail.ses.pass=console-ses-password&mail.fromAddress=verified%40example.test")).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(state.live().mail().tenant_provider, "ses");
    let (_, html) = get(&state, "/owner/settings", Some(&cookie)).await;
    assert!(html.contains("Amazon SES"));
    assert!(!html.contains("console-ses-password"));
    assert!(!html.contains("console-ses-user"));
    let payloads: Vec<String> = sqlx::query_scalar("SELECT payload FROM jobs WHERE kind='sync_tenant_mail'").fetch_all(&state.db).await.unwrap();
    assert!(!payloads.is_empty());
    assert!(payloads.iter().all(|p| !p.contains("console-ses")));
    let worker = tokio::spawn(pro_web::worker::run_jobs(state.clone()));
    async fn await_provider(state: &pro_web::AppState, dir: &std::path::Path, expected: Option<&str>) {
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                let config = pro_provision::config_file::read(dir, &state.config.tenants.env).await.unwrap();
                let actual = config.pointer("/hostSettings/managedMail/newsletter_transport").and_then(serde_json::Value::as_str);
                if actual == expected { break; }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        }).await.unwrap();
    }
    await_provider(&state, &dir, Some("ses")).await;
    assert!(!state.supervisor.is_running(&tenant.id), "hibernating sites must stay asleep");
    let (status, _, _) = send(&state, "POST", "/owner/settings", Some(&cookie), Some("mail.tenantProvider=mailgun&mail.mailgun.apiKey=console-mailgun-key&mail.mailgun.domain=mg.example.test")).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    await_provider(&state, &dir, Some("mailgun")).await;
    let (status, _, _) = send(&state, "POST", "/owner/settings", Some(&cookie), Some("mail.tenantProvider=tenant")).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    await_provider(&state, &dir, None).await;
    let body = pro_provision::config_file::read(&dir, &state.config.tenants.env).await.unwrap();
    assert!(body["hostSettings"]["limits"].is_object());
    assert_eq!(body["url"], json!("https://mail-site.example.test"));
    worker.abort();
}

#[tokio::test]
async fn plan_email_allowances_are_editable_and_update_public_content() {
    let (state, _dir) = platform().await;
    let cookie = as_operator(&state, StaffRole::Owner).await;
    change_plan(&state, &cookie, "starter", &[("emails", "7000")]).await;
    assert_eq!(state.live().plan("starter").unwrap().email_allowance(), 7000);
    assert_eq!(state.live().plan("starter-yearly").unwrap().email_allowance(), 7000, "the yearly one goes along");
    change_plan(&state, &cookie, "starter-yearly", &[("emails", "8000"), ("-twin", "")]).await;
    let (_, homepage) = get(&state, "/", None).await;
    assert!(homepage.contains("7,000 emails / month") && homepage.contains("8,000 emails / month"));
    assert!(!homepage.contains("no send quota") && !homepage.contains("{{email_"));
    let said = change_plan(&state, &cookie, "starter", &[("emails", "-1")]).await;
    assert!(said.contains("err="), "{said}");
    assert_eq!(state.live().plan("starter").unwrap().email_allowance(), 7000);
}

#[tokio::test]
async fn site_email_details_show_volume_and_support_individual_auto_stop_policy() {
    use serde_json::json;
    let (state,_dir)=platform().await;
    let cookie=as_operator(&state,StaffRole::Admin).await;
    let account=pro_db::accounts::create(&state.db,"volume@example.test","Volume owner","fixture").await.unwrap();
    let tenant=pro_db::tenants::create(&state.db,&account.id,"volume-site","Volume site","starter","2026-01-01",31000,31100).await.unwrap();
    pro_db::tenants::set_status(&state.db,&tenant.id,pro_core::TenantStatus::Active).await.unwrap();
    let report=json!({"sent":50,"limit":5000,"pending":2,"failed":3,"blocked":4,"newsletter_sent":40,"transactional_sent":10,"total_sent":250,"remaining":4948,"period_start":"2026-11-01T00:00:00Z","period_end":"2026-12-01T00:00:00Z","daily":[{"date":"2026-11-02","sent":50,"failed":3,"blocked":4}],"providers":[{"provider":"ses","sent":50}],"history_note":"Accepted submissions"});
    pro_db::email_usage::record(&state.db,&tenant.id,&report).await.unwrap();
    let path=format!("/owner/sites/{}",tenant.id);
    let (status,html)=get(&state,&format!("{path}/email"),Some(&cookie)).await;
    assert_eq!(status,StatusCode::OK);
    for label in ["Sent this period","Monthly allowance","Remaining","Newsletter sends","Transactional sends","Daily email activity","Sending providers","Save sending policy","5,000","4,948"] {assert!(html.contains(label),"missing {label}");}
    let policy_url=format!("{path}/email-policy");
    let _=send(&state,"POST",&policy_url,Some(&cookie),Some("policy=continue")).await;
    assert_eq!(pro_db::email_usage::policy(&state.db,&tenant.id).await.unwrap(),Some(false));
    let _=send(&state,"POST",&policy_url,Some(&cookie),Some("policy=stop")).await;
    assert_eq!(pro_db::email_usage::policy(&state.db,&tenant.id).await.unwrap(),Some(true));
    let _=send(&state,"POST",&policy_url,Some(&cookie),Some("policy=inherit")).await;
    assert_eq!(pro_db::email_usage::policy(&state.db,&tenant.id).await.unwrap(),None);
    assert!(state.live().mail().auto_stop_at_limit);
    let _=send(&state,"POST","/owner/settings/email",Some(&cookie),Some("__present.mail.autoStopAtLimit=1")).await;
    assert!(!state.live().mail().auto_stop_at_limit);
    if let Some(dir)=std::env::var_os("VUUUT_EMAIL_PREVIEW_DIR") {
        let dir=std::path::PathBuf::from(dir);std::fs::create_dir_all(&dir).unwrap();std::fs::write(dir.join("site.html"),html).unwrap();
    }
}


// ---------------------------------------------------------------------------
// Domains
// ---------------------------------------------------------------------------

/// A second customer with a site, for the tests about whose domains are whose.
async fn someone_else(state: &pro_web::AppState) -> (pro_core::Account, pro_core::Tenant) {
    let hash = pro_db::accounts::hash_password("another-long-password").unwrap();
    let other = pro_db::accounts::create(&state.db, "other@example.com", "Someone Else", &hash)
        .await
        .unwrap();
    let tenant = seed_site(state, &other.id, "theirs").await;
    (other, tenant)
}

#[tokio::test]
async fn a_customer_sees_only_their_own_domains() {
    let (state, _dir) = platform().await;
    let (account, cookie) = as_customer(&state).await;
    seed_site(&state, &account.id, "adas-journal").await;
    let (_, theirs) = someone_else(&state).await;
    let their_domain =
        pro_db::domains::primary_for_tenant(&state.db, &theirs.id).await.unwrap().unwrap();

    let (status, list) = get(&state, "/dashboard/domains", Some(&cookie)).await;
    assert_eq!(status, StatusCode::OK);
    assert!(list.contains("adas-journal.localhost"), "their own built-in address");
    assert!(!list.contains("theirs.localhost"), "nobody else's");
    assert!(list.contains("Connect your own domain"), "the starter plan has room for one");

    // Somebody else's domain id is a 404, so ids cannot be probed.
    let (status, body) =
        get(&state, &format!("/dashboard/domains/{}", their_domain.id), Some(&cookie)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(!body.contains("theirs.localhost"));

    let (status, headers, _) = send(
        &state,
        "POST",
        &format!("/dashboard/domains/{}/dns/setup", their_domain.id),
        Some(&cookie),
        Some(""),
    ).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert!(headers[header::LOCATION].to_str().unwrap().contains("No%20such%20domain"));
}

#[tokio::test]
async fn a_domain_is_connected_managed_and_removed_from_its_own_page() {
    let (state, _dir) = platform().await;
    let (account, cookie) = as_customer(&state).await;
    let tenant = seed_site(&state, &account.id, "adas-journal").await;

    // Added from the Domains screen, which lands on the new domain's page.
    let (status, headers, _) = send(
        &state,
        "POST",
        "/dashboard/domains",
        Some(&cookie),
        Some(&format!("site={}&domain=Blog.Example.com", tenant.id)),
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let location = headers.get(header::LOCATION).unwrap().to_str().unwrap().to_string();
    assert!(location.starts_with("/dashboard/domains/"), "goes to the domain: {location}");

    let added = pro_db::domains::find_by_host(&state.db, "blog.example.com")
        .await
        .unwrap()
        .expect("stored, lowercased");
    let page = format!("/dashboard/domains/{}", added.id);
    let (status, body) = get(&state, &page, Some(&cookie)).await;
    assert_eq!(status, StatusCode::OK);
    assert_m3_shell(&body, "domain page");
    assert!(body.contains("Waiting for DNS"), "its state, in words");
    assert!(body.contains("CNAME"), "the record that routes it");
    assert!(body.contains(&added.verification_token), "and the ownership token");
    assert!(body.contains("_vuuut-pro-challenge.blog"));
    assert!(body.contains("Connect automatically"));
    assert!(body.contains(&format!(r#"action="{page}/dns/setup""#)));
    assert!(body.contains("Set up DNS manually"));
    assert!(body.contains("leave TTL at its default"));
    assert!(body.contains("Check now"));
    assert!(body.contains("Added"), "its history");
    assert!(!body.contains("Verification token"), "the raw record is the console's");
    // Its buttons come back to this page rather than the site's.
    assert!(body.contains("/check?back=domain"));

    // The plan's one custom domain is used, so the add form stops offering.
    let (_, list) = get(&state, "/dashboard/domains", Some(&cookie)).await;
    assert!(list.contains("blog.example.com"));
    assert!(list.contains("used every custom domain"));

    // Removed from its own page: back to the list, and gone.
    let (status, headers, _) = send(
        &state,
        "POST",
        &format!("/dashboard/sites/{}/domains/{}/remove?back=domain", tenant.id, added.id),
        Some(&cookie),
        Some(""),
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let location = headers.get(header::LOCATION).unwrap().to_str().unwrap();
    assert!(location.starts_with("/dashboard/domains?"), "back to the list: {location}");
    assert!(pro_db::domains::find_by_host(&state.db, "blog.example.com").await.unwrap().is_none());
}

/// A standalone site behind the platform is asked for on its one address too,
/// without reaching its server: nothing listens on this port.
#[tokio::test]
async fn the_www_of_a_passthrough_site_leads_to_the_site() {
    let (mut state, _dir) = platform().await;
    let config = Arc::make_mut(&mut state.config);
    config.passthrough = [("standalone.test".to_string(), 1), ("www.standalone.test".to_string(), 1), ("www.alone.test".to_string(), 1)].into();

    let to = sent_to(&state, "www.standalone.test").await.expect("www leads on");
    assert!(to.starts_with("http://standalone.test") && to.ends_with("/about/?a=1"), "{to}");
    assert_eq!(sent_to(&state, "standalone.test").await, None);
    assert_eq!(sent_to(&state, "www.alone.test").await, None);
}

/// Where the edge sends somebody who asks for `host`, if it does.
async fn sent_to(state: &pro_web::AppState, host: &str) -> Option<String> {
    let request = Request::builder().uri("/about/?a=1").header(header::HOST, host).body(Body::empty()).unwrap();
    let response = pro_web::entry(state.clone()).oneshot(request).await.unwrap();
    let headers = response.headers();
    let to = headers.get(header::LOCATION)?.to_str().unwrap().to_string();
    assert_eq!(headers[header::CACHE_CONTROL], "no-cache", "the choice can be changed");
    Some(to)
}

async fn on_site(state: &pro_web::AppState, host: &str) -> pro_core::Domain {
    pro_db::domains::find_by_host(&state.db, host).await.unwrap().unwrap_or_else(|| panic!("{host} is not connected"))
}

async fn goes_live(state: &pro_web::AppState, host: &str) {
    let d = on_site(state, host).await;
    pro_db::domains::set_status(&state.db, &d.id, pro_core::DomainStatus::Active, None).await.unwrap();
    pro_web::promote_first_custom_domain(state, &on_site(state, host).await).await;
    state.hosts.invalidate_all();
}

#[tokio::test]
async fn a_domain_is_used_with_or_without_www() {
    let (state, _dir) = platform().await;
    let (account, cookie) = as_customer(&state).await;
    let tenant = seed_site(&state, &account.id, "adas-journal").await;
    // What a site is told about its own address, as on a real server.
    let dir = state.config.tenant_dir(&tenant.id);
    std::fs::create_dir_all(&dir).unwrap();
    let settings = dir.join(format!("config.{}.json", state.config.tenants.env));
    std::fs::write(&settings, "{}").unwrap();
    let own_url = || serde_json::from_str::<serde_json::Value>(&std::fs::read_to_string(&settings).unwrap()).unwrap()["url"].clone();
    let (_, form) = get(&state, "/dashboard/domains", Some(&cookie)).await;
    assert!(form.contains(r#"name="www" value="1" checked"#));

    // Both are connected, on a plan with one domain.
    let add = format!("site={}&domain=example.com&www=1", tenant.id);
    send(&state, "POST", "/dashboard/domains", Some(&cookie), Some(&add)).await;
    let (bare, www) = (on_site(&state, "example.com").await, on_site(&state, "www.example.com").await);
    assert!(bare.takes_over && !www.takes_over, "the one that was typed is the main one");
    let page = format!("/dashboard/domains/{}", bare.id);
    let (_, body) = get(&state, &page, Some(&cookie)).await;
    assert!(body.contains("With or without www") && body.contains(&www.verification_token), "the records of both");

    // The other one is ready first, and holds the place.
    goes_live(&state, "www.example.com").await;
    assert_eq!(sent_to(&state, "adas-journal.localhost").await.unwrap(), "http://www.example.com:8080/about/?a=1");
    goes_live(&state, "example.com").await;
    assert_eq!(sent_to(&state, "www.example.com").await.unwrap(), "http://example.com:8080/about/?a=1");
    assert!(!on_site(&state, "www.example.com").await.is_primary);

    // Changed, from the site's own page and then from the domain's.
    let of_site = format!("/dashboard/sites/{}/domains", tenant.id);
    let (_, body) = get(&state, &of_site, Some(&cookie)).await;
    assert!(body.contains("With or without www") && body.contains("Leads to example.com"));
    let choose = format!("{of_site}/{}/www", bare.id);
    let (status, headers, body) = send(&state, "POST", &choose, Some(&cookie), Some("use=www")).await;
    assert_eq!(status, StatusCode::SEE_OTHER, "{body}");
    assert!(headers[header::LOCATION].to_str().unwrap().starts_with(&format!("{of_site}?ok=")));
    state.hosts.invalidate_all();
    assert_eq!(sent_to(&state, "example.com").await.unwrap(), "http://www.example.com:8080/about/?a=1");
    assert!(own_url().as_str().unwrap().starts_with("http://www.example.com"));
    let (_, headers, _) = send(&state, "POST", &format!("{choose}?back=domain"), Some(&cookie), Some("use=bare")).await;
    assert!(headers[header::LOCATION].to_str().unwrap().starts_with(&page));
    state.hosts.invalidate_all();
    assert_eq!(sent_to(&state, "www.example.com").await.unwrap(), "http://example.com:8080/about/?a=1");

    // Nobody else's to change.
    let (_, theirs) = someone_else(&state).await;
    let d = pro_db::domains::add(&state.db, &theirs.id, "example.org", pro_core::DomainKind::Custom, false).await.unwrap();
    for site in [&theirs.id, &tenant.id] {
        send(&state, "POST", &format!("/dashboard/sites/{site}/domains/{}/www", d.id), Some(&cookie), Some("use=www")).await;
    }
    assert!(pro_db::domains::find_by_host(&state.db, "www.example.org").await.unwrap().is_none());
    let console = format!("/owner/domains/{}/www", bare.id);
    let support = as_operator(&state, StaffRole::Support).await;
    send(&state, "POST", &console, Some(&support), Some("use=www")).await;
    assert!(on_site(&state, "example.com").await.is_primary);
    // The operator's side has it too.
    let owner = support;
    sqlx::query("UPDATE staff SET role = 'admin'").execute(&state.db).await.unwrap();
    for path in [format!("/owner/domains/{}", bare.id), format!("/owner/sites/{}/domains", tenant.id)] {
        assert!(get(&state, &path, Some(&owner)).await.1.contains("With or without www"), "{path}");
    }
    send(&state, "POST", &console, Some(&owner), Some("use=www")).await;
    assert!(on_site(&state, "www.example.com").await.is_primary);
}

/// A domain that was connected alone gets its other address from the setting,
/// and visitors are not sent to it before it works.
#[tokio::test]
async fn choosing_www_connects_it_and_waits_for_its_dns() {
    let (state, _dir) = platform().await;
    let (account, cookie) = as_customer(&state).await;
    let tenant = seed_site(&state, &account.id, "adas-journal").await;
    let add = format!("site={}&domain=example.com", tenant.id);
    send(&state, "POST", "/dashboard/domains", Some(&cookie), Some(&add)).await;
    assert!(pro_db::domains::find_by_host(&state.db, "www.example.com").await.unwrap().is_none(), "not asked for");
    goes_live(&state, "example.com").await;

    let bare = on_site(&state, "example.com").await;
    let choose = format!("/dashboard/sites/{}/domains/{}/www", tenant.id, bare.id);
    send(&state, "POST", &choose, Some(&cookie), Some("use=www")).await;
    assert!(on_site(&state, "example.com").await.is_primary && on_site(&state, "www.example.com").await.takes_over);
    assert_eq!(sent_to(&state, "adas-journal.localhost").await.unwrap(), "http://example.com:8080/about/?a=1");
    goes_live(&state, "www.example.com").await;
    assert_eq!(sent_to(&state, "example.com").await.unwrap(), "http://www.example.com:8080/about/?a=1");

    // Another domain is one more, and the plan has one.
    let add = format!("site={}&domain=other.com&www=1", tenant.id);
    send(&state, "POST", "/dashboard/domains", Some(&cookie), Some(&add)).await;
    assert!(pro_db::domains::find_by_host(&state.db, "other.com").await.unwrap().is_none());
}

#[tokio::test]
async fn domain_connect_return_requires_a_fresh_token_and_still_checks_dns() {
    let (state, _dir) = platform().await;
    let (account, cookie) = as_customer(&state).await;
    let tenant = seed_site(&state, &account.id, "adas-journal").await;
    let domain = pro_db::domains::add(
        &state.db,
        &tenant.id,
        "blog.example.invalid",
        pro_core::DomainKind::Custom,
        false,
    )
    .await
    .unwrap();
    let page = format!("/dashboard/domains/{}", domain.id);
    let setup_page = format!("{page}/dns/setup");
    let (status, manual) = get(&state, &setup_page, Some(&cookie)).await;
    assert_eq!(status, StatusCode::OK);
    assert!(manual.contains("Set up DNS manually"));
    assert!(manual.contains("find the DNS provider"));

    let (_, _, manual) = send(
        &state,
        "POST",
        &setup_page,
        Some(&cookie),
        Some(""),
    )
    .await;
    assert!(manual.contains("Set up DNS manually"));
    assert!(manual.contains("find the DNS provider"));

    let token = pro_db::tokens::issue(
        &state.db,
        pro_db::tokens::DOMAIN_CONNECT,
        "account",
        &account.id,
        serde_json::json!({ "domain_id": domain.id }),
    )
    .await
    .unwrap();
    let callback = format!("{page}/dns/finish/{token}");
    let (status, headers, _) = send(&state, "GET", &callback, Some(&cookie), None).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert!(headers[header::LOCATION]
        .to_str()
        .unwrap()
        .contains("DNS%20is%20being%20verified"));
    let checked = pro_db::domains::get(&state.db, &domain.id).await.unwrap();
    assert_ne!(checked.status, pro_core::DomainStatus::Active);
    assert!(checked.last_checked_at.is_some());

    let (status, headers, _) = send(&state, "GET", &callback, Some(&cookie), None).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert!(headers[header::LOCATION]
        .to_str()
        .unwrap()
        .contains("expired%20or%20already%20been%20used"));
}

#[tokio::test]
async fn the_back_parameter_is_not_an_open_redirect() {
    let (state, _dir) = platform().await;
    let (account, cookie) = as_customer(&state).await;
    let tenant = seed_site(&state, &account.id, "adas-journal").await;
    let builtin = pro_db::domains::primary_for_tenant(&state.db, &tenant.id).await.unwrap().unwrap();

    let (status, headers, _) = send(
        &state,
        "POST",
        &format!(
            "/dashboard/sites/{}/domains/{}/check?back=https://evil.example",
            tenant.id, builtin.id
        ),
        Some(&cookie),
        Some(""),
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let location = headers.get(header::LOCATION).unwrap().to_str().unwrap();
    assert!(location.starts_with(&format!("/dashboard/sites/{}", tenant.id)), "{location}");
}

#[tokio::test]
async fn the_console_lists_every_domain_and_filters_them() {
    let (state, _dir) = platform().await;
    let cookie = as_operator(&state, StaffRole::Owner).await;
    let (account, _) = as_customer(&state).await;
    let mine = seed_site(&state, &account.id, "adas-journal").await;
    someone_else(&state).await;
    pro_db::domains::add(&state.db, &mine.id, "blog.example.com", pro_core::DomainKind::Custom, false)
        .await
        .unwrap();

    let (status, all) = get(&state, "/owner/domains", Some(&cookie)).await;
    assert_eq!(status, StatusCode::OK);
    for host in ["adas-journal.localhost", "theirs.localhost", "blog.example.com"] {
        assert!(all.contains(host), "every domain on the platform: {host}");
    }
    assert!(all.contains("owner@example.com") && all.contains("other@example.com"), "and whose");

    let (_, pending) = get(&state, "/owner/domains?status=pending", Some(&cookie)).await;
    assert!(pending.contains("blog.example.com"));
    assert!(!pending.contains("theirs.localhost"), "built-in addresses are never pending");

    let (_, found) = get(&state, "/owner/domains?q=other%40example", Some(&cookie)).await;
    assert!(found.contains("theirs.localhost"), "searchable by owner");
    assert!(!found.contains("blog.example.com"));
}

#[tokio::test]
async fn console_domain_controls_follow_the_staff_role() {
    let (state, _dir) = platform().await;
    let hash = pro_db::accounts::hash_password("a-long-enough-password").unwrap();
    let account = pro_db::accounts::create(&state.db, "cust@example.com", "A Customer", &hash)
        .await
        .unwrap();
    let tenant = seed_site(&state, &account.id, "somebodys-site").await;
    let custom =
        pro_db::domains::add(&state.db, &tenant.id, "blog.example.com", pro_core::DomainKind::Custom, false)
            .await
            .unwrap();
    let page = format!("/owner/domains/{}", custom.id);

    let support = as_operator(&state, StaffRole::Support).await;
    let (status, body) = get(&state, &page, Some(&support)).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("Verification token"), "the raw record, for debugging");
    assert!(body.contains("cust@example.com"), "and its owner");
    assert!(body.contains("Check now"), "support may re-check DNS");
    assert!(!body.contains(r#"/remove""#), "but not remove a customer's domain");

    // And the route refuses regardless of what the page showed.
    let (status, _, _) =
        send(&state, "POST", &format!("{page}/remove"), Some(&support), Some("")).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert!(pro_db::domains::find_by_host(&state.db, "blog.example.com").await.unwrap().is_some());
}

#[tokio::test]
async fn an_admin_removes_a_domain_from_the_console() {
    let (state, _dir) = platform().await;
    let hash = pro_db::accounts::hash_password("a-long-enough-password").unwrap();
    let account = pro_db::accounts::create(&state.db, "cust@example.com", "A Customer", &hash)
        .await
        .unwrap();
    let tenant = seed_site(&state, &account.id, "somebodys-site").await;
    let custom =
        pro_db::domains::add(&state.db, &tenant.id, "blog.example.com", pro_core::DomainKind::Custom, false)
            .await
            .unwrap();
    let admin = as_operator(&state, StaffRole::Admin).await;

    let (status, body) = get(&state, &format!("/owner/domains/{}", custom.id), Some(&admin)).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains(&format!("/owner/domains/{}/remove", custom.id)));

    let (status, headers, _) = send(
        &state,
        "POST",
        &format!("/owner/domains/{}/remove", custom.id),
        Some(&admin),
        Some(""),
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert!(headers.get(header::LOCATION).unwrap().to_str().unwrap().starts_with("/owner/domains?"));
    assert!(pro_db::domains::find_by_host(&state.db, "blog.example.com").await.unwrap().is_none());

    // Recorded against the operator, so the customer's history says who.
    let events = pro_db::audit::list(&state.db, Some(&tenant.id), None, 10, 0).await.unwrap();
    assert!(events.iter().any(|e| e.action == "domain.removed" && e.actor.starts_with("staff:")));
}

/// The console's Updates screen: only an owner reaches it, Update now hands
/// the root script a request (with the token), a second click while one runs
/// is refused, and a finished build is rolled out and recorded.
#[tokio::test]
async fn an_owner_updates_vuuut_from_the_console() {
    let (state, _dir) = platform().await;
    let updates = state.config.data_dir().join("updates");

    let admin = as_operator(&state, StaffRole::Admin).await;
    let (status, _, _) = send(&state, "GET", "/owner/updates", Some(&admin), None).await;
    assert_ne!(status, StatusCode::OK, "an administrator does not reach the updater");
    let (_, headers, _) = send(&state, "POST", "/owner/updates/run", Some(&admin), Some("")).await;
    assert!(!updates.join("request.json").exists(), "nor can an administrator start one: {headers:?}");

    pro_db::staff::create(&state.db, "boss@example.com", "Ada", "another-very-long-password", StaffRole::Owner).await.unwrap();
    let (_, headers, _) = send(&state, "POST", "/owner/signin", None, Some("email=boss@example.com&password=another-very-long-password")).await;
    let owner = session_from(&headers);

    let (status, page) = get(&state, "/owner/updates", Some(&owner)).await;
    assert_eq!(status, StatusCode::OK);
    assert!(page.contains("Build here") && page.contains("The build in pro.json"), "{page}");
    assert!(page.contains("anisulkibria/rust-ghost"), "the default repository is shown");

    let (status, headers, _) = send(&state, "POST", "/owner/updates/run", Some(&owner), Some("")).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert!(headers[header::LOCATION].to_str().unwrap().contains("build%20has%20started"), "{headers:?}");
    let request: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(updates.join("request.json")).unwrap()).unwrap();
    assert_eq!(request["repository"], "anisulkibria/rust-ghost");
    assert_eq!(request["branch"], "main");
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(std::fs::metadata(updates.join("request.json")).unwrap().permissions().mode() & 0o777, 0o600, "it can carry a token");
    let st = pro_web::updates::status(&state);
    assert_eq!(st.state, "requested");
    assert_eq!(st.requested_by, "boss@example.com");

    // A second click while that one runs changes nothing.
    std::fs::remove_file(updates.join("request.json")).unwrap();
    let (_, headers, _) = send(&state, "POST", "/owner/updates/run", Some(&owner), Some("")).await;
    assert!(headers[header::LOCATION].to_str().unwrap().contains("already%20running"), "{headers:?}");
    assert!(!updates.join("request.json").exists());
    let (_, page) = get(&state, "/owner/updates", Some(&owner)).await;
    assert!(page.contains(r#"http-equiv="refresh""#) && !page.contains("Build here"), "a running build refreshes the page and holds the button");

    // The script reports a finished build, which is then kept.
    let mut built = st.clone();
    built.state = "built".into();
    built.commit = "0123456789abcdef0123456789abcdef01234567".into();
    std::fs::write(updates.join("status.json"), serde_json::to_string(&built).unwrap()).unwrap();
    std::fs::create_dir_all(updates.join("incoming")).unwrap();
    std::fs::write(updates.join("incoming/vuuut"), "#!/bin/sh\necho vuuut 9.1.0\n").unwrap();
    std::fs::write(updates.join("incoming/notes.txt"), "Faster <pages>\n").unwrap();
    pro_web::updates::tick(&state).await.unwrap();
    let done = pro_web::updates::status(&state);
    assert_eq!(done.state, "done", "{}", done.message);
    assert!(!done.finished_at.is_empty());
    assert_eq!(pro_web::updates::installed(&state).commit, built.commit);
    let (_, page) = get(&state, "/owner/updates", Some(&owner)).await;
    assert!(page.contains("9.1.0 (0123456)") && page.contains("Faster &lt;pages&gt;") && page.contains("Build here") && !page.contains(r#"http-equiv="refresh""#), "{page}");

    // A request the root service never picks up is reported, not left spinning.
    let mut stale = done.clone();
    stale.state = "requested".into();
    stale.updated_at = "2020-01-01T00:00:00Z".into();
    std::fs::write(updates.join("status.json"), serde_json::to_string(&stale).unwrap()).unwrap();
    std::fs::write(updates.join("request.json"), "{}").unwrap();
    pro_web::updates::tick(&state).await.unwrap();
    let failed = pro_web::updates::status(&state);
    assert_eq!(failed.state, "failed");
    assert!(failed.message.contains("vuuut-update.path"), "{}", failed.message);
    assert!(!updates.join("request.json").exists(), "the stale request is withdrawn");
}

/// DNS providers: the page shows what is connected, a stored token is never
/// echoed, another account cannot see it, and it can be disconnected.
#[tokio::test]
async fn dns_providers_show_what_is_connected_and_can_be_disconnected() {
    let (state, _dir) = platform().await;
    let (account, cookie) = as_customer(&state).await;

    let (status, body) = get(&state, "/dashboard/dns-providers", Some(&cookie)).await;
    assert_eq!(status, StatusCode::OK);
    assert_m3_shell(&body, "/dashboard/dns-providers");
    for name in ["Cloudflare", "GoDaddy", "Namecheap", "HostGator", "Hostinger", "DigitalOcean", "Porkbun", "Gandi", "IONOS", "Name.com", "Hetzner"] {
        assert!(body.contains(name), "{name} is offered");
    }
    // A two-field provider renders both of its inputs, with ids unique on the page.
    assert!(body.contains(r#"id="new-godaddy-key""#) && body.contains(r#"id="new-godaddy-secret""#));
    // A GoDaddy form missing its secret is refused before any request.
    let (_, headers, _) = send(&state, "POST", "/dashboard/dns-providers", Some(&cookie), Some("provider=godaddy&key=abc")).await;
    assert!(headers[header::LOCATION].to_str().unwrap().contains("GoDaddy"));
    // A HostGator server outside HostGator is refused (no requests to arbitrary hosts).
    let (_, headers, _) = send(&state, "POST", "/dashboard/dns-providers", Some(&cookie),
        Some("provider=hostgator&host=127.0.0.1&user=u&token=t")).await;
    assert!(headers[header::LOCATION].to_str().unwrap().contains("HostGator"));
    assert_eq!(body.matches("Not connected").count() >= 2, true, "both start disconnected");

    let (_, domains) = get(&state, "/dashboard/domains", Some(&cookie)).await;
    assert!(domains.contains("Connect a provider"), "the Domains page points at the setting");

    // A malformed token is refused before any request leaves the machine.
    let (status, headers, _) = send(
        &state, "POST", "/dashboard/dns-providers", Some(&cookie),
        Some("provider=cloudflare&token=has+space"),
    ).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert!(headers[header::LOCATION].to_str().unwrap().contains("exactly"));
    assert!(pro_db::dns_providers::list_for_account(&state.db, &account.id).await.unwrap().is_empty());

    // Store a connection the way `connect` does, without calling Cloudflare.
    let boxed = pro_core::secret_box::SecretBox::load_or_create(&state.config.data_dir()).unwrap();
    let sealed = boxed.seal("cf-secret-token-9876", &format!("dns-provider:{}:cloudflare", account.id)).unwrap();
    pro_db::dns_providers::save(&state.db, &account.id, "cloudflare", &sealed, "…9876", &["example.com".into()])
        .await
        .unwrap();

    let (_, body) = get(&state, "/dashboard/dns-providers", Some(&cookie)).await;
    assert!(body.contains("Cloudflare connected") && body.contains("…9876") && body.contains("example.com"));
    assert!(!body.contains("cf-secret-token-9876"), "the token is never shown");
    let (_, domains) = get(&state, "/dashboard/domains", Some(&cookie)).await;
    assert!(domains.contains("Connected:") && domains.contains("Cloudflare"));

    // A different customer sees nothing of it, and cannot remove it.
    let other = pro_db::accounts::create(&state.db, "other@example.com", "Other", "$argon2id$x").await.unwrap();
    assert!(pro_db::dns_providers::list_for_account(&state.db, &other.id).await.unwrap().is_empty());

    let (status, _, _) = send(&state, "POST", "/dashboard/dns-providers/cloudflare/remove", Some(&cookie), Some("")).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert!(pro_db::dns_providers::get(&state.db, &account.id, "cloudflare").await.unwrap().is_none());
}

// ---------------------------------------------------------------------------
// The owner's own sites
// ---------------------------------------------------------------------------

/// An own site as the form makes it, but already up.
async fn seed_own(state: &pro_web::AppState, slug: &str, purpose: pro_core::Purpose) -> pro_core::Tenant {
    let house = pro_db::accounts::house(&state.db).await.unwrap();
    let tenant = seed_site(state, &house.id, slug).await;
    pro_db::tenants::make_own(&state.db, &tenant.id, pro_db::tenants::Own {
        purpose, theme: "wayletter", always_on: false, noindex: false, labels: "", setup: "",
    })
    .await
    .unwrap();
    pro_db::tenants::get(&state.db, &tenant.id).await.unwrap()
}

fn flash(headers: &axum::http::HeaderMap) -> String {
    headers[header::LOCATION].to_str().unwrap().to_string()
}

/// Vuuut Explore reads which sites are here: every one that is up, the
/// owner's own and the demos too, and nothing about whose they are.
#[tokio::test]
async fn explore_is_told_of_every_site_and_of_nothing_private() {
    let (mut state, _dir) = platform().await;
    let hash = pro_db::accounts::hash_password("a-long-enough-password").unwrap();
    let account = pro_db::accounts::create(&state.db, "cust@example.com", "A Customer", &hash).await.unwrap();
    let theirs = seed_site(&state, &account.id, "theirs").await;
    seed_own(&state, "studio", pro_core::Purpose::Website).await;
    seed_own(&state, "wayletter-demo", pro_core::Purpose::Demo).await;
    let closed = seed_site(&state, &account.id, "closed").await;
    pro_db::tenants::set_status(&state.db, &closed.id, pro_core::TenantStatus::Suspended).await.unwrap();
    let copy = seed_site(&state, &account.id, "copy").await;
    sqlx::query("UPDATE tenants SET staging_of = ? WHERE id = ?").bind(&theirs.id).bind(&copy.id).execute(&state.db).await.unwrap();

    async fn ask(state: &pro_web::AppState, key: Option<&str>) -> (StatusCode, String) {
        let mut request = Request::builder().uri("/api/platform/explore").header(header::HOST, HOST);
        if let Some(k) = key {
            request = request.header(header::AUTHORIZATION, format!("Bearer {k}"));
        }
        let response = pro_web::entry(state.clone()).oneshot(request.body(Body::empty()).unwrap()).await.unwrap();
        let status = response.status();
        (status, String::from_utf8(axum::body::to_bytes(response.into_body(), 1 << 20).await.unwrap().to_vec()).unwrap())
    }
    // Without a key in the settings there is no list, whatever is sent.
    assert_eq!(ask(&state, Some("")).await.0, StatusCode::NOT_FOUND);
    Arc::make_mut(&mut state.config).explore.key = "explore-key".into();
    assert_eq!(ask(&state, None).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(ask(&state, Some("explore-kez")).await.0, StatusCode::UNAUTHORIZED);

    let (status, body) = ask(&state, Some("explore-key")).await;
    assert_eq!(status, StatusCode::OK);
    let list: serde_json::Value = serde_json::from_str(&body).unwrap();
    let mut seen: Vec<(String, String)> = list["sites"].as_array().unwrap().iter()
        .map(|s| (s["url"].as_str().unwrap().to_string(), s["kind"].as_str().unwrap().to_string())).collect();
    seen.sort();
    let want = [("studio", "website"), ("theirs", "website"), ("wayletter-demo", "demo")];
    assert_eq!(seen, want.map(|(slug, kind)| (format!("http://{slug}.localhost:8080/"), kind.to_string())));
    assert!(!body.contains("cust@example.com") && !body.contains(&account.id) && !body.contains("plan"), "{body}");
}

#[tokio::test]
async fn every_page_about_an_own_site_renders() {
    let (state, _dir) = platform().await;
    let cookie = as_operator(&state, StaffRole::Admin).await;
    let (status, empty) = get(&state, "/owner/mine", Some(&cookie)).await;
    assert_eq!(status, StatusCode::OK);
    assert!(empty.contains("No sites of your own yet"));

    let own = seed_own(&state, "studio", pro_core::Purpose::Website).await;
    let demo = seed_own(&state, "wayletter-demo", pro_core::Purpose::Demo).await;
    let hash = pro_db::accounts::hash_password("a-long-enough-password").unwrap();
    let account = pro_db::accounts::create(&state.db, "cust@example.com", "A Customer", &hash).await.unwrap();
    let theirs = seed_site(&state, &account.id, "theirs").await;

    for path in ["/owner/mine", "/owner/mine?purpose=demo", "/owner/mine/new", "/owner/mine/new?purpose=demo", "/owner/themes"] {
        let (status, body) = get(&state, path, Some(&cookie)).await;
        assert_eq!(status, StatusCode::OK, "{path}");
        assert_m3_shell(&body, path);
    }
    for id in [&own.id, &demo.id, &theirs.id] {
        for part in ["", "/domains", "/backups", "/email", "/settings", "/activity"] {
            let path = format!("/owner/sites/{id}{part}");
            let (status, body) = get(&state, &path, Some(&cookie)).await;
            assert_eq!(status, StatusCode::OK, "{path}");
            assert_m3_shell(&body, &path);
        }
    }

    // Each kind of site is in its own list, and the house account in none.
    let (_, mine) = get(&state, "/owner/mine", Some(&cookie)).await;
    assert!(mine.contains("studio.localhost") && !mine.contains("theirs.localhost"));
    let (_, customers) = get(&state, "/owner/sites", Some(&cookie)).await;
    assert!(customers.contains("theirs.localhost") && !customers.contains("studio.localhost"));
    let (_, people) = get(&state, "/owner/customers", Some(&cookie)).await;
    assert!(people.contains("cust@example.com") && !people.contains("own-sites@"));

    // Only a demo has a clean copy, and only a customer's site can be billed.
    let (_, page) = get(&state, &format!("/owner/sites/{}", demo.id), Some(&cookie)).await;
    assert!(page.contains("Reset now"));
    let (_, page) = get(&state, &format!("/owner/sites/{}", own.id), Some(&cookie)).await;
    assert!(!page.contains("Reset now") && page.contains(&format!("/owner/sites/{}/open", own.id)));
    let (_, page) = get(&state, &format!("/owner/sites/{}/settings", own.id), Some(&cookie)).await;
    assert!(page.contains("Give this site to a customer") && !page.contains("Apply plan"));
}

/// "Every site in this list" is the list that was on the page: with a filter
/// on, the sites it hides are left alone.
#[tokio::test]
async fn an_action_on_a_whole_list_stays_inside_that_list() {
    let (state, _dir) = platform().await;
    let cookie = as_operator(&state, StaffRole::Admin).await;
    let site = seed_own(&state, "studio", pro_core::Purpose::Website).await;
    let demo = seed_own(&state, "wayletter-demo", pro_core::Purpose::Demo).await;
    let hash = pro_db::accounts::hash_password("a-long-enough-password").unwrap();
    let account = pro_db::accounts::create(&state.db, "cust@example.com", "A Customer", &hash).await.unwrap();
    let theirs = seed_site(&state, &account.id, "theirs").await;
    let status = async |id: &str| pro_db::tenants::get(&state.db, id).await.unwrap().status;

    let (_, page) = get(&state, "/owner/mine?purpose=demo", Some(&cookie)).await;
    let listed: Vec<&str> = page.split(r#"name="listed" value=""#).skip(1).map(|s| s.split('"').next().unwrap()).collect();
    assert_eq!(listed, [demo.id.as_str()]);

    // Deleting asks to be confirmed first.
    let form = format!("back=/owner/mine&which=all&what=delete&listed={}", demo.id);
    let (_, headers, _) = send(&state, "POST", "/owner/bulk", Some(&cookie), Some(&form)).await;
    assert!(flash(&headers).contains("err="), "{}", flash(&headers));
    assert_eq!(status(&demo.id).await, pro_core::TenantStatus::Active);

    // A customer's site cannot be slipped in, nor deleted from its own list.
    let form = format!("{form}&listed={}&sure=1", theirs.id);
    send(&state, "POST", "/owner/bulk", Some(&cookie), Some(&form)).await;
    assert_eq!(status(&demo.id).await, pro_core::TenantStatus::PendingDeletion);
    assert_eq!(status(&site.id).await, pro_core::TenantStatus::Active, "it was not in the list");
    assert_eq!(status(&theirs.id).await, pro_core::TenantStatus::Active);
    let form = format!("back=/owner/sites&which=all&what=delete&sure=1&listed={}", theirs.id);
    send(&state, "POST", "/owner/bulk", Some(&cookie), Some(&form)).await;
    assert_eq!(status(&theirs.id).await, pro_core::TenantStatus::Active);

    // A demo goes at once, and its names are free for the next one.
    let job = pro_db::jobs::claim(&state.db, pro_db::jobs::Lane::Work).await.unwrap();
    assert!(job.is_some_and(|j| j.kind == "delete_tenant"));

    // Labels are added once each.
    for _ in 0..2 {
        let form = format!("back=/owner/mine&which=ticked&what=label&label=Clients&site={}", site.id);
        send(&state, "POST", "/owner/bulk", Some(&cookie), Some(&form)).await;
    }
    assert_eq!(pro_db::tenants::get(&state.db, &site.id).await.unwrap().labels, "Clients");
}

/// Support signs in to a customer's site only while the customer says so, and
/// opening an admin cannot be started from another website.
#[tokio::test]
async fn support_needs_the_customers_permission_to_sign_in() {
    let (state, _dir) = platform().await;
    let (account, customer) = as_customer(&state).await;
    let tenant = seed_site(&state, &account.id, "fresh").await;
    let operator = as_operator(&state, StaffRole::Owner).await;
    let open = format!("/owner/sites/{}/open", tenant.id);
    let refused = "has+not+allowed";

    let (_, headers, _) = send(&state, "GET", &open, Some(&operator), None).await;
    assert!(flash(&headers).replace("%20", "+").contains(refused), "{}", flash(&headers));

    let toggle = format!("/dashboard/sites/{}/support", tenant.id);
    send(&state, "POST", &toggle, Some(&customer), Some("allow=yes")).await;
    assert!(pro_db::tenants::get(&state.db, &tenant.id).await.unwrap().allows_support());
    // Let in now; there is no real site behind this one, so it goes no further.
    let (_, headers, body) = send(&state, "GET", &open, Some(&operator), None).await;
    let said = headers.get(header::LOCATION).map(|v| v.to_str().unwrap().to_string()).unwrap_or(body);
    assert!(!said.replace("%20", "+").contains(refused));

    send(&state, "POST", &toggle, Some(&customer), Some("allow=no")).await;
    assert!(!pro_db::tenants::get(&state.db, &tenant.id).await.unwrap().allows_support());

    let request = Request::builder()
        .uri(format!("/dashboard/sites/{}/open", tenant.id))
        .header(header::HOST, HOST)
        .header(header::COOKIE, &customer)
        .header("sec-fetch-site", "cross-site")
        .body(Body::empty())
        .unwrap();
    let response = pro_web::entry(state.clone()).oneshot(request).await.unwrap();
    assert!(flash(response.headers()).starts_with(&format!("/dashboard/sites/{}?", tenant.id)));
}

/// An operator without the rights cannot create, hand over, reset or delete.
#[tokio::test]
async fn own_sites_are_for_admins_and_same_site_forms_only() {
    let (state, _dir) = platform().await;
    let cookie = as_operator(&state, StaffRole::Support).await;
    let demo = seed_own(&state, "wayletter-demo", pro_core::Purpose::Demo).await;
    for action in ["reset", "rebuild", "delete", "options", "hand-over"] {
        let path = format!("/owner/sites/{}/{action}", demo.id);
        send(&state, "POST", &path, Some(&cookie), Some("to=customer&name=x")).await;
    }
    send(&state, "POST", "/owner/mine/new", Some(&cookie), Some("title=X&slug=x&purpose=test&theme=wayletter&content=empty")).await;
    let after = pro_db::tenants::get(&state.db, &demo.id).await.unwrap();
    assert_eq!((after.status, after.name.as_str()), (pro_core::TenantStatus::Active, "Ada's Journal"));
    assert_eq!(pro_db::tenants::list(&state.db, None, None, 10, 0).await.unwrap().len(), 1);
    let jobs: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM jobs").fetch_one(&state.db).await.unwrap();
    assert_eq!(jobs, 0, "nothing was queued");
}

/// A mistake in the form must not cost what was typed, nor put the content
/// back on the theme's demo: the next press would make another site than the
/// one that was asked for.
#[tokio::test]
async fn the_new_site_form_comes_back_as_it_was_sent() {
    let (state, _dir) = platform().await;
    let cookie = as_operator(&state, StaffRole::Admin).await;
    let (_, fresh) = get(&state, "/owner/mine/new", Some(&cookie)).await;
    assert!(fresh.contains(r#"name="content" value="demo" checked"#));
    // A field inside the choice's own label would be named by both.
    assert!(fresh.contains(r#"name="content" value="bring"><span><b>A website from somewhere else</b>"#) && fresh.contains(r#"</label><div class="under">"#));

    let sent = "purpose=test&title=Old+%26+New&slug=old-blog&content=bring&source=wordpress&source_url=my+blog&source_user=ada\
                &source_key=&images=1&sample=booking&sample=events&owner_name=Ada&owner_email=ada@example.com&owner_password=not-to-be-shown&noindex=1";
    let (status, headers, _) = send(&state, "POST", "/owner/mine/new", Some(&cookie), Some(&sent.replace("source_key=", "source_key=&x=y"))).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let to = headers.get(header::LOCATION).unwrap().to_str().unwrap().to_string();
    assert!(!to.contains("not-to-be-shown") && !to.contains("source_key"), "{to}");
    let (_, page) = get(&state, &to, Some(&cookie)).await;
    for kept in [
        "Write the address of the site to bring across",
        r#"name="purpose" value="test" checked"#,
        r#"value="Old &amp; New""#,
        r#"value="old-blog""#,
        r#"name="content" value="bring" checked"#,
        r#"<option value="wordpress" selected>"#,
        r#"value="my blog""#,
        r#"name="source_user" value="ada""#,
        r#"name="images" value="1" checked"#,
        r#"value="ada@example.com""#,
        r#"name="sample" value="booking" checked"#,
        r#"name="sample" value="events" checked"#,
    ] {
        assert!(page.contains(kept), "{kept}");
    }
    assert!(page.contains(r#"name="members" value="1">"#), "a tick that was taken away stays away");
    assert!(!page.contains(r#"name="content" value="demo" checked"#));
}

/// A demo that becomes a customer's stops being one in every way: search
/// engines may have it, and the theme gets its demo address back.
#[tokio::test]
async fn a_demo_that_is_handed_over_leaves_the_shop_window() {
    let (state, _dir) = platform().await;
    let cookie = as_operator(&state, StaffRole::Admin).await;
    send(&state, "POST", "/owner/settings/demos", Some(&cookie), Some("demo.zone=demo.localhost")).await;
    assert_eq!(state.live().demo_zone().as_deref(), Some("demo.localhost"));
    let demo = seed_own(&state, "bellhop-demo", pro_core::Purpose::Demo).await;
    let shown = pro_db::domains::primary_for_tenant(&state.db, &demo.id).await.unwrap().unwrap();
    pro_db::domains::move_built_in(&state.db, &shown.id, "bellhop.demo.localhost").await.unwrap();
    pro_db::tenants::set_options(&state.db, &demo.id, false, true, "").await.unwrap();
    let demo = pro_db::tenants::get(&state.db, &demo.id).await.unwrap();
    let dir = state.config.tenant_dir(&demo.id);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("config.production.json"), r#"{"url":"http://bellhop.demo.localhost","hostSettings":{"demo":{"email":"a@b.c","password":"x"}}}"#).unwrap();

    pro_web::access::to_customer(&state, &demo, "kim@example.com", "Kim", "starter", "free", "").await.unwrap();

    let site = pro_db::tenants::get(&state.db, &demo.id).await.unwrap();
    assert!(!site.noindex && !site.is_demo() && !site.is_own());
    let account = pro_db::accounts::find_by_email(&state.db, "kim@example.com").await.unwrap().unwrap();
    let hash = pro_db::accounts::hash_password("kims-long-password").unwrap();
    pro_db::accounts::set_password(&state.db, &account.id, &hash).await.unwrap();
    let (_, headers, _) = send(&state, "POST", "/dashboard/signin", None, Some("email=kim@example.com&password=kims-long-password")).await;
    let kim = session_from(&headers);
    for path in [format!("/dashboard/sites/{}", site.id), "/dashboard/billing".into()] {
        let (_, body) = get(&state, &path, Some(&kim)).await;
        assert!(body.contains("Free of charge") && !body.contains("no subscription"), "{path}");
    }
    let host = pro_db::domains::primary_for_tenant(&state.db, &demo.id).await.unwrap().unwrap().domain;
    assert_eq!(host, "bellhop-demo.localhost");
    assert!(pro_db::domains::find_by_host(&state.db, "bellhop.demo.localhost").await.unwrap().is_none());
    let config = std::fs::read_to_string(dir.join("config.production.json")).unwrap();
    assert!(config.contains("http://bellhop-demo.localhost:8080") && !config.contains("a@b.c"), "{config}");
    // The next demo of the theme takes the next free name.
    assert_eq!(pro_web::own::free_slug(&state, "bellhop-demo").await.unwrap(), "bellhop-demo-2");
}

/// The names of the owner's own sites can be used again once they are gone.
/// A customer's never are.
#[tokio::test]
async fn a_deleted_own_site_gives_its_names_back() {
    let (state, _dir) = platform().await;
    let site = seed_own(&state, "studio", pro_core::Purpose::Website).await;
    pro_db::tenants::release_names(&state.db, &site.id).await.unwrap();
    assert_eq!(pro_db::tenants::get(&state.db, &site.id).await.unwrap().slug, "studio", "it is still there");
    pro_db::tenants::mark_deleted(&state.db, &site.id).await.unwrap();
    pro_db::tenants::release_names(&state.db, &site.id).await.unwrap();
    assert!(pro_db::tenants::find_by_slug(&state.db, "studio").await.unwrap().is_none());
    assert!(pro_db::domains::find_by_host(&state.db, "studio.localhost").await.unwrap().is_none());
    seed_own(&state, "studio", pro_core::Purpose::Website).await;
}

// ---------------------------------------------------------------------------
// Resources, usage and the subscriber's page
// ---------------------------------------------------------------------------

/// Two days of a site at work, up to now, and of the server under it.
async fn seed_use(state: &pro_web::AppState, tenant: &pro_core::Tenant) {
    use pro_db::metrics::{Server, Site};
    for hours in [47, 30, 5, 1] {
        let at = chrono::Utc::now() - chrono::Duration::hours(hours);
        let site = Site {
            requests: 1200, pages: 340, bytes_out: 7 << 20, bytes_in: 1 << 20, errors: 3, refused: 9, answer_ms: 24_000, slowest_ms: 1900,
            up_secs: 600, cpu_ms: 42_000, memory_secs: 600 * (64 << 20), memory_peak: 80 << 20, wakes: 1, wake_ms: 300, ..Default::default()
        };
        let server = Server {
            readings: 4, cpu_sum: 4 * 1234, cpu_peak: 5000, memory_sum: 4 * (3 << 30), memory_peak: 3 << 30, memory_total: 8 << 30,
            disk_used: 40 << 30, disk_total: 100 << 30, net_in: 1 << 20, net_out: 9 << 20, running_sum: 8, running_peak: 3, ..Default::default()
        };
        pro_db::metrics::record(&state.db, at, &[(tenant.id.clone(), site)], Some(&server)).await.unwrap();
    }
    pro_db::usage::record(&state.db, &tenant.id, 120, 14, 5 << 20, 4_600).await.unwrap();
    pro_db::tenants::set_storage_bytes(&state.db, &tenant.id, 5 << 20).await.unwrap();
    let parts = pro_db::storage::Parts {
        images: 4 << 20,
        database: 1 << 20,
        largest: vec![pro_db::storage::File { path: "images/2026/<b>.jpg".into(), bytes: 3 << 20 }],
        ..Default::default()
    };
    pro_db::storage::save(&state.db, &tenant.id, &parts).await.unwrap();
}

#[tokio::test]
async fn resources_show_who_used_the_server() {
    let (state, _dir) = platform().await;
    let owner = as_operator(&state, StaffRole::Owner).await;
    let (account, customer) = as_customer(&state).await;
    let tenant = seed_site(&state, &account.id, "ada").await;

    // A server that has only just started has nothing to say, and says so.
    let (status, body) = get(&state, "/owner/resources", Some(&owner)).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("Known within a minute"), "no figures yet");
    let (_, body) = get(&state, &format!("/owner/sites/{}/resources", tenant.id), Some(&owner)).await;
    assert!(body.contains("Nothing measured in this time") && body.contains("Not measured yet"));

    seed_use(&state, &tenant).await;
    for range in ["24h", "yesterday", "7d", "30d", "90d", "nonsense"] {
        for by in ["cpu", "memory", "requests", "traffic", "errors", "storage"] {
            let path = format!("/owner/resources?range={range}&by={by}");
            let (status, body) = get(&state, &path, Some(&owner)).await;
            assert_eq!(status, StatusCode::OK, "{path}");
            assert_m3_shell(&body, &path);
            assert!(!body.contains("NaN") && !body.contains("inf%"), "{path}: a figure divided by nothing");
        }
    }
    let (_, body) = get(&state, "/owner/resources?range=24h", Some(&owner)).await;
    assert!(body.contains("Ada&#39;s Journal") || body.contains("Ada's Journal"));
    assert!(body.contains("100% of all sites") && body.contains("84 s"), "two readings of 42 s in the last day");
    assert!(body.contains("40 GB") && body.contains("100 GB in all"));

    // The same tab in both dashboards, each with its own way to measure.
    for (base, cookie) in [("/owner/sites", &owner), ("/dashboard/sites", &customer)] {
        let path = format!("{base}/{}/resources?range=7d", tenant.id);
        let (status, body) = get(&state, &path, Some(cookie)).await;
        assert_eq!(status, StatusCode::OK, "{path}");
        assert!(body.contains("4,800") && body.contains("1,360"), "{path}: requests and page views over the week");
        assert!(body.contains("images/2026/&lt;b&gt;.jpg"), "{path}: file names are a customer's and are escaped");
        assert!(body.contains(&format!("{base}/{}/measure", tenant.id)));
        let (status, _, _) = send(&state, "POST", &format!("{base}/{}/measure", tenant.id), Some(cookie), Some("")).await;
        assert_eq!(status, StatusCode::SEE_OTHER);
    }
    // Somebody else's site is not there at all.
    let hash = pro_db::accounts::hash_password("a-long-enough-password").unwrap();
    let other = pro_db::accounts::create(&state.db, "other@example.com", "Other", &hash).await.unwrap();
    let theirs = seed_site(&state, &other.id, "theirs").await;
    let (status, _) = get(&state, &format!("/dashboard/sites/{}/resources", theirs.id), Some(&customer)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, body) = get(&state, "/dashboard/usage?range=7d", Some(&customer)).await;
    assert_eq!(status, StatusCode::OK);
    assert_m3_shell(&body, "/dashboard/usage");
    assert!(body.contains("Emails this month is 92% used."), "close to a limit is said out loud");
    assert!(!body.contains("theirs"));
}

/// Everything known about somebody is on their page, and the lists find them.
#[tokio::test]
async fn a_subscriber_can_be_found_and_known() {
    let (state, _dir) = platform().await;
    let owner = as_operator(&state, StaffRole::Owner).await;
    let (account, _) = as_customer(&state).await;
    let tenant = seed_site(&state, &account.id, "ada").await;
    seed_use(&state, &tenant).await;
    let sub = pro_db::subscriptions::upsert(&state.db, pro_db::subscriptions::Upsert {
        account_id: &account.id, tenant_id: Some(&tenant.id), plan_slug: Some("starter"), provider: "manual",
        status: Some("trialing"), trial_ends_at: Some(&pro_core::days_from_now(3)), ..Default::default()
    }).await.unwrap();
    let pay = pro_db::payments::New {
        provider_payment_id: "in_1".into(), paid: true, amount: 2_050, tax: 150, currency: "usd".into(), paid_at: pro_core::now_iso(),
        invoice_url: Some("https://pay.example/i".into()), ..Default::default()
    };
    pro_db::payments::record(&state.db, "stripe", &account.id, Some(&tenant.id), &pay).await.unwrap();
    let evil = pro_db::payments::New { provider_payment_id: "in_2".into(), invoice_url: Some("javascript:alert(1)".into()), ..pay.clone() };
    pro_db::payments::record(&state.db, "stripe", &account.id, None, &evil).await.unwrap();

    let base = format!("/owner/customers/{}", account.id);
    let post = |path: String, form: String| { let (state, owner) = (state.clone(), owner.clone()); async move {
        let (status, headers, _) = send(&state, "POST", &path, Some(&owner), Some(&form)).await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{path}");
        headers[header::LOCATION].to_str().unwrap().to_string()
    }};
    post(format!("{base}/labels"), "labels=agency,+press".into()).await;
    post(format!("{base}/notes"), "body=Prefers+email+%3Cb%3E".into()).await;

    for (tab, needles) in [
        ("", vec!["$41", "Prefers email &lt;b&gt;", "agency, press", "92%", "trial ends"]),
        ("/usage", vec!["Against the plan", "Emails this month is 92% used."]),
        ("/payments", vec!["$20.50", "$1.50 tax", "Stripe’s invoice", "/pdf", "dashboard.stripe.com/invoices/"]),
        ("/history", vec!["Signed in", "Paid", "Note", "Grace Hopper"]),
        ("/manage", vec!["More time", "Delete the account"]),
    ] {
        let (status, body) = get(&state, &format!("{base}{tab}"), Some(&owner)).await;
        assert_eq!(status, StatusCode::OK, "{tab}");
        assert_m3_shell(&body, tab);
        for n in needles {
            assert!(body.contains(n), "{base}{tab} does not show {n}");
        }
        assert!(!body.contains("javascript:"), "{tab}");
    }

    // The lists.
    for (query, found) in [
        ("", true), ("show=trial-ending", true), ("show=near-limit", true), ("show=late", false), ("show=paying", false),
        ("show=quiet", false), ("show=unfinished", false), ("q=press", true), ("q=ada+lovelace", true), ("q=nobody", false), ("sort=paid", true),
    ] {
        let (status, body) = get(&state, &format!("/owner/customers?{query}"), Some(&owner)).await;
        assert_eq!(status, StatusCode::OK, "{query}");
        assert_eq!(body.contains(r#"class="lead" href="/owner/customers/"#), found, "{query}");
    }
    let to = post("/owner/customers/lists".into(), "name=Trials&query=show%3Dtrial-ending%26evil%3D1".into()).await;
    assert!(to.starts_with("/owner/customers?show=trial-ending") && !to.contains("evil"), "{to}");
    assert!(get(&state, "/owner/customers", Some(&owner)).await.1.contains(">Trials</a>"));
    let (status, headers, csv) = send(&state, "GET", "/owner/customers.csv?show=trial-ending", Some(&owner), None).await;
    assert_eq!((status, headers[header::CONTENT_DISPOSITION].to_str().unwrap()), (StatusCode::OK, r#"attachment; filename="customers.csv""#));
    assert!(csv.contains("\"owner@example.com\",\"Ada Lovelace\",\"agency, press\""), "{csv}");

    // More time goes on top of what is left.
    post(format!("{base}/time"), format!("site={}&what=trial&days=10", tenant.id)).await;
    let ends = pro_db::subscriptions::get(&state.db, &sub.id).await.unwrap().trial_ends_at.unwrap();
    assert!(ends > pro_core::days_from_now(12) && ends <= pro_core::days_from_now(13), "{ends}");
    post(format!("{base}/time"), format!("site={}&what=forever&days=1", tenant.id)).await;
    let t = pro_db::tenants::get(&state.db, &tenant.id).await.unwrap();
    assert_eq!((t.billing_mode, t.complimentary_until), (pro_core::BillingMode::Complimentary, None));

    let (_, _, export) = send(&state, "GET", &format!("{base}/export"), Some(&owner), None).await;
    let export: serde_json::Value = serde_json::from_str(&export).unwrap();
    assert_eq!((&export["payments"][0]["currency"], &export["sites"][0]["status"]), (&"USD".into(), &"active".into()));
    assert!(!export.to_string().contains("password"), "no hash leaves with it");
}

/// Deleting somebody takes their name out and leaves the books alone.
#[tokio::test]
async fn an_account_is_deleted_after_its_sites_and_can_be_kept_until_then() {
    let (state, _dir) = platform().await;
    let owner = as_operator(&state, StaffRole::Owner).await;
    let (account, customer) = as_customer(&state).await;
    let tenant = seed_site(&state, &account.id, "ada").await;
    let base = format!("/owner/customers/{}", account.id);
    let go = |what: &'static str, form: &'static str| { let (state, owner, base) = (state.clone(), owner.clone(), base.clone()); async move {
        send(&state, "POST", &format!("{base}/{what}"), Some(&owner), Some(form)).await
    }};
    let status = || async { pro_db::accounts::get(&state.db, &account.id).await.unwrap().status };

    go("close", "email=someone@else.com").await;
    assert_eq!(status().await, "active", "only with their own address typed");
    let sub = pro_db::subscriptions::upsert(&state.db, pro_db::subscriptions::Upsert {
        account_id: &account.id, tenant_id: Some(&tenant.id), plan_slug: Some("starter"), provider: "polar",
        provider_subscription_id: Some("sub_1"), status: Some("active"), ..Default::default()
    }).await.unwrap();
    go("close", "email=OWNER@example.com").await;
    assert_eq!(status().await, "active", "not while money is still taken");
    go("time", &*Box::leak(format!("site={}&what=forever&days=1", tenant.id).into_boxed_str())).await;
    assert_eq!(pro_db::tenants::get(&state.db, &tenant.id).await.unwrap().billing_mode, pro_core::BillingMode::Subscription, "nor is it made free");
    pro_db::subscriptions::upsert(&state.db, pro_db::subscriptions::Upsert {
        account_id: &account.id, provider: "polar", provider_subscription_id: sub.provider_subscription_id.as_deref(), status: Some("canceled"), ..Default::default()
    }).await.unwrap();

    go("close", "email=OWNER@example.com").await;
    assert_eq!(status().await, "closing");
    assert_eq!(get(&state, "/dashboard", Some(&customer)).await.0, StatusCode::SEE_OTHER, "signed out");
    pro_web::subscribers::forget_closed(&state).await.unwrap();
    assert_eq!(status().await, "closing", "the site is still there for 30 days");
    go("keep", "").await;
    assert_eq!(status().await, "active");
    assert_eq!(pro_db::tenants::get(&state.db, &tenant.id).await.unwrap().status, pro_core::TenantStatus::Active);

    go("close", "email=owner@example.com").await;
    pro_db::tenants::mark_deleted(&state.db, &tenant.id).await.unwrap();
    pro_web::subscribers::forget_closed(&state).await.unwrap();
    assert_eq!(status().await, "deleted");
    assert_eq!(get(&state, &base, Some(&owner)).await.0, StatusCode::NOT_FOUND);
    assert!(!get(&state, "/owner/customers", Some(&owner)).await.1.contains("owner@example.com"));

    // The owner's own account is not a subscriber, whatever the address says.
    let house = pro_db::accounts::house(&state.db).await.unwrap();
    assert_eq!(get(&state, &format!("/owner/customers/{}", house.id), Some(&owner)).await.0, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn support_may_look_and_note_but_not_change_money_or_delete() {
    let (state, _dir) = platform().await;
    let support = as_operator(&state, StaffRole::Support).await;
    let (account, _) = as_customer(&state).await;
    let tenant = seed_site(&state, &account.id, "ada").await;
    let base = format!("/owner/customers/{}", account.id);
    let (_, body) = get(&state, &format!("{base}/manage"), Some(&support)).await;
    assert!(body.contains("Only administrators") && !body.contains("Delete the account"));
    for (what, form) in [("toggle", String::new()), ("close", "email=owner@example.com".into()), ("time", format!("site={}&what=forever&days=1", tenant.id))] {
        send(&state, "POST", &format!("{base}/{what}"), Some(&support), Some(&form)).await;
    }
    assert_ne!(get(&state, &format!("{base}/export"), Some(&support)).await.0, StatusCode::OK);
    assert_eq!(pro_db::accounts::get(&state.db, &account.id).await.unwrap().status, "active");
    assert_eq!(pro_db::tenants::get(&state.db, &tenant.id).await.unwrap().billing_mode, pro_core::BillingMode::Subscription);
    send(&state, "POST", &format!("{base}/notes"), Some(&support), Some("body=Hello")).await;
    assert_eq!(pro_db::subscribers::notes(&state.db, &account.id).await.unwrap().len(), 1);
}

#[tokio::test]
async fn trouble_is_noticed_shown_and_forgotten() {
    use pro_db::metrics::{record, Server, Site};
    let (state, _dir) = platform().await;
    let owner = as_operator(&state, StaffRole::Owner).await;
    let (account, _) = as_customer(&state).await;
    let tenant = seed_site(&state, &account.id, "ada").await;
    pro_web::alerts::check(&state).await.unwrap();
    assert!(pro_db::alerts::open(&state.db).await.unwrap().is_empty(), "a new platform is not in trouble");

    let site = Site { requests: 200, errors: 50, crashes: 3, ..Default::default() };
    let full = Server { readings: 4, disk_used: 90, disk_total: 100, ..Default::default() };
    record(&state.db, chrono::Utc::now(), &[(tenant.id.clone(), site)], Some(&full)).await.unwrap();
    pro_web::alerts::check(&state).await.unwrap();
    let mut kinds: Vec<String> = pro_db::alerts::open(&state.db).await.unwrap().into_iter().map(|a| a.kind).collect();
    kinds.sort();
    // The errors are all this site has ever had, so there is no “usual” to
    // be above; the crashes speak for themselves.
    assert_eq!(kinds, ["crashing", "disk"]);
    let (_, body) = get(&state, "/owner/dashboard", Some(&owner)).await;
    assert!(body.contains("The disk is 90% full") && body.contains("stopped by itself 3 times"));

    let disk = pro_db::alerts::open(&state.db).await.unwrap().into_iter().find(|a| a.kind == "disk").unwrap();
    send(&state, "POST", &format!("/owner/alerts/{}/hide", disk.id), Some(&owner), Some("")).await;
    let (_, body) = get(&state, "/owner/dashboard", Some(&owner)).await;
    assert!(!body.contains("The disk is 90% full"));
    assert!(get(&state, "/owner/resources", Some(&owner)).await.1.contains("The disk is 90% full"), "still in the list");
}

// ---------------------------------------------------------------------------
// The tools on a site's page
// ---------------------------------------------------------------------------

/// One request to a site of the platform, as a visitor sends it.
async fn visit(state: &pro_web::AppState, host: &str, method: &str, path: &str, cookie: Option<&str>, ip: &str, body: &str) -> (StatusCode, axum::http::HeaderMap, String) {
    let mut b = Request::builder().method(method).uri(path).header(header::HOST, format!("{host}:8080"));
    if let Some(c) = cookie {
        b = b.header(header::COOKIE, c);
    }
    let mut request = b.body(Body::from(body.to_string())).unwrap();
    let addr: std::net::SocketAddr = format!("{ip}:5000").parse().unwrap();
    request.extensions_mut().insert(axum::extract::ConnectInfo(addr));
    let response = pro_web::entry(state.clone()).oneshot(request).await.unwrap();
    let (status, headers) = (response.status(), response.headers().clone());
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await.unwrap();
    (status, headers, String::from_utf8_lossy(&bytes).to_string())
}

#[tokio::test]
async fn every_tool_renders_in_both_dashboards() {
    let (state, dir) = platform().await;
    let (account, customer) = as_customer(&state).await;
    let owner = as_operator(&state, StaffRole::Owner).await;
    let tenant = seed_site(&state, &account.id, "ada").await;
    std::fs::create_dir_all(state.config.log_dir()).unwrap();
    std::fs::write(state.config.log_dir().join("ada.log"), "2026-12-26T10:00:00Z  WARN vuuut: <script>slow</script>\n2026-12-26T10:00:01Z  INFO vuuut: ready\n").unwrap();
    let archive = dir.path().join("backups/ada/a.zip");
    std::fs::create_dir_all(archive.parent().unwrap()).unwrap();
    std::fs::write(&archive, "zip").unwrap();
    let backup = pro_db::backups::record(&state.db, &tenant.id, archive.to_str().unwrap(), 3, "auto").await.unwrap();

    for (base, cookie) in [("/dashboard/sites", &customer), ("/owner/sites", &owner)] {
        for part in ["", "/backups", "/staging", "/logs", "/logs?log=visits", "/logs?q=ready&show=warn&live=1", "/security", "/resources", "/domains", "/settings"] {
            let path = format!("{base}/{}{part}", tenant.id);
            let (status, body) = get(&state, &path, Some(cookie)).await;
            assert_eq!(status, StatusCode::OK, "{path}");
            assert_m3_shell(&body, &path);
            assert!(!body.contains("<script>slow"), "{path}");
        }
        let (_, log) = get(&state, &format!("{base}/{}/logs?show=warn", tenant.id), Some(cookie)).await;
        assert!(log.contains("&lt;script&gt;slow") && !log.contains("vuuut: ready"));
        let (status, page) = get(&state, &format!("{base}/{}/backups/{}/restore", tenant.id, backup.id), Some(cookie)).await;
        assert_eq!(status, StatusCode::OK);
        assert!(page.contains("Only the database") && page.contains(&format!("new?backup={}", backup.id)));
        let (status, headers, text) = send(&state, "GET", &format!("{base}/{}/logs/download", tenant.id), Some(cookie), None).await;
        assert!(status == StatusCode::OK && text.contains("ready") && headers[header::CONTENT_TYPE] == "text/plain; charset=utf-8");
    }
    // The database is the owner's business, and only once it is opened.
    let (_, page) = get(&state, &format!("/dashboard/sites/{}", tenant.id), Some(&customer)).await;
    assert!(!page.contains("/database"));
    let database = format!("/owner/sites/{}/database", tenant.id);
    assert!(get(&state, &database, Some(&owner)).await.1.contains("personal details"));
    let admin = {
        pro_db::staff::create(&state.db, "admin@example.com", "Admin", "another-long-password", StaffRole::Admin).await.unwrap();
        let (_, h, _) = send(&state, "POST", "/owner/signin", None, Some("email=admin@example.com&password=another-long-password")).await;
        session_from(&h)
    };
    assert_eq!(get(&state, &database, Some(&admin)).await.0, StatusCode::FORBIDDEN);
    for form in ["/dashboard/new?start=empty", "/dashboard/new?start=bring", "/dashboard/new?start=upload", "/dashboard/new?start=copy"] {
        let (status, body) = get(&state, form, Some(&customer)).await;
        assert_eq!(status, StatusCode::OK, "{form}");
        assert_eq!(body.contains("owner_password"), !form.contains("upload") && !form.contains("copy"), "{form}");
    }
    let (status, body) = get(&state, "/owner/mine/upload", Some(&owner)).await;
    assert!(status == StatusCode::OK && body.contains("multipart/form-data"));
}

/// Somebody else's site, backup, log and rules stay somebody else's.
#[tokio::test]
async fn the_tools_are_only_for_ones_own_sites() {
    let (state, _dir) = platform().await;
    let (_, customer) = as_customer(&state).await;
    let (other, theirs) = someone_else(&state).await;
    let backup = pro_db::backups::record(&state.db, &theirs.id, "/x.zip", 3, "auto").await.unwrap();
    let base = format!("/dashboard/sites/{}", theirs.id);
    for part in ["/logs", "/logs/download", "/security", "/staging", "/themes", "/schedule", "/look"] {
        let (_, headers, body) = send(&state, "GET", &format!("{base}{part}"), Some(&customer), None).await;
        let said = format!("{}{body}", headers.get(header::LOCATION).and_then(|v| v.to_str().ok()).unwrap_or(""));
        assert!(said.contains("No such site") || said.contains("No%20such%20site") || said.contains("No+such+site"), "{part}: {said}");
    }
    for (path, form) in [
        ("/security/closed", "closed=1"), ("/export", ""), ("/staging/create", ""), ("/themes/use?name=x", ""),
        (&format!("/backups/{}/restore", backup.id) as &str, "what=everything"), ("/build", ""), ("/discard", ""), ("/health", ""),
    ] {
        send(&state, "POST", &format!("{base}{path}"), Some(&customer), Some(form)).await;
    }
    assert!(pro_db::toolbox::rules(&state.db, &theirs.id).await.unwrap().is_none());
    let jobs: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM jobs").fetch_one(&state.db).await.unwrap();
    assert_eq!(jobs, 0);
    // Nor can a new site be made of their backup or their site.
    for form in [format!("start=backup&backup={}", backup.id), format!("start=copy&copy_of={}", theirs.id), "start=upload&upload=abc".to_string()] {
        send(&state, "POST", "/dashboard/new", Some(&customer), Some(&format!("title=X&slug=stolen&plan=starter&{form}"))).await;
    }
    assert!(pro_db::tenants::find_by_slug(&state.db, "stolen").await.unwrap().is_none());
    assert_eq!(pro_db::tenants::list_for_account(&state.db, &other.id).await.unwrap().len(), 1);
}

#[tokio::test]
async fn the_edge_holds_the_door_while_the_site_is_stopped() {
    let (state, _dir) = platform().await;
    let (account, customer) = as_customer(&state).await;
    let tenant = seed_site(&state, &account.id, "ada").await;
    let base = format!("/dashboard/sites/{}/security", tenant.id);
    let set = async |what: &str, form: &str| {
        let (_, headers, _) = send(&state, "POST", &format!("{base}/{what}"), Some(&customer), Some(form)).await;
        flash(&headers)
    };
    let ip = "198.51.100.7";
    let ask = async |path: &str, cookie: Option<&str>| visit(&state, "ada.localhost", "GET", path, cookie, ip, "").await;

    // The site cannot start here, so anything that reaches it fails: every
    // answer below came from the edge.
    assert!(set("redirect", "from=/old&to=/new&kind=good").await.contains("ok="));
    let (status, headers, _) = ask("/old/?a=1", None).await;
    assert_eq!((status, headers[header::LOCATION].to_str().unwrap()), (StatusCode::MOVED_PERMANENTLY, "/new?a=1"));

    set("closed", "closed=1&title=Moving+house&text=<b>Soon</b>").await;
    let (status, headers, page) = ask("/", None).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(page.contains("Moving house") && page.contains("&lt;b&gt;Soon") && headers.contains_key("retry-after"));
    assert!(!page.contains(&state.platform_name()), "the page is the site's");
    let (status, _, page) = ask("/vuuut/", None).await;
    assert!(status != StatusCode::SERVICE_UNAVAILABLE || !page.contains("Moving house"), "the admin stays reachable");
    set("closed", "title=Moving+house").await;

    set("wall", "wall=1&password=open+sesame").await;
    let (status, _, page) = ask("/secret/?x=1", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(page.contains(r#"value="/secret/?x=1""#) && !page.contains("open sesame"));
    let unlock = async |body: &str| visit(&state, "ada.localhost", "POST", "/.vuuut/unlock", None, ip, body).await;
    let (status, _, page) = unlock("password=wrong&to=/").await;
    assert!(status == StatusCode::UNAUTHORIZED && page.contains("not right"));
    let (status, headers, _) = unlock("password=open+sesame&to=//evil.example").await;
    assert_eq!((status, headers[header::LOCATION].to_str().unwrap()), (StatusCode::SEE_OTHER, "/"), "never to another site");
    let pass = session_from(&headers);
    assert_ne!(ask("/", Some(&pass)).await.0, StatusCode::UNAUTHORIZED);
    // A new password asks again.
    set("wall", "wall=1&password=something+else").await;
    assert_eq!(ask("/", Some(&pass)).await.0, StatusCode::UNAUTHORIZED);
    // The private link gets past it without the password.
    let (_, headers, _) = send(&state, "GET", &format!("/dashboard/sites/{}/look", tenant.id), Some(&customer), None).await;
    let link = flash(&headers);
    let (_, headers, _) = ask(link.strip_prefix("http://ada.localhost:8080").unwrap(), None).await;
    assert_ne!(ask("/", Some(&session_from(&headers))).await.0, StatusCode::UNAUTHORIZED);
    // Guessing is stopped.
    for _ in 0..12 {
        unlock("password=guess&to=/").await;
    }
    assert!(unlock("password=something+else&to=/").await.2.contains("Too many attempts"));

    set("wall", "").await;
    assert!(set("blocked", "list=198.51.100.0/24").await.contains("ok="));
    let (status, _, _) = ask("/", None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(set("blocked", "list=somewhere").await.contains("err="));
    set("blocked", "list=").await;
    set("admin", "list=203.0.113.9").await;
    assert_eq!(ask("/vuuut/signin/", None).await.0, StatusCode::FORBIDDEN);
    assert_eq!(ask("//VUUUT/", None).await.0, StatusCode::FORBIDDEN);

    // Who was here is in the visitor log, without what was after the `?`.
    let (_, log) = get(&state, &format!("/dashboard/sites/{}/logs?log=visits", tenant.id), Some(&customer)).await;
    assert!(log.contains("198.51.100.7") && log.contains("/secret/") && !log.contains("x=1"));
    // The rest of the platform's own way in stays shut.
    assert_eq!(ask("/.vuuut/platform/status", None).await.0, StatusCode::NOT_FOUND);
}

/// A staging copy is part of its site: not a site of its own to a customer,
/// not billed, and gone from the web when its site is closed.
#[tokio::test]
async fn a_staging_copy_is_not_a_second_site() {
    let (state, _dir) = platform().await;
    let (account, customer) = as_customer(&state).await;
    let owner = as_operator(&state, StaffRole::Owner).await;
    let site = seed_site(&state, &account.id, "ada").await;
    let copy = seed_site(&state, &account.id, "ada-staging").await;
    pro_db::tenants::make_staging(&state.db, &copy.id, &site, r#"{"content":{"copy_of":"x"},"had":{"members":1}}"#).await.unwrap();

    for path in ["/dashboard", "/dashboard/sites"] {
        assert!(!get(&state, path, Some(&customer)).await.1.contains("ada-staging"));
    }
    let (_, list) = get(&state, "/owner/sites", Some(&owner)).await;
    assert!(!list.contains("ada-staging"));
    let (_, page) = get(&state, &format!("/dashboard/sites/{}/staging", site.id), Some(&customer)).await;
    assert!(page.contains("ada-staging.localhost") && page.contains("Put it live"));
    for base in ["/dashboard/sites", "/owner/sites"] {
        let cookie = if base.starts_with("/owner") { &owner } else { &customer };
        let (_, headers, _) = send(&state, "GET", &format!("{base}/{}", copy.id), Some(cookie), None).await;
        assert!(flash(&headers).starts_with(&format!("{base}/{}/staging", site.id)));
    }
    // No domain, no wall taken down, no second copy.
    send(&state, "POST", &format!("/dashboard/sites/{}/domains", copy.id), Some(&customer), Some("domain=www.example.com")).await;
    assert_eq!(pro_db::domains::count_custom(&state.db, &copy.id).await.unwrap(), 0);
    send(&state, "POST", &format!("/dashboard/sites/{}/security/wall", copy.id), Some(&customer), Some("")).await;
    assert!(pro_db::toolbox::rules(&state.db, &copy.id).await.unwrap().is_none());
    let (_, headers, _) = send(&state, "POST", &format!("/dashboard/sites/{}/staging/create", site.id), Some(&customer), Some("")).await;
    assert!(flash(&headers).contains("err="));

    // “Everything” replaces orders and members, so it has to be said twice.
    let push = format!("/dashboard/sites/{}/staging/push", site.id);
    let (_, headers, _) = send(&state, "POST", &push, Some(&customer), Some("what=everything")).await;
    assert!(flash(&headers).contains("err="));
    send(&state, "POST", &push, Some(&customer), Some("what=everything&sure=1")).await;
    let job = pro_db::jobs::claim(&state.db, pro_db::jobs::Lane::Work).await.unwrap().unwrap();
    assert_eq!((job.kind.as_str(), job.tenant_id.as_deref()), ("put_back", Some(site.id.as_str())));
    let (_, headers, _) = send(&state, "POST", &push, Some(&customer), Some("what=files")).await;
    assert!(flash(&headers).contains("already"), "one at a time");

    pro_db::tenants::suspend(&state.db, &site.id, "x").await.unwrap();
    state.hosts.invalidate_all();
    assert_eq!(visit(&state, "ada-staging.localhost", "GET", "/", None, "198.51.100.7", "").await.0, StatusCode::NOT_FOUND);
}

/// A site that starts with something is a job with steps, and one that never
/// came up can be tried again or thrown away with its address.
#[tokio::test]
async fn a_customers_site_is_built_in_steps_and_can_be_given_up() {
    let (state, _dir) = platform().await;
    let (_, customer) = as_customer(&state).await;
    let form = "start=bring&source=ghost&source_url=https://old.example.com&source_key=1%3Aabc&title=New&slug=brought&plan=starter&owner_name=Ada&owner_email=ada@example.com&owner_password=a-long-enough-password";
    let (_, headers, _) = send(&state, "POST", "/dashboard/new", Some(&customer), Some(form)).await;
    let page = flash(&headers);
    let site = pro_db::tenants::find_by_slug(&state.db, "brought").await.unwrap().unwrap();
    assert_eq!(page, format!("/dashboard/sites/{}", site.id));
    assert!(!site.setup.contains("1:abc") && !site.setup.contains("a-long-enough"), "sealed: {}", site.setup);
    let (_, body) = get(&state, &page, Some(&customer)).await;
    assert!(body.contains("Bringing your content across") && body.contains("http-equiv=\"refresh\""));

    // It stops, as there is no CMS here.
    let mut setup: serde_json::Value = serde_json::from_str(&site.setup).unwrap();
    setup["now"] = "bring".into();
    setup["error"] = "That key was not accepted.".into();
    setup["done"] = serde_json::json!(["files", "start", "owner"]);
    pro_db::tenants::set_setup(&state.db, &site.id, &setup.to_string()).await.unwrap();
    pro_db::tenants::set_status(&state.db, &site.id, pro_core::TenantStatus::Failed).await.unwrap();
    let (_, body) = get(&state, &page, Some(&customer)).await;
    assert!(body.contains("That key was not accepted.") && body.contains("https://old.example.com") && body.contains("Start again"));
    send(&state, "POST", &format!("{page}/build"), Some(&customer), Some("source_url=https://older.example.com&source_key=")).await;
    let again = pro_db::tenants::get(&state.db, &site.id).await.unwrap();
    assert_eq!(again.status, pro_core::TenantStatus::Provisioning);
    assert!(again.setup.contains("older.example.com") && again.setup.contains("\"key\""), "the key is kept");

    // What stayed behind is said once it is there, to both.
    let mut setup: serde_json::Value = serde_json::from_str(&again.setup).unwrap();
    setup["brought"] = "Only what is published came across.".into();
    pro_db::tenants::set_setup(&state.db, &site.id, &setup.to_string()).await.unwrap();
    pro_db::tenants::set_status(&state.db, &site.id, pro_core::TenantStatus::Active).await.unwrap();
    let owner = as_operator(&state, StaffRole::Admin).await;
    for (page, cookie) in [(page.clone(), &customer), (format!("/owner/sites/{}", site.id), &owner)] {
        let (_, body) = get(&state, &page, Some(cookie)).await;
        assert!(body.contains("Only what is published came across."), "{page}");
    }

    pro_db::tenants::set_status(&state.db, &site.id, pro_core::TenantStatus::Failed).await.unwrap();
    send(&state, "POST", &format!("{page}/discard"), Some(&customer), Some("")).await;
    assert_eq!(pro_db::tenants::get(&state.db, &site.id).await.unwrap().status, pro_core::TenantStatus::PendingDeletion);
}

/// How often sites are backed up is part of a plan, and set where plans are.
#[tokio::test]
async fn the_backups_of_a_plan_are_set_with_the_plan() {
    let (state, _dir) = platform().await;
    let cookie = as_operator(&state, StaffRole::Owner).await;
    change_plan(&state, &cookie, "starter", &[("hours", "6"), ("kept", "30")]).await;
    let plan = state.live().plan("starter").unwrap();
    assert_eq!((plan.backup_every(), plan.backups_to_keep()), (6, 30));
    let business = state.live().plan("business").unwrap();
    assert_eq!((business.backup_every(), business.backups_to_keep()), (12, 20), "the others keep theirs");
    assert!(change_plan(&state, &cookie, "starter", &[("kept", "0")]).await.contains("err="));
}

/// A build from another machine is kept, and goes to the sites in stages.
#[tokio::test]
async fn a_build_is_received_and_brought_to_the_sites_in_stages() {
    let (state, _dir) = platform().await;
    let (account, customer) = as_customer(&state).await;
    let owner = as_operator(&state, StaffRole::Owner).await;
    let own = seed_own(&state, "studio", pro_core::Purpose::Website).await;
    let sites = [seed_site(&state, &account.id, "one").await, seed_site(&state, &account.id, "two").await];
    send(&state, "POST", "/owner/settings/updates", Some(&owner), Some("updates.firstCustomers=1&updates.waitHours=24")).await;

    let (_, page) = {
        let (status, headers, body) = send(&state, "POST", "/owner/updates/key", Some(&owner), Some("")).await;
        assert_eq!(headers["cache-control"], "no-store");
        (status, body)
    };
    let key = page.split("vpb_").nth(1).unwrap().split('<').next().unwrap().to_string();
    let push = async |key: &str, query: &str, body: &str| {
        let request = Request::builder().method("POST").uri(format!("/api/platform/builds?{query}")).header(header::HOST, HOST)
            .header("authorization", format!("Bearer {key}")).body(Body::from(body.to_string())).unwrap();
        let response = pro_web::entry(state.clone()).oneshot(request).await.unwrap();
        let status = response.status();
        (status, String::from_utf8_lossy(&axum::body::to_bytes(response.into_body(), 1 << 20).await.unwrap()).to_string())
    };
    let build = "#!/bin/sh\necho vuuut 9.2.0\n";
    assert_eq!(push("vpb_wrong", "kind=cms", build).await.0, StatusCode::UNAUTHORIZED);
    let key = format!("vpb_{key}");
    let (status, said) = push(&key, "kind=cms&sum=00", build).await;
    assert!(status == StatusCode::BAD_REQUEST && said.contains("checksum"), "{said}");
    let (status, said) = push(&key, "kind=platform", build).await;
    assert!(status == StatusCode::BAD_REQUEST && said.contains("not a build of vuuut-pro"), "{said}");
    let (status, said) = push(&key, "kind=cms&commit=abcdef1234&notes=One%0ATwo", build).await;
    assert_eq!(status, StatusCode::CREATED, "{said}");
    let id = pro_db::versions::list(&state.db, "cms").await.unwrap()[0].id.clone();
    push(&key, "kind=cms", build).await;
    assert_eq!(pro_db::versions::list(&state.db, "cms").await.unwrap().len(), 1, "the same file once");
    assert!(std::fs::read_dir(state.config.data_dir().join("uploads")).unwrap().next().is_none(), "nothing is left behind");

    // One customer wants it at an hour that is not now.
    let away = (chrono::Timelike::hour(&chrono::Utc::now()) as i64 + 12) % 24;
    send(&state, "POST", &format!("/dashboard/sites/{}/update-hour", sites[0].id), Some(&customer), Some(&format!("hour={away}"))).await;
    send(&state, "POST", &format!("/dashboard/sites/{}/update-hour", sites[1].id), Some(&customer), Some(&format!("hour={away}"))).await;
    send(&state, "POST", &format!("/owner/updates/versions/{id}/start"), Some(&owner), Some("")).await;
    let on = async |tenant: &str| pro_db::tenants::get(&state.db, tenant).await.unwrap().version_id.is_some();
    while pro_web::versions::step(&state).await.unwrap() {}
    assert!(on(&own.id).await && !on(&sites[0].id).await && !on(&sites[1].id).await, "the owner's own go first");
    let r = pro_db::versions::active(&state.db).await.unwrap().unwrap();
    assert_eq!(r.stage, "few");
    assert!(r.resume_at.is_some(), "and then there is time to notice trouble");
    let (_, page) = get(&state, "/owner/updates", Some(&owner)).await;
    assert!(page.contains("Everyone now") && page.contains("1 of 1 updated"));

    // The time is over, but not at that hour.
    pro_db::versions::set_stage(&state.db, &r.id, "few", None).await.unwrap();
    while pro_web::versions::step(&state).await.unwrap() {}
    assert!(!on(&sites[0].id).await && !on(&sites[1].id).await);
    let (_, headers, _) = send(&state, "POST", &format!("/owner/updates/versions/{id}/remove"), Some(&owner), Some("")).await;
    assert!(flash(&headers).contains("err="), "it is in use");

    send(&state, "POST", "/owner/updates/rollout/urgent", Some(&owner), Some("")).await;
    while pro_web::versions::step(&state).await.unwrap() {}
    assert!(on(&sites[0].id).await && on(&sites[1].id).await);
    let last = pro_db::versions::last(&state.db).await.unwrap().unwrap();
    assert_eq!(last.state, "done");
    let new = seed_site(&state, &account.id, "three").await;
    assert_eq!(new.version_id.as_deref(), Some(id.as_str()), "new sites start with it");
    assert_eq!(state.supervisor.binary_for(&new), state.config.version_dir(&id).join("vuuut"));
    let (_, page) = get(&state, &format!("/dashboard/sites/{}/settings", new.id), Some(&customer)).await;
    assert!(page.contains("runs Vuuut 9.2.0 (abcdef1)"));
}

/// What a site may take of the server is part of its plan.
#[tokio::test]
async fn memory_and_processor_are_set_with_the_plan() {
    let (state, _dir) = platform().await;
    let cookie = as_operator(&state, StaffRole::Owner).await;
    let (_, page) = get(&state, "/owner/plans/starter", Some(&cookie)).await;
    assert!(page.contains("Not enforced on this server"));
    change_plan(&state, &cookie, "starter", &[("memory", "512"), ("cpu", "0")]).await;
    assert_eq!(state.live().plan("starter").unwrap().share(), (Some(512), None));
    assert_eq!(state.live().plan("business").unwrap().share(), (Some(3072), Some(200)));
    assert!(change_plan(&state, &cookie, "starter", &[("memory", "64")]).await.contains("256"));
    assert_eq!(pro_core::plans::internal_plan().share(), (None, None), "the owner's own have no limit");
}

/// A store that speaks just enough S3: one bucket, one good key.
async fn storage() -> (String, Arc<std::sync::Mutex<std::collections::BTreeMap<String, Vec<u8>>>>) {
    use axum::http::Method;
    use axum::response::IntoResponse;
    let files: Arc<std::sync::Mutex<std::collections::BTreeMap<String, Vec<u8>>>> = Arc::default();
    let kept = files.clone();
    let app = axum::Router::new().fallback(move |method: Method, uri: axum::http::Uri, headers: axum::http::HeaderMap, body: axum::body::Bytes| {
        let files = kept.clone();
        async move {
            if !headers["authorization"].to_str().unwrap().contains("Credential=good/") {
                return (StatusCode::FORBIDDEN, "<Error><Code>InvalidAccessKeyId</Code></Error>").into_response();
            }
            let Some(key) = uri.path().strip_prefix("/safe/").map(String::from) else {
                return (StatusCode::NOT_FOUND, "<Error><Code>NoSuchBucket</Code></Error>").into_response();
            };
            let mut files = files.lock().unwrap();
            match method {
                Method::PUT => { files.insert(key, body.to_vec()); StatusCode::OK.into_response() }
                Method::DELETE => { files.remove(&key); StatusCode::NO_CONTENT.into_response() }
                _ => match files.get(&key) { Some(f) => f.clone().into_response(), None => StatusCode::NOT_FOUND.into_response() },
            }
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (at, files)
}

/// Storage is tried before it is saved, and what is needed to get everything
/// back can be taken away as a sheet.
#[tokio::test]
async fn an_owner_connects_storage_for_the_backups() {
    let (state, dir) = platform().await;
    let cookie = as_operator(&state, StaffRole::Owner).await;
    let own = seed_own(&state, "studio", pro_core::Purpose::Website).await;
    let zip = dir.path().join("backups/a.zip");
    std::fs::create_dir_all(zip.parent().unwrap()).unwrap();
    std::fs::write(&zip, "x").unwrap();
    pro_db::backups::record(&state.db, &own.id, zip.to_str().unwrap(), 1, "auto").await.unwrap();

    let (status, page) = get(&state, "/owner/backups", Some(&cookie)).await;
    assert_eq!(status, StatusCode::OK);
    assert!(page.contains("Connect storage") && page.contains("Object Read &amp; Write") && page.contains("only on this server"));
    let (at, files) = storage().await;
    let connect = async |form: String| {
        let (_, headers, _) = send(&state, "POST", "/owner/backups/connect", Some(&cookie), Some(&form)).await;
        flash(&headers).replace("%20", " ")
    };
    assert!(connect("kind=r2&account=nonsense&bucket=safe&access_key=good&secret_key=s".into()).await.contains("32 letters"));
    let form = |bucket: &str, key: &str| format!("kind=s3&account={at}&bucket={bucket}&region=eu&access_key={key}&secret_key=topsecret");
    assert!(connect(form("safe", "bad")).await.contains("refused the keys"));
    assert!(connect(form("other", "good")).await.contains("no bucket called other"));
    assert!(state.live().offsite_as_entered().is_none(), "nothing is saved before it works");

    let said = connect(form("safe", "good")).await;
    assert!(said.starts_with("/owner/backups?ok=") && said.contains("One backup is being copied"), "{said}");
    assert!(files.lock().unwrap().is_empty(), "the test file is gone again");
    let set = state.live().offsite().unwrap();
    assert!(set.password.len() == 32 && set.bucket == "safe" && set.region == "eu");
    let job = pro_db::jobs::claim(&state.db, pro_db::jobs::Lane::Work).await.unwrap().unwrap();
    assert_eq!(job.kind, "copy_backup");

    let (_, page) = get(&state, "/owner/backups", Some(&cookie)).await;
    assert!(page.contains("is connected") && page.contains("Recovery sheet") && !page.contains("topsecret") && !page.contains(&set.password));
    let (_, headers, sheet) = send(&state, "POST", "/owner/backups/recovery", Some(&cookie), Some("")).await;
    assert!(headers["content-disposition"].to_str().unwrap().starts_with("attachment") && headers["cache-control"] == "no-store");
    assert!(sheet.contains(&set.password) && sheet.contains("restore-platform") && !sheet.contains("topsecret"));

    // Changed without typing the secret again, and with the same password.
    let (_, page) = get(&state, "/owner/backups?change=1", Some(&cookie)).await;
    assert!(page.contains("lock you out") && page.contains(r#"value="safe""#));
    connect(format!("kind=s3&account={at}&bucket=safe&region=&access_key=good&secret_key=&password=another-password")).await;
    let now = state.live().offsite().unwrap();
    assert_eq!((now.secret_key.as_str(), now.password == set.password), ("topsecret", true));
    send(&state, "POST", "/owner/backups/stop", Some(&cookie), Some("")).await;
    assert!(state.live().offsite().is_none() && state.live().offsite_as_entered().is_some(), "copies can still be fetched back");
    assert!(get(&state, "/owner/backups", Some(&cookie)).await.1.contains("switched off"));

    pro_db::staff::create(&state.db, "help@example.com", "Help", "a-very-long-operator-password", StaffRole::Admin).await.unwrap();
    let (_, headers, _) = send(&state, "POST", "/owner/signin", None, Some("email=help@example.com&password=a-very-long-operator-password")).await;
    let admin = session_from(&headers);
    let (_, _, body) = send(&state, "POST", "/owner/backups/recovery", Some(&admin), Some("")).await;
    assert!(!body.contains(&set.password), "only the owner gets the sheet");
    let (status, page) = get(&state, "/owner/backups", Some(&admin)).await;
    assert!(status == StatusCode::OK && !page.contains("/owner/backups/recovery"));
}

/// The search under the logo finds anything by name, and only what is one's
/// own.
#[tokio::test]
async fn the_search_under_the_logo_finds_screens_sites_and_people() {
    let (state, _dir) = platform().await;
    let (account, customer) = as_customer(&state).await;
    let owner = as_operator(&state, StaffRole::Owner).await;
    let site = seed_site(&state, &account.id, "halogen").await;
    let (_, theirs) = someone_else(&state).await;
    let own = seed_own(&state, "studio", pro_core::Purpose::Website).await;

    let (_, page) = get(&state, "/owner/dashboard", Some(&owner)).await;
    assert!(page.contains(r#"action="/owner/search" class="rail-search""#));
    let find = async |q: &str| get(&state, &format!("/owner/search?q={}", q.replace(' ', "+")), Some(&owner)).await.1;
    let has = |page: &str, path: &str| page.contains(&format!(r#"class="row" href="{path}""#));
    let page = find("halogen").await;
    assert!(has(&page, &format!("/owner/sites/{}", site.id)) && page.contains("halogen.localhost"));
    assert!(has(&find("logs halogen").await, &format!("/owner/sites/{}/logs", site.id)));
    assert!(has(&find("STUDIO").await, &format!("/owner/sites/{}", own.id)));
    assert!(has(&find("ada lovelace payments").await, &format!("/owner/customers/{}/payments", account.id)));
    assert!(has(&find("cloudflare").await, "/owner/backups"));
    assert!(find("grace period").await.contains("/owner/settings/billing#setting-billing_dunningGraceDays"));
    assert!(find("xyzzy").await.contains("Nothing found"));
    assert!(!find("%3Cscript%3Ealert(1)%3C/script%3E").await.contains("<script>alert"));
    assert!(has(&get(&state, "/owner/search", Some(&owner)).await.1, "/owner/updates"), "with nothing typed, every screen");

    let mine = async |q: &str| get(&state, &format!("/dashboard/search?q={q}"), Some(&customer)).await.1;
    assert!(has(&mine("halogen+backups").await, &format!("/dashboard/sites/{}/backups", site.id)));
    assert!(has(&mine("restore").await, &format!("/dashboard/sites/{}/backups", site.id)), "the only site need not be named");
    let page = mine(&theirs.slug).await;
    assert!(!page.contains(&theirs.id) && page.contains("Nothing found"), "another customer's site is not found");
    assert_eq!(get(&state, "/owner/search?q=a", Some(&customer)).await.0, StatusCode::SEE_OTHER);
}

/// A site in folders of another website: who comes with that website's key is
/// let through, everybody else is sent there, and nobody goes round in rings.
#[tokio::test]
async fn a_site_inside_another_website_is_reached_through_it() {
    let (state, _dir) = platform().await;
    let (account, cookie) = as_customer(&state).await;
    let site = seed_site(&state, &account.id, "inner").await;
    let ask = async |method: &str, path: &str, key: Option<&str>| {
        let mut b = Request::builder().method(method).uri(path).header(header::HOST, "inner.localhost:8080");
        if let Some(k) = key {
            b = b.header("x-vuuut-key", k);
        }
        let r = pro_web::entry(state.clone()).oneshot(b.body(Body::empty()).unwrap()).await.unwrap();
        let to = r.headers().get(header::LOCATION).map(|v| v.to_str().unwrap().to_string()).unwrap_or_default();
        let status = r.status().as_u16();
        let body = axum::body::to_bytes(r.into_body(), 1 << 20).await.unwrap();
        (status, to, String::from_utf8_lossy(&body).to_string())
    };
    let mut front = pro_db::fronts::Front {
        tenant_id: site.id.clone(),
        host: "www.example.com".into(),
        secret: "sealed".into(),
        key_hash: pro_core::ids::sha256_hex("s3cret"),
        wanted: serde_json::json!({"blog": "blog", "apps": {"ecom": "store"}}),
        folders: serde_json::json!({"own": ["blog", "store", "vuuut"], "shared": ["content", ".vuuut"]}),
        ..Default::default()
    };
    pro_db::fronts::save(&state.db, &front).await.unwrap();

    // Being set up: nobody is sent anywhere yet, and the check is answered.
    assert!(!ask("GET", "/", None).await.1.contains("example.com"));
    let (status, _, said) = ask("GET", "/blog/.vuuut-check?n=abc", Some("s3cret")).await;
    assert_eq!((status, said.len()), (200, 64));
    assert_ne!(said, ask("GET", "/blog/.vuuut-check?n=abd", Some("s3cret")).await.2);
    // Of the platform's own folder only this gets through from outside.
    assert_eq!(ask("GET", "/.vuuut/.vuuut-check?n=abc", Some("s3cret")).await.0, 200);
    assert_eq!(ask("GET", "/.vuuut/platform/status", Some("s3cret")).await.0, 404);
    for wrong in [None, Some("other")] {
        assert_eq!(ask("GET", "/blog/.vuuut-check?n=abc", wrong).await.0, 403);
    }

    front.is_live = true;
    pro_db::fronts::save(&state.db, &front).await.unwrap();
    for (path, to) in [
        ("/", "/blog/"),
        ("/store/hat/?a=1", "/store/hat/?a=1"),
        ("/vuuut/", "/vuuut/"),
        // From before the blog was in its folder.
        ("/my-post/", "/blog/my-post/"),
    ] {
        let (status, location, _) = ask("GET", path, None).await;
        assert_eq!((status, location), (302, format!("http://www.example.com:8080{to}")), "{path}");
    }
    assert_eq!(ask("POST", "/members/x", None).await.0, 307, "a form stays a form");
    let (status, to, _) = ask("GET", "/blog/", Some("other")).await;
    assert_eq!((status, to.as_str()), (403, ""), "a wrong key is refused, not sent round for ever");
    let (_, to, _) = ask("GET", "/blog/", Some("s3cret")).await;
    assert_eq!(to, "", "with the key it is for the site");

    // Both dashboards say where it is, and only its people see the page.
    let operator = as_operator(&state, StaffRole::Owner).await;
    for (path, who) in [(format!("/dashboard/sites/{}/domains", site.id), &cookie), (format!("/owner/sites/{}/domains", site.id), &operator)] {
        let (status, page) = get(&state, &path, Some(who)).await;
        assert_eq!(status, StatusCode::OK);
        assert!(page.contains("In use at www.example.com") && page.contains("www.example.com:8080/blog/"), "{path}");
        assert!(page.contains("/website\""), "{path}");
    }
    let (_, stranger) = someone_else(&state).await;
    let _ = stranger;
    assert_eq!(get(&state, &format!("/dashboard/sites/{}/website", site.id), None).await.0, StatusCode::SEE_OTHER);
}
