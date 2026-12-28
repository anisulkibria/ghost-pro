//! Hostnames that route to a tenant.
//!
//! Two kinds, with very different trust. A **subdomain** is ours: issued with
//! the tenant, instantly live, and nobody else can claim it. A **custom
//! domain** is the customer's: it must be proved and pointed here before a
//! single request is served for it, because the alternative is that one
//! customer attaches `competitor.com` and the platform cheerfully serves their
//! content on it.
use pro_core::{
    ids, normalize_host, now_iso, DbErrorExt, Domain, DomainKind, DomainStatus, ProError, Result,
    TenantStatus,
};
use crate::Db;
use sqlx::any::AnyRow;
use sqlx::Row;

fn map(row: &AnyRow) -> Domain {
    Domain {
        id: row.get("id"),
        tenant_id: row.get("tenant_id"),
        domain: row.get("domain"),
        kind: DomainKind::parse(row.get::<String, _>("kind").as_str())
            .unwrap_or(DomainKind::Custom),
        // An unreadable status reads as `Pending`, the state that serves no
        // traffic. A corrupt row must not become a live route.
        status: DomainStatus::parse(row.get::<String, _>("status").as_str())
            .unwrap_or(DomainStatus::Pending),
        is_primary: row.get::<i64, _>("is_primary") != 0,
        takes_over: row.get::<i64, _>("takes_over") != 0,
        verification_token: row.get("verification_token"),
        verified_at: row.get("verified_at"),
        last_checked_at: row.get("last_checked_at"),
        last_error: row.get("last_error"),
        created_at: row.get("created_at"),
    }
}

const COLS: &str = "id, tenant_id, domain, kind, status, is_primary, takes_over, verification_token, \
                    verified_at, last_checked_at, last_error, created_at";

/// Is this a hostname we could ever serve?
///
/// Shape only — whether it resolves here is a separate question, answered by
/// `pro_proxy::dns`. The rules are DNS's: labels of 1–63 characters, 253
/// overall, letters digits and hyphens, no leading or trailing hyphen per
/// label.
pub fn validate_hostname(host: &str) -> Result<String> {
    let h = normalize_host(host);
    if h.is_empty() {
        return Err(ProError::BadRequest("Enter a domain.".into()));
    }
    if h.len() > 253 {
        return Err(ProError::BadRequest("That domain is too long.".into()));
    }
    if !h.contains('.') {
        return Err(ProError::BadRequest(
            "Enter a full domain, like blog.example.com.".into(),
        ));
    }
    // An IP address is not a domain, and no certificate authority will issue
    // for one over the public ACME endpoints.
    if h.parse::<std::net::IpAddr>().is_ok() {
        return Err(ProError::BadRequest("Enter a domain name, not an IP address.".into()));
    }
    if h.contains('*') {
        return Err(ProError::BadRequest(
            "Wildcard domains are not supported. Add each hostname you want to use.".into(),
        ));
    }
    for label in h.split('.') {
        if label.is_empty() {
            return Err(ProError::BadRequest("That domain is not valid.".into()));
        }
        if label.len() > 63 {
            return Err(ProError::BadRequest("One part of that domain is too long.".into()));
        }
        if label.starts_with('-') || label.ends_with('-') {
            return Err(ProError::BadRequest(
                "Parts of a domain may not start or end with a hyphen.".into(),
            ));
        }
        if !label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
            return Err(ProError::BadRequest(
                "Domains may only contain letters, numbers and hyphens. For an \
                 internationalised domain, enter its punycode form."
                    .into(),
            ));
        }
    }
    Ok(h)
}

