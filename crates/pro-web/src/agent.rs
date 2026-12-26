//! What the screens have done by the part of the platform that runs the sites.
//!
//! The platform can be one program or three (see [`crate::state::Role`]). With
//! three, only the agent may touch a site's files and processes, so whatever a
//! screen needs of that kind is an [`Ask`]: in one program it is done on the
//! spot, in three it goes over the agent's socket, and the screen cannot tell.
//!
//! Longer work does not come this way. It is a job in the database, and the
//! jobs are the agent's anyway.
use pro_core::{Plan, ProError, Result, Tenant};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;

use crate::metering::Latest;
use crate::state::AppState;

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "do", rename_all = "snake_case")]
pub enum Ask {
    ApplyPlan { site: String, plan: Box<Plan> },
    Suspend { site: String, reason: String },
    Unsuspend { site: String, plan: Box<Plan> },
    PrimaryDomain { site: String },
    /// After a site changed hands.
    Settle { site: String, plan: Box<Plan> },
    CreateSite(Box<NewSite>),
    InstallTheme { site: String, theme: String },
    Measure { site: String },
    /// Whether a site has a folder, and a database in it.
    Files { site: String },
    Database { site: String, base: String, table: Option<String>, query: HashMap<String, String> },
    /// The last look at the server.
    Now,
    /// Keep a build that was just received at `file`.
    AddBuild { file: String, kind: String, commit: String, notes: String, sum: String },
    RemoveBuild { id: String },
    /// Put the platform itself on one of its kept builds.
    SwitchPlatform { id: String },
}

#[derive(Debug, Serialize, Deserialize)]
pub struct NewSite {
    pub account: String,
    pub slug: String,
    pub title: String,
    pub plan: Plan,
    pub owner_name: String,
    pub owner_email: String,
    pub owner_password: String,
    pub period_start: String,
}

pub async fn ask(state: &AppState, ask: Ask) -> Result<Value> {
    match state.supervisor.agent() {
        Some(link) => link.ask(&serde_json::to_value(ask)?).await,
        None => perform(state, ask).await,
    }
}

async fn perform(state: &AppState, ask: Ask) -> Result<Value> {
    let site = async |id: &str| pro_db::tenants::get(&state.db, id).await;
    let (db, config, supervisor) = (&state.db, &state.config, &*state.supervisor);
    match ask {
        Ask::ApplyPlan { site: id, plan } => pro_provision::apply_plan(db, config, supervisor, &site(&id).await?, &plan).await?,
        Ask::Suspend { site: id, reason } => pro_provision::suspend_site(db, config, supervisor, &site(&id).await?, &reason).await?,
        Ask::Unsuspend { site: id, plan } => pro_provision::unsuspend_site(db, config, supervisor, &site(&id).await?, &plan).await?,
        Ask::PrimaryDomain { site: id } => pro_provision::update_primary_domain(db, config, supervisor, &site(&id).await?).await?,
        Ask::Settle { site: id, plan } => crate::access::settle_here(state, &site(&id).await?, &plan).await?,
        Ask::CreateSite(n) => {
            let made = pro_provision::create_site(db, config, supervisor, &state.live().mail(), pro_provision::NewSite {
                account_id: &n.account,
                slug: &n.slug,
                title: &n.title,
                plan: &n.plan,
                owner_name: &n.owner_name,
                owner_email: &n.owner_email,
                owner_password: &n.owner_password,
                period_start: &n.period_start,
            })
            .await?;
            return Ok(json!(made.id));
        }
        Ask::InstallTheme { site: id, theme } => {
            let theme = pro_provision::library::theme(config, &supervisor.binary(), &theme).await?;
            pro_provision::library::install(&theme, &config.tenant_dir(&site(&id).await?.id)).await?;
        }
        Ask::Measure { site: id } => return Ok(json!(pro_provision::measure_tenant(db, config, &id).await?)),
        Ask::Files { site: id } => {
            let dir = config.tenant_dir(&site(&id).await?.id);
            return Ok(json!({"folder": dir.exists(), "data": dir.join("content/data").exists()}));
        }
        Ask::Database { site: id, base, table, query } => {
            return Ok(json!(crate::database::draw(state, &site(&id).await?, &base, table.as_deref(), &query).await?));
        }
        Ask::Now => return Ok(json!({"latest": state.metering.now(), "disk": crate::resources::on_disk()})),
        Ask::AddBuild { file, kind, commit, notes, sum } => {
            return Ok(json!(crate::versions::add(state, std::path::Path::new(&file), &kind, &commit, &notes, &sum).await?.id));
        }
        Ask::RemoveBuild { id } => crate::versions::remove(state, &id).await?,
        Ask::SwitchPlatform { id } => crate::versions::switch_platform(state, &id).await?,
    }
    Ok(Value::Null)
}

