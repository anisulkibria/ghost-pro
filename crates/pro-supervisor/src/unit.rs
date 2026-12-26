//! A site as a systemd service with a user of its own.
//!
//! The service belongs to systemd and not to this program, so the sites go on
//! when the platform restarts, and the kernel holds each to its share: past
//! its memory it is the site that is stopped and not its neighbours, and the
//! processor is divided by weight when there is not enough of it.
//!
//! Its user can read and write its own folder and nothing else of anybody's.
use pro_core::{ProError, Result, Tenant};
use std::collections::HashMap;
use std::path::Path;
use tokio::process::Command;

/// What a site may take: memory in MB, processor in percent of one core.
pub type Share = (Option<i64>, Option<i64>);

/// Processes and threads one site may have. A site has a few dozen.
const TASKS: u32 = 512;

pub fn name(tenant_id: &str) -> String {
    format!("vuuut-site-{tenant_id}.service")
}

pub fn user(port: u16) -> String {
    format!("vsite{port}")
}

async fn run(program: &str, args: &[&str]) -> Result<String> {
    let out = Command::new(program)
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
        .await
        .map_err(|e| ProError::Config(format!("{program} is needed to keep sites apart: {e}")))?;
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
    }
    Err(ProError::Internal(format!("{program} {}: {}", args.first().unwrap_or(&""), String::from_utf8_lossy(&out.stderr).trim())))
}

/// Make the site's user if there is none. Systemd wants one that exists.
pub async fn make_user(port: u16, uid: u32) -> Result<()> {
    if run("getent", &["passwd", &uid.to_string()]).await.is_ok() {
        return Ok(());
    }
    // One at a time: they all write the same file.
    static TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _turn = TURN.lock().await;
    let (name, id) = (user(port), uid.to_string());
    if run("getent", &["group", &id]).await.is_err() {
        run("groupadd", &["--gid", &id, &name]).await?;
    }
    run("useradd", &["--uid", &id, "--gid", &id, "--no-create-home", "--home-dir", "/nonexistent", "--shell", "/usr/sbin/nologin", "--no-log-init", &name]).await?;
    Ok(())
}

pub async fn remove_user(port: u16) {
    let _ = run("userdel", &[&user(port)]).await;
}

fn share_properties(share: Share) -> Vec<String> {
    let mut out = Vec::new();
    match share.0 {
        Some(mb) => {
            // Slowed down a little before it is stopped.
            out.push(format!("MemoryHigh={}M", mb * 9 / 10));
            out.push(format!("MemoryMax={mb}M"));
        }
        None => out.extend(["MemoryHigh=infinity".to_string(), "MemoryMax=infinity".into()]),
    }
    out.push(match share.1 {
        Some(percent) => format!("CPUQuota={percent}%"),
        None => "CPUQuota=".into(),
    });
    out
}

/// Who a site is and what it may see.
pub struct Place<'a> {
    pub tenant: &'a Tenant,
    pub binary: &'a Path,
    pub dir: &'a Path,
    /// The number of its user.
    pub uid: u32,
    /// The platform's own folders. The site sees them empty, but for its own
    /// folder and the build it runs.
    pub hidden: Vec<&'a Path>,
}

impl Place<'_> {
    fn properties(&self) -> Vec<String> {
        let mut out = vec![
            // By number: a name could be another account’s.
            format!("User={}", self.uid),
            format!("Group={}", self.uid),
            format!("WorkingDirectory={}", self.dir.display()),
            "UMask=0077".into(),
            // It may write to its own folder and to nothing else.
            "ProtectSystem=strict".into(),
        ];
        out.extend(self.hidden.iter().map(|d| format!("TemporaryFileSystem={}:ro", d.display())));
        out.push(format!("BindPaths={}", self.dir.display()));
        if let Some(build) = self.binary.parent() {
            out.push(format!("BindReadOnlyPaths={}", build.display()));
        }
        out.extend(
            [
                "ProtectHome=read-only",
                "PrivateTmp=yes",
                "PrivateDevices=yes",
                "NoNewPrivileges=yes",
                "CapabilityBoundingSet=",
                "ProtectKernelTunables=yes",
                "ProtectKernelModules=yes",
                "ProtectControlGroups=yes",
                "ProtectProc=invisible",
                "RestrictNamespaces=yes",
                "RestrictSUIDSGID=yes",
                "LockPersonality=yes",
                "RestrictAddressFamilies=AF_INET AF_INET6 AF_UNIX",
                "LimitNOFILE=65536",
            ]
            .map(String::from),
        );
        out.push(format!("TasksMax={TASKS}"));
        out
    }
}

