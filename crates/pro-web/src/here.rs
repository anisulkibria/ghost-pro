//! One handler for both dashboards.
//!
//! Most tools on a site's page are the same for the owner and for the
//! subscriber: the address says whose dashboard it is, and [`Here`] says who is
//! asking, about which site, and that they may.
use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use axum::http::HeaderMap;
use axum::response::Response;
use pro_core::{Need, ProError, Result, Staff, StaffRole, Tenant, TenantStatus};
use std::collections::HashMap;
use std::convert::Infallible;

use crate::auth::{self, Acting};
use crate::owner_site::{self, Part};
use crate::reply;
use crate::state::AppState;
use crate::view::Flash;

/// Which of the two dashboards a request is for.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Side {
    Owner,
    Customer,
}

impl<S: Send + Sync> FromRequestParts<S> for Side {
    type Rejection = Infallible;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> std::result::Result<Self, Infallible> {
        Ok(if parts.uri.path().starts_with("/owner") { Side::Owner } else { Side::Customer })
    }
}

impl Side {
    pub fn site(self, id: &str) -> String {
        match self {
            Side::Owner => format!("/owner/sites/{id}"),
            Side::Customer => format!("/dashboard/sites/{id}"),
        }
    }

    pub fn sign_in(self) -> &'static str {
        match self {
            Side::Owner => "/owner/signin",
            Side::Customer => "/dashboard/signin",
        }
    }
}

enum Who {
    Staff(Staff),
    Account(Box<Acting>),
}

/// Somebody at a site they may work on.
pub struct Here {
    pub side: Side,
    pub tenant: Tenant,
    who: Who,
}

impl Here {
    /// Let somebody in to look. `role` is what staff need; a subscriber needs
    /// the site to be theirs.
    pub async fn look(state: &AppState, headers: &HeaderMap, side: Side, id: &str, role: StaffRole) -> Result<Here> {
        Self::any(state, headers, side, id, role).await?.not_a_copy()
    }

    fn not_a_copy(self) -> Result<Here> {
        if self.tenant.is_staging() {
            return Err(ProError::NotFound("No such site.".into()));
        }
        Ok(self)
    }

    /// The same, for a form that changes something.
    pub async fn act(state: &AppState, headers: &HeaderMap, side: Side, id: &str, role: StaffRole) -> Result<Here> {
        auth::require_same_origin(headers, &state.config.host())?;
        Self::with(state, headers, side, id, role, Need::Work).await?.not_a_copy()
    }

    /// A staging copy counts too. It has no page of its own, so this is for
    /// the few things its site's page links to.
    pub async fn any(state: &AppState, headers: &HeaderMap, side: Side, id: &str, role: StaffRole) -> Result<Here> {
        Self::with(state, headers, side, id, role, Need::Look).await
    }

    async fn with(state: &AppState, headers: &HeaderMap, side: Side, id: &str, role: StaffRole, need: Need) -> Result<Here> {
        Ok(match side {
            Side::Owner => {
                let member = auth::staff_with(state, headers, role).await?;
                let tenant = pro_db::tenants::get(&state.db, id).await?;
                Here { side, tenant, who: Who::Staff(member) }
            }
            Side::Customer => {
                let account = auth::account(state, headers, need).await?;
                let tenant = auth::owned_any(state, &account, id).await?;
                Here { side, tenant, who: Who::Account(Box::new(account)) }
            }
        })
    }

    pub fn staff(side: Side, member: Staff, tenant: Tenant) -> Here {
        Here { side, tenant, who: Who::Staff(member) }
    }

    pub fn customer(account: Acting, tenant: Tenant) -> Here {
        Here { side: Side::Customer, tenant, who: Who::Account(Box::new(account)) }
    }

    pub fn is_owner_side(&self) -> bool {
        self.side == Side::Owner
    }

