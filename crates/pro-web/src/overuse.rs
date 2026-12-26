//! A site that uses more than its plan includes.
//!
//! In this order: its owner is told at 80%, told again when the allowance is
//! used up, with what happens then and what the next plan has, and only after
//! that is anything limited. Emails stop until the next billing month, uploads
//! wait until there is room, and a site over its traffic is slowed down after
//! some days. No site is ever closed for this.
use axum::body::{Body, Bytes};
use chrono::{DateTime, Duration, Months, Utc};
use pro_core::extras::Kind;
use pro_core::plans::{bytes_display, gigabytes, thousands};
use pro_core::{Effective, Plan, Result, Tenant, TenantStatus};
use pro_db::metrics::{self, Grain, Span};
use pro_db::overuse::{self as kept, Overuse};
use serde_json::json;
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Instant;

use crate::state::{AppState, News};
use crate::view::{self, attr, esc, BannerKind};

const EMAILS: &str = "emails";
const TRAFFIC: &str = "traffic";

/// When the billing month a site is in began, and when it ends.
fn month_of(start: &str, now: DateTime<Utc>) -> (DateTime<Utc>, DateTime<Utc>) {
    let first = pro_core::parse_iso(start).filter(|s| *s <= now).unwrap_or(now);
    let mut n = 0u32;
    // Counted from the first day each time, so that a month that began on the
    // 31st comes back to the 31st.
    while first.checked_add_months(Months::new(n + 1)).is_some_and(|next| next <= now) {
        n += 1;
    }
    let at = |n: u32| first.checked_add_months(Months::new(n)).unwrap_or(first);
    (at(n), at(n + 1))
}

/// Traffic since the billing month began.
async fn traffic(state: &AppState, tenant: &Tenant, from: DateTime<Utc>, now: DateTime<Utc>) -> Result<i64> {
    let span = Span { grain: Grain::Day, from, to: now + Duration::minutes(1) };
    Ok(metrics::site(&state.db, &tenant.id, &span).await?.iter().map(|(_, s)| s.bytes_in + s.bytes_out).sum())
}

/// The cheapest plan with more of something, paid as often as this one.
fn bigger(live: &Effective, tenant: &Tenant, kind: Kind) -> Option<Plan> {
    let now = live.plan_for(tenant)?;
    let has = |p: &Plan| match kind {
        Kind::Storage => p.max_storage_bytes,
        Kind::Traffic => p.max_traffic_bytes,
        Kind::Emails => p.email_limit(),
        Kind::Domains | Kind::Site => Some(0),
    }
    .unwrap_or(i64::MAX);
    live.purchasable_plans().into_iter().filter(|p| p.slug != now.slug && p.interval == now.interval && has(p) > has(&now)).min_by_key(|p| p.price_cents)
}

/// “Creator has 15 GB of storage for $15 / month.” Empty when there is nothing
/// larger to offer.
pub fn offer(live: &Effective, tenant: &Tenant, kind: Kind) -> String {
    let mut said = Vec::new();
    if let Some(p) = bigger(live, tenant, kind) {
        let gb = |b: Option<i64>, of: &str| b.map_or(format!("unlimited {of}"), |b| format!("{} of {of}", gigabytes(b)));
        let has = match kind {
            Kind::Storage => gb(p.max_storage_bytes, "storage"),
            Kind::Traffic => gb(p.max_traffic_bytes, "traffic a month"),
            _ => format!("{} emails a month", thousands(p.email_allowance())),
        };
        said.push(format!("The {} plan has {has}, for {}.", p.name, crate::plans_screen::price_of(&p)));
    }
    let provider = live.billing_provider();
    if let Some(e) = live.extras().iter().filter(|e| e.kind == kind && e.is_purchasable(&provider)).min_by_key(|e| e.price_cents) {
        said.push(format!("Or add {} for {}.", e.adds_text(), e.price_text()));
    }
    said.join(" ")
}

/// Once an hour, over every customer's site.
pub async fn round(state: &AppState) -> Result<()> {
    let known = kept::all(&state.db).await?;
    let now = Utc::now();
    for t in pro_db::tenants::list(&state.db, Some(TenantStatus::Active), None, 100_000, 0).await?.iter().filter(|t| !t.is_own() && !t.is_staging()) {
        if let Err(e) = look_at(state, t, &known, now).await {
            tracing::error!(tenant = %t.slug, "could not check its allowances: {e}");
        }
    }
    Ok(())
}

