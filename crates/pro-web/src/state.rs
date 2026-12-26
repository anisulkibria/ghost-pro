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
    /// The proxies in front that are not on this network.
    pub proxies: Arc<Vec<pro_core::net::Range>>,
    /// What every site uses, counted since it was last written down.
    pub metering: Arc<crate::metering::Metering>,
    /// What the tools on a site's page keep in memory.
    pub tools: Arc<Tools>,
    /// Which part of the platform this program is.
    pub role: Role,
}

/// The platform is one program, or three that can be restarted apart.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Role {
    /// Everything in one. Sites are its children and stop with it.
    #[default]
    All,
    /// Listens to the world: certificates, the way to each site, what it does
    /// before a site is asked. Needs neither of the others to pass on requests
    /// to sites that are up.
    Edge,
    /// The screens, sign-in and payments.
    Panel,
    /// Runs the sites and does all work on their files. The only one that may
    /// have to be root.
    Agent,
}

impl Role {
    /// Whether the sites' processes and folders are this program's.
    pub fn has_the_sites(self) -> bool {
        matches!(self, Role::All | Role::Agent)
    }
}

/// Something kept in memory by more than one of them has changed.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum News {
    /// Which address is whose.
    Hosts,
    /// What the edge does before a site is asked.
    Rules,
    /// Certificates, or an address that needs one.
    Certs,
    Settings,
}

impl News {
    const ALL: [News; 4] = [News::Hosts, News::Rules, News::Certs, News::Settings];
    fn name(self) -> &'static str {
        match self {
            News::Hosts => "hosts",
            News::Rules => "rules",
            News::Certs => "certs",
            News::Settings => "settings",
        }
    }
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
    /// Sites the kernel stopped for using too much memory.
    pub starved: Starved,
    /// The speed of sites over their traffic allowance.
    pub slow: std::sync::Arc<crate::overuse::Slow>,
}

#[derive(Default)]
pub struct Starved(std::sync::Mutex<std::collections::HashMap<String, std::time::Instant>>);

impl Starved {
    pub fn note(&self, tenant_id: &str) {
        self.0.lock().unwrap_or_else(|p| p.into_inner()).insert(tenant_id.to_string(), std::time::Instant::now());
    }
    /// In the last six hours.
    pub fn lately(&self, tenant_id: &str) -> bool {
        self.0.lock().unwrap_or_else(|p| p.into_inner()).get(tenant_id).is_some_and(|at| at.elapsed().as_secs() < 6 * 3600)
    }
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

    /// Forget what this program kept of something, and tell the others.
    pub fn tell(&self, news: News) {
        self.hear(news);
        if self.role != Role::All {
            let db = self.db.clone();
            tokio::spawn(async move {
                if let Err(e) = pro_db::versions::raise(&db, news.name()).await {
                    tracing::error!("could not tell the platform's other programs about {}: {e}", news.name());
                }
            });
        }
    }

    fn hear(&self, news: News) {
        match news {
            News::Hosts => self.hosts.invalidate_all(),
            News::Rules => self.tools.rules.forget(),
            News::Certs => self.certs.nudge.notify_one(),
            News::Settings => self.set_shares(),
        }
    }

    /// Tell the supervisor what a site on each plan may take of the server.
    pub fn set_shares(&self) {
        let live = self.live();
        // Earlier versions by their number, today's also without one.
        let mut shares: std::collections::HashMap<_, _> = live.old_plans().into_iter().chain(live.plans()).map(|p| (format!("{}@{}", p.slug, p.version), p.share())).collect();
        shares.extend(live.plans().into_iter().map(|p| (p.slug.clone(), p.share())));
        shares.insert(pro_core::plans::INTERNAL.into(), (None, None));
        self.supervisor.set_shares(shares);
    }

    /// Hear what the platform's other programs changed, for ever.
    pub async fn follow_news(self) {
        let mut seen: Option<std::collections::HashMap<String, i64>> = None;
        loop {
            match pro_db::versions::signals(&self.db).await {
                Ok(now) => {
                    for news in News::ALL {
                        let count = |m: &std::collections::HashMap<String, i64>| m.get(news.name()).copied().unwrap_or(0);
                        if seen.as_ref().is_some_and(|s| count(s) != count(&now)) {
                            self.learn(news).await;
                        }
                    }
                    seen = Some(now);
                }
                Err(e) => tracing::warn!("could not look for news: {e}"),
            }
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        }
    }

    async fn learn(&self, news: News) {
        let read = match news {
            News::Settings => self.settings.refresh(&self.db).await,
            News::Certs if self.config.ssl.enabled => crate::certificates::load(self).await.map(|_| ()),
            _ => Ok(()),
        };
        if let Err(e) = read {
            tracing::error!("could not read the new {}: {e}", news.name());
        }
        self.hear(news);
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
        pro_proxy::client_ip(headers, client.0, self.behind_proxy(), &self.proxies)
    }

    /// Whether the visitor's address is in a header. The panel is always
    /// behind the edge, which writes that header itself.
    pub fn behind_proxy(&self) -> bool {
        self.config.ssl.behind_proxy || self.role == Role::Panel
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