/// Run one of the CMS's own commands as the site, and wait for it.
pub async fn command(place: &Place<'_>, env: &str, args: &[&str], limit: std::time::Duration) -> Result<std::process::Output> {
    let mut all: Vec<String> = vec![
        "--quiet".into(),
        "--wait".into(),
        "--pipe".into(),
        "--collect".into(),
        format!("--unit=vuuut-task-{}", pro_core::ids::object_id()),
        "--slice=vuuut-sites.slice".into(),
        format!("--setenv=VUUUT_ENV={env}"),
        format!("--property=RuntimeMaxSec={}", limit.as_secs()),
    ];
    all.extend(place.properties().into_iter().map(|p| format!("--property={p}")));
    all.push("--".into());
    all.push(place.binary.display().to_string());
    all.extend(args.iter().map(|a| a.to_string()));
    Command::new("systemd-run")
        .args(&all)
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|e| ProError::Config(format!("systemd-run is needed to keep sites apart: {e}")))
}

/// Run a program nobody has vouched for: no user, no files, no network.
pub fn as_nobody(binary: &Path, data: &Path) -> Command {
    let mut run = Command::new("systemd-run");
    run.args(["--quiet", "--wait", "--pipe", "--collect"]);
    let folder = binary.parent().unwrap_or(binary).display().to_string();
    for p in [
        "DynamicUser=yes".to_string(),
        "PrivateNetwork=yes".into(),
        "ProtectSystem=strict".into(),
        "ProtectHome=yes".into(),
        "RuntimeMaxSec=30".into(),
        "MemoryMax=512M".into(),
        format!("TemporaryFileSystem={}:ro", data.display()),
        format!("BindReadOnlyPaths={folder}"),
    ] {
        run.arg(format!("--property={p}"));
    }
    run.arg("--").arg(binary);
    run
}

pub struct Start<'a> {
    pub place: Place<'a>,
    pub log: &'a Path,
    /// Holds what must not be in the service's description, which anybody on
    /// the server may read.
    pub env_file: &'a Path,
    pub env: Vec<(String, String)>,
    pub share: Share,
}

/// Everything systemd is told, in one place, so that a test can read it.
fn arguments(s: &Start<'_>) -> Vec<String> {
    let mut properties = vec![
        "Type=exec".to_string(),
        format!("EnvironmentFile={}", s.env_file.display()),
        format!("StandardOutput=append:{}", s.log.display()),
        format!("StandardError=append:{}", s.log.display()),
        "KillSignal=SIGTERM".into(),
        "TimeoutStopSec=15".into(),
        "Restart=no".into(),
    ];
    properties.extend(s.place.properties());
    properties.extend(share_properties(s.share));
    let mut args: Vec<String> = vec![
        "--quiet".into(),
        format!("--unit={}", name(&s.place.tenant.id)),
        format!("--description=Vuuut site {}", s.place.tenant.slug),
        "--slice=vuuut-sites.slice".into(),
    ];
    args.extend(properties.into_iter().map(|p| format!("--property={p}")));
    args.extend(s.env.iter().map(|(k, v)| format!("--setenv={k}={v}")));
    args.push("--".into());
    args.push(s.place.binary.display().to_string());
    args
}

/// Start it, and answer with its process.
pub async fn start(s: Start<'_>) -> Result<u32> {
    let tenant = s.place.tenant;
    let unit = name(&tenant.id);
    // The name of one that failed stays taken until it is cleared.
    let _ = run("systemctl", &["reset-failed", &unit]).await;
    let args = arguments(&s);
    run("systemd-run", &args.iter().map(String::as_str).collect::<Vec<_>>()).await?;
    let found = describe(&unit).await?;
    found.get("MainPID").and_then(|p| p.parse().ok()).filter(|p| *p > 0).ok_or_else(|| {
        ProError::Unavailable(format!("{} stopped while it was starting; its log says why", tenant.slug))
    })
}

