//! Telling other servers what happened to a site.
//!
//! The addresses are typed by customers, so nothing here may reach what only
//! this server can: a name is looked up once, refused when it leads to a
//! private address, and the request goes to exactly what was checked.
use hmac::{Hmac, Mac};
use pro_core::secret_box::SecretBox;
use pro_core::{ProError, Result};
use pro_db::api as rows;
use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use crate::state::AppState;

/// How long after a try that failed the next one comes, in minutes.
const AGAIN: [i64; 5] = [1, 5, 30, 120, 480];

fn aad(id: &str) -> String {
    format!("hook:{id}")
}

/// Whether an address is on the open internet.
fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => {
            let [a, b, c, _] = v.octets();
            !(v.is_private() || v.is_loopback() || v.is_link_local() || v.is_unspecified() || v.is_broadcast() || v.is_multicast() || v.is_documentation()
                || a == 0 || a >= 240 || (a == 100 && (64..128).contains(&b)) || (a == 192 && b == 0 && c == 0) || (a == 198 && (18..20).contains(&b)))
        }
        IpAddr::V6(v) => {
            if let Some(v4) = v.to_ipv4_mapped() {
                return is_public(IpAddr::V4(v4));
            }
            let first = v.segments()[0];
            // Only what is handed out: 2000::/3, without the ways back into
            // IPv4 (6to4, Teredo) and the examples.
            first & 0xe000 == 0x2000 && first != 0x2002 && !(first == 0x2001 && matches!(v.segments()[1], 0 | 0xdb8))
        }
    }
}

/// An address somebody typed, when it is one that may be called.
pub(crate) fn parse(state: &AppState, url: &str) -> Result<reqwest::Url> {
    let bad = |why: &str| ProError::BadRequest(why.into());
    if url.len() > 900 {
        return Err(bad("That address is too long."));
    }
    let parsed = reqwest::Url::parse(url).map_err(|_| bad("Type the whole address, beginning with https://."))?;
    let local = state.config.host_is_local();
    if parsed.scheme() != "https" && !(local && parsed.scheme() == "http") {
        return Err(bad("The address has to begin with https://."));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(bad("Leave the name and password out of the address. Check the signature instead."));
    }
    if parsed.host_str().is_none_or(str::is_empty) {
        return Err(bad("Type the whole address, beginning with https://."));
    }
    Ok(parsed)
}

/// Where the name leads, when all of it is public. On somebody's own computer
/// everything goes, or nothing could be tried there.
pub(crate) async fn look_up(state: &AppState, url: &reqwest::Url) -> Result<Vec<SocketAddr>> {
    let port = url.port_or_known_default().unwrap_or(443);
    let host = url.host_str().unwrap_or("").trim_start_matches('[').trim_end_matches(']').to_string();
    let found: Vec<SocketAddr> = tokio::time::timeout(Duration::from_secs(5), tokio::net::lookup_host((host.as_str(), port)))
        .await
        .ok()
        .and_then(|r| r.ok())
        .map(|a| a.collect())
        .unwrap_or_default();
    if found.is_empty() {
        return Err(ProError::BadRequest(format!("{host} was not found.")));
    }
    if !state.config.host_is_local() && found.iter().any(|a| !is_public(a.ip())) {
        return Err(ProError::BadRequest(format!("{host} is not an address on the internet.")));
    }
    Ok(found)
}

/// Keep a new address. Its secret, to show once.
pub async fn add(state: &AppState, account_id: Option<&str>, url: &str, events: &[String]) -> Result<(String, String)> {
    let parsed = parse(state, url.trim())?;
    look_up(state, &parsed).await?;
    let known: Vec<&str> = rows::EVENTS.iter().map(|(e, _)| *e).filter(|e| events.iter().any(|x| x == e)).collect();
    if known.is_empty() {
        return Err(ProError::BadRequest("Choose what you want to be told about.".into()));
    }
    let events = if known.len() == rows::EVENTS.len() { "*".to_string() } else { known.join(",") };
    let id = pro_core::ids::object_id();
    let secret = format!("vps_{}", pro_core::ids::secret_token());
    let sealed = SecretBox::load_or_create(&state.config.data_dir())?.seal(&secret, &aad(&id))?;
    rows::add_hook(&state.db, &id, account_id, parsed.as_str(), &sealed, &events).await?;
    Ok((id, secret))
}

