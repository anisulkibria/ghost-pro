//! What is sold: the plans, the extras, the coupons, and where the payment
//! providers send their messages.
//!
//! A change to a plan is for new customers unless the owner says otherwise.
//! Somebody who bought a plan keeps it as they bought it: the old version
//! stays in the `plans` table and their site points at it.
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::response::Response;
use pro_core::config::BILLING_PROVIDERS;
use pro_core::extras::{Extra, Kind};
use pro_core::plans::{gigabytes, price_display, APPS};
use pro_core::{Plan, ProError, Result, Staff, StaffRole};
use pro_db::coupons::{self, Coupon};
use serde_json::json;
use std::collections::{BTreeMap, HashMap};

use crate::auth;
use crate::console::{self, title_case, Tab};
use crate::here::Fields;
use crate::reply::{self, redirect_with};
use crate::state::{AppState, News};
use crate::view::{self, attr, esc, BannerKind, Flash, PillKind};

const GB: i64 = 1 << 30;
const MB: i64 = 1 << 20;

/// The tabs over every page about money.
pub fn tabs(on: &str) -> String {
    view::seg_bar(
        &[("revenue", "Revenue"), ("plans", "Plans"), ("extras", "Extras"), ("coupons", "Coupons"), ("webhooks", "Payment messages")]
            .map(|(key, name)| {
                let href = match key {
                    "revenue" | "plans" => format!("/owner/{key}"),
                    _ => format!("/owner/plans/{key}"),
                };
                (href, name.to_string(), None, key == on)
            }),
    )
}

/// What each provider calls the thing a plan is there, and where to find it.
fn price_id_hint(provider: &str) -> (&'static str, &'static str) {
    match provider {
        "stripe" => ("Price ID", "price_… from the product's pricing. Not the product ID (prod_…)."),
        "paddle" => ("Price ID", "pri_… from Catalog, Products, the price."),
        "polar" => ("Product ID", "The ID of a recurring product. Make one product per plan and billing interval."),
        "gumroad" => ("Product permalink", "The part after /l/ in the product's address."),
        _ => ("Price ID", ""),
    }
}

/// Every provider with credentials, and the chosen one even before it has any.
fn providers(state: &AppState) -> Vec<String> {
    let live = state.live();
    let mut list = live.configured_providers().into_iter().map(String::from).collect::<Vec<_>>();
    let active = live.billing_provider();
    if active != "none" && !list.contains(&active) {
        list.push(active);
    }
    list
}

