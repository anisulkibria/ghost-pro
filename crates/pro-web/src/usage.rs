//! What a subscriber's sites use, against what their plans include.
//!
//! The same page twice: Usage in the subscriber's dashboard, and the Usage tab
//! on a subscriber in the owner's.
use axum::extract::{Query, State};
use axum::http::HeaderMap;
use axum::response::Response;
use chrono::Utc;
use pro_core::extras::Kind;
use pro_core::plans::{bytes_display, Plan};
use pro_core::{Result, Tenant, TenantStatus};
use pro_db::metrics::{self, Site};
use pro_db::usage::Sample;
use std::collections::HashMap;

use crate::auth;
use crate::charts::{Chart, Range, Series, Unit};
use crate::reply;
use crate::state::AppState;
use crate::view::{self, attr, esc, Flash};

/// One thing a plan limits.
pub struct Limit {
    pub name: &'static str,
    pub used: i64,
    /// `None` for as much as they like.
    pub max: Option<i64>,
    pub show: fn(i64) -> String,
}

impl Limit {
    pub fn percent(&self) -> Option<f64> {
        self.max.filter(|m| *m > 0).map(|m| self.used as f64 * 100.0 / m as f64)
    }
}

/// `traffic` is what the hourly look at the allowances found, see `overuse`.
pub fn limits(t: &Tenant, plan: Option<&Plan>, last: Option<&Sample>, traffic: i64) -> Vec<Limit> {
    let Some(plan) = plan else { return Vec::new() };
    let of = |f: fn(&Sample) -> i64| last.map(f).unwrap_or(0);
    let mut out = vec![
        Limit { name: "Storage", used: t.storage_bytes, max: plan.max_storage_bytes, show: bytes_display },
        Limit { name: "Members", used: of(|s| s.members), max: plan.max_members, show: view::number },
        Limit { name: "Emails this month", used: of(|s| s.emails_sent), max: plan.email_limit(), show: view::number },
    ];
    if plan.max_traffic_bytes.is_some() {
        out.push(Limit { name: "Traffic this month", used: traffic, max: plan.max_traffic_bytes, show: bytes_display });
    }
    out
}

pub fn traffic_of(all: &[pro_db::overuse::Overuse]) -> i64 {
    all.iter().find(|o| o.what == "traffic").map(|o| o.used).unwrap_or(0)
}

/// The limit a site is closest to, when it is close to any.
pub fn closest(limits: &[Limit]) -> Option<(f64, &'static str)> {
    limits.iter().filter_map(|l| Some((l.percent()?, l.name))).max_by(|a, b| a.0.total_cmp(&b.0))
}

