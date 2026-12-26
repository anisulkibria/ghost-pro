//! Who is making this request.
//!
//! Two populations, kept apart at three levels — see `pro_db::sessions` for
//! why one is not enough. This module is the HTTP end of that: it reads the
//! right cookie, resolves it against the right `subject_type`, and loads the
//! right record.
//!
//! There is deliberately **no** function that answers "whoever is signed in".
//! A handler asks for [`account`] or for [`staff`], and the type it gets back
//! is the proof of which. A permissive helper is how a customer ends up inside
//! the operator console.
use axum::http::HeaderMap;
use pro_core::{Account, Need, ProError, Result, Staff, StaffRole, TeamRole};
use pro_db::sessions::{self, Subject};

use crate::state::AppState;

/// Read one cookie out of a `Cookie` header.
///
/// Written out rather than taken from a crate because the parsing is six lines
/// and the one subtlety is worth being explicit about: a browser sends several
/// cookies separated by `; `, and a value may legitimately contain `=`, so
/// only the *first* `=` separates name from value.
pub fn cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    let header = headers.get(axum::http::header::COOKIE)?.to_str().ok()?;
    for pair in header.split(';') {
        let pair = pair.trim();
        if let Some((key, value)) = pair.split_once('=') {
            if key.trim() == name {
                return Some(value.trim().to_string());
            }
        }
    }
    None
}

/// Build a `Set-Cookie` value.
///
/// `HttpOnly` keeps the token away from JavaScript, so an XSS anywhere on the
/// platform cannot read a session out. `SameSite=Lax` is the deliberate
/// choice over `Strict`: it still blocks the cross-site POST a CSRF attack
/// needs, while letting a customer who follows a link from a confirmation
/// email arrive already signed in — which `Strict` would break.
pub fn set_cookie(name: &str, value: &str, secure: bool, max_age_days: i64) -> String {
    let mut parts = vec![
        format!("{name}={value}"),
        "Path=/".to_string(),
        "HttpOnly".to_string(),
        "SameSite=Lax".to_string(),
        format!("Max-Age={}", max_age_days * 86_400),
    ];
    if secure {
        parts.push("Secure".into());
    }
    parts.join("; ")
}

/// Build a `Set-Cookie` that clears a session.
pub fn clear_cookie(name: &str, secure: bool) -> String {
    let mut parts = vec![
        format!("{name}="),
        "Path=/".to_string(),
        "HttpOnly".to_string(),
        "SameSite=Lax".to_string(),
        "Max-Age=0".to_string(),
    ];
    if secure {
        parts.push("Secure".into());
    }
    parts.join("; ")
}

/// A `Set-Cookie` for something that is not a session.
///
/// Deliberately **not** `HttpOnly`: there is nothing to protect here, and the
/// distinction keeps the session-cookie helper above the only thing that
/// claims that flag. One year, because a colour scheme a visitor picked should
/// still be theirs on their next visit.
pub fn set_plain_cookie(name: &str, value: &str, secure: bool) -> String {
    let mut parts = vec![
        format!("{name}={value}"),
        "Path=/".to_string(),
        "SameSite=Lax".to_string(),
        format!("Max-Age={}", 365 * 86_400),
    ];
    if secure {
        parts.push("Secure".into());
    }
    parts.join("; ")
}

/// Which colour scheme this request should be rendered in.
///
/// Every page is server-rendered with the resolved class already on `<html>`,
/// because there is no script to put it there after the fact — see
/// `crate::view` for why. An unset or unrecognised cookie is light, which is
/// Vuuut's own default rather than the operating system's.
pub fn theme(headers: &HeaderMap) -> crate::view::Theme {
    cookie(headers, crate::view::THEME_COOKIE)
        .as_deref()
        .and_then(crate::view::Theme::parse)
        .unwrap_or_default()
}

