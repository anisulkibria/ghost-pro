//! Vuuut Click, the analytics service next to this platform.
//!
//! `pro_provision::click` keeps the sites and Click in step by itself. Here is
//! what people see of it: how one site stands, on its Settings tab in both
//! dashboards, and all of them on one screen for the owner. The numbers
//! themselves are in the site's own admin, under Analytics.
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::response::Response;
use pro_core::{ProError, Result, StaffRole, Tenant, TenantStatus};
use pro_provision::click;
use std::collections::HashMap;

use crate::console::{self, Tab};
use crate::here::{Here, Side};
use crate::state::AppState;
use crate::view::{self, attr, esc, Flash, PillKind};
use crate::{auth, reply};

/// How Click and one site stand.
#[derive(sqlx::FromRow)]
struct Sync {
    tenant_id: String,
    state: String,
    enabled: i64,
    last_error: Option<String>,
    verification_token: Option<String>,
}

/// Click looks countries up in DB-IP's free file, whose license asks for this.
const CREDIT: &str = r#"Countries: <a href="https://db-ip.com" target="_blank" rel="noopener">IP Geolocation by DB-IP</a>."#;

const COLUMNS: &str = "SELECT tenant_id, state, enabled, last_error, verification_token FROM click_sync";

#[derive(PartialEq, Debug, Clone, Copy)]
enum Stand {
    Counted,
    Closed,
    Connecting,
    Unproven,
    Failed,
    Off,
}

impl Sync {
    fn stand(&self, tenant: &Tenant) -> Stand {
        match self.state.as_str() {
            "dead" => Stand::Failed,
            "waiting_dns" => Stand::Unproven,
            "pending" => Stand::Connecting,
            _ if self.enabled == 0 => Stand::Off,
            _ if tenant.status != TenantStatus::Active => Stand::Closed,
            _ => Stand::Counted,
        }
    }
}

impl Stand {
    fn tint(self) -> &'static str {
        match self {
            Stand::Counted => "green",
            Stand::Connecting | Stand::Unproven => "amber",
            Stand::Failed => "red",
            Stand::Closed | Stand::Off => "slate",
        }
    }
    fn title(self) -> &'static str {
        match self {
            Stand::Counted => "Visitors are counted by Vuuut Click",
            Stand::Closed => "Counting stops while the site is closed",
            Stand::Connecting => "Connecting to Vuuut Click",
            Stand::Unproven => "Vuuut Click waits for a DNS record",
            Stand::Failed => "Vuuut Click could not be reached",
            Stand::Off => "The site counts its own visitors",
        }
    }
    fn kind(self) -> PillKind {
        match self {
            Stand::Counted => PillKind::Ok,
            Stand::Connecting | Stand::Unproven => PillKind::Warn,
            Stand::Failed => PillKind::Bad,
            Stand::Closed | Stand::Off => PillKind::Idle,
        }
    }
    /// The same, in a table.
    fn short(self) -> &'static str {
        match self {
            Stand::Counted => "Counted by Click",
            Stand::Closed => "Site is closed",
            Stand::Connecting => "Connecting",
            Stand::Unproven => "Waits for DNS",
            Stand::Failed => "Not reached",
            Stand::Off => "Counts itself",
        }
    }
}

