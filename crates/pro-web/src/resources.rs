//! What the server and the sites use: the owner's Resources screen, and the
//! Resources tab both dashboards have on a site's page.
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::response::Response;
use chrono::Utc;
use pro_core::plans::bytes_display;
use pro_core::{Result, StaffRole, Tenant, TenantStatus};
use pro_db::metrics::{self, Server, Site, Span};
use std::collections::HashMap;
use std::path::Path as FsPath;
use std::sync::Mutex;

use crate::auth;
use crate::charts::{figures, split, Chart, Point, Range, Series, Unit};
use crate::console::{shell, Tab};
use crate::metering::Latest;
use crate::reply::{self, redirect_with};
use crate::state::AppState;
use crate::view::{self, attr, esc, Flash};

/// Kept free on purpose: a server used to the last byte is one that stops.
const HEADROOM: f64 = 0.9;

// ---------------------------------------------------------------------------
// The disk
// ---------------------------------------------------------------------------

/// What this platform keeps on the disk, apart from the sites.
#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct OnDisk {
    pub backups: i64,
    pub logs: i64,
    pub updates: i64,
    pub other: i64,
}

static ON_DISK: Mutex<Option<OnDisk>> = Mutex::new(None);

pub(crate) fn on_disk() -> Option<OnDisk> {
    ON_DISK.lock().unwrap_or_else(|p| p.into_inner()).clone()
}

/// Measure it, now and then. The folder with the update's source can hold a
/// hundred thousand files, so no page waits for this.
pub async fn measure_disk(state: &AppState) {
    let (data, backups, logs, tenants) = (state.config.data_dir(), state.config.backup_dir(), state.config.log_dir(), state.config.tenants_dir());
    let found = tokio::task::spawn_blocking(move || {
        let size = |p: &FsPath| pro_provision::storage::tenant_dir_size(p) as i64;
        let (updates, versions) = (data.join("updates"), data.join("versions"));
        let mut out = OnDisk { backups: size(&backups), logs: size(&logs), updates: size(&updates) + size(&versions), other: 0 };
        for entry in std::fs::read_dir(&data).into_iter().flatten().flatten() {
            let path = entry.path();
            if ![&backups, &logs, &tenants, &updates, &versions].contains(&&path) {
                out.other += if path.is_dir() { size(&path) } else { entry.metadata().map(|m| m.len() as i64).unwrap_or(0) };
            }
        }
        out
    })
    .await;
    if let Ok(found) = found {
        *ON_DISK.lock().unwrap_or_else(|p| p.into_inner()) = Some(found);
    }
}

/// In how many days the disk is full, going by a straight line through what
/// was used per day. `None` when it is not filling up, or not for long enough
/// to say.
pub fn days_left(days: &[(String, Server)]) -> Option<f64> {
    let points: Vec<(f64, f64)> = days
        .iter()
        .filter(|(_, s)| s.disk_total > 0)
        .filter_map(|(at, s)| Some((pro_core::parse_iso(at)?.timestamp() as f64 / 86_400.0, s.disk_used as f64)))
        .collect();
    if points.len() < 3 {
        return None;
    }
    let n = points.len() as f64;
    let (mx, my) = (points.iter().map(|p| p.0).sum::<f64>() / n, points.iter().map(|p| p.1).sum::<f64>() / n);
    let over: f64 = points.iter().map(|p| (p.0 - mx) * (p.1 - my)).sum();
    let under: f64 = points.iter().map(|p| (p.0 - mx).powi(2)).sum();
    let per_day = over / under;
    let last = &days.iter().rev().find(|(_, s)| s.disk_total > 0)?.1;
    // A megabyte a day is noise.
    (per_day > 1_048_576.0).then(|| (last.disk_total - last.disk_used).max(0) as f64 / per_day)
}

// ---------------------------------------------------------------------------
// The owner's screen
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
enum By {
    Cpu,
    Memory,
    Requests,
    Traffic,
    Errors,
    Storage,
}

