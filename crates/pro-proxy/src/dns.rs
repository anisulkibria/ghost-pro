//! Checking that a custom domain really points here.
//!
//! This is the gate before a certificate is requested and before a byte is
//! served for a hostname. It matters more than it looks: without it, one
//! customer could attach `www.somebody-else.com`, and the platform would both
//! serve their content on it and ask a certificate authority to vouch for it.
//!
//! Two ways to pass, because customers' DNS situations differ:
//!
//! * **Pointing** — an `A`/`AAAA` record at the platform's address, or a
//!   `CNAME` to the platform's hostname. This is what actually has to be true
//!   for traffic to arrive, so it is the real test.
//! * **Ownership** — a `TXT` record carrying the token the platform issued.
//!   This proves control of the zone before the cutover, so a customer can
//!   prepare a migration without taking their live site down first.
//!
//! Both are checked; passing either marks the domain verified, but only
//! *pointing* lets it serve, because a certificate order over HTTP or
//! TLS-ALPN cannot succeed until traffic arrives here anyway.
use pro_core::{normalize_host, Result};
use std::net::IpAddr;

/// What a check found.
#[derive(Debug, Clone, PartialEq)]
pub enum Verdict {
    /// Traffic for this hostname will arrive here. Ready for a certificate.
    PointsHere,
    /// The zone is controlled by whoever holds our token, but the records do
    /// not point here yet.
    OwnershipProven,
    /// Resolves, but somewhere else.
    PointsElsewhere { found: String },
    /// No usable records at all.
    NotFound,
}

impl Verdict {
    /// Whether the domain may now serve traffic and hold a certificate.
    pub fn is_servable(&self) -> bool {
        matches!(self, Verdict::PointsHere)
    }

    /// A sentence for the customer's screen.
    pub fn message(&self) -> String {
        match self {
            Verdict::PointsHere => "DNS is pointing here.".into(),
            Verdict::OwnershipProven => {
                "Ownership is confirmed, but DNS is not pointing here yet.".into()
            }
            Verdict::PointsElsewhere { found } => {
                format!("This domain currently points to {found}.")
            }
            Verdict::NotFound => {
                "No DNS records found for this domain yet. Changes can take up to an hour \
                 to propagate."
                    .into()
            }
        }
    }
}

/// What the platform expects a customer's DNS to say.
#[derive(Debug, Clone)]
pub struct Expectation {
    /// Addresses the platform answers on. A domain pointing at any of these
    /// passes.
    pub addresses: Vec<IpAddr>,
    /// The hostname a `CNAME` should target.
    pub cname_target: String,
}

/// Resolve and judge.
pub async fn check(
    domain: &str,
    verification_token: &str,
    expect: &Expectation,
) -> Result<Verdict> {
    let domain = normalize_host(domain);
    let resolver = resolver()?;

    // Ownership first, because it is cheap and its answer is useful even when
    // the pointing check fails.
    let owns = check_txt(&resolver, &domain, verification_token).await;

    // A CNAME to our hostname is the recommended setup for a subdomain: it
    // keeps working when the platform's address changes, which an A record
    // pinned by a customer does not.
    use hickory_resolver::proto::rr::{RData, RecordType};
    if let Ok(response) = resolver.lookup(format!("{domain}."), RecordType::CNAME).await {
        for record in response.answers() {
            if let RData::CNAME(cname) = &record.data {
                let target = normalize_host(&cname.to_utf8());
                if target == normalize_host(&expect.cname_target) {
                    return Ok(Verdict::PointsHere);
                }
            }
        }
    }

    // Then the addresses. Resolving the name follows any CNAME chain, so a
    // CNAME to something that ultimately lands on us also passes here — which
    // is what makes a customer's existing CDN or DNS-level redirect work.
    match resolver.lookup_ip(format!("{domain}.")).await {
        Ok(response) => {
            let found: Vec<IpAddr> = response.iter().collect();
            if found.iter().any(|ip| expect.addresses.contains(ip)) {
                return Ok(Verdict::PointsHere);
            }
            if owns {
                return Ok(Verdict::OwnershipProven);
            }
            if found.is_empty() {
                return Ok(Verdict::NotFound);
            }
            Ok(Verdict::PointsElsewhere {
                found: found.iter().map(|ip| ip.to_string()).collect::<Vec<_>>().join(", "),
            })
        }
        Err(_) if owns => Ok(Verdict::OwnershipProven),
        // No records, or NXDOMAIN. Not an error: a customer who has not
        // finished editing their DNS is the normal case, and this is retried.
        Err(_) => Ok(Verdict::NotFound),
    }
}

