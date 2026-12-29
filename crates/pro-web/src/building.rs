//! Sites that are built step by step: the owner's own, staging copies, and
//! customers' sites that start with more than nothing.
//!
//! What a site starts with is a [`Content`]: a theme with its demo, another
//! website read by the CMS's importer, a backup somebody uploaded, or a copy
//! of a site that is here already.
use axum::extract::{Multipart, Path, Query, State};
use axum::http::HeaderMap;
use axum::response::Response;
use pro_core::plans::bytes_display;
use pro_core::{Account, DomainKind, Plan, ProError, Result, StaffRole, Tenant, TenantStatus};
use pro_provision::backup::Inside;
use pro_provision::build::{Bring, Builder, Content, Setup};
use pro_provision::library;
use serde_json::json;
use std::collections::HashMap;
use std::path::PathBuf;
use tokio::io::AsyncWriteExt;

use crate::auth;
use crate::here::{Fields, Here, Side};
use crate::reply::{self, redirect_with};
use crate::state::AppState;
use crate::view::{self, attr, esc, BannerKind, Flash};

/// Uploaded backups nobody made a site of are removed after this long.
const UPLOADS_KEPT_DAYS: u64 = 3;
/// Left free on the disk, whatever somebody uploads.
const ROOM: u64 = 2 << 30;

// ---------------------------------------------------------------------------
// What a site starts with
// ---------------------------------------------------------------------------

/// Kinds of website the CMS can read, and what it asks for.
const SOURCES: [(&str, &str); 4] = [("ghost", "Ghost"), ("wordpress", "WordPress"), ("substack", "Substack"), ("feed", "Another site with an RSS feed")];

/// What they are called in a form, apart from the key, which is never sent
/// back to the page.
pub const BRING_FIELDS: [&str; 5] = ["source", "source_url", "source_user", "members", "images"];

