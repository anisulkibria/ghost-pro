//! The Updates screen: which builds are kept, which sites run which, and
//! where a new one comes from.
//!
//! A build arrives in one of three ways, and always ends up in the library
//! (see [`crate::versions`]):
//!
//! * **Sent by a build machine** to `POST /api/platform/builds`, with a key.
//!   The server has nothing to do but keep the file. This is the way to use.
//! * **Built on this server** from GitHub. The work is split by privilege:
//!   the platform only *asks*, by writing `request.json` into
//!   `<data>/updates/`. A root systemd unit (`deploy/systemd/vuuut-update.path`
//!   → `vuuut-update.service` → `deploy/vuuut-update.sh`) notices the file,
//!   fetches the branch, builds it, and reports each step in `status.json`:
//!   `requested` (here) → `fetching` → `syncing` → `building` → `built` (the
//!   script) → `done` (here, once it is in the library), or `failed`.
//! * **Taken from `paths.vuuutBinary`**, which is how it goes on a computer of
//!   one's own.
use axum::extract::{Path as UrlPath, Query, State};
use axum::http::HeaderMap;
use axum::response::Response;
use pro_core::{ProError, Result, Staff, StaffRole};
use pro_db::versions::{self as rows, Rollout};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::agent::Ask;
use crate::auth;
use crate::console::{shell, Tab};
use crate::reply::{self, redirect_with};
use crate::state::AppState;
use crate::view::{self, attr, esc, BannerKind, Flash, PillKind, Theme};

/// `status.json`: the last update, in progress or finished.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Status {
    pub id: String,
    pub state: String,
    /// What the script is doing, in words, while it works.
    pub step: String,
    /// Why it failed, or a one-line summary when it is done.
    pub message: String,
    pub repository: String,
    pub branch: String,
    pub commit: String,
    pub previous_commit: String,
    pub requested_by: String,
    pub requested_at: String,
    pub updated_at: String,
    pub finished_at: String,
}

impl Status {
    /// Anything but a finished or failed update holds the button.
    pub fn busy(&self) -> bool {
        matches!(self.state.as_str(), "requested" | "fetching" | "syncing" | "building" | "built")
    }

    fn label(&self) -> (&'static str, PillKind) {
        match self.state.as_str() {
            "requested" => ("Waiting for the update service", PillKind::Warn),
            "fetching" => ("Fetching from GitHub", PillKind::Warn),
            "syncing" => ("Copying the source", PillKind::Warn),
            "building" => ("Building", PillKind::Warn),
            "built" => ("Being kept", PillKind::Warn),
            "done" | "done_with_errors" => ("Built", PillKind::Ok),
            "failed" => ("Failed", PillKind::Bad),
            _ => ("Nothing built yet", PillKind::Idle),
        }
    }
}

/// `current.json`: what the sites are running, once an update has finished.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Installed {
    pub commit: String,
    pub repository: String,
    pub branch: String,
    pub installed_at: String,
}

/// `request.json`: what the root script is asked to install. Holds the token,
/// so the script deletes it as soon as it has read it.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Request {
    id: String,
    repository: String,
    branch: String,
    token: String,
}

pub fn dir(state: &AppState) -> PathBuf {
    state.config.data_dir().join("updates")
}

