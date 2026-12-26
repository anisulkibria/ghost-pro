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
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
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

/// Told to every connection when this program is asked to end.
pub type Ending = tokio::sync::watch::Receiver<bool>;

/// Wait for connections that are in the middle of something. Browsers keep
/// theirs open for the next click, so this is a matter of seconds and not of
/// every connection being gone.
pub async fn finish(open: &Arc<std::sync::atomic::AtomicUsize>, most: std::time::Duration) {
    let began = std::time::Instant::now();
    while open.load(std::sync::atomic::Ordering::SeqCst) > 0 && began.elapsed() < most {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
}

/// Connections that are open.
pub static OPEN: std::sync::LazyLock<Arc<std::sync::atomic::AtomicUsize>> = std::sync::LazyLock::new(Default::default);

struct Counted;
impl Counted {
    fn one() -> Self {
        OPEN.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Counted
    }
}
impl Drop for Counted {
    fn drop(&mut self) {
        OPEN.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// Listen on a port, or take over the listener systemd holds for this program
/// (a socket unit). With one, a restart loses nobody: who comes in between
/// waits in line until the new program picks up.
pub async fn listen(bind: &str) -> io::Result<tokio::net::TcpListener> {
    use std::os::fd::FromRawFd;
    let port = bind.rsplit(':').next().unwrap_or("");
    let mine = std::env::var("LISTEN_PID").ok().and_then(|p| p.parse::<u32>().ok()) == Some(std::process::id());
    let count: i32 = if mine { std::env::var("LISTEN_FDS").ok().and_then(|n| n.parse().ok()).unwrap_or(0) } else { 0 };
    for fd in 3..3 + count {
        // SAFETY: systemd hands over open sockets from number 3 on. Each is
        // looked at once and let go of again unless it is taken here.
        let listener = std::mem::ManuallyDrop::new(unsafe { std::net::TcpListener::from_raw_fd(fd) });
        if listener.local_addr().is_ok_and(|a| a.port().to_string() == port) {
            let listener = std::mem::ManuallyDrop::into_inner(listener);
            listener.set_nonblocking(true)?;
            tracing::info!("taking over the listener for port {port}");
            return tokio::net::TcpListener::from_std(listener);
        }
    }
    tokio::net::TcpListener::bind(bind).await
}

/// The next connection. Once this program is asked to end it takes no more:
/// one accepted in the last moment would be cut off, while one left in line
/// is served by the program that comes after.
async fn next(listener: &tokio::net::TcpListener, ending: &Ending) -> io::Result<(tokio::net::TcpStream, std::net::SocketAddr)> {
    let mut ending = ending.clone();
    tokio::select! {
        biased;
        _ = async { let _ = ending.wait_for(|e| *e).await.map(|_| ()); } => std::future::pending().await,
        accepted = listener.accept() => accepted,
    }
}

/// Serve the panel to the edge, over a socket on this machine.
pub async fn serve_unix<S>(listener: tokio::net::UnixListener, app: S, ending: Ending) -> io::Result<()>
where
    S: AppService,
    S::Future: Send,
{
    loop {
        let (stream, _) = listener.accept().await?;
        tokio::spawn(serve_connection(stream, app.clone(), None, ending.clone()));
    }
}

/// Serve plain HTTP.
///
/// The right choice for local use, and behind a proxy that has already
/// terminated TLS.
pub async fn serve_plain<S>(bind: &str, app: S, ending: Ending) -> io::Result<()>
where
    S: AppService,
    S::Future: Send,
{
    let listener = listen(bind).await?;
    tracing::info!("listening on http://{bind}");
    loop {
        let (stream, peer) = next(&listener, &ending).await?;
        tokio::spawn(serve_connection(stream, app.clone(), Some(peer), ending.clone()));
    }
}

/// Serve HTTPS, answering each connection with the certificate for the
/// hostname it asked for.
///
/// The certificates themselves come and go in `certs` while this runs; nothing
/// here has to be rebuilt, and no site notices another one being added.
pub async fn serve_tls<S>(bind: &str, app: S, certs: Arc<pro_certs::CertStore>, ending: Ending) -> io::Result<()>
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

    let listener = listen(bind).await?;
    tracing::info!("listening on https://{bind}");
    loop {
        let (tcp, peer) = match next(&listener, &ending).await {
            Ok(accepted) => accepted,
            Err(e) => {
                // Out of file handles, usually. Waiting lets some close;
                // looping would spin on the same error.
                tracing::warn!("could not accept a connection: {e}");
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                continue;
            }
        };
        let (app, everyday, checking, ending) = (app.clone(), everyday.clone(), checking.clone(), ending.clone());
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
                Ok(Ok(Some(tls))) => serve_connection(tls, app, Some(peer), ending).await,
                Ok(Ok(None)) => {}
                Ok(Err(e)) => tracing::debug!("TLS connection from {peer} failed: {e}"),
                Err(_) => tracing::debug!("TLS connection from {peer} timed out"),
            }
        });
    }
}