/// Attach a hostname to a tenant.
///
/// A subdomain starts `Active` — the platform owns that DNS, so there is
/// nothing to prove. A custom domain starts `Pending` and gets a verification
/// token, and serves nothing until a DNS check promotes it.
pub async fn add(
    pool: &Db,
    tenant_id: &str,
    host: &str,
    kind: DomainKind,
    is_primary: bool,
) -> Result<Domain> {
    let domain = validate_hostname(host)?;
    let id = ids::object_id();
    let (status, token) = match kind {
        DomainKind::Subdomain => (DomainStatus::Active, String::new()),
        DomainKind::Custom => (DomainStatus::Pending, ids::domain_verification_token()),
    };
    let now = now_iso();

    let mut tx = pool.begin().await.db_err()?;
    // Exactly one primary per tenant. Demote the incumbent in the same
    // transaction, or a failure between the two leaves a tenant with two
    // canonical hostnames — and therefore an ambiguous `url`.
    if is_primary {
        sqlx::query("UPDATE domains SET is_primary = 0 WHERE tenant_id = ?")
            .bind(tenant_id)
            .execute(&mut *tx)
            .await
            .db_err()?;
    }

    let result = sqlx::query(
        "INSERT INTO domains (id, tenant_id, domain, kind, status, is_primary, \
         verification_token, verified_at, created_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&id)
    .bind(tenant_id)
    .bind(&domain)
    .bind(kind.as_str())
    .bind(status.as_str())
    .bind(i64::from(is_primary))
    .bind(&token)
    .bind(if status == DomainStatus::Active { Some(now.clone()) } else { None })
    .bind(&now)
    .execute(&mut *tx)
    .await;

    if let Err(e) = result {
        let msg = e.to_string();
        if crate::unique::is_unique_violation(&msg, &["domains_unique", "domains.domain"]) {
            // Deliberately does not say *which* tenant holds it. That would
            // let anybody map the platform's customers to their domains.
            return Err(ProError::Conflict(format!(
                "{domain} is already connected to a site on this platform."
            )));
        }
        return Err(ProError::Db(msg));
    }
    tx.commit().await.db_err()?;
    get(pool, &id).await
}

pub async fn get(pool: &Db, id: &str) -> Result<Domain> {
    let row = sqlx::query(&format!("SELECT {COLS} FROM domains WHERE id = ?"))
        .bind(id)
        .fetch_optional(pool)
        .await
        .db_err()?
        .ok_or_else(|| ProError::NotFound(format!("no domain {id}")))?;
    Ok(map(&row))
}

pub async fn find_by_host(pool: &Db, host: &str) -> Result<Option<Domain>> {
    let row = sqlx::query(&format!("SELECT {COLS} FROM domains WHERE lower(domain) = lower(?)"))
        .bind(normalize_host(host))
        .fetch_optional(pool)
        .await
        .db_err()?;
    Ok(row.as_ref().map(map))
}

pub async fn list_for_tenant(pool: &Db, tenant_id: &str) -> Result<Vec<Domain>> {
    let rows = sqlx::query(&format!(
        "SELECT {COLS} FROM domains WHERE tenant_id = ? ORDER BY is_primary DESC, created_at"
    ))
    .bind(tenant_id)
    .fetch_all(pool)
    .await
    .db_err()?;
    Ok(rows.iter().map(map).collect())
}

/// The tenant's canonical hostname — what its Vuuut `url` is set to.
pub async fn primary_for_tenant(pool: &Db, tenant_id: &str) -> Result<Option<Domain>> {
    let row = sqlx::query(&format!(
        "SELECT {COLS} FROM domains WHERE tenant_id = ? AND is_primary = 1"
    ))
    .bind(tenant_id)
    .fetch_optional(pool)
    .await
    .db_err()?;
    Ok(row.as_ref().map(map))
}

/// `www.example.com` for `example.com`, and the other way round.
pub fn www_twin(host: &str) -> String {
    match host.strip_prefix("www.") {
        Some(bare) if bare.contains('.') => bare.to_string(),
        _ => format!("www.{host}"),
    }
}

/// How many domains of their own these are for a plan. The same address with
/// and without `www` is one.
pub fn count_own<'a>(domains: impl IntoIterator<Item = &'a Domain>) -> i64 {
    let bare = |host: &'a str| host.strip_prefix("www.").filter(|b| b.contains('.')).unwrap_or(host);
    let own = domains.into_iter().filter(|d| d.kind == DomainKind::Custom);
    own.map(|d| bare(&d.domain)).collect::<std::collections::HashSet<_>>().len() as i64
}

/// How many custom domains this tenant has, for the plan's allowance.
pub async fn count_custom(pool: &Db, tenant_id: &str) -> Result<i64> {
    Ok(count_own(&list_for_tenant(pool, tenant_id).await?))
}

