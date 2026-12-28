//! Forwarding a request to a tenant process.
//!
//! A reverse proxy, with four things it must get right:
//!
//! * **Stream bodies.** A tenant serves images and accepts uploads; buffering
//!   either in the edge would make memory use a function of the largest file
//!   any customer touches.
//! * **Strip hop-by-hop headers.** `Connection`, `Keep-Alive`,
//!   `Transfer-Encoding` and friends describe *this* connection and must not
//!   be relayed onto the next one.
//! * **Set `X-Forwarded-*` authoritatively.** The tenant is behind this proxy
//!   and has no other way to know the visitor's address or that the browser
//!   was on HTTPS. Equally, whatever the client *sent* in those headers must
//!   be discarded, or a visitor can forge their own IP in a site's analytics.
//! * **Wake a sleeping tenant.** Hibernation is invisible only if the first
//!   request waits for the start instead of failing.
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use pro_core::net::{is_inside, Range};
use pro_core::{ProError, Result};

/// Headers that describe a single connection and must not be forwarded.
///
/// `Host` is handled separately — it is rewritten rather than dropped.
const HOP_BY_HOP: &[&str] = &[
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
];

/// Headers a client must never be able to dictate.
///
/// All of these are set by this proxy from what it actually observed. If an
/// inbound value survived, a visitor could claim any IP address — poisoning a
/// site's analytics and any rate limiting keyed on it — or claim HTTPS on a
/// plain connection.
const CLIENT_CONTROLLED: &[&str] = &[
    "x-forwarded-for",
    "x-forwarded-proto",
    "x-forwarded-host",
    "x-forwarded-port",
    "x-real-ip",
    "forwarded",
    // The platform's own way into a site, which is refused at the edge as
    // well. Nobody outside has a use for it.
    "x-vuuut-platform",
    // Between another website and the edge, which has read them by now. The
    // site has no use for the key.
    KEY_HEADER,
    VISITOR_HEADER,
];

/// How another website that passes folders on to a site here proves itself.
pub const KEY_HEADER: &str = "x-vuuut-key";
/// The address of the visitor it passes on, believed only with that key.
pub const VISITOR_HEADER: &str = "x-vuuut-visitor";

/// A pooled HTTP client for talking to tenant processes.
#[derive(Clone)]
pub struct Forwarder {
    client: Client<HttpConnector, axum::body::Body>,
}

impl Default for Forwarder {
    fn default() -> Self {
        Self::new()
    }
}

impl Forwarder {
    pub fn new() -> Self {
        let mut connector = HttpConnector::new();
        // Tenants are on loopback, so a connect should be instant; a long
        // timeout here would only delay noticing a dead process.
        connector.set_connect_timeout(Some(std::time::Duration::from_secs(5)));
        connector.set_nodelay(true);

        let client = Client::builder(TokioExecutor::new())
            // Keeping connections alive matters: a site serving a page plus
            // twenty assets would otherwise pay a fresh TCP handshake for each.
            .pool_idle_timeout(std::time::Duration::from_secs(90))
            .pool_max_idle_per_host(16)
            .build(connector);

        Self { client }
    }

    /// Send `request` to the tenant on `port` and return its response.
    pub async fn send(
        &self,
        mut request: axum::extract::Request,
        port: u16,
        client_ip: Option<std::net::IpAddr>,
        public_host: &str,
        client_scheme: &str,
    ) -> Result<axum::response::Response> {
        let path_and_query = request
            .uri()
            .path_and_query()
            .map(|p| p.as_str().to_string())
            .unwrap_or_else(|| "/".into());

        prepare(&mut request, client_ip, public_host, client_scheme);
        *request.uri_mut() = format!("http://127.0.0.1:{port}{path_and_query}")
            .parse()
            .map_err(|e| ProError::internal(format!("could not build tenant uri: {e}")))?;
        // The tenant hop is plain HTTP/1.1 whatever the browser spoke. A
        // request still marked HTTP/2 (every browser over TLS) is refused by
        // the HTTP/1 client with `UserUnsupportedVersion`, i.e. a 503.
        *request.version_mut() = axum::http::Version::HTTP_11;

        let response = self.client.request(request).await.map_err(|e| {
            // A tenant that was up a moment ago and is not now: the sweeper
            // will notice, and the visitor gets a retryable error rather than
            // a stack trace.
            ProError::Unavailable(format!("tenant on port {port} did not respond: {e}"))
        })?;

        let (mut parts, body) = response.into_parts();
        for name in HOP_BY_HOP {
            parts.headers.remove(*name);
        }
        Ok(axum::response::Response::from_parts(
            parts,
            axum::body::Body::new(body),
        ))
    }
}

