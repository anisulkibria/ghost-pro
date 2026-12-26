//! The operator's panel: `/owner/dashboard`.
//!
//! This is the platform owner's surface, not a customer's. It has its own
//! login, its own cookie and its own session population — see
//! `pro_db::sessions` for why those are three separate mechanisms rather than
//! one.
//!
//! The rail carries a **Console** tag under the platform's name, and that is
//! not decoration: an operator with both panels open needs to know which one
//! they are about to click Suspend in.
//!
//! The settings screen is the reason this panel exists in the shape it does:
//! the payment provider and its credentials are changed here, at runtime, by
//! the owner, and by nobody else. Every field is rendered from
//! `pro_core::settings::REGISTRY`, which also declares the minimum role for
//! each — so a field an administrator may not change is visibly locked, and
//! the save path refuses it regardless of what the form carried.
use axum::extract::{Form, Path, Query, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Redirect, Response};
use pro_core::config::BILLING_PROVIDERS;
use pro_core::settings::{Kind, SettingDef};
use pro_core::{ProError, Result, Staff, StaffRole, TenantStatus};
use pro_db::sessions;
use serde::Deserialize;
use std::collections::HashMap;

use crate::auth;
use crate::reply::{self, redirect_with, redirect_with_cookie};
use crate::state::AppState;
use crate::view::{self, attr, esc, BannerKind, Flash, NavItem, Page, PillKind, Theme, Who};

/// Which rail entry is lit.
#[derive(PartialEq, Clone, Copy)]
pub(crate) enum Tab {
    Overview,
    Resources,
    Mine,
    Sites,
    Themes,
    Domains,
    Customers,
    Settings,
    Staff,
    Activity,
    Updates,
    Account,
    Backups,
    /// Revenue, plans, extras, coupons.
    Money,
    Support,
    Notices,
    Api,
    Modules,
    /// None of them: it is not a place.
    Search,
}

