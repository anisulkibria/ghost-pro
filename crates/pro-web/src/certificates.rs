//! Keeping every address on a certificate, and the screens for it.
//!
//! [`run`] is the background task: it works out which names need a
//! certificate, orders them one by one, and renews them in good time. The
//! rest is what the two dashboards show and do: install one now when it is
//! missing, or add one that was bought.
//!
//! The platform's own addresses can share one wildcard certificate, once the
//! owner has connected the DNS host of the zone in Settings → SSL. New sites
//! then have HTTPS from their first second, and none of them count towards
//! the certificate authority's weekly limit.
use axum::extract::{Multipart, Path, Query, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use pro_certs::acme::{Client, Proof};
use pro_certs::store::{wildcard_for, Source};
use pro_core::secret_box::SecretBox;
use pro_core::{Domain, DomainKind, DomainStatus, ProError, Result, StaffRole};
use pro_db::certificates::{self as rows, Certificate, ISSUED, UPLOADED};
use pro_proxy::domain_connect::Provider;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::auth;
use crate::reply::{self, redirect_with};
use crate::state::AppState;
use crate::view::{self, attr, esc, BannerKind, Flash, PillKind};

/// An uploaded certificate this close to its end is backed by a free one, so
/// a forgotten renewal costs nothing but the upgrade.
const BACKSTOP_DAYS: i64 = 5;
/// How long before the end its owner is told.
const WARN_DAYS: i64 = 21;

// ---------------------------------------------------------------------------
// Storage
// ---------------------------------------------------------------------------

fn sealed_for(hostname: &str, source: &str) -> String {
    format!("certificate:{hostname}:{source}")
}

fn source_of(source: &str) -> Source {
    if source == UPLOADED { Source::Uploaded } else { Source::Issued }
}

/// Save a certificate and start serving it. `pem` is the key and the chain.
async fn keep(state: &AppState, hostname: &str, source: &str, pem: &str) -> Result<()> {
    let split = pem
        .find("-----BEGIN CERTIFICATE-----")
        .ok_or_else(|| ProError::internal("a certificate with no certificate in it"))?;
    let (key, chain) = pem.split_at(split);
    if chain.len() > rows::MAX_CHAIN {
        return Err(ProError::BadRequest(
            "This certificate chain is too long. Leave out any certificates that are not needed."
                .into(),
        ));
    }
    let sealed = SecretBox::load_or_create(&state.config.data_dir())?
        .seal(key, &sealed_for(hostname, source))?;
    // Into the store first: if it cannot be served, it must not be saved.
    let info = state.certs.put(hostname, source_of(source), pem)?;
    let day = |t: DateTime<Utc>| t.format("%Y-%m-%dT%H:%M:%SZ").to_string();
    rows::save(
        &state.db,
        rows::Ready {
            hostname,
            source,
            chain_pem: chain,
            key_sealed: &sealed,
            names: &info.names.join(" "),
            issuer: &info.issuer,
            not_before: &day(info.not_before),
            not_after: &day(info.not_after),
        },
    )
    .await
}

/// Fill the store with everything already held. Called before the edge starts
/// listening, so the first visitor after a restart has HTTPS.
pub async fn load(state: &AppState) -> Result<usize> {
    let secrets = SecretBox::load_or_create(&state.config.data_dir())?;
    let mut held = 0;
    let all = rows::all(&state.db).await?;
    // One that was removed, by another of the platform's programs perhaps.
    state.certs.keep_only(|name, source| all.iter().any(|r| r.hostname == name && r.is_held() && source_of(&r.source) == source));
    for row in all {
        if !row.is_held() {
            continue;
        }
        let Some(key) = secrets.open(&row.key_sealed, &sealed_for(&row.hostname, &row.source)) else {
            tracing::error!(
                "the key for {} does not open: secrets/credentials.key has been replaced. A new \
                 certificate will be ordered",
                row.hostname
            );
            rows::remove(&state.db, &row.hostname, &row.source).await?;
            continue;
        };
        match state.certs.put(&row.hostname, source_of(&row.source), &format!("{key}{}", row.chain_pem)) {
            Ok(_) => held += 1,
            Err(e) => tracing::error!("the certificate for {} cannot be read: {e}", row.hostname),
        }
    }
    let shared = state.certs.load_shared(&state.config.cert_dir());
    if shared > 0 {
        tracing::info!("{shared} shared certificate(s) from an earlier version fill in until each site has its own");
    }
    Ok(held)
}

// ---------------------------------------------------------------------------
// Deciding what to order
// ---------------------------------------------------------------------------

/// A name that needs a certificate now.
#[derive(Debug, Clone, PartialEq)]
pub struct Due {
    pub name: String,
    /// How many tries in a row have failed. Every second one uses the other
    /// way of proving the domain.
    pub attempts: i64,
}

/// Which names to order, out of everything the platform serves.
///
/// `wildcards` are the platform's own `*.zone`s, when the owner has connected
/// their DNS.
pub fn due(wanted: &[String], held: &[Certificate], wildcards: &[String], now: DateTime<Utc>) -> Vec<Due> {
    let find = |name: &str, source: &str| held.iter().find(|c| c.hostname == name && c.source == source);
    let ends = |c: &Certificate| c.not_after.as_deref().and_then(pro_core::parse_iso);
    let still_good = |c: &Certificate, days: i64| {
        c.is_held() && ends(c).is_some_and(|end| end > now + chrono::Duration::days(days))
    };
    // Due when there is none, or in the last third of its life; and not while
    // waiting after a failure.
    let needs = |name: &str| -> Option<Due> {
        let row = find(name, ISSUED);
        if let Some(c) = row {
            if c.next_try_at.as_deref().and_then(pro_core::parse_iso).is_some_and(|t| t > now) {
                return None;
            }
            if c.is_held() && c.status != "pending" {
                let start = c.not_before.as_deref().and_then(pro_core::parse_iso)?;
                let end = ends(c)?;
                if now < end - (end - start) / 3 {
                    return None;
                }
            }
        }
        Some(Due { name: name.to_string(), attempts: row.map(|c| c.attempts).unwrap_or(0) })
    };

    let mut out: Vec<Due> = wildcards.iter().filter_map(|w| needs(w)).collect();
    for host in wanted {
        if find(host, UPLOADED).is_some_and(|c| still_good(c, BACKSTOP_DAYS)) {
            continue;
        }
        // Under a wildcard there is nothing to order, unless it cannot be
        // had: then each address gets its own rather than having none.
        let under = wildcard_for(host).filter(|w| wildcards.contains(w));
        let asked_for = find(host, ISSUED).is_some_and(|c| c.status == "pending" && c.is_held());
        if let (Some(star), false) = (under, asked_for) {
            let wild = find(&star, ISSUED);
            if wild.is_some_and(|c| still_good(c, 0)) || !wild.is_some_and(|c| c.attempts > 0) {
                continue;
            }
        }
        out.extend(needs(host));
    }
    out
}

/// Can a public certificate authority ever reach this name?
fn is_public(name: &str) -> bool {
    let name = name.trim_start_matches("*.");
    name.contains('.')
        && name.parse::<std::net::IpAddr>().is_err()
        && ![".localhost", ".local", ".internal", ".example", ".invalid"]
            .iter()
            .any(|end| name.ends_with(end))
}

/// Every hostname the edge answers for: the platform's own, the ones passed
/// to another server on this machine, and every live site address.
pub async fn wanted(state: &AppState) -> Result<Vec<String>> {
    let mut names = vec![state.config.host()];
    names.extend(state.config.passthrough.keys().map(|n| pro_core::normalize_host(n)));
    names.extend(pro_db::domains::all_routable(&state.db).await?.into_iter().map(|(d, _)| d));
    let mut seen = HashSet::new();
    names.retain(|n| is_public(n) && seen.insert(n.clone()));
    Ok(names)
}

/// The platform's wildcards, when the owner has connected their DNS: one for
/// the built-in site addresses, and one for the theme demos if those have a
/// zone of their own.
fn wildcards(state: &AppState) -> Vec<(String, Provider, String)> {
    let live = state.live();
    let Some((provider, token)) = live.wildcard_dns() else { return Vec::new() };
    let Some(provider) = Provider::from_slug(&provider) else { return Vec::new() };
    let base = state.config.subdomain_base.trim_matches('.').to_ascii_lowercase();
    let mut zones = vec![base];
    zones.extend(live.demo_zone());
    zones.dedup();
    zones.into_iter().filter(|z| is_public(z)).map(|z| (format!("*.{z}"), provider, token.clone())).collect()
}

// ---------------------------------------------------------------------------
// Ordering
// ---------------------------------------------------------------------------

/// Order and renew certificates for as long as the platform runs.
pub async fn run(state: AppState) {
    let ssl = &state.config.ssl;
    if !ssl.enabled {
        return;
    }
    let client = Arc::new(Client::lets_encrypt(
        &state.config.cert_dir(),
        ssl.email.as_deref(),
        ssl.staging,
    ));
    let busy: Arc<Mutex<HashSet<String>>> = Arc::default();
    // A few at a time: enough that one slow name does not hold up the rest,
    // few enough not to be taken for abuse.
    let slots = Arc::new(tokio::sync::Semaphore::new(4));

    loop {
        if let Err(e) = pass(&state, &client, &busy, &slots).await {
            tracing::error!("certificate pass failed: {e}");
        }
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(60)) => {}
            _ = state.certs.nudge.notified() => {}
        }
    }
}

