//! The emails customers get by themselves, from the first day to a renewal.
//!
//! Each goes out once, noted before it is sent, and only from a platform on a
//! public address. The owner can switch each off under Notices.
use chrono::{DateTime, Duration, Utc};
use pro_core::{Account, Result, Tenant, TenantStatus};
use pro_mail::templates::about_a_site;
use pro_mail::Message;
use std::collections::HashMap;

use crate::state::AppState;

/// `(key, name, when it goes out)`.
pub const EMAILS: [(&str, &str, &str); 9] = [
    ("welcome", "Welcome", "Once somebody has confirmed their address"),
    ("first-steps", "First steps", "Two days after a site is made. A customer can switch it off for themselves"),
    ("trial-ending", "The trial is ending", "Three days before it ends, and the day before"),
    ("receipt", "Receipt", "For each payment, where the payment provider does not send its own"),
    ("renewal", "A yearly plan renews", "Ten days before"),
    ("limits", "Close to a limit", "At 80% and 100% of storage, emails or traffic"),
    ("backup-late", "No backup lately", "When a site could not be backed up for two days longer than its plan promises"),
    ("suspended", "Trial over, site hidden", "When a trial ends unpaid, and when a site is hidden for it"),
    ("answers", "Support answered", "For each answer to a request"),
];

fn to(state: &AppState, a: &Account, title: &str, paragraphs: &[&str], label: &str, path: &str) -> Message {
    about_a_site(&state.platform_name(), &a.email, &a.name, title, paragraphs, label, &state.url(path))
}

fn welcome(state: &AppState, a: &Account) -> Message {
    to(state, a, &format!("Welcome to {}", state.platform_name()), &[
        "Your account is ready. The next step is your first site: give it a name and an address, and it is there in a few seconds.",
        "Coming from Ghost, WordPress or Substack? Choose “Bring a site from somewhere else” when you make it, and your posts come along.",
        "Write to us from your dashboard, under Support, when something is not clear.",
    ], "Make your first site", "/dashboard/new")
}

/// What is left to do on a new site, the most useful first.
fn first_steps(state: &AppState, a: &Account, t: &Tenant, posts: i64, own_domain: bool, can_have_domain: bool) -> Message {
    let mut steps = Vec::new();
    if posts < 3 {
        steps.push("Write something. Open your site's admin and choose New post. Nobody sees it until you publish.");
    }
    steps.push("Make it look like yours. Under Themes on your site's page you can try another design, and the admin has the colors and the logo.");
    if !own_domain && can_have_domain {
        steps.push("Use your own domain. Add it under Domains, and we show you what to change where you bought it. The certificate comes by itself.");
    }
    steps.push("Let people follow you. Visitors can sign up on your site, and get what you publish by email.");
    let list = steps.iter().take(3).enumerate().map(|(i, s)| format!("{}. {s}", i + 1)).collect::<Vec<_>>();
    let mut paragraphs: Vec<&str> = list.iter().map(String::as_str).collect();
    paragraphs.push("Do not want advice like this? Switch it off under Account in your dashboard.");
    to(state, a, &format!("{}: what to do next", t.name), &paragraphs, "Open your site's page", &format!("/dashboard/sites/{}", t.id))
}

fn trial_ending(state: &AppState, a: &Account, t: &Tenant, days: i64) -> Message {
    let when = if days <= 1 { "tomorrow".to_string() } else { format!("in {days} days") };
    let grace = state.live().dunning_grace_days();
    to(state, a, &format!("The trial of {} ends {when}", t.name), &[
        "Choose a plan to keep it as it is. Your content, members and settings stay the same.",
        &format!("If you do nothing, the site stays online for {grace} more days and is then hidden from visitors. Nothing is deleted."),
    ], "Choose a plan", &format!("/dashboard/billing?site={}", t.id))
}

fn receipt(state: &AppState, a: &Account, amount: &str, payment: &str) -> Message {
    to(state, a, &format!("Receipt for {amount}"), &[
        &format!("We received your payment of {amount}. Thank you."),
        "The receipt is a PDF. For your company's name or tax number on the next one, add them under Billing.",
    ], "Download the receipt", &format!("/dashboard/billing/payments/{payment}/pdf"))
}

