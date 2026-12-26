//! Noticing trouble before a customer does.
//!
//! Every five minutes the measurements are held against a few limits, and
//! what is wrong is kept as an open alert until it is over. The owner sees
//! open alerts on the overview, and gets one email per new batch.
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::response::Response;
use chrono::{Duration, Utc};
use pro_core::plans::bytes_display;
use pro_core::{Result, StaffRole, Tenant, TenantStatus};
use pro_db::alerts::{self, Alert, Trouble};
use pro_db::metrics::{self, Grain, Server, Site, Span};
use std::collections::HashMap;

use crate::auth;
use crate::reply::{self, redirect_with};
use crate::state::AppState;
use crate::view::{self, attr, esc, BannerKind, Flash};

/// An alert that is open is only over once the figure is this much better, or
/// a disk at the limit would open and close it all day.
const SLACK: f64 = 3.0;
/// The same trouble is not emailed again within this many hours.
const QUIET_HOURS: i64 = 12;

/// Whether errors are out of the ordinary: enough of them to matter, a real
/// share of what was asked, and well above how this site usually does.
fn unusual_errors(now: &Site, before: &Site) -> bool {
    let share = |s: &Site| s.errors as f64 / s.requests.max(1) as f64;
    now.errors >= 20 && share(now) >= 0.05 && share(now) > share(before) * 3.0
}

/// What is wrong right now.
pub async fn trouble(state: &AppState) -> Result<Vec<Trouble>> {
    let live = state.live();
    let open = alerts::open(&state.db).await?;
    let limit = |kind: &str, at: i64| at as f64 - if open.iter().any(|a| a.kind == kind) { SLACK } else { 0.0 };
    let tenants = pro_db::tenants::list(&state.db, None, None, 100_000, 0).await?;
    let mut out: Vec<Trouble> = Vec::new();
    let mut add = |kind, tenant: &str, message: String| out.push(Trouble { kind, tenant_id: tenant.to_string(), message });

    // ---- the server -------------------------------------------------------
    let mut lately = Server::default();
    metrics::server(&state.db, &Span::last(Grain::Minute, Duration::minutes(15))).await?.iter().for_each(|(_, s)| lately.add(s));
    if lately.disk_total > 0 {
        let full = lately.disk_used as f64 * 100.0 / lately.disk_total as f64;
        if full >= limit("disk", live.alert_disk_percent()) {
            let left = lately.disk_total - lately.disk_used;
            add("disk", "", format!("The disk is {full:.0}% full: {} left. When it is full, sites can no longer save anything.", bytes_display(left)));
        }
    }
    if lately.memory_total > 0 && lately.readings >= 20 {
        let full = lately.memory() as f64 * 100.0 / lately.memory_total as f64;
        if full >= limit("memory", live.alert_memory_percent()) {
            add("memory", "", format!("Memory has been {full:.0}% full for a quarter of an hour. Lower “Most sites running at once” in Settings, or move to a larger server."));
        }
    }

    // ---- sites ------------------------------------------------------------
    let quarter = metrics::by_site(&state.db, &Span::last(Grain::Minute, Duration::minutes(15))).await?;
    let hour = metrics::by_site(&state.db, &Span::last(Grain::Minute, Duration::hours(1))).await?;
    let day = metrics::by_site(&state.db, &Span::last(Grain::Hour, Duration::hours(24))).await?;
    let cores = state.metering.now().map_or(1, |n| n.server.cores) as f64;
    let none = Site::default();
    let backups = pro_db::backups::last_per_site(&state.db).await?;
    let keeping = pro_core::days_from_now(-2);
    for t in tenants.iter().filter(|t| t.status == TenantStatus::Active) {
        let (q, h, d) = (quarter.get(&t.id).unwrap_or(&none), hour.get(&t.id).unwrap_or(&none), day.get(&t.id).unwrap_or(&none));
        if h.crashes >= 3 {
            add("crashing", &t.id, format!("{} stopped by itself {} times in the last hour. Its log says why.", t.name, h.crashes));
        }
        if unusual_errors(q, d) {
            add("errors", &t.id, format!("{} failed to answer {} of its last {} requests.", t.name, q.errors, view::number(q.requests)));
        }
        let missed = state.tools.down.times(&t.id);
        if missed >= 2 {
            add("down", &t.id, format!("{} is running and does not answer. It was asked {missed} times in the last {} minutes.", t.name, missed * 5));
        }
        if state.tools.starved.lately(&t.id) {
            let has = live.plan_for(t).and_then(|p| p.share().0).map(|mb| format!(" of {mb} MB")).unwrap_or_default();
            add("starved", &t.id, format!("{} was stopped because it used more memory than its limit{has}. It starts again on the next visit.", t.name));
        }
        let share = h.cpu_ms as f64 / (3_600_000.0 * cores) * 100.0;
        if share >= limit("heavy", 50) {
            add("heavy", &t.id, format!("{} used {share:.0}% of the server’s processor in the last hour, so other sites may be slow.", t.name));
        }
        // Backups are made every night, so two days without one is a fault.
        if t.created_at < keeping && !t.is_staging() && backups.get(&t.id).is_none_or(|at| *at < keeping) {
            add("backup", &t.id, match backups.get(&t.id) {
                Some(at) => format!("{} was last backed up {}.", t.name, view::when(Some(at))),
                None => format!("{} has never been backed up.", t.name),
            });
        }
    }

    // ---- certificates -----------------------------------------------------
    let ending = crate::certificates::in_trouble(state).await?;
    if !ending.is_empty() {
        let more = ending.len().saturating_sub(5);
        let names = ending.iter().take(5).cloned().collect::<Vec<_>>().join(", ");
        add("certificate", "", format!("HTTPS stops working soon, or already has, for {names}{}.", if more > 0 { format!(" and {more} more") } else { String::new() }));
    }
    Ok(out)
}