/// The rail: what is opened every day, without what is closed for this
/// person. The logo leads to the overview and the name at the foot to one's
/// own account; the rest is under Modules.
fn nav(active: Tab, member: &Staff) -> Vec<NavItem> {
    use pro_core::Area;
    let module = active == Tab::Modules || crate::modules::is_module();
    let item = |area: Option<Area>, label, path: &str, icon, tint, tab: Tab| {
        area.is_none_or(|a| member.sees(a)).then(|| NavItem::new(label, path, icon, tint, if module { tab == Tab::Modules } else { active == tab }))
    };
    [
        item(Some(Area::Sites), "My sites", "/owner/mine", "rocket", "pink", Tab::Mine),
        item(Some(Area::Sites), "Customer sites", "/owner/sites", "sites", "green", Tab::Sites),
        item(Some(Area::People), "Customers", "/owner/customers", "people", "purple", Tab::Customers),
        item(Some(Area::Help), "Support", "/owner/support", "help", "teal", Tab::Support),
        item(Some(Area::Money), "Revenue", "/owner/revenue", "billing", "green", Tab::Money),
        item(None, "Modules", "/owner/modules", "grid", "blue", Tab::Modules),
        item(Some(Area::Settings), "Settings", "/owner/settings", "settings", "pink", Tab::Settings),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// The console shell.
pub(crate) fn shell(
    state: &AppState,
    theme: Theme,
    title: &str,
    tab: Tab,
    member: &Staff,
    flash: Option<&Flash>,
    body: &str,
) -> Response {
    let platform = state.platform_name();
    let nav = nav(tab, member);
    let who = Who {
        name: member.name.clone(),
        detail: member.role.label().to_string(),
        href: Some("/owner/account".into()),
        signout: "/owner/signout".into(),
    };
    let area = match tab {
        Tab::Mine | Tab::Sites | Tab::Themes => Some(pro_core::Area::Sites),
        Tab::Customers => Some(pro_core::Area::People),
        Tab::Money => Some(pro_core::Area::Money),
        Tab::Domains => Some(pro_core::Area::Domains),
        Tab::Backups => Some(pro_core::Area::Backups),
        Tab::Support | Tab::Notices => Some(pro_core::Area::Help),
        Tab::Settings | Tab::Updates | Tab::Api => Some(pro_core::Area::Settings),
        _ => None,
    };
    let frozen = area.filter(|a| member.level(*a) < pro_core::Level::Change).map(|_| view::freeze(body));
    let body = crate::modules::bar(member) + frozen.as_deref().unwrap_or(body);
    reply::html(view::page(Page {
        title,
        platform: &platform,
        tag: Some("Console"),
        brand_href: "/owner/dashboard",
        search: Some("/owner/search"),
        nav: &nav,
        who: Some(&who),
        flash,
        theme,
        body: &body,
    }))
}

// ---------------------------------------------------------------------------
// Sign in
// ---------------------------------------------------------------------------

pub async fn signin_form(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let card = view::form(
        "/owner/signin",
        &format!(
            r#"{email}{password}<button class="btn block" type="submit">{lock} Sign in</button>"#,
            email = view::field("email", "Email", "email", "", None, true),
            password = view::field("password", "Password", "password", "", None, true),
            lock = view::svg("lock"),
        ),
    ) + &crate::two_step::sign_in_button(crate::here::Side::Owner, false);
    reply::with_passkeys(view::auth_page(
        "Operator sign in",
        &format!("{} Console", state.platform_name()),
        auth::theme(&headers),
        "Operator sign in",
        "This is the platform console, not a customer account.",
        Flash::from_query(&query).as_ref(),
        &card,
        r#"<p class="auth-foot">Looking for your own sites?
<a href="/dashboard/signin">Customer sign in</a></p>"#,
    ))
}

#[derive(Deserialize)]
pub struct SigninForm {
    pub email: String,
    pub password: String,
}

pub async fn signin(
    State(state): State<AppState>,
    headers: HeaderMap,
    client: crate::client_ip::ClientAddr,
    Form(form): Form<SigninForm>,
) -> Response {
    let chrome = state.chrome(&headers);
    reply::or_redirect("/owner/signin", &chrome, async {
        auth::require_same_origin(&headers, &state.config.host())?;
        let attempt =
            crate::throttle::signin_keys("staff", &form.email, state.visitor_ip(&headers, client));
        state.throttle.check(&attempt)?;
        let member = match pro_db::staff::authenticate(&state.db, &form.email, &form.password).await {
            Ok(found) => {
                state.throttle.forget(&attempt[0].0);
                found
            }
            Err(e) => {
                if e.status() == 401 {
                    state.throttle.count(&attempt);
                }
                return Err(e);
            }
        };
        crate::two_step::after_password(&state, &headers, client, crate::here::Side::Owner, &member.id).await
    }.await)
}

pub async fn signout(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let name = sessions::staff_cookie_name(state.secure_cookies());
    if let Some(token) = auth::cookie(&headers, name) {
        let _ = sessions::destroy(&state.db, &token).await;
    }
    redirect_with_cookie("/owner/signin", &auth::clear_cookie(name, state.secure_cookies()))
}

// ---------------------------------------------------------------------------
// Overview
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Sites
// ---------------------------------------------------------------------------

pub async fn sites(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let chrome = state.chrome(&headers);
    reply::or_page_or_signin(
        "/owner/signin",
        &chrome,
        sites_inner(&state, chrome.theme, &headers, &query).await,
    )
}

async fn sites_inner(
    state: &AppState,
    theme: Theme,
    headers: &HeaderMap,
    query: &HashMap<String, String>,
) -> Result<Response> {
    let member = auth::staff(state, headers).await?;

    let status_filter = query.get("status").and_then(|s| TenantStatus::parse(s));
    let search = query.get("q").map(String::as_str).filter(|s| !s.trim().is_empty());
    let tenants = pro_db::tenants::find(
        &state.db,
        pro_db::tenants::Filter { own: Some(false), status: status_filter, search, ..Default::default() },
        500,
        0,
    )
    .await?;
    let by_status = pro_db::tenants::customers_by_status(&state.db).await?;
    let count = |name: &str| {
        by_status.iter().find(|(s, _)| s == name).map(|(_, n)| *n).unwrap_or(0)
    };

    let current = query.get("status").map(String::as_str).unwrap_or("");
    // The counts come from the whole table rather than the filtered page, so
    // the tabs say how many there *are*, not how many are shown.
    let tabs: Vec<(String, String, Option<i64>, bool)> = [
        ("", "All", by_status.iter().map(|(_, n)| *n).sum::<i64>()),
        ("active", "Active", count("active")),
        ("suspended", "Suspended", count("suspended")),
        ("provisioning", "Setting up", count("provisioning")),
        ("failed", "Failed", count("failed")),
        ("pending_deletion", "Deleting", count("pending_deletion")),
    ]
    .iter()
    .map(|(value, label, n)| {
        (
            if value.is_empty() {
                "/owner/sites".to_string()
            } else {
                format!("/owner/sites?status={value}")
            },
            label.to_string(),
            Some(*n),
            *value == current,
        )
    })
    .collect();

    let shown: Vec<&pro_core::Tenant> = tenants.iter().collect();
    let table = if shown.is_empty() {
        view::empty("No sites match", "Try a different filter or search.", None)
    } else {
        crate::own::bulk_table(state, &shown, member.can(StaffRole::Admin), "/owner/sites", false).await?
    };

    let body = format!(
        r#"{head}{tabs}{search}{table}"#,
        head = view::page_head(
            "Customer sites",
            &format!("{} shown", view::number(tenants.len() as i64)),
            ""
        ),
        tabs = view::seg_bar(&tabs),
        search = view::search_form(
            "/owner/sites",
            search.unwrap_or(""),
            "Search by address, title or label"
        ),
        table = table,
    );

    Ok(shell(
        state,
        theme,
        "Sites",
        Tab::Sites,
        &member,
        Flash::from_query(query).as_ref(),
        &body,
    ))
}

#[derive(Deserialize)]
pub struct PlanForm {
    pub plan: String,
}

pub async fn set_plan(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Form(form): Form<PlanForm>,
) -> Response {
    let chrome = state.chrome(&headers);
    let back = format!("/owner/sites/{id}/settings");
    reply::or_redirect(&back, &chrome, async {
        auth::require_same_origin(&headers, &state.config.host())?;
        let member = auth::staff_with(&state, &headers, StaffRole::Admin).await?;
        let tenant = pro_db::tenants::get(&state.db, &id).await?;
        let live = state.live();
        if tenant.is_own() {
            return Err(ProError::BadRequest("Your own site needs no plan. Hand it over to a customer to give it one.".into()));
        }
        let plan = Some(form.plan.trim())
            .filter(|p| *p != pro_core::plans::INTERNAL)
            .and_then(|p| live.plan_on(&tenant, p))
            .ok_or_else(|| ProError::BadRequest("Unknown plan.".into()))?;

        crate::agent::apply_plan(&state, &tenant, &plan)
            .await?;
        pro_db::audit::record(
            &state.db,
            &format!("staff:{}", member.id),
            "tenant.plan_changed",
            Some(&tenant.id),
            Some(&tenant.account_id),
            serde_json::json!({"to": plan.slug, "by": "operator"}),
        )
        .await;
        Ok(redirect_with(&back, Flash::ok(format!("Moved to {}.", plan.name))))
    }.await)
}

#[derive(Deserialize)]
pub struct AttachForm {
    pub tenant_id: String,
}

#[derive(Deserialize)]
pub struct SuspendForm {
    pub reason: String,
}

pub async fn suspend(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Form(form): Form<SuspendForm>,
) -> Response {
    let chrome = state.chrome(&headers);
    let back = format!("/owner/sites/{id}/settings");
    reply::or_redirect(&back, &chrome, async {
        auth::require_same_origin(&headers, &state.config.host())?;
        let member = auth::staff_with(&state, &headers, StaffRole::Admin).await?;
        let tenant = pro_db::tenants::get(&state.db, &id).await?;
        let reason = form.reason.trim();
        if reason.is_empty() {
            return Err(ProError::BadRequest("Give a reason — the customer sees it.".into()));
        }

        crate::agent::suspend_site(&state, &tenant,
            reason,
        )
        .await?;
        pro_db::audit::record(
            &state.db,
            &format!("staff:{}", member.id),
            "tenant.suspended",
            Some(&tenant.id),
            Some(&tenant.account_id),
            serde_json::json!({"reason": reason}),
        )
        .await;
        Ok(redirect_with(&back, Flash::ok("Site suspended.")))
    }.await)
}

pub async fn unsuspend(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    let chrome = state.chrome(&headers);
    let back = format!("/owner/sites/{id}/settings");
    reply::or_redirect(&back, &chrome, async {
        auth::require_same_origin(&headers, &state.config.host())?;
        let member = auth::staff_with(&state, &headers, StaffRole::Admin).await?;
        let tenant = pro_db::tenants::get(&state.db, &id).await?;
        let live = state.live();
        let plan = live.plan_for(&tenant)
            .ok_or_else(|| ProError::Config("this site's plan is not in the catalogue".into()))?;

        crate::agent::unsuspend_site(&state, &tenant,
            &plan,
        )
        .await?;
        pro_db::audit::record(
            &state.db,
            &format!("staff:{}", member.id),
            "tenant.unsuspended",
            Some(&tenant.id),
            Some(&tenant.account_id),
            serde_json::json!({}),
        )
        .await;
        Ok(redirect_with(&back, Flash::ok("Site restored.")))
    }.await)
}

pub async fn restart(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    let chrome = state.chrome(&headers);
    let back = format!("/owner/sites/{id}");
    reply::or_redirect(&back, &chrome, async {
        auth::require_same_origin(&headers, &state.config.host())?;
        auth::staff_with(&state, &headers, StaffRole::Support).await?;
        let tenant = pro_db::tenants::get(&state.db, &id).await?;
        state.supervisor.restart(&tenant).await?;
        Ok(redirect_with(&back, Flash::ok("Restarted.")))
    }.await)
}

pub async fn stop(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    let chrome = state.chrome(&headers);
    let back = format!("/owner/sites/{id}");
    reply::or_redirect(&back, &chrome, async {
        auth::require_same_origin(&headers, &state.config.host())?;
        auth::staff_with(&state, &headers, StaffRole::Support).await?;
        let tenant = pro_db::tenants::get(&state.db, &id).await?;
        crate::sleep::put_to_sleep(&state, &tenant, true).await?;
        Ok(redirect_with(
            &back,
            Flash::ok("Stopped. It starts again on the next visit, or when it has work to do."),
        ))
    }.await)
}

pub async fn backup(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    let chrome = state.chrome(&headers);
    let back = format!("/owner/sites/{id}/backups");
    reply::or_redirect(&back, &chrome, async {
        auth::require_same_origin(&headers, &state.config.host())?;
        auth::staff_with(&state, &headers, StaffRole::Support).await?;
        pro_db::jobs::enqueue_unique(
            &state.db,
            "backup_tenant",
            Some(&id),
            serde_json::json!({"reason": "manual"}),
        )
        .await?;
        Ok(redirect_with(&back, Flash::ok("Backup queued.")))
    }.await)
}

/// Download any site's archive.
pub async fn download_backup(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((id, backup_id)): Path<(String, String)>,
) -> Response {
    let chrome = state.chrome(&headers);
    let back = format!("/owner/sites/{id}/backups");
    reply::or_redirect(&back, &chrome, async {
        auth::require_same_origin(&headers, &state.config.host())?;
        auth::staff_with(&state, &headers, StaffRole::Support).await?;
        let tenant = pro_db::tenants::get(&state.db, &id).await?;

        let (backup, file) = crate::open_backup(&state, &tenant.id, &backup_id).await?;
        let filename = std::path::Path::new(&backup.path)
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| format!("{}.zip", tenant.slug));
        Ok(reply::download(&filename, file).await)
    }.await)
}

/// Pin a subscription to the site it pays for.
///
/// The one act the webhook pipeline deliberately leaves to a person: when a
/// subscription arrives naming no site, on an account holding several,
/// guessing which one it entitles would occasionally put somebody else's
/// money on the wrong publication.
pub async fn attach_subscription(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(subscription_id): Path<String>,
    Form(form): Form<AttachForm>,
) -> Response {
    let chrome = state.chrome(&headers);
    reply::or_redirect("/owner/customers", &chrome, async {
        auth::require_same_origin(&headers, &state.config.host())?;
        let member = auth::staff_with(&state, &headers, StaffRole::Admin).await?;
        let subscription = pro_db::subscriptions::get(&state.db, &subscription_id).await?;
        let tenant = pro_db::tenants::get(&state.db, form.tenant_id.trim()).await?;
        if tenant.account_id != subscription.account_id {
            return Err(ProError::BadRequest(
                "That site belongs to a different customer.".into(),
            ));
        }

        pro_db::subscriptions::attach_tenant(&state.db, &subscription.id, &tenant.id).await?;
        pro_db::audit::record(
            &state.db,
            &format!("staff:{}", member.id),
            "subscription.attached",
            Some(&tenant.id),
            Some(&subscription.account_id),
            serde_json::json!({"subscription": subscription.id, "plan": subscription.plan_slug}),
        )
        .await;
        Ok(redirect_with(
            &format!("/owner/customers/{}/payments", subscription.account_id),
            Flash::ok("Subscription attached."),
        ))
    }.await)
}

pub async fn save_email_policy(State(state): State<AppState>, Path(id): Path<String>, headers: HeaderMap, Form(form): Form<HashMap<String,String>>) -> Response {
    let chrome = state.chrome(&headers);
    let back = format!("/owner/sites/{id}/email");
    reply::or_redirect(&back,&chrome,async {
        auth::require_same_origin(&headers,&state.config.host())?;
        let actor = auth::staff_with(&state,&headers,StaffRole::Admin).await?;
        let tenant = pro_db::tenants::get(&state.db,&id).await?;
        let policy = match form.get("policy").map(String::as_str) {
            Some("inherit")=>None,Some("stop")=>Some(true),Some("continue")=>Some(false),
            _=>return Err(ProError::BadRequest("Choose a sending policy".into())),
        };
        pro_db::email_usage::set_policy(&state.db,&id,policy).await?;
        pro_db::jobs::enqueue(&state.db,"apply_tenant_mail",Some(&id),serde_json::json!({})).await?;
        pro_db::audit::record(&state.db,&format!("staff:{}",actor.id),"email.policy_changed",Some(&id),Some(&tenant.account_id),serde_json::json!({"auto_stop":policy})).await;
        Ok(redirect_with(&back,Flash::ok("Sending policy saved. The site update is queued.")))
    }.await)
}

pub async fn refresh_email_usage(State(state): State<AppState>, Path(id): Path<String>, headers: HeaderMap) -> Response {
    let chrome = state.chrome(&headers);
    let back = format!("/owner/sites/{id}/email");
    reply::or_redirect(&back,&chrome,async {
        auth::require_same_origin(&headers,&state.config.host())?;
        auth::staff_with(&state,&headers,StaffRole::Admin).await?;
        let tenant = pro_db::tenants::get(&state.db,&id).await?;
        if !tenant.status.is_routable() {return Err(ProError::BadRequest("This site cannot be started for usage reporting.".into()));}
        crate::email_usage::fetch(&state,&tenant,true).await?;
        Ok(redirect_with(&back,Flash::ok("Email usage refreshed.")))
    }.await)
}

// ---------------------------------------------------------------------------
// Settings — where the payment provider is chosen
// ---------------------------------------------------------------------------

/// A focused settings page, following the site's own settings directory.
struct SettingsSection {
    slug: &'static str,
    title: &'static str,
    group: &'static str,
    icon: &'static str,
    tint: &'static str,
    summary: &'static str,
}

impl SettingsSection {
    fn path(&self) -> String { format!("/owner/settings/{}", self.slug) }

    fn includes(&self, setting: &SettingDef) -> bool {
        setting.group == self.group
            || (self.slug == "billing" && setting.key.starts_with("billing."))
            || (self.slug == "email" && setting.key.starts_with("mail."))
    }
}

const SETTINGS_SECTIONS: &[SettingsSection] = &[
    SettingsSection { slug: "general", title: "General settings", group: "Platform", icon: "settings", tint: "pink", summary: "Platform name, support email, site hosting" },
    SettingsSection { slug: "signup", title: "Signup & security", group: "Signup", icon: "shield", tint: "teal", summary: "Account registration, email verification, disposable addresses" },
    SettingsSection { slug: "billing", title: "Billing", group: "Billing", icon: "billing", tint: "green", summary: "Payment providers, credentials, checkout, payment recovery" },
    SettingsSection { slug: "invoices", title: "Invoices", group: "Invoices", icon: "billing", tint: "teal", summary: "Your name, address and tax number on invoices and receipts" },
    SettingsSection { slug: "limits", title: "Limits", group: "Limits", icon: "speed", tint: "amber", summary: "What happens to a site over its traffic allowance" },
    SettingsSection { slug: "themes", title: "Theme shop", group: "Theme shop", icon: "palette", tint: "purple", summary: "Where bought themes are looked up" },
    SettingsSection { slug: "email", title: "Email", group: "Mail", icon: "mail", tint: "blue", summary: "Transactional email, Amazon SES, Mailgun, usage limits" },
    SettingsSection { slug: "demos", title: "Theme demos", group: "Demos", icon: "palette", tint: "amber", summary: "Address, visitor sign-in, strip with the price, daily reset" },
    SettingsSection { slug: "support", title: "Support", group: "Support", icon: "help", tint: "teal", summary: "Where answers are looked up, who is told about new requests" },
    SettingsSection { slug: "backups", title: "Backups", group: "Backups", icon: "archive", tint: "green", summary: "Encrypted copies away from this server, Cloudflare R2 and other S3 storage" },
    SettingsSection { slug: "alerts", title: "Alerts", group: "Alerts", icon: "warn", tint: "red", summary: "Email addresses, limits for disk and memory" },
    SettingsSection { slug: "ssl", title: "SSL", group: "SSL", icon: "lock", tint: "teal", summary: "Wildcard certificate for site addresses" },
    SettingsSection { slug: "updates", title: "Updates", group: "Updates", icon: "rocket", tint: "blue", summary: "Vuuut repository, branch, GitHub access token" },
];

/// The directory's headings, and the pages under each. The bar over a page
/// leads to the others of its group.
const SETTINGS_GROUPS: &[(&str, &[&str])] = &[
    ("Your platform", &["general", "email", "support"]),
    ("Customers", &["signup", "limits"]),
    ("Money", &["billing", "invoices", "themes"]),
    ("Sites", &["demos", "ssl", "updates"]),
    ("Safety", &["backups", "alerts"]),
];

/// The group a settings page is in: its name, a picture, its pages, and which
/// of them this one is.
#[allow(clippy::type_complexity)]
pub(crate) fn settings_neighbours(slug: &str) -> Option<(&'static str, &'static str, &'static str, Vec<(&'static str, &'static str)>, usize)> {
    let (name, slugs) = SETTINGS_GROUPS.iter().find(|(_, slugs)| slugs.contains(&slug))?;
    let on = slugs.iter().position(|s| *s == slug)?;
    let now = settings_section(slug).ok()?;
    static PATHS: std::sync::LazyLock<HashMap<&'static str, String>> = std::sync::LazyLock::new(|| SETTINGS_SECTIONS.iter().map(|s| (s.slug, s.path())).collect());
    let pages = slugs.iter().filter_map(|s| Some((settings_section(s).ok()?.title, PATHS.get(s)?.as_str()))).collect();
    Some((name, now.icon, now.tint, pages, on))
}

fn settings_section(slug: &str) -> Result<&'static SettingsSection> {
    SETTINGS_SECTIONS.iter().find(|section| section.slug == slug)
        .ok_or_else(|| ProError::NotFound("Settings page not found".into()))
}