async fn describe(unit: &str) -> Result<HashMap<String, String>> {
    let text = run("systemctl", &["show", unit, "--property=Id,ActiveState,MainPID,Result,ExecMainStatus"]).await?;
    Ok(text.lines().filter_map(|l| l.split_once('=')).map(|(k, v)| (k.to_string(), v.to_string())).collect())
}

/// The process of a site that is up already, from before this program started.
pub async fn running(tenant_id: &str) -> Option<u32> {
    let d = describe(&name(tenant_id)).await.ok()?;
    (d.get("ActiveState")? == "active").then(|| d.get("MainPID")?.parse().ok()).flatten().filter(|p| *p > 0)
}

/// How a site ended: in words, and whether it was the kernel that stopped it
/// for using more memory than it may.
pub async fn ending(tenant_id: &str) -> (String, bool) {
    let d = describe(&name(tenant_id)).await.unwrap_or_default();
    match (d.get("Result").map(String::as_str), d.get("ExecMainStatus")) {
        (Some("oom-kill"), _) => ("out of memory".into(), true),
        (_, Some(status)) => (format!("status {status}"), false),
        _ => ("no reason known".into(), false),
    }
}

pub async fn stop(tenant_id: &str) -> Result<()> {
    let unit = name(tenant_id);
    run("systemctl", &["stop", &unit]).await.map(|_| ())
}

/// Change what a running site may take, without restarting it.
pub async fn set_share(tenant_id: &str, share: Share) -> Result<()> {
    let unit = name(tenant_id);
    let properties = share_properties(share);
    let mut args = vec!["set-property", "--runtime", &unit];
    args.extend(properties.iter().map(String::as_str));
    run("systemctl", &args).await.map(|_| ())
}

/// Whether a site's process is there. Numbers are used again, so it has to be
/// in the site's own group of processes too.
pub fn is_alive(tenant_id: &str, pid: u32) -> bool {
    let read = |what: &str| std::fs::read_to_string(format!("/proc/{pid}/{what}")).unwrap_or_default();
    // “Z” has ended, and is only waiting to be cleared away.
    let ended = read("status").lines().any(|l| l.starts_with("State:") && l.contains(['Z', 'X']));
    !ended && read("cgroup").contains(&name(tenant_id))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_site_is_told_its_place_and_its_secret_is_not_on_show() {
        let t: Tenant = serde_json::from_value(serde_json::json!({
            "id": "t1", "slug": "ada", "name": "Ada", "account_id": "a", "plan_slug": "starter", "status": "active", "port": 21007,
            "period_start": "", "created_at": "", "updated_at": "", "storage_bytes": 0, "billing_mode": "subscription",
            "always_on": false, "noindex": false, "labels": "", "theme": "", "setup": "{}", "storage_warned": 0
        }))
        .unwrap();
        let args = arguments(&Start {
            place: Place { tenant: &t, binary: Path::new("/v/vuuut"), dir: Path::new("/d/tenants/t1"), uid: 221_007, hidden: vec![Path::new("/d")] },
            log: Path::new("/d/logs/ada.log"),
            env_file: Path::new("/d/run/env/t1"),
            env: vec![("VUUUT_SERVER__PORT".into(), "21007".into())],
            share: (Some(1000), Some(150)),
        });
        for wanted in ["--property=User=221007", "--property=BindPaths=/d/tenants/t1", "--property=TemporaryFileSystem=/d:ro", "--property=BindReadOnlyPaths=/v", "--property=MemoryMax=1000M", "--property=MemoryHigh=900M", "--property=CPUQuota=150%", "--property=EnvironmentFile=/d/run/env/t1"] {
            assert!(args.iter().any(|a| a == wanted), "{wanted} is missing from {args:?}");
        }
        assert_eq!(args[args.len() - 2..], ["--", "/v/vuuut"]);
        assert!(!args.iter().any(|a| a.to_uppercase().contains("SECRET")));
        assert!(share_properties((None, None)).contains(&"MemoryMax=infinity".to_string()));
    }
}
