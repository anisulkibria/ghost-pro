//! Binding and serving.
//!
//! Mirrors Vuuut's own `serve` module, for the same reason it exists
//! there: this is the one place that has to own the listener, negotiate TLS
//! and hand connections to hyper, and keeping it separate stops that detail
//! leaking into the application.
//!
//! The difference is the certificate set. Vuuut serves one site and knows
//! its hostnames at boot. This serves every tenant subdomain and every custom
//! domain a customer attaches, and that set changes while the process runs, so
//! the certificate is looked up per connection (see `pro_certs::store`).
use hyper_util::rt::{TokioExecutor, TokioIo};
use hyper_util::server::conn::auto::Builder as ConnBuilder;
use std::io;
use std::sync::Arc;
use tower::Service;

/// Protocols offered over ALPN. HTTP/2 first, which is what lets a browser
/// negotiate it.
const ALPN: &[&[u8]] = &[b"h2", b"http/1.1"];

/// Anything that can serve an axum request — the application, in practice.
pub trait AppService:
    Service<
            axum::http::Request<axum::body::Body>,
            Response = axum::response::Response,
            Error = std::convert::Infallible,
        > + Clone
    + Send
    + 'static
{
}

impl<T> AppService for T where
    T: Service<
            axum::http::Request<axum::body::Body>,
            Response = axum::response::Response,
            Error = std::convert::Infallible,
        > + Clone
        + Send
        + 'static
{
}

/// Install the cryptographic provider rustls needs.
///
/// Idempotent: rustls refuses a second install, and that is not an error here
/// — two call paths can reasonably both want to be sure.
pub fn install_crypto_provider() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

/// Serve plain HTTP.
///
/// The right choice for local use, and behind a proxy that has already
/// terminated TLS.
pub async fn serve_plain<S>(bind: &str, app: S) -> io::Result<()>
where
    S: AppService,
    S::Future: Send,
{
    let listener = tokio::net::TcpListener::bind(bind).await?;
    tracing::info!("listening on http://{bind}");
    loop {
        let (stream, peer) = listener.accept().await?;
        tokio::spawn(serve_connection(stream, app.clone(), Some(peer)));
    }
}

/// Serve HTTPS, answering each connection with the certificate for the
/// hostname it asked for.
///
/// The certificates themselves come and go in `certs` while this runs; nothing
/// here has to be rebuilt, and no site notices another one being added.
pub async fn serve_tls<S>(bind: &str, app: S, certs: Arc<pro_certs::CertStore>) -> io::Result<()>
where
    S: AppService,
    S::Future: Send,
{
    install_crypto_provider();
    let config = |alpn: Vec<Vec<u8>>| {
        let mut config = rustls::ServerConfig::builder()
            .with_no_client_auth()
            .with_cert_resolver(certs.clone());
        config.alpn_protocols = alpn;
        Arc::new(config)
    };
    let everyday = config(ALPN.iter().map(|p| p.to_vec()).collect());
    // The protocol a certificate authority uses to check a name, and nobody
    // else does. Kept apart so a browser is never offered it.
    let checking = config(vec![b"acme-tls/1".to_vec()]);

    let listener = tokio::net::TcpListener::bind(bind).await?;
    tracing::info!("listening on https://{bind}");
    loop {
        let (tcp, peer) = match listener.accept().await {
            Ok(accepted) => accepted,
            Err(e) => {
                // Out of file handles, usually. Waiting lets some close;
                // looping would spin on the same error.
                tracing::warn!("could not accept a connection: {e}");
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                continue;
            }
        };
        let (app, everyday, checking) = (app.clone(), everyday.clone(), checking.clone());
        tokio::spawn(async move {
            // Bounded, so a client that connects and says nothing does not
            // hold a task for ever.
            let handshake = async {
                let start = tokio_rustls::LazyConfigAcceptor::new(Default::default(), tcp).await?;
                if rustls_acme::is_tls_alpn_challenge(&start.client_hello()) {
                    // Showing the certificate is the whole answer.
                    let mut tls = start.into_stream(checking).await?;
                    let _ = tokio::io::AsyncWriteExt::shutdown(&mut tls).await;
                    return io::Result::Ok(None);
                }
                start.into_stream(everyday).await.map(Some)
            };
            match tokio::time::timeout(std::time::Duration::from_secs(15), handshake).await {
                Ok(Ok(Some(tls))) => serve_connection(tls, app, Some(peer)).await,
                Ok(Ok(None)) => {}
                Ok(Err(e)) => tracing::debug!("TLS connection from {peer} failed: {e}"),
                Err(_) => tracing::debug!("TLS connection from {peer} timed out"),
            }
        });
    }
}

