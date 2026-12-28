//! The control plane's own records.
//!
//! Three populations that are easy to confuse, so they are named apart
//! throughout:
//!
//! * **Staff** — the operator and whoever they trust. They run the platform.
//!   That is me-the-host, not a customer. See [`StaffRole`].
//! * **Account** — a paying customer of the platform. Owns tenants.
//! * **Tenant** — one Vuuut site: a directory, a database, a process, one or
//!   more hostnames.
//!
//! A tenant's *own* users — its authors and editors — are not here at all.
//! They live in that tenant's Vuuut database and the platform never reads
//! them. That boundary is the point of the whole design: the control plane
//! knows that a site exists and what plan it is on, and nothing about what is
//! published on it.
use serde::{Deserialize, Serialize};

/// What a member of platform staff may do.
///
/// Ordered, and compared by rank — `Support` is the floor and `Owner` the
/// ceiling — so a check reads `actor.role >= StaffRole::Admin` rather than
/// enumerating every role that passes. A new role added in the middle then
/// does not silently widen an existing check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StaffRole {
    /// Read the console, help a customer, restart a site. Cannot change money
    /// or delete anything.
    Support,
    /// Everything about tenants: plans, suspension, domains, deletion.
    /// Explicitly *not* the payment provider or its credentials.
    Admin,
    /// The platform's owner. The only role that may change how the platform
    /// takes money — which provider is live and the keys behind it — or
    /// promote another member of staff.
    ///
    /// Separated from `Admin` because those two powers are the ones that can
    /// quietly redirect revenue, and that is worth one more deliberate step
    /// even on a platform where the operator is the only person who logs in.
    Owner,
}

impl StaffRole {
    pub fn as_str(self) -> &'static str {
        match self {
            StaffRole::Support => "support",
            StaffRole::Admin => "admin",
            StaffRole::Owner => "owner",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "support" => StaffRole::Support,
            "admin" => StaffRole::Admin,
            "owner" => StaffRole::Owner,
            _ => return None,
        })
    }

    pub fn label(self) -> &'static str {
        match self {
            StaffRole::Support => "Support",
            StaffRole::Admin => "Administrator",
            StaffRole::Owner => "Owner",
        }
    }

    /// Roles an actor may assign, which is everything strictly below their
    /// own plus their own.
    ///
    /// An owner can make another owner; an admin cannot make an owner, which
    /// is what stops the money settings being reachable by promotion.
    pub fn assignable(self) -> Vec<StaffRole> {
        match self {
            StaffRole::Owner => vec![StaffRole::Support, StaffRole::Admin, StaffRole::Owner],
            StaffRole::Admin => vec![StaffRole::Support],
            StaffRole::Support => vec![],
        }
    }
}

/// A member of platform staff.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Staff {
    pub id: String,
    pub email: String,
    pub name: String,
    #[serde(skip_serializing)]
    pub password_hash: String,
    pub role: StaffRole,
    pub status: String,
    pub created_at: String,
    pub last_login_at: Option<String>,
    /// Where they may do less than their role; see [`crate::access`].
    #[serde(default)]
    pub areas: std::collections::BTreeMap<crate::access::Area, crate::access::Level>,
}

impl Staff {
    pub fn is_active(&self) -> bool {
        self.status == "active"
    }
    pub fn can(&self, needed: StaffRole) -> bool {
        self.is_active() && self.role >= needed
    }
}

/// A paying customer of the platform.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Account {
    pub id: String,
    pub email: String,
    pub name: String,
    #[serde(skip_serializing)]
    pub password_hash: String,
    /// `active`, `blocked`.
    pub status: String,
    pub email_verified_at: Option<String>,
    /// The customer id at whichever provider this account pays through, and
    /// which provider that is. Stored as a pair because an account created
    /// under one provider keeps paying there after the platform's default
    /// moves on — so "which provider is this customer on" is a property of the
    /// account, not of the platform.
    pub billing_provider: Option<String>,
    pub billing_customer_id: Option<String>,
    pub created_at: String,
    pub last_login_at: Option<String>,
    /// JSON; see [`BilledTo`].
    #[serde(default)]
    pub billing_details: Option<String>,
    /// Whether they want advice by email.
    #[serde(default)]
    pub tips: bool,
}

