//! Getting a certificate from Let's Encrypt, for one name at a time.
//!
//! `rustls-acme` supplies the protocol; the order itself is driven here,
//! because its own driver takes a fixed list of names and puts them all on
//! one certificate.
use crate::store::CertStore;
use futures::future::BoxFuture;
use pro_core::{ProError, Result};
use rustls::ClientConfig;
use rustls_acme::acme::{
    Account, AcmeError, Auth, AuthStatus, Challenge, ChallengeType, Directory, OrderStatus,
    LETS_ENCRYPT_PRODUCTION_DIRECTORY, LETS_ENCRYPT_STAGING_DIRECTORY,
};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

/// How the platform shows that a name is its own.
#[derive(Clone)]
pub enum Proof {
    /// Answer on port 443. Needs nothing but the domain pointing here.
    Tls,
    /// Answer on port 80. The second try, for a domain behind something that
    /// ends HTTPS itself.
    Http,
    /// Publish a DNS record, by calling this with the record's value. The
    /// only way to get a wildcard.
    Dns(Publish),
}

/// Publishes a TXT value at `_acme-challenge.<zone>` and returns once it can
/// be seen.
pub type Publish = Arc<dyn Fn(String) -> BoxFuture<'static, Result<()>> + Send + Sync>;

pub struct Client {
    directory_url: String,
    contact: Vec<String>,
    /// Where this platform's account key with the authority is kept.
    key_path: PathBuf,
    tls: Arc<ClientConfig>,
    account: tokio::sync::Mutex<Option<Arc<Account>>>,
}

impl Client {
    pub fn lets_encrypt(cert_dir: &std::path::Path, email: Option<&str>, staging: bool) -> Self {
        let roots = rustls::RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
        let tls = ClientConfig::builder_with_provider(
            rustls::crypto::ring::default_provider().into(),
        )
        .with_safe_default_protocol_versions()
        .expect("ring supports the default protocol versions")
        .with_root_certificates(roots)
        .with_no_client_auth();
        let (url, name) = if staging {
            (LETS_ENCRYPT_STAGING_DIRECTORY, "acme-account-staging.key")
        } else {
            (LETS_ENCRYPT_PRODUCTION_DIRECTORY, "acme-account.key")
        };
        Self::new(url, cert_dir.join(name), email, Arc::new(tls))
    }

    pub fn new(url: &str, key_path: PathBuf, email: Option<&str>, tls: Arc<ClientConfig>) -> Self {
        Self {
            directory_url: url.to_string(),
            contact: email.map(|e| format!("mailto:{e}")).into_iter().collect(),
            key_path,
            tls,
            account: tokio::sync::Mutex::new(None),
        }
    }

