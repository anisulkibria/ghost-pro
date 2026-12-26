//! Opening a site's admin in one click, and passing a site to somebody else.
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::response::Response;
use pro_core::{BillingMode, ProError, Result, StaffRole, Tenant, TenantStatus};
use std::collections::HashMap;

use crate::auth;
use crate::reply::{self, redirect_with};
use crate::state::AppState;
use crate::view::{self, Flash};

/// Refuse when another website sent the browser here. Opening an admin is a
/// GET, so that it can be a plain link in a new tab: a form would be stopped
/// by this page's own policy when it is sent on to another address.
pub(crate) fn from_here(headers: &HeaderMap) -> Result<()> {
    match headers.get("sec-fetch-site").and_then(|v| v.to_str().ok()) {
        Some("cross-site" | "same-site") => Err(ProError::Forbidden("Open this from the dashboard.".into())),
        _ => Ok(()),
    }
}

/// Start the site if it sleeps, and get a link that signs in once.
async fn open(state: &AppState, tenant: &Tenant, email: Option<&str>) -> Result<String> {
    if !tenant.status.is_routable() {
        return Err(ProError::BadRequest("This site cannot be opened right now.".into()));
    }
    let origin = state.config.public_origin(&crate::own::host_of(state, tenant).await?);
    crate::sleep::wake(state, tenant).await?;
    match crate::site::sign_in_path(state, tenant, email).await {
        // Past the site's own maintenance page or password too, so that the
        // admin's previews of the site work.
        Ok(path) => crate::rules::way_in(state, tenant, &origin, &path).await,
        // An older CMS cannot do this; its own sign-in page still works.
        Err(ProError::NotFound(_)) => Ok(format!("{origin}/vuuut/")),
        Err(e) => Err(e),
    }
}

/// A site staff may sign in to now.
async fn for_staff(state: &AppState, id: &str) -> Result<Tenant> {
    let tenant = pro_db::tenants::get(&state.db, id).await?;
    if !tenant.allows_support() {
        return Err(ProError::Forbidden(
            "This customer has not allowed support to sign in. They can switch it on under \
             Settings on their site's page."
                .into(),
        ));
    }
    Ok(tenant)
}