/// Who an invoice is made out to.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BilledTo {
    pub name: String,
    pub company: String,
    /// One line of the address per line.
    pub address: String,
    pub country: String,
    pub tax_id: String,
}

impl Account {
    pub fn billed_to(&self) -> BilledTo {
        let mut to: BilledTo = self.billing_details.as_deref().and_then(|d| serde_json::from_str(d).ok()).unwrap_or_default();
        if to.name.is_empty() {
            to.name = self.name.clone();
        }
        to
    }

    pub fn is_verified(&self) -> bool {
        self.email_verified_at.is_some()
    }
    pub fn is_active(&self) -> bool {
        self.status == "active"
    }
}

/// Where a tenant is in its life.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TenantStatus {
    /// Directories and database are being created. Not yet routable.
    Provisioning,
    /// Normal.
    Active,
    /// Online but closed to the public: billing lapsed, or an operator shut
    /// it. The admin still answers so the owner can pay and come back.
    Suspended,
    /// Scheduled for deletion, still recoverable. The grace period before the
    /// files actually go.
    PendingDeletion,
    /// Files are gone. The row stays so the slug is not immediately reissued
    /// and so an audit trail survives.
    Deleted,
    /// Provisioning failed. Kept rather than discarded, because the half-built
    /// directory needs cleaning up and an operator needs to see why.
    Failed,
}

impl TenantStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            TenantStatus::Provisioning => "provisioning",
            TenantStatus::Active => "active",
            TenantStatus::Suspended => "suspended",
            TenantStatus::PendingDeletion => "pending_deletion",
            TenantStatus::Deleted => "deleted",
            TenantStatus::Failed => "failed",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "provisioning" => TenantStatus::Provisioning,
            "active" => TenantStatus::Active,
            "suspended" => TenantStatus::Suspended,
            "pending_deletion" => TenantStatus::PendingDeletion,
            "deleted" => TenantStatus::Deleted,
            "failed" => TenantStatus::Failed,
            _ => return None,
        })
    }

    /// Whether the edge should route traffic to this tenant at all.
    ///
    /// Suspended is routable on purpose: the site answers, and its own
    /// `publicSiteAccess` limit is what closes the public half while leaving
    /// the admin reachable. Doing it that way rather than refusing at the edge
    /// is what lets a lapsed customer still sign in and pay.
    pub fn is_routable(self) -> bool {
        matches!(self, TenantStatus::Active | TenantStatus::Suspended | TenantStatus::PendingDeletion)
    }

    /// Whether the *public* site answers a visitor, as opposed to the site
    /// merely being routed to.
    ///
    /// The distinction [`Self::is_routable`] leaves out, and the one a
    /// customer reading their dashboard actually cares about. A suspended site
    /// is routable — that is what keeps its admin reachable so the owner can
    /// pay — but its `publicSiteAccess` limit closes the public half, so a
    /// visitor gets "this site is not currently published". Showing an address
    /// on such a site as "Live" states the opposite of what happens.
    ///
    /// Pending deletion still serves: nothing has been removed yet, and the
    /// owner can still cancel.
    pub fn serves_public(self) -> bool {
        matches!(self, TenantStatus::Active | TenantStatus::PendingDeletion)
    }

    pub fn label(self) -> &'static str {
        match self {
            TenantStatus::Provisioning => "Setting up",
            TenantStatus::Active => "Active",
            TenantStatus::Suspended => "Suspended",
            TenantStatus::PendingDeletion => "Pending deletion",
            TenantStatus::Deleted => "Deleted",
            TenantStatus::Failed => "Failed",
        }
    }
}

/// Why the platform itself closed a site.
///
/// Kept as constants rather than written out at each call site because the
/// payment paths have to recognise their *own* suspensions. A payment arriving
/// must reopen a site that billing closed, and must not reopen one an operator
/// shut for abuse — which means the reason has to be a value both halves agree
/// on, not prose.
/// Who pays for a site.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BillingMode {
    /// A customer, through a payment provider or on a trial.
    Subscription,
    /// Nobody: given to a customer, perhaps until a date.
    Complimentary,
    /// Nobody: it is the owner's own.
    Internal,
}

