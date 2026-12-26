//! Kept builds, and bringing one to the sites.
//!
//! A build is one program in a folder of its own, `data/versions/<id>/`, and
//! a site's row says which it runs. So going back is a matter of the row and
//! of the backup made just before, and two versions can run side by side.
//!
//! An update goes out in stages: the owner's own sites first, then a few of
//! the customers', and after a wait everybody's, each at the hour its owner
//! chose. Every site is backed up, moved, started and looked at. One that is
//! not well afterwards goes back to how it was, and the whole update stops
//! until somebody has looked at why.
use axum::extract::{Path as UrlPath, State};
use axum::http::HeaderMap;
use axum::response::Response;
use pro_core::{ProError, Result, StaffRole, Tenant, TenantStatus};
use pro_db::versions::{self as rows, Rollout, RolloutSite, Version, CMS, PLATFORM};
use pro_provision::putback::What;
use std::path::Path;
use std::time::Duration;

use crate::here::{Fields, Here, Side};
use crate::reply::{self, redirect_with};
use crate::state::AppState;
use crate::view::{self, Flash};

/// Builds nobody uses that are kept all the same, to go back to.
const SPARE: usize = 3;
/// The time between the owner's own sites and the first customers', at most.
const FIRST_WAIT_HOURS: i64 = 1;
/// From the hour its owner chose, a site can be updated for this long.
const WINDOW_HOURS: i64 = 3;

fn program(kind: &str) -> &'static str {
    if kind == PLATFORM { "vuuut-pro" } else { "vuuut" }
}

// ---------------------------------------------------------------------------
// The library
// ---------------------------------------------------------------------------

/// Keep a build. It is asked for its version first, which also shows that it
/// runs on this machine at all.
pub async fn add(state: &AppState, file: &Path, kind: &str, commit: &str, notes: &str, sum: &str) -> Result<Version> {
    if !matches!(kind, CMS | PLATFORM) {
        return Err(ProError::BadRequest("A build is of “cms” or of “platform”.".into()));
    }
    let commit = commit.trim().to_lowercase();
    if !commit.is_empty() && (commit.len() > 64 || !commit.chars().all(|c| c.is_ascii_hexdigit())) {
        return Err(ProError::BadRequest("That is not the name of a commit.".into()));
    }
    let (size, found) = {
        let file = file.to_path_buf();
        tokio::task::spawn_blocking(move || pro_provision::sha256_of(&file)).await.map_err(ProError::internal)??
    };
    if !sum.is_empty() && !sum.eq_ignore_ascii_case(&found) {
        return Err(ProError::BadRequest("The build did not arrive as it was sent: its checksum is another one.".into()));
    }
    if let Some(same) = rows::by_sum(&state.db, kind, &found).await? {
        let _ = tokio::fs::remove_file(file).await;
        return Ok(same);
    }
    let id = pro_core::ids::object_id();
    let dir = state.config.version_dir(&id);
    let kept = async {
        use std::os::unix::fs::PermissionsExt;
        tokio::fs::create_dir_all(&dir).await?;
        let to = dir.join(program(kind));
        // A rename where it can be one.
        if tokio::fs::rename(file, &to).await.is_err() {
            tokio::fs::copy(file, &to).await?;
            let _ = tokio::fs::remove_file(file).await;
        }
        for path in [&dir, &to] {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))?;
        }
        let said = state.supervisor.ask_version(&to).await?;
        let mut words = said.split_whitespace();
        match (words.next(), words.next()) {
            (Some(name), Some(number)) if name == program(kind) => Ok(number.to_string()),
            _ => Err(ProError::BadRequest(format!("That is not a build of {}. It says “{}”.", program(kind), said.chars().take(80).collect::<String>()))),
        }
    }
    .await;
    let number = match kept {
        Ok(n) => n,
        Err(e) => {
            let _ = tokio::fs::remove_dir_all(&dir).await;
            return Err(e);
        }
    };
    let v = Version {
        id: id.clone(),
        kind: kind.into(),
        number,
        commit_id: commit,
        notes: notes.trim().into(),
        size_bytes: size as i64,
        sha256: found,
        ..Default::default()
    };
    rows::add(&state.db, &v).await?;
    tracing::info!("keeping build {} of {}", v.label(), program(kind));
    prune(state, kind).await?;
    rows::get(&state.db, &id).await
}

