//! The console's modules: everything the owner does not need every day.
//!
//! The menu on the left holds what is opened daily. The rest is one click
//! further, as a card on one screen, the way the CMS has its Tools. A module
//! has several screens; the bar on top of each leads to the others. So does a
//! settings page's, marked in its own way, so that a glance says which of the
//! two one is in.
//!
//! The bar is worked out from the address and placed by the console's shell:
//! a screen cannot forget it, and a new one only needs a line here.
use axum::extract::{Query, State};
use axum::http::HeaderMap;
use axum::response::Response;
use pro_core::{Area, Result, Staff, StaffRole};
use std::collections::HashMap;

use crate::auth;
use crate::console::{self, Tab};
use crate::reply;
use crate::state::AppState;
use crate::view::{self, attr, esc};

/// `(name, address)`. The first is where the module's name leads.
type Screen = (&'static str, &'static str);

pub struct Module {
    pub title: &'static str,
    pub icon: &'static str,
    pub tint: &'static str,
    /// Who may open it, on top of the area its addresses are in.
    role: StaffRole,
    pub screens: &'static [Screen],
}

const MODULES: &[Module] = &[
    Module { title: "Resources", icon: "speed", tint: "teal", role: StaffRole::Support, screens: &[
        ("Server", "/owner/resources"), ("Activity", "/owner/activity"), ("Alert settings", "/owner/settings/alerts"),
    ] },
    Module { title: "Backups", icon: "archive", tint: "green", role: StaffRole::Support, screens: &[
        ("Backups", "/owner/backups"), ("Settings", "/owner/settings/backups"),
    ] },
    Module { title: "Updates", icon: "upload", tint: "blue", role: StaffRole::Owner, screens: &[
        ("Versions", "/owner/updates"), ("Settings", "/owner/settings/updates"),
    ] },
    Module { title: "Domains", icon: "globe", tint: "blue", role: StaffRole::Support, screens: &[
        ("Domains", "/owner/domains"), ("Certificates", "/owner/certificates"), ("SSL settings", "/owner/settings/ssl"),
    ] },
    Module { title: "Themes", icon: "palette", tint: "amber", role: StaffRole::Support, screens: &[
        ("Library", "/owner/themes"), ("Demo settings", "/owner/settings/demos"), ("Theme shop", "/owner/settings/themes"),
    ] },
    Module { title: "Analytics", icon: "chart", tint: "purple", role: StaffRole::Support, screens: &[("Sites", "/owner/analytics")] },
    Module { title: "Plans", icon: "billing", tint: "green", role: StaffRole::Support, screens: &[
        ("Plans", "/owner/plans"), ("Extras", "/owner/plans/extras"), ("Coupons", "/owner/plans/coupons"), ("Payment messages", "/owner/plans/webhooks"),
        ("Revenue", "/owner/revenue"), ("Billing settings", "/owner/settings/billing"),
    ] },
    Module { title: "Notices", icon: "bell", tint: "amber", role: StaffRole::Support, screens: &[
        ("Notices", "/owner/notices"), ("Status page", "/owner/status"), ("Automatic emails", "/owner/notices/emails"), ("Email settings", "/owner/settings/email"),
    ] },
    Module { title: "Staff", icon: "shield", tint: "purple", role: StaffRole::Support, screens: &[
        ("People", "/owner/staff"), ("Activity", "/owner/activity"), ("Sign-in settings", "/owner/settings/signup"),
    ] },
    Module { title: "API", icon: "code", tint: "slate", role: StaffRole::Owner, screens: &[
        ("Keys", "/owner/api"), ("Webhooks", "/owner/api/webhooks"), ("How it works", "/owner/api/guide"),
    ] },
];

/// The tabs over the cards.
const GROUPS: [(&str, &str); 4] = [("server", "Server"), ("sites", "Sites"), ("customers", "Customers"), ("team", "Team and access")];

struct Card {
    group: &'static str,
    title: &'static str,
    about: &'static str,
    icon: &'static str,
    tint: &'static str,
    href: &'static str,
    /// What else it is looked for by.
    also: &'static str,
    role: StaffRole,
}

const fn card(group: &'static str, title: &'static str, about: &'static str, icon: &'static str, tint: &'static str, href: &'static str, also: &'static str) -> Card {
    Card { group, title, about, icon, tint, href, also, role: StaffRole::Support }
}

