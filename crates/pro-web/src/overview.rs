//! `GET /owner/dashboard`: the owner's first screen.
//!
//! Laid out like the dashboard of the CMS: a greeting with what is started
//! from here, four figures that each lead to their screen, then the week and
//! the latest customers on the left and, beside them, what waits for somebody.
//! Nothing here can be changed; every row is a way to where it can.
use axum::extract::{Query, State};
use axum::http::HeaderMap;
use axum::response::Response;
use chrono::{Duration, NaiveDate, Timelike, Utc};
use pro_core::plans::bytes_display;
use pro_core::{Area, Result, Staff, StaffRole, TenantStatus};
use pro_db::metrics::{Grain, Span};
use std::collections::HashMap;

use crate::auth;
use crate::console::{shell, Tab};
use crate::reply;
use crate::state::AppState;
use crate::subscribers::{amounts, Subscriber};
use crate::view::{self, attr, esc, number, svg, Flash};

/// How many rows a list on this page has. The rest is one press away.
const LIST: usize = 5;
pub(crate) const WEEK: i64 = 7;

pub async fn page(State(state): State<AppState>, headers: HeaderMap, Query(query): Query<HashMap<String, String>>) -> Response {
    let chrome = state.chrome(&headers);
    let made = async {
        let member = auth::staff(&state, &headers).await?;
        let everybody = crate::subscribers::everybody(&state).await?;
        let sites = pro_db::tenants::customers_by_status(&state.db).await?;
        let active = sites.iter().find(|(s, _)| s == "active").map_or(0, |(_, n)| *n);

        let (main, side) = (
            [
                week(&state, &member).await?,
                latest(&everybody, &member),
                busiest(&state, &member).await?,
                platform(&state, &member).await?,
            ]
            .concat(),
            [needs(&state, &member, &sites).await?, setup(&state, &member).await?, days(&everybody, &member)].concat(),
        );
        let body = format!(
            r#"<div class="dash">{}{}<div class="dash-grid"><div class="dash-main">{main}</div><div class="dash-side">{side}</div></div></div>"#,
            head(&state, &member),
            figures(&state, &member, &everybody, active).await?,
        );
        Ok(shell(&state, chrome.theme, "Dashboard", Tab::Overview, &member, Flash::from_query(&query).as_ref(), &body))
    };
    reply::or_page_or_signin("/owner/signin", &chrome, made.await)
}

// ---------------------------------------------------------------------------
// The pieces
// ---------------------------------------------------------------------------