    /// This platform's account, registered the first time it is needed. Held
    /// under a lock so several orders starting together share one account
    /// rather than each opening their own.
    async fn account(&self) -> Result<Arc<Account>> {
        let mut slot = self.account.lock().await;
        if let Some(account) = slot.as_ref() {
            return Ok(account.clone());
        }
        let key = match tokio::fs::read(&self.key_path).await {
            Ok(key) => key,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let key = Account::generate_key_pair();
                if let Some(dir) = self.key_path.parent() {
                    tokio::fs::create_dir_all(dir).await?;
                }
                let mut options = tokio::fs::OpenOptions::new();
                options.write(true).create_new(true);
                #[cfg(unix)]
                options.mode(0o600);
                let mut file = options.open(&self.key_path).await?;
                tokio::io::AsyncWriteExt::write_all(&mut file, &key).await?;
                tokio::io::AsyncWriteExt::flush(&mut file).await?;
                key
            }
            Err(e) => return Err(e.into()),
        };
        let directory = Directory::discover(&self.tls, &self.directory_url).await.map_err(plain)?;
        let account = Account::create_with_keypair(&self.tls, directory, &self.contact, &key)
            .await
            .map_err(plain)?;
        let account = Arc::new(account);
        *slot = Some(account.clone());
        Ok(account)
    }

    /// Order a certificate for `name`, prove the name, and return the key and
    /// chain as PEM.
    pub async fn order(&self, store: &CertStore, name: &str, proof: &Proof) -> Result<String> {
        let account = self.account().await?;

        let mut params = rcgen::CertificateParams::new(vec![name.to_string()])
            .map_err(|e| ProError::BadRequest(format!("{name} cannot be put on a certificate: {e}")))?;
        params.distinguished_name = rcgen::DistinguishedName::new();
        let key = rcgen::KeyPair::generate().map_err(ProError::internal)?;
        let request = params.serialize_request(&key).map_err(ProError::internal)?;

        let (url, mut order) =
            account.new_order(&self.tls, vec![name.to_string()]).await.map_err(plain)?;
        for _ in 0..40 {
            match &order.status {
                OrderStatus::Pending => {
                    for auth in &order.authorizations {
                        self.prove(store, &account, auth, proof).await?;
                    }
                }
                OrderStatus::Ready => {
                    order = account
                        .finalize(&self.tls, &order.finalize, request.der())
                        .await
                        .map_err(plain)?;
                    if matches!(order.status, OrderStatus::Valid { .. }) {
                        continue;
                    }
                }
                OrderStatus::Processing => {}
                OrderStatus::Valid { certificate } => {
                    let chain =
                        account.certificate(&self.tls, certificate).await.map_err(plain)?;
                    return Ok(format!("{}{chain}", key.serialize_pem()));
                }
                OrderStatus::Invalid => {
                    let why = order.error.as_ref().and_then(|p| p.detail.clone());
                    return Err(refused(why.as_deref()));
                }
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
            order = account.order(&self.tls, &url).await.map_err(plain)?;
        }
        Err(ProError::Unavailable("The certificate authority took too long to answer.".into()))
    }

    async fn prove(&self, store: &CertStore, account: &Account, url: &str, proof: &Proof) -> Result<()> {
        let auth = account.auth(&self.tls, url).await.map_err(plain)?;
        if matches!(auth.status, AuthStatus::Valid) {
            return Ok(());
        }
        let rustls_acme::acme::Identifier::Dns(host) = auth.identifier.clone();

        // Whatever is put out as proof is taken back afterwards, however this
        // ends.
        let mut http_token = None;
        let challenge = match proof {
            Proof::Tls => {
                let (challenge, cert) =
                    account.tls_alpn_01(&auth.challenges, host.clone()).map_err(plain)?;
                store.set_tls_proof(&host, Some(Arc::new(cert)));
                challenge.url.clone()
            }
            Proof::Http => {
                let (challenge, answer) = account.http_01(&auth.challenges).map_err(plain)?;
                store.set_http_proof(&challenge.token, Some(answer));
                http_token = Some(challenge.token.clone());
                challenge.url.clone()
            }
            Proof::Dns(publish) => {
                let dns = auth
                    .challenges
                    .iter()
                    .find(|c| c.typ == ChallengeType::Dns01)
                    .ok_or_else(|| ProError::Unavailable("The certificate authority did not offer to check DNS.".into()))?;
                publish(dns_value(account, dns)?).await?;
                dns.url.clone()
            }
        };
        let outcome = self.wait_for_proof(account, url, &challenge).await;
        store.set_tls_proof(&host, None);
        if let Some(token) = http_token {
            store.set_http_proof(&token, None);
        }
        outcome
    }

    async fn wait_for_proof(&self, account: &Account, url: &str, challenge: &str) -> Result<()> {
        account.challenge(&self.tls, challenge).await.map_err(plain)?;
        for wait in [1, 2, 3, 5, 8, 12, 15, 20] {
            tokio::time::sleep(Duration::from_secs(wait)).await;
            let auth = account.auth(&self.tls, url).await.map_err(plain)?;
            match auth.status {
                AuthStatus::Valid => return Ok(()),
                AuthStatus::Pending => {}
                _ => return Err(refused(why(&auth))),
            }
        }
        Err(ProError::Unavailable("The certificate authority took too long to check the domain.".into()))
    }
}

/// The value of the DNS record: a digest of the same answer the HTTP check
/// uses, which is the one the library will compute.
fn dns_value(account: &Account, dns: &Challenge) -> Result<String> {
    use base64::Engine;
    use sha2::Digest;
    let stand_in = [Challenge {
        typ: ChallengeType::Http01,
        url: dns.url.clone(),
        token: dns.token.clone(),
        error: None,
    }];
    let (_, answer) = account.http_01(&stand_in).map_err(plain)?;
    Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(sha2::Sha256::digest(answer)))
}

fn why(auth: &Auth) -> Option<&str> {
    auth.challenges.iter().find_map(|c| c.error.as_ref()?.detail.as_deref())
}

fn refused(detail: Option<&str>) -> ProError {
    ProError::BadRequest(match detail {
        Some(d) => format!("Let's Encrypt could not confirm this domain: {d}"),
        None => "Let's Encrypt could not confirm this domain.".into(),
    })
}

/// The authority's own explanation when it gave one, rather than the wrapping
/// it came in.
fn plain(e: AcmeError) -> ProError {
    let text = e.to_string();
    match explanation(&text) {
        Some(d) => ProError::BadRequest(format!("Let's Encrypt refused the request: {d}")),
        None => ProError::Unavailable(format!("Could not reach the certificate authority: {text}")),
    }
}

/// The library reports a refusal as `… http status: 429 "{…}"`, the body being
/// a problem document printed as a quoted string.
fn explanation(text: &str) -> Option<String> {
    let (_, rest) = text.split_once("http status: ")?;
    let quoted = &rest[rest.find('"')?..=rest.rfind('"')?];
    let body: String = serde_json::from_str(quoted).ok()?;
    let problem: serde_json::Value = serde_json::from_str(&body).ok()?;
    Some(problem["detail"].as_str()?.to_string())
}

#[cfg(test)]
mod tests {
    #[test]
    fn reads_the_authoritys_reason() {
        let text = "http request error: non 2xx http status: 400 \"{\\n  \\\"detail\\\": \\\"Cannot issue for \\\\\\\"a.test\\\\\\\": no public suffix\\\",\\n  \\\"status\\\": 400\\n}\"";
        assert_eq!(super::explanation(text).as_deref(), Some("Cannot issue for \"a.test\": no public suffix"));
        assert_eq!(super::explanation("io error: timed out"), None);
    }
}