const CARDS: &[Card] = &[
    card("server", "Resources", "Processor, memory, disk and traffic, and which sites use them", "speed", "teal", "/owner/resources", "server cpu ram space usage busy"),
    card("server", "Backups", "Copies of every site, here and at Cloudflare R2 or other storage", "archive", "green", "/owner/backups", "r2 s3 restore recovery sheet copies"),
    Card { role: StaffRole::Owner, ..card("server", "Updates", "New versions of Vuuut, brought to the sites step by step", "upload", "blue", "/owner/updates", "version release rollout build upgrade") },
    card("server", "Activity", "What the platform did, and what it could not finish", "history", "slate", "/owner/activity", "history audit log failed jobs webhooks"),
    card("sites", "Domains", "Every address, whether it works, and whose it is", "globe", "blue", "/owner/domains", "dns address connect"),
    card("sites", "Certificates", "HTTPS for each address, with an upload for bought ones", "lock", "teal", "/owner/certificates", "ssl https tls premium lets encrypt"),
    card("sites", "Themes", "The themes a site can have, and their demos", "palette", "amber", "/owner/themes", "library designs demos"),
    card("sites", "Analytics", "Vuuut Click, which counts the visitors of every site", "chart", "purple", "/owner/analytics", "vuuut click visitors traffic statistics page views"),
    card("customers", "Plans", "Prices, limits, apps and themes in each plan", "billing", "green", "/owner/plans", "extras prices limits coupons discount codes promotion"),
    card("customers", "Notices", "Tell all customers something, or one list of them", "bell", "amber", "/owner/notices", "announcement news message automatic emails welcome"),
    card("customers", "Status page", "What everybody can see about how the platform is doing", "pulse", "red", "/owner/status", "incident outage maintenance down"),
    card("team", "Staff", "Who can open this console, and which parts of it", "shield", "purple", "/owner/staff", "team roles people operators two-step"),
    Card { role: StaffRole::Owner, ..card("team", "API", "Keys and webhooks for your own programs", "code", "slate", "/owner/api", "tokens curl terminal command line") },
];

fn open_to(member: &Staff, path: &str, role: StaffRole) -> bool {
    member.can(role) && Area::of(path).is_none_or(|a| member.sees(a))
}

// ---------------------------------------------------------------------------
// The bar
// ---------------------------------------------------------------------------

tokio::task_local! {
    /// The address being answered, for the shell.
    pub static PATH: String;
}

pub fn path() -> String {
    PATH.try_with(Clone::clone).unwrap_or_default()
}

/// How well an address fits a screen: the longer the better, `None` when it is
/// not under it.
fn fits(path: &str, screen: &str) -> Option<usize> {
    (path == screen || path.strip_prefix(screen).is_some_and(|rest| rest.starts_with('/'))).then_some(screen.len())
}

/// The module an address belongs to, and which of its screens it is in.
/// Settings pages are only linked to from here; they belong to Settings.
fn of(path: &str) -> Option<(&'static Module, usize)> {
    if path.starts_with("/owner/settings") || path == "/owner/revenue" || path.starts_with("/owner/revenue/") {
        return None;
    }
    MODULES
        .iter()
        .flat_map(|m| m.screens.iter().enumerate().filter_map(move |(n, (_, at))| Some((fits(path, at)?, m, n))))
        // The first of equals: Activity is reached from two of them.
        .fold(None, |best: Option<(usize, &Module, usize)>, new| if best.is_none_or(|b| new.0 > b.0) { Some(new) } else { best })
        .map(|(_, m, n)| (m, n))
}

/// Whether the screen being drawn is one of a module's, or the cards.
pub fn is_module() -> bool {
    let path = path();
    path == "/owner/modules" || of(&path).is_some()
}

struct Face<'a> {
    /// Where the way back leads.
    hub: Option<Screen>,
    class: &'a str,
    title: &'a str,
    icon: &'a str,
    tint: &'a str,
    home: &'a str,
}

