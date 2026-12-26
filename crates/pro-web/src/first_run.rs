//! Making a site, a step at a time: what it is for, how it looks, what is in
//! it, and its address. And what to do once it is there.
//!
//! Each step is a page of its own and carries what was chosen in its address,
//! so going back works, and nothing is kept anywhere until the site is made.
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::response::Response;
use pro_core::{Need, Plan, Result, Tenant, TenantStatus};
use pro_db::theme_rights::{self, ThemeRight};
use pro_provision::build::Setup;
use pro_provision::library::Theme;
use std::collections::HashMap;

use crate::auth::{self, Acting};
use crate::reply;
use crate::state::AppState;
use crate::view::{self, attr, esc};

pub struct Purpose {
    pub key: &'static str,
    title: &'static str,
    about: &'static str,
    icon: &'static str,
    tint: &'static str,
    /// Words in what a theme is called to be for.
    words: &'static [&'static str],
    /// The first thing to do in the admin.
    first: (&'static str, &'static str),
}

/// In the order a theme is sorted by: the first whose word fits.
pub const PURPOSES: [Purpose; 8] = [
    Purpose { key: "store", title: "Online store", about: "Products, a cart and checkout", icon: "billing", tint: "green", words: &["store"], first: ("Add your first product", "In your admin, open Apps, then E-commerce. Connect Stripe there too, to be paid.") },
    Purpose { key: "docs", title: "Docs or help center", about: "Guides and answers for your customers", icon: "info", tint: "blue", words: &["documentation", "help center"], first: ("Write your first guide", "In your admin, open Apps, then Docs and Updates.") },
    Purpose { key: "courses", title: "Courses or a school", about: "Lessons, quizzes, classes and notices", icon: "chart", tint: "teal", words: &["courses", "university", "school"], first: ("Make your first course", "In your admin, open Apps, then Courses. Schools have an app of their own there.") },
    Purpose { key: "podcast", title: "Podcast", about: "Episodes, a player and a feed", icon: "bell", tint: "amber", words: &["podcast"], first: ("Publish your first episode", "In your admin, open Apps, then Podcast.") },
    Purpose { key: "community", title: "Community", about: "Forums, members, jobs or a directory", icon: "people", tint: "purple", words: &["forum", "social", "job board", "directory"], first: ("Open your first board", "In your admin, open Apps, then the one you want to start with.") },
    Purpose { key: "portfolio", title: "Portfolio or agency", about: "Your work, and a way to hire you", icon: "palette", tint: "pink", words: &["portfolio", "agency", "photography"], first: ("Add your first project", "In your admin, open Apps, then Portfolio.") },
    Purpose { key: "blog", title: "Blog, magazine or newsletter", about: "Posts, by email too, and paid members", icon: "mail", tint: "red", words: &["blog", "newsletter", "publication", "magazine", "newspaper", "news", "recipes"], first: ("Write your first post", "In your admin, choose New post. Nobody sees it until you publish.") },
    // Everything a trade or an office needs is in none of the others.
    Purpose { key: "business", title: "Business or service", about: "What you do, prices and bookings", icon: "sites", tint: "slate", words: &[], first: ("Say what you do", "In your admin, open Pages and change the home page. Bookings are under Apps.") },
];

pub fn purpose(key: &str) -> Option<&'static Purpose> {
    PURPOSES.iter().find(|p| p.key == key)
}

/// What a theme is for.
fn meant_for(theme: &Theme) -> &'static str {
    let kind = theme.kind.to_lowercase();
    PURPOSES.iter().find(|p| p.words.iter().any(|w| kind.contains(w))).map_or("business", |p| p.key)
}

/// Whether a site on this plan may start with this theme.
pub fn may_start_with(theme: &Theme, plan: &Plan, has: &[ThemeRight]) -> bool {
    let on_offer = theme.price.is_some() && (plan.theme_allowlist.is_empty() || plan.theme_allowlist.contains(&theme.slug));
    on_offer && (theme.is_free() || plan.paid_themes != 0 || has.iter().any(|r| r.theme == theme.slug && r.tenant_id.is_none()))
}

/// The address of a step, with everything chosen so far.
fn at(query: &HashMap<String, String>, changes: &[(&str, &str)]) -> String {
    let mut out = form_urlencoded::Serializer::new(String::new());
    for key in ["for", "start", "theme", "plan", "coupon"] {
        let value = changes.iter().find(|(k, _)| *k == key).map(|(_, v)| v.to_string()).or_else(|| query.get(key).cloned()).unwrap_or_default();
        if !value.is_empty() {
            out.append_pair(key, &value);
        }
    }
    let q = out.finish();
    if q.is_empty() { "/dashboard/new".into() } else { format!("/dashboard/new?{q}") }
}

