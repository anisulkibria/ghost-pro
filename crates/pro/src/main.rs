//! `vuuut-pro` — the hosting platform's binary.
//!
//! `serve` runs the whole control plane in one process: the edge proxy, both
//! panels, the job queue and the supervisor that starts and stops tenant
//! sites. On a real server the same three parts run as programs of their own,
//! `edge`, `panel` and `agent`, so that one can be restarted without the
//! others, and only the agent has to be root (see `pro_web::state::Role`).
//!
//! ```text
//!                         ┌──────────────────────────┐
//!   visitors ───────────► │  edge (this process)     │
//!                         │  · TLS for every domain  │
//!                         │  · Host → tenant         │
//!                         │  · /dashboard  /owner/dashboard  │
//!                         └───────────┬──────────────┘
//!                                     │ loopback
//!                   ┌─────────────────┼─────────────────┐
//!                   ▼                 ▼                 ▼
//!              vuuut :21000      vuuut :21001      vuuut :21002
//!              (tenant a)        (tenant b)        (tenant c)
//! ```
//!
//! Each tenant is an unmodified `vuuut` binary with its own directory,
//! database and config. Nothing here links against the CMS.
mod cli;
mod remote;
mod serve;

use pro_core::{Config, ProError, Result};
use pro_web::state::Role;
use std::sync::Arc;

fn main() {
    // Logging before anything else, so a config failure is reported rather
    // than silently exiting.
    let filter = std::env::var("RUST_LOG").unwrap_or_else(|_| "info,sqlx=warn".into());
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .init();

    let command = cli::parse();

    let runtime = match tokio::runtime::Runtime::new() {
        Ok(r) => r,
        Err(e) => {
            eprintln!("could not start the async runtime: {e}");
            std::process::exit(1);
        }
    };

    if let Err(e) = runtime.block_on(run(command)) {
        // A config error is the operator's to fix and deserves to be the last
        // thing they see, not buried in a log line.
        eprintln!("\n{e}\n");
        std::process::exit(1);
    }
}