/// Is our token published as a TXT record?
///
/// Checked at the domain itself and at the `_vuuut-pro-challenge` subdomain,
/// because a customer who already has TXT records at the apex — SPF, DMARC,
/// another provider's verification — often cannot add another there, and a
/// dedicated name avoids the collision entirely. The pre-rename name and
/// prefix (`_ghost-pro-challenge`, `ghost-pro-verify=`) are still accepted so
/// domains set up before the rename keep verifying.
async fn check_txt(
    resolver: &hickory_resolver::TokioResolver,
    domain: &str,
    token: &str,
) -> bool {
    use hickory_resolver::proto::rr::{RData, RecordType};
    use pro_core::ids;
    let Some(secret) = ids::domain_verification_secret(token) else {
        return false;
    };
    let accepted = [
        format!("{}{secret}", ids::DOMAIN_VERIFICATION_PREFIX),
        format!("{}{secret}", ids::LEGACY_DOMAIN_VERIFICATION_PREFIX),
    ];
    let names = [
        format!("{domain}."),
        format!("{}.{domain}.", ids::DOMAIN_CHALLENGE_LABEL),
        format!("{}.{domain}.", ids::LEGACY_DOMAIN_CHALLENGE_LABEL),
    ];
    for name in names {
        if let Ok(response) = resolver.lookup(name, RecordType::TXT).await {
            for record in response.answers() {
                if let RData::TXT(txt) = &record.data {
                    // A TXT record is a list of strings; a long value is split
                    // across them and has to be rejoined before comparing.
                    let joined: String = txt
                        .txt_data
                        .iter()
                        .map(|bytes| String::from_utf8_lossy(bytes).to_string())
                        .collect();
                    if accepted.iter().any(|value| joined.trim() == value) {
                        return true;
                    }
                }
            }
        }
    }
    false
}

/// Wait until `value` can be read back at `host`, or `limit` has passed.
///
/// A record written through a DNS host's API takes a moment to reach its
/// nameservers, and a certificate authority that looks too early remembers
/// the empty answer. A fresh resolver each time, for the same reason.
pub async fn wait_for_txt(host: &str, value: &str, limit: std::time::Duration) -> bool {
    use hickory_resolver::proto::rr::{RData, RecordType};
    let began = std::time::Instant::now();
    while began.elapsed() < limit {
        tokio::time::sleep(std::time::Duration::from_secs(5)).await;
        let Ok(resolver) = resolver() else { return false };
        let Ok(found) = resolver.lookup(format!("{host}."), RecordType::TXT).await else { continue };
        let seen = found.answers().iter().any(|r| match &r.data {
            RData::TXT(txt) => {
                txt.txt_data.iter().map(|b| String::from_utf8_lossy(b)).collect::<String>() == value
            }
            _ => false,
        });
        if seen {
            // The other nameservers of the zone may be a little behind.
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
            return true;
        }
    }
    false
}

/// Every TXT record at a name. `None` when the lookup itself did not work, so
/// that a nameserver having a bad minute is not read as a missing record.
pub async fn txt(name: &str) -> Option<Vec<String>> {
    use hickory_resolver::proto::rr::{RData, RecordType};
    let resolver = resolver().ok()?;
    match resolver.lookup(format!("{}.", normalize_host(name)), RecordType::TXT).await {
        Ok(found) => Some(
            found
                .answers()
                .iter()
                .filter_map(|r| match &r.data {
                    RData::TXT(t) => Some(t.txt_data.iter().map(|b| String::from_utf8_lossy(b)).collect::<String>()),
                    _ => None,
                })
                .collect(),
        ),
        Err(e) if e.is_no_records_found() => Some(Vec::new()),
        Err(_) => None,
    }
}

