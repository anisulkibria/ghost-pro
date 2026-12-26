//! The Themes tab of a site, and its Schedule.
//!
//! The site is asked what it has and told what to wear; only the files of a
//! library theme are put in place from here. The site is started for it.
use axum::extract::{Multipart, Path, State};
use axum::http::HeaderMap;
use axum::response::Response;
use pro_core::{ProError, Result, StaffRole, TenantStatus};
use pro_db::theme_rights::{self, ThemeRight};
use pro_provision::library::{self, Theme};
use serde_json::{json, Value};
use std::collections::HashMap;

use crate::auth;
use crate::here::{Fields, Here, Side};
use crate::reply::{self, redirect_with};
use crate::site;
use crate::state::AppState;
use crate::view::{self, attr, esc, BannerKind, Flash, PillKind};

/// What the CMS takes in one upload.
const LARGEST: usize = 100 * 1024 * 1024;

/// Why somebody may, or may not, put a library theme on this site.
#[derive(Debug, Clone, PartialEq)]
pub enum Right {
    Free,
    /// Bought in the shop, or given to them.
    Theirs,
    /// Their plan has it.
    Plan,
    /// Their plan lets them choose this many more.
    Choice(i64),
    Locked,
}

impl Right {
    fn allows(&self) -> bool {
        *self != Right::Locked
    }
}

fn right(theme: &Theme, site: &str, plan: Option<&pro_core::Plan>, has: &[ThemeRight]) -> Right {
    if theme.is_free() {
        return Right::Free;
    }
    if has.iter().any(|r| r.theme == theme.slug && r.tenant_id.is_none()) {
        return Right::Theirs;
    }
    let n = plan.map_or(0, |p| p.paid_themes);
    if n < 0 {
        return Right::Plan;
    }
    // On a smaller plan than before, the ones chosen first stay.
    let chosen: Vec<&str> = has.iter().filter(|r| r.source == "plan" && r.tenant_id.as_deref() == Some(site)).take(n as usize).map(|r| r.theme.as_str()).collect();
    if chosen.contains(&theme.slug.as_str()) {
        Right::Plan
    } else if (chosen.len() as i64) < n {
        Right::Choice(n - chosen.len() as i64)
    } else {
        Right::Locked
    }
}

/// Every library theme with a price or none, and whether it may go on this
/// site: all of them for the owner.
async fn offered(state: &AppState, here: &Here) -> Result<Vec<(Theme, Right)>> {
    let plan = state.live().plan_for(&here.tenant);
    let allowed = plan.as_ref().map(|p| p.theme_allowlist.clone()).unwrap_or_default();
    let has = theme_rights::for_account(&state.db, &here.tenant.account_id).await?;
    Ok(crate::own::themes(state)
        .await
        .into_iter()
        .filter(|t| here.is_owner_side() || (t.price.is_some() && (allowed.is_empty() || allowed.contains(&t.slug))))
        .map(|t| {
            let r = if here.is_owner_side() { Right::Free } else { right(&t, here.id(), plan.as_ref(), &has) };
            (t, r)
        })
        .collect())
}

/// Whether what a shop sold is this theme: “Halogen”, “Halogen theme”,
/// “Halogen - eyewear store”. A theme for Ghost of the same name is not.
fn is_sold_as(theme: &Theme, product: &str) -> bool {
    let p = product.trim().to_lowercase();
    let starts = |name: &str| p.strip_prefix(name).is_some_and(|rest| !rest.starts_with(|c: char| c.is_alphanumeric()));
    !p.contains("ghost") && theme.price.is_some() && !theme.is_free() && (starts(&theme.name.to_lowercase()) || starts(&theme.slug))
}

/// Whether themes of their own may be uploaded.
fn may_upload(state: &AppState, here: &Here) -> bool {
    here.is_owner_side() || state.live().plan_for(&here.tenant).is_some_and(|p| p.custom_themes && p.theme_allowlist.is_empty())
}