impl By {
    const ALL: [By; 6] = [By::Cpu, By::Memory, By::Requests, By::Traffic, By::Errors, By::Storage];
    fn key(self) -> &'static str {
        match self {
            By::Cpu => "cpu",
            By::Memory => "memory",
            By::Requests => "requests",
            By::Traffic => "traffic",
            By::Errors => "errors",
            By::Storage => "storage",
        }
    }
    fn label(self) -> &'static str {
        match self {
            By::Cpu => "Processor",
            By::Memory => "Memory",
            By::Requests => "Requests",
            By::Traffic => "Traffic",
            By::Errors => "Errors",
            By::Storage => "Storage",
        }
    }
    fn of(self, s: &Site, t: &Tenant) -> i64 {
        match self {
            By::Cpu => s.cpu_ms,
            By::Memory => s.memory(),
            By::Requests => s.requests,
            By::Traffic => s.bytes_in + s.bytes_out,
            By::Errors => s.errors,
            By::Storage => t.storage_bytes,
        }
    }
}

pub fn processor_time(ms: i64) -> String {
    match ms {
        0 => "0".into(),
        n if n < 1_000 => format!("{n} ms"),
        n if n < 120_000 => format!("{} s", n / 1_000),
        n if n < 7_200_000 => format!("{} min", n / 60_000),
        n => format!("{:.1} h", n as f64 / 3_600_000.0),
    }
}

/// `GET /owner/resources`.
pub async fn page(State(state): State<AppState>, headers: HeaderMap, Query(query): Query<HashMap<String, String>>) -> Response {
    let chrome = state.chrome(&headers);
    reply::or_page_or_signin("/owner/signin", &chrome, async {
        let member = auth::staff(&state, &headers).await?;
        let range = Range::from_query(&query);
        let by = By::ALL.into_iter().find(|b| Some(b.key()) == query.get("by").map(String::as_str)).unwrap_or(By::Cpu);
        let body = overview(&state, range, by).await?;
        Ok(shell(&state, chrome.theme, "Resources", Tab::Resources, &member, Flash::from_query(&query).as_ref(), &body))
    }.await)
}