pub(crate) fn resolver() -> Result<hickory_resolver::TokioResolver> {
    use hickory_resolver::config::{ResolverConfig, CLOUDFLARE};
    use hickory_resolver::net::runtime::TokioRuntimeProvider;
    // The system resolver, so an operator's own DNS choices — a local
    // forwarder, a split-horizon zone — are honoured rather than bypassed.
    //
    // Where that configuration cannot be read at all, a public resolver
    // instead. It happens on ordinary machines: a `nameserver fe80::1%en0`
    // line, which phones and home routers hand out, is refused as invalid,
    // and every domain check then failed with nothing wrong with the domain.
    let builder = match hickory_resolver::Resolver::builder_tokio() {
        Ok(builder) => builder,
        Err(e) => {
            tracing::warn!("could not read this machine's DNS configuration ({e}); using 1.1.1.1");
            hickory_resolver::Resolver::builder_with_config(
                ResolverConfig::udp_and_tcp(&CLOUDFLARE),
                TokioRuntimeProvider::default(),
            )
        }
    };
    builder
        .build()
        .map_err(|e| pro_core::ProError::Unavailable(format!("could not start DNS resolver: {e}")))
}

/// The instructions shown to a customer attaching a domain.
///
/// Returned as data rather than rendered here so the dashboard can present it
/// as a table, and so this is testable.
pub struct Instructions {
    pub records: Vec<DnsRecord>,
}

pub struct DnsRecord {
    pub kind: &'static str,
    pub name: String,
    pub value: String,
    pub note: &'static str,
}

/// Build the DNS instructions for one domain.
///
/// Whether a customer can use a `CNAME` depends on where the hostname sits: a
/// subdomain can, and should, because it survives the platform changing
/// address. An apex domain usually cannot — `CNAME` at a zone apex is
/// forbidden by the DNS specification and only works where a provider offers a
/// proprietary flattening — so it gets `A` records instead.
pub fn instructions(domain: &str, token: &str, expect: &Expectation) -> Instructions {
    instructions_for_zone(domain, token, expect, None)
}

pub fn instructions_for_zone(
    domain: &str,
    token: &str,
    expect: &Expectation,
    zone: Option<&str>,
) -> Instructions {
    let domain = normalize_host(domain);
    let zone = zone.or_else(|| psl::domain_str(&domain)).unwrap_or(&domain);
    let host = zone_host(&domain, zone).unwrap_or("");
    let mut records = Vec::new();

    if host.is_empty() {
        for address in &expect.addresses {
            records.push(DnsRecord {
                kind: if address.is_ipv4() { "A" } else { "AAAA" },
                name: "@".into(),
                value: address.to_string(),
                note: "Points your domain at the platform.",
            });
        }
    } else {
        records.push(DnsRecord {
            kind: "CNAME",
            name: host.to_string(),
            value: format!("{}.", expect.cname_target.trim_end_matches('.')),
            note: "Keeps working if the platform's address changes.",
        });
    }

    let label = pro_core::ids::DOMAIN_CHALLENGE_LABEL;
    let challenge = if host.is_empty() {
        label.to_string()
    } else {
        format!("{label}.{host}")
    };
    records.push(DnsRecord {
        kind: "TXT",
        name: challenge,
        value: pro_core::ids::domain_verification_record(token),
        note: "Optional. Proves control before you switch traffic over.",
    });

    Instructions { records }
}

pub fn is_apex(domain: &str, zone: Option<&str>) -> bool {
    zone.or_else(|| psl::domain_str(domain)).unwrap_or(domain) == domain
}

/// `(example.com, www.example.com)` for either of the two, or `None` for a name
/// that is neither: nobody expects a `www.blog.example.com`.
pub fn www_pair(domain: &str) -> Option<(String, String)> {
    let bare = domain.strip_prefix("www.").filter(|b| psl::domain_str(b).is_some()).unwrap_or(domain);
    (psl::domain_str(bare) == Some(bare)).then(|| (bare.to_string(), format!("www.{bare}")))
}

