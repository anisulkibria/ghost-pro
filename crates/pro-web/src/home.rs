//! `GET /dashboard`: a customer's first screen, behind the logo.
//!
//! The same layout as the owner's (see `overview`): what their sites did this
//! week, their sites, and beside them what waits for them. The full list of
//! sites is a page of its own, `/dashboard/sites`.
use axum::extract::{Query, State};
use axum::http::HeaderMap;
use axum::response::Response;
use chrono::{Duration, Timelike, Utc};
use pro_core::plans::{bytes_display, thousands};
use pro_core::{Need, Result, Tenant, TenantStatus};
use pro_db::metrics::{Grain, Span};
use std::collections::HashMap;

use crate::auth::{self, Acting};
use crate::dashboard::{shell, Tab};
use crate::overview::{change, chip, columns, door, figure, greeting, last_days, many, panel, rows, short, Row, WEEK};
use crate::reply;
use crate::state::AppState;
use crate::view::{self, attr, esc, number, svg, Flash};

const LIST: usize = 6;

pub async fn page(State(state): State<AppState>, headers: HeaderMap, Query(query): Query<HashMap<String, String>>) -> Response {
    let chrome = state.chrome(&headers);
    let made = async {
        let who = auth::account(&state, &headers, Need::Look).await?;
        let sites = who.sites(&state).await?;
        let mut said = if state.live().require_email_verification() && !who.is_verified() && who.is_own() {
            crate::public::verify_notice(&who.email, state.mailer().is_live())
        } else {
            String::new()
        };
        said.push_str(&crate::notices::for_customer(&state, &who).await?);
        let inner = if sites.is_empty() {
            crate::dashboard::first_site(&state, &who)
        } else {
            let week = Week::of(&state, &sites).await?;
            format!(
                r#"{}<div class="dash-grid"><div class="dash-main">{}{}</div><div class="dash-side">{}{}{}</div></div>"#,
                figures(&state, &sites, &week).await?,
                panel("Page views", &door("Usage", "/dashboard/usage"), &columns(&last_days(&week.days)), 2),
                list(&state, &who, &sites, &week).await?,
                needs(&state, &who, &sites).await?,
                days(&state, &who, &sites).await?,
                help(&who),
            )
        };
        let body = format!(r#"<div class="dash">{}{said}{inner}</div>"#, head(&who, &sites));
        Ok(shell(&state, chrome.theme, "Dashboard", Tab::Home, &who, Flash::from_query(&query).as_ref(), &body))
    };
    reply::or_page_or_signin("/dashboard/signin", &chrome, made.await)
}

fn head(who: &Acting, sites: &[Tenant]) -> String {
    let now = chrono::Local::now();
    let first = who.me.name.split_whitespace().next().unwrap_or("");
    let hello = match (sites.is_empty() && who.is_own(), first) {
        (_, "") => greeting(now.hour()).to_string(),
        (true, name) => format!("Welcome, {}", esc(name)),
        (false, name) => format!("{}, {}", greeting(now.hour()), esc(name)),
    };
    let whose = if who.is_own() { String::new() } else { format!(". You are working in the account of {}.", esc(&who.name)) };
    let mut actions = format!(r#"<a class="btn text" href="/dashboard/support/new">{} Get help</a>"#, svg("help"));
    if who.may(Need::Own) && !sites.is_empty() {
        actions.push_str(&format!(r#"<a class="btn" href="/dashboard/new">{} New site</a>"#, svg("add")));
    }
    format!(
        r#"<header class="page-head rise"><div class="heading"><h1>{hello}</h1><p class="sub">{}{whose}</p></div><div class="actions">{actions}</div></header>"#,
        now.format("%A %-d %B"),
    )
}

/// What the sites did in the last seven days, and in the seven before.
struct Week {
    days: HashMap<String, i64>,
    by_site: HashMap<String, i64>,
    now: i64,
    before: i64,
}

impl Week {
    async fn of(state: &AppState, sites: &[Tenant]) -> Result<Self> {
        let start = Grain::Day.floor(Utc::now() - Duration::days(WEEK - 1));
        let span = Span::last(Grain::Day, Duration::days(WEEK * 2 - 1));
        let mut w = Week { days: HashMap::new(), by_site: HashMap::new(), now: 0, before: 0 };
        for t in sites {
            for (at, s) in pro_db::metrics::site(&state.db, &t.id, &span).await? {
                if at >= start {
                    *w.days.entry(at.chars().take(10).collect()).or_default() += s.pages;
                    *w.by_site.entry(t.id.clone()).or_default() += s.pages;
                    w.now += s.pages;
                } else {
                    w.before += s.pages;
                }
            }
        }
        Ok(w)
    }
}

async fn figures(state: &AppState, sites: &[Tenant], week: &Week) -> Result<String> {
    let live = state.live();
    let (mut members, mut before, mut emails, mut allowed) = (0, 0, 0, 0);
    let month_ago = pro_core::days_from_now(-30);
    let mut measured = false;
    for t in sites {
        // Oldest first: the last one is how it is now.
        let past = pro_db::usage::history(&state.db, &t.id, 60).await?;
        if let Some(last) = past.iter().max_by(|a, b| a.sampled_at.cmp(&b.sampled_at)) {
            measured = true;
            members += last.members;
            emails += last.emails_sent;
            before += past.iter().filter(|s| s.sampled_at <= month_ago).max_by(|a, b| a.sampled_at.cmp(&b.sampled_at)).map_or(0, |s| s.members);
        }
        allowed += live.plan_for(t).map_or(0, |p| p.email_allowance());
    }
    let storage: i64 = sites.iter().map(|t| t.storage_bytes).sum();
    let note = |text: String| format!(r#"<div class="delta">{}</div>"#, esc(&text));
    let to = "/dashboard/usage";
    Ok(format!(
        r#"<section class="tiles dash-figures rise" style="--i:1" aria-label="Your sites in numbers">{}{}{}{}</section>"#,
        figure(true, to, "chart", "teal", "Page views this week", &short(week.now), &change(week.now, week.before, "the week before")),
        figure(true, to, "people", "purple", "Members", &if measured { short(members) } else { "—".into() },
            &if measured && members > before { format!(r#"<div class="delta"><b class="up">+{}</b> in 30 days</div>"#, number(members - before)) } else { note(if measured { "None new in 30 days".into() } else { "Measured once a day".into() }) }),
        figure(true, to, "mail", "blue", "Emails this month", &short(emails), &note(format!("of {} in your plan{}", thousands(allowed), if sites.len() == 1 { "" } else { "s" }))),
        figure(true, to, "archive", "amber", "Storage", &bytes_display(storage), &note(format!("on {}", many(sites.len() as i64, "site", "sites")))),
    ))
}

async fn list(state: &AppState, who: &Acting, sites: &[Tenant], week: &Week) -> Result<String> {
    let mut shown: Vec<&Tenant> = sites.iter().collect();
    // The busiest first; with a quiet week the newest.
    shown.sort_by(|a, b| week.by_site.get(&b.id).cmp(&week.by_site.get(&a.id)).then(b.created_at.cmp(&a.created_at)));
    let mut out = String::new();
    for t in shown.iter().take(LIST) {
        let host = crate::own::host_of(state, t).await?;
        let state_of = if t.status != TenantStatus::Active {
            view::tenant_pill(t.status)
        } else {
            chip("tonal", &many(week.by_site.get(&t.id).copied().unwrap_or(0), "view", "views"))
        };
        let admin = if t.status == TenantStatus::Active && who.role_at(&t.id).is_some_and(|r| r.may(Need::Work)) {
            format!(r#"<a class="btn tonal small" href="/dashboard/sites/{}/open" rel="noopener" target="_blank">Open admin</a>"#, attr(&t.id))
        } else {
            String::new()
        };
        // Not one link: it has one of its own in it.
        out.push_str(&format!(
            r#"<div class="row"><span class="ic tint-blue">{}</span><a class="body" href="/dashboard/sites/{}"><span class="title">{}</span><span class="detail">{}</span></a><div class="trailing">{state_of}{admin}</div></div>"#,
            svg("sites"), attr(&t.id), esc(&t.name), esc(&state.config.public_authority(&host)),
        ));
    }
    let label = if sites.len() > LIST { format!("All {} sites", sites.len()) } else { "All sites".into() };
    Ok(panel("Your sites", &door(&label, "/dashboard/sites"), &rows(&out), 3))
}

/// What only they can put right, the worst first.
async fn needs(state: &AppState, who: &Acting, sites: &[Tenant]) -> Result<String> {
    let live = state.live();
    let (mut bad, mut soon) = (String::new(), String::new());
    let mut add = |fault: bool, href: &str, icon: &str, title: &str, detail: &str| {
        let row = Row { href, icon, tint: if fault { "red" } else { "amber" }, title, detail, end: String::new() }.draw(true);
        if fault { bad.push_str(&row) } else { soon.push_str(&row) }
    };
    let paid = if who.may(Need::Money) { pro_db::subscriptions::list_for_account(&state.db, &who.account.id).await? } else { Vec::new() };
    for t in sites {
        let at = format!("/dashboard/sites/{}", t.id);
        match t.status {
            TenantStatus::Failed => add(true, &at, "sites", &format!("{} was not finished", t.name), "Setting it up stopped part-way. Open it to go on."),
            TenantStatus::Suspended if t.suspended_reason.as_deref() == Some(pro_core::suspension::AWAITING_PAYMENT) => {
                add(false, &at, "billing", &format!("{} waits for its first payment", t.name), "It is ready, and opens when the payment is confirmed.");
            }
            TenantStatus::Suspended => add(true, &at, "lock", &format!("{} is closed to visitors", t.name), "Open it to see why, and what to do."),
            TenantStatus::PendingDeletion => add(false, &at, "delete", &format!("{} is going to be deleted", t.name), &format!("{}. You can still keep it.", view::when(t.delete_after.as_deref()))),
            _ => {}
        }
        if paid.iter().any(|s| s.tenant_id.as_ref() == Some(&t.id) && s.status == "past_due") && t.status == TenantStatus::Active {
            add(true, "/dashboard/billing", "billing", &format!("The payment for {} did not go through", t.name), "Check the card. The site stays online for a few days meanwhile.");
        }
        if t.status != TenantStatus::Active {
            continue;
        }
        let last = pro_db::usage::latest(&state.db, &t.id).await?;
        let traffic = crate::usage::traffic_of(&pro_db::overuse::for_tenant(&state.db, &t.id).await?);
        if let Some((percent, what)) = crate::usage::closest(&crate::usage::limits(t, live.plan_for(t).as_ref(), last.as_ref(), traffic)).filter(|(p, _)| *p >= 80.0) {
            add(percent >= 100.0, &format!("{at}/resources"), "chart", &if percent >= 100.0 { format!("{what}: used up") } else { format!("{what}: {percent:.0}% used") }, &t.name);
        }
        if let Some((report, _)) = pro_db::toolbox::health(&state.db, &t.id).await? {
            for (title, tab) in crate::health::faults(report) {
                add(true, &if tab.is_empty() { at.clone() } else { format!("{at}/{tab}") }, "warn", &title, &t.name);
            }
        }
        for d in pro_db::domains::list_for_tenant(&state.db, &t.id).await?.iter().filter(|d| d.status != pro_core::DomainStatus::Active) {
            add(false, &format!("/dashboard/domains/{}", d.id), "globe", &format!("{} does not lead here yet", d.domain), "Its records at your domain's host have to be changed.");
        }
    }
    if who.answers > 0 {
        add(false, "/dashboard/support", "help", &many(who.answers, "answer from support", "answers from support"), "You have not read it yet.");
    }
    let list = format!("{bad}{soon}");
    let list = if list.is_empty() {
        Row { href: "", icon: "check", tint: "green", title: "Everything is fine", detail: "Your sites answer, and nothing waits for you.", end: String::new() }.draw(false)
    } else {
        list
    };
    Ok(panel("Needs you", "", &rows(&list), 2))
}

/// Trials that end, and what is paid next.
async fn days(state: &AppState, who: &Acting, sites: &[Tenant]) -> Result<String> {
    if !who.may(Need::Money) {
        return Ok(String::new());
    }
    let (now, until) = (pro_core::now_iso(), pro_core::days_from_now(30));
    let mut coming: Vec<(String, String)> = Vec::new();
    for s in pro_db::subscriptions::list_for_account(&state.db, &who.account.id).await? {
        let Some(site) = sites.iter().find(|t| Some(&t.id) == s.tenant_id.as_ref()) else { continue };
        let soon = |at: &Option<String>| at.clone().filter(|a| *a > now && *a <= until);
        let (at, icon, title) = match (s.is_trialing(), soon(&s.trial_ends_at), soon(&s.current_period_end)) {
            (true, Some(at), _) => (at, "clock", format!("The trial of {} ends", site.name)),
            (false, _, Some(at)) if s.cancel_at_period_end => (at, "logout", format!("The plan of {} ends", site.name)),
            (false, _, Some(at)) if s.status == "active" && s.provider != "manual" => (at, "billing", format!("{} renews", site.name)),
            _ => continue,
        };
        let detail = view::when(Some(&at));
        coming.push((at, Row { href: "/dashboard/billing", icon, tint: "blue", title: &title, detail: &detail, end: String::new() }.draw(true)));
    }
    if coming.is_empty() {
        return Ok(String::new());
    }
    coming.sort();
    Ok(panel("The next 30 days", "", &rows(&coming.into_iter().take(LIST).map(|(_, r)| r).collect::<String>()), 3))
}

fn help(who: &Acting) -> String {
    let link = |href: &str, icon: &str, tint: &str, title: &str, detail: &str| Row { href, icon, tint, title, detail, end: String::new() }.draw(true);
    let mut out = String::new();
    if who.may(Need::Work) {
        out.push_str(&link("/dashboard/domains", "globe", "teal", "Use your own domain", "We show you what to change where you bought it."));
    }
    if who.may(Need::Own) {
        out.push_str(&link("/dashboard/team", "people", "pink", "Invite somebody", "With only what they need to see."));
    }
    out.push_str(&link("/dashboard/support/new", "help", "purple", "Ask us something", "We answer in your dashboard and by email."));
    panel("Good to know", "", &rows(&out), 4)
}
