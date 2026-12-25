//! Ordering a certificate from start to finish.
//!
//! Against a stand-in for Let's Encrypt, small but honest: it speaks the real
//! protocol over HTTPS, connects back to check each proof the way the real
//! one does, and signs what it is asked to sign. What it leaves out is
//! checking the signatures on requests, which is the library's business.
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use base64::Engine;
use http_body_util::{BodyExt, Full};
use hyper::body::Bytes;
use pro_certs::acme::{Client, Proof};
use pro_certs::store::{CertStore, Source};
use rcgen::{BasicConstraints, Certificate, CertificateParams, CertificateSigningRequestParams, DnType, IsCa, KeyPair};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName};
use serde_json::{json, Value};
use sha2::Digest;
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct Order {
    name: String,
    proved: bool,
    refused: Option<String>,
    chain: Option<String>,
}

struct Authority {
    url: String,
    root: (Certificate, KeyPair),
    order: Mutex<Order>,
    thumbprint: Mutex<String>,
    accounts: Mutex<usize>,
    dns: Mutex<Option<String>>,
    /// The platform under test: where proofs are looked for.
    edge: std::net::SocketAddr,
    store: Arc<CertStore>,
}

const TOKEN: &str = "the-token";

impl Authority {
    fn answer(&self) -> String {
        format!("{TOKEN}.{}", self.thumbprint.lock().unwrap())
    }