async fn run(command: cli::Command) -> Result<()> {
    match command {
        cli::Command::Help => {
            cli::print_help();
            Ok(())
        }
        cli::Command::Version => {
            println!("vuuut-pro {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        cli::Command::Setup(args) => cli::setup(args).await,
        cli::Command::Doctor => cli::doctor().await,
        cli::Command::TenantBinary => cli::tenant_binary().await,
        cli::Command::Db => cli::db().await,
        cli::Command::RestorePlatform(args) => cli::restore_platform(args).await,
        cli::Command::RestoreSites => cli::restore_sites().await,
        cli::Command::CreateStaff(args) => cli::create_staff(args).await,
        cli::Command::CopyDb(args) => cli::copy_db(args).await,
        cli::Command::Sites(args) => remote::run(args).await,
        cli::Command::ResetTwoStep(args) => cli::reset_two_step(args).await,
        cli::Command::Serve(role) => serve_platform(role).await,
    }
}

/// Boot the platform.
async fn serve_platform(role: Role) -> Result<()> {
    let config = Arc::new(Config::load(None)?);
    let with_sites = role.has_the_sites();
    tracing::info!(
        "vuuut-pro {} starting in {} mode{}",
        env!("CARGO_PKG_VERSION"),
        config.env,
        match role {
            Role::All => "",
            Role::Edge => ", as the edge",
            Role::Panel => ", as the panel",
            Role::Agent => ", as the agent",
        }
    );

    // The config named a checkout that is no longer there, and one nearby was
    // used instead. The platform works either way, but an operator reading
    // `pro.json` would otherwise have no way to know why it disagrees with
    // what is running.
    if config.vuuut_binary_is_rehomed() {
        tracing::warn!(
            "paths.vuuutBinary ({}) does not exist, so a Vuuut checkout next to this one is \
             being used instead. Update pro.json to silence this",
            config.paths.vuuut_binary,
        );
    }

    // ---- storage ---------------------------------------------------------
    if role == Role::Agent {
        // What it makes here is for the panel and the edge as well.
        prepare_folders(&config)?;
    }
    for dir in [
        config.data_dir(),
        config.tenants_dir(),
        config.cert_dir(),
        config.backup_dir(),
        config.log_dir(),
        config.data_dir().join("tmp"),
    ] {
        tokio::fs::create_dir_all(&dir).await.map_err(|e| {
            ProError::Config(format!("could not create {}: {e}", dir.display()))
        })?;
    }

    let target = config.db_target()?;
    let size = config.database.pool_size(target.engine());
    // One of them looks after the tables; the others wait for it.
    let db = if with_sites { pro_db::open(&target, size).await? } else { pro_db::open_ready(&target, size).await? };
    if let (Role::Agent, Some(file)) = (role, target.sqlite_path()) {
        for end in ["", "-wal", "-shm"] {
            let path = std::path::PathBuf::from(format!("{}{end}", file.display()));
            pro_core::owner::settle(&path, &config.data_dir());
        }
    }
    // Redacted, because on MySQL this URL carries the password and this line
    // goes to `server.log`.
    tracing::info!("control plane database: {}", target.redacted());

    // A production platform on SQLite works, and is not warned about lightly —
    // but it is pinned to this one machine, and an operator who assumed
    // otherwise will find that out during an incident rather than now.
    if config.env == "production" && target.engine().is_single_machine() {
        tracing::warn!(
            "running production on SQLite: this platform cannot be served from a \
             second machine, and the database is one file on this disk. Set \
             database.url to a mysql:// server to change that"
        );
    }

    let settings = Arc::new(pro_db::SettingsStore::load(&db, config.clone()).await?);
    let supervisor = Arc::new(match with_sites {
        true => pro_supervisor::Supervisor::new(config.clone())?,
        false => pro_supervisor::Supervisor::at_a_distance(config.clone()),
    });

    // ---- first-run guidance ----------------------------------------------
    //
    // A platform with no staff login cannot be administered at all, and the
    // only way in is the command line. Said plainly at boot rather than left
    // for an operator to discover at the sign-in page.
    if pro_db::staff::count(&db).await? == 0 {
        tracing::warn!(
            "no operator login exists yet. Create one with:\n\n    \
             vuuut-pro create-staff --email you@example.com --name \"Your Name\"\n"
        );
    }

    let live = settings.current();
    if live.billing_provider() == "none" {
        tracing::info!("no payment provider configured — sites can be created but nothing is charged");
    } else {
        tracing::info!("billing through {}", live.billing_provider());
    }

    let hosts = Arc::new(pro_proxy::Router::new(
        config.host(),
        config.subdomain_base.clone(),
    ));

    let certs = Arc::new(pro_certs::CertStore::default());
    let state = pro_web::AppState {
        db: db.clone(),
        config: config.clone(),
        settings: settings.clone(),
        supervisor: supervisor.clone(),
        hosts: hosts.clone(),
        forwarder: pro_proxy::Forwarder::new(),
        throttle: Arc::new(pro_web::throttle::Throttle::default()),
        proxies: Arc::new(config.ssl.proxies.iter().filter_map(|p| {
            let range = pro_core::net::Range::parse(p);
            if range.is_none() {
                tracing::warn!("ssl.proxies: “{p}” is no address and no range of them");
            }
            range
        }).collect()),
        certs: certs.clone(),
        metering: Default::default(),
        tools: Default::default(),
        role,
    };
    state.set_shares();

    // ---- background loops ------------------------------------------------
    if role != Role::All {
        tokio::spawn(state.clone().follow_news());
    }
    if with_sites {
        let tenants = pro_db::tenants::list(&db, None, None, 100_000, 0).await?;
        let up = supervisor.adopt(&tenants).await;
        if up > 0 {
            tracing::info!("{up} site(s) were up already and go on");
        }
        tokio::spawn(pro_web::worker::run_jobs(state.clone()));
        tokio::spawn(pro_web::worker::run_click(state.clone()));
        tokio::spawn(pro_web::worker::run_hibernation(state.clone()));
        tokio::spawn(pro_web::health::run(state.clone()));
        tokio::spawn(pro_web::worker::run_housekeeping(state.clone()));
        tokio::spawn(pro_web::updates::run_updates(state.clone()));
        tokio::spawn(pro_web::versions::run(state.clone()));
        pro_web::versions::note_platform(&state).await;
    } else {
        let supervisor = supervisor.clone();
        tokio::spawn(async move { supervisor.follow().await });
    }
    if role != Role::Panel {
        tokio::spawn(pro_web::metering::run(state.clone()));
    }

    // ---- shutdown --------------------------------------------------------
    //
    // Tenant processes are children of this one, unless they are systemd's.
    // Stopping them politely on the way out lets each close its SQLite
    // database cleanly, so the next start does not begin with journal
    // recovery.
    let (end, ending) = tokio::sync::watch::channel(false);
    {
        let supervisor = supervisor.clone();
        let state = state.clone();
        tokio::spawn(async move {
            let mut term = match tokio::signal::unix::signal(
                tokio::signal::unix::SignalKind::terminate(),
            ) {
                Ok(s) => s,
                Err(e) => {
                    tracing::warn!("could not listen for SIGTERM: {e}");
                    return;
                }
            };
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = term.recv() => {}
            }
            tracing::info!("shutting down");
            let _ = end.send(true);
            serve::finish(&serve::OPEN, std::time::Duration::from_secs(5)).await;
            state.tools.visits.write(&state.config.log_dir());
            state.metering.flush(&state, None).await;
            supervisor.stop_all().await;
            std::process::exit(0);
        });
    }

    if config.ssl.enabled && role != Role::Edge {
        // To know which addresses have one. Only the edge shows them to
        // visitors, and only it orders new ones.
        pro_web::certificates::load(&state).await?;
    }
    match role {
        Role::Agent => return pro_web::agent::serve(state).await,
        Role::Panel => {
            let listener = pro_web::agent::bind(&state, &config.panel_socket())?;
            tracing::info!("the panel is listening at {}", config.panel_socket().display());
            return serve::serve_unix(listener, pro_web::entry(state), ending)
                .await
                .map_err(|e| ProError::Internal(format!("listening for the edge: {e}")));
        }
        Role::All | Role::Edge => {}
    }

    let app = pro_web::entry(state.clone());

    // ---- serve -----------------------------------------------------------
    let bind = format!("{}:{}", config.server.host, config.edge_port());

    if !config.ssl.enabled {
        tracing::info!(
            "TLS is off — serving plain HTTP. Dashboard at {}",
            config.canonical_url()
        );
        if config.ssl.behind_proxy {
            tracing::info!("trusting X-Forwarded-* from the proxy in front");
        }
        serve::serve_plain(&bind, app, ending)
            .await
            .map_err(|e| ProError::Internal(format!("listening on {bind}: {e}")))?;
        return Ok(());
    }

    // Before listening, so the first visitor after a restart has HTTPS.
    let held = pro_web::certificates::load(&state).await?;
    tracing::info!("holding {held} certificate(s)");
    if config.ssl.staging {
        tracing::warn!(
            "ssl.staging is on: certificates come from Let's Encrypt's test CA and browsers \
             will not trust them. Remove it once the setup works."
        );
    }

    if config.server.http_port > 0 {
        let (redirect_app, ending) = (app.clone(), ending.clone());
        let port = config.server.http_port;
        tokio::spawn(async move {
            if let Err(e) = serve::serve_http_redirect(port, redirect_app, ending).await {
                tracing::error!("http redirect listener stopped: {e}");
            }
        });
    }

    tokio::spawn(pro_web::certificates::run(state));
    serve::serve_tls(&bind, app, certs, ending)
        .await
        .map_err(|e| ProError::Internal(format!("listening on {bind}: {e}")))?;
    Ok(())
}

/// The agent is root, and the data belongs to the user the panel and the edge
/// run as. Sites can look into neither.
fn prepare_folders(config: &Config) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let data = config.data_dir();
    let mode = |path: &std::path::Path, mode: u32| std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode));
    std::fs::create_dir_all(&data)?;
    for dir in ["backups", "logs", "certs", "tmp", "uploads", "updates", "secrets", "run", "versions"] {
        let path = data.join(dir);
        let new = !path.exists();
        std::fs::create_dir_all(&path)?;
        if new {
            pro_core::owner::settle(&path, &data);
        }
    }
    std::fs::create_dir_all(config.run_dir())?;
    pro_core::owner::settle(&config.run_dir(), &data);
    if config.tenants.isolation == pro_core::config::Isolation::Systemd {
        std::fs::create_dir_all(config.tenants_dir())?;
        mode(&config.tenants_dir(), 0o711)?;
        mode(&data, 0o750)?;
    }
    Ok(())
}