fn read<T: for<'de> Deserialize<'de> + Default>(path: &Path) -> T {
    std::fs::read_to_string(path).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

/// Write through a temporary file and a rename, so the script and this
/// process never see half a file.
fn write<T: Serialize>(path: &Path, value: &T, private: bool) -> Result<()> {
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    let body = serde_json::to_vec_pretty(value).map_err(|e| ProError::Internal(e.to_string()))?;
    std::fs::write(&tmp, body).map_err(|e| ProError::Internal(format!("could not write {}: {e}", tmp.display())))?;
    if private {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
    }
    std::fs::rename(&tmp, path).map_err(|e| ProError::Internal(format!("could not write {}: {e}", path.display())))
}

pub fn status(state: &AppState) -> Status {
    read(&dir(state).join("status.json"))
}

pub fn installed(state: &AppState) -> Installed {
    read(&dir(state).join("current.json"))
}

fn save_status(state: &AppState, status: &Status) -> Result<()> {
    write(&dir(state).join("status.json"), status, false)
}

/// `owner/name`, letters, digits, `-`, `_` and `.` only.
pub fn valid_repository(repo: &str) -> bool {
    let mut parts = repo.split('/');
    let ok = |p: Option<&str>| {
        p.is_some_and(|p| !p.is_empty() && p != "." && p != ".." && p.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')))
    };
    ok(parts.next()) && ok(parts.next()) && parts.next().is_none()
}

/// A git branch name the script can be handed safely.
pub fn valid_branch(branch: &str) -> bool {
    !branch.is_empty()
        && branch.len() <= 100
        && !branch.starts_with(['-', '/', '.'])
        && !branch.ends_with(['/', '.'])
        && !branch.contains("..")
        && !branch.contains("//")
        && branch.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/'))
}

fn short(commit: &str) -> &str {
    commit.get(..7).unwrap_or(commit)
}

// ---------------------------------------------------------------------------
// asking for an update
// ---------------------------------------------------------------------------

/// Hand the root script an update to install.
pub fn request(state: &AppState, member: &Staff) -> Result<Status> {
    let current = status(state);
    if current.busy() {
        return Err(ProError::BadRequest("An update is already running.".into()));
    }
    let live = state.live();
    let repository = live.updates_repository();
    let branch = live.updates_branch();
    if !valid_repository(&repository) {
        return Err(ProError::BadRequest("Set the Vuuut repository (owner/name) in Settings → Updates first.".into()));
    }
    if !valid_branch(&branch) {
        return Err(ProError::BadRequest("The update branch in Settings → Updates is not a valid branch name.".into()));
    }
    let dir = dir(state);
    std::fs::create_dir_all(&dir).map_err(|e| ProError::Internal(format!("could not create {}: {e}", dir.display())))?;
    let id = pro_core::ids::object_id();
    let now = pro_core::now_iso();
    let next = Status {
        id: id.clone(),
        state: "requested".into(),
        step: "Waiting for the update service to pick this up".into(),
        repository: repository.clone(),
        branch: branch.clone(),
        previous_commit: installed(state).commit,
        requested_by: member.email.clone(),
        requested_at: now.clone(),
        updated_at: now,
        ..Default::default()
    };
    save_status(state, &next)?;
    // Last: the file's appearance is what starts the root script.
    write(
        &dir.join("request.json"),
        &Request { id, repository, branch, token: live.updates_token().unwrap_or_default() },
        true,
    )?;
    Ok(next)
}

// ---------------------------------------------------------------------------
// keeping a finished build
// ---------------------------------------------------------------------------

/// Watches `status.json` and keeps each build the script finishes.
pub async fn run_updates(state: AppState) {
    loop {
        if let Err(e) = tick(&state).await {
            tracing::error!("update rollout failed: {e}");
        }
        tokio::time::sleep(Duration::from_secs(3)).await;
    }
}

/// Seconds since an RFC 3339 / `YYYY-MM-DD HH:MM:SS` timestamp.
fn age_secs(at: &str) -> i64 {
    let parsed = chrono::DateTime::parse_from_rfc3339(at)
        .map(|d| d.with_timezone(&chrono::Utc))
        .or_else(|_| chrono::NaiveDateTime::parse_from_str(at, "%Y-%m-%d %H:%M:%S").map(|d| d.and_utc()));
    parsed.map(|d| (chrono::Utc::now() - d).num_seconds()).unwrap_or(0)
}

/// One look at `status.json`; [`run_updates`] calls this every few seconds.
pub async fn tick(state: &AppState) -> Result<()> {
    let mut st = status(state);
    match st.state.as_str() {
        // A request nobody picked up means the root units are not installed.
        "requested" if age_secs(&st.updated_at) > 120 => {
            let _ = std::fs::remove_file(dir(state).join("request.json"));
            fail(state, &mut st, "The update service did not pick up the request in two minutes. Is vuuut-update.path installed and enabled on this server?")
        }
        // The script reports at every step; an hour of silence is a hang.
        "fetching" | "syncing" | "building" if age_secs(&st.updated_at) > 3600 => {
            fail(state, &mut st, "The update service stopped reporting for an hour. See the log below.")
        }
        "built" => keep_build(state, &mut st).await,
        _ => Ok(()),
    }
}

fn fail(state: &AppState, st: &mut Status, message: &str) -> Result<()> {
    st.state = "failed".into();
    st.message = message.into();
    st.updated_at = pro_core::now_iso();
    st.finished_at = st.updated_at.clone();
    save_status(state, st)
}

/// The script left the program and its notes in `incoming`.
async fn keep_build(state: &AppState, st: &mut Status) -> Result<()> {
    let incoming = dir(state).join("incoming");
    let file = incoming.join("vuuut");
    let notes = std::fs::read_to_string(incoming.join("notes.txt")).unwrap_or_default();
    let kept = crate::versions::add(state, &file, pro_db::versions::CMS, &st.commit, &notes, "").await;
    st.step.clear();
    match kept {
        Ok(v) => {
            st.state = "done".into();
            st.message = format!("{} is in the library.", v.label());
            write(
                &dir(state).join("current.json"),
                &Installed { commit: st.commit.clone(), repository: st.repository.clone(), branch: st.branch.clone(), installed_at: pro_core::now_iso() },
                false,
            )?;
            st.updated_at = pro_core::now_iso();
            st.finished_at = st.updated_at.clone();
            save_status(state, st)?;
            arrived(state, &v).await;
            Ok(())
        }
        Err(e) => fail(state, st, &format!("The build could not be kept: {e}")),
    }
}

/// A build has come in. Whether it goes to the sites by itself is a setting.
async fn arrived(state: &AppState, v: &pro_db::versions::Version) {
    pro_db::audit::record(&state.db, "system", "platform.build_kept", None, None, serde_json::json!({"version": v.label(), "kind": v.kind})).await;
    if v.kind == pro_db::versions::CMS && state.live().updates_automatic() {
        if let Err(e) = crate::versions::start(state, &v.id, "system", false).await {
            tracing::warn!("the sites are not updated to {} by themselves: {e}", v.label());
        }
    }
}

// ---------------------------------------------------------------------------
// what GitHub has
// ---------------------------------------------------------------------------

struct Upstream {
    commit: String,
    title: String,
    date: String,
    /// Commits on GitHub since the installed one, newest first; `None` when
    /// nothing is recorded as installed.
    ahead: Option<Vec<(String, String)>>,
}

async fn upstream(state: &AppState, installed: &Installed) -> std::result::Result<Upstream, String> {
    let live = state.live();
    let repo = live.updates_repository();
    let branch = live.updates_branch();
    if !valid_repository(&repo) || !valid_branch(&branch) {
        return Err("Set the repository and branch in Settings → Updates.".into());
    }
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(6))
        .user_agent("vuuut-pro-updates")
        .build()
        .map_err(|e| e.to_string())?;
    let get = |url: String| {
        let mut req = client.get(url).header("accept", "application/vnd.github+json");
        if let Some(token) = live.updates_token() {
            req = req.bearer_auth(token);
        }
        req
    };
    let res = get(format!("https://api.github.com/repos/{repo}/commits/{branch}")).send().await.map_err(|e| format!("GitHub did not answer: {e}"))?;
    match res.status().as_u16() {
        200 => {}
        401 | 403 => return Err("GitHub refused the token. Check it in Settings → Updates.".into()),
        404 => return Err(format!("GitHub has no branch {branch} in {repo} that this token can see. A private repository needs a token in Settings → Updates.")),
        code => return Err(format!("GitHub answered {code}.")),
    }
    let head: serde_json::Value = res.json().await.map_err(|e| e.to_string())?;
    let commit = head["sha"].as_str().unwrap_or_default().to_string();
    let message = head["commit"]["message"].as_str().unwrap_or_default();
    let ahead = if installed.commit.is_empty() || installed.commit == commit {
        (!installed.commit.is_empty()).then(Vec::new)
    } else {
        let cmp: Option<serde_json::Value> = match get(format!("https://api.github.com/repos/{repo}/compare/{}...{commit}", installed.commit)).send().await {
            Ok(r) if r.status().is_success() => r.json().await.ok(),
            _ => None,
        };
        cmp.map(|c| {
            let mut list: Vec<(String, String)> = c["commits"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .map(|x| (x["sha"].as_str().unwrap_or_default().to_string(), x["commit"]["message"].as_str().unwrap_or_default().lines().next().unwrap_or_default().to_string()))
                        .collect()
                })
                .unwrap_or_default();
            list.reverse();
            list
        })
    };
    Ok(Upstream {
        commit,
        title: message.lines().next().unwrap_or_default().to_string(),
        date: head["commit"]["committer"]["date"].as_str().unwrap_or_default().to_string(),
        ahead,
    })
}