/// Serve one accepted connection, letting hyper negotiate HTTP/1.1 or HTTP/2
/// from whatever ALPN settled on.
async fn serve_connection<I, S>(stream: I, app: S, peer: Option<std::net::SocketAddr>)
where
    I: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
    S: AppService,
    S::Future: Send,
{
    let service = hyper::service::service_fn(move |mut req: hyper::Request<hyper::body::Incoming>| {
        // The peer address, which `pro_web::client_ip` reads back out. Without
        // this a session row has no address and a tenant gets no
        // `X-Forwarded-For`.
        if let Some(peer) = peer {
            req.extensions_mut().insert(axum::extract::ConnectInfo(peer));
        }
        app.clone().call(req.map(axum::body::Body::new))
    });

    if let Err(e) = ConnBuilder::new(TokioExecutor::new())
        // Upgrades keep websockets working through the proxy, which Vuuut's
        // admin uses for live previews.
        .serve_connection_with_upgrades(TokioIo::new(stream), service)
        .await
    {
        tracing::debug!("connection error: {e}");
    }
}

/// A plain-HTTP listener that redirects to HTTPS.
///
/// Also the port Let's Encrypt's HTTP-01 challenge would arrive on, which is
/// why the challenge path is forwarded to the application rather than
/// redirected: a redirect would fail the challenge.
pub async fn serve_http_redirect<S>(port: u16, app: S) -> io::Result<()>
where
    S: AppService,
    S::Future: Send,
{
    let bind = format!("0.0.0.0:{port}");
    let listener = tokio::net::TcpListener::bind(&bind).await?;
    tracing::info!("redirecting http://{bind} to https");

    loop {
        let (stream, peer) = listener.accept().await?;
        let app = app.clone();
        tokio::spawn(async move {
            let service =
                hyper::service::service_fn(move |req: hyper::Request<hyper::body::Incoming>| {
                    let app = app.clone();
                    async move {
                        let path = req.uri().path();
                        // The ACME challenge must be answered over plain HTTP.
                        if path.starts_with("/.well-known/acme-challenge/") {
                            let mut req = req.map(axum::body::Body::new);
                            req.extensions_mut().insert(axum::extract::ConnectInfo(peer));
                            return app.clone().call(req).await;
                        }

                        let host = req
                            .headers()
                            .get(axum::http::header::HOST)
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("")
                            .split(':')
                            .next()
                            .unwrap_or("")
                            .to_string();
                        let target = format!(
                            "https://{host}{}",
                            req.uri()
                                .path_and_query()
                                .map(|p| p.as_str())
                                .unwrap_or("/")
                        );

                        let mut response = axum::response::Response::builder()
                            .status(axum::http::StatusCode::MOVED_PERMANENTLY);
                        if let Ok(value) = axum::http::HeaderValue::from_str(&target) {
                            response = response.header(axum::http::header::LOCATION, value);
                        }
                        Ok(response
                            .body(axum::body::Body::empty())
                            .unwrap_or_default())
                    }
                });

            if let Err(e) = ConnBuilder::new(TokioExecutor::new())
                .serve_connection(TokioIo::new(stream), service)
                .await
            {
                tracing::debug!("redirect connection error: {e}");
            }
        });
    }
}
