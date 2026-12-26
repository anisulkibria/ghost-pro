//! The pages anybody can read before they are a customer: home, what you get,
//! and what it costs.
//!
//! The words are in `landing/`. What can change is filled in here from what is
//! really on offer: the plans on sale, the themes in the library, whether
//! copies of the backups leave the server. A sentence that would not be true
//! of this platform is left out.
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::response::Response;
use pro_core::plans::{gigabytes, price_display, thousands};
use pro_core::{Effective, Plan, ProError};
use std::collections::HashMap;

use crate::auth;
use crate::reply;
use crate::state::AppState;
use crate::view::{attr, esc};

const FRAME: &str = include_str!("../landing/frame.html");
const HOME: &str = include_str!("../landing/home.html");
const FEATURES: &str = include_str!("../landing/features.html");
const PRICING: &str = include_str!("../landing/pricing.html");
const CSS: &str = include_str!("../landing/landing.css");
const JS: &str = include_str!("../landing/landing.js");
/// Pictures of the dashboard, taken from it.
const SHOTS: [(&str, &[u8]); 3] = [
    ("site", include_bytes!("../landing/shots/site.webp")),
    ("backups", include_bytes!("../landing/shots/backups.webp")),
    ("staging", include_bytes!("../landing/shots/staging.webp")),
];

pub async fn css() -> Response {
    reply::landing_asset(CSS, "text/css; charset=utf-8")
}

pub async fn js() -> Response {
    reply::landing_asset(JS, "text/javascript; charset=utf-8")
}

/// `GET /assets/shots/{name}`.
pub async fn shot(State(state): State<AppState>, headers: HeaderMap, Path(name): Path<String>) -> Response {
    match SHOTS.iter().find(|(n, _)| name.strip_suffix(".webp") == Some(n)) {
        Some((_, bytes)) => reply::picture(bytes.to_vec(), "image/webp"),
        None => reply::error_page(&state.chrome(&headers), &ProError::NotFound("No such picture.".into())),
    }
}

/// `GET /assets/designs/{slug}`: the picture of a theme that is on offer.
pub async fn design(State(state): State<AppState>, headers: HeaderMap, Path(slug): Path<String>) -> Response {
    let read = async {
        let theme = crate::own::themes(&state).await.into_iter().find(|t| t.slug == slug && t.price.is_some());
        let file = theme.and_then(|t| t.screenshot(false)).ok_or_else(|| ProError::NotFound("No picture.".into()))?;
        let kind = match file.extension().and_then(|e| e.to_str()) {
            Some("png") => "image/png",
            Some("jpg") => "image/jpeg",
            _ => "image/webp",
        };
        Ok::<_, ProError>(reply::picture(tokio::fs::read(&file).await?, kind))
    };
    read.await.unwrap_or_else(|e| reply::error_page(&state.chrome(&headers), &e))
}

