//! One site's page in the owner's dashboard, in tabs.
//!
//! The subscriber's page for the same site has the same tabs in the same
//! order, so that somebody being helped and somebody helping are looking at
//! the same thing. This one also has the owner's own actions.
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::response::Response;
use pro_core::{BillingMode, Purpose, Result, Staff, StaffRole, Tenant, TenantStatus};
use pro_provision::build::Setup;
use std::collections::HashMap;

use crate::auth;
use crate::console::{shell, Tab};
use crate::here::{Here, Side};
use crate::own;
use crate::reply;
use crate::state::AppState;
use crate::view::{self, attr, esc, BannerKind, Flash};

#[derive(Clone, Copy, PartialEq)]
pub enum Part {
    Overview,
    Resources,
    Domains,
    Backups,
    Staging,
    Themes,
    Logs,
    Schedule,
    Email,
    Security,
    Database,
    Settings,
    Activity,
}

impl Part {
    pub fn key(self) -> &'static str {
        match self {
            Part::Overview => "",
            Part::Resources => "resources",
            Part::Domains => "domains",
            Part::Backups => "backups",
            Part::Staging => "staging",
            Part::Themes => "themes",
            Part::Logs => "logs",
            Part::Schedule => "schedule",
            Part::Email => "email",
            Part::Security => "security",
            Part::Database => "database",
            Part::Settings => "settings",
            Part::Activity => "activity",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Part::Overview => "Overview",
            Part::Resources => "Resources",
            Part::Domains => "Domains",
            Part::Backups => "Backups",
            Part::Staging => "Staging",
            Part::Themes => "Themes",
            Part::Logs => "Logs",
            Part::Schedule => "Schedule",
            Part::Email => "Email",
            Part::Security => "Security",
            Part::Database => "Database",
            Part::Settings => "Settings",
            Part::Activity => "Activity",
        }
    }
    fn icon(self) -> &'static str {
        match self {
            Part::Overview => "speed",
            Part::Resources => "chart",
            Part::Domains => "globe",
            Part::Backups => "archive",
            Part::Staging => "sites",
            Part::Themes => "palette",
            Part::Logs => "menu",
            Part::Schedule => "clock",
            Part::Email => "mail",
            Part::Security => "shield",
            Part::Database => "dns",
            Part::Settings => "settings",
            Part::Activity => "history",
        }
    }
}

/// The tabs somebody on the staff has.
pub fn parts(member: &Staff) -> Vec<Part> {
    use Part::*;
    let mut all = vec![Overview, Resources, Domains, Backups, Staging, Themes, Logs, Schedule, Email, Security];
    if member.can(StaffRole::Owner) {
        all.push(Database);
    }
    all.extend([Settings, Activity]);
    all
}

/// The bar over a site's page. `base` is that page in this dashboard.
pub fn bar(side: Side, tenant: &Tenant, origin: &str, base: &str, parts: &[Part], now: Part) -> String {
    let (back, icon, tint) = match side {
        Side::Customer => (("Sites", "/dashboard/sites"), "sites", "blue"),
        Side::Owner if tenant.is_own() => (("My sites", "/owner/mine"), "rocket", "pink"),
        Side::Owner => (("Customer sites", "/owner/sites"), "sites", "green"),
    };
    view::AppNav {
        back,
        title: &tenant.name,
        icon,
        tint,
        home: base,
        visit: Some(match tenant.status {
            TenantStatus::Active => Ok(origin),
            TenantStatus::Suspended => Err("Closed"),
            _ => Err("Not up"),
        }),
        items: parts
            .iter()
            .map(|p| (if p.key().is_empty() { base.to_string() } else { format!("{base}/{}", p.key()) }, p.label(), p.icon(), *p == now))
            .collect(),
    }
    .show()
}

macro_rules! part {
    ($name:ident, $part:expr) => {
        pub async fn $name(State(state): State<AppState>, headers: HeaderMap, Path(id): Path<String>, Query(query): Query<HashMap<String, String>>) -> Response {
            page(state, headers, id, query, $part).await
        }
    };
}
part!(overview, Part::Overview);
part!(resources, Part::Resources);
part!(domains, Part::Domains);
part!(backups, Part::Backups);
part!(staging, Part::Staging);
part!(themes, Part::Themes);
part!(logs, Part::Logs);
part!(schedule, Part::Schedule);
part!(email, Part::Email);
part!(settings, Part::Settings);
part!(activity, Part::Activity);