impl BillingMode {
    pub fn as_str(self) -> &'static str {
        match self {
            BillingMode::Subscription => "subscription",
            BillingMode::Complimentary => "complimentary",
            BillingMode::Internal => "internal",
        }
    }
    pub fn parse(s: &str) -> Self {
        match s {
            "internal" => BillingMode::Internal,
            "complimentary" => BillingMode::Complimentary,
            // Anything unknown is billed as before, never quietly made free.
            _ => BillingMode::Subscription,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            BillingMode::Subscription => "Paid by subscription",
            BillingMode::Complimentary => "Free of charge",
            BillingMode::Internal => "Your own",
        }
    }
}

/// What one of the owner's own sites is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Purpose {
    Website,
    /// A theme on show: read-only for visitors, reset to a clean copy.
    Demo,
    Test,
}

impl Purpose {
    pub const ALL: [Purpose; 3] = [Purpose::Website, Purpose::Demo, Purpose::Test];
    pub fn as_str(self) -> &'static str {
        match self {
            Purpose::Website => "website",
            Purpose::Demo => "demo",
            Purpose::Test => "test",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.as_str() == s)
    }
    pub fn label(self) -> &'static str {
        match self {
            Purpose::Website => "Website",
            Purpose::Demo => "Theme demo",
            Purpose::Test => "Test site",
        }
    }
}

pub mod suspension {
    /// Created on a platform that takes payment first, and not yet paid for.
    pub const AWAITING_PAYMENT: &str = "Awaiting payment";
    /// A payment failed and the grace period ran out.
    pub const PAYMENT_OUTSTANDING: &str = "Payment outstanding";
    /// The subscription was cancelled, or ran to its end.
    pub const SUBSCRIPTION_ENDED: &str = "Subscription ended";

    /// Whether this reason is one of billing's own, and so one that a
    /// successful payment may clear.
    ///
    /// An operator's reason never is. A site shut for abuse must not come back
    /// because a card was charged, and that asymmetry is the whole point of
    /// asking rather than only checking the status.
    pub fn is_billing(reason: Option<&str>) -> bool {
        matches!(reason, Some(r)
            if r == AWAITING_PAYMENT || r == PAYMENT_OUTSTANDING || r == SUBSCRIPTION_ENDED)
    }
}

/// One Vuuut site.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Tenant {
    pub id: String,
    /// The subdomain label, and the tenant's stable public name.
    pub slug: String,
    /// The site's title, as shown in the dashboard. Vuuut holds its own copy
    /// in the tenant's settings; this one is for the platform's lists.
    pub name: String,
    pub account_id: String,
    pub plan_slug: String,
    pub status: TenantStatus,
    /// Loopback port the tenant process listens on. Assigned once and kept for
    /// the tenant's life, so a restart does not move it.
    pub port: u16,
    /// ISO-8601, the date periodic limits are counted from. Normally the
    /// subscription's start.
    pub period_start: String,
    pub created_at: String,
    pub updated_at: String,
    /// Last time the edge forwarded a request here. Drives hibernation.
    pub last_request_at: Option<String>,
    pub suspended_at: Option<String>,
    pub suspended_reason: Option<String>,
    /// When the files may actually be removed.
    pub delete_after: Option<String>,
    /// Bytes of content on disk, as last measured. Checked against the plan's
    /// storage quota, which Vuuut knows nothing about.
    pub storage_bytes: i64,
    pub notes: Option<String>,
    /// The admin API key of the platform's integration on this site: the id
    /// (`kid`) and the secret as hex. `None` on sites created before the
    /// platform learned to keep one, or whose owner revoked it.
    pub billing_mode: BillingMode,
    /// Only for the owner's own sites.
    pub purpose: Option<Purpose>,
    pub complimentary_until: Option<String>,
    pub always_on: bool,
    pub noindex: bool,
    /// Comma separated, for finding it again.
    pub labels: String,
    pub theme: String,
    /// JSON; see `pro_provision::build::Setup`.
    pub setup: String,
    pub reset_at: Option<String>,
    pub support_until: Option<String>,
    /// When it next has to be running, while it sleeps. See `pro_web::sleep`.
    pub next_wake_at: Option<String>,
    /// The storage level its owner was last told about, in percent.
    pub storage_warned: i64,
    /// The site this one is a staging copy of.
    pub staging_of: Option<String>,
    /// The build it runs, from the library of versions. `None` is the one at
    /// `paths.vuuutBinary`.
    #[serde(default)]
    pub version_id: Option<String>,
    /// The hour (UTC) from which its owner wants updates.
    #[serde(default)]
    pub update_hour: Option<i64>,
    /// Which version of its plan it was sold.
    #[serde(default = "first")]
    pub plan_version: i64,
    /// What was added to the plan, as JSON: `{"storage": 1073741824}`.
    #[serde(default)]
    pub extras: Option<String>,
    /// The extra this site was sold as, when it is an additional site.
    #[serde(default)]
    pub sold_as: Option<String>,
    /// Since when it is slowed down for being over its traffic allowance.
    #[serde(default)]
    pub slowed_at: Option<String>,
}

