//! The people who pay: a list that answers questions, and everything known
//! about each of them.
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap};
use axum::response::{IntoResponse, Response};
use axum::Form;
use pro_core::plans::bytes_display;
use pro_core::suspension::AWAITING_PAYMENT;
use pro_core::{Account, BillingMode, ProError, Result, Staff, StaffRole, Subscription, Tenant, TenantStatus};
use pro_db::payments::{self as money, Payment};
use pro_db::subscribers as kept;
use std::collections::{BTreeMap, HashMap};

use crate::auth;
use crate::charts::Range;
use crate::console::{shell, Tab};
use crate::owner_site::{capital, deed};
use crate::reply::{self, redirect_with};
use crate::state::AppState;
use crate::view::{self, attr, esc, BannerKind, Flash, PillKind};

/// An amount as people write it: $19, €12.50, 900 JPY.
pub fn amount(cents: i64, currency: &str) -> String {
    let whole = matches!(currency.to_uppercase().as_str(), "JPY" | "KRW" | "VND" | "CLP" | "ISK" | "XAF" | "XOF");
    let sign = if cents < 0 { "-" } else { "" };
    let n = cents.abs();
    let digits = if whole {
        view::number(n)
    } else if n % 100 == 0 {
        view::number(n / 100)
    } else {
        format!("{}.{:02}", view::number(n / 100), n % 100)
    };
    match currency.to_uppercase().as_str() {
        "USD" => format!("{sign}${digits}"),
        "EUR" => format!("{sign}€{digits}"),
        "GBP" => format!("{sign}£{digits}"),
        other => format!("{sign}{digits} {other}"),
    }
}

/// Several currencies are never added up into one.
pub fn amounts(net: &BTreeMap<String, i64>) -> String {
    let all: Vec<String> = net.iter().filter(|(_, n)| **n != 0).map(|(c, n)| amount(*n, c)).collect();
    if all.is_empty() { "—".into() } else { all.join(" + ") }
}

fn provider_name(p: &str) -> String {
    if p == "manual" { "by hand".into() } else { capital(p) }
}

// ---------------------------------------------------------------------------
// The list
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Show {
    All,
    Paying,
    TrialEnding,
    Late,
    NearLimit,
    Quiet,
    Unfinished,
    Free,
    Blocked,
}

impl Show {
    const ALL: [Show; 9] = [Show::All, Show::Paying, Show::TrialEnding, Show::Late, Show::NearLimit, Show::Quiet, Show::Unfinished, Show::Free, Show::Blocked];
    fn key(self) -> &'static str {
        match self {
            Show::All => "",
            Show::Paying => "paying",
            Show::TrialEnding => "trial-ending",
            Show::Late => "late",
            Show::NearLimit => "near-limit",
            Show::Quiet => "quiet",
            Show::Unfinished => "unfinished",
            Show::Free => "free",
            Show::Blocked => "blocked",
        }
    }
    fn label(self) -> &'static str {
        match self {
            Show::All => "Everybody",
            Show::Paying => "Paying",
            Show::TrialEnding => "Trial ends this week",
            Show::Late => "Payment late",
            Show::NearLimit => "Over 80% of a limit",
            Show::Quiet => "No visit in 30 days",
            Show::Unfinished => "Never finished setting up",
            Show::Free => "Free of charge",
            Show::Blocked => "Blocked or leaving",
        }
    }
}

/// One subscriber, with what the list needs.
pub struct Subscriber {
    pub account: Account,
    pub labels: String,
    pub sites: Vec<Tenant>,
    pub subscriptions: Vec<Subscription>,
    pub paid: BTreeMap<String, i64>,
    pub closest: Option<(f64, &'static str)>,
    pub last_visit: Option<String>,
}

impl Subscriber {
    fn is(&self, show: Show) -> bool {
        let month_ago = pro_core::days_from_now(-30);
        let live = || self.sites.iter().filter(|t| t.status == TenantStatus::Active);
        match show {
            Show::All => true,
            Show::Paying => self.subscriptions.iter().any(|s| s.status == "active" && s.provider != "manual"),
            Show::TrialEnding => self.subscriptions.iter().any(|s| {
                s.is_trialing() && s.trial_ends_at.as_deref().is_some_and(|at| at <= pro_core::days_from_now(7).as_str() && !pro_core::has_passed(Some(at)))
            }),
            Show::Late => self.subscriptions.iter().any(|s| s.status == "past_due"),
            Show::NearLimit => self.closest.is_some_and(|(p, _)| p >= 80.0),
            // A site younger than that has not had the time.
            Show::Quiet => live().any(|t| t.created_at < month_ago) && self.last_visit.as_deref().is_none_or(|at| at < month_ago.as_str()),
            Show::Unfinished => {
                !self.account.is_verified()
                    || self.sites.is_empty()
                    || self.sites.iter().all(|t| matches!(t.status, TenantStatus::Failed | TenantStatus::Provisioning) || t.suspended_reason.as_deref() == Some(AWAITING_PAYMENT))
            }
            Show::Free => self.sites.iter().any(|t| t.billing_mode == BillingMode::Complimentary),
            Show::Blocked => !self.account.is_active(),
        }
    }