/// One round: look, keep, and tell the owner about what is new.
pub async fn check(state: &AppState) -> Result<()> {
    alerts::settle(&state.db, &trouble(state).await?).await?;

    let live = state.live();
    if !live.alert_by_email() || !state.sends_notices() {
        return Ok(());
    }
    let since = (Utc::now() - Duration::hours(QUIET_HOURS)).format("%Y-%m-%dT%H:%M:%SZ").to_string();
    let recent = alerts::recent(&state.db, 500).await?;
    let mut new: Vec<&Alert> = Vec::new();
    for a in recent.iter().filter(|a| a.closed_at.is_none() && !a.hidden && a.emailed_at.is_none()) {
        let told = recent.iter().any(|o| o.kind == a.kind && o.tenant_id == a.tenant_id && o.emailed_at.as_deref().is_some_and(|at| at > since.as_str()));
        if told {
            alerts::mark_emailed(&state.db, &a.id).await?;
        } else {
            new.push(a);
        }
    }
    if new.is_empty() {
        return Ok(());
    }
    let to = addresses(state).await?;
    let lines: Vec<String> = new.iter().map(|a| a.message.clone()).collect();
    let mut sent = false;
    for address in &to {
        match state.mailer().send(pro_mail::templates::alerts(&state.platform_name(), address, &lines, &state.url("/owner/resources"))).await {
            Ok(()) => sent = true,
            Err(e) => tracing::warn!("could not email an alert: {e}"),
        }
    }
    if sent {
        for a in new {
            alerts::mark_emailed(&state.db, &a.id).await?;
        }
    }
    Ok(())
}

/// Who hears of trouble: the addresses in Settings, or every owner.
pub(crate) async fn addresses(state: &AppState) -> Result<Vec<String>> {
    let to = state.live().alert_addresses();
    if !to.is_empty() {
        return Ok(to);
    }
    Ok(pro_db::staff::list(&state.db).await?.into_iter().filter(|s| s.is_active() && s.role == StaffRole::Owner).map(|s| s.email).collect())
}

