//! The process registry.
use pro_core::config::Isolation;
use pro_core::{Config, ProError, Result, Tenant};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::process::{Child, Command};
use tokio::sync::{Mutex, Notify};

use crate::link::Link;
use crate::unit::{self, Share};

/// A tenant process that is up.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Running {
    pub tenant_id: String,
    pub port: u16,
    pub pid: u32,
    pub started_at: String,
}

/// What [`Supervisor::ensure_running`] had to do.
///
/// The caller — the proxy — uses this to decide whether to log a cold start,
/// which is the thing worth noticing when a page felt slow.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartOutcome {
    AlreadyUp,
    Started,
}

/// A process, however it was started.
enum Proc {
    /// A child of this program, which ends with it.
    Child(Child),
    /// A systemd service of its own.
    Unit(u32),
}

/// One tenant's slot in the registry.
///
/// The `Mutex<Option<Proc>>` is per tenant, not global, which is what lets
/// two different tenants start at the same time while ten simultaneous
/// requests for *one* hibernating tenant start it exactly once. Without that
/// per-tenant serialisation, a burst of traffic to a sleeping site spawns a
/// burst of processes, all but one of which fail to bind the port and die —
/// and the one that survives is whichever won a race.
struct Slot {
    lock: Mutex<Option<Proc>>,
    meta: std::sync::Mutex<Option<Running>>,
    /// How many are working on the site's files right now, see [`Hold`].
    held: AtomicUsize,
    free: Notify,
    /// A request to it failed, so whether it listens has to be looked at.
    doubted: AtomicBool,
}

impl Slot {
    fn new() -> Self {
        Self { lock: Mutex::new(None), meta: std::sync::Mutex::new(None), held: AtomicUsize::new(0), free: Notify::new(), doubted: AtomicBool::new(false) }
    }

    fn snapshot(&self) -> Option<Running> {
        match self.meta.lock() {
            Ok(g) => g.clone(),
            Err(p) => p.into_inner().clone(),
        }
    }

    fn set(&self, running: Option<Running>) {
        match self.meta.lock() {
            Ok(mut g) => *g = running,
            Err(p) => *p.into_inner() = running,
        }
    }

    fn is_held(&self) -> bool {
        self.held.load(Ordering::SeqCst) > 0
    }
}

/// While one of these is there, visitors of the site wait instead of starting
/// it: its files are being changed, or it is on its way to another version.
/// They notice a slow page, which is all there is to notice.
pub struct Hold<'a> {
    supervisor: &'a Supervisor,
    slot: Arc<Slot>,
}

impl Drop for Hold<'_> {
    fn drop(&mut self) {
        self.slot.held.fetch_sub(1, Ordering::SeqCst);
        self.slot.free.notify_waiters();
        self.supervisor.changed();
    }
}

/// How long a visitor waits for that.
const PATIENCE: Duration = Duration::from_secs(90);

/// A site that stopped by itself.
#[derive(Debug, Clone, PartialEq)]
pub struct Crash {
    pub tenant_id: String,
    /// The kernel stopped it: it used more memory than its plan has.
    pub memory: bool,
}

/// What another program sees of this one.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Scene {
    pub n: u64,
    pub running: Vec<Running>,
    pub held: Vec<String>,
}

pub struct Supervisor {
    config: Arc<Config>,
    /// Resolved once at construction so a missing binary is a boot failure
    /// with a clear message, rather than a confusing spawn error the first
    /// time somebody signs up.
    vuuut_binary: PathBuf,
    slots: std::sync::Mutex<HashMap<String, Arc<Slot>>>,
    /// Sites that stopped by themselves, once for each time.
    crashes: std::sync::Mutex<Vec<Crash>>,
    /// What a site on each plan may take of the server.
    shares: std::sync::RwLock<HashMap<String, Share>>,
    /// Counts every change to who is running.
    scene: tokio::sync::watch::Sender<u64>,
    /// The agent, when it is another program that runs the sites. The slots
    /// here are then a copy of what it said last.
    agent: Option<Link>,
}

impl Supervisor {
    pub fn new(config: Arc<Config>) -> Result<Self> {
        let vuuut_binary = resolve_binary(&config)?;
        tracing::info!("tenant processes will run {}", vuuut_binary.display());
        if config.tenants.isolation == Isolation::Systemd && !pro_core::owner::is_root() {
            return Err(ProError::Config(
                "tenants.isolation is “systemd”, which gives every site a user of its own. Only root can do that: \
                 run `vuuut-pro agent` as root, with `vuuut-pro panel` and `vuuut-pro edge` beside it (see INSTALL.md)."
                    .into(),
            ));
        }
        Ok(Self::with(config, vuuut_binary, None))
    }

    /// One that has the agent do it.
    pub fn at_a_distance(config: Arc<Config>) -> Self {
        let binary = resolve_binary(&config).unwrap_or_default();
        let link = Link::new(&config.agent_socket());
        Self::with(config, binary, Some(link))
    }

    fn with(config: Arc<Config>, vuuut_binary: PathBuf, agent: Option<Link>) -> Self {
        Self {
            config,
            vuuut_binary,
            slots: Default::default(),
            crashes: Default::default(),
            shares: Default::default(),
            scene: tokio::sync::watch::channel(0).0,
            agent,
        }
    }

    /// The agent, when the sites are run by another program.
    pub fn agent(&self) -> Option<&Link> {
        self.agent.as_ref()
    }

    fn isolated(&self) -> bool {
        self.config.tenants.isolation == Isolation::Systemd
    }

    pub fn uid(&self, tenant: &Tenant) -> u32 {
        self.config.tenants.uid_base + u32::from(tenant.port)
    }

    /// What a site on each plan may take, by the plan's slug, and by
    /// `slug@version` for the versions that differ.
    pub fn set_shares(&self, shares: HashMap<String, Share>) {
        *self.shares.write().unwrap_or_else(|p| p.into_inner()) = shares;
    }

    fn share(&self, tenant: &Tenant) -> Share {
        let shares = self.shares.read().unwrap_or_else(|p| p.into_inner());
        shares.get(&format!("{}@{}", tenant.plan_slug, tenant.plan_version)).or_else(|| shares.get(&tenant.plan_slug)).copied().unwrap_or_default()
    }

    /// Hold a running site to what its plan has now.
    pub async fn renew_share(&self, tenant: &Tenant) -> Result<()> {
        if self.isolated() && self.agent.is_none() && self.is_running(&tenant.id) {
            unit::set_share(&tenant.id, self.share(tenant)).await?;
        }
        Ok(())
    }

    fn slot(&self, tenant_id: &str) -> Arc<Slot> {
        let mut slots = match self.slots.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        slots.entry(tenant_id.to_string()).or_insert_with(|| Arc::new(Slot::new())).clone()
    }

    fn changed(&self) {
        self.scene.send_modify(|n| *n += 1);
    }

    fn crashed(&self, tenant_id: &str, memory: bool) {
        self.crashes.lock().unwrap_or_else(|p| p.into_inner()).push(Crash { tenant_id: tenant_id.to_string(), memory });
    }

