//! The search under the logo, in both dashboards.
//!
//! One field for everything somebody could want to open: a screen, a setting,
//! a site, a person, a domain. Every word has to match, and a word may name
//! the part of a site as well: “halogen logs” goes straight to that log.
//!
//! Only names are searched, never saved values: a key or a password is not
//! found by typing the beginning of it.
use axum::extract::{Query, State};
use axum::http::HeaderMap;
use axum::response::Response;
use pro_core::{StaffRole, Tenant, TenantStatus};
use std::collections::HashMap;

use crate::auth;
use crate::console::{self, Tab};
use crate::owner_site::Part;
use crate::reply;
use crate::state::AppState;
use crate::view::{self, attr, esc};

/// Shown of each kind. The kind's own list has the rest.
const EACH: usize = 8;

pub struct Hit {
    pub path: String,
    pub title: String,
    pub detail: String,
    pub icon: &'static str,
    pub tint: &'static str,
}

/// `(path, title, what else it is called, icon, tint)`.
type Screen = (&'static str, &'static str, &'static str, &'static str, &'static str);

const OWNER: &[(Screen, StaffRole)] = &[
    (("/owner/dashboard", "Overview", "home start dashboard figures trouble", "chart", "blue"), StaffRole::Support),
    (("/owner/resources", "Resources", "server processor cpu memory ram disk space traffic usage alerts", "speed", "teal"), StaffRole::Support),
    (("/owner/mine", "My sites", "own websites demos test sites", "rocket", "pink"), StaffRole::Support),
    (("/owner/mine/new", "New site of your own", "create install vuuut add website demo import ghost wordpress substack", "add", "green"), StaffRole::Admin),
    (("/owner/mine/upload", "Upload a Vuuut backup", "import restore move site zip", "upload", "green"), StaffRole::Admin),
    (("/owner/sites", "Customer sites", "hosted websites tenants", "sites", "green"), StaffRole::Support),
    (("/owner/customers", "Customers", "subscribers people accounts members users", "people", "purple"), StaffRole::Support),
    (("/owner/customers.csv", "Download the customers", "export customers csv list", "download", "purple"), StaffRole::Support),
    (("/owner/domains", "Domains", "addresses dns connect www without redirect", "globe", "blue"), StaffRole::Support),
    (("/owner/analytics", "Analytics", "vuuut click visitors traffic statistics page views", "chart", "purple"), StaffRole::Support),
    (("/owner/certificates", "Certificates", "ssl https tls premium upload install lets encrypt", "lock", "teal"), StaffRole::Support),
    (("/owner/themes", "Themes", "library demos designs", "palette", "amber"), StaffRole::Support),
    (("/owner/backups", "Backups", "cloudflare r2 s3 storage bucket copies restore disaster recovery sheet", "archive", "green"), StaffRole::Support),
    (("/owner/revenue", "Revenue", "money income mrr monthly paid payments refunds trials churn", "billing", "green"), StaffRole::Support),
    (("/owner/plans", "Plans", "prices limits product ids email allowance backups memory processor apps themes traffic", "billing", "green"), StaffRole::Support),
    (("/owner/plans/extras", "Extras", "more storage emails traffic domains additional site add-ons", "add", "green"), StaffRole::Support),
    (("/owner/plans/coupons", "Coupons", "discount codes percent off promotion", "billing", "purple"), StaffRole::Support),
    (("/owner/plans/webhooks", "Payment messages", "webhooks endpoint stripe paddle polar gumroad", "billing", "slate"), StaffRole::Support),
    (("/owner/settings", "Settings", "configuration options", "settings", "pink"), StaffRole::Support),
    (("/owner/staff", "Staff", "team roles operators logins", "shield", "amber"), StaffRole::Support),
    (("/owner/activity", "Activity", "history audit log jobs failed webhooks events", "history", "slate"), StaffRole::Support),
    (("/owner/updates", "Updates", "version build release rollout upgrade vuuut platform", "upload", "blue"), StaffRole::Owner),
    (("/owner/support", "Support", "help requests tickets questions customers answer", "help", "teal"), StaffRole::Support),
    (("/owner/notices", "Notices", "announcement tell customers banner email news message", "bell", "amber"), StaffRole::Support),
    (("/owner/status", "Status page", "incident outage maintenance down public", "bell", "amber"), StaffRole::Support),
    (("/owner/notices/emails", "Automatic emails", "welcome trial renewal receipt first steps backup late", "mail", "blue"), StaffRole::Support),
    (("/owner/modules", "Modules", "everything tools all screens", "grid", "blue"), StaffRole::Support),
    (("/owner/api/webhooks", "Webhooks", "events tell server", "code", "slate"), StaffRole::Owner),
    (("/owner/api", "API", "keys tokens webhooks command line terminal curl", "code", "slate"), StaffRole::Owner),
    (("/owner/account", "Account", "your password profile two-step passkey authenticator", "person", "purple"), StaffRole::Support),
];

const CUSTOMER: &[Screen] = &[
    ("/dashboard", "Dashboard", "home start overview", "grid", "blue"),
    ("/dashboard/sites", "Sites", "websites", "sites", "blue"),
    ("/dashboard/new", "New site", "create add website", "add", "green"),
    ("/dashboard/new?start=bring", "Bring a site from somewhere else", "import move ghost wordpress substack feed", "upload", "green"),
    ("/dashboard/domains", "Domains", "address dns connect www without redirect", "globe", "amber"),
    ("/dashboard/dns-providers", "DNS hosts", "cloudflare hostinger token connect records", "dns", "amber"),
    ("/dashboard/usage", "Usage", "storage members emails traffic limits", "chart", "teal"),
    ("/dashboard/billing", "Billing", "plan payment invoice subscription card cancel upgrade", "billing", "green"),
    ("/dashboard/team", "Team", "people invite roles developer viewer members", "people", "pink"),
    ("/dashboard/support", "Support", "help contact question request answers", "help", "teal"),
    ("/dashboard/support/new", "Write to us", "contact support question problem", "mail", "teal"),
    ("/dashboard/api/webhooks", "Webhooks", "events tell server", "code", "slate"),
    ("/dashboard/api", "API", "keys tokens webhooks command line terminal curl", "code", "slate"),
    ("/dashboard/accounts", "Switch account", "other accounts team working in", "swap", "slate"),
    ("/dashboard/account/two-step", "Two-step sign-in", "authenticator app code passkey security", "shield", "green"),
    ("/dashboard/account/export", "Download your data", "export gdpr", "download", "blue"),
    ("/dashboard/account", "Account", "password email name profile sessions sign out passkey delete two-step", "person", "purple"),
];

/// What else the parts of a site's page are called.
fn also(part: Part) -> &'static str {
    match part {
        Part::Overview => "health uptime",
        Part::Resources => "storage memory processor traffic",
        Part::Domains => "address dns ssl https certificate",
        Part::Backups => "restore export download",
        Part::Staging => "copy test",
        Part::Themes => "design",
        Part::Logs => "visitors errors",
        Part::Schedule => "planned upcoming",
        Part::Email => "newsletter mail",
        Part::Security => "maintenance password redirect redirects block blocked",
        Part::Database => "tables",
        Part::Settings => "delete restart plan",
        Part::Activity => "history",
    }
}