fn renewal(state: &AppState, a: &Account, t: &Tenant, plan: &str, amount: &str, on: &str) -> Message {
    to(state, a, &format!("{} renews on {on}", t.name), &[
        &format!("Your {plan} plan is paid by the year. On {on} the next year begins, and {amount} is taken the way you paid before."),
        "You do not have to do anything. To change the plan or to cancel, do it before that day.",
    ], "Look at your plan", &format!("/dashboard/billing?site={}", t.id))
}

fn backup_late(state: &AppState, a: &Account, t: &Tenant, last: &str) -> Message {
    to(state, a, &format!("{} was not backed up lately", t.name), &[
        &format!("The last backup is from {last}. Your site is fine, but something keeps us from making a new copy, and we are looking into it."),
        "To be safe, you can make one yourself under Backups on your site's page. If that does not work, write to us.",
    ], "Open the backups", &format!("/dashboard/sites/{}/backups", t.id))
}

fn day(at: DateTime<Utc>) -> String {
    at.format("%-d %B %Y").to_string()
}

/// Each email with made-up figures, to look at before it goes to anybody.
pub fn preview(state: &AppState, key: &str) -> Option<Message> {
    let a = Account {
        id: "example".into(), email: "ada@example.com".into(), name: "Ada".into(), password_hash: String::new(), status: "active".into(),
        email_verified_at: None, billing_provider: None, billing_customer_id: None, created_at: String::new(), last_login_at: None, billing_details: None, tips: true,
    };
    let t: Tenant = serde_json::from_value(serde_json::json!({
        "id": "example", "slug": "ada", "name": "Ada's Journal", "account_id": "example", "plan_slug": "starter", "status": "active", "port": 0,
        "period_start": "", "created_at": "", "updated_at": "", "storage_bytes": 0, "billing_mode": "subscription", "always_on": false, "noindex": false,
        "labels": "", "theme": "", "setup": "{}", "storage_warned": 0,
    }))
    .ok()?;
    let name = state.platform_name();
    let billing = state.config.billing_url();
    Some(match key {
        "welcome" => welcome(state, &a),
        "first-steps" => first_steps(state, &a, &t, 0, false, true),
        "trial-ending" => trial_ending(state, &a, &t, 3),
        "receipt" => receipt(state, &a, "$19", "example"),
        "renewal" => renewal(state, &a, &t, "Creator", "$190", &day(Utc::now() + Duration::days(10))),
        "limits" => pro_mail::templates::storage_filling(&name, &a.email, &a.name, &t.name, "4.2 GB", "5 GB", false, "", &state.url("/dashboard/sites/example")),
        "backup-late" => backup_late(state, &a, &t, &day(Utc::now() - Duration::days(3))),
        "suspended" => pro_mail::templates::trial_ended(&name, &a.email, &a.name, &t.name, &billing, state.live().dunning_grace_days()),
        "answers" => about_a_site(&name, &a.email, &a.name, "Answer to #1042: The menu is empty", &["Hello Ada, the menu has no links yet. You add them under Navigation in your admin."], "Read and answer", &state.url("/dashboard/support")),
        _ => return None,
    })
}

/// Send one of these, unless the owner switched it off.
pub async fn send(state: &AppState, key: &str, message: Message) {
    if state.live().sends_email(key) {
        state.notify(message).await;
    }
}

/// The same, and never again about this.
async fn once(state: &AppState, key: &str, subject: &str, what: &str, message: Message) -> Result<()> {
    if state.sends_notices() && state.live().sends_email(key) && pro_db::notices::first_time(&state.db, subject, what).await? {
        state.notify(message).await;
    }
    Ok(())
}

/// Somebody confirmed their address.
pub async fn welcomed(state: &AppState, account_id: &str) {
    let done = async {
        let a = pro_db::accounts::get(&state.db, account_id).await?;
        // Not to somebody who changed their address after a year.
        if pro_core::parse_iso(&a.created_at).is_some_and(|at| Utc::now() - at < Duration::days(14)) {
            once(state, "welcome", &a.id, "welcome", welcome(state, &a)).await?;
        }
        Ok::<_, pro_core::ProError>(())
    };
    if let Err(e) = done.await {
        tracing::warn!("could not welcome a customer: {e}");
    }
}