    /// Connect to the edge as the real authority does, and read the proof.
    async fn check_tls(&self, name: &str) -> Result<(), String> {
        #[derive(Debug)]
        struct Any(rustls::crypto::CryptoProvider);
        use rustls::client::danger::*;
        impl ServerCertVerifier for Any {
            fn verify_server_cert(&self, _: &CertificateDer<'_>, _: &[CertificateDer<'_>], _: &ServerName<'_>, _: &[u8], _: rustls::pki_types::UnixTime) -> Result<ServerCertVerified, rustls::Error> {
                Ok(ServerCertVerified::assertion())
            }
            fn verify_tls12_signature(&self, _: &[u8], _: &CertificateDer<'_>, _: &rustls::DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
                Ok(HandshakeSignatureValid::assertion())
            }
            fn verify_tls13_signature(&self, _: &[u8], _: &CertificateDer<'_>, _: &rustls::DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
                Ok(HandshakeSignatureValid::assertion())
            }
            fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
                self.0.signature_verification_algorithms.supported_schemes()
            }
        }
        let provider = rustls::crypto::ring::default_provider();
        let mut config = rustls::ClientConfig::builder_with_provider(provider.clone().into())
            .with_safe_default_protocol_versions()
            .unwrap()
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(Any(provider)))
            .with_no_client_auth();
        config.alpn_protocols = vec![b"acme-tls/1".to_vec()];
        let tcp = tokio::net::TcpStream::connect(self.edge).await.map_err(|e| e.to_string())?;
        let tls = tokio_rustls::TlsConnector::from(Arc::new(config))
            .connect(ServerName::try_from(name.to_string()).unwrap(), tcp)
            .await
            .map_err(|e| format!("tls: {e}"))?;
        let cert = tls.get_ref().1.peer_certificates().unwrap()[0].clone();
        let digest = sha2::Sha256::digest(self.answer());
        cert.windows(32).any(|w| w == digest.as_slice()).then_some(()).ok_or("wrong proof".into())
    }

    async fn check(&self, kind: &str) {
        let name = self.order.lock().unwrap().name.clone();
        let found = match kind {
            "tls" => self.check_tls(&name).await,
            "http" => (self.store.http_proof(TOKEN).as_deref() == Some(&self.answer()))
                .then_some(())
                .ok_or("no answer over http".into()),
            _ => {
                let want = B64.encode(sha2::Sha256::digest(self.answer()));
                (self.dns.lock().unwrap().as_deref() == Some(&want))
                    .then_some(())
                    .ok_or("DNS problem: NXDOMAIN looking up TXT".into())
            }
        };
        let mut order = self.order.lock().unwrap();
        match found {
            Ok(()) => order.proved = true,
            Err(e) => order.refused = Some(e),
        }
    }

    fn order_body(&self) -> Value {
        let o = self.order.lock().unwrap();
        let mut v = json!({
            "status": "pending",
            "authorizations": [format!("{}/authz", self.url)],
            "finalize": format!("{}/finalize", self.url),
        });
        if o.chain.is_some() {
            v["status"] = json!("valid");
            v["certificate"] = json!(format!("{}/cert", self.url));
        } else if o.proved {
            v["status"] = json!("ready");
        }
        v
    }

    async fn handle(self: Arc<Self>, req: hyper::Request<hyper::body::Incoming>) -> hyper::Response<Full<Bytes>> {
        let path = req.uri().path().to_string();
        let raw = req.into_body().collect().await.unwrap().to_bytes();
        let jws: Value = serde_json::from_slice(&raw).unwrap_or(Value::Null);
        let part = |k: &str| {
            jws[k].as_str().and_then(|s| B64.decode(s).ok()).and_then(|b| serde_json::from_slice::<Value>(&b).ok()).unwrap_or(Value::Null)
        };
        let mut status = 200;
        let mut location = None;
        let body = match path.as_str() {
            "/dir" => json!({"newNonce": format!("{}/nonce", self.url), "newAccount": format!("{}/account", self.url), "newOrder": format!("{}/order", self.url)}).to_string(),
            "/nonce" => String::new(),
            "/account" => {
                let jwk = &part("protected")["jwk"];
                let canonical = format!(r#"{{"crv":{},"kty":{},"x":{},"y":{}}}"#, jwk["crv"], jwk["kty"], jwk["x"], jwk["y"]);
                *self.thumbprint.lock().unwrap() = B64.encode(sha2::Sha256::digest(canonical));
                *self.accounts.lock().unwrap() += 1;
                location = Some(format!("{}/account/1", self.url));
                "{}".into()
            }
            "/order" => {
                let name = part("payload")["identifiers"][0]["value"].as_str().unwrap().to_string();
                if name.starts_with("limited.") {
                    status = 429;
                    json!({"type": "urn:ietf:params:acme:error:rateLimited", "detail": "too many certificates already issued"}).to_string()
                } else {
                    *self.order.lock().unwrap() = Order { name, ..Default::default() };
                    location = Some(format!("{}/orders/1", self.url));
                    self.order_body().to_string()
                }
            }
            "/orders/1" => self.order_body().to_string(),
            "/authz" => {
                let o = self.order.lock().unwrap();
                let (state, error) = match (&o.refused, o.proved) {
                    (Some(e), _) => ("invalid", json!({"detail": e})),
                    (_, true) => ("valid", Value::Null),
                    _ => ("pending", Value::Null),
                };
                let ch = |t: &str, p: &str| json!({"type": t, "url": format!("{}/challenge/{p}", self.url), "token": TOKEN, "status": state, "error": error});
                json!({
                    "status": state,
                    "identifier": {"type": "dns", "value": o.name.trim_start_matches("*.")},
                    "challenges": [ch("http-01", "http"), ch("dns-01", "dns"), ch("tls-alpn-01", "tls")],
                }).to_string()
            }
            p if p.starts_with("/challenge/") => {
                self.check(p.rsplit('/').next().unwrap()).await;
                "{}".into()
            }
            "/finalize" => {
                let der = B64.decode(part("payload")["csr"].as_str().unwrap()).unwrap();
                let csr = CertificateSigningRequestParams::from_der(&der.into()).unwrap();
                let cert = csr.signed_by(&self.root.0, &self.root.1).unwrap();
                self.order.lock().unwrap().chain = Some(format!("{}{}", cert.pem(), self.root.0.pem()));
                self.order_body().to_string()
            }
            "/cert" => self.order.lock().unwrap().chain.clone().unwrap(),
            other => panic!("unexpected request to {other}"),
        };
        let mut r = hyper::Response::builder().status(status).header("replay-nonce", "nonce");
        if let Some(l) = location {
            r = r.header("location", l);
        }
        r.body(Full::new(Bytes::from(body))).unwrap()
    }
}

struct World {
    authority: Arc<Authority>,
    client: Client,
    store: Arc<CertStore>,
    dir: std::path::PathBuf,
}