    /// Who crashed since this was last asked. A site is named once per crash.
    pub fn take_crashes(&self) -> Vec<Crash> {
        std::mem::take(&mut *self.crashes.lock().unwrap_or_else(|p| p.into_inner()))
    }

    /// Everything currently up.
    pub fn running(&self) -> Vec<Running> {
        let slots = match self.slots.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        slots.values().filter_map(|s| s.snapshot()).collect()
    }

    pub fn is_running(&self, tenant_id: &str) -> bool {
        self.slot(tenant_id).snapshot().is_some()
    }

    pub fn running_count(&self) -> usize {
        self.running().len()
    }

    // ---- what other programs see -------------------------------------------

    fn scene_now(&self) -> Scene {
        let held = {
            let slots = self.slots.lock().unwrap_or_else(|p| p.into_inner());
            slots.iter().filter(|(_, s)| s.is_held()).map(|(id, _)| id.clone()).collect()
        };
        Scene { n: *self.scene.borrow(), running: self.running(), held }
    }

    /// Who is running, as soon as it is something else than `seen`.
    pub async fn watch(&self, seen: u64) -> Scene {
        let mut news = self.scene.subscribe();
        if *news.borrow_and_update() == seen {
            let _ = tokio::time::timeout(Duration::from_secs(20), news.changed()).await;
        }
        self.scene_now()
    }

    /// Keep the copy here like the agent's, for ever. When the agent is away
    /// the last word stands: the sites are running all the same.
    pub async fn follow(&self) {
        let Some(link) = &self.agent else { return };
        let mut seen = u64::MAX;
        loop {
            match link.ask(&json!({"do": "watch", "seen": seen})).await.and_then(|v| Ok(serde_json::from_value::<Scene>(v)?)) {
                Ok(scene) => {
                    seen = scene.n;
                    self.copy(scene);
                }
                Err(e) => {
                    tracing::debug!("cannot follow the agent: {e}");
                    // It may count from the beginning when it is back.
                    seen = u64::MAX;
                    tokio::time::sleep(Duration::from_millis(500)).await;
                }
            }
        }
    }

    fn copy(&self, scene: Scene) {
        let known: Vec<String> = self.slots.lock().unwrap_or_else(|p| p.into_inner()).keys().cloned().collect();
        for id in known.iter().filter(|id| !scene.running.iter().any(|r| r.tenant_id == **id)) {
            self.slot(id).set(None);
        }
        for id in known.iter().chain(&scene.held) {
            let held = usize::from(scene.held.contains(id));
            let slot = self.slot(id);
            if slot.held.swap(held, Ordering::SeqCst) != held && held == 0 {
                slot.free.notify_waiters();
            }
        }
        for r in scene.running {
            self.slot(&r.tenant_id.clone()).set(Some(r));
        }
    }

    // ---- starting ----------------------------------------------------------