fn first() -> i64 {
    1
}

impl Tenant {
    /// Whether money has anything to do with this site. **Every** billing
    /// sweep, webhook, payment screen and revenue figure asks this first, so
    /// that nothing can suspend a site nobody is meant to pay for.
    pub fn is_billed(&self) -> bool {
        self.billing_mode == BillingMode::Subscription && self.staging_of.is_none()
    }

    /// A copy to try things out on. It belongs to its site and lives and dies
    /// with it.
    pub fn is_staging(&self) -> bool {
        self.staging_of.is_some()
    }

    /// One of the owner's own.
    pub fn is_own(&self) -> bool {
        self.billing_mode == BillingMode::Internal
    }

    pub fn is_demo(&self) -> bool {
        self.is_own() && self.purpose == Some(Purpose::Demo)
    }

    /// Whether its owner lets platform staff sign in to it right now. The
    /// platform's own sites need no asking.
    pub fn allows_support(&self) -> bool {
        self.is_own() || (self.support_until.is_some() && !crate::has_passed(self.support_until.as_deref()))
    }

    /// Whether this site is closed by billing, and so may be reopened by a
    /// payment arriving.
    ///
    /// Checked instead of the bare status wherever a payment reopens a site:
    /// an operator's suspension has to survive one.
    pub fn is_suspended_for_billing(&self) -> bool {
        self.status == TenantStatus::Suspended
            && suspension::is_billing(self.suspended_reason.as_deref())
    }

    /// The hostname the platform issued, which is always routable even after a
    /// custom domain is attached — so a tenant is never unreachable because
    /// its DNS broke.
    pub fn platform_host(&self, subdomain_base: &str) -> String {
        format!("{}.{}", self.slug, subdomain_base.trim_matches('.'))
    }
}

/// How a hostname got here, which decides what has to be true before it is
/// served.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DomainKind {
    /// `slug.platform.com`. The platform controls the DNS, so it is live
    /// immediately and cannot be taken away.
    Subdomain,
    /// A hostname the customer owns. Must be proved and pointed here first.
    Custom,
}

impl DomainKind {
    pub fn as_str(self) -> &'static str {
        match self {
            DomainKind::Subdomain => "subdomain",
            DomainKind::Custom => "custom",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "subdomain" => DomainKind::Subdomain,
            "custom" => DomainKind::Custom,
            _ => return None,
        })
    }
}

/// How far along a custom domain is.
///
/// The states exist because attaching a domain is a conversation with the
/// customer's DNS provider that the platform cannot hurry, and each state is a
/// different sentence to show them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DomainStatus {
    /// Added, DNS not yet pointing here. The customer has instructions to
    /// follow.
    Pending,
    /// DNS resolves to this platform. A certificate is being obtained.
    Verified,
    /// Certificate issued, traffic served.
    Active,
    /// Verification has been failing long enough to be worth saying so.
    /// Retried regardless — DNS gets fixed without anybody telling us.
    Failed,
}