fn frame(state: &AppState, headers: &HeaderMap, path: &str, title: &str, description: &str, main: &str) -> Response {
    let theme = auth::theme(headers);
    let nav: String = [("/features", "What you get"), ("/pricing", "Pricing"), ("https://vuuut.com/themes/", "Designs"), ("https://vuuut.com/helpdesk/", "Help")]
        .iter()
        .map(|(href, label)| format!(r#"<a href="{href}"{}>{label}</a>"#, if *href == path { r#" aria-current="page""# } else { "" }))
        .collect();
    let look: String = [("light", "Light"), ("dark", "Dark"), ("system", "Automatic")]
        .iter()
        .map(|(value, label)| format!(r#"<button name="theme" value="{value}" aria-pressed="{}">{label}</button>"#, theme.as_str() == *value))
        .collect();
    let look = format!(r#"<form class="px-look" method="post" action="/appearance" aria-label="Appearance"><input type="hidden" name="next" value="{path}">{look}</form>"#);
    let origin = state.config.canonical_url();
    // The page itself last: it holds what customers wrote, such as the names
    // of plans, and those must not be taken for a place to fill in.
    let html = FRAME
        .replace("{{theme}}", &format!("{} data-theme=\"{}\"", theme.html_class(), theme.as_str()))
        .replace("{{title}}", &esc(title))
        .replace("{{description}}", &attr(description))
        .replace("{{canonical}}", &attr(&format!("{origin}{path}")))
        .replace("{{origin}}", &attr(&origin))
        .replace("{{platform}}", &attr(&state.platform_name()))
        .replace("{{nav}}", &nav)
        .replace("{{look}}", &look)
        .replace("{{main}}", main);
    reply::landing(html)
}

// ---------------------------------------------------------------------------
// What is filled in
// ---------------------------------------------------------------------------

/// The plans anybody can see: those that can be bought, or the ones there will
/// be when nothing is charged yet.
fn on_show(live: &Effective) -> Vec<Plan> {
    let plans = live.purchasable_plans();
    if plans.is_empty() { live.plans().into_iter().filter(|p| !p.hidden).collect() } else { plans }
}

/// The names of plans, each once, in their order.
fn names(plans: &[Plan]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for p in plans {
        if !out.contains(&p.name) {
            out.push(p.name.clone());
        }
    }
    out
}

struct Priced<'a> {
    name: String,
    month: Option<&'a Plan>,
    year: Option<&'a Plan>,
}

impl<'a> Priced<'a> {
    fn all(plans: &'a [Plan]) -> Vec<Priced<'a>> {
        names(plans)
            .into_iter()
            .map(|name| {
                let of = |every: &str| plans.iter().find(|p| p.name == name && p.interval == every);
                Priced { month: of("month"), year: of("year"), name }
            })
            .collect()
    }
    /// The one shown under each side of the switch: sold only one way, it is
    /// the same under both.
    fn faces(&self) -> impl Iterator<Item = (&'static str, &'a Plan)> {
        [("p-month", self.month.or(self.year)), ("p-year", self.year.or(self.month))].into_iter().filter_map(|(c, p)| Some((c, p?)))
    }
}

/// A price per month, with the sign made small.
fn price(p: &Plan) -> String {
    let each = if p.interval == "year" { (p.price_cents + 6) / 12 } else { p.price_cents };
    let shown = price_display(each, &p.currency);
    match shown.chars().next().filter(|c| !c.is_ascii_digit()) {
        Some(sign) => format!(r#"<span class="cur">{sign}</span>{}"#, esc(&shown[sign.len_utf8()..])),
        None => esc(&shown),
    }
}

/// The cards, and the switch between paying by the month and by the year.
fn cards(live: &Effective, monthly_first: bool) -> String {
    let plans = on_show(live);
    let trials = !live.require_payment_up_front();
    let mut most = 0;
    let cards: String = Priced::all(&plans)
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let (mut faces, mut buttons) = (String::new(), String::new());
            for (class, plan) in p.faces() {
                let note = match (plan.interval == "year", p.month) {
                    (true, Some(m)) if m.price_cents * 12 > plan.price_cents => {
                        let kept = m.price_cents * 12 - plan.price_cents;
                        most = most.max(kept * 100 / (m.price_cents * 12));
                        format!("{} billed yearly, you keep {}", plan.price_display(), price_display(kept, &plan.currency))
                    }
                    (true, _) => format!("{} billed yearly", plan.price_display()),
                    _ => format!("{} a year, billed monthly", price_display(plan.price_cents * 12, &plan.currency)),
                };
                faces.push_str(&format!(r#"<p class="price {class}">{}<span class="per">/month</span></p><p class="price-note {class}">{}</p>"#, price(plan), esc(&note)));
                buttons.push_str(&format!(r#"<a class="lp-btn{} {class}" href="/signup?plan={}">Choose {}</a>"#, if i == 1 { "" } else { " lp-btn-tonal" }, attr(&plan.slug), esc(&p.name)));
            }
            let (by_month, by_year) = (p.month.or(p.year).map(|p| p.features()).unwrap_or_default(), p.year.or(p.month).map(|p| p.features()).unwrap_or_default());
            let mut items: String = by_month.iter().map(|f| format!("<li{}>{}</li>", if by_year.contains(f) { "" } else { r#" class="p-month""# }, esc(f))).collect();
            items.extend(by_year.iter().filter(|f| !by_month.contains(f)).map(|f| format!(r#"<li class="p-year">{}</li>"#, esc(f))));
            let first = p.month.or(p.year);
            let trial = first.filter(|p| trials && p.trial_days > 0).map_or("Cancel at any time".to_string(), |p| format!("{} days free, then you decide", p.trial_days));
            format!(
                r#"<article class="pro-plan {}"><header><h3>{}</h3><p class="plan-desc">{}</p></header>{faces}<ul class="feat">{items}</ul><p class="trial">{}</p>{buttons}</article>"#,
                if i == 1 { "feature" } else { "lp-glass" }, esc(&p.name), esc(first.map(|p| p.description.as_str()).unwrap_or("")), esc(&trial),
            )
        })
        .collect();
    let both = ["month", "year"].iter().all(|e| plans.iter().any(|p| p.interval == *e));
    let save = if most > 0 { format!(r#"<span class="save">Save up to {most}%</span>"#) } else { String::new() };
    format!(
        r#"<div class="pro-billing lp-rise"><input class="lp-sr" type="radio" name="billing" id="bill-monthly"{}><input class="lp-sr" type="radio" name="billing" id="bill-yearly"{}>{}<div class="pro-plans">{cards}</div></div>"#,
        if monthly_first { " checked" } else { "" },
        if monthly_first { "" } else { " checked" },
        if both { format!(r#"<div class="pro-seg lp-glass" role="group" aria-label="Billing period"><label for="bill-monthly">Monthly</label><label for="bill-yearly">Yearly{save}</label></div>"#) } else { String::new() },
    )
}

/// How often backups are made, over all plans.
fn backups(plans: &[Plan]) -> String {
    let (often, seldom) = (plans.iter().map(|p| p.backup_every()).min().unwrap_or(24), plans.iter().map(|p| p.backup_every()).max().unwrap_or(24));
    match (often, seldom) {
        (24, 24) => "Made every day.".into(),
        (a, 24) => format!("Made every day, or every {a} hours on the larger plans."),
        (a, b) if a == b => format!("Made every {a} hours."),
        (a, b) => format!("Made every {a} to {b} hours, depending on the plan."),
    }
}

fn qa(list: &[(&str, String)]) -> String {
    list.iter()
        .filter(|(_, a)| !a.is_empty())
        .enumerate()
        .map(|(n, (q, a))| format!(r#"<details class="lp-glass"{}><summary>{}<span aria-hidden="true"></span></summary><p>{a}</p></details>"#, if n == 0 { " open" } else { "" }, esc(q)))
        .collect()
}

/// How long a sleeping site takes to wake, as this platform has seen it.
async fn sleeping(state: &AppState) -> String {
    let minutes = state.live().idle_timeout_secs() / 60;
    if minutes == 0 {
        return "Not here: every site runs all the time.".into();
    }
    let woke = pro_db::metrics::wake_time(&state.db).await.unwrap_or(None);
    let took = match woke {
        Some(ms) => format!("On average that takes {:.1} seconds here.", (ms as f64 / 1000.0).max(0.1)),
        None => "That usually takes about a second.".into(),
    };
    format!("After {minutes} minutes without a visit your site is put to sleep, and the next visitor wakes it. {took}")
}

// ---------------------------------------------------------------------------
// The pages
// ---------------------------------------------------------------------------

/// The ones shown on the home page: different kinds, so that most people see
/// something like their own.
const BUILT: &str = "Most sites are ready in well under a minute.";
const EXAMPLES: [&str; 8] = ["halogen", "cloche", "coverline", "studiolo", "collegium", "whereas", "sidetone", "tandem"];

/// `GET /`.
pub async fn home(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let live = state.live();
    let plans = on_show(&live);
    let library: Vec<_> = crate::own::themes(&state).await.into_iter().filter(|t| t.price.is_some() && t.has_demo).collect();
    let least = plans.iter().min_by_key(|p| p.per_month());
    let from = least.map(|p| format!("From {} / month, billed {}ly.", price_display(p.per_month(), &p.currency), p.interval)).unwrap_or_default();
    let trial = plans.iter().map(|p| p.trial_days).min().filter(|d| *d > 0 && !live.require_payment_up_front());

    let shown: String = EXAMPLES
        .iter()
        .filter_map(|slug| library.iter().find(|t| t.slug == *slug && t.screenshot(false).is_some()))
        .map(|t| format!(
            r#"<a class="vx-theme" href="/signup"><span class="vx-shot"><img src="/assets/designs/{}" alt="The {} design" width="640" height="800" loading="lazy"></span><span class="vx-theme-meta"><b>{}</b><small>{}</small></span></a>"#,
            attr(&t.slug), esc(&t.name), esc(&t.name), esc(&t.kind)))
        .collect();
    let themes = if shown.is_empty() { String::new() } else {
        format!(
            r#"<section class="lp-sec lp-wrap" id="designs"><div class="vx-head-row"><div class="lp-head lp-rise"><h2>Made for what <em>your site does.</em></h2><p>A shop needs a cart and a restaurant needs a menu. Each design comes with the pages its kind of site needs.</p></div><a class="lp-link" href="https://vuuut.com/themes/">See all of them</a></div><div class="vx-themes">{shown}</div></section>"#
        )
    };
    let cut = if plans.iter().any(|p| p.paid_memberships) { "No. Memberships and shop orders are paid into your own Stripe account. You pay us for the plan and nothing on top." } else { "" };
    let questions = qa(&[
        ("Do I need to know anything about servers?", "No. You choose, type and click. When something needs you, such as a record at your domain's seller, we show you exactly what to enter.".into()),
        ("Can I try it first?", trial.map(|d| format!("Yes. You have {d} days with everything in the plan. After that you choose whether to pay. If you do not, the site is hidden and nothing is deleted.")).unwrap_or_default()),
        ("Do you take a share of what I earn?", cut.into()),
        ("What is Vuuut?", r#"The software your site runs on: a free, open-source program for publishing, selling, booking and teaching. You can <a class="lp-link" href="https://vuuut.com/">read about it at vuuut.com</a>, and run it yourself if you ever want to."#.into()),
        ("Why does the first visit sometimes take a moment?", sleeping(&state).await),
        ("What happens if I leave?", "You download a file with your whole site and cancel. The file runs on any server that has Vuuut.".into()),
        ("Who helps me?", "You write to us from your dashboard, and a person who knows Vuuut answers there.".into()),
    ]);
    let designs = designs(library.len());
    let main = HOME
        .replace("{{from}}", &esc(&format!("{from}{}", trial.map(|d| format!(" {d} days free.")).unwrap_or_default())))
        .replace("{{designs}}", &designs)
        .replace("{{built}}", BUILT)
        .replace("{{themes}}", &themes)
        .replace("{{backups}}", &backups(&plans))
        .replace("{{questions}}", &questions)
        .replace("{{plans}}", &cards(&live, false));
    frame(&state, &headers, "/", &format!("{} hosting: your Vuuut site, looked after", state.platform_name()),
        "Hosting made only for Vuuut. Choose a design, name your site, and we look after the server, the certificate, the backups and the updates.", &main)
}

fn designs(n: usize) -> String {
    match n {
        0 => "A plain design to begin with, or a theme of your own.".into(),
        1..=9 => "A small set of designs, each made for a kind of site.".into(),
        n => format!("More than {} designs, each made for a kind of site.", (n - 1) / 10 * 10),
    }
}

/// `GET /features`.
pub async fn features(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let live = state.live();
    let library = crate::own::themes(&state).await.into_iter().filter(|t| t.price.is_some() && t.has_demo).count();
    let main = FEATURES
        .replace("{{designs}}", &designs(library))
        .replace("{{backups}}", &backups(&on_show(&live)))
        .replace("{{offsite}}", if live.offsite().is_some() { " A copy of each goes to storage away from the server your site is on." } else { "" })
        .replace("{{sleep}}", &sleeping(&state).await);
    frame(&state, &headers, "/features", "What you get", "Domains, certificates, backups with an undo, a staging copy, health checks, a team, an API and support from the people who make Vuuut.", &main)
}

/// `GET /pricing`. `?billing=month` begins with the monthly prices.
pub async fn pricing(State(state): State<AppState>, headers: HeaderMap, Query(query): Query<HashMap<String, String>>) -> Response {
    let live = state.live();
    let plans = on_show(&live);
    let monthly = query.get("billing").is_some_and(|b| b == "month");
    let extras: String = live.extras_on_sale().iter()
        .map(|e| format!(r#"<li><b>{}</b><span>{}</span><em>{}</em></li>"#, esc(&e.name), esc(&e.adds_text()), esc(&e.price_text()))).collect();
    let provider = live.billing_provider();
    let grace = live.dunning_grace_days();
    let questions = qa(&[
        ("What am I paying for?", "One site, with everything in its plan. A second site has a plan of its own.".into()),
        ("What counts as an email?", "Each person who gets a newsletter counts as one, and so does each sign-in link or confirmation. The allowance starts again every month, also when you pay by the year.".into()),
        ("What happens when I use more than the plan has?", "We write to you at 80 percent and when it is used up. After that new uploads or emails wait, or a very busy site gets slower. It is never switched off for being busy.".into()),
        ("Can I change the plan?", "Yes, up and down, in your dashboard. Your site stays where it is.".into()),
        ("What if a payment fails?", format!("We tell you, and the site stays online for {grace} days while you put it right. Then it is hidden from visitors until it is paid. Nothing is deleted.")),
        ("Do you charge tax?", if provider == "none" { String::new() } else { "Where it applies, it is added at the checkout. Every payment has a receipt with your company's details.".into() }),
    ]);
    let main = PRICING
        .replace("{{none}}", if plans.is_empty() { r#"<p class="lp-lede">There are no plans on sale at the moment.</p>"# } else { "" })
        .replace("{{extras}}", &if extras.is_empty() { String::new() } else { format!(r#"<div class="lp-head px-extras lp-rise"><h2>Need more of one thing?</h2><p>Add it to a site without changing the plan.</p></div><ul class="px-extra lp-rise">{extras}</ul>"#) })
        .replace("{{questions}}", &questions)
        .replace("{{table}}", &table(&plans))
        .replace("{{plans}}", &cards(&live, monthly));
    frame(&state, &headers, "/pricing", "Pricing", "What a hosted Vuuut site costs, and what each plan includes, line by line.", &main)
}

/// The plans side by side.
fn table(plans: &[Plan]) -> String {
    let all = Priced::all(plans);
    if all.is_empty() {
        return String::new();
    }
    let yes = |b: bool| if b { "Yes".to_string() } else { "No".into() };
    let some = |n: Option<i64>, show: fn(i64) -> String| n.map_or("No limit".to_string(), show);
    // A plan sold by the month and by the year is the same but for the price.
    type Line = (&'static str, Box<dyn Fn(&Plan) -> String>);
    let lines: Vec<Line> = vec![
        ("Storage", Box::new(move |p| some(p.max_storage_bytes, gigabytes))),
        ("Emails a month", Box::new(|p| thousands(p.email_allowance()))),
        ("Members", Box::new(move |p| some(p.max_members, thousands))),
        ("Staff on the site", Box::new(move |p| some(p.max_staff, thousands))),
        ("Your own domains", Box::new(|p| if p.max_custom_domains == 0 { "None".into() } else { thousands(p.max_custom_domains) })),
        ("Traffic a month", Box::new(move |p| some(p.max_traffic_bytes, gigabytes))),
        ("Automatic backups", Box::new(|p| if p.backup_every() == 24 { "Every day".into() } else { format!("Every {} hours", p.backup_every()) })),
        ("Backups kept", Box::new(|p| thousands(p.backups_to_keep()))),
        ("Staging copy", Box::new(move |p| yes(p.staging))),
        ("Apps", Box::new(|p| match &p.apps { None => "All of them".into(), Some(a) if a.is_empty() => "None".into(), Some(a) => format!("{} of {}", a.len(), pro_core::plans::APPS.len()) })),
        ("Paid designs included", Box::new(|p| match p.paid_themes { 0 => "None".into(), n if n < 0 => "All of them".into(), n => n.to_string() })),
        ("Upload your own theme", Box::new(move |p| yes(p.custom_themes))),
        ("Paid memberships", Box::new(move |p| yes(p.paid_memberships))),
        ("API of the site", Box::new(move |p| yes(p.custom_integrations))),
        ("Analytics", Box::new(move |p| yes(p.analytics))),
    ];
    let head: String = all.iter().map(|p| {
        let prices: Vec<String> = [(p.month, "a month"), (p.year, "a year")].iter().filter_map(|(x, w)| x.map(|x| format!("{} {w}", x.price_display()))).collect();
        format!(r#"<th scope="col">{}<small>{}</small></th>"#, esc(&p.name), esc(&prices.join(", ")))
    }).collect();
    let body: String = lines.iter().map(|(label, value)| {
        let cells: String = all.iter().filter_map(|p| p.month.or(p.year)).map(|p| {
            let v = value(p);
            format!("<td{}>{}</td>", if v == "No" || v == "None" { r#" class="no""# } else { "" }, esc(&v))
        }).collect();
        format!(r#"<tr><th scope="row">{label}</th>{cells}</tr>"#)
    }).collect();
    format!(r#"<table><thead><tr><td></td>{head}</tr></thead><tbody>{body}</tbody></table>"#)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_said_follows_the_plans() {
        let mut plans = pro_core::plans::default_plans();
        assert!(plans.len() > 1);
        for p in &mut plans {
            p.backup_hours = None;
        }
        assert_eq!(backups(&plans), "Made every day.");
        plans[0].backup_hours = Some(6);
        assert_eq!(backups(&plans), "Made every day, or every 6 hours on the larger plans.");
        let t = table(&plans);
        assert_eq!(t.matches(r#"<th scope="col">"#).count(), names(&plans).len());
        assert!(t.contains("Backups kept"));
        assert_eq!(designs(52), "More than 50 designs, each made for a kind of site.");
        assert_eq!(designs(50), "More than 40 designs, each made for a kind of site.");
    }
}
