//! What somebody can do about their own account: take everything the platform
//! has about them away, close it, and choose which emails they want.
use axum::extract::{Query, State};
use axum::http::HeaderMap;
use axum::response::Response;
use pro_core::{Account, ProError, Result};
use std::collections::HashMap;

use crate::auth;
use crate::here::Fields;
use crate::reply::{self, redirect_with};
use crate::state::AppState;
use crate::view::{self, esc, Flash};

/// The last parts of the Account page.
pub async fn section(state: &AppState, me: &Account) -> Result<String> {
    let blocked = why_not(state, me).await?;
    let sites = pro_db::tenants::list_for_account(&state.db, &me.id).await?.iter().filter(|t| t.status != pro_core::TenantStatus::Deleted).count();
    Ok(format!(
        r#"{}{}<form method="post" action="/dashboard/account/emails"><div class="card rows settings">{}</div><button class="btn outlined" type="submit">Save</button></form>
{}<div class="card padded"><p class="flat">A file with everything we have about you: your details, sites, payments, emails we sent, requests, and what happened in your account. The content of a site is in its own file, under Backups on the site's page.</p><a class="btn outlined" href="/dashboard/account/export">{} Download your data</a></div>
{}<div class="card padded">{}</div>"#,
        view::section("For your own programs") + &view::rows(&view::row("code", "slate", "API and webhooks", "Keys to work with your sites from a script, and addresses that are told what happens.", r#"<a class="btn outlined small" href="/dashboard/api">Open</a>"#)),
        view::section("Emails"),
        crate::own::switch_row("tips", "Advice for getting started", "One or two emails after you make a site. Messages about payments, limits and problems always come.", me.tips),
        view::section("Your data"),
        view::svg("download"),
        view::section("Delete your account"),
        match blocked {
            Some(why) => format!(r#"<p class="flat">{}</p>"#, esc(&why)),
            None => view::form("/dashboard/account/delete", &format!(
                r#"<p class="flat">{} You are signed out. For 30 days you can change your mind with the link we email you; after that your details are deleted. We keep payments without your name, as the law asks.</p><div class="grid2">{}{}</div><button class="btn danger" type="submit">Delete my account</button>"#,
                match sites { 0 => String::new(), 1 => "Your site is closed at once.".into(), n => format!("Your {n} sites are closed at once.") },
                view::field_full("confirm", "Your email address, to be sure", "email", "", None, r#" required autocomplete="off""#),
                view::field_full("password", "Current password", "password", "", None, r#" required autocomplete="current-password""#),
            )),
        },
    ))
}

/// Why an account cannot be closed yet: money would go on being taken for
/// sites that are gone.
pub async fn why_not(state: &AppState, a: &Account) -> Result<Option<String>> {
    let subs = pro_db::subscriptions::list_for_account(&state.db, &a.id).await?;
    let extras = pro_db::extras::for_account(&state.db, &a.id).await?;
    let paying = subs.iter().any(|s| s.provider != "manual" && s.is_entitled() && !s.cancel_at_period_end) || extras.iter().any(|e| !e.is_given() && e.is_on() && !e.cancel_at_period_end);
    Ok(paying.then(|| "You still have a running subscription. Cancel it under Billing first, so that no more payments are taken.".into()))
}

/// Everything the platform has about one person. `staff` adds what is not
/// theirs to see: the notes staff keep.
pub async fn everything(state: &AppState, a: &Account, staff: bool) -> Result<serde_json::Value> {
    use serde_json::json;
    let mut sites = Vec::new();
    for t in pro_db::tenants::list_for_account(&state.db, &a.id).await? {
        let domains: Vec<String> = pro_db::domains::list_for_tenant(&state.db, &t.id).await?.into_iter().map(|d| d.domain).collect();
        sites.push(json!({
            "name": t.name, "address": state.config.tenant_host(&t.slug), "domains": domains, "plan": t.plan_slug, "status": t.status.as_str(),
            "created_at": t.created_at, "last_visit_at": t.last_request_at, "storage_bytes": t.storage_bytes,
            "usage": pro_db::usage::history(&state.db, &t.id, 400).await?,
        }));
    }
    let mut requests = Vec::new();
    for r in pro_db::help::of_account(&state.db, &a.id).await? {
        let messages: Vec<_> = pro_db::help::messages(&state.db, &r.id).await?.into_iter().filter(|m| staff || !m.internal)
            .map(|m| json!({"from": m.name, "at": m.created_at, "text": m.body})).collect();
        requests.push(json!({"number": r.number, "subject": r.subject, "state": r.state, "created_at": r.created_at, "messages": messages}));
    }
    let keys = pro_db::api::keys(&state.db, Some(&a.id)).await?;
    let mut out = json!({
        "exported_at": pro_core::now_iso(),
        "account": a,
        "sites": sites,
        "subscriptions": pro_db::subscriptions::list_for_account(&state.db, &a.id).await?,
        "payments": pro_db::payments::for_account(&state.db, &a.id).await?,
        "emails": pro_db::subscribers::emails(&state.db, &a.id, 10_000).await?,
        "sign_ins": pro_db::sessions::list_for(&state.db, pro_db::sessions::Subject::Account, &a.id).await?,
        "team": pro_db::team::of_account(&state.db, &a.id).await?,
        "member_of": pro_db::team::of_member(&state.db, &a.id).await?.len(),
        "support_requests": requests,
        "api_keys": keys.iter().map(|k| json!({"name": k.name, "rights": k.rights, "created_at": k.created_at, "last_used_at": k.last_used_at})).collect::<Vec<_>>(),
        "history": pro_db::audit::for_account(&state.db, &a.id, 10_000).await?.iter().map(|e| {
            if staff { json!({"at": e.created_at, "what": e.action, "details": e.meta}) } else { json!({"at": e.created_at, "what": crate::owner_site::deed(&e.action)}) }
        }).collect::<Vec<_>>(),
    });
    if staff {
        out["notes"] = json!(pro_db::subscribers::notes(&state.db, &a.id).await?);
    }
    Ok(out)
}

/// `GET /dashboard/account/export`.
pub async fn export(State(state): State<AppState>, headers: HeaderMap) -> Response {
    reply::or_page_or_signin("/dashboard/signin", &state.chrome(&headers), async {
        crate::access::from_here(&headers)?;
        let me = auth::person(&state, &headers).await?;
        let all = everything(&state, &me, false).await?;
        pro_db::audit::record(&state.db, &format!("account:{}", me.id), "account.exported", None, Some(&me.id), serde_json::json!({})).await;
        Ok(crate::subscribers::file("my-data.json", "application/json", serde_json::to_string_pretty(&all)?))
    }.await)
}

pub async fn emails(State(state): State<AppState>, headers: HeaderMap, body: String) -> Response {
    reply::or_redirect("/dashboard/account", &state.chrome(&headers), async {
        auth::require_same_origin(&headers, &state.config.host())?;
        let me = auth::person(&state, &headers).await?;
        pro_db::accounts::set_tips(&state.db, &me.id, Fields::parse(&body).has("tips")).await?;
        Ok(redirect_with("/dashboard/account", Flash::ok("Saved.")))
    }.await)
}

/// Close somebody's sites now and forget them in 30 days.
pub async fn close(state: &AppState, a: &Account, actor: &str) -> Result<()> {
    for t in pro_db::tenants::list_for_account(&state.db, &a.id).await? {
        if matches!(t.status, pro_core::TenantStatus::Deleted | pro_core::TenantStatus::PendingDeletion) {
            continue;
        }
        pro_db::jobs::enqueue(&state.db, "backup_tenant", Some(&t.id), serde_json::json!({"reason": "pre_delete"})).await?;
        pro_db::tenants::schedule_deletion(&state.db, &t.id, 30).await?;
        state.supervisor.stop(&t.id).await?;
        pro_db::audit::record(&state.db, actor, "tenant.deletion_scheduled", Some(&t.id), Some(&a.id), serde_json::json!({"with": "account"})).await;
    }
    state.tell(crate::state::News::Hosts);
    pro_db::accounts::set_status(&state.db, &a.id, "closing").await?;
    pro_db::sessions::destroy_all(&state.db, pro_db::sessions::Subject::Account, &a.id).await?;
    pro_db::audit::record(&state.db, actor, "account.deletion_asked", None, Some(&a.id), serde_json::json!({})).await;
    Ok(())
}

/// Changed their mind.
pub async fn keep(state: &AppState, a: &Account, actor: &str) -> Result<()> {
    if a.status != "closing" {
        return Err(ProError::BadRequest("This account is not being deleted.".into()));
    }
    for t in pro_db::tenants::list_for_account(&state.db, &a.id).await?.iter().filter(|t| t.status == pro_core::TenantStatus::PendingDeletion) {
        pro_db::tenants::clear_deletion(&state.db, &t.id).await?;
    }
    state.tell(crate::state::News::Hosts);
    pro_db::accounts::set_status(&state.db, &a.id, "active").await?;
    pro_db::audit::record(&state.db, actor, "account.kept", None, Some(&a.id), serde_json::json!({})).await;
    Ok(())
}

/// `POST /dashboard/account/delete`.
pub async fn delete(State(state): State<AppState>, headers: HeaderMap, body: String) -> Response {
    let chrome = state.chrome(&headers);
    reply::or_redirect("/dashboard/account", &chrome, async {
        auth::require_same_origin(&headers, &state.config.host())?;
        let me = auth::person(&state, &headers).await?;
        let f = Fields::parse(&body);
        let tries = [(format!("sure:account:{}", me.id), crate::throttle::CODE)];
        state.throttle.check(&tries)?;
        if !pro_db::accounts::verify_password(&f.raw("password"), &me.password_hash) {
            state.throttle.count(&tries);
            return Err(ProError::BadRequest("Your current password is not correct.".into()));
        }
        if !f.get("confirm").eq_ignore_ascii_case(&me.email) {
            return Err(ProError::BadRequest("Type your email address exactly, to be sure.".into()));
        }
        if let Some(why) = why_not(&state, &me).await? {
            return Err(ProError::BadRequest(why));
        }
        let actor = format!("account:{}", me.id);
        close(&state, &me, &actor).await?;
        let token = pro_db::tokens::reissue(&state.db, pro_db::tokens::KEEP_ACCOUNT, "account", &me.id, serde_json::json!({})).await?;
        let link = state.url(&format!("/keep?token={token}"));
        let sent = state.send(pro_mail::templates::about_a_site(&state.platform_name(), &me.email, &me.name, "Your account is being deleted",
            &["Your sites are closed. In 30 days they and your details are deleted for good.", "If you change your mind before then, this brings everything back."], "Keep my account", &link)).await;
        let way = if sent.is_ok() && state.mailer().is_live() { "The link to change your mind is in the email we just sent you.".to_string() } else { format!("To change your mind, keep this address: {link}") };
        let mut page = reply::html(view::auth_page("Goodbye", &chrome.platform, chrome.theme, "Your account is closed", "Everything is deleted in 30 days.", None,
            &format!(r#"<p class="flat wrap">{}</p>"#, esc(&way)), ""));
        if let Ok(v) = axum::http::HeaderValue::from_str(&auth::clear_cookie(pro_db::sessions::account_cookie_name(state.secure_cookies()), state.secure_cookies())) {
            page.headers_mut().append(axum::http::header::SET_COOKIE, v);
        }
        Ok(page)
    }.await)
}

/// `GET /keep?token=`: a page with a button, as mail programs open links to
/// look at them.
pub async fn keep_form(State(state): State<AppState>, headers: HeaderMap, Query(query): Query<HashMap<String, String>>) -> Response {
    let chrome = state.chrome(&headers);
    let token = query.get("token").map(String::as_str).unwrap_or("");
    match pro_db::tokens::peek(&state.db, pro_db::tokens::KEEP_ACCOUNT, token).await {
        Err(e) => reply::error_page(&chrome, &e),
        Ok(_) => reply::html(view::auth_page("Keep your account", &chrome.platform, chrome.theme, "Keep your account?", "Your sites open again and nothing is deleted.", Flash::from_query(&query).as_ref(),
            &view::form("/keep", &format!(r#"<input type="hidden" name="token" value="{}"><button class="btn block" type="submit">Keep my account</button>"#, view::attr(token))), "")),
    }
}

pub async fn keep_now(State(state): State<AppState>, headers: HeaderMap, body: String) -> Response {
    let token = Fields::parse(&body).get("token");
    reply::or_redirect(&format!("/keep?token={}", view::urlencode(&token)), &state.chrome(&headers), async {
        auth::require_same_origin(&headers, &state.config.host())?;
        let claim = pro_db::tokens::consume(&state.db, pro_db::tokens::KEEP_ACCOUNT, &token).await?;
        let a = pro_db::accounts::get(&state.db, &claim.subject_id).await?;
        keep(&state, &a, &format!("account:{}", a.id)).await?;
        Ok(redirect_with("/dashboard/signin", Flash::ok("Your account and your sites are back. Please sign in.")))
    }.await)
}