impl DomainStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            DomainStatus::Pending => "pending",
            DomainStatus::Verified => "verified",
            DomainStatus::Active => "active",
            DomainStatus::Failed => "failed",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "pending" => DomainStatus::Pending,
            "verified" => DomainStatus::Verified,
            "active" => DomainStatus::Active,
            "failed" => DomainStatus::Failed,
            _ => return None,
        })
    }
    /// What to call this state to a customer.
    ///
    /// `Active` is "Connected", not "Live". Everything in this enum is a fact
    /// about the *hostname* — whether DNS points here and a certificate has
    /// been issued — and none of it says whether the site behind it is open to
    /// the public. Calling it "Live" conflated the two, and on a site
    /// suspended awaiting payment the dashboard showed a green "Live" chip
    /// beside an address that was serving `503` to every visitor.
    pub fn label(self) -> &'static str {
        match self {
            DomainStatus::Pending => "Waiting for DNS",
            DomainStatus::Verified => "Issuing certificate",
            DomainStatus::Active => "Connected",
            DomainStatus::Failed => "DNS not found",
        }
    }
}

/// A hostname that routes to a tenant.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Domain {
    pub id: String,
    pub tenant_id: String,
    /// Lowercase, no port, no trailing dot.
    pub domain: String,
    pub kind: DomainKind,
    pub status: DomainStatus,
    /// The canonical hostname: the one the tenant's Vuuut `url` is set to, and
    /// therefore the one every link and every redirect uses. Exactly one per
    /// tenant.
    pub is_primary: bool,
    /// Chosen as the main address before its DNS was right, so it becomes the
    /// primary one as soon as it is connected.
    pub takes_over: bool,
    /// Token the customer may publish as a TXT record to prove ownership,
    /// for the case where they cannot point an A record yet.
    pub verification_token: String,
    pub verified_at: Option<String>,
    pub last_checked_at: Option<String>,
    pub last_error: Option<String>,
    pub created_at: String,
}

/// A platform subscription — what the customer pays *us*.
///
/// Not to be confused with the member subscriptions inside a tenant's own
/// Vuuut, which are that site's business and live in its database.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Subscription {
    pub id: String,
    pub account_id: String,
    /// The tenant this pays for. A subscription is per-site, as Ghost Pro's
    /// is, so one account can hold several on different plans.
    pub tenant_id: Option<String>,
    pub plan_slug: String,
    /// Which provider holds this subscription: `stripe`, `paddle`,
    /// `polar`, `gumroad`, or `manual` for one an operator granted.
    pub provider: String,
    /// The subscription's id at that provider.
    pub provider_subscription_id: Option<String>,
    pub provider_customer_id: Option<String>,
    #[serde(skip)]
    pub provider_version: Option<String>,
    /// `trialing`, `active`, `past_due`, `paused`, `canceled`, `expired`.
    /// Normalised across providers, which all name these differently.
    pub status: String,
    pub current_period_start: Option<String>,
    pub current_period_end: Option<String>,
    pub trial_ends_at: Option<String>,
    pub cancel_at_period_end: bool,
    pub canceled_at: Option<String>,
    /// When dunning started, so the grace period can be measured from it.
    pub past_due_since: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    /// What it costs every `billing_interval`, in the currency's smallest
    /// unit. `None` on ones from before this was kept.
    #[serde(default)]
    pub amount: Option<i64>,
    #[serde(default)]
    pub currency: Option<String>,
    #[serde(default)]
    pub billing_interval: Option<String>,
    #[serde(default)]
    pub coupon: Option<String>,
}

impl Subscription {
    /// What it brings in a month: nothing for a trial or a site given away.
    pub fn per_month(&self) -> i64 {
        if self.provider == "manual" || !matches!(self.status.as_str(), "active" | "past_due") {
            return 0;
        }
        crate::plans::per_month(self.amount.unwrap_or(0), self.billing_interval.as_deref().unwrap_or("month"))
    }

    /// Whether this subscription entitles the tenant to run normally.
    ///
    /// `past_due` counts: that is what the grace period is for. The platform
    /// suspends when the grace period expires, not when the first payment
    /// fails, because the commonest cause is an expired card and the
    /// commonest fix takes a day.
    pub fn is_entitled(&self) -> bool {
        matches!(self.status.as_str(), "trialing" | "active" | "past_due")
    }

    pub fn is_trialing(&self) -> bool {
        self.status == "trialing"
    }
}