/// Have a domain that is not connected yet become the main address when it is.
pub async fn let_take_over(pool: &Db, tenant_id: &str, domain_id: &str) -> Result<()> {
    sqlx::query("UPDATE domains SET takes_over = CASE WHEN id = ? THEN 1 ELSE 0 END WHERE tenant_id = ?")
        .bind(domain_id)
        .bind(tenant_id)
        .execute(pool)
        .await
        .db_err()?;
    Ok(())
}

/// Every hostname the edge should be prepared to serve.
///
/// Drives the proxy's routing table and the set of certificates to hold. Only
/// `active` domains, and only for tenants that are routable — a pending
/// domain has not been proved, and a certificate for it would be a
/// certificate for a hostname somebody else may control.
pub async fn all_routable(pool: &Db) -> Result<Vec<(String, String)>> {
    sqlx::query_as(
        "SELECT d.domain, d.tenant_id FROM domains d \
         JOIN tenants t ON t.id = d.tenant_id \
         WHERE d.status = 'active' \
           AND t.status IN ('active', 'suspended', 'pending_deletion')",
    )
    .fetch_all(pool)
    .await
    .db_err()
}

/// Every hostname attached to a site, live or not.
pub async fn names(pool: &Db) -> Result<std::collections::HashSet<String>> {
    let names: Vec<String> =
        sqlx::query_scalar("SELECT domain FROM domains").fetch_all(pool).await.db_err()?;
    Ok(names.into_iter().collect())
}

/// Domains waiting on DNS that are due another look, for the sweeper.
///
/// Adding a domain already checks it often for the first day. After that the
/// pace drops with age: hourly for a week, daily for a month, then not at
/// all, because by then nobody is waiting; the customer's "Check now" button
/// still works. Only domains on sites that can be served are looked at.
pub async fn pending_verification(pool: &Db, limit: i64) -> Result<Vec<Domain>> {
    let hours_ago = |h: i64| {
        (chrono::Utc::now() - chrono::Duration::hours(h)).format("%Y-%m-%dT%H:%M:%SZ").to_string()
    };
    let rows = sqlx::query(&format!(
        "SELECT {COLS} FROM domains WHERE kind = 'custom' \
         AND status IN ('pending', 'verified', 'failed') \
         AND tenant_id IN (SELECT id FROM tenants \
             WHERE status IN ('active', 'suspended', 'pending_deletion')) \
         AND ((created_at > ? AND COALESCE(last_checked_at, '') <= ?) \
           OR (created_at > ? AND COALESCE(last_checked_at, '') <= ?)) \
         ORDER BY COALESCE(last_checked_at, '') LIMIT ?"
    ))
    .bind(hours_ago(24 * 7))
    .bind(hours_ago(1))
    .bind(hours_ago(24 * 30))
    .bind(hours_ago(24))
    .bind(limit)
    .fetch_all(pool)
    .await
    .db_err()?;
    Ok(rows.iter().map(map).collect())
}

/// Record that a check ran but could not finish, so the sweeper moves on to
/// the next domain instead of picking this one again.
pub async fn touch_checked(pool: &Db, id: &str) -> Result<()> {
    sqlx::query("UPDATE domains SET last_checked_at = ? WHERE id = ?")
        .bind(now_iso())
        .bind(id)
        .execute(pool)
        .await
        .db_err()?;
    Ok(())
}

pub async fn set_status(
    pool: &Db,
    id: &str,
    status: DomainStatus,
    error: Option<&str>,
) -> Result<()> {
    let now = now_iso();
    sqlx::query(
        "UPDATE domains SET status = ?, last_checked_at = ?, last_error = ?, \
         verified_at = CASE WHEN ? IN ('verified','active') AND verified_at IS NULL \
                           THEN ? ELSE verified_at END \
         WHERE id = ?",
    )
    .bind(status.as_str())
    .bind(&now)
    .bind(error)
    .bind(status.as_str())
    .bind(&now)
    .bind(id)
    .execute(pool)
    .await
    .db_err()?;
    Ok(())
}