/// Relative DNS owner name in the selected zone. The empty string is the apex.
pub(crate) fn zone_host<'a>(domain: &'a str, zone: &str) -> Option<&'a str> {
    if domain == zone {
        return Some("");
    }
    domain.strip_suffix(zone)?.strip_suffix('.')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn expect() -> Expectation {
        Expectation {
            addresses: vec!["203.0.113.10".parse().unwrap()],
            cname_target: "sites.example.com".into(),
        }
    }

    #[test]
    fn only_the_domain_itself_goes_with_a_www() {
        let pair = Some(("shop.co.uk".to_string(), "www.shop.co.uk".to_string()));
        assert_eq!(www_pair("shop.co.uk"), pair);
        assert_eq!(www_pair("www.shop.co.uk"), pair);
        assert_eq!(www_pair("blog.example.com"), None);
        assert_eq!(www_pair("www.blog.example.com"), None);
        assert_eq!(www_pair("co.uk"), None);
    }

    #[test]
    fn verdicts_explain_themselves() {
        assert!(Verdict::PointsHere.is_servable());
        assert!(!Verdict::OwnershipProven.is_servable());
        assert!(!Verdict::NotFound.is_servable());
        assert!(!Verdict::PointsElsewhere { found: "1.2.3.4".into() }.is_servable());

        // Every verdict has a sentence worth showing a customer.
        for v in [
            Verdict::PointsHere,
            Verdict::OwnershipProven,
            Verdict::NotFound,
            Verdict::PointsElsewhere { found: "1.2.3.4".into() },
        ] {
            assert!(!v.message().trim().is_empty());
        }
        assert!(Verdict::PointsElsewhere { found: "1.2.3.4".into() }
            .message()
            .contains("1.2.3.4"));
    }

    /// A subdomain gets a CNAME, which survives the platform changing address.
    #[test]
    fn a_subdomain_is_told_to_use_a_cname() {
        let i = instructions("blog.customer.com", "ghost-pro-verify=abc", &expect());
        let cname = i.records.iter().find(|r| r.kind == "CNAME").expect("a CNAME");
        assert_eq!(cname.name, "blog");
        assert_eq!(cname.value, "sites.example.com.");
        assert!(!i.records.iter().any(|r| r.kind == "A"), "no A records for a subdomain");
    }

    /// A CNAME at a zone apex is forbidden by the DNS specification, so an
    /// apex domain must be given A records instead.
    #[test]
    fn an_apex_domain_is_told_to_use_a_records() {
        let i = instructions("customer.com", "ghost-pro-verify=abc", &expect());
        assert!(!i.records.iter().any(|r| r.kind == "CNAME"), "a CNAME at an apex is invalid");
        let a = i.records.iter().find(|r| r.kind == "A").expect("an A record");
        assert_eq!(a.name, "@");
        assert_eq!(a.value, "203.0.113.10");
    }

    #[test]
    fn emits_aaaa_for_an_ipv6_platform() {
        let expectation = Expectation {
            addresses: vec!["2001:db8::1".parse().unwrap()],
            cname_target: "sites.example.com".into(),
        };
        let i = instructions("customer.com", "t", &expectation);
        assert!(i.records.iter().any(|r| r.kind == "AAAA" && r.value == "2001:db8::1"));
    }

    /// The ownership record is offered alongside, so a customer can prove
    /// control before cutting traffic over.
    #[test]
    fn always_offers_the_ownership_record() {
        for (domain, host) in [
            ("customer.com", "_vuuut-pro-challenge"),
            ("blog.customer.com", "_vuuut-pro-challenge.blog"),
        ] {
            let i = instructions(domain, "ghost-pro-verify=abc", &expect());
            let txt = i.records.iter().find(|r| r.kind == "TXT").expect("a TXT record");
            assert_eq!(txt.value, "vuuut-pro-verify=abc", "an old stored token is shown with the new prefix");
            // At a dedicated name, so it cannot collide with SPF or DMARC at
            // the apex.
            assert_eq!(txt.name, host);
        }
    }

    #[test]
    fn record_names_are_relative_to_the_authoritative_zone() {
        let i = instructions("www.blog.customer.co.uk", "t", &expect());
        assert_eq!(i.records[0].name, "www.blog");
        assert_eq!(i.records[1].name, "_vuuut-pro-challenge.www.blog");

        let i = instructions_for_zone("blog.customer.co.uk", "t", &expect(), Some("blog.customer.co.uk"));
        assert_eq!(i.records[0].kind, "A");
        assert_eq!(i.records[0].name, "@");
        assert_eq!(i.records[1].name, "_vuuut-pro-challenge");
    }

    /// A hostname with a port or a trailing dot must still be understood.
    #[test]
    fn normalises_the_domain_before_deciding() {
        let i = instructions("Blog.Customer.COM.", "t", &expect());
        let cname = i.records.iter().find(|r| r.kind == "CNAME").unwrap();
        assert_eq!(cname.name, "blog");
    }

    /// A domain that resolves nowhere is the normal state of a customer
    /// mid-setup, and must come back as a verdict rather than an error — the
    /// check is retried on a schedule.
    #[tokio::test]
    async fn an_unresolvable_domain_is_a_verdict_not_an_error() {
        let result =
            check("this-domain-does-not-exist-vuuut-pro-test.invalid", "token", &expect()).await;
        let verdict = result.expect("a failed lookup is not an error");
        assert!(!verdict.is_servable());
    }
}