async fn look_at(state: &AppState, t: &Tenant, known: &HashMap<(String, String), Overuse>, now: DateTime<Utc>) -> Result<()> {
    let live = state.live();
    let Some(plan) = live.plan_for(t) else { return Ok(()) };
    let iso = |at: DateTime<Utc>| at.format("%Y-%m-%dT%H:%M:%SZ").to_string();
    let (from, until) = month_of(&t.period_start, now);
    let was = |what: &str, period: &str| known.get(&(t.id.clone(), what.to_string())).filter(|o| o.period == period).cloned();

    // ---- emails, as the site itself counts them ---------------------------
    let report = pro_db::email_usage::latest(&state.db, &t.id).await?.map(|r| r.0).unwrap_or_default();
    if let (Some(limit), Some(sent)) = (plan.email_limit().filter(|n| *n > 0), report["sent"].as_i64()) {
        let period = report["period_start"].as_str().unwrap_or("").to_string();
        let mut o = Overuse { tenant_id: t.id.clone(), what: EMAILS.into(), period: period.clone(), used: sent, allowed: limit, ..was(EMAILS, &period).unwrap_or_default() };
        (o.used, o.allowed) = (sent, limit);
        let stops = pro_db::email_usage::policy(&state.db, &t.id).await?.unwrap_or(live.mail().auto_stop_at_limit);
        let next = report["period_end"].as_str().map(|d| day(Some(d))).unwrap_or_else(|| "your next billing month".into());
        step(state, t, &mut o, now, &format!("{} of the {} emails in your plan this month", thousands(sent), thousands(limit)), Kind::Emails,
            &if stops { format!("Nothing more is sent until {next}. Everything else on the site keeps working.") } else { "Emails keep going out for now, but this is more than your plan includes.".to_string() }).await?;
    }

    // ---- traffic ----------------------------------------------------------
    let Some(limit) = plan.max_traffic_bytes.filter(|n| *n > 0) else { return unslow(state, t).await };
    let used = traffic(state, t, from, now).await?;
    let period = iso(from);
    let mut o = was(TRAFFIC, &period).unwrap_or_else(|| Overuse { tenant_id: t.id.clone(), what: TRAFFIC.into(), period, ..Default::default() });
    (o.used, o.allowed) = (used, limit);
    let days = live.slow_after_days();
    let slow_from = o.over_since.as_deref().and_then(pro_core::parse_iso).unwrap_or(now) + Duration::days(days);
    let after = if slow_from >= until {
        "The site keeps running as it is until your next billing month.".to_string()
    } else {
        format!("The site stays online. If it is still over on {}, it is slowed down until your next billing month starts on {}.", day(Some(&iso(slow_from))), day(Some(&iso(until))))
    };
    step(state, t, &mut o, now, &format!("{} of the {} of traffic in your plan this month", bytes_display(used), gigabytes(limit)), Kind::Traffic, &after).await?;
    if used >= limit && now >= slow_from {
        if t.slowed_at.is_none() {
            pro_db::tenants::set_slowed(&state.db, &t.id, Some(&iso(now))).await?;
            state.tell(News::Hosts);
            pro_db::audit::record(&state.db, "system", "tenant.slowed", Some(&t.id), Some(&t.account_id), json!({"used": used, "limit": limit})).await;
            tell(state, t, &format!("{} is slowed down now", t.name),
                &format!("It has had {} of traffic this month, and its plan includes {}. It stays online: pages open as before, and large pictures and downloads take longer. On {} it is as fast as before again.", bytes_display(used), gigabytes(limit), day(Some(&iso(until)))),
                Kind::Traffic).await?;
        }
        Ok(())
    } else {
        unslow(state, t).await
    }
}

fn day(at: Option<&str>) -> String {
    at.and_then(pro_core::parse_iso).map(|d| d.format("%-d %B").to_string()).unwrap_or_default()
}

