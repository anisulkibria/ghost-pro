//! The Backups tab, and putting a backup back.
//!
//! A site that is up is never simply overwritten: a backup of how it is now
//! comes first, so that a restore can be undone, and what was there is only
//! thrown away once the site answers again (see `pro_provision::putback`).
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::response::Response;
use pro_core::plans::bytes_display;
use pro_core::{ProError, Result, StaffRole, Tenant};
use pro_db::backups::{self, Backup, Restore};
use pro_provision::putback::What;
use serde_json::json;
use std::collections::HashMap;

use crate::here::{Fields, Here, Side};
use crate::owner_site::{capital, Part};
use crate::reply::{self, redirect_with};
use crate::state::AppState;
use crate::view::{self, attr, esc, BannerKind, Flash};

/// How long “Undo” is offered.
const UNDO_DAYS: i64 = 7;

fn what_label(what: &str) -> String {
    match what.split_once(':') {
        Some(("theme", names)) => format!("the theme {}", names.split(':').next().unwrap_or("")),
        _ => match what {
            "database" => "the database".into(),
            "files" => "the files".into(),
            _ => "everything".into(),
        },
    }
}

/// `everything`, `database`, `files` or `theme:name:the one before it`.
pub fn parse_what(what: &str) -> Result<What> {
    let mut parts = what.split(':');
    let (key, theme) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
    What::parse(key, theme).ok_or_else(|| ProError::BadRequest("Choose what to put back.".into()))
}

