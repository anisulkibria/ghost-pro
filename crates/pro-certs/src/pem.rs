//! Reading certificates, and checking one before it is trusted with a site.
//!
//! What arrives from a certificate shop is rarely tidy: several files, the
//! chain upside down, the root included, a key in one of three formats. All
//! of that is accepted and put in order. What is refused is refused in words
//! that say what to do, because the person reading them is looking at an email
//! from a certificate company and not at a specification.
use chrono::{DateTime, Utc};
use pro_core::{ProError, Result};
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::sign::CertifiedKey;
use std::sync::Arc;
use x509_parser::prelude::{FromDer, GeneralName, X509Certificate};

/// What a certificate says about itself.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Info {
    /// Every hostname it covers, `*.example.com` included.
    pub names: Vec<String>,
    /// Who issued it, as a person would say it: “Sectigo Limited”.
    pub issuer: String,
    pub not_before: DateTime<Utc>,
    pub not_after: DateTime<Utc>,
}

impl Info {
    pub fn covers(&self, host: &str) -> bool {
        self.names.iter().any(|name| name_covers(name, host))
    }
}

/// Does a certificate name cover a hostname? A wildcard stands for exactly one
/// label: `*.example.com` covers `www.example.com`, not `example.com` or
/// `a.b.example.com`.
pub fn name_covers(name: &str, host: &str) -> bool {
    let (name, host) = (name.to_ascii_lowercase(), host.trim_end_matches('.').to_ascii_lowercase());
    match name.strip_prefix("*.") {
        Some(base) => host.split_once('.').is_some_and(|(label, rest)| !label.is_empty() && rest == base),
        None => name == host,
    }
}