fn link(a: &Alert) -> &'static str {
    match a.kind.as_str() {
        "backup" => "/backups",
        "down" | "crashing" => "/logs",
        "errors" | "heavy" | "starved" => "/resources",
        _ => "",
    }
}

/// The open ones, for the top of the overview.
pub async fn banners(state: &AppState, may_hide: bool) -> Result<String> {
    let mut out = String::new();
    for a in alerts::open(&state.db).await?.iter().filter(|a| !a.hidden) {
        let (href, label) = match (a.kind.as_str(), a.tenant_id.as_str()) {
            ("certificate", _) => ("/owner/certificates".to_string(), "Certificates"),
            (_, "") => ("/owner/resources".into(), "Resources"),
            (_, id) => (format!("/owner/sites/{id}{}", link(a)), "Open the site"),
        };
        out.push_str(&view::banner(BannerKind::Warn, &format!(
            r#"{} <a href="{}">{label}</a> <span class="muted">Since {}.</span> {}"#,
            esc(&a.message),
            attr(&href),
            esc(&view::when(Some(&a.opened_at))),
            if may_hide { view::action_button(&format!("/owner/alerts/{}/hide", a.id), "Hide", "text small", None) } else { String::new() },
        )));
    }
    Ok(out)
}

/// The last ones, over or not, for the Resources screen.
pub async fn recent_list(state: &AppState, tenants: &[Tenant]) -> Result<String> {
    let names: HashMap<&str, &str> = tenants.iter().map(|t| (t.id.as_str(), t.name.as_str())).collect();
    let rows: String = alerts::recent(&state.db, 20)
        .await?
        .iter()
        .map(|a| {
            let about = if a.tenant_id.is_empty() {
                "The server".to_string()
            } else {
                format!(r#"<a href="/owner/sites/{}{}">{}</a>"#, attr(&a.tenant_id), link(a), esc(names.get(a.tenant_id.as_str()).unwrap_or(&"A deleted site")))
            };
            let until = match &a.closed_at {
                Some(at) => esc(&view::when(Some(at))),
                None => view::status_pill("Now", view::PillKind::Warn),
            };
            format!(r#"<tr><td class="wrap">{}</td><td>{about}</td><td class="muted">{}</td><td class="muted">{until}</td></tr>"#, esc(&a.message), esc(&view::when(Some(&a.opened_at))))
        })
        .collect();
    Ok(format!(
        r#"{}{}<p class="hint">Checked every five minutes. <a href="/owner/settings/alerts">Limits and email addresses</a></p>"#,
        view::section("Alerts"),
        view::table(&["What", "About", "Started", "Over"], &if rows.is_empty() { view::empty_row(4, "Nothing so far.") } else { rows }),
    ))
}

pub async fn hide(State(state): State<AppState>, headers: HeaderMap, Path(id): Path<String>) -> Response {
    let chrome = state.chrome(&headers);
    reply::or_redirect("/owner/dashboard", &chrome, async {
        auth::require_same_origin(&headers, &state.config.host())?;
        auth::staff_with(&state, &headers, StaffRole::Support).await?;
        alerts::hide(&state.db, &id).await?;
        Ok(redirect_with("/owner/dashboard", Flash::ok("Hidden. It comes back if it happens again.")))
    }.await)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_few_errors_are_not_an_alert_and_a_site_that_always_fails_is_not_news() {
        let s = |requests, errors| Site { requests, errors, ..Default::default() };
        assert!(!unusual_errors(&s(5, 5), &s(1_000, 1)));
        assert!(!unusual_errors(&s(10_000, 40), &s(100_000, 10)));
        assert!(unusual_errors(&s(400, 40), &s(100_000, 100)));
        assert!(!unusual_errors(&s(400, 40), &s(10_000, 900)));
    }
}