/// Where somebody is on the way.
fn trail(query: &HashMap<String, String>, now: usize) -> String {
    let steps = [("What it is for", at(&HashMap::new(), &[("plan", query.get("plan").map_or("", String::as_str))])), ("Its design", at(query, &[("start", ""), ("theme", "")])), ("Its name", String::new())];
    let items: String = steps
        .iter()
        .enumerate()
        .map(|(n, (label, href))| {
            let inside = format!("<i>{}</i>{label}", if n < now { view::svg("check") } else { (n + 1).to_string() });
            if n < now { format!(r#"<li class="done"><a href="{}">{inside}</a></li>"#, attr(href)) } else { format!(r#"<li{}>{inside}</li>"#, if n == now { r#" class="on" aria-current="step""# } else { "" }) }
        })
        .collect();
    format!(r#"<ol class="trail">{items}</ol>"#)
}

/// The step before the form, or `None` when it is the form's turn.
pub async fn step(state: &AppState, account: &Acting, query: &HashMap<String, String>) -> Result<Option<(&'static str, String)>> {
    let get = |k: &str| query.get(k).map(String::as_str).unwrap_or("");
    if !get("start").is_empty() || !get("backup").is_empty() {
        return Ok(None);
    }
    let Some(p) = purpose(get("for")) else {
        let cards: String = PURPOSES
            .iter()
            // The two most asked for first; the order above is for sorting.
            .rev()
            .map(|p| format!(
                r#"<a class="tool-card" href="{}"><div class="tool-top"><span class="ic tint-{}">{}</span><h2>{}</h2></div><div class="tool-text"><p>{}</p></div></a>"#,
                attr(&at(query, &[("for", p.key)])), p.tint, view::svg(p.icon), esc(p.title), esc(p.about)))
            .collect();
        let row = |start: &str, icon: &str, tint: &str, title: &str, about: &str| crate::console::settings_link(&at(query, &[("start", start)]), title, about, icon, tint);
        return Ok(Some(("What is your site for?", format!(
            r#"{}{}<div class="tool-grid four">{cards}</div>{}<div class="card rows settings-directory">{}{}{}{}</div>"#,
            view::page_head("What is your site for?", "It decides which designs you see first. Every site can do all of it, and you can change your mind.", ""),
            trail(query, 0),
            view::section("Or start with something you have"),
            row("bring", "download", "blue", "A site from somewhere else", "Posts, pages, pictures and members from Ghost, WordPress, Substack or a feed"),
            row("upload", "upload", "green", "A Vuuut backup", "The file from another Vuuut site, wherever it runs"),
            row("copy", "sites", "purple", "A copy of a site you have here", "Everything it has, at a new address"),
            row("empty", "add", "slate", "Nothing yet", "An empty site with a plain design"),
        ))));
    };

    let live = state.live();
    let plans = live.purchasable_plans();
    let asked = live.plan(get("plan"));
    let has = theme_rights::for_account(&state.db, &account.account.id).await?;
    let demos: HashMap<String, String> = {
        let mut found = HashMap::new();
        let house = pro_db::accounts::house(&state.db).await?;
        for t in pro_db::tenants::list_for_account(&state.db, &house.id).await?.into_iter().filter(|t| t.is_demo() && t.status == TenantStatus::Active) {
            let url = state.config.public_origin(&crate::own::host_of(state, &t).await?);
            found.insert(t.theme, url);
        }
        found
    };
    let mut themes: Vec<Theme> = crate::own::themes(state).await.into_iter()
        .filter(|t| t.has_demo && plans.iter().any(|plan| may_start_with(t, plan, &has)))
        .filter(|t| meant_for(t) == p.key || t.is_free())
        .collect();
    // Made for it first, and what the plan they came with has before the rest.
    themes.sort_by_key(|t| (meant_for(t) != p.key, asked.as_ref().is_some_and(|plan| !may_start_with(t, plan, &has)), t.name.to_lowercase()));
    let cards: String = themes
        .iter()
        .map(|t| {
            let href = attr(&at(query, &[("start", "theme"), ("theme", &t.slug)]));
            let price = if t.is_free() { "Free".to_string() } else if has.iter().any(|r| r.theme == t.slug && r.tenant_id.is_none()) { "Yours".into() } else {
                let mut names: Vec<&str> = Vec::new();
                for plan in plans.iter().filter(|plan| may_start_with(t, plan, &has)) {
                    if !names.contains(&plan.name.as_str()) {
                        names.push(&plan.name);
                    }
                }
                format!("In {}", names.join(" and "))
            };
            format!(
                r#"<article class="theme-card"><a class="shot" href="{href}" tabindex="-1" aria-hidden="true">{shot}</a><div class="about"><b>{name}</b><span class="price">{price}</span><span class="kind">{kind}</span></div><div class="do"><a class="btn small" href="{href}">Use this design</a>{demo}</div></article>"#,
                shot = if t.screenshot(false).is_some() { format!(r#"<img src="/dashboard/themes/{}/shot" alt="" loading="lazy" width="320" height="200">"#, attr(&t.slug)) } else { String::new() },
                name = esc(&t.name),
                price = esc(&price),
                kind = esc(if meant_for(t) == p.key { &t.kind } else { "Works for any site" }),
                demo = demos.get(&t.slug).map(|u| format!(r#"<a class="btn text small" href="{}" target="_blank" rel="noopener">See it live</a>"#, attr(u))).unwrap_or_default(),
            )
        })
        .collect();
    Ok(Some(("Choose a design", format!(
        r#"{}{}{}<p class="hint">You can change it later: your content stays when the design changes.</p>"#,
        view::page_head("Choose a design", &esc(&format!("For: {}.", p.title.to_lowercase())), &format!(r#"<a class="btn text" href="{}">Without a design for now</a>"#, attr(&at(query, &[("start", "empty")])))),
        trail(query, 1),
        if cards.is_empty() { view::empty("No designs here yet", "Start without one. You can upload a theme of your own later.", Some(("Go on", &at(query, &[("start", "empty")])))) } else { format!(r#"<div class="theme-cards">{cards}</div>"#) },
    ))))
}

/// What the form says about the choices that led to it.
pub async fn chosen(state: &AppState, query: &HashMap<String, String>, start: &str) -> Result<String> {
    let p = purpose(query.get("for").map(String::as_str).unwrap_or(""));
    let mut out = String::new();
    if let Some(p) = p {
        out.push_str(&trail(query, 2));
        out.push_str(&format!(r#"<input type="hidden" name="for" value="{}" form="new-site">"#, p.key));
    } else {
        let label = crate::building::STARTS.iter().find(|(k, _, _)| *k == start).map_or("An empty site", |(_, t, _)| t);
        out.push_str(&format!(r#"<p class="crumb"><a href="/dashboard/new">Start differently</a> <span class="muted">{}</span></p>"#, esc(label)));
    }
    let _ = state;
    Ok(out)
}

/// The theme that was picked, in the form.
pub async fn picked(state: &AppState, query: &HashMap<String, String>) -> Option<(Theme, String)> {
    let slug = query.get("theme").filter(|s| !s.is_empty())?;
    let t = crate::own::themes(state).await.into_iter().find(|t| t.slug == *slug && t.price.is_some())?;
    let shot = if t.screenshot(false).is_some() { format!(r#"<img src="/dashboard/themes/{}/shot" alt="" width="320" height="200">"#, attr(&t.slug)) } else { String::new() };
    let html = format!(
        r#"<input type="hidden" name="theme" value="{}"><div class="picked"><span class="shot">{shot}</span><div><p class="card-title">{}</p><p class="hint">{}. <a href="{}">Choose another</a></p></div></div>
<div class="rows settings">{}</div>"#,
        attr(&t.slug), esc(&t.name), esc(&t.kind), attr(&at(query, &[("start", ""), ("theme", "")])),
        crate::own::switch_row("sample", "Fill it with sample content", "It looks like the picture then, and you replace what you do not need. Off gives you the design with an empty site.", true),
    );
    Some((t, html))
}

// ---------------------------------------------------------------------------
// Once it is there
// ---------------------------------------------------------------------------

/// For how long the first steps are on a site's page.
const DAYS: i64 = 30;

/// What to do on a new site, until it is done or put away.
pub async fn first_steps(state: &AppState, account: &Acting, t: &Tenant) -> Result<String> {
    let young = pro_core::parse_iso(&t.created_at).is_some_and(|at| chrono::Utc::now() - at < chrono::Duration::days(DAYS));
    if !young || t.status != TenantStatus::Active || !account.may(Need::Work) || pro_db::notices::was_told(&state.db, &t.id, "steps-away").await? {
        return Ok(String::new());
    }
    let setup = Setup::of(t);
    let (title, how) = purpose(&setup.purpose).map_or(PURPOSES[6].first, |p| p.first);
    let base = format!("/dashboard/sites/{}", t.id);
    let admin = format!(r#"<a class="btn outlined small" href="{base}/open" target="_blank" rel="noopener">Open admin</a>"#);
    let own_domain = pro_db::domains::count_custom(&state.db, &t.id).await? > 0;
    let can_have = state.live().plan_for(t).is_some_and(|p| p.max_custom_domains > 0);
    let line = |done: bool, icon: &str, tint: &str, title: &str, detail: &str, button: String| {
        view::row(if done { "check" } else { icon }, if done { "green" } else { tint }, title, &esc(detail), if done { "" } else { &button })
    };
    let mut rows = String::new();
    rows.push_str(&line(false, "palette", "pink", "Make it yours", "In your admin, open Settings, then Design: your logo, your colors and the menu.", admin.clone()));
    rows.push_str(&line(false, "add", "blue", title, how, admin));
    if can_have || own_domain {
        rows.push_str(&line(own_domain, "globe", "teal", if own_domain { "Your own domain is added" } else { "Use your own domain" }, if own_domain { "It shows under Domains whether it works yet." } else { "We show you what to change where you bought it. The certificate comes by itself." }, format!(r#"<a class="btn outlined small" href="{base}/domains">Add a domain</a>"#)));
    }
    if account.may(Need::Own) {
        let team = !pro_db::team::of_account(&state.db, &account.account.id).await?.is_empty();
        rows.push_str(&line(team, "people", "purple", if team { "You are not alone here" } else { "Working with somebody?" }, if team { "See who is in your team under Team." } else { "Invite them, with only what they need." }, r#"<a class="btn outlined small" href="/dashboard/team">Invite</a>"#.into()));
    }
    Ok(format!(
        r#"<div class="section-row">{}{}</div>{}"#,
        view::section("First steps"),
        view::action_button(&format!("{base}/steps/away"), "Put this away", "text small", None),
        view::rows(&rows),
    ))
}

/// `POST /dashboard/sites/{id}/steps/away`.
pub async fn away(State(state): State<AppState>, headers: HeaderMap, Path(id): Path<String>) -> Response {
    let back = format!("/dashboard/sites/{id}");
    reply::or_redirect(&back, &state.chrome(&headers), async {
        auth::require_same_origin(&headers, &state.config.host())?;
        let account = auth::account(&state, &headers, Need::Work).await?;
        let t = auth::owned_tenant(&state, &account, &id).await?;
        pro_db::notices::first_time(&state.db, &t.id, "steps-away").await?;
        Ok(reply::redirect(&back))
    }.await)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn theme(kind: &str, price: i64) -> Theme {
        Theme { slug: "t".into(), name: "T".into(), kind: kind.into(), price: Some(price), version: String::new(), has_demo: true, dir: Default::default() }
    }

    #[test]
    fn a_theme_is_found_under_what_it_is_for() {
        for (kind, key) in [("Eyewear store", "store"), ("Law firm", "business"), ("Podcast network", "podcast"), ("Social network", "community"), ("SEO and marketing agency", "portfolio"),
            ("Live news", "blog"), ("City guide & directory", "community"), ("Coding courses", "courses"), ("Help center", "docs"), ("Wedding", "business")] {
            assert_eq!(meant_for(&theme(kind, 0)), key, "{kind}");
        }
    }

    #[test]
    fn a_paid_design_needs_a_plan_that_has_it() {
        let plans = pro_core::plans::default_plans();
        let with = |n: i64| { let mut p = plans[0].clone(); p.paid_themes = n; p };
        let bought = [ThemeRight { theme: "t".into(), ..Default::default() }];
        assert!(may_start_with(&theme("x", 0), &with(0), &[]));
        assert!(!may_start_with(&theme("x", 49), &with(0), &[]));
        assert!(may_start_with(&theme("x", 49), &with(0), &bought));
        assert!(may_start_with(&theme("x", 49), &with(1), &[]) && may_start_with(&theme("x", 49), &with(-1), &[]));
        let mut narrow = with(-1);
        narrow.theme_allowlist = vec!["other".into()];
        assert!(!may_start_with(&theme("x", 0), &narrow, &[]));
    }

    #[test]
    fn the_way_back_keeps_what_was_chosen() {
        let q = HashMap::from([("for".to_string(), "store".to_string()), ("plan".into(), "creator".into())]);
        assert_eq!(at(&q, &[("start", "theme"), ("theme", "halogen")]), "/dashboard/new?for=store&start=theme&theme=halogen&plan=creator");
        assert_eq!(at(&q, &[("for", "")]), "/dashboard/new?plan=creator");
        assert_eq!(at(&HashMap::new(), &[]), "/dashboard/new");
    }
}