/// How long somebody may take to say what they want, and a connection stay
/// open without a word. Without a limit a few thousand slow connections are
/// enough to keep everybody else out.
const PATIENCE: std::time::Duration = std::time::Duration::from_secs(30);

fn patient() -> ConnBuilder<TokioExecutor> {
    let mut builder = ConnBuilder::new(TokioExecutor::new());
    builder.http1().timer(TokioTimer::new()).header_read_timeout(PATIENCE);
    builder.http2().timer(TokioTimer::new()).keep_alive_interval(PATIENCE).keep_alive_timeout(PATIENCE).max_concurrent_streams(128);
    builder
}

/// Serve one accepted connection, letting hyper negotiate HTTP/1.1 or HTTP/2
/// from whatever ALPN settled on.
async fn serve_connection<I, S>(stream: I, app: S, peer: Option<std::net::SocketAddr>, mut ending: Ending)
where
    I: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
    S: AppService,
    S::Future: Send,
{
    let _counted = Counted::one();
    let service = hyper::service::service_fn(move |mut req: hyper::Request<hyper::body::Incoming>| {
        // The peer address, which `pro_web::client_ip` reads back out. Without
        // this a session row has no address and a tenant gets no
        // `X-Forwarded-For`.
        if let Some(peer) = peer {
            req.extensions_mut().insert(axum::extract::ConnectInfo(peer));
        }
        app.clone().call(req.map(axum::body::Body::new))
    });

    let builder = patient();
    // Upgrades keep websockets working through the proxy, which Vuuut's
    // admin uses for live previews.
    let connection = builder.serve_connection_with_upgrades(TokioIo::new(stream), service);
    tokio::pin!(connection);
    let served = tokio::select! {
        done = connection.as_mut() => done,
        _ = async { let _ = ending.wait_for(|e| *e).await.map(|_| ()); } => {
            // What is on its way is finished, and the browser told to come
            // back over a new connection.
            connection.as_mut().graceful_shutdown();
            connection.await
        }
    };
    if let Err(e) = served {
        tracing::debug!("connection error: {e}");
    }
}

/// A plain-HTTP listener that redirects to HTTPS.
///
/// Also the port Let's Encrypt's HTTP-01 challenge would arrive on, which is
/// why the challenge path is forwarded to the application rather than
/// redirected: a redirect would fail the challenge.
pub async fn serve_http_redirect<S>(port: u16, app: S, ending: Ending) -> io::Result<()>
where
    S: AppService,
    S::Future: Send,
{
    let bind = format!("0.0.0.0:{port}");
    let listener = listen(&bind).await?;
    tracing::info!("redirecting http://{bind} to https");

    loop {
        let (stream, peer) = next(&listener, &ending).await?;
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

            if let Err(e) = patient()
                .serve_connection(TokioIo::new(stream), service)
                .await
            {
                tracing::debug!("redirect connection error: {e}");
            }
        });
    }
}
