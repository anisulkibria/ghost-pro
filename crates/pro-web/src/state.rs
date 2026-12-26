//! What every handler needs.
use pro_core::{Config, Effective};
use pro_db::{SettingsStore, Db};
use pro_mail::Mailer;
use pro_proxy::{Forwarder, Router as HostRouter};
use pro_supervisor::Supervisor;
use std::sync::Arc;

#[derive(Clone)]
pub struct AppState {
    pub db: Db,
    pub config: Arc<Config>,
    pub settings: Arc<SettingsStore>,
    pub supervisor: Arc<Supervisor>,
    pub hosts: Arc<HostRouter>,
    pub forwarder: Forwarder,
    /// Every certificate the edge answers with.
    pub certs: Arc<pro_certs::CertStore>,
    /// Counts attempts on the forms anybody can reach.
    pub throttle: Arc<crate::throttle::Throttle>,
    /// What every site uses, counted since it was last written down.
    pub metering: Arc<crate::metering::Metering>,
    /// What the tools on a site's page keep in memory.
    pub tools: Arc<Tools>,
}

#[derive(Default)]
pub struct Tools {
    /// What the edge does before it asks a site.
    pub rules: crate::rules::Book,
    /// Visits on their way to the visitor logs.
    pub visits: crate::logs::Visits,
    /// Databases the owner has open.
    pub passes: crate::database::Passes,
    /// Sites that do not answer.
    pub down: crate::health::Down,
}

impl AppState {
    /// The live settings — the config file with the operator's console
    /// changes on top.
    ///
    /// Called per request rather than held, so a setting changed in the
    /// console takes effect on the next request without a restart.
    pub fn live(&self) -> Arc<Effective> {
        self.settings.current()
    }

    /// A mailer built from the current settings.
    ///
    /// Built per send rather than once at boot for the same reason: an
    /// operator who fixes their SMTP details in the console expects the next
    /// email to use them.
    pub fn mailer(&self) -> Mailer {
        let live = self.live();
        Mailer::new(live.mail(), live.platform_name())
    }

    /// Email somebody, and note on their account that it was sent.
    ///
    /// Every message to a customer goes through here, so that staff can answer
    /// “did you send me that?”.
    pub async fn send(&self, message: pro_mail::Message) -> pro_core::Result<()> {
        let mailer = self.mailer();
        let (to, subject) = (message.to.clone(), message.subject.clone());
        let sent = mailer.send(message).await;
        let problem = match (&sent, mailer.not_live_reason()) {
            (Err(e), _) => e.to_string(),
            (_, Some(reason)) => format!("Not sent: {reason}"),
            _ => String::new(),
        };
        pro_db::subscribers::sent(&self.db, &to, &subject, &problem).await;
        sent
    }

    /// Where this visitor is, for counting attempts.
    pub fn visitor_ip(
        &self,
        headers: &axum::http::HeaderMap,
        client: crate::client_ip::ClientAddr,
    ) -> Option<std::net::IpAddr> {
        pro_proxy::client_ip(headers, client.0, self.config.ssl.behind_proxy)
    }

    /// Email a customer something nobody just asked for: a trial that ended, a
    /// site that was hidden.
    ///
    /// Only from a platform on a public address. A local install often holds
    /// real SMTP details and a copy of real customers, and its clock is as
    /// good as the live one's, so it would send them the same messages about
    /// sites that are not theirs. What a person asks for on the screen (a
    /// confirmation link, a password reset) still goes out, because that is
    /// how sign-up is tested locally.
    pub async fn notify(&self, message: pro_mail::Message) {
        if !self.sends_notices() {
            tracing::info!("local install: not emailing a customer “{}”", message.subject);
            return;
        }
        if let Err(e) = self.send(message).await {
            tracing::warn!("could not email a customer: {e}");
        }
    }

    /// Whether [`Self::notify`] sends anything here.
    pub fn sends_notices(&self) -> bool {
        !self.config.host_is_local()
    }

    pub fn platform_name(&self) -> String {
        self.live().platform_name()
    }

    /// What every page needs to draw its own frame: the platform's name, and
    /// the colour scheme this visitor asked for.
    ///
    /// Taken together because every error path needs both and neither can be
    /// read from `AppState` alone — the scheme is in a cookie. Resolving it
    /// once, at the top of a handler, is also what keeps it out of the
    /// `Result` plumbing in [`crate::reply`].
    pub fn chrome(&self, headers: &axum::http::HeaderMap) -> Chrome {
        Chrome { platform: self.platform_name(), theme: crate::auth::theme(headers) }
    }

    /// Absolute URL for a path on the platform.
    pub fn url(&self, path: &str) -> String {
        format!("{}{}", self.config.canonical_url(), path)
    }

    /// Whether cookies may be marked `Secure`.
    ///
    /// Drives the cookie *name* as well as the flag: the `__Host-` prefix is
    /// ignored by browsers unless the cookie is secure, so on plain HTTP the
    /// prefixed name would be set and silently dropped, and nobody could sign
    /// in locally.
    pub fn secure_cookies(&self) -> bool {
        self.config.public_tls()
    }
}

/// The page frame: who is serving this, and in which colour scheme.
///
/// Carried as one value because every error path needs both, and neither can
/// be read from [`AppState`] alone — the colour scheme is in a cookie.
#[derive(Clone)]
pub struct Chrome {
    pub platform: String,
    pub theme: crate::view::Theme,
}

impl Chrome {
    /// For the few places with no request to read a cookie from — a background
    /// task rendering a page, or a test.
    pub fn plain(platform: impl Into<String>) -> Self {
        Self { platform: platform.into(), theme: crate::view::Theme::default() }
    }
}
