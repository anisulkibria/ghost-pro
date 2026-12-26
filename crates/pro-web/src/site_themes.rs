//! The Themes tab of a site, and its Schedule.
//!
//! The site is asked what it has and told what to wear; only the files of a
//! library theme are put in place from here. The site is started for it.
use axum::extract::{Multipart, Path, State};
use axum::http::HeaderMap;
use axum::response::Response;
use pro_core::{ProError, Result, StaffRole, TenantStatus};
use pro_provision::library::{self, Theme};
use serde_json::{json, Value};
use std::collections::HashMap;

use crate::here::{Here, Side};
use crate::reply::{self, redirect_with};
use crate::site;
use crate::state::AppState;
use crate::view::{self, attr, esc, BannerKind, Flash, PillKind};

/// What the CMS takes in one upload.
const LARGEST: usize = 100 * 1024 * 1024;

/// The library themes somebody may put on this site: all of them for the
/// owner, the free ones for a subscriber.
async fn offered(state: &AppState, here: &Here) -> Vec<Theme> {
    let allowed = state.live().plan_for(&here.tenant).map(|p| p.theme_allowlist).unwrap_or_default();
    crate::own::themes(state)
        .await
        .into_iter()
        .filter(|t| here.is_owner_side() || (t.is_free() && (allowed.is_empty() || allowed.contains(&t.slug))))
        .collect()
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
    let library = offered(state, here).await;
    let name = |t: &Value| t["name"].as_str().unwrap_or("").to_string();
    let act = |what: &str, theme: &str, label: &str, class: &str, ask: Option<&str>| {
        view::action_button(&format!("{base}/themes/{what}?name={}", view::urlencode(theme)), label, class, ask)
    };

    let mut rows = String::new();
    for t in &installed {
        let slug = name(t);
        let (active, version) = (t["active"].as_bool() == Some(true), t["version"].as_str().unwrap_or(""));
        let known = library.iter().find(|l| l.slug == slug);
        let newer = known.filter(|l| !l.version.is_empty() && l.version != version);
        rows.push_str(&format!(
            r#"<tr><td><span class="lead">{title}</span> {pill}{problem}</td><td class="muted">{version}{newer}</td><td class="end">{buttons}</td></tr>"#,
            title = esc(known.map(|l| l.name.as_str()).unwrap_or(&slug)),
            pill = if active { view::status_pill("In use", PillKind::Ok) } else { String::new() },
            problem = t["problem"].as_str().map(|p| format!(r#"<span class="sub bad">{}</span>"#, esc(p))).unwrap_or_default(),
            version = esc(version),
            newer = newer.map(|l| format!(r#"<span class="sub">{} is out</span>"#, esc(&l.version))).unwrap_or_default(),
            buttons = if !can { String::new() } else {
                format!("{}{}{}",
                    if active { String::new() } else { act("activate", &slug, "Use it", "tonal small", None) },
                    newer.map(|_| act("update", &slug, "Update", "outlined small", Some("Update this theme?|Its files are replaced. Changes made to them on this site are lost; the settings you chose for it stay."))).unwrap_or_default(),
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

    let more: Vec<&Theme> = library.iter().filter(|l| !installed.iter().any(|t| name(t) == l.slug)).collect();
    if can && !more.is_empty() {
        out.push_str(&view::section(if here.is_owner_side() { "From the library" } else { "Free themes" }));
        let shots = if here.is_owner_side() { "/owner/themes" } else { "/dashboard/themes" };
        let cards: String = more
            .iter()
            .map(|t| format!(
                r#"<article class="theme-card"><span class="shot">{shot}</span><div class="about"><b>{name}</b><span class="price">{price}</span><span class="kind">{kind}</span></div><div class="do">{use_it}{install}</div></article>"#,
                shot = if t.screenshot(false).is_some() { format!(r#"<img src="{shots}/{}/shot" alt="" loading="lazy" width="320" height="200">"#, attr(&t.slug)) } else { String::new() },
                name = esc(&t.name),
                price = match t.price { Some(0) => "Free".to_string(), Some(n) => format!("${n}"), None => String::new() },
                kind = esc(&t.kind),
                use_it = act("use", &t.slug, "Install and use", "small", None),
                install = act("install", &t.slug, "Only install", "text small", None),
            ))
            .collect();
        out.push_str(&format!(r#"<div class="theme-cards">{cards}</div>"#));
    }
    Ok(out)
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
                let theme = offered(&state, &here).await.into_iter().find(|t| t.slug == name)
                    .ok_or_else(|| ProError::NotFound("That theme is not on offer for this site.".into()))?;
                crate::agent::ask(&state, crate::agent::Ask::InstallTheme { site: t.id.clone(), theme: theme.slug.clone() }).await?;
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
            "remove" => { site::tell(&state, t, &format!("themes/remove?name={q}"), Vec::new()).await?; }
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