fn id_fields(state: &AppState, ids: &BTreeMap<String, String>, off: bool) -> String {
    providers(state)
        .iter()
        .map(|p| {
            let (label, hint) = price_id_hint(p);
            format!(
                "<div>{}<p class=\"hint\">{}</p></div>",
                view::field_full(&format!("id.{p}"), &format!("{} at {}", label, title_case(p)), "text", ids.get(p).map(String::as_str).unwrap_or(""), None,
                    &format!(r#" autocapitalize="none" spellcheck="false" maxlength="200"{}"#, view::flag("disabled", off))),
                esc(hint)
            )
        })
        .collect()
}

/// Take the ids that were sent over the ones there are. A provider that is
/// switched off has no field, and keeps its id.
fn read_ids(form: &Fields, ids: &mut BTreeMap<String, String>) {
    for p in BILLING_PROVIDERS {
        let field = format!("id.{p}");
        if form.has(&field) {
            match form.get(&field) {
                v if v.is_empty() => { ids.remove(*p); }
                v => { ids.insert(p.to_string(), v); }
            }
        }
    }
}

async fn page(state: &AppState, headers: &HeaderMap, query: &HashMap<String, String>, title: &str, member: &Staff, body: &str) -> Result<Response> {
    Ok(console::shell(state, state.chrome(headers).theme, title, Tab::Money, member, Flash::from_query(query).as_ref(), body))
}

fn sale_pill(state: &AppState, hidden: bool, ids: &BTreeMap<String, String>) -> String {
    let active = state.live().billing_provider();
    if hidden {
        view::status_pill("Not offered", PillKind::Idle)
    } else if active == "none" {
        view::status_pill("Not charged", PillKind::Idle)
    } else if ids.get(&active).is_some_and(|i| !i.trim().is_empty()) {
        view::status_pill("On sale", PillKind::Ok)
    } else {
        view::status_pill("Cannot be bought", PillKind::Bad)
    }
}

// ---------------------------------------------------------------------------
// Plans
// ---------------------------------------------------------------------------

/// `GET /owner/plans`.
pub async fn list(State(state): State<AppState>, headers: HeaderMap, Query(query): Query<HashMap<String, String>>) -> Response {
    reply::or_page_or_signin("/owner/signin", &state.chrome(&headers), async {
        let member = auth::staff(&state, &headers).await?;
        let live = state.live();
        let active = live.billing_provider();
        let mut out = view::page_head("Plans", "What you sell, and what each plan includes.",
            &if member.can(StaffRole::Owner) { format!(r#"<a class="btn" href="/owner/plans/new">{} New plan</a>"#, view::svg("add")) } else { String::new() });
        out.push_str(&tabs("plans"));
        let plans = live.plans();
        if active == "none" {
            out.push_str(&view::banner(BannerKind::Info, r#"No payment provider is chosen, so sites are made without paying. <a href="/owner/settings/billing">Choose a provider</a>"#));
        } else if live.purchasable_plans().is_empty() {
            out.push_str(&view::banner(BannerKind::Error, &format!("<strong>Nothing can be bought yet.</strong> No plan says which product it is at {}. Open a plan and enter it.", esc(title_case(&active)))));
        }
        let counts = pro_db::tenants::count_by_plan(&state.db).await?;
        let rows: String = plans
            .iter()
            .map(|p| {
                let on: i64 = counts.iter().filter(|c| c.0 == p.slug).map(|c| c.2).sum();
                let earlier: i64 = counts.iter().filter(|c| c.0 == p.slug && c.1 != p.version).map(|c| c.2).sum();
                format!(
                    r#"<tr><td><a class="lead" href="/owner/plans/{slug}">{name}</a><span class="sub">{every}</span></td><td class="num">{price}</td><td>{pill}</td><td class="wrap">{has}</td><td class="num">{on}{earlier}</td></tr>"#,
                    slug = attr(&p.slug),
                    name = esc(&p.name),
                    every = if p.interval == "year" { "Yearly" } else { "Monthly" },
                    price = esc(&p.price_display()),
                    pill = sale_pill(&state, p.hidden, &p.price_ids),
                    has = esc(&summary(p)),
                    on = view::number(on),
                    earlier = if earlier > 0 { format!(r#"<span class="sub">{} on an earlier version</span>"#, view::number(earlier)) } else { String::new() },
                )
            })
            .collect();
        out.push_str(&view::table(&["Plan", "num:Price", "Status", "Includes", "num:Sites"], &rows));
        let gone: Vec<_> = counts.iter().filter(|c| c.0 != "suspended" && !plans.iter().any(|p| p.slug == c.0)).collect();
        for (slug, version, n) in gone {
            let name = live.plan_at(slug, *version).map(|p| p.name).unwrap_or_else(|| slug.clone());
            out.push_str(&format!(r#"<p class="hint">{} site{} still on “{}”, which is no longer sold.</p>"#, view::number(*n), if *n == 1 { " is" } else { "s are" }, esc(&name)));
        }
        out.push_str(r#"<p class="hint">Changing a plan changes it for new customers. Those who already bought it keep it as it was, unless you choose to change it for them too.</p>"#);
        page(&state, &headers, &query, "Plans", &member, &out).await
    }.await)
}

fn summary(p: &Plan) -> String {
    let mut has = vec![
        p.max_storage_bytes.map(|b| format!("{} storage", gigabytes(b))).unwrap_or_else(|| "unlimited storage".into()),
        format!("{} emails", view::number(p.email_allowance())),
        p.max_staff.map(|n| format!("{n} staff")).unwrap_or_else(|| "unlimited staff".into()),
    ];
    if let Some(b) = p.max_traffic_bytes {
        has.push(format!("{} traffic", gigabytes(b)));
    }
    has.push(match p.apps.as_ref().map(Vec::len) { None => "every app".into(), Some(0) => "no apps".into(), Some(n) => format!("{n} apps") });
    has.push(match p.paid_themes { 0 => "free themes".into(), n if n < 0 => "every theme".into(), 1 => "1 paid theme".into(), n => format!("{n} paid themes") });
    has.join(", ")
}

/// The same plan by the year, or by the month.
fn twin(plans: &[Plan], p: &Plan) -> Option<Plan> {
    plans.iter().find(|x| x.slug != p.slug && x.name == p.name && x.interval != p.interval).cloned()
}

/// `GET /owner/plans/new` and `/owner/plans/{slug}`.
pub async fn edit(State(state): State<AppState>, headers: HeaderMap, slug: Option<Path<String>>, Query(query): Query<HashMap<String, String>>) -> Response {
    reply::or_page_or_signin("/owner/signin", &state.chrome(&headers), async {
        let member = auth::staff(&state, &headers).await?;
        let live = state.live();
        let plans = live.plans();
        let there = match &slug {
            Some(Path(s)) => Some(plans.iter().find(|p| p.slug == *s).cloned().ok_or_else(|| ProError::NotFound("No such plan.".into()))?),
            None => None,
        };
        let off = !member.can(StaffRole::Owner);
        if there.is_none() && off {
            return Err(ProError::Forbidden("Plans are changed by the Owner role.".into()));
        }
        // A new one starts as a copy of another, or of the cheapest.
        let p = there.clone().unwrap_or_else(|| {
            let from = query.get("like").and_then(|s| plans.iter().find(|p| p.slug == *s)).or(plans.first()).cloned();
            Plan { name: String::new(), description: String::new(), price_ids: BTreeMap::new(), sort_order: plans.iter().map(|p| p.sort_order).max().unwrap_or(0) + 1, version: 1, ..from.unwrap_or_else(|| Plan::open("", "")) }
        });
        let title = if there.is_some() { format!("{} {}", p.name, if p.interval == "year" { "yearly" } else { "monthly" }) } else { "New plan".into() };
        let mut out = view::page_head(&title, "Leave a limit empty for no limit.", r#"<a class="btn text" href="/owner/plans">All plans</a>"#);
        out.push_str(&form(&state, &p, there.is_some(), off));
        if let Some(p) = &there {
            out.push_str(&under(&state, p, off).await?);
        }
        page(&state, &headers, &query, &title, &member, &out).await
    }.await)
}

fn form(state: &AppState, p: &Plan, there: bool, off: bool) -> String {
    let live = state.live();
    let dis = view::flag("disabled", off);
    let text = |name: &str, label: &str, value: &str, more: &str| view::field_full(name, label, "text", value, None, &format!("{more}{dis}"));
    let number = |name: &str, label: &str, value: Option<i64>, hint: &str| {
        format!("<div>{}{}</div>", view::field_full(name, label, "number", &value.map(|n| n.to_string()).unwrap_or_default(), None, &format!(r#" min="0" step="1"{dis}"#)),
            if hint.is_empty() { String::new() } else { format!(r#"<p class="hint">{}</p>"#, esc(hint)) })
    };
    let options = |list: &[(&str, &str)], now: &str| list.iter().map(|(v, l)| format!(r#"<option value="{v}"{}>{l}</option>"#, view::flag("selected", *v == now))).collect::<String>();
    let mut out = format!(r#"<form method="post" action="/owner/plans{}">"#, if there { format!("/{}", attr(&p.slug)) } else { String::new() });

    out.push_str(&view::section("Name and price"));
    let ids = id_fields(state, &p.price_ids, off);
    out.push_str(&format!(
        r#"<div class="card padded"><div class="grid2">{name}{price}{interval}{currency}</div>{about}<div class="grid2">{trial}{order}{ids}</div></div>
<div class="card"><div class="rows settings">{shown}</div></div>"#,
        name = text("name", "Name", &p.name, r#" required maxlength="60""#),
        price = view::field_full("price", "Price", "text", &format!("{}.{:02}", p.price_cents / 100, p.price_cents % 100), None, &format!(r#" inputmode="decimal" required{dis}"#)),
        interval = view::select("interval", "Paid", &options(&[("month", "Every month"), ("year", "Every year")], &p.interval), None, off || there),
        currency = view::select("currency", "Currency", &options(&[("USD", "US dollar"), ("EUR", "Euro"), ("GBP", "Pound sterling")], &p.currency.to_uppercase()), None, off),
        about = text("description", "One line about it", &p.description, r#" maxlength="200""#),
        trial = number("trial_days", "Free trial, in days", Some(p.trial_days), "0 is no trial."),
        order = number("sort_order", "Place in the list", Some(p.sort_order), "Lower comes first."),
        shown = row_switch("offered", "Offer it to customers", "Off keeps it for those who have it, and for sites you put on it yourself.", !p.hidden, off),
    ));
    if !ids.is_empty() {
        out.push_str(r#"<p class="hint">What is charged is the price at the payment provider. When you change the price here, make a new price or product there and enter its ID.</p>"#);
    }

    out.push_str(&view::section("Limits for each site"));
    out.push_str(&format!(
        r#"<div class="card padded"><div class="grid2">{}{}{}{}{}{}{}{}{}</div></div>"#,
        number("storage", "Storage (GB)", p.max_storage_bytes.map(|b| b / GB), "Everything on the site together, with its own backups."),
        number("traffic", "Traffic a month (GB)", p.max_traffic_bytes.map(|b| b / GB), "Over it, the customer is told first. Days later the site is slowed down, never closed."),
        number("emails", "Emails a month", Some(p.email_allowance()), "Newsletters and other mail together."),
        number("staff", "Staff users", p.max_staff, ""),
        number("domains", "Own domains", Some(p.max_custom_domains.min(1_000)), ""),
        number("members", "Members", p.max_members, ""),
        number("newsletters", "Newsletters", p.max_newsletters, ""),
        number("automations", "Automations", p.max_automations, ""),
        number("upload", "Largest upload (MB)", p.max_upload_bytes.map(|b| b / MB), ""),
    ));

    out.push_str(&view::section("Backups and server"));
    let unkept = if state.config.tenants.isolation == pro_core::config::Isolation::Systemd { "" } else { " Not enforced on this server." };
    out.push_str(&format!(
        r#"<div class="card padded"><div class="grid2"><div>{}</div>{}{}{}</div></div><div class="card"><div class="rows settings">{}</div></div>"#,
        view::select("hours", "Backups", &backup_options(p.backup_every()), None, off),
        number("kept", "Backups kept", Some(p.backups_to_keep()), "Older ones are removed. Those from before an update or a restore are kept apart."),
        number("memory", "Memory (MB)", Some(p.share().0.unwrap_or(0)), &format!("0 is no limit. A site that needs more is stopped, and starts again on the next visit.{unkept}")),
        number("cpu", "Processor (% of a core)", Some(p.share().1.unwrap_or(0)), "100 is one whole core, 0 is no limit."),
        row_switch("staging", "Staging copy", "A second copy of the site to try changes on.", p.staging, off),
    ));

    out.push_str(&view::section("Themes and features"));
    let themes = {
        let mut list = vec![("0".to_string(), "Free themes only".to_string()), ("1".into(), "And 1 paid theme".into())];
        list.extend([2, 3, 5, 10].map(|n| (n.to_string(), format!("And {n} paid themes"))));
        list.push(("-1".into(), "Every theme".into()));
        let now = p.paid_themes.max(-1).to_string();
        if !list.iter().any(|(v, _)| *v == now) {
            list.push((now.clone(), format!("And {now} paid themes")));
        }
        list.iter().map(|(v, l)| format!(r#"<option value="{v}"{}>{l}</option>"#, view::flag("selected", *v == now))).collect::<String>()
    };
    let feature = |name: &str, title: &str, about: &str, on: bool| row_switch(name, title, about, on, off);
    out.push_str(&format!(
        r#"<div class="card padded">{}</div><div class="card"><div class="rows settings">{}{}{}{}{}{}</div></div>"#,
        view::select("paid_themes", "Themes from the library", &themes, None, off),
        feature("custom_themes", "Themes of their own", "Upload any theme.", p.custom_themes),
        feature("custom_integrations", "Integrations and API", "Keys for other programs.", p.custom_integrations),
        feature("paid_memberships", "Paid memberships", "Take money from members.", p.paid_memberships),
        feature("analytics", "Analytics", "The site's own reports.", p.analytics),
        feature("social_web", "Social web", "Follow and be followed from Mastodon and others.", p.social_web),
        feature("custom_fields", "Custom fields", "Extra fields on posts and pages.", p.custom_fields),
    ));

    out.push_str(&view::section("Apps"));
    let ticks: String = APPS
        .iter()
        .map(|(key, name)| {
            let on = p.apps.as_ref().is_none_or(|a| a.iter().any(|x| x == key));
            format!(r#"<label class="tick"><input type="checkbox" name="app.{key}" value="1"{}{dis}> {name}</label>"#, view::flag("checked", on))
        })
        .collect();
    out.push_str(&format!(r#"<div class="card padded"><div class="ticks-grid">{ticks}</div><p class="hint">With every box ticked, apps that come later are included too. An app that is not included cannot be opened in the site's admin. What a site already published with it stays online.</p></div>"#));

    if there && !off {
        out.push_str(&view::section("Who gets the change"));
        let choice = |key: &str, title: &str, about: &str, on: bool| format!(r#"<label class="choice"><input type="radio" name="who" value="{key}"{}><span><b>{title}</b><span>{about}</span></span></label>"#, view::flag("checked", on));
        let twin = twin(&live.plans(), p).map(|t| format!(
            r#"<label class="tick spaced"><input type="checkbox" name="twin" value="1" checked> Change the limits and features of “{}” paid by the {} in the same way</label>"#, esc(&t.name), esc(&t.interval))).unwrap_or_default();
        out.push_str(&format!(
            r#"<div class="card padded"><div class="choices">{}{}</div>{twin}</div>"#,
            choice("new", "New customers only", "Those who already have this plan keep it as they bought it.", true),
            choice("all", "Everybody on this plan", "Their limits and features change now. What they pay stays as it is at the payment provider.", false),
        ));
    }
    if !off {
        out.push_str(&format!(r#"<button class="btn" type="submit">{} {}</button>"#, view::svg("check"), if there { "Save" } else { "Make the plan" }));
    } else {
        out.push_str(r#"<p class="footnote">Plans can only be changed by the Owner role.</p>"#);
    }
    out.push_str("</form>");
    out
}

fn row_switch(name: &str, title: &str, detail: &str, on: bool, off: bool) -> String {
    format!(
        r#"<div class="row"><div class="body"><span class="title">{}</span><span class="detail">{}</span></div><div class="trailing">{}</div></div>"#,
        esc(title), esc(detail), view::switch(name, on, off, title)
    )
}

pub fn backup_options(now: i64) -> String {
    let mut every = vec![(6, "Every 6 hours"), (12, "Twice a day"), (24, "Every day"), (72, "Every 3 days"), (168, "Every week")];
    let other = format!("Every {now} hours");
    if !every.iter().any(|(h, _)| *h == now) {
        every.push((now, &other));
    }
    every.iter().map(|(h, l)| format!(r#"<option value="{h}"{}>{l}</option>"#, view::flag("selected", *h == now))).collect()
}

/// Below the form: who is on earlier versions, and taking the plan away.
async fn under(state: &AppState, p: &Plan, off: bool) -> Result<String> {
    let sites = pro_db::tenants::on_plan(&state.db, &p.slug).await?;
    let earlier: Vec<_> = sites.iter().filter(|t| t.plan_version != p.version && !t.is_staging()).collect();
    let mut out = String::new();
    if !earlier.is_empty() {
        out.push_str(&view::section("On an earlier version"));
        let live = state.live();
        let rows: String = earlier
            .iter()
            .take(200)
            .map(|t| {
                let theirs = live.plan_at(&t.plan_slug, t.plan_version);
                format!(
                    r#"<tr><td><a class="lead" href="/owner/sites/{id}">{name}</a><span class="sub">{slug}</span></td><td class="wrap">{has}</td><td class="num">{price}</td><td class="end">{move_it}</td></tr>"#,
                    id = attr(&t.id),
                    name = esc(&t.name),
                    slug = esc(&t.slug),
                    has = esc(&theirs.as_ref().map(summary).unwrap_or_default()),
                    price = esc(&theirs.as_ref().map(|p| format!("{} / {}", p.price_display(), p.interval)).unwrap_or_default()),
                    move_it = if off { String::new() } else { view::action_button(&format!("/owner/plans/{}/move?site={}", p.slug, t.id), "Move to today's", "outlined small", None) },
                )
            })
            .collect();
        out.push_str(&view::table(&["Site", "Has", "num:Sold at", "end:"], &rows));
        if !off && earlier.len() > 1 {
            out.push_str(&view::action_button(&format!("/owner/plans/{}/move", p.slug), "Move all of them", "outlined",
                Some("Move every one of these sites?|They get today's limits and features. What they pay is not changed here.")));
        }
    }
    if !off {
        out.push_str(&view::section("More"));
        let mut rows = view::row("add", "blue", "Make a similar plan", "Starts with the same limits and features.", &format!(r#"<a class="btn outlined small" href="/owner/plans/new?like={}">Copy</a>"#, attr(&p.slug)));
        rows.push_str(&view::row("delete", "red", "Stop selling this plan", if sites.is_empty() { "No site is on it, so it simply goes." } else { "Sites on it keep it, and keep being charged for it." },
            &view::action_button(&format!("/owner/plans/{}/retire", p.slug), "Remove", "danger small", Some("Stop selling this plan?|It is no longer offered to anybody."))));
        out.push_str(&view::rows(&rows));
    }
    Ok(out)
}

/// `12`, `12.5` or `12,50`, in cents.
fn cents(text: &str) -> Result<i64> {
    let bad = || ProError::BadRequest("Write the price as a number, such as 12 or 12.50.".into());
    let text = text.trim().trim_start_matches(['$', '€', '£']).replace(',', ".");
    let (whole, part) = text.split_once('.').unwrap_or((&text, ""));
    if whole.len() > 7 || part.len() > 2 || whole.is_empty() || !whole.chars().chain(part.chars()).all(|c| c.is_ascii_digit()) {
        return Err(bad());
    }
    Ok(whole.parse::<i64>().map_err(|_| bad())? * 100 + format!("{part:0<2}").parse::<i64>().map_err(|_| bad())?)
}

/// What the form says, over the plan as it is.
fn read(form: &Fields, was: &Plan) -> Result<Plan> {
    let mut p = was.clone();
    let number = |field: &str, name: &str, most: i64| -> Result<Option<i64>> {
        let v = form.get(field);
        if v.is_empty() {
            return Ok(None);
        }
        v.parse::<i64>().ok().filter(|n| (0..=most).contains(n)).map(Some)
            .ok_or_else(|| ProError::BadRequest(format!("“{name}” is a whole number up to {}, or empty for no limit.", view::number(most))))
    };
    let needed = |field: &str, name: &str, least: i64, most: i64| -> Result<i64> {
        number(field, name, most)?.filter(|n| *n >= least).ok_or_else(|| ProError::BadRequest(format!("“{name}” is a number from {least} to {}.", view::number(most))))
    };
    p.name = form.get("name").chars().take(60).collect();
    if p.name.is_empty() {
        return Err(ProError::BadRequest("Give the plan a name.".into()));
    }
    p.description = form.get("description").chars().take(200).collect();
    p.price_cents = cents(&form.get("price"))?;
    p.currency = match form.get("currency").as_str() { c @ ("EUR" | "GBP") => c.into(), _ => "USD".into() };
    p.trial_days = needed("trial_days", "Free trial", 0, 365)?;
    p.sort_order = needed("sort_order", "Place in the list", 0, 1_000)?;
    p.hidden = !form.has("offered");
    read_ids(form, &mut p.price_ids);

    p.max_storage_bytes = number("storage", "Storage", 100_000)?.map(|n| n * GB);
    p.max_traffic_bytes = number("traffic", "Traffic", 1_000_000)?.filter(|n| *n > 0).map(|n| n * GB);
    p.max_emails_per_period = Some(needed("emails", "Emails a month", 0, 1_000_000_000)?);
    p.max_staff = number("staff", "Staff users", 100_000)?;
    p.max_custom_domains = needed("domains", "Own domains", 0, 1_000)?;
    p.max_members = number("members", "Members", 1_000_000_000)?;
    p.max_newsletters = number("newsletters", "Newsletters", 10_000)?;
    p.max_automations = number("automations", "Automations", 10_000)?;
    p.max_upload_bytes = number("upload", "Largest upload", 10_000)?.map(|n| n * MB);
    p.backup_hours = Some(needed("hours", "Backups", 1, 168)?);
    p.backups_kept = Some(needed("kept", "Backups kept", 1, 90)?);
    let memory = needed("memory", "Memory", 0, 1 << 20)?;
    if memory > 0 && memory < 256 {
        return Err(ProError::BadRequest("A site needs at least 256 MB of memory. Write 256 or more, or 0 for no limit.".into()));
    }
    p.memory_mb = Some(memory);
    p.cpu_percent = Some(needed("cpu", "Processor", 0, 6_400)?);
    p.staging = form.has("staging");
    p.paid_themes = match form.get("paid_themes").as_str() { "-1" => -1, n => n.parse::<i64>().unwrap_or(0).clamp(0, 1_000) };
    p.custom_themes = form.has("custom_themes");
    p.custom_integrations = form.has("custom_integrations");
    p.paid_memberships = form.has("paid_memberships");
    p.analytics = form.has("analytics");
    p.social_web = form.has("social_web");
    p.custom_fields = form.has("custom_fields");
    let apps: Vec<String> = APPS.iter().filter(|(k, _)| form.has(&format!("app.{k}"))).map(|(k, _)| k.to_string()).collect();
    p.apps = (apps.len() < APPS.len()).then_some(apps);
    // What was said by leaving it out is the same as what is written out now.
    (p.backup_hours, p.backups_kept) = (same(was.backup_hours, p.backup_hours, was.backup_every()), same(was.backups_kept, p.backups_kept, was.backups_to_keep()));
    (p.memory_mb, p.cpu_percent) = (same(was.memory_mb, p.memory_mb, was.share().0.unwrap_or(0)), same(was.cpu_percent, p.cpu_percent, was.share().1.unwrap_or(0)));
    p.max_emails_per_period = same(was.max_emails_per_period, p.max_emails_per_period, was.email_allowance());
    p.max_custom_domains = if p.max_custom_domains == was.max_custom_domains.min(1_000) { was.max_custom_domains } else { p.max_custom_domains };
    Ok(p)
}

/// Keep what was stored when the form only repeats what it means.
fn same(stored: Option<i64>, sent: Option<i64>, means: i64) -> Option<i64> {
    if sent == Some(means) { stored } else { sent }
}

/// The limits and features of `from`, under the name and price of `to`.
fn terms_of(from: &Plan, to: &Plan) -> Plan {
    Plan {
        slug: to.slug.clone(),
        name: to.name.clone(),
        description: to.description.clone(),
        price_cents: to.price_cents,
        interval: to.interval.clone(),
        currency: to.currency.clone(),
        price_ids: to.price_ids.clone(),
        trial_days: to.trial_days,
        sort_order: to.sort_order,
        hidden: to.hidden,
        version: to.version,
        ..from.clone()
    }
}

/// Put one changed plan in the catalogue. Returns whether sites have to be
/// told, and whether there is a new version.
async fn keep(state: &AppState, was: &Plan, now: Plan, for_all: bool, by: &str) -> Result<(bool, bool)> {
    let live = state.live();
    let old: Vec<Plan> = live.old_plans().into_iter().filter(|p| p.slug == was.slug).collect();
    let sites = pro_db::tenants::on_plan(&state.db, &was.slug).await?;
    let on_it = sites.iter().any(|t| t.plan_version == was.version);
    // A price somebody pays must still be known as this plan when the ID here
    // is another one.
    let moved_id = was.price_ids.iter().any(|(k, v)| !v.trim().is_empty() && now.price_ids.get(k) != Some(v));
    let new_terms = !was.same_terms(&now);
    let price = (was.price_cents, &was.currency) != (now.price_cents, &now.currency);
    let split = moved_id || (on_it && new_terms && (!for_all || price));
    let version = if split { old.iter().map(|p| p.version).max().unwrap_or(0).max(was.version) + 1 } else { was.version };
    pro_db::plans::put(&state.db, &Plan { version, ..now.clone() }, by).await?;
    if for_all && new_terms {
        for earlier in old.iter().chain(split.then_some(was)) {
            pro_db::plans::rewrite(&state.db, &terms_of(&now, earlier)).await?;
        }
    }
    Ok((for_all && new_terms, split))
}

/// Everybody rereads the plans, and the sites on these are given theirs again.
async fn spread(state: &AppState, slugs: &[&str]) -> Result<()> {
    state.settings.refresh(&state.db).await?;
    state.set_shares();
    state.tell(News::Settings);
    for slug in slugs {
        for t in pro_db::tenants::on_plan(&state.db, slug).await? {
            pro_db::jobs::enqueue_unique(&state.db, "apply_tenant_mail", Some(&t.id), json!({})).await?;
        }
    }
    if !slugs.is_empty() {
        pro_db::jobs::enqueue_unique(&state.db, "renew_shares", None, json!({})).await?;
    }
    Ok(())
}

async fn owner(state: &AppState, headers: &HeaderMap) -> Result<(Staff, String)> {
    auth::require_same_origin(headers, &state.config.host())?;
    let member = auth::staff_with(state, headers, StaffRole::Owner).await?;
    let by = format!("staff:{}", member.id);
    Ok((member, by))
}

/// `POST /owner/plans`.
pub async fn add(State(state): State<AppState>, headers: HeaderMap, body: String) -> Response {
    reply::or_redirect("/owner/plans/new", &state.chrome(&headers), async {
        let (_, by) = owner(&state, &headers).await?;
        let form = Fields::parse(&body);
        let mut p = read(&form, &Plan::open("", ""))?;
        p.interval = if form.get("interval") == "year" { "year".into() } else { "month".into() };
        let live = state.live();
        let base = match pro_core::ids::slugify(&p.name) {
            s if s.is_empty() => "plan".to_string(),
            s => s.chars().take(40).collect(),
        } + if p.interval == "year" { "-yearly" } else { "" };
        // Also not one that was sold before: somebody may be on it.
        let taken = |s: &str| live.plans().iter().chain(live.old_plans().iter()).any(|x| x.slug == s) || matches!(s, "new" | "extras" | "coupons" | "webhooks" | "internal" | "suspended" | "custom");
        p.slug = if taken(&base) { (2..).map(|n| format!("{base}-{n}")).find(|s| !taken(s)).unwrap_or_default() } else { base };
        pro_db::plans::begin(&state.db, &live.plans()).await?;
        pro_db::plans::put(&state.db, &p, &by).await?;
        spread(&state, &[]).await?;
        pro_db::audit::record(&state.db, &by, "plan.added", None, None, json!({"plan": p.slug})).await;
        Ok(redirect_with(&format!("/owner/plans/{}", p.slug), Flash::ok("The plan is there.")))
    }.await)
}

/// `POST /owner/plans/{slug}`.
pub async fn save(State(state): State<AppState>, headers: HeaderMap, Path(slug): Path<String>, body: String) -> Response {
    let back = format!("/owner/plans/{slug}");
    reply::or_redirect(&back, &state.chrome(&headers), async {
        let (_, by) = owner(&state, &headers).await?;
        let form = Fields::parse(&body);
        let live = state.live();
        let plans = live.plans();
        let was = plans.iter().find(|p| p.slug == slug).cloned().ok_or_else(|| ProError::NotFound("No such plan.".into()))?;
        let now = read(&form, &was)?;
        let for_all = form.get("who") == "all";
        pro_db::plans::begin(&state.db, &plans).await?;
        let (mut tell, split) = keep(&state, &was, now.clone(), for_all, &by).await?;
        let mut slugs = vec![slug.as_str()];
        let other = twin(&plans, &was).filter(|_| form.has("twin"));
        if let Some(other) = &other {
            let mut its = terms_of(&now, other);
            // One tier is shown under one name.
            (its.name, its.description, its.sort_order, its.hidden) = (now.name.clone(), now.description.clone(), now.sort_order, if was.hidden == now.hidden { its.hidden } else { now.hidden });
            tell |= keep(&state, other, its, for_all, &by).await?.0;
            slugs.push(&other.slug);
        }
        spread(&state, if tell { &slugs } else { &[] }).await?;
        pro_db::audit::record(&state.db, &by, "plan.changed", None, None, json!({"plan": slug, "for": if for_all { "everybody" } else { "new customers" }})).await;
        let live = state.live();
        let said = match (live.billing_provider().as_str(), tell, split) {
            (provider, ..) if provider != "none" && live.purchasable_plans().is_empty() => format!("Saved. No plan can be bought yet: none says which product it is at {}.", title_case(provider)),
            (_, true, _) => "Saved. The sites on this plan are changed one after the other.".into(),
            (_, _, true) => "Saved for new customers. Those who have the plan keep it as it was.".into(),
            _ => "Saved.".into(),
        };
        Ok(redirect_with(&back, Flash::ok(said)))
    }.await)
}

/// `POST /owner/plans/{slug}/{move|retire}`.
pub async fn act(State(state): State<AppState>, headers: HeaderMap, Path((slug, what)): Path<(String, String)>, Query(query): Query<HashMap<String, String>>) -> Response {
    let back = format!("/owner/plans/{slug}");
    reply::or_redirect(&back, &state.chrome(&headers), async {
        let (_, by) = owner(&state, &headers).await?;
        let live = state.live();
        let plan = live.plans().into_iter().find(|p| p.slug == slug).ok_or_else(|| ProError::NotFound("No such plan.".into()))?;
        match what.as_str() {
            "move" => {
                let one = query.get("site");
                let sites: Vec<_> = pro_db::tenants::on_plan(&state.db, &slug).await?.into_iter().filter(|t| t.plan_version != plan.version && one.is_none_or(|id| t.id == *id || t.staging_of.as_ref() == Some(id))).collect();
                for t in &sites {
                    pro_db::tenants::set_plan(&state.db, &t.id, &slug, plan.version).await?;
                    pro_db::audit::record(&state.db, &by, "tenant.plan_changed", Some(&t.id), Some(&t.account_id), json!({"to": slug, "version": plan.version})).await;
                }
                let slugs = [slug.as_str()];
                spread(&state, if sites.is_empty() { &[] } else { &slugs }).await?;
                Ok(redirect_with(&back, Flash::ok(if sites.len() == 1 { "Moved.".to_string() } else { format!("Moved {} sites.", sites.len()) })))
            }
            "retire" => {
                if live.plans().len() < 2 {
                    return Err(ProError::BadRequest("This is the only plan. Make another one first.".into()));
                }
                pro_db::plans::begin(&state.db, &live.plans()).await?;
                pro_db::plans::retire(&state.db, &slug).await?;
                spread(&state, &[]).await?;
                pro_db::audit::record(&state.db, &by, "plan.removed", None, None, json!({"plan": slug})).await;
                Ok(redirect_with("/owner/plans", Flash::ok(format!("{} is no longer sold.", plan.name))))
            }
            _ => Err(ProError::NotFound("No such page.".into())),
        }
    }.await)
}

// ---------------------------------------------------------------------------
// Extras
// ---------------------------------------------------------------------------

/// `GET /owner/plans/extras`, and with `?edit=` one of them in the form.
pub async fn extras(State(state): State<AppState>, headers: HeaderMap, Query(query): Query<HashMap<String, String>>) -> Response {
    reply::or_page_or_signin("/owner/signin", &state.chrome(&headers), async {
        let member = auth::staff(&state, &headers).await?;
        let live = state.live();
        let off = !member.can(StaffRole::Owner);
        let mut out = view::page_head("Extras", "What can be added to one site on top of its plan.", "");
        out.push_str(&tabs("extras"));
        let mut sold: HashMap<String, i64> = HashMap::new();
        for e in pro_db::extras::all(&state.db).await?.iter().filter(|e| e.is_on() && !e.is_given()) {
            *sold.entry(e.slug.clone()).or_insert(0) += 1;
        }
        let list = live.extras();
        let rows: String = list
            .iter()
            .map(|e| format!(
                r#"<tr><td><a class="lead" href="/owner/plans/extras?edit={slug}#form">{name}</a></td><td>{adds}</td><td class="num">{price}</td><td>{pill}</td><td class="num">{n}</td></tr>"#,
                slug = attr(&e.slug), name = esc(&e.name), adds = esc(&e.adds_text()), price = esc(&e.price_text()),
                pill = sale_pill(&state, e.hidden, &e.price_ids), n = view::number(sold.get(&e.slug).copied().unwrap_or(0)),
            ))
            .collect();
        out.push_str(&view::table(&["Extra", "Adds", "num:Price", "Status", "num:In use"], &if rows.is_empty() { view::empty_row(5, "None yet. For example 10 GB more storage, or one more site at a lower price.") } else { rows }));
        if off {
            return page(&state, &headers, &query, "Extras", &member, &out).await;
        }
        let now = query.get("edit").and_then(|s| list.iter().find(|e| e.slug == *s));
        let blank = Extra { slug: String::new(), name: String::new(), kind: Kind::Storage, amount: 10, price_cents: 500, interval: "month".into(), currency: "USD".into(), price_ids: BTreeMap::new(), hidden: false };
        let e = now.unwrap_or(&blank);
        let kinds: String = Kind::ALL.iter().map(|k| format!(r#"<option value="{}"{}>{}</option>"#, k.as_str(), view::flag("selected", *k == e.kind), k.label())).collect();
        let pick = |list: &[(&str, &str)], now: &str| list.iter().map(|(v, l)| format!(r#"<option value="{v}"{}>{l}</option>"#, view::flag("selected", *v == now))).collect::<String>();
        out.push_str(&format!(r#"<p class="section" id="form">{}</p>"#, if now.is_some() { "Change this extra" } else { "New extra" }));
        out.push_str(&format!(
            r#"<form method="post" action="/owner/plans/extras"><input type="hidden" name="slug" value="{slug}"><div class="card padded"><div class="grid2">{name}{kind}{amount}{price}{interval}{currency}{ids}</div>
<p class="hint">“One more site” is offered to customers who already pay for a site. The new site gets the same plan for this price, and needs no number.</p></div>
<div class="card"><div class="rows settings">{shown}</div></div><button class="btn" type="submit">{save}</button>{remove}</form>"#,
            slug = attr(&e.slug),
            name = view::field("name", "Name", "text", &e.name, None, true),
            kind = view::select("kind", "What it adds", &kinds, None, now.is_some()),
            amount = view::field_full("amount", "How much", "number", &e.amount.to_string(), None, r#" min="0" step="1""#),
            price = view::field_full("price", "Price", "text", &format!("{}.{:02}", e.price_cents / 100, e.price_cents % 100), None, r#" inputmode="decimal" required"#),
            interval = view::select("interval", "Paid", &pick(&[("month", "Every month"), ("year", "Every year")], &e.interval), None, now.is_some()),
            currency = view::select("currency", "Currency", &pick(&[("USD", "US dollar"), ("EUR", "Euro"), ("GBP", "Pound sterling")], &e.currency), None, false),
            ids = id_fields(&state, &e.price_ids, false),
            shown = row_switch("offered", "Offer it to customers", "Off keeps it for those who have it.", !e.hidden, false),
            save = if now.is_some() { "Save" } else { "Add extra" },
            remove = if now.is_some() { r#" <button class="btn text danger" type="submit" name="remove" value="1">Remove</button> <a class="btn text" href="/owner/plans/extras">Cancel</a>"# } else { "" },
        ));
        page(&state, &headers, &query, "Extras", &member, &out).await
    }.await)
}

/// `POST /owner/plans/extras`.
pub async fn save_extra(State(state): State<AppState>, headers: HeaderMap, body: String) -> Response {
    let here = "/owner/plans/extras";
    reply::or_redirect(here, &state.chrome(&headers), async {
        let (member, by) = owner(&state, &headers).await?;
        let form = Fields::parse(&body);
        let mut list = state.live().extras();
        let slug = form.get("slug");
        let at = list.iter().position(|e| e.slug == slug && !slug.is_empty());
        if form.has("remove") {
            let i = at.ok_or_else(|| ProError::NotFound("No such extra.".into()))?;
            let paid = pro_db::extras::all(&state.db).await?.iter().any(|e| e.slug == slug && e.is_on() && !e.is_given());
            let sites = pro_db::tenants::list(&state.db, None, None, 100_000, 0).await?.iter().any(|t| t.sold_as.as_deref() == Some(&slug) && t.status != pro_core::TenantStatus::Deleted);
            if paid || sites {
                return Err(ProError::BadRequest("Somebody pays for this extra. Stop offering it instead, and it stays with those who have it.".into()));
            }
            list.remove(i);
        } else {
            let name: String = form.get("name").chars().take(60).collect();
            if name.is_empty() {
                return Err(ProError::BadRequest("Give the extra a name.".into()));
            }
            let mut e = match at {
                Some(i) => list[i].clone(),
                None => {
                    let base = match pro_core::ids::slugify(&name) { s if s.is_empty() => "extra".into(), s => s.chars().take(40).collect::<String>() };
                    let slug = (1..).map(|n| if n == 1 { base.clone() } else { format!("{base}-{n}") }).find(|s| !list.iter().any(|e| e.slug == *s)).unwrap_or(base);
                    let kind = Kind::parse(&form.get("kind")).ok_or_else(|| ProError::BadRequest("Choose what it adds.".into()))?;
                    Extra { slug, name: String::new(), kind, amount: 0, price_cents: 0, interval: if form.get("interval") == "year" { "year".into() } else { "month".into() }, currency: String::new(), price_ids: BTreeMap::new(), hidden: false }
                }
            };
            e.name = name;
            e.price_cents = cents(&form.get("price"))?;
            e.currency = match form.get("currency").as_str() { c @ ("EUR" | "GBP") => c.into(), _ => "USD".into() };
            e.amount = form.get("amount").parse::<i64>().unwrap_or(0).clamp(0, 1_000_000_000);
            if e.kind != Kind::Site && e.amount == 0 {
                return Err(ProError::BadRequest("Say how much it adds.".into()));
            }
            if matches!(e.kind, Kind::Storage | Kind::Traffic) && e.amount > 100_000 {
                return Err(ProError::BadRequest("That is more than 100,000 GB.".into()));
            }
            e.hidden = !form.has("offered");
            read_ids(&form, &mut e.price_ids);
            match at {
                Some(i) => list[i] = e,
                None => list.push(e),
            }
        }
        state.settings.save(&state.db, &[("billing.extras".into(), Some(serde_json::to_value(&list)?))], member.role, &by).await?;
        state.tell(News::Settings);
        pro_db::audit::record(&state.db, &by, "plan.extras_changed", None, None, json!({"extra": slug})).await;
        Ok(redirect_with(here, Flash::ok(if form.has("remove") { "Removed." } else { "Saved." })))
    }.await)
}

// ---------------------------------------------------------------------------
// Coupons
// ---------------------------------------------------------------------------

/// `GET /owner/plans/coupons`.
pub async fn coupon_list(State(state): State<AppState>, headers: HeaderMap, Query(query): Query<HashMap<String, String>>) -> Response {
    reply::or_page_or_signin("/owner/signin", &state.chrome(&headers), async {
        let member = auth::staff(&state, &headers).await?;
        let live = state.live();
        let mut out = view::page_head("Coupons", "Codes that take something off the price of a plan.", "");
        out.push_str(&tabs("coupons"));
        let provider = live.billing_provider();
        if provider == "none" {
            out.push_str(&view::banner(BannerKind::Info, r#"Coupons work once there is a payment provider. <a href="/owner/settings/billing">Choose one</a>"#));
        } else if provider == "gumroad" {
            out.push_str(&view::banner(BannerKind::Info, "Gumroad keeps its own codes. Make a discount with the same code on the product there, or it is not taken off."));
        }
        let uses = coupons::uses(&state.db).await?;
        let plans = live.plans();
        let can = member.can(StaffRole::Owner);
        let list = coupons::list(&state.db).await?;
        let rows: String = list
            .iter()
            .map(|c| {
                let used = uses.get(&c.code).copied().unwrap_or(0);
                let over = pro_core::has_passed(c.ends_at.as_deref()) || c.max_uses.is_some_and(|m| used >= m);
                let slugs = c.plan_slugs();
                let which = if slugs.is_empty() { "Every plan".to_string() } else {
                    slugs.iter().map(|s| plans.iter().find(|p| p.slug == *s).map(|p| format!("{} ({}ly)", p.name, p.interval)).unwrap_or_else(|| s.clone())).collect::<Vec<_>>().join(", ")
                };
                format!(
                    r#"<tr><td><span class="lead mono">{code}</span><span class="sub">{note}</span></td><td class="wrap">{text}</td><td class="wrap">{which}</td><td>{until}</td><td class="num">{used}{max}</td><td>{pill}</td><td class="end">{toggle}</td></tr>"#,
                    code = esc(&c.code), note = esc(&c.note), text = esc(&c.text()), which = esc(&which),
                    until = esc(&c.ends_at.as_deref().map(|d| view::when(Some(d))).unwrap_or_else(|| "No end".into())),
                    used = view::number(used), max = c.max_uses.map(|m| format!(" of {}", view::number(m))).unwrap_or_default(),
                    pill = if c.is_on == 0 { view::status_pill("Off", PillKind::Idle) } else if over { view::status_pill("Over", PillKind::Idle) } else { view::status_pill("Valid", PillKind::Ok) },
                    toggle = if can { view::action_button(&format!("/owner/plans/coupons/{}/{}", c.id, if c.is_on == 0 { "on" } else { "off" }), if c.is_on == 0 { "Turn on" } else { "Turn off" }, "text small", None) } else { String::new() },
                )
            })
            .collect();
        out.push_str(&view::table(&["Code", "Takes off", "For", "Until", "num:Used", "Status", "end:"], &if rows.is_empty() { view::empty_row(7, "No coupons yet.") } else { rows }));
        if can {
            let ticks: String = plans.iter().map(|p| format!(r#"<label class="tick"><input type="checkbox" name="plan.{}" value="1" checked> {}, {} / {}</label>"#, attr(&p.slug), esc(&p.name), esc(&p.price_display()), esc(&p.interval))).collect();
            out.push_str(&view::section("New coupon"));
            out.push_str(&format!(
                r#"<form method="post" action="/owner/plans/coupons"><div class="card padded"><div class="grid2">{code}{off}{unit}{lasts}{months}{uses}{until}{note}</div><div class="ticks-grid">{ticks}</div>
<p class="hint">It is used by customers when they start paying. It does not change a subscription that already runs.</p><button class="btn" type="submit">Make coupon</button></div></form>"#,
                code = view::field_full("code", "Code", "text", "", None, r#" required maxlength="32" pattern="[A-Za-z0-9]+" autocapitalize="characters" spellcheck="false""#),
                off = view::field_full("off", "How much", "text", "", None, r#" required inputmode="decimal""#),
                unit = view::select("unit", "Of what", r#"<option value="percent">Percent</option><option value="USD">US dollar</option><option value="EUR">Euro</option><option value="GBP">Pound sterling</option>"#, None, false),
                lasts = view::select("lasts", "For how long", r#"<option value="once">The first payment</option><option value="months">A number of months</option><option value="forever">As long as they stay</option>"#, None, false),
                months = view::field_full("months", "Months, if a number of them", "number", "3", None, r#" min="1" max="36""#),
                uses = view::field_full("max_uses", "How many customers (empty is any number)", "number", "", None, r#" min="1""#),
                until = view::field_full("until", "Last day (empty is no end)", "date", "", None, ""),
                note = view::field("note", "Note for yourself", "text", "", None, false),
            ));
        }
        page(&state, &headers, &query, "Coupons", &member, &out).await
    }.await)
}

/// `POST /owner/plans/coupons`.
pub async fn add_coupon(State(state): State<AppState>, headers: HeaderMap, body: String) -> Response {
    let here = "/owner/plans/coupons";
    reply::or_redirect(here, &state.chrome(&headers), async {
        let (_, by) = owner(&state, &headers).await?;
        let form = Fields::parse(&body);
        let live = state.live();
        let code = coupons::tidy(&form.get("code"));
        if code.is_empty() || code.len() > 32 || !code.chars().all(|c| c.is_ascii_alphanumeric()) {
            return Err(ProError::BadRequest("A code is letters and numbers, 32 at most.".into()));
        }
        let unit = form.get("unit");
        let mut c = Coupon { code: code.clone(), currency: "USD".into(), provider_ids: "{}".into(), note: form.get("note").chars().take(200).collect(), ..Default::default() };
        if unit == "percent" {
            c.percent = Some(form.get("off").trim_end_matches('%').trim().parse::<i64>().ok().filter(|n| (1..=100).contains(n)).ok_or_else(|| ProError::BadRequest("A percentage is a whole number from 1 to 100.".into()))?);
        } else {
            c.amount = Some(cents(&form.get("off"))?).filter(|n| *n > 0);
            c.currency = if matches!(unit.as_str(), "EUR" | "GBP") { unit } else { "USD".into() };
            if c.amount.is_none() {
                return Err(ProError::BadRequest("Say how much it takes off.".into()));
            }
        }
        (c.lasts, c.months) = match form.get("lasts").as_str() {
            "months" => ("months".into(), Some(form.get("months").parse::<i64>().ok().filter(|n| (1..=36).contains(n)).ok_or_else(|| ProError::BadRequest("Say for how many months, 36 at most.".into()))?)),
            "forever" => ("forever".into(), None),
            _ => ("once".into(), None),
        };
        c.max_uses = Some(form.get("max_uses")).filter(|v| !v.is_empty()).map(|v| v.parse::<i64>().ok().filter(|n| *n > 0).ok_or_else(|| ProError::BadRequest("The number of customers is a whole number.".into()))).transpose()?;
        let until = form.get("until");
        if !until.is_empty() {
            let day = chrono::NaiveDate::parse_from_str(&until, "%Y-%m-%d").map_err(|_| ProError::BadRequest("The last day is not a date.".into()))?;
            c.ends_at = Some(format!("{day}T23:59:59Z"));
            if pro_core::has_passed(c.ends_at.as_deref()) {
                return Err(ProError::BadRequest("The last day has passed.".into()));
            }
        }
        let plans = live.plans();
        let on: Vec<&str> = plans.iter().filter(|p| form.has(&format!("plan.{}", p.slug))).map(|p| p.slug.as_str()).collect();
        if on.is_empty() {
            return Err(ProError::BadRequest("Choose at least one plan.".into()));
        }
        c.plans = (on.len() < plans.len()).then(|| serde_json::to_string(&on).unwrap_or_default());
        if coupons::find(&state.db, &code).await?.is_some() {
            return Err(ProError::Conflict("There is already a coupon with that code.".into()));
        }
        // Made at the provider first: a code that takes nothing off there is
        // worse than none.
        if let Some(provider) = pro_billing::active(&live) {
            let id = provider.make_discount(&crate::selling::discount(&c)).await?;
            c.provider_ids = json!({provider.name(): id}).to_string();
        }
        coupons::add(&state.db, &c).await?;
        pro_db::audit::record(&state.db, &by, "coupon.added", None, None, json!({"code": code, "text": c.text()})).await;
        Ok(redirect_with(here, Flash::ok(format!("{code} takes {}.", c.text()))))
    }.await)
}

/// `POST /owner/plans/coupons/{id}/{on|off}`.
pub async fn switch_coupon(State(state): State<AppState>, headers: HeaderMap, Path((id, what)): Path<(String, String)>) -> Response {
    let here = "/owner/plans/coupons";
    reply::or_redirect(here, &state.chrome(&headers), async {
        let (_, by) = owner(&state, &headers).await?;
        let c = coupons::get(&state.db, &id).await?;
        coupons::set_on(&state.db, &id, what == "on").await?;
        pro_db::audit::record(&state.db, &by, "coupon.switched", None, None, json!({"code": c.code, "to": what})).await;
        Ok(redirect_with(here, Flash::ok(if what == "on" { "It can be used again." } else { "It can no longer be used. Those who used it keep their price." })))
    }.await)
}

// ---------------------------------------------------------------------------
// Payment messages
// ---------------------------------------------------------------------------

/// Which events each provider has to be told to send: the ones acted on.
fn webhook_events(provider: &str) -> &'static str {
    match provider {
        "stripe" => "customer.subscription.created, .updated, .deleted; invoice.payment_succeeded, invoice.payment_failed; charge.refunded",
        "paddle" => "subscription.created, .updated, .canceled; transaction.completed, transaction.payment_failed; adjustment.updated",
        "polar" => "subscription.created, subscription.updated; order.paid, order.refunded",
        "gumroad" => "sale, refund, dispute, dispute_won, cancellation, subscription_updated, subscription_ended, subscription_restarted",
        _ => "",
    }
}

/// `GET /owner/plans/webhooks`.
pub async fn webhooks(State(state): State<AppState>, headers: HeaderMap, Query(query): Query<HashMap<String, String>>) -> Response {
    reply::or_page_or_signin("/owner/signin", &state.chrome(&headers), async {
        let member = auth::staff(&state, &headers).await?;
        let active = state.live().billing_provider();
        let mut out = view::page_head("Payment messages", "Payments, renewals and cancellations arrive as messages from the payment provider.", r#"<a class="btn outlined" href="/owner/settings/billing">Provider settings</a>"#);
        out.push_str(&tabs("webhooks"));
        out.push_str(&view::banner(BannerKind::Info, "Add the address of the provider you use as a webhook endpoint there, and put its signing secret in Settings. Without it a payment is taken and the site does not know."));
        let rows: String = BILLING_PROVIDERS
            .iter()
            .map(|p| {
                let url = state.url(&format!("/webhooks/{p}"));
                format!(
                    r#"<tr><td><span class="lead">{name}</span>{chip}</td><td class="mono wrap">{url}</td><td class="wrap muted">{events}</td></tr>"#,
                    name = title_case(p),
                    chip = if *p == active { r#" <span class="chip tonal">In use</span>"# } else { "" },
                    // Gumroad signs nothing, so its token is in the address.
                    url = esc(&if *p == "gumroad" { format!("{url}?token=<your ping token>") } else { url }),
                    events = esc(webhook_events(p)),
                )
            })
            .collect();
        out.push_str(&view::table(&["Provider", "Address", "Events to send"], &rows));
        page(&state, &headers, &query, "Payment messages", &member, &out).await
    }.await)
}

/// The price of a plan or an extra as it is written everywhere.
pub fn price_of(p: &Plan) -> String {
    format!("{} / {}", price_display(p.price_cents, &p.currency), p.interval)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_price_is_read_as_people_write_it() {
        for (text, n) in [("12", 1200), ("12.5", 1250), ("12,50", 1250), (" $9 ", 900), ("0", 0), ("0.99", 99)] {
            assert_eq!(cents(text).unwrap(), n, "{text}");
        }
        for bad in ["", "abc", "1.234", "-5", "1.2.3", "99999999"] {
            assert!(cents(bad).is_err(), "{bad}");
        }
    }

    /// Saving a page nobody changed must not make a new version of the plan.
    #[test]
    fn saving_without_a_change_is_no_change() {
        for p in pro_core::plans::default_plans() {
            let gb = |b: Option<i64>| b.map(|b| (b / GB).to_string()).unwrap_or_default();
            let n = |n: Option<i64>| n.map(|n| n.to_string()).unwrap_or_default();
            let mut body = format!(
                "name={}&description={}&price={}&currency=USD&trial_days={}&sort_order={}&offered=1&storage={}&traffic=&emails={}&staff={}&domains={}&members=&newsletters={}&automations={}&upload={}&hours={}&kept={}&memory={}&cpu={}&staging=1&paid_themes={}",
                p.name, view::urlencode(&p.description), p.price_cents as f64 / 100.0, p.trial_days, p.sort_order, gb(p.max_storage_bytes), p.email_allowance(), n(p.max_staff),
                p.max_custom_domains, n(p.max_newsletters), n(p.max_automations), p.max_upload_bytes.unwrap() / MB, p.backup_every(), p.backups_to_keep(), p.share().0.unwrap(), p.share().1.unwrap(), p.paid_themes,
            );
            for f in ["custom_themes", "custom_integrations", "paid_memberships", "analytics", "social_web", "custom_fields"] {
                body.push_str(&format!("&{f}=1"));
            }
            for (k, _) in APPS {
                body.push_str(&format!("&app.{k}=1"));
            }
            let now = read(&Fields::parse(&body), &p).unwrap();
            assert!(p.same_terms(&now), "{}", p.slug);
            assert_eq!(serde_json::to_value(&now).unwrap(), serde_json::to_value(&p).unwrap(), "{}", p.slug);
        }
    }
}
