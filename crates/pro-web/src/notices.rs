//! What the owner tells customers: notices in their dashboard and by email,
//! the public status page, and which automatic emails go out.
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::response::Response;
use pro_core::{ProError, Result, StaffRole};
use pro_db::notices::{self as rows, Incident, Notice};
use std::collections::HashMap;

use crate::auth::{self, Acting};
use crate::console::{shell, Tab};
use crate::here::Fields;
use crate::reply::{self, redirect_with};
use crate::state::AppState;
use crate::view::{self, attr, esc, BannerKind, Flash, PillKind};

fn tabs(now: usize) -> String {
    view::seg_bar(&[
        ("/owner/notices".into(), "Notices".into(), None, now == 0),
        ("/owner/status".into(), "Status page".into(), None, now == 1),
        ("/owner/notices/emails".into(), "Automatic emails".into(), None, now == 2),
    ])
}

/// A time as a form sends it, meant as UTC.
fn time(typed: &str) -> Result<Option<String>> {
    if typed.is_empty() {
        return Ok(None);
    }
    chrono::NaiveDateTime::parse_from_str(typed, "%Y-%m-%dT%H:%M")
        .map(|t| Some(t.format("%Y-%m-%dT%H:%M:%SZ").to_string()))
        .map_err(|_| ProError::BadRequest("That is not a date and time.".into()))
}

fn paragraphs(text: &str) -> String {
    text.split("\n\n").filter(|p| !p.trim().is_empty()).map(|p| format!("<p>{}</p>", esc(p.trim()).replace('\n', "<br>"))).collect()
}

// ---------------------------------------------------------------------------
// For the customer
// ---------------------------------------------------------------------------