async fn pass(
    state: &AppState,
    client: &Arc<Client>,
    busy: &Arc<Mutex<HashSet<String>>>,
    slots: &Arc<tokio::sync::Semaphore>,
) -> Result<()> {
    let wanted = wanted(state).await?;
    let held = rows::all(&state.db).await?;
    let wildcards = wildcards(state);
    let stars: Vec<String> = wildcards.iter().map(|(name, _, _)| name.clone()).collect();

    // Names nothing uses any more, such as a domain a customer removed.
    let in_use = pro_db::domains::names(&state.db).await?;
    for c in &held {
        if !wanted.contains(&c.hostname) && !in_use.contains(&c.hostname) && !c.hostname.starts_with("*.") {
            state.certs.remove(&c.hostname, source_of(&c.source));
            rows::remove(&state.db, &c.hostname, &c.source).await?;
        }
    }

    for d in due(&wanted, &held, &stars, Utc::now()) {
        if !busy.lock().unwrap_or_else(|p| p.into_inner()).insert(d.name.clone()) {
            continue;
        }
        let proof = match wildcards.iter().find(|(name, _, _)| *name == d.name) {
            Some((name, provider, token)) => {
                Proof::Dns(publisher(state, name, *provider, token))
            }
            _ if d.attempts % 2 == 1 => Proof::Http,
            _ => Proof::Tls,
        };
        let (state, client, busy, slots) = (state.clone(), client.clone(), busy.clone(), slots.clone());
        tokio::spawn(async move {
            let _slot = slots.acquire().await;
            order(&state, &client, &d.name, &proof).await;
            busy.lock().unwrap_or_else(|p| p.into_inner()).remove(&d.name);
        });
    }
    Ok(())
}

