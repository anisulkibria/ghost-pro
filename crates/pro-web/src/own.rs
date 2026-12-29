//! The owner's own sites: websites, theme demos and test sites, with no
//! customer, subscription, trial or payment anywhere near them.
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::response::Response;
use pro_core::{ProError, Purpose, Result, StaffRole, Tenant, TenantStatus};
use pro_db::tenants::{Filter, Own};
use pro_provision::build::{Content, Setup, SAMPLES};
use pro_provision::library::{self, Theme};
use std::collections::HashMap;

use crate::auth;
use crate::console::{shell, Tab};
use crate::reply::{self, redirect_with};
use crate::state::AppState;
use crate::view::{self, attr, esc, Flash, PillKind};

pub async fn themes(state: &AppState) -> Vec<Theme> {
    library::themes(&state.config, &state.supervisor.binary()).await
}

/// The hostname a site answers on: its own domain once it has one, or the
/// website it stands in.
pub async fn host_of(state: &AppState, tenant: &Tenant) -> Result<String> {
    Ok(pro_db::fronts::address_of(&state.db, &tenant.id)
        .await?
        .unwrap_or_else(|| state.config.tenant_host(&tenant.slug)))
}

pub fn pill(state: &AppState, tenant: &Tenant) -> String {
    match tenant.status {
        TenantStatus::Active if state.supervisor.is_running(&tenant.id) => view::status_pill("Running", PillKind::Ok),
        TenantStatus::Active => view::status_pill("Asleep", PillKind::Idle),
        other => view::tenant_pill(other),
    }
}

// ---------------------------------------------------------------------------
// The list
// ---------------------------------------------------------------------------