/// Make one of a tenant's domains canonical.
///
/// Only a live domain may be promoted. Pointing a tenant's `url` at a hostname
/// that does not resolve here yet would break every link on the site the
/// moment it restarted.
pub async fn set_primary(pool: &Db, tenant_id: &str, domain_id: &str) -> Result<()> {
    let d = get(pool, domain_id).await?;
    if d.tenant_id != tenant_id {
        return Err(ProError::NotFound("no such domain on this site".into()));
    }
    if d.status != DomainStatus::Active {
        return Err(ProError::BadRequest(
            "That domain is not live yet. It can become the primary address once its DNS \
             has been verified."
                .into(),
        ));
    }
    let mut tx = pool.begin().await.db_err()?;
    sqlx::query("UPDATE domains SET is_primary = 0, takes_over = 0 WHERE tenant_id = ?")
        .bind(tenant_id)
        .execute(&mut *tx)
        .await
        .db_err()?;
    sqlx::query("UPDATE domains SET is_primary = 1 WHERE id = ?")
        .bind(domain_id)
        .execute(&mut *tx)
        .await
        .db_err()?;
    tx.commit().await.db_err()?;
    Ok(())
}

/// Move a site's built-in address to another name in the platform's own zone.
pub async fn move_built_in(pool: &Db, id: &str, host: &str) -> Result<()> {
    if find_by_host(pool, host).await?.is_some_and(|d| d.id != id) {
        return Err(ProError::Conflict(format!("{host} is taken.")));
    }
    sqlx::query("UPDATE domains SET domain = ? WHERE id = ? AND kind = 'subdomain'")
        .bind(host)
        .bind(id)
        .execute(pool)
        .await
        .db_err()?;
    Ok(())
}