/// An entry in the audit trail.
///
/// Written for anything that changes money, routing or a tenant's existence.
/// The platform is something customers trust with their publication, so "who
/// suspended this site, and when" has to be answerable later.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditEvent {
    pub id: String,
    /// `staff:<id>`, `account:<id>`, `system`, or `webhook:<provider>`.
    pub actor: String,
    /// `tenant.created`, `tenant.suspended`, `settings.changed`,
    /// `domain.added`, `subscription.updated`.
    pub action: String,
    pub tenant_id: Option<String>,
    pub account_id: Option<String>,
    /// Whatever is worth keeping about this particular event.
    pub meta: serde_json::Value,
    pub created_at: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tenant(status: TenantStatus, reason: Option<&str>) -> Tenant {
        Tenant {
            id: "t1".into(),
            slug: "a-site".into(),
            name: "A Site".into(),
            account_id: "a1".into(),
            plan_slug: "starter".into(),
            status,
            port: 21_000,
            period_start: crate::now_iso(),
            created_at: crate::now_iso(),
            updated_at: crate::now_iso(),
            last_request_at: None,
            suspended_at: reason.map(|_| crate::now_iso()),
            suspended_reason: reason.map(str::to_string),
            delete_after: None,
            storage_bytes: 0,
            notes: None,
            billing_mode: BillingMode::Subscription,
            purpose: None,
            complimentary_until: None,
            always_on: false,
            noindex: false,
            labels: String::new(),
            theme: String::new(),
            setup: "{}".into(),
            reset_at: None,
            support_until: None,
            next_wake_at: None,
            storage_warned: 0,
            staging_of: None,
            version_id: None,
            update_hour: None, plan_version: 1, extras: None, sold_as: None, slowed_at: None,
        }
    }

    /// The asymmetry that matters: a payment reopens what billing closed, and
    /// nothing else. An operator who shut a site for abuse has to be able to
    /// rely on it staying shut while the customer keeps paying.
    #[test]
    fn only_billings_own_suspensions_are_cleared_by_a_payment() {
        for reason in [
            suspension::AWAITING_PAYMENT,
            suspension::PAYMENT_OUTSTANDING,
            suspension::SUBSCRIPTION_ENDED,
        ] {
            assert!(
                tenant(TenantStatus::Suspended, Some(reason)).is_suspended_for_billing(),
                "{reason} is billing's own"
            );
        }

        for reason in ["Spam", "Abuse — phishing pages", "Operator hold", ""] {
            assert!(
                !tenant(TenantStatus::Suspended, Some(reason)).is_suspended_for_billing(),
                "{reason:?} is an operator's, and a payment must not clear it"
            );
        }

        // A suspension with no reason recorded is not assumed to be billing's.
        assert!(!tenant(TenantStatus::Suspended, None).is_suspended_for_billing());
        assert!(!suspension::is_billing(None));
    }

    /// Only a *suspended* site is suspended for billing. An active site whose
    /// stale reason column still reads "Payment outstanding" is not, or an
    /// unsuspend that forgot to clear the column would reopen it twice.
    #[test]
    fn the_status_has_to_agree_with_the_reason() {
        for status in [
            TenantStatus::Active,
            TenantStatus::Provisioning,
            TenantStatus::PendingDeletion,
            TenantStatus::Deleted,
            TenantStatus::Failed,
        ] {
            assert!(
                !tenant(status, Some(suspension::PAYMENT_OUTSTANDING))
                    .is_suspended_for_billing(),
                "{status:?} is not suspended"
            );
        }
    }

    /// Routable and serving the public are different questions, and conflating
    /// them is what showed a suspended site's address as "Live". A suspended
    /// site is deliberately still routed — that is what keeps its admin
    /// reachable so the owner can pay — while its public half is shut.
    #[test]
    fn a_suspended_site_is_routed_but_not_serving() {
        assert!(TenantStatus::Suspended.is_routable(), "the admin must stay reachable");
        assert!(!TenantStatus::Suspended.serves_public(), "but visitors get nothing");

        assert!(TenantStatus::Active.serves_public());
        // Nothing has been removed yet and the owner can still cancel.
        assert!(TenantStatus::PendingDeletion.serves_public());

        for status in [TenantStatus::Provisioning, TenantStatus::Deleted, TenantStatus::Failed] {
            assert!(!status.serves_public(), "{status:?} must not serve the public");
        }
    }
}