/// The signed-in person, or an error. For what is about them: their name,
/// their password, the accounts they were let into.
pub async fn person(state: &AppState, headers: &HeaderMap) -> Result<Account> {
    let name = sessions::account_cookie_name(state.secure_cookies());
    let token = cookie(headers, name)
        .ok_or_else(|| ProError::Unauthorized("Please sign in.".into()))?;
    let id = sessions::resolve(&state.db, Subject::Account, &token).await?;
    let account = pro_db::accounts::get(&state.db, &id).await?;

    // A blocked account's existing sessions must stop working immediately,
    // not when their cookie happens to expire.
    if !account.is_active() {
        return Err(ProError::Forbidden(
            "This account has been suspended. Please contact support.".into(),
        ));
    }
    Ok(account)
}

/// The cookie that says in whose account somebody is working. It only
/// chooses: whether they may be there is looked up for every request.
pub const WORKING_IN: &str = "pro_account";

/// Somebody at work in an account: their own, or one they were let into.
///
/// It stands for that account wherever an [`Account`] is wanted. What is about
/// the person is in `me`.
#[derive(Debug, Clone)]
pub struct Acting {
    pub account: Account,
    pub me: Account,
    pub role: TeamRole,
    /// The sites they were let into and as what, when it is not all of them.
    pub only: Option<Vec<(String, TeamRole)>>,
    /// What the request at hand takes, checked again for the one site it is
    /// about.
    asked: Need,
    /// Whether there are other accounts they could work in.
    pub others: bool,
    /// Answers from support that nobody has read.
    pub answers: i64,
}

impl std::ops::Deref for Acting {
    type Target = Account;
    fn deref(&self) -> &Account {
        &self.account
    }
}

impl Acting {
    pub fn is_own(&self) -> bool {
        self.me.id == self.account.id
    }
    pub fn may(&self, need: Need) -> bool {
        self.role.may(need)
    }
    /// Who did it, for the audit trail.
    pub fn actor(&self) -> String {
        format!("account:{}", self.me.id)
    }
    pub fn sees(&self, tenant_id: &str) -> bool {
        self.role_at(tenant_id).is_some()
    }
    /// What they are on one site. `None` when it is not theirs to see.
    pub fn role_at(&self, tenant_id: &str) -> Option<TeamRole> {
        match &self.only {
            None => Some(self.role),
            Some(sites) => sites.iter().find(|(id, _)| id == tenant_id).map(|(_, r)| *r),
        }
    }
    /// Refuse a site they may not do this on.
    pub fn check_site(&self, tenant_id: &str) -> Result<()> {
        match self.role_at(tenant_id) {
            None => Err(ProError::NotFound("No such site.".into())),
            Some(role) if role.may(self.asked) => Ok(()),
            Some(role) => Err(self.refused(role)),
        }
    }
    fn refused(&self, role: TeamRole) -> ProError {
        ProError::Forbidden(format!("{} let you in as {}, and this takes more than that. Ask them to change it.", self.account.name, role.label().to_lowercase()))
    }
    /// Somebody in their own account, or a key of it.
    pub fn whole_account(me: Account) -> Acting {
        Acting { account: me.clone(), me, role: TeamRole::Owner, only: None, asked: Need::Own, others: false, answers: 0 }
    }
    /// The sites of the account that they may see.
    pub async fn sites(&self, state: &AppState) -> Result<Vec<pro_core::Tenant>> {
        let all = pro_db::tenants::list_for_account(&state.db, &self.account.id).await?;
        Ok(all.into_iter().filter(|t| self.sees(&t.id)).collect())
    }
    /// Refuse what is about the account and not about one site.
    pub fn whole(&self) -> Result<()> {
        if self.only.is_some() {
            return Err(ProError::Forbidden("You were let into one site here, not into the whole account.".into()));
        }
        Ok(())
    }
}

