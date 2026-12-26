//! The owner's Backups screen: whether every site is safe, and connecting the
//! storage the copies go to.
//!
//! The same values can be typed in Settings → Backups. This is the way for
//! somebody who has just opened Cloudflare and wants to know what to copy
//! where: nothing is saved before it has been tried.
use axum::extract::{Query, State};
use axum::http::{header, HeaderMap, HeaderValue};
use axum::response::Response;
use pro_core::settings::Offsite;
use pro_core::{ProError, Result, Staff, StaffRole, TenantStatus};
use pro_db::backups as rows;
use serde_json::{json, Value};
use std::collections::HashMap;

use crate::auth;
use crate::console::{shell, Tab};
use crate::here::Fields;
use crate::offsite::bucket;
use crate::reply::{self, redirect_with};
use crate::state::AppState;
use crate::view::{self, attr, esc, BannerKind, Flash};

const HERE: &str = "/owner/backups";

/// What somebody typed for the address, as one the storage answers at. In
/// Cloudflare's dashboard both the account's number and the whole address are
/// there to copy, the latter with the bucket behind it. Answers with the
/// bucket as well when it was in there.
fn address(kind: &str, typed: &str, eu: bool, local: bool) -> Result<(String, Option<String>)> {
    let typed = typed.trim().trim_end_matches('/');
    let is_id = typed.len() == 32 && typed.chars().all(|c| c.is_ascii_hexdigit());
    if kind == "r2" && is_id {
        return Ok((format!("https://{}.{}r2.cloudflarestorage.com", typed.to_lowercase(), if eu { "eu." } else { "" }), None));
    }
    let bad = || {
        ProError::BadRequest(
            if kind == "r2" {
                "That is not a Cloudflare account ID, which has 32 letters and numbers, nor an address ending in r2.cloudflarestorage.com."
            } else {
                "The address starts with https://."
            }
            .into(),
        )
    };
    // On a computer of one's own the storage may be a program on it too.
    if let (true, "s3", Some(rest)) = (local, kind, typed.strip_prefix("http://")) {
        if rest.starts_with("127.0.0.1") || rest.starts_with("localhost") {
            return Ok((typed.to_string(), None));
        }
    }
    let rest = typed.strip_prefix("https://").ok_or_else(bad)?;
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    if host.is_empty() || host.contains(['@', ' ', '?', '#']) || (kind == "r2" && !host.ends_with(".r2.cloudflarestorage.com")) {
        return Err(bad());
    }
    Ok((format!("https://{host}"), Some(path.to_string()).filter(|p| !p.is_empty() && !p.contains('/'))))
}

fn is_r2(o: &Offsite) -> bool {
    o.endpoint.contains(".r2.cloudflarestorage.com")
}