fn describe(cert: &X509Certificate<'_>) -> Info {
    let mut names: Vec<String> = cert
        .subject_alternative_name()
        .ok()
        .flatten()
        .map(|san| {
            san.value
                .general_names
                .iter()
                .filter_map(|n| match n {
                    GeneralName::DNSName(d) => Some(d.to_ascii_lowercase()),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names.dedup();
    let issuer = cert.issuer();
    let issuer = issuer
        .iter_organization()
        .chain(issuer.iter_common_name())
        .find_map(|a| a.as_str().ok())
        .unwrap_or("an unnamed issuer")
        .to_string();
    let at = |t: x509_parser::time::ASN1Time| {
        DateTime::from_timestamp(t.timestamp(), 0).unwrap_or_default()
    };
    let validity = cert.validity();
    Info { names, issuer, not_before: at(validity.not_before), not_after: at(validity.not_after) }
}

fn unreadable() -> ProError {
    ProError::BadRequest(
        "That does not look like a certificate. Paste the whole text, from \
         -----BEGIN CERTIFICATE----- to -----END CERTIFICATE-----."
            .into(),
    )
}

/// Every certificate and the first private key in some PEM text, in the order
/// they appear.
fn read(text: &str) -> Result<(Vec<CertificateDer<'static>>, Option<PrivateKeyDer<'static>>)> {
    let mut certs = Vec::new();
    let mut key = None;
    for item in rustls_pemfile::read_all(&mut text.as_bytes()) {
        use rustls_pemfile::Item;
        match item.map_err(|_| unreadable())? {
            Item::X509Certificate(c) => certs.push(c),
            Item::Pkcs1Key(k) => key = key.or(Some(PrivateKeyDer::Pkcs1(k))),
            Item::Pkcs8Key(k) => key = key.or(Some(PrivateKeyDer::Pkcs8(k))),
            Item::Sec1Key(k) => key = key.or(Some(PrivateKeyDer::Sec1(k))),
            _ => {}
        }
    }
    Ok((certs, key))
}

fn provider() -> rustls::crypto::CryptoProvider {
    rustls::crypto::ring::default_provider()
}

/// Open a certificate this platform stored: key and chain in one PEM, in
/// order.
pub fn open(text: &str) -> Result<(Arc<CertifiedKey>, Info)> {
    let (certs, key) = read(text)?;
    let first = certs.first().ok_or_else(unreadable)?;
    let info = match X509Certificate::from_der(first) {
        Ok((_, cert)) => describe(&cert),
        Err(_) => return Err(unreadable()),
    };
    let key = key.ok_or_else(|| ProError::BadRequest("There is no private key.".into()))?;
    let certified = CertifiedKey::from_der(certs, key, &provider()).map_err(|e| {
        ProError::BadRequest(format!("The certificate and its key do not belong together ({e})."))
    })?;
    Ok((Arc::new(certified), info))
}

/// A certificate somebody uploaded, ready to be stored and served.
#[derive(Debug)]
pub struct Upload {
    /// Key and chain in the form [`open`] reads.
    pub pem: String,
    pub info: Info,
    /// Whether browsers will accept its issuer. `false` for a private
    /// authority, which some networks use on purpose.
    pub trusted: bool,
}

/// Check a certificate, its chain and its key, for use on `host`.
///
/// `chain` may be empty when the certificate box already holds the whole
/// bundle, which is how most shops deliver it.
pub fn check_upload(host: &str, cert: &str, chain: &str, key: &str, now: DateTime<Utc>) -> Result<Upload> {
    let bad = |m: String| Err(ProError::BadRequest(m));

    if key.contains("ENCRYPTED") {
        return bad(
            "The private key is protected by a password. Remove it first: \
             openssl pkey -in key.pem -out plain.pem"
                .into(),
        );
    }
    let all = format!("{cert}\n{chain}\n{key}");
    let (certs, key_der) = read(&all)?;
    if certs.is_empty() {
        return Err(unreadable());
    }
    let Some(key_der) = key_der else {
        return bad(
            "The private key is missing. It starts with -----BEGIN PRIVATE KEY----- (or RSA or \
             EC PRIVATE KEY), and was made together with the certificate request."
                .into(),
        );
    };

    // The certificate the key belongs to is the site's own, wherever in the
    // bundle it was.
    let signing = provider()
        .key_provider
        .load_private_key(key_der.clone_key())
        .map_err(|_| ProError::BadRequest("That private key is of a kind that cannot be used. Use RSA (2048 bits or more) or ECDSA.".into()))?;
    let mut pool: Vec<CertificateDer<'static>> = Vec::new();
    for c in certs {
        if !pool.contains(&c) {
            pool.push(c);
        }
    }
    let own = pool.iter().position(|c| {
        CertifiedKey::new(vec![c.clone()], signing.clone()).keys_match().is_ok()
    });
    let Some(own) = own else {
        return bad(
            "The private key does not belong to this certificate. Use the key that was made \
             with the certificate request."
                .into(),
        );
    };
    let leaf = pool.remove(own);
    let (_, parsed) = X509Certificate::from_der(&leaf).map_err(|_| unreadable())?;
    let info = describe(&parsed);

    if !info.covers(host) {
        let names = if info.names.is_empty() { "no hostname".into() } else { info.names.join(", ") };
        return bad(format!("This certificate is for {names}, not for {host}."));
    }
    if info.not_after <= now {
        return bad(format!("This certificate expired on {}.", info.not_after.format("%-d %B %Y")));
    }
    if info.not_before > now {
        return bad(format!(
            "This certificate is not valid until {}.",
            info.not_before.format("%-d %B %Y")
        ));
    }
    if parsed.issuer() == parsed.subject() {
        return bad(
            "This certificate is signed by itself, so every browser would show a warning. Use \
             one from a certificate authority, or keep the free one."
                .into(),
        );
    }

    // Follow the issuers from the certificate up. The root is left out:
    // browsers have their own copy, and sending it only slows the connection.
    let mut ordered = vec![leaf.clone()];
    let mut last = leaf.clone();
    loop {
        let (_, current) = X509Certificate::from_der(&last).map_err(|_| unreadable())?;
        let next = pool.iter().position(|c| {
            X509Certificate::from_der(c)
                .is_ok_and(|(_, c)| c.subject() == current.issuer() && c.issuer() != c.subject())
        });
        match next {
            Some(i) => {
                let c = pool.remove(i);
                ordered.push(c.clone());
                last = c;
            }
            None => break,
        }
    }

    let trusted = browsers_accept(&ordered, host, now);
    if ordered.len() == 1 && !trusted {
        let root_given = pool.iter().any(|c| {
            X509Certificate::from_der(c).is_ok_and(|(_, c)| c.subject() == parsed.issuer())
        });
        if !root_given {
            return bad(format!(
                "The chain is missing. {} also sent an intermediate certificate, often called \
                 “CA bundle” or “chain”. Paste it in the chain box, or some browsers will show \
                 a warning.",
                info.issuer
            ));
        }
    }

    let mut pem = encode("PRIVATE KEY", key_der.secret_der(), &key_der);
    for c in &ordered {
        pem.push_str(&wrap("CERTIFICATE", c));
    }
    // What was written must be what the edge can read back.
    open(&pem)?;
    Ok(Upload { pem, info, trusted })
}

/// Would a browser with the usual roots accept this chain for this host?
fn browsers_accept(chain: &[CertificateDer<'static>], host: &str, now: DateTime<Utc>) -> bool {
    use rustls::client::danger::ServerCertVerifier;
    use rustls::pki_types::{ServerName, UnixTime};
    let roots = rustls::RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
    let Ok(verifier) = rustls::client::WebPkiServerVerifier::builder_with_provider(
        roots.into(),
        provider().into(),
    )
    .build() else {
        return false;
    };
    let Ok(name) = ServerName::try_from(host.to_string()) else { return false };
    let at = UnixTime::since_unix_epoch(std::time::Duration::from_secs(now.timestamp().max(0) as u64));
    verifier.verify_server_cert(&chain[0], &chain[1..], &name, &[], at).is_ok()
}

fn encode(pkcs8_label: &str, der: &[u8], key: &PrivateKeyDer<'_>) -> String {
    let label = match key {
        PrivateKeyDer::Pkcs1(_) => "RSA PRIVATE KEY",
        PrivateKeyDer::Sec1(_) => "EC PRIVATE KEY",
        _ => pkcs8_label,
    };
    wrap(label, der)
}

fn wrap(label: &str, der: &[u8]) -> String {
    use base64::Engine;
    let body = base64::engine::general_purpose::STANDARD.encode(der);
    let lines: Vec<&str> =
        body.as_bytes().chunks(64).map(|c| std::str::from_utf8(c).unwrap_or_default()).collect();
    format!("-----BEGIN {label}-----\n{}\n-----END {label}-----\n", lines.join("\n"))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use rcgen::{BasicConstraints, Certificate, CertificateParams, DnType, IsCa, KeyPair};

    pub struct Authority {
        pub root: (Certificate, KeyPair),
        pub mid: (Certificate, KeyPair),
    }

    fn ca(name: &str) -> (CertificateParams, KeyPair) {
        let mut p = CertificateParams::new(vec![]).unwrap();
        p.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        p.distinguished_name.push(DnType::OrganizationName, name);
        (p, KeyPair::generate().unwrap())
    }

    /// A root, and the intermediate that signs sites.
    pub fn authority() -> Authority {
        let (rp, rk) = ca("Test Root");
        let root = rp.self_signed(&rk).unwrap();
        let (mp, mk) = ca("Test Premium");
        let mid = mp.signed_by(&mk, &root, &rk).unwrap();
        Authority { root: (root, rk), mid: (mid, mk) }
    }

    pub fn site(a: &Authority, names: &[&str], from_days: i64, to_days: i64) -> (String, String) {
        let mut p = CertificateParams::new(names.iter().map(|n| n.to_string()).collect::<Vec<_>>()).unwrap();
        let at = |d: i64| {
            let t = Utc::now() + chrono::Duration::days(d);
            rcgen::date_time_ymd(
                t.format("%Y").to_string().parse().unwrap(),
                t.format("%m").to_string().parse().unwrap(),
                t.format("%d").to_string().parse().unwrap(),
            )
        };
        p.not_before = at(from_days);
        p.not_after = at(to_days);
        p.distinguished_name.push(DnType::CommonName, names[0]);
        let k = KeyPair::generate().unwrap();
        (p.signed_by(&k, &a.mid.0, &a.mid.1).unwrap().pem(), k.serialize_pem())
    }

    fn refusal(host: &str, cert: &str, chain: &str, key: &str) -> String {
        check_upload(host, cert, chain, key, Utc::now()).unwrap_err().to_string()
    }

    #[test]
    fn accepts_a_bought_certificate_and_puts_it_in_order() {
        let a = authority();
        let (cert, key) = site(&a, &["shop.example.com", "www.shop.example.com"], -1, 90);
        // Upside down, with the root, all in one box: how some shops send it.
        let bundle = format!("{}{}{}", a.root.0.pem(), a.mid.0.pem(), cert);
        let up = check_upload("www.shop.example.com", &bundle, "", &key, Utc::now()).unwrap();
        assert_eq!(up.info.names, ["shop.example.com", "www.shop.example.com"]);
        assert_eq!(up.info.issuer, "Test Premium");
        assert!(!up.trusted, "a private authority is said to be one");

        let (certs, _) = read(&up.pem).unwrap();
        assert_eq!(certs.len(), 2, "the root is not sent");
        assert_eq!(&certs[0], &read(&cert).unwrap().0[0], "the site's own comes first");
        assert!(open(&up.pem).unwrap().1.covers("shop.example.com"));
    }

    #[test]
    fn says_what_is_wrong_in_plain_words() {
        let a = authority();
        let mid = a.mid.0.pem();
        let (cert, key) = site(&a, &["shop.example.com"], -1, 90);
        let (_, other_key) = site(&a, &["shop.example.com"], -1, 90);

        assert!(refusal("blog.example.com", &cert, &mid, &key).contains("is for shop.example.com, not for blog.example.com"));
        assert!(refusal("shop.example.com", &cert, &mid, &other_key).contains("does not belong to this certificate"));
        assert!(refusal("shop.example.com", &cert, &mid, "").contains("private key is missing"));
        assert!(refusal("shop.example.com", "hello", "", &key).contains("does not look like a certificate"));
        assert!(refusal("shop.example.com", &cert, "", &key).contains("The chain is missing"));
        assert!(refusal("shop.example.com", &cert, &mid, "-----BEGIN ENCRYPTED PRIVATE KEY-----").contains("protected by a password"));

        let (old, old_key) = site(&a, &["shop.example.com"], -90, -2);
        assert!(refusal("shop.example.com", &old, &mid, &old_key).contains("expired on"));
        let (soon, soon_key) = site(&a, &["shop.example.com"], 5, 90);
        assert!(refusal("shop.example.com", &soon, &mid, &soon_key).contains("not valid until"));

        let k = KeyPair::generate().unwrap();
        let own = CertificateParams::new(vec!["shop.example.com".into()]).unwrap().self_signed(&k).unwrap();
        assert!(refusal("shop.example.com", &own.pem(), "", &k.serialize_pem()).contains("signed by itself"));
    }

    #[test]
    fn a_wildcard_covers_one_label() {
        assert!(name_covers("*.example.com", "WWW.example.com"));
        assert!(!name_covers("*.example.com", "example.com"));
        assert!(!name_covers("*.example.com", "a.b.example.com"));
        assert!(!name_covers("*.example.com", ".example.com"));
        assert!(name_covers("example.com", "example.com."));
        assert!(!name_covers("example.com", "www.example.com"));
    }
}