const EMAIL_PROVIDERS: &[(&str, &str)] = &[("ses", "Amazon SES"), ("mailgun", "Mailgun")];

fn provider_settings_path(section: &str, provider: &str, anchor: &str) -> String {
    format!("/owner/settings/{section}?provider={provider}#{anchor}")
}

fn provider_settings_section(provider: &str) -> Option<(&'static str, &'static str)> {
    if BILLING_PROVIDERS.contains(&provider) {
        return Some(("billing", title_case(provider)));
    }
    EMAIL_PROVIDERS.iter().find(|(slug, _)| *slug == provider).map(|(_, name)| ("email", *name))
}

fn redirect_provider_settings(provider: &str) -> Option<Response> {
    let (section, _) = provider_settings_section(provider)?;
    Some(Redirect::permanent(&provider_settings_path(
        section, provider, &format!("{section}-{provider}"),
    )).into_response())
}

pub(crate) fn settings_link(path: &str, title: &str, detail: &str, icon: &str, tint: &str) -> String {
    format!(
        r#"<a class="row" href="{path}"><span class="ic tint-{tint}">{icon}</span>
<div class="body"><span class="title">{title}</span><span class="detail">{detail}</span></div>
<div class="trailing chev">{chevron}</div></a>"#,
        path = attr(path), tint = tint, icon = view::svg(icon),
        title = esc(title), detail = esc(detail), chevron = view::svg("chevron"),
    )
}

/// The single settings of one page that match every word. Only what they are
/// called and explained with is searched; saved values and credentials never
/// are.
fn settings_hits_in(section: &SettingsSection, words: &[String]) -> Vec<crate::search::Hit> {
    let matches = |text: &str| {
        let text = text.to_lowercase();
        words.iter().all(|word| text.contains(word))
    };
    pro_core::settings::REGISTRY
        .iter()
        .filter(|def| section.includes(def) && !matches!(def.kind, Kind::Managed))
        .filter(|def| matches(&format!("{} {} {} {}", def.label, def.key, def.group, def.help)))
        .map(|def| {
            let anchor = format!("setting-{}", def.key.replace('.', "_"));
            let provider_path = def.key.split('.').nth(1)
                .and_then(|provider| provider_settings_section(provider)
                    .filter(|(parent, _)| *parent == section.slug)
                    .map(|(_, name)| (provider, name)));
            let (path, detail) = match provider_path {
                Some((provider, name)) => (
                    provider_settings_path(section.slug, provider, &anchor),
                    format!("{}, {name}", section.title),
                ),
                None => (format!("{}#{anchor}", section.path()), section.title.to_string()),
            };
            crate::search::Hit { path, title: def.label.to_string(), detail, icon: section.icon, tint: section.tint }
        })
        .collect()
}