async fn world() -> World {
    let mut p = CertificateParams::new(vec![]).unwrap();
    p.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    p.distinguished_name.push(DnType::OrganizationName, "Stand-in Encrypt");
    let root_key = KeyPair::generate().unwrap();
    let root = p.self_signed(&root_key).unwrap();
    let own_key = KeyPair::generate().unwrap();
    let own = CertificateParams::new(vec!["localhost".into()]).unwrap().signed_by(&own_key, &root, &root_key).unwrap();

    let provider = || rustls::crypto::ring::default_provider().into();
    let store = Arc::new(CertStore::default());

    // The platform's own listener, answering from the store.
    let edge = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let edge_addr = edge.local_addr().unwrap();
    let mut config = rustls::ServerConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_cert_resolver(store.clone());
    config.alpn_protocols = vec![b"acme-tls/1".to_vec()];
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
    tokio::spawn(async move {
        loop {
            let (tcp, _) = edge.accept().await.unwrap();
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                let _ = acceptor.accept(tcp).await;
            });
        }
    });

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut roots = rustls::RootCertStore::empty();
    roots.add(root.der().clone()).unwrap();
    let authority = Arc::new(Authority {
        url: format!("https://localhost:{}", listener.local_addr().unwrap().port()),
        root: (root, root_key),
        order: Default::default(),
        thumbprint: Default::default(),
        accounts: Default::default(),
        dns: Default::default(),
        edge: edge_addr,
        store: store.clone(),
    });
    let server = rustls::ServerConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![own.der().clone()], PrivateKeyDer::Pkcs8(own_key.serialize_der().into()))
        .unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(server));
    let served = authority.clone();
    tokio::spawn(async move {
        loop {
            let (tcp, _) = listener.accept().await.unwrap();
            let (acceptor, authority) = (acceptor.clone(), served.clone());
            tokio::spawn(async move {
                let Ok(tls) = acceptor.accept(tcp).await else { return };
                let service = hyper::service::service_fn(move |req| {
                    let authority = authority.clone();
                    async move { Ok::<_, std::convert::Infallible>(authority.handle(req).await) }
                });
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(hyper_util::rt::TokioIo::new(tls), service)
                    .await;
            });
        }
    });

    let tls = rustls::ClientConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let dir = std::env::temp_dir().join(format!("pro-acme-{}", pro_core::ids::object_id()));
    let client = Client::new(&format!("{}/dir", authority.url), dir.join("account.key"), Some("ops@example.com"), Arc::new(tls));
    World { authority, client, store, dir }
}

impl Drop for World {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[tokio::test]
async fn proves_a_domain_over_tls_and_serves_the_certificate() {
    let w = world().await;
    let pem = w.client.order(&w.store, "shop.example.com", &Proof::Tls).await.unwrap();
    let info = w.store.put("shop.example.com", Source::Issued, &pem).unwrap();
    assert_eq!(info.names, ["shop.example.com"], "one name, one certificate");
    assert_eq!(info.issuer, "Stand-in Encrypt");
    assert!(w.store.serving("shop.example.com").is_some());
}

#[tokio::test]
async fn proves_a_domain_over_http() {
    let w = world().await;
    w.client.order(&w.store, "shop.example.com", &Proof::Http).await.unwrap();
    assert!(w.store.http_proof(TOKEN).is_none(), "the answer is taken down afterwards");
}

#[tokio::test]
async fn gets_a_wildcard_through_dns() {
    let w = world().await;
    let a = w.authority.clone();
    let publish = Proof::Dns(Arc::new(move |value| {
        *a.dns.lock().unwrap() = Some(value);
        Box::pin(async { Ok(()) })
    }));
    let pem = w.client.order(&w.store, "*.sites.example.com", &publish).await.unwrap();
    w.store.put("*.sites.example.com", Source::Issued, &pem).unwrap();
    assert!(w.store.serving("anything.sites.example.com").is_some());
}

/// The reason a customer reads is the authority's, not a wrapper round it.
#[tokio::test]
async fn a_refusal_carries_the_reason() {
    let w = world().await;
    let nothing = Proof::Dns(Arc::new(|_| Box::pin(async { Ok(()) })));
    let e = w.client.order(&w.store, "shop.example.com", &nothing).await.unwrap_err();
    assert!(e.to_string().ends_with("DNS problem: NXDOMAIN looking up TXT"), "{e}");
    let e = w.client.order(&w.store, "limited.example.com", &Proof::Tls).await.unwrap_err();
    assert_eq!(e.to_string(), "Let's Encrypt refused the request: too many certificates already issued");
}

/// Orders that start together share one account, and it survives a restart.
#[tokio::test]
async fn one_account_is_used_for_everything() {
    let w = world().await;
    let nothing = Proof::Dns(Arc::new(|_| Box::pin(async { Ok(()) })));
    let _ = futures::join!(
        w.client.order(&w.store, "limited.a.com", &nothing),
        w.client.order(&w.store, "limited.b.com", &nothing),
    );
    assert_eq!(*w.authority.accounts.lock().unwrap(), 1);
    let key = std::fs::read(w.dir.join("account.key")).unwrap();
    let _ = w.client.order(&w.store, "limited.c.com", &nothing).await;
    assert_eq!(std::fs::read(w.dir.join("account.key")).unwrap(), key);
}
