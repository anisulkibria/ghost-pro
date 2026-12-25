//! The theme library, and putting themes on show.
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap};
use axum::response::{IntoResponse, Response};
use pro_core::{ProError, Purpose, Result, StaffRole, Tenant, TenantStatus};
use pro_db::tenants::Filter;
use pro_provision::build::{Content, Setup};
use std::collections::HashMap;

use crate::auth;
use crate::console::{shell, Tab};
use crate::own::{self, Wanted};
use crate::reply::{self, redirect_with};
use crate::state::AppState;
use crate::view::{self, attr, esc, Flash};

/// The demo of each theme, if it has one.
async fn demos(state: &AppState) -> Result<HashMap<String, Tenant>> {
    let list = pro_db::tenants::find(
        &state.db,
        Filter { own: Some(true), purpose: Some(Purpose::Demo), ..Default::default() },
        5_000,
        0,
    )
    .await?;
    Ok(list
        .into_iter()
        .filter(|t| !matches!(t.status, TenantStatus::Deleted | TenantStatus::PendingDeletion))
        .map(|t| (t.theme.clone(), t))
        .collect())
}

pub async fn library(State(state): State<AppState>, headers: HeaderMap, Query(query): Query<HashMap<String, String>>) -> Response {
    let chrome = state.chrome(&headers);
    reply::or_page_or_signin("/owner/signin", &chrome, async {
        let member = auth::staff(&state, &headers).await?;
        let can_write = member.can(StaffRole::Admin);
        let themes = own::themes(&state).await;
        let demos = demos(&state).await?;
        let show = query.get("show").map(String::as_str).unwrap_or("");
        let missing = themes.iter().filter(|t| t.has_demo && !demos.contains_key(&t.slug)).count();
        let old = themes.iter().filter(|t| demos.get(&t.slug).is_some_and(|d| outdated(d, &t.version))).count();

        let mut cards = String::new();
        let mut addresses = Vec::new();
        let mut waiting = false;
        for t in &themes {
            let demo = demos.get(&t.slug);
            let keep = match show {
                "demo" => demo.is_some(),
                "missing" => demo.is_none(),
                "old" => demo.is_some_and(|d| outdated(d, &t.version)),
                _ => true,
            };
            if !keep {
                continue;
            }
            let price = match t.price { Some(0) => "Free".to_string(), Some(n) => format!("${n}"), None => "No price".into() };
            let (state_line, buttons) = match demo {
                Some(d) => {
                    waiting |= d.status == TenantStatus::Provisioning;
                    let origin = state.config.public_origin(&own::host_of(&state, d).await?);
                    addresses.push(format!("{}\t{origin}/", t.slug));
                    let line = match d.status {
                        TenantStatus::Provisioning => "Being built".to_string(),
                        TenantStatus::Failed => "Building failed".into(),
                        _ if outdated(d, &t.version) => format!("Demo of version {}, now {}", Setup::of(d).theme_version, t.version),
                        _ => "On show".into(),
                    };
                    (line, format!(
                        r#"<a class="btn small tonal" href="{}" target="_blank" rel="noopener">See the demo</a><a class="btn small text" href="/owner/sites/{}">Manage</a>"#,
                        attr(&origin), attr(&d.id)
                    ))
                }
                None if !t.has_demo => ("Has no demo content".into(), String::new()),
                None => ("Not on show".into(), if can_write { view::action_button(&format!("/owner/themes/{}/demo", t.slug), "Create demo", "small", None) } else { String::new() }),
            };
            cards.push_str(&format!(
                r#"<article class="theme-card"><a class="shot" href="/owner/mine/new?theme={slug}" title="Use {name} for a new site">{shot}</a>
<div class="about"><b>{name}</b><span class="price">{price}</span><span class="kind">{kind}</span><span class="line">{state_line}</span></div>
<div class="do">{buttons}</div></article>"#,
                slug = attr(&t.slug),
                name = esc(&t.name),
                shot = if t.screenshot(false).is_some() { format!(r#"<img src="/owner/themes/{}/shot" alt="" loading="lazy" width="320" height="200">"#, attr(&t.slug)) } else { String::new() },
                kind = esc(&t.kind),
                state_line = esc(&state_line),
            ));
        }

        let tab = |key: &str, label: &str, n: usize| (if key.is_empty() { "/owner/themes".to_string() } else { format!("/owner/themes?show={key}") }, label.to_string(), Some(n as i64), show == key);
        let mut actions = r#"<a class="btn text" href="/owner/settings/demos">Demo settings</a>"#.to_string();
        if can_write && missing > 0 {
            actions.push_str(&view::action_button("/owner/themes/demos", &format!("Create {missing} missing demo{}", if missing == 1 { "" } else { "s" }), "",
                Some(&format!("Create {missing} demos?|Each is a site of its own, built one or two at a time. It takes a few seconds for each."))));
        }
        if can_write && old > 0 {
            actions.push_str(&view::action_button("/owner/themes/refresh", &format!("Update {old} demo{}", if old == 1 { "" } else { "s" }), "tonal", None));
        }
        let mut body = view::page_head("Themes", "The themes this platform can put on a site, and which are on show.", &actions);
        if waiting {
            body.push_str(r#"<meta http-equiv="refresh" content="6">"#);
        }
        body.push_str(&view::seg_bar(&[
            tab("", "All", themes.len()),
            tab("demo", "On show", themes.iter().filter(|t| demos.contains_key(&t.slug)).count()),
            tab("missing", "Not on show", themes.iter().filter(|t| !demos.contains_key(&t.slug)).count()),
            tab("old", "Out of date", old),
        ]));
        body.push_str(&if themes.is_empty() {
            view::empty("No themes found", "Point paths.themeSource in pro.json at a folder of themes.", None)
        } else {
            format!(r#"<div class="theme-cards">{cards}</div>"#)
        });
        if !addresses.is_empty() {
            body.push_str(&format!(
                r#"<details class="card padded ssl-upload"><summary><span class="body"><b>Addresses of the demos</b><span class="hint">For linking to them from the theme shop: one line each, theme and address.</span></span>{}</summary><textarea class="mono wide" rows="10" readonly aria-label="Addresses of the demos">{}</textarea></details>"#,
                view::svg("add"), esc(&addresses.join("\n"))
            ));
        }
        Ok(shell(&state, chrome.theme, "Themes", Tab::Themes, &member, Flash::from_query(&query).as_ref(), &body))
    }.await)
}

/// A demo built with an older version of its theme.
fn outdated(demo: &Tenant, version: &str) -> bool {
    demo.status == TenantStatus::Active && Setup::of(demo).theme_version != version
}

/// `GET /owner/themes/{slug}/shot`.
pub async fn shot(State(state): State<AppState>, headers: HeaderMap, Path(slug): Path<String>) -> Response {
    let chrome = state.chrome(&headers);
    match async {
        auth::staff(&state, &headers).await?;
        let theme = own::themes(&state).await.into_iter().find(|t| t.slug == slug);
        let file = theme.and_then(|t| t.screenshot(false)).ok_or_else(|| ProError::NotFound("No picture.".into()))?;
        let kind = match file.extension().and_then(|e| e.to_str()) {
            Some("png") => "image/png",
            Some("jpg") => "image/jpeg",
            _ => "image/webp",
        };
        Ok::<_, ProError>((kind, tokio::fs::read(&file).await?))
    }
    .await
    {
        Ok((kind, bytes)) => (
            [(header::CONTENT_TYPE, kind), (header::CACHE_CONTROL, "private, max-age=86400")],
            bytes,
        )
            .into_response(),
        Err(e) => reply::error_page(&chrome, &e),
    }
}

/// Queue a demo of one theme.
async fn create(state: &AppState, theme: &pro_provision::library::Theme, actor: &str) -> Result<Tenant> {
    let zone = state.live().demo_zone();
    own::start(
        state,
        Wanted {
            title: theme.name.clone(),
            // With no zone of their own the demos share names with every
            // other site, so theirs say what they are.
            slug: if zone.is_some() { theme.slug.clone() } else { own::free_slug(state, &format!("{}-demo", theme.slug)).await? },
            purpose: Some(Purpose::Demo),
            theme: theme.slug.clone(),
            content: Content::ThemeDemo,
            owner_name: "Theme demos".into(),
            owner_email: "demos@platform.invalid".into(),
            noindex: true,
            ..Default::default()
        },
        actor,
    )
    .await
}

pub async fn create_one(State(state): State<AppState>, headers: HeaderMap, Path(slug): Path<String>) -> Response {
    let back = "/owner/themes";
    let chrome = state.chrome(&headers);
    reply::or_redirect(back, &chrome, async {
        auth::require_same_origin(&headers, &state.config.host())?;
        let member = auth::staff_with(&state, &headers, StaffRole::Admin).await?;
        let theme = own::themes(&state).await.into_iter().find(|t| t.slug == slug)
            .ok_or_else(|| ProError::NotFound("No such theme.".into()))?;
        if demos(&state).await?.contains_key(&theme.slug) {
            return Err(ProError::Conflict(format!("{} is on show already.", theme.name)));
        }
        let tenant = create(&state, &theme, &format!("staff:{}", member.id)).await?;
        Ok(redirect_with(&format!("/owner/sites/{}", tenant.id), Flash::ok(format!("Building the demo of {}.", theme.name))))
    }.await)
}

pub async fn create_missing(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let back = "/owner/themes";
    let chrome = state.chrome(&headers);
    reply::or_redirect(back, &chrome, async {
        auth::require_same_origin(&headers, &state.config.host())?;
        let member = auth::staff_with(&state, &headers, StaffRole::Admin).await?;
        let have = demos(&state).await?;
        let (mut made, mut problems) = (0, Vec::new());
        for theme in own::themes(&state).await.iter().filter(|t| t.has_demo && !have.contains_key(&t.slug)) {
            match create(&state, theme, &format!("staff:{}", member.id)).await {
                Ok(_) => made += 1,
                Err(e) => problems.push(format!("{}: {}", theme.name, e.public_message())),
            }
        }
        let message = format!("Building {made} demo{}.", if made == 1 { "" } else { "s" });
        Ok(redirect_with(back, if problems.is_empty() { Flash::ok(message) } else {
            Flash::warn(format!("{message} Not made: {}", problems.into_iter().take(5).collect::<Vec<_>>().join("; ")))
        }))
    }.await)
}

/// Rebuild every demo whose theme has a newer version.
pub async fn refresh(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let back = "/owner/themes";
    let chrome = state.chrome(&headers);
    reply::or_redirect(back, &chrome, async {
        auth::require_same_origin(&headers, &state.config.host())?;
        auth::staff_with(&state, &headers, StaffRole::Admin).await?;
        let have = demos(&state).await?;
        let mut n = 0;
        for theme in own::themes(&state).await {
            if let Some(demo) = have.get(&theme.slug).filter(|d| outdated(d, &theme.version)) {
                pro_db::jobs::enqueue_unique(&state.db, "rebuild_demo", Some(&demo.id), serde_json::json!({})).await?;
                n += 1;
            }
        }
        Ok(redirect_with(back, Flash::ok(format!("Updating {n} demo{}.", if n == 1 { "" } else { "s" }))))
    }.await)
}

// ---------------------------------------------------------------------------
// The jobs behind it
// ---------------------------------------------------------------------------

fn builder<'a>(state: &'a AppState, tenant: &Tenant) -> Result<pro_provision::build::Builder<'a>> {
    let live = state.live();
    Ok(pro_provision::build::Builder {
        db: &state.db,
        config: &state.config,
        supervisor: &state.supervisor,
        mail: live.mail(),
        plan: live.plan_for(tenant).ok_or_else(|| ProError::Config("this site's plan is not in the catalogue".into()))?,
        demo: live.demo_block(tenant),
    })
}

/// Build one of the owner's sites. Never tried again by itself: what went
/// wrong is on the site's page, with a button.
pub async fn build_job(state: &AppState, tenant: &Tenant) -> Result<()> {
    if !matches!(tenant.status, TenantStatus::Provisioning) {
        return Ok(());
    }
    let _ = builder(state, tenant)?.run(tenant).await;
    pro_db::tenants::set_next_wake(&state.db, &tenant.id, None).await?;
    state.hosts.invalidate_all();
    state.certs.nudge.notify_one();
    let _ = crate::site::measure(state, tenant).await;
    Ok(())
}

pub async fn reset_job(state: &AppState, tenant: &Tenant) -> Result<()> {
    if !tenant.is_demo() || tenant.status != TenantStatus::Active {
        return Ok(());
    }
    pro_provision::build::reset(&state.db, &state.config, &state.supervisor, tenant).await
}

/// Start a demo over, with the theme and its demo content as they are now.
pub async fn rebuild_job(state: &AppState, tenant: &Tenant) -> Result<()> {
    if !tenant.is_demo() || !matches!(tenant.status, TenantStatus::Active | TenantStatus::Failed) {
        return Ok(());
    }
    let theme = pro_provision::library::theme(&state.config, state.supervisor.binary(), &tenant.theme).await?;
    let mut setup = Setup::of(tenant);
    setup.done.clear();
    setup.error.clear();
    setup.theme_name = theme.name;
    setup.price = theme.price;
    setup.seal_password(&state.config, &tenant.id, &pro_core::ids::secret_token())?;
    state.supervisor.stop(&tenant.id).await?;
    let dir = state.config.tenant_dir(&tenant.id);
    if dir.exists() {
        tokio::fs::remove_dir_all(&dir).await?;
    }
    pro_db::tenants::set_setup(&state.db, &tenant.id, &serde_json::to_string(&setup)?).await?;
    pro_db::tenants::set_status(&state.db, &tenant.id, TenantStatus::Provisioning).await?;
    build_job(state, &pro_db::tenants::get(&state.db, &tenant.id).await?).await
}

/// Once a day: put back the demos somebody has been to since the last time.
pub async fn daily_resets(state: &AppState) -> Result<()> {
    if !state.live().demo_resets_daily() {
        return Ok(());
    }
    let day_ago = pro_core::days_from_now(-1);
    for demo in demos(state).await?.into_values() {
        let since = demo.reset_at.clone().unwrap_or_default();
        let visited = demo.last_request_at.as_deref().is_some_and(|at| at > since.as_str());
        if demo.status == TenantStatus::Active && visited && since < day_ago {
            pro_db::jobs::enqueue_unique(&state.db, "reset_demo", Some(&demo.id), serde_json::json!({})).await?;
        }
    }
    Ok(())
}

/// After the demo settings change, every demo is told.
pub async fn sync_job(state: &AppState) -> Result<()> {
    for demo in demos(state).await?.into_values().filter(|d| d.status == TenantStatus::Active) {
        let block = state.live().demo_block(&demo);
        let dir = state.config.tenant_dir(&demo.id);
        let changed = pro_provision::config_file::update(&dir, &state.config.tenants.env, |body| {
            pro_provision::config_file::set_demo(body, block)
        })
        .await?;
        if changed && state.supervisor.is_running(&demo.id) {
            state.supervisor.restart(&demo).await?;
        }
    }
    Ok(())
}
