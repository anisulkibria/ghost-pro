//! Which certificate answers which connection.
use crate::pem::{self, Info};
use pro_core::Result;
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;
use std::collections::HashMap;
use std::sync::{Arc, RwLock};

/// Where a certificate came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Source {
    /// Ordered from Let's Encrypt by this platform.
    Issued,
    /// Bought by somebody and added by hand. Wins over [`Source::Issued`]:
    /// it is there because somebody chose it.
    Uploaded,
}

#[derive(Debug, Clone)]
struct Held {
    key: Arc<CertifiedKey>,
    info: Info,
}

#[derive(Debug, Default)]
struct Inner {
    /// By hostname, or `*.zone` for a wildcard.
    issued: HashMap<String, Held>,
    uploaded: HashMap<String, Held>,
    /// The shared certificates earlier versions ordered. Only here so that
    /// updating the platform does not leave every site without HTTPS while
    /// each gets its own.
    shared: Vec<Held>,
    /// Answers to a certificate authority proving a name, by hostname.
    tls_proofs: HashMap<String, Arc<CertifiedKey>>,
    /// The same over plain HTTP, by token.
    http_proofs: HashMap<String, String>,
}

/// Every certificate the edge holds. Shared between the listener, which asks
/// it on each connection, and the background task that keeps it filled.
#[derive(Debug, Default)]
pub struct CertStore {
    inner: RwLock<Inner>,
    /// Wakes the background task, so a click on “Install SSL” or a domain
    /// that has just connected is not left waiting for the next round.
    pub nudge: tokio::sync::Notify,
}

/// The wildcard that would cover this host: `*.` and everything after the
/// first dot.
pub fn wildcard_for(host: &str) -> Option<String> {
    host.split_once('.').map(|(_, rest)| format!("*.{rest}"))
}

impl CertStore {
    fn read(&self) -> std::sync::RwLockReadGuard<'_, Inner> {
        self.inner.read().unwrap_or_else(|p| p.into_inner())
    }
    fn write(&self) -> std::sync::RwLockWriteGuard<'_, Inner> {
        self.inner.write().unwrap_or_else(|p| p.into_inner())
    }

    /// Start serving `name` with this certificate.
    pub fn put(&self, name: &str, source: Source, text: &str) -> Result<Info> {
        let (key, info) = pem::open(text)?;
        let held = Held { key, info: info.clone() };
        let mut inner = self.write();
        match source {
            Source::Issued => inner.issued.insert(name.to_string(), held),
            Source::Uploaded => inner.uploaded.insert(name.to_string(), held),
        };
        Ok(info)
    }

    pub fn remove(&self, name: &str, source: Source) {
        let mut inner = self.write();
        match source {
            Source::Issued => inner.issued.remove(name),
            Source::Uploaded => inner.uploaded.remove(name),
        };
    }

    /// Let go of every certificate that is no longer wanted.
    pub fn keep_only(&self, wanted: impl Fn(&str, Source) -> bool) {
        let mut inner = self.write();
        inner.issued.retain(|name, _| wanted(name, Source::Issued));
        inner.uploaded.retain(|name, _| wanted(name, Source::Uploaded));
    }

    /// Read the shared certificates an earlier version left in `dir`.
    /// Returns how many are still valid.
    pub fn load_shared(&self, dir: &std::path::Path) -> usize {
        let now = chrono::Utc::now();
        let mut found = Vec::new();
        for entry in std::fs::read_dir(dir).into_iter().flatten().filter_map(|e| e.ok()) {
            if !entry.file_name().to_string_lossy().starts_with("cached_cert_") {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(entry.path()) else { continue };
            if let Ok((key, info)) = pem::open(&text) {
                if info.not_after > now {
                    found.push(Held { key, info });
                }
            }
        }
        // The longest-lived first, which is the newest.
        found.sort_by_key(|h| std::cmp::Reverse(h.info.not_after));
        let n = found.len();
        self.write().shared = found;
        n
    }

    /// The certificate for a hostname, and where it came from.
    ///
    /// An expired one is still better than none: the visitor gets a warning
    /// they can read about rather than a connection that just fails. So it is
    /// the last resort, after everything still valid.
    fn pick(&self, host: &str) -> Option<Held> {
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        let now = chrono::Utc::now();
        let inner = self.read();
        let wild = wildcard_for(&host);
        let choices = [
            inner.uploaded.get(&host),
            inner.issued.get(&host),
            wild.as_ref().and_then(|w| inner.issued.get(w)),
            inner.shared.iter().find(|h| h.info.covers(&host)),
        ];
        let mut choices = choices.into_iter().flatten();
        let first = choices.next()?;
        if first.info.not_after > now {
            return Some(first.clone());
        }
        choices.find(|h| h.info.not_after > now).or(Some(first)).cloned()
    }

    /// What a visitor to this hostname is served with right now.
    pub fn serving(&self, host: &str) -> Option<Info> {
        self.pick(host).map(|h| h.info)
    }

    pub(crate) fn set_tls_proof(&self, host: &str, cert: Option<Arc<CertifiedKey>>) {
        let mut inner = self.write();
        match cert {
            Some(c) => inner.tls_proofs.insert(host.to_string(), c),
            None => inner.tls_proofs.remove(host),
        };
    }

    pub(crate) fn set_http_proof(&self, token: &str, answer: Option<String>) {
        let mut inner = self.write();
        match answer {
            Some(a) => inner.http_proofs.insert(token.to_string(), a),
            None => inner.http_proofs.remove(token),
        };
    }

    /// What to answer at `/.well-known/acme-challenge/{token}`.
    pub fn http_proof(&self, token: &str) -> Option<String> {
        self.read().http_proofs.get(token).cloned()
    }
}

