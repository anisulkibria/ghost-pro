//! For Vuuut Explore, the public directory of sites: which sites are here.
//!
//! `GET /api/platform/explore`, opened with the key in `explore.key` of
//! `pro.json`. It tells what anybody can see by visiting: the address, the
//! name, the theme and what kind of site it is. Nothing about who owns it, on
//! which plan, or how much it is used.
//!
//! Every site that is up is in the list, the owner's own and the demos too.
//! Whether it is shown is decided over there: a site with a password before it
//! cannot be read, and one whose owner switched Explore off in the CMS says so.
use axum::extract::State;
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::Response;
use pro_core::{ProError, Purpose, Result, Tenant, TenantStatus};
use pro_provision::build::Setup;
use serde_json::{json, Value};

use crate::reply;
use crate::state::AppState;

pub async fn sites(State(state): State<AppState>, client: crate::client_ip::ClientAddr, headers: HeaderMap) -> Response {
    let ip = state.visitor_ip(&headers, client);
    let done: Result<Value> = async {
        let key = state.config.explore.key.trim();
        if key.is_empty() {
            return Err(ProError::NotFound("There is nothing at this address.".into()));
        }
        let tries = crate::throttle::ip_keys("explore", ip, crate::throttle::WALL_IP);
        state.throttle.check(&tries)?;
        let given = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("Bearer ")).unwrap_or("");
        if !pro_core::ids::constant_time_eq(key, given.trim()) {
            state.throttle.count(&tries);
            return Err(ProError::Unauthorized("That key is not right.".into()));
        }
        let mut out = Vec::new();
        for t in pro_db::tenants::list(&state.db, Some(TenantStatus::Active), None, 100_000, 0).await? {
            if let Some(v) = told(&state, &t).await? {
                out.push(v);
            }
        }
        Ok(json!({ "sites": out }))
    }
    .await;
    let mut response = match done {
        Ok(v) => reply::json(StatusCode::OK, v),
        Err(e) => reply::json_error(&e),
    };
    response.headers_mut().insert(header::CACHE_CONTROL, header::HeaderValue::from_static("no-store"));
    response
}

async fn told(state: &AppState, t: &Tenant) -> Result<Option<Value>> {
    let setup: Setup = serde_json::from_str(&t.setup).unwrap_or_default();
    // A copy to try things on, and a site nobody may see before it is paid for.
    if t.is_staging() || setup.pay_first {
        return Ok(None);
    }
    let kind = match t.purpose.filter(|_| t.is_own()) {
        Some(Purpose::Demo) => "demo",
        Some(Purpose::Test) => "test",
        _ => "website",
    };
    let host = crate::own::host_of(state, t).await?;
    Ok(Some(json!({
        "id": t.id, "url": format!("{}/", state.config.public_origin(&host)), "name": t.name,
        "kind": kind, "theme": t.theme, "for": setup.purpose, "created_at": t.created_at,
    })))
}