async fn order(state: &AppState, client: &Client, name: &str, proof: &Proof) {
    tracing::info!("ordering a certificate for {name}");
    let result = match client.order(&state.certs, name, proof).await {
        Ok(pem) => keep(state, name, ISSUED, &pem).await,
        Err(e) => Err(e),
    };
    match result {
        Ok(()) => {
            tracing::info!("{name} has a new certificate");
            // The other programs show it. This one has it already, and must
            // not start another round for it.
            if state.role != crate::state::Role::All {
                let _ = pro_db::versions::raise(&state.db, "certs").await;
            }
        }
        Err(e) => {
            tracing::warn!("no certificate for {name}: {e}");
            if let Err(e) = rows::failed(&state.db, name, &e.to_string()).await {
                tracing::error!("could not record that: {e}");
            }
        }
    }
}

/// How the proof for the wildcard is put in DNS.
fn publisher(state: &AppState, name: &str, provider: Provider, token: &str) -> pro_certs::acme::Publish {
    let base = name.trim_start_matches("*.").to_string();
    let creds: pro_proxy::dns_api::Credentials = [("token".to_string(), token.to_string())].into();
    let ctx = crate::dns_providers::api_context(state);
    Arc::new(move |value| {
        let (base, creds, ctx) = (base.clone(), creds.clone(), ctx.clone());
        Box::pin(async move {
            let zones = pro_proxy::dns_api::verify(provider, &creds, &ctx).await?;
            let zone = zones
                .iter()
                .filter(|z| base == **z || base.ends_with(&format!(".{z}")))
                .max_by_key(|z| z.len())
                .ok_or_else(|| {
                    ProError::BadRequest(format!(
                        "The {} token cannot see the zone that holds {base}. Check it in Settings → SSL.",
                        provider.name()
                    ))
                })?;
            let host = format!("_acme-challenge.{base}");
            let relative = host.strip_suffix(&format!(".{zone}")).unwrap_or(&host).to_string();
            let record = pro_proxy::dns::DnsRecord { kind: "TXT", name: relative, value: value.clone(), note: "" };
            pro_proxy::dns_api::apply(provider, zone, &creds, &ctx, &[record]).await?;
            pro_proxy::dns::wait_for_txt(&host, &value, Duration::from_secs(150)).await;
            Ok(())
        })
    })
}