/// On a site's Settings tab. Nothing where the platform has no Click, or the
/// site is not one to count.
pub async fn part(state: &AppState, tenant: &Tenant, side: Side, can: bool) -> Result<String> {
    if click::Settings::load(&state.config)?.is_none() || !click::is_measured(tenant) || tenant.status == TenantStatus::PendingDeletion {
        return Ok(String::new());
    }
    let Some(sync) = sqlx::query_as::<_, Sync>(&format!("{COLUMNS} WHERE tenant_id = ?"))
        .bind(&tenant.id)
        .fetch_optional(&state.db)
        .await
        .map_err(ProError::internal)?
    else {
        return Ok(String::new());
    };
    let host = crate::own::host_of(state, tenant).await?;
    let stand = sync.stand(tenant);
    let detail = match stand {
        Stand::Counted => format!("Without cookies, and without storing addresses. The report is in the site's admin, under Analytics. {CREDIT}"),
        Stand::Closed => "It goes on by itself when the site opens again.".into(),
        Stand::Connecting => "This takes a minute. The site starts again once when it is done.".into(),
        Stand::Unproven => format!(
            "Add a TXT record at <code>_vuuut-click.{}</code> with the value <code>vuuut-click={}</code>. We look for it every minute.",
            esc(&host),
            esc(sync.verification_token.as_deref().unwrap_or(""))
        ),
        Stand::Failed => esc(sync.last_error.as_deref().unwrap_or("We stopped trying after many attempts.")),
        Stand::Off => "Vuuut Click is switched off for this site. Its admin shows what the site counted itself.".into(),
    };
    let act = |what: &str, label: &str, class: &str, ask: Option<&str>| view::action_button(&format!("{}/click/{what}", side.site(&tenant.id)), label, class, ask);
    let mut buttons = String::new();
    if stand == Stand::Counted {
        buttons.push_str(&format!(
            r#"<a class="btn outlined small" href="{}/vuuut/analytics/" target="_blank" rel="noopener">Open the report</a>"#,
            attr(&state.config.public_origin(&host))
        ));
    }
    if can {
        buttons.push_str(&match stand {
            Stand::Off => act("connect", "Use Vuuut Click", "small", None),
            Stand::Closed | Stand::Connecting => String::new(),
            Stand::Unproven | Stand::Failed => act("retry", "Try again", "outlined small", None),
            Stand::Counted => String::new(),
        });
        if matches!(stand, Stand::Counted | Stand::Unproven | Stand::Failed) {
            buttons.push_str(&act("disconnect", "Switch off", "text small", Some("Switch off Vuuut Click?|The site goes back to counting its own visitors. What Click has counted so far is kept for when you switch it on again.")));
        }
    }
    let mut rows = view::row("chart", stand.tint(), stand.title(), &detail, &buttons);
    if can && stand == Stand::Counted {
        rows.push_str(&view::row(
            "key",
            "slate",
            "The site's key",
            "The site sends its members, sales and newsletters to Click with it. Make a new one if somebody else may have seen the site's files.",
            &act("rotate", "New key", "text small", None),
        ));
    }
    Ok(format!("{}{}", view::section("Analytics"), view::rows(&rows)))
}

/// `POST …/sites/{id}/click/{what}`, in both dashboards.
pub async fn act(State(state): State<AppState>, headers: HeaderMap, side: Side, Path((id, what)): Path<(String, String)>) -> Response {
    let back = format!("{}/settings", side.site(&id));
    let chrome = state.chrome(&headers);
    reply::or_redirect(&back, &chrome, async {
        let here = Here::act(&state, &headers, side, &id, StaffRole::Admin).await?;
        if click::Settings::load(&state.config)?.is_none() || !click::is_measured(&here.tenant) {
            return Err(ProError::BadRequest("Vuuut Click does not count this site.".into()));
        }
        click::action(&state.db, &id, &what).await?;
        here.note(&state, &format!("click.{what}"), serde_json::json!({})).await;
        Ok(reply::redirect_with(&back, Flash::ok(match what.as_str() {
            "disconnect" => "Switched off. The site counts its own visitors in a moment.",
            "connect" => "Switched on. The site is being connected.",
            "rotate" => "The site gets its new key in a moment.",
            _ => "Trying again.",
        })))
    }.await)
}

/// How many sites Click counts, and how many it could not be told about.
pub async fn standing(state: &AppState) -> Result<Option<(bool, String)>> {
    if click::Settings::load(&state.config)?.is_none() {
        return Ok(Some((false, "Not set up".into())));
    }
    let sites = all(state).await?;
    let count = |want: &[Stand]| sites.iter().filter(|(_, s)| want.contains(s)).count();
    let stuck = count(&[Stand::Failed, Stand::Unproven]);
    Ok(Some(if stuck > 0 {
        (false, format!("{stuck} not connected"))
    } else {
        let n = count(&[Stand::Counted]);
        (true, format!("{n} {} counted", if n == 1 { "site" } else { "sites" }))
    }))
}

async fn all(state: &AppState) -> Result<Vec<(Tenant, Stand)>> {
    let known: HashMap<String, Sync> = sqlx::query_as::<_, Sync>(COLUMNS)
        .fetch_all(&state.db)
        .await
        .map_err(ProError::internal)?
        .into_iter()
        .map(|s| (s.tenant_id.clone(), s))
        .collect();
    let mut sites = Vec::new();
    for t in pro_db::tenants::list(&state.db, None, None, 100_000, 0).await? {
        if !click::is_measured(&t) || !matches!(t.status, TenantStatus::Active | TenantStatus::Suspended) {
            continue;
        }
        if let Some(stand) = known.get(&t.id).map(|s| s.stand(&t)) {
            sites.push((t, stand));
        }
    }
    Ok(sites)
}