/// The fields for bringing a website across, as they were in `was`: a form
/// that came back with a mistake in it.
pub fn bring_fields(was: &HashMap<String, String>) -> String {
    let get = |k: &str| was.get(k).map(String::as_str).unwrap_or("");
    let ticked = |k: &str| view::flag("checked", get("source").is_empty() || was.contains_key(k));
    let options: String = SOURCES.iter().map(|(k, l)| format!(r#"<option value="{k}"{}>{l}</option>"#, view::flag("selected", get("source") == *k))).collect();
    format!(
        r#"{}{}{}{}<div class="tick-list"><label class="tick"><input type="checkbox" name="members" value="1"{}> Members too, where they can be read</label><label class="tick"><input type="checkbox" name="images" value="1"{}> Copy pictures</label></div>
<p class="hint">Ghost: the Admin API key, under Integrations. WordPress: your user name and an application password, made in your profile there; without them, only what is published. Substack and feeds need only the address, and bring what is public.</p>"#,
        view::select("source", "It is now on", &options, None, false),
        address_field("Address, like blog.example.com", get("source_url"), ""),
        view::field_full("source_user", "WordPress user name", "text", get("source_user"), None, r#" autocomplete="off" autocapitalize="none" spellcheck="false""#),
        key_field(None),
        ticked("members"),
        ticked("images"),
    )
}

/// Not of the type `url`: the browser would refuse an address without its
/// https://, and refuse in silence while the field is out of sight.
fn address_field(label: &str, value: &str, extra: &str) -> String {
    view::field_full("source_url", label, "text", value, None, &format!(r#"{extra} inputmode="url" autocapitalize="none" spellcheck="false""#))
}

/// `new-password`, as browsers put the saved password for this dashboard in a
/// field that says `off`.
fn key_field(help: Option<&str>) -> String {
    view::field_full("source_key", "Key or application password", "password", "", help, r#" autocomplete="new-password""#)
}

/// A website's address as it was typed, with https:// when that was left out.
fn address(typed: &str) -> Result<String> {
    let url = if typed.contains("://") { typed.to_string() } else { format!("https://{typed}") };
    let fine = reqwest::Url::parse(&url).is_ok_and(|u| {
        matches!(u.scheme(), "http" | "https") && u.username().is_empty() && u.host_str().is_some_and(|h| h.contains('.') || h == "localhost")
    });
    if !fine {
        return Err(ProError::BadRequest("Write the address of the site to bring across, such as https://blog.example.com.".into()));
    }
    Ok(url)
}

/// What [`bring_fields`] sent, and the key apart from it.
pub fn brought(form: &Fields) -> Result<(Content, String)> {
    let source = form.get("source");
    if !SOURCES.iter().any(|(k, _)| *k == source) {
        return Err(ProError::BadRequest("Choose where the site is now.".into()));
    }
    let url = address(&form.get("source_url"))?;
    let key = form.get("source_key");
    // A WordPress without one gives what is published.
    if source == "ghost" && key.is_empty() {
        return Err(ProError::BadRequest("Ghost needs an Admin API key.".into()));
    }
    let bring = Bring { source, url, username: form.get("source_user"), members: form.has("members"), images: form.has("images") };
    Ok((Content::Bring(bring), key))
}

/// The backup somebody uploaded, by the number they were given for it. Theirs
/// only: the file carries who they are in its name.
fn upload_path(state: &AppState, who: &str, id: &str) -> Result<PathBuf> {
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_alphanumeric()) {
        return Err(ProError::NotFound("No such upload.".into()));
    }
    let path = pro_provision::build::uploads(&state.config).join(format!("{who}-{id}.zip"));
    if !path.is_file() {
        return Err(ProError::NotFound("That upload is no longer here. Please upload the file again.".into()));
    }
    Ok(path)
}

pub async fn uploaded(state: &AppState, who: &str, id: &str) -> Result<Inside> {
    let inside = pro_provision::backup::look_inside(&upload_path(state, who, id)?).await?;
    fits_here(state, &inside)?;
    Ok(inside)
}

fn fits_here(state: &AppState, inside: &Inside) -> Result<()> {
    let files = matches!(state.config.tenant_store()?, pro_core::TenantStore::SqliteFile);
    if inside.is_sql && files {
        return Err(ProError::BadRequest("That site kept its database on a MySQL server, and sites here keep theirs in a file. It cannot be moved here this way.".into()));
    }
    Ok(())
}

pub fn inside_line(inside: &Inside) -> String {
    format!(
        "{}, {} files{}",
        bytes_display(inside.bytes as i64),
        view::number(inside.files as i64),
        if inside.url.is_empty() { String::new() } else { format!(", from {}", inside.url) }
    )
}

// ---------------------------------------------------------------------------
// The customer's form
// ---------------------------------------------------------------------------

/// The ways to start: with no script, a choice that changes which fields there
/// are has to be a page of its own.
pub const STARTS: [(&str, &str, &str); 5] = [
    ("empty", "Empty", "A clean site, ready to write in."),
    ("theme", "A theme with its demo", "A free theme, filled the way its pictures show. Replace what you do not need."),
    ("bring", "My site from somewhere else", "Posts, pages, pictures and members from Ghost, WordPress, Substack or a feed."),
    ("upload", "A Vuuut backup", "The file from another Vuuut site, wherever it runs."),
    ("copy", "A copy of a site I have here", "Everything it has, at a new address."),
];

pub struct Start {
    pub key: String,
    /// What goes in the form for it.
    pub fields: String,
    /// The site comes with its people, so nobody has to be made its owner.
    pub whole: bool,
    /// There is nothing to send yet: the file comes first.
    pub upload_first: bool,
}

/// The part of the new-site form that depends on what the site starts with.
pub async fn start_part(state: &AppState, account: &auth::Acting, query: &HashMap<String, String>) -> Result<Start> {
    let get = |k: &str| query.get(k).map(String::as_str).unwrap_or("");
    let key = if !get("backup").is_empty() { "backup" } else { get("start") };
    let start = |fields: String, whole: bool| Start { key: key.to_string(), fields, whole, upload_first: false };
    Ok(match key {
        "theme" => match crate::first_run::picked(state, query).await {
            Some((_, html)) => start(html, false),
            None => return Err(ProError::NotFound("That design is not there. Choose another one.".into())),
        },
        "bring" => start(bring_fields(query), false),
        "upload" if get("upload").is_empty() => Start { key: "upload".into(), fields: String::new(), whole: true, upload_first: true },
        "upload" => {
            let inside = uploaded(state, &account.id, get("upload")).await?;
            start(format!(
                r#"<input type="hidden" name="upload" value="{}"><p class="flat"><b>Your file is here.</b> {}.</p>"#,
                attr(get("upload")), esc(&inside_line(&inside))
            ), true)
        }
        "backup" => {
            let b = pro_db::backups::get(&state.db, get("backup")).await?;
            let source = auth::owned_tenant(state, account, &b.tenant_id).await?;
            start(format!(
                r#"<input type="hidden" name="backup" value="{}"><p class="flat">From the backup of <b>{}</b> made {}.</p>"#,
                attr(&b.id), esc(&source.name), esc(&view::when(Some(&b.created_at)))
            ), true)
        }
        "copy" => {
            let options: String = pro_db::tenants::list_for_account(&state.db, &account.id)
                .await?
                .iter()
                .filter(|t| t.status == TenantStatus::Active)
                .map(|t| format!(r#"<option value="{}">{}</option>"#, attr(&t.id), esc(&t.name)))
                .collect();
            start(if options.is_empty() { view::banner(BannerKind::Info, "You have no site here to copy yet.") } else { view::select("copy_of", "Site to copy", &options, None, false) }, true)
        }
        _ => Start { key: "empty".into(), fields: String::new(), whole: false, upload_first: false },
    })
}

/// The page's part for choosing a file.
pub fn upload_form(action: &str) -> String {
    format!(
        r#"<div class="card padded"><form method="post" action="{action}" enctype="multipart/form-data"><label class="file"><span>Backup file (.zip)</span><input type="file" name="file" accept=".zip,application/zip" required></label>
<p class="hint">In another Vuuut Pro: “Take this site with you” on the Backups tab. On a server of your own: Settings, Backups, Download. A large file takes a while; keep this page open until it is done.</p>
<button class="btn" type="submit">{} Upload</button></form></div>"#,
        view::svg("upload")
    )
}

/// `POST /dashboard/upload` and `/owner/mine/upload`.
pub async fn upload(side: Side, State(state): State<AppState>, headers: HeaderMap, mut form: Multipart) -> Response {
    let back = match side {
        Side::Owner => "/owner/mine/upload",
        Side::Customer => "/dashboard/new?start=upload",
    };
    reply::or_redirect(back, &state.chrome(&headers), async {
        auth::require_same_origin(&headers, &state.config.host())?;
        let (who, most) = match side {
            Side::Owner => {
                auth::staff_with(&state, &headers, StaffRole::Admin).await?;
                ("house".to_string(), u64::MAX)
            }
            Side::Customer => {
                let account = auth::account(&state, &headers, pro_core::Need::Own).await?;
                let live = state.live();
                if live.require_email_verification() && !account.is_verified() {
                    return Err(ProError::Forbidden("Please confirm your email address first.".into()));
                }
                // Nothing larger than the roomiest plan could hold.
                let most = live.purchasable_plans().iter().map(|p| p.max_storage_bytes.unwrap_or(50 << 30)).max().unwrap_or(0);
                (account.id.clone(), most.clamp(0, 50 << 30) as u64)
            }
        };
        let dir = pro_provision::build::uploads(&state.config);
        tokio::fs::create_dir_all(&dir).await?;
        let id = pro_core::ids::object_id();
        let path = dir.join(format!("{who}-{id}.zip"));
        let part = path.with_extension("part");
        let kept = async {
            save_file(&mut form, &part, most).await?;
            let inside = pro_provision::backup::look_inside(&part).await?;
            fits_here(&state, &inside)?;
            tokio::fs::rename(&part, &path).await?;
            Ok::<_, ProError>(())
        }
        .await;
        if kept.is_err() {
            let _ = tokio::fs::remove_file(&part).await;
        }
        kept?;
        keep_two(&dir, &who).await;
        Ok(reply::redirect(&match side {
            Side::Owner => format!("/owner/mine/new?upload={id}"),
            Side::Customer => format!("/dashboard/new?start=upload&upload={id}"),
        }))
    }.await)
}

/// Two uploads for each person, the newest, so that nobody fills the disk by
/// trying again and again.
async fn keep_two(dir: &std::path::Path, who: &str) {
    let mut theirs: Vec<_> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(&format!("{who}-")))
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    theirs.sort();
    theirs.reverse();
    for (_, path) in theirs.into_iter().skip(2) {
        let _ = tokio::fs::remove_file(path).await;
    }
}

/// Write the `file` of a form to disk as it arrives.
async fn save_file(form: &mut Multipart, to: &std::path::Path, most: u64) -> Result<()> {
    let broken = |_| ProError::BadRequest("The upload was interrupted. Please try again.".into());
    let room = pro_supervisor::machine::disk(to.parent().unwrap_or(to)).map(|(used, all)| all.saturating_sub(used).saturating_sub(ROOM)).unwrap_or(u64::MAX);
    while let Some(mut field) = form.next_field().await.map_err(broken)? {
        if field.name() != Some("file") {
            continue;
        }
        let mut out = tokio::fs::File::create(to).await?;
        let mut size = 0u64;
        while let Some(chunk) = field.chunk().await.map_err(broken)? {
            size += chunk.len() as u64;
            if size > most {
                return Err(ProError::BadRequest(format!("That file is larger than {}, the most a site here can hold.", bytes_display(most as i64))));
            }
            if size > room {
                return Err(ProError::Unavailable("There is not enough room on the server for that file right now.".into()));
            }
            out.write_all(&chunk).await?;
        }
        out.flush().await?;
        if size == 0 {
            return Err(ProError::BadRequest("Choose a file first.".into()));
        }
        return Ok(());
    }
    Err(ProError::BadRequest("Choose a file first.".into()))
}

/// Remove uploads nobody used.
pub async fn forget_uploads(state: &AppState) {
    let old = std::time::Duration::from_secs(UPLOADS_KEPT_DAYS * 86_400);
    for entry in std::fs::read_dir(pro_provision::build::uploads(&state.config)).into_iter().flatten().flatten() {
        let age = entry.metadata().and_then(|m| m.modified()).ok().and_then(|at| at.elapsed().ok());
        if age.is_some_and(|a| a > old) {
            let _ = tokio::fs::remove_file(entry.path()).await;
        }
    }
}

/// What a customer's form asks for. `None` for an empty site, which is made
/// at once.
pub async fn wanted(state: &AppState, account: &auth::Acting, form: &Fields, plan: &Plan) -> Result<Option<(Content, String, String)>> {
    let own_site = |id: String| async move {
        let source = auth::owned_tenant(state, account, &id).await?;
        if source.status != TenantStatus::Active {
            return Err(ProError::BadRequest("Only a site that is up can be copied.".into()));
        }
        Ok(source)
    };
    Ok(Some(match form.get("start").as_str() {
        "theme" => {
            let theme = library::theme(&state.config, &state.supervisor.binary(), &form.get("theme")).await?;
            let has = pro_db::theme_rights::for_account(&state.db, &account.account.id).await?;
            if !crate::first_run::may_start_with(&theme, plan, &has) {
                return Err(ProError::BadRequest(format!("{} is not in the {} plan. Choose a larger plan, or another design.", theme.name, plan.name)));
            }
            let content = if form.has("sample") && theme.has_demo { Content::ThemeDemo } else { Content::Empty };
            (content, theme.slug, String::new())
        }
        "bring" => {
            let (content, key) = brought(form)?;
            (content, String::new(), key)
        }
        "upload" => {
            let id = form.get("upload");
            uploaded(state, &account.id, &id).await?;
            (Content::Upload(format!("{}-{id}", account.id)), String::new(), String::new())
        }
        "copy" => (Content::CopyOf(own_site(form.get("copy_of")).await?.id), String::new(), String::new()),
        "backup" => {
            let b = pro_db::backups::get(&state.db, &form.get("backup")).await?;
            auth::owned_tenant(state, account, &b.tenant_id).await?;
            (Content::Backup(b.id), String::new(), String::new())
        }
        _ => return Ok(None),
    }))
}

/// A customer's site that starts with something.
pub struct New<'a> {
    pub account: &'a Account,
    pub plan: &'a Plan,
    pub slug: &'a str,
    pub title: &'a str,
    pub content: Content,
    pub theme: String,
    pub key: String,
    pub owner_name: String,
    pub owner_email: String,
    pub password: String,
    pub pay_first: bool,
    pub purpose: String,
}

/// Reserve the address and queue the building.
pub async fn start(state: &AppState, n: New<'_>) -> Result<Tenant> {
    if !n.content.is_whole_site() {
        if n.password.chars().count() < 10 {
            return Err(ProError::BadRequest("The site password must be at least 10 characters.".into()));
        }
        if n.owner_name.is_empty() || !pro_core::looks_like_email(&n.owner_email) {
            return Err(ProError::BadRequest("The site's admin needs a name and an email address.".into()));
        }
    }
    let host = state.config.tenant_host(n.slug);
    if pro_db::domains::find_by_host(&state.db, &host).await?.is_some() {
        return Err(ProError::Conflict(format!("{host} is taken. Please choose another address.")));
    }
    let tenant = pro_db::tenants::create(
        &state.db, &n.account.id, n.slug, n.title, &n.plan.slug, &pro_core::now_iso(),
        state.config.tenants.port_floor, state.config.tenants.port_ceiling,
    )
    .await?;
    pro_db::tenants::set_plan(&state.db, &tenant.id, &n.plan.slug, n.plan.version).await?;
    pro_db::domains::add(&state.db, &tenant.id, &host, DomainKind::Subdomain, true).await?;
    let whole = n.content.is_whole_site();
    let mut setup = Setup { content: n.content, owner_name: n.owner_name, owner_email: n.owner_email, pay_first: n.pay_first, purpose: n.purpose, ..Default::default() };
    // It is built in steps, also when it starts with a design and nothing in it.
    setup.theme_name = n.theme.clone();
    if !whole {
        setup.seal_password(&state.config, &tenant.id, &n.password)?;
    }
    setup.seal_key(&state.config, &tenant.id, &n.key)?;
    pro_db::tenants::set_theme(&state.db, &tenant.id, &n.theme).await?;
    pro_db::tenants::set_setup(&state.db, &tenant.id, &serde_json::to_string(&setup)?).await?;
    pro_db::jobs::enqueue_unique(&state.db, "build_site", Some(&tenant.id), json!({})).await?;
    pro_db::tenants::get(&state.db, &tenant.id).await
}

// ---------------------------------------------------------------------------
// Building
// ---------------------------------------------------------------------------

/// Whether a site is being built in steps, or stopped on the way.
pub fn is_building(tenant: &Tenant) -> bool {
    match tenant.status {
        TenantStatus::Provisioning => {
            let setup = Setup::of(tenant);
            tenant.is_own() || setup.content != Content::Empty || !setup.theme_name.is_empty()
        }
        TenantStatus::Failed => tenant.is_own() || never_finished(tenant),
        _ => false,
    }
}

/// It never came up, so nobody has written anything in it.
pub fn never_finished(tenant: &Tenant) -> bool {
    !Setup::of(tenant).now.is_empty()
}

/// Where the backup or upload a site is made of is, and whether it was
/// fetched for this and can go afterwards.
async fn archive(state: &AppState, content: &Content) -> Result<Option<(PathBuf, bool)>> {
    Ok(match content {
        Content::Backup(id) => {
            let backup = pro_db::backups::get(&state.db, id).await?;
            Some(crate::offsite::local_file(state, &backup).await?)
        }
        Content::Upload(name) => {
            let (who, id) = name.split_once('-').unwrap_or(("", name));
            upload_path(state, who, id).ok().map(|p| (p, false))
        }
        _ => None,
    })
}

/// Build a site. Never tried again by itself: what went wrong is on the
/// site's page, with a button.
pub async fn build_job(state: &AppState, tenant: &Tenant) -> Result<()> {
    if tenant.status != TenantStatus::Provisioning {
        return Ok(());
    }
    let live = state.live();
    let mut setup = Setup::of(tenant);
    let from = match archive(state, &setup.content).await {
        Ok(from) => from,
        Err(e) if !setup.is_done("files") => {
            setup.now = "files".into();
            setup.error = e.public_message();
            pro_db::tenants::set_setup(&state.db, &tenant.id, &serde_json::to_string(&setup)?).await?;
            return pro_db::tenants::set_status(&state.db, &tenant.id, TenantStatus::Failed).await;
        }
        Err(_) => None,
    };
    let staging_of = match &tenant.staging_of {
        Some(id) => {
            let parent = pro_db::tenants::get(&state.db, id).await?;
            Some(state.config.public_origin(&crate::own::host_of(state, &parent).await?))
        }
        None => None,
    };
    let builder = Builder {
        db: &state.db,
        config: &state.config,
        supervisor: &state.supervisor,
        mail: live.mail(),
        plan: live.plan_for(tenant).ok_or_else(|| ProError::Config("this site's plan is not in the catalogue".into()))?,
        demo: live.demo_block(tenant),
        staging_of,
        archive: from.as_ref().map(|(p, _)| p.clone()),
    };
    let built = builder.run(tenant).await;
    if let Some((path, true)) = &from {
        let _ = tokio::fs::remove_file(path).await;
    }
    pro_db::tenants::set_next_wake(&state.db, &tenant.id, None).await?;
    state.tell(crate::state::News::Hosts);
    state.tell(crate::state::News::Certs);
    if built.is_err() {
        return Ok(());
    }
    if let (Content::Upload(_), Some((path, _))) = (&setup.content, &from) {
        let _ = tokio::fs::remove_file(path).await;
    }
    // Its first figures, so that the site's page does not start with zeros.
    match crate::site::status(state, tenant).await {
        Ok(status) => {
            pro_db::tenants::set_theme_if_known(&state.db, tenant, &status.theme).await?;
            let _ = crate::site::remember(state, tenant, &status).await;
        }
        Err(_) => { let _ = crate::site::measure(state, tenant).await; }
    }
    if !tenant.is_own() && !tenant.is_staging() {
        opened(state, tenant, &setup).await?;
    }
    Ok(())
}

/// A customer's site is ready: tell them, or close it until it is paid for.
async fn opened(state: &AppState, tenant: &Tenant, setup: &Setup) -> Result<()> {
    let fresh = pro_db::tenants::get(&state.db, &tenant.id).await?;
    // They may have paid while it was being built.
    let paid = pro_db::subscriptions::for_tenant(&state.db, &tenant.id).await?.is_some_and(|s| s.is_entitled() && s.provider != "manual");
    if setup.pay_first && !paid {
        return crate::agent::suspend_site(state, &fresh, pro_core::suspension::AWAITING_PAYMENT).await;
    }
    let account = pro_db::accounts::get(&state.db, &tenant.account_id).await?;
    let url = state.config.public_origin(&crate::own::host_of(state, tenant).await?);
    // Somebody asked for this site a moment ago, so it goes out from a local
    // install too.
    let _ = state.send(pro_mail::templates::site_ready(&state.platform_name(), &account.email, &account.name, &url)).await;
    Ok(())
}

/// How the building is going. Refreshes itself while there is something to
/// wait for. `again` is what to press when it stopped.
pub fn progress(tenant: &Tenant, page: &str, again: &str) -> String {
    let setup = Setup::of(tenant);
    let failed = tenant.status == TenantStatus::Failed;
    if !failed && tenant.status != TenantStatus::Provisioning {
        return String::new();
    }
    let steps: String = setup
        .steps()
        .map(|(key, label)| {
            let (icon, tint, detail) = if setup.is_done(key) {
                ("check", "green", "Done".to_string())
            } else if setup.now == *key && failed {
                ("warn", "red", setup.error.clone())
            } else if setup.now == *key {
                ("clock", "amber", if setup.note.is_empty() { "Working on it".to_string() } else { setup.note.clone() })
            } else {
                ("clock", "slate", String::new())
            };
            view::row(icon, tint, label, &esc(&detail), "")
        })
        .collect();
    let head = if failed {
        view::banner(BannerKind::Error, &format!("<strong>Building stopped.</strong> Trying again carries on from the step that failed. {again}"))
    } else {
        // To the plain address, so that the message above does not stay on.
        format!(r#"<meta http-equiv="refresh" content="3;url={}">"#, attr(page))
    };
    format!("{head}{}{}", view::section(if failed { "What happened" } else { "Building the site" }), view::rows(&steps))
}

/// For how long a site's page says what came across.
const BROUGHT_DAYS: i64 = 30;

/// What was brought from another website, and what stayed behind.
pub fn brought_row(t: &Tenant) -> String {
    let setup = Setup::of(t);
    let young = pro_core::parse_iso(&t.created_at).is_some_and(|at| chrono::Utc::now() - at < chrono::Duration::days(BROUGHT_DAYS));
    if setup.brought.is_empty() || !young {
        return String::new();
    }
    view::row("download", "blue", "Brought across", &esc(&setup.brought), "")
}

/// The page of a site that is not there yet.
pub fn unfinished(tenant: &Tenant, side: Side, can: bool) -> String {
    let base = side.site(&tenant.id);
    let setup = Setup::of(tenant);
    let failed = tenant.status == TenantStatus::Failed;
    let bring = match &setup.content {
        Content::Bring(b) if failed && setup.now == "bring" && can => Some(b),
        _ => None,
    };
    let button = if can && bring.is_none() { view::action_button(&format!("{base}/build"), "Try again", "small", None) } else { String::new() };
    let mut out = progress(tenant, &base, &button);
    if let Some(b) = bring {
        // The address or the key is the likeliest reason, so both can be put
        // right here.
        out.push_str(&format!(
            r#"{}<form method="post" action="{base}/build"><div class="card padded">{}{}{}<button class="btn" type="submit">Try again</button></div></form>"#,
            view::section("Check these and try again"),
            address_field("Its address", &b.url, " required"),
            view::field_full("source_user", "WordPress user name", "text", &b.username, None, r#" autocomplete="off" autocapitalize="none" spellcheck="false""#),
            key_field(Some("Leave it empty to use the same one again.")),
        ));
    }
    if failed && can && side == Side::Customer {
        out.push_str(&view::rows(&view::row("delete", "red", "Start again", "Remove this site and free its address. There is nothing in it yet.",
            &view::action_button(&format!("{base}/discard"), "Remove", "danger small", Some("Remove this site?|You can create it again with the same address.")))));
    }
    out
}

/// `POST …/build`: carry on where it stopped.
pub async fn again(side: Side, State(state): State<AppState>, headers: HeaderMap, Path(id): Path<String>, body: String) -> Response {
    let back = side.site(&id);
    reply::or_redirect(&back, &state.chrome(&headers), async {
        let here = Here::act(&state, &headers, side, &id, StaffRole::Admin).await?;
        let t = &here.tenant;
        if t.status != TenantStatus::Failed || !is_building(t) {
            return Err(ProError::BadRequest("This site is not waiting to be built.".into()));
        }
        let form = Fields::parse(&body);
        let mut setup = Setup::of(t);
        if let (Content::Bring(b), true) = (&mut setup.content, form.has("source_url")) {
            b.url = address(&form.get("source_url"))?;
            b.username = form.get("source_user");
            setup.seal_key(&state.config, &t.id, &form.get("source_key"))?;
            pro_db::tenants::set_setup(&state.db, &t.id, &serde_json::to_string(&setup)?).await?;
        }
        pro_db::tenants::set_status(&state.db, &t.id, TenantStatus::Provisioning).await?;
        pro_db::jobs::enqueue_unique(&state.db, "build_site", Some(&t.id), json!({})).await?;
        Ok(redirect_with(&back, Flash::ok("Trying again.")))
    }.await)
}

/// `POST /dashboard/sites/{id}/discard`: a site that never came up.
pub async fn discard(side: Side, State(state): State<AppState>, headers: HeaderMap, Path(id): Path<String>) -> Response {
    let back = side.site(&id);
    reply::or_redirect(&back, &state.chrome(&headers), async {
        let here = Here::act(&state, &headers, side, &id, StaffRole::Admin).await?;
        let t = &here.tenant;
        if t.status != TenantStatus::Failed || !never_finished(t) {
            return Err(ProError::BadRequest("This site has been up, so it is deleted under Settings.".into()));
        }
        let paid = pro_db::subscriptions::for_tenant(&state.db, &t.id).await?.is_some_and(|s| s.is_entitled() && s.provider != "manual");
        if paid {
            return Err(ProError::Conflict("You have paid for this site, so it is not removed. Try again, or ask support for help.".into()));
        }
        pro_db::subscriptions::close_manual(&state.db, &t.id).await?;
        pro_db::tenants::schedule_deletion(&state.db, &t.id, 0).await?;
        pro_db::jobs::enqueue_unique(&state.db, "delete_tenant", Some(&t.id), json!({})).await?;
        here.note(&state, "tenant.discarded", json!({"slug": t.slug})).await;
        Ok(redirect_with(if side == Side::Owner { "/owner/sites" } else { "/dashboard/sites" }, Flash::ok("The site is being removed.")))
    }.await)
}

/// `GET /owner/mine/upload`.
pub async fn owner_upload_form(State(state): State<AppState>, headers: HeaderMap, Query(query): Query<HashMap<String, String>>) -> Response {
    let chrome = state.chrome(&headers);
    reply::or_page_or_signin("/owner/signin", &chrome, async {
        let member = auth::staff_with(&state, &headers, StaffRole::Admin).await?;
        let body = format!(
            "{}{}",
            view::page_head("Upload a Vuuut backup", "A new site of your own is made from it.", r#"<a class="btn text" href="/owner/mine/new">New site</a>"#),
            upload_form("/owner/mine/upload")
        );
        Ok(crate::console::shell(&state, chrome.theme, "Upload a backup", crate::console::Tab::Mine, &member, Flash::from_query(&query).as_ref(), &body))
    }.await)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn only_the_newest_uploads_of_somebody_are_kept() {
        let dir = std::env::temp_dir().join(format!("pro-uploads-{}", pro_core::ids::object_id()));
        std::fs::create_dir_all(&dir).unwrap();
        for name in ["ada-1", "bob-1", "ada-2", "ada-3"] {
            std::fs::write(dir.join(format!("{name}.zip")), "x").unwrap();
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
        keep_two(&dir, "ada").await;
        let left = |n: &str| dir.join(format!("{n}.zip")).exists();
        assert!(!left("ada-1") && left("ada-2") && left("ada-3") && left("bob-1"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn what_to_bring_is_checked_before_a_site_is_made() {
        let form = |s: &str| brought(&Fields::parse(s));
        let (content, key) = form("source=wordpress&source_url=https://a.example&source_user=ada&source_key=k&members=1").unwrap();
        assert_eq!(key, "k");
        let Content::Bring(b) = content else { panic!() };
        assert!(b.members && !b.images && b.username == "ada");
        for keyless in ["source=substack&source_url=https://a.substack.com", "source=wordpress&source_url=https://a.example"] {
            assert!(form(keyless).is_ok(), "needs no key: {keyless}");
        }
        let (content, _) = form("source=feed&source_url=a.example/blog").unwrap();
        assert!(matches!(content, Content::Bring(b) if b.url == "https://a.example/blog"), "https:// may be left out");
        for bad in ["source=ghost&source_url=https://a.example", "source=x&source_url=https://a", "source=feed&source_url=", "source=feed&source_url=my+blog", "source=feed&source_url=ftp://a.example"] {
            assert!(form(bad).is_err(), "{bad}");
        }
    }
}