    /// Keep visitors from starting this site until the [`Hold`] is dropped.
    /// Whoever holds it may start and stop it as they need.
    pub async fn hold(&self, tenant_id: &str) -> Hold<'_> {
        let slot = self.slot(tenant_id);
        slot.held.fetch_add(1, Ordering::SeqCst);
        self.changed();
        if self.scene.receiver_count() > 0 {
            // The edge hears of it in a moment. Requests it let through before
            // that find the site still there.
            tokio::time::sleep(Duration::from_millis(60)).await;
        }
        Hold { supervisor: self, slot }
    }

    /// Start a site for somebody who wants to see it, after whoever is
    /// working on it is done.
    pub async fn visit(&self, tenant: &Tenant) -> Result<StartOutcome> {
        let slot = self.slot(&tenant.id);
        if let Some(link) = &self.agent {
            if !slot.is_held() && slot.snapshot().is_some() {
                return Ok(StartOutcome::AlreadyUp);
            }
            return self.have_started(link, "visit", tenant).await;
        }
        let deadline = tokio::time::Instant::now() + PATIENCE;
        while slot.is_held() {
            let freed = slot.free.notified();
            // Let go between the question and the wait.
            if !slot.is_held() {
                break;
            }
            // Woken now and then too, in case the call was missed.
            let _ = tokio::time::timeout(Duration::from_millis(500), freed).await;
            if tokio::time::Instant::now() > deadline {
                return Err(ProError::Unavailable("This site is being worked on. Please try again in a few minutes.".into()));
            }
        }
        // Every request comes past here, so this has to cost next to nothing:
        // whether the process is still there is one question to the system.
        // Whether it answers shows when it is asked, see `doubt`. Somebody
        // else holding the lock is looking already, or starting it.
        if slot.snapshot().is_some() && !slot.doubted.load(Ordering::Relaxed) {
            match slot.lock.try_lock() {
                Ok(mut guard) => {
                    if self.look(&tenant.id, &slot, &mut guard).await {
                        return Ok(StartOutcome::AlreadyUp);
                    }
                }
                Err(_) => return Ok(StartOutcome::AlreadyUp),
            }
        }
        self.ensure_running(tenant).await
    }

    async fn have_started(&self, link: &Link, how: &str, tenant: &Tenant) -> Result<StartOutcome> {
        let answer = link.ask(&json!({"do": how, "tenant": tenant})).await?;
        if let Ok(running) = serde_json::from_value::<Running>(answer["running"].clone()) {
            self.slot(&tenant.id).set(Some(running));
        }
        Ok(if answer["started"].as_bool() == Some(true) { StartOutcome::Started } else { StartOutcome::AlreadyUp })
    }

    /// A request to this site did not get through: look again before the next.
    pub fn doubt(&self, tenant_id: &str) {
        let slot = self.slot(tenant_id);
        slot.doubted.store(true, Ordering::Relaxed);
        if self.agent.is_some() {
            slot.set(None);
        }
    }

    /// Whether the process in a slot is still there, and if not, that it
    /// crashed.
    async fn look(&self, tenant_id: &str, slot: &Slot, guard: &mut Option<Proc>) -> bool {
        let ended = match guard.as_mut() {
            None => return false,
            Some(Proc::Child(child)) => match child.try_wait() {
                Ok(None) => return true,
                Ok(Some(status)) => status.to_string(),
                Err(e) => {
                    tracing::warn!(tenant = %tenant_id, "could not check tenant process: {e}");
                    return true;
                }
            },
            Some(Proc::Unit(pid)) if unit::is_alive(tenant_id, *pid) => return true,
            Some(Proc::Unit(_)) => String::new(),
        };
        let (ended, memory) = if ended.is_empty() { unit::ending(tenant_id).await } else { (ended, false) };
        tracing::warn!(tenant = %tenant_id, memory, "tenant process exited on its own ({ended})");
        self.crashed(tenant_id, memory);
        *guard = None;
        slot.set(None);
        self.changed();
        false
    }

    /// Start `tenant` if it is not already up, and wait until it answers.
    ///
    /// Safe to call concurrently for the same tenant: the per-tenant lock
    /// means the first caller starts it and the rest wait for that start and
    /// then see `AlreadyUp`.
    pub async fn ensure_running(&self, tenant: &Tenant) -> Result<StartOutcome> {
        if let Some(link) = &self.agent {
            return self.have_started(link, "start", tenant).await;
        }
        let slot = self.slot(&tenant.id);
        let mut guard = slot.lock.lock().await;

        // Re-check under the lock. Between us taking the lock and the previous
        // holder releasing it, the tenant may have been started by them. One
        // that crashed is replaced, which is the whole point of supervising
        // rather than just spawning.
        if self.look(&tenant.id, &slot, &mut guard).await {
            // A process that is on its way out is still there for a moment,
            // and answers nobody any more. One that is only busy is left
            // alone, however long it takes: starting it again would throw
            // out everybody it is serving.
            let mut answers = !slot.doubted.load(Ordering::Relaxed) || is_open(tenant.port).await;
            for _ in 0..50 {
                if answers || !self.look(&tenant.id, &slot, &mut guard).await {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
                answers = is_open(tenant.port).await;
            }
            if answers {
                slot.doubted.store(false, Ordering::Relaxed);
                return Ok(StartOutcome::AlreadyUp);
            }
            match guard.take() {
                None => {}
                Some(proc) => {
                    tracing::warn!(tenant = %tenant.slug, "it runs and does not listen; starting it again");
                    self.crashed(&tenant.id, false);
                    match proc {
                        Proc::Child(mut child) => {
                            let _ = child.kill().await;
                        }
                        Proc::Unit(_) => unit::stop(&tenant.id).await?,
                    }
                    slot.set(None);
                }
            }
        }
        let here = |pid: u32| Running { tenant_id: tenant.id.clone(), port: tenant.port, pid, started_at: pro_core::now_iso() };
        if self.isolated() {
            // Up since before this program started.
            if let Some(pid) = unit::running(&tenant.id).await {
                *guard = Some(Proc::Unit(pid));
                slot.set(Some(here(pid)));
                self.changed();
                return Ok(StartOutcome::AlreadyUp);
            }
        }

        self.clear_port(tenant).await?;
        let proc = self.spawn(tenant).await?;
        let pid = match &proc {
            Proc::Child(c) => c.id().unwrap_or(0),
            Proc::Unit(pid) => *pid,
        };
        if matches!(proc, Proc::Child(_)) {
            let _ = tokio::fs::write(self.pid_path(&tenant.id), pid.to_string()).await;
        }
        *guard = Some(proc);

        // Wait for the port before reporting success, so a caller that got
        // `Started` can proxy immediately. A tenant runs its migrations
        // before it binds, so this also covers a first boot.
        // Watched while it starts: a site that cannot start (a broken config, a
        // failed migration) exits at once, and waiting out the whole timeout
        // would only make every visitor wait for the same bad news.
        let deadline = Duration::from_secs(self.config.tenants.start_timeout_secs);
        let started = {
            let ended = async {
                match guard.as_mut() {
                    Some(Proc::Child(child)) => child.wait().await.map(|s| s.to_string()).unwrap_or_else(|e| e.to_string()),
                    _ => loop {
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        if !unit::is_alive(&tenant.id, pid) {
                            break unit::ending(&tenant.id).await.0;
                        }
                    },
                }
            };
            tokio::select! {
                biased;
                exit = ended => Err(ProError::Unavailable(format!(
                    "{} stopped while it was starting ({exit}); its log says why", tenant.slug
                ))),
                up = wait_for_port(tenant.port, deadline) => up,
            }
        };
        if let Err(e) = started {
            let memory = self.isolated() && unit::ending(&tenant.id).await.1;
            self.crashed(&tenant.id, memory);
            match guard.take() {
                Some(Proc::Child(mut child)) => {
                    let _ = child.kill().await;
                }
                Some(Proc::Unit(_)) => {
                    let _ = unit::stop(&tenant.id).await;
                }
                None => {}
            }
            slot.set(None);
            self.changed();
            return Err(e);
        }

        slot.doubted.store(false, Ordering::Relaxed);
        slot.set(Some(here(pid)));
        self.changed();
        tracing::info!(tenant = %tenant.slug, port = tenant.port, pid, "tenant started");
        Ok(StartOutcome::Started)
    }

    /// Take note of the sites that are up already. With systemd they do not
    /// end when this program does.
    pub async fn adopt(&self, tenants: &[Tenant]) -> usize {
        if !self.isolated() || self.agent.is_some() {
            return 0;
        }
        let mut n = 0;
        for t in tenants {
            if let Some(pid) = unit::running(&t.id).await {
                let slot = self.slot(&t.id);
                *slot.lock.lock().await = Some(Proc::Unit(pid));
                slot.set(Some(Running { tenant_id: t.id.clone(), port: t.port, pid, started_at: pro_core::now_iso() }));
                n += 1;
            }
        }
        self.changed();
        n
    }

    fn pid_path(&self, tenant_id: &str) -> PathBuf {
        self.config.tenant_dir(tenant_id).join(".vuuut.pid")
    }

    /// Make sure nothing answers on this site's port before it starts.
    ///
    /// A platform that was killed rather than stopped leaves its sites
    /// running, still holding their ports and databases. A new process could
    /// not bind the port, and would die while the old one went on answering,
    /// unsupervised and on whatever version it had. So the one we started is
    /// stopped here. Anything else on the port is somebody else's, and is
    /// reported rather than touched.
    async fn clear_port(&self, tenant: &Tenant) -> Result<()> {
        let addr = format!("127.0.0.1:{}", tenant.port);
        if tokio::net::TcpStream::connect(&addr).await.is_err() {
            return Ok(());
        }
        let left_over = tokio::fs::read_to_string(self.pid_path(&tenant.id))
            .await
            .ok()
            .and_then(|s| s.trim().parse::<u32>().ok())
            .filter(|pid| *pid > 1);
        if let Some(pid) = left_over {
            if self.is_site_process(pid).await {
                tracing::warn!(tenant = %tenant.slug, pid, "stopping a site left over from an earlier run");
                // SAFETY: a signal to one pid, checked just above to be ours.
                unsafe {
                    libc::kill(pid as libc::pid_t, libc::SIGTERM);
                }
                for _ in 0..100 {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    if tokio::net::TcpStream::connect(&addr).await.is_err() {
                        return Ok(());
                    }
                }
            }
        }
        Err(ProError::Unavailable(format!(
            "port {} is in use by another program, so {} cannot start",
            tenant.port, tenant.slug
        )))
    }

    /// Whether `pid` is a process running the CMS binary. Pids are reused, so
    /// a file naming one is not proof on its own.
    async fn is_site_process(&self, pid: u32) -> bool {
        let Ok(out) = Command::new("ps").args(["-o", "args=", "-p", &pid.to_string()]).output().await
        else {
            return false;
        };
        let runs = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let kept = self.config.data_dir().join("versions");
        runs.starts_with(&*self.vuuut_binary.to_string_lossy()) || runs.starts_with(&*kept.to_string_lossy())
    }

    /// Launch the process.
    ///
    /// Two things here are load-bearing:
    ///
    /// * **The working directory** is the tenant's directory. Vuuut reads
    ///   `config.production.json` from its working directory and resolves
    ///   `contentPath` and the database path relative to it, so the working
    ///   directory *is* how a tenant is told which site it is. Nothing is
    ///   passed on the command line.
    /// * **`hostSettings` is not passed through the environment.** Vuuut's
    ///   env-var layer parses values as scalars only, so a JSON object
    ///   arriving that way becomes a *string* and the limits silently vanish.
    ///   It has to be in the config file, which is `pro-provision`'s job.
    async fn spawn(&self, tenant: &Tenant) -> Result<Proc> {
        let dir = self.config.tenant_dir(&tenant.id);
        if !dir.join(format!("config.{}.json", self.config.tenants.env)).exists() {
            return Err(ProError::Internal(format!(
                "tenant {} has no config.{}.json in {} — it was never provisioned, or its \
                 directory has been moved",
                tenant.slug,
                self.config.tenants.env,
                dir.display()
            )));
        }

        // One log file per tenant, appended to across restarts, so one noisy
        // site is separable from the platform's own log and from every other
        // tenant's.
        let log_dir = self.config.log_dir();
        tokio::fs::create_dir_all(&log_dir).await?;
        let log_path = log_dir.join(format!("{}.log", tenant.slug));
        let log = std::fs::OpenOptions::new().create(true).append(true).open(&log_path)?;
        // Read by the panel, whose folder it is in.
        pro_core::owner::settle(&log_path, &log_dir);

        let binary = self.binary_for(tenant);
        let env = vec![
            ("VUUUT_ENV".to_string(), self.config.tenants.env.clone()),
            // The tenant binds loopback only. Every request reaches it
            // through this platform's proxy, so a tenant cannot be addressed
            // directly from outside even if its port were guessed.
            ("VUUUT_SERVER__HOST".into(), "127.0.0.1".into()),
            ("VUUUT_SERVER__PORT".into(), tenant.port.to_string()),
        ];
        // How the platform is recognised when it asks the site something.
        // Given here and not in the config file, so it is in no backup.
        let secret = ("VUUUT_HOST_SETTINGS__PLATFORM__SECRET", pro_core::secret_box::site_secret(&self.config.data_dir(), &tenant.id)?);

        if self.isolated() {
            self.make_its_own(tenant, &dir).await?;
            let env_file = self.config.run_dir().join("env").join(&tenant.id);
            write_private(&env_file, &format!("{}={}\n", secret.0, secret.1))?;
            let (data, base) = (self.config.data_dir(), self.config.base_dir.clone());
            return unit::start(unit::Start {
                place: self.place(tenant, &binary, &dir, &data, &base),
                log: &log_path,
                env_file: &env_file,
                env,
                share: self.share(tenant),
            })
            .await
            .map(Proc::Unit);
        }

        let log_err = log.try_clone()?;
        let mut cmd = Command::new(&binary);
        cmd.current_dir(&dir)
            .envs(env)
            .env(secret.0, secret.1)
            .stdin(std::process::Stdio::null())
            .stdout(log)
            .stderr(log_err)
            // Reaped by this supervisor; without this, a killed tenant stays
            // a zombie until the platform exits.
            .kill_on_drop(false);

        cmd.spawn().map(Proc::Child).map_err(|e| {
            ProError::Internal(format!(
                "could not start tenant {}: {e} (binary {})",
                tenant.slug,
                binary.display()
            ))
        })
    }

    fn place<'a>(&self, tenant: &'a Tenant, binary: &'a std::path::Path, dir: &'a std::path::Path, data: &'a std::path::Path, base: &'a std::path::Path) -> unit::Place<'a> {
        // The deployment's own folder has pro.json, with every password in it.
        // Usually the data folder is inside it.
        let mut hidden = Vec::new();
        if base.join("pro.json").exists() || base.join("pro.production.json").exists() {
            hidden.push(base);
        }
        if !hidden.iter().any(|h| data.starts_with(h)) {
            hidden.push(data);
        }
        unit::Place { tenant, binary, dir, uid: self.uid(tenant), hidden }
    }

    /// See to it that the site's user is there and its folder is its own.
    ///
    /// Only looked at from the top: everything this platform writes into a
    /// site's folder afterwards is given to its owner on the spot, so going
    /// through a large library at every start would find nothing.
    async fn make_its_own(&self, tenant: &Tenant, dir: &std::path::Path) -> Result<()> {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let uid = self.uid(tenant);
        unit::make_user(tenant.port, uid).await?;
        let meta = std::fs::metadata(dir)?;
        if meta.uid() != uid {
            tracing::info!(tenant = %tenant.slug, "giving its folder to its own user");
            let folder = dir.to_path_buf();
            tokio::task::spawn_blocking(move || pro_core::owner::give(&folder, uid, uid)).await.map_err(ProError::internal)??;
        }
        if meta.permissions().mode() & 0o777 != 0o700 {
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
        }
        Ok(())
    }

    /// The site is gone for good, and its user with it.
    pub async fn forget_user(&self, tenant: &Tenant) {
        if self.isolated() && self.agent.is_none() {
            let _ = std::fs::remove_file(self.config.run_dir().join("env").join(&tenant.id));
            unit::remove_user(tenant.port).await;
        }
    }

    /// Stop a tenant, politely first.
    ///
    /// SIGTERM, then SIGKILL after a grace period. The politeness is not
    /// cosmetic: it lets the tenant finish in-flight requests and close its
    /// SQLite connections, so the next start does not begin with WAL
    /// recovery. A site that is hibernated and woken many times a day would
    /// otherwise recover its journal on every single start.
    pub async fn stop(&self, tenant_id: &str) -> Result<()> {
        if let Some(link) = &self.agent {
            link.ask(&json!({"do": "stop", "id": tenant_id})).await?;
            self.slot(tenant_id).set(None);
            return Ok(());
        }
        let slot = self.slot(tenant_id);
        let mut guard = slot.lock.lock().await;
        let was = guard.take();
        if was.is_none() && self.isolated() && unit::running(tenant_id).await.is_some() {
            // Not known here, and running all the same.
            unit::stop(tenant_id).await?;
        }
        match was {
            None => {}
            Some(Proc::Unit(_)) => {
                unit::stop(tenant_id).await?;
                tracing::info!(tenant = %tenant_id, "tenant stopped");
            }
            Some(Proc::Child(mut child)) => {
                if let Some(pid) = child.id() {
                    // SAFETY: `pid` came from a child this process spawned and has not
                    // been reaped — `try_wait` has not reported an exit — so the id
                    // still refers to that child and not to a recycled one.
                    unsafe {
                        libc::kill(pid as libc::pid_t, libc::SIGTERM);
                    }
                }

                let graceful = tokio::time::timeout(Duration::from_secs(10), child.wait()).await;
                match graceful {
                    Ok(Ok(status)) => {
                        tracing::info!(tenant = %tenant_id, "tenant stopped ({status})");
                    }
                    // Ignored SIGTERM for ten seconds, or we could not wait on it.
                    _ => {
                        let _ = child.kill().await;
                        let _ = child.wait().await;
                        tracing::warn!(tenant = %tenant_id, "tenant did not stop politely; killed");
                    }
                }
            }
        }
        slot.set(None);
        self.changed();
        Ok(())
    }

    /// Stop and start, for a change that only takes effect at boot — a new
    /// plan's `hostSettings`, or a new primary domain in `url`. Visitors who
    /// come in between wait for it.
    pub async fn restart(&self, tenant: &Tenant) -> Result<()> {
        if let Some(link) = &self.agent {
            return self.have_started(link, "restart", tenant).await.map(|_| ());
        }
        let _hold = self.hold(&tenant.id).await;
        self.stop(&tenant.id).await?;
        self.ensure_running(tenant).await?;
        Ok(())
    }

    /// Answer what another program asks about processes. `None` is for a
    /// question that is not about them.
    pub async fn answer(&self, question: &Value) -> Option<Result<Value>> {
        let tenant = || serde_json::from_value::<Tenant>(question["tenant"].clone()).map_err(ProError::from);
        let started = |id: &str, outcome: StartOutcome| {
            json!({"started": outcome == StartOutcome::Started, "running": self.slot(id).snapshot()})
        };
        let work = async {
            Ok(Some(match question["do"].as_str().unwrap_or("") {
                "watch" => serde_json::to_value(self.watch(question["seen"].as_u64().unwrap_or(u64::MAX)).await)?,
                "visit" => {
                    let t = tenant()?;
                    started(&t.id, self.visit(&t).await?)
                }
                "start" => {
                    let t = tenant()?;
                    started(&t.id, self.ensure_running(&t).await?)
                }
                "restart" => {
                    let t = tenant()?;
                    self.restart(&t).await?;
                    started(&t.id, StartOutcome::Started)
                }
                "stop" => {
                    self.stop(question["id"].as_str().unwrap_or("")).await?;
                    Value::Null
                }
                _ => return Ok(None),
            }))
        };
        work.await.transpose()
    }

    /// Stop every tenant, for a clean platform shutdown. Those that are
    /// systemd's stay up.
    ///
    /// Sequential rather than concurrent: these all contend for the same disk,
    /// and a hundred simultaneous SQLite closes is slower than a hundred
    /// sequential ones, not faster.
    pub async fn stop_all(&self) {
        if self.isolated() || self.agent.is_some() {
            return;
        }
        let ids: Vec<String> = self.running().into_iter().map(|r| r.tenant_id).collect();
        if ids.is_empty() {
            return;
        }
        tracing::info!("stopping {} tenant process(es)", ids.len());
        for id in ids {
            if let Err(e) = self.stop(&id).await {
                tracing::warn!(tenant = %id, "could not stop tenant: {e}");
            }
        }
    }

    /// Notice tenants that have exited on their own, and forget them.
    ///
    /// Called on a timer. A crashed tenant would otherwise still look running
    /// to [`Self::is_running`], and the proxy would forward requests to a port
    /// nothing is listening on. Reaping here also collects the zombie.
    pub async fn reap_exited(&self) -> Vec<String> {
        if self.agent.is_some() {
            return Vec::new();
        }
        let ids: Vec<String> = self.running().into_iter().map(|r| r.tenant_id).collect();
        let mut gone = Vec::new();
        for id in ids {
            let slot = self.slot(&id);
            // `try_lock` rather than `lock`: a tenant currently being started
            // or stopped is busy and will be correct when that finishes.
            // Blocking here would make the sweeper wait on a cold start.
            let Ok(mut guard) = slot.lock.try_lock() else { continue };
            if guard.is_some() && !self.look(&id, &slot, &mut guard).await {
                gone.push(id);
            }
        }
        gone
    }

    /// Running sites with no request for `idle_timeout_secs`, the longest
    /// idle first. A site that started less than `settle_secs` ago is not one
    /// of them, whenever it was last visited: it may have been started to do
    /// something.
    ///
    /// `0` turns this off: every site is kept running.
    pub fn idle_candidates(
        &self,
        tenants: &[Tenant],
        idle_timeout_secs: u64,
        settle_secs: i64,
    ) -> Vec<String> {
        if idle_timeout_secs == 0 {
            return Vec::new();
        }
        let now = chrono::Utc::now();
        let visited_before = now - chrono::Duration::seconds(idle_timeout_secs as i64);
        let started_before = now - chrono::Duration::seconds(settle_secs);
        let past = |at: &str, cutoff| pro_core::parse_iso(at).is_none_or(|t| t < cutoff);
        let mut idle: Vec<(String, String)> = tenants
            .iter()
            .filter_map(|t| {
                let running = self.slot(&t.id).snapshot()?;
                let last = t.last_request_at.clone().unwrap_or_else(|| running.started_at.clone());
                (past(&last, visited_before) && past(&running.started_at, started_before))
                    .then_some((t.id.clone(), last))
            })
            .collect();
        idle.sort_by(|a, b| a.1.cmp(&b.1));
        idle.into_iter().map(|(id, _)| id).collect()
    }

    /// Every running site, the one visited longest ago first.
    pub fn oldest_first(&self, tenants: &[Tenant]) -> Vec<String> {
        let mut running: Vec<(String, String)> = tenants
            .iter()
            .filter_map(|t| {
                let r = self.slot(&t.id).snapshot()?;
                Some((t.id.clone(), t.last_request_at.clone().unwrap_or(r.started_at)))
            })
            .collect();
        running.sort_by(|a, b| a.1.cmp(&b.1));
        running.into_iter().map(|(id, _)| id).collect()
    }

    /// The build the platform itself uses, for the theme catalogue: the one
    /// new sites start with.
    pub fn binary(&self) -> PathBuf {
        let kept = self.config.version_dir("current").join("vuuut");
        if kept.exists() { kept } else { self.vuuut_binary.clone() }
    }

    /// The build one site runs.
    pub fn binary_for(&self, tenant: &Tenant) -> PathBuf {
        if let Some(id) = &tenant.version_id {
            let kept = self.config.version_dir(id).join("vuuut");
            if kept.exists() {
                return kept;
            }
            tracing::warn!(tenant = %tenant.slug, "its version {id} is not here any more; using {}", self.vuuut_binary.display());
        }
        self.vuuut_binary.clone()
    }

    /// What a build says it is, such as “vuuut 7.0.0”. It is not trusted yet:
    /// where sites are kept apart, it runs as nobody.
    pub async fn ask_version(&self, binary: &std::path::Path) -> Result<String> {
        let mut run = if self.isolated() {
            unit::as_nobody(binary, &self.config.data_dir())
        } else {
            Command::new(binary)
        };
        let out = tokio::time::timeout(Duration::from_secs(30), run.arg("version").stdin(std::process::Stdio::null()).kill_on_drop(true).output())
            .await
            .map_err(|_| ProError::BadRequest("The build was asked for its version and said nothing for 30 seconds.".into()))?
            .map_err(|e| ProError::BadRequest(format!("The build does not run on this server: {e}")))?;
        if !out.status.success() {
            let said = String::from_utf8_lossy(&out.stderr);
            return Err(ProError::BadRequest(format!("The build does not run on this server. {}", said.lines().last().unwrap_or("").trim())));
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    }

    /// Run one of the CMS's own commands on a site, and wait for it.
    ///
    /// Its last words come back as the error: they say what was wrong far
    /// better than an exit code.
    pub async fn command(&self, tenant: &Tenant, args: &[&str], limit: std::time::Duration) -> Result<()> {
        let binary = self.binary_for(tenant);
        let dir = self.config.tenant_dir(&tenant.id);
        let out = if self.isolated() {
            // As the site's own user: what it writes is the site's.
            self.make_its_own(tenant, &dir).await?;
            let (data, base) = (self.config.data_dir(), self.config.base_dir.clone());
            unit::command(&self.place(tenant, &binary, &dir, &data, &base), &self.config.tenants.env, args, limit).await?
        } else {
            let run = Command::new(&binary)
                .args(args)
                .current_dir(&dir)
                .env("VUUUT_ENV", &self.config.tenants.env)
                .stdin(std::process::Stdio::null())
                .kill_on_drop(true)
                .output();
            tokio::time::timeout(limit, run)
                .await
                .map_err(|_| ProError::Unavailable(format!("`vuuut {}` did not finish in {} minutes", args.join(" "), limit.as_secs() / 60)))?
                .map_err(|e| ProError::Internal(format!("could not run {}: {e}", binary.display())))?
        };
        if out.status.success() {
            return Ok(());
        }
        let said = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        let nothing = format!("it said nothing and ended with {}", out.status);
        let last = said.lines().rev().find(|l| !l.trim().is_empty() && !l.starts_with("note: ")).unwrap_or(&nothing);
        Err(ProError::Unavailable(format!("`vuuut {}` failed: {}", args[0], plain(last))))
    }

    pub fn config(&self) -> &Arc<Config> {
        &self.config
    }
}