async fn page(state: AppState, headers: HeaderMap, id: String, query: HashMap<String, String>, part: Part) -> Response {
    let chrome = state.chrome(&headers);
    reply::or_page_or_signin("/owner/signin", &chrome, async {
        let member = auth::staff(&state, &headers).await?;
        let tenant = pro_db::tenants::get(&state.db, &id).await?;
        if let Some(to) = crate::staging::to_parent(Side::Owner, &tenant) {
            return Ok(to);
        }
        if crate::building::is_building(&tenant) {
            let mut body = head(&state, &member, &tenant, &tenant.name).await?;
            body.push_str(&crate::building::unfinished(&tenant, Side::Owner, member.can(StaffRole::Admin)));
            if tenant.is_own() && tenant.status == TenantStatus::Failed {
                body.push_str(&delete_row(&tenant));
            }
            let tab = if tenant.is_own() { Tab::Mine } else { Tab::Sites };
            return Ok(shell(&state, chrome.theme, &tenant.name, tab, &member, Flash::from_query(&query).as_ref(), &body));
        }
        let here = Here::staff(Side::Owner, member, tenant);
        let t = &here.tenant;
        let inner = match part {
            Part::Overview => overview_part(&state, &here).await?,
            Part::Resources => crate::resources::site_part(&state, t, &query, &here.base(), here.can(StaffRole::Support)).await?,
            Part::Domains => domains_part(&state, here.can(StaffRole::Admin), t).await?,
            Part::Backups => crate::restores::part(&state, &here).await?,
            Part::Staging => crate::staging::part(&state, &here).await?,
            Part::Themes => crate::site_themes::part(&state, &here).await?,
            Part::Logs => crate::logs::part(&state, t, &here.base(), &query).await?,
            Part::Schedule => crate::site_themes::schedule_part(&state, &here).await?,
            Part::Email => crate::email_usage::card(&state, t, here.can(StaffRole::Admin)).await?,
            Part::Settings => settings_part(&state, here.can(StaffRole::Admin), t).await?,
            Part::Activity => activity_part(&state, t).await?,
            // These two have pages of their own.
            Part::Security | Part::Database => String::new(),
        };
        here.page(&state, &headers, part, &query, &inner).await
    }.await)
}

