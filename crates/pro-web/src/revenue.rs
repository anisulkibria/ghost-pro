//! What comes in: every month, from whom, and what changed.
use axum::extract::{Query, State};
use axum::http::HeaderMap;
use axum::response::Response;
use chrono::{DateTime, Datelike, Utc};
use pro_core::extras::PREFIX;
use pro_core::{Effective, Result, Subscription, Tenant};
use pro_db::revenue::Change;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use crate::auth;
use crate::charts::{self, Chart, Point, Range, Series, Unit};
use crate::console::{self, Tab};
use crate::reply;
use crate::state::AppState;
use crate::owner_site::capital;
use crate::subscribers::{amount, amounts};
use crate::view::{self, attr, esc, BannerKind, Flash, PillKind};

/// Per currency.
type Money = BTreeMap<String, i64>;

fn add(to: &mut Money, currency: &str, n: i64) {
    *to.entry(currency.to_uppercase()).or_insert(0) += n;
}

/// What one subscription brings in a month. One from before its price was
/// kept has that of its plan.
fn worth(live: &Effective, s: &Subscription) -> (String, i64) {
    let currency = |c: Option<&String>| c.cloned().unwrap_or_else(|| "USD".into()).to_uppercase();
    if s.amount.is_some() || s.provider == "manual" || !matches!(s.status.as_str(), "active" | "past_due") {
        return (currency(s.currency.as_ref()), s.per_month());
    }
    live.plan(&s.plan_slug).map(|p| (p.currency.to_uppercase(), p.per_month())).unwrap_or_else(|| ("USD".into(), 0))
}

/// Recurring revenue a month, paid subscriptions and extras only.
pub async fn monthly(state: &AppState) -> Result<Money> {
    let live = state.live();
    let mut sum = Money::new();
    for s in pro_db::subscriptions::all(&state.db).await? {
        let (c, n) = worth(&live, &s);
        add(&mut sum, &c, n);
    }
    for e in pro_db::extras::all(&state.db).await? {
        add(&mut sum, &e.currency, e.per_month());
    }
    sum.retain(|_, n| *n != 0);
    Ok(sum)
}

/// Of the trials that ended in a stretch of time, how many went on to pay.
#[derive(Default, PartialEq, Debug)]
pub struct Trials {
    pub running: usize,
    pub ended: usize,
    pub paying: usize,
}

fn trials(subs: &[Subscription], now: &str, from: &str) -> Trials {
    let mut out = Trials::default();
    let mut seen = BTreeSet::new();
    // Oldest first: a site has one first trial.
    let mut list: Vec<&Subscription> = subs.iter().filter(|s| s.trial_ends_at.is_some() && s.tenant_id.is_some()).collect();
    list.sort_by_key(|s| s.created_at.as_str());
    for s in list {
        let (site, end) = (s.tenant_id.as_deref().unwrap_or(""), s.trial_ends_at.as_deref().unwrap_or(""));
        if !seen.insert(site) {
            continue;
        }
        // Paying is a subscription at a provider that is past its own trial.
        let pays = subs.iter().any(|o| o.tenant_id.as_deref() == Some(site) && o.provider != "manual" && !o.is_trialing());
        if end > now && !pays {
            out.running += 1;
        } else if end.min(now) >= from {
            out.ended += 1;
            out.paying += usize::from(pays);
        }
    }
    out
}

fn what(live: &Effective, slug: &str) -> String {
    match slug.strip_prefix(PREFIX) {
        Some("") => "An extra".into(),
        Some(e) => live.extra(e).map(|e| e.name).unwrap_or_else(|| capital(e)),
        None => live.plan(slug).or_else(|| live.plan_at(slug, 1)).map(|p| format!("{} {}", p.name, if p.interval == "year" { "yearly" } else { "monthly" })).unwrap_or_else(|| capital(slug)),
    }
}