/// Whoever is signed in, in the account they are working in, when they may do
/// there what this takes.
pub async fn account(state: &AppState, headers: &HeaderMap, need: Need) -> Result<Acting> {
    let me = person(state, headers).await?;
    let places = pro_db::team::of_member(&state.db, &me.id).await?;
    let chosen = cookie(headers, WORKING_IN).filter(|id| *id != me.id);
    let here: Vec<_> = places.iter().filter(|m| Some(&m.account_id) == chosen.as_ref()).collect();
    let others = !places.is_empty();
    let mut acting = match here.first() {
        None => Acting { account: me.clone(), me, role: TeamRole::Owner, only: None, asked: need, others, answers: 0 },
        Some(first) => {
            // Somebody may be let into the account, or into several of its
            // sites. Being let into all of it counts for more.
            let whole = here.iter().find(|m| m.tenant_id.is_none());
            Acting {
                account: pro_db::accounts::get(&state.db, &first.account_id).await?,
                // On several sites, the most they are on any of them.
                role: whole.map_or(if here.iter().any(|m| m.role == TeamRole::Developer) { TeamRole::Developer } else { first.role }, |m| m.role),
                only: whole.is_none().then(|| here.iter().filter_map(|m| Some((m.tenant_id.clone()?, m.role))).collect()),
                asked: need,
                me,
                others,
                answers: 0,
            }
        }
    };
    if !acting.role.may(need) {
        return Err(acting.refused(acting.role));
    }
    if acting.only.is_none() {
        acting.answers = pro_db::help::unread(&state.db, &acting.account.id).await?;
    }
    Ok(acting)
}

/// Whether staff have to sign in with more than a password. Never on an
/// install on somebody's own computer.
pub fn staff_must(state: &AppState) -> bool {
    state.live().staff_two_step() && !state.config.host_is_local()
}

/// The signed-in operator, or an error.
pub async fn staff(state: &AppState, headers: &HeaderMap) -> Result<Staff> {
    let name = sessions::staff_cookie_name(state.secure_cookies());
    let token = cookie(headers, name)
        .ok_or_else(|| ProError::Unauthorized("Please sign in.".into()))?;
    let (id, strong) = sessions::resolve_strong(&state.db, Subject::Staff, &token).await?;
    if !strong && staff_must(state) {
        return Err(ProError::Unauthorized("Please sign in again, with two steps.".into()));
    }
    let staff = pro_db::staff::get(&state.db, &id).await?;
    if !staff.is_active() {
        return Err(ProError::Forbidden("This login has been disabled.".into()));
    }
    Ok(staff)
}

/// The signed-in operator, if they hold at least `needed`.
pub async fn staff_with(
    state: &AppState,
    headers: &HeaderMap,
    needed: StaffRole,
) -> Result<Staff> {
    let member = staff(state, headers).await?;
    if !member.can(needed) {
        return Err(ProError::Forbidden(format!(
            "This needs the {} role.",
            needed.label()
        )));
    }
    Ok(member)
}

/// Keep staff out of the parts of the console that are closed for them.
///
/// In one place and by address, so that a new screen in a part is closed with
/// it. The screens ask for the role on top, as they always did.
pub async fn area_gate(
    axum::extract::State(state): axum::extract::State<AppState>,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let path = request.uri().path().to_string();
    if let Some(area) = pro_core::Area::of(&path) {
        let get = matches!(*request.method(), axum::http::Method::GET | axum::http::Method::HEAD);
        // Somebody who is not signed in is sent to do so by the screen.
        if let Ok(member) = staff(&state, request.headers()).await {
            let needed = if pro_core::access::is_change(get, &path) { pro_core::Level::Change } else { pro_core::Level::Look };
            if member.level(area) < needed {
                let e = ProError::Forbidden(if member.sees(area) {
                    format!("You can look at “{}”, and not change it.", area.label())
                } else {
                    format!("“{}” is closed for you. An owner can open it on the Staff screen.", area.label())
                });
                return crate::reply::error_page(&state.chrome(request.headers()), &e);
            }
        }
    }
    crate::modules::PATH.scope(path, next.run(request)).await
}

/// A tenant this customer owns.
///
/// Every customer-facing handler that touches a site goes through here. The
/// ownership check is the authorisation: without it, a site id in a URL is
/// enough to act on somebody else's publication. It reports `404`, not `403`,
/// so a customer cannot learn which ids exist.
///
/// A staging copy is not one: what a subscriber does with it is offered on its
/// site's page, and as a site of its own it would be a second one for free.
pub async fn owned_tenant(
    state: &AppState,
    account: &Acting,
    tenant_id: &str,
) -> Result<pro_core::Tenant> {
    let tenant = owned_any(state, account, tenant_id).await?;
    if tenant.is_staging() {
        return Err(ProError::NotFound("No such site.".into()));
    }
    Ok(tenant)
}