pub(crate) fn panel(title: &str, aside: &str, body: &str, i: u8) -> String {
    format!(r#"<section class="dash-card rise" style="--i:{i}"><header class="dash-head"><h2>{}</h2>{aside}</header>{body}</section>"#, esc(title))
}

pub(crate) fn door(label: &str, href: &str) -> String {
    format!(r#"<a class="dash-more" href="{href}">{label} {}</a>"#, svg("chevron"))
}

pub(crate) fn rows(inner: &str) -> String {
    format!(r#"<div class="rows dash-rows">{inner}</div>"#)
}

/// One row, and the screen it leads to when this person may open it.
pub(crate) struct Row<'a> {
    pub href: &'a str,
    pub icon: &'a str,
    pub tint: &'a str,
    /// Text. Both are escaped here.
    pub title: &'a str,
    pub detail: &'a str,
    /// Markup at the end of the row.
    pub end: String,
}

impl Row<'_> {
    fn show(&self, member: &Staff) -> String {
        self.draw(opens(member, self.href))
    }

    pub fn draw(&self, opens: bool) -> String {
        let inner = format!(
            r#"<span class="ic tint-{}">{}</span><div class="body"><span class="title">{}</span><span class="detail">{}</span></div><div class="trailing">{}"#,
            self.tint, svg(self.icon), esc(self.title), esc(self.detail), self.end
        );
        if self.href.is_empty() || !opens {
            return format!(r#"<div class="row">{inner}</div></div>"#);
        }
        format!(r#"<a class="row" href="{}">{inner}{}</div></a>"#, attr(self.href), svg("chevron"))
    }
}

/// Whether this person may open an address of the console.
fn opens(member: &Staff, href: &str) -> bool {
    Area::of(href.split('?').next().unwrap_or(href)).is_none_or(|a| member.sees(a))
}

pub(crate) fn chip(kind: &str, words: &str) -> String {
    format!(r#"<span class="chip {kind}">{}</span>"#, esc(words))
}

pub(crate) fn many(n: i64, one: &str, more: &str) -> String {
    format!("{} {}", number(n), if n == 1 { one } else { more })
}

/// 1234 as "1,234" and from ten thousand on as "12.3k".
pub(crate) fn short(n: i64) -> String {
    match n {
        ..10_000 => number(n),
        ..1_000_000 => format!("{:.1}k", n as f64 / 1e3).replace(".0k", "k"),
        _ => format!("{:.1}M", n as f64 / 1e6).replace(".0M", "M"),
    }
}

pub(crate) fn change(now: i64, before: i64, since: &str) -> String {
    match now - before {
        0 => format!(r#"<div class="delta">Same as {since}</div>"#),
        d => format!(r#"<div class="delta"><b class="{}">{}{}</b> <span class="delta-vs">against {since}</span></div>"#, if d > 0 { "up" } else { "down" }, if d > 0 { "+" } else { "−" }, short(d.abs())),
    }
}

// ---------------------------------------------------------------------------
// The top
// ---------------------------------------------------------------------------

pub(crate) fn greeting(hour: u32) -> &'static str {
    match hour {
        5..=11 => "Good morning",
        12..=17 => "Good afternoon",
        _ => "Good evening",
    }
}

fn head(state: &AppState, member: &Staff) -> String {
    let now = chrono::Local::now();
    let first = member.name.split_whitespace().next().unwrap_or("");
    let hello = if first.is_empty() { greeting(now.hour()).to_string() } else { format!("{}, {}", greeting(now.hour()), esc(first)) };
    let mut actions = format!(r#"<a class="btn text" href="/" target="_blank" rel="noopener">{} View site</a>"#, svg("open"));
    if member.sees(Area::Help) && member.can(StaffRole::Support) {
        actions.push_str(r#"<a class="btn tonal" href="/owner/notices">Write to customers</a>"#);
    }
    if member.sees(Area::Sites) && member.can(StaffRole::Admin) {
        actions.push_str(&format!(r#"<a class="btn" href="/owner/mine">{} New site</a>"#, svg("add")));
    }
    format!(
        r#"<header class="page-head rise"><div class="heading"><h1>{hello}</h1><p class="sub">{}, {}</p></div><div class="actions">{actions}</div></header>"#,
        now.format("%A %-d %B"),
        esc(&state.platform_name()),
    )
}

/// One figure, and the screen it comes from. `delta` is markup.
pub(crate) fn figure(opens: bool, href: &str, icon: &str, tint: &str, label: &str, value: &str, delta: &str) -> String {
    let inner = format!(r#"<span class="dash-tile-ic ic tint-{tint}">{}</span><div class="tile"><div class="label">{label}</div><div class="value">{}</div>{delta}</div>"#, svg(icon), esc(value));
    if opens { format!(r#"<a class="dash-tile" href="{href}">{inner}</a>"#) } else { format!(r#"<div class="dash-tile">{inner}</div>"#) }
}

/// The same days as columns, whatever they were read from.
pub(crate) fn last_days(read: &HashMap<String, i64>) -> Vec<(NaiveDate, i64)> {
    (0..WEEK).rev()
        .map(|back| (Utc::now() - Duration::days(back)).date_naive())
        .map(|day| (day, read.get(&day.format("%Y-%m-%d").to_string()).copied().unwrap_or(0)))
        .collect()
}

async fn figures(state: &AppState, member: &Staff, everybody: &[Subscriber], active: i64) -> Result<String> {
    let tile = |href: &str, icon: &str, tint: &str, label: &str, value: &str, delta: String| figure(opens(member, href), href, icon, tint, label, value, &delta);
    let month_ago = pro_core::days_from_now(-30);
    let people = everybody.len() as i64;
    let new = everybody.iter().filter(|s| s.account.created_at >= month_ago).count() as i64;
    let paying = everybody.iter().filter(|s| s.subscriptions.iter().any(|x| x.status == "active" && x.provider != "manual")).count() as i64;
    let (now, before) = pages(state).await?;

    let first = if member.sees(Area::Money) {
        let monthly = crate::revenue::monthly(state).await?;
        let value = if monthly.is_empty() { "$0".to_string() } else { amounts(&monthly) };
        tile("/owner/revenue", "billing", "green", "Monthly revenue", &value, format!(r#"<div class="delta">from {}</div>"#, many(paying, "paying customer", "paying customers")))
    } else {
        let (members, ..) = pro_db::usage::platform_totals(&state.db).await?;
        tile("/owner/sites", "person", "green", "Members of all sites", &short(members), String::new())
    };
    let customers = tile("/owner/customers", "people", "purple", "Customers", &short(people),
        if new > 0 { format!(r#"<div class="delta"><b class="up">+{}</b> in 30 days</div>"#, number(new)) } else { r#"<div class="delta">None new in 30 days</div>"#.into() });
    let sites = tile("/owner/sites", "sites", "blue", "Customer sites", &short(active),
        format!(r#"<div class="delta">{} running now</div>"#, number(state.supervisor.running_count() as i64)));
    let views = tile("/owner/resources", "chart", "teal", "Page views this week", &short(now), change(now, before, "the week before"));
    Ok(format!(r#"<section class="tiles dash-figures rise" style="--i:1" aria-label="The platform in numbers">{first}{customers}{sites}{views}</section>"#))
}

/// Pages shown by all sites in the last seven days, and in the seven before.
async fn pages(state: &AppState) -> Result<(i64, i64)> {
    let start = Grain::Day.floor(Utc::now() - Duration::days(WEEK - 1));
    let both = pro_db::metrics::all_sites(&state.db, &Span::last(Grain::Day, Duration::days(WEEK * 2 - 1))).await?;
    let sum = |recent: bool| both.iter().filter(|(at, _)| (*at >= start) == recent).map(|(_, s)| s.pages).sum();
    Ok((sum(true), sum(false)))
}

// ---------------------------------------------------------------------------
// The left column
// ---------------------------------------------------------------------------

async fn week(state: &AppState, member: &Staff) -> Result<String> {
    let read: HashMap<String, i64> = pro_db::metrics::all_sites(&state.db, &Span::last(Grain::Day, Duration::days(WEEK - 1))).await?
        .into_iter().map(|(at, s)| (at.chars().take(10).collect(), s.pages)).collect();
    let aside = if opens(member, "/owner/resources") { door("Resources", "/owner/resources?range=week") } else { String::new() };
    Ok(panel("Page views on all sites", &aside, &columns(&last_days(&read)), 2))
}

/// A column a day against the busiest. Today and the busiest day carry their
/// number; every day says it on hover and to a screen reader.
pub(crate) fn columns(days: &[(NaiveDate, i64)]) -> String {
    let peak = days.iter().map(|(_, n)| *n).max().unwrap_or(0);
    if peak == 0 {
        return r#"<p class="dash-say">No page was opened on any site in the last seven days. Each day gets a column here.</p>"#.into();
    }
    let busiest = days.iter().position(|(_, n)| *n == peak);
    let cols: String = days.iter().enumerate().map(|(i, (day, n))| {
        let today = i + 1 == days.len();
        let words = many(*n, "page view", "page views");
        format!(
            r#"<li{} style="--h:{:.3}"><span class="dash-col" aria-hidden="true"><b{}>{}</b><i></i></span><span class="dash-day" aria-hidden="true">{}</span><span class="sr-only">{full}: {words}</span><span class="dash-tip" aria-hidden="true"><b>{words}</b>{full}</span></li>"#,
            if today { r#" class="today""# } else { "" },
            *n as f64 / peak as f64,
            if today || busiest == Some(i) { "" } else { " hidden" },
            short(*n),
            if today { "Today".into() } else { day.format("%a").to_string() },
            full = day.format("%A %-d %B"),
        )
    }).collect();
    format!(r#"<ul class="dash-week" aria-label="Page views a day">{cols}</ul>"#)
}

fn latest(everybody: &[Subscriber], member: &Staff) -> String {
    if !member.sees(Area::People) {
        return String::new();
    }
    let mut newest: Vec<&Subscriber> = everybody.iter().collect();
    newest.sort_by(|a, b| b.account.created_at.cmp(&a.account.created_at));
    let list: String = newest.iter().take(LIST).map(|s| {
        let sites = match s.sites.as_slice() {
            [] => "No site yet".to_string(),
            [one] => one.name.clone(),
            [one, rest @ ..] => format!("{} and {}", one.name, many(rest.len() as i64, "more", "more")),
        };
        Row {
            href: &format!("/owner/customers/{}", s.account.id),
            icon: "person",
            tint: "purple",
            title: if s.account.name.is_empty() { &s.account.email } else { &s.account.name },
            detail: &format!("{sites}. Joined {}", view::when(Some(&s.account.created_at))),
            end: s.standing(),
        }.show(member)
    }).collect();
    let body = if list.is_empty() {
        r#"<p class="dash-say">Nobody has signed up yet. The newest customers are listed here.</p>"#.to_string()
    } else {
        rows(&list)
    };
    panel("Newest customers", &door("All customers", "/owner/customers"), &body, 3)
}

async fn busiest(state: &AppState, member: &Staff) -> Result<String> {
    if !member.sees(Area::Sites) {
        return Ok(String::new());
    }
    let used = pro_db::metrics::by_site(&state.db, &Span::last(Grain::Day, Duration::days(WEEK - 1))).await?;
    let mut sites: Vec<_> = used.into_iter().filter(|(_, s)| s.pages > 0).collect();
    sites.sort_by(|a, b| b.1.pages.cmp(&a.1.pages).then(a.0.cmp(&b.0)));
    let mut list = String::new();
    for (id, s) in sites.into_iter().take(LIST) {
        // One deleted this week still has its readings.
        let Ok(t) = pro_db::tenants::get(&state.db, &id).await else { continue };
        list.push_str(&Row {
            href: &format!("/owner/sites/{id}"),
            icon: if t.is_own() { "rocket" } else { "sites" },
            tint: if t.is_own() { "pink" } else { "blue" },
            title: &t.name,
            detail: &format!("Answers in {} ms, sent {}", number(s.answer()), bytes_display(s.bytes_out)),
            end: chip("tonal", &format!("{} views", short(s.pages))),
        }.show(member));
    }
    Ok(if list.is_empty() { String::new() } else { panel("Busiest sites", r#"<span class="dash-note">in the last 7 days</span>"#, &rows(&list), 4) })
}

/// Everything together, for the size of it.
async fn platform(state: &AppState, member: &Staff) -> Result<String> {
    let (members, posts, storage) = pro_db::usage::platform_totals(&state.db).await?;
    let mine = pro_db::tenants::find(&state.db, pro_db::tenants::Filter { own: Some(true), status: Some(TenantStatus::Active), ..Default::default() }, 100_000, 0).await?.len();
    let disk = pro_db::metrics::server(&state.db, &Span::last(Grain::Hour, Duration::hours(3))).await?.last().map(|(_, s)| (s.disk_used, s.disk_total)).filter(|(_, t)| *t > 0);
    let tile = |href: &str, icon: &str, tint: &str, label: &str, value: String, note: String| {
        let inner = format!(r#"<span class="dash-tile-ic ic tint-{tint}">{}</span>{}"#, svg(icon), view::metric(label, &value, Some(&note)));
        if !href.is_empty() && opens(member, href) { format!(r#"<a class="dash-tile" href="{href}">{inner}</a>"#) } else { format!(r#"<div class="dash-tile">{inner}</div>"#) }
    };
    let mut tiles = tile("", "person", "purple", "Members", short(members), "of all sites".into())
        + &tile("", "history", "blue", "Posts", short(posts), "on all sites".into())
        + &tile("/owner/mine", "rocket", "pink", "Your own sites", number(mine as i64), "running or asleep".into())
        + &tile("/owner/resources", "archive", "amber", "Storage", bytes_display(storage), "used by the sites".into());
    if let Some((used, total)) = disk {
        tiles.push_str(&tile("/owner/resources", "dns", "slate", "Disk of the server", format!("{}%", used * 100 / total), format!("{} free", bytes_display(total - used))));
    }
    if let Some(v) = pro_db::versions::current(&state.db, pro_db::versions::CMS).await? {
        tiles.push_str(&tile("/owner/updates", "rocket", "green", "Vuuut", v.label(), "for new sites".into()));
    }
    Ok(panel("The whole platform", &door("All modules", "/owner/modules"), &format!(r#"<div class="tiles dash-tiles">{tiles}</div>"#), 5))
}

// ---------------------------------------------------------------------------
// The right column
// ---------------------------------------------------------------------------

/// What waits for somebody: what is broken, then who is waiting.
async fn needs(state: &AppState, member: &Staff, sites: &[(String, i64)]) -> Result<String> {
    let (mut faults, mut list) = (String::new(), String::new());
    let mut add = |href: &str, icon: &str, fault: bool, title: &str, detail: &str, end: String| {
        list.push_str(&Row { href, icon, tint: if fault { "red" } else { "amber" }, title, detail, end }.show(member));
    };
    for a in pro_db::alerts::open(&state.db).await?.iter().filter(|a| !a.hidden) {
        let href = match (a.kind.as_str(), a.tenant_id.as_str()) {
            ("certificate", _) => "/owner/certificates".to_string(),
            (_, "") => "/owner/resources".into(),
            (_, id) => format!("/owner/sites/{id}{}", crate::alerts::link(a)),
        };
        let hide = if member.can(StaffRole::Support) { view::action_button(&format!("/owner/alerts/{}/hide", a.id), "Hide", "text small", None) } else { String::new() };
        // Not one link: it has a button in it.
        let (open, close) = if opens(member, &href) { (format!(r#"<a class="body" href="{}">"#, attr(&href)), "</a>") } else { (r#"<div class="body">"#.to_string(), "</div>") };
        faults.push_str(&format!(
            r#"<div class="row"><span class="ic tint-red">{}</span>{open}<span class="title">{}</span><span class="detail">Since {}</span>{close}<div class="trailing">{hide}</div></div>"#,
            svg("warn"), esc(&a.message), esc(&view::when(Some(&a.opened_at))),
        ));
    }
    let failed = sites.iter().find(|(s, _)| s == "failed").map_or(0, |(_, n)| *n);
    if failed > 0 {
        add("/owner/sites?status=failed", "sites", true, &many(failed, "site was not finished", "sites were not finished"), "Setting up stopped part-way. The site's page says where, and can go on.", chip("bad", &number(failed)));
    }
    let failed = pro_db::jobs::count_by_status(&state.db).await?.iter().find(|(s, _)| s == "failed").map_or(0, |(_, n)| *n);
    if failed > 0 {
        add("/owner/activity", "history", true, &many(failed, "background job failed", "background jobs failed"), "A backup, an email or an update that was given up. It can be started again.", chip("bad", &number(failed)));
    }
    if !pro_db::audit::failed_webhooks(&state.db, 1).await?.is_empty() {
        add("/owner/activity", "billing", true, "A payment message was not understood", "What the payment provider sent could not be worked through.", String::new());
    }
    let bare = crate::certificates::without(state).await?.len() as i64;
    if bare > 0 {
        add("/owner/certificates", "lock", true, &many(bare, "address has no certificate", "addresses have no certificate"), "HTTPS does not work there.", chip("bad", &number(bare)));
    }
    if member.sees(Area::Help) {
        let open = pro_db::help::counts(&state.db).await?.get("open").copied().unwrap_or(0);
        if open > 0 {
            let first = pro_db::help::list(&state.db, "open", "", 200).await?.into_iter().min_by(|a, b| a.updated_at.cmp(&b.updated_at));
            add("/owner/support", "help", false, &many(open, "request waits for an answer", "requests wait for an answer"),
                &first.map(|r| format!("Longest: “{}”, {}", r.subject, view::when(Some(&r.updated_at)))).unwrap_or_default(), chip("warn", &number(open)));
        }
    }
    let late = pro_db::subscriptions::count_by_status(&state.db).await?.iter().find(|(s, _)| s == "past_due").map_or(0, |(_, n)| *n);
    if late > 0 && member.sees(Area::Money) {
        add("/owner/customers?show=late", "billing", false, &many(late, "payment is late", "payments are late"), "The provider tries again by itself. The site closes when the grace period is over.", chip("warn", &number(late)));
    }
    list.insert_str(0, &faults);
    if list.is_empty() {
        list = Row { href: "", icon: "check", tint: "green", title: "Nothing waits for you", detail: "No faults, no open requests and no late payments.", end: String::new() }.show(member);
    }
    Ok(panel("Needs you", "", &rows(&list), 2))
}

/// What is still to be set up. Gone once there is nothing left on it.
async fn setup(state: &AppState, member: &Staff) -> Result<String> {
    if !member.can(StaffRole::Admin) || !member.sees(Area::Settings) {
        return Ok(String::new());
    }
    let live = state.live();
    let provider = live.billing_provider();
    let mut list = String::new();
    let mut add = |href: &str, icon: &str, title: &str, detail: &str| list.push_str(&Row { href, icon, tint: "blue", title, detail, end: String::new() }.show(member));
    if provider == "none" {
        add("/owner/settings/billing", "billing", "Choose a payment provider", "Until then nothing is charged and every site is free.");
    } else if !live.provider_is_configured(&provider) {
        add("/owner/settings/billing", "billing", "Finish the payment provider", "A key is missing, so nobody can pay.");
    } else if let Some(reason) = state.config.webhook_unreachable_reason() {
        add("/owner/settings/billing", "billing", "Payments cannot be confirmed", &format!("{reason}. A paid site has to be opened by hand."));
    } else if live.webhook_secret(&provider).is_none() {
        add("/owner/settings/billing", "key", "Add the webhook secret", "Without it messages about payments are refused, and paid sites stay closed.");
    }
    if let Some(reason) = pro_mail::Mailer::new(live.mail(), live.platform_name()).not_live_reason() {
        add("/owner/settings/email", "mail", "Set up email", &format!("Customers receive nothing: {reason}."));
    }
    if live.offsite().is_none() {
        add("/owner/backups", "archive", "Connect storage for backups", "They are only on this server, and would be lost with it.");
    } else if let Some(trouble) = crate::offsite::trouble(state).await? {
        add("/owner/backups", "archive", "Copies of backups do not arrive", &trouble);
    }
    Ok(if list.is_empty() { String::new() } else { panel("Still to set up", "", &rows(&list), 3) })
}

/// What happens by itself in the next week.
fn days(everybody: &[Subscriber], member: &Staff) -> String {
    let (now, until) = (pro_core::now_iso(), pro_core::days_from_now(WEEK));
    let soon = |at: Option<&str>| at.filter(|a| *a > now.as_str() && *a <= until.as_str()).map(str::to_string);
    let mut coming: Vec<(String, String)> = Vec::new();
    if member.sees(Area::People) {
        for s in everybody {
            for x in &s.subscriptions {
                let site = s.sites.iter().find(|t| Some(&t.id) == x.tenant_id.as_ref()).map_or(s.account.email.as_str(), |t| t.name.as_str());
                let href = format!("/owner/customers/{}", s.account.id);
                if let Some(at) = soon(x.trial_ends_at.as_deref()).filter(|_| x.is_trialing()) {
                    coming.push((at.clone(), Row { href: &href, icon: "clock", tint: "amber", title: &format!("The trial of {site} ends"), detail: &view::when(Some(&at)), end: String::new() }.show(member)));
                } else if let Some(at) = soon(x.current_period_end.as_deref()).filter(|_| x.cancel_at_period_end) {
                    coming.push((at.clone(), Row { href: &href, icon: "logout", tint: "slate", title: &format!("{site} ends its plan"), detail: &view::when(Some(&at)), end: String::new() }.show(member)));
                }
            }
            for t in &s.sites {
                if let Some(at) = soon(t.delete_after.as_deref()) {
                    coming.push((at.clone(), Row { href: &format!("/owner/sites/{}", t.id), icon: "delete", tint: "slate", title: &format!("{} is deleted", t.name), detail: &view::when(Some(&at)), end: String::new() }.show(member)));
                }
            }
        }
    }
    if coming.is_empty() {
        return String::new();
    }
    coming.sort();
    let more = coming.len().saturating_sub(LIST);
    let list: String = coming.into_iter().take(LIST).map(|(_, r)| r).collect();
    let note = if more > 0 { format!(r#"<span class="dash-note">and {more} more</span>"#) } else { String::new() };
    panel("The next 7 days", &note, &rows(&list), 4)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn figures_are_short_and_days_are_measured_against_the_busiest() {
        assert_eq!((short(9_999), short(12_345), short(20_000), short(3_400_000)), ("9,999".into(), "12.3k".into(), "20k".into(), "3.4M".into()));
        assert_eq!((greeting(4), greeting(5), greeting(12), greeting(18)), ("Good evening", "Good morning", "Good afternoon", "Good evening"));
        assert!(change(5, 9, "then").contains("−4") && change(9, 5, "then").contains("+4") && change(5, 5, "then").contains("Same as then"));
        let day = |d| NaiveDate::from_ymd_opt(2026, 12, d).unwrap();
        let drawn = columns(&[(day(25), 10), (day(26), 5)]);
        assert!(drawn.contains("--h:1.000") && drawn.contains(r#"class="today" style="--h:0.500"#) && drawn.contains("Friday 25 December: 10 page views"));
        assert!(columns(&[(day(26), 0)]).contains("No page was opened"));
    }
}