/// The form to connect with. `now` fills it in when something is connected.
fn form(kind: &str, now: Option<&Offsite>, has_password: bool) -> String {
    let r2 = kind == "r2";
    let of = |f: fn(&Offsite) -> &str| now.map(f).unwrap_or("");
    let plain = r#" autocomplete="off" autocapitalize="none" spellcheck="false""#;
    let steps = if r2 {
        format!(
            r#"<ol class="steps"><li>In Cloudflare open <b>R2 Object Storage</b> and create a bucket. Leave it private.</li>
<li>There, open <b>API tokens</b> and create one with <b>Object Read &amp; Write</b>, for that bucket only.</li>
<li>Cloudflare then shows an Access Key ID and a Secret Access Key once. Copy both here, with your account ID.</li></ol>
<p><a class="btn outlined small" href="https://dash.cloudflare.com/?to=/:account/r2/overview" target="_blank" rel="noopener">{} Open R2 in Cloudflare</a></p>"#,
            view::svg("open")
        )
    } else {
        r#"<p class="hint">Any storage that speaks the S3 protocol: Backblaze B2, AWS S3, Hetzner, Wasabi. Use a private bucket for this alone, and keys that can read and write only it.</p>"#.to_string()
    };
    format!(
        r#"<form method="post" action="{HERE}/connect" id="connect"><input type="hidden" name="kind" value="{kind}"><div class="card padded">{steps}
{account}{place}{bucket}{region}{key}{secret}{password}<div class="btns"><button class="btn" type="submit">Check and connect</button></div></div></form>"#,
        account = view::field_full("account", if r2 { "Account ID, or the S3 API address" } else { "Address, such as https://s3.eu-central-1.amazonaws.com" }, "text", of(|o| &o.endpoint), None, &format!(" required{plain}")),
        place = if r2 && now.is_none() {
            r#"<label class="tick" style="margin:-6px 0 20px"><input type="checkbox" name="eu" value="1"> The bucket is in the European Union jurisdiction</label>"#
        } else { "" },
        bucket = view::field_full("bucket", "Bucket name", "text", of(|o| &o.bucket), None, &format!(" required{plain}")),
        region = if r2 { String::new() } else { view::field_full("region", "Region, such as eu-central-1", "text", of(|o| &o.region), None, plain) },
        key = view::field_full("access_key", "Access Key ID", "text", of(|o| &o.access_key), None, &format!(" required{plain}")),
        secret = view::field_full("secret_key", "Secret Access Key", "password", "", now.map(|_| "Leave it empty to keep the one that is saved."), &format!(r#"{} autocomplete="new-password""#, if now.is_some() { "" } else { " required" })),
        password = if has_password {
            r#"<p class="hint">Copies go on being encrypted with the backup password you have. A new one would lock you out of the copies made so far.</p>"#.to_string()
        } else {
            view::field_full("password", "Backup password (optional)", "password", "", Some("Copies are encrypted with it before they leave this server. Leave it empty and one is made for you, which you can then download."), r#" minlength="12" autocomplete="new-password""#)
        },
    )
}

pub async fn page(State(state): State<AppState>, headers: HeaderMap, Query(query): Query<HashMap<String, String>>) -> Response {
    let chrome = state.chrome(&headers);
    reply::or_page_or_signin("/owner/signin", &chrome, async {
        let member = auth::staff(&state, &headers).await?;
        let body = draw(&state, &member, &query).await?;
        Ok(shell(&state, chrome.theme, "Backups", Tab::Backups, &member, Flash::from_query(&query).as_ref(), &body))
    }.await)
}

async fn draw(state: &AppState, member: &Staff, query: &HashMap<String, String>) -> Result<String> {
    let live = state.live();
    let is_owner = member.can(StaffRole::Owner);
    let entered = live.offsite_as_entered();
    let on = live.offsite().is_some();
    let (safe, sites, error) = rows::copy_health(&state.db).await?;
    let act = |what: &str, label: &str, class: &str, ask: Option<&str>| view::action_button(&format!("{HERE}/{what}"), label, class, ask);

    let mut out = view::page_head(
        "Backups",
        "Every site is backed up on this server. With storage connected, each backup is also encrypted and copied away from it.",
        r#"<a class="btn text" href="/owner/settings/backups">All settings</a>"#,
    );

    // ---- the storage -------------------------------------------------------
    let changing = query.get("change").is_some();
    let kind = match query.get("kind").map(String::as_str) {
        Some("s3") => "s3",
        Some("r2") => "r2",
        _ if entered.as_ref().is_some_and(|o| !is_r2(o)) => "s3",
        _ => "r2",
    };
    if let (Some(o), false) = (&entered, changing) {
        let name = if is_r2(o) { "Cloudflare R2" } else { "S3 storage" };
        let mut buttons = String::new();
        if is_owner {
            buttons.push_str(&act("test", "Test", "outlined small", None));
            buttons.push_str(&format!(r#"<a class="btn text small" href="{HERE}?change=1">Change</a>"#));
            buttons.push_str(&if on {
                act("stop", "Stop copying", "text danger small", Some("Stop copying backups?|New backups stay on this server only. The copies already made are kept, and can still be restored."))
            } else {
                act("start", "Start copying", "small", None)
            });
        }
        out.push_str(&view::section("Storage"));
        let mut list = view::row(
            if on { "check" } else { "stop" }, if on { "green" } else { "slate" },
            &format!("{name} {}", if on { "is connected" } else { "is set up, but switched off" }),
            &format!(r#"Bucket <b>{}</b> at <span class="mono">{}</span>. Copies are kept for {} days."#, esc(&o.bucket), esc(o.endpoint.trim_start_matches("https://")), o.keep_days),
            &buttons,
        );
        if is_owner {
            list.push_str(&view::row("key", "amber", "Recovery sheet",
                "What you need to open the copies on another server, the backup password among it. Without that password nobody can open them. Keep the sheet somewhere other than this server.",
                &act("recovery", "Download", "outlined small", None)));
        }
        out.push_str(&view::rows(&list));
    } else if is_owner {
        out.push_str(&view::section(if changing { "Change the storage" } else { "Connect storage" }));
        if !changing {
            out.push_str(&view::banner(BannerKind::Warn, "<strong>The backups are only on this server.</strong> If its disk fails, the sites and their backups are lost together."));
        }
        let extra = if changing { "&change=1" } else { "" };
        out.push_str(&view::seg_bar(&[
            (format!("{HERE}?kind=r2{extra}"), "Cloudflare R2".into(), None, kind == "r2"),
            (format!("{HERE}?kind=s3{extra}"), "Other S3 storage".into(), None, kind == "s3"),
        ]));
        out.push_str(&form(kind, entered.as_ref().filter(|o| is_r2(o) == (kind == "r2")), live.secret_is_set("backup.password")));
    } else {
        out.push_str(&view::banner(BannerKind::Info, "No storage is connected yet. Somebody with the Owner role can do that here."));
    }

    // ---- how it is going ----------------------------------------------------
    let platform = rows::platform(&state.db).await?;
    let last = platform.first();
    out.push_str(&view::section("How it is going"));
    let mut list = view::row(
        "archive", if safe == sites && on { "green" } else { "amber" },
        &if sites == 0 { "No sites to back up yet".into() } else if on { format!("{safe} of {sites} sites have a copy from the last two days") } else { format!("{sites} site{} backed up on this server only", if sites == 1 { "" } else { "s" }) },
        &esc(&match (&error, on) {
            (Some(e), true) => format!("The last problem: {e}"),
            (None, true) => "Each backup is copied within minutes of being made.".into(),
            (_, false) => "Nothing is copied away.".into(),
        }),
        &if on && is_owner && safe < sites { act("copy", "Copy what is missing", "outlined small", None) } else { String::new() },
    );
    list.push_str(&view::row(
        "shield", if last.is_some_and(|b| b.remote_at.is_some()) { "green" } else { "amber" }, "The platform itself",
        &esc(&match last {
            None => "Its database, settings and keys have not been backed up yet.".to_string(),
            Some(b) => format!("Its database, settings and keys, backed up {}. {}", view::when(Some(&b.created_at)), match (&b.remote_at, &b.remote_error) {
                (Some(_), _) => "Copied away too.".to_string(),
                (_, Some(e)) => format!("Not copied: {e}"),
                _ => "On this server only.".to_string(),
            }),
        }),
        &if is_owner { act("platform", "Back up now", "outlined small", None) } else { String::new() },
    ));
    out.push_str(&view::rows(&list));

    // ---- site by site --------------------------------------------------------
    let newest = rows::newest(&state.db).await?;
    let mut table = String::new();
    for t in pro_db::tenants::list(&state.db, Some(TenantStatus::Active), None, 100_000, 0).await?.iter().filter(|t| !t.is_staging()) {
        let of = newest.get(&t.id);
        let away = of.and_then(|n| n.1.as_deref());
        table.push_str(&format!(
            r#"<tr><td><a class="lead" href="/owner/sites/{id}/backups">{name}</a></td><td>{here}</td><td>{away}</td></tr>"#,
            id = attr(&t.id),
            name = esc(&t.name),
            here = of.map(|n| esc(&view::when(Some(&n.0)))).unwrap_or_else(|| view::status_pill("None yet", view::PillKind::Warn)),
            away = match away {
                Some(at) => esc(&view::when(Some(at))),
                None if on => view::status_pill("Not yet", view::PillKind::Warn),
                None => r#"<span class="muted">Off</span>"#.into(),
            },
        ));
    }
    out.push_str(&view::section("Site by site"));
    out.push_str(&view::table(&["Site", "Last backup", "Last copy away"], &if table.is_empty() { view::empty_row(3, "No sites yet.") } else { table }));
    out.push_str(r#"<p class="hint">How often sites are backed up, and how many backups are kept, is set per plan under <a href="/owner/plans">Plans</a>.</p>"#);
    Ok(out)
}

async fn owner(state: &AppState, headers: &HeaderMap) -> Result<Staff> {
    auth::require_same_origin(headers, &state.config.host())?;
    auth::staff_with(state, headers, StaffRole::Owner).await
}

async fn save(state: &AppState, member: &Staff, changes: Vec<(&str, Value)>) -> Result<()> {
    let changes: Vec<(String, Option<Value>)> = changes.into_iter().map(|(k, v)| (k.to_string(), Some(v))).collect();
    state.settings.save(&state.db, &changes, member.role, &format!("staff:{}", member.id)).await?;
    state.tell(crate::state::News::Settings);
    Ok(())
}

/// Copy every backup that is on this server and nowhere else.
async fn catch_up(state: &AppState) -> Result<usize> {
    let missing = rows::uncopied(&state.db, "").await?;
    for b in &missing {
        pro_db::jobs::enqueue(&state.db, "copy_backup", Some(&b.tenant_id), json!({"backup_id": b.id})).await?;
    }
    pro_db::jobs::enqueue_unique(&state.db, "backup_platform", None, json!({})).await?;
    Ok(missing.len())
}

/// `POST /owner/backups/connect`.
pub async fn connect(State(state): State<AppState>, headers: HeaderMap, body: String) -> Response {
    let form = Fields::parse(&body);
    let kind = if form.get("kind") == "s3" { "s3" } else { "r2" };
    let live = state.live();
    let changing = live.offsite_as_entered().is_some();
    let back = format!("{HERE}?kind={kind}{}", if changing { "&change=1" } else { "" });
    let chrome = state.chrome(&headers);
    reply::or_redirect(&back, &chrome, async {
        let member = owner(&state, &headers).await?;
        let old = live.offsite_as_entered();
        let (endpoint, in_address) = address(kind, &form.get("account"), form.has("eu"), state.config.host_is_local())?;
        let name = match form.get("bucket") {
            typed if !typed.is_empty() => typed,
            _ => in_address.unwrap_or_default(),
        };
        if name.is_empty() || name.contains('/') {
            return Err(ProError::BadRequest("Write the name of the bucket.".into()));
        }
        let secret_key = match (form.get("secret_key"), &old) {
            (typed, _) if !typed.is_empty() => typed,
            (_, Some(old)) => old.secret_key.clone(),
            _ => return Err(ProError::BadRequest("The Secret Access Key is missing. Cloudflare shows it only once; if it is lost, make a new token.".into())),
        };
        let kept = live.secret_is_set("backup.password").then(|| old.as_ref().map(|o| o.password.clone()).or_else(|| live.backup_password())).flatten();
        let made = kept.is_none() && form.raw("password").is_empty();
        let password = match kept {
            Some(p) => p,
            None if made => pro_core::ids::secret_token().chars().take(32).collect::<String>(),
            None if form.raw("password").chars().count() < 12 => return Err(ProError::BadRequest("The backup password needs at least 12 characters.".into())),
            None => form.raw("password"),
        };
        let offsite = Offsite {
            endpoint,
            bucket: name,
            region: Some(form.get("region")).filter(|r| kind == "s3" && !r.is_empty()).unwrap_or_else(|| "auto".into()),
            access_key: form.get("access_key"),
            secret_key,
            password,
            keep_days: 0,
        };
        // Tried before anything is saved: stored, read back, opened, deleted.
        let (store, scratch) = (bucket(&offsite), state.config.data_dir().join("tmp"));
        if let Err(e) = store.check(&offsite.password, &scratch).await {
            // Forgotten, perhaps, and these keys may be allowed to make it.
            if !e.to_string().starts_with("There is no bucket") || store.create().await.is_err() {
                return Err(e);
            }
            store.check(&offsite.password, &scratch).await?;
        }
        save(&state, &member, vec![
            ("backup.endpoint", json!(offsite.endpoint)),
            ("backup.bucket", json!(offsite.bucket)),
            ("backup.region", json!(offsite.region)),
            ("backup.accessKey", json!(offsite.access_key)),
            ("backup.secretKey", json!(offsite.secret_key)),
            ("backup.password", json!(offsite.password)),
            ("backup.offsite", json!(true)),
        ])
        .await?;
        pro_db::audit::record(&state.db, &format!("staff:{}", member.id), "backups.storage_connected", None, None,
            json!({"endpoint": offsite.endpoint, "bucket": offsite.bucket})).await;
        let n = catch_up(&state).await?;
        Ok(redirect_with(HERE, Flash::ok(format!(
            "Connected and tested. {}{}",
            match n { 0 => "New backups are copied from now on.".to_string(), 1 => "One backup is being copied now.".into(), n => format!("{n} backups are being copied now.") },
            if made { " Download the recovery sheet below: it has the password the copies are encrypted with." } else { "" },
        ))))
    }.await)
}

/// `POST /owner/backups/{test|stop|start|copy|platform}`.
pub async fn act(State(state): State<AppState>, headers: HeaderMap, axum::extract::Path(what): axum::extract::Path<String>) -> Response {
    let chrome = state.chrome(&headers);
    reply::or_redirect(HERE, &chrome, async {
        let member = owner(&state, &headers).await?;
        let by = format!("staff:{}", member.id);
        let said = match what.as_str() {
            "test" => {
                let o = state.live().offsite_as_entered().ok_or_else(|| ProError::BadRequest("No storage is set up.".into()))?;
                bucket(&o).check(&o.password, &state.config.data_dir().join("tmp")).await?;
                "It works: a test file was stored, read back, opened and deleted.".to_string()
            }
            "stop" => {
                save(&state, &member, vec![("backup.offsite", json!(false))]).await?;
                pro_db::audit::record(&state.db, &by, "backups.copying_stopped", None, None, json!({})).await;
                "Backups are not copied any more.".into()
            }
            "start" => {
                save(&state, &member, vec![("backup.offsite", json!(true))]).await?;
                catch_up(&state).await?;
                "Backups are copied again.".into()
            }
            "copy" => match catch_up(&state).await? {
                0 => "Every backup here has its copy.".into(),
                n => format!("{n} backup{} being copied now.", if n == 1 { " is" } else { "s are" }),
            },
            "platform" => {
                pro_db::jobs::enqueue_unique(&state.db, "backup_platform", None, json!({})).await?;
                "Backing up the platform. This takes a few seconds.".into()
            }
            _ => return Err(ProError::NotFound("No such page.".into())),
        };
        Ok(redirect_with(HERE, Flash::ok(said)))
    }.await)
}

/// `POST /owner/backups/recovery`: a text file to keep somewhere safe.
pub async fn recovery(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let chrome = state.chrome(&headers);
    reply::or_redirect(HERE, &chrome, async {
        let member = owner(&state, &headers).await?;
        let o = state.live().offsite_as_entered().ok_or_else(|| ProError::BadRequest("Connect storage first.".into()))?;
        let text = format!(
            "RECOVERY SHEET FOR {name}\n{url}\nMade {when}\n\n\
             Keep this somewhere other than the server. Whoever has it and the keys of the\n\
             storage can open every backup.\n\n\
             Storage address   {endpoint}\nBucket            {bucket}\nRegion            {region}\nAccess key ID     {key}\n\
             Backup password   {password}\n\n\
             The secret access key is not in here. If you do not have it, make a new token for\n\
             the bucket where the storage is, and use that one's keys.\n\n\
             TO GET EVERYTHING BACK ON AN EMPTY SERVER\n\n\
             1. Install Vuuut and Vuuut Pro on it (see INSTALL.md).\n\
             2. In a new, empty folder:\n\n\
             \x20    vuuut-pro restore-platform --endpoint {endpoint} \\\n\
             \x20        --bucket {bucket} --access-key {key} --region {region}\n\n\
             \x20  It asks for the secret access key and for the backup password.\n\n\
             3. In the same folder:  vuuut-pro restore-sites\n\
             4. Start the platform, and point the DNS records at the new server.\n",
            name = state.platform_name().to_uppercase(),
            url = state.config.canonical_url(),
            when = chrono::Utc::now().format("%-d %B %Y"),
            endpoint = o.endpoint, bucket = o.bucket, region = if o.region.is_empty() { "auto" } else { &o.region }, key = o.access_key, password = o.password,
        );
        pro_db::audit::record(&state.db, &format!("staff:{}", member.id), "backups.recovery_sheet", None, None, json!({"by": member.email})).await;
        let mut answer = Response::new(axum::body::Body::from(text));
        let h = answer.headers_mut();
        h.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/plain; charset=utf-8"));
        h.insert(header::CONTENT_DISPOSITION, HeaderValue::from_static("attachment; filename=\"backup-recovery-sheet.txt\""));
        h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        h.insert("x-content-type-options", HeaderValue::from_static("nosniff"));
        Ok(answer)
    }.await)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_cloudflare_shows_is_understood_however_it_is_copied() {
        let id = "0123456789abcdef0123456789ABCDEF";
        assert_eq!(address("r2", id, false, false).unwrap().0, "https://0123456789abcdef0123456789abcdef.r2.cloudflarestorage.com");
        assert_eq!(address("r2", id, true, false).unwrap().0, "https://0123456789abcdef0123456789abcdef.eu.r2.cloudflarestorage.com");
        let whole = format!("https://{}.r2.cloudflarestorage.com/my-backups/", id.to_lowercase());
        assert_eq!(address("r2", &whole, false, false).unwrap(), (format!("https://{}.r2.cloudflarestorage.com", id.to_lowercase()), Some("my-backups".into())));
        assert_eq!(address("s3", "https://s3.eu-central-1.amazonaws.com", false, false).unwrap().1, None);
        for (kind, bad) in [("r2", "my account"), ("r2", "https://evil.example.com"), ("r2", ""), ("s3", "http://a.example"), ("s3", "https://user@x")] {
            assert!(address(kind, bad, false, false).is_err(), "{bad}");
        }
    }
}