/// The same, staging copies included.
pub async fn owned_any(
    state: &AppState,
    account: &Acting,
    tenant_id: &str,
) -> Result<pro_core::Tenant> {
    let tenant = pro_db::tenants::get(&state.db, tenant_id)
        .await
        .map_err(|_| ProError::NotFound("No such site.".into()))?;
    if tenant.account_id != account.id {
        return Err(ProError::NotFound("No such site.".into()));
    }
    account.check_site(&tenant.id)?;
    if tenant.status == pro_core::TenantStatus::Deleted {
        return Err(ProError::NotFound("This site has been deleted.".into()));
    }
    Ok(tenant)
}

/// Whether a request came from the same site.
///
/// Checked on every state-changing POST. `SameSite=Lax` on the session cookie
/// already blocks a cross-site form post from carrying the session, so this is
/// the second layer — and it is the one that still holds if a browser's
/// `SameSite` handling is absent or a future cookie change relaxes it.
///
/// `Origin` is preferred because it is simple and always present on a
/// cross-origin POST; `Referer` is the fallback for browsers that omit
/// `Origin` on same-origin requests. A request with *neither* is allowed, and
/// that is a deliberate judgement rather than an oversight: some privacy
/// tooling strips both, and refusing those would lock real customers out of
/// every form on the platform.
pub fn same_origin(headers: &HeaderMap, expected_host: &str) -> bool {
    let expected = pro_core::normalize_host(expected_host);

    if let Some(origin) = headers.get("origin").and_then(|v| v.to_str().ok()) {
        // A literal "null" origin is what a sandboxed iframe or a redirect
        // from another scheme sends; it is not this platform.
        if origin == "null" {
            return false;
        }
        return host_of(origin).map(|h| h == expected).unwrap_or(false);
    }
    if let Some(referer) = headers.get("referer").and_then(|v| v.to_str().ok()) {
        return host_of(referer).map(|h| h == expected).unwrap_or(false);
    }
    true
}

/// The host out of an absolute URL.
fn host_of(url: &str) -> Option<String> {
    let after_scheme = url.split("://").nth(1)?;
    let authority = after_scheme.split('/').next()?;
    Some(pro_core::normalize_host(authority))
}

/// The path the request came from, when that was a page on this platform.
///
/// Only for coming back to where somebody already was — the appearance
/// switcher, which has no session to protect and no state of its own. Never
/// trust it for anything a cross-site page could exploit by setting it.
///
/// `Referrer-Policy: strict-origin-when-cross-origin` (see [`crate::reply`])
/// sends the full URL on a same-origin request and only the bare origin
/// cross-site, so a path arrives here only from one of our own pages. The host
/// is checked regardless, and the fragment and the scheme-relative `//host`
/// form are both dropped, so what comes back is always a path on this site.
pub fn local_path_from_referer(headers: &HeaderMap, expected_host: &str) -> Option<String> {
    let referer = headers.get("referer").and_then(|v| v.to_str().ok())?;
    if host_of(referer)? != pro_core::normalize_host(expected_host) {
        return None;
    }
    // Everything from the authority's first `/` on — the path and the query,
    // with any fragment cut off.
    let after_scheme = referer.split("://").nth(1)?;
    let path = &after_scheme[after_scheme.find('/')?..];
    let path = path.split('#').next()?;
    if path.starts_with('/') && !path.starts_with("//") {
        Some(path.to_string())
    } else {
        None
    }
}