pub async fn remove(state: &AppState, id: &str) -> Result<()> {
    let v = rows::get(&state.db, id).await?;
    if v.is_current == 1 {
        return Err(ProError::Conflict("New sites start with this version.".into()));
    }
    if rows::in_use(&state.db).await?.get(id).copied().unwrap_or(0) > 0 {
        return Err(ProError::Conflict("There are sites that run this version.".into()));
    }
    if rows::active(&state.db).await?.is_some_and(|r| r.version_id == id) {
        return Err(ProError::Conflict("Sites are being updated to this version.".into()));
    }
    rows::remove(&state.db, id).await?;
    let _ = tokio::fs::remove_dir_all(state.config.version_dir(id)).await;
    Ok(())
}

/// Let go of old builds. Each is a couple of hundred megabytes.
async fn prune(state: &AppState, kind: &str) -> Result<()> {
    let used = rows::in_use(&state.db).await?;
    let busy = rows::active(&state.db).await?.map(|r| r.version_id);
    // What a site was on before the last update may be wanted again.
    let mut before: Vec<String> = Vec::new();
    if let Some(last) = rows::last(&state.db).await? {
        before.extend(rows::sites(&state.db, &last.id).await?.into_iter().filter_map(|s| s.from_version));
    }
    let spare = rows::list(&state.db, kind).await?.into_iter().filter(|v| {
        v.is_current == 0 && !used.contains_key(&v.id) && busy.as_deref() != Some(v.id.as_str()) && !before.contains(&v.id)
    });
    for v in spare.skip(SPARE) {
        rows::remove(&state.db, &v.id).await?;
        let _ = tokio::fs::remove_dir_all(state.config.version_dir(&v.id)).await;
    }
    Ok(())
}

/// Have new sites start with this one.
async fn make_current(state: &AppState, id: &str) -> Result<()> {
    rows::set_current(&state.db, CMS, id).await?;
    let link = state.config.version_dir("current");
    let new = state.config.version_dir(".current");
    let _ = std::fs::remove_file(&new);
    std::os::unix::fs::symlink(id, &new)?;
    std::fs::rename(&new, &link)?;
    Ok(())
}

// ---------------------------------------------------------------------------
// To the sites
// ---------------------------------------------------------------------------

/// Which sites go in which stage, in the order they go.
fn plan(sites: &[Tenant], to: &str, first: usize) -> Vec<(String, &'static str)> {
    let mut there: Vec<&Tenant> = sites
        .iter()
        .filter(|t| matches!(t.status, TenantStatus::Active | TenantStatus::Suspended) && t.version_id.as_deref() != Some(to))
        .collect();
    // The smallest first: they are the quickest to put back.
    there.sort_by_key(|t| t.storage_bytes);
    let own: Vec<_> = there.iter().filter(|t| t.is_own()).collect();
    let few: Vec<_> = there.iter().filter(|t| !t.is_own() && !t.is_staging() && t.status == TenantStatus::Active).take(first).collect();
    let rest = there.iter().filter(|t| !t.is_own() && !few.iter().any(|f| f.id == t.id));
    own.iter()
        .map(|t| (t.id.clone(), "own"))
        .chain(few.iter().map(|t| (t.id.clone(), "few")))
        .chain(rest.map(|t| (t.id.clone(), "all")))
        .collect()
}

/// Begin to bring a kept build to every site.
pub async fn start(state: &AppState, version_id: &str, by: &str, urgent: bool) -> Result<String> {
    if rows::active(&state.db).await?.is_some() {
        return Err(ProError::Conflict("Another update is still going on. Finish or stop it first.".into()));
    }
    let v = rows::get(&state.db, version_id).await?;
    if v.kind != CMS {
        return Err(ProError::BadRequest("That is a build of the platform, not of Vuuut.".into()));
    }
    let sites = pro_db::tenants::list(&state.db, None, None, 100_000, 0).await?;
    let id = rows::begin(&state.db, &v.id, by, urgent, &plan(&sites, &v.id, state.live().updates_first())).await?;
    pro_db::audit::record(&state.db, by, "platform.rollout_started", None, None, serde_json::json!({"version": v.label(), "urgent": urgent})).await;
    Ok(id)
}