/// `GET /owner/sites/{id}/open`. One's own sites open at once; for a
/// customer's, staff say why first.
pub async fn owner_open(State(state): State<AppState>, headers: HeaderMap, Path(id): Path<String>, Query(query): Query<HashMap<String, String>>) -> Response {
    let chrome = state.chrome(&headers);
    reply::or_redirect(&format!("/owner/sites/{id}"), &chrome, async {
        from_here(&headers)?;
        let member = auth::staff_with(&state, &headers, StaffRole::Support).await?;
        let tenant = for_staff(&state, &id).await?;
        if tenant.is_own() {
            let to = open(&state, &tenant, None).await?;
            pro_db::audit::record(&state.db, &format!("staff:{}", member.id), "tenant.admin_opened",
                Some(&tenant.id), Some(&tenant.account_id), serde_json::json!({"by": member.email})).await;
            return Ok(reply::redirect(&to));
        }
        let body = format!(
            r#"{}<div class="card padded narrow">{}</div>"#,
            view::page_head(&format!("Open {}", tenant.name), "This is a customer's site. They see when you were there, and why.", ""),
            view::form(&format!("/owner/sites/{}/open", tenant.id), &format!(
                r#"{}<button class="btn" type="submit">{} Open admin</button>"#,
                view::field_full("reason", "Why do you open it?", "text", query.get("reason").map(String::as_str).unwrap_or(""), Some("Such as “Request #1042: the menu is empty on phones”."), r#" required minlength="5" maxlength="200" autofocus"#),
                view::svg("open"),
            )),
        );
        Ok(crate::console::shell(&state, chrome.theme, &tenant.name, crate::console::Tab::Sites, &member, Flash::from_query(&query).as_ref(), &body))
    }.await)
}

/// `POST /owner/sites/{id}/open`.
pub async fn owner_open_why(State(state): State<AppState>, headers: HeaderMap, Path(id): Path<String>, axum::Form(form): axum::Form<HashMap<String, String>>) -> Response {
    let chrome = state.chrome(&headers);
    reply::or_redirect(&format!("/owner/sites/{id}/open"), &chrome, async {
        auth::require_same_origin(&headers, &state.config.host())?;
        let member = auth::staff_with(&state, &headers, StaffRole::Support).await?;
        let tenant = for_staff(&state, &id).await?;
        let reason: String = form.get("reason").map(|r| r.trim()).unwrap_or("").chars().take(200).collect();
        if reason.chars().count() < 5 {
            return Err(ProError::BadRequest("Say in a few words why you open this site.".into()));
        }
        let to = open(&state, &tenant, None).await?;
        pro_db::audit::record(&state.db, &format!("staff:{}", member.id), "tenant.admin_opened",
            Some(&tenant.id), Some(&tenant.account_id), serde_json::json!({"by": member.email, "reason": reason})).await;
        Ok(reply::leave(&to))
    }.await)
}

/// When staff signed in to a site, for its owner.
pub async fn visits_of_support(state: &AppState, tenant: &Tenant) -> Result<String> {
    let mut rows = String::new();
    for e in pro_db::audit::list(&state.db, Some(&tenant.id), None, 500, 0).await?.iter().filter(|e| e.action == "tenant.admin_opened").take(10) {
        let name = match e.actor.strip_prefix("staff:") {
            Some(id) => pro_db::staff::get(&state.db, id).await.map(|s| s.name).unwrap_or_default(),
            None => String::new(),
        };
        rows.push_str(&format!(
            r#"<tr><td class="muted">{}</td><td>{}</td><td class="wrap">{}</td></tr>"#,
            view::esc(&view::when(Some(&e.created_at))),
            view::esc(name.split_whitespace().next().unwrap_or("Support")),
            view::esc(e.meta["reason"].as_str().unwrap_or("No reason was asked for then.")),
        ));
    }
    Ok(if rows.is_empty() { String::new() } else { view::table(&["Support was here", "Who", "Why"], &rows) })
}

/// `GET /dashboard/sites/{id}/open`: as themselves when the site knows their
/// address, otherwise as its owner, who they are.
pub async fn customer_open(State(state): State<AppState>, headers: HeaderMap, Path(id): Path<String>) -> Response {
    let chrome = state.chrome(&headers);
    reply::or_redirect(&format!("/dashboard/sites/{id}"), &chrome, async {
        from_here(&headers)?;
        let account = auth::account(&state, &headers, pro_core::Need::Work).await?;
        let tenant = auth::owned_any(&state, &account, &id).await?;
        Ok(reply::redirect(&open(&state, &tenant, Some(&account.me.email)).await?))
    }.await)
}

/// `POST /dashboard/sites/{id}/support`: let platform staff sign in for a
/// week, or stop letting them.
pub async fn customer_support(State(state): State<AppState>, headers: HeaderMap, Path(id): Path<String>, axum::Form(form): axum::Form<HashMap<String, String>>) -> Response {
    let back = format!("/dashboard/sites/{id}/settings");
    let chrome = state.chrome(&headers);
    reply::or_redirect(&back, &chrome, async {
        auth::require_same_origin(&headers, &state.config.host())?;
        let account = auth::account(&state, &headers, pro_core::Need::Work).await?;
        let tenant = auth::owned_tenant(&state, &account, &id).await?;
        let allow = form.get("allow").map(String::as_str) == Some("yes");
        let until = allow.then(|| pro_core::days_from_now(7));
        pro_db::tenants::set_support_until(&state.db, &tenant.id, until.as_deref()).await?;
        pro_db::audit::record(&state.db, &account.actor(),
            if allow { "tenant.support_allowed" } else { "tenant.support_ended" },
            Some(&tenant.id), Some(&account.id), serde_json::json!({})).await;
        Ok(redirect_with(&back, Flash::ok(if allow {
            "Support can sign in to this site for 7 days. Each time is in its history."
        } else {
            "Support can no longer sign in to this site."
        })))
    }.await)
}

/// `POST /owner/sites/{id}/hand-over`: make one of the owner's sites a
/// customer's, or take a customer's site over.
pub async fn hand_over(State(state): State<AppState>, headers: HeaderMap, Path(id): Path<String>, axum::Form(form): axum::Form<HashMap<String, String>>) -> Response {
    let back = format!("/owner/sites/{id}/settings");
    let chrome = state.chrome(&headers);
    reply::or_redirect(&back, &chrome, async {
        auth::require_same_origin(&headers, &state.config.host())?;
        let member = auth::staff_with(&state, &headers, StaffRole::Admin).await?;
        let actor = format!("staff:{}", member.id);
        let tenant = pro_db::tenants::get(&state.db, &id).await?;
        if tenant.status != TenantStatus::Active {
            return Err(ProError::BadRequest("Only a site that is up can change hands.".into()));
        }
        let field = |k: &str| form.get(k).map(|v| v.trim()).unwrap_or("");
        // The copy belongs to whoever had the site.
        crate::staging::remove(&state, &tenant.id).await?;
        let message = match field("to") {
            "customer" => to_customer(&state, &tenant, field("email"), field("name"), field("plan"), field("terms"), field("days")).await?,
            "me" => to_owner(&state, &tenant).await?,
            _ => return Err(ProError::BadRequest("Choose who gets the site.".into())),
        };
        pro_db::audit::record(&state.db, &actor, "tenant.handed_over", Some(&tenant.id), None,
            serde_json::json!({"to": field("to"), "plan": field("plan"), "terms": field("terms")})).await;
        Ok(redirect_with(&back, Flash::ok(message)))
    }.await)
}

pub async fn to_customer(state: &AppState, tenant: &Tenant, email: &str, name: &str, plan: &str, terms: &str, days: &str) -> Result<String> {
    if !tenant.is_own() {
        return Err(ProError::BadRequest("This site belongs to a customer already.".into()));
    }
    let live = state.live();
    let plan = live
        .plan(plan)
        .filter(|p| p.slug != pro_core::plans::INTERNAL)
        .ok_or_else(|| ProError::BadRequest("Choose a plan.".into()))?;
    let days: i64 = if days.is_empty() { 0 } else { days.parse().ok().filter(|d| (0..=3650).contains(d)).ok_or_else(|| ProError::BadRequest("Days must be a number from 0 to 3650.".into()))? };
    if !matches!(terms, "free" | "trial") {
        return Err(ProError::BadRequest("Choose whether the customer pays.".into()));
    }
    if terms == "trial" && days == 0 {
        return Err(ProError::BadRequest("Say how many days they have before they start to pay.".into()));
    }

    let (account, new) = match pro_db::accounts::find_by_email(&state.db, email).await? {
        Some(a) => (a, false),
        None => {
            if name.is_empty() {
                return Err(ProError::BadRequest("There is no customer with that email yet. Add their name to create one.".into()));
            }
            // A password nobody knows: they choose their own from the link.
            let hash = pro_db::accounts::hash_password(&pro_core::ids::secret_token())?;
            let made = pro_db::accounts::create(&state.db, email, name, &hash).await?;
            // The link proves the address, so there is nothing else to confirm.
            pro_db::accounts::mark_verified(&state.db, &made.id).await?;
            (made, true)
        }
    };

    let until = (terms == "free" && days > 0).then(|| pro_core::days_from_now(days));
    let mode = if terms == "free" { BillingMode::Complimentary } else { BillingMode::Subscription };
    leave_demo_zone(state, tenant).await?;
    pro_db::tenants::hand_over(&state.db, &tenant.id, &account.id, mode, &plan.slug, until.as_deref()).await?;
    let fresh = pro_db::tenants::get(&state.db, &tenant.id).await?;
    if mode == BillingMode::Subscription {
        pro_db::subscriptions::upsert(&state.db, pro_db::subscriptions::Upsert {
            account_id: &account.id,
            tenant_id: Some(&tenant.id),
            plan_slug: Some(&plan.slug),
            provider: "manual",
            status: Some("trialing"),
            current_period_start: Some(&pro_core::now_iso()),
            trial_ends_at: Some(&pro_core::days_from_now(days)),
            ..Default::default()
        }).await?;
    }
    settle(state, &fresh, &plan).await?;

    let link = if new {
        let token = pro_db::tokens::issue(&state.db, pro_db::tokens::RESET_PASSWORD, "account", &account.id, serde_json::json!({})).await?;
        state.url(&format!("/reset?token={}", view::urlencode(&token)))
    } else {
        state.url(&format!("/dashboard/sites/{}", tenant.id))
    };
    // Somebody just asked for this, so it goes out from a local install too.
    let sent = state.send(pro_mail::templates::site_handed_over(
        &live.platform_name(), &account.email, &account.name, &tenant.name, &link, new,
    )).await;
    Ok(match (sent.is_ok() && state.mailer().is_live(), new) {
        (true, _) => format!("{} now belongs to {}. They have been emailed.", tenant.name, account.email),
        (false, true) => format!("{} now belongs to {}. No email was sent, so give them this link to choose a password: {link}", tenant.name, account.email),
        (false, false) => format!("{} now belongs to {}.", tenant.name, account.email),
    })
}

async fn to_owner(state: &AppState, tenant: &Tenant) -> Result<String> {
    if tenant.is_own() {
        return Err(ProError::BadRequest("This site is yours already.".into()));
    }
    let paying = pro_db::subscriptions::for_tenant(&state.db, &tenant.id).await?
        .is_some_and(|s| s.is_entitled() && s.provider_subscription_id.is_some());
    if paying {
        return Err(ProError::Conflict("The customer is paying for this site. Cancel their subscription first.".into()));
    }
    let house = pro_db::accounts::house(&state.db).await?;
    pro_db::subscriptions::close_manual(&state.db, &tenant.id).await?;
    pro_db::tenants::hand_over(&state.db, &tenant.id, &house.id, BillingMode::Internal, pro_core::plans::INTERNAL, None).await?;
    let fresh = pro_db::tenants::get(&state.db, &tenant.id).await?;
    let plan = state.live().plan_for(&fresh).ok_or_else(|| ProError::internal("no plan for own sites"))?;
    settle(state, &fresh, &plan).await?;
    Ok(format!("{} is now one of your own sites.", tenant.name))
}

/// A demo's address is in the owner's shop window, and the theme needs it
/// back for its next demo. A customer's site goes to the ordinary zone.
async fn leave_demo_zone(state: &AppState, tenant: &Tenant) -> Result<()> {
    if !tenant.is_demo() {
        return Ok(());
    }
    let home = state.config.tenant_host(&tenant.slug);
    for d in pro_db::domains::list_for_tenant(&state.db, &tenant.id).await? {
        if d.kind == pro_core::DomainKind::Subdomain && d.domain != home {
            pro_db::domains::move_built_in(&state.db, &d.id, &home).await?;
        }
    }
    Ok(())
}

/// Give a site the limits of its new plan, and take off what made it a demo.
async fn settle(state: &AppState, tenant: &Tenant, plan: &pro_core::Plan) -> Result<()> {
    let plan = Box::new(plan.clone());
    crate::agent::ask(state, crate::agent::Ask::Settle { site: tenant.id.clone(), plan }).await.map(|_| ())
}

pub(crate) async fn settle_here(state: &AppState, tenant: &Tenant, plan: &pro_core::Plan) -> Result<()> {
    if !tenant.is_demo() {
        let _ = tokio::fs::remove_file(pro_provision::build::clean_copy(&state.config, &tenant.id)).await;
    }
    let dir = state.config.tenant_dir(&tenant.id);
    let demo = state.live().demo_block(tenant);
    let origin = state.config.public_origin(&crate::own::host_of(state, tenant).await?);
    pro_provision::config_file::update(&dir, &state.config.tenants.env, |body| {
        pro_provision::config_file::set_demo(body, demo);
        body["url"] = serde_json::json!(origin);
    })
    .await?;
    pro_provision::apply_plan(&state.db, &state.config, &state.supervisor, tenant, plan).await?;
    state.tell(crate::state::News::Hosts);
    Ok(())
}
