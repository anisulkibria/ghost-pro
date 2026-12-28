//! The API at `/api/v1`, and the screens where its keys and webhooks are
//! made. A key belongs to one account and reaches its sites; the owner's
//! reach every site of the platform.
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::Response;
use pro_core::{Account, Need, ProError, Result, StaffRole, Tenant, TenantStatus};
use pro_db::api as rows;
use serde_json::{json, Value};
use std::collections::HashMap;

use crate::auth::{self, Acting};
use crate::client_ip::ClientAddr;
use crate::here::{Fields, Side};
use crate::reply::{self, redirect_with};
use crate::state::AppState;
use crate::throttle;
use crate::view::{self, attr, esc, Flash, PillKind};

// ---------------------------------------------------------------------------
// The API
// ---------------------------------------------------------------------------

struct Caller {
    key: rows::Key,
    /// `None` is the owner's.
    account: Option<Account>,
}

impl Caller {
    async fn of(state: &AppState, headers: &HeaderMap, client: ClientAddr, right: &str) -> Result<Caller> {
        let wrong = throttle::ip_keys("api-wrong", state.visitor_ip(headers, client), throttle::SIGNIN_IP);
        state.throttle.check(&wrong)?;
        let refused = || ProError::Unauthorized("Send a key that works: “Authorization: Bearer vp_…”.".into());
        let token = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("Bearer ")).map(str::trim).ok_or_else(refused)?;
        let Some(key) = rows::find_key(&state.db, token).await? else {
            state.throttle.count(&wrong);
            return Err(refused());
        };
        state.throttle.take(&[(format!("api:{}", key.id), throttle::API)])?;
        let account = match &key.account_id {
            Some(id) => {
                let a = pro_db::accounts::get(&state.db, id).await?;
                if !a.is_active() {
                    return Err(ProError::Forbidden("This account is closed.".into()));
                }
                Some(a)
            }
            None => {
                // It can do what its maker can, and no longer than they can.
                let maker = pro_db::staff::get(&state.db, key.made_by.trim_start_matches("staff:")).await.map_err(|_| refused())?;
                if !maker.can(StaffRole::Owner) {
                    return Err(refused());
                }
                None
            }
        };
        if !key.may(right) {
            return Err(ProError::Forbidden(format!("This key may not do that. It needs the right “{right}”.")));
        }
        Ok(Caller { key, account })
    }

    fn actor(&self) -> String {
        format!("key:{}", self.key.id)
    }

    fn reaches(&self, t: &Tenant) -> bool {
        self.account.as_ref().is_none_or(|a| a.id == t.account_id)
            && self.key.tenant_id.as_ref().is_none_or(|id| *id == t.id)
            && !t.is_staging()
            && t.status != TenantStatus::Deleted
    }

    /// A site by its id or its address on the platform.
    async fn site(&self, state: &AppState, name: &str) -> Result<Tenant> {
        let found = match pro_db::tenants::get(&state.db, name).await {
            Ok(t) => Some(t),
            Err(ProError::NotFound(_)) => pro_db::tenants::find_by_slug(&state.db, name).await?,
            Err(e) => return Err(e),
        };
        found.filter(|t| self.reaches(t)).ok_or_else(|| ProError::NotFound("No such site.".into()))
    }

    async fn note(&self, state: &AppState, action: &str, t: &Tenant, meta: Value) {
        pro_db::audit::record(&state.db, &self.actor(), action, Some(&t.id), Some(&t.account_id), meta).await;
    }
}

fn is_up(t: &Tenant) -> Result<()> {
    if t.status != TenantStatus::Active {
        return Err(ProError::BadRequest(format!("The site has to be up for that. It is: {}.", t.status.label().to_lowercase())));
    }
    Ok(())
}

async fn site_json(state: &AppState, t: &Tenant) -> Result<Value> {
    let host = crate::own::host_of(state, t).await?;
    let version = match &t.version_id {
        Some(id) => pro_db::versions::get(&state.db, id).await.map(|v| v.label()).ok(),
        None => pro_db::storage::report(&state.db, &t.id).await?.and_then(|(r, _)| r["version"].as_str().map(String::from)),
    };
    Ok(json!({
        "id": t.id, "address": t.slug, "name": t.name, "url": state.config.public_origin(&host), "status": t.status.as_str(),
        "running": state.supervisor.is_running(&t.id), "plan": t.plan_slug, "version": version, "storage_bytes": t.storage_bytes,
        "created_at": t.created_at, "last_visit_at": t.last_request_at, "suspended_reason": t.suspended_reason, "delete_after": t.delete_after,
    }))
}