/// The same over every settings page, for the search under the logo.
pub(crate) fn settings_hits(words: &[String]) -> Vec<crate::search::Hit> {
    SETTINGS_SECTIONS
        .iter()
        .flat_map(|section| {
            let text = format!("{} {} {} settings", section.title, section.group, section.summary).to_lowercase();
            let itself = words.iter().all(|w| text.contains(w)).then(|| crate::search::Hit {
                path: section.path(), title: section.title.to_string(), detail: "Settings".into(), icon: section.icon, tint: section.tint,
            });
            itself.into_iter().chain(settings_hits_in(section, words))
        })
        .collect()
}

pub async fn settings(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let chrome = state.chrome(&headers);
    reply::or_page_or_signin(
        "/owner/signin", &chrome,
        settings_inner(&state, chrome.theme, &headers, &query).await,
    )
}

async fn settings_inner(
    state: &AppState,
    theme: Theme,
    headers: &HeaderMap,
    query: &HashMap<String, String>,
) -> Result<Response> {
    let member = auth::staff(state, headers).await?;
    let search = query.get("q").map(|q| q.trim()).unwrap_or("");
    let words: Vec<String> = search.split_whitespace().map(str::to_lowercase).collect();
    let matches = |text: &str| {
        let text = text.to_lowercase();
        words.iter().all(|word| text.contains(word))
    };
    let row = |path: &str, title: &str, detail: &str, icon: &str, tint: &str| {
        let detail = esc(detail);
        format!(
            r#"<a class="set-row" href="{}"><span class="ic tint-{tint}">{}</span><span class="set-text"><b>{}</b><span title="{detail}">{detail}</span></span>{}</a>"#,
            attr(path), view::svg(icon), esc(title), view::svg("chevron"),
        )
    };
    let body = if words.is_empty() {
        let mut groups = String::new();
        for (name, slugs) in SETTINGS_GROUPS {
            let mut rows: String = slugs.iter().filter_map(|slug| settings_section(slug).ok())
                .map(|s| row(&s.path(), s.title, s.summary, s.icon, s.tint)).collect();
            if *name == "Money" {
                rows.push_str(&row("/owner/plans", "Plans", "Prices, limits, extras, coupons", "billing", "green"));
            }
            groups.push_str(&format!(r#"<section class="set-group"><h2>{name}</h2>{rows}</section>"#));
        }
        groups.push_str(&format!(r#"<section class="set-group"><h2>Team</h2>{}{}{}</section>"#,
            row("/owner/staff", "Staff", "People, roles, console access", "shield", "purple"),
            row("/owner/activity", "History", "Platform activity, audit log", "history", "slate"),
            if member.can(StaffRole::Owner) { row("/owner/api", "API", "Keys and webhooks for your own programs", "code", "slate") } else { String::new() }));
        format!(r#"<div class="set-groups">{groups}</div>"#)
    } else {
        let mut rows = String::new();
        for section in SETTINGS_SECTIONS {
            if matches(&format!("{} {} {}", section.title, section.group, section.summary)) {
                rows.push_str(&row(&section.path(), section.title, section.summary, section.icon, section.tint));
            }
            for h in settings_hits_in(section, &words) {
                rows.push_str(&row(&h.path, &h.title, &h.detail, h.icon, h.tint));
            }
        }
        if rows.is_empty() {
            view::empty("Nothing matches", "Try another word, or clear the search to browse the pages.", None)
        } else {
            format!(r#"<section class="set-group found">{rows}</section>"#)
        }
    };
    let body = format!(
        "{}{}{body}",
        view::page_head("Settings", "How this platform sells, sends, updates and looks after itself.", ""),
        crate::modules::finder("/owner/settings", search, "Search all settings"),
    );
    Ok(shell(state, theme, "Settings", Tab::Settings, &member, Flash::from_query(query).as_ref(), &body))
}

pub async fn settings_group(
    State(state): State<AppState>,
    Path(slug): Path<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    if let Some(redirect) = redirect_provider_settings(&slug) {
        return redirect;
    }
    let chrome = state.chrome(&headers);
    let result = async {
        let member = auth::staff(&state, &headers).await?;
        let section = settings_section(&slug)?;
        settings_group_inner(&state, chrome.theme, &member, section, &query).await
    }.await;
    reply::or_page_or_signin("/owner/signin", &chrome, result)
}

async fn settings_group_inner(
    state: &AppState,
    theme: Theme,
    member: &Staff,
    section: &SettingsSection,
    query: &HashMap<String, String>,
) -> Result<Response> {
    let live = state.live();
    let views = pro_db::settings::view_for(&live, member.role);
    let fields: Vec<_> = views.iter()
        .filter(|item| section.includes(item.def) && !matches!(item.def.kind, Kind::Managed))
        .collect();
    let editable = fields.iter().any(|item| item.editable);
    let rows = |group: &str| fields.iter().filter(|item| item.def.group == group)
        .map(|item| render_setting(item)).collect::<String>();
    let save = if editable {
        format!(r#"<button class="btn" type="submit" form="settings-form">{} Save</button>"#, view::svg("check"))
    } else { String::new() };
    let mut body = format!(
        r#"<div class="settings-editor"><header class="page-head settings-head">
<a class="icon-btn settings-back" href="/owner/settings" aria-label="Back to settings" title="Back to settings">{back}</a>
<div class="heading"><h1>{title}</h1><p class="sub">{summary}</p></div><div class="actions">{save}</div></header>"#,
        back = view::svg("chevron"), title = esc(section.title), summary = esc(section.summary),
    );
    let disclosure = |slug: &str, name: &str, open| format!(
        r#"<details id="{section}-{slug}"{open}>
<summary class="row hoverable"><span class="body"><span class="title">{name}</span></span>{chevron}</summary>
<div class="rows settings">{fields}</div></details>"#,
        section = section.slug,
        name = esc(name),
        open = view::flag("open", open),
        chevron = view::svg("down"),
        fields = rows(name),
    );
    let expanded_provider = query.get("provider").map(String::as_str).filter(|provider| {
        provider_settings_section(provider).is_some_and(|(parent, _)| parent == section.slug)
    });
    let mut form = view::rows(&rows(section.group));
    if section.slug == "billing" {
        let provider = live.billing_provider();
        let title = esc(title_case(&provider));
        body.push_str(&if provider == "none" {
            view::banner(BannerKind::Info, "Configure a payment provider below and select it to start accepting payments.")
        } else if live.provider_is_configured(&provider) {
            view::banner(BannerKind::Ok, &format!("New checkouts use <strong>{title}</strong>. Existing subscriptions keep their current provider."))
        } else {
            view::banner(BannerKind::Warn, &format!("<strong>{title}</strong> needs credentials before it can accept payments."))
        });
        let open_provider = expanded_provider.unwrap_or(&provider);
        let providers: String = BILLING_PROVIDERS.iter()
            .map(|slug| disclosure(slug, title_case(slug), *slug == open_provider))
            .collect();
        form.push_str(&view::section("Payment processor credentials"));
        form.push_str(&format!(r#"<div class="card rows settings-providers">{providers}</div>"#));
    } else if section.slug == "email" {
        let mail = live.mail();
        let providers: String = EMAIL_PROVIDERS.iter().map(|(slug, name)| {
            let open = match expanded_provider {
                Some(provider) => provider == *slug,
                None => mail.tenant_provider == *slug || (*slug == "ses" && mail.transport == "ses"),
            };
            disclosure(slug, name, open)
        }).collect();
        form.push_str(&view::section("Delivery provider settings"));
        form.push_str(&format!(r#"<div class="card rows settings-providers">{providers}</div>"#));
    }
    if !editable {
        body.push_str(&view::banner(BannerKind::Info, "You can view these settings. Fields marked with a role can be changed by staff with that role."));
    }
    body.push_str(&format!(
        r#"<form method="post" action="{path}" id="settings-form">{form}</form>"#,
        path = section.path(),
    ));
    if section.slug == "backups" {
        body.push_str(&view::section("The easy way"));
        body.push_str(&format!(r#"<div class="card rows settings-directory">{}</div>"#,
            settings_link("/owner/backups", "Connect Cloudflare R2 or other storage", "Step by step, and tried before it is saved. Also shows which sites have a copy.", "archive", "green")));
        body.push_str(&crate::offsite::settings_extra(state).await?);
    }
    if section.slug == "billing" {
        let related = settings_link("/owner/plans", "Plans", "Prices, limits and the product each plan is at the payment provider.", "key", "teal");
        body.push_str(&view::section("Related settings"));
        body.push_str(&format!(r#"<div class="card rows settings-directory">{related}</div>"#));
    }
    body.push_str("</div>");
    Ok(shell(state, theme, section.title, Tab::Settings, member, Flash::from_query(query).as_ref(), &body))
}

pub async fn save_settings_group(
    State(state): State<AppState>,
    Path(slug): Path<String>,
    headers: HeaderMap,
    body: String,
) -> Response {
    if let Some(redirect) = redirect_provider_settings(&slug) {
        return redirect;
    }
    let chrome = state.chrome(&headers);
    let section = match settings_section(&slug) {
        Ok(section) => section,
        Err(error) => return reply::or_page_or_signin("/owner/signin", &chrome, Err(error)),
    };
    reply::or_redirect(&section.path(), &chrome, save_settings_inner(&state, &headers, &body, Some(section)).await)
}

/// Marks a boolean as having been *present* in a submission.
///
/// See the comment in [`render_setting`]: an unchecked checkbox sends nothing,
/// so without this a partial POST would read as every switch being off.
const PRESENT_PREFIX: &str = "__present.";

/// Render one setting from its declaration, as a settings row: the label and
/// its explanation on the left, the control alone in the trailing slot.
fn render_setting(item: &pro_db::settings::SettingView) -> String {
    let def = item.def;
    let id = def.key.replace('.', "_");
    let locked = !item.editable;

    let badges = {
        let mut out = String::new();
        if locked {
            out.push_str(&format!(
                r#"<span class="badge locked">{} only</span>"#,
                esc(def.min_role.label())
            ));
        }
        if item.overridden {
            out.push_str(r#"<span class="badge set">set here</span>"#);
        }
        out
    };

    // An unchecked checkbox submits *nothing at all*, so absence is the only
    // way to read "off". That makes a partial submission dangerous: a POST
    // that simply omits a switch would be read as turning it off, and
    // "signup.enabled" silently becoming false is exactly the kind of outage
    // nobody would attribute to a settings save.
    //
    // This hidden companion is what distinguishes the two cases. It is always
    // submitted alongside the checkbox, so the save path can tell "this form
    // contained the switch and it was off" from "this submission did not
    // mention the switch at all". Only the first changes anything.
    let control = match &def.kind {
        // Never reached: `settings_inner` filters these out, because a map has
        // no single control. Kept as an arm rather than a catch-all so adding
        // a new `Kind` is a compile error here, where the control is drawn.
        Kind::Managed => String::new(),
        Kind::Bool => format!(
            r#"{switch}<input type="hidden" name="{present}" value="1">"#,
            switch = view::switch(
                def.key,
                matches!(item.value.as_str(), "true" | "1" | "on" | "yes"),
                locked,
                def.label,
            ),
            present = attr(&format!("{PRESENT_PREFIX}{}", def.key)),
        ),
        Kind::Select(options) => {
            let opts: String = options
                .iter()
                .map(|(value, label)| {
                    format!(
                        r#"<option value="{}"{}>{}</option>"#,
                        attr(value),
                        view::flag("selected", *value == item.value),
                        esc(label)
                    )
                })
                .collect();
            view::selbox(def.key, &opts, locked, def.label)
        }
        Kind::Int { min, max } => format!(
            r#"<span class="textbox"><input type="number" id="{id}" name="{key}" value="{value}"
 min="{min}" max="{max}" aria-label="{label}"{dis}></span>"#,
            id = attr(&id),
            key = attr(def.key),
            value = attr(&item.value),
            label = attr(def.label),
            dis = view::flag("disabled", locked),
        ),
        Kind::Secret => format!(
            r#"<span class="textbox"><input type="password" id="{id}" name="{key}" value=""
 autocomplete="new-password" placeholder="{placeholder}" aria-label="{label}"{dis}></span>"#,
            id = attr(&id),
            key = attr(def.key),
            // A stored secret is never sent back to the browser; the
            // placeholder is how the console says one exists.
            placeholder = if item.secret_set {
                "•••••••• saved — type to replace"
            } else {
                "not set"
            },
            label = attr(def.label),
            dis = view::flag("disabled", locked),
        ),
        Kind::Text => format!(
            r#"<span class="textbox"><input type="text" id="{id}" name="{key}" value="{value}"
 aria-label="{label}"{dis}></span>"#,
            id = attr(&id),
            key = attr(def.key),
            value = attr(&item.value),
            label = attr(def.label),
            dis = view::flag("disabled", locked),
        ),
    };

    format!(
        r#"<div class="row" id="setting-{id}"><div class="body"><span class="title">{label}{badges}</span>
{help}</div><div class="trailing">{control}</div></div>"#,
        id = attr(&id),
        label = esc(def.label),
        badges = badges,
        help = if def.help.is_empty() {
            String::new()
        } else {
            format!(r#"<span class="detail">{}</span>"#, esc(def.help))
        },
        control = control,
    )
}

pub async fn save_settings(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: String,
) -> Response {
    let chrome = state.chrome(&headers);
    reply::or_redirect(
        "/owner/settings",
        &chrome,
        save_settings_inner(&state, &headers, &body, None).await,
    )
}

/// Apply a settings form.
///
/// The body is parsed by hand rather than into a struct, because the field set
/// is the registry and a struct would have to be edited in step with it. Two
/// details matter:
///
/// * a checkbox that is **off** sends nothing at all, so every boolean the
///   actor is allowed to edit has to be explicitly set from presence or
///   absence — otherwise switching one off would never save;
/// * a field the actor may not edit is skipped rather than refused, because
///   the browser submits disabled fields as absent and a locked *secret*
///   would otherwise read as "clear me".
async fn save_settings_inner(
    state: &AppState,
    headers: &HeaderMap,
    body: &str,
    section: Option<&SettingsSection>,
) -> Result<Response> {
    auth::require_same_origin(headers, &state.config.host())?;
    let member = auth::staff(state, headers).await?;
    let back = section.map(SettingsSection::path).unwrap_or_else(|| "/owner/settings".into());

    let submitted: HashMap<String, String> = form_urlencoded::parse(body.as_bytes())
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();

    if let Some(section) = section {
        for key in submitted.keys() {
            let key = key.strip_prefix(PRESENT_PREFIX).unwrap_or(key);
            if pro_core::settings::def(key).is_some_and(|def| !section.includes(def)) {
                return Err(ProError::BadRequest("This page only saves its own settings. Open the other section to change those fields.".into()));
            }
        }
    }
    let mut changes: Vec<(String, Option<serde_json::Value>)> = Vec::new();
    for def in pro_core::settings::REGISTRY {
        if section.is_some_and(|section| !section.includes(def)) { continue; }
        // Not this actor's to change: leave whatever is stored alone.
        if !pro_core::settings::can_edit(def.key, member.role) {
            continue;
        }
        match &def.kind {
            // Presence of the *companion* decides whether this form carried
            // the switch at all; presence of the checkbox itself decides
            // whether it was on. A submission that mentions neither leaves the
            // stored value untouched.
            Kind::Bool => {
                let present = submitted.contains_key(&format!("{PRESENT_PREFIX}{}", def.key));
                if present {
                    let on = submitted.contains_key(def.key);
                    changes.push((def.key.to_string(), Some(serde_json::Value::Bool(on))));
                }
            }
            // An empty secret means "leave it as it is", not "clear it" —
            // otherwise opening the settings page and saving would wipe every
            // API key, since secrets are never rendered back into the form.
            Kind::Secret => {
                if let Some(raw) = submitted.get(def.key) {
                    if !raw.trim().is_empty() {
                        changes.push((
                            def.key.to_string(),
                            pro_core::settings::validate(def.key, raw)?,
                        ));
                    }
                }
            }
            _ => {
                if let Some(raw) = submitted.get(def.key) {
                    changes.push((def.key.to_string(), pro_core::settings::validate(def.key, raw)?));
                }
            }
        }
    }

    if section.is_some_and(|section| matches!(section.slug, "billing" | "email")) {
        let live = state.live();
        changes.retain(|(key, value)| match value {
            Some(value) => {
                pro_core::settings::validate(key, &live.form_value(key))
                    .ok().flatten().as_ref() != Some(value)
            }
            None => live.is_overridden(key),
        });
    }

    let before = state.live().billing_provider();
    state
        .settings
        .save(&state.db, &changes, member.role, &format!("staff:{}", member.id))
        .await?;
    state.tell(crate::state::News::Settings);
    let after = state.live().billing_provider();
    if changes.iter().any(|(key, _)| key.starts_with("demo.")) {
        pro_db::jobs::enqueue_unique(&state.db, "sync_demos", None, serde_json::json!({})).await?;
    }
    if changes.iter().any(|(key, _)| key.starts_with("mail.")) {
        pro_db::jobs::enqueue(&state.db, "sync_tenant_mail", None, serde_json::json!({})).await?;
    }

    pro_db::audit::record(
        &state.db,
        &format!("staff:{}", member.id),
        "settings.changed",
        None,
        None,
        // The *keys* that changed, never the values — this table must not
        // become a place where API keys are archived in the clear.
        serde_json::json!({
            "keys": changes.iter().map(|(k, _)| k.clone()).collect::<Vec<_>>(),
            "provider_before": before,
            "provider_after": after,
        }),
    )
    .await;

    let mut message = if before != after {
        format!("Settings saved. New checkouts now go to {after}.")
    } else {
        "Settings saved.".to_string()
    };

    if changes.iter().any(|(key, _)| key.starts_with("mail.")) {
        message.push_str(" Tenant email updates are queued; running sites will restart to apply them.");
    }

    // An operator who just filled in SMTP details has to be told here whether
    // mail will now actually leave the machine. Saying only "Settings saved."
    // is how somebody configures SMTP, believes it worked, and finds out from
    // a customer-facing banner that every message is still going to the log —
    // with no indication of which field is missing.
    //
    // Only when this submission touched mail: on a development platform left
    // on the log transport deliberately, every unrelated save would otherwise
    // carry the same complaint. The console's own overview warns about that
    // standing state already.
    let touched_mail = changes.iter().any(|(k, _)| k.starts_with("mail."));
    let mail_problem = touched_mail
        .then(|| state.mailer().not_live_reason())
        .flatten();

    match mail_problem {
        Some(reason) => {
            message.push_str(&format!(" Mail is still not being sent: {reason}."));
            Ok(redirect_with(&back, Flash::warn(message)))
        }
        None => {
            if touched_mail {
                message.push_str(" Platform email delivery is configured.");
            }
            Ok(redirect_with(&back, Flash::ok(message)))
        }
    }
}

// ---------------------------------------------------------------------------
// Plans — which product each plan is, at each provider
// ---------------------------------------------------------------------------

pub(crate) fn title_case(provider: &str) -> &'static str {
    match provider {
        "stripe" => "Stripe",
        "paddle" => "Paddle",
        "polar" => "Polar",
        "gumroad" => "Gumroad",
        _ => "Provider",
    }
}

// ---------------------------------------------------------------------------
// Staff
// ---------------------------------------------------------------------------

pub async fn staff_page(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let chrome = state.chrome(&headers);
    reply::or_page_or_signin(
        "/owner/signin",
        &chrome,
        staff_inner(&state, chrome.theme, &headers, &query).await,
    )
}

async fn staff_inner(
    state: &AppState,
    theme: Theme,
    headers: &HeaderMap,
    query: &HashMap<String, String>,
) -> Result<Response> {
    let member = auth::staff(state, headers).await?;
    let all = pro_db::staff::list(&state.db).await?;
    let is_owner = member.can(StaffRole::Owner);
    let safe = pro_db::second_steps::who_has(&state.db, pro_db::sessions::Subject::Staff).await?;

    let rows: String = all
        .iter()
        .map(|s| {
            // An owner may change anyone's role but their own — demoting
            // yourself out of the console is not a mistake worth offering.
            let role_cell = if is_owner && s.id != member.id {
                let options: String = member
                    .role
                    .assignable()
                    .iter()
                    .map(|r| {
                        format!(
                            r#"<option value="{}"{}>{}</option>"#,
                            attr(r.as_str()),
                            view::flag("selected", *r == s.role),
                            esc(r.label())
                        )
                    })
                    .collect();
                format!(
                    r#"<form method="post" action="/owner/staff/{id}/role" class="inline" style="gap:6px">
{select}<button class="btn tonal small" type="submit">Set</button></form>"#,
                    id = attr(&s.id),
                    select = view::selbox("role", &options, false, "Role"),
                )
            } else {
                esc(s.role.label())
            };

            format!(
                r#"<tr><td><span class="lead">{name}</span><span class="sub">{email}</span></td>
<td>{role}{closed}</td><td>{status}</td><td>{steps}</td><td class="muted">{seen}</td>
<td class="end">{toggle}</td></tr>"#,
                closed = {
                    let less: Vec<String> = pro_core::Area::ALL.iter().filter(|a| s.level(**a) != pro_core::Level::Change)
                        .map(|a| format!("{}: {}", a.label(), s.level(*a).label().to_lowercase())).collect();
                    if less.is_empty() { String::new() } else { format!(r#"<span class="sub">{}</span>"#, esc(&less.join(". "))) }
                },
                steps = if safe.contains(&s.id) { view::status_pill("Two steps", PillKind::Ok) } else { view::status_pill("Password only", PillKind::Warn) },
                name = esc(&s.name),
                email = esc(&s.email),
                role = role_cell,
                status = if s.is_active() {
                    view::status_pill("Active", PillKind::Ok)
                } else {
                    view::status_pill("Disabled", PillKind::Idle)
                },
                seen = esc(&view::when(s.last_login_at.as_deref())),
                toggle = if is_owner && s.id != member.id {
                    let mut more = String::new();
                    if s.role != StaffRole::Owner {
                        more.push_str(&format!(r#"<a class="btn text small" href="/owner/staff/{}">What they see</a>"#, attr(&s.id)));
                    }
                    if safe.contains(&s.id) {
                        more.push_str(&view::action_button(&format!("/owner/staff/{}/two-step", s.id), "Reset two steps", "text small", Some("Reset their two-step sign-in?|For somebody who lost their phone. Make sure it is them: call them, do not answer an email.")));
                    }
                    more + &view::action_button(
                        &format!("/owner/staff/{}/toggle", s.id),
                        if s.is_active() { "Disable" } else { "Enable" },
                        if s.is_active() { "text danger small" } else { "text small" },
                        None,
                    )
                } else {
                    String::new()
                },
            )
        })
        .collect();

    let invite = if is_owner {
        format!(
            r#"{section}<div class="card padded">{form}</div>"#,
            section = view::section("Add a staff login"),
            form = view::form(
                "/owner/staff",
                &format!(
                    r#"<div class="grid2">{name}{email}</div>
{password}
{role}
<button class="btn" type="submit">{add} Create login</button>"#,
                    name = view::field("name", "Name", "text", "", None, true),
                    email = view::field("email", "Email", "email", "", None, true),
                    password = view::field(
                        "password",
                        "Password",
                        "password",
                        "",
                        Some("At least 12 characters — these logins can suspend every site on the platform."),
                        true
                    ),
                    role = view::select(
                        "role",
                        "Role",
                        r#"<option value="support">Support — read only, can restart a site</option>
<option value="admin">Administrator — manage sites and customers</option>
<option value="owner">Owner — also change payment settings</option>"#,
                        None,
                        false
                    ),
                    add = view::svg("add"),
                )
            ),
        )
    } else {
        String::new()
    };

    let body = format!(
        "{head}{table}{invite}",
        head = view::page_head(
            "Staff",
            "Only an owner may change the payment provider or its credentials.",
            ""
        ),
        table = view::table(
            &["Name", "Role", "Status", "", "Last sign-in", "end:"],
            &rows
        ),
        invite = invite,
    );

    Ok(shell(
        state,
        theme,
        "Staff",
        Tab::Staff,
        &member,
        Flash::from_query(query).as_ref(),
        &body,
    ))
}

#[derive(Deserialize)]
pub struct NewStaffForm {
    pub name: String,
    pub email: String,
    pub password: String,
    pub role: String,
}

pub async fn create_staff(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<NewStaffForm>,
) -> Response {
    let chrome = state.chrome(&headers);
    reply::or_redirect("/owner/staff", &chrome, async {
        auth::require_same_origin(&headers, &state.config.host())?;
        let member = auth::staff_with(&state, &headers, StaffRole::Owner).await?;
        let role = StaffRole::parse(form.role.trim())
            .ok_or_else(|| ProError::BadRequest("Unknown role.".into()))?;
        if !member.role.assignable().contains(&role) {
            return Err(ProError::Forbidden(format!(
                "You may not grant the {} role.",
                role.label()
            )));
        }

        let created = pro_db::staff::create(
            &state.db,
            form.email.trim(),
            form.name.trim(),
            &form.password,
            role,
        )
        .await?;

        pro_db::audit::record(
            &state.db,
            &format!("staff:{}", member.id),
            "staff.created",
            None,
            None,
            serde_json::json!({"staff": created.id, "role": role.as_str()}),
        )
        .await;
        Ok(redirect_with("/owner/staff", Flash::ok("Staff login created.")))
    }.await)
}

#[derive(Deserialize)]
pub struct RoleForm {
    pub role: String,
}

pub async fn set_staff_role(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Form(form): Form<RoleForm>,
) -> Response {
    let chrome = state.chrome(&headers);
    reply::or_redirect("/owner/staff", &chrome, async {
        auth::require_same_origin(&headers, &state.config.host())?;
        let member = auth::staff_with(&state, &headers, StaffRole::Owner).await?;
        let role = StaffRole::parse(form.role.trim())
            .ok_or_else(|| ProError::BadRequest("Unknown role.".into()))?;

        pro_db::staff::set_role(&state.db, &member, &id, role).await?;
        pro_db::audit::record(
            &state.db,
            &format!("staff:{}", member.id),
            "staff.role_changed",
            None,
            None,
            serde_json::json!({"staff": id, "role": role.as_str()}),
        )
        .await;
        Ok(redirect_with("/owner/staff", Flash::ok("Role updated.")))
    }.await)
}

/// `GET /owner/staff/{id}`: the parts of the console open to somebody.
pub async fn staff_areas(State(state): State<AppState>, headers: HeaderMap, Path(id): Path<String>, Query(query): Query<HashMap<String, String>>) -> Response {
    let chrome = state.chrome(&headers);
    reply::or_page_or_signin("/owner/signin", &chrome, async {
        let member = auth::staff_with(&state, &headers, StaffRole::Owner).await?;
        let s = pro_db::staff::get(&state.db, &id).await?;
        if s.role == StaffRole::Owner {
            return Err(ProError::BadRequest("An owner sees everything.".into()));
        }
        let areas: String = pro_core::Area::ALL.iter().map(|a| {
            let options: String = pro_core::Level::ALL.iter().map(|l| format!(r#"<option value="{}"{}>{}</option>"#, l.as_str(), view::flag("selected", s.level(*a) == *l), l.label())).collect();
            view::select(a.key(), a.label(), &options, None, false)
        }).collect();
        let body = format!(
            r#"{}<form method="post" action="/owner/staff/{}"><div class="card padded"><p class="hint" style="margin-bottom:16px">“As their role” is what every {} may do. Closed parts are not in their menu, and their addresses do not open.</p><div class="grid2">{areas}</div><button class="btn" type="submit">Save</button></div></form>"#,
            view::page_head(&s.name, &format!("What {} can open in the console.", esc(&s.email)), r#"<a class="btn text" href="/owner/staff">Back</a>"#),
            attr(&s.id), esc(&s.role.label().to_lowercase()),
        );
        Ok(shell(&state, chrome.theme, &s.name, Tab::Staff, &member, Flash::from_query(&query).as_ref(), &body))
    }.await)
}

/// `POST /owner/staff/{id}`.
pub async fn save_staff_areas(State(state): State<AppState>, headers: HeaderMap, Path(id): Path<String>, Form(form): Form<HashMap<String, String>>) -> Response {
    let chrome = state.chrome(&headers);
    reply::or_redirect(&format!("/owner/staff/{id}"), &chrome, async {
        auth::require_same_origin(&headers, &state.config.host())?;
        let member = auth::staff_with(&state, &headers, StaffRole::Owner).await?;
        let s = pro_db::staff::get(&state.db, &id).await?;
        let areas = pro_core::Area::ALL.into_iter().filter_map(|a| Some((a, pro_core::Level::parse(form.get(a.key())?)?))).filter(|(_, l)| *l != pro_core::Level::Change).collect();
        pro_db::staff::set_areas(&state.db, &s.id, &areas).await?;
        pro_db::audit::record(&state.db, &format!("staff:{}", member.id), "staff.areas_changed", None, None, serde_json::json!({"staff": s.id, "areas": areas.iter().map(|(a, l)| (a.key(), l.as_str())).collect::<HashMap<_, _>>()})).await;
        Ok(redirect_with("/owner/staff", Flash::ok(format!("Saved for {}.", s.name))))
    }.await)
}

/// `POST /owner/staff/{id}/two-step`.
pub async fn reset_staff_steps(State(state): State<AppState>, headers: HeaderMap, Path(id): Path<String>) -> Response {
    let chrome = state.chrome(&headers);
    reply::or_redirect("/owner/staff", &chrome, async {
        auth::require_same_origin(&headers, &state.config.host())?;
        let member = auth::staff_with(&state, &headers, StaffRole::Owner).await?;
        if id == member.id {
            return Err(ProError::BadRequest("Change your own under Account.".into()));
        }
        let s = pro_db::staff::get(&state.db, &id).await?;
        crate::two_step::reset(&state, crate::here::Side::Owner, &s.id, &format!("staff:{}", member.id)).await?;
        Ok(redirect_with("/owner/staff", Flash::ok(format!("{} signs in with a password alone now, and sets two steps up again.", s.name))))
    }.await)
}

pub async fn toggle_staff(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    let chrome = state.chrome(&headers);
    reply::or_redirect("/owner/staff", &chrome, async {
        auth::require_same_origin(&headers, &state.config.host())?;
        let member = auth::staff_with(&state, &headers, StaffRole::Owner).await?;
        let target = pro_db::staff::get(&state.db, &id).await?;
        let next = if target.is_active() { "disabled" } else { "active" };

        pro_db::staff::set_status(&state.db, &member, &id, next).await?;
        pro_db::audit::record(
            &state.db,
            &format!("staff:{}", member.id),
            "staff.status_changed",
            None,
            None,
            serde_json::json!({"staff": id, "status": next}),
        )
        .await;
        Ok(redirect_with("/owner/staff", Flash::ok("Updated.")))
    }.await)
}

// ---------------------------------------------------------------------------
// Your account
// ---------------------------------------------------------------------------

/// The signed-in operator's own page: who they are, and a password change.
/// Every role may use it — it only ever touches the caller's own login.
pub async fn account_page(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let chrome = state.chrome(&headers);
    reply::or_page_or_signin(
        "/owner/signin",
        &chrome,
        account_inner(&state, chrome.theme, &headers, &query).await,
    )
}

async fn account_inner(
    state: &AppState,
    theme: Theme,
    headers: &HeaderMap,
    query: &HashMap<String, String>,
) -> Result<Response> {
    let member = auth::staff(state, headers).await?;

    let fact = |icon: &str, tint: &str, label: &str, value: &str| {
        format!(
            r#"<div class="row"><span class="ic tint-{tint}">{icon}</span>
<div class="body"><span class="title">{value}</span><span class="detail">{label}</span></div></div>"#,
            tint = tint,
            icon = view::svg(icon),
            value = esc(value),
            label = esc(label),
        )
    };
    let body = format!(
        r#"{head}{section_you}<div class="card rows">{name}{email}{role}</div>
{two_step}{section_password}<div class="card padded">{password}</div>"#,
        two_step = crate::two_step::section(state, crate::here::Side::Owner, &member.id).await?,
        head = view::page_head("Your account", "Your own console login.", ""),
        section_you = view::section("Your details"),
        name = fact("people", "purple", "Name", &member.name),
        email = fact("mail", "blue", "Email", &member.email),
        role = fact("shield", "amber", "Role", member.role.label()),
        section_password = view::section("Change password"),
        password = view::form(
            "/owner/account/password",
            &format!(
                r#"{current}{new}{confirm}
<button class="btn" type="submit">{lock} Change password</button>"#,
                current = view::field("current", "Current password", "password", "", None, true),
                new = view::field(
                    "new_password",
                    "New password",
                    "password",
                    "",
                    Some("At least 12 characters. This signs you out everywhere, including here."),
                    true
                ),
                confirm = view::field(
                    "confirm_password",
                    "Repeat new password",
                    "password",
                    "",
                    None,
                    true
                ),
                lock = view::svg("lock"),
            )
        ),
    );

    Ok(reply::may_use_passkeys(shell(
        state,
        theme,
        "Your account",
        Tab::Account,
        &member,
        Flash::from_query(query).as_ref(),
        &body,
    )))
}

/// Lenient in the extractor, strict in the handler: a missing field is a
/// "not correct" message, not a bare 422 from axum.
#[derive(Deserialize, Default)]
#[serde(default)]
pub struct StaffPasswordForm {
    pub current: String,
    pub new_password: String,
    pub confirm_password: String,
}

pub async fn change_password(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<StaffPasswordForm>,
) -> Response {
    let chrome = state.chrome(&headers);
    reply::or_redirect("/owner/account", &chrome, async {
        auth::require_same_origin(&headers, &state.config.host())?;
        let member = auth::staff(&state, &headers).await?;

        // The session alone is not enough: it is exactly what a stolen cookie
        // gives an attacker, who could otherwise lock the operator out.
        if !pro_db::accounts::verify_password(&form.current, &member.password_hash) {
            return Err(ProError::BadRequest("Your current password is not correct.".into()));
        }
        // An operator has no emailed reset, so a typo here is a lock-out.
        if form.new_password != form.confirm_password {
            return Err(ProError::BadRequest("The two new passwords do not match.".into()));
        }
        if form.new_password == form.current {
            return Err(ProError::BadRequest(
                "Choose a password different from the current one.".into(),
            ));
        }
        // Enforces the staff minimum and ends every session for this login.
        pro_db::staff::set_password(&state.db, &member.id, &form.new_password).await?;

        pro_db::audit::record(
            &state.db,
            &format!("staff:{}", member.id),
            "staff.password_changed",
            None,
            None,
            serde_json::json!({"staff": member.id}),
        )
        .await;
        Ok(redirect_with(
            "/owner/signin",
            Flash::ok("Password changed. Sign in with the new one."),
        ))
    }.await)
}

/// Replay one failed billing webhook.
pub async fn replay_webhook(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((provider, event_id)): Path<(String, String)>,
) -> Response {
    let chrome = state.chrome(&headers);
    reply::or_redirect("/owner/activity", &chrome, async {
        auth::require_same_origin(&headers, &state.config.host())?;
        auth::staff_with(&state, &headers, StaffRole::Admin).await?;
        // An event id in a URL is one an operator read off this screen; the
        // path-decoded value is matched exactly, never interpolated.
        let outcome = crate::webhooks::replay_event(&state, &provider, &event_id).await?;
        Ok(redirect_with(
            "/owner/activity",
            Flash::ok(format!("Replayed: {outcome}")),
        ))
    }.await)
}

// ---------------------------------------------------------------------------
// Activity: audit trail, jobs, webhooks
// ---------------------------------------------------------------------------

pub async fn activity(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let chrome = state.chrome(&headers);
    reply::or_page_or_signin(
        "/owner/signin",
        &chrome,
        activity_inner(&state, chrome.theme, &headers, &query).await,
    )
}

async fn activity_inner(
    state: &AppState,
    theme: Theme,
    headers: &HeaderMap,
    query: &HashMap<String, String>,
) -> Result<Response> {
    let member = auth::staff(state, headers).await?;

    let events = pro_db::audit::list(&state.db, None, None, 100, 0).await?;
    let failed_jobs = pro_db::jobs::list_failed(&state.db, 50).await?;
    let failed_hooks = pro_db::audit::failed_webhooks(&state.db, 50).await?;

    let mut body = view::page_head(
        "Activity",
        "What the platform has done, and anything it could not finish.",
        "",
    );

    if !failed_jobs.is_empty() {
        let job_rows: String = failed_jobs
            .iter()
            .map(|j| {
                format!(
                    r#"<tr><td><span class="lead">{kind}</span></td><td class="mono muted">{tenant}</td>
<td class="muted wrap">{error}</td><td class="muted">{when}</td>
<td class="end">{retry}</td></tr>"#,
                    kind = esc(&j.kind),
                    tenant = esc(j.tenant_id.as_deref().unwrap_or("—")),
                    error = esc(j.last_error.as_deref().unwrap_or("")),
                    when = esc(&view::when(Some(&j.created_at))),
                    retry = view::action_button(
                        &format!("/owner/jobs/{}/retry", j.id),
                        "Retry",
                        "tonal small",
                        None
                    ),
                )
            })
            .collect();
        body.push_str(&view::section("Failed background jobs"));
        body.push_str(&view::banner(
            BannerKind::Warn,
            "These have exhausted their retries and are waiting for a decision.",
        ));
        body.push_str(&view::table(
            &["Job", "Site", "Error", "Queued", "end:"],
            &job_rows,
        ));
    }

    if !failed_hooks.is_empty() {
        let hook_rows: String = failed_hooks
            .iter()
            .map(|(provider, event_id, event_type, error)| {
                format!(
                    r#"<tr><td><span class="lead">{provider}</span></td>
<td class="mono muted wrap">{event_id}</td>
<td>{event_type}</td><td class="muted wrap">{error}</td>
<td class="end">{replay}</td></tr>"#,
                    provider = esc(provider),
                    event_id = esc(event_id),
                    event_type = esc(event_type),
                    error = esc(error),
                    replay = view::action_button(
                        &format!(
                            "/owner/webhooks/{}/{}/replay",
                            view::urlencode(provider),
                            view::urlencode(event_id)
                        ),
                        "Replay",
                        "tonal small",
                        Some(
                            "Re-run this event?|Its effects apply again. Idempotent effects are \
                             safe, but read the error first."
                        )
                    ),
                )
            })
            .collect();
        body.push_str(&view::section("Billing events that could not be processed"));
        body.push_str(&view::banner(
            BannerKind::Warn,
            "A customer's subscription may be out of step with what they are being charged. \
             Each is kept so it can be replayed.",
        ));
        body.push_str(&view::table(
            &["Provider", "Event", "Type", "Error", "end:"],
            &hook_rows,
        ));
    }

    let event_rows: String = if events.is_empty() {
        view::empty_row(4, "Nothing has happened yet.")
    } else {
        events
            .iter()
            .map(|e| {
                format!(
                    r#"<tr><td><span class="lead">{action}</span></td><td class="mono muted">{actor}</td>
<td class="mono">{tenant}</td><td class="muted">{when}</td></tr>"#,
                    action = esc(&e.action),
                    actor = esc(&e.actor),
                    tenant = e
                        .tenant_id
                        .as_deref()
                        .map(|t| format!(
                            r#"<a href="/owner/sites/{}">{}</a>"#,
                            attr(t),
                            esc(&t[..t.len().min(8)])
                        ))
                        .unwrap_or_else(|| "—".into()),
                    when = esc(&view::when(Some(&e.created_at))),
                )
            })
            .collect()
    };
    body.push_str(&view::section("Audit trail"));
    body.push_str(&view::table(
        &["Action", "Actor", "Site", "When"],
        &event_rows,
    ));

    Ok(shell(
        state,
        theme,
        "Activity",
        Tab::Activity,
        &member,
        Flash::from_query(query).as_ref(),
        &body,
    ))
}

pub async fn retry_job(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    let chrome = state.chrome(&headers);
    reply::or_redirect("/owner/activity", &chrome, async {
        auth::require_same_origin(&headers, &state.config.host())?;
        auth::staff_with(&state, &headers, StaffRole::Admin).await?;
        pro_db::jobs::retry(&state.db, &id).await?;
        Ok(redirect_with("/owner/activity", Flash::ok("Job requeued.")))
    }.await)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn owner_views(role: StaffRole) -> Vec<pro_db::settings::SettingView> {
        let config = {
            let mut c: pro_core::Config = serde_json::from_value(serde_json::json!({
                "url": "https://pro.example.com",
                "subdomainBase": "sites.example.com",
            }))
            .unwrap();
            c.plans = pro_core::plans::default_plans();
            std::sync::Arc::new(c)
        };
        let live = pro_core::Effective::new(config, Default::default());
        pro_db::settings::view_for(&live, role)
    }

    /// Every boolean must render a presence companion.
    ///
    /// Without it, a submission that omits a switch reads as the switch being
    /// off — and `signup.enabled` quietly becoming false is an outage nobody
    /// would trace back to a settings save. This is the regression guard for
    /// exactly that bug.
    #[test]
    fn booleans_render_a_presence_marker() {
        let views = owner_views(StaffRole::Owner);

        let mut checked = 0;
        for item in &views {
            let html = render_setting(item);
            if matches!(item.def.kind, Kind::Bool) {
                checked += 1;
                assert!(
                    html.contains(&format!(r#"name="__present.{}""#, item.def.key)),
                    "{} is a boolean with no presence marker: {html}",
                    item.def.key
                );
                // And it is an M3 switch now, not a bare checkbox.
                assert!(html.contains(r#"class="switch""#), "got {html}");
            } else {
                assert!(
                    !html.contains("__present."),
                    "{} is not a boolean and should have no marker",
                    item.def.key
                );
            }
        }
        assert!(checked >= 5, "expected several booleans, found {checked}");
    }

    /// A locked switch still renders its marker, so an administrator saving
    /// the form does not depend on the field being editable to keep its value
    /// — the save path's role check is what protects it.
    #[test]
    fn locked_booleans_still_render_a_marker() {
        let views = owner_views(StaffRole::Admin);

        let locked_bool = views
            .iter()
            .find(|v| matches!(v.def.kind, Kind::Bool) && !v.editable)
            .expect("an admin should see at least one locked switch");
        let html = render_setting(locked_bool);
        assert!(html.contains("disabled"));
        assert!(html.contains("__present."));
        // And it says *why* it is locked, rather than just being inert.
        assert!(html.contains("badge locked"), "got {html}");
    }

    /// A stored secret is never echoed back into the form — the placeholder is
    /// the only thing that says one exists.
    #[test]
    fn secrets_are_never_rendered_back() {
        let views = owner_views(StaffRole::Owner);
        let secret = views
            .iter()
            .find(|v| matches!(v.def.kind, Kind::Secret))
            .expect("the registry has secrets");
        let html = render_setting(secret);
        assert!(html.contains(r#"value="""#), "got {html}");
        assert!(html.contains(r#"type="password""#));
    }
    #[test]
    fn every_setting_has_one_directory_page() {
        for setting in pro_core::settings::REGISTRY {
            assert_eq!(
                SETTINGS_SECTIONS.iter().filter(|section| section.includes(setting)).count(),
                1,
                "{} must have one page",
                setting.key,
            );
        }
        for (index, section) in SETTINGS_SECTIONS.iter().enumerate() {
            assert!(SETTINGS_SECTIONS[index + 1..].iter().all(|other| other.slug != section.slug));
            assert!(view::svg(section.icon).contains("<path"), "missing icon for {}", section.slug);
        }
    }

}