/// Tell people whose own certificate is about to run out. Part of the hourly
/// housekeeping.
pub async fn warn_expiring(state: &AppState) -> Result<()> {
    let soon = Utc::now() + chrono::Duration::days(WARN_DAYS);
    for c in rows::all(&state.db).await? {
        let ends = c.not_after.as_deref().and_then(pro_core::parse_iso);
        if c.source != UPLOADED || c.warned_at.is_some() || !ends.is_some_and(|end| end < soon) {
            continue;
        }
        rows::mark_warned(&state.db, &c.id).await?;
        let Some(domain) = pro_db::domains::find_by_host(&state.db, &c.hostname).await? else { continue };
        let tenant = pro_db::tenants::get(&state.db, &domain.tenant_id).await?;
        let account = pro_db::accounts::get(&state.db, &tenant.account_id).await?;
        state
            .notify(pro_mail::templates::certificate_expiring(
                &state.platform_name(),
                &account.email,
                &account.name,
                &c.hostname,
                &day(c.not_after.as_deref()),
                &state.url(&format!("/dashboard/domains/{}", domain.id)),
            ))
            .await;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// What the screens show
// ---------------------------------------------------------------------------

/// A date as people write it: 4 March 2027.
fn day(iso: Option<&str>) -> String {
    iso.and_then(pro_core::parse_iso).map(|t| t.format("%-d %B %Y").to_string()).unwrap_or_default()
}

/// Everything known about one address's HTTPS.
pub struct Status {
    issued: Option<Certificate>,
    uploaded: Option<Certificate>,
    /// Read from what the edge would really answer with.
    serving: Option<pro_certs::Info>,
}

impl Status {
    pub async fn of(state: &AppState, host: &str) -> Result<Self> {
        Ok(Self {
            issued: rows::find(&state.db, host, ISSUED).await?,
            uploaded: rows::find(&state.db, host, UPLOADED).await?,
            serving: state.certs.serving(host),
        })
    }

    fn works(&self) -> bool {
        self.serving.as_ref().is_some_and(|i| i.not_after > Utc::now())
    }

    fn uploaded_is_serving(&self) -> bool {
        self.uploaded.as_ref().is_some_and(|c| c.is_valid())
    }

    /// An order is on its way and has not failed.
    fn waiting(&self) -> bool {
        !self.works() && self.issued.as_ref().is_none_or(|c| c.status == "pending")
    }
}

/// The HTTPS part of a domain's page.
///
/// `base` is where the buttons post, or `None` for somebody who may only look.
/// `may_upload` is whether this address may carry a certificate of its own.
pub async fn section(state: &AppState, d: &Domain, base: Option<&str>, may_upload: bool) -> Result<String> {
    let mut out = view::section("HTTPS");
    let fixed = |icon: &str, tint: &str, title: &str, detail: &str| {
        view::rows(&view::row(icon, tint, title, &esc(detail), ""))
    };
    if !state.config.public_tls() {
        out.push_str(&fixed("lock", "slate", "HTTPS is not enabled",
            "This platform serves plain HTTP, so there is no certificate to install."));
        return Ok(out);
    }
    if !state.config.ssl.enabled {
        out.push_str(&fixed("lock", "blue", "HTTPS is handled in front of the platform",
            "Certificates are managed by the proxy or load balancer the platform runs behind."));
        return Ok(out);
    }

    let st = Status::of(state, &d.domain).await?;
    let live = d.status == DomainStatus::Active;
    let failure = st.issued.as_ref().filter(|c| c.status == "failed");
    let install = |label: &str| match base {
        Some(base) if live => view::action_button(&format!("{base}/ssl/install"), label, "small", None),
        _ => String::new(),
    };

    let mut rows_html = if let (true, Some(info)) = (st.works(), &st.serving) {
        let ends = info.not_after.format("%-d %B %Y");
        if st.uploaded_is_serving() {
            view::row("lock", "green", "Your own certificate is installed",
                &format!("Issued by {}, valid until {ends}. If it is not replaced by then, a free \
                          certificate takes over so the site keeps working.", esc(&info.issuer)),
                &match base {
                    Some(base) if may_upload => view::action_button(&format!("{base}/ssl/remove"), "Remove", "text danger small",
                        Some("Remove this certificate?|The site goes back to the free certificate.")),
                    _ => String::new(),
                })
        } else {
            view::row("lock", "green", "HTTPS is working",
                &format!("Free certificate from {}, valid until {ends}. It renews by itself.", esc(&info.issuer)), "")
        }
    } else if !live {
        view::row("clock", "amber", "Waiting for the domain",
            "A free certificate is installed by itself as soon as this domain points here.", "")
    } else if let Some(c) = failure {
        view::row("warn", "red", "There is no certificate, so HTTPS does not work",
            &format!("{} It is tried again {}.",
                esc(&sentence(c.last_error.as_deref().unwrap_or("The last try did not succeed"))),
                esc(&view::when(c.next_try_at.as_deref()))),
            &install("Install SSL"))
    } else {
        view::row("clock", "amber", "Installing the certificate",
            "This usually takes less than a minute. The page refreshes by itself.", &install("Install SSL now"))
    };

    // Working, but the renewal behind it is failing: say so while there is
    // still time to do something about it.
    if let (true, Some(c), false) = (st.works(), failure, st.uploaded_is_serving()) {
        rows_html.push_str(&view::row("warn", "amber", "The renewal has not worked yet",
            &format!("{} It is tried again {}.",
                esc(&sentence(c.last_error.as_deref().unwrap_or(""))),
                esc(&view::when(c.next_try_at.as_deref()))),
            &install("Renew now")));
    }
    if st.waiting() && live {
        out.push_str(r#"<meta http-equiv="refresh" content="6">"#);
    }
    if state.config.ssl.staging && base.is_some_and(|b| b.starts_with("/owner")) {
        out.push_str(&view::banner(BannerKind::Warn,
            "<code>ssl.staging</code> is on: free certificates come from Let's Encrypt's test service, \
             and browsers will not trust them."));
    }
    out.push_str(&view::rows(&rows_html));

    if let (Some(base), true) = (base, may_upload) {
        out.push_str(&upload_form(&format!("{base}/ssl/upload"), "", st.uploaded.is_some()));
    }
    Ok(out)
}

fn sentence(text: &str) -> String {
    let text = text.trim();
    if text.is_empty() || text.ends_with(['.', '!', '?']) { text.to_string() } else { format!("{text}.") }
}

fn upload_form(action: &str, first: &str, replacing: bool) -> String {
    let area = |name: &str, label: &str, hint: &str, placeholder: &str| {
        format!(
            r#"<label class="field"><span>{label}</span>
<textarea name="{name}" rows="4" class="mono" spellcheck="false" autocapitalize="none" autocomplete="off" placeholder="{placeholder}"></textarea></label>
<div class="ssl-file"><input type="file" name="{name}" accept=".pem,.crt,.cer,.key,.ca-bundle,.txt" aria-label="{label}, as a file"><p class="hint">{hint}</p></div>"#
        )
    };
    format!(
        r#"<details class="card padded ssl-upload"><summary><span class="body"><b>{title}</b>
<span class="hint">For a certificate you bought, such as an organisation or extended validation one. Free certificates need nothing from you.</span></span>{open}</summary>
<form method="post" action="{action}" enctype="multipart/form-data">
{first}{cert}{chain}{key}
<button class="btn" type="submit">{button}</button>
<p class="hint">The certificate is checked before it is used, and the private key is stored encrypted.</p>
</form></details>"#,
        title = if replacing { "Replace your certificate" } else { "Add your own certificate" },
        button = if replacing { "Check and replace" } else { "Check and install" },
        action = attr(action),
        open = view::svg("add"),
        cert = area("cert", "Certificate", "Paste the text above, or choose the .crt or .pem file.", "-----BEGIN CERTIFICATE-----"),
        chain = area("chain", "Chain", "The CA bundle or intermediate certificate. Leave empty if it is already in the certificate file.", "-----BEGIN CERTIFICATE-----"),
        key = area("key", "Private key", "The key made together with the certificate request.", "-----BEGIN PRIVATE KEY-----"),
    )
}

// ---------------------------------------------------------------------------
// What the buttons do
// ---------------------------------------------------------------------------

/// Order a certificate for this address now.
async fn install(state: &AppState, d: &Domain, actor: &str) -> Result<Flash> {
    if !state.config.ssl.enabled {
        return Err(ProError::BadRequest("Certificates are not managed by this platform.".into()));
    }
    if d.status != DomainStatus::Active {
        return Err(ProError::BadRequest(
            "This domain does not point here yet, so no certificate can be installed. Finish the \
             DNS steps first."
                .into(),
        ));
    }
    // Each failure counts against a limit the authority keeps per name.
    state.throttle.take(&[(
        format!("ssl:{}", d.domain),
        crate::throttle::Rule { max: 4, window: Duration::from_secs(3600) },
    )])?;
    rows::retry_now(&state.db, &d.domain).await?;
    state.tell(crate::state::News::Certs);
    record(state, d, actor, "domain.ssl_requested", serde_json::json!({})).await;
    Ok(Flash::ok("Installing the certificate. This usually takes less than a minute."))
}

/// The fields of an upload form, each pasted, chosen as a file, or both.
async fn read_upload(mut form: Multipart) -> Result<HashMap<String, String>> {
    let mut parts: HashMap<String, String> = HashMap::new();
    while let Some(field) = form.next_field().await.map_err(|_| too_big())? {
        let name = field.name().unwrap_or("").to_string();
        if !matches!(name.as_str(), "cert" | "chain" | "key" | "name") {
            continue;
        }
        let bytes = field.bytes().await.map_err(|_| too_big())?;
        if bytes.len() > 64 * 1024 {
            return Err(too_big());
        }
        let text = parts.entry(name).or_default();
        text.push_str(&String::from_utf8_lossy(&bytes));
        text.push('\n');
    }
    Ok(parts)
}

/// Check what was sent for `host` and start using it.
async fn install_upload(state: &AppState, host: &str, parts: &HashMap<String, String>) -> Result<(serde_json::Value, Flash)> {
    let part = |name: &str| parts.get(name).map(String::as_str).unwrap_or("");
    let up = pro_certs::pem::check_upload(host, part("cert"), part("chain"), part("key"), Utc::now())?;
    keep(state, host, UPLOADED, &up.pem).await?;
    let meta = serde_json::json!({
        "issuer": up.info.issuer,
        "names": up.info.names,
        "until": up.info.not_after.to_rfc3339(),
    });
    let until = up.info.not_after.format("%-d %B %Y");
    let flash = if up.trusted {
        Flash::ok(format!("Your certificate from {} is installed, valid until {until}.", up.info.issuer))
    } else {
        Flash::warn(format!(
            "Your certificate from {} is installed, valid until {until}. Browsers do not know this \
             issuer, so visitors may see a warning.",
            up.info.issuer
        ))
    };
    Ok((meta, flash))
}

async fn upload(state: &AppState, d: &Domain, actor: &str, form: Multipart) -> Result<Flash> {
    let (meta, flash) = install_upload(state, &d.domain, &read_upload(form).await?).await?;
    record(state, d, actor, "domain.ssl_uploaded", meta).await;
    Ok(flash)
}

fn too_big() -> ProError {
    ProError::BadRequest("Those files are too big to be a certificate. Send only the certificate, its chain and its key.".into())
}

async fn remove(state: &AppState, d: &Domain, actor: &str) -> Result<Flash> {
    rows::remove(&state.db, &d.domain, UPLOADED).await?;
    state.certs.remove(&d.domain, Source::Uploaded);
    state.tell(crate::state::News::Certs);
    record(state, d, actor, "domain.ssl_removed", serde_json::json!({})).await;
    Ok(Flash::ok("Your certificate was removed. The free one is used again."))
}

async fn record(state: &AppState, d: &Domain, actor: &str, action: &str, mut meta: serde_json::Value) {
    meta["domain_id"] = d.id.clone().into();
    meta["domain"] = d.domain.clone().into();
    pro_db::audit::record(&state.db, actor, action, Some(&d.tenant_id), None, meta).await;
}

// ---- the subscriber's dashboard ----

async fn own_domain(state: &AppState, headers: &HeaderMap, id: &str) -> Result<(Domain, String)> {
    auth::require_same_origin(headers, &state.config.host())?;
    let account = auth::account(state, headers, pro_core::Need::Work).await?;
    let domain = pro_db::domains::get(&state.db, id).await?;
    // The same answer for somebody else's domain as for none.
    auth::owned_tenant(state, &account, &domain.tenant_id).await?;
    Ok((domain, account.actor()))
}

pub async fn customer_install(State(state): State<AppState>, headers: HeaderMap, Path(id): Path<String>) -> Response {
    let back = format!("/dashboard/domains/{id}");
    let chrome = state.chrome(&headers);
    reply::or_redirect(&back, &chrome, async {
        let (d, actor) = own_domain(&state, &headers, &id).await?;
        Ok(redirect_with(&back, install(&state, &d, &actor).await?))
    }.await)
}

pub async fn customer_upload(State(state): State<AppState>, headers: HeaderMap, Path(id): Path<String>, form: Multipart) -> Response {
    let back = format!("/dashboard/domains/{id}");
    let chrome = state.chrome(&headers);
    reply::or_redirect(&back, &chrome, async {
        let (d, actor) = own_domain(&state, &headers, &id).await?;
        if d.kind != DomainKind::Custom {
            return Err(ProError::BadRequest("The built-in address always uses the platform's certificate.".into()));
        }
        Ok(redirect_with(&back, upload(&state, &d, &actor, form).await?))
    }.await)
}

pub async fn customer_remove(State(state): State<AppState>, headers: HeaderMap, Path(id): Path<String>) -> Response {
    let back = format!("/dashboard/domains/{id}");
    let chrome = state.chrome(&headers);
    reply::or_redirect(&back, &chrome, async {
        let (d, actor) = own_domain(&state, &headers, &id).await?;
        Ok(redirect_with(&back, remove(&state, &d, &actor).await?))
    }.await)
}

// ---- the owner's dashboard ----

async fn any_domain(state: &AppState, headers: &HeaderMap, id: &str, role: StaffRole) -> Result<(Domain, String)> {
    auth::require_same_origin(headers, &state.config.host())?;
    let member = auth::staff_with(state, headers, role).await?;
    Ok((pro_db::domains::get(&state.db, id).await?, format!("staff:{}", member.id)))
}

pub async fn owner_install(State(state): State<AppState>, headers: HeaderMap, Path(id): Path<String>) -> Response {
    let back = format!("/owner/domains/{id}");
    let chrome = state.chrome(&headers);
    reply::or_redirect(&back, &chrome, async {
        let (d, actor) = any_domain(&state, &headers, &id, StaffRole::Support).await?;
        Ok(redirect_with(&back, install(&state, &d, &actor).await?))
    }.await)
}

pub async fn owner_upload(State(state): State<AppState>, headers: HeaderMap, Path(id): Path<String>, form: Multipart) -> Response {
    let back = format!("/owner/domains/{id}");
    let chrome = state.chrome(&headers);
    reply::or_redirect(&back, &chrome, async {
        let (d, actor) = any_domain(&state, &headers, &id, StaffRole::Admin).await?;
        Ok(redirect_with(&back, upload(&state, &d, &actor, form).await?))
    }.await)
}

pub async fn owner_remove(State(state): State<AppState>, headers: HeaderMap, Path(id): Path<String>) -> Response {
    let back = format!("/owner/domains/{id}");
    let chrome = state.chrome(&headers);
    reply::or_redirect(&back, &chrome, async {
        let (d, actor) = any_domain(&state, &headers, &id, StaffRole::Admin).await?;
        Ok(redirect_with(&back, remove(&state, &d, &actor).await?))
    }.await)
}

/// Addresses whose certificate runs out within days without a new one having
/// come, or that should have one and were refused it.
pub async fn in_trouble(state: &AppState) -> Result<Vec<String>> {
    if !state.config.ssl.enabled {
        return Ok(Vec::new());
    }
    let soon = Utc::now() + chrono::Duration::days(10);
    let held = rows::all(&state.db).await?;
    let mut names = wanted(state).await?;
    names.retain(|host| match state.certs.serving(host) {
        Some(info) => info.not_after < soon,
        // A new address waits a moment for its first one; that is no trouble.
        None => held.iter().any(|c| c.hostname == *host && c.status == "failed"),
    });
    Ok(names)
}

/// How many addresses have no working certificate. For the owner's overview.
pub async fn without(state: &AppState) -> Result<Vec<String>> {
    if !state.config.ssl.enabled {
        return Ok(Vec::new());
    }
    let now = Utc::now();
    let mut missing = wanted(state).await?;
    missing.retain(|host| !state.certs.serving(host).is_some_and(|i| i.not_after > now));
    Ok(missing)
}

/// `GET /owner/certificates`: every address and the certificate it uses.
pub async fn owner_list(State(state): State<AppState>, headers: HeaderMap, Query(query): Query<HashMap<String, String>>) -> Response {
    let chrome = state.chrome(&headers);
    reply::or_page_or_signin("/owner/signin", &chrome, async {
        let member = auth::staff(&state, &headers).await?;
        let mut body = view::page_head("Certificates", "Every address and the certificate it uses.",
            r#"<a class="btn outlined" href="/owner/settings/ssl">SSL settings</a><a class="btn text" href="/owner/domains">Domains</a>"#);
        if !state.config.ssl.enabled {
            body.push_str(&view::banner(BannerKind::Warn,
                "This platform does not manage certificates: <code>ssl.enabled</code> is off in pro.json."));
        }
        let held = rows::all(&state.db).await?;
        let mut names = wanted(&state).await?;
        names.splice(0..0, wildcards(&state).into_iter().map(|(star, _, _)| star));
        let platform = state.config.host();
        let now = Utc::now();
        let mut table = String::new();
        for name in &names {
            let own = |source: &str| held.iter().find(|c| c.hostname == *name && c.source == source);
            let info = match name.strip_prefix("*.") {
                // Nothing connects to the wildcard itself: ask for a name under it.
                Some(base) => state.certs.serving(&format!("any.{base}")).filter(|i| i.covers(&format!("any.{base}"))),
                None => state.certs.serving(name),
            };
            let works = info.as_ref().is_some_and(|i| i.not_after > now);
            let failed = own(ISSUED).filter(|c| c.status == "failed");
            let pill = match (works, failed.is_some()) {
                (true, false) => view::status_pill("Working", PillKind::Ok),
                (true, true) => view::status_pill("Renewal failing", PillKind::Warn),
                (false, true) => view::status_pill("None", PillKind::Bad),
                (false, false) => view::status_pill("Installing", PillKind::Warn),
            };
            let domain = pro_db::domains::find_by_host(&state.db, name).await?;
            let label = match &domain {
                Some(d) => format!(r#"<a class="lead mono" href="/owner/domains/{}">{}</a>"#, attr(&d.id), esc(name)),
                None => format!(r#"<span class="lead mono">{}</span><span class="sub">{}</span>"#, esc(name),
                    if name.starts_with("*.") { "All built-in site addresses" } else if *name == platform { "This platform" } else { "Passed to another server" }),
            };
            let kind = if own(UPLOADED).is_some_and(|c| c.is_valid()) { "Added by hand" } else { "Free" };
            table.push_str(&format!(
                r#"<tr><td>{label}</td><td>{pill}</td><td>{issuer}</td><td>{ends}</td><td class="muted wrap">{error}</td><td class="end">{action}</td></tr>"#,
                issuer = info.as_ref().map(|i| format!("{}<span class=\"sub\">{kind}</span>", esc(&i.issuer))).unwrap_or_else(|| "—".into()),
                ends = info.as_ref().map(|i| i.not_after.format("%-d %B %Y").to_string()).unwrap_or_else(|| "—".into()),
                error = esc(failed.and_then(|c| c.last_error.as_deref()).unwrap_or("")),
                action = if (!works || failed.is_some()) && member.can(StaffRole::Support) {
                    format!(r#"<form method="post" action="/owner/certificates/install"><input type="hidden" name="name" value="{}"><button class="btn small tonal" type="submit">Install SSL</button></form>"#, attr(name))
                } else if own(UPLOADED).is_some() && domain.is_none() && member.can(StaffRole::Admin) {
                    format!(r#"<form method="post" action="/owner/certificates/remove"><input type="hidden" name="name" value="{}"><button class="btn small text danger" type="submit">Remove</button></form>"#, attr(name))
                } else { String::new() },
            ));
        }
        body.push_str(&if names.is_empty() {
            view::empty("No public addresses yet", "Addresses appear here once the platform has a public hostname.", None)
        } else {
            view::table(&["Address", "HTTPS", "Issuer", "Valid until", "Last problem", "end:"], &table)
        });
        let hosts: String = names.iter().filter(|n| !n.starts_with("*."))
            .map(|n| format!(r#"<option value="{0}">{0}</option>"#, attr(n))).collect();
        if member.can(StaffRole::Admin) && state.config.ssl.enabled && !hosts.is_empty() {
            body.push_str(&upload_form("/owner/certificates/upload", &view::select("name", "Address", &hosts, None, false), false));
        }
        Ok(crate::console::shell(&state, chrome.theme, "Certificates", crate::console::Tab::Domains, &member,
            Flash::from_query(&query).as_ref(), &body))
    }.await)
}

#[derive(serde::Deserialize)]
pub struct NameForm {
    pub name: String,
}

pub async fn owner_install_name(State(state): State<AppState>, headers: HeaderMap, axum::Form(form): axum::Form<NameForm>) -> Response {
    let back = "/owner/certificates";
    let chrome = state.chrome(&headers);
    reply::or_redirect(back, &chrome, async {
        auth::require_same_origin(&headers, &state.config.host())?;
        let member = auth::staff_with(&state, &headers, StaffRole::Support).await?;
        known_name(&state, &form.name).await?;
        rows::retry_now(&state.db, &form.name).await?;
        state.tell(crate::state::News::Certs);
        pro_db::audit::record(&state.db, &format!("staff:{}", member.id), "certificate.requested", None, None,
            serde_json::json!({"name": form.name})).await;
        Ok(redirect_with(back, Flash::ok(format!("Installing a certificate for {}.", form.name))))
    }.await)
}

async fn known_name(state: &AppState, name: &str) -> Result<()> {
    if wanted(state).await?.iter().any(|n| n == name) || wildcards(state).iter().any(|(star, _, _)| star == name) {
        Ok(())
    } else {
        Err(ProError::NotFound("No such address.".into()))
    }
}

/// `POST /owner/certificates/upload`: a bought certificate for any address,
/// including the platform's own, which has no domain page.
pub async fn owner_upload_name(State(state): State<AppState>, headers: HeaderMap, form: Multipart) -> Response {
    let back = "/owner/certificates";
    let chrome = state.chrome(&headers);
    reply::or_redirect(back, &chrome, async {
        auth::require_same_origin(&headers, &state.config.host())?;
        let member = auth::staff_with(&state, &headers, StaffRole::Admin).await?;
        let parts = read_upload(form).await?;
        let name = parts.get("name").map(|n| n.trim().to_string()).unwrap_or_default();
        known_name(&state, &name).await?;
        let (mut meta, flash) = install_upload(&state, &name, &parts).await?;
        meta["name"] = name.into();
        pro_db::audit::record(&state.db, &format!("staff:{}", member.id), "certificate.uploaded", None, None, meta).await;
        Ok(redirect_with(back, flash))
    }.await)
}

/// `POST /owner/certificates/remove`: back to the free one.
pub async fn owner_remove_name(State(state): State<AppState>, headers: HeaderMap, axum::Form(form): axum::Form<NameForm>) -> Response {
    let back = "/owner/certificates";
    let chrome = state.chrome(&headers);
    reply::or_redirect(back, &chrome, async {
        auth::require_same_origin(&headers, &state.config.host())?;
        let member = auth::staff_with(&state, &headers, StaffRole::Admin).await?;
        rows::remove(&state.db, &form.name, UPLOADED).await?;
        state.certs.remove(&form.name, Source::Uploaded);
        state.tell(crate::state::News::Certs);
        pro_db::audit::record(&state.db, &format!("staff:{}", member.id), "certificate.removed", None, None,
            serde_json::json!({"name": form.name})).await;
        Ok(redirect_with(back, Flash::ok(format!("{} uses the free certificate again.", form.name))))
    }.await)
}

/// Where the certificate authority looks for proof on plain HTTP. Answered on
/// every hostname, since proving one is how it gets its certificate.
pub async fn challenge(State(state): State<AppState>, Path(token): Path<String>) -> Response {
    match state.certs.http_proof(&token) {
        Some(answer) => ([(axum::http::header::CONTENT_TYPE, "text/plain")], answer).into_response(),
        None => axum::http::StatusCode::NOT_FOUND.into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cert(hostname: &str, source: &str, from: i64, to: i64) -> Certificate {
        let now = Utc::now();
        let at = |d: i64| Some((now + chrono::Duration::days(d)).format("%Y-%m-%dT%H:%M:%SZ").to_string());
        Certificate {
            id: "c".into(),
            hostname: hostname.into(),
            source: source.into(),
            status: "active".into(),
            chain_pem: "x".into(),
            key_sealed: "x".into(),
            names: hostname.into(),
            issuer: "I".into(),
            not_before: at(from),
            not_after: at(to),
            attempts: 0,
            next_try_at: None,
            last_error: None,
            warned_at: None,
            updated_at: String::new(),
        }
    }

    fn failed(hostname: &str, attempts: i64, wait_hours: i64) -> Certificate {
        let mut c = cert(hostname, ISSUED, 0, 0);
        c.status = "failed".into();
        c.chain_pem.clear();
        c.attempts = attempts;
        c.next_try_at = Some((Utc::now() + chrono::Duration::hours(wait_hours)).format("%Y-%m-%dT%H:%M:%SZ").to_string());
        c
    }

    fn names(wanted: &[&str], held: &[Certificate], star: Option<&str>) -> Vec<String> {
        let wanted: Vec<String> = wanted.iter().map(|s| s.to_string()).collect();
        let stars: Vec<String> = star.iter().map(|s| s.to_string()).collect();
        due(&wanted, held, &stars, Utc::now()).into_iter().map(|d| d.name).collect()
    }

    #[test]
    fn a_new_address_is_ordered_and_a_running_one_is_not_touched() {
        let held = [cert("a.com", ISSUED, -10, 80)];
        assert_eq!(names(&["a.com", "b.com"], &held, None), ["b.com"]);
    }

    #[test]
    fn renewal_starts_in_the_last_third() {
        assert!(names(&["a.com"], &[cert("a.com", ISSUED, -59, 31)], None).is_empty());
        assert_eq!(names(&["a.com"], &[cert("a.com", ISSUED, -61, 29)], None), ["a.com"]);
        // Certificates are getting shorter; the same rule serves a 45-day one.
        assert!(names(&["a.com"], &[cert("a.com", ISSUED, -29, 16)], None).is_empty());
        assert_eq!(names(&["a.com"], &[cert("a.com", ISSUED, -31, 14)], None), ["a.com"]);
    }

    #[test]
    fn a_failure_waits_its_turn_and_then_tries_the_other_way() {
        assert!(names(&["a.com"], &[failed("a.com", 1, 1)], None).is_empty());
        let next = due(&["a.com".into()], &[failed("a.com", 1, -1)], &[], Utc::now());
        assert_eq!(next, [Due { name: "a.com".into(), attempts: 1 }]);
    }

    #[test]
    fn a_bought_certificate_is_left_alone_until_it_nears_its_end() {
        assert!(names(&["a.com"], &[cert("a.com", UPLOADED, -300, 60)], None).is_empty());
        assert_eq!(names(&["a.com"], &[cert("a.com", UPLOADED, -300, 3)], None), ["a.com"]);
    }

    #[test]
    fn built_in_addresses_share_the_wildcard() {
        let star = "*.sites.example.com";
        let sites = ["pro.example.com", "a.sites.example.com", "blog.com"];
        // First of all, the wildcard; the sites under it wait for it.
        assert_eq!(names(&sites, &[], Some(star)), [star, "pro.example.com", "blog.com"]);
        let good = cert(star, ISSUED, -1, 89);
        assert_eq!(names(&sites, &[good], Some(star)), ["pro.example.com", "blog.com"]);
        // It cannot be had: each site gets its own rather than none.
        assert_eq!(names(&sites, &[failed(star, 1, 5)], Some(star)), sites);
    }

    #[test]
    fn only_public_names_are_ordered() {
        for name in ["pro.vuuut.com", "*.sites.vuuut.com"] {
            assert!(is_public(name), "{name}");
        }
        for name in ["localhost", "pro.localhost", "127.0.0.1", "server.local"] {
            assert!(!is_public(name), "{name}");
        }
    }
}