/// Take off what the visitor may not say, and put on what was seen.
fn prepare(request: &mut axum::extract::Request, client_ip: Option<std::net::IpAddr>, public_host: &str, client_scheme: &str) {
    let headers = request.headers_mut();

    for name in HOP_BY_HOP.iter().chain(CLIENT_CONTROLLED) {
        headers.remove(*name);
    }

    // The tenant's Vuuut builds absolute URLs from its configured `url`,
    // not from this header, so `Host` is mostly informational — but it is
    // what a `Host`-based check inside the site would see, so it carries
    // the hostname the visitor actually used.
    use axum::http::HeaderValue;
    if let Ok(value) = HeaderValue::from_str(public_host) {
        headers.insert(axum::http::header::HOST, value.clone());
        headers.insert("x-forwarded-host", value);
    }
    if let Some(ip) = client_ip {
        if let Ok(value) = HeaderValue::from_str(&ip.to_string()) {
            headers.insert("x-forwarded-for", value.clone());
            headers.insert("x-real-ip", value);
        }
    }
    if let Ok(value) = HeaderValue::from_str(client_scheme) {
        headers.insert("x-forwarded-proto", value);
    }
}

/// Hand a request to the panel, which is another program on this machine. It
/// listens on a socket in a folder that sites cannot see.
pub async fn to_panel(
    socket: &std::path::Path,
    mut request: axum::extract::Request,
    client_ip: Option<std::net::IpAddr>,
    public_host: &str,
    client_scheme: &str,
) -> Result<axum::response::Response> {
    let away = |e: &dyn std::fmt::Display| {
        tracing::warn!("the panel at {}: {e}", socket.display());
        ProError::Unavailable("The dashboard is restarting. Please try again in a moment.".into())
    };
    let path = request.uri().path_and_query().map(|p| p.as_str().to_string()).unwrap_or_else(|| "/".into());
    prepare(&mut request, client_ip, public_host, client_scheme);
    *request.uri_mut() = path.parse().map_err(|e| ProError::internal(format!("could not build the panel's uri: {e}")))?;
    *request.version_mut() = axum::http::Version::HTTP_11;
    let stream = tokio::net::UnixStream::connect(socket).await.map_err(|e| away(&e))?;
    // A connection for each request: these are a person's clicks, not a
    // page's forty pictures.
    let (mut sender, connection) =
        hyper::client::conn::http1::handshake(hyper_util::rt::TokioIo::new(stream)).await.map_err(|e| away(&e))?;
    tokio::spawn(async move {
        if let Err(e) = connection.await {
            tracing::debug!("connection to the panel: {e}");
        }
    });
    let response = sender.send_request(request).await.map_err(|e| away(&e))?;
    let (mut parts, body) = response.into_parts();
    for name in HOP_BY_HOP {
        parts.headers.remove(*name);
    }
    Ok(axum::response::Response::from_parts(parts, axum::body::Body::new(body)))
}

/// Where a visitor is.
///
/// Behind a proxy that is in `X-Forwarded-For`, which every proxy adds the
/// address it was called from to the end of. The beginning is whatever the
/// visitor sent themselves, so the list is read from the end, past the proxies
/// that are part of this installation: those on this machine and its private
/// network, and those named in `ssl.proxies`.
pub fn client_ip(
    headers: &axum::http::HeaderMap,
    socket_addr: Option<std::net::SocketAddr>,
    behind_proxy: bool,
    proxies: &[Range],
) -> Option<std::net::IpAddr> {
    let peer = socket_addr.map(|a| a.ip());
    if !behind_proxy {
        return peer;
    }
    let mut nearest = None;
    let lines: Vec<&str> = headers.get_all("x-forwarded-for").iter().filter_map(|v| v.to_str().ok()).collect();
    for entry in lines.iter().rev().flat_map(|l| l.rsplit(',')) {
        // Something that is no address ends the part that can be trusted.
        let Ok(ip) = entry.trim().parse::<std::net::IpAddr>() else { break };
        nearest = Some(ip);
        if !is_inside(ip) && !proxies.iter().any(|p| p.has(ip)) {
            return Some(ip);
        }
    }
    nearest.or(peer)
}