pub fn words(text: &str) -> Vec<String> {
    text.split_whitespace().map(str::to_lowercase).take(8).collect()
}

fn all_in(words: &[String], text: &str) -> bool {
    let text = text.to_lowercase();
    words.iter().all(|w| text.contains(w))
}

/// Which parts of a site's page the words ask for, when the rest of them name
/// the site. `None` when they do not name it.
fn parts_asked(words: &[String], site: &str, parts: &[Part]) -> Option<Vec<Part>> {
    let site = site.to_lowercase();
    let left: Vec<String> = words.iter().filter(|w| !site.contains(w.as_str())).cloned().collect();
    if left.len() == words.len() {
        return None;
    }
    if left.is_empty() {
        return Some(vec![Part::Overview]);
    }
    let found: Vec<Part> = parts.iter().copied().filter(|p| all_in(&left, &format!("{} {}", p.label(), also(*p)))).collect();
    (!found.is_empty()).then_some(found)
}

fn site_hits(words: &[String], sites: &[Tenant], base: &str, parts: &[Part]) -> Vec<Hit> {
    let mut out = Vec::new();
    for t in sites.iter().filter(|t| t.status != TenantStatus::Deleted && !t.is_staging()) {
        let Some(asked) = parts_asked(words, &format!("{} {} {} {}", t.name, t.slug, t.labels, t.theme), parts) else { continue };
        for part in asked {
            let plain = part == Part::Overview;
            out.push(Hit {
                path: if plain { format!("{base}/{}", t.id) } else { format!("{base}/{}/{}", t.id, part.key()) },
                title: if plain { t.name.clone() } else { format!("{}: {}", t.name, part.label()) },
                detail: format!("{}, {}", t.slug, t.status.label().to_lowercase()),
                icon: "sites",
                tint: "green",
            });
        }
    }
    out
}