/// Refuse a cross-site POST.
pub fn require_same_origin(headers: &HeaderMap, expected_host: &str) -> Result<()> {
    if same_origin(headers, expected_host) {
        Ok(())
    } else {
        Err(ProError::Forbidden(
            "That request did not come from this site. Please reload and try again.".into(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::{HeaderMap, HeaderValue};

    fn with_cookie(value: &str) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert(axum::http::header::COOKIE, HeaderValue::from_str(value).unwrap());
        h
    }

    #[test]
    fn reads_one_cookie_from_many() {
        let h = with_cookie("a=1; pro_session=abc123; b=2");
        assert_eq!(cookie(&h, "pro_session").as_deref(), Some("abc123"));
        assert_eq!(cookie(&h, "a").as_deref(), Some("1"));
        assert_eq!(cookie(&h, "missing"), None);
        assert_eq!(cookie(&HeaderMap::new(), "pro_session"), None);
    }

    /// A session token is hex, but a cookie value may generally contain `=`
    /// — only the first one separates name from value.
    #[test]
    fn a_value_may_contain_equals() {
        let h = with_cookie("token=abc=def==");
        assert_eq!(cookie(&h, "token").as_deref(), Some("abc=def=="));
    }

    /// The two panels use different cookie names, so a browser signed into
    /// both never presents one where the other is read.
    #[test]
    fn the_two_populations_use_different_cookies() {
        let h = with_cookie("pro_session=customer; pro_staff=operator");
        assert_eq!(cookie(&h, "pro_session").as_deref(), Some("customer"));
        assert_eq!(cookie(&h, "pro_staff").as_deref(), Some("operator"));
    }

    /// HttpOnly keeps a token away from JavaScript, so an XSS cannot read a
    /// session out.
    #[test]
    fn session_cookies_are_httponly_and_lax() {
        let c = set_cookie("pro_session", "tok", true, 30);
        assert!(c.contains("HttpOnly"));
        assert!(c.contains("SameSite=Lax"));
        assert!(c.contains("Secure"));
        assert!(c.contains("Path=/"));
        assert!(c.contains("Max-Age=2592000"));
    }

    /// `Secure` cannot be set on plain HTTP, or the browser drops the cookie
    /// and nobody can sign in locally.
    #[test]
    fn no_secure_flag_on_plain_http() {
        let c = set_cookie("pro_session", "tok", false, 30);
        assert!(!c.contains("Secure"));
        assert!(c.contains("HttpOnly"));
    }

    #[test]
    fn clearing_expires_immediately() {
        let c = clear_cookie("pro_session", true);
        assert!(c.contains("Max-Age=0"));
        assert!(c.starts_with("pro_session="));
    }

    /// The CSRF check: a form posted from another site must not act.
    #[test]
    fn rejects_a_cross_site_origin() {
        let mut h = HeaderMap::new();
        h.insert("origin", HeaderValue::from_static("https://evil.example"));
        assert!(!same_origin(&h, "pro.example.com"));
        assert!(require_same_origin(&h, "pro.example.com").is_err());
    }

    #[test]
    fn accepts_a_same_site_origin() {
        let mut h = HeaderMap::new();
        h.insert("origin", HeaderValue::from_static("https://pro.example.com"));
        assert!(same_origin(&h, "pro.example.com"));

        // A port on either side must not change the decision.
        let mut ported = HeaderMap::new();
        ported.insert("origin", HeaderValue::from_static("http://pro.localhost:8080"));
        assert!(same_origin(&ported, "pro.localhost"));
        assert!(same_origin(&ported, "pro.localhost:8080"));
    }

    /// A sandboxed iframe sends `Origin: null`, which is not this platform.
    #[test]
    fn rejects_a_null_origin() {
        let mut h = HeaderMap::new();
        h.insert("origin", HeaderValue::from_static("null"));
        assert!(!same_origin(&h, "pro.example.com"));
    }

    #[test]
    fn falls_back_to_the_referer() {
        let mut same = HeaderMap::new();
        same.insert("referer", HeaderValue::from_static("https://pro.example.com/dashboard"));
        assert!(same_origin(&same, "pro.example.com"));

        let mut other = HeaderMap::new();
        other.insert("referer", HeaderValue::from_static("https://evil.example/page"));
        assert!(!same_origin(&other, "pro.example.com"));
    }

    /// Origin wins over Referer when both are present, since Referer can be
    /// truncated to an origin by a referrer policy.
    #[test]
    fn origin_takes_precedence_over_referer() {
        let mut h = HeaderMap::new();
        h.insert("origin", HeaderValue::from_static("https://evil.example"));
        h.insert("referer", HeaderValue::from_static("https://pro.example.com/x"));
        assert!(!same_origin(&h, "pro.example.com"));
    }

    /// Neither header is allowed through on purpose: some privacy tooling
    /// strips both, and the session cookie's SameSite=Lax is what carries the
    /// protection in that case.
    #[test]
    fn allows_a_request_with_no_origin_information() {
        assert!(same_origin(&HeaderMap::new(), "pro.example.com"));
    }

    #[test]
    fn a_malformed_origin_is_not_trusted() {
        let mut h = HeaderMap::new();
        h.insert("origin", HeaderValue::from_static("not-a-url"));
        assert!(!same_origin(&h, "pro.example.com"));
    }

    /// A site id in a URL must not be enough to act on somebody else's
    /// publication, and the refusal must not reveal that the id exists.
    #[tokio::test]
    async fn ownership_is_enforced_and_does_not_leak() {
        let pool = pro_db::open_in_memory().await.unwrap();
        let mine = pro_db::accounts::create(&pool, "me@example.com", "Me", "h").await.unwrap();
        let theirs = pro_db::accounts::create(&pool, "them@example.com", "Them", "h").await.unwrap();
        let their_site = pro_db::tenants::create(
            &pool, &theirs.id, "theirs", "Theirs", "starter", "2026-01-01T00:00:00Z", 21000, 21010,
        )
        .await
        .unwrap();

        let state = AppState {
            db: pool.clone(),
            config: {
                let mut c: pro_core::Config = serde_json::from_value(serde_json::json!({
                    "url": "http://pro.localhost:8080",
                    "subdomainBase": "localhost",
                    "paths": { "vuuutBinary": "/bin/sh" },
                }))
                .unwrap();
                c.plans = pro_core::plans::default_plans();
                std::sync::Arc::new(c)
            },
            settings: {
                let mut c: pro_core::Config = serde_json::from_value(serde_json::json!({
                    "url": "http://pro.localhost:8080",
                    "subdomainBase": "localhost",
                }))
                .unwrap();
                c.plans = pro_core::plans::default_plans();
                std::sync::Arc::new(
                    pro_db::SettingsStore::load(&pool, std::sync::Arc::new(c)).await.unwrap(),
                )
            },
            supervisor: {
                let mut c: pro_core::Config = serde_json::from_value(serde_json::json!({
                    "url": "http://pro.localhost:8080",
                    "subdomainBase": "localhost",
                    "paths": { "vuuutBinary": "/bin/sh" },
                }))
                .unwrap();
                c.plans = pro_core::plans::default_plans();
                std::sync::Arc::new(
                    pro_supervisor::Supervisor::new(std::sync::Arc::new(c)).unwrap(),
                )
            },
            hosts: std::sync::Arc::new(pro_proxy::Router::new(
                "pro.localhost".into(),
                "localhost".into(),
            )),
            forwarder: pro_proxy::Forwarder::new(),
            throttle: std::sync::Arc::new(crate::throttle::Throttle::default()),
            proxies: Default::default(),
            certs: Default::default(),
            metering: Default::default(),
            tools: Default::default(),
            role: Default::default(),
        };

        let mine = Acting::whole_account(mine);
        let err = owned_tenant(&state, &mine, &their_site.id).await.unwrap_err();
        assert_eq!(err.status(), 404, "must not be 403, which would confirm it exists");

        // And the owner can reach their own.
        let my_site = pro_db::tenants::create(
            &pool, &mine.id, "mine", "Mine", "starter", "2026-01-01T00:00:00Z", 21000, 21010,
        )
        .await
        .unwrap();
        assert_eq!(owned_tenant(&state, &mine, &my_site.id).await.unwrap().id, my_site.id);

        // A deleted site is gone from the customer's view.
        pro_db::tenants::mark_deleted(&pool, &my_site.id).await.unwrap();
        assert_eq!(owned_tenant(&state, &mine, &my_site.id).await.unwrap_err().status(), 404);
    }
}