/// The scheme the *browser* used.
///
/// A tenant needs this to decide whether to mark its cookies secure, and it
/// cannot tell from its own connection, which is always plain HTTP.
pub fn client_scheme(
    headers: &axum::http::HeaderMap,
    edge_is_tls: bool,
    behind_proxy: bool,
) -> &'static str {
    if edge_is_tls {
        return "https";
    }
    if behind_proxy {
        if let Some(proto) = headers.get("x-forwarded-proto").and_then(|v| v.to_str().ok()) {
            // Several hops each append; the first is what the browser used.
            if proto.split(',').next().map(str::trim) == Some("https") {
                return "https";
            }
        }
    }
    "http"
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::{HeaderMap, HeaderValue};

    fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
        use axum::http::HeaderName;
        let mut h = HeaderMap::new();
        for (k, v) in pairs {
            h.insert(HeaderName::try_from(*k).unwrap(), HeaderValue::from_str(v).unwrap());
        }
        h
    }

    fn socket(ip: &str) -> Option<std::net::SocketAddr> {
        Some(format!("{ip}:12345").parse().unwrap())
    }

    /// Without a proxy in front, the socket is the only truth — a header
    /// claiming otherwise is a forgery attempt.
    fn at(value: &str, peer: &str, behind: bool, proxies: &[Range]) -> String {
        client_ip(&headers(&[("x-forwarded-for", value)]), socket(peer), behind, proxies).unwrap().to_string()
    }

    #[test]
    fn a_visitor_cannot_choose_their_address() {
        // Without a proxy the header is only what the visitor says.
        assert_eq!(at("1.2.3.4", "198.51.100.9", false, &[]), "198.51.100.9");
        // Behind one, what they sent is in front of what the proxy saw.
        assert_eq!(at("1.2.3.4, 198.51.100.9", "127.0.0.1", true, &[]), "198.51.100.9");
        assert_eq!(at("127.0.0.1, 198.51.100.9, 10.0.0.2", "127.0.0.1", true, &[]), "198.51.100.9");
        assert_eq!(at("1.2.3.4, nonsense", "10.0.0.9", true, &[]), "10.0.0.9");
    }

    #[test]
    fn a_proxy_elsewhere_is_read_past_when_it_is_named() {
        let edge = [Range::parse("173.245.48.0/20").unwrap()];
        assert_eq!(at("1.2.3.4, 198.51.100.9, 173.245.48.7", "127.0.0.1", true, &edge), "198.51.100.9");
        assert_eq!(at("198.51.100.9, 173.245.48.7", "127.0.0.1", true, &[]), "173.245.48.7");
    }

    #[test]
    fn an_office_behind_the_same_network_keeps_its_address() {
        assert_eq!(at("192.168.1.20", "127.0.0.1", true, &[]), "192.168.1.20");
        assert_eq!(at("2001:db8::1", "127.0.0.1", true, &[]), "2001:db8::1");
        assert_eq!(client_ip(&HeaderMap::new(), socket("10.0.0.9"), true, &[]).unwrap().to_string(), "10.0.0.9");
        assert!(client_ip(&HeaderMap::new(), None, true, &[]).is_none());
    }

    #[test]
    fn reports_https_when_the_edge_terminates_tls() {
        assert_eq!(client_scheme(&HeaderMap::new(), true, false), "https");
    }

    #[test]
    fn reports_https_from_a_trusted_proxy_header() {
        let h = headers(&[("x-forwarded-proto", "https")]);
        assert_eq!(client_scheme(&h, false, true), "https");
        // Several hops: the first is the browser's.
        let chained = headers(&[("x-forwarded-proto", "https, http")]);
        assert_eq!(client_scheme(&chained, false, true), "https");
    }

    /// A client must not be able to claim HTTPS on a plain connection.
    #[test]
    fn ignores_a_forged_proto_header() {
        let h = headers(&[("x-forwarded-proto", "https")]);
        assert_eq!(client_scheme(&h, false, false), "http");
    }

    #[test]
    fn plain_http_is_plain_http() {
        assert_eq!(client_scheme(&HeaderMap::new(), false, false), "http");
        let h = headers(&[("x-forwarded-proto", "http")]);
        assert_eq!(client_scheme(&h, false, true), "http");
    }

    /// Every header a client could use to lie about itself is in the strip
    /// list. A new one added to the proxy without being stripped would be
    /// forgeable.
    #[test]
    fn every_forwarded_header_we_set_is_also_stripped() {
        for set_by_us in ["x-forwarded-for", "x-real-ip", "x-forwarded-proto", "x-forwarded-host"] {
            assert!(
                CLIENT_CONTROLLED.contains(&set_by_us),
                "{set_by_us} is set by the proxy but not stripped from the request"
            );
        }
    }

    /// Hop-by-hop headers describe one connection and must not be relayed.
    #[test]
    fn strips_the_hop_by_hop_set() {
        for name in ["connection", "keep-alive", "transfer-encoding", "upgrade", "te"] {
            assert!(HOP_BY_HOP.contains(&name), "{name} must be stripped");
        }
        // Host is rewritten rather than dropped, so it must not be in the list.
        assert!(!HOP_BY_HOP.contains(&"host"));
    }

    /// A browser on HTTP/2 must still reach a tenant, which only speaks
    /// HTTP/1.1 on loopback. Before the version was rewritten every such
    /// request failed with `UserUnsupportedVersion` and the visitor saw a 503.
    #[tokio::test]
    async fn an_http2_request_is_forwarded_to_an_http1_tenant() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let app = axum::Router::new().route("/", axum::routing::get(|| async { "tenant" }));
            axum::serve(listener, app).await.unwrap();
        });

        let request = axum::http::Request::builder()
            .uri("https://dripthemes.example/")
            .version(axum::http::Version::HTTP_2)
            .body(axum::body::Body::empty())
            .unwrap();
        let response = Forwarder::new()
            .send(request, port, None, "dripthemes.example", "https")
            .await
            .expect("an HTTP/2 request reaches the HTTP/1.1 tenant");
        assert_eq!(response.status(), axum::http::StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), 1024).await.unwrap();
        assert_eq!(&body[..], b"tenant");
    }
}
