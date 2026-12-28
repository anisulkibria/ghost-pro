//! Whether a site is well, and whether it was up.
//!
//! Every five minutes each running site is asked for its home page, which is
//! what the thirty days of history are made of. A sleeping site is not woken
//! for it: it is not down, it is asleep. A few times a day the rest is looked
//! at as well: its certificate, its domains, the records its emails need, its
//! theme, its speed and its backups.
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::response::Response;
use chrono::Utc;
use pro_core::{DomainKind, DomainStatus, Result, StaffRole, Tenant, TenantStatus};
use pro_db::metrics::{self, Grain, Span};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::here::{Here, Side};
use crate::reply::{self, redirect_with};
use crate::site;
use crate::state::AppState;
use crate::view::{self, attr, esc, Flash};

const EVERY: Duration = Duration::from_secs(5 * 60);
/// The longer look is taken again after this many hours.
const LOOK_HOURS: i64 = 6;
/// A home page slower than this is worth saying.
const SLOW_MS: i64 = 2_500;

/// How many times in a row each site did not answer.
#[derive(Default)]
pub struct Down(Mutex<HashMap<String, u32>>);

impl Down {
    fn count(&self, id: &str, ok: bool) {
        let mut all = self.0.lock().unwrap_or_else(|p| p.into_inner());
        if ok {
            all.remove(id);
        } else {
            *all.entry(id.to_string()).or_default() += 1;
        }
    }
    pub fn times(&self, id: &str) -> u32 {
        self.0.lock().unwrap_or_else(|p| p.into_inner()).get(id).copied().unwrap_or(0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mark {
    Good,
    Warn,
    Bad,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Item {
    pub state: Mark,
    pub title: String,
    pub detail: String,
    /// The tab where it can be put right.
    pub tab: String,
}

fn item(state: Mark, title: &str, detail: impl Into<String>, tab: &str) -> Item {
    Item { state, title: title.into(), detail: detail.into(), tab: tab.into() }
}

/// Ask a running site for its home page: the status and how long it took.
pub(crate) async fn home(state: &AppState, tenant: &Tenant) -> Option<(u16, i64)> {
    let host = crate::own::host_of(state, tenant).await.ok()?;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(20))
        .connect_timeout(Duration::from_secs(3))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .ok()?;
    let page = crate::fronts::start(state, tenant).await;
    let started = Instant::now();
    let answer = client
        .get(format!("http://127.0.0.1:{}{page}", tenant.port))
        .header("host", state.config.public_authority(&host))
        .header("x-forwarded-proto", if state.config.public_tls() { "https" } else { "http" })
        .header("user-agent", "vuuut-pro-bot (health check)")
        .send()
        .await
        .ok()?;
    Some((answer.status().as_u16(), started.elapsed().as_millis() as i64))
}

/// Ask twice before believing a site is down: it may be restarting.
pub(crate) async fn answers(state: &AppState, tenant: &Tenant) -> Option<(u16, i64)> {
    match home(state, tenant).await {
        Some(got) if got.0 < 500 => Some(got),
        first => {
            tokio::time::sleep(Duration::from_secs(5)).await;
            home(state, tenant).await.or(first)
        }
    }
}

/// For ever: the short look at every running site, the long one now and then.
pub async fn run(state: AppState) {
    loop {
        tokio::time::sleep(EVERY).await;
        if let Err(e) = round(&state).await {
            tracing::error!("could not check the sites’ health: {e}");
        }
    }
}

pub async fn round(state: &AppState) -> Result<()> {
    let tenants = pro_db::tenants::list(&state.db, Some(TenantStatus::Active), None, 100_000, 0).await?;
    let looked = pro_db::toolbox::health_checked(&state.db).await?;
    let old = (Utc::now() - chrono::Duration::hours(LOOK_HOURS)).format("%Y-%m-%dT%H:%M:%SZ").to_string();
    for t in tenants.iter().filter(|t| state.supervisor.is_running(&t.id)) {
        let got = answers(state, t).await;
        // Put to sleep in the meantime is not down.
        if got.is_none() && !state.supervisor.is_running(&t.id) {
            continue;
        }
        let ok = got.is_some_and(|(status, _)| status < 500);
        let before = state.tools.down.times(&t.id);
        state.tools.down.count(&t.id, ok);
        // Twice, so that one slow answer is not news.
        if !ok && before == 1 {
            pro_db::api::raise(&state.db, "site.down", &t.id, &serde_json::Value::Null).await;
        } else if ok && before >= 2 {
            pro_db::api::raise(&state.db, "site.up", &t.id, &serde_json::Value::Null).await;
        }
        pro_db::toolbox::count_check(&state.db, &t.id, ok).await?;
        if !t.is_staging() && looked.get(&t.id).is_none_or(|at| *at < old) {
            if let Err(e) = look(state, t, got).await {
                tracing::warn!(tenant = %t.slug, "could not look at its health: {e}");
            }
        }
    }
    Ok(())
}

/// The long look, kept for the site's page.
async fn look(state: &AppState, t: &Tenant, got: Option<(u16, i64)>) -> Result<Vec<Item>> {
    use Mark::*;
    let mut out = Vec::new();
    out.push(match got {
        Some((status, ms)) if status < 400 && ms > SLOW_MS => item(Warn, "The home page is slow", format!("It took {:.1} seconds to answer.", ms as f64 / 1000.0), "resources"),
        Some((status, ms)) if status < 400 => item(Good, "The home page answers", format!("In {ms} milliseconds."), ""),
        Some((404, _)) => item(Warn, "There is no home page", "The site answers that the page was not found. Its theme or routes may be broken.", "logs"),
        Some((status, _)) => item(Bad, "The home page fails", format!("The site answers with an error ({status}). Its log says why."), "logs"),
        None => item(Bad, "The site does not answer", "It is running but nothing came back. Its log may say why.", "logs"),
    });

    let status = site::status(state, t).await.unwrap_or_default();
    if let Some(problem) = &status.theme_problem {
        out.push(item(Bad, "The theme is broken", problem.clone(), "themes"));
    } else if !status.theme.is_empty() {
        out.push(item(Good, "The theme works", format!("The site wears {}.", status.theme), ""));
    }

    let domains = pro_db::domains::list_for_tenant(&state.db, &t.id).await?;
    let own: Vec<_> = domains.iter().filter(|d| d.kind == DomainKind::Custom).collect();
    let wrong: Vec<String> = own
        .iter()
        .filter(|d| d.status != DomainStatus::Active)
        .map(|d| format!("{}: {}", d.domain, d.last_error.as_deref().unwrap_or("its records are not there yet")))
        .collect();
    if !wrong.is_empty() {
        out.push(item(Warn, "A domain does not point here", wrong.join(". "), "domains"));
    } else if !own.is_empty() {
        out.push(item(Good, "Domains point here", own.iter().map(|d| d.domain.clone()).collect::<Vec<_>>().join(", "), ""));
    }

    if let Some((website, wrong)) = crate::fronts::health(state, t).await? {
        out.push(if wrong.is_empty() {
            item(Good, "Its folders arrive", format!("{website} passes them on."), "")
        } else {
            item(Bad, "Folders do not arrive from your website", format!("At {website}, {wrong}"), "website")
        });
    }

    if state.config.ssl.enabled {
        let now = Utc::now();
        let live: Vec<_> = domains.iter().filter(|d| d.status == DomainStatus::Active).collect();
        let without: Vec<String> = live.iter().filter(|d| !state.certs.serving(&d.domain).is_some_and(|c| c.not_after > now)).map(|d| d.domain.clone()).collect();
        let soonest = live.iter().filter_map(|d| state.certs.serving(&d.domain)).map(|c| c.not_after).min();
        out.push(if !without.is_empty() {
            item(Bad, "HTTPS does not work", format!("No valid certificate for {}.", without.join(", ")), "domains")
        } else if soonest.is_some_and(|end| end < now + chrono::Duration::days(10)) {
            item(Warn, "A certificate ends soon", "It should have been renewed by now. Look at the domain.", "domains")
        } else {
            item(Good, "HTTPS works", soonest.map(|e| format!("The first certificate to end does so on {}, and is renewed before that.", e.format("%-d %B %Y"))).unwrap_or_default(), "")
        });
    }

    out.extend(mail(state, &status.senders).await);

    let day: metrics::Site = {
        let mut sum = metrics::Site::default();
        metrics::site(&state.db, &t.id, &Span::last(Grain::Hour, chrono::Duration::hours(24))).await?.iter().for_each(|(_, s)| sum.add(s));
        sum
    };
    if day.requests >= 50 && day.answer() > 1_000 {
        out.push(item(Warn, "Pages are slow", format!("In the last day a request took {} milliseconds on average.", view::number(day.answer())), "resources"));
    }

    let every = state.live().plan_for(t).map(|p| p.backup_every()).unwrap_or(24);
    let last = pro_db::backups::last_backup_at(&state.db, &t.id).await?;
    let hours = last.as_deref().and_then(pro_core::parse_iso).map(|at| Utc::now().signed_duration_since(at).num_hours());
    let since = pro_core::parse_iso(&t.created_at).map(|at| Utc::now().signed_duration_since(at).num_hours()).unwrap_or(0);
    out.push(match hours {
        Some(h) if h <= every * 2 + 2 => item(Good, "Backups are made", format!("The last one {}.", view::when(last.as_deref())), ""),
        Some(_) => item(Warn, "The last backup is old", format!("It was made {}.", view::when(last.as_deref())), "backups"),
        None if since < every + 2 => item(Good, "Backups are made", "The first one is on its way.", ""),
        None => item(Warn, "There is no backup", "None has been made of this site.", "backups"),
    });

    if let Some(max) = state.live().plan_for(t).and_then(|p| p.max_storage_bytes).filter(|m| *m > 0) {
        let percent = t.storage_bytes.saturating_mul(100) / max;
        if percent >= 80 {
            out.push(item(if percent >= 100 { Bad } else { Warn }, "Storage is filling up", format!("{percent}% of what the plan has is used."), "resources"));
        }
    }
    pro_db::toolbox::save_health(&state.db, &t.id, &serde_json::to_value(&out)?).await?;
    Ok(out)
}

/// Whether the domains its emails come from say that they may. Without it,
/// large mail services put them with the spam or refuse them.
async fn mail(state: &AppState, senders: &[String]) -> Vec<Item> {
    let mut domains: Vec<String> = Vec::new();
    for s in senders {
        // “Name <a@b.c>” or “a@b.c”.
        let host = s.rsplit('@').next().unwrap_or("").trim_end_matches('>').trim().to_lowercase();
        let real = host.contains('.') && !host.ends_with(".localhost") && !host.ends_with(".invalid") && !host.ends_with(".test") && !host.starts_with("127.");
        if real && s.contains('@') && !domains.contains(&host) {
            domains.push(host);
        }
    }
    let platform = state.config.host();
    let mut out = Vec::new();
    for d in domains.iter().take(3) {
        let (Some(at), Some(policy)) = (pro_proxy::dns::txt(d).await, dmarc(d).await) else { continue };
        let spf = at.iter().any(|t| t.to_lowercase().starts_with("v=spf1"));
        let missing = match (spf, policy) {
            (true, true) => {
                out.push(item(Mark::Good, "Email records are there", format!("{d} has SPF and DMARC."), ""));
                continue;
            }
            (false, true) => "SPF record",
            (true, false) => "DMARC record",
            _ => "SPF and DMARC records",
        };
        let whose = if platform.ends_with(d.as_str()) { " This is the platform’s own domain." } else { "" };
        out.push(item(Mark::Warn, "Email may be taken for spam", format!("Emails come from {d}, which has no {missing}. Your email service lists what to add.{whose}"), ""));
    }
    out
}

/// DMARC of a domain, or of the one above it, which counts for it too.
async fn dmarc(domain: &str) -> Option<bool> {
    let mut name = domain.to_string();
    loop {
        if pro_proxy::dns::txt(&format!("_dmarc.{name}")).await?.iter().any(|t| t.to_lowercase().starts_with("v=dmarc1")) {
            return Some(true);
        }
        match name.split_once('.') {
            Some((_, up)) if up.contains('.') => name = up.to_string(),
            _ => return Some(false),
        }
    }
}

/// `POST …/health`: look now, starting the site if it sleeps.
pub async fn check_now(side: Side, State(state): State<AppState>, headers: HeaderMap, Path(id): Path<String>) -> Response {
    let back = side.site(&id);
    reply::or_redirect(&back, &state.chrome(&headers), async {
        let here = Here::act(&state, &headers, side, &id, StaffRole::Support).await?;
        here.is_up()?;
        let started = crate::sleep::wake(&state, &here.tenant).await;
        let got = if started.is_ok() { answers(&state, &here.tenant).await } else { None };
        let found = look(&state, &here.tenant, got).await?;
        let n = found.iter().filter(|i| i.state != Mark::Good).count();
        Ok(redirect_with(&back, match n {
            0 => Flash::ok("Everything looks fine."),
            1 => Flash::warn("One thing needs a look."),
            n => Flash::warn(format!("{n} things need a look.")),
        }))
    }.await)
}

/// The part of a site's Overview.
/// What a report says is broken, with the tab it is put right on.
pub fn faults(report: serde_json::Value) -> Vec<(String, String)> {
    let items: Vec<Item> = serde_json::from_value(report).unwrap_or_default();
    items.into_iter().filter(|i| i.state == Mark::Bad).map(|i| (i.title, i.tab)).collect()
}

pub async fn section(state: &AppState, here: &Here) -> Result<String> {
    let t = &here.tenant;
    if t.status != TenantStatus::Active {
        return Ok(String::new());
    }
    let base = here.base();
    let button = if here.can(StaffRole::Support) { view::action_button(&format!("{base}/health"), "Check now", "outlined small", None) } else { String::new() };
    let mut out = view::section("Health");
    let Some((report, at)) = pro_db::toolbox::health(&state.db, &t.id).await? else {
        out.push_str(&view::rows(&view::row("clock", "slate", "Not checked yet", "A site is checked a few times a day while it is running.", &button)));
        return Ok(out);
    };
    let items: Vec<Item> = serde_json::from_value(report).unwrap_or_default();
    let (wrong, fine): (Vec<_>, Vec<_>) = items.iter().partition(|i| i.state != Mark::Good);
    let mut rows = String::new();
    for i in &wrong {
        let link = if i.tab.is_empty() { String::new() } else { format!(r#"<a class="btn text small" href="{base}/{}">Look at it</a>"#, attr(&i.tab)) };
        rows.push_str(&view::row("warn", if i.state == Mark::Bad { "red" } else { "amber" }, &i.title, &esc(&i.detail), &link));
    }
    let checked = format!("Checked {}.", view::when(Some(&at)));
    let list = fine.iter().map(|i| i.title.clone()).collect::<Vec<_>>().join(". ");
    rows.push_str(&view::row(
        "check", "green",
        if wrong.is_empty() { "Everything looks fine" } else { "The rest looks fine" },
        &esc(&if list.is_empty() { checked } else { format!("{list}. {checked}") }),
        &button,
    ));
    out.push_str(&view::rows(&rows));
    out.push_str(&uptime(state, t).await?);
    Ok(out)
}

/// Thirty days as thirty bars.
async fn uptime(state: &AppState, t: &Tenant) -> Result<String> {
    let days = pro_db::toolbox::uptime(&state.db, &t.id, 30).await?;
    let (checks, failed) = days.values().fold((0, 0), |a, d| (a.0 + d.0, a.1 + d.1));
    if checks == 0 {
        return Ok(String::new());
    }
    let today = Utc::now().date_naive();
    let bars: String = (0..30)
        .rev()
        .map(|back| {
            let day = today - chrono::Duration::days(back);
            let label = day.format("%-d %b");
            match days.get(&day.format("%Y-%m-%d").to_string()) {
                Some((n, bad)) if *n > 0 => {
                    let class = if *bad == 0 { "ok" } else if *bad * 20 <= *n { "warn" } else { "bad" };
                    format!(r#"<span class="{class}" title="{label}: {} of {n} checks answered"></span>"#, n - bad)
                }
                _ => format!(r#"<span title="{label}: asleep or not checked"></span>"#),
            }
        })
        .collect();
    let percent = (checks - failed) as f64 * 100.0 / checks as f64;
    // Never rounded up to a hundred.
    let percent = if failed == 0 { "100".to_string() } else { format!("{:.2}", (percent * 100.0).floor() / 100.0) };
    Ok(format!(
        r#"<div class="card padded uptime"><div class="uptime-head"><b>Up {percent}% of the time</b><span class="muted">Last 30 days, checked every five minutes while it runs</span></div><div class="uptime-bars" role="img" aria-label="Up {percent}% of the time in the last 30 days">{bars}</div></div>"#
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_missed_answer_is_not_forgotten_until_the_next_good_one() {
        let d = Down::default();
        d.count("a", false);
        d.count("a", false);
        assert_eq!((d.times("a"), d.times("b")), (2, 0));
        d.count("a", true);
        assert_eq!(d.times("a"), 0);
    }
}