// ---------------------------------------------------------------------------
// the page
// ---------------------------------------------------------------------------

pub async fn page(State(state): State<AppState>, headers: HeaderMap, Query(query): Query<HashMap<String, String>>) -> Response {
    let chrome = state.chrome(&headers);
    reply::or_page_or_signin("/owner/signin", &chrome, page_inner(&state, chrome.theme, &headers, &query).await)
}

fn log_tail(state: &AppState, lines: usize) -> String {
    let text = std::fs::read_to_string(dir(state).join("update.log")).unwrap_or_default();
    let all: Vec<&str> = text.lines().collect();
    all[all.len().saturating_sub(lines)..].join("\n")
}

fn row(icon: &str, tint: &str, title: &str, detail: &str, trailing: &str) -> String {
    format!(
        r#"<div class="row"><span class="ic tint-{tint}">{icon}</span><div class="body"><span class="title">{title}</span><span class="detail">{detail}</span></div>{trailing}</div>"#,
        icon = view::svg(icon),
        trailing = if trailing.is_empty() { String::new() } else { format!(r#"<div class="trailing">{trailing}</div>"#) },
    )
}

fn notes(text: &str) -> String {
    let lines: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    if lines.is_empty() {
        return String::new();
    }
    let list: String = lines.iter().take(40).map(|l| format!("<li>{}</li>", esc(l))).collect();
    format!(r#"<details class="notes"><summary>What changed</summary><ul>{list}</ul></details>"#)
}

/// The kept builds of Vuuut, and which sites run which.
async fn library(state: &AppState, going: bool) -> Result<String> {
    let used = rows::in_use(&state.db).await?;
    let all = rows::list(&state.db, rows::CMS).await?;
    let mut body = String::new();
    for v in &all {
        let n = used.get(&v.id).copied().unwrap_or(0);
        let mut buttons = String::new();
        if !going {
            buttons.push_str(&view::action_button(&format!("/owner/updates/versions/{}/start", v.id), "Update sites to this", if v.is_current == 1 { "outlined small" } else { "small" },
                Some("Update every site to this version?|Your own sites go first, then a few customers’, and after a wait everybody’s. Each is backed up before, and goes back by itself if it is not well afterwards.")));
        }
        if n == 0 && v.is_current == 0 {
            buttons.push_str(&view::action_button(&format!("/owner/updates/versions/{}/remove", v.id), "Remove", "text danger small", Some("Remove this version?|Its file is deleted from the server.")));
        }
        body.push_str(&format!(
            r#"<tr><td><span class="lead">{label}</span>{current}{notes}</td><td class="num">{n}</td><td class="num">{size}</td><td class="muted">{when}</td><td class="end">{buttons}</td></tr>"#,
            label = esc(&v.label()),
            current = if v.is_current == 1 { r#"<span class="sub">New sites start with it</span>"# } else { "" },
            notes = notes(&v.notes),
            size = esc(&pro_core::plans::bytes_display(v.size_bytes)),
            when = esc(&view::when(Some(&v.created_at))),
        ));
    }
    let plain = used.get("").copied().unwrap_or(0);
    if plain > 0 || all.is_empty() {
        body.push_str(&format!(
            r#"<tr><td><span class="lead">The build in pro.json</span><span class="sub mono">{}</span></td><td class="num">{plain}</td><td></td><td></td><td class="end">{}</td></tr>"#,
            esc(&state.config.paths.vuuut_binary),
            view::action_button("/owner/updates/keep", "Keep it as a version", "outlined small", None),
        ));
    }
    Ok(view::table(&["Version", "num:Sites", "num:Size", "Kept", "end:"], &body))
}

/// The update that is going on, or the last one.
async fn rollout(state: &AppState, r: &Rollout) -> Result<String> {
    let sites = rows::sites(&state.db, &r.id).await?;
    let version = rows::get(&state.db, &r.version_id).await?;
    let over = r.finished_at.is_some();
    let act = |what: &str, label: &str, class: &str, ask: Option<&str>| view::action_button(&format!("/owner/updates/rollout/{what}"), label, class, ask);
    let count = |stage: &str, states: &[&str]| sites.iter().filter(|s| s.stage == stage && states.contains(&s.state.as_str())).count();
    let mut out = view::section(if over { "The last update" } else { "Update going on" });

    let mut buttons = String::new();
    match r.state.as_str() {
        "running" => {
            buttons.push_str(&act("pause", "Pause", "outlined small", None));
            if r.urgent == 0 {
                buttons.push_str(&act("urgent", "Everyone now", "text small", Some("Update every site now?|No waiting between the stages, and the hours customers chose are not looked at. For a security fix.")));
            }
        }
        "paused" => {
            buttons.push_str(&act("continue", "Go on with the others", "small", None));
            if sites.iter().any(|s| s.state == "failed") {
                buttons.push_str(&act("retry", "Try the failed again", "outlined small", None));
            }
        }
        _ => {}
    }
    if !over {
        buttons.push_str(&act("stop", "Stop for good", "text danger small", Some("Stop this update?|Sites that are updated stay updated. The others keep the version they have.")));
    }
    if r.state == "paused" {
        out.push_str(&view::banner(if r.problem.is_empty() { BannerKind::Info } else { BannerKind::Error }, &format!(
            "<strong>Paused.</strong> {}", esc(if r.problem.is_empty() { "No site is being updated." } else { &r.problem })
        )));
    }
    let state_line = match (r.state.as_str(), r.resume_at.as_deref().filter(|at| r.urgent == 0 && !pro_core::has_passed(Some(at)))) {
        ("done", _) => format!("Every site was updated, {}.", view::when(r.finished_at.as_deref())),
        ("cancelled", _) => format!("Stopped {}.", view::when(r.finished_at.as_deref())),
        ("running", Some(at)) => format!("The next sites follow {}. If one that is updated stops answering before that, nothing more happens.", view::when(Some(at))),
        ("running", None) => "Sites are being updated, one at a time.".into(),
        _ => String::new(),
    };
    let mut body = row("rocket", "blue", &format!("To {}", esc(&version.label())), &esc(&state_line), &buttons);
    for (stage, name) in [("own", "Your own sites"), ("few", "The first customers"), ("all", "Everybody else")] {
        let all = sites.iter().filter(|s| s.stage == stage).count();
        if all == 0 {
            continue;
        }
        let (done, failed, left) = (count(stage, &["done", "skipped"]), count(stage, &["failed"]), count(stage, &["waiting", "working"]));
        let (icon, tint) = if failed > 0 { ("warn", "red") } else if left == 0 { ("check", "green") } else if stage == r.stage && !over { ("clock", "amber") } else { ("clock", "slate") };
        let mut detail = format!("{done} of {all} updated");
        if failed > 0 {
            detail.push_str(&format!(", {failed} not"));
        }
        body.push_str(&row(icon, tint, name, &detail, ""));
    }
    out.push_str(&view::rows(&body));

    let mut list = String::new();
    for s in sites.iter().filter(|s| s.state != "waiting") {
        let t = pro_db::tenants::get(&state.db, &s.tenant_id).await.ok();
        let (label, kind) = match s.state.as_str() {
            "done" => ("Updated", PillKind::Ok),
            "failed" => ("Not updated", PillKind::Bad),
            "skipped" => ("Skipped", PillKind::Idle),
            _ => ("Now", PillKind::Warn),
        };
        list.push_str(&format!(
            r#"<tr><td><a class="lead" href="/owner/sites/{}">{}</a></td><td>{}</td><td class="wrap muted">{}</td><td class="muted">{}</td></tr>"#,
            attr(&s.tenant_id),
            esc(t.as_ref().map(|t| t.name.as_str()).unwrap_or("A deleted site")),
            view::status_pill(label, kind),
            esc(&s.detail),
            esc(&view::when(s.finished_at.as_deref())),
        ));
    }
    if !list.is_empty() {
        out.push_str(&format!(r#"<details class="notes"{}><summary>Site by site</summary>{}</details>"#, view::flag("open", !over), view::table(&["Site", "", "What happened", "When"], &list)));
    }
    Ok(out)
}

/// The platform's own builds.
async fn platform_part(state: &AppState) -> Result<String> {
    let report: serde_json::Value = read(&dir(state).join("platform.json"));
    let mut out = view::section("This platform");
    if let Some(m) = report["message"].as_str().filter(|_| report["state"] == "failed") {
        out.push_str(&view::banner(BannerKind::Error, &esc(m)));
    }
    let why_not = crate::versions::cannot_switch(state).await;
    let mut body = row("vuuut", "pink", &format!("Vuuut Pro {}", env!("CARGO_PKG_VERSION")), match state.role {
        crate::state::Role::All => "Runs as one program: the sites restart with it.",
        _ => "Runs as three programs: restarting them does not stop a site.",
    }, "");
    for v in rows::list(&state.db, rows::PLATFORM).await? {
        let now = v.is_current == 1;
        body.push_str(&row("archive", if now { "green" } else { "slate" }, &esc(&v.label()), &format!("Kept {}.{}{}", esc(&view::when(Some(&v.created_at))), if now { " Running now." } else { "" }, notes(&v.notes)), &if now || why_not.is_some() {
            String::new()
        } else {
            view::action_button(&format!("/owner/updates/platform/{}", v.id), "Switch to it", "small", Some("Restart the platform on this version?|The sites stay up. These screens are away for a few seconds. If it does not start, the version before it comes back by itself."))
        }));
    }
    if let Some(why) = why_not {
        body.push_str(&row("info", "slate", "It cannot change its own version here", &esc(&why), ""));
    }
    out.push_str(&view::rows(&body));
    Ok(out)
}

async fn page_inner(state: &AppState, theme: Theme, headers: &HeaderMap, query: &HashMap<String, String>) -> Result<Response> {
    let member = auth::staff_with(state, headers, StaffRole::Owner).await?;
    let st = status(state);
    let inst = installed(state);
    let live = state.live();
    let going = rows::active(&state.db).await?;
    let mut body = view::page_head("Updates", "Which version of Vuuut the sites run, and how a new one gets to them.", r#"<a class="btn text" href="/owner/settings/updates">Settings</a>"#);
    let working = going.as_ref().is_some_and(|r| r.state == "running" && (r.urgent == 1 || r.resume_at.is_none()));
    if st.busy() || working {
        // No scripts on these pages; a refresh is how progress moves.
        body.push_str(r#"<meta http-equiv="refresh" content="4;url=/owner/updates">"#);
    }
    if let Some(r) = &going {
        body.push_str(&rollout(state, r).await?);
    }
    body.push_str(&view::section("Versions of Vuuut"));
    body.push_str(&library(state, going.is_some()).await?);

    // ---- a new one ---------------------------------------------------------
    body.push_str(&view::section("A new version"));
    let made = query.get("key").map(String::as_str).unwrap_or("");
    let address = state.url("/api/platform/builds?kind=cms");
    let mut ways = row("upload", "blue", "Send it from a build machine",
        &format!("Building takes this server many minutes and slows down the sites. Another machine can do it and send the finished program: <code>deploy/send-build.sh</code> does the sending, and both repositories have a GitHub workflow for it.{}",
            if live.build_key().is_some() { " A key is set." } else { "" }),
        &view::action_button("/owner/updates/key", if live.build_key().is_some() { "New key" } else { "Make a key" }, "outlined small", live.build_key().is_some().then_some("Make a new key?|The old one stops working. Whoever has the key can put programs on this server.")));
    if !made.is_empty() {
        ways.push_str(&row("key", "amber", "The key, shown this once", &format!(r#"<code class="long">{}</code><br>Try it: <code class="long">curl --fail -H "Authorization: Bearer KEY" --data-binary @vuuut "{}&amp;commit=COMMIT"</code>"#, esc(made), esc(&address)), ""));
    }
    // GitHub is asked only on request: a page that waited on an API for
    // every visit would be slow, and would fail whenever GitHub does.
    let source = format!("{}, branch {}", live.updates_repository(), live.updates_branch());
    let build = if st.busy() { String::new() } else {
        view::action_button("/owner/updates/run", "Build here", "outlined small", Some("Build it on this server?|It fetches the branch from GitHub and builds it, which can take twenty minutes. No site changes until you update the sites to it."))
    };
    let mut news = String::new();
    if query.contains_key("check") {
        match upstream(state, &inst).await {
            Ok(u) => {
                ways.push_str(&row("globe", "blue", &format!("<code>{}</code> {}", esc(short(&u.commit)), esc(&u.title)), &format!("The latest at {}, of {}.", esc(&source), esc(&u.date)), &build));
                news = match &u.ahead {
                    Some(list) if list.is_empty() => view::banner(BannerKind::Ok, "The last build here is of the latest commit."),
                    Some(list) => format!("{}{}", view::section(&format!("{} new since the last build here", list.len())),
                        view::rows(&list.iter().take(15).map(|(sha, msg)| row("info", "slate", &esc(msg), &format!("<code>{}</code>", esc(short(sha))), "")).collect::<String>())),
                    None => String::new(),
                };
            }
            Err(e) => ways.push_str(&row("warn", "amber", "Cannot read GitHub", &esc(&e), "")),
        }
    } else {
        ways.push_str(&row("globe", "blue", "Build it on this server", &format!(r#"From {}. <a href="/owner/updates?check=1">See what is new there</a>"#, esc(&source)), &build));
    }
    body.push_str(&view::rows(&ways));
    body.push_str(&news);

    if !st.state.is_empty() {
        let (label, kind) = st.label();
        let log = log_tail(state, 80);
        body.push_str(&format!(
            r#"{section}<div class="card padded"><p class="flat">{pill} {step}</p>{message}<p class="hint">Asked for by {by} {at}{commit}.</p>{log}</div>"#,
            section = view::section("The last build on this server"),
            pill = view::status_pill(label, kind),
            step = esc(&st.step),
            message = if st.message.is_empty() { String::new() } else { format!(r#"<p class="flat">{}</p>"#, esc(&st.message)) },
            by = esc(&st.requested_by),
            at = esc(&view::when(Some(&st.requested_at))),
            commit = if st.commit.is_empty() { String::new() } else { format!(", commit <code>{}</code>", esc(short(&st.commit))) },
            log = if log.is_empty() { String::new() } else { format!(r#"<details class="notes"><summary>What the build said</summary><pre class="log">{}</pre></details>"#, esc(&log)) },
        ));
    }

    body.push_str(&platform_part(state).await?);
    if going.is_none() {
        if let Some(r) = rows::last(&state.db).await? {
            body.push_str(&rollout(state, &r).await?);
        }
    }
    Ok(shell(state, theme, "Updates", Tab::Updates, &member, Flash::from_query(query).as_ref(), &body))
}

/// Every button on the screen: the owner's, and nobody else's.
async fn owner(state: &AppState, headers: &HeaderMap) -> Result<Staff> {
    auth::require_same_origin(headers, &state.config.host())?;
    auth::staff_with(state, headers, StaffRole::Owner).await
}

pub async fn run(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let chrome = state.chrome(&headers);
    reply::or_redirect("/owner/updates", &chrome, async {
        let member = owner(&state, &headers).await?;
        let st = request(&state, &member)?;
        pro_db::audit::record(&state.db, &format!("staff:{}", member.id), "platform.update_requested", None, None,
            serde_json::json!({"repository": st.repository, "branch": st.branch})).await;
        Ok(redirect_with("/owner/updates", Flash::ok("The build has started.")))
    }.await)
}

/// `POST /owner/updates/keep`: put the build at `paths.vuuutBinary` in the
/// library.
pub async fn keep(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let chrome = state.chrome(&headers);
    reply::or_redirect("/owner/updates", &chrome, async {
        let member = owner(&state, &headers).await?;
        let from = state.config.vuuut_binary_path().ok_or_else(|| ProError::BadRequest("paths.vuuutBinary is not a path.".into()))?;
        let copy = pro_provision::build::uploads(&state.config).join(format!("build-{}", pro_core::ids::object_id()));
        tokio::fs::create_dir_all(copy.parent().unwrap_or(&copy)).await?;
        tokio::fs::copy(&from, &copy).await?;
        let v = add(&state, &copy, rows::CMS, "", "", "").await?;
        pro_db::audit::record(&state.db, &format!("staff:{}", member.id), "platform.build_kept", None, None, serde_json::json!({"version": v.label()})).await;
        Ok(redirect_with("/owner/updates", Flash::ok(format!("{} is kept. Sites can be updated to it.", v.label()))))
    }.await)
}

/// Hand a received file to whoever keeps the library.
async fn add(state: &AppState, file: &Path, kind: &str, commit: &str, notes: &str, sum: &str) -> Result<rows::Version> {
    let ask = Ask::AddBuild { file: file.display().to_string(), kind: kind.into(), commit: commit.into(), notes: notes.into(), sum: sum.into() };
    let id = crate::agent::ask(state, ask).await;
    let _ = tokio::fs::remove_file(file).await;
    rows::get(&state.db, id?.as_str().unwrap_or("")).await
}

/// `POST /owner/updates/versions/{id}/{start|remove}`.
pub async fn version(State(state): State<AppState>, headers: HeaderMap, UrlPath((id, what)): UrlPath<(String, String)>) -> Response {
    let chrome = state.chrome(&headers);
    reply::or_redirect("/owner/updates", &chrome, async {
        let member = owner(&state, &headers).await?;
        let by = format!("staff:{}", member.id);
        Ok(redirect_with("/owner/updates", match what.as_str() {
            "start" => {
                crate::versions::start(&state, &id, &by, false).await?;
                Flash::ok("The update has begun, with your own sites.")
            }
            "remove" => {
                crate::agent::ask(&state, Ask::RemoveBuild { id }).await?;
                Flash::ok("Removed.")
            }
            _ => return Err(ProError::NotFound("No such page.".into())),
        }))
    }.await)
}

/// `POST /owner/updates/rollout/{pause|continue|retry|urgent|stop}`.
pub async fn steer(State(state): State<AppState>, headers: HeaderMap, UrlPath(what): UrlPath<String>) -> Response {
    let chrome = state.chrome(&headers);
    reply::or_redirect("/owner/updates", &chrome, async {
        let member = owner(&state, &headers).await?;
        let r = rows::active(&state.db).await?.ok_or_else(|| ProError::BadRequest("No update is going on.".into()))?;
        let said = match what.as_str() {
            "pause" => {
                rows::set_state(&state.db, &r.id, "paused", "").await?;
                "Paused. The site that is being updated right now is still finished."
            }
            "continue" | "retry" => {
                if what == "retry" {
                    for s in rows::sites(&state.db, &r.id).await?.iter().filter(|s| s.state == "failed") {
                        rows::site_state(&state.db, &r.id, &s.tenant_id, "waiting", "", None, None).await?;
                    }
                    // Theirs may be a stage that is over.
                    rows::set_stage(&state.db, &r.id, "own", None).await?;
                }
                rows::set_state(&state.db, &r.id, "running", "").await?;
                "The update goes on."
            }
            "urgent" => {
                rows::set_urgent(&state.db, &r.id).await?;
                "Every site is updated now, one after the other."
            }
            "stop" => {
                rows::set_state(&state.db, &r.id, "cancelled", &r.problem).await?;
                "Stopped. Sites that were not updated keep their version."
            }
            _ => return Err(ProError::NotFound("No such page.".into())),
        };
        pro_db::audit::record(&state.db, &format!("staff:{}", member.id), &format!("platform.rollout_{what}"), None, None, serde_json::json!({})).await;
        Ok(redirect_with("/owner/updates", Flash::ok(said)))
    }.await)
}

/// `POST /owner/updates/platform/{id}`.
pub async fn switch(State(state): State<AppState>, headers: HeaderMap, UrlPath(id): UrlPath<String>) -> Response {
    let chrome = state.chrome(&headers);
    reply::or_redirect("/owner/updates", &chrome, async {
        owner(&state, &headers).await?;
        crate::agent::ask(&state, Ask::SwitchPlatform { id }).await?;
        Ok(redirect_with("/owner/updates", Flash::ok("The platform is restarting. Reload this page in half a minute.")))
    }.await)
}

/// `POST /owner/updates/key`: a key for a build machine. Only its hash is
/// kept, so it can be shown this once.
pub async fn new_key(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let chrome = state.chrome(&headers);
    reply::or_redirect("/owner/updates", &chrome, async {
        let member = owner(&state, &headers).await?;
        let key = format!("vpb_{}", pro_core::ids::secret_token());
        let hash = serde_json::Value::String(pro_core::ids::sha256_hex(&key));
        state.settings.save(&state.db, &[("updates.buildKey".into(), Some(hash))], member.role, &format!("staff:{}", member.id)).await?;
        state.tell(crate::state::News::Settings);
        pro_db::audit::record(&state.db, &format!("staff:{}", member.id), "platform.build_key_made", None, None, serde_json::json!({})).await;
        let mut answer = page_inner(&state, chrome.theme, &headers, &HashMap::from([("key".to_string(), key)])).await?;
        answer.headers_mut().insert(axum::http::header::CACHE_CONTROL, axum::http::HeaderValue::from_static("no-store"));
        Ok(answer)
    }.await)
}

/// The most a build may weigh.
const LARGEST: u64 = 1 << 30;

/// `POST /api/platform/builds?kind=cms|platform&commit=&sum=&notes=`: the
/// finished program as the body, from a build machine that has the key.
pub async fn receive(State(state): State<AppState>, client: crate::client_ip::ClientAddr, headers: HeaderMap, Query(q): Query<HashMap<String, String>>, body: axum::body::Body) -> Response {
    let ip = state.visitor_ip(&headers, client);
    let done = async {
        let tries = crate::throttle::ip_keys("build", ip, crate::throttle::WALL_IP);
        state.throttle.check(&tries)?;
        let given = headers.get(axum::http::header::AUTHORIZATION).and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("Bearer ")).unwrap_or("");
        let right = state.live().build_key().is_some_and(|k| pro_core::ids::constant_time_eq(&k, &pro_core::ids::sha256_hex(given.trim())));
        if !right {
            state.throttle.count(&tries);
            return Err(ProError::Unauthorized("That key is not right. Make one on the Updates page.".into()));
        }
        let get = |k: &str| q.get(k).map(String::as_str).unwrap_or("");
        let dir = pro_provision::build::uploads(&state.config);
        tokio::fs::create_dir_all(&dir).await?;
        let file = dir.join(format!("build-{}", pro_core::ids::object_id()));
        let saved = save(body, &file).await;
        if let Err(e) = saved {
            let _ = tokio::fs::remove_file(&file).await;
            return Err(e);
        }
        let v = add(&state, &file, get("kind"), get("commit"), get("notes"), get("sum")).await?;
        arrived(&state, &v).await;
        Ok(v)
    }
    .await;
    match done {
        Ok(v) => reply::json(axum::http::StatusCode::CREATED, serde_json::json!({"id": v.id, "version": v.label(), "kind": v.kind})),
        Err(e) => reply::json_error(&e),
    }
}

async fn save(body: axum::body::Body, to: &Path) -> Result<()> {
    use tokio::io::AsyncWriteExt;
    use tokio_stream::StreamExt;
    let mut out = tokio::fs::File::create(to).await?;
    let mut stream = body.into_data_stream();
    let mut size = 0u64;
    while let Some(piece) = stream.next().await {
        let piece = piece.map_err(|_| ProError::BadRequest("The upload was interrupted.".into()))?;
        size += piece.len() as u64;
        if size > LARGEST {
            return Err(ProError::BadRequest("That is too large to be a build.".into()));
        }
        out.write_all(&piece).await?;
    }
    out.flush().await?;
    if size == 0 {
        return Err(ProError::BadRequest("There is no program in the request.".into()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_plain_repository_and_branch_names_reach_the_script() {
        assert!(valid_repository("anisulkibria/rust-ghost"));
        assert!(valid_repository("a.b/c_d-1"));
        for bad in ["", "x", "a/b/c", "../x", "a/..", "a b/c", "a/b;rm", "https://github.com/a/b"] {
            assert!(!valid_repository(bad), "{bad}");
        }
        assert!(valid_branch("main"));
        assert!(valid_branch("release/1.2"));
        for bad in ["", "-x", "a..b", "a b", "a;b", "/a", "a/", "$(x)", "a//b"] {
            assert!(!valid_branch(bad), "{bad}");
        }
    }

    #[test]
    fn a_finished_or_failed_update_frees_the_button() {
        for s in ["requested", "fetching", "syncing", "building", "built"] {
            assert!(Status { state: s.into(), ..Default::default() }.busy(), "{s}");
        }
        for s in ["", "done", "done_with_errors", "failed"] {
            assert!(!Status { state: s.into(), ..Default::default() }.busy(), "{s}");
        }
    }
}