    /// What they are to the business, in two words or so.
    pub fn standing(&self) -> String {
        let has = |f: &dyn Fn(&Subscription) -> bool| self.subscriptions.iter().any(f);
        let (label, kind) = if self.account.status == "closing" {
            ("Leaving", PillKind::Warn)
        } else if !self.account.is_active() {
            ("Blocked", PillKind::Bad)
        } else if has(&|s| s.status == "past_due") {
            ("Payment late", PillKind::Bad)
        } else if has(&|s| s.status == "active" && s.provider != "manual") {
            ("Paying", PillKind::Ok)
        } else if has(&|s| s.is_trialing()) {
            ("On trial", PillKind::Plain)
        } else if self.is(Show::Free) {
            ("Free", PillKind::Idle)
        } else if !self.account.is_verified() {
            ("Email not confirmed", PillKind::Warn)
        } else {
            ("Not paying", PillKind::Idle)
        };
        view::status_pill(label, kind)
    }
}

/// Everybody, with their sites, subscriptions, payments and usage. Read as
/// whole tables: the questions the list answers go across all of them.
pub async fn everybody(state: &AppState) -> Result<Vec<Subscriber>> {
    let live = state.live();
    let mut sites: HashMap<String, Vec<Tenant>> = HashMap::new();
    for t in pro_db::tenants::list(&state.db, None, None, 100_000, 0).await? {
        if t.status != TenantStatus::Deleted {
            sites.entry(t.account_id.clone()).or_default().push(t);
        }
    }
    let mut subscriptions: HashMap<String, Vec<Subscription>> = HashMap::new();
    for s in pro_db::subscriptions::all(&state.db).await? {
        subscriptions.entry(s.account_id.clone()).or_default().push(s);
    }
    let last = pro_db::usage::latest_all(&state.db).await?;
    let over = pro_db::overuse::all(&state.db).await?;
    let mut paid = money::totals(&state.db).await?;
    let mut labels = kept::labels(&state.db).await?;
    Ok(pro_db::accounts::list(&state.db, None, 100_000, 0)
        .await?
        .into_iter()
        .map(|account| {
            let sites = sites.remove(&account.id).unwrap_or_default();
            let closest = sites
                .iter()
                .filter(|t| t.status == TenantStatus::Active)
                .filter_map(|t| crate::usage::closest(&crate::usage::limits(t, live.plan_for(t).as_ref(), last.get(&t.id), over.get(&(t.id.clone(), "traffic".to_string())).map(|o| o.used).unwrap_or(0))))
                .max_by(|a, b| a.0.total_cmp(&b.0));
            Subscriber {
                closest,
                last_visit: sites.iter().filter_map(|t| t.last_request_at.clone()).max(),
                labels: labels.remove(&account.id).unwrap_or_default(),
                subscriptions: subscriptions.remove(&account.id).unwrap_or_default(),
                paid: paid.remove(&account.id).unwrap_or_default(),
                sites,
                account,
            }
        })
        .collect())
}

/// What was asked for in the address: which, containing what, in what order.
struct Asked {
    show: Show,
    words: String,
    sort: String,
}

impl Asked {
    fn of(query: &HashMap<String, String>) -> Self {
        let get = |k: &str| query.get(k).map(|v| v.trim().to_string()).unwrap_or_default();
        let show = get("show");
        Self { show: Show::ALL.into_iter().find(|s| s.key() == show).unwrap_or(Show::All), words: get("q"), sort: get("sort") }
    }
    fn query(&self, show: Show) -> String {
        let mut out = form_urlencoded::Serializer::new(String::new());
        for (k, v) in [("show", show.key()), ("q", &self.words), ("sort", &self.sort)] {
            if !v.is_empty() {
                out.append_pair(k, v);
            }
        }
        out.finish()
    }
    fn from(&self, mut all: Vec<Subscriber>) -> Vec<Subscriber> {
        let words: Vec<String> = self.words.split_whitespace().map(str::to_lowercase).collect();
        all.retain(|s| {
            let sites = s.sites.iter().map(|t| format!("{} {}", t.name, t.slug)).collect::<Vec<_>>().join(" ");
            let text = format!("{} {} {} {sites}", s.account.email, s.account.name, s.labels).to_lowercase();
            s.is(self.show) && words.iter().all(|w| text.contains(w))
        });
        match self.sort.as_str() {
            "paid" => all.sort_by_key(|s| std::cmp::Reverse(s.paid.values().sum::<i64>())),
            "usage" => all.sort_by(|a, b| b.closest.map_or(0.0, |c| c.0).total_cmp(&a.closest.map_or(0.0, |c| c.0))),
            "storage" => all.sort_by_key(|s| std::cmp::Reverse(s.sites.iter().map(|t| t.storage_bytes).sum::<i64>())),
            "name" => all.sort_by_key(|s| s.account.email.to_lowercase()),
            // As they come: newest first.
            _ => {}
        }
        all
    }
}

/// The lists there always are, as a search and a name.
pub fn groups() -> Vec<(String, &'static str)> {
    Show::ALL.iter().filter(|s| **s != Show::Blocked).map(|s| (if s.key().is_empty() { String::new() } else { format!("show={}", s.key()) }, s.label())).collect()
}

/// Everybody a search of this screen finds, who can still sign in.
pub async fn matching(state: &AppState, search: &str) -> Result<Vec<Account>> {
    let query: HashMap<String, String> = form_urlencoded::parse(search.as_bytes()).into_owned().collect();
    Ok(Asked::of(&query).from(everybody(state).await?).into_iter().map(|s| s.account).filter(|a| a.is_active()).collect())
}

const SHOWN: usize = 100;

pub async fn list(State(state): State<AppState>, headers: HeaderMap, Query(query): Query<HashMap<String, String>>) -> Response {
    let chrome = state.chrome(&headers);
    reply::or_page_or_signin("/owner/signin", &chrome, async {
        let member = auth::staff(&state, &headers).await?;
        let asked = Asked::of(&query);
        let all = everybody(&state).await?;
        let counts: Vec<(Show, i64)> = Show::ALL.iter().map(|s| (*s, all.iter().filter(|a| a.is(*s)).count() as i64)).collect();
        let found = asked.from(all);
        let page: usize = query.get("page").and_then(|p| p.parse().ok()).unwrap_or(1).max(1);
        let pages = found.len().div_ceil(SHOWN).max(1);

        let mut out = view::page_head(
            "Customers",
            &format!("{} shown", view::number(found.len() as i64)),
            &format!(r#"<a class="btn outlined" href="/owner/customers.csv?{}">{} Download as CSV</a>"#, attr(&asked.query(asked.show)), view::svg("download")),
        );
        out.push_str(&view::seg_bar(&counts.iter().filter(|(s, n)| *n > 0 || matches!(s, Show::All | Show::Paying | Show::Late | Show::TrialEnding) || *s == asked.show)
            .map(|(s, n)| (format!("/owner/customers?{}", asked.query(*s)), s.label().to_string(), Some(*n), *s == asked.show)).collect::<Vec<_>>()));
        let saved = kept::filters(&state.db).await?;
        if !saved.is_empty() {
            let chips: String = saved.iter().map(|(id, name, q)| format!(
                r#"<span class="saved"><a class="seg" href="/owner/customers?{}">{}</a>{}</span>"#, attr(q), esc(name),
                if member.can(StaffRole::Support) { format!(r#"<form method="post" action="/owner/customers/lists/{}/remove"><button class="btn text small" type="submit" aria-label="Remove the list {}">Remove</button></form>"#, attr(id), attr(name)) } else { String::new() },
            )).collect();
            out.push_str(&format!(r#"<div class="seg-bar"><span class="muted small">Saved lists</span>{chips}</div>"#));
        }
        let sorts: String = [("", "Newest first"), ("paid", "Paid the most"), ("usage", "Closest to a limit"), ("storage", "Most storage"), ("name", "By email")]
            .iter().map(|(v, l)| format!(r#"<option value="{v}"{}>{l}</option>"#, view::flag("selected", *v == asked.sort))).collect();
        out.push_str(&format!(
            r#"<form method="get" action="/owner/customers" class="search" role="search">{glyph}<input type="hidden" name="show" value="{show}">
<input type="search" name="q" value="{words}" placeholder="Search by email, name, label or site" aria-label="Search by email, name, label or site">{sort}
<button class="btn tonal" type="submit">Search</button></form>"#,
            glyph = view::svg("search"), show = attr(asked.show.key()), words = attr(&asked.words), sort = view::selbox("sort", &sorts, false, "Order"),
        ));

        let rows: String = found.iter().skip((page - 1) * SHOWN).take(SHOWN).map(|s| {
            let plans = s.sites.iter().filter(|t| t.billing_mode != BillingMode::Internal).map(|t| state.live().plan_for(t).map(|p| p.name).unwrap_or_else(|| t.plan_slug.clone())).collect::<std::collections::BTreeSet<_>>();
            format!(
                r#"<tr><td><a class="lead" href="/owner/customers/{id}">{email}</a><span class="sub">{name}{labels}</span></td><td>{standing}</td><td>{plans}</td><td class="num">{sites}</td><td class="num">{paid}</td><td>{closest}</td><td class="muted">{seen}</td><td class="muted">{joined}</td></tr>"#,
                id = attr(&s.account.id),
                email = esc(&s.account.email),
                name = esc(&s.account.name),
                labels = if s.labels.is_empty() { String::new() } else { format!(" ({})", esc(&s.labels)) },
                standing = s.standing(),
                plans = esc(&plans.into_iter().collect::<Vec<_>>().join(", ")),
                sites = view::number(s.sites.len() as i64),
                paid = if member.sees(pro_core::Area::Money) { esc(&amounts(&s.paid)) } else { "—".into() },
                closest = s.closest.filter(|(p, _)| *p >= 1.0).map(|(p, what)| format!("{p:.0}% {}", esc(&what.to_lowercase()))).unwrap_or_else(|| "—".into()),
                seen = esc(&view::when(s.last_visit.as_deref())),
                joined = esc(&view::when(Some(&s.account.created_at))),
            )
        }).collect();
        out.push_str(&if rows.is_empty() {
            view::empty("Nobody here", "No customer matches this list.", None)
        } else {
            view::table(&["Customer", "Standing", "Plan", "num:Sites", "num:Paid", "Closest limit", "Last visit", "Joined"], &rows)
        });
        if pages > 1 {
            let link = |n: usize, label: &str| format!(r#"<a class="btn outlined small" href="/owner/customers?{}&amp;page={n}">{label}</a>"#, attr(&asked.query(asked.show)));
            out.push_str(&format!(r#"<div class="pager">{}<span class="muted">Page {page} of {pages}</span>{}</div>"#,
                if page > 1 { link(page - 1, "Previous") } else { String::new() }, if page < pages { link(page + 1, "Next") } else { String::new() }));
        }
        let now = asked.query(asked.show);
        if member.can(StaffRole::Support) && !now.is_empty() && !saved.iter().any(|(_, _, q)| *q == now) {
            out.push_str(&format!(
                r#"<div class="card padded"><form method="post" action="/owner/customers/lists"><input type="hidden" name="query" value="{}"><div class="inline-form">{}<button class="btn outlined" type="submit">Save</button></div><p class="hint">Keeps this search and order as a link at the top, for all staff.</p></form></div>"#,
                attr(&now), view::field("name", "Save this list as", "text", "", None, true),
            ));
        }
        Ok(shell(&state, chrome.theme, "Customers", Tab::Customers, &member, Flash::from_query(&query).as_ref(), &out))
    }.await)
}

/// A cell for a spreadsheet. One that starts with `=` would be run as a
/// formula, and customers choose their own names.
pub fn cell(text: &str) -> String {
    let risky = text.starts_with(['=', '+', '-', '@', '\t', '\r']) && text.parse::<f64>().is_err();
    format!("\"{}{}\"", if risky { "'" } else { "" }, text.replace('"', "\"\""))
}

pub async fn csv(State(state): State<AppState>, headers: HeaderMap, Query(query): Query<HashMap<String, String>>) -> Response {
    let chrome = state.chrome(&headers);
    reply::or_page_or_signin("/owner/signin", &chrome, async {
        let member = auth::staff_with(&state, &headers, StaffRole::Support).await?;
        let found = Asked::of(&query).from(everybody(&state).await?);
        let mut out = String::from("\u{feff}Email,Name,Labels,Email confirmed,Status,Sites,Plans,Paid,Closest limit,Percent,Last visit,Joined\r\n");
        for s in &found {
            let plans = s.sites.iter().map(|t| t.plan_slug.clone()).collect::<std::collections::BTreeSet<_>>().into_iter().collect::<Vec<_>>().join(", ");
            let row = [
                s.account.email.clone(), s.account.name.clone(), s.labels.clone(),
                if s.account.is_verified() { "yes" } else { "no" }.into(), s.account.status.clone(), s.sites.len().to_string(), plans,
                if s.paid.is_empty() || !member.sees(pro_core::Area::Money) { String::new() } else { amounts(&s.paid) },
                s.closest.map(|c| c.1.to_string()).unwrap_or_default(), s.closest.map(|c| format!("{:.0}", c.0)).unwrap_or_default(),
                s.last_visit.clone().unwrap_or_default(), s.account.created_at.clone(),
            ];
            out.push_str(&row.iter().map(|c| cell(c)).collect::<Vec<_>>().join(","));
            out.push_str("\r\n");
        }
        pro_db::audit::record(&state.db, &format!("staff:{}", member.id), "account.list_downloaded", None, None, serde_json::json!({"rows": found.len()})).await;
        Ok(file("customers.csv", "text/csv; charset=utf-8", out))
    }.await)
}

pub fn file(name: &str, kind: &'static str, body: impl Into<axum::body::Body>) -> Response {
    ([
        (header::CONTENT_TYPE, kind.to_string()),
        (header::CONTENT_DISPOSITION, format!(r#"attachment; filename="{name}""#)),
        (header::CACHE_CONTROL, "private, no-store".into()),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff".into()),
    ], body.into()).into_response()
}

pub async fn save_list(State(state): State<AppState>, headers: HeaderMap, Form(form): Form<HashMap<String, String>>) -> Response {
    let chrome = state.chrome(&headers);
    // Only what this list itself writes is kept, never a pasted address.
    let given: HashMap<String, String> = form_urlencoded::parse(form.get("query").map(String::as_str).unwrap_or("").as_bytes()).into_owned().collect();
    let asked = Asked::of(&given);
    let query = asked.query(asked.show);
    let back = format!("/owner/customers?{query}");
    reply::or_redirect(&back, &chrome, async {
        auth::require_same_origin(&headers, &state.config.host())?;
        auth::staff_with(&state, &headers, StaffRole::Support).await?;
        kept::save_filter(&state.db, form.get("name").map(String::as_str).unwrap_or(""), &query).await?;
        Ok(redirect_with(&back, Flash::ok("Saved.")))
    }.await)
}

pub async fn remove_list(State(state): State<AppState>, headers: HeaderMap, Path(id): Path<String>) -> Response {
    let chrome = state.chrome(&headers);
    reply::or_redirect("/owner/customers", &chrome, async {
        auth::require_same_origin(&headers, &state.config.host())?;
        auth::staff_with(&state, &headers, StaffRole::Support).await?;
        kept::remove_filter(&state.db, &id).await?;
        Ok(redirect_with("/owner/customers", Flash::ok("Removed. The customers in it are as they were.")))
    }.await)
}

// ---------------------------------------------------------------------------
// One subscriber
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
enum Part {
    Overview,
    Usage,
    Payments,
    History,
    Manage,
}

/// The account behind the owner's own sites is not a customer.
async fn customer(state: &AppState, id: &str) -> Result<Account> {
    let account = pro_db::accounts::get(&state.db, id).await?;
    if account.id == pro_db::accounts::house(&state.db).await?.id || account.status == "deleted" {
        return Err(ProError::NotFound("No such customer.".into()));
    }
    Ok(account)
}

macro_rules! part {
    ($name:ident, $part:expr) => {
        pub async fn $name(State(state): State<AppState>, headers: HeaderMap, Path(id): Path<String>, Query(query): Query<HashMap<String, String>>) -> Response {
            page(state, headers, id, query, $part).await
        }
    };
}
part!(overview, Part::Overview);
part!(usage, Part::Usage);
part!(payments, Part::Payments);
part!(history, Part::History);
part!(manage, Part::Manage);

async fn page(state: AppState, headers: HeaderMap, id: String, query: HashMap<String, String>, part: Part) -> Response {
    let chrome = state.chrome(&headers);
    reply::or_page_or_signin("/owner/signin", &chrome, async {
        let member = auth::staff(&state, &headers).await?;
        let account = customer(&state, &id).await?;
        let tenants = pro_db::tenants::list_for_account(&state.db, &account.id).await?;
        let base = format!("/owner/customers/{}", account.id);
        let shown = [("", "Overview", "speed", Part::Overview), ("/usage", "Usage", "chart", Part::Usage), ("/payments", "Payments", "billing", Part::Payments), ("/history", "History", "history", Part::History), ("/manage", "Manage", "settings", Part::Manage)];
        let title = shown.iter().find(|(.., p)| *p == part).map_or("Overview", |(_, label, ..)| label);
        let mut out = view::AppNav {
            back: ("Customers", "/owner/customers"),
            title: if account.name.is_empty() { &account.email } else { &account.name },
            icon: "person",
            tint: "purple",
            home: &base,
            visit: None,
            items: shown.into_iter().filter(|(.., p)| *p != Part::Payments || member.sees(pro_core::Area::Money))
                .map(|(path, label, icon, p)| (format!("{base}{path}"), label, icon, p == part)).collect(),
        }.show();
        out.push_str(&view::page_head(title, &format!(
            "{}{}",
            esc(&account.email),
            if account.is_verified() { String::new() } else { format!(" {}", view::status_pill("Email not confirmed", PillKind::Warn)) },
        ), &format!(r#"<a class="btn outlined" href="mailto:{}">{} Write to them</a>"#, attr(&account.email), view::svg("mail"))));
        if account.status == "closing" {
            out.push_str(&view::banner(BannerKind::Warn, &format!(
                "<strong>This account is being deleted.</strong> Their details go when the last site has gone, 30 days after it was asked for. {}",
                if member.can(StaffRole::Admin) { view::action_button(&format!("{base}/keep"), "Keep the account", "small", None) } else { String::new() })));
        } else if !account.is_active() {
            out.push_str(&view::banner(BannerKind::Error, "<strong>Blocked.</strong> They cannot sign in. Their sites keep running."));
        }
        out.push_str(&match part {
            Part::Overview => overview_part(&state, &member, &account, &tenants).await?,
            Part::Usage => crate::usage::body(&state, &tenants, Range::from_query(&query), &format!("{base}/usage"), "/owner/sites").await?,
            Part::Payments => payments_part(&state, &member, &account, &tenants).await?,
            Part::History => history_part(&state, &member, &account).await?,
            Part::Manage => manage_part(&state, &member, &account, &tenants).await?,
        });
        Ok(shell(&state, chrome.theme, &account.email, Tab::Customers, &member, Flash::from_query(&query).as_ref(), &out))
    }.await)
}

async fn overview_part(state: &AppState, member: &Staff, a: &Account, tenants: &[Tenant]) -> Result<String> {
    let live = state.live();
    let subs = pro_db::subscriptions::list_for_account(&state.db, &a.id).await?;
    let paid = money::for_account(&state.db, &a.id).await?;
    let there: Vec<&Tenant> = tenants.iter().filter(|t| t.status != TenantStatus::Deleted).collect();
    let mut closest: Option<(f64, &str)> = None;
    let mut last_backups = pro_db::backups::last_per_site(&state.db).await?;
    let reports = pro_db::storage::reports(&state.db).await?;
    let alerts = pro_db::alerts::open(&state.db).await?;
    let mut rows = String::new();
    for t in &there {
        let last = pro_db::usage::latest(&state.db, &t.id).await?;
        if let Some(c) = crate::usage::closest(&crate::usage::limits(t, live.plan_for(t).as_ref(), last.as_ref(), crate::usage::traffic_of(&pro_db::overuse::for_tenant(&state.db, &t.id).await?))) {
            if closest.is_none_or(|was| c.0 > was.0) {
                closest = Some(c);
            }
        }
        let said = reports.get(&t.id);
        let text = |k: &str| said.and_then(|r| r[k].as_str()).unwrap_or("").to_string();
        let apps = said.and_then(|r| r["apps"].as_array()).map(|l| l.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join(", ")).unwrap_or_default();
        let trouble: Vec<&str> = alerts.iter().filter(|x| x.tenant_id == t.id).map(|x| x.message.as_str()).collect();
        rows.push_str(&format!(
            r#"<tr><td><a class="lead" href="/owner/sites/{id}">{name}</a><span class="sub mono">{host}</span></td><td>{pill}{trouble}</td><td>{plan}</td><td>{theme}<span class="sub">{version}</span></td><td class="wrap">{apps}</td><td class="num">{storage}</td><td class="muted">{seen}</td><td class="muted">{backup}</td></tr>"#,
            id = attr(&t.id),
            name = esc(&t.name),
            host = esc(&crate::own::host_of(state, t).await?),
            pill = crate::own::pill(state, t),
            trouble = if trouble.is_empty() { String::new() } else { format!(r#"<span class="sub wrap">{}</span>"#, esc(&trouble.join(" "))) },
            plan = esc(&live.plan_for(t).map(|p| p.name).unwrap_or_else(|| t.plan_slug.clone())),
            theme = esc(&capital(&text("theme"))),
            version = if text("version").is_empty() { "Not asked yet".into() } else { format!("Vuuut {}", esc(&text("version"))) },
            apps = if apps.is_empty() { "—".into() } else { esc(&apps) },
            storage = esc(&bytes_display(t.storage_bytes)),
            seen = esc(&view::when(t.last_request_at.as_deref())),
            backup = esc(&last_backups.remove(&t.id).map(|at| view::when(Some(&at))).unwrap_or_else(|| "None yet".into())),
        ));
    }

    let current: Vec<&Subscription> = subs.iter().filter(|s| s.is_entitled()).collect();
    let mut per_month: BTreeMap<String, i64> = BTreeMap::new();
    for s in &subs {
        *per_month.entry(s.currency.clone().unwrap_or_else(|| "USD".into()).to_uppercase()).or_insert(0) += s.per_month();
    }
    for e in pro_db::extras::for_account(&state.db, &a.id).await? {
        *per_month.entry(e.currency.to_uppercase()).or_insert(0) += e.per_month();
    }
    let next = current.iter().filter(|s| !s.cancel_at_period_end).filter_map(|s| if s.is_trialing() { s.trial_ends_at.clone().map(|d| (d, "trial ends")) } else if s.provider != "manual" { s.current_period_end.clone().map(|d| (d, "renews")) } else { None }).min();
    let ending = current.iter().filter(|s| s.cancel_at_period_end).filter_map(|s| s.current_period_end.clone()).min();
    let mut out = String::from(r#"<div class="tiles">"#);
    if member.sees(pro_core::Area::Money) {
        out.push_str(&view::metric("Paid in all", &amounts(&money::net(&paid)), Some("less refunds")));
        out.push_str(&view::metric("Per month", &amounts(&per_month), Some("price of their plans, before tax")));
    }
    out.push_str(&match (&next, &ending) {
        (Some((at, what)), _) => view::metric("Next", &view::when(Some(at)), Some(what)),
        (None, Some(at)) => view::metric("Next", &view::when(Some(at)), Some("subscription ends")),
        _ => view::metric("Next", "—", Some("nothing to pay")),
    });
    out.push_str(&match closest {
        Some((p, what)) => view::metric("Closest to a limit", &format!("{p:.0}%"), Some(what)),
        None => view::metric("Closest to a limit", "—", None),
    });
    out.push_str("</div>");

    out.push_str(&view::section("Sites"));
    out.push_str(&view::table(&["Site", "Status", "Plan", "Theme", "Apps in use", "num:Storage", "Last visit", "Last backup"],
        &if rows.is_empty() { view::empty_row(8, "They have no site.") } else { rows }));

    let devices = pro_db::sessions::list_for(&state.db, pro_db::sessions::Subject::Account, &a.id).await?;
    out.push_str(&view::section("Profile"));
    let mut rows = String::new();
    rows.push_str(&view::row("mail", if a.is_verified() { "green" } else { "amber" }, &a.email,
        &esc(&match &a.email_verified_at { Some(at) => format!("Confirmed {}", view::when(Some(at))), None => "Not confirmed yet".into() }), ""));
    rows.push_str(&view::row("person", "purple", &format!("Joined {}", view::when(Some(&a.created_at))), &esc(&match &a.last_login_at { Some(at) => format!("Last signed in {}", view::when(Some(at))), None => "Has not signed in again since".into() }), ""));
    rows.push_str(&view::row("shield", "blue", &format!("Signed in on {} device{}", devices.len(), if devices.len() == 1 { "" } else { "s" }),
        &devices.iter().take(5).map(|d| format!("{} from {}, {}", esc(&device(d.user_agent.as_deref())), esc(d.ip.as_deref().unwrap_or("an unknown address")), esc(&view::when(d.last_seen_at.as_deref().or(Some(&d.created_at)))))).collect::<Vec<_>>().join("<br>"), ""));
    let asked = pro_db::help::of_account(&state.db, &a.id).await?;
    if !asked.is_empty() && member.sees(pro_core::Area::Help) {
        let open = asked.iter().filter(|r| r.state == "open").count();
        rows.push_str(&view::row("help", if open > 0 { "amber" } else { "teal" }, &format!("Asked for help {} time{}", asked.len(), if asked.len() == 1 { "" } else { "s" }),
            &if open > 0 { format!("{open} still need{} an answer.", if open == 1 { "s" } else { "" }) } else { "All answered.".into() },
            &format!(r#"<a class="btn outlined small" href="/owner/support?q={}">See them</a>"#, view::urlencode(&a.email))));
    }
    let team = pro_db::team::of_account(&state.db, &a.id).await?;
    if !team.is_empty() {
        rows.push_str(&view::row("people", "pink", &format!("{} in the team", if team.len() == 1 { "One person".into() } else { format!("{} people", team.len()) }),
            &team.iter().map(|m| format!("{}, {}{}", esc(&m.email), m.role.label().to_lowercase(), if m.accepted_at.is_none() { ", invited" } else { "" })).collect::<Vec<_>>().join("<br>"), ""));
    }
    out.push_str(&view::rows(&rows));

    // ---- what staff keep --------------------------------------------------
    let may = member.can(StaffRole::Support);
    out.push_str(&view::section("Notes for staff"));
    let labels = kept::labels(&state.db).await?.remove(&a.id).unwrap_or_default();
    if may {
        out.push_str(&format!(
            r#"<div class="card padded stack"><form method="post" action="/owner/customers/{id}/labels"><div class="inline-form">{labels}<button class="btn outlined" type="submit">Save</button></div></form>
<form method="post" action="/owner/customers/{id}/notes"><label class="field fixed"><textarea name="body" rows="3" maxlength="4000" required></textarea><span>New note</span></label><p class="hint">The customer never sees labels or notes.</p><button class="btn" type="submit">Add note</button></form></div>"#,
            id = attr(&a.id), labels = view::field("labels", "Labels, separated by commas", "text", &labels, None, false),
        ));
    }
    let names = staff_names(state).await?;
    let notes: String = kept::notes(&state.db, &a.id).await?.iter().map(|n| format!(
        r#"<div class="row"><div class="body" style="flex:1"><p class="note">{}</p><span class="detail">{}, {}</span></div><div class="trailing">{}</div></div>"#,
        esc(&n.body).replace('\n', "<br>"),
        esc(names.get(&n.staff_id).map(String::as_str).unwrap_or("Somebody who has left")),
        esc(&view::when(Some(&n.created_at))),
        if may { view::action_button(&format!("/owner/customers/{}/notes/{}/remove", a.id, n.id), "Remove", "text small", None) } else { String::new() },
    )).collect();
    if !notes.is_empty() {
        out.push_str(&view::rows(&notes));
    }
    Ok(out)
}

/// A browser's long name, short: “Safari on Mac”.
pub(crate) fn device(agent: Option<&str>) -> String {
    let a = agent.unwrap_or("");
    let find = |list: &[(&str, &'static str)]| list.iter().find(|(k, _)| a.contains(k)).map(|(_, v)| *v);
    let browser = find(&[("Edg/", "Edge"), ("OPR/", "Opera"), ("Firefox/", "Firefox"), ("Chrome/", "Chrome"), ("Safari/", "Safari")]).unwrap_or("A browser");
    match find(&[("iPhone", "iPhone"), ("iPad", "iPad"), ("Android", "Android"), ("Macintosh", "Mac"), ("Windows", "Windows"), ("Linux", "Linux")]) {
        Some(on) => format!("{browser} on {on}"),
        None => browser.into(),
    }
}

async fn staff_names(state: &AppState) -> Result<HashMap<String, String>> {
    Ok(pro_db::staff::list(&state.db).await?.into_iter().map(|s| (s.id, s.name)).collect())
}

/// Where a payment can be looked at, and given back, at the provider.
fn at_provider(p: &Payment) -> Option<String> {
    let id = view::urlencode(&p.provider_payment_id);
    Some(match p.provider.as_str() {
        "stripe" if p.is_refund() => format!("https://dashboard.stripe.com/payments/{id}"),
        "stripe" => format!("https://dashboard.stripe.com/invoices/{id}"),
        "paddle" if p.is_refund() => return None,
        "paddle" => format!("https://vendors.paddle.com/transactions-v2/{id}"),
        "polar" => "https://polar.sh/dashboard".into(),
        "gumroad" => "https://gumroad.com/customers".into(),
        _ => return None,
    })
}

/// The payments themselves, for both dashboards.
pub fn payment_table(list: &[Payment], sites: &[Tenant], owner: bool) -> String {
    let rows: String = list.iter().map(|p| {
        let what = match (p.is_refund(), p.is_paid()) {
            (true, _) => view::status_pill("Refund", PillKind::Plain),
            (_, true) => view::status_pill("Paid", PillKind::Ok),
            _ => view::status_pill("Failed", PillKind::Bad),
        };
        let site = p.tenant_id.as_ref().and_then(|id| sites.iter().find(|t| t.id == *id)).map(|t| t.name.as_str()).unwrap_or("—");
        let mut links = Vec::new();
        let base = if owner { "/owner/payments" } else { "/dashboard/billing/payments" };
        if p.is_paid() {
            links.push(format!(r#"<a class="btn text small" href="{base}/{}/pdf">PDF</a>"#, attr(&p.id)));
        }
        // Theirs is the one for the tax office, when they are the seller.
        if p.invoice_url.is_some() || (p.is_paid() && !p.is_refund() && matches!(p.provider.as_str(), "polar" | "paddle")) {
            links.push(format!(r#"<a class="btn text small" href="{base}/{}/invoice" target="_blank" rel="noopener">{}’s {}</a>"#, attr(&p.id), esc(&capital(&p.provider)), if p.is_refund() { "receipt" } else { "invoice" }));
        }
        if let Some(url) = at_provider(p).filter(|_| owner) {
            links.push(format!(r#"<a class="btn text small" href="{}" target="_blank" rel="noopener noreferrer">Open in {}</a>"#, attr(&url), esc(&capital(&p.provider))));
        }
        format!(
            r#"<tr><td>{at}<span class="sub">{number}</span></td><td>{what}</td><td>{site}</td><td class="num">{amount}{extra}</td><td class="end">{links}</td></tr>"#,
            at = esc(&pro_core::parse_iso(&p.paid_at).map(|d| d.format("%-d %B %Y").to_string()).unwrap_or_default()),
            number = esc(&if p.number > 0 { format!("No. {}", crate::invoices::number(p)) } else { p.invoice_number.clone().unwrap_or_default() }),
            site = esc(site),
            amount = esc(&amount(if p.is_refund() { -p.amount } else { p.amount }, &p.currency)),
            extra = {
                let mut parts = Vec::new();
                if p.tax > 0 { parts.push(format!("{} tax", amount(p.tax, &p.currency))); }
                if p.discount > 0 { parts.push(format!("{} off", amount(p.discount, &p.currency))); }
                if parts.is_empty() { String::new() } else { format!(r#"<span class="sub">{}</span>"#, esc(&parts.join(", "))) }
            },
            links = links.concat(),
        )
    }).collect();
    view::table(&["Date", "What", "Site", "num:Amount", "end:"], &if rows.is_empty() { view::empty_row(5, "No payments yet.") } else { rows })
}

async fn payments_part(state: &AppState, member: &Staff, a: &Account, tenants: &[Tenant]) -> Result<String> {
    let live = state.live();
    let subs = pro_db::subscriptions::list_for_account(&state.db, &a.id).await?;
    let list = money::for_account(&state.db, &a.id).await?;
    let failed = list.iter().filter(|p| !p.is_paid()).count();
    let back: BTreeMap<String, i64> = list.iter().filter(|p| p.is_refund()).fold(BTreeMap::new(), |mut m, p| { *m.entry(p.currency.clone()).or_insert(0) += p.amount; m });
    let mut out = String::from(r#"<div class="tiles">"#);
    out.push_str(&view::metric("Paid in all", &amounts(&money::net(&list)), Some("less refunds")));
    out.push_str(&view::metric("Payments", &view::number(list.iter().filter(|p| p.is_paid() && !p.is_refund()).count() as i64), None));
    out.push_str(&view::metric("Given back", &amounts(&back), None));
    out.push_str(&view::metric("Failed", &view::number(failed as i64), None));
    out.push_str("</div>");

    out.push_str(&view::section("Subscriptions"));
    let rows: String = subs.iter().map(|s| {
        // One the webhooks could not pin to a site: only a person can say
        // which it pays for.
        let end = if s.tenant_id.is_none() && member.can(StaffRole::Admin) {
            let options: String = tenants.iter().filter(|t| t.status != TenantStatus::Deleted).map(|t| format!(r#"<option value="{}">{}</option>"#, attr(&t.id), esc(&t.name))).collect();
            if options.is_empty() { String::new() } else {
                format!(r#"<form method="post" action="/owner/subscriptions/{}/attach" class="inline" style="gap:6px;align-items:center">{}<button class="btn tonal small" type="submit">Attach</button></form>"#, attr(&s.id), view::selbox("tenant_id", &options, false, "Site"))
            }
        } else { String::new() };
        let plan = live.plan(&s.plan_slug).or_else(|| live.plan_at(&s.plan_slug, 1));
        let when = if s.is_trialing() { format!("Trial ends {}", view::when(s.trial_ends_at.as_deref())) }
            else if s.cancel_at_period_end { format!("Ends {}", view::when(s.current_period_end.as_deref())) }
            else if s.status == "past_due" { format!("Late since {}", view::when(s.past_due_since.as_deref())) }
            else if s.is_entitled() && s.current_period_end.is_some() { format!("Renews {}", view::when(s.current_period_end.as_deref())) }
            else { String::new() };
        format!(
            r#"<tr><td><span class="lead">{plan}</span><span class="sub">{price}</span></td><td>{site}</td><td>{status}<span class="sub">{when}</span></td><td>{provider}<span class="sub mono wrap">{pid}</span></td><td class="muted">{since}</td><td class="end">{end}</td></tr>"#,
            plan = esc(&plan.as_ref().map(|p| p.name.clone()).unwrap_or_else(|| s.plan_slug.clone())),
            price = esc(&match (s.amount, s.billing_interval.as_deref()) {
                (Some(n), Some(every)) => format!("{} / {every}{}", amount(n, s.currency.as_deref().unwrap_or("USD")), s.coupon.as_ref().map(|c| format!(", coupon {c}")).unwrap_or_default()),
                _ => plan.as_ref().map(|p| format!("{} / {}", p.price_display(), p.interval)).unwrap_or_default(),
            }),
            site = esc(s.tenant_id.as_ref().and_then(|id| tenants.iter().find(|t| t.id == *id)).map(|t| t.name.as_str()).unwrap_or("Not attached")),
            status = esc(&capital(&s.status.replace('_', " "))),
            when = esc(&when),
            provider = esc(&capital(&provider_name(&s.provider))),
            pid = esc(s.provider_subscription_id.as_deref().unwrap_or("")),
            since = esc(&view::when(Some(&s.created_at))),
        )
    }).collect();
    out.push_str(&view::table(&["Plan", "Site", "Status", "Through", "Since", "end:"], &if rows.is_empty() { view::empty_row(6, "No subscriptions.") } else { rows }));
    let extras = pro_db::extras::for_account(&state.db, &a.id).await?;
    if !extras.is_empty() {
        out.push_str(&view::section("Extras"));
        let rows: String = extras.iter().map(|e| format!(
            r#"<tr><td class="lead">{}</td><td>{}</td><td>{}</td><td class="num">{}</td><td class="muted">{}</td></tr>"#,
            esc(&if e.name.is_empty() { pro_core::extras::adds_text(pro_core::extras::Kind::parse(&e.kind).unwrap_or(pro_core::extras::Kind::Storage), e.adds) } else { e.name.clone() }),
            esc(tenants.iter().find(|t| t.id == e.tenant_id).map(|t| t.name.as_str()).unwrap_or("—")),
            esc(&if e.is_given() && e.is_on() { "Free of charge".to_string() } else { capital(&e.status.replace('_', " ")) }),
            esc(&if e.is_given() { "—".to_string() } else { format!("{} / {}", amount(e.amount, &e.currency), e.billing_interval) }),
            esc(&view::when(Some(&e.created_at))),
        )).collect();
        out.push_str(&view::table(&["Extra", "Site", "Status", "num:Price", "Since"], &rows));
    }
    out.push_str(&view::section("Payments"));
    out.push_str(&payment_table(&list, tenants, true));
    out.push_str(r#"<p class="hint">Written down as the payment provider reports them, from this version on. Refunds are made at the provider and then appear here.</p>"#);
    Ok(out)
}

/// One line per thing that happened, of every kind, newest first.
async fn history_part(state: &AppState, member: &Staff, a: &Account) -> Result<String> {
    let names = staff_names(state).await?;
    let sites: HashMap<String, String> = pro_db::tenants::list_for_account(&state.db, &a.id).await?.into_iter().map(|t| (t.id, t.name)).collect();
    let mut lines: Vec<(String, String, String, String)> = Vec::new();
    for e in pro_db::audit::for_account(&state.db, &a.id, 500).await? {
        let who = match e.actor.split_once(':') {
            Some(("staff", id)) => names.get(id).cloned().unwrap_or_else(|| "Staff".into()),
            Some(("account", id)) => if id == a.id { "The customer" } else { "Somebody in their team" }.into(),
            Some(("key", _)) => "The API".into(),
            Some(("webhook", p)) => capital(p),
            _ => "Automatic".into(),
        };
        let mut detail: Vec<String> = e.tenant_id.as_ref().and_then(|id| sites.get(id)).cloned().into_iter().collect();
        for k in ["domain", "plan", "status", "reason", "to"] {
            if let Some(v) = e.meta[k].as_str().filter(|v| !v.is_empty()) {
                detail.push(v.replace('_', " "));
            }
        }
        lines.push((e.created_at.clone(), deed(&e.action), detail.join(", "), who));
    }
    for p in if member.sees(pro_core::Area::Money) { money::for_account(&state.db, &a.id).await? } else { Vec::new() } {
        let what = match (p.is_refund(), p.is_paid()) { (true, _) => "Money given back", (_, true) => "Paid", _ => "Payment failed" };
        lines.push((p.paid_at.clone(), what.into(), amount(p.amount, &p.currency), capital(&p.provider)));
    }
    for m in kept::emails(&state.db, &a.id, 200).await? {
        lines.push((m.created_at, if m.problem.is_empty() { "Email sent" } else { "Email not sent" }.into(), if m.problem.is_empty() { m.subject } else { format!("{} ({})", m.subject, m.problem) }, "Automatic".into()));
    }
    for n in kept::notes(&state.db, &a.id).await? {
        lines.push((n.created_at, "Note".into(), n.body, names.get(&n.staff_id).cloned().unwrap_or_else(|| "Staff".into())));
    }
    if !lines.iter().any(|l| l.1 == "Signed up") {
        lines.push((a.created_at.clone(), "Signed up".into(), String::new(), "The customer".into()));
    }
    lines.sort_by(|x, y| y.0.cmp(&x.0));
    lines.truncate(300);
    let rows: String = lines.iter().map(|(at, what, detail, who)| format!(
        r#"<tr><td class="muted at" title="{}">{}</td><td><span class="lead">{}</span></td><td class="wrap">{}</td><td class="muted">{}</td></tr>"#,
        attr(at), esc(&view::when(Some(at))), esc(what), esc(detail), esc(who))).collect();
    Ok(view::table(&["When", "What", "Details", "Who"], &rows))
}

/// The site's own trial or free time can be moved here. A subscription at a
/// payment provider can only be changed there.
fn pays_elsewhere(subs: &[Subscription], t: &Tenant) -> bool {
    subs.iter().any(|s| s.tenant_id.as_deref() == Some(&t.id) && s.provider != "manual" && s.is_entitled())
}

async fn manage_part(state: &AppState, member: &Staff, a: &Account, tenants: &[Tenant]) -> Result<String> {
    if !member.can(StaffRole::Admin) {
        return Ok(view::empty("Only administrators can make changes here", "Ask one, or leave a note on the overview.", None));
    }
    let subs = pro_db::subscriptions::list_for_account(&state.db, &a.id).await?;
    let base = format!("/owner/customers/{}", a.id);
    let there: Vec<&Tenant> = tenants.iter().filter(|t| matches!(t.status, TenantStatus::Active | TenantStatus::Suspended)).collect();
    let mut out = String::new();

    let movable: String = there.iter().filter(|t| !pays_elsewhere(&subs, t)).map(|t| format!(r#"<option value="{}">{}</option>"#, attr(&t.id), esc(&t.name))).collect();
    out.push_str(&view::section("More time"));
    out.push_str(&if movable.is_empty() {
        view::rows(&view::row("clock", "slate", "Nothing to extend", "Their sites are paid for through a payment provider. Change the next payment, give a credit or refund there: Payments has the links.", ""))
    } else {
        format!(
            r#"<div class="card padded"><form method="post" action="{base}/time"><div class="inline-form">{site}{what}{days}<button class="btn" type="submit">Give</button></div>
<p class="hint">Counted from today, or from the end of the time they still have. A site closed for a missing payment opens again.</p></form></div>"#,
            base = attr(&base),
            site = view::select("site", "Site", &movable, None, false),
            what = view::select("what", "What", r#"<option value="trial">Longer trial, then they pay</option><option value="free">Free of charge, then they pay</option><option value="forever">Free of charge for good</option>"#, None, false),
            days = view::field_full("days", "Days", "number", "14", None, r#" min="1" max="3650""#),
        )
    });

    out.push_str(&view::section("Plan, limits and closing a site"));
    out.push_str(&view::rows(&if there.is_empty() { view::row("sites", "slate", "No sites", "There is nothing to change.", "") } else {
        there.iter().map(|t| view::row("sites", if t.status == TenantStatus::Suspended { "red" } else { "green" }, &t.name,
            &esc(&format!("{}{}", state.live().plan_for(t).map(|p| format!("{} plan", p.name)).unwrap_or_default(), if t.status == TenantStatus::Suspended { ", suspended" } else { "" })),
            &format!(r#"<a class="btn outlined small" href="/owner/sites/{}/settings">Change plan or suspend</a>"#, attr(&t.id)))).collect()
    }));

    out.push_str(&crate::site_themes::rights_part(state, &a.id, true).await?);

    out.push_str(&view::section("Account"));
    let mut rows = view::row("download", "blue", "Export their data", "One file with everything this platform knows about them: profile, sites, payments, emails and history. A site’s own content comes with its backup.",
        &format!(r#"<a class="btn outlined small" href="{}/export">Download</a>"#, attr(&base)));
    let active = a.is_active();
    if pro_db::second_steps::who_has(&state.db, pro_db::sessions::Subject::Account).await?.contains(&a.id) {
        rows.push_str(&view::row("key", "amber", "Two-step sign-in is on", "Reset it for somebody who lost their phone and their recovery codes. Make sure it is them first.",
            &view::action_button(&format!("{base}/two-step"), "Reset", "outlined small", Some("Reset their two-step sign-in?|Their password is enough again until they set it up anew. They are signed out, and told by email."))));
    }
    if a.status != "closing" {
        rows.push_str(&view::row(if active { "lock" } else { "check" }, if active { "red" } else { "green" }, if active { "Block" } else { "Unblock" },
            if active { "Signs them out and stops them signing in. Their sites keep running." } else { "They can sign in again." },
            &view::action_button(&format!("{base}/toggle"), if active { "Block" } else { "Unblock" }, if active { "danger small" } else { "small" },
                Some(if active { "Block this customer?|They are signed out at once and cannot sign in until you unblock them." } else { "Unblock this customer?|They can sign in again." }))));
        rows.push_str(&format!(
            r#"<div class="row"><span class="ic tint-red">{icon}</span><div class="body" style="flex:1"><span class="title">Delete the account</span><span class="detail">Their sites close now and are deleted after 30 days, then their name, address and notes go too. Payments stay in the books without a name. Until then you can undo it.</span>
<form method="post" action="{base}/close"><div class="inline-form" style="margin-top:12px">{field}<button class="btn danger" type="submit">Delete</button></div></form></div></div>"#,
            icon = view::svg("delete"), base = attr(&base), field = view::field("email", "Type their email address to confirm", "text", "", None, true),
        ));
    }
    out.push_str(&view::rows(&rows));
    Ok(out)
}

// ---------------------------------------------------------------------------
// Actions
// ---------------------------------------------------------------------------

/// Everything a change here needs: the right person, from this panel, about a
/// real customer.
async fn change(state: &AppState, headers: &HeaderMap, id: &str, role: StaffRole) -> Result<(Account, String)> {
    auth::require_same_origin(headers, &state.config.host())?;
    let member = auth::staff_with(state, headers, role).await?;
    Ok((customer(state, id).await?, format!("staff:{}", member.id)))
}

pub async fn toggle(State(state): State<AppState>, headers: HeaderMap, Path(id): Path<String>) -> Response {
    let chrome = state.chrome(&headers);
    let back = format!("/owner/customers/{id}/manage");
    reply::or_redirect(&back, &chrome, async {
        let (a, actor) = change(&state, &headers, &id, StaffRole::Admin).await?;
        if a.status == "closing" {
            return Err(ProError::BadRequest("This account is being deleted. Keep it first.".into()));
        }
        let block = a.is_active();
        pro_db::accounts::set_status(&state.db, &a.id, if block { "blocked" } else { "active" }).await?;
        if block {
            // Or they stay signed in until the cookie runs out.
            pro_db::sessions::destroy_all(&state.db, pro_db::sessions::Subject::Account, &a.id).await?;
        }
        pro_db::audit::record(&state.db, &actor, if block { "account.blocked" } else { "account.unblocked" }, None, Some(&a.id), serde_json::json!({})).await;
        Ok(redirect_with(&back, Flash::ok(if block { "Customer blocked." } else { "Customer unblocked." })))
    }.await)
}

/// `POST /owner/customers/{id}/two-step`.
pub async fn reset_steps(State(state): State<AppState>, headers: HeaderMap, Path(id): Path<String>) -> Response {
    let chrome = state.chrome(&headers);
    let back = format!("/owner/customers/{id}/manage");
    reply::or_redirect(&back, &chrome, async {
        let (a, actor) = change(&state, &headers, &id, StaffRole::Admin).await?;
        crate::two_step::reset(&state, crate::here::Side::Customer, &a.id, &actor).await?;
        Ok(redirect_with(&back, Flash::ok("Reset. They sign in with their password alone now.")))
    }.await)
}

pub async fn add_note(State(state): State<AppState>, headers: HeaderMap, Path(id): Path<String>, Form(form): Form<HashMap<String, String>>) -> Response {
    let chrome = state.chrome(&headers);
    let back = format!("/owner/customers/{id}");
    reply::or_redirect(&back, &chrome, async {
        let (a, actor) = change(&state, &headers, &id, StaffRole::Support).await?;
        kept::add_note(&state.db, &a.id, actor.trim_start_matches("staff:"), form.get("body").map(String::as_str).unwrap_or("")).await?;
        Ok(redirect_with(&back, Flash::ok("Note added.")))
    }.await)
}

pub async fn remove_note(State(state): State<AppState>, headers: HeaderMap, Path((id, note)): Path<(String, String)>) -> Response {
    let chrome = state.chrome(&headers);
    let back = format!("/owner/customers/{id}");
    reply::or_redirect(&back, &chrome, async {
        let (a, _) = change(&state, &headers, &id, StaffRole::Support).await?;
        kept::remove_note(&state.db, &a.id, &note).await?;
        Ok(redirect_with(&back, Flash::ok("Note removed.")))
    }.await)
}

pub async fn set_labels(State(state): State<AppState>, headers: HeaderMap, Path(id): Path<String>, Form(form): Form<HashMap<String, String>>) -> Response {
    let chrome = state.chrome(&headers);
    let back = format!("/owner/customers/{id}");
    reply::or_redirect(&back, &chrome, async {
        let (a, _) = change(&state, &headers, &id, StaffRole::Support).await?;
        kept::set_labels(&state.db, &a.id, form.get("labels").map(String::as_str).unwrap_or("")).await?;
        Ok(redirect_with(&back, Flash::ok("Labels saved.")))
    }.await)
}

/// A longer trial, or free time.
pub async fn give_time(State(state): State<AppState>, headers: HeaderMap, Path(id): Path<String>, Form(form): Form<HashMap<String, String>>) -> Response {
    let chrome = state.chrome(&headers);
    let back = format!("/owner/customers/{id}/manage");
    reply::or_redirect(&back, &chrome, async {
        let (a, actor) = change(&state, &headers, &id, StaffRole::Admin).await?;
        let get = |k: &str| form.get(k).map(|v| v.trim()).unwrap_or("");
        let t = pro_db::tenants::get(&state.db, get("site")).await?;
        if t.account_id != a.id || t.is_own() {
            return Err(ProError::NotFound("That is not one of their sites.".into()));
        }
        if !matches!(t.status, TenantStatus::Active | TenantStatus::Suspended) {
            return Err(ProError::BadRequest("That site is not up.".into()));
        }
        let subs = pro_db::subscriptions::list_for_account(&state.db, &a.id).await?;
        if pays_elsewhere(&subs, &t) {
            return Err(ProError::BadRequest("They pay for this site through a payment provider. Change the next payment there.".into()));
        }
        let what = get("what");
        let days: i64 = get("days").parse().ok().filter(|d| (1..=3650).contains(d)).ok_or_else(|| ProError::BadRequest("Days must be a number from 1 to 3650.".into()))?;
        let mine = subs.iter().find(|s| s.provider == "manual" && s.tenant_id.as_deref() == Some(&t.id));
        // On top of what they still have.
        let left = match t.billing_mode {
            BillingMode::Complimentary => t.complimentary_until.clone(),
            _ => mine.filter(|s| s.is_trialing()).and_then(|s| s.trial_ends_at.clone()),
        };
        let from = left.as_deref().and_then(pro_core::parse_iso).filter(|d| *d > chrono::Utc::now()).unwrap_or_else(chrono::Utc::now);
        let until = (from + chrono::Duration::days(days)).format("%Y-%m-%dT%H:%M:%SZ").to_string();
        match what {
            "trial" => {
                pro_db::tenants::set_billing_mode(&state.db, &t.id, BillingMode::Subscription).await?;
                match mine {
                    Some(s) => pro_db::subscriptions::extend_trial(&state.db, &s.id, &until).await?,
                    None => {
                        pro_db::subscriptions::upsert(&state.db, pro_db::subscriptions::Upsert {
                            account_id: &a.id, tenant_id: Some(&t.id), plan_slug: Some(&t.plan_slug), provider: "manual",
                            status: Some("trialing"), trial_ends_at: Some(&until), ..Default::default()
                        }).await?;
                    }
                }
            }
            "free" | "forever" => {
                pro_db::subscriptions::close_manual(&state.db, &t.id).await?;
                pro_db::tenants::set_complimentary(&state.db, &t.id, (what == "free").then_some(until.as_str())).await?;
            }
            _ => return Err(ProError::BadRequest("Choose what to give.".into())),
        }
        // Closed for money only: one shut for another reason stays shut.
        if t.is_suspended_for_billing() {
            let plan = state.live().plan_for(&t).ok_or_else(|| ProError::Config("this site's plan is not in the catalogue".into()))?;
            let fresh = pro_db::tenants::get(&state.db, &t.id).await?;
            crate::agent::unsuspend_site(&state, &fresh, &plan).await?;
        }
        pro_db::audit::record(&state.db, &actor, "tenant.time_given", Some(&t.id), Some(&a.id), serde_json::json!({"what": what, "days": days, "until": until})).await;
        let day = pro_core::parse_iso(&until).map(|d| d.format("%-d %B %Y").to_string()).unwrap_or_default();
        Ok(redirect_with(&back, Flash::ok(match what {
            "trial" => format!("The trial of {} runs until {day}.", t.name),
            "free" => format!("{} is free of charge until {day}.", t.name),
            _ => format!("{} is free of charge for good.", t.name),
        })))
    }.await)
}

/// Everything the platform has about one person, for when they ask.
pub async fn export(State(state): State<AppState>, headers: HeaderMap, Path(id): Path<String>) -> Response {
    let chrome = state.chrome(&headers);
    reply::or_page_or_signin("/owner/signin", &chrome, async {
        let member = auth::staff_with(&state, &headers, StaffRole::Admin).await?;
        let a = customer(&state, &id).await?;
        let body = crate::my_account::everything(&state, &a, true).await?;
        pro_db::audit::record(&state.db, &format!("staff:{}", member.id), "account.exported", None, Some(&a.id), serde_json::json!({})).await;
        Ok(file(&format!("customer-{}.json", a.id), "application/json", serde_json::to_string_pretty(&body).map_err(ProError::internal)?))
    }.await)
}

pub async fn close(State(state): State<AppState>, headers: HeaderMap, Path(id): Path<String>, Form(form): Form<HashMap<String, String>>) -> Response {
    let chrome = state.chrome(&headers);
    let back = format!("/owner/customers/{id}/manage");
    reply::or_redirect(&back, &chrome, async {
        let (a, actor) = change(&state, &headers, &id, StaffRole::Admin).await?;
        if !form.get("email").is_some_and(|e| e.trim().eq_ignore_ascii_case(&a.email)) {
            return Err(ProError::BadRequest("Type their email address exactly to confirm.".into()));
        }
        // Money would go on being taken for a site that is gone.
        let subs = pro_db::subscriptions::list_for_account(&state.db, &a.id).await?;
        if let Some(s) = subs.iter().find(|s| s.provider != "manual" && s.is_entitled() && !s.cancel_at_period_end) {
            return Err(ProError::BadRequest(format!("They still have a running subscription at {}. Cancel it there first.", capital(&s.provider))));
        }
        crate::my_account::close(&state, &a, &actor).await?;
        Ok(redirect_with(&format!("/owner/customers/{}", a.id), Flash::ok("Their sites are closed. Everything is deleted in 30 days.")))
    }.await)
}

/// Changed our minds.
pub async fn keep(State(state): State<AppState>, headers: HeaderMap, Path(id): Path<String>) -> Response {
    let chrome = state.chrome(&headers);
    let back = format!("/owner/customers/{id}");
    reply::or_redirect(&back, &chrome, async {
        let (a, actor) = change(&state, &headers, &id, StaffRole::Admin).await?;
        crate::my_account::keep(&state, &a, &actor).await?;
        Ok(redirect_with(&back, Flash::ok("The account and its sites stay.")))
    }.await)
}

/// Part of the hourly housekeeping: accounts whose last site has gone.
pub async fn forget_closed(state: &AppState) -> Result<()> {
    for id in kept::ready_to_forget(&state.db).await? {
        kept::forget(&state.db, &id).await?;
        pro_db::audit::record(&state.db, "system", "account.deleted", None, Some(&id), serde_json::json!({})).await;
        tracing::info!("an account that was closed has been removed");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn money_is_written_the_way_people_write_it() {
        assert_eq!(amount(1900, "usd"), "$19");
        assert_eq!(amount(123_456, "EUR"), "€1,234.56");
        assert_eq!(amount(-1905, "GBP"), "-£19.05");
        assert_eq!(amount(900, "JPY"), "900 JPY");
        assert_eq!(amounts(&BTreeMap::from([("EUR".into(), 100), ("USD".into(), 0)])), "€1");
    }

    #[test]
    fn a_name_is_never_a_formula() {
        assert_eq!(cell("=HYPERLINK(\"x\")"), "\"'=HYPERLINK(\"\"x\"\")\"");
        assert_eq!(cell("-5"), "\"-5\"");
        assert_eq!(cell("Ada"), "\"Ada\"");
    }

    #[test]
    fn a_browser_has_a_short_name() {
        assert_eq!(device(Some("Mozilla/5.0 (Macintosh; Intel Mac OS X) AppleWebKit/605 Version/17 Safari/605")), "Safari on Mac");
        assert_eq!(device(Some("Mozilla/5.0 (Linux; Android 14) Chrome/120 Mobile Safari/537")), "Chrome on Android");
        assert_eq!(device(None), "A browser");
    }
}
