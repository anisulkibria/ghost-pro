//! Talking to a running site.
//!
//! A site answers the platform at `/.vuuut/platform/…`, on this machine only
//! and only with the secret it was started with (see
//! `pro_core::secret_box::site_secret`). The other half is the CMS's
//! `vuuut_api::platform`.
use chrono::{DateTime, Utc};
use pro_core::{ProError, Result, Tenant};
use serde::Deserialize;
use serde_json::Value;
use std::time::Duration;

use crate::state::AppState;

/// Paths on a site that belong to the platform and never to a visitor.
pub const PRIVATE_PREFIX: &str = "/.vuuut/";

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Status {
    pub version: String,
    /// Work that must not be cut off, in words: “sending a newsletter”.
    pub busy: Vec<String>,
    pub next_work_at: Option<DateTime<Utc>>,
    pub theme: String,
    pub counts: Value,
    /// The apps it uses, in words: “Store”, “Booking”.
    pub apps: Vec<String>,
    pub storage: Value,
    pub email_usage: Value,
    /// Addresses its emails come from.
    pub senders: Vec<String>,
    /// Why its theme cannot be used, if it cannot.
    pub theme_problem: Option<String>,
}

impl Status {
    pub fn count(&self, what: &str) -> i64 {
        self.counts[what].as_i64().unwrap_or(0)
    }
}

/// Ask a running site how it is. Does not start one that is asleep.
pub async fn status(state: &AppState, tenant: &Tenant) -> Result<Status> {
    let response = request(state, tenant, reqwest::Method::GET, "status")?
        .send()
        .await
        .map_err(|_| ProError::Unavailable("The site did not answer.".into()))?;
    if response.status().as_u16() == 404 {
        return Err(ProError::NotFound(
            "This site runs a version of Vuuut that is too old to report on itself.".into(),
        ));
    }
    if !response.status().is_success() {
        return Err(ProError::Unavailable(format!("The site answered {}.", response.status())));
    }
    response
        .json()
        .await
        .map_err(|_| ProError::Unavailable("The site sent an answer that could not be read.".into()))
}

/// A path on the site that signs somebody in, once, within a minute.
pub async fn sign_in_path(state: &AppState, tenant: &Tenant, email: Option<&str>) -> Result<String> {
    let ask = |body: Value| async move {
        let response = request(state, tenant, reqwest::Method::POST, "login")?
            .json(&body)
            .send()
            .await
            .map_err(|_| ProError::Unavailable("The site did not answer.".into()))?;
        let status = response.status().as_u16();
        let body: Value = response.json().await.unwrap_or_default();
        match (status, body["path"].as_str()) {
            (200, Some(path)) if path.starts_with('/') => Ok(path.to_string()),
            (404, _) => Err(ProError::NotFound("nobody to sign in as".into())),
            _ => Err(ProError::Unavailable("The site could not make a sign-in link.".into())),
        }
    };
    if let Some(email) = email {
        // Not on this site's staff under that address: its owner, then.
        match ask(serde_json::json!({ "email": email })).await {
            Err(ProError::NotFound(_)) => {}
            answer => return answer,
        }
    }
    ask(serde_json::json!({})).await
}

/// Read something else a site says about itself, starting it first.
pub async fn read(state: &AppState, tenant: &Tenant, what: &str) -> Result<Value> {
    crate::sleep::wake(state, tenant).await?;
    answer(request(state, tenant, reqwest::Method::GET, what)?).await
}

/// Have a site do something, starting it first.
pub async fn tell(state: &AppState, tenant: &Tenant, what: &str, body: Vec<u8>) -> Result<Value> {
    crate::sleep::wake(state, tenant).await?;
    // A theme of a hundred megabytes has to be unpacked and read.
    answer(request(state, tenant, reqwest::Method::POST, what)?.timeout(Duration::from_secs(120)).body(body)).await
}

async fn answer(request: reqwest::RequestBuilder) -> Result<Value> {
    let response = request.send().await.map_err(|_| ProError::Unavailable("The site did not answer.".into()))?;
    let status = response.status();
    let body: Value = response.json().await.unwrap_or_default();
    match (status.as_u16(), body["error"].as_str()) {
        (200..=299, _) => Ok(body),
        (_, Some(why)) => Err(ProError::BadRequest(why.to_string())),
        (404, _) => Err(ProError::NotFound("This site runs a version of Vuuut that is too old for this. Update it first.".into())),
        _ => Err(ProError::Unavailable(format!("The site answered {status}."))),
    }
}

fn request(
    state: &AppState,
    tenant: &Tenant,
    method: reqwest::Method,
    what: &str,
) -> Result<reqwest::RequestBuilder> {
    let secret = pro_core::secret_box::site_secret(&state.config.data_dir(), &tenant.id)?;
    // The storage figure means reading a whole library's file sizes, which on
    // a cold disk takes a moment.
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .connect_timeout(Duration::from_secs(2))
        .build()
        .map_err(ProError::internal)?;
    Ok(client
        .request(method, format!("http://127.0.0.1:{}{PRIVATE_PREFIX}platform/{what}", tenant.port))
        .header("x-vuuut-platform", secret))
}

/// Measure a site's storage, and tell its owner when it is filling up.
pub async fn measure(state: &AppState, tenant: &Tenant) -> Result<i64> {
    let used = crate::agent::measure(state, tenant).await?;
    let limit = state.live().plan_for(tenant).and_then(|p| p.max_storage_bytes).filter(|m| *m > 0);
    let level = match limit.map(|max| used.saturating_mul(100) / max) {
        Some(percent) if percent >= 100 => 100,
        Some(percent) if percent >= 80 => 80,
        _ => 0,
    };
    if level != tenant.storage_warned {
        pro_db::tenants::set_storage_warned(&state.db, &tenant.id, level).await?;
    }
    // Once on the way up. Dropping below and filling up again tells them again.
    if let (true, Some(max)) = (level > tenant.storage_warned, limit) {
        let account = pro_db::accounts::get(&state.db, &tenant.account_id).await?;
        state
            .notify(pro_mail::templates::storage_filling(
                &state.platform_name(),
                &account.email,
                &account.name,
                &tenant.name,
                &pro_core::plans::bytes_display(used),
                &pro_core::plans::bytes_display(max),
                level == 100,
                &crate::overuse::offer(&state.live(), tenant, pro_core::extras::Kind::Storage),
                &state.url(&format!("/dashboard/sites/{}", tenant.id)),
            ))
            .await;
    }
    Ok(used)
}

/// Keep what a status said about usage, for the screens.
pub async fn remember(state: &AppState, tenant: &Tenant, status: &Status) -> Result<()> {
    let storage = measure(state, tenant).await?;
    let report = serde_json::json!({
        "version": status.version, "theme": status.theme, "counts": status.counts, "apps": status.apps,
    });
    pro_db::storage::save_report(&state.db, &tenant.id, &report).await?;
    if status.email_usage["sent"].is_i64() {
        pro_db::email_usage::record(&state.db, &tenant.id, &status.email_usage).await?;
    }
    pro_db::usage::record(
        &state.db,
        &tenant.id,
        status.count("members"),
        status.count("posts"),
        storage,
        status.email_usage["sent"].as_i64().unwrap_or(0),
    )
    .await
}