/// A file only its owner can read, in a folder only its owner can look into.
fn write_private(path: &std::path::Path, body: &str) -> Result<()> {
    use std::io::Write;
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    if let Some(dir) = path.parent() {
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    }
    let mut file = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(path)?;
    file.write_all(body.as_bytes())?;
    Ok(())
}

/// A log line without its colours, time and module.
fn plain(line: &str) -> String {
    let mut out = String::new();
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            for c in chars.by_ref() {
                if c.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    let out = out.trim();
    ["ERROR ", " WARN "].iter().find_map(|level| out.split_once(level)).map(|(_, rest)| rest.trim()).unwrap_or(out).to_string()
}

/// Find the `vuuut` binary, so a missing one fails at boot with a message
/// naming what to fix.
///
/// A path — including a relative one, which is taken from the deployment
/// directory — is used as given. A bare name is searched for on `PATH`.
fn resolve_binary(config: &Config) -> Result<PathBuf> {
    let configured = &config.paths.vuuut_binary;
    if let Some(p) = config.vuuut_binary_path() {
        return if p.exists() {
            Ok(p)
        } else {
            Err(ProError::Config(format!(
                "paths.vuuutBinary points at {}, which does not exist. Build Vuuut \
                 (cargo build --release in its checkout), or correct the path in pro.json.",
                p.display()
            )))
        };
    }
    // A bare name: search PATH, as a shell would.
    let path = std::env::var_os("PATH").unwrap_or_default();
    for dir in std::env::split_paths(&path) {
        let candidate = dir.join(configured);
        if candidate.is_file() {
            return Ok(candidate);
        }
    }
    Err(ProError::Config(format!(
        "could not find the “{configured}” binary on PATH. Build Vuuut and set \
         paths.vuuutBinary to its target/release/vuuut."
    )))
}

/// Whether anybody listens there. Only a plain no counts as one: any other
/// trouble, such as a server that has run out of connections, says nothing
/// about the site.
async fn is_open(port: u16) -> bool {
    !matches!(tokio::net::TcpStream::connect(("127.0.0.1", port)).await, Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused)
}

/// Wait until something is listening on `port`.
///
/// A TCP connect is the readiness signal, because the tenant binds its port
/// only after migrations have run and its routes are built — so a successful
/// connect means the next HTTP request will be served rather than refused.
async fn wait_for_port(port: u16, timeout: std::time::Duration) -> Result<()> {
    let addr = format!("127.0.0.1:{port}");
    let deadline = tokio::time::Instant::now() + timeout;
    let mut delay = std::time::Duration::from_millis(20);

    loop {
        match tokio::net::TcpStream::connect(&addr).await {
            Ok(_) => return Ok(()),
            Err(_) if tokio::time::Instant::now() < deadline => {
                tokio::time::sleep(delay).await;
                // Back off gently: a warm start answers in tens of
                // milliseconds, a first boot with migrations takes seconds,
                // and polling the whole time at 20ms is wasteful.
                delay = (delay * 2).min(std::time::Duration::from_millis(250));
            }
            Err(e) => {
                return Err(ProError::Unavailable(format!(
                    "tenant did not start listening on port {port} within {}s ({e})",
                    timeout.as_secs()
                )))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pro_core::TenantStatus;

    fn config() -> Arc<Config> {
        let mut c: Config = serde_json::from_value(serde_json::json!({
            "url": "http://pro.localhost:8080",
            "subdomainBase": "localhost",
            // Every platform has /bin/sh, so the supervisor's own logic can be
            // tested without building the CMS.
            "paths": { "vuuutBinary": "/bin/sh", "dataDir": "/tmp/pro-supervisor-test" },
        }))
        .unwrap();
        c.plans = pro_core::plans::default_plans();
        Arc::new(c)
    }

    fn tenant(id: &str, port: u16) -> Tenant {
        Tenant {
            id: id.into(),
            slug: id.into(),
            name: id.into(),
            account_id: "a1".into(),
            plan_slug: "starter".into(),
            status: TenantStatus::Active,
            port,
            period_start: "2026-01-01T00:00:00Z".into(),
            created_at: "2026-01-01T00:00:00Z".into(),
            updated_at: "2026-01-01T00:00:00Z".into(),
            last_request_at: None,
            suspended_at: None,
            suspended_reason: None,
            delete_after: None,
            storage_bytes: 0,
            notes: None,
            // The platform's integration key on the site. Nothing the
            // supervisor does reads it — it spawns and signals a process —
            // so the fixture leaves it unset, which is also what a site
            // created before the platform kept one looks like.
            billing_mode: pro_core::BillingMode::Subscription,
            purpose: None,
            complimentary_until: None,
            always_on: false,
            noindex: false,
            labels: String::new(),
            theme: String::new(),
            setup: "{}".into(),
            reset_at: None,
            support_until: None,
            next_wake_at: None,
            storage_warned: 0,
            staging_of: None,
            version_id: None,
            update_hour: None, plan_version: 1, extras: None, sold_as: None, slowed_at: None,
        }
    }

    /// A missing binary must be a boot failure naming what to fix, not a
    /// confusing spawn error at the first signup.
    #[test]
    fn a_missing_binary_fails_at_construction() {
        let mut c: Config = serde_json::from_value(serde_json::json!({
            "url": "http://pro.localhost:8080",
            "subdomainBase": "localhost",
            "paths": { "vuuutBinary": "/nonexistent/vuuut" },
        }))
        .unwrap();
        c.plans = pro_core::plans::default_plans();
        let Err(err) = Supervisor::new(Arc::new(c)) else {
            panic!("a missing binary must not construct a supervisor")
        };
        assert_eq!(err.status(), 500);
        assert!(err.to_string().contains("does not exist"), "got {err}");
    }

    /// A config naming `binary`, deployed in `base_dir`.
    fn with_binary(binary: &str, base_dir: &str) -> Config {
        let mut c: Config = serde_json::from_value(serde_json::json!({
            "url": "http://pro.localhost:8080",
            "subdomainBase": "localhost",
            "paths": { "vuuutBinary": binary },
        }))
        .unwrap();
        c.plans = pro_core::plans::default_plans();
        c.base_dir = PathBuf::from(base_dir);
        c
    }

    #[test]
    fn resolves_a_bare_name_on_path() {
        // `sh` is on PATH everywhere this runs.
        assert!(resolve_binary(&with_binary("sh", "/tmp")).is_ok());
        let err =
            resolve_binary(&with_binary("definitely-not-a-real-binary-xyz", "/tmp")).unwrap_err();
        assert!(err.to_string().contains("on PATH"), "got {err}");
    }

    /// The point of relative paths: a `pro.json` that names the Vuuut
    /// checkout beside it works on every machine the pair is cloned onto,
    /// which an absolute path does not. Resolution is from the deployment
    /// directory, not the process's working directory.
    #[test]
    fn resolves_a_relative_path_from_the_deployment_directory() {
        // /bin/sh reached as ../bin/sh from /bin — a path that only resolves
        // if base_dir is what it is joined to.
        let resolved = resolve_binary(&with_binary("../bin/sh", "/bin")).unwrap();
        assert!(resolved.exists(), "{} should exist", resolved.display());

        let err = resolve_binary(&with_binary("../bin/no-such-vuuut", "/bin")).unwrap_err();
        assert!(err.to_string().contains("does not exist"), "got {err}");
        // The message names the resolved path, not the relative fragment:
        // "../bin/no-such-vuuut does not exist" sends an operator looking in
        // the wrong directory.
        assert!(err.to_string().contains("/bin/../bin/no-such-vuuut"), "got {err}");
    }

    /// Spawning must refuse a tenant that was never provisioned, rather than
    /// starting a process in a directory with no config.
    #[tokio::test]
    async fn refuses_an_unprovisioned_tenant() {
        let sup = Supervisor::new(config()).unwrap();
        let err = sup.ensure_running(&tenant("never-provisioned", 29123)).await.unwrap_err();
        assert!(err.to_string().contains("never provisioned"), "got {err}");
        assert!(!sup.is_running("never-provisioned"));
    }

    /// A process that starts but never binds the port must be reaped, not
    /// left behind holding resources.
    #[tokio::test]
    async fn a_process_that_never_listens_is_cleaned_up() {
        let cfg = config();
        let dir = cfg.tenant_dir("sleeper");
        tokio::fs::create_dir_all(&dir).await.unwrap();
        // The config file only has to exist for the pre-flight check.
        tokio::fs::write(dir.join("config.production.json"), "{}").await.unwrap();

        let mut c = (*cfg).clone();
        // `sh` with no script reads stdin, which is /dev/null here, so it
        // starts and exits without ever listening.
        c.paths.vuuut_binary = "/bin/sh".into();
        c.tenants.start_timeout_secs = 1;
        let Ok(sup) = Supervisor::new(Arc::new(c)) else { panic!("/bin/sh should resolve") };

        let err = sup.ensure_running(&tenant("sleeper", 29124)).await.unwrap_err();
        assert_eq!(err.status(), 503, "a start timeout is retryable");
        assert!(!sup.is_running("sleeper"), "the failed start left nothing registered");

        let _ = tokio::fs::remove_dir_all(cfg.data_dir()).await;
    }

    /// Nothing is running on a fresh supervisor, and stopping something that
    /// is not running is not an error — callers stop defensively.
    async fn site_running(script: &str, id: &str, port: u16) -> (Arc<Config>, Supervisor, Tenant) {
        use std::os::unix::fs::PermissionsExt;
        let base = std::env::temp_dir().join(format!("pro-sup-{id}-{}", pro_core::ids::object_id()));
        let mut c = (*config()).clone();
        c.paths.data_dir = base.to_string_lossy().into_owned();
        let binary = base.join("site.sh");
        c.paths.vuuut_binary = binary.to_string_lossy().into_owned();
        c.tenants.start_timeout_secs = 20;
        let c = Arc::new(c);
        let dir = c.tenant_dir(id);
        tokio::fs::create_dir_all(&dir).await.unwrap();
        tokio::fs::write(dir.join("config.production.json"), "{}").await.unwrap();
        tokio::fs::write(&binary, format!("#!/bin/sh\n{script}\n")).await.unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
        let sup = Supervisor::new(c.clone()).unwrap_or_else(|e| panic!("{e}"));
        (c, sup, tenant(id, port))
    }

    /// A site that exits while starting is reported at once, not after the
    /// whole timeout, with every visitor waiting in the meantime.
    #[tokio::test]
    async fn a_site_that_dies_starting_is_reported_at_once() {
        let (c, sup, t) = site_running("exit 3", "dies", 29125).await;
        let began = std::time::Instant::now();
        let err = sup.ensure_running(&t).await.unwrap_err();
        assert!(err.to_string().contains("stopped while it was starting"), "got {err}");
        assert!(began.elapsed().as_secs() < 10, "waited {:?}", began.elapsed());
        assert!(!sup.is_running("dies"));
        let _ = tokio::fs::remove_dir_all(c.data_dir()).await;
    }

    /// A port held by something this platform did not start is never taken
    /// over, and never mistaken for the site.
    #[tokio::test]
    async fn another_programs_port_is_left_alone() {
        let holder = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = holder.local_addr().unwrap().port();
        let (c, sup, t) = site_running("sleep 30", "held", port).await;
        // A pid file naming a process that is not a site proves nothing.
        tokio::fs::write(sup.pid_path("held"), std::process::id().to_string()).await.unwrap();
        let err = sup.ensure_running(&t).await.unwrap_err();
        assert!(err.to_string().contains("in use by another program"), "got {err}");
        let _ = tokio::fs::remove_dir_all(c.data_dir()).await;
    }

    /// Somebody who comes while a site's files are being changed waits, and
    /// does not start it in the middle.
    #[tokio::test]
    async fn visitors_wait_while_a_site_is_held() {
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let (c, sup, t) = site_running(&format!("exec python3 -m http.server {port} --bind 127.0.0.1"), "held-site", port).await;
        let sup = Arc::new(sup);
        let hold = sup.hold(&t.id).await;
        let visitor = {
            let (sup, t) = (sup.clone(), t.clone());
            tokio::spawn(async move { sup.visit(&t).await })
        };
        tokio::time::sleep(Duration::from_millis(700)).await;
        assert!(!visitor.is_finished() && !sup.is_running(&t.id), "nobody started it");
        assert_eq!(sup.watch(u64::MAX).await.held, [t.id.clone()]);
        drop(hold);
        assert_eq!(visitor.await.unwrap().unwrap(), StartOutcome::Started);

        // Through a socket, as the edge does it.
        let socket = std::path::PathBuf::from(format!("/tmp/vs-{}.sock", &pro_core::ids::object_id()[16..]));
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        let there = sup.clone();
        tokio::spawn(async move {
            use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                let there = there.clone();
                tokio::spawn(async move {
                    let (read, mut write) = stream.into_split();
                    let mut line = String::new();
                    BufReader::new(read).read_line(&mut line).await.unwrap();
                    let back = there.answer(&serde_json::from_str(&line).unwrap()).await.unwrap();
                    write.write_all(crate::link::answer(back).as_bytes()).await.unwrap();
                });
            }
        });
        let mut far = Supervisor::at_a_distance(c.clone());
        far.agent = Some(Link::new(&socket));
        let far = Arc::new(far);
        let follower = far.clone();
        let following = tokio::spawn(async move { follower.follow().await });
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(far.is_running(&t.id), "it knows without asking");
        assert_eq!(far.visit(&t).await.unwrap(), StartOutcome::AlreadyUp);
        far.stop(&t.id).await.unwrap();
        assert!(!sup.is_running(&t.id));
        assert_eq!(far.visit(&t).await.unwrap(), StartOutcome::Started);
        sup.stop(&t.id).await.unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(!far.is_running(&t.id), "and hears of it when it stops");
        following.abort();
        let _ = std::fs::remove_file(&socket);
        let _ = tokio::fs::remove_dir_all(c.data_dir()).await;
    }

    #[tokio::test]
    async fn stopping_an_unknown_tenant_is_harmless() {
        let sup = Supervisor::new(config()).unwrap();
        assert_eq!(sup.running_count(), 0);
        assert!(sup.stop("never-started").await.is_ok());
    }

    /// Idleness is measured from the database's `last_request_at`, so a
    /// platform restart does not make every site look freshly used.
    #[test]
    fn picks_idle_candidates_oldest_first() {
        let sup = Supervisor::new(config()).unwrap();

        let mut old = tenant("old", 21001);
        old.last_request_at = Some(pro_core::days_from_now(-1));
        let mut older = tenant("older", 21002);
        older.last_request_at = Some(pro_core::days_from_now(-2));
        let mut fresh = tenant("fresh", 21003);
        fresh.last_request_at = Some(pro_core::now_iso());

        // Nothing is actually running, so nothing is a candidate — the filter
        // is on the registry, not just on the timestamps.
        assert!(sup.idle_candidates(&[old.clone(), older.clone(), fresh.clone()], 900, 180).is_empty());

        // Register them as running without spawning anything.
        let up = |t: &Tenant, since: &str| {
            sup.slot(&t.id).set(Some(Running {
                tenant_id: t.id.clone(),
                port: t.port,
                pid: 1,
                started_at: since.into(),
            }))
        };
        for t in [&old, &older, &fresh] {
            up(t, &pro_core::days_from_now(-3));
        }
        let all = [old.clone(), older, fresh];
        assert_eq!(sup.idle_candidates(&all, 900, 180), ["older", "old"]);

        // Started a moment ago, to do something: not idle yet, however long
        // ago somebody last visited.
        up(&old, &pro_core::now_iso());
        assert_eq!(sup.idle_candidates(&all, 900, 180), ["older"]);
    }

    /// A site that is slow to take a connection is busy, not broken. It is
    /// only looked at when a request to it has failed, and one that listens
    /// then is left alone too.
    #[tokio::test]
    async fn a_busy_site_is_not_started_again() {
        let sup = Supervisor::new(config()).unwrap();
        let door = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let t = tenant("busy", door.local_addr().unwrap().port() as i64 as _);
        let child = tokio::process::Command::new("sleep").arg("30").kill_on_drop(true).spawn().unwrap();
        let pid = child.id().unwrap();
        let slot = sup.slot(&t.id);
        *slot.lock.lock().await = Some(Proc::Child(child));
        slot.set(Some(Running { tenant_id: t.id.clone(), port: t.port, pid, started_at: pro_core::now_iso() }));

        assert_eq!(sup.visit(&t).await.unwrap(), StartOutcome::AlreadyUp);
        sup.doubt(&t.id);
        assert_eq!(sup.visit(&t).await.unwrap(), StartOutcome::AlreadyUp);
        assert!(!slot.doubted.load(Ordering::Relaxed), "it listens, so the doubt is gone");
        // Without anybody at the door nothing is noticed until it is doubted.
        drop(door);
        assert_eq!(sup.visit(&t).await.unwrap(), StartOutcome::AlreadyUp);
        assert_eq!(slot.snapshot().unwrap().pid, pid);
        assert!(sup.take_crashes().is_empty());
    }

    /// A zero timeout means "never hibernate", which an operator sets when
    /// they would rather spend memory than ever make a visitor wait.
    #[test]
    fn a_zero_timeout_disables_hibernation() {
        let sup = Supervisor::new(config()).unwrap();
        let mut t = tenant("ancient", 21001);
        t.last_request_at = Some(pro_core::days_from_now(-30));
        sup.slot(&t.id).set(Some(Running {
            tenant_id: t.id.clone(),
            port: t.port,
            pid: 1,
            started_at: pro_core::now_iso(),
        }));
        assert!(sup.idle_candidates(&[t], 0, 0).is_empty());
    }

    /// At the ceiling, the site visited longest ago is the first to go.
    #[test]
    fn lists_running_sites_oldest_visit_first() {
        let sup = Supervisor::new(config()).unwrap();
        let mut a = tenant("a", 21001);
        a.last_request_at = Some(pro_core::now_iso());
        let mut b = tenant("b", 21002);
        b.last_request_at = Some(pro_core::days_from_now(-3));
        let asleep = tenant("asleep", 21003);
        for t in [&a, &b] {
            sup.slot(&t.id).set(Some(Running {
                tenant_id: t.id.clone(),
                port: t.port,
                pid: 1,
                started_at: pro_core::now_iso(),
            }));
        }
        assert_eq!(sup.oldest_first(&[a, b, asleep]), ["b", "a"]);
    }
}