impl ResolvesServerCert for CertStore {
    fn resolve(&self, hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        let host = hello.server_name()?.to_ascii_lowercase();
        // A certificate authority checking a name asks in a protocol of its
        // own, and must be shown the proof and never the real certificate.
        if rustls_acme::is_tls_alpn_challenge(&hello) {
            return self.read().tls_proofs.get(&host).cloned();
        }
        self.pick(&host).map(|h| h.key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pem::tests::{authority, site, Authority};

    fn made(a: &Authority, names: &[&str], to_days: i64) -> String {
        let (cert, key) = site(a, names, -100, to_days);
        format!("{key}{cert}{}", a.mid.0.pem())
    }

    #[test]
    fn the_right_certificate_answers() {
        let a = authority();
        let s = CertStore::default();
        assert!(s.serving("a.sites.example.com").is_none());

        s.put("*.sites.example.com", Source::Issued, &made(&a, &["*.sites.example.com"], 50)).unwrap();
        assert_eq!(s.serving("A.sites.example.com.").unwrap().names, ["*.sites.example.com"]);
        assert!(s.serving("a.b.sites.example.com").is_none());

        s.put("a.sites.example.com", Source::Issued, &made(&a, &["a.sites.example.com"], 50)).unwrap();
        assert_eq!(s.serving("a.sites.example.com").unwrap().names, ["a.sites.example.com"]);

        // One added by hand wins, and removing it goes back to the free one.
        s.put("a.sites.example.com", Source::Uploaded, &made(&a, &["a.sites.example.com", "premium.example.com"], 50)).unwrap();
        assert_eq!(s.serving("a.sites.example.com").unwrap().names.len(), 2);
        s.remove("a.sites.example.com", Source::Uploaded);
        assert_eq!(s.serving("a.sites.example.com").unwrap().names.len(), 1);
    }

    /// A premium certificate nobody renewed must not take the site down while
    /// a valid free one is there.
    #[test]
    fn an_expired_certificate_steps_aside() {
        let a = authority();
        let s = CertStore::default();
        s.put("shop.example.com", Source::Uploaded, &made(&a, &["shop.example.com", "x.example.com"], -2)).unwrap();
        assert_eq!(s.serving("shop.example.com").unwrap().names.len(), 2, "better than nothing");
        s.put("shop.example.com", Source::Issued, &made(&a, &["shop.example.com"], 50)).unwrap();
        assert_eq!(s.serving("shop.example.com").unwrap().names.len(), 1);
    }

    /// The first start after updating: nobody loses HTTPS while each site
    /// waits for a certificate of its own.
    #[test]
    fn the_old_shared_certificate_fills_in() {
        let a = authority();
        let dir = std::env::temp_dir().join(format!("pro-certs-{}", pro_core::ids::object_id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("cached_cert_abc"), made(&a, &["a.example.com", "b.example.com"], 40)).unwrap();
        std::fs::write(dir.join("cached_cert_old"), made(&a, &["c.example.com"], -5)).unwrap();
        std::fs::write(dir.join("cached_account_x"), "not a certificate").unwrap();

        let s = CertStore::default();
        assert_eq!(s.load_shared(&dir), 1);
        assert!(s.serving("b.example.com").is_some());
        assert!(s.serving("c.example.com").is_none());
        s.put("b.example.com", Source::Issued, &made(&a, &["b.example.com"], 80)).unwrap();
        assert_eq!(s.serving("b.example.com").unwrap().names, ["b.example.com"]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