pub async fn list(State(state): State<AppState>, headers: HeaderMap, Query(query): Query<HashMap<String, String>>) -> Response {
    let chrome = state.chrome(&headers);
    reply::or_page_or_signin("/owner/signin", &chrome, async {
        let member = auth::staff(&state, &headers).await?;
        let purpose = query.get("purpose").and_then(|p| Purpose::parse(p));
        let search = query.get("q").map(String::as_str).unwrap_or("");
        let all = pro_db::tenants::find(&state.db, Filter { own: Some(true), ..Default::default() }, 2_000, 0).await?;
        let all: Vec<&Tenant> = all.iter().filter(|t| t.status != TenantStatus::Deleted).collect();
        let shown = pro_db::tenants::find(
            &state.db,
            Filter { own: Some(true), purpose, search: Some(search), ..Default::default() },
            2_000,
            0,
        )
        .await?;
        let shown: Vec<&Tenant> = shown.iter().filter(|t| t.status != TenantStatus::Deleted).collect();

        let href = |p: &str| if p.is_empty() { "/owner/mine".to_string() } else { format!("/owner/mine?purpose={p}") };
        let mut tabs = vec![(href(""), "All".to_string(), Some(all.len() as i64), purpose.is_none())];
        for p in Purpose::ALL {
            let n = all.iter().filter(|t| t.purpose == Some(p)).count() as i64;
            let label = match p { Purpose::Website => "Websites", Purpose::Demo => "Theme demos", Purpose::Test => "Test sites" };
            tabs.push((href(p.as_str()), label.into(), Some(n), purpose == Some(p)));
        }

        let head = view::page_head(
            "My sites",
            "Your own websites, demos and test sites. Nothing here is billed.",
            &if member.can(StaffRole::Admin) {
                format!(r#"<a class="btn text" href="/owner/themes">Themes</a><a class="btn" href="/owner/mine/new">{} New site</a>"#, view::svg("add"))
            } else { String::new() },
        );
        let table = if shown.is_empty() {
            if all.is_empty() {
                view::empty("No sites of your own yet", "Install Vuuut for a website of yours, or put a theme on show.", Some(("New site", "/owner/mine/new")))
            } else {
                view::empty("No sites match", "Try a different filter or search.", None)
            }
        } else {
            bulk_table(&state, &shown, member.can(StaffRole::Admin), "/owner/mine", true).await?
        };
        let body = format!("{head}{}{}{table}", view::seg_bar(&tabs), view::search_form("/owner/mine", search, "Search by name, address, theme or label"));
        Ok(shell(&state, chrome.theme, "My sites", Tab::Mine, &member, Flash::from_query(&query).as_ref(), &body))
    }.await)
}

/// A table of sites with a box to tick each, and what can be done with the
/// ticked ones. Works without any script: it is one form.
pub async fn bulk_table(state: &AppState, sites: &[&Tenant], can_write: bool, back: &str, own: bool) -> Result<String> {
    let mut rows = String::new();
    for t in sites {
        let host = host_of(state, t).await?;
        let kind = match (own, t.purpose) {
            (true, Some(p)) => esc(p.label()),
            (true, None) => String::new(),
            _ => format!("{}{}", esc(&state.live().plan_for(t).map(|p| p.name).unwrap_or_else(|| t.plan_slug.clone())), match t.billing_mode {
                pro_core::BillingMode::Complimentary => r#"<span class="sub">Free of charge</span>"#,
                _ => "",
            }),
        };
        rows.push_str(&format!(
            r#"<tr>{pick}<td><a class="lead" href="/owner/sites/{id}">{name}</a><span class="sub mono">{address}</span></td>
<td>{pill}</td><td>{kind}</td><td>{theme}{labels}</td><td class="num">{storage}</td><td class="muted">{seen}</td></tr>"#,
            pick = if can_write { format!(r#"<td class="pick"><input type="checkbox" name="site" value="{}" aria-label="Choose {}"></td>"#, attr(&t.id), attr(&t.name)) } else { String::new() },
            id = attr(&t.id),
            name = esc(&t.name),
            address = esc(&state.config.public_authority(&host)),
            pill = pill(state, t),
            theme = esc(&t.theme),
            labels = if t.labels.is_empty() { String::new() } else { format!(r#"<span class="sub">{}</span>"#, esc(&t.labels)) },
            storage = esc(&pro_core::plans::bytes_display(t.storage_bytes)),
            seen = esc(&view::when(t.last_request_at.as_deref())),
        ));
    }
    let heads: &[&str] = if can_write {
        &["", "Site", "Status", if own { "Kind" } else { "Plan" }, "Theme", "num:Storage", "Last visit"]
    } else {
        &["Site", "Status", if own { "Kind" } else { "Plan" }, "Theme", "num:Storage", "Last visit"]
    };
    let table = view::table(heads, &rows);
    if !can_write {
        return Ok(table);
    }
    let mut actions = vec![("restart", "Restart"), ("backup", "Back up"), ("label", "Add a label")];
    if own {
        actions.extend([("reset", "Reset to the clean copy"), ("rebuild", "Rebuild with the current theme"), ("delete", "Delete")]);
    }
    // What is on the page is what "every site in this list" means, filters and
    // all, so the list itself travels with the form.
    let listed: String = sites.iter().map(|t| format!(r#"<input type="hidden" name="listed" value="{}">"#, attr(&t.id))).collect();
    let options: String = actions.iter().map(|(v, l)| format!(r#"<option value="{v}">{l}</option>"#)).collect();
    Ok(format!(
        r#"<form method="post" action="/owner/bulk"><input type="hidden" name="back" value="{back}">{listed}
{table}
<div class="card padded bulk"><div class="inline-form">{which}{what}{label}<button class="btn" type="submit">Apply</button></div>
{own_only}</div></form>"#,
        back = attr(back),
        own_only = if own { r#"<label class="tick"><input type="checkbox" name="sure" value="1"> Yes, delete them, when the action is “Delete”</label>
<p class="hint">Websites and test sites are kept for 30 days first. A demo goes at once, as it can be made again from its theme.</p>"# } else { "" },
        which = view::select("which", "Apply to", r#"<option value="ticked">Ticked sites</option><option value="all">Every site in this list</option>"#, None, false),
        what = view::select("what", "Action", &options, None, false),
        label = view::field("label", "Label, for “Add a label”", "text", "", None, false),
    ))
}

/// `POST /owner/bulk`.
pub async fn bulk(State(state): State<AppState>, headers: HeaderMap, body: String) -> Response {
    let pairs: Vec<(String, String)> = form_urlencoded::parse(body.as_bytes()).into_owned().collect();
    let one = |k: &str| pairs.iter().find(|(a, _)| a == k).map(|(_, v)| v.trim().to_string()).unwrap_or_default();
    let mine = one("back") != "/owner/sites";
    let back = if mine { "/owner/mine" } else { "/owner/sites" };
    let chrome = state.chrome(&headers);
    reply::or_redirect(back, &chrome, async {
        auth::require_same_origin(&headers, &state.config.host())?;
        let member = auth::staff_with(&state, &headers, StaffRole::Admin).await?;
        let list = pro_db::tenants::find(&state.db, Filter { own: Some(mine), ..Default::default() }, 5_000, 0).await?;
        let from = if one("which") == "all" { "listed" } else { "site" };
        let wanted: Vec<&str> = pairs.iter().filter(|(k, _)| k == from).map(|(_, v)| v.as_str()).collect();
        let chosen: Vec<&Tenant> = list
            .iter()
            .filter(|t| !matches!(t.status, TenantStatus::Deleted | TenantStatus::Provisioning))
            .filter(|t| wanted.contains(&t.id.as_str()))
            .collect();
        if chosen.is_empty() {
            return Err(ProError::BadRequest("Tick the sites first, or choose “Every site in this list”.".into()));
        }
        let what = one("what");
        let label = one("label").replace(',', " ");
        if what == "delete" && one("sure").is_empty() {
            return Err(ProError::BadRequest("Tick “Yes, delete them” to delete the chosen sites.".into()));
        }
        let mut n = 0;
        for t in &chosen {
            match what.as_str() {
                "restart" | "backup" | "reset" | "rebuild" => {
                    if matches!(what.as_str(), "reset" | "rebuild") && !t.is_demo() {
                        continue;
                    }
                    let (kind, payload) = match what.as_str() {
                        "restart" => ("restart_site", serde_json::json!({})),
                        "backup" => ("backup_tenant", serde_json::json!({"reason": "manual"})),
                        "reset" => ("reset_demo", serde_json::json!({})),
                        _ => ("rebuild_demo", serde_json::json!({})),
                    };
                    pro_db::jobs::enqueue_unique(&state.db, kind, Some(&t.id), payload).await?;
                }
                "label" => {
                    if label.trim().is_empty() {
                        return Err(ProError::BadRequest("Write the label to add.".into()));
                    }
                    let mut labels: Vec<&str> = t.labels.split(',').map(str::trim).filter(|l| !l.is_empty()).collect();
                    if !labels.contains(&label.trim()) {
                        labels.push(label.trim());
                    }
                    pro_db::tenants::set_options(&state.db, &t.id, t.always_on, t.noindex, &labels.join(", ")).await?;
                }
                // Customers' sites are never deleted from a list.
                "delete" if t.status == TenantStatus::PendingDeletion => continue,
                "delete" if mine => delete_one(&state, t, &format!("staff:{}", member.id)).await?,
                _ => return Err(ProError::BadRequest("Choose what to do.".into())),
            }
            n += 1;
        }
        pro_db::audit::record(&state.db, &format!("staff:{}", member.id), "tenant.bulk", None, None,
            serde_json::json!({"action": what, "sites": n})).await;
        let done = match what.as_str() {
            "label" => "Labelled",
            "delete" => "Scheduled for deletion:",
            _ => "Queued for",
        };
        Ok(redirect_with(back, Flash::ok(format!("{done} {n} site{}.", if n == 1 { "" } else { "s" }))))
    }.await)
}

async fn delete_one(state: &AppState, t: &Tenant, actor: &str) -> Result<()> {
    let nothing = t.status == TenantStatus::Failed && !crate::agent::files(state, t).await?.1;
    if nothing || t.is_demo() {
        // Never came to anything, or can be made again from its theme.
        pro_db::tenants::schedule_deletion(&state.db, &t.id, 0).await?;
        pro_db::jobs::enqueue_unique(&state.db, "delete_tenant", Some(&t.id), serde_json::json!({})).await?;
    } else {
        pro_db::tenants::schedule_deletion(&state.db, &t.id, 30).await?;
        state.supervisor.stop(&t.id).await?;
    }
    pro_db::audit::record(&state.db, actor, "tenant.deletion_scheduled", Some(&t.id), None, serde_json::json!({"slug": t.slug})).await;
    Ok(())
}

// ---------------------------------------------------------------------------
// A new one
// ---------------------------------------------------------------------------

pub async fn new_form(State(state): State<AppState>, headers: HeaderMap, Query(query): Query<HashMap<String, String>>) -> Response {
    let chrome = state.chrome(&headers);
    reply::or_page_or_signin("/owner/signin", &chrome, async {
        let member = auth::staff_with(&state, &headers, StaffRole::Admin).await?;
        let mut themes = themes(&state).await;
        let chosen = query.get("theme").map(String::as_str).unwrap_or("wayletter");
        // The chosen one first, so that it is in sight when the page opens.
        themes.sort_by_key(|t| t.slug != chosen);
        let purpose = query.get("purpose").and_then(|p| Purpose::parse(p)).unwrap_or(Purpose::Website);
        let live = state.live();

        let purposes: String = [
            (Purpose::Website, "A site of your own, kept until you delete it."),
            (Purpose::Demo, "A theme on show. Visitors can open the admin and change nothing, and it goes back to a clean copy every day."),
            (Purpose::Test, "For trying something out."),
        ]
        .iter()
        .map(|(p, about)| format!(
            r#"<label class="choice"><input type="radio" name="purpose" value="{v}"{on}><span><b>{l}</b><span>{about}</span></span></label>"#,
            v = p.as_str(), l = p.label(), on = view::flag("checked", *p == purpose),
        ))
        .collect();

        let gallery: String = themes
            .iter()
            .map(|t| format!(
                r#"<label class="theme-pick"><input type="radio" name="theme" value="{slug}"{on}>
<span class="shot">{shot}</span><b>{name}</b><span>{kind}</span></label>"#,
                slug = attr(&t.slug),
                on = view::flag("checked", t.slug == chosen),
                shot = if t.screenshot(false).is_some() { format!(r#"<img src="/owner/themes/{}/shot" alt="" loading="lazy" width="320" height="200">"#, attr(&t.slug)) } else { String::new() },
                name = esc(&t.name),
                kind = esc(&t.kind),
            ))
            .collect();

        let sources = pro_db::tenants::find(&state.db, Filter { own: Some(true), status: Some(TenantStatus::Active), ..Default::default() }, 500, 0).await?;
        // The rest is as it was, when the form came back with a mistake in it.
        let get = |k: &str| query.get(k).map(String::as_str).unwrap_or("");
        let back = query.contains_key("content");
        let or = |k: &str, new: &str| if back { get(k).to_string() } else { new.to_string() };
        let copies: String = sources
            .iter()
            .map(|t| format!(r#"<option value="{}"{}>{}</option>"#, attr(&t.id), view::flag("selected", get("copy_of") == t.id), esc(&t.name)))
            .collect();
        let sampled: Vec<&str> = get("sample").split(',').collect();
        let samples: String = SAMPLES
            .iter()
            .map(|(key, label, _)| format!(r#"<label class="tick"><input type="checkbox" name="sample" value="{key}"{}> {label}</label>"#, view::flag("checked", sampled.contains(key))))
            .collect();
        let zone = state.config.subdomain_base.trim_matches('.').to_string();
        let demo_zone = live.demo_zone();

        let ready = |kind: &str, id: &str, line: String| format!(
            r#"<label class="choice"><input type="radio" name="content" value="{kind}"{}><span><b>{}</b><span>{line}</span></span></label><input type="hidden" name="{kind}" value="{}">"#,
            view::flag("checked", matches!(get("content"), "" | "upload" | "backup")),
            if kind == "upload" { "The backup you uploaded" } else { "A backup" }, attr(id)
        );
        let file = if !get("upload").is_empty() {
            match crate::building::uploaded(&state, "house", get("upload")).await {
                Ok(inside) => ready("upload", get("upload"), esc(&crate::building::inside_line(&inside))),
                // The form came back to say that the file is gone.
                Err(_) if back => String::new(),
                Err(e) => return Err(e),
            }
        } else if !get("backup").is_empty() {
            let b = pro_db::backups::get(&state.db, get("backup")).await?;
            let of = pro_db::tenants::get(&state.db, &b.tenant_id).await?;
            ready("backup", &b.id, format!("Of {}, made {}.", esc(&of.name), esc(&view::when(Some(&b.created_at)))))
        } else {
            String::new()
        };
        let starts = match get("content") {
            "" | "upload" | "backup" if file.is_empty() => "demo",
            other => other,
        };
        let on = |kind: &str| view::flag("checked", starts == kind);

        let body = format!(
            r#"{head}
<form method="post" action="/owner/mine/new" class="build">
{s1}<div class="card padded"><div class="choices">{purposes}</div></div>
{s2}<div class="card padded">{title}{slug}
<p class="hint">The address becomes <code>name.{zone}</code>{demo_note}. You can add a domain of your own afterwards.</p></div>
{s3}<div class="card padded"><div class="theme-grid">{gallery}</div><p class="hint">A copy or a backup keeps the theme it has.</p></div>
{s4}<div class="card padded"><div class="choices">
<label class="choice"><input type="radio" name="content" value="demo"{demo_on}><span><b>The theme's own demo</b><span>Pages, posts, products and settings, as in its screenshots.</span></span></label>
<label class="choice"><input type="radio" name="content" value="empty"{empty_on}><span><b>Empty</b><span>A clean Vuuut with nothing but the theme.</span></span></label>
{copy}{bring}{file}</div>
<details class="more"{samples_open}><summary>Add sample content for apps</summary><div class="tick-list">{samples}</div></details></div>
{s5}<div class="card padded">{owner_name}{owner_email}{password}
<p class="hint">Leave the password empty for a random one. You can always open the admin from here without it.</p></div>
{s6}<div class="card"><div class="rows settings">{always}{noindex}</div></div>
<div class="card padded">{labels}</div>
<button class="btn" type="submit">{rocket} Create site</button>
</form>"#,
            demo_on = on("demo"),
            empty_on = on("empty"),
            samples_open = view::flag("open", !get("sample").is_empty()),
            head = view::page_head("New site", "For your own use. No customer, no plan and no payment.", r#"<a class="btn text" href="/owner/mine/upload">Upload a backup</a>"#),
            s1 = view::section("What it is for"),
            s2 = view::section("Name and address"),
            s3 = view::section("Theme"),
            s4 = view::section("Content"),
            s5 = view::section("Admin sign-in"),
            s6 = view::section("Options"),
            title = view::field("title", "Site name", "text", get("title"), None, true),
            slug = view::field_full("slug", "Address", "text", get("slug"), None,
                r#" required pattern="[a-z0-9\-]+" maxlength="63" autocapitalize="none" spellcheck="false""#),
            zone = esc(&zone),
            demo_note = demo_zone.as_ref().map(|z| format!(", or <code>name.{}</code> for a theme demo", esc(z))).unwrap_or_default(),
            copy = if copies.is_empty() { String::new() } else {
                view::choice_with("content", "copy", "A copy of another site", "Everything it has, at a new address.", starts == "copy",
                    &view::select("copy_of", "Site to copy", &copies, None, false))
            },
            bring = view::choice_with("content", "bring", "A website from somewhere else",
                "Posts, pages, pictures and members from Ghost, WordPress, Substack or a feed.", starts == "bring", &crate::building::bring_fields(&query)),
            owner_name = view::field("owner_name", "Name", "text", &or("owner_name", &member.name), None, true),
            owner_email = view::field("owner_email", "Email", "email", &or("owner_email", &member.email), None, true),
            password = view::field_full("owner_password", "Password", "password", "", None, r#" minlength="10" autocomplete="new-password""#),
            always = switch_row("always_on", "Always on", "Never put to sleep, so the first visit is never slow.", query.contains_key("always_on")),
            noindex = switch_row("noindex", "Hidden from search engines", "Demos and test sites are always hidden.", query.contains_key("noindex")),
            labels = view::field("labels", "Labels, separated by commas", "text", get("labels"), None, false),
            rocket = view::svg("rocket"),
        );
        Ok(shell(&state, chrome.theme, "New site", Tab::Mine, &member, Flash::from_query(&query).as_ref(), &body))
    }.await)
}

pub fn switch_row(name: &str, title: &str, detail: &str, on: bool) -> String {
    format!(
        r#"<div class="row"><div class="body"><span class="title">{}</span><span class="detail">{}</span></div><div class="trailing">{}</div></div>"#,
        esc(title), esc(detail), view::switch(name, on, false, title)
    )
}

/// The new-site form with everything in it that was sent, but for the password
/// and the key: those are written again.
fn form_again(pairs: &[(String, String)]) -> String {
    const KEPT: [&str; 13] = [
        "purpose", "title", "slug", "theme", "content", "copy_of", "upload", "backup", "owner_name", "owner_email", "always_on", "noindex", "labels",
    ];
    let mut out = form_urlencoded::Serializer::new(String::new());
    for (k, v) in pairs.iter().filter(|(k, _)| KEPT.contains(&k.as_str()) || crate::building::BRING_FIELDS.contains(&k.as_str())) {
        out.append_pair(k, v.trim());
    }
    let samples: Vec<&str> = pairs.iter().filter(|(k, _)| k == "sample").map(|(_, v)| v.as_str()).collect();
    if !samples.is_empty() {
        out.append_pair("sample", &samples.join(","));
    }
    format!("/owner/mine/new?{}", out.finish())
}

/// What the form asked for.
#[derive(Debug, Default)]
pub struct Wanted {
    pub title: String,
    pub slug: String,
    pub purpose: Option<Purpose>,
    pub theme: String,
    pub content: Content,
    pub samples: Vec<String>,
    pub owner_name: String,
    pub owner_email: String,
    pub password: String,
    /// For the website that is brought across.
    pub key: String,
    pub always_on: bool,
    pub noindex: bool,
    pub labels: String,
}

pub async fn create(State(state): State<AppState>, headers: HeaderMap, body: String) -> Response {
    let chrome = state.chrome(&headers);
    let pairs: Vec<(String, String)> = form_urlencoded::parse(body.as_bytes()).into_owned().collect();
    reply::or_redirect(&form_again(&pairs), &chrome, async {
        auth::require_same_origin(&headers, &state.config.host())?;
        let member = auth::staff_with(&state, &headers, StaffRole::Admin).await?;
        let one = |k: &str| pairs.iter().find(|(a, _)| a == k).map(|(_, v)| v.trim().to_string()).unwrap_or_default();
        let has = |k: &str| pairs.iter().any(|(a, _)| a == k);
        let mut key = String::new();
        let content = match one("content").as_str() {
            "demo" => Content::ThemeDemo,
            "copy" => Content::CopyOf(one("copy_of")),
            "bring" => {
                let (content, its) = crate::building::brought(&crate::here::Fields::parse(&body))?;
                key = its;
                content
            }
            "upload" => {
                crate::building::uploaded(&state, "house", &one("upload")).await?;
                Content::Upload(format!("house-{}", one("upload")))
            }
            "backup" => Content::Backup(pro_db::backups::get(&state.db, &one("backup")).await?.id),
            _ => Content::Empty,
        };
        let wanted = Wanted {
            key,
            title: one("title"),
            slug: one("slug").to_lowercase(),
            purpose: Purpose::parse(&one("purpose")),
            theme: one("theme"),
            content,
            samples: pairs.iter().filter(|(k, _)| k == "sample").map(|(_, v)| v.clone()).collect(),
            owner_name: one("owner_name"),
            owner_email: one("owner_email"),
            password: one("owner_password"),
            always_on: has("always_on"),
            noindex: has("noindex"),
            labels: one("labels"),
        };
        let tenant = start(&state, wanted, &format!("staff:{}", member.id)).await?;
        Ok(redirect_with(&format!("/owner/sites/{}", tenant.id), Flash::ok("Building the site.")))
    }.await)
}

/// Reserve the address and queue the building.
pub async fn start(state: &AppState, w: Wanted, actor: &str) -> Result<Tenant> {
    let purpose = w.purpose.ok_or_else(|| ProError::BadRequest("Choose what the site is for.".into()))?;
    if w.title.is_empty() {
        return Err(ProError::BadRequest("Give the site a name.".into()));
    }
    // It comes with its own people, theme and settings.
    let copying = w.content.is_whole_site();
    if let Content::CopyOf(id) = &w.content {
        let source = pro_db::tenants::get(&state.db, id).await?;
        if !source.is_own() {
            return Err(ProError::BadRequest("Only your own sites can be copied here.".into()));
        }
    }
    let theme = if copying {
        None
    } else {
        Some(library::theme(&state.config, &state.supervisor.binary(), &w.theme).await?)
    };
    if let (Content::ThemeDemo, Some(t)) = (&w.content, &theme) {
        if !t.has_demo {
            return Err(ProError::BadRequest(format!("{} has no demo content. Choose Empty instead.", t.name)));
        }
    }
    if !copying && (!pro_core::looks_like_email(&w.owner_email) || w.owner_name.is_empty()) {
        return Err(ProError::BadRequest("The admin needs a name and an email address.".into()));
    }
    if !w.password.is_empty() && w.password.chars().count() < 10 {
        return Err(ProError::BadRequest("The admin password must be at least 10 characters.".into()));
    }

    // A demo's address is its theme's name, in a zone of its own when there
    // is one; its slug says what it is, as slugs are shared by every site.
    let live = state.live();
    let zone = (purpose == Purpose::Demo).then(|| live.demo_zone()).flatten();
    let (slug, host) = match zone {
        Some(zone) => {
            let name = w.slug.trim_end_matches("-demo");
            (free_slug(state, &format!("{name}-demo")).await?, format!("{name}.{zone}"))
        }
        None => (w.slug.clone(), state.config.tenant_host(&w.slug)),
    };
    state.config.slug_available(&slug)?;
    if pro_db::domains::find_by_host(&state.db, &host).await?.is_some() {
        return Err(ProError::Conflict(format!("{host} is taken. Choose another address.")));
    }

    let house = pro_db::accounts::house(&state.db).await?;
    let tenant = pro_db::tenants::create(
        &state.db, &house.id, &slug, &w.title, pro_core::plans::INTERNAL, &pro_core::now_iso(),
        state.config.tenants.port_floor, state.config.tenants.port_ceiling,
    )
    .await?;
    pro_db::domains::add(&state.db, &tenant.id, &host, pro_core::DomainKind::Subdomain, true).await?;

    let mut setup = Setup {
        content: w.content,
        samples: w.samples.into_iter().filter(|s| SAMPLES.iter().any(|(k, _, _)| k == s)).collect(),
        owner_name: w.owner_name,
        owner_email: w.owner_email,
        theme_name: theme.as_ref().map(|t| t.name.clone()).unwrap_or_default(),
        price: theme.as_ref().and_then(|t| t.price),
        keep_clean: purpose == Purpose::Demo,
        ..Default::default()
    };
    if !copying {
        let password = if w.password.is_empty() { pro_core::ids::secret_token() } else { w.password };
        setup.seal_password(&state.config, &tenant.id, &password)?;
    }
    setup.seal_key(&state.config, &tenant.id, &w.key)?;
    pro_db::tenants::make_own(&state.db, &tenant.id, Own {
        purpose,
        theme: theme.as_ref().map(|t| t.slug.as_str()).unwrap_or(""),
        always_on: w.always_on,
        noindex: w.noindex || purpose != Purpose::Website,
        labels: &w.labels,
        setup: &serde_json::to_string(&setup)?,
    })
    .await?;
    pro_db::jobs::enqueue_unique(&state.db, "build_site", Some(&tenant.id), serde_json::json!({})).await?;
    state.tell(crate::state::News::Hosts);
    pro_db::audit::record(&state.db, actor, "tenant.created", Some(&tenant.id), None,
        serde_json::json!({"slug": slug, "purpose": purpose.as_str(), "own": true})).await;
    pro_db::tenants::get(&state.db, &tenant.id).await
}

/// `slug`, or the first of `slug-2`, `slug-3`… that no site has.
pub async fn free_slug(state: &AppState, slug: &str) -> Result<String> {
    let mut found = slug.to_string();
    for n in 2..100 {
        if pro_db::tenants::find_by_slug(&state.db, &found).await?.is_none() {
            break;
        }
        found = format!("{slug}-{n}");
    }
    Ok(found)
}

// ---------------------------------------------------------------------------
// What the buttons on a site's page do
// ---------------------------------------------------------------------------

async fn own_site(state: &AppState, headers: &HeaderMap, id: &str) -> Result<(Tenant, String)> {
    auth::require_same_origin(headers, &state.config.host())?;
    let member = auth::staff_with(state, headers, StaffRole::Admin).await?;
    let tenant = pro_db::tenants::get(&state.db, id).await?;
    if !tenant.is_own() {
        return Err(ProError::BadRequest("This is a customer's site.".into()));
    }
    Ok((tenant, format!("staff:{}", member.id)))
}

pub async fn reset(State(state): State<AppState>, headers: HeaderMap, Path(id): Path<String>) -> Response {
    queue(state, headers, id, "reset_demo", "Putting the demo back to its clean copy.").await
}

pub async fn rebuild(State(state): State<AppState>, headers: HeaderMap, Path(id): Path<String>) -> Response {
    queue(state, headers, id, "rebuild_demo", "Rebuilding the demo with the current version of its theme.").await
}

async fn queue(state: AppState, headers: HeaderMap, id: String, kind: &str, message: &str) -> Response {
    let back = format!("/owner/sites/{id}");
    let chrome = state.chrome(&headers);
    reply::or_redirect(&back, &chrome, async {
        let (tenant, actor) = own_site(&state, &headers, &id).await?;
        if !tenant.is_demo() {
            return Err(ProError::BadRequest("Only a theme demo has a clean copy.".into()));
        }
        pro_db::jobs::enqueue_unique(&state.db, kind, Some(&tenant.id), serde_json::json!({})).await?;
        pro_db::audit::record(&state.db, &actor, &format!("tenant.{kind}"), Some(&tenant.id), None, serde_json::json!({})).await;
        Ok(redirect_with(&back, Flash::ok(message)))
    }.await)
}

pub async fn options(State(state): State<AppState>, headers: HeaderMap, Path(id): Path<String>, axum::Form(form): axum::Form<HashMap<String, String>>) -> Response {
    let back = format!("/owner/sites/{id}/settings");
    let chrome = state.chrome(&headers);
    reply::or_redirect(&back, &chrome, async {
        auth::require_same_origin(&headers, &state.config.host())?;
        auth::staff_with(&state, &headers, StaffRole::Admin).await?;
        let tenant = pro_db::tenants::get(&state.db, &id).await?;
        let name = form.get("name").map(|n| n.trim()).unwrap_or("");
        if !name.is_empty() && name != tenant.name {
            pro_db::tenants::rename(&state.db, &tenant.id, name).await?;
        }
        let shown = tenant.is_own() && tenant.purpose != Some(Purpose::Website);
        pro_db::tenants::set_options(&state.db, &tenant.id, form.contains_key("always_on"),
            form.contains_key("noindex") || shown, form.get("labels").map(|l| l.trim()).unwrap_or("")).await?;
        Ok(redirect_with(&back, Flash::ok("Saved.")))
    }.await)
}

pub async fn delete(State(state): State<AppState>, headers: HeaderMap, Path(id): Path<String>) -> Response {
    let chrome = state.chrome(&headers);
    reply::or_redirect(&format!("/owner/sites/{id}/settings"), &chrome, async {
        let (tenant, actor) = own_site(&state, &headers, &id).await?;
        delete_one(&state, &tenant, &actor).await?;
        Ok(redirect_with("/owner/mine", Flash::ok(if tenant.is_demo() || tenant.status == TenantStatus::Failed {
            format!("{} is being removed.", tenant.name)
        } else {
            format!("{} is deleted in 30 days. Open it to keep it.", tenant.name)
        })))
    }.await)
}

pub async fn keep(State(state): State<AppState>, headers: HeaderMap, Path(id): Path<String>) -> Response {
    let back = format!("/owner/sites/{id}");
    let chrome = state.chrome(&headers);
    reply::or_redirect(&back, &chrome, async {
        let (tenant, _) = own_site(&state, &headers, &id).await?;
        if tenant.status != TenantStatus::PendingDeletion {
            return Err(ProError::BadRequest("This site is not being deleted.".into()));
        }
        pro_db::tenants::clear_deletion(&state.db, &tenant.id).await?;
        Ok(redirect_with(&back, Flash::ok("The site stays.")))
    }.await)
}
