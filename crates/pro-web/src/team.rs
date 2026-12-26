//! Letting other people into an account or one site of it, working in
//! somebody else's, and giving a site to somebody else for good.
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue};
use axum::response::Response;
use pro_core::{BillingMode, Need, ProError, Result, TeamRole, Tenant, TenantStatus};
use pro_db::team::{self as rows, Member};
use pro_db::tokens;
use std::collections::HashMap;

use crate::auth;
use crate::dashboard::{shell, Tab};
use crate::here::Fields;
use crate::reply::{self, redirect_with};
use crate::state::AppState;
use crate::view::{self, attr, esc, Flash, PillKind};

fn role_options(now: TeamRole, one_site: bool) -> String {
    TeamRole::ALL
        .iter()
        .filter(|r| !one_site || matches!(r, TeamRole::Developer | TeamRole::Viewer))
        .map(|r| format!(r#"<option value="{}"{}>{}</option>"#, r.as_str(), view::flag("selected", *r == now), r.label()))
        .collect()
}

/// `GET /dashboard/team`.
pub async fn page(State(state): State<AppState>, headers: HeaderMap, Query(query): Query<HashMap<String, String>>) -> Response {
    let chrome = state.chrome(&headers);
    reply::or_page_or_signin("/dashboard/signin", &chrome, async {
        let account = auth::account(&state, &headers, Need::Own).await?;
        let sites = account.sites(&state).await?;
        let name_of = |id: &str| sites.iter().find(|t| t.id == id).map(|t| t.name.clone()).unwrap_or_else(|| "A deleted site".into());

        let mut list = format!(
            r#"<tr><td><span class="lead">{}</span><span class="sub">{}</span></td><td>Every site</td><td>The account's owner</td><td></td><td></td></tr>"#,
            esc(&account.name), esc(&account.email),
        );
        for m in rows::of_account(&state.db, &account.account.id).await? {
            let at = format!("/dashboard/team/{}", m.id);
            list.push_str(&format!(
                r#"<tr><td><span class="lead">{email}</span></td><td>{sites}</td><td><form method="post" action="{at}/role" class="inline">{role}<button class="btn text small" type="submit">Set</button></form></td><td>{state}</td><td class="end">{again}{remove}</td></tr>"#,
                email = esc(&m.email),
                sites = esc(&m.tenant_id.as_deref().map(name_of).unwrap_or_else(|| "Every site".into())),
                role = view::selbox("role", &role_options(m.role, m.tenant_id.is_some()), false, "Role"),
                state = if m.accepted_at.is_some() { view::status_pill("In the team", PillKind::Ok) } else { view::status_pill("Invited", PillKind::Warn) },
                again = if m.accepted_at.is_none() { view::action_button(&format!("{at}/again"), "Send again", "text small", None) } else { String::new() },
                remove = view::action_button(&format!("{at}/remove"), "Remove", "text danger small", Some("Remove them?|They can no longer see this account. Their keys for the API stop working.")),
            ));
        }
        let places: String = std::iter::once(r#"<option value="">Every site, and the account</option>"#.to_string())
            .chain(sites.iter().filter(|t| t.status != TenantStatus::Deleted).map(|t| format!(r#"<option value="{}">Only {}</option>"#, attr(&t.id), esc(&t.name))))
            .collect();
        let about: String = TeamRole::ALL.iter().map(|r| format!("<li><b>{}</b>: {}.</li>", r.label(), esc(r.about()))).collect();
        let body = format!(
            r#"{head}{table}{section}<form method="post" action="/dashboard/team"><div class="card padded">{email}<div class="grid2">{place}{role}</div>
<ul class="roles">{about}</ul><p class="hint">For one site, choose Developer or Viewer.</p>
<button class="btn" type="submit">{add} Invite</button></div></form>{log}"#,
            head = view::page_head("Team", "The people who can work in this account, each with their own sign-in.", ""),
            table = view::table(&["Person", "Sites", "Role", "", "end:"], &list),
            section = view::section("Invite somebody"),
            email = view::field("email", "Their email", "email", query.get("email").map(String::as_str).unwrap_or(""), None, true),
            place = view::select("site", "What they can reach", &places, None, false),
            role = view::select("role", "Role", &role_options(TeamRole::Developer, false), None, false),
            add = view::svg("add"),
            log = log(&state, &account.account.id).await?,
        );
        Ok(shell(&state, chrome.theme, "Team", Tab::Team, &account, Flash::from_query(&query).as_ref(), &body))
    }.await)
}

/// What was done in this account lately, and by whom.
async fn log(state: &AppState, account_id: &str) -> Result<String> {
    let events = pro_db::audit::for_account(&state.db, account_id, 40).await?;
    let mut names: HashMap<String, String> = HashMap::new();
    let mut lines = String::new();
    for e in events.iter().filter(|e| e.action != "subscription.updated") {
        let who = match e.actor.split_once(':') {
            Some(("account", id)) => {
                if !names.contains_key(id) {
                    names.insert(id.into(), pro_db::accounts::get(&state.db, id).await.map(|a| a.name).unwrap_or_else(|_| "Somebody who left".into()));
                }
                names[id].clone()
            }
            Some(("staff", _)) => "Support".into(),
            Some(("webhook", _)) => "The payment provider".into(),
            Some(("key", _)) => "The API".into(),
            _ => "Automatic".into(),
        };
        lines.push_str(&format!(r#"<tr><td class="muted">{}</td><td>{}</td><td class="muted">{}</td></tr>"#,
            esc(&view::when(Some(&e.created_at))), esc(&crate::owner_site::deed(&e.action)), esc(&who)));
    }
    Ok(if lines.is_empty() { String::new() } else { format!("{}{}", view::section("What happened lately"), view::table(&["When", "What", "Who"], &lines)) })
}

/// Email somebody an invitation. The link, when no email went out.
async fn send(state: &AppState, m: &Member, by: &str, place: &str) -> Result<Option<String>> {
    let token = tokens::reissue(&state.db, tokens::TEAM_INVITE, "team", &m.id, serde_json::json!({})).await?;
    let link = state.url(&format!("/join?token={token}"));
    let title = format!("{by} invites you to {place}");
    let what = format!("As {}: {}.", m.role.label().to_lowercase(), m.role.about().to_lowercase());
    let sent = state.send(pro_mail::templates::about_a_site(&state.platform_name(), &m.email, "", &title,
        &[&what, "The invitation works for 7 days. You sign in with an account of your own, or make one."], "See the invitation", &link)).await;
    Ok(if sent.is_ok() && state.mailer().is_live() { None } else { Some(link) })
}

fn said(email: &str, link: Option<String>) -> String {
    match link {
        None => format!("An invitation is on its way to {email}."),
        Some(link) => format!("No email could be sent. Give {email} this link yourself: {link}"),
    }
}

/// `POST /dashboard/team`.
pub async fn invite(State(state): State<AppState>, headers: HeaderMap, body: String) -> Response {
    let f = Fields::parse(&body);
    let back = format!("/dashboard/team?email={}", view::urlencode(&f.get("email")));
    reply::or_redirect(&back, &state.chrome(&headers), async {
        auth::require_same_origin(&headers, &state.config.host())?;
        let account = auth::account(&state, &headers, Need::Own).await?;
        let role = TeamRole::parse(&f.get("role")).ok_or_else(|| ProError::BadRequest("Choose a role.".into()))?;
        let site = match f.get("site") {
            s if s.is_empty() => None,
            s => Some(auth::owned_tenant(&state, &account, &s).await?),
        };
        let email = f.get("email").to_lowercase();
        if email == account.email || email == account.me.email {
            return Err(ProError::BadRequest("They are in this account already.".into()));
        }
        state.throttle.take(&[(format!("invite:{}", account.account.id), crate::throttle::INVITES)])?;
        let m = rows::invite(&state.db, &account.account.id, site.as_ref().map(|t| t.id.as_str()), &email, role, &account.actor()).await?;
        let place = site.map(|t| t.name).unwrap_or_else(|| format!("the account of {}", account.name));
        let link = send(&state, &m, &account.me.name, &place).await?;
        pro_db::audit::record(&state.db, &account.actor(), "team.invited", m.tenant_id.as_deref(), Some(&account.account.id), serde_json::json!({"email": m.email, "role": role.as_str()})).await;
        Ok(redirect_with("/dashboard/team", Flash::ok(said(&m.email, link))))
    }.await)
}

/// `POST /dashboard/team/{id}/{what}`.
pub async fn act(State(state): State<AppState>, headers: HeaderMap, Path((id, what)): Path<(String, String)>, body: String) -> Response {
    let back = "/dashboard/team";
    reply::or_redirect(back, &state.chrome(&headers), async {
        auth::require_same_origin(&headers, &state.config.host())?;
        let account = auth::account(&state, &headers, Need::Own).await?;
        let m = rows::get(&state.db, &id).await?;
        if m.account_id != account.account.id {
            return Err(ProError::NotFound("They are not in this team.".into()));
        }
        let note = serde_json::json!({"email": m.email});
        let message = match what.as_str() {
            "role" => {
                let role = TeamRole::parse(&Fields::parse(&body).get("role")).ok_or_else(|| ProError::BadRequest("Choose a role.".into()))?;
                if m.tenant_id.is_some() && !matches!(role, TeamRole::Developer | TeamRole::Viewer) {
                    return Err(ProError::BadRequest("For one site, choose Developer or Viewer.".into()));
                }
                rows::set_role(&state.db, &m.id, role).await?;
                if let Some(who) = m.member_id.as_ref().filter(|_| role != TeamRole::Owner) {
                    // Keys are an owner's to make, and end with that.
                    pro_db::api::remove_keys_of(&state.db, Some(&m.account_id), &format!("account:{who}")).await?;
                }
                pro_db::audit::record(&state.db, &account.actor(), "team.role_changed", m.tenant_id.as_deref(), Some(&m.account_id), serde_json::json!({"email": m.email, "role": role.as_str()})).await;
                format!("{} is now {}.", m.email, role.label().to_lowercase())
            }
            "again" if m.accepted_at.is_none() => {
                state.throttle.take(&[(format!("invite:{}", m.account_id), crate::throttle::INVITES)])?;
                let place = match &m.tenant_id {
                    Some(t) => pro_db::tenants::get(&state.db, t).await?.name,
                    None => format!("the account of {}", account.name),
                };
                said(&m.email, send(&state, &m, &account.me.name, &place).await?)
            }
            "remove" => {
                leave_team(&state, &m).await?;
                pro_db::audit::record(&state.db, &account.actor(), "team.removed", m.tenant_id.as_deref(), Some(&m.account_id), note).await;
                format!("{} is no longer in the team.", m.email)
            }
            _ => return Err(ProError::NotFound("No such action.".into())),
        };
        Ok(redirect_with(back, Flash::ok(message)))
    }.await)
}

async fn leave_team(state: &AppState, m: &Member) -> Result<()> {
    rows::remove(&state.db, &m.id).await?;
    if let Some(who) = &m.member_id {
        let still = rows::of_member(&state.db, who).await?.iter().any(|o| o.account_id == m.account_id);
        if !still {
            pro_db::api::remove_keys_of(&state.db, Some(&m.account_id), &format!("account:{who}")).await?;
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Working in another account
// ---------------------------------------------------------------------------

/// One account they were let into, and as what.
struct Place {
    account_id: String,
    name: String,
    detail: String,
}

async fn places(state: &AppState, me: &pro_core::Account) -> Result<Vec<Place>> {
    let mut out: Vec<Place> = Vec::new();
    for m in rows::of_member(&state.db, &me.id).await? {
        let site = match &m.tenant_id {
            Some(id) => pro_db::tenants::get(&state.db, id).await.map(|t| t.name).unwrap_or_default(),
            None => "every site".into(),
        };
        let line = format!("{}, {site}", m.role.label());
        match out.iter_mut().find(|p| p.account_id == m.account_id) {
            Some(p) => p.detail.push_str(&format!("; {line}")),
            None => {
                let a = pro_db::accounts::get(&state.db, &m.account_id).await?;
                out.push(Place { account_id: a.id, name: a.name, detail: line });
            }
        }
    }
    Ok(out)
}

/// `GET /dashboard/accounts`.
pub async fn accounts(State(state): State<AppState>, headers: HeaderMap, Query(query): Query<HashMap<String, String>>) -> Response {
    let chrome = state.chrome(&headers);
    reply::or_page_or_signin("/dashboard/signin", &chrome, async {
        let here = auth::account(&state, &headers, Need::Look).await?;
        let button = |id: &str, now: bool| if now { view::status_pill("You are here", PillKind::Ok) } else {
            format!(r#"<form method="post" action="/dashboard/accounts" class="inline" data-always><input type="hidden" name="account" value="{}"><button class="btn small" type="submit">Open</button></form>"#, attr(id))
        };
        let mut list = view::row("person", "purple", "Your own account", &esc(&here.me.email), &button(&here.me.id, here.is_own()));
        for p in places(&state, &here.me).await? {
            let now = here.account.id == p.account_id && !here.is_own();
            let leave = format!(
                r#"<form method="post" action="/dashboard/accounts/leave" class="inline" data-always><input type="hidden" name="account" value="{}"><details class="confirm"><summary class="btn text danger small">Leave</summary><div class="pop"><p class="pop-title">Leave this account?</p><p>You need a new invitation to come back.</p><div><button class="btn text danger small" type="submit">Leave</button></div></div></details></form>"#,
                attr(&p.account_id),
            );
            list.push_str(&view::row("people", "blue", &p.name, &esc(&p.detail), &format!("{}{leave}", button(&p.account_id, now))));
        }
        let body = format!("{}{}", view::page_head("Accounts", "Choose whose sites you want to work on.", ""), view::rows(&list));
        Ok(shell(&state, chrome.theme, "Accounts", Tab::Search, &here, Flash::from_query(&query).as_ref(), &body))
    }.await)
}

fn into_account(state: &AppState, to: &str, id: &str, flash: Flash) -> Response {
    let mut response = redirect_with(to, flash);
    if let Ok(v) = HeaderValue::from_str(&auth::set_cookie(auth::WORKING_IN, id, state.secure_cookies(), 30)) {
        response.headers_mut().append(header::SET_COOKIE, v);
    }
    response
}

/// `POST /dashboard/accounts`.
pub async fn switch(State(state): State<AppState>, headers: HeaderMap, body: String) -> Response {
    reply::or_redirect("/dashboard/accounts", &state.chrome(&headers), async {
        auth::require_same_origin(&headers, &state.config.host())?;
        let me = auth::person(&state, &headers).await?;
        let id = Fields::parse(&body).get("account");
        let name = if id == me.id { "your own account".to_string() } else {
            let p = places(&state, &me).await?.into_iter().find(|p| p.account_id == id).ok_or_else(|| ProError::NotFound("No such account.".into()))?;
            format!("the account of {}", p.name)
        };
        Ok(into_account(&state, "/dashboard", &id, Flash::ok(format!("You are now working in {name}."))))
    }.await)
}

/// `POST /dashboard/accounts/leave`.
pub async fn leave(State(state): State<AppState>, headers: HeaderMap, body: String) -> Response {
    reply::or_redirect("/dashboard/accounts", &state.chrome(&headers), async {
        auth::require_same_origin(&headers, &state.config.host())?;
        let me = auth::person(&state, &headers).await?;
        let id = Fields::parse(&body).get("account");
        for m in rows::of_member(&state.db, &me.id).await?.iter().filter(|m| m.account_id == id) {
            leave_team(&state, m).await?;
            pro_db::audit::record(&state.db, &format!("account:{}", me.id), "team.left", m.tenant_id.as_deref(), Some(&m.account_id), serde_json::json!({"email": m.email})).await;
        }
        Ok(into_account(&state, "/dashboard", &me.id, Flash::ok("You left that account.")))
    }.await)
}

// ---------------------------------------------------------------------------
// The other end of an invitation
// ---------------------------------------------------------------------------

enum Offer {
    Team(Member),
    Site(Box<Tenant>, String),
}

/// What a link offers, without using it.
async fn offer(state: &AppState, token: &str) -> Result<Offer> {
    if let Ok(c) = tokens::peek(&state.db, tokens::TEAM_INVITE, token).await {
        return Ok(Offer::Team(rows::get(&state.db, &c.subject_id).await?));
    }
    let c = tokens::peek(&state.db, tokens::SITE_TRANSFER, token).await?;
    let t = pro_db::tenants::get(&state.db, &c.subject_id).await?;
    if c.meta["from"].as_str() != Some(&t.account_id) {
        return Err(ProError::BadRequest("This site has changed hands since.".into()));
    }
    Ok(Offer::Site(Box::new(t), c.meta["to"].as_str().unwrap_or("").to_string()))
}

impl Offer {
    fn email(&self) -> &str {
        match self {
            Offer::Team(m) => &m.email,
            Offer::Site(_, to) => to,
        }
    }
    async fn text(&self, state: &AppState) -> Result<(String, String)> {
        Ok(match self {
            Offer::Team(m) => {
                let from = pro_db::accounts::get(&state.db, &m.account_id).await?;
                let place = match &m.tenant_id {
                    Some(t) => pro_db::tenants::get(&state.db, t).await?.name,
                    None => "every site".into(),
                };
                ("You are invited".into(), format!("{} lets you in as {} on {place}. {}.", from.name, m.role.label().to_lowercase(), m.role.about()))
            }
            Offer::Site(t, _) => {
                let from = pro_db::accounts::get(&state.db, &t.account_id).await?;
                ("A site for you".into(), format!("{} gives you {}. It keeps its address, its content and its people. From then on it is in your account, and you choose how to pay for it.", from.name, t.name))
            }
        })
    }
}

/// `GET /join?token=`.
pub async fn join_form(State(state): State<AppState>, headers: HeaderMap, Query(query): Query<HashMap<String, String>>) -> Response {
    let chrome = state.chrome(&headers);
    let result = async {
        let token = query.get("token").map(String::as_str).unwrap_or("");
        let offer = offer(&state, token).await?;
        let (title, text) = offer.text(&state).await?;
        let gate = |card: &str| reply::html(view::auth_page(&title, &chrome.platform, chrome.theme, &title, &text, Flash::from_query(&query).as_ref(), card, ""));
        let mut page = match auth::person(&state, &headers).await {
            Ok(me) if me.email == offer.email() => gate(&view::form("/join", &format!(
                r#"<input type="hidden" name="token" value="{}"><button class="btn block" type="submit">{}</button>"#,
                attr(token), if matches!(offer, Offer::Team(_)) { "Accept" } else { "Take the site" },
            ))),
            // An invitation is for one address: a forwarded link opens nothing.
            Ok(me) => gate(&format!(
                r#"<p class="flat">This was sent to {}, and you are signed in as {}. Sign out, and sign in with that address.</p><form method="post" action="/dashboard/signout"><button class="btn block" type="submit">Sign out</button></form>"#,
                esc(offer.email()), esc(&me.email))),
            Err(_) => gate(&format!(
                r#"<p class="flat">Sign in as {}, or make an account with that address.</p><a class="btn block" href="/dashboard/signin">Sign in</a><a class="btn tonal block" href="/signup" style="margin-top:10px">Create an account</a>"#,
                esc(offer.email()))),
        };
        // Back here once they are signed in.
        if let Ok(v) = HeaderValue::from_str(&auth::set_cookie(crate::two_step::NEXT_COOKIE, &format!("/join?token={token}"), state.secure_cookies(), 1)) {
            page.headers_mut().append(header::SET_COOKIE, v);
        }
        Ok(page)
    }
    .await;
    result.unwrap_or_else(|e| reply::error_page(&chrome, &e))
}

/// `POST /join`.
pub async fn join(State(state): State<AppState>, headers: HeaderMap, body: String) -> Response {
    let token = Fields::parse(&body).get("token");
    let back = format!("/join?token={}", view::urlencode(&token));
    reply::or_redirect(&back, &state.chrome(&headers), async {
        auth::require_same_origin(&headers, &state.config.host())?;
        let me = auth::person(&state, &headers).await?;
        let offer = offer(&state, &token).await?;
        if me.email != offer.email() {
            return Err(ProError::Forbidden("This invitation is for another address.".into()));
        }
        // The link was in their mailbox, so the address is theirs.
        pro_db::accounts::mark_verified(&state.db, &me.id).await?;
        match offer {
            Offer::Team(m) => {
                tokens::consume(&state.db, tokens::TEAM_INVITE, &token).await?;
                rows::accept(&state.db, &m.id, &me.id).await?;
                pro_db::audit::record(&state.db, &format!("account:{}", me.id), "team.joined", m.tenant_id.as_deref(), Some(&m.account_id), serde_json::json!({"email": me.email})).await;
                Ok(into_account(&state, "/dashboard", &m.account_id, Flash::ok("Welcome to the team. Change between accounts with “Switch account”.")))
            }
            Offer::Site(t, _) => {
                can_change_hands(&state, &t).await?;
                tokens::consume(&state.db, tokens::SITE_TRANSFER, &token).await?;
                take_over(&state, &t, &me).await?;
                Ok(into_account(&state, &format!("/dashboard/sites/{}", t.id), &me.id, Flash::ok(format!("{} is yours now.", t.name))))
            }
        }
    }.await)
}

// ---------------------------------------------------------------------------
// Giving a site to somebody else
// ---------------------------------------------------------------------------

/// The part of a site's Settings tab about it.
pub async fn transfer_part(state: &AppState, t: &Tenant) -> Result<String> {
    if t.status != TenantStatus::Active {
        return Ok(String::new());
    }
    let text = match can_change_hands(state, t).await {
        Err(e) => format!(r#"<p class="flat">{}</p>"#, esc(&e.public_message())),
        Ok(()) => view::form(&format!("/dashboard/sites/{}/transfer", t.id), &format!(
            r#"<div class="grid2">{}{}</div><p class="hint">They get an email and have to say yes. The site keeps its address and content and moves to their account. You and your team no longer see it. Days that are paid for already go along with it.</p><button class="btn outlined" type="submit">Offer the site</button>"#,
            view::field("email", "Their email", "email", "", None, true),
            view::field_full("password", "Your current password", "password", "", None, r#" required autocomplete="current-password""#),
        )),
    };
    Ok(format!(r#"{}<div class="card padded">{text}</div>"#, view::section("Give this site to somebody else")))
}

/// Nobody is to go on paying for a site that is not theirs any more.
async fn can_change_hands(state: &AppState, t: &Tenant) -> Result<()> {
    if t.status != TenantStatus::Active || t.is_staging() || t.is_own() {
        return Err(ProError::BadRequest("Only a site that is up can be given away.".into()));
    }
    let running = pro_db::subscriptions::list_for_account(&state.db, &t.account_id).await?.into_iter()
        .any(|s| s.tenant_id.as_deref() == Some(&t.id) && s.provider != "manual" && s.is_entitled() && !s.cancel_at_period_end);
    let extras = pro_db::extras::for_tenant(&state.db, &t.id).await?.into_iter().any(|e| !e.is_given() && e.is_on() && !e.cancel_at_period_end);
    if running || extras {
        return Err(ProError::BadRequest("Cancel what you pay for this site first, under Billing. The days you have paid for go along with it.".into()));
    }
    if t.sold_as.is_some() {
        return Err(ProError::BadRequest("This site was added to your own plan at a lower price. Move it to a plan of its own first.".into()));
    }
    Ok(())
}

/// `POST /dashboard/sites/{id}/transfer`.
pub async fn transfer(State(state): State<AppState>, headers: HeaderMap, Path(id): Path<String>, body: String) -> Response {
    let back = format!("/dashboard/sites/{id}/settings");
    reply::or_redirect(&back, &state.chrome(&headers), async {
        auth::require_same_origin(&headers, &state.config.host())?;
        let account = auth::account(&state, &headers, Need::Own).await?;
        if !account.is_own() {
            return Err(ProError::Forbidden("Only the account's owner can give a site away.".into()));
        }
        let t = auth::owned_tenant(&state, &account, &id).await?;
        let f = Fields::parse(&body);
        let tries = [(format!("sure:account:{}", account.me.id), crate::throttle::CODE)];
        state.throttle.check(&tries)?;
        if !pro_db::accounts::verify_password(&f.raw("password"), &account.me.password_hash) {
            state.throttle.count(&tries);
            return Err(ProError::BadRequest("Your current password is not correct.".into()));
        }
        can_change_hands(&state, &t).await?;
        let email = f.get("email").to_lowercase();
        if !pro_core::looks_like_email(&email) || email == account.email {
            return Err(ProError::BadRequest("Enter the email address of the person who gets the site.".into()));
        }
        state.throttle.take(&[(format!("invite:{}", account.account.id), crate::throttle::INVITES)])?;
        let token = tokens::reissue(&state.db, tokens::SITE_TRANSFER, "tenant", &t.id, serde_json::json!({"to": email, "from": account.account.id})).await?;
        let link = state.url(&format!("/join?token={token}"));
        let sent = state.send(pro_mail::templates::about_a_site(&state.platform_name(), &email, "", &format!("{} wants to give you {}", account.name, t.name),
            &["The site keeps its address, its content and its people, and moves to your account.", "The offer stands for 7 days. You sign in with an account of your own, or make one."], "See the offer", &link)).await;
        pro_db::audit::record(&state.db, &account.actor(), "tenant.offered", Some(&t.id), Some(&account.account.id), serde_json::json!({"to": email})).await;
        Ok(redirect_with(&back, Flash::ok(if sent.is_ok() && state.mailer().is_live() {
            format!("{email} has been asked. The site is yours until they say yes.")
        } else {
            said(&email, Some(link))
        })))
    }.await)
}

/// Move a site to the account that said yes.
async fn take_over(state: &AppState, t: &Tenant, to: &pro_core::Account) -> Result<()> {
    let from = pro_db::accounts::get(&state.db, &t.account_id).await?;
    let live = state.live();
    // Time that was paid for, or a trial that was running, goes along.
    let subs = pro_db::subscriptions::list_for_account(&state.db, &from.id).await?;
    let until = subs.iter().filter(|s| s.tenant_id.as_deref() == Some(&t.id) && s.is_entitled())
        .filter_map(|s| if s.provider == "manual" { s.trial_ends_at.clone() } else { s.current_period_end.clone() })
        .max();
    let until = until.filter(|u| !pro_core::has_passed(Some(u))).unwrap_or_else(|| pro_core::days_from_now(7));

    crate::staging::remove(state, &t.id).await?;
    pro_db::subscriptions::close_manual(&state.db, &t.id).await?;
    pro_db::subscriptions::let_go(&state.db, &t.id).await?;
    pro_db::extras::change_hands(&state.db, &t.id, &to.id).await?;
    pro_db::tenants::hand_over(&state.db, &t.id, &to.id, t.billing_mode, &t.plan_slug, t.complimentary_until.as_deref()).await?;
    pro_db::tenants::set_support_until(&state.db, &t.id, None).await?;
    rows::forget_site(&state.db, &t.id).await?;
    if t.billing_mode == BillingMode::Subscription && live.billing_provider() != "none" {
        pro_db::subscriptions::upsert(&state.db, pro_db::subscriptions::Upsert {
            account_id: &to.id,
            tenant_id: Some(&t.id),
            plan_slug: Some(&t.plan_slug),
            provider: "manual",
            status: Some("trialing"),
            current_period_start: Some(&pro_core::now_iso()),
            trial_ends_at: Some(&until),
            ..Default::default()
        }).await?;
    } else if live.billing_provider() == "none" {
        let _ = pro_db::subscriptions::create_manual(&state.db, &to.id, Some(&t.id), &t.plan_slug).await;
    }
    crate::selling::settle(state, &t.id).await?;
    state.tell(crate::state::News::Hosts);
    for account in [&from.id, &to.id] {
        pro_db::audit::record(&state.db, &format!("account:{}", to.id), "tenant.changed_hands", Some(&t.id), Some(account), serde_json::json!({"from": from.email, "to": to.email})).await;
    }
    let link = state.url("/dashboard");
    let _ = state.send(pro_mail::templates::about_a_site(&state.platform_name(), &from.email, &from.name, &format!("{} belongs to {} now", t.name, to.email),
        &["They said yes to your offer, and the site has left your account."], "Open your dashboard", &link)).await;
    Ok(())
}