fn group(words: &[String], title: &str, mut hits: Vec<Hit>, more: Option<String>) -> String {
    if hits.is_empty() {
        return String::new();
    }
    // Named so before merely called so.
    hits.sort_by_key(|h| {
        let title = h.title.to_lowercase();
        words.first().map_or(1, |w| if title.starts_with(w.as_str()) { 0 } else { 1 + u8::from(!title.contains(w.as_str())) })
    });
    let rest = hits.len().saturating_sub(EACH);
    let rows: String = hits.iter().take(EACH).map(|h| console::settings_link(&h.path, &h.title, &h.detail, h.icon, h.tint)).collect();
    let more = match more.filter(|_| rest > 0) {
        Some(href) => format!(r#"<p class="hint"><a href="{}">See all of them</a></p>"#, attr(&href)),
        None => String::new(),
    };
    format!(r#"{}<div class="card rows settings-directory">{rows}</div>{more}"#, view::section(title))
}

fn page_of(action: &str, asked: &str, found: &str, everything: &str, hint: &str) -> String {
    let body = if asked.is_empty() {
        everything.to_string()
    } else if found.is_empty() {
        view::empty("Nothing found", "Try fewer or shorter words. Every word has to match.", None)
    } else {
        found.to_string()
    };
    format!(
        "{}{}{body}",
        view::page_head("Search", &if asked.is_empty() { esc(hint) } else { format!("For “{}”", esc(asked)) }, ""),
        view::search_form(action, asked, "Search"),
    )
}

/// `GET /owner/search`.
pub async fn owner(State(state): State<AppState>, headers: HeaderMap, Query(query): Query<HashMap<String, String>>) -> Response {
    let chrome = state.chrome(&headers);
    reply::or_page_or_signin("/owner/signin", &chrome, async {
        let member = auth::staff(&state, &headers).await?;
        let asked = query.get("q").map(|q| q.trim()).unwrap_or("").chars().take(120).collect::<String>();
        let words = words(&asked);
        let screens = |filter: bool| -> Vec<Hit> {
            OWNER
                .iter()
                .filter(|(_, role)| member.can(*role))
                .filter(|((path, _, _, _, _), _)| pro_core::Area::of(path).is_none_or(|a| member.sees(a)))
                .filter(|((_, title, also, _, _), _)| !filter || all_in(&words, &format!("{title} {also}")))
                .map(|((path, title, _, icon, tint), _)| Hit { path: path.to_string(), title: title.to_string(), detail: String::new(), icon, tint })
                .collect()
        };
        let mut found = String::new();
        if !words.is_empty() {
            // The database narrows it down by any of the words, and all of
            // them are looked at here: one may be the name of a tab.
            let (mut sites, mut people, mut domains) = (Vec::new(), Vec::new(), Vec::new());
            for w in &words {
                for t in pro_db::tenants::find(&state.db, pro_db::tenants::Filter { search: Some(w), ..Default::default() }, 200, 0).await? {
                    if !sites.iter().any(|s: &Tenant| s.id == t.id) {
                        sites.push(t);
                    }
                }
                for a in pro_db::accounts::list(&state.db, Some(w), 200, 0).await? {
                    if !people.iter().any(|p: &pro_core::Account| p.id == a.id) {
                        people.push(a);
                    }
                }
                for d in pro_db::domains::list_all(&state.db, None, None, Some(w), 200, 0).await? {
                    if !domains.iter().any(|x: &pro_db::domains::DomainListing| x.domain.id == d.domain.id) {
                        domains.push(d);
                    }
                }
            }
            // Nothing out of a part that is closed for them.
            if !member.sees(pro_core::Area::Sites) {
                sites.clear();
            }
            if !member.sees(pro_core::Area::People) {
                people.clear();
            }
            if !member.sees(pro_core::Area::Domains) {
                domains.clear();
            }
            let one_word = view::urlencode(words.iter().max_by_key(|w| w.len()).map(String::as_str).unwrap_or(""));
            let parts = crate::owner_site::parts(&member);
            let (own, theirs): (Vec<Tenant>, Vec<Tenant>) = sites.into_iter().partition(|t| t.is_own());
            found.push_str(&group(&words, "Your own sites", site_hits(&words, &own, "/owner/sites", &parts), Some(format!("/owner/mine?q={one_word}"))));
            found.push_str(&group(&words, "Customer sites", site_hits(&words, &theirs, "/owner/sites", &parts), Some(format!("/owner/sites?q={one_word}"))));
            let people = people
                .into_iter()
                .filter_map(|a| {
                    let named = format!("{} {}", a.name, a.email).to_lowercase();
                    let left: Vec<String> = words.iter().filter(|w| !named.contains(w.as_str())).cloned().collect();
                    let tab = match left.is_empty() {
                        true => ("", ""),
                        false if left.len() == words.len() => return None,
                        false => *[("/usage", "Usage"), ("/payments", "Payments"), ("/history", "History"), ("/manage", "Manage")].iter().find(|(_, l)| all_in(&left, l))?,
                    };
                    Some(Hit {
                        path: format!("/owner/customers/{}{}", a.id, tab.0),
                        title: if tab.1.is_empty() { a.name.clone() } else { format!("{}: {}", a.name, tab.1) },
                        detail: a.email.clone(),
                        icon: "person",
                        tint: "purple",
                    })
                })
                .collect();
            found.push_str(&group(&words, "Customers", people, Some(format!("/owner/customers?q={one_word}"))));
            let domains = domains
                .into_iter()
                .filter(|d| all_in(&words, &d.domain.domain))
                .map(|d| Hit { path: format!("/owner/domains/{}", d.domain.id), title: d.domain.domain.clone(), detail: format!("{}, {}", d.tenant_name, d.domain.status.label().to_lowercase()), icon: "globe", tint: "blue" })
                .collect();
            found.push_str(&group(&words, "Domains", domains, Some(format!("/owner/domains?q={one_word}"))));
            found.push_str(&group(&words, "Screens", screens(true), None));
            found.push_str(&group(&words, "Settings", if member.sees(pro_core::Area::Settings) { console::settings_hits(&words) } else { Vec::new() }, Some(format!("/owner/settings?q={}", view::urlencode(&asked)))));
            let themes = crate::own::themes(&state)
                .await
                .into_iter()
                .filter(|t| member.sees(pro_core::Area::Sites) && all_in(&words, &format!("{} {} {} theme", t.name, t.slug, t.kind)))
                .map(|t| Hit { path: format!("/owner/mine/new?theme={}", view::urlencode(&t.slug)), title: t.name.clone(), detail: format!("{} theme, for a new site", t.kind), icon: "palette", tint: "amber" })
                .collect();
            found.push_str(&group(&words, "Themes", themes, Some("/owner/themes".into())));
            if member.can(StaffRole::Admin) {
                let staff = pro_db::staff::list(&state.db)
                    .await?
                    .into_iter()
                    .filter(|s| all_in(&words, &format!("{} {}", s.name, s.email)))
                    .map(|s| Hit { path: "/owner/staff".into(), title: s.name.clone(), detail: format!("{}, {}", s.email, s.role.label()), icon: "shield", tint: "amber" })
                    .collect();
                found.push_str(&group(&words, "Staff", staff, None));
            }
        }
        let body = page_of("/owner/search", &asked, &found, &group_all("Every screen", screens(false)), "Sites, customers, domains, screens and settings. Add the name of a tab to go straight to it, such as “halogen logs”.");
        Ok(console::shell(&state, chrome.theme, "Search", Tab::Search, &member, None, &body))
    }.await)
}

fn group_all(title: &str, hits: Vec<Hit>) -> String {
    let rows: String = hits.iter().map(|h| console::settings_link(&h.path, &h.title, &h.detail, h.icon, h.tint)).collect();
    format!(r#"{}<div class="card rows settings-directory">{rows}</div>"#, view::section(title))
}

/// `GET /dashboard/search`: the same for a subscriber, over what is theirs.
pub async fn customer(State(state): State<AppState>, headers: HeaderMap, Query(query): Query<HashMap<String, String>>) -> Response {
    let chrome = state.chrome(&headers);
    reply::or_page_or_signin("/dashboard/signin", &chrome, async {
        let account = auth::account(&state, &headers, pro_core::Need::Look).await?;
        let asked = query.get("q").map(|q| q.trim()).unwrap_or("").chars().take(120).collect::<String>();
        let words = words(&asked);
        let screens = |filter: bool| -> Vec<Hit> {
            CUSTOMER
                .iter()
                .filter(|(path, _, _, _, _)| account.may(match *path {
                    "/dashboard/new" | "/dashboard/new?start=bring" | "/dashboard/team" | "/dashboard/api" | "/dashboard/api/webhooks" => pro_core::Need::Own,
                    "/dashboard/billing" => pro_core::Need::Money,
                    "/dashboard/dns-providers" => pro_core::Need::Work,
                    _ => pro_core::Need::Look,
                }))
                .filter(|(_, title, also, _, _)| !filter || all_in(&words, &format!("{title} {also}")))
                .map(|(path, title, _, icon, tint)| Hit { path: path.to_string(), title: title.to_string(), detail: String::new(), icon, tint })
                .collect()
        };
        let mut found = String::new();
        if !words.is_empty() {
            let sites = account.sites(&state).await?;
            let mut hits = site_hits(&words, &sites, "/dashboard/sites", &crate::dashboard::PARTS);
            // With one site there is no need to name it.
            if let ([only], true) = (&sites[..], hits.is_empty()) {
                hits = crate::dashboard::PARTS
                    .iter()
                    .filter(|p| **p != Part::Overview && all_in(&words, &format!("{} {}", p.label(), also(**p))))
                    .map(|p| Hit { path: format!("/dashboard/sites/{}/{}", only.id, p.key()), title: format!("{}: {}", only.name, p.label()), detail: String::new(), icon: "sites", tint: "green" })
                    .collect();
            }
            found.push_str(&group(&words, "Sites", hits, None));
            let domains = pro_db::domains::list_for_account(&state.db, &account.id)
                .await?
                .into_iter()
                .filter(|d| account.sees(&d.domain.tenant_id) && all_in(&words, &d.domain.domain))
                .map(|d| Hit { path: format!("/dashboard/domains/{}", d.domain.id), title: d.domain.domain.clone(), detail: d.tenant_name.clone(), icon: "globe", tint: "amber" })
                .collect();
            found.push_str(&group(&words, "Domains", domains, Some("/dashboard/domains".into())));
            found.push_str(&group(&words, "Screens", screens(true), None));
        }
        let body = page_of("/dashboard/search", &asked, &found, &group_all("Every screen", screens(false)), "Your sites, domains and every screen here.");
        Ok(crate::dashboard::shell(&state, chrome.theme, "Search", crate::dashboard::Tab::Search, &account, None, &body))
    }.await)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_word_can_name_the_part_of_a_site() {
        let parts = [Part::Overview, Part::Logs, Part::Backups, Part::Security];
        let asked = |text: &str| parts_asked(&words(text), "Halogen Eyewear halogen", &parts).map(|p| p.iter().map(|p| p.label()).collect::<Vec<_>>());
        assert_eq!(asked("halogen"), Some(vec!["Overview"]));
        assert_eq!(asked("HALO logs"), Some(vec!["Logs"]));
        assert_eq!(asked("restore halogen"), Some(vec!["Backups"]));
        assert_eq!(asked("logs"), None, "that names no site");
        assert_eq!(asked("halogen unicorn"), None, "every word has to mean something");
    }
}