/// What proves that a message is ours: `t=<time>,v1=<HMAC-SHA256 of
/// "<time>.<body>">`.
pub fn signature(secret: &str, at: i64, body: &str) -> String {
    let mut mac = Hmac::<sha2::Sha256>::new_from_slice(secret.as_bytes()).expect("any length of key");
    mac.update(format!("{at}.{body}").as_bytes());
    format!("t={at},v1={}", hex::encode(mac.finalize().into_bytes()))
}

/// The job behind one message.
pub async fn send(state: &AppState, id: &str) -> Result<()> {
    let Ok(m) = rows::hook_message(&state.db, id).await else { return Ok(()) };
    let hook = rows::get_hook(&state.db, &m.hook_id).await?;
    if m.state != "waiting" {
        return Ok(());
    }
    if !hook.is_on {
        return rows::hook_result(&state.db, &m, false, "Switched off", true).await;
    }
    let (sent, answer) = match post(state, &hook, &m).await {
        Ok(status) => ((200..300).contains(&status), format!("Answered {status}")),
        Err(e) => (false, e.public_message()),
    };
    let next = AGAIN.get(m.attempts as usize);
    rows::hook_result(&state.db, &m, sent, &answer, next.is_none()).await?;
    if let (false, Some(minutes)) = (sent, next) {
        let at = (chrono::Utc::now() + chrono::Duration::minutes(*minutes)).format("%Y-%m-%dT%H:%M:%SZ").to_string();
        pro_db::jobs::enqueue_at(&state.db, "send_hook", None, serde_json::json!({"message": m.id}), &at).await?;
    }
    Ok(())
}

async fn post(state: &AppState, hook: &rows::Hook, m: &rows::HookMessage) -> Result<u16> {
    let url = parse(state, &hook.url)?;
    let to = look_up(state, &url).await?;
    let secret = SecretBox::load_or_create(&state.config.data_dir())?
        .open(&hook.secret, &aad(&hook.id))
        .ok_or_else(|| ProError::Unavailable("Its secret cannot be read any more. Add the address again.".into()))?;
    let no = |e: reqwest::Error| ProError::Unavailable(if e.is_timeout() { "No answer in 10 seconds".into() } else { "Could not connect".into() });
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .resolve_to_addrs(url.host_str().unwrap_or(""), &to)
        .build()
        .map_err(no)?;
    let answer = client
        .post(url)
        .header("content-type", "application/json")
        .header("user-agent", "Vuuut-Pro-Webhooks/1")
        .header("vuuut-event", &m.event)
        .header("vuuut-signature", signature(&secret, chrono::Utc::now().timestamp(), &m.body))
        .body(m.body.clone())
        .send()
        .await
        .map_err(no)?;
    Ok(answer.status().as_u16())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_open_internet_is_called() {
        for no in ["127.0.0.1", "10.1.2.3", "172.16.0.1", "192.168.1.1", "169.254.169.254", "100.64.0.1", "0.0.0.0", "224.0.0.1", "255.255.255.255", "::1", "fe80::1", "fc00::1", "::ffff:127.0.0.1", "2002:7f00:1::", "::"] {
            assert!(!is_public(no.parse().unwrap()), "{no}");
        }
        for yes in ["1.1.1.1", "31.220.20.163", "2606:4700::1111", "::ffff:8.8.8.8"] {
            assert!(is_public(yes.parse().unwrap()), "{yes}");
        }
    }

    #[test]
    fn a_signature_covers_the_time_and_the_text() {
        let s = signature("k", 5, "{}");
        assert!(s.starts_with("t=5,v1=") && s.len() == 7 + 64);
        assert_ne!(s, signature("k", 6, "{}"));
        assert_ne!(s, signature("k", 5, "{ }"));
    }
}