async fn unslow(state: &AppState, t: &Tenant) -> Result<()> {
    if t.slowed_at.is_some() {
        pro_db::tenants::set_slowed(&state.db, &t.id, None).await?;
        state.tell(News::Hosts);
        pro_db::audit::record(&state.db, "system", "tenant.full_speed", Some(&t.id), Some(&t.account_id), json!({})).await;
    }
    Ok(())
}

/// Write down where it stands, and tell its owner when that is news.
async fn step(state: &AppState, t: &Tenant, o: &mut Overuse, now: DateTime<Utc>, used: &str, kind: Kind, after: &str) -> Result<()> {
    let level = match o.used.saturating_mul(100) / o.allowed.max(1) { p if p >= 100 => 100, p if p >= 80 => 80, _ => 0 };
    let before = o.level;
    o.over_since = if level == 100 { o.over_since.take().or_else(|| Some(now.format("%Y-%m-%dT%H:%M:%SZ").to_string())) } else { None };
    // Up only: going over and under the line is not a new letter each time.
    // More of it bought, and used up again, is.
    o.level = if level < before && level < 80 { 0 } else { before.max(level) };
    kept::save(&state.db, o).await?;
    if level > before {
        let (title, body) = if level == 100 {
            (format!("{} has used up its {}", t.name, noun(kind)), format!("It has used {used}. {after}"))
        } else {
            (format!("{} has used 80% of its {}", t.name, noun(kind)), format!("It has used {used}. When it is used up you hear from us again. Nothing changes until then."))
        };
        tell(state, t, &title, &body, kind).await?;
    }
    Ok(())
}

fn noun(kind: Kind) -> &'static str {
    match kind {
        Kind::Emails => "emails",
        Kind::Traffic => "traffic",
        _ => "allowance",
    }
}

async fn tell(state: &AppState, t: &Tenant, title: &str, body: &str, kind: Kind) -> Result<()> {
    let account = pro_db::accounts::get(&state.db, &t.account_id).await?;
    let more = offer(&state.live(), t, kind);
    let paragraphs = [body, more.as_str()].into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>();
    let message = pro_mail::templates::about_a_site(&state.platform_name(), &account.email, &account.name, title, &paragraphs, "See your plan", &state.url(&format!("/dashboard/billing?site={}", t.id)));
    crate::lifecycle::send(state, "limits", message).await;
    Ok(())
}

