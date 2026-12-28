//! With or without `www`.
//!
//! `example.com` and `www.example.com` are two addresses to DNS, to a browser
//! and to a certificate, and one to everybody else. A site uses both: one is
//! its main address, and the edge sends the visitors of the other on to it
//! (`canonical_redirect`), as it does for every address that is not the main
//! one. This is where the two are kept together: the setting that chooses, the
//! other one being connected along with the first, and the pair counting as
//! one domain of the plan (`pro_db::domains::count_custom`).
use pro_core::{Domain, DomainKind, DomainStatus, ProError, Result, Tenant};
use pro_proxy::dns;

use crate::state::AppState;
use crate::view::{self, attr, esc};

/// An address and the same with `www` in front, as far as the site has them.
pub(crate) struct Pair<'a> {
    pub bare: String,
    pub www: String,
    of: Vec<&'a Domain>,
}

impl Pair<'_> {
    fn get(&self, name: &str) -> Option<&Domain> {
        self.of.iter().copied().find(|d| d.domain == name)
    }

    /// The one visitors end up at, or will when its DNS is right.
    fn main(&self) -> &str {
        let of = |test: fn(&Domain) -> bool| self.of.iter().find(|d| test(d));
        of(|d| d.takes_over)
            .or_else(|| of(|d| d.is_primary))
            .or_else(|| of(|d| d.status == DomainStatus::Active))
            .or(self.of.first())
            .map_or(self.bare.as_str(), |d| d.domain.as_str())
    }
}

/// The pairs among a site's addresses. A name like `blog.example.com` has none
/// until somebody connects `www.blog.example.com` as well.
pub(crate) fn pairs(domains: &[Domain]) -> Vec<Pair<'_>> {
    let mut out: Vec<Pair<'_>> = Vec::new();
    for d in domains.iter().filter(|d| d.kind == DomainKind::Custom) {
        let other = pro_db::domains::www_twin(&d.domain);
        if dns::www_pair(&d.domain).is_none() && !domains.iter().any(|o| o.domain == other) {
            continue;
        }
        let (bare, www) = if other.len() < d.domain.len() { (other, d.domain.clone()) } else { (d.domain.clone(), other) };
        match out.iter_mut().find(|p| p.bare == bare) {
            Some(pair) => pair.of.push(d),
            None => out.push(Pair { bare, www, of: vec![d] }),
        }
    }
    out
}

/// The same address with or without `www`, when this site has it.
pub(crate) async fn twin_of(state: &AppState, d: &Domain) -> Result<Option<Domain>> {
    if d.kind != DomainKind::Custom {
        return Ok(None);
    }
    let twin = pro_db::domains::find_by_host(&state.db, &pro_db::domains::www_twin(&d.domain)).await?;
    Ok(twin.filter(|t| t.tenant_id == d.tenant_id && t.kind == DomainKind::Custom))
}

/// Connect the other of the two as well. `None` for an address that has no
/// other, and when it is on the site already.
pub(crate) async fn add_twin(state: &AppState, tenant: &Tenant, d: &Domain, actor: &str) -> Result<Option<Domain>> {
    if dns::www_pair(&d.domain).is_none() || twin_of(state, d).await?.is_some() {
        return Ok(None);
    }
    crate::dashboard::connect_domain(state, tenant, &pro_db::domains::www_twin(&d.domain), actor).await.map(Some)
}

/// After somebody typed `d` and asked for both: the other one, and `d` as the
/// main address unless the site has another domain for that.
pub(crate) async fn add_both(state: &AppState, tenant: &Tenant, d: &Domain, actor: &str) -> Result<Option<Domain>> {
    let twin = add_twin(state, tenant, d, actor).await?;
    let main = pro_db::domains::primary_for_tenant(&state.db, &tenant.id).await?;
    if twin.is_some() && main.is_none_or(|m| m.kind == DomainKind::Subdomain) {
        pro_db::domains::let_take_over(&state.db, &tenant.id, &d.id).await?;
    }
    Ok(twin)
}

/// What came of a choice.
pub(crate) struct Chosen {
    pub main: Domain,
    pub other: Domain,
    /// The one of the two that was not on the site before.
    pub added: Option<Domain>,
}

impl Chosen {
    pub fn says(&self) -> String {
        let (main, other) = (&self.main.domain, &self.other.domain);
        match (self.main.status == DomainStatus::Active, self.other.status == DomainStatus::Active) {
            (true, true) => format!("{main} is the main address. Visitors of {other} are sent there."),
            (true, false) => format!("{main} is the main address. {other} leads there as soon as its DNS records are set."),
            (false, _) => format!("{main} becomes the main address as soon as its DNS records are set."),
        }
    }
}