/// `GET /owner/revenue`.
pub async fn page(State(state): State<AppState>, headers: HeaderMap, Query(query): Query<HashMap<String, String>>) -> Response {
    let chrome = state.chrome(&headers);
    reply::or_page_or_signin("/owner/signin", &chrome, async {
        let member = auth::staff(&state, &headers).await?;
        let body = body(&state, &query).await?;
        Ok(console::shell(&state, chrome.theme, "Revenue", Tab::Money, &member, Flash::from_query(&query).as_ref(), &body))
    }.await)
}

async fn body(state: &AppState, query: &HashMap<String, String>) -> Result<String> {
    let live = state.live();
    let now = Utc::now();
    let iso = |t: DateTime<Utc>| t.format("%Y-%m-%dT%H:%M:%SZ").to_string();
    let months = charts::months(now);
    let year = iso(months[0]);
    let subs = pro_db::subscriptions::all(&state.db).await?;
    let extras = pro_db::extras::all(&state.db).await?;
    let paid = pro_db::payments::since(&state.db, &year).await?;
    let changes = pro_db::revenue::since(&state.db, &year).await?;
    let sites = pro_db::tenants::list(&state.db, None, None, 100_000, 0).await?;

    let mut out = view::page_head("Revenue", "From paid subscriptions. Trials, sites given away and your own sites are not counted.",
        r#"<a class="btn outlined" href="/owner/revenue/payments.csv">Download payments</a>"#);
    out.push_str(&crate::plans_screen::tabs("revenue"));
    let all = monthly(state).await?;

    // Amounts in different currencies are never added up. The charts are about
    // one of them.
    let currencies: BTreeSet<String> = all.keys().cloned().chain(paid.iter().map(|p| p.currency.to_uppercase())).chain(changes.iter().map(|c| c.currency.clone())).collect();
    if currencies.is_empty() {
        out.push_str(&if live.billing_provider() == "none" {
            view::empty("Nothing is charged yet", "Choose a payment provider and say which product each plan is there. What comes in then appears here.", Some(("Choose a provider", "/owner/settings/billing")))
        } else {
            view::empty("No payments yet", "The first payment, and everything after it, appears here.", None)
        });
        return Ok(out);
    }
    let biggest = all.iter().max_by_key(|(_, n)| **n).map(|(c, _)| c.clone()).or_else(|| currencies.iter().next().cloned()).unwrap_or_default();
    let currency = query.get("currency").filter(|c| currencies.contains(*c)).cloned().unwrap_or(biggest);
    if currencies.len() > 1 {
        out.push_str(&view::seg_bar(&currencies.iter().map(|c| (format!("/owner/revenue?currency={c}"), c.clone(), None, *c == currency)).collect::<Vec<_>>()));
    }

    let mrr = all.get(&currency).copied().unwrap_or(0);
    let mut customers = BTreeSet::new();
    let mut late = 0;
    let mut leaving = 0;
    // (plan) -> (how many, a month)
    let mut plans: BTreeMap<String, (i64, i64)> = BTreeMap::new();
    for s in &subs {
        let (c, n) = worth(&live, s);
        if c != currency || n == 0 {
            continue;
        }
        customers.insert(s.account_id.as_str());
        late += if s.status == "past_due" { n } else { 0 };
        leaving += if s.cancel_at_period_end { n } else { 0 };
        let one = plans.entry(s.plan_slug.clone()).or_default();
        *one = (one.0 + 1, one.1 + n);
    }
    for e in extras.iter().filter(|e| e.currency.to_uppercase() == currency && e.per_month() > 0) {
        late += if e.status == "past_due" { e.per_month() } else { 0 };
        leaving += if e.cancel_at_period_end { e.per_month() } else { 0 };
        let one = plans.entry(format!("{PREFIX}{}", e.slug)).or_default();
        *one = (one.0 + 1, one.1 + e.per_month());
    }
    let ago = iso(now - chrono::Duration::days(30));
    let lately = |list: &[Change]| -> i64 { list.iter().filter(|c| c.currency == currency && c.at >= ago).map(|c| c.amount_after - c.amount_before).sum() };
    let received = |from: &str| -> i64 {
        paid.iter().filter(|p| p.is_paid() && p.currency.to_uppercase() == currency && p.paid_at.as_str() >= from).map(|p| if p.is_refund() { -p.amount } else { p.amount }).sum()
    };
    let trial = trials(&subs, &iso(now), &iso(now - chrono::Duration::days(90)));
    let net = lately(&changes);
    out.push_str(r#"<div class="tiles">"#);
    out.push_str(&view::metric("Every month", &amount(mrr, &currency), Some(&match net {
        0 => "the same as 30 days ago".to_string(),
        n => format!("{}{} in 30 days", if n > 0 { "+" } else { "" }, amount(n, &currency)),
    })));
    out.push_str(&view::metric("Paying customers", &view::number(customers.len() as i64), Some(&match customers.len() as i64 { 0 => "none yet".into(), n => format!("{} each on average", amount(mrr / n, &currency)) })));
    out.push_str(&view::metric("Received in 30 days", &amount(received(&ago), &currency), Some("less refunds, with tax")));
    out.push_str(&view::metric("Trials that went on to pay", &if trial.ended == 0 { "—".into() } else { format!("{}%", trial.paying * 100 / trial.ended) },
        Some(&format!("{} of {} that ended in 90 days, {} running", trial.paying, trial.ended, trial.running))));
    out.push_str("</div>");
    if late > 0 || leaving > 0 {
        let mut said = Vec::new();
        if late > 0 { said.push(format!("{} a month is late: the last payment failed.", amount(late, &currency))); }
        if leaving > 0 { said.push(format!("{} a month is cancelled and ends when the paid time is over.", amount(leaving, &currency))); }
        out.push_str(&view::banner(BannerKind::Warn, &format!(r#"{} <a href="/owner/customers">Subscribers</a>"#, esc(&said.join(" ")))));
    }

    // ---- twelve months ----------------------------------------------------
    let sign = match currency.as_str() { "USD" => "$", "EUR" => "€", "GBP" => "£", _ => "" };
    let points: Vec<Point<()>> = months.iter().map(|m| Point { at: *m, secs: 0, sum: (), any: true }).collect();
    let month_of = |at: &str| pro_core::parse_iso(at).and_then(|t| months.iter().position(|m| (m.year(), m.month()) == (t.year(), t.month())));
    let mut came = [0i64; 12];
    for p in paid.iter().filter(|p| p.is_paid() && p.currency.to_uppercase() == currency) {
        if let Some(i) = month_of(&p.paid_at) {
            came[i] += if p.is_refund() { -p.amount } else { p.amount };
        }
    }
    // What came in a month at the end of each: from now backwards, taking
    // each change out again.
    let mut level = [0i64; 12];
    let mut run = mrr;
    for i in (0..12).rev() {
        level[i] = run;
        run -= changes.iter().filter(|c| c.currency == currency && month_of(&c.at) == Some(i)).map(|c| c.amount_after - c.amount_before).sum::<i64>();
    }
    let known = changes.iter().map(|c| c.at.as_str()).min().and_then(month_of).unwrap_or(11);
    let money = |n: i64| n as f64 / 100.0;
    out.push_str(r#"<div class="charts">"#);
    out.push_str(&Chart { title: "Every month, at the end of each", total: amount(mrr, &currency), unit: Unit::Money(sign), columns: false, limit: None,
        series: vec![Series { name: "", values: level.iter().enumerate().map(|(i, n)| (i >= known).then(|| money(*n))).collect() }] }.draw(Range::Year, &points));
    out.push_str(&Chart { title: "Received, less refunds", total: amount(came.iter().sum(), &currency), unit: Unit::Money(sign), columns: true, limit: None,
        series: vec![Series { name: "", values: came.iter().map(|n| Some(money(*n))).collect() }] }.draw(Range::Year, &points));
    out.push_str("</div>");

    // ---- what changed, month by month -------------------------------------
    out.push_str(&view::section("What changed"));
    let kinds = [("new", "New"), ("back", "Came back"), ("up", "Upgraded"), ("down", "Downgraded"), ("lost", "Lost")];
    let rows: String = (0..12)
        .rev()
        .filter(|i| *i >= known)
        .map(|i| {
            let its: Vec<&Change> = changes.iter().filter(|c| c.currency == currency && month_of(&c.at) == Some(i)).collect();
            let cells: String = kinds.iter().map(|(k, _)| {
                let (n, sum) = its.iter().filter(|c| c.what == *k).fold((0, 0), |(n, s), c| (n + 1, s + c.amount_after - c.amount_before));
                if n == 0 { r#"<td class="num muted">—</td>"#.to_string() } else { format!(r#"<td class="num">{}<span class="sub">{n}</span></td>"#, esc(&amount(sum, &currency))) }
            }).collect();
            let net: i64 = its.iter().map(|c| c.amount_after - c.amount_before).sum();
            format!(r#"<tr><td>{}</td>{cells}<td class="num"><b>{}</b></td></tr>"#, months[i].format("%B %Y"), esc(&amount(net, &currency)))
        })
        .collect();
    out.push_str(&view::table(&["Month", "num:New", "num:Came back", "num:Upgraded", "num:Downgraded", "num:Lost", "num:Together"], &rows));
    out.push_str(r#"<p class="hint">Amounts are per month, before tax. A yearly subscription counts for a twelfth. The small number is how many.</p>"#);

    // ---- by plan ----------------------------------------------------------
    out.push_str(&view::section("By plan"));
    let mut by: Vec<_> = plans.into_iter().collect();
    by.sort_by_key(|(_, (_, sum))| -sum);
    let rows: String = by.iter().map(|(slug, (n, sum))| format!(
        r#"<tr><td class="lead">{}</td><td class="num">{}</td><td class="num">{}</td><td class="num">{}%</td></tr>"#,
        esc(&what(&live, slug)), view::number(*n), esc(&amount(*sum, &currency)), sum * 100 / mrr.max(1))).collect();
    out.push_str(&view::table(&["Plan", "num:Subscriptions", "num:Every month", "num:Share"], &if rows.is_empty() { view::empty_row(4, "Nobody pays at the moment.") } else { rows }));

    // ---- the last ones ----------------------------------------------------
    out.push_str(&view::section("Latest"));
    let names: HashMap<&str, &str> = sites.iter().map(|t: &Tenant| (t.id.as_str(), t.name.as_str())).collect();
    let rows: String = changes.iter().filter(|c| c.currency == currency).take(20).map(|c| format!(
        r#"<tr><td class="muted">{at}</td><td>{pill}</td><td><a class="lead" href="/owner/customers/{account}/payments">{site}</a></td><td class="wrap">{plan}</td><td class="num">{by}</td></tr>"#,
        at = esc(&view::when(Some(&c.at))),
        pill = view::status_pill(kinds.iter().find(|(k, _)| *k == c.what).map_or("Changed", |(_, l)| l), match c.what.as_str() { "lost" => PillKind::Bad, "down" => PillKind::Warn, _ => PillKind::Ok }),
        account = attr(&c.account_id),
        site = esc(c.tenant_id.as_deref().and_then(|t| names.get(t)).copied().unwrap_or("A site")),
        plan = esc(&if c.plan_before.is_empty() || c.plan_before == c.plan_slug { what(&live, &c.plan_slug) } else { format!("{} to {}", what(&live, &c.plan_before), what(&live, &c.plan_slug)) }),
        by = esc(&format!("{}{}", if c.amount_after > c.amount_before { "+" } else { "" }, amount(c.amount_after - c.amount_before, &currency))),
    )).collect();
    out.push_str(&view::table(&["When", "What", "Site", "Plan", "num:Every month"], &if rows.is_empty() { view::empty_row(5, "Nothing yet.") } else { rows }));
    let others: Money = all.into_iter().filter(|(c, _)| *c != currency).collect();
    if !others.is_empty() {
        out.push_str(&format!(r#"<p class="hint">In other currencies: {} every month.</p>"#, esc(&amounts(&others))));
    }
    Ok(out)
}

/// `GET /owner/revenue/payments.csv`: every payment and refund, for the books.
pub async fn csv(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let chrome = state.chrome(&headers);
    reply::or_page_or_signin("/owner/signin", &chrome, async {
        let member = auth::staff_with(&state, &headers, pro_core::StaffRole::Admin).await?;
        let list = pro_db::payments::since(&state.db, "").await?;
        let mut text = String::from("\u{feff}Date,Number,Kind,Status,Amount,Tax,Discount,Currency,Name,Company,Country,Tax number,Provider,Provider invoice,Provider payment\r\n");
        for p in &list {
            let to: pro_core::BilledTo = p.billed_to.as_deref().and_then(|b| serde_json::from_str(b).ok()).unwrap_or_default();
            let n = |cents: i64| format!("{}{}.{:02}", if p.is_refund() && cents != 0 { "-" } else { "" }, cents / 100, cents % 100);
            let cells = [
                p.paid_at.clone(), crate::invoices::number(p), p.kind.clone(), p.status.clone(), n(p.amount), n(p.tax), n(p.discount), p.currency.clone(),
                to.name, to.company, to.country, to.tax_id, p.provider.clone(), p.invoice_number.clone().unwrap_or_default(), p.provider_payment_id.clone(),
            ];
            text.push_str(&cells.iter().map(|c| crate::subscribers::cell(c)).collect::<Vec<_>>().join(","));
            text.push_str("\r\n");
        }
        pro_db::audit::record(&state.db, &format!("staff:{}", member.id), "payments.exported", None, None, serde_json::json!({"rows": list.len()})).await;
        Ok(crate::subscribers::file("payments.csv", "text/csv; charset=utf-8", text))
    }.await)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sub(site: &str, provider: &str, status: &str, trial_ends: Option<&str>, created: &str) -> Subscription {
        Subscription {
            id: format!("{site}{provider}"), account_id: "a".into(), tenant_id: Some(site.into()), plan_slug: "starter".into(), provider: provider.into(),
            provider_subscription_id: None, provider_customer_id: None, provider_version: None, status: status.into(), current_period_start: None, current_period_end: None,
            trial_ends_at: trial_ends.map(Into::into), cancel_at_period_end: false, canceled_at: None, past_due_since: None, created_at: created.into(), updated_at: created.into(),
            amount: Some(900), currency: Some("USD".into()), billing_interval: Some("month".into()), coupon: None,
        }
    }

    #[test]
    fn a_trial_counts_once_and_as_paid_when_a_provider_says_so() {
        let subs = [
            sub("a", "manual", "past_due", Some("2026-12-10"), "2026-11-26"),
            sub("a", "polar", "active", None, "2026-12-09"),
            sub("b", "manual", "expired", Some("2026-12-11"), "2026-11-27"),
            sub("c", "manual", "trialing", Some("2027-01-05"), "2026-12-20"),
            // Paid before the trial was over.
            sub("d", "manual", "trialing", Some("2027-01-05"), "2026-12-20"),
            sub("d", "polar", "active", None, "2026-12-21"),
            // Long ago.
            sub("e", "manual", "expired", Some("2026-01-05"), "2025-12-20"),
            // A trial at the provider that is still going.
            sub("f", "polar", "trialing", Some("2027-01-05"), "2026-12-20"),
        ];
        assert_eq!(trials(&subs, "2026-12-26", "2026-10-01"), Trials { running: 2, ended: 3, paying: 2 });
    }
}