pub async fn part(state: &AppState, here: &Here) -> Result<String> {
    if here.tenant.status != TenantStatus::Active {
        return Ok(view::empty("Not right now", "Themes can be changed once the site is up.", None));
    }
    let base = here.base();
    let can = here.can(StaffRole::Admin);
    let installed: Vec<Value> = match site::read(state, &here.tenant, "themes").await {
        Ok(v) => v["themes"].as_array().cloned().unwrap_or_default(),
        Err(e) => return Ok(view::banner(BannerKind::Error, &esc(&e.public_message()))),
    };
    let library = offered(state, here).await?;
    let name = |t: &Value| t["name"].as_str().unwrap_or("").to_string();
    let act = |what: &str, theme: &str, label: &str, class: &str, ask: Option<&str>| {
        view::action_button(&format!("{base}/themes/{what}?name={}", view::urlencode(theme)), label, class, ask)
    };

    let mut rows = String::new();
    for t in &installed {
        let slug = name(t);
        let (active, version) = (t["active"].as_bool() == Some(true), t["version"].as_str().unwrap_or(""));
        let there = library.iter().find(|(l, _)| l.slug == slug);
        let known = there.map(|(l, _)| l);
        let newer = known.filter(|l| !l.version.is_empty() && l.version != version);
        let may = there.is_none_or(|(_, r)| r.allows());
        rows.push_str(&format!(
            r#"<tr><td><span class="lead">{title}</span> {pill}{problem}</td><td class="muted">{version}{newer}</td><td class="end">{buttons}</td></tr>"#,
            title = esc(known.map(|l| l.name.as_str()).unwrap_or(&slug)),
            pill = if active { view::status_pill("In use", PillKind::Ok) } else { String::new() },
            problem = t["problem"].as_str().map(|p| format!(r#"<span class="sub bad">{}</span>"#, esc(p))).unwrap_or_default(),
            version = esc(version),
            newer = newer.map(|l| format!(r#"<span class="sub">{} is out{}</span>"#, esc(&l.version), if may { "" } else { ", for those who have the theme" })).unwrap_or_default(),
            buttons = if !can { String::new() } else {
                format!("{}{}{}",
                    if active { String::new() } else { act("activate", &slug, "Use it", "tonal small", None) },
                    newer.filter(|_| may).map(|_| act("update", &slug, "Update", "outlined small", Some("Update this theme?|Its files are replaced. Changes made to them on this site are lost; the settings you chose for it stay."))).unwrap_or_default(),
                    if active { String::new() } else { act("remove", &slug, "Remove", "text danger small", Some("Remove this theme?|Its files are deleted from this site.")) })
            },
        ));
    }
    let mut out = view::section("On this site");
    out.push_str(&view::table(&["Theme", "Version", "end:"], &if rows.is_empty() { view::empty_row(3, "No themes.") } else { rows }));

    if can && may_upload(state, here) {
        out.push_str(&view::section("Upload a theme"));
        out.push_str(&format!(
            r#"<form method="post" action="{base}/themes/upload" enctype="multipart/form-data"><div class="card padded"><label class="file"><span>Theme file (.zip)</span><input type="file" name="file" accept=".zip,application/zip" required></label>
<p class="hint">Vuuut and Ghost themes, up to 100 MB. A theme with the same name is replaced.</p><button class="btn" type="submit">{} Upload</button></div></form>"#,
            view::svg("upload")
        ));
    }

    let more: Vec<&(Theme, Right)> = library.iter().filter(|(l, _)| !installed.iter().any(|t| name(t) == l.slug)).collect();
    if !can || more.is_empty() {
        return Ok(out);
    }
    let shots = if here.is_owner_side() { "/owner/themes" } else { "/dashboard/themes" };
    let live = state.live();
    let card = |(t, r): &&(Theme, Right)| {
        let shop = live.theme_shop_url(&t.slug);
        let buttons = match r {
            Right::Locked => shop.map(|u| format!(r#"<a class="btn outlined small" href="{}" target="_blank" rel="noopener">See it in the shop</a>"#, attr(&u))).unwrap_or_default(),
            Right::Choice(_) => act("use", &t.slug, "Choose and use", "small", Some("Choose this theme?|It counts as one of the paid themes in your plan. Remove it from the site to choose another.")),
            _ => format!("{}{}", act("use", &t.slug, "Install and use", "small", None), act("install", &t.slug, "Only install", "text small", None)),
        };
        format!(
            r#"<article class="theme-card"><span class="shot">{shot}</span><div class="about"><b>{name}</b><span class="price">{price}</span><span class="kind">{kind}</span></div><div class="do">{buttons}</div></article>"#,
            shot = if t.screenshot(false).is_some() { format!(r#"<img src="{shots}/{}/shot" alt="" loading="lazy" width="320" height="200">"#, attr(&t.slug)) } else { String::new() },
            name = esc(&t.name),
            price = match (r, t.price) { (Right::Theirs, _) => "Yours".to_string(), (Right::Plan, _) => "In your plan".into(), (_, Some(0)) => "Free".into(), (_, Some(n)) => format!("${n}"), _ => String::new() },
            kind = esc(&t.kind),
        )
    };
    let group = |title: String, hint: &str, pick: &dyn Fn(&Right) -> bool| -> String {
        let mut out = String::new();
        let cards: String = more.iter().filter(|(_, r)| pick(r)).map(card).collect();
        if !cards.is_empty() {
            out.push_str(&view::section(&title));
            if !hint.is_empty() {
                out.push_str(&format!(r#"<p class="hint">{}</p>"#, esc(hint)));
            }
            out.push_str(&format!(r#"<div class="theme-cards">{cards}</div>"#));
        }
        out
    };
    if here.is_owner_side() {
        out.push_str(&group("From the library".into(), "", &|_| true));
        return Ok(out);
    }
    out.push_str(&group("Your themes".into(), "", &|r| matches!(r, Right::Theirs | Right::Plan)));
    let left = more.iter().find_map(|(_, r)| match r { Right::Choice(n) => Some(*n), _ => None }).unwrap_or(0);
    out.push_str(&group("Paid themes in your plan".into(), &if left == 1 { "Your plan lets you choose one more of these for this site.".to_string() } else { format!("Your plan lets you choose {left} more of these for this site.") }, &|r| matches!(r, Right::Choice(_))));
    out.push_str(&group("Free themes".into(), "", &|r| *r == Right::Free));
    if live.theme_shop().is_some() && more.iter().any(|(_, r)| matches!(r, Right::Locked | Right::Choice(_))) {
        out.push_str(&view::section("Bought a theme?"));
        out.push_str(&view::rows(&view::row("palette", "purple", "Unlock what you bought",
                &format!("We look in the theme shop for purchases with {}. A theme you bought can be used on all your sites here, with its updates.", esc(here.email())),
                &format!(r#"<form method="post" action="/dashboard/themes/find" class="inline"><input type="hidden" name="site" value="{}"><button class="btn outlined small" type="submit">Look for my themes</button></form>"#, attr(here.id())))));
    }
    out.push_str(&group("More themes".into(), "", &|r| *r == Right::Locked));
    Ok(out)
}

/// `POST /dashboard/themes/find`: look in the shop for what they bought.
pub async fn find(State(state): State<AppState>, headers: HeaderMap, body: String) -> Response {
    let site = Fields::parse(&body).get("site");
    let back = format!("/dashboard/sites/{}/themes", view::urlencode(&site));
    reply::or_redirect(&back, &state.chrome(&headers), async {
        auth::require_same_origin(&headers, &state.config.host())?;
        let account = auth::account(&state, &headers, pro_core::Need::Own).await?;
        // The address is all that says the purchases are theirs.
        if !account.is_verified() {
            return Err(ProError::BadRequest("Confirm your email address first. Then we can look for what was bought with it.".into()));
        }
        let shop = pro_billing::theme_shop(&state.live()).ok_or_else(|| ProError::Unavailable("The theme shop cannot be asked at the moment.".into()))?;
        let library = crate::own::themes(&state).await;
        let mut found = Vec::new();
        for order in shop.orders_of(&account.email).await? {
            if let Some(t) = library.iter().find(|t| is_sold_as(t, &order.product)) {
                theme_rights::add(&state.db, &account.id, None, &t.slug, "bought", &order.id).await?;
                if !found.contains(&t.name) {
                    found.push(t.name.clone());
                }
            }
        }
        if found.is_empty() {
            return Ok(redirect_with(&back, Flash::warn(format!("Nothing was bought with {} yet. If you used another address in the shop, tell support.", account.email))));
        }
        pro_db::audit::record(&state.db, &account.actor(), "themes.unlocked", None, Some(&account.id), json!({"themes": found})).await;
        Ok(redirect_with(&back, Flash::ok(format!("Yours: {}.", found.join(", ")))))
    }.await)
}

/// The shop told of a theme that was bought, or given back, while the buyer
/// has an account here. `None` when it is about something else.
pub async fn bought(state: &AppState, order: &pro_billing::Order, back: bool) -> Result<Option<String>> {
    if back {
        return Ok(match theme_rights::take_back(&state.db, &order.id).await? { 0 => None, _ => Some(format!("{} was given back", order.product)) });
    }
    let Some(theme) = crate::own::themes(state).await.into_iter().find(|t| is_sold_as(t, &order.product)) else { return Ok(None) };
    let Some(account) = pro_db::accounts::find_by_email(&state.db, &order.email).await?.filter(|a| a.is_verified()) else { return Ok(None) };
    theme_rights::add(&state.db, &account.id, None, &theme.slug, "bought", &order.id).await?;
    pro_db::audit::record(&state.db, "webhook:polar", "themes.unlocked", None, Some(&account.id), json!({"themes": [theme.name]})).await;
    Ok(Some(format!("{} is unlocked for {}", theme.name, account.id)))
}

/// The paid themes of one subscriber, for staff.
pub async fn rights_part(state: &AppState, account_id: &str, can: bool) -> Result<String> {
    let has = theme_rights::for_account(&state.db, account_id).await?;
    let library = crate::own::themes(state).await;
    let base = format!("/owner/customers/{account_id}/themes");
    let mut out = view::section("Paid themes");
    let rows: String = has.iter().map(|r| view::row("palette", if r.source == "plan" { "blue" } else { "purple" },
        library.iter().find(|t| t.slug == r.theme).map(|t| t.name.as_str()).unwrap_or(&r.theme),
        &esc(&format!("{}, {}", match r.source.as_str() { "plan" => "Chosen from the plan", "bought" => "Bought in the shop", _ => "Given by you" }, view::when(Some(&r.created_at)))),
        &if can { view::action_button(&format!("{base}/{}/remove", r.id), "Take back", "text danger small", Some("Take this theme back?|It stays on their sites, without updates.")) } else { String::new() })).collect();
    if !rows.is_empty() {
        out.push_str(&view::rows(&rows));
    }
    if can {
        let options: String = library.iter().filter(|t| t.price.is_some_and(|p| p > 0) && !has.iter().any(|r| r.theme == t.slug && r.tenant_id.is_none()))
            .map(|t| format!(r#"<option value="{}">{}, ${}</option>"#, attr(&t.slug), esc(&t.name), t.price.unwrap_or(0))).collect();
        if !options.is_empty() {
            out.push_str(&format!(r#"<div class="card padded"><form method="post" action="{base}"><div class="inline-form">{}<button class="btn" type="submit">Give</button></div><p class="hint">For all their sites, with updates.</p></form></div>"#, view::select("theme", "Theme", &options, None, false)));
        }
    }
    Ok(out)
}

/// `POST /owner/customers/{id}/themes`.
pub async fn give(State(state): State<AppState>, headers: HeaderMap, Path(id): Path<String>, body: String) -> Response {
    let back = format!("/owner/customers/{id}/manage");
    reply::or_redirect(&back, &state.chrome(&headers), async {
        auth::require_same_origin(&headers, &state.config.host())?;
        let member = auth::staff_with(&state, &headers, StaffRole::Admin).await?;
        let account = pro_db::accounts::get(&state.db, &id).await?;
        let theme = Fields::parse(&body).get("theme");
        let theme = crate::own::themes(&state).await.into_iter().find(|t| t.slug == theme).ok_or_else(|| ProError::BadRequest("Choose a theme.".into()))?;
        theme_rights::add(&state.db, &account.id, None, &theme.slug, "given", "").await?;
        pro_db::audit::record(&state.db, &format!("staff:{}", member.id), "themes.given", None, Some(&account.id), json!({"theme": theme.name})).await;
        Ok(redirect_with(&back, Flash::ok(format!("{} is theirs.", theme.name))))
    }.await)
}

/// `POST /owner/customers/{id}/themes/{right}/remove`.
pub async fn take(State(state): State<AppState>, headers: HeaderMap, Path((id, right)): Path<(String, String)>) -> Response {
    let back = format!("/owner/customers/{id}/manage");
    reply::or_redirect(&back, &state.chrome(&headers), async {
        auth::require_same_origin(&headers, &state.config.host())?;
        let member = auth::staff_with(&state, &headers, StaffRole::Admin).await?;
        theme_rights::remove(&state.db, &id, &right).await?;
        pro_db::audit::record(&state.db, &format!("staff:{}", member.id), "themes.taken_back", None, Some(&id), json!({})).await;
        Ok(redirect_with(&back, Flash::ok("Taken back.")))
    }.await)
}

/// `POST …/themes/{activate|remove|install|use|update}?name=`.
pub async fn act(
    side: Side,
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((id, what)): Path<(String, String)>,
    axum::extract::Query(query): axum::extract::Query<HashMap<String, String>>,
) -> Response {
    let back = format!("{}/themes", side.site(&id));
    reply::or_redirect(&back, &state.chrome(&headers), async {
        let here = Here::act(&state, &headers, side, &id, StaffRole::Admin).await?;
        here.is_up()?;
        let name = query.get("name").cloned().unwrap_or_default();
        if !library::is_plain_name(&name) {
            return Err(ProError::BadRequest("Choose a theme.".into()));
        }
        let t = &here.tenant;
        let done = match what.as_str() {
            "activate" => format!("The site wears {name} now."),
            "remove" => format!("{name} is removed."),
            "install" | "use" | "update" => {
                let (theme, right) = offered(&state, &here).await?.into_iter().find(|(t, _)| t.slug == name)
                    .ok_or_else(|| ProError::NotFound("That theme is not on offer for this site.".into()))?;
                if !right.allows() {
                    return Err(ProError::PlanLimit { message: format!("{} is not in your plan. Buy it in the shop, or move to a plan that has it.", theme.name), upgrade_url: Some("/dashboard/billing".into()) });
                }
                crate::agent::ask(&state, crate::agent::Ask::InstallTheme { site: t.id.clone(), theme: theme.slug.clone() }).await?;
                if matches!(right, Right::Choice(_)) {
                    theme_rights::add(&state.db, &t.account_id, Some(&t.id), &theme.slug, "plan", "").await?;
                }
                match what.as_str() {
                    "install" => format!("{} is installed.", theme.name),
                    "use" => format!("The site wears {} now.", theme.name),
                    _ => format!("{} is up to date.", theme.name),
                }
            }
            _ => return Err(ProError::NotFound("No such page.".into())),
        };
        let q = view::urlencode(&name);
        match what.as_str() {
            "activate" | "use" => { site::tell(&state, t, &format!("themes/activate?name={q}"), Vec::new()).await?; }
            "remove" => {
                site::tell(&state, t, &format!("themes/remove?name={q}"), Vec::new()).await?;
                // One chosen from the plan leaves its place to another.
                for r in theme_rights::for_account(&state.db, &t.account_id).await?.iter().filter(|r| r.source == "plan" && r.theme == name && r.tenant_id.as_deref() == Some(&t.id)) {
                    theme_rights::remove(&state.db, &t.account_id, &r.id).await?;
                }
            }
            "update" => {
                // The one in use was compiled from the files just replaced.
                let status = site::status(&state, t).await;
                if status.is_ok_and(|s| s.theme == name) {
                    site::tell(&state, t, &format!("themes/activate?name={q}"), Vec::new()).await?;
                }
            }
            _ => {}
        }
        if matches!(what.as_str(), "activate" | "use") {
            pro_db::tenants::set_theme_if_known(&state.db, t, &name).await?;
        }
        here.note(&state, "tenant.theme_changed", json!({"what": what, "theme": name})).await;
        Ok(redirect_with(&back, Flash::ok(done)))
    }.await)
}

/// `POST …/themes/upload`.
pub async fn upload(side: Side, State(state): State<AppState>, headers: HeaderMap, Path(id): Path<String>, mut form: Multipart) -> Response {
    let back = format!("{}/themes", side.site(&id));
    reply::or_redirect(&back, &state.chrome(&headers), async {
        let here = Here::act(&state, &headers, side, &id, StaffRole::Admin).await?;
        here.is_up()?;
        if !may_upload(&state, &here) {
            return Err(ProError::PlanLimit { message: "Uploading your own theme is available on a higher plan.".into(), upgrade_url: Some("/dashboard/billing".into()) });
        }
        let broken = |_| ProError::BadRequest("The upload was interrupted. Please try again.".into());
        let (mut name, mut bytes) = (String::new(), Vec::new());
        while let Some(mut field) = form.next_field().await.map_err(broken)? {
            if field.name() != Some("file") {
                continue;
            }
            name = field.file_name().unwrap_or("theme.zip").to_string();
            while let Some(chunk) = field.chunk().await.map_err(broken)? {
                if bytes.len() + chunk.len() > LARGEST {
                    return Err(ProError::BadRequest("That file is larger than 100 MB.".into()));
                }
                bytes.extend_from_slice(&chunk);
            }
        }
        if bytes.is_empty() {
            return Err(ProError::BadRequest("Choose a file first.".into()));
        }
        let answer = site::tell(&state, &here.tenant, &format!("themes/upload?name={}", view::urlencode(&name)), bytes).await?;
        let theme = answer["theme"].as_str().unwrap_or(&name).to_string();
        here.note(&state, "tenant.theme_changed", json!({"what": "upload", "theme": theme})).await;
        Ok(redirect_with(&back, Flash::ok(format!("{theme} is installed."))))
    }.await)
}

// ---------------------------------------------------------------------------
// Schedule
// ---------------------------------------------------------------------------

/// What the site will do by itself, soonest first.
pub async fn schedule_part(state: &AppState, here: &Here) -> Result<String> {
    if here.tenant.status != TenantStatus::Active {
        return Ok(view::empty("Not right now", "The site has to be up to say what it will do.", None));
    }
    let list = match site::read(state, &here.tenant, "schedule").await {
        Ok(v) => v["upcoming"].as_array().cloned().unwrap_or_default(),
        Err(e) => return Ok(view::banner(BannerKind::Error, &esc(&e.public_message()))),
    };
    if list.is_empty() {
        return Ok(view::empty("Nothing planned", "Scheduled posts, newsletters, reminders and other work with a time appear here.", None));
    }
    let rows: String = list
        .iter()
        .map(|u| {
            let at = u["at"].as_str().unwrap_or("");
            let exact = chrono::DateTime::parse_from_rfc3339(at).map(|t| t.to_utc().format("%-d %b %Y, %H:%M UTC").to_string()).unwrap_or_default();
            let soon = chrono::DateTime::parse_from_rfc3339(at).map(|t| t.to_utc().format("%Y-%m-%dT%H:%M:%SZ").to_string()).unwrap_or_default();
            format!(r#"<tr><td>{}</td><td class="muted">{}</td><td class="wrap">{}</td></tr>"#, esc(&exact), esc(&view::when(Some(&soon))), esc(u["title"].as_str().unwrap_or("")))
        })
        .collect();
    Ok(format!(
        r#"{}<p class="hint">The site is started in time for each of these, even when nobody visits. Change them in the site’s admin.</p>"#,
        view::table(&["When", "", "What"], &rows)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn theme(slug: &str, name: &str, price: Option<i64>) -> Theme {
        Theme { slug: slug.into(), name: name.into(), kind: String::new(), price, version: "1.0.0".into(), has_demo: true, dir: Default::default() }
    }

    fn has(theme: &str, site: Option<&str>, source: &str) -> ThemeRight {
        ThemeRight { id: "r".into(), account_id: "a".into(), tenant_id: site.map(Into::into), theme: theme.into(), source: source.into(), reference: String::new(), created_at: String::new() }
    }

    #[test]
    fn a_paid_theme_needs_a_plan_or_a_purchase() {
        let (halogen, trug) = (theme("halogen", "Halogen", Some(149)), theme("trug", "Trug", Some(149)));
        let plan = |n| pro_core::Plan { paid_themes: n, ..pro_core::Plan::open("p", "P") };
        assert_eq!(right(&theme("a", "A", Some(0)), "s", None, &[]), Right::Free);
        assert_eq!(right(&halogen, "s", Some(&plan(0)), &[]), Right::Locked);
        assert_eq!(right(&halogen, "s", Some(&plan(-1)), &[]), Right::Plan);
        assert_eq!(right(&halogen, "s", Some(&plan(1)), &[]), Right::Choice(1));
        assert_eq!(right(&halogen, "s", Some(&plan(0)), &[has("halogen", None, "bought")]), Right::Theirs);
        let chosen = [has("halogen", Some("s"), "plan"), has("trug", Some("s"), "plan")];
        assert_eq!(right(&halogen, "s", Some(&plan(1)), &chosen), Right::Plan);
        assert_eq!(right(&trug, "s", Some(&plan(1)), &chosen), Right::Locked, "a smaller plan keeps the first");
        assert_eq!(right(&trug, "other", Some(&plan(1)), &chosen), Right::Choice(1), "each site chooses for itself");
    }

    #[test]
    fn a_product_in_the_shop_is_known_by_the_name_of_its_theme() {
        let t = theme("halogen", "Halogen", Some(149));
        for yes in ["Halogen", "halogen theme", "Halogen - eyewear store", "Halogen: a store"] {
            assert!(is_sold_as(&t, yes), "{yes}");
        }
        for no in ["Halogenic", "Halogen for Ghost", "The Halogen", ""] {
            assert!(!is_sold_as(&t, no), "{no}");
        }
        assert!(!is_sold_as(&theme("a", "Halogen", Some(0)), "Halogen"));
    }
}