/// Make the one with (or without) `www` the main address, and have the other
/// lead to it. An address that is not connected yet takes over when it is.
pub(crate) async fn choose(state: &AppState, tenant: &Tenant, domain_id: &str, www: bool, actor: &str) -> Result<Chosen> {
    let d = crate::domains::of_tenant(state, tenant, domain_id).await?;
    if d.kind != DomainKind::Custom {
        return Err(ProError::BadRequest("The built-in address has no www.".into()));
    }
    let added = add_twin(state, tenant, &d, actor).await?;
    let twin = match &added {
        Some(t) => t.clone(),
        None => twin_of(state, &d).await?.ok_or_else(|| ProError::BadRequest(format!("{} cannot be used with www in front.", d.domain)))?,
    };
    let d_is_www = d.domain.len() > twin.domain.len();
    let (main, other) = if d_is_www == www { (d, twin) } else { (twin, d) };
    if main.status != DomainStatus::Active {
        pro_db::domains::let_take_over(&state.db, &tenant.id, &main.id).await?;
    } else if !main.is_primary {
        crate::domains::make_primary(state, tenant, &main.id, actor).await?;
    } else {
        // Chosen again: whatever was to take over does not.
        pro_db::domains::set_primary(&state.db, &tenant.id, &main.id).await?;
    }
    Ok(Chosen { main, other, added })
}

/// The setting, for each pair of the site. `action` gives where a domain's
/// form posts and `page` its own page; without `can` it only tells.
pub(crate) fn section(
    domains: &[Domain],
    only: Option<&Domain>,
    can: bool,
    action: impl Fn(&Domain) -> String,
    page: impl Fn(&Domain) -> String,
) -> String {
    let mut out = String::new();
    for pair in pairs(domains).iter().filter(|p| only.is_none_or(|d| p.get(&d.domain).is_some())) {
        let main = pair.main();
        let Some(form_of) = only.or(pair.of.first().copied()) else { continue };
        let choice = |value: &str, name: &str, other: &str| {
            format!(
                r#"<label class="choice"><input type="radio" name="use" value="{value}"{on}{off}><span><b class="mono">{name}</b><span>{other} leads here.</span></span></label>"#,
                on = view::flag("checked", name == main),
                off = view::flag("disabled", !can),
                name = esc(name),
                other = esc(other),
            )
        };
        let mut notes = String::new();
        for name in [&pair.bare, &pair.www] {
            match pair.get(name) {
                None => notes.push_str(&format!(
                    r#"<p class="hint"><strong>{name}</strong> is not connected, so visitors who type it do not find the site. Saving connects it too. The two count as one domain of the plan.</p>"#,
                    name = esc(name),
                )),
                Some(d) if d.status != DomainStatus::Active => notes.push_str(&format!(
                    r#"<p class="hint"><strong>{name}</strong> is waiting for its DNS records.{see}{then}</p>"#,
                    name = esc(name),
                    // A domain's own page has the records of both above this.
                    see = if only.is_some() { String::new() } else { format!(r#" <a href="{}">See what to set</a>."#, attr(&page(d))) },
                    then = if d.takes_over { " It becomes the main address when they are found." } else { "" },
                )),
                _ => {}
            }
        }
        if let Some(elsewhere) = domains.iter().find(|d| d.is_primary && d.kind == DomainKind::Custom && pair.get(&d.domain).is_none()) {
            notes.push_str(&format!(
                r#"<p class="hint">The main address of this site is <strong>{}</strong>, and both lead there now. Saving makes the one you choose the main address instead.</p>"#,
                esc(&elsewhere.domain)
            ));
        }
        let button = if can { r#"<button class="btn" type="submit">Save</button>"# } else { "" };
        out.push_str(&format!(
            r#"{title}<div class="card padded" id="www"><form method="post" action="{action}"><div class="choices">{a}{b}</div>{notes}<div style="margin-top:14px">{button}</div></form></div>"#,
            title = view::section("With or without www"),
            action = attr(&action(form_of)),
            a = choice("bare", &pair.bare, &pair.www),
            b = choice("www", &pair.www, &pair.bare),
        ));
    }
    out
}

/// The tick beside “Add domain”.
pub(crate) fn tick() -> &'static str {
    r#"<label class="hint keep"><input type="checkbox" name="www" value="1" checked> <span>Connect it with and without <code>www</code>. Visitors of the other one are sent to the address you type.</span></label>"#
}

/// Where this address sends its visitors, under its name in a list.
pub(crate) fn leads_to(d: &Domain, domains: &[Domain]) -> String {
    let main = domains.iter().find(|m| m.is_primary && m.status == DomainStatus::Active && m.id != d.id && m.tenant_id == d.tenant_id);
    match main {
        Some(m) if d.status == DomainStatus::Active => format!(r#"<span class="sub">Leads to {}</span>"#, esc(&m.domain)),
        _ => String::new(),
    }
}
