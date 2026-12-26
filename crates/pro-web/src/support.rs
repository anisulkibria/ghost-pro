//! Asking for help and answering, in both dashboards.
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::response::Response;
use pro_core::{Need, ProError, Result, StaffRole, Tenant};
use pro_db::help::{self as rows, Message, Request};
use std::collections::HashMap;
use std::time::Duration;

use crate::auth::{self, Acting};
use crate::console::{self, Tab as OwnerTab};
use crate::dashboard::{self, Tab};
use crate::here::Fields;
use crate::reply::{self, redirect_with};
use crate::state::AppState;
use crate::view::{self, attr, esc, Flash, PillKind};

const PAGE: &str = "/dashboard/support";

fn state_pill(state: &str, owner: bool) -> String {
    let (label, kind) = match (state, owner) {
        ("open", true) => ("Needs an answer", PillKind::Warn),
        ("open", false) => ("With us", PillKind::Plain),
        ("waiting", true) => ("With the customer", PillKind::Plain),
        ("waiting", false) => ("Answered", PillKind::Ok),
        _ => ("Closed", PillKind::Idle),
    };
    view::status_pill(label, kind)
}

/// What people write, with its lines kept and addresses made into links.
fn text(body: &str) -> String {
    body.split_inclusive(char::is_whitespace)
        .map(|word| {
            let bare = word.trim_end();
            let link = bare.trim_end_matches(['.', ',', ')', ';', ':', '!', '?']);
            if link.starts_with("https://") && link.len() > 10 {
                format!(r#"<a href="{}" rel="noopener nofollow" target="_blank">{}</a>{}"#, attr(link), esc(link), esc(&word[link.len()..]))
            } else {
                esc(word)
            }
        })
        .collect()
}

fn conversation(messages: &[Message], owner: bool) -> String {
    let list: String = messages
        .iter()
        .map(|m| {
            let staff = m.author.starts_with("staff:");
            let class = if m.internal { "note" } else if staff == owner { "ours" } else { "theirs" };
            format!(
                r#"<article class="say {class}"><header><b>{}</b><span>{}{}</span></header><div class="body">{}</div></article>"#,
                esc(&if staff && !owner { format!("{}, support", m.name.split_whitespace().next().unwrap_or("Support")) } else { m.name.clone() }),
                if m.internal { "Note for staff, " } else { "" },
                esc(&view::when(Some(&m.created_at))),
                text(&m.body),
            )
        })
        .collect();
    format!(r#"<div class="talk">{list}</div>"#)
}

// ---------------------------------------------------------------------------
// Articles
// ---------------------------------------------------------------------------

struct Article {
    title: String,
    url: String,
    text: String,
}

/// Look for an answer that is written down already. Nothing is found when the
/// place does not answer in time: asking must always work.
async fn articles(state: &AppState, asked: &str) -> Vec<Article> {
    let asked: String = asked.trim().chars().take(100).collect();
    let places = state.live().help_places();
    if asked.is_empty() || places.is_empty() {
        return Vec::new();
    }
    let Ok(client) = reqwest::Client::builder().timeout(Duration::from_secs(3)).redirect(reqwest::redirect::Policy::none()).build() else { return Vec::new() };
    let found = places.into_iter().map(|place| {
        let (client, asked) = (client.clone(), asked.clone());
        async move {
            let got = async { client.get(format!("{place}/search.json?q={}", view::urlencode(&asked))).send().await?.error_for_status()?.json::<serde_json::Value>().await }.await;
            let end = place.find("://").and_then(|at| place[at + 3..].find('/').map(|n| at + 3 + n)).unwrap_or(place.len());
            got.ok()
                .and_then(|v| v["results"].as_array().cloned())
                .unwrap_or_default()
                .into_iter()
                .take(5)
                .filter_map(|a| {
                    let path = a["url"].as_str().filter(|u| u.starts_with('/') && !u.starts_with("//"))?;
                    Some(Article { title: a["title"].as_str()?.to_string(), url: format!("{}{path}", &place[..end]), text: a["text"].as_str().unwrap_or("").to_string() })
                })
                .collect::<Vec<_>>()
        }
    });
    let mut out: Vec<Article> = Vec::new();
    for a in futures_join(found).await.into_iter().flatten() {
        if out.len() < 6 && !out.iter().any(|o| o.url == a.url) {
            out.push(a);
        }
    }
    out
}

/// All at once. The two or three places there are do not need a crate.
async fn futures_join<T: Send + 'static>(all: impl Iterator<Item = impl std::future::Future<Output = T> + Send + 'static>) -> Vec<T> {
    let handles: Vec<_> = all.map(tokio::spawn).collect();
    let mut out = Vec::new();
    for h in handles {
        if let Ok(v) = h.await {
            out.push(v);
        }
    }
    out
}

fn article_rows(found: &[Article]) -> String {
    let list: String = found
        .iter()
        .map(|a| format!(
            r#"<a class="row" href="{}" target="_blank" rel="noopener"><span class="ic tint-blue">{}</span><div class="body"><span class="title">{}</span><span class="detail">{}</span></div><div class="trailing chev">{}</div></a>"#,
            attr(&a.url), view::svg("info"), esc(&a.title), esc(&a.text), view::svg("open")))
        .collect();
    format!(r#"<div class="card rows">{list}</div>"#)
}

// ---------------------------------------------------------------------------
// The customer's side
// ---------------------------------------------------------------------------

/// A request this person may read. In one site of an account, only their own.
async fn of_customer(state: &AppState, account: &Acting, id: &str) -> Result<Request> {
    let r = rows::get(&state.db, id).await?;
    if r.account_id != account.account.id || (account.only.is_some() && r.opened_by != account.me.id) {
        return Err(ProError::NotFound("No such request.".into()));
    }
    Ok(r)
}

/// `GET /dashboard/support`.
pub async fn page(State(state): State<AppState>, headers: HeaderMap, Query(query): Query<HashMap<String, String>>) -> Response {
    let chrome = state.chrome(&headers);
    reply::or_page_or_signin("/dashboard/signin", &chrome, async {
        let account = auth::account(&state, &headers, Need::Look).await?;
        let asked = query.get("q").map(|q| q.trim()).unwrap_or("");
        let mut body = view::page_head("Support", "Look for an answer, or write to us.", &format!(r#"<a class="btn" href="{PAGE}/new?subject={}">{} Write to us</a>"#, view::urlencode(asked), view::svg("mail")));
        body.push_str(&view::search_form(PAGE, asked, "What do you need help with?"));
        if !asked.is_empty() {
            let found = articles(&state, asked).await;
            body.push_str(&view::section("Answers"));
            body.push_str(&if found.is_empty() {
                view::empty("No answer found", "Nothing is written about this yet. Write to us and a person will look at it.", Some(("Write to us", &format!("{PAGE}/new?subject={}", view::urlencode(asked)))))
            } else {
                article_rows(&found)
            });
        }
        let mut list = rows::of_account(&state.db, &account.account.id).await?;
        list.retain(|r| account.only.is_none() || r.opened_by == account.me.id);
        body.push_str(&view::section("Your requests"));
        let lines: String = list.iter().map(|r| format!(
            r#"<tr><td><a class="lead" href="{PAGE}/{}">{}</a><span class="sub">#{}</span></td><td>{}{}</td><td class="muted">{}</td></tr>"#,
            attr(&r.id), esc(&r.subject), r.number, state_pill(&r.state, false), if r.unread { format!(" {}", view::status_pill("New", PillKind::Warn)) } else { String::new() }, esc(&view::when(Some(&r.updated_at))),
        )).collect();
        body.push_str(&view::table(&["Request", "", "Last message"], &if lines.is_empty() { view::empty_row(3, "You have not written to us yet.") } else { lines }));
        body.push_str(&format!(r#"<p class="hint">Something not working for everybody? See the <a href="/status">status page</a>.</p>"#));
        Ok(dashboard::shell(&state, chrome.theme, "Support", Tab::Support, &account, Flash::from_query(&query).as_ref(), &body))
    }.await)
}

/// `GET /dashboard/support/new`.
pub async fn new_form(State(state): State<AppState>, headers: HeaderMap, Query(query): Query<HashMap<String, String>>) -> Response {
    let chrome = state.chrome(&headers);
    reply::or_page_or_signin("/dashboard/signin", &chrome, async {
        let account = auth::account(&state, &headers, Need::Look).await?;
        let get = |k: &str| query.get(k).map(|v| v.trim()).unwrap_or("");
        let sites = account.sites(&state).await?;
        let options: String = std::iter::once(r#"<option value="">No site in particular</option>"#.to_string())
            .chain(sites.iter().map(|t| format!(r#"<option value="{}"{}>{}</option>"#, attr(&t.id), view::flag("selected", get("site") == t.id || (sites.len() == 1 && get("site").is_empty())), esc(&t.name))))
            .collect();
        let found = articles(&state, get("subject")).await;
        let mut body = view::page_head("Write to us", "Answers appear here, and we email you when there is one.", "");
        if !found.is_empty() {
            body.push_str(&view::section("This may answer it already"));
            body.push_str(&article_rows(&found));
            body.push_str(&view::section("Still stuck?"));
        }
        body.push_str(&format!(
            r#"<form method="post" action="{PAGE}/new"><div class="card padded">{}{}{}</div><div class="card rows settings">{}</div>
<p class="hint">We also get what your site is like right now: its version, theme and plan, what its health check found, and the last errors in its log.</p>
<button class="btn" type="submit">Send</button></form>"#,
            view::field_full("subject", "What is it about?", "text", get("subject"), None, r#" required maxlength="200""#),
            view::select("site", "Which site?", &options, None, false),
            view::area("body", "What happened?", "", 8, "What you did, what you expected, and what you saw instead."),
            crate::own::switch_row("allow", "Let support sign in to this site", "For 7 days. You see each time under the site's Settings.", false),
        ));
        Ok(dashboard::shell(&state, chrome.theme, "Write to us", Tab::Support, &account, Flash::from_query(&query).as_ref(), &body))
    }.await)
}

/// What the site is like, so that nobody has to ask.
async fn facts(state: &AppState, t: &Tenant) -> Result<serde_json::Value> {
    let report = pro_db::storage::report(&state.db, &t.id).await?.map(|(r, _)| r).unwrap_or_default();
    let version = match &t.version_id {
        Some(id) => pro_db::versions::get(&state.db, id).await.map(|v| v.label()).unwrap_or_default(),
        None => report["version"].as_str().unwrap_or("").to_string(),
    };
    // A site made today has not been measured yet, but can say it itself.
    let version = match version.is_empty() && state.supervisor.is_running(&t.id) {
        true => crate::site::status(state, t).await.map(|s| s.version).unwrap_or_default(),
        false => version,
    };
    let health: Vec<crate::health::Item> = pro_db::toolbox::health(&state.db, &t.id).await?.and_then(|(r, _)| serde_json::from_value(r).ok()).unwrap_or_default();
    let host = crate::own::host_of(state, t).await?;
    Ok(serde_json::json!({
        "site": t.name,
        "address": state.config.public_authority(&host),
        "version": version,
        "plan": state.live().plan_for(t).map(|p| p.name).unwrap_or_else(|| t.plan_slug.clone()),
        "status": t.status.label(),
        "theme": t.theme,
        "storage": pro_core::plans::bytes_display(t.storage_bytes),
        "problems": health.iter().filter(|i| i.state != crate::health::Mark::Good).map(|i| format!("{}: {}", i.title, i.detail)).take(8).collect::<Vec<_>>(),
        "errors": crate::logs::recent_errors(state, t, 6).await,
    }))
}

/// `POST /dashboard/support/new`.
pub async fn ask(State(state): State<AppState>, headers: HeaderMap, body: String) -> Response {
    let f = Fields::parse(&body);
    let back = format!("{PAGE}/new?subject={}&site={}", view::urlencode(&f.get("subject")), view::urlencode(&f.get("site")));
    reply::or_redirect(&back, &state.chrome(&headers), async {
        auth::require_same_origin(&headers, &state.config.host())?;
        let account = auth::account(&state, &headers, Need::Look).await?;
        let site = match f.get("site") {
            s if s.is_empty() => None,
            s => Some(auth::owned_tenant(&state, &account, &s).await?),
        };
        state.throttle.take(&[(format!("help:{}", account.me.id), crate::throttle::HELP)])?;
        let facts = match &site {
            Some(t) => facts(&state, t).await?,
            None => serde_json::json!({}),
        };
        let r = rows::open(&state.db, rows::New {
            account_id: &account.account.id,
            tenant_id: site.as_ref().map(|t| t.id.as_str()),
            by: &account.me.id,
            name: &account.me.name,
            subject: &f.get("subject"),
            body: &f.get("body"),
            facts: &facts,
        }).await?;
        if let Some(t) = site.as_ref().filter(|t| f.has("allow") && account.role_at(&t.id).is_some_and(|r| r.may(Need::Work))) {
            pro_db::tenants::set_support_until(&state.db, &t.id, Some(&pro_core::days_from_now(7))).await?;
            pro_db::audit::record(&state.db, &account.actor(), "tenant.support_allowed", Some(&t.id), Some(&account.account.id), serde_json::json!({"request": r.number})).await;
        }
        pro_db::audit::record(&state.db, &account.actor(), "help.asked", r.tenant_id.as_deref(), Some(&account.account.id), serde_json::json!({"request": r.number})).await;
        tell_staff(&state, &r, &account.me.name, &f.get("body")).await;
        Ok(redirect_with(&format!("{PAGE}/{}", r.id), Flash::ok("Sent. A person will read it.")))
    }.await)
}

/// `GET /dashboard/support/{id}`.
pub async fn read(State(state): State<AppState>, headers: HeaderMap, Path(id): Path<String>, Query(query): Query<HashMap<String, String>>) -> Response {
    let chrome = state.chrome(&headers);
    reply::or_page_or_signin("/dashboard/signin", &chrome, async {
        let mut account = auth::account(&state, &headers, Need::Look).await?;
        let r = of_customer(&state, &account, &id).await?;
        if r.unread {
            rows::seen(&state.db, &r.id).await?;
            account.answers = (account.answers - 1).max(0);
        }
        let messages: Vec<Message> = rows::messages(&state.db, &r.id).await?.into_iter().filter(|m| !m.internal).collect();
        let body = format!(
            r#"{}{}<form method="post" action="{PAGE}/{id}"><div class="card padded">{}<div class="actions"><button class="btn" type="submit">Send</button></div></div></form>"#,
            view::page_head(&r.subject, &format!("Request #{} {}", r.number, state_pill(&r.state, false)), &if r.state == "closed" { String::new() } else {
                view::action_button(&format!("{PAGE}/{}/close", r.id), "This is solved", "outlined", None)
            }),
            conversation(&messages, false),
            view::area("body", if r.state == "closed" { "Write again to open it again" } else { "Your message" }, "", 5, ""),
            id = attr(&r.id),
        );
        Ok(dashboard::shell(&state, chrome.theme, &r.subject, Tab::Support, &account, Flash::from_query(&query).as_ref(), &body))
    }.await)
}

/// `POST /dashboard/support/{id}`.
pub async fn say(State(state): State<AppState>, headers: HeaderMap, Path(id): Path<String>, body: String) -> Response {
    let back = format!("{PAGE}/{id}");
    reply::or_redirect(&back, &state.chrome(&headers), async {
        auth::require_same_origin(&headers, &state.config.host())?;
        let account = auth::account(&state, &headers, Need::Look).await?;
        let r = of_customer(&state, &account, &id).await?;
        state.throttle.take(&[(format!("help:{}", account.me.id), crate::throttle::HELP)])?;
        let text = Fields::parse(&body).get("body");
        rows::customer_says(&state.db, &r.id, &account.me.id, &account.me.name, &text).await?;
        tell_staff(&state, &r, &account.me.name, &text).await;
        Ok(redirect_with(&back, Flash::ok("Sent.")))
    }.await)
}

/// `POST /dashboard/support/{id}/close`.
pub async fn close(State(state): State<AppState>, headers: HeaderMap, Path(id): Path<String>) -> Response {
    reply::or_redirect(PAGE, &state.chrome(&headers), async {
        auth::require_same_origin(&headers, &state.config.host())?;
        let account = auth::account(&state, &headers, Need::Look).await?;
        let r = of_customer(&state, &account, &id).await?;
        rows::set_state(&state.db, &r.id, "closed").await?;
        Ok(redirect_with(PAGE, Flash::ok("Glad it is solved.")))
    }.await)
}

async fn tell_staff(state: &AppState, r: &Request, name: &str, body: &str) {
    if !state.sends_notices() {
        return;
    }
    let to = match state.live().help_addresses() {
        a if a.is_empty() => crate::alerts::addresses(state).await.unwrap_or_default(),
        a => a,
    };
    let short: String = body.chars().take(1_000).collect();
    for address in to {
        let message = pro_mail::templates::about_a_site(&state.platform_name(), &address, "", &format!("#{}: {}", r.number, r.subject), &[&format!("From {name}:"), &short], "Answer", &state.url(&format!("/owner/support/{}", r.id)));
        if let Err(e) = state.mailer().send(message).await {
            tracing::warn!("could not email staff about a request: {e}");
        }
    }
}

// ---------------------------------------------------------------------------
// The owner's side
// ---------------------------------------------------------------------------

/// `GET /owner/support`.
pub async fn owner_list(State(state): State<AppState>, headers: HeaderMap, Query(query): Query<HashMap<String, String>>) -> Response {
    let chrome = state.chrome(&headers);
    reply::or_page_or_signin("/owner/signin", &chrome, async {
        let member = auth::staff(&state, &headers).await?;
        let asked = query.get("q").map(|q| q.trim()).unwrap_or("");
        let show = query.get("show").map(String::as_str).unwrap_or(if asked.is_empty() { "open" } else { "all" });
        let counts = rows::counts(&state.db).await?;
        let n = |s: &str| Some(counts.get(s).copied().unwrap_or(0));
        let tab = |key: &str, label: &str, count| (format!("/owner/support?show={key}&q={}", view::urlencode(asked)), label.to_string(), count, show == key);
        let mut body = view::page_head("Support", "Requests from your customers.", "");
        body.push_str(&view::seg_bar(&[tab("open", "Needs an answer", n("open")), tab("waiting", "With the customer", n("waiting")), tab("closed", "Closed", n("closed")), tab("all", "All", None)]));
        body.push_str(&view::search_form("/owner/support", asked, "Search by number, subject, name or email"));
        let list = rows::list(&state.db, if show == "all" { "" } else { show }, asked, 200).await?;
        let staff: HashMap<String, String> = pro_db::staff::list(&state.db).await?.into_iter().map(|s| (s.id, s.name)).collect();
        let mut lines = String::new();
        for r in &list {
            let from = pro_db::accounts::get(&state.db, &r.account_id).await?;
            lines.push_str(&format!(
                r#"<tr><td><a class="lead" href="/owner/support/{}">{}</a><span class="sub">#{} from {}{}</span></td><td>{}</td><td class="muted">{}</td><td class="muted">{}</td></tr>"#,
                attr(&r.id), esc(&r.subject), r.number, esc(&from.email), r.facts["site"].as_str().map(|s| format!(", {}", esc(s))).unwrap_or_default(),
                state_pill(&r.state, true), esc(r.assigned_to.as_ref().and_then(|a| staff.get(a)).map(String::as_str).unwrap_or("Nobody yet")), esc(&view::when(Some(&r.updated_at))),
            ));
        }
        body.push_str(&if lines.is_empty() {
            view::empty(if show == "open" && asked.is_empty() { "Nobody is waiting" } else { "Nothing here" }, "New requests appear here, and are emailed to you.", None)
        } else {
            view::table(&["Request", "", "Answered by", "Last message"], &lines)
        });
        Ok(console::shell(&state, chrome.theme, "Support", OwnerTab::Support, &member, Flash::from_query(&query).as_ref(), &body))
    }.await)
}

/// `GET /owner/support/{id}`.
pub async fn owner_read(State(state): State<AppState>, headers: HeaderMap, Path(id): Path<String>, Query(query): Query<HashMap<String, String>>) -> Response {
    let chrome = state.chrome(&headers);
    reply::or_page_or_signin("/owner/signin", &chrome, async {
        let member = auth::staff(&state, &headers).await?;
        let r = rows::get(&state.db, &id).await?;
        let from = pro_db::accounts::get(&state.db, &r.account_id).await?;
        let at = format!("/owner/support/{}", r.id);
        let mine = r.assigned_to.as_deref() == Some(&member.id);
        let mut buttons = String::new();
        if !mine {
            buttons.push_str(&view::action_button(&format!("{at}/take"), "Take it", "outlined", None));
        }
        buttons.push_str(&if r.state == "closed" { view::action_button(&format!("{at}/reopen"), "Open again", "outlined", None) } else { view::action_button(&format!("{at}/close"), "Close", "outlined", None) });
        let mut body = view::page_head(&r.subject, &format!(
            r#"Request #{} from <a href="/owner/customers/{}">{}</a> {}"#, r.number, attr(&from.id), esc(&from.email), state_pill(&r.state, true),
        ), &buttons);
        body.push_str(&conversation(&rows::messages(&state.db, &r.id).await?, true));
        body.push_str(&format!(
            r#"<form method="post" action="{at}"><div class="card padded">{}<div class="actions"><button class="btn" type="submit" name="what" value="answer">Answer</button><button class="btn outlined" type="submit" name="what" value="note">Keep as a note for staff</button></div></div></form>"#,
            view::area("body", "Your answer", "", 7, "The customer reads it in their dashboard, and gets an email."),
        ));
        if let Some(t) = match &r.tenant_id { Some(t) => pro_db::tenants::get(&state.db, t).await.ok(), None => None } {
            body.push_str(&view::section("The site when they asked"));
            let fact = |k: &str, label: &str| r.facts[k].as_str().filter(|v| !v.is_empty()).map(|v| format!(r#"<tr><td class="muted">{label}</td><td>{}</td></tr>"#, esc(v))).unwrap_or_default();
            let list = |k: &str, label: &str| {
                let all: Vec<&str> = r.facts[k].as_array().map(|a| a.iter().filter_map(|v| v.as_str()).collect()).unwrap_or_default();
                if all.is_empty() { String::new() } else { format!(r#"<tr><td class="muted">{label}</td><td class="wrap">{}</td></tr>"#, all.iter().map(|l| format!(r#"<span class="line">{}</span>"#, esc(l))).collect::<String>()) }
            };
            body.push_str(&view::table(&["What", "Then"], &[fact("site", "Site"), fact("address", "Address"), fact("status", "Status"), fact("version", "Vuuut"), fact("plan", "Plan"), fact("theme", "Theme"), fact("storage", "Storage"), list("problems", "Health check"), list("errors", "Last errors")].concat()));
            let reason = view::urlencode(&format!("Request #{}: {}", r.number, r.subject.chars().take(150).collect::<String>()));
            body.push_str(&format!(
                r#"<p class="actions"><a class="btn outlined small" href="/owner/sites/{id}">Site's page</a><a class="btn outlined small" href="/owner/sites/{id}/logs">Its log</a>{}</p>"#,
                if t.allows_support() { format!(r#"<a class="btn small" href="/owner/sites/{}/open?reason={reason}" target="_blank" rel="noopener">{} Open admin</a>"#, attr(&t.id), view::svg("open")) } else { r#"<span class="hint">The customer has not allowed support to sign in to this site. Ask them to, under Settings on its page.</span>"#.into() },
                id = attr(&t.id),
            ));
        }
        Ok(console::shell(&state, chrome.theme, &r.subject, OwnerTab::Support, &member, Flash::from_query(&query).as_ref(), &body))
    }.await)
}

/// `POST /owner/support/{id}`.
pub async fn owner_say(State(state): State<AppState>, headers: HeaderMap, Path(id): Path<String>, body: String) -> Response {
    let back = format!("/owner/support/{id}");
    reply::or_redirect(&back, &state.chrome(&headers), async {
        auth::require_same_origin(&headers, &state.config.host())?;
        let member = auth::staff_with(&state, &headers, StaffRole::Support).await?;
        let r = rows::get(&state.db, &id).await?;
        let f = Fields::parse(&body);
        let note = f.get("what") == "note";
        rows::staff_says(&state.db, &r.id, &member.id, &member.name, &f.get("body"), note).await?;
        if note {
            return Ok(redirect_with(&back, Flash::ok("Kept. Only staff see it.")));
        }
        pro_db::audit::record(&state.db, &format!("staff:{}", member.id), "help.answered", r.tenant_id.as_deref(), Some(&r.account_id), serde_json::json!({"request": r.number})).await;
        // Whoever asked, who may be somebody in the team.
        if let Ok(to) = pro_db::accounts::get(&state.db, &r.opened_by).await {
            let short: String = f.get("body").chars().take(2_000).collect();
            let link = state.url(&format!("{PAGE}/{}", r.id));
            crate::lifecycle::send(&state, "answers", pro_mail::templates::about_a_site(&state.platform_name(), &to.email, &to.name, &format!("Answer to #{}: {}", r.number, r.subject), &[&short, "Write back in your dashboard. An answer to this email does not reach us."], "Read and answer", &link)).await;
        }
        Ok(redirect_with(&back, Flash::ok(if state.sends_notices() { "Answered. The customer has been emailed." } else { "Answered. An install on your own computer does not email customers." })))
    }.await)
}

/// `POST /owner/support/{id}/{what}`.
pub async fn owner_act(State(state): State<AppState>, headers: HeaderMap, Path((id, what)): Path<(String, String)>) -> Response {
    let back = format!("/owner/support/{id}");
    reply::or_redirect(&back, &state.chrome(&headers), async {
        auth::require_same_origin(&headers, &state.config.host())?;
        let member = auth::staff_with(&state, &headers, StaffRole::Support).await?;
        let r = rows::get(&state.db, &id).await?;
        let said = match what.as_str() {
            "take" => {
                rows::assign(&state.db, &r.id, Some(&member.id)).await?;
                "It is yours now."
            }
            "close" => {
                rows::set_state(&state.db, &r.id, "closed").await?;
                "Closed. It opens again when the customer writes."
            }
            "reopen" => {
                rows::set_state(&state.db, &r.id, "open").await?;
                "Open again."
            }
            _ => return Err(ProError::NotFound("No such action.".into())),
        };
        Ok(redirect_with(&back, Flash::ok(said)))
    }.await)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_people_write_stays_text() {
        assert_eq!(text("<b>hi</b>\nthere"), "&lt;b&gt;hi&lt;/b&gt;\nthere");
        let t = text("See https://example.com/a?b=1&c=2, please");
        assert!(t.contains(r#"href="https://example.com/a?b=1&amp;c=2""#) && t.contains("</a>, "), "{t}");
        assert!(!text("javascript:alert(1) http://x").contains("<a"));
        assert!(text(r#"https://e.com/"onmouseover="x"#).contains("&quot;"));
    }
}