/// Detach a domain.
///
/// The platform subdomain cannot be removed: it is the address of last resort,
/// the one that still works when a customer's DNS breaks or their registrar
/// lapses. Without it a tenant could become permanently unreachable, including
/// its admin, with no way back in.
pub async fn remove(pool: &Db, tenant_id: &str, domain_id: &str) -> Result<()> {
    let d = get(pool, domain_id).await?;
    if d.tenant_id != tenant_id {
        return Err(ProError::NotFound("no such domain on this site".into()));
    }
    if d.kind == DomainKind::Subdomain {
        return Err(ProError::BadRequest(
            "The built-in address cannot be removed — it is how your site stays reachable \
             if your own domain's DNS stops working."
                .into(),
        ));
    }
    let mut tx = pool.begin().await.db_err()?;
    sqlx::query("DELETE FROM domains WHERE id = ?")
        .bind(domain_id)
        .execute(&mut *tx)
        .await
        .db_err()?;
    // Removing the canonical hostname would leave the tenant with no `url`, so
    // the same address with or without `www` takes over when that is live, and
    // the built-in subdomain otherwise.
    if d.is_primary {
        // Two statements: MySQL does not update a table it is reading from.
        let next: Option<String> = sqlx::query_scalar(
            "SELECT id FROM domains WHERE tenant_id = ? \
             ORDER BY CASE WHEN domain = ? AND status = 'active' THEN 0 \
                           WHEN kind = 'subdomain' THEN 1 ELSE 2 END, created_at LIMIT 1",
        )
        .bind(tenant_id)
        .bind(www_twin(&d.domain))
        .fetch_optional(&mut *tx)
        .await
        .db_err()?;
        sqlx::query("UPDATE domains SET is_primary = 1 WHERE id = ?")
            .bind(next)
            .execute(&mut *tx)
            .await
            .db_err()?;
    }
    tx.commit().await.db_err()?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Lists that span sites
// ---------------------------------------------------------------------------

/// A domain together with the site and account it belongs to.
///
/// What the Domains screens list: a domain on its own does not say whose it
/// is, and both panels need to link from it to the site and, in the console,
/// the customer.
#[derive(Debug, Clone)]
pub struct DomainListing {
    pub domain: Domain,
    pub tenant_name: String,
    pub tenant_slug: String,
    pub tenant_status: TenantStatus,
    pub account_id: String,
    pub account_email: String,
}

/// The domain's columns, qualified for a join. `status` keeps its bare name
/// so [`map`] reads the domain's own; the tenant's comes back aliased.
const JOINED: &str = "d.id, d.tenant_id, d.domain, d.kind, d.status, d.is_primary, d.takes_over, \
                      d.verification_token, d.verified_at, d.last_checked_at, d.last_error, \
                      d.created_at, t.name AS tenant_name, t.slug AS tenant_slug, \
                      t.status AS tenant_status, a.id AS account_id, a.email AS account_email";

const FROM_JOINED: &str = "FROM domains d JOIN tenants t ON t.id = d.tenant_id \
                           JOIN accounts a ON a.id = t.account_id \
                           WHERE t.status <> 'deleted'";

fn map_listing(row: &AnyRow) -> DomainListing {
    DomainListing {
        domain: map(row),
        tenant_name: row.get("tenant_name"),
        tenant_slug: row.get("tenant_slug"),
        // Read as `Failed` when unrecognised, as `tenants::map` does: a site
        // this version cannot interpret is shown as needing attention.
        tenant_status: TenantStatus::parse(row.get::<String, _>("tenant_status").as_str())
            .unwrap_or(TenantStatus::Failed),
        account_id: row.get("account_id"),
        account_email: row.get("account_email"),
    }
}

/// One domain with its site and owner.
pub async fn listing(pool: &Db, id: &str) -> Result<DomainListing> {
    let row = sqlx::query(&format!("SELECT {JOINED} {FROM_JOINED} AND d.id = ?"))
        .bind(id)
        .fetch_optional(pool)
        .await
        .db_err()?
        .ok_or_else(|| ProError::NotFound("No such domain.".into()))?;
    Ok(map_listing(&row))
}

/// Every domain on every live site an account owns, for the customer's
/// Domains screen. Grouped by site, primary first within each.
pub async fn list_for_account(pool: &Db, account_id: &str) -> Result<Vec<DomainListing>> {
    let rows = sqlx::query(&format!(
        "SELECT {JOINED} {FROM_JOINED} AND t.account_id = ? \
         ORDER BY t.name, t.id, d.is_primary DESC, d.created_at"
    ))
    .bind(account_id)
    .fetch_all(pool)
    .await
    .db_err()?;
    Ok(rows.iter().map(map_listing).collect())
}

/// Every domain on the platform, for the console. Newest first, so a domain a
/// customer is stuck connecting right now is at the top.
pub async fn list_all(
    pool: &Db,
    status: Option<DomainStatus>,
    kind: Option<DomainKind>,
    search: Option<&str>,
    limit: i64,
    offset: i64,
) -> Result<Vec<DomainListing>> {
    let mut sql = format!("SELECT {JOINED} {FROM_JOINED}");
    if status.is_some() {
        sql.push_str(" AND d.status = ?");
    }
    if kind.is_some() {
        sql.push_str(" AND d.kind = ?");
    }
    if search.is_some() {
        sql.push_str(" AND (d.domain LIKE ? OR t.name LIKE ? OR t.slug LIKE ? OR a.email LIKE ?)");
    }
    sql.push_str(" ORDER BY d.created_at DESC, d.id DESC LIMIT ? OFFSET ?");

    let mut q = sqlx::query(&sql);
    if let Some(s) = status {
        q = q.bind(s.as_str());
    }
    if let Some(k) = kind {
        q = q.bind(k.as_str());
    }
    if let Some(term) = search {
        let like = format!("%{}%", term.trim());
        q = q.bind(like.clone()).bind(like.clone()).bind(like.clone()).bind(like);
    }
    let rows = q.bind(limit).bind(offset).fetch_all(pool).await.db_err()?;
    Ok(rows.iter().map(map_listing).collect())
}

/// How many domains are in each state, across the platform, for the console's
/// filter tabs.
pub async fn count_by_status(pool: &Db) -> Result<Vec<(String, i64)>> {
    sqlx::query_as(&format!("SELECT d.status, COUNT(*) {FROM_JOINED} GROUP BY d.status"))
        .fetch_all(pool)
        .await
        .db_err()
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn fixture() -> (Db, String) {
        let pool = crate::pool::open_in_memory().await.unwrap();
        let account = crate::accounts::create(&pool, "o@example.com", "O", "h").await.unwrap();
        let tenant = crate::tenants::create(
            &pool, &account.id, "alice", "Alice", "starter", "2026-01-01T00:00:00Z", 21000, 21010,
        )
        .await
        .unwrap();
        // A tenant still provisioning is deliberately not routable, so these
        // tests put it live first.
        crate::tenants::set_status(&pool, &tenant.id, pro_core::TenantStatus::Active)
            .await
            .unwrap();
        // Every tenant gets its platform subdomain at provisioning time.
        add(&pool, &tenant.id, "alice.sites.example.com", DomainKind::Subdomain, true)
            .await
            .unwrap();
        (pool, tenant.id)
    }

    #[test]
    fn validates_hostnames() {
        assert_eq!(validate_hostname("Blog.Example.COM.").unwrap(), "blog.example.com");
        assert_eq!(validate_hostname("example.com:443").unwrap(), "example.com");
        assert!(validate_hostname("").is_err());
        assert!(validate_hostname("nodot").is_err());
        assert!(validate_hostname("1.2.3.4").is_err(), "an IP is not a domain");
        assert!(validate_hostname("*.example.com").is_err(), "no wildcards");
        assert!(validate_hostname("-bad.example.com").is_err());
        assert!(validate_hostname("bad-.example.com").is_err());
        assert!(validate_hostname("under_score.example.com").is_err());
        assert!(validate_hostname(&format!("{}.com", "a".repeat(64))).is_err());
        assert!(validate_hostname(&format!("{}.com", "a".repeat(63))).is_ok());
    }

    /// A subdomain is ours, so it is live at once. A custom domain is not, and
    /// must not serve a byte until its DNS is checked.
    #[tokio::test]
    async fn subdomains_are_live_custom_domains_are_not() {
        let (pool, tenant) = fixture().await;
        let sub = primary_for_tenant(&pool, &tenant).await.unwrap().unwrap();
        assert_eq!(sub.status, DomainStatus::Active);
        assert!(sub.verification_token.is_empty());

        let custom = add(&pool, &tenant, "blog.example.com", DomainKind::Custom, false)
            .await
            .unwrap();
        assert_eq!(custom.status, DomainStatus::Pending);
        assert!(custom.verification_token.starts_with("vuuut-pro-verify="));
        assert!(custom.verified_at.is_none());

        // Only the live one is routable, so no traffic and no certificate for
        // an unproved hostname.
        let routable = all_routable(&pool).await.unwrap();
        assert_eq!(routable.len(), 1);
        assert_eq!(routable[0].0, "alice.sites.example.com");
    }

    /// One customer must not be able to attach a hostname another is serving.
    #[tokio::test]
    async fn a_hostname_belongs_to_one_tenant_only() {
        let (pool, tenant) = fixture().await;
        add(&pool, &tenant, "blog.example.com", DomainKind::Custom, false).await.unwrap();

        let account2 = crate::accounts::create(&pool, "two@example.com", "T", "h").await.unwrap();
        let other = crate::tenants::create(
            &pool, &account2.id, "bob", "Bob", "starter", "2026-01-01T00:00:00Z", 21000, 21010,
        )
        .await
        .unwrap();
        let err = add(&pool, &other.id, "BLOG.example.com", DomainKind::Custom, false)
            .await
            .unwrap_err();
        assert_eq!(err.status(), 409);
        // The message must not reveal whose site holds it.
        assert!(!err.to_string().contains("alice"));
    }

    #[tokio::test]
    async fn exactly_one_primary() {
        let (pool, tenant) = fixture().await;
        let custom = add(&pool, &tenant, "blog.example.com", DomainKind::Custom, true)
            .await
            .unwrap();
        let all = list_for_tenant(&pool, &tenant).await.unwrap();
        assert_eq!(all.iter().filter(|d| d.is_primary).count(), 1);
        assert_eq!(primary_for_tenant(&pool, &tenant).await.unwrap().unwrap().id, custom.id);
    }

    /// Promoting a hostname that does not resolve here yet would break every
    /// link on the site at its next restart.
    #[tokio::test]
    async fn only_a_live_domain_can_be_primary() {
        let (pool, tenant) = fixture().await;
        let custom = add(&pool, &tenant, "blog.example.com", DomainKind::Custom, false)
            .await
            .unwrap();
        assert_eq!(
            set_primary(&pool, &tenant, &custom.id).await.unwrap_err().status(),
            400
        );

        set_status(&pool, &custom.id, DomainStatus::Active, None).await.unwrap();
        set_primary(&pool, &tenant, &custom.id).await.unwrap();
        assert_eq!(primary_for_tenant(&pool, &tenant).await.unwrap().unwrap().id, custom.id);
    }

    /// Verification stamps a date once, and does not keep moving it.
    #[tokio::test]
    async fn records_verification_once() {
        let (pool, tenant) = fixture().await;
        let d = add(&pool, &tenant, "blog.example.com", DomainKind::Custom, false).await.unwrap();

        set_status(&pool, &d.id, DomainStatus::Failed, Some("no A record")).await.unwrap();
        let failed = get(&pool, &d.id).await.unwrap();
        assert_eq!(failed.status, DomainStatus::Failed);
        assert_eq!(failed.last_error.as_deref(), Some("no A record"));
        assert!(failed.verified_at.is_none());
        assert!(failed.last_checked_at.is_some());

        set_status(&pool, &d.id, DomainStatus::Active, None).await.unwrap();
        let first = get(&pool, &d.id).await.unwrap().verified_at;
        assert!(first.is_some());
        assert!(get(&pool, &d.id).await.unwrap().last_error.is_none(), "cleared");

        set_status(&pool, &d.id, DomainStatus::Active, None).await.unwrap();
        assert_eq!(get(&pool, &d.id).await.unwrap().verified_at, first, "not moved");
    }

    /// The built-in address is how a site stays reachable when a customer's
    /// own DNS breaks, so it cannot be detached.
    #[tokio::test]
    async fn the_platform_subdomain_cannot_be_removed() {
        let (pool, tenant) = fixture().await;
        let sub = primary_for_tenant(&pool, &tenant).await.unwrap().unwrap();
        assert_eq!(remove(&pool, &tenant, &sub.id).await.unwrap_err().status(), 400);
    }

    /// Removing the canonical hostname must leave a canonical hostname
    /// behind, or the tenant has no `url`.
    #[tokio::test]
    async fn removing_the_primary_falls_back_to_the_subdomain() {
        let (pool, tenant) = fixture().await;
        let custom = add(&pool, &tenant, "blog.example.com", DomainKind::Custom, true)
            .await
            .unwrap();
        assert!(get(&pool, &custom.id).await.unwrap().is_primary);

        remove(&pool, &tenant, &custom.id).await.unwrap();
        let primary = primary_for_tenant(&pool, &tenant).await.unwrap().unwrap();
        assert_eq!(primary.kind, DomainKind::Subdomain);
    }

    /// A customer must not be able to act on another tenant's domain by id.
    #[tokio::test]
    async fn operations_are_scoped_to_the_tenant() {
        let (pool, tenant) = fixture().await;
        let custom = add(&pool, &tenant, "blog.example.com", DomainKind::Custom, false)
            .await
            .unwrap();
        assert_eq!(remove(&pool, "someone-else", &custom.id).await.unwrap_err().status(), 404);
        assert_eq!(
            set_primary(&pool, "someone-else", &custom.id).await.unwrap_err().status(),
            404
        );
    }

    #[tokio::test]
    async fn counts_custom_domains_for_the_plan() {
        let (pool, tenant) = fixture().await;
        assert_eq!(count_custom(&pool, &tenant).await.unwrap(), 0, "the subdomain is not one");
        add(&pool, &tenant, "a.example.com", DomainKind::Custom, false).await.unwrap();
        add(&pool, &tenant, "b.example.com", DomainKind::Custom, false).await.unwrap();
        assert_eq!(count_custom(&pool, &tenant).await.unwrap(), 2);
    }

    /// `www` and without are one domain to their owner, so to the plan as well;
    /// the one that stays when the other goes keeps the site at its address.
    #[tokio::test]
    async fn with_and_without_www_are_one_domain() {
        let (pool, tenant) = fixture().await;
        let bare = add(&pool, &tenant, "example.com", DomainKind::Custom, false).await.unwrap();
        let www = add(&pool, &tenant, "www.example.com", DomainKind::Custom, false).await.unwrap();
        assert_eq!(count_custom(&pool, &tenant).await.unwrap(), 1);
        add(&pool, &tenant, "www.other.com", DomainKind::Custom, false).await.unwrap();
        assert_eq!(count_custom(&pool, &tenant).await.unwrap(), 2);
        assert_eq!((www_twin("www.a.com"), www_twin("a.com"), www_twin("www.com")), ("a.com".into(), "www.a.com".into(), "www.www.com".into()));

        let_take_over(&pool, &tenant, &www.id).await.unwrap();
        let_take_over(&pool, &tenant, &bare.id).await.unwrap();
        assert!(!get(&pool, &www.id).await.unwrap().takes_over, "one at a time");
        assert!(get(&pool, &bare.id).await.unwrap().takes_over);
        for d in [&bare, &www] {
            set_status(&pool, &d.id, DomainStatus::Active, None).await.unwrap();
        }
        set_primary(&pool, &tenant, &bare.id).await.unwrap();
        assert!(!get(&pool, &bare.id).await.unwrap().takes_over, "it has");
        remove(&pool, &tenant, &bare.id).await.unwrap();
        assert_eq!(primary_for_tenant(&pool, &tenant).await.unwrap().unwrap().id, www.id);
    }

    /// A suspended site still routes — its own publicSiteAccess limit closes
    /// the public half, which is what lets the owner sign in and pay.
    #[tokio::test]
    async fn suspended_tenants_still_route() {
        let (pool, tenant) = fixture().await;
        crate::tenants::suspend(&pool, &tenant, "unpaid").await.unwrap();
        assert_eq!(all_routable(&pool).await.unwrap().len(), 1);

        crate::tenants::mark_deleted(&pool, &tenant).await.unwrap();
        assert!(all_routable(&pool).await.unwrap().is_empty(), "a deleted site does not");
    }

    #[tokio::test]
    async fn finds_pending_work_oldest_first() {
        let (pool, tenant) = fixture().await;
        let a = add(&pool, &tenant, "a.example.com", DomainKind::Custom, false).await.unwrap();
        add(&pool, &tenant, "b.example.com", DomainKind::Custom, false).await.unwrap();
        checked(&pool, &a.id, 2).await;

        let pending = pending_verification(&pool, 10).await.unwrap();
        assert_eq!(pending.len(), 2);
        // The never-checked one sorts first.
        assert_eq!(pending[0].domain, "b.example.com");
    }

    async fn checked(pool: &Db, id: &str, hours_ago: i64) {
        let at = (chrono::Utc::now() - chrono::Duration::hours(hours_ago))
            .format("%Y-%m-%dT%H:%M:%SZ")
            .to_string();
        sqlx::query("UPDATE domains SET last_checked_at = ? WHERE id = ?")
            .bind(at)
            .bind(id)
            .execute(pool)
            .await
            .unwrap();
    }

    async fn added(pool: &Db, id: &str, days_ago: i64) {
        sqlx::query("UPDATE domains SET created_at = ? WHERE id = ?")
            .bind(pro_core::days_from_now(-days_ago))
            .bind(id)
            .execute(pool)
            .await
            .unwrap();
    }

    /// Hourly for a week, daily for a month, then never: a domain nobody
    /// finished setting up used to be looked up forever.
    #[tokio::test]
    async fn checks_slow_down_with_age_and_stop() {
        let (pool, tenant) = fixture().await;
        let d = add(&pool, &tenant, "a.example.com", DomainKind::Custom, false).await.unwrap();
        for (days_old, hours_since, due) in [
            (1, 0, false),
            (1, 2, true),
            (10, 2, false),
            (10, 25, true),
            (31, 100, false),
        ] {
            added(&pool, &d.id, days_old).await;
            checked(&pool, &d.id, hours_since).await;
            assert_eq!(
                pending_verification(&pool, 10).await.unwrap().len() == 1,
                due,
                "{days_old} days old, checked {hours_since} hours ago"
            );
        }
        // And never for a site that has gone.
        added(&pool, &d.id, 1).await;
        checked(&pool, &d.id, 2).await;
        crate::tenants::mark_deleted(&pool, &tenant).await.unwrap();
        assert!(pending_verification(&pool, 10).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn finds_by_host_case_insensitively() {
        let (pool, _tenant) = fixture().await;
        assert!(find_by_host(&pool, "ALICE.sites.example.com.").await.unwrap().is_some());
        assert!(find_by_host(&pool, "nope.example.com").await.unwrap().is_none());
    }
}