/// Whether a site may be updated at this hour.
fn is_time(update_hour: Option<i64>, hour: i64) -> bool {
    update_hour.is_none_or(|from| (hour - from).rem_euclid(24) < WINDOW_HOURS)
}

/// For ever, where the sites are.
pub async fn run(state: AppState) {
    loop {
        let again = match step(&state).await {
            Ok(did) => did,
            Err(e) => {
                tracing::error!("the update of the sites stopped: {e}");
                false
            }
        };
        if !again {
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    }
}

/// Do the next thing of the update that is going on. `false` when there is
/// nothing to do right now.
pub async fn step(state: &AppState) -> Result<bool> {
    let Some(r) = rows::active(&state.db).await? else { return Ok(false) };
    if r.state != "running" {
        return Ok(false);
    }
    let sites = rows::sites(&state.db, &r.id).await?;
    if let Some(name) = in_trouble(state, &sites).await? {
        let why = format!("{name} stopped answering after it was updated.");
        rows::set_state(&state.db, &r.id, "paused", &why).await?;
        tell_owner(state, &why).await;
        return Ok(false);
    }
    if r.urgent == 0 && r.resume_at.as_deref().is_some_and(|at| !pro_core::has_passed(Some(at))) {
        return Ok(false);
    }
    let hour = chrono::Timelike::hour(&chrono::Utc::now()) as i64;
    let mut later = false;
    // “working” is one this program was in the middle of when it stopped.
    for s in sites.iter().filter(|s| s.stage == r.stage && matches!(s.state.as_str(), "waiting" | "working")) {
        let Ok(tenant) = pro_db::tenants::get(&state.db, &s.tenant_id).await else { continue };
        if !matches!(tenant.status, TenantStatus::Active | TenantStatus::Suspended) {
            rows::site_state(&state.db, &r.id, &tenant.id, "skipped", "The site was not up.", None, None).await?;
            return Ok(true);
        }
        if r.urgent == 0 && !tenant.is_own() && !is_time(tenant.update_hour, hour) {
            later = true;
            continue;
        }
        return bring(state, &r, s, &tenant).await.map(|_| true);
    }
    if later {
        return Ok(false);
    }
    next_stage(state, &r, &sites).await.map(|_| true)
}

/// Whether one of the sites already updated is down since.
async fn in_trouble(state: &AppState, sites: &[RolloutSite]) -> Result<Option<String>> {
    for s in sites.iter().filter(|s| s.state == "done") {
        if state.tools.down.times(&s.tenant_id) >= 2 {
            return Ok(Some(pro_db::tenants::get(&state.db, &s.tenant_id).await?.name));
        }
    }
    Ok(None)
}

async fn next_stage(state: &AppState, r: &Rollout, sites: &[RolloutSite]) -> Result<()> {
    let next = match r.stage.as_str() {
        "own" => "few",
        "few" => "all",
        _ => {
            make_current(state, &r.version_id).await?;
            rows::set_state(&state.db, &r.id, "done", "").await?;
            pro_db::audit::record(&state.db, "system", "platform.rollout_done", None, None, serde_json::json!({"sites": sites.len()})).await;
            return prune(state, CMS).await;
        }
    };
    // There is nothing to learn from a stage with nobody in it, and nothing to
    // wait for when nobody comes after.
    let anybody = |stage: &str| sites.iter().any(|s| s.stage == stage);
    let hours = if !anybody(&r.stage) || !anybody(next) {
        0
    } else if next == "few" {
        state.live().updates_wait_hours().min(FIRST_WAIT_HOURS)
    } else {
        state.live().updates_wait_hours()
    };
    let at = (chrono::Utc::now() + chrono::Duration::hours(hours)).format("%Y-%m-%dT%H:%M:%SZ").to_string();
    rows::set_stage(&state.db, &r.id, next, (hours > 0).then_some(at.as_str())).await
}

/// Update one site, or leave it as it was and stop.
async fn bring(state: &AppState, r: &Rollout, s: &RolloutSite, tenant: &Tenant) -> Result<()> {
    let from = if s.state == "working" { s.from_version.clone() } else { tenant.version_id.clone() };
    rows::site_state(&state.db, &r.id, &tenant.id, "working", "", from.as_deref(), None).await?;
    let begun = s.backup_id.as_deref().filter(|_| s.state == "working");
    match update_site(state, &r.version_id, Some(&r.id), tenant, from.as_deref(), begun).await {
        Ok(()) => {
            let version = rows::get(&state.db, &r.version_id).await.map(|v| v.label()).unwrap_or_default();
            pro_db::api::raise(&state.db, "site.updated", &tenant.id, &serde_json::json!({"version": version})).await;
            rows::site_state(&state.db, &r.id, &tenant.id, "done", "", None, None).await
        }
        Err(e) => {
            let why = if e.is_public() { e.public_message() } else { e.to_string() };
            tracing::error!(tenant = %tenant.slug, "was not updated: {why}");
            rows::site_state(&state.db, &r.id, &tenant.id, "failed", &why, None, None).await?;
            let problem = format!("{} could not be updated: {why}", tenant.name);
            rows::set_state(&state.db, &r.id, "paused", &problem).await?;
            tell_owner(state, &problem).await;
            Ok(())
        }
    }
}

async fn update_site(state: &AppState, to: &str, rollout: Option<&str>, tenant: &Tenant, from: Option<&str>, begun: Option<&str>) -> Result<()> {
    let was_running = state.supervisor.is_running(&tenant.id);
    let before = if was_running { crate::health::home(state, tenant).await } else { None };
    let old = Tenant { version_id: from.map(String::from), ..tenant.clone() };
    let new = Tenant { version_id: Some(to.to_string()), ..tenant.clone() };

    // Its database is about to be changed for good.
    let backup = match begun {
        // This program stopped in the middle. A backup made now could be of
        // the changed database.
        Some(id) => Some(pro_db::backups::get(&state.db, id).await?),
        None => crate::restores::make(state, &old, "pre_update")
            .await
            .map_err(|e| ProError::Unavailable(format!("no backup could be made first ({e}), so it was left as it is.")))?,
    };
    let Some(backup) = backup else {
        // No files, so nothing that could go wrong either.
        return rows::set_site(&state.db, &tenant.id, Some(to)).await;
    };
    if let Some(r) = rollout {
        rows::site_state(&state.db, r, &tenant.id, "working", "", None, Some(&backup.id)).await?;
    }

    let moved = async {
        // Visitors wait the second or two this takes.
        let _hold = state.supervisor.hold(&tenant.id).await;
        state.supervisor.stop(&tenant.id).await?;
        rows::set_site(&state.db, &tenant.id, Some(to)).await?;
        state.supervisor.ensure_running(&new).await
    }
    .await;
    let checked = match moved {
        Ok(_) => is_well(state, &new, before).await,
        Err(e) => Err(e),
    };
    let Err(why) = checked else {
        if !was_running {
            crate::sleep::put_to_sleep(state, &new, true).await?;
        }
        return Ok(());
    };

    // Back to how it was, version and content.
    rows::set_site(&state.db, &tenant.id, from).await?;
    let (archive, fetched) = crate::offsite::local_file(state, &backup).await?;
    let back = pro_provision::putback::put_over(&state.config, &state.supervisor, &old, &archive, &What::Everything).await;
    if fetched {
        let _ = tokio::fs::remove_file(&archive).await;
    }
    let why = if why.is_public() { why.public_message() } else { why.to_string() };
    Err(ProError::Unavailable(match back {
        Ok(()) => format!("{} It is back on the version it had, as it was before.", full_stop(&why)),
        Err(e) => format!("{} It could not be put back either: {e}. Its backup is on its Backups tab.", full_stop(&why)),
    }))
}

/// The version a site could have instead of its own.
pub async fn newer(state: &AppState, tenant: &Tenant) -> Result<Option<Version>> {
    Ok(rows::current(&state.db, CMS).await?.filter(|v| tenant.version_id.as_deref() != Some(&v.id)))
}

/// Queue the newest version for one site, before it is its turn. What it is
/// called.
pub async fn ask_update(state: &AppState, tenant: &Tenant) -> Result<String> {
    let Some(v) = newer(state, tenant).await? else {
        return Err(ProError::Conflict("This site has the newest version already.".into()));
    };
    if let Some(r) = rows::active(&state.db).await? {
        if rows::sites(&state.db, &r.id).await?.iter().any(|s| s.tenant_id == tenant.id && matches!(s.state.as_str(), "waiting" | "working")) {
            return Err(ProError::Conflict("A new version is coming to this site by itself. It gets it when it is its turn.".into()));
        }
    }
    pro_db::jobs::enqueue_unique(&state.db, "update_site", Some(&tenant.id), serde_json::json!({})).await?;
    Ok(v.label())
}

/// The job behind it. Not tried again by itself: when it fails the site is
/// back on what it had, and the next try would go the same way.
pub async fn one(state: &AppState, tenant: &Tenant) -> Result<()> {
    let Some(v) = newer(state, tenant).await? else { return Ok(()) };
    let said = serde_json::json!({"version": v.label()});
    match update_site(state, &v.id, None, tenant, tenant.version_id.as_deref(), None).await {
        Ok(()) => {
            pro_db::audit::record(&state.db, "system", "tenant.updated", Some(&tenant.id), Some(&tenant.account_id), said.clone()).await;
            pro_db::api::raise(&state.db, "site.updated", &tenant.id, &said).await;
        }
        Err(e) => {
            let why = if e.is_public() { e.public_message() } else { e.to_string() };
            tracing::error!(tenant = %tenant.slug, "was not updated: {why}");
            pro_db::audit::record(&state.db, "system", "tenant.update_failed", Some(&tenant.id), Some(&tenant.account_id), serde_json::json!({"reason": why})).await;
        }
    }
    Ok(())
}

/// `POST …/sites/{id}/update`.
pub async fn update_now(side: Side, State(state): State<AppState>, headers: HeaderMap, UrlPath(id): UrlPath<String>) -> Response {
    let back = format!("{}/settings", side.site(&id));
    reply::or_redirect(&back, &state.chrome(&headers), async {
        let here = Here::act(&state, &headers, side, &id, StaffRole::Admin).await?;
        here.is_up()?;
        let to = ask_update(&state, &here.tenant).await?;
        here.note(&state, "tenant.update_asked", serde_json::json!({"version": to})).await;
        Ok(redirect_with(&back, Flash::ok(format!("Vuuut {to} is being installed. The site is backed up first."))))
    }.await)
}

fn full_stop(text: &str) -> String {
    let text = text.trim_end_matches('.');
    format!("{text}.")
}

/// Whether a site is as well as it was before.
async fn is_well(state: &AppState, tenant: &Tenant, before: Option<(u16, i64)>) -> Result<()> {
    let after = crate::health::answers(state, tenant).await;
    match (after, before) {
        (None, _) => return Err(ProError::Unavailable("its home page did not answer.".into())),
        (Some((now, _)), _) if now >= 500 => return Err(ProError::Unavailable(format!("its home page fails with the new version ({now})."))),
        (Some((now, _)), Some((then, _))) if now >= 400 && then < 400 => {
            return Err(ProError::Unavailable(format!("its home page answered {then} before and {now} now.")));
        }
        _ => {}
    }
    if let Ok(status) = crate::site::status(state, tenant).await {
        // Without a “before” to compare with, a broken theme could be as old
        // as the site.
        if let (Some(problem), Some((then, _))) = (&status.theme_problem, before) {
            if then < 400 {
                return Err(ProError::Unavailable(format!("its theme does not work with the new version: {problem}")));
            }
        }
        let _ = crate::site::remember(state, tenant, &status).await;
    }
    Ok(())
}

async fn tell_owner(state: &AppState, problem: &str) {
    if !state.sends_notices() {
        return;
    }
    let line = format!("The update of the sites has stopped. {problem}");
    for to in crate::alerts::addresses(state).await.unwrap_or_default() {
        let message = pro_mail::templates::alerts(&state.platform_name(), &to, std::slice::from_ref(&line), &state.url("/owner/updates"));
        if let Err(e) = state.mailer().send(message).await {
            tracing::warn!("could not email the owner: {e}");
        }
    }
}

// ---------------------------------------------------------------------------
// On a site's Settings tab
// ---------------------------------------------------------------------------

/// Which version a site runs, and when it may get another.
pub async fn settings_part(state: &AppState, tenant: &Tenant, base: &str, can: bool) -> Result<String> {
    let version = match &tenant.version_id {
        Some(id) => rows::get(&state.db, id).await.map(|v| v.label()).unwrap_or_default(),
        None => pro_db::storage::report(&state.db, &tenant.id).await?.and_then(|(r, _)| r["version"].as_str().map(String::from)).unwrap_or_default(),
    };
    let options: String = std::iter::once((String::new(), "At any time".to_string()))
        .chain((0..24).step_by(2).map(|h| (h.to_string(), format!("From {h:02}:00 to {:02}:00 UTC", (h + WINDOW_HOURS) % 24))))
        .map(|(v, l)| format!(r#"<option value="{v}"{}>{l}</option>"#, view::flag("selected", tenant.update_hour.map(|h| h.to_string()).unwrap_or_default() == v)))
        .collect();
    let now = match newer(state, tenant).await? {
        Some(v) if can && tenant.status == TenantStatus::Active => view::rows(&view::row("upload", "blue", &format!("Vuuut {} is there", v.label()), "It comes by itself. If you want it now, the site is backed up and restarted.",
            &view::action_button(&format!("{base}/update"), "Update now", "outlined small", Some("Update now?|The site is backed up first, and visitors wait a second or two.")))),
        _ => String::new(),
    };
    Ok(format!(
        r#"{}{now}<form method="post" action="{base}/update-hour"><div class="card padded">{}<div class="inline-form">{}<button class="btn" type="submit"{}>Save</button></div>
<p class="hint">A new version of Vuuut is installed for you. The site is backed up first, and visitors wait a second or two while it restarts.</p></div></form>"#,
        view::section("Updates of Vuuut"),
        if version.is_empty() { String::new() } else { format!(r#"<p class="flat" style="margin-bottom:16px">This site runs Vuuut {}.</p>"#, view::esc(&version)) },
        view::select("hour", "Install updates", &options, None, !can),
        view::flag("disabled", !can),
    ))
}

/// `POST …/sites/{id}/update-hour`.
pub async fn set_hour(side: Side, State(state): State<AppState>, headers: HeaderMap, UrlPath(id): UrlPath<String>, body: String) -> Response {
    let back = format!("{}/settings", side.site(&id));
    reply::or_redirect(&back, &state.chrome(&headers), async {
        let here = Here::act(&state, &headers, side, &id, StaffRole::Admin).await?;
        let hour = match Fields::parse(&body).get("hour").as_str() {
            "" => None,
            h => Some(h.parse::<i64>().ok().filter(|h| (0..24).contains(h)).ok_or_else(|| ProError::BadRequest("Choose an hour.".into()))?),
        };
        rows::set_hour(&state.db, &here.tenant.id, hour).await?;
        Ok(redirect_with(&back, Flash::ok("Saved.")))
    }.await)
}

// ---------------------------------------------------------------------------
// The platform itself
// ---------------------------------------------------------------------------

/// Why the platform cannot change its own version here, if it cannot.
pub async fn cannot_switch(state: &AppState) -> Option<String> {
    let link = platform_link(state);
    if !link.is_symlink() {
        return Some(format!("It was not installed with deploy/install.sh: {} is not there.", link.display()));
    }
    None
}

/// The link the services start the platform through.
fn platform_link(state: &AppState) -> std::path::PathBuf {
    state.config.data_dir().join("platform")
}

const SWITCH: &str = include_str!("../../../deploy/switch-platform.sh");

/// Restart the platform on another of its builds. A script does it, outside
/// of the platform, as this very program is one of those restarted. If the
/// new build does not come up, the script goes back.
pub async fn switch_platform(state: &AppState, id: &str) -> Result<()> {
    if let Some(why) = cannot_switch(state).await {
        return Err(ProError::BadRequest(why));
    }
    let v = rows::get(&state.db, id).await?;
    if v.kind != PLATFORM {
        return Err(ProError::BadRequest("That is a build of Vuuut, not of the platform.".into()));
    }
    crate::offsite::platform_backup(state).await?;
    let script = state.config.run_dir().join("switch-platform.sh");
    std::fs::write(&script, SWITCH)?;
    let database = state.config.db_target()?.sqlite_path().map(|p| p.display().to_string()).unwrap_or_default();
    let unit = format!("--unit=vuuut-pro-switch-{}", &pro_core::ids::object_id()[16..]);
    let set = |k: &str, v: String| format!("--setenv={k}={v}");
    let out = tokio::process::Command::new("systemd-run")
        .args(["--quiet", "--collect", &unit])
        .arg(set("RUN", state.config.base_dir.display().to_string()))
        .arg(set("PRO_ENV", state.config.env.clone()))
        .arg(set("LINK", platform_link(state).display().to_string()))
        .arg(set("NEW", state.config.version_dir(id).display().to_string()))
        .arg(set("ID", id.into()))
        .arg(set("DATABASE", database))
        .arg(set("REPORT", crate::updates::dir(state).join("platform.json").display().to_string()))
        .arg(set("PANEL", state.config.panel_socket().display().to_string()))
        .args(["--", "/bin/bash"])
        .arg(&script)
        .output()
        .await
        .map_err(|e| ProError::Config(format!("systemd-run is needed for this: {e}")))?;
    if !out.status.success() {
        return Err(ProError::Internal(String::from_utf8_lossy(&out.stderr).trim().to_string()));
    }
    pro_db::audit::record(&state.db, "system", "platform.switched", None, None, serde_json::json!({"version": v.label()})).await;
    Ok(())
}

/// At a start of the platform: note which build it is now running.
pub async fn note_platform(state: &AppState) {
    let Ok(target) = std::fs::read_link(platform_link(state)) else { return };
    let Some(id) = target.file_name().map(|n| n.to_string_lossy().into_owned()) else { return };
    if rows::get(&state.db, &id).await.is_ok() {
        let _ = rows::set_current(&state.db, PLATFORM, &id).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_site_is_updated_in_the_hours_its_owner_chose() {
        assert!(is_time(None, 13));
        assert!(is_time(Some(2), 2) && is_time(Some(2), 4) && !is_time(Some(2), 5) && !is_time(Some(2), 1));
        assert!(is_time(Some(23), 23) && is_time(Some(23), 1) && !is_time(Some(23), 2), "over midnight");
    }

    #[test]
    fn own_sites_go_first_and_the_smallest_customers_next() {
        let t = |id: &str, own: bool, size: i64, status: &str| -> Tenant {
            serde_json::from_value(serde_json::json!({
                "id": id, "slug": id, "name": id, "account_id": "a", "plan_slug": "starter", "status": status, "port": 1,
                "period_start": "", "created_at": "", "updated_at": "", "storage_bytes": size,
                "billing_mode": if own { "internal" } else { "subscription" },
                "always_on": false, "noindex": false, "labels": "", "theme": "", "setup": "{}", "storage_warned": 0
            }))
            .unwrap()
        };
        let mut done = t("done", false, 1, "active");
        done.version_id = Some("v2".into());
        let mut copy = t("copy", false, 0, "active");
        copy.staging_of = Some("big".into());
        let sites = [t("big", false, 900, "active"), t("mine", true, 500, "active"), t("small", false, 10, "active"), t("closed", false, 5, "suspended"), t("gone", false, 5, "deleted"), done, copy];
        let order = plan(&sites, "v2", 1);
        let shown: Vec<String> = order.iter().map(|(id, stage)| format!("{stage}:{id}")).collect();
        assert_eq!(shown, ["own:mine", "few:small", "all:copy", "all:closed", "all:big"]);
        assert!(plan(&sites, "v2", 0).iter().all(|(_, stage)| *stage != "few"));
    }
}