/// `sites_at` is where a site's page is, `/dashboard/sites` or `/owner/sites`.
pub async fn body(state: &AppState, tenants: &[Tenant], range: Range, base: &str, sites_at: &str) -> Result<String> {
    let live = state.live();
    let there: Vec<&Tenant> = tenants.iter().filter(|t| t.status != TenantStatus::Deleted).collect();
    if there.is_empty() {
        return Ok(view::empty("No sites yet", "Usage appears here once there is a site.", None));
    }
    let mut out = view::section("Against the plan");
    for t in &there {
        let last = pro_db::usage::latest(&state.db, &t.id).await?;
        let plan = live.plan_for(t);
        let limits = limits(t, plan.as_ref(), last.as_ref(), traffic_of(&pro_db::overuse::for_tenant(&state.db, &t.id).await?));
        let near = closest(&limits).filter(|(p, _)| *p >= 80.0);
        out.push_str(&format!(
            r#"<div class="card padded site-use"><h2 class="site-name"><a href="{sites_at}/{id}/resources">{name}</a></h2><p class="sub">{plan}{measured}</p><div class="tiles c3">{meters}</div>{near}</div>"#,
            id = attr(&t.id),
            name = esc(&t.name),
            plan = esc(&plan.as_ref().map(|p| format!("{} plan", p.name)).unwrap_or_default()),
            measured = esc(&last.as_ref().map(|l| format!(", measured {}", view::when(Some(&l.sampled_at)))).unwrap_or_else(|| ", not measured yet".into())),
            meters = limits.iter().map(|l| view::meter(l.name, l.used, l.max, l.show)).collect::<String>(),
            near = match near {
                Some((p, what)) => {
                    let kind = match what { "Storage" => Some(Kind::Storage), "Members" => None, w if w.starts_with("Traffic") => Some(Kind::Traffic), _ => Some(Kind::Emails) };
                    let more = kind.map(|k| crate::overuse::offer(&live, t, k)).unwrap_or_default();
                    let said = if p >= 100.0 { format!("{what} is used up.") } else { format!("{what} is {p:.0}% used.") };
                    view::banner(if p >= 100.0 { view::BannerKind::Error } else { view::BannerKind::Warn }, &esc(format!("{said} {more}").trim_end()))
                }
                None => String::new(),
            },
        ));
    }

    // ---- over time --------------------------------------------------------
    let span = range.span(Utc::now());
    let mut all: Vec<(String, Site)> = Vec::new();
    let mut rows = String::new();
    for t in &there {
        let mine = metrics::site(&state.db, &t.id, &span).await?;
        let mut sum = Site::default();
        mine.iter().for_each(|(_, s)| sum.add(s));
        rows.push_str(&format!(
            r#"<tr><td><a class="lead" href="{sites_at}/{id}/resources?range={key}">{name}</a></td><td class="num">{pages}</td><td class="num">{requests}</td><td class="num">{traffic}</td><td class="num">{cpu}</td><td class="num">{errors}</td></tr>"#,
            id = attr(&t.id),
            key = range.key(),
            name = esc(&t.name),
            pages = view::number(sum.pages),
            requests = view::number(sum.requests),
            traffic = esc(&bytes_display(sum.bytes_in + sum.bytes_out)),
            cpu = esc(&crate::resources::processor_time(sum.cpu_ms)),
            errors = view::number(sum.errors),
        ));
        all.extend(mine);
    }
    out.push_str(&view::section("Over time"));
    out.push_str(&range.bar(base, ""));
    let points = range.points(&span, &all, Site::add);
    let total = |f: fn(&Site) -> i64| points.iter().map(|p| f(&p.sum)).sum::<i64>();
    let columns = |title: &'static str, unit, total: String, f: fn(&Site) -> i64| {
        Chart { title, total, unit, columns: true, series: vec![Series { name: "", values: points.iter().map(|p| Some(f(&p.sum) as f64)).collect() }], limit: None }.draw(range, &points)
    };
    out.push_str(r#"<div class="charts">"#);
    out.push_str(&columns("Page views", Unit::Count, view::number(total(|s| s.pages)), |s| s.pages));
    out.push_str(&columns("Traffic", Unit::Bytes, bytes_display(total(|s| s.bytes_in + s.bytes_out)), |s| s.bytes_in + s.bytes_out));
    // Storage and members are measured once a day, so they have a time of
    // their own.
    let month = Range::Quarter;
    let days = month.span(Utc::now());
    let mut storage: HashMap<String, HashMap<&str, i64>> = HashMap::new();
    let mut members: HashMap<String, HashMap<&str, i64>> = HashMap::new();
    for t in &there {
        for s in pro_db::usage::history(&state.db, &t.id, 90).await? {
            let day = s.sampled_at.chars().take(10).collect::<String>();
            // The last of a day counts.
            storage.entry(day.clone()).or_default().insert(&t.id, s.storage_bytes);
            members.entry(day).or_default().insert(&t.id, s.members);
        }
    }
    for (title, unit, kept) in [("Storage, 90 days", Unit::Bytes, storage), ("Members, 90 days", Unit::Count, members)] {
        let empty = month.points::<i64>(&days, &[], |_, _| {});
        // A site that was not measured on a day still had what it had.
        let mut known: HashMap<&str, i64> = HashMap::new();
        let values: Vec<Option<f64>> = empty.iter().map(|p| {
            if let Some(day) = kept.get(&p.at.format("%Y-%m-%d").to_string()) {
                known.extend(day.iter().map(|(k, v)| (*k, *v)));
            }
            (!known.is_empty()).then(|| known.values().sum::<i64>() as f64)
        }).collect();
        let now = values.iter().rev().flatten().next().map(|v| unit.show(*v)).unwrap_or_else(|| "not measured yet".into());
        out.push_str(&Chart { title, total: now, unit, columns: false, series: vec![Series { name: title, values }], limit: None }.draw(month, &empty));
    }
    out.push_str("</div>");
    out.push_str(&view::table(&["Site", "num:Page views", "num:Requests", "num:Traffic", "num:Processor", "num:Errors"], &rows));
    out.push_str(&format!(r#"<p class="hint">The table is for {}. Page views leave out the admin and known robots. Times are in UTC.</p>"#, match range {
        Range::Yesterday => "yesterday".to_string(),
        Range::Day => "the last 24 hours".into(),
        r => format!("the last {}", r.label()),
    }));
    Ok(out)
}

/// `GET /dashboard/usage`.
pub async fn page(State(state): State<AppState>, headers: HeaderMap, Query(query): Query<HashMap<String, String>>) -> Response {
    let chrome = state.chrome(&headers);
    reply::or_page_or_signin("/dashboard/signin", &chrome, async {
        let account = auth::account(&state, &headers).await?;
        let tenants = pro_db::tenants::list_for_account(&state.db, &account.id).await?;
        let body = format!(
            "{}{}",
            view::page_head("Usage", "What your sites use, and what your plans include.", r#"<a class="btn outlined" href="/dashboard/billing">Change plan</a>"#),
            body(&state, &tenants, Range::from_query(&query), "/dashboard/usage", "/dashboard/sites").await?,
        );
        Ok(crate::dashboard::shell(&state, chrome.theme, "Usage", crate::dashboard::Tab::Usage, &account, Flash::from_query(&query).as_ref(), &body))
    }.await)
}