/// What to say about it on the site's page and under Usage.
pub async fn banners(state: &AppState, t: &Tenant) -> Result<String> {
    if t.is_own() || t.is_staging() || t.status != TenantStatus::Active {
        return Ok(String::new());
    }
    let live = state.live();
    let mut out = String::new();
    let mut say = |full: bool, text: String, kind: Kind| {
        let more = offer(&live, t, kind);
        out.push_str(&view::banner(if full { BannerKind::Error } else { BannerKind::Warn }, &format!(
            r#"{} {} <a href="/dashboard/billing?site={}#plans">See the plans</a>"#, esc(&text), esc(&more), attr(&t.id))));
    };
    if let Some(max) = live.plan_for(t).and_then(|p| p.max_storage_bytes).filter(|m| *m > 0) {
        let used = t.storage_bytes;
        if used >= max {
            say(true, format!("The storage is used up: {} of {}. The site keeps working, but nothing new can be uploaded.", bytes_display(used), gigabytes(max)), Kind::Storage);
        } else if used.saturating_mul(100) / max >= 80 {
            say(false, format!("{} of {} of storage is used.", bytes_display(used), gigabytes(max)), Kind::Storage);
        }
    }
    let (from, _) = month_of(&t.period_start, Utc::now());
    for o in kept::for_tenant(&state.db, &t.id).await?.iter().filter(|o| o.level > 0 && o.used.saturating_mul(100) / o.allowed.max(1) >= 80) {
        let full = o.used >= o.allowed;
        match o.what.as_str() {
            EMAILS => say(full, format!("{} of the {} emails for this month are sent.", thousands(o.used), thousands(o.allowed)), Kind::Emails),
            // One from last month is over.
            TRAFFIC if pro_core::parse_iso(&o.period).is_some_and(|p| p.timestamp() == from.timestamp()) => say(full, format!(
                "{} of the {} of traffic for this month is used.{}", bytes_display(o.used), gigabytes(o.allowed),
                if t.slowed_at.is_some() { " The site is slowed down until the next billing month." } else { "" }), Kind::Traffic),
            _ => {}
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Slowing down
// ---------------------------------------------------------------------------

/// When each slowed site may send its next bytes. Shared by all its visitors,
/// so ten downloads at once are not ten times as fast.
#[derive(Default)]
pub struct Slow(Mutex<HashMap<String, Instant>>);

impl Slow {
    /// Let a body through at `rate` bytes a second, together with every other
    /// of this site.
    pub fn body(self: &Arc<Self>, tenant_id: &str, body: Body, rate: i64) -> Body {
        Body::new(Slowed { inner: body, wait: None, site: tenant_id.into(), rate: rate.max(1) as f64, slow: self.clone() })
    }

    /// Count `n` bytes, and say from when more may go.
    fn after(&self, site: &str, n: usize, rate: f64) -> Instant {
        let now = Instant::now();
        let mut sites = self.0.lock().unwrap_or_else(|p| p.into_inner());
        let next = sites.get(site).copied().unwrap_or(now).max(now) + std::time::Duration::from_secs_f64(n as f64 / rate);
        sites.insert(site.into(), next);
        next
    }
}

struct Slowed {
    inner: Body,
    wait: Option<Pin<Box<tokio::time::Sleep>>>,
    site: String,
    rate: f64,
    slow: Arc<Slow>,
}

impl http_body::Body for Slowed {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<std::result::Result<http_body::Frame<Bytes>, axum::Error>>> {
        if let Some(wait) = &mut self.wait {
            if wait.as_mut().poll(cx).is_pending() {
                return Poll::Pending;
            }
            self.wait = None;
        }
        let polled = Pin::new(&mut self.inner).poll_frame(cx);
        if let Poll::Ready(Some(Ok(frame))) = &polled {
            if let Some(n) = frame.data_ref().map(|d| d.len()).filter(|n| *n > 0) {
                let next = self.slow.after(&self.site, n, self.rate);
                self.wait = Some(Box::pin(tokio::time::sleep_until(next.into())));
            }
        }
        polled
    }
    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }
    fn size_hint(&self) -> http_body::SizeHint {
        self.inner.size_hint()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_billing_month_begins_on_the_day_somebody_started() {
        let at = |s: &str| pro_core::parse_iso(s).unwrap();
        let month = |start: &str, now: &str| { let (a, b) = month_of(start, at(now)); (a.format("%Y-%m-%d").to_string(), b.format("%Y-%m-%d").to_string()) };
        assert_eq!(month("2026-01-31T10:00:00Z", "2026-03-15T00:00:00Z"), ("2026-02-28".into(), "2026-03-31".into()));
        assert_eq!(month("2026-01-31T10:00:00Z", "2026-03-31T11:00:00Z"), ("2026-03-31".into(), "2026-04-30".into()));
        assert_eq!(month("2026-12-26T00:00:00Z", "2026-12-26T00:00:00Z").0, "2026-12-26");
        assert_eq!(month("junk", "2026-12-26T00:00:00Z").0, "2026-12-26");
    }

    #[tokio::test]
    async fn a_slowed_site_shares_one_speed_between_its_visitors() {
        let slow = Arc::new(Slow::default());
        // Four pieces of 25 KB at 250 KB a second: a tenth of a second each,
        // and the last one is not waited for.
        let pieces = || Body::from_stream(tokio_stream::iter((0..2).map(|_| Ok::<_, std::io::Error>(Bytes::from(vec![0u8; 25_000])))));
        let started = Instant::now();
        let read = |b| async { axum::body::to_bytes(b, 1 << 20).await.unwrap().len() };
        let (a, b) = tokio::join!(read(slow.body("a", pieces(), 250_000)), read(slow.body("a", pieces(), 250_000)));
        assert_eq!(a + b, 100_000);
        let took = started.elapsed().as_millis();
        assert!((250..900).contains(&took), "{took} ms");
        let started = Instant::now();
        read(slow.body("b", pieces(), 1 << 30)).await;
        assert!(started.elapsed().as_millis() < 100, "another site does not wait for it");
    }
}