/// `GET /owner/analytics`.
pub async fn screen(State(state): State<AppState>, headers: HeaderMap, Query(query): Query<HashMap<String, String>>) -> Response {
    let chrome = state.chrome(&headers);
    reply::or_page_or_signin("/owner/signin", &chrome, async {
        let member = auth::staff(&state, &headers).await?;
        let settings = click::Settings::load(&state.config)?;
        let mut body = view::page_head(
            "Analytics",
            "Vuuut Click counts the visitors of your sites. Each site shows its own report in its admin.",
            &settings.as_ref().map(|s| format!(
                r#"<a class="btn outlined" href="{}/owner/signin" target="_blank" rel="noopener">{} Open Vuuut Click</a>"#,
                attr(s.base_url.trim_end_matches('/')),
                view::svg("open")
            )).unwrap_or_default(),
        );
        if let Some(settings) = settings {
            body.push_str(&view::rows(&format!(
                "{}{}",
                view::row("globe", "blue", "The service", &esc(settings.base_url.trim_end_matches('/')), ""),
                if settings.consent_required {
                    view::row("shield", "amber", "Visitors are asked first", "A site without a cookie banner counts nobody. Its banner is under Settings, Cookies in its admin.", "")
                } else {
                    view::row("shield", "green", "Visitors are counted without a cookie", "No address is kept. Somebody who refuses in a site's cookie banner is not counted.", "")
                }
            )));
            let mut rows = String::new();
            for (t, stand) in all(&state).await? {
                rows.push_str(&format!(
                    r#"<tr><td><a class="lead" href="/owner/sites/{id}/settings">{name}</a></td><td class="mono">{host}</td><td>{stand}</td></tr>"#,
                    id = attr(&t.id),
                    name = esc(&t.name),
                    host = esc(&crate::own::host_of(&state, &t).await?),
                    stand = view::status_pill(stand.short(), stand.kind()),
                ));
            }
            if rows.is_empty() {
                rows = view::empty_row(3, "No site is up yet. Demos and staging copies are not counted.");
            }
            body.push_str(&view::section("Sites"));
            body.push_str(&view::table(&["Site", "Address", "Visitors"], &rows));
        } else {
            body.push_str(&view::empty(
                "Vuuut Click is not set up here",
                "Every site counts its own visitors. How to add Click is in NATIVE_CLICK.md, in the program's folder.",
                None,
            ));
        }
        Ok(console::shell(&state, chrome.theme, "Analytics", Tab::Modules, &member, Flash::from_query(&query).as_ref(), &body))
    }.await)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_site_stands_as_the_last_try_left_it() {
        let sync = |state: &str, enabled| Sync { tenant_id: "t".into(), state: state.into(), enabled, last_error: None, verification_token: None };
        let mut t: Tenant = serde_json::from_value(serde_json::json!({
            "id": "t", "slug": "t", "name": "T", "account_id": "a", "plan_slug": "starter", "status": "active", "port": 1,
            "period_start": "", "created_at": "", "updated_at": "", "last_request_at": null, "suspended_at": null, "suspended_reason": null,
            "delete_after": null, "storage_bytes": 0, "notes": null, "billing_mode": "subscription", "purpose": null,
            "complimentary_until": null, "always_on": false, "noindex": false, "labels": "", "theme": "", "setup": "{}",
            "reset_at": null, "support_until": null, "next_wake_at": null, "storage_warned": 0, "staging_of": null
        }))
        .unwrap();
        assert_eq!(sync("synced", 1).stand(&t), Stand::Counted);
        assert_eq!(sync("synced", 0).stand(&t), Stand::Off);
        assert_eq!(sync("pending", 0).stand(&t), Stand::Connecting);
        assert_eq!(sync("waiting_dns", 1).stand(&t), Stand::Unproven);
        assert_eq!(sync("dead", 1).stand(&t), Stand::Failed);
        t.status = TenantStatus::Suspended;
        assert_eq!(sync("synced", 1).stand(&t), Stand::Closed);
    }
}