fn backup_json(b: &pro_db::backups::Backup) -> Value {
    json!({"id": b.id, "reason": b.reason, "size_bytes": b.size_bytes, "created_at": b.created_at, "copied_away": b.remote_at.is_some()})
}

fn domain_json(d: &pro_core::Domain) -> Value {
    json!({"id": d.id, "domain": d.domain, "status": d.status.as_str(), "primary": d.is_primary, "built_in": d.kind == pro_core::DomainKind::Subdomain, "problem": d.last_error})
}

fn done(status: StatusCode, result: Result<Value>) -> Response {
    let mut response = match result {
        Ok(v) => reply::json(status, v),
        Err(e) => reply::json_error(&e),
    };
    response.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// Every handler of the API begins the same way.
macro_rules! endpoint {
    ($(#[$doc:meta])* $name:ident, $right:literal, $status:expr, |$state:ident, $caller:ident| $body:expr) => {
        $(#[$doc])*
        pub async fn $name(State($state): State<AppState>, headers: HeaderMap, client: ClientAddr) -> Response {
            done($status, async { let $caller = Caller::of(&$state, &headers, client, $right).await?; $body }.await)
        }
    };
    ($(#[$doc:meta])* $name:ident, $right:literal, $status:expr, |$state:ident, $caller:ident, $site:ident| $body:expr) => {
        $(#[$doc])*
        pub async fn $name(State($state): State<AppState>, headers: HeaderMap, client: ClientAddr, Path(site): Path<String>) -> Response {
            done($status, async {
                let $caller = Caller::of(&$state, &headers, client, $right).await?;
                let $site = $caller.site(&$state, &site).await?;
                $body
            }.await)
        }
    };
}

endpoint!(
    /// `GET /api/v1/me`
    me, "read", StatusCode::OK, |state, c| Ok(json!({
        "account": c.account.as_ref().map(|a| json!({"name": a.name, "email": a.email})),
        "every_site": c.account.is_none(), "only_site": c.key.tenant_id, "rights": c.key.rights, "key": c.key.name, "expires_at": c.key.expires_at,
        "platform": state.platform_name(),
    }))
);

endpoint!(
    /// `GET /api/v1/plans`
    plans, "read", StatusCode::OK, |state, _c| Ok(json!({
        "plans": state.live().purchasable_plans().iter().map(|p| json!({"slug": p.slug, "name": p.name, "price_cents": p.price_cents, "currency": p.currency, "interval": p.interval})).collect::<Vec<_>>(),
    }))
);

endpoint!(
    /// `GET /api/v1/sites`
    sites, "read", StatusCode::OK, |state, c| {
        let all = match &c.account {
            Some(a) => pro_db::tenants::list_for_account(&state.db, &a.id).await?,
            None => pro_db::tenants::list(&state.db, None, None, 100_000, 0).await?,
        };
        let mut out = Vec::new();
        for t in all.iter().filter(|t| c.reaches(t)) {
            out.push(site_json(&state, t).await?);
        }
        Ok(json!({"sites": out}))
    }
);

endpoint!(
    /// `GET /api/v1/sites/{site}`
    site, "read", StatusCode::OK, |state, _c, t| Ok(json!({"site": site_json(&state, &t).await?}))
);

endpoint!(
    /// `POST /api/v1/sites/{site}/restart`
    restart, "sites", StatusCode::OK, |state, c, t| {
        is_up(&t)?;
        state.supervisor.restart(&t).await?;
        c.note(&state, "tenant.restarted", &t, json!({})).await;
        Ok(json!({"site": site_json(&state, &t).await?}))
    }
);

endpoint!(
    /// `POST /api/v1/sites/{site}/update`
    update, "sites", StatusCode::ACCEPTED, |state, c, t| {
        is_up(&t)?;
        let to = crate::versions::ask_update(&state, &t).await?;
        c.note(&state, "tenant.update_asked", &t, json!({"version": to})).await;
        Ok(json!({"updating_to": to}))
    }
);

endpoint!(
    /// `GET /api/v1/sites/{site}/backups`
    backups, "read", StatusCode::OK, |state, _c, t| Ok(json!({
        "backups": pro_db::backups::list_for_tenant(&state.db, &t.id, 200).await?.iter().map(backup_json).collect::<Vec<_>>(),
    }))
);

endpoint!(
    /// `POST /api/v1/sites/{site}/backups`
    back_up, "backups", StatusCode::ACCEPTED, |state, _c, t| {
        is_up(&t)?;
        let queued = pro_db::jobs::enqueue_unique(&state.db, "backup_tenant", Some(&t.id), json!({"reason": "manual"})).await?;
        Ok(json!({"started": queued.is_some(), "message": if queued.is_some() { "The backup has begun." } else { "A backup is being made already." }}))
    }
);

endpoint!(
    /// `GET /api/v1/sites/{site}/domains`
    domains, "read", StatusCode::OK, |state, _c, t| Ok(json!({
        "domains": pro_db::domains::list_for_tenant(&state.db, &t.id).await?.iter().map(domain_json).collect::<Vec<_>>(),
    }))
);

endpoint!(
    /// `DELETE /api/v1/sites/{site}`: kept for 30 days, like in the dashboard.
    delete, "delete", StatusCode::ACCEPTED, |state, c, t| {
        if t.status == TenantStatus::PendingDeletion {
            return Err(ProError::Conflict("The site is being deleted already.".into()));
        }
        is_up(&t)?;
        pro_db::jobs::enqueue(&state.db, "backup_tenant", Some(&t.id), json!({"reason": "pre_delete"})).await?;
        pro_db::tenants::schedule_deletion(&state.db, &t.id, 30).await?;
        c.note(&state, "tenant.deletion_scheduled", &t, json!({"grace_days": 30})).await;
        let t = pro_db::tenants::get(&state.db, &t.id).await?;
        Ok(json!({"site": site_json(&state, &t).await?}))
    }
);

fn body(text: &str) -> Result<Value> {
    if text.trim().is_empty() {
        return Ok(json!({}));
    }
    serde_json::from_str(text).map_err(|e| ProError::BadRequest(format!("The body is not JSON: {e}.")))
}

/// `POST /api/v1/sites`
pub async fn create(State(state): State<AppState>, headers: HeaderMap, client: ClientAddr, text: String) -> Response {
    done(StatusCode::CREATED, async {
        let c = Caller::of(&state, &headers, client, "sites").await?;
        if c.key.tenant_id.is_some() {
            return Err(ProError::Forbidden("This key is for one site only.".into()));
        }
        let v = body(&text)?;
        let get = |k: &str| v[k].as_str().map(str::trim).unwrap_or("").to_string();
        let owner = |k: &str| v["owner"][k].as_str().map(str::trim).unwrap_or("").to_string();
        let (t, more) = match &c.account {
            Some(a) => {
                let a = Acting::whole_account(a.clone());
                let form = Fields::from([
                    ("title", get("name")), ("slug", get("address")), ("plan", get("plan")),
                    ("owner_name", if owner("name").is_empty() { a.name.clone() } else { owner("name") }),
                    ("owner_email", if owner("email").is_empty() { a.email.clone() } else { owner("email") }),
                    ("owner_password", v["owner"]["password"].as_str().unwrap_or("").to_string()),
                ]);
                if form.raw("owner_password").chars().count() < 10 {
                    return Err(ProError::BadRequest("Send “owner.password” with at least 10 characters. It signs you in to the site's admin.".into()));
                }
                let made = crate::dashboard::make_site(&state, &a, &form, &c.actor()).await?;
                let pay = made.pay.is_some();
                let t = made.tenant;
                (t, if pay { json!({"pay_at": state.url("/dashboard/billing")}) } else { json!({}) })
            }
            None => {
                let theme = match get("theme") {
                    t if t.is_empty() => crate::own::themes(&state).await.first().map(|t| t.slug.clone()).unwrap_or_default(),
                    t => t,
                };
                let t = crate::own::start(&state, crate::own::Wanted {
                    title: get("name"),
                    slug: get("address").to_lowercase(),
                    purpose: Some(pro_core::Purpose::parse(&get("purpose")).unwrap_or(pro_core::Purpose::Website)),
                    theme,
                    content: if v["demo_content"] == true { pro_provision::build::Content::ThemeDemo } else { Default::default() },
                    owner_name: owner("name"),
                    owner_email: owner("email"),
                    password: v["owner"]["password"].as_str().unwrap_or("").to_string(),
                    ..Default::default()
                }, &c.actor()).await?;
                (t, json!({}))
            }
        };
        let mut out = json!({"site": site_json(&state, &t).await?});
        for (k, v) in more.as_object().into_iter().flatten() {
            out[k] = v.clone();
        }
        Ok(out)
    }.await)
}

/// `GET /api/v1/sites/{site}/backups/{backup}`: the file.
pub async fn download(State(state): State<AppState>, headers: HeaderMap, client: ClientAddr, Path((site, backup)): Path<(String, String)>) -> Response {
    let result = async {
        let c = Caller::of(&state, &headers, client, "backups").await?;
        let t = c.site(&state, &site).await?;
        let (b, file) = crate::open_backup(&state, &t.id, &backup).await?;
        c.note(&state, "tenant.backup_downloaded", &t, json!({"backup": b.id})).await;
        Ok::<_, ProError>(reply::download(&format!("{}-{}.zip", t.slug, b.created_at.replace(':', "")), file).await)
    }
    .await;
    result.unwrap_or_else(|e| reply::json_error(&e))
}

/// `POST /api/v1/sites/{site}/domains`
pub async fn add_domain(State(state): State<AppState>, headers: HeaderMap, client: ClientAddr, Path(site): Path<String>, text: String) -> Response {
    done(StatusCode::CREATED, async {
        let c = Caller::of(&state, &headers, client, "domains").await?;
        let t = c.site(&state, &site).await?;
        is_up(&t)?;
        let v = body(&text)?;
        let (d, twin) = crate::dashboard::attach_with(&state, &t, v["domain"].as_str().unwrap_or(""), v["www"] == true, &c.actor()).await?;
        let dns = [Some(&d), twin.as_ref()].into_iter().flatten()
            .flat_map(|d| pro_proxy::dns::instructions(&d.domain, &d.verification_token, &crate::domain_expectation(&state)).records);
        let records: Vec<Value> = dns.map(|r| json!({"type": r.kind, "name": r.name, "value": r.value, "note": r.note})).collect();
        Ok(json!({"domain": domain_json(&d), "dns": records}))
    }.await)
}

/// `POST /api/v1/sites/{site}/domains/{domain}/check`
pub async fn check_domain(State(state): State<AppState>, headers: HeaderMap, client: ClientAddr, Path((site, domain)): Path<(String, String)>) -> Response {
    done(StatusCode::OK, async {
        let c = Caller::of(&state, &headers, client, "domains").await?;
        let t = c.site(&state, &site).await?;
        let d = find_domain(&state, &t, &domain).await?;
        crate::verify_domain_now(&state, &d).await?;
        Ok(json!({"domain": domain_json(&pro_db::domains::get(&state.db, &d.id).await?)}))
    }.await)
}

/// `POST /api/v1/sites/{site}/domains/{domain}/www`
pub async fn choose_www(State(state): State<AppState>, headers: HeaderMap, client: ClientAddr, Path((site, domain)): Path<(String, String)>, text: String) -> Response {
    done(StatusCode::OK, async {
        let c = Caller::of(&state, &headers, client, "domains").await?;
        let t = c.site(&state, &site).await?;
        let d = find_domain(&state, &t, &domain).await?;
        let www = body(&text)?["www"].as_bool().ok_or_else(|| ProError::BadRequest("Send www: true for the address with www, false for the one without.".into()))?;
        let chosen = crate::www::choose(&state, &t, &d.id, www, &c.actor()).await?;
        let all = pro_db::domains::list_for_tenant(&state.db, &t.id).await?;
        Ok(json!({"message": chosen.says(), "domains": all.iter().map(domain_json).collect::<Vec<_>>()}))
    }.await)
}

/// `DELETE /api/v1/sites/{site}/domains/{domain}`
pub async fn remove_domain(State(state): State<AppState>, headers: HeaderMap, client: ClientAddr, Path((site, domain)): Path<(String, String)>) -> Response {
    done(StatusCode::OK, async {
        let c = Caller::of(&state, &headers, client, "domains").await?;
        let t = c.site(&state, &site).await?;
        let d = find_domain(&state, &t, &domain).await?;
        if d.kind == pro_core::DomainKind::Subdomain {
            return Err(ProError::BadRequest("A site always keeps its built-in address.".into()));
        }
        crate::domains::detach(&state, &t, &d.id, &c.actor()).await?;
        Ok(json!({"removed": d.domain}))
    }.await)
}

/// By its id or its name.
async fn find_domain(state: &AppState, t: &Tenant, name: &str) -> Result<pro_core::Domain> {
    pro_db::domains::list_for_tenant(&state.db, &t.id).await?.into_iter().find(|d| d.id == name || d.domain.eq_ignore_ascii_case(name)).ok_or_else(|| ProError::NotFound("No such domain on this site.".into()))
}

/// Anything else under `/api/v1`.
pub async fn nothing() -> Response {
    reply::json_error(&ProError::NotFound("No such address in the API. See /dashboard/api/guide for what there is.".into()))
}

// ---------------------------------------------------------------------------
// The screens
// ---------------------------------------------------------------------------

/// Whoever may make keys here, and for which account. Staff need to be an
/// owner: such a key reaches every customer's site.
enum Maker {
    Staff(Box<pro_core::Staff>),
    Customer(Box<Acting>),
}

impl Maker {
    async fn of(state: &AppState, headers: &HeaderMap, side: Side) -> Result<Maker> {
        Ok(match side {
            Side::Owner => Maker::Staff(Box::new(auth::staff_with(state, headers, StaffRole::Owner).await?)),
            Side::Customer => {
                let a = auth::account(state, headers, Need::Own).await?;
                a.whole()?;
                Maker::Customer(Box::new(a))
            }
        })
    }
    fn account(&self) -> Option<&str> {
        match self {
            Maker::Staff(_) => None,
            Maker::Customer(a) => Some(&a.account.id),
        }
    }
    fn actor(&self) -> String {
        match self {
            Maker::Staff(s) => format!("staff:{}", s.id),
            Maker::Customer(a) => a.actor(),
        }
    }
    fn page(&self, state: &AppState, headers: &HeaderMap, title: &str, flash: Option<&Flash>, body: &str) -> Response {
        let theme = auth::theme(headers);
        let mut r = match self {
            Maker::Staff(s) => crate::console::shell(state, theme, title, crate::console::Tab::Api, s, flash, body),
            Maker::Customer(a) => crate::dashboard::shell(state, theme, title, crate::dashboard::Tab::Account, a, flash, body),
        };
        r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        r
    }
    async fn note(&self, state: &AppState, action: &str, meta: Value) {
        pro_db::audit::record(&state.db, &self.actor(), action, None, self.account(), meta).await;
    }
}

fn root(side: Side) -> &'static str {
    if side == Side::Owner { "/owner/api" } else { "/dashboard/api" }
}

/// `GET …/api`.
pub async fn page(side: Side, State(state): State<AppState>, headers: HeaderMap, Query(query): Query<HashMap<String, String>>) -> Response {
    reply::or_page_or_signin(side.sign_in(), &state.chrome(&headers), async {
        let who = Maker::of(&state, &headers, side).await?;
        let at = root(side);
        let sites = match &who {
            Maker::Customer(a) => a.sites(&state).await?,
            Maker::Staff(_) => Vec::new(),
        };
        let mut out = head(side, 0, "Keys", if side == Side::Owner { "Run the platform from your own programs. These keys reach every site." } else { "Work with your sites from your own programs." });

        let lines: String = rows::keys(&state.db, who.account()).await?.iter().map(|k| format!(
            r#"<tr><td><span class="lead">{}</span><span class="sub mono">vp_…{}</span></td><td class="wrap">{}{}</td><td class="muted">{}</td><td class="muted">{}</td><td class="end">{}</td></tr>"#,
            esc(&k.name), esc(&k.hint), esc(&k.rights.join(", ")),
            k.tenant_id.as_ref().map(|id| format!(r#"<span class="sub">Only {}</span>"#, esc(sites.iter().find(|t| t.id == *id).map(|t| t.name.as_str()).unwrap_or("a deleted site")))).unwrap_or_default(),
            match &k.expires_at { Some(e) if pro_core::has_passed(Some(e)) => "Has ended".into(), Some(e) => format!("Until {}", esc(&view::when(Some(e)))), None => "No end".into() },
            match &k.last_used_at { Some(u) => format!("Used {}", esc(&view::when(Some(u)))), None => "Not used yet".into() },
            view::action_button(&format!("{at}/keys/{}/remove", k.id), "Remove", "text danger small", Some("Remove this key?|What uses it stops working at once.")),
        )).collect();
        out.push_str(&view::table(&["Key", "May", "", "", "end:"], &if lines.is_empty() { view::empty_row(5, "No keys yet.") } else { lines }));
        let rights: String = rows::RIGHTS.iter().map(|(k, about)| format!(r#"<label class="check"><input type="checkbox" name="right-{k}" value="1"{}> <span><b>{k}</b> {about}</span></label>"#, view::flag("checked", *k == "read"))).collect();
        let only: String = std::iter::once(r#"<option value="">Every site</option>"#.to_string()).chain(sites.iter().map(|t| format!(r#"<option value="{}">Only {}</option>"#, attr(&t.id), esc(&t.name)))).collect();
        out.push_str(&format!(
            r#"<form method="post" action="{at}/keys"><div class="card padded"><p class="card-title">New key</p>{}<div class="checks">{rights}</div><button class="btn" type="submit">Make the key</button></div></form>"#,
            view::grid(&[view::field_full("name", "Name", "text", "", Some("What uses it, such as “Nightly backup script”."), r#" required maxlength="100""#),
            view::select("days", "Works for", r#"<option value="90">90 days</option><option value="365">A year</option><option value="30">30 days</option><option value="">Until it is removed</option>"#, None, false),
            if side == Side::Customer { view::select("site", "Reaches", &only, None, false) } else { String::new() }]),
        ));

        Ok(who.page(&state, &headers, "API", Flash::from_query(&query).as_ref(), &out))
    }.await)
}

/// The heading of the three pages about the API. In the console the bar over
/// it leads to the others; in a customer's dashboard these tabs do.
fn head(side: Side, on: usize, title: &str, sub: &str) -> String {
    let mut out = view::page_head(title, sub, "");
    if side == Side::Customer {
        let at = root(side);
        out.push_str(&view::seg_bar(&[(at.to_string(), "Keys".into(), None, on == 0), (format!("{at}/webhooks"), "Webhooks".into(), None, on == 1), (format!("{at}/guide"), "How it works".into(), None, on == 2)]));
    }
    out
}

/// `GET …/api/webhooks`.
pub async fn webhooks_page(side: Side, State(state): State<AppState>, headers: HeaderMap, Query(query): Query<HashMap<String, String>>) -> Response {
    reply::or_page_or_signin(side.sign_in(), &state.chrome(&headers), async {
        let who = Maker::of(&state, &headers, side).await?;
        let at = root(side);
        let mut out = head(side, 1, "Webhooks", "Your own server is told when something happens to a site.");
        let mut lines = String::new();
        for h in rows::hooks(&state.db, who.account()).await? {
            lines.push_str(&format!(
                r#"<tr><td class="wrap"><a class="lead mono" href="{at}/webhooks/{}">{}</a></td><td class="wrap">{}</td><td>{}</td><td class="end">{}{}</td></tr>"#,
                attr(&h.id), esc(&h.url), esc(&if h.events == "*" { "Everything".to_string() } else { h.events.replace(',', ", ") }),
                if h.is_on { view::status_pill("On", PillKind::Ok) } else if h.failures >= rows::GIVE_UP { view::status_pill("Off, nobody answered", PillKind::Bad) } else { view::status_pill("Off", PillKind::Idle) },
                view::action_button(&format!("{at}/hooks/{}/{}", h.id, if h.is_on { "off" } else { "on" }), if h.is_on { "Switch off" } else { "Switch on" }, "text small", None),
                view::action_button(&format!("{at}/hooks/{}/remove", h.id), "Remove", "text danger small", Some("Remove this address?|It is not told about anything any more.")),
            ));
        }
        out.push_str(&view::table(&["Address", "Told about", "", "end:"], &if lines.is_empty() { view::empty_row(4, "No addresses yet.") } else { lines }));
        let events: String = rows::EVENTS.iter().map(|(k, about)| format!(r#"<label class="check"><input type="checkbox" name="event-{k}" value="1" checked> <span><b>{k}</b> {about}</span></label>"#)).collect();
        out.push_str(&format!(
            r#"<form method="post" action="{at}/hooks"><div class="card padded"><p class="card-title">New address</p>{}<div class="checks">{events}</div><button class="btn" type="submit">Add the address</button></div></form>"#,
            view::field_full("url", "Address", "url", "", Some("We send a POST with JSON there, and try again for some hours when it does not answer."), r#" required maxlength="900" placeholder="https://""#),
        ));
        Ok(who.page(&state, &headers, "Webhooks", Flash::from_query(&query).as_ref(), &out))
    }.await)
}

/// `GET …/api/guide`.
pub async fn guide_page(side: Side, State(state): State<AppState>, headers: HeaderMap) -> Response {
    reply::or_page_or_signin(side.sign_in(), &state.chrome(&headers), async {
        let who = Maker::of(&state, &headers, side).await?;
        let out = head(side, 2, "How it works", "Every address, what a key needs for it, and the same from a terminal.") + &manual(&state, side);
        Ok(who.page(&state, &headers, "How the API works", None, &out))
    }.await)
}

/// How to use it.
fn manual(state: &AppState, side: Side) -> String {
    let base = state.url("/api/v1");
    let lines: String = [
        ("GET", "/me", "read", "What the key is and may do"),
        ("GET", "/plans", "read", "The plans a site can be made on"),
        ("GET", "/sites", "read", "Every site"),
        ("POST", "/sites", "sites", if side == Side::Owner { "Make a site of your own: name, address, theme, owner" } else { "Make a site: name, address, plan, owner" }),
        ("GET", "/sites/{site}", "read", "One site, by its id or address"),
        ("DELETE", "/sites/{site}", "delete", "Delete it. It is kept for 30 days"),
        ("POST", "/sites/{site}/restart", "sites", "Restart it"),
        ("POST", "/sites/{site}/update", "sites", "Bring it to the newest version, after a backup"),
        ("GET", "/sites/{site}/backups", "read", "Its backups"),
        ("POST", "/sites/{site}/backups", "backups", "Make one now"),
        ("GET", "/sites/{site}/backups/{backup}", "backups", "Download one"),
        ("GET", "/sites/{site}/domains", "read", "Its domains"),
        ("POST", "/sites/{site}/domains", "domains", "Add one: domain, and www: true for the same with or without www, which then leads to it. The answer has the DNS records to set"),
        ("POST", "/sites/{site}/domains/{domain}/check", "domains", "Look at its DNS now"),
        ("POST", "/sites/{site}/domains/{domain}/www", "domains", "Which is the main address, with www: true for www.example.com and false for example.com. The other one leads there"),
        ("DELETE", "/sites/{site}/domains/{domain}", "domains", "Remove one"),
    ]
    .iter()
    .map(|(m, p, r, about)| format!(r#"<tr><td class="mono">{m}</td><td class="mono wrap">{p}</td><td>{r}</td><td class="wrap">{about}</td></tr>"#))
    .collect();
    format!(
        r#"<div class="card padded"><p class="flat">Send the key with each request, and JSON where something is made. At most 300 requests in 5 minutes.</p>
<pre class="log">curl {base}/sites \
  -H "Authorization: Bearer vp_…"

curl {base}/sites \
  -H "Authorization: Bearer vp_…" -H "Content-Type: application/json" \
  -d '{{"name": "Ada", "address": "ada", {} "owner": {{"name": "Ada", "email": "ada@example.com", "password": "…"}}}}'</pre></div>{}
<div class="card padded"><p class="card-title">From a terminal</p><p class="flat">The <code>vuuut-pro</code> program does the same from any computer:</p>
<pre class="log">export VUUUT_PRO_URL={}
export VUUUT_PRO_KEY=vp_…

vuuut-pro sites
vuuut-pro site backup ada
vuuut-pro site update ada</pre></div>
<div class="card padded"><p class="card-title">Check that a webhook is from us</p><p class="flat">Each message has the header <code>vuuut-signature: t=TIME,v1=SIGNATURE</code>. The signature is HMAC-SHA256 with the address's secret, over the time, a dot and the body as it came. Refuse one that is wrong, or whose time is more than five minutes ago.</p></div>"#,
        if side == Side::Owner { "" } else { r#""plan": "starter","# },
        view::table(&["", "Address", "Right", "What it does"], &lines),
        esc(&state.config.canonical_url()),
    )
}

/// Something shown once, on a page of its own.
fn once(title: &str, text: &str, value: &str, back: &str) -> String {
    format!(
        r#"{}<div class="card padded narrow"><p class="flat">{text}</p><pre class="codes">{}</pre><a class="btn block" href="{back}">I have copied it</a></div>"#,
        view::page_head(title, "It is not shown again.", ""), esc(value),
    )
}

/// `POST …/api/keys`.
pub async fn make_key(side: Side, State(state): State<AppState>, headers: HeaderMap, body: String) -> Response {
    reply::or_redirect(root(side), &state.chrome(&headers), async {
        auth::require_same_origin(&headers, &state.config.host())?;
        let who = Maker::of(&state, &headers, side).await?;
        let f = Fields::parse(&body);
        let rights: Vec<&str> = rows::RIGHTS.iter().map(|(k, _)| *k).filter(|k| f.has(&format!("right-{k}"))).collect();
        let site = match (&who, f.get("site")) {
            (Maker::Customer(a), id) if !id.is_empty() => Some(auth::owned_tenant(&state, a, &id).await?.id),
            _ => None,
        };
        let days = match f.get("days").as_str() {
            "" => None,
            d => Some(d.parse::<i64>().ok().filter(|d| (1..=3650).contains(d)).ok_or_else(|| ProError::BadRequest("Choose how long it works.".into()))?),
        };
        let token = rows::make_key(&state.db, who.account(), site.as_deref(), &who.actor(), &f.get("name"), &rights, days).await?;
        who.note(&state, "api.key_made", json!({"name": f.get("name"), "rights": rights})).await;
        Ok(who.page(&state, &headers, "New key", None, &once("Your new key", "Copy it to where it is used. Whoever has it can do what it may.", &token, root(side))))
    }.await)
}

/// `POST …/api/keys/{id}/remove`.
pub async fn remove_key(side: Side, State(state): State<AppState>, headers: HeaderMap, Path(id): Path<String>) -> Response {
    reply::or_redirect(root(side), &state.chrome(&headers), async {
        auth::require_same_origin(&headers, &state.config.host())?;
        let who = Maker::of(&state, &headers, side).await?;
        rows::remove_key(&state.db, who.account(), &id).await?;
        who.note(&state, "api.key_removed", json!({"key": id})).await;
        Ok(redirect_with(root(side), Flash::ok("Removed. It no longer works.")))
    }.await)
}

/// `POST …/api/hooks`.
pub async fn add_hook(side: Side, State(state): State<AppState>, headers: HeaderMap, body: String) -> Response {
    reply::or_redirect(&format!("{}/webhooks", root(side)), &state.chrome(&headers), async {
        auth::require_same_origin(&headers, &state.config.host())?;
        let who = Maker::of(&state, &headers, side).await?;
        let f = Fields::parse(&body);
        let events: Vec<String> = rows::EVENTS.iter().map(|(k, _)| k.to_string()).filter(|k| f.has(&format!("event-{k}"))).collect();
        let (_, secret) = crate::hooks::add(&state, who.account(), &f.get("url"), &events).await?;
        who.note(&state, "api.hook_added", json!({"url": f.get("url")})).await;
        Ok(who.page(&state, &headers, "New webhook", None, &once("The secret of this webhook", "Your server checks with it that a message is from us.", &secret, &format!("{}/webhooks", root(side)))))
    }.await)
}

async fn my_hook(state: &AppState, who: &Maker, id: &str) -> Result<rows::Hook> {
    let h = rows::get_hook(&state.db, id).await?;
    if h.account_id.as_deref() != who.account() {
        return Err(ProError::NotFound("No such address.".into()));
    }
    Ok(h)
}

/// `GET …/api/webhooks/{id}`: what was sent there.
pub async fn hook_page(side: Side, State(state): State<AppState>, headers: HeaderMap, Path(id): Path<String>, Query(query): Query<HashMap<String, String>>) -> Response {
    reply::or_page_or_signin(side.sign_in(), &state.chrome(&headers), async {
        let who = Maker::of(&state, &headers, side).await?;
        let h = my_hook(&state, &who, &id).await?;
        let lines: String = rows::hook_messages(&state.db, &h.id, 50).await?.iter().map(|m| format!(
            r#"<tr><td><details><summary class="lead">{}</summary><pre class="log">{}</pre></details></td><td>{}</td><td class="wrap">{}</td><td class="muted">{}</td></tr>"#,
            esc(&m.event), esc(&serde_json::from_str::<Value>(&m.body).and_then(|v| serde_json::to_string_pretty(&v)).unwrap_or_else(|_| m.body.clone())),
            match m.state.as_str() { "sent" => view::status_pill("Arrived", PillKind::Ok), "failed" => view::status_pill("Given up", PillKind::Bad), _ => view::status_pill(if m.attempts > 0 { "Tried again soon" } else { "On its way" }, PillKind::Warn) },
            esc(&if m.answer.is_empty() { String::new() } else { format!("{}{}", m.answer, if m.attempts > 1 { format!(", {} tries", m.attempts) } else { String::new() }) }),
            esc(&view::when(Some(&m.created_at))),
        )).collect();
        let body = format!(
            "{}{}",
            view::page_head("Webhook", &format!(r#"<span class="mono">{}</span>"#, esc(&h.url)), &format!(r#"<a class="btn text" href="{}/webhooks">Back</a>{}"#, root(side), view::action_button(&format!("{}/hooks/{}/try", root(side), h.id), "Send a test", "outlined", None))),
            view::table(&["Message", "", "Answer", "When"], &if lines.is_empty() { view::empty_row(4, "Nothing was sent yet. Messages are kept for 30 days.") } else { lines }),
        );
        Ok(who.page(&state, &headers, "Webhook", Flash::from_query(&query).as_ref(), &body))
    }.await)
}

/// `POST …/api/hooks/{id}/{what}`.
pub async fn hook_act(side: Side, State(state): State<AppState>, headers: HeaderMap, Path((id, what)): Path<(String, String)>) -> Response {
    let at = root(side);
    let back = if what == "try" { format!("{at}/webhooks/{id}") } else { format!("{at}/webhooks") };
    reply::or_redirect(&back, &state.chrome(&headers), async {
        auth::require_same_origin(&headers, &state.config.host())?;
        let who = Maker::of(&state, &headers, side).await?;
        let h = my_hook(&state, &who, &id).await?;
        let said = match what.as_str() {
            "on" | "off" => {
                rows::switch_hook(&state.db, &h.id, what == "on").await?;
                "Saved."
            }
            "remove" => {
                rows::remove_hook(&state.db, &h.id).await?;
                who.note(&state, "api.hook_removed", json!({"url": h.url})).await;
                "Removed."
            }
            "try" => {
                state.throttle.take(&[(format!("hook-try:{}", h.id), throttle::HELP)])?;
                rows::queue(&state.db, &h, "test", &json!({"event": "test", "at": pro_core::now_iso(), "details": {}})).await?;
                "A test is on its way. Reload this page in a few seconds."
            }
            _ => return Err(ProError::NotFound("No such action.".into())),
        };
        Ok(redirect_with(&back, Flash::ok(said)))
    }.await)
}