/// A payment came in. Providers that sell in their own name send a receipt
/// themselves, and two are confusing.
pub async fn paid(state: &AppState, provider: &dyn pro_billing::Provider, account_id: &str, payment_id: &str) -> Result<()> {
    if provider.is_seller() {
        return Ok(());
    }
    let Some(p) = pro_db::payments::for_account(&state.db, account_id).await?.into_iter().find(|p| p.provider == provider.name() && p.provider_payment_id == payment_id && !p.is_refund()) else { return Ok(()) };
    if p.is_paid() && p.amount > 0 {
        let a = pro_db::accounts::get(&state.db, account_id).await?;
        once(state, "receipt", &p.id, "receipt", receipt(state, &a, &crate::subscribers::amount(p.amount, &p.currency), &p.id)).await?;
    }
    Ok(())
}

/// Part of the hourly housekeeping.
pub async fn round(state: &AppState) -> Result<()> {
    if !state.sends_notices() {
        return Ok(());
    }
    let (live, now) = (state.live(), Utc::now());
    let mut people: HashMap<String, Account> = HashMap::new();
    let sites = pro_db::tenants::list(&state.db, Some(TenantStatus::Active), None, 100_000, 0).await?;
    let last_backup = pro_db::backups::last_per_site(&state.db).await?;
    let subs = pro_db::subscriptions::all(&state.db).await?;
    for t in sites.iter().filter(|t| !t.is_own() && !t.is_staging()) {
        if !people.contains_key(&t.account_id) {
            people.insert(t.account_id.clone(), pro_db::accounts::get(&state.db, &t.account_id).await?);
        }
        let a = &people[&t.account_id];
        if !a.is_active() {
            continue;
        }
        let age = pro_core::parse_iso(&t.created_at).map(|at| now - at).unwrap_or_default();

        if a.tips && age >= Duration::days(2) && age < Duration::days(6) {
            let posts = pro_db::usage::latest(&state.db, &t.id).await?.map_or(0, |u| u.posts);
            let own_domain = pro_db::domains::count_custom(&state.db, &t.id).await? > 0;
            let can = live.plan_for(t).is_some_and(|p| p.max_custom_domains > 0);
            once(state, "first-steps", &t.id, "first-steps", first_steps(state, a, t, posts, own_domain, can)).await?;
        }

        for s in subs.iter().filter(|s| s.tenant_id.as_deref() == Some(&t.id)) {
            if s.provider == "manual" && s.is_trialing() && t.is_billed() {
                if let Some(end) = s.trial_ends_at.as_deref().and_then(pro_core::parse_iso).filter(|e| *e > now) {
                    // Rounded up: 47 hours are two days to whoever reads it.
                    let days = ((end - now).num_minutes() + 24 * 60 - 1) / (24 * 60);
                    // Of a trial of a few days, only the last is announced.
                    let step = if days <= 1 { 1 } else if days <= 3 && age >= Duration::days(3) { 3 } else { continue };
                    once(state, "trial-ending", &s.id, &format!("trial-{step}-{}", end.format("%Y%m%d")), trial_ending(state, a, t, days)).await?;
                }
            }
            if s.provider != "manual" && s.status == "active" && !s.cancel_at_period_end && s.billing_interval.as_deref() == Some("year") {
                if let Some(end) = s.current_period_end.as_deref().and_then(pro_core::parse_iso).filter(|e| *e > now && *e - now <= Duration::days(10)) {
                    let plan = live.plan_for(t).map(|p| p.name).unwrap_or_else(|| s.plan_slug.clone());
                    let amount = match (s.amount, &s.currency) {
                        (Some(n), Some(c)) => crate::subscribers::amount(n, c),
                        _ => "the price of a year".into(),
                    };
                    once(state, "renewal", &s.id, &format!("renewal-{}", end.format("%Y%m%d")), renewal(state, a, t, &plan, &amount, &day(end))).await?;
                }
            }
        }

        let every = live.plan_for(t).map(|p| p.backup_every()).unwrap_or(24);
        if let Some(at) = last_backup.get(&t.id).and_then(|at| pro_core::parse_iso(at)) {
            if now - at > Duration::hours(every + 48) {
                once(state, "backup-late", &t.id, &format!("backup-{}", at.format("%Y%m%d%H%M")), backup_late(state, a, t, &day(at))).await?;
            }
        }
    }
    pro_db::help::close_quiet(&state.db, live.help_close_days()).await?;
    Ok(())
}