/// Where a backup is, in words. Only the owner knows of the bucket.
fn kept(b: &Backup) -> String {
    match (b.is_here(), b.is_away(), &b.remote_error) {
        (true, true, _) => "Here and away".into(),
        (false, true, _) => "Away only".into(),
        (true, false, Some(e)) => format!(r#"Here only<span class="sub">{}</span>"#, esc(e)),
        _ => "Here only".into(),
    }
}

/// How the last restore or staging push went. Refreshes itself while there is
/// something to wait for.
pub async fn progress(state: &AppState, here: &Here, page: &str) -> Result<String> {
    let Some(r) = backups::last_restore(&state.db, here.id()).await? else { return Ok(String::new()) };
    let pushed = r.kind == "push";
    if page.ends_with("/staging") && !pushed && r.status != "working" {
        return Ok(String::new());
    }
    Ok(match r.status.as_str() {
        "working" => format!(
            r#"<meta http-equiv="refresh" content="3;url={page}">{}"#,
            view::banner(BannerKind::Info, &format!(
                "<strong>{}.</strong> A backup of the site as it is now is made first. The site is away for a few seconds near the end.",
                if pushed { "Staging is going live".to_string() } else { format!("Putting {} back", esc(&what_label(&r.what))) }
            )),
            page = attr(page),
        ),
        "failed" if is_recent(&r) => view::banner(BannerKind::Error, &format!(
            "<strong>{}</strong> The site is as it was before. {}",
            if pushed { "Staging did not go live." } else { "The backup was not put back." },
            esc(&r.problem),
        )),
        "done" if is_recent(&r) => {
            let undo = match &r.safety_id {
                Some(id) if here.can(StaffRole::Admin) && backups::get(&state.db, id).await.is_ok() => view::action_button(
                    &format!("{}/backups/undo/{}", here.base(), r.id), "Undo", "small outlined",
                    Some("Undo this?|The site goes back to how it was just before. What was written since then is lost, but a backup of it is made first."),
                ),
                _ => String::new(),
            };
            view::banner(BannerKind::Ok, &format!(
                "<strong>{}</strong> {}. {undo}",
                if pushed { format!("Staging went live: {}.", esc(&what_label(&r.what))) } else { format!("Put {} back.", esc(&what_label(&r.what))) },
                esc(&capital(&view::when(r.finished_at.as_deref()))),
            ))
        }
        _ => String::new(),
    })
}

fn is_recent(r: &Restore) -> bool {
    r.finished_at.as_deref().is_some_and(|at| at > pro_core::days_from_now(-UNDO_DAYS).as_str())
}

pub async fn part(state: &AppState, here: &Here) -> Result<String> {
    let t = &here.tenant;
    let base = here.base();
    let owner = here.is_owner_side();
    let mut out = progress(state, here, &format!("{base}/backups")).await?;
    let plan = state.live().plan_for(t);
    let (every, keep) = plan.as_ref().map(|p| (p.backup_every(), p.backups_to_keep())).unwrap_or((24, 5));
    let exporting = pro_db::jobs::is_queued(&state.db, "export_site", &t.id).await?;
    let making = pro_db::jobs::is_queued(&state.db, "backup_tenant", &t.id).await?;
    if exporting || making {
        out.push_str(&format!(r#"<meta http-equiv="refresh" content="4;url={}/backups">"#, attr(&base)));
    }
    if here.can(StaffRole::Support) {
        out.push_str(&view::rows(&format!(
            "{}{}",
            view::row("archive", "blue", "Back up now",
                &format!("The database, uploads and themes, as they are at this moment. One is also made {}, and the last {keep} are kept.",
                    if every == 24 { "every day".to_string() } else { format!("every {every} hours") }),
                &if making { r#"<span class="muted">Being made</span>"#.to_string() } else { view::action_button(&format!("{base}/backup"), "Back up now", "outlined small", None) }),
            view::row("download", "purple", "Take this site with you",
                "One file with everything in it, ready to run on a server of your own. Setup steps are inside, in README.txt.",
                &if exporting { r#"<span class="muted">Being made</span>"#.to_string() } else { view::action_button(&format!("{base}/export"), "Make the file", "outlined small", None) }),
        )));
    }

    let list = backups::list_for_tenant(&state.db, &t.id, 60).await?;
    let rows: String = list
        .iter()
        .map(|b| format!(
            r#"<tr><td>{when}<span class="sub">{exact}</span></td><td class="num">{size}</td><td>{reason}</td>{kept}
<td class="end"><a class="btn tonal small" href="{base}/backups/{id}">{dl} Download</a>{restore}</td></tr>"#,
            when = esc(&view::when(Some(&b.created_at))),
            exact = esc(&exact(&b.created_at)),
            size = if b.size_bytes > 0 { esc(&bytes_display(b.size_bytes)) } else { "—".into() },
            reason = esc(backups::reason_label(&b.reason)),
            kept = if owner { format!("<td>{}</td>", kept(b)) } else { String::new() },
            id = attr(&b.id),
            dl = view::svg("download"),
            restore = if here.can(StaffRole::Admin) && b.reason != "export" {
                format!(r#" <a class="btn text small" href="{base}/backups/{}/restore">Restore</a>"#, attr(&b.id))
            } else { String::new() },
        ))
        .collect();
    out.push_str(&view::section("Backups"));
    let heads: &[&str] = if owner { &["Made", "num:Size", "Why", "Kept", "end:"] } else { &["Made", "num:Size", "Why", "end:"] };
    out.push_str(&view::table(heads, &if rows.is_empty() { view::empty_row(heads.len(), "No backups yet. The first one is made within a day.") } else { rows }));
    Ok(out)
}

fn exact(at: &str) -> String {
    pro_core::parse_iso(at).map(|t| t.format("%-d %b %Y, %H:%M UTC").to_string()).unwrap_or_default()
}

async fn of_site(state: &AppState, tenant: &Tenant, id: &str) -> Result<Backup> {
    let b = backups::get(&state.db, id).await?;
    if b.tenant_id != tenant.id {
        return Err(ProError::NotFound("No such backup.".into()));
    }
    Ok(b)
}

/// `GET …/backups/{id}/restore`: what to put back, and where.
pub async fn form(side: Side, State(state): State<AppState>, headers: HeaderMap, Path((id, backup)): Path<(String, String)>, Query(query): Query<HashMap<String, String>>) -> Response {
    let result = async {
        let here = Here::look(&state, &headers, side, &id, StaffRole::Admin).await?;
        let b = of_site(&state, &here.tenant, &backup).await?;
        let base = here.base();
        let up = here.is_up().is_ok();
        let gone = !crate::agent::files(&state, &here.tenant).await?.0;
        let choice = |key: &str, title: &str, about: &str, on: bool| {
            format!(
                r#"<label class="choice"><input type="radio" name="what" value="{key}"{}><span><b>{title}</b><span>{about}</span></span></label>"#,
                view::flag("checked", on)
            )
        };
        let new_site = match side {
            Side::Owner => format!("/owner/mine/new?backup={}", attr(&b.id)),
            Side::Customer => format!("/dashboard/new?backup={}", attr(&b.id)),
        };
        let over = if up {
            format!(
                r#"{}<form method="post" action="{base}/backups/{}/restore"><div class="card padded"><div class="choices">{}{}{}</div>
<p class="hint">A backup of the site as it is now is made first, so you can undo this for {UNDO_DAYS} days.</p>
<div class="btns"><button class="btn" type="submit">Put it back</button><a class="btn text" href="{base}/backups">Cancel</a></div></div></form>"#,
                view::section("Over this site"),
                attr(&b.id),
                choice("everything", "Everything", "The site goes back to how it was then.", true),
                choice("database", "Only the database", "Posts, pages, members, orders and settings. Uploads and themes stay as they are now.", false),
                choice("files", "Only the files", "Pictures, other uploads and themes. Posts and members stay as they are now.", false),
            )
        } else if gone && side == Side::Owner {
            format!(
                r#"{}<form method="post" action="{base}/backups/{}/restore"><input type="hidden" name="what" value="everything"><div class="card padded"><p class="flat">This site has no files on the server any more. The backup brings it back, open to the public.</p>
<div class="btns"><button class="btn" type="submit">Bring the site back</button><a class="btn text" href="{base}/backups">Cancel</a></div></div></form>"#,
                view::section("Over this site"), attr(&b.id),
            )
        } else {
            view::banner(BannerKind::Info, "This site is not up, so nothing can be put back over it. You can make a new site from the backup.")
        };
        let inner = format!(
            r#"{}{over}{}{}"#,
            view::rows(&view::row("history", "blue", &format!("Backup of {}", exact(&b.created_at)),
                &esc(&format!("{}{}", backups::reason_label(&b.reason), if b.size_bytes > 0 { format!(", {}", bytes_display(b.size_bytes)) } else { String::new() })), "")),
            view::section("As a new site"),
            view::rows(&view::row("add", "green", "Make a new site from it",
                "At an address of its own, with everything the backup has. This site stays as it is.",
                &format!(r#"<a class="btn outlined small" href="{new_site}">New site</a>"#))),
        );
        here.page(&state, &headers, Part::Backups, &query, &inner).await
    }.await;
    crate::here::page_or_sign_in(&state, &headers, side, result)
}

/// Queue putting a backup over its site, and note that it is under way.
pub async fn queue(state: &AppState, here: &Here, backup_id: &str, what: &str, kind: &str) -> Result<()> {
    parse_what(what)?;
    let busy = backups::last_restore(&state.db, here.id()).await?.is_some_and(|r| r.status == "working");
    if busy {
        return Err(ProError::Conflict("Something is being put back on this site already. Wait until it is done.".into()));
    }
    let id = backups::begin_restore(&state.db, here.id(), backup_id, what, kind).await?;
    pro_db::jobs::enqueue(&state.db, "put_back", Some(here.id()), json!({"restore_id": id})).await?;
    here.note(state, if kind == "push" { "tenant.staging_pushed" } else { "tenant.restored" }, json!({"backup": backup_id, "what": what})).await;
    Ok(())
}

/// `POST …/backups/{id}/restore`.
pub async fn restore(side: Side, State(state): State<AppState>, headers: HeaderMap, Path((id, backup)): Path<(String, String)>, body: String) -> Response {
    let back = format!("{}/backups", side.site(&id));
    reply::or_redirect(&back, &state.chrome(&headers), async {
        let here = Here::act(&state, &headers, side, &id, StaffRole::Admin).await?;
        let b = of_site(&state, &here.tenant, &backup).await?;
        if side == Side::Owner && !crate::agent::files(&state, &here.tenant).await?.0 {
            // Nothing to put it over: the whole site comes back.
            pro_db::jobs::enqueue_unique(&state.db, "restore_tenant", Some(&here.tenant.id), json!({"backup_id": b.id})).await?;
            here.note(&state, "tenant.restore_scheduled", json!({"backup": b.id})).await;
            return Ok(redirect_with(&back, Flash::ok("The site is being brought back.")));
        }
        here.is_up()?;
        queue(&state, &here, &b.id, &Fields::parse(&body).get("what"), "restore").await?;
        Ok(reply::redirect(&back))
    }.await)
}

/// `POST …/backups/undo/{restore}`: put the backup made just before it back.
pub async fn undo(side: Side, State(state): State<AppState>, headers: HeaderMap, Path((id, restore)): Path<(String, String)>) -> Response {
    let back = format!("{}/backups", side.site(&id));
    reply::or_redirect(&back, &state.chrome(&headers), async {
        let here = Here::act(&state, &headers, side, &id, StaffRole::Admin).await?;
        here.is_up()?;
        let r = backups::get_restore(&state.db, &restore).await?;
        let safety = r.safety_id.clone().filter(|_| r.tenant_id == id && r.status == "done" && is_recent(&r));
        let safety = safety.ok_or_else(|| ProError::NotFound("There is nothing to undo.".into()))?;
        of_site(&state, &here.tenant, &safety).await?;
        // Only what was changed goes back. After a theme, that is the theme
        // the site wore before it.
        let what = match r.what.split(':').collect::<Vec<_>>()[..] {
            ["theme", new, old] => format!("theme:{old}:{new}"),
            _ => r.what.clone(),
        };
        queue(&state, &here, &safety, &what, "restore").await?;
        Ok(reply::redirect(&back))
    }.await)
}

/// `POST …/export`: one file to run the site from elsewhere.
pub async fn export(side: Side, State(state): State<AppState>, headers: HeaderMap, Path(id): Path<String>) -> Response {
    let back = format!("{}/backups", side.site(&id));
    reply::or_redirect(&back, &state.chrome(&headers), async {
        let here = Here::act(&state, &headers, side, &id, StaffRole::Support).await?;
        if !here.tenant.status.is_routable() {
            return Err(ProError::BadRequest("This site has no files to take.".into()));
        }
        pro_db::jobs::enqueue_unique(&state.db, "export_site", Some(&id), json!({})).await?;
        here.note(&state, "tenant.exported", json!({})).await;
        Ok(redirect_with(&back, Flash::ok("The file is being made. It appears below, called “To take away”.")))
    }.await)
}

// ---------------------------------------------------------------------------
// The jobs behind it
// ---------------------------------------------------------------------------

/// Make a backup of a site. `None` when it has no files.
pub async fn make(state: &AppState, tenant: &Tenant, reason: &str) -> Result<Option<Backup>> {
    let dir = state.config.tenant_dir(&tenant.id);
    if !dir.exists() {
        return Ok(None);
    }
    let stamp = chrono::Utc::now().format("%Y%m%d-%H%M%S%3f").to_string();
    let name = if reason == "export" { format!("{}-site-{stamp}.zip", tenant.slug) } else { format!("{}-{stamp}.zip", tenant.slug) };
    let archive = state.config.backup_dir().join(&tenant.slug).join(name);
    // Copied first, so the archive holds the database as it was at one moment
    // and not as it was while being read.
    let scratch = state.config.data_dir().join("tmp").join(format!("{}-{stamp}", tenant.id));
    let snapshot = pro_provision::backup::copy_database(&dir, &state.config.tenants.env, &scratch).await?;
    let made = async {
        let size = if reason == "export" {
            let origin = state.config.public_origin(&crate::own::host_of(state, tenant).await?);
            pro_provision::backup::pack_to_take_away(&dir, &archive, snapshot.clone(), &origin).await?
        } else {
            pro_provision::pack(&dir, &archive, snapshot.clone()).await?
        };
        // A backup nobody has read is a hope, not a backup.
        pro_provision::backup::verify(&archive).await?;
        Ok::<_, ProError>(size)
    }
    .await;
    if let Some(path) = snapshot {
        let _ = tokio::fs::remove_file(path).await;
    }
    let size = match made {
        Ok(size) => size as i64,
        Err(e) => {
            let _ = tokio::fs::remove_file(&archive).await;
            return Err(e);
        }
    };
    // Downloaded through the panel, which the backups folder belongs to.
    pro_core::owner::settle(archive.parent().unwrap_or(&archive), &state.config.backup_dir());
    let backup = backups::record(&state.db, &tenant.id, &archive.to_string_lossy(), size, reason).await?;
    if reason != "export" && state.live().offsite().is_some() {
        pro_db::jobs::enqueue(&state.db, "copy_backup", Some(&tenant.id), json!({"backup_id": backup.id})).await?;
    }
    tracing::info!(tenant = %tenant.slug, "backed up {} to {}", bytes_display(size), archive.display());
    prune(state, tenant).await;
    Ok(Some(backup))
}

/// Backups made just before something changed. Three are enough to go back
/// past a mistake made twice.
const SAFETY_KEPT: i64 = 3;

/// Keep as many as the plan says, and a few of the safety ones.
async fn prune(state: &AppState, tenant: &Tenant) {
    let keep = state.live().plan_for(tenant).map(|p| p.backups_to_keep()).unwrap_or(5);
    for (keep, safety) in [(keep, false), (SAFETY_KEPT, true)] {
        let old = match backups::take_pruned(&state.db, &tenant.id, keep, safety).await {
            Ok(rows) => rows,
            Err(e) => {
                tracing::warn!("could not list old backups: {e}");
                continue;
            }
        };
        for (id, path) in old {
            let _ = tokio::fs::remove_file(&path).await;
            // The one with a copy elsewhere can still be restored from there.
            let away = backups::get(&state.db, &id).await.is_ok_and(|b| b.is_away());
            let _ = if away { backups::forget_local(&state.db, &id).await } else { backups::remove(&state.db, &id).await };
        }
    }
}

/// Put a backup over its site, or a staging copy over the site it was made
/// of. Never tried again by itself: what went wrong is on the Backups tab.
pub async fn put_back_job(state: &AppState, tenant: &Tenant, restore_id: &str) -> Result<()> {
    let restore = backups::get_restore(&state.db, restore_id).await?;
    if restore.status != "working" || restore.tenant_id != tenant.id {
        return Ok(());
    }
    let done = put_back(state, tenant, &restore).await;
    if let Err(e) = &done {
        tracing::error!(tenant = %tenant.slug, "could not put {} back: {e}", restore.what);
    }
    let problem = done.err().map(|e| if e.is_public() { e.public_message() } else { "Something went wrong on the server.".to_string() });
    backups::finish_restore(&state.db, &restore.id, problem.as_deref()).await
}

async fn put_back(state: &AppState, tenant: &Tenant, restore: &Restore) -> Result<()> {
    let what = parse_what(&restore.what)?;
    let push = restore.kind == "push";
    // Taken once. After a restart of the platform halfway, a second one would
    // be of half a site.
    if restore.safety_id.is_none() {
        let safety = make(state, tenant, if push { "pre_push" } else { "pre_restore" })
            .await?
            .ok_or_else(|| ProError::NotFound("This site has no files.".into()))?;
        backups::set_safety(&state.db, &restore.id, &safety.id).await?;
    }
    if push {
        crate::staging::put_live(state, tenant, &what).await?;
    } else {
        let backup = backups::get(&state.db, &restore.backup_id).await?;
        let (archive, fetched) = crate::offsite::local_file(state, &backup).await?;
        let done = pro_provision::putback::put_over(&state.config, &state.supervisor, tenant, &archive, &what).await;
        if fetched {
            let _ = tokio::fs::remove_file(&archive).await;
        }
        done?;
    }
    pro_db::tenants::set_next_wake(&state.db, &tenant.id, None).await?;
    if let Ok(status) = crate::site::status(state, tenant).await {
        pro_db::tenants::set_theme_if_known(&state.db, tenant, &status.theme).await?;
        let _ = crate::site::remember(state, tenant, &status).await;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_put_back_is_read_and_said() {
        assert_eq!(parse_what("database").unwrap(), What::Database);
        assert_eq!(parse_what("theme:halogen:source").unwrap(), What::Theme("halogen".into()));
        assert_eq!(what_label("theme:halogen:source"), "the theme halogen");
        for bad in ["", "all", "theme", "theme:../x"] {
            assert!(parse_what(bad).is_err(), "{bad}");
        }
    }
}