    /// Staff by their role, when sites are open to them. A subscriber may do
    /// everything offered to them; somebody they let in, what they were let
    /// in for.
    pub fn can(&self, role: StaffRole) -> bool {
        match &self.who {
            Who::Staff(s) => s.may_change(pro_core::Area::Sites, role),
            Who::Account(a) => a.role_at(&self.tenant.id).is_some_and(|r| r.may(Need::Work)),
        }
    }

    /// Who did it, for the audit trail.
    pub fn actor(&self) -> String {
        match &self.who {
            Who::Staff(s) => format!("staff:{}", s.id),
            Who::Account(a) => a.actor(),
        }
    }

    pub fn email(&self) -> &str {
        match &self.who {
            Who::Staff(s) => &s.email,
            Who::Account(a) => &a.me.email,
        }
    }

    pub fn id(&self) -> &str {
        &self.tenant.id
    }

    /// The site's page in this dashboard.
    pub fn base(&self) -> String {
        self.side.site(&self.tenant.id)
    }

    /// Refuse what only makes sense on a site that is up.
    pub fn is_up(&self) -> Result<()> {
        match self.tenant.status {
            TenantStatus::Active => Ok(()),
            _ => Err(ProError::BadRequest("This site has to be up for that.".into())),
        }
    }

    pub async fn note(&self, state: &AppState, action: &str, detail: serde_json::Value) {
        pro_db::audit::record(&state.db, &self.actor(), action, Some(&self.tenant.id), Some(&self.tenant.account_id), detail).await;
    }

    /// `inner` on the site's page, under its name and tabs.
    pub async fn page(&self, state: &AppState, headers: &HeaderMap, part: Part, query: &HashMap<String, String>, inner: &str) -> Result<Response> {
        let theme = state.chrome(headers).theme;
        let flash = Flash::from_query(query);
        let site = &self.tenant;
        let origin = state.config.public_origin(&crate::own::host_of(state, site).await?);
        match &self.who {
            Who::Staff(member) => {
                let bar = owner_site::bar(self.side, site, &origin, &self.base(), &owner_site::parts(member), part);
                let body = format!("{bar}{}{inner}", owner_site::head(state, member, site, part.label()).await?);
                let tab = if site.is_own() { crate::console::Tab::Mine } else { crate::console::Tab::Sites };
                Ok(crate::console::shell(state, theme, &site.name, tab, member, flash.as_ref(), &body))
            }
            Who::Account(account) => {
                let bar = owner_site::bar(self.side, site, &origin, &self.base(), &crate::dashboard::PARTS, part);
                let can = self.can(StaffRole::Support);
                let mut body = format!("{bar}{}{inner}", crate::dashboard::site_head(state, site, can, part.label()).await?);
                if !can {
                    body = crate::view::freeze(&body);
                }
                Ok(crate::dashboard::shell(state, theme, &site.name, crate::dashboard::Tab::Sites, account, flash.as_ref(), &body))
            }
        }
    }
}

/// A page's tail: the page, the sign-in form, or an error page.
pub fn page_or_sign_in(state: &AppState, headers: &HeaderMap, side: Side, result: Result<Response>) -> Response {
    reply::or_page_or_signin(side.sign_in(), &state.chrome(headers), result)
}

/// The fields of a form, whatever they are.
pub struct Fields(Vec<(String, String)>);

impl Fields {
    pub fn parse(body: &str) -> Self {
        Self(form_urlencoded::parse(body.as_bytes()).into_owned().collect())
    }
    pub fn from<const N: usize>(fields: [(&str, String); N]) -> Self {
        Self(fields.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
    }
    /// Trimmed, and empty when it was not sent.
    pub fn get(&self, name: &str) -> String {
        self.0.iter().find(|(k, _)| k == name).map(|(_, v)| v.trim().to_string()).unwrap_or_default()
    }
    /// As it was typed, for a password.
    pub fn raw(&self, name: &str) -> String {
        self.0.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone()).unwrap_or_default()
    }
    pub fn has(&self, name: &str) -> bool {
        self.0.iter().any(|(k, _)| k == name)
    }
}