fn line(face: Face<'_>, items: &[Screen], on: Option<usize>, exact: bool) -> String {
    let links: String = items
        .iter()
        .enumerate()
        .map(|(n, (label, href))| {
            let here = on == Some(n);
            format!(r#"<a class="tool-nav-item{}" href="{}"{}>{}</a>"#, if here { " on" } else { "" }, attr(href), if here { r#" aria-current="page""# } else { "" }, esc(label))
        })
        .collect();
    let back = face.hub.map(|(name, href)| format!(r#"<a class="tool-nav-all" href="{href}">{}{name}</a>"#, view::svg("chevron"))).unwrap_or_default();
    format!(
        r#"<nav class="tool-nav{}{}" data-tint="{tint}" aria-label="{title}"><div class="tool-nav-id">{back}<a class="tool-nav-name" href="{home}"><span class="ic tint-{tint}">{icon}</span><b>{title}</b></a></div><div class="tool-nav-items">{links}</div></nav>"#,
        face.class,
        if exact { " at" } else { "" },
        tint = face.tint,
        title = esc(face.title),
        home = attr(face.home),
        icon = view::svg(face.icon),
    )
}

/// The bar over the screen being drawn, or nothing.
pub fn bar(member: &Staff) -> String {
    let path = path();
    if let Some(slug) = path.strip_prefix("/owner/settings/") {
        return console::settings_neighbours(slug)
            .map(|(title, icon, tint, pages, on)| line(Face { hub: Some(("Settings", "/owner/settings")), class: " set-nav", title, icon, tint, home: "/owner/settings" }, &pages, Some(on), true))
            .unwrap_or_default();
    }
    let Some((m, on)) = of(&path) else { return String::new() };
    let here = m.screens[on].1;
    let items: Vec<Screen> = m.screens.iter().filter(|(_, at)| open_to(member, at, m.role)).copied().collect();
    line(
        Face { hub: Some(("Modules", "/owner/modules")), class: "", title: m.title, icon: m.icon, tint: m.tint, home: m.screens[0].1 },
        &items,
        items.iter().position(|(_, at)| *at == here),
        path == here,
    )
}

// ---------------------------------------------------------------------------
// The cards
// ---------------------------------------------------------------------------

/// How a module stands, in a few words, and whether that is well.
async fn stands(state: &AppState, href: &str) -> Result<Option<(bool, String)>> {
    let many = |n: i64, one: &str, more: &str| format!("{} {}", view::number(n), if n == 1 { one } else { more });
    Ok(Some(match href {
        "/owner/resources" => {
            let open = pro_db::alerts::open(&state.db).await?.iter().filter(|a| !a.hidden).count() as i64;
            if open > 0 {
                (false, many(open, "thing needs a look", "things need a look"))
            } else {
                (true, many(state.supervisor.running_count() as i64, "site running", "sites running"))
            }
        }
        "/owner/backups" => match crate::offsite::trouble(state).await? {
            _ if state.live().offsite().is_none() => (false, "Only on this server".into()),
            Some(_) => (false, "Copies are failing".into()),
            None => (true, "Copied away".into()),
        },
        "/owner/updates" => match (pro_db::versions::active(&state.db).await?, pro_db::versions::current(&state.db, pro_db::versions::CMS).await?) {
            (Some(r), _) if r.state == "paused" => (false, "An update has stopped".into()),
            (Some(_), _) => (true, "Updating the sites".into()),
            (_, Some(v)) => (true, format!("Vuuut {}", v.label())),
            _ => return Ok(None),
        },
        "/owner/activity" => {
            let failed = pro_db::jobs::count_by_status(&state.db).await?.iter().find(|(s, _)| s == "failed").map_or(0, |(_, n)| *n);
            if failed > 0 { (false, many(failed, "job failed", "jobs failed")) } else { (true, "Nothing failed".into()) }
        }
        "/owner/domains" => {
            let all = pro_db::domains::count_by_status(&state.db).await?;
            let n = |want: &str| all.iter().filter(|(s, _)| s == want).map(|(_, n)| n).sum::<i64>();
            let waiting = n("pending") + n("failed") + n("verified");
            if waiting > 0 { (false, format!("{} waiting for DNS", view::number(waiting))) } else { (true, many(n("active"), "address works", "addresses work")) }
        }
        "/owner/certificates" => {
            if !state.config.ssl.enabled {
                (false, "HTTPS is off here".into())
            } else {
                match crate::certificates::without(state).await?.len() as i64 {
                    0 => (true, "All addresses have one".into()),
                    n => (false, many(n, "address without", "addresses without")),
                }
            }
        }
        "/owner/analytics" => return crate::analytics::standing(state).await,
        "/owner/themes" => (true, many(crate::own::themes(state).await.len() as i64, "theme", "themes")),
        "/owner/plans" => (true, format!("{} on sale", state.live().purchasable_plans().len())),
        "/owner/notices" => {
            let now = pro_core::now_iso();
            match pro_db::notices::all(&state.db).await?.iter().filter(|n| n.starts_at <= now && n.ends_at.as_deref().is_none_or(|e| e > now.as_str())).count() as i64 {
                0 => (false, "None shown".into()),
                n => (true, many(n, "shown now", "shown now")),
            }
        }
        "/owner/status" => match pro_db::notices::incidents(&state.db, 1).await?.iter().filter(|i| i.is_open()).count() as i64 {
            0 => (true, "Everything works".into()),
            n => (false, many(n, "open entry", "open entries")),
        },
        "/owner/staff" => (true, many(pro_db::staff::list(&state.db).await?.iter().filter(|s| s.is_active()).count() as i64, "person", "people")),
        "/owner/api" => match pro_db::api::keys(&state.db, None).await?.len() as i64 {
            0 => (false, "No keys".into()),
            n => (true, many(n, "key", "keys")),
        },
        _ => return Ok(None),
    }))
}

/// The search field of the cards and of Settings.
pub fn finder(action: &str, asked: &str, hint: &str) -> String {
    format!(
        r#"<form class="tool-finder" method="get" action="{}" role="search"><span class="tool-finder-ic">{}</span><input type="search" name="q" value="{}" placeholder="{h}" aria-label="{h}" autocomplete="off" spellcheck="false">{}</form>"#,
        attr(action),
        view::svg("search"),
        attr(asked),
        if asked.is_empty() { String::new() } else { format!(r#"<a class="btn text small" href="{}">Clear search</a>"#, attr(action)) },
        h = attr(hint),
    )
}

/// `GET /owner/modules`.
pub async fn page(State(state): State<AppState>, headers: HeaderMap, Query(query): Query<HashMap<String, String>>) -> Response {
    let chrome = state.chrome(&headers);
    reply::or_page_or_signin("/owner/signin", &chrome, async {
        let member = auth::staff(&state, &headers).await?;
        let asked = query.get("q").map(|q| q.trim()).unwrap_or("");
        let words = crate::search::words(asked);
        let show = query.get("show").map(String::as_str).filter(|s| GROUPS.iter().any(|(k, _)| k == s)).unwrap_or("all");
        let mine: Vec<&Card> = CARDS
            .iter()
            .filter(|c| open_to(&member, c.href, c.role))
            .filter(|c| {
                let text = format!("{} {} {}", c.title, c.about, c.also).to_lowercase();
                words.iter().all(|w| text.contains(w))
            })
            .collect();
        let mut tabs = vec![("/owner/modules".to_string(), "All modules".to_string(), Some(mine.len() as i64), show == "all")];
        for (key, name) in GROUPS {
            let n = mine.iter().filter(|c| c.group == key).count() as i64;
            if n > 0 {
                tabs.push((format!("/owner/modules?show={key}"), name.to_string(), Some(n), show == key));
            }
        }
        let mut cards = String::new();
        for c in mine.iter().filter(|c| show == "all" || c.group == show) {
            // A figure that cannot be read does not take the screen away.
            let line = stands(&state, c.href).await.unwrap_or_else(|e| {
                tracing::warn!("no figure for {}: {e}", c.title);
                None
            });
            cards.push_str(&format!(
                r#"<a class="tool-card" href="{}"><div class="tool-top"><span class="ic tint-{}">{}</span><h2>{}</h2></div><div class="tool-text"><p>{}</p></div>{}</a>"#,
                c.href, c.tint, view::svg(c.icon), c.title, c.about,
                line.map(|(well, text)| format!(r#"<span class="tool-state{}"><i></i>{}</span>"#, if well { " on" } else { "" }, esc(&text))).unwrap_or_default(),
            ));
        }
        let body = format!(
            "{}{}{}{}",
            view::page_head("Modules", "Everything else that runs this platform: the server, the sites, the customers and the people behind it.", ""),
            finder("/owner/modules", asked, "Search the modules"),
            if asked.is_empty() { view::seg_bar(&tabs) } else { String::new() },
            if cards.is_empty() {
                view::empty("No module matches", "The search under the logo also looks through sites, people, domains and settings.", None)
            } else {
                format!(r#"<div class="tool-grid">{cards}</div>"#)
            },
        );
        Ok(console::shell(&state, chrome.theme, "Modules", Tab::Modules, &member, None, &body))
    }.await)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_screen_is_in_its_module() {
        let at = |p: &str| of(p).map(|(m, n)| (m.title, m.screens[n].0));
        assert_eq!(at("/owner/plans/creator"), Some(("Plans", "Plans")));
        assert_eq!(at("/owner/plans/coupons"), Some(("Plans", "Coupons")));
        assert_eq!(at("/owner/notices/emails/welcome"), Some(("Notices", "Automatic emails")));
        assert_eq!(at("/owner/domains/abc"), Some(("Domains", "Domains")));
        assert_eq!(at("/owner/api/hooks/1"), Some(("API", "Keys")));
        assert_eq!(at("/owner/settings/ssl"), None);
        assert_eq!(at("/owner/revenue"), None);
        assert_eq!(at("/owner/sites/1/domains"), None);
        assert_eq!(at("/owner/statusx"), None);
    }

    #[test]
    fn a_card_leads_to_a_screen_that_has_a_bar() {
        for c in CARDS {
            assert!(of(c.href).is_some(), "{}", c.title);
            assert!(GROUPS.iter().any(|(k, _)| *k == c.group));
        }
    }
}