pub async fn head(state: &AppState, member: &Staff, tenant: &Tenant, title: &str) -> Result<String> {
    let host = own::host_of(state, tenant).await?;
    let origin = state.config.public_origin(&host);
    let whose = if tenant.is_own() {
        format!("<br>{}", esc(tenant.purpose.map(Purpose::label).unwrap_or("Your own site")))
    } else {
        let account = pro_db::accounts::get(&state.db, &tenant.account_id).await?;
        format!(r#"<br>Owned by <a href="/owner/customers/{}">{}</a>"#, attr(&account.id), esc(&account.email))
    };
    let mut out = view::page_head(
        title,
        &format!(
            r#"<a class="mono" href="{origin}" target="_blank" rel="noopener">{address}</a>{whose} {pill}"#,
            origin = attr(&origin),
            address = esc(&state.config.public_authority(&host)),
            pill = own::pill(state, tenant),
        ),
        &if tenant.status.is_routable() {
            let allowed = tenant.allows_support() && member.can(StaffRole::Support);
            format!(
                r#"<a class="btn" href="{admin}" target="_blank" rel="noopener">{icon} Open admin</a>"#,
                admin = if allowed { format!("/owner/sites/{}/open", attr(&tenant.id)) } else { format!("{}/vuuut/", attr(&origin)) },
                icon = view::svg("open"),
            )
        } else {
            String::new()
        },
    );
    if let Some(reason) = tenant.suspended_reason.as_ref().filter(|_| tenant.status == TenantStatus::Suspended) {
        out.push_str(&view::banner(BannerKind::Error, &format!(
            "<strong>Suspended {}:</strong> {}", esc(&view::when(tenant.suspended_at.as_deref())), esc(reason)
        )));
    }
    if tenant.status == TenantStatus::PendingDeletion {
        out.push_str(&view::banner(BannerKind::Warn, &format!(
            "<strong>This site is deleted {}.</strong> {}",
            esc(&view::when(tenant.delete_after.as_deref())),
            if tenant.is_own() && member.can(StaffRole::Admin) {
                view::action_button(&format!("/owner/sites/{}/keep", tenant.id), "Keep it", "small", None)
            } else { String::new() }
        )));
    }
    Ok(out)
}

async fn overview_part(state: &AppState, here: &Here) -> Result<String> {
    let t = &here.tenant;
    let usage = pro_db::usage::latest(&state.db, &t.id).await.unwrap_or(None);
    let live = state.live();
    let plan = live.plan_for(t);
    let mut out = r#"<div class="tiles">"#.to_string();
    out.push_str(&view::metric("Members", &usage.as_ref().map(|u| view::number(u.members)).unwrap_or_else(|| "—".into()), None));
    out.push_str(&view::metric("Posts", &usage.as_ref().map(|u| view::number(u.posts)).unwrap_or_else(|| "—".into()), None));
    out.push_str(&match plan.as_ref().and_then(|p| p.max_storage_bytes) {
        Some(max) => view::meter("Storage", t.storage_bytes, Some(max), pro_core::plans::bytes_display),
        None => view::metric("Storage", &pro_core::plans::bytes_display(t.storage_bytes), None),
    });
    out.push_str(&view::metric("Last visit", &view::when(t.last_request_at.as_deref()), None));
    out.push_str("</div>");

    let mut rows = String::new();
    if t.is_own() {
        rows.push_str(&view::row("check", "green", "Yours", "No plan, no payment and no limits. No billing check ever touches it.", ""));
    } else {
        let sub = pro_db::subscriptions::for_tenant(&state.db, &t.id).await?;
        let detail = match (t.billing_mode, &sub) {
            (BillingMode::Complimentary, _) => match &t.complimentary_until {
                Some(until) => format!("Free of charge, until {}", view::when(Some(until))),
                None => "Free of charge".into(),
            },
            (_, Some(s)) => format!("{} through {}", capital(&s.status.replace('_', " ")), s.provider),
            (_, None) => "No subscription".into(),
        };
        rows.push_str(&view::row("billing", "green", &plan.as_ref().map(|p| p.name.clone()).unwrap_or_else(|| t.plan_slug.clone()), &esc(&detail), ""));
    }
    rows.push_str(&crate::building::brought_row(t));
    if !t.theme.is_empty() {
        let setup = Setup::of(t);
        rows.push_str(&view::row("sites", "pink", &format!("{} theme", if setup.theme_name.is_empty() || !setup.theme_name.eq_ignore_ascii_case(&t.theme) { capital(&t.theme) } else { setup.theme_name.clone() }),
            &esc(&if setup.theme_version.is_empty() { String::new() } else { format!("Built with version {}", setup.theme_version) }), ""));
    }
    let next = if t.always_on {
        "Always on.".to_string()
    } else if state.supervisor.is_running(&t.id) {
        "Running. It goes to sleep when nobody visits.".into()
    } else {
        format!("Asleep. It starts on a visit, or {} for its own work.", view::when(t.next_wake_at.as_deref()))
    };
    let buttons = if here.can(StaffRole::Support) && t.status.is_routable() {
        format!("{}{}",
            view::action_button(&format!("/owner/sites/{}/restart", t.id), "Restart", "outlined small", None),
            if state.supervisor.is_running(&t.id) { view::action_button(&format!("/owner/sites/{}/stop", t.id), "Stop", "text small", None) } else { String::new() })
    } else { String::new() };
    rows.push_str(&view::row("restart", "amber", "Process", &esc(&next), &buttons));
    let last = pro_db::backups::list_for_tenant(&state.db, &t.id, 1).await?.into_iter().next();
    rows.push_str(&view::row("archive", "blue", "Last backup", &esc(&last.map(|b| view::when(Some(&b.created_at))).unwrap_or_else(|| "None yet".into())),
        &format!(r#"<a class="btn outlined small" href="/owner/sites/{}/backups">Backups</a>"#, attr(&t.id))));
    if t.is_demo() && here.can(StaffRole::Admin) {
        rows.push_str(&view::row("replay", "purple", "Clean copy",
            &esc(&format!("Last put back {}.", view::when(t.reset_at.as_deref()))),
            &format!("{}{}",
                view::action_button(&format!("/owner/sites/{}/reset", t.id), "Reset now", "outlined small", Some("Reset this demo?|Everything changed since the clean copy was made is undone, your own changes too.")),
                view::action_button(&format!("/owner/sites/{}/rebuild", t.id), "Rebuild", "text small", Some("Rebuild this demo?|It is made again from the theme and demo content in the library. It is away for a few seconds.")))));
    }
    out.push_str(&view::rows(&rows));
    out.push_str(&crate::health::section(state, here).await?);
    Ok(out)
}

/// An entry of the audit trail in words: `tenant.plan_changed` is
/// “Plan changed”.
pub fn deed(action: &str) -> String {
    match action {
        "account.created" => "Signed up".into(),
        "account.toggled" => "Blocked or unblocked".into(),
        "checkout.started" => "Went to pay".into(),
        "subscription.updated" => "Subscription changed".into(),
        "subscription.attached" => "Subscription attached to a site".into(),
        "subscription.cancelled" => "Subscription cancelled".into(),
        "tenant.created" => "Site created".into(),
        "tenant.deleted" => "Site deleted".into(),
        "tenant.suspended" => "Site suspended".into(),
        "tenant.unsuspended" => "Site opened again".into(),
        "tenant.deletion_scheduled" => "Site set to be deleted".into(),
        "tenant.deletion_cancelled" => "Deletion called off".into(),
        "tenant.admin_opened" => "Staff opened the site’s admin".into(),
        "tenant.database_opened" => "Database opened to look at".into(),
        "tenant.restored" => "Backup put back".into(),
        "tenant.staging_made" => "Staging copy made".into(),
        "tenant.staging_pushed" => "Staging copy put live".into(),
        "tenant.staging_deleted" => "Staging copy deleted".into(),
        "tenant.security_changed" => "Security rules changed".into(),
        "tenant.front_started" => "Began to put the site into another website".into(),
        "tenant.front_cloudflare" => "Worker set up at Cloudflare".into(),
        "tenant.front_on" => "Site moved into another website".into(),
        "tenant.front_folders" => "Folders in the other website changed".into(),
        "tenant.front_key" => "New key for the other website".into(),
        "tenant.front_off" => "Site taken out of the other website".into(),
        "tenant.offered" => "Site offered to somebody else".into(),
        "tenant.changed_hands" => "Site given to somebody else".into(),
        "team.invited" => "Somebody invited to the team".into(),
        "team.joined" => "Somebody joined the team".into(),
        "team.left" => "Somebody left the team".into(),
        "team.removed" => "Somebody removed from the team".into(),
        "team.role_changed" => "Role in the team changed".into(),
        "account.two_step_on" => "Two-step sign-in set up".into(),
        "account.two_step_off" => "Two-step sign-in turned off".into(),
        "account.two_step_reset" => "Two-step sign-in reset by staff".into(),
        "help.asked" => "Asked for help".into(),
        "help.answered" => "Support answered".into(),
        "api.key_made" => "API key made".into(),
        "api.key_removed" => "API key removed".into(),
        "api.hook_added" => "Webhook added".into(),
        "api.hook_removed" => "Webhook removed".into(),
        "tenant.exported" => "File made to take the site away".into(),
        a => {
            let rest = ["tenant.", "account.", "subscription."].iter().find_map(|p| a.strip_prefix(p)).unwrap_or(a);
            capital(&rest.replace(['.', '_'], " "))
        }
    }
}

pub fn capital(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
}

async fn domains_part(state: &AppState, can: bool, t: &Tenant) -> Result<String> {
    let domains = pro_db::domains::list_for_tenant(&state.db, &t.id).await?;
    let rows: String = domains
        .iter()
        .map(|d| format!(
            r#"<tr><td class="wrap"><a class="lead mono" href="/owner/domains/{id}">{domain}</a>{primary}{leads}</td><td>{status}</td><td class="muted">{kind}</td><td class="muted">{checked}</td><td class="muted wrap">{error}</td></tr>"#,
            id = attr(&d.id),
            leads = crate::www::leads_to(d, &domains),
            domain = esc(&d.domain),
            primary = if d.is_primary { r#" <span class="chip tonal">Primary</span>"# } else { "" },
            status = if t.status.serves_public() { view::domain_pill(d.status) } else { view::domain_pill_closed(d.status) },
            kind = if d.kind == pro_core::DomainKind::Subdomain { "Built in" } else { "Own domain" },
            checked = esc(&view::when(d.last_checked_at.as_deref())),
            error = esc(d.last_error.as_deref().unwrap_or("")),
        ))
        .collect();
    let mut out = view::table(&["Domain", "Status", "Type", "Checked", "Last problem"], &if rows.is_empty() { view::empty_row(5, "No addresses on this site.") } else { rows });
    out.push_str(&crate::www::section(&domains, None, can, |d| format!("/owner/domains/{}/www?back=site", d.id), |d| format!("/owner/domains/{}", d.id)));
    if t.status.is_routable() {
        out.push_str(&view::section("Add a domain"));
        out.push_str(&format!(
            r#"<div class="card padded">{}<p class="hint">You then get the DNS records to set, and HTTPS is installed by itself. For a customer, their plan's number of domains applies.</p></div>"#,
            view::form(&format!("/owner/sites/{}/domains", t.id), &format!(
                r#"<div class="inline-form">{}<button class="btn" type="submit">Add</button></div>{}"#,
                view::field_full("domain", "Domain, such as www.example.com", "text", "", None, r#" required autocapitalize="none" spellcheck="false""#),
                crate::www::tick(),
            ))
        ));
    }
    out.push_str(&crate::fronts::row(state, t, &format!("/owner/sites/{}", t.id)).await?);
    Ok(out)
}

async fn activity_part(state: &AppState, t: &Tenant) -> Result<String> {
    let events = pro_db::audit::list(&state.db, Some(&t.id), None, 100, 0).await?;
    let mut names: HashMap<String, String> = HashMap::new();
    let mut rows = String::new();
    for e in &events {
        let who = match e.actor.split_once(':') {
            Some(("staff", id)) => {
                if !names.contains_key(id) {
                    names.insert(id.into(), pro_db::staff::get(&state.db, id).await.map(|s| s.name).unwrap_or_else(|_| "Staff".into()));
                }
                names[id].clone()
            }
            Some(("account", id)) => if id == t.account_id { "The customer" } else { "Somebody in their team" }.into(),
            Some(("key", _)) => "The API".into(),
            Some(("webhook", p)) => format!("Payment message from {p}"),
            _ => "Automatic".into(),
        };
        rows.push_str(&format!(r#"<tr><td class="muted">{}</td><td>{}</td><td class="muted">{}</td></tr>"#,
            esc(&view::when(Some(&e.created_at))), esc(&deed(&e.action)), esc(&who)));
    }
    Ok(view::table(&["When", "What", "Who"], &if rows.is_empty() { view::empty_row(3, "Nothing yet.") } else { rows }))
}

fn delete_row(t: &Tenant) -> String {
    format!("{}{}", view::section("Delete"), view::rows(&view::row("delete", "red", "Delete this site",
        if t.is_demo() { "At once. It can be made again from its theme." } else if t.status == TenantStatus::Failed { "It never came up, so it is removed for good." } else { "Kept for 30 days first, so this can be undone." },
        &view::action_button(&format!("/owner/sites/{}/delete", t.id), "Delete site", "danger small", Some(if t.is_demo() { "Delete this demo?|It can be made again from its theme." } else { "Delete this site?|A site that has been up is kept for 30 days." })))))
}

async fn settings_part(state: &AppState, can: bool, t: &Tenant) -> Result<String> {
    let live = state.live();
    let mut out = String::new();
    let shown = t.is_own() && t.purpose != Some(Purpose::Website);
    out.push_str(&format!(
        r#"<form method="post" action="/owner/sites/{id}/options"><div class="card padded">{name}{labels}</div>
<div class="card"><div class="rows settings">{always}{noindex}</div></div><button class="btn" type="submit"{off}>Save</button></form>"#,
        id = attr(&t.id),
        name = view::field("name", "Name in the dashboard", "text", &t.name, None, true),
        labels = view::field("labels", "Labels, separated by commas", "text", &t.labels, None, false),
        always = own::switch_row("always_on", "Always on", "Never put to sleep, so the first visit is never slow. It keeps using memory.", t.always_on),
        noindex = own::switch_row("noindex", "Hidden from search engines", if shown { "Demos and test sites are always hidden." } else { "Tells search engines to leave this site out." }, t.noindex),
        off = view::flag("disabled", !can),
    ));
    out.push_str(&crate::analytics::part(state, t, Side::Owner, can).await?);
    out.push_str(&crate::versions::settings_part(state, t, &format!("/owner/sites/{}", t.id), can).await?);
    if !can {
        return Ok(out);
    }

    let plans = |chosen: &str| live.plans().iter()
        .map(|p| format!(r#"<option value="{}"{}>{}, {} / {}</option>"#, attr(&p.slug), view::flag("selected", p.slug == chosen), esc(&p.name), esc(&p.price_display()), esc(&p.interval)))
        .collect::<String>();

    if t.is_own() {
        out.push_str(&view::section("Give this site to a customer"));
        out.push_str(&format!(
            r#"<form method="post" action="/owner/sites/{id}/hand-over"><input type="hidden" name="to" value="customer"><div class="card padded">
{email}{name}{plan}{terms}{days}
<p class="hint">{address} If the customer is new, they are sent a link to choose a password.</p>
<button class="btn" type="submit">Hand over</button></div></form>"#,
            id = attr(&t.id),
            address = if t.is_demo() {
                format!("The site stops being a demo and moves to {}. It keeps its content.", esc(&state.config.tenant_host(&t.slug)))
            } else {
                "The site keeps its address, content and admin accounts.".into()
            },
            email = view::field("email", "Customer's email", "email", "", None, true),
            name = view::field("name", "Their name, if they are new", "text", "", None, false),
            plan = view::select("plan", "Plan", &plans(""), None, false),
            terms = view::select("terms", "Payment", r#"<option value="trial">They pay, after a trial</option><option value="free">Free of charge</option>"#, None, false),
            days = view::field_full("days", "Days of the trial, or free days (empty means free for good)", "number", "14", None, r#" min="0" max="3650""#),
        ));
        out.push_str(&delete_row(t));
        return Ok(out);
    }

    out.push_str(&view::section("Plan"));
    out.push_str(&format!(
        r#"<div class="card padded"><form method="post" action="/owner/sites/{id}/plan"><div class="inline-form">{plan}<button class="btn" type="submit">Apply plan</button></div>
<p class="hint">Applying a plan rewrites the site's limits and restarts it. This does not change what the customer is charged.</p></form></div>"#,
        id = attr(&t.id),
        plan = view::select("plan", "Plan", &plans(&t.plan_slug), None, false),
    ));
    out.push_str(&crate::selling::owner_part(state, t, can).await?);
    out.push_str(&view::section("Actions"));
    let mut rows = String::new();
    rows.push_str(&view::row("shield", if t.allows_support() { "green" } else { "slate" }, "Signing in to help",
        if t.allows_support() { "The customer lets support sign in. “Open admin” takes you straight in, and each time is recorded." }
        else { "The customer has not allowed it. They can, for 7 days at a time, under Settings on their site's page." }, ""));
    rows.push_str(&if t.status == TenantStatus::Suspended {
        view::row("check", "green", "Restore this site", "Brings the public site back and reapplies its plan's limits.",
            &view::action_button(&format!("/owner/sites/{}/unsuspend", t.id), "Restore site", "small", None))
    } else {
        format!(
            r#"<div class="row"><span class="ic tint-red">{icon}</span><div class="body" style="flex:1"><span class="title">Suspend</span>
<span class="detail">Closes the public site and leaves the admin reachable, so the owner can still sign in and pay. Nothing is deleted.</span>{form}</div></div>"#,
            icon = view::svg("lock"),
            form = view::form(&format!("/owner/sites/{}/suspend", t.id), &format!(
                r#"<div class="inline-form" style="margin-top:12px">{}<button class="btn danger" type="submit">Suspend</button></div>"#,
                view::field("reason", "Reason (shown to the customer)", "text", "", None, true)
            )),
        )
    });
    rows.push_str(&view::row("person", "purple", "Make it one of your own", "Takes the site off its customer, their plan and all billing. Only while they are not paying for it.",
        &format!(
            r#"<form method="post" action="/owner/sites/{}/hand-over" class="inline"><input type="hidden" name="to" value="me"><details class="confirm"><summary class="btn outlined small">Take over</summary><div class="pop"><p class="pop-title">Take this site over?</p><p>The customer can no longer see it in their dashboard.</p><div><button class="btn small" type="submit">Take over</button></div></div></details></form>"#,
            attr(&t.id)
        )));
    out.push_str(&view::rows(&rows));
    Ok(out)
}