/// What there is to say at the top of their dashboard.
pub async fn for_customer(state: &AppState, account: &Acting) -> Result<String> {
    let mut out = String::new();
    for i in rows::incidents(&state.db, 1).await?.iter().filter(|i| i.is_open()) {
        let latest = i.updates.first().map(|u| u.body.as_str()).unwrap_or("");
        out.push_str(&view::banner(if i.kind == "planned" { BannerKind::Info } else { BannerKind::Warn }, &format!(
            r#"<strong>{}</strong> {} <a href="/status">Status page</a>"#, esc(&i.title), esc(&latest.chars().take(300).collect::<String>()))));
    }
    // Put away once, for the person it is about.
    for n in rows::showing(&state.db, &account.account.id).await? {
        out.push_str(&view::banner(if n.kind == "warning" { BannerKind::Warn } else { BannerKind::Info }, &format!(
            r#"<strong>{}</strong>{}<form method="post" action="/dashboard/notices/{}/away" class="inline" data-always><button class="btn outlined small" type="submit">Got it</button></form>"#,
            esc(&n.title), paragraphs(&n.body), attr(&n.id))));
    }
    Ok(out)
}

/// `POST /dashboard/notices/{id}/away`.
pub async fn put_away(State(state): State<AppState>, headers: HeaderMap, Path(id): Path<String>) -> Response {
    reply::or_redirect("/dashboard", &state.chrome(&headers), async {
        auth::require_same_origin(&headers, &state.config.host())?;
        let account = auth::account(&state, &headers, pro_core::Need::Look).await?;
        rows::get(&state.db, &id).await?;
        rows::put_away(&state.db, &id, &account.account.id).await?;
        Ok(reply::redirect("/dashboard"))
    }.await)
}

// ---------------------------------------------------------------------------
// Writing one
// ---------------------------------------------------------------------------

/// `GET /owner/notices`.
pub async fn page(State(state): State<AppState>, headers: HeaderMap, Query(query): Query<HashMap<String, String>>) -> Response {
    let chrome = state.chrome(&headers);
    reply::or_page_or_signin("/owner/signin", &chrome, async {
        let member = auth::staff(&state, &headers).await?;
        let saved = pro_db::subscribers::filters(&state.db).await?;
        let name_of = |q: &str| -> String {
            if q.is_empty() { return "Everybody".into(); }
            crate::subscribers::groups().into_iter().map(|(k, l)| (k, l.to_string())).chain(saved.iter().map(|(_, n, q)| (q.clone(), n.clone()))).find(|(k, _)| k == q).map(|(_, l)| l).unwrap_or_else(|| "A list that is gone".into())
        };
        let mut body = view::page_head("Notices", "Tell your customers something, all of them or a part.", "");
        body.push_str(&tabs(0));
        let mut lines = String::new();
        for n in rows::all(&state.db).await? {
            let now = pro_core::now_iso();
            let over = n.ends_at.as_deref().is_some_and(|e| e <= now.as_str());
            let (label, kind) = if n.starts_at > now { ("Planned", PillKind::Plain) } else if over { ("Over", PillKind::Idle) } else { ("Shown now", PillKind::Ok) };
            let mail = match n.email.as_str() {
                "" => "No".to_string(),
                "sent" => format!("Sent to {}", view::number(n.emailed)),
                _ if !state.sends_notices() => "Not from this computer".into(),
                _ => "On its way".into(),
            };
            lines.push_str(&format!(
                r#"<tr><td class="wrap"><span class="lead">{}</span><span class="sub">{}</span></td><td>{}</td><td>{}</td><td>{}</td><td class="muted">{}</td><td class="end">{}{}</td></tr>"#,
                esc(&n.title), esc(&n.body.chars().take(140).collect::<String>()), esc(&name_of(&n.audience)), view::status_pill(label, kind), esc(&mail), esc(&view::when(Some(&n.starts_at))),
                if over { String::new() } else { view::action_button(&format!("/owner/notices/{}/end", n.id), "End now", "text small", None) },
                view::action_button(&format!("/owner/notices/{}/remove", n.id), "Remove", "text danger small", Some("Remove this notice?|It is no longer shown to anybody. Emails that went out stay out.")),
            ));
        }
        body.push_str(&view::table(&["Notice", "For", "", "By email", "From", "end:"], &if lines.is_empty() { view::empty_row(6, "You have not told anybody anything yet.") } else { lines }));
        if member.can(StaffRole::Admin) {
            let options: String = crate::subscribers::groups().into_iter().map(|(k, l)| (k, l.to_string())).chain(saved.iter().map(|(_, n, q)| (q.clone(), format!("Saved list: {n}"))))
                .map(|(k, l)| format!(r#"<option value="{}">{}</option>"#, attr(&k), esc(&l))).collect();
            body.push_str(&view::section("New notice"));
            body.push_str(&format!(
                r#"<form method="post" action="/owner/notices"><div class="card padded">{}{}{}</div><div class="card rows settings">{}</div><button class="btn" type="submit">Publish</button></form>"#,
                view::field_full("title", "Title", "text", "", None, r#" required maxlength="200""#),
                view::area("body", "Text", "", 5, "Plain text. An empty line begins a new paragraph."),
                view::grid(&[view::select("audience", "For", &options, Some("Whoever is in the list now. Lists are saved on the Subscribers screen."), false),
                view::select("kind", "Kind", r#"<option value="info">News</option><option value="warning">Something to act on</option>"#, None, false),
                view::field_full("starts", "From (UTC)", "datetime-local", "", Some("Empty is now."), ""),
                view::field_full("ends", "Until (UTC)", "datetime-local", "", Some("Empty shows it until each customer puts it away."), "")]),
                crate::own::switch_row("email", "Send it by email as well", if state.sends_notices() { "Once, when it starts." } else { "An install on your own computer shows it, and does not email anybody." }, false),
            ));
        }
        Ok(shell(&state, chrome.theme, "Notices", Tab::Notices, &member, Flash::from_query(&query).as_ref(), &body))
    }.await)
}

/// `POST /owner/notices`.
pub async fn add(State(state): State<AppState>, headers: HeaderMap, body: String) -> Response {
    let back = "/owner/notices";
    reply::or_redirect(back, &state.chrome(&headers), async {
        auth::require_same_origin(&headers, &state.config.host())?;
        let member = auth::staff_with(&state, &headers, StaffRole::Admin).await?;
        let f = Fields::parse(&body);
        let starts_at = time(&f.get("starts"))?.unwrap_or_else(pro_core::now_iso);
        let ends_at = time(&f.get("ends"))?;
        if ends_at.as_deref().is_some_and(|e| e <= starts_at.as_str()) {
            return Err(ProError::BadRequest("It ends before it starts.".into()));
        }
        let audience = f.get("audience");
        let people = crate::subscribers::matching(&state, &audience).await?;
        if people.is_empty() {
            return Err(ProError::BadRequest("Nobody is in that list.".into()));
        }
        let id = rows::add(&state.db, &Notice {
            title: f.get("title"),
            body: f.get("body").replace("\r\n", "\n"),
            kind: if f.get("kind") == "warning" { "warning" } else { "info" }.into(),
            audience: audience.clone(),
            email: if f.has("email") { "asked" } else { "" }.into(),
            starts_at,
            ends_at,
            created_by: format!("staff:{}", member.id),
            ..Default::default()
        }).await?;
        if !audience.is_empty() {
            rows::set_people(&state.db, &id, &people.iter().map(|a| a.id.as_str()).collect::<Vec<_>>()).await?;
        }
        if f.has("email") {
            // Now, when it starts now; the hourly round sees to the rest.
            pro_db::jobs::enqueue(&state.db, "email_notices", None, serde_json::json!({})).await?;
        }
        pro_db::audit::record(&state.db, &format!("staff:{}", member.id), "notice.published", None, None, serde_json::json!({"notice": id, "people": people.len()})).await;
        Ok(redirect_with(back, Flash::ok(format!("Published for {} customer{}.", view::number(people.len() as i64), if people.len() == 1 { "" } else { "s" }))))
    }.await)
}

/// `POST /owner/notices/{id}/{what}`.
pub async fn act(State(state): State<AppState>, headers: HeaderMap, Path((id, what)): Path<(String, String)>) -> Response {
    let back = "/owner/notices";
    reply::or_redirect(back, &state.chrome(&headers), async {
        auth::require_same_origin(&headers, &state.config.host())?;
        auth::staff_with(&state, &headers, StaffRole::Admin).await?;
        rows::get(&state.db, &id).await?;
        match what.as_str() {
            "end" => rows::end(&state.db, &id).await?,
            "remove" => rows::remove(&state.db, &id).await?,
            _ => return Err(ProError::NotFound("No such action.".into())),
        }
        Ok(redirect_with(back, Flash::ok("Done.")))
    }.await)
}

/// Email the notices that have started. Never from a local install: they stay
/// marked, and go nowhere.
pub async fn send_emails(state: &AppState) -> Result<()> {
    if !state.sends_notices() {
        return Ok(());
    }
    for n in rows::to_email(&state.db).await? {
        let people = match n.audience.as_str() {
            "" => crate::subscribers::matching(state, "").await?,
            _ => {
                let mut all = Vec::new();
                for id in rows::people(&state.db, &n.id).await? {
                    if let Ok(a) = pro_db::accounts::get(&state.db, &id).await {
                        all.push(a);
                    }
                }
                all
            }
        };
        let mut count = 0;
        for a in people.iter().filter(|a| a.is_active() && a.is_verified()) {
            // Noted for each: stopped in the middle, it goes on where it was.
            if rows::first_time(&state.db, &a.id, &format!("notice-{}", n.id)).await? {
                let parts: Vec<&str> = n.body.split("\n\n").map(str::trim).filter(|p| !p.is_empty()).collect();
                state.notify(pro_mail::templates::about_a_site(&state.platform_name(), &a.email, &a.name, &n.title, &parts, "Open your dashboard", &state.url("/dashboard"))).await;
            }
            count += 1;
            if count % 50 == 0 {
                rows::emailed(&state.db, &n.id, count, false).await?;
            }
        }
        rows::emailed(&state.db, &n.id, count, true).await?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// The status page
// ---------------------------------------------------------------------------

/// `(key, name)`.
const PARTS: [(&str, &str); 6] = [
    ("sites", "Websites"),
    ("dashboard", "Dashboard"),
    ("domains", "Domains and certificates"),
    ("email", "Email"),
    ("backups", "Backups"),
    ("payments", "Payments"),
];

fn part_name(key: &str) -> &str {
    PARTS.iter().find(|(k, _)| *k == key).map_or(key, |(_, n)| n)
}

const STATES: [(&str, &str, &str); 6] = [
    ("looking", "Looking into it", "problem"),
    ("found", "Cause found", "problem"),
    ("watching", "Fixed, watching it", "problem"),
    ("planned", "Planned", "planned"),
    ("working", "Going on now", "planned"),
    ("solved", "Over", ""),
];

fn state_name(key: &str) -> &str {
    STATES.iter().find(|(k, _, _)| *k == key).map_or(key, |(_, n, _)| n)
}

fn impact_name(key: &str) -> (&'static str, PillKind) {
    match key {
        "slow" => ("Slow", PillKind::Warn),
        "down" => ("Down", PillKind::Bad),
        _ => ("Partly down", PillKind::Warn),
    }
}

/// How each part is now: the worst of what is going on.
fn parts_now(all: &[Incident]) -> Vec<(&'static str, &'static str, &'static str)> {
    PARTS
        .iter()
        .map(|(key, name)| {
            let worst = all
                .iter()
                .filter(|i| i.is_open() && !i.is_ahead() && i.parts.iter().any(|p| p == key))
                .map(|i| match i.impact.as_str() { "down" => 3, "partly" => 2, _ => 1 })
                .max()
                .unwrap_or(0);
            (*key, *name, ["", "slow", "partly", "down"][worst])
        })
        .collect()
}

fn incident_card(i: &Incident) -> String {
    let updates: String = i.updates.iter().map(|u| format!(
        r#"<li><b>{}</b> <span class="muted">{}</span>{}</li>"#, esc(state_name(&u.state)), esc(&exact(&u.created_at)), paragraphs(&u.body))).collect();
    let parts = i.parts.iter().map(|p| part_name(p)).collect::<Vec<_>>().join(", ");
    format!(
        r#"<div class="card padded incident"><p class="card-title">{}</p><p class="hint">{}{}</p><ul>{updates}</ul></div>"#,
        esc(&i.title),
        esc(&parts),
        if i.kind == "planned" { format!(". {} to {}", esc(&exact(&i.starts_at)), esc(&i.ends_at.as_deref().map(exact).unwrap_or_else(|| "open end".into()))) } else { String::new() },
    )
}

fn exact(at: &str) -> String {
    pro_core::parse_iso(at).map(|d| d.format("%-d %B %Y, %H:%M UTC").to_string()).unwrap_or_default()
}

/// `GET /status`.
pub async fn status_page(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let chrome = state.chrome(&headers);
    let result = async {
        let all = rows::incidents(&state.db, 90).await?;
        let now = parts_now(&all);
        let calm = now.iter().all(|(_, _, i)| i.is_empty());
        let mut body = view::page_head(&format!("{} status", state.platform_name()), if calm { "Everything works." } else { "Something is not as it should be." }, "");
        let list: String = now.iter().map(|(_, name, impact)| {
            let (label, kind) = if impact.is_empty() { ("Works", PillKind::Ok) } else { impact_name(impact) };
            format!(r#"<div class="row"><div class="body"><span class="title">{}</span></div><div class="trailing">{}</div></div>"#, esc(name), view::status_pill(label, kind))
        }).collect();
        body.push_str(&format!(r#"<div class="card rows settings states">{list}</div>"#));
        let group = |title: &str, which: Vec<&Incident>| if which.is_empty() { String::new() } else { format!("{}{}", view::section(title), which.into_iter().map(incident_card).collect::<String>()) };
        body.push_str(&group("Now", all.iter().filter(|i| i.is_open() && !i.is_ahead()).collect()));
        body.push_str(&group("Planned work", all.iter().filter(|i| i.is_ahead()).collect()));
        let over: Vec<&Incident> = all.iter().filter(|i| !i.is_open()).collect();
        body.push_str(&if over.is_empty() { format!(r#"{}<p class="hint">Nothing in the last 90 days.</p>"#, view::section("Before")) } else { group("The last 90 days", over) });
        Ok::<_, ProError>(crate::public::shell(&state, chrome.theme, "Status", None, &body))
    }
    .await;
    result.unwrap_or_else(|e| reply::error_page(&chrome, &e))
}

/// `GET /status.json`.
pub async fn status_json(State(state): State<AppState>) -> Response {
    match rows::incidents(&state.db, 90).await {
        Ok(all) => {
            let now = parts_now(&all);
            reply::json(axum::http::StatusCode::OK, serde_json::json!({
                "ok": now.iter().all(|(_, _, i)| i.is_empty()),
                "parts": now.iter().map(|(k, n, i)| serde_json::json!({"key": k, "name": n, "state": if i.is_empty() { "works" } else { i }})).collect::<Vec<_>>(),
                "incidents": all,
            }))
        }
        Err(e) => reply::json_error(&e),
    }
}

/// `GET /owner/status`.
pub async fn owner_status(State(state): State<AppState>, headers: HeaderMap, Query(query): Query<HashMap<String, String>>) -> Response {
    let chrome = state.chrome(&headers);
    reply::or_page_or_signin("/owner/signin", &chrome, async {
        let member = auth::staff(&state, &headers).await?;
        let mut body = view::page_head("Status page", "What everybody can see about how the platform is doing.", r#"<a class="btn outlined" href="/status" target="_blank" rel="noopener">See it</a>"#);
        body.push_str(&tabs(1));
        let all = rows::incidents(&state.db, 90).await?;
        for i in all.iter().filter(|i| i.is_open()) {
            let options: String = STATES.iter().filter(|(_, _, k)| k.is_empty() || *k == i.kind).map(|(k, n, _)| format!(r#"<option value="{k}"{}>{n}</option>"#, view::flag("selected", *k == i.state))).collect();
            body.push_str(&incident_card(i));
            body.push_str(&format!(
                r#"<form method="post" action="/owner/status/{}"><div class="card padded">{}{}<div class="actions"><button class="btn" type="submit">Say this</button></div></div></form>"#,
                attr(&i.id), view::select("state", "It is now", &options, None, false), view::area("body", "What is going on", "", 3, "Everybody can read it."),
            ));
        }
        let part_boxes: String = PARTS.iter().map(|(k, n)| format!(r#"<label class="check"><input type="checkbox" name="part-{k}" value="1"> {n}</label>"#)).collect();
        body.push_str(&view::section("New entry"));
        body.push_str(&format!(
            r#"<form method="post" action="/owner/status"><div class="card padded">{}{}<p class="hint" style="margin-bottom:8px">What does it touch?</p><div class="checks">{part_boxes}</div>{}<button class="btn" type="submit">Publish</button></div></form>"#,
            view::field_full("title", "Title", "text", "", Some("Such as “Some sites are slow”."), r#" required maxlength="200""#),
            view::grid(&[view::select("kind", "Kind", r#"<option value="problem">A problem now</option><option value="planned">Planned work</option>"#, None, false),
            view::select("impact", "How bad", r#"<option value="slow">Slow</option><option value="partly" selected>Partly down</option><option value="down">Down</option>"#, None, false),
            view::field_full("starts", "Begins (UTC)", "datetime-local", "", Some("Empty is now."), ""),
            view::field_full("ends", "Planned until (UTC)", "datetime-local", "", None, "")]),
            view::area("body", "What is going on", "", 4, "Everybody can read it. It is also at the top of each customer's dashboard until it is over."),
        ));
        let over: Vec<&Incident> = all.iter().filter(|i| !i.is_open()).collect();
        if !over.is_empty() {
            body.push_str(&view::section("Over"));
            let lines: String = over.iter().map(|i| format!(
                r#"<tr><td><span class="lead">{}</span></td><td class="muted">{}</td><td class="end">{}</td></tr>"#, esc(&i.title), esc(&exact(&i.starts_at)),
                view::action_button(&format!("/owner/status/{}/remove", i.id), "Remove", "text danger small", Some("Remove it from the status page?|Nobody can read what happened any more.")))).collect();
            body.push_str(&view::table(&["Entry", "Began", "end:"], &lines));
        }
        Ok(shell(&state, chrome.theme, "Status page", Tab::Notices, &member, Flash::from_query(&query).as_ref(), &body))
    }.await)
}

/// `POST /owner/status`.
pub async fn add_incident(State(state): State<AppState>, headers: HeaderMap, body: String) -> Response {
    let back = "/owner/status";
    reply::or_redirect(back, &state.chrome(&headers), async {
        auth::require_same_origin(&headers, &state.config.host())?;
        let member = auth::staff_with(&state, &headers, StaffRole::Support).await?;
        let f = Fields::parse(&body);
        let planned = f.get("kind") == "planned";
        let parts: Vec<String> = PARTS.iter().filter(|(k, _)| f.has(&format!("part-{k}"))).map(|(k, _)| k.to_string()).collect();
        if parts.is_empty() {
            return Err(ProError::BadRequest("Choose what it touches.".into()));
        }
        let id = rows::begin_incident(&state.db, &Incident {
            title: f.get("title"),
            kind: if planned { "planned" } else { "problem" }.into(),
            state: if planned { "planned" } else { "looking" }.into(),
            impact: if matches!(f.get("impact").as_str(), "slow" | "down") { f.get("impact") } else { "partly".into() },
            parts,
            starts_at: time(&f.get("starts"))?.unwrap_or_else(pro_core::now_iso),
            ends_at: if planned { time(&f.get("ends"))? } else { None },
            ..Default::default()
        }, &f.get("body")).await?;
        pro_db::audit::record(&state.db, &format!("staff:{}", member.id), "status.published", None, None, serde_json::json!({"incident": id})).await;
        Ok(redirect_with(back, Flash::ok("Published on the status page.")))
    }.await)
}

/// `POST /owner/status/{id}`.
pub async fn say_more(State(state): State<AppState>, headers: HeaderMap, Path(id): Path<String>, body: String) -> Response {
    let back = "/owner/status";
    reply::or_redirect(back, &state.chrome(&headers), async {
        auth::require_same_origin(&headers, &state.config.host())?;
        auth::staff_with(&state, &headers, StaffRole::Support).await?;
        let i = rows::incident(&state.db, &id).await?;
        let f = Fields::parse(&body);
        let to = f.get("state");
        if !STATES.iter().any(|(k, _, kind)| *k == to && (kind.is_empty() || *kind == i.kind)) {
            return Err(ProError::BadRequest("Choose how it is now.".into()));
        }
        rows::say(&state.db, &i.id, &to, &f.get("body")).await?;
        Ok(redirect_with(back, Flash::ok(if to == "solved" { "It is over, and says so." } else { "Published." })))
    }.await)
}

/// `POST /owner/status/{id}/remove`.
pub async fn remove_incident(State(state): State<AppState>, headers: HeaderMap, Path(id): Path<String>) -> Response {
    let back = "/owner/status";
    reply::or_redirect(back, &state.chrome(&headers), async {
        auth::require_same_origin(&headers, &state.config.host())?;
        auth::staff_with(&state, &headers, StaffRole::Admin).await?;
        rows::remove_incident(&state.db, &id).await?;
        Ok(redirect_with(back, Flash::ok("Removed.")))
    }.await)
}

// ---------------------------------------------------------------------------
// Automatic emails
// ---------------------------------------------------------------------------

/// `GET /owner/notices/emails`.
pub async fn emails_page(State(state): State<AppState>, headers: HeaderMap, Query(query): Query<HashMap<String, String>>) -> Response {
    let chrome = state.chrome(&headers);
    reply::or_page_or_signin("/owner/signin", &chrome, async {
        let member = auth::staff(&state, &headers).await?;
        let live = state.live();
        let can = member.can(StaffRole::Admin);
        let list: String = crate::lifecycle::EMAILS.iter().map(|(key, name, when)| format!(
            r#"<div class="row"><div class="body"><span class="title">{name}</span><span class="detail">{when}. <a href="/owner/notices/emails/{key}">See it</a></span></div><div class="trailing">{}</div></div>"#,
            view::switch(key, live.sends_email(key), !can, name))).collect();
        let body = format!(
            r#"{}{}{}<form method="post" action="/owner/notices/emails"><div class="card rows settings">{list}</div><button class="btn" type="submit"{}>Save</button></form>
<p class="hint">Confirmation links, password resets, invitations and failed payments always go out.</p>"#,
            view::page_head("Automatic emails", "What customers get by themselves.", ""),
            tabs(2),
            if state.sends_notices() { String::new() } else { view::banner(BannerKind::Info, "An install on your own computer sends none of these.") },
            view::flag("disabled", !can),
        );
        Ok(shell(&state, chrome.theme, "Automatic emails", Tab::Notices, &member, Flash::from_query(&query).as_ref(), &body))
    }.await)
}

/// `GET /owner/notices/emails/{key}`.
pub async fn email_preview(State(state): State<AppState>, headers: HeaderMap, Path(key): Path<String>) -> Response {
    let chrome = state.chrome(&headers);
    reply::or_page_or_signin("/owner/signin", &chrome, async {
        let member = auth::staff(&state, &headers).await?;
        let m = crate::lifecycle::preview(&state, &key).ok_or_else(|| ProError::NotFound("No such email.".into()))?;
        let text = m.text.strip_prefix(&format!("{}.\n\n", m.subject)).unwrap_or(&m.text);
        let body = format!(
            r#"{}<div class="card padded narrow"><p class="card-title">{}</p>{}</div><p class="hint">With made-up names and figures.</p>"#,
            view::page_head("An email to a customer", "", r#"<a class="btn text" href="/owner/notices/emails">Back</a>"#),
            esc(&m.subject), paragraphs(text),
        );
        Ok(shell(&state, chrome.theme, "Automatic emails", Tab::Notices, &member, None, &body))
    }.await)
}

/// `POST /owner/notices/emails`.
pub async fn save_emails(State(state): State<AppState>, headers: HeaderMap, body: String) -> Response {
    let back = "/owner/notices/emails";
    reply::or_redirect(back, &state.chrome(&headers), async {
        auth::require_same_origin(&headers, &state.config.host())?;
        let member = auth::staff_with(&state, &headers, StaffRole::Admin).await?;
        let f = Fields::parse(&body);
        let off: Vec<&str> = crate::lifecycle::EMAILS.iter().map(|(k, _, _)| *k).filter(|k| !f.has(k)).collect();
        let actor = format!("staff:{}", member.id);
        state.settings.save(&state.db, &[("emails.off".into(), Some(serde_json::json!(off)))], member.role, &actor).await?;
        state.tell(crate::state::News::Settings);
        pro_db::audit::record(&state.db, &actor, "settings.changed", None, None, serde_json::json!({"keys": ["emails.off"]})).await;
        Ok(redirect_with(back, Flash::ok("Saved.")))
    }.await)
}