// ---------------------------------------------------------------------------
// The same, by name
// ---------------------------------------------------------------------------

pub async fn apply_plan(state: &AppState, tenant: &Tenant, plan: &Plan) -> Result<()> {
    ask(state, Ask::ApplyPlan { site: tenant.id.clone(), plan: Box::new(plan.clone()) }).await.map(|_| ())
}

pub async fn suspend_site(state: &AppState, tenant: &Tenant, reason: &str) -> Result<()> {
    ask(state, Ask::Suspend { site: tenant.id.clone(), reason: reason.into() }).await.map(|_| ())
}

pub async fn unsuspend_site(state: &AppState, tenant: &Tenant, plan: &Plan) -> Result<()> {
    ask(state, Ask::Unsuspend { site: tenant.id.clone(), plan: Box::new(plan.clone()) }).await.map(|_| ())
}

pub async fn update_primary_domain(state: &AppState, tenant: &Tenant) -> Result<()> {
    ask(state, Ask::PrimaryDomain { site: tenant.id.clone() }).await.map(|_| ())
}

pub async fn measure(state: &AppState, tenant: &Tenant) -> Result<i64> {
    Ok(ask(state, Ask::Measure { site: tenant.id.clone() }).await?.as_i64().unwrap_or(0))
}

/// Whether a site has a folder, and whether there is a database in it.
pub async fn files(state: &AppState, tenant: &Tenant) -> Result<(bool, bool)> {
    let v = ask(state, Ask::Files { site: tenant.id.clone() }).await?;
    Ok((v["folder"] == true, v["data"] == true))
}

/// The last look at the server and at every site's process.
pub async fn now(state: &AppState) -> (Option<Latest>, Option<crate::resources::OnDisk>) {
    let v = ask(state, Ask::Now).await.unwrap_or_default();
    let of = |k: &str| v[k].clone();
    (serde_json::from_value(of("latest")).unwrap_or_default(), serde_json::from_value(of("disk")).unwrap_or_default())
}

// ---------------------------------------------------------------------------
// The agent's end
// ---------------------------------------------------------------------------

/// Listen on the agent's socket, for ever.
pub async fn serve(state: AppState) -> Result<()> {
    let path = state.config.agent_socket();
    let listener = bind(&state, &path)?;
    tracing::info!("the agent is listening at {}", path.display());
    loop {
        let (stream, _) = match listener.accept().await {
            Ok(accepted) => accepted,
            Err(e) => {
                tracing::warn!("could not accept a question: {e}");
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                continue;
            }
        };
        let state = state.clone();
        tokio::spawn(async move {
            use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
            let (read, mut write) = stream.into_split();
            let mut line = String::new();
            // A question is a few kilobytes at most.
            if BufReader::new(read.take(1 << 20)).read_line(&mut line).await.is_err() || line.is_empty() {
                return;
            }
            let back = pro_supervisor::link::answer(hear(&state, &line).await);
            let _ = write.write_all(back.as_bytes()).await;
        });
    }
}

async fn hear(state: &AppState, line: &str) -> Result<Value> {
    let question: Value = serde_json::from_str(line)?;
    if question["do"] == "visit" {
        // More than starting a process: there may have to be room made for
        // it, and its next waking is unknown again.
        let tenant: Tenant = serde_json::from_value(question["tenant"].clone())?;
        if !state.supervisor.is_running(&tenant.id) {
            crate::sleep::make_room(state).await?;
        }
        let started = crate::sleep::wake(state, &tenant).await?;
        let running = state.supervisor.running().into_iter().find(|r| r.tenant_id == tenant.id);
        return Ok(json!({"started": started, "running": running}));
    }
    if let Some(answer) = state.supervisor.answer(&question).await {
        return answer;
    }
    let ask: Ask = serde_json::from_value(question).map_err(|e| ProError::Internal(format!("the agent does not know this question: {e}")))?;
    perform(state, ask).await
}

/// A socket only the platform's own programs can open.
pub fn bind(state: &AppState, path: &std::path::Path) -> Result<tokio::net::UnixListener> {
    use std::os::unix::fs::PermissionsExt;
    let dir = path.parent().unwrap_or(path);
    std::fs::create_dir_all(dir)?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o750))?;
    let _ = std::fs::remove_file(path);
    let listener = tokio::net::UnixListener::bind(path)
        .map_err(|e| ProError::Config(format!("could not listen at {}: {e}", path.display())))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o660))?;
    pro_core::owner::settle(path, &state.config.data_dir());
    Ok(listener)
}