async fn overview(state: &AppState, range: Range, by: By) -> Result<String> {
    let span = range.span(Utc::now());
    let rows = metrics::server(&state.db, &span).await?;
    let sites = metrics::all_sites(&state.db, &span).await?;
    let (now, disk) = crate::agent::now(state).await;
    let tenants: Vec<Tenant> = pro_db::tenants::list(&state.db, None, None, 100_000, 0).await?.into_iter().filter(|t| t.status != TenantStatus::Deleted).collect();

    let mut out = view::page_head("Resources", "What this server uses, and which sites use it.", "");
    out.push_str(r#"<div class="tiles">"#);
    match &now {
        Some(n) => {
            let s = &n.server;
            out.push_str(&view::metric("Processor now", &Unit::Percent.show(s.cpu), Some(&format!("of {} core{}, load {:.2}", s.cores, if s.cores == 1 { "" } else { "s" }, s.load))));
            out.push_str(&view::meter("Memory now", s.memory_used as i64, Some(s.memory_total as i64), bytes_display));
            out.push_str(&view::meter("Disk", s.disk_used as i64, Some(s.disk_total as i64), bytes_display));
        }
        None => {
            for name in ["Processor now", "Memory now", "Disk"] {
                out.push_str(&view::metric(name, "—", Some("Known within a minute of starting")));
            }
        }
    }
    let live = state.live();
    out.push_str(&view::metric("Sites running now", &view::number(state.supervisor.running_count() as i64), Some(&format!("of {}, at most {} at once", tenants.len(), live.max_running()))));
    out.push_str("</div>");

    // ---- room -------------------------------------------------------------
    out.push_str(&view::section("Room left"));
    out.push_str(&view::rows(&room(state, &tenants, now.as_ref(), disk.as_ref()).await?));

    // ---- over time --------------------------------------------------------
    out.push_str(&view::section("Over time"));
    out.push_str(&range.bar("/owner/resources", &format!("&by={}", by.key())));
    let points = range.points(&span, &rows, Server::add);
    let traffic = range.points(&span, &sites, Site::add);
    let total = |f: fn(&Site) -> i64| traffic.iter().map(|p| f(&p.sum)).sum::<i64>();
    let level = |f: &dyn Fn(&Server) -> f64| points.iter().map(|p| p.any.then(|| f(&p.sum))).collect::<Vec<_>>();
    let mean = |v: &[Option<f64>]| {
        let known: Vec<f64> = v.iter().flatten().copied().collect();
        known.iter().sum::<f64>() / known.len().max(1) as f64
    };
    let cpu = level(&|s| s.cpu());
    let memory = level(&|s| s.memory() as f64);
    let disk = level(&|s| s.disk_used as f64);
    let whole = |f: fn(&Server) -> i64| points.iter().rev().find(|p| p.any).map(|p| f(&p.sum)).unwrap_or(0) as f64;
    let peak = points.iter().map(|p| p.sum.cpu_peak).max().unwrap_or(0) as f64 / 100.0;
    let line = |title: &'static str, unit, total: String, values: Vec<Option<f64>>, limit| {
        Chart { title, total, unit, columns: false, series: vec![Series { name: title, values }], limit }.draw(range, &points)
    };
    out.push_str(r#"<div class="charts">"#);
    out.push_str(&line("Processor", Unit::Percent, format!("average {}, highest {}", Unit::Percent.show(mean(&cpu)), Unit::Percent.show(peak)), cpu, None));
    out.push_str(&line("Memory", Unit::Bytes, format!("average {}", Unit::Bytes.show(mean(&memory))), memory,
        Some((whole(|s| s.memory_total), format!("{} in all", Unit::Bytes.show(whole(|s| s.memory_total))))).filter(|l| l.0 > 0.0)));
    let per_point = |f: fn(&Server) -> i64| points.iter().map(|p| p.any.then(|| f(&p.sum) as f64)).collect::<Vec<_>>();
    let net = (points.iter().map(|p| p.sum.net_in).sum::<i64>(), points.iter().map(|p| p.sum.net_out).sum::<i64>());
    out.push_str(&Chart {
        title: "Network",
        total: format!("{} in, {} out", bytes_display(net.0), bytes_display(net.1)),
        unit: Unit::Bytes,
        columns: false,
        series: vec![Series { name: "Sent", values: per_point(|s| s.net_out) }, Series { name: "Received", values: per_point(|s| s.net_in) }],
        limit: None,
    }.draw(range, &points));
    out.push_str(&line("Disk used", Unit::Bytes, bytes_display(whole(|s| s.disk_used) as i64), disk,
        Some((whole(|s| s.disk_total), format!("{} in all", Unit::Bytes.show(whole(|s| s.disk_total))))).filter(|l| l.0 > 0.0)));
    out.push_str(&columns("Requests to all sites", Unit::Count, range, &traffic, |s| s.requests, &view::number(total(|s| s.requests))));
    out.push_str(&columns("Failed requests", Unit::Count, range, &traffic, |s| s.errors, &view::number(total(|s| s.errors))));
    out.push_str("</div>");
    out.push_str(&figures(range, &points, &[
        ("Processor", &|p| Unit::Percent.show(p.sum.cpu())),
        ("Highest", &|p| Unit::Percent.show(p.sum.cpu_peak as f64 / 100.0)),
        ("Load", &|p| format!("{:.2}", p.sum.load())),
        ("Memory", &|p| bytes_display(p.sum.memory())),
        ("Disk used", &|p| bytes_display(p.sum.disk_used)),
        ("Received", &|p| bytes_display(p.sum.net_in)),
        ("Sent", &|p| bytes_display(p.sum.net_out)),
        ("Sites running", &|p| format!("{:.1}", p.sum.running())),
    ]));

    // ---- the busiest ------------------------------------------------------
    out.push_str(&view::section(&format!("Busiest sites, {}", range.label().to_lowercase())));
    out.push_str(&busiest(state, &tenants, range, &span, by).await?);
    out.push_str(&crate::alerts::recent_list(state, &tenants).await?);
    Ok(out)
}

/// Amounts per point, as columns.
fn columns(title: &str, unit: Unit, range: Range, points: &[Point<Site>], f: fn(&Site) -> i64, total: &str) -> String {
    let values = points.iter().map(|p| Some(f(&p.sum) as f64)).collect();
    Chart { title, total: total.into(), unit, columns: true, series: vec![Series { name: "", values }], limit: None }.draw(range, points)
}

async fn busiest(state: &AppState, tenants: &[Tenant], range: Range, span: &Span, by: By) -> Result<String> {
    let used = metrics::by_site(&state.db, span).await?;
    let none = Site::default();
    let mut list: Vec<(&Tenant, &Site)> = tenants.iter().map(|t| (t, used.get(&t.id).unwrap_or(&none))).collect();
    list.retain(|(t, s)| by.of(s, t) > 0);
    list.sort_by_key(|(t, s)| std::cmp::Reverse(by.of(s, t)));
    // An average is not a share of anything.
    let all = if by == By::Memory { 0 } else { list.iter().map(|(t, s)| by.of(s, t)).sum::<i64>() };
    let mut rows = String::new();
    for (t, s) in list.iter().take(20) {
        let cell = |b: By| {
            let n = b.of(s, t);
            let shown = match b {
                By::Cpu => processor_time(n),
                By::Memory | By::Traffic | By::Storage => bytes_display(n),
                By::Requests | By::Errors => view::number(n),
            };
            let share = if b == by && all > 0 { format!(r#"<span class="sub">{} of all sites</span>"#, Unit::Percent.show(n as f64 * 100.0 / all as f64)) } else { String::new() };
            format!(r#"<td class="num">{}{share}</td>"#, esc(&shown))
        };
        rows.push_str(&format!(
            r#"<tr><td><a class="lead" href="/owner/sites/{id}/resources?range={range}">{name}</a><span class="sub">{whose}</span></td>{cells}</tr>"#,
            id = attr(&t.id),
            range = range.key(),
            name = esc(&t.name),
            whose = if t.is_own() { "Yours" } else { "A customer’s" },
            cells = By::ALL.map(cell).concat(),
        ));
    }
    let bar = view::seg_bar(&By::ALL.map(|b| (format!("/owner/resources?range={}&by={}", range.key(), b.key()), b.label().to_string(), None, b == by)));
    Ok(if rows.is_empty() {
        format!("{bar}{}", view::empty("Nothing to show", "No site used any of this in the time you chose.", None))
    } else {
        format!("{bar}{}", view::table(&["Site", "num:Processor", "num:Memory", "num:Requests", "num:Traffic", "num:Errors", "num:Storage"], &rows))
    })
}

async fn room(state: &AppState, tenants: &[Tenant], now: Option<&Latest>, disk: Option<&OnDisk>) -> Result<String> {
    let mut rows = String::new();
    let Some(now) = now else {
        return Ok(view::row("clock", "slate", "Being measured", "Known within a minute of starting.", ""));
    };
    let s = &now.server;
    let month = metrics::server(&state.db, &Range::Month.span(Utc::now())).await?;
    let week = metrics::by_site(&state.db, &Range::Week.span(Utc::now())).await?;

    // ---- the disk ---------------------------------------------------------
    let content: i64 = tenants.iter().map(|t| t.storage_bytes).sum();
    let free = (s.disk_total - s.disk_used.min(s.disk_total)) as i64;
    let until = match days_left(&month) {
        Some(d) if d < 1.0 => "Full within a day at the current rate.".to_string(),
        Some(d) if d > 730.0 => "At the current rate it is full in more than two years.".into(),
        Some(d) => format!("At the current rate it is full in about {} day{}.", d.round() as i64, if d.round() as i64 == 1 { "" } else { "s" }),
        None if month.len() < 3 => "When it will be full is known after three days of measuring.".into(),
        None => "It is not filling up.".into(),
    };
    rows.push_str(&view::row("archive", if s.disk_used as f64 > s.disk_total as f64 * 0.85 { "red" } else { "teal" }, &format!("{} of disk space free", bytes_display(free)), &esc(&until), ""));
    if let Some(d) = disk {
        let ours = content + d.backups + d.logs + d.updates + d.other;
        rows.push_str(&format!(r#"<div class="row"><div class="body" style="flex:1">{}</div></div>"#, split(
            &[("Sites", content), ("Backups", d.backups), ("Site logs", d.logs), ("Builds of Vuuut", d.updates), ("This platform", d.other), ("", 0),
              ("Everything else on the server", (s.disk_used as i64 - ours).max(0))],
            Some(("Free", free)),
        )));
    }

    // ---- how many more ----------------------------------------------------
    let up: i64 = week.values().map(|w| w.up_secs).sum();
    let each_memory = week.values().map(|w| w.memory_secs).sum::<i64>() / up.max(1);
    let spare_memory = s.memory_total as f64 * HEADROOM - s.memory_used as f64;
    if up > 0 && each_memory > 0 {
        let more = (spare_memory / each_memory as f64).floor().max(0.0) as i64;
        rows.push_str(&view::row("sites", if more == 0 { "red" } else { "green" }, &if more == 0 { "No memory for another running site".to_string() } else { format!("Memory for about {} more running site{}", view::number(more), if more == 1 { "" } else { "s" }) },
            &esc(&format!("A running site takes {} on average here. A tenth of the memory is kept free.", bytes_display(each_memory))), ""));
        let running = month.iter().rev().take(7).map(|(_, m)| m.running()).sum::<f64>() / month.len().clamp(1, 7) as f64;
        let awake = running / tenants.len().max(1) as f64;
        let kept = disk.map_or(0, |d| d.backups);
        let each_disk = (content + kept) as f64 / tenants.len().max(1) as f64;
        if awake > 0.0 && each_disk > 0.0 {
            let by_disk = (s.disk_total as f64 * HEADROOM - s.disk_used as f64).max(0.0) / each_disk;
            let by_memory = more as f64 / awake;
            let sites = by_disk.min(by_memory).floor() as i64;
            rows.push_str(&view::row("add", "blue", &if sites == 0 { "No room for another site like these".to_string() } else { format!("Room for about {} more site{} like these", view::number(sites), if sites == 1 { "" } else { "s" }) },
                &esc(&format!("{} runs out first. On average {} of your {} sites {} running.", if by_disk < by_memory { "The disk" } else { "Memory" }, if running < 10.0 { format!("{running:.1}").trim_end_matches(".0").to_string() } else { format!("{running:.0}") }, tenants.len(), if (running - 1.0).abs() < 0.05 { "is" } else { "are" })), ""));
        }
    }
    rows.push_str(&view::row("settings", "slate", &format!("This platform itself uses {}", bytes_display(s.own_memory as i64)), "Memory for the panel and for passing visitors on to the sites.", ""));
    Ok(rows)
}

// ---------------------------------------------------------------------------
// One site's tab, in both dashboards
// ---------------------------------------------------------------------------

/// `base` is the site's page in the dashboard it is shown in.
pub async fn site_part(state: &AppState, t: &Tenant, query: &HashMap<String, String>, base: &str, may_measure: bool) -> Result<String> {
    let range = Range::from_query(query);
    let span = range.span(Utc::now());
    let rows = metrics::site(&state.db, &t.id, &span).await?;
    let points = range.points(&span, &rows, Site::add);
    let mut all = Site::default();
    rows.iter().for_each(|(_, s)| all.add(s));

    let mut out = range.bar(&format!("{base}/resources"), "");
    if rows.is_empty() {
        out.push_str(&view::empty("Nothing measured in this time", "Figures appear a minute after the site’s next visit.", None));
    } else {
        // Shown only where it is held to them.
        let kept_apart = state.config.tenants.isolation == pro_core::config::Isolation::Systemd;
        let share = state.live().plan_for(t).filter(|_| kept_apart).map(|p| p.share()).unwrap_or_default();
        out.push_str(&site_charts(range, &points, &all, share));
    }

    // ---- storage ----------------------------------------------------------
    out.push_str(&view::section("Storage"));
    let measure = if may_measure && t.status != TenantStatus::Deleted {
        view::action_button(&format!("{base}/measure"), "Measure now", "outlined small", None)
    } else {
        String::new()
    };
    match pro_db::storage::get(&state.db, &t.id).await? {
        None => out.push_str(&view::rows(&view::row("clock", "slate", "Not measured yet", "Storage is measured once a day.", &measure))),
        Some(p) => {
            let max = state.live().plan_for(t).and_then(|p| p.max_storage_bytes);
            let mut card = view::row("archive", "teal", &match max {
                Some(max) => format!("{} of {} used", bytes_display(p.total()), bytes_display(max)),
                None => format!("{} used", bytes_display(p.total())),
            }, &esc(&format!("Measured {}.", view::when(Some(&p.measured_at)))), &measure);
            card.push_str(&format!(r#"<div class="row"><div class="body" style="flex:1">{}</div></div>"#, split(
                &[("Images", p.images), ("Media", p.media), ("Files", p.files), ("Themes", p.themes), ("Database", p.database), ("The site’s own backups", p.backups), ("Other", p.other)],
                max.map(|m| ("Left in the plan", (m - p.total()).max(0))),
            )));
            out.push_str(&view::rows(&card));
            if !p.largest.is_empty() {
                let rows: String = p.largest.iter().map(|f| format!(r#"<tr><td class="mono wrap">{}</td><td class="num">{}</td></tr>"#, esc(&f.path), esc(&bytes_display(f.bytes)))).collect();
                out.push_str(&view::section("Largest files"));
                out.push_str(&view::table(&["File", "num:Size"], &rows));
            }
        }
    }
    Ok(out)
}

fn site_charts(range: Range, points: &[Point<Site>], all: &Site, share: pro_supervisor::Share) -> String {
    let up_to = |title: &'static str, unit, total: String, values: Vec<Option<f64>>, limit: Option<(f64, String)>| {
        Chart { title, total, unit, columns: false, series: vec![Series { name: title, values }], limit }.draw(range, points)
    };
    let one = |title: &'static str, unit, total: String, values: Vec<Option<f64>>| up_to(title, unit, total, values, None);
    let most = |n: f64, unit: Unit| (n, format!("The plan’s limit, {}", unit.show(n)));
    // Where the site slept there is nothing to say about memory or speed.
    let when = |has: fn(&Site) -> bool, f: &dyn Fn(&Point<Site>) -> f64| points.iter().map(|p| has(&p.sum).then(|| f(p))).collect::<Vec<_>>();
    let answered = |s: &Site| s.requests > s.errors;
    let mut out = String::from(r#"<div class="tiles">"#);
    out.push_str(&view::metric("Page views", &view::number(all.pages), Some("by people, admin not counted")));
    out.push_str(&view::metric("Requests", &view::number(all.requests), Some("pages, images and everything else")));
    out.push_str(&view::metric("Traffic", &bytes_display(all.bytes_in + all.bytes_out), Some(&format!("{} sent, {} received", bytes_display(all.bytes_out), bytes_display(all.bytes_in)))));
    out.push_str(&view::metric("Errors", &view::number(all.errors), Some(&if all.crashes > 0 {
        format!("the site stopped by itself {} time{}", all.crashes, if all.crashes == 1 { "" } else { "s" })
    } else { "answers where the site failed".into() })));
    out.push_str(r#"</div><div class="charts">"#);
    out.push_str(&columns("Page views", Unit::Count, range, points, |s| s.pages, &view::number(all.pages)));
    out.push_str(&columns("Requests", Unit::Count, range, points, |s| s.requests, &format!("{}, {} refused", view::number(all.requests), view::number(all.refused))));
    out.push_str(&one("Time to answer", Unit::Millis, format!("average {}, slowest {}", Unit::Millis.show(all.answer() as f64), Unit::Millis.show(all.slowest_ms as f64)),
        when(answered, &|p| p.sum.answer() as f64)));
    out.push_str(&columns("Sent to visitors", Unit::Bytes, range, points, |s| s.bytes_out, &bytes_display(all.bytes_out)));
    out.push_str(&up_to("Processor", Unit::Percent, format!("{} of processor time", processor_time(all.cpu_ms)),
        points.iter().map(|p| Some(p.sum.cpu_ms as f64 / (p.secs as f64 * 10.0))).collect(), share.1.map(|n| most(n as f64, Unit::Percent))));
    out.push_str(&up_to("Memory while running", Unit::Bytes, format!("average {}, highest {}", bytes_display(all.memory()), bytes_display(all.memory_peak)),
        when(|s| s.up_secs > 0, &|p| p.sum.memory() as f64), share.0.map(|mb| most((mb << 20) as f64, Unit::Bytes))));
    out.push_str(&columns("Errors", Unit::Count, range, points, |s| s.errors, &view::number(all.errors)));
    let wait = if all.wakes > 0 { format!("{}, {} each", all.wakes, Unit::Millis.show(all.wake_ms as f64 / all.wakes as f64)) } else { "0".into() };
    out.push_str(&columns("Starts a visitor waited for", Unit::Count, range, points, |s| s.wakes, &wait));
    out.push_str("</div>");
    out.push_str(r#"<p class="hint">Processor is a percentage of one core. Times are in UTC. The memory and speed lines have gaps while the site was asleep.</p>"#);
    out.push_str(&figures(range, points, &[
        ("Page views", &|p| view::number(p.sum.pages)),
        ("Requests", &|p| view::number(p.sum.requests)),
        ("Refused", &|p| view::number(p.sum.refused)),
        ("Errors", &|p| view::number(p.sum.errors)),
        ("Answer", &|p| Unit::Millis.show(p.sum.answer() as f64)),
        ("Sent", &|p| bytes_display(p.sum.bytes_out)),
        ("Received", &|p| bytes_display(p.sum.bytes_in)),
        ("Processor", &|p| processor_time(p.sum.cpu_ms)),
        ("Memory", &|p| bytes_display(p.sum.memory())),
        ("Open files", &|p| view::number(p.sum.files_peak)),
        ("Starts", &|p| view::number(p.sum.wakes)),
        ("Awake", &|p| format!("{:.0}%", p.sum.up_secs as f64 * 100.0 / p.secs as f64)),
    ]));
    out
}

/// Measure a site now, and ask it about itself if it is running.
async fn measure_now(state: &AppState, t: &Tenant) -> Result<()> {
    if state.supervisor.is_running(&t.id) {
        if let Ok(status) = crate::site::status(state, t).await {
            return crate::site::remember(state, t, &status).await;
        }
    }
    crate::site::measure(state, t).await.map(|_| ())
}

pub async fn owner_measure(State(state): State<AppState>, headers: HeaderMap, Path(id): Path<String>) -> Response {
    let chrome = state.chrome(&headers);
    let back = format!("/owner/sites/{id}/resources");
    reply::or_redirect(&back, &chrome, async {
        auth::require_same_origin(&headers, &state.config.host())?;
        auth::staff_with(&state, &headers, StaffRole::Support).await?;
        measure_now(&state, &pro_db::tenants::get(&state.db, &id).await?).await?;
        Ok(redirect_with(&back, Flash::ok("Measured.")))
    }.await)
}

pub async fn customer_measure(State(state): State<AppState>, headers: HeaderMap, Path(id): Path<String>) -> Response {
    let chrome = state.chrome(&headers);
    let back = format!("/dashboard/sites/{id}/resources");
    reply::or_redirect(&back, &chrome, async {
        auth::require_same_origin(&headers, &state.config.host())?;
        let account = auth::account(&state, &headers, pro_core::Need::Work).await?;
        let t = auth::owned_tenant(&state, &account, &id).await?;
        // Walking a large library is work, and this button is for anybody.
        let recent = pro_db::storage::get(&state.db, &t.id).await?.and_then(|p| pro_core::parse_iso(&p.measured_at)).is_some_and(|at| Utc::now() - at < chrono::Duration::minutes(1));
        if !recent {
            measure_now(&state, &t).await?;
        }
        Ok(redirect_with(&back, Flash::ok("Measured.")))
    }.await)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn days(used: &[i64]) -> Vec<(String, Server)> {
        used.iter()
            .enumerate()
            .map(|(i, u)| (format!("2026-12-{:02}T00:00:00Z", i + 1), Server { disk_used: u * (1 << 30), disk_total: 100 * (1 << 30), ..Default::default() }))
            .collect()
    }

    #[test]
    fn the_disk_is_full_when_the_line_says_so() {
        assert_eq!(days_left(&days(&[10, 20])), None, "two days say nothing");
        let left = days_left(&days(&[10, 20, 30, 40])).unwrap();
        assert!((left - 6.0).abs() < 0.01, "{left}");
        assert_eq!(days_left(&days(&[40, 40, 40])), None);
        assert_eq!(days_left(&days(&[40, 30, 20])), None);
    }
}
