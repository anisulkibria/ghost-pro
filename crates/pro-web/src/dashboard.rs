//! The customer's panel: `/dashboard`.
//!
//! What a subscriber does here: install a Vuuut site, attach their own domain,
//! see what their plan allows, and manage their subscription. The operator
//! console is a separate surface at `/owner/dashboard` with a separate login — see
//! [`crate::console`].
//!
//! Drawn with the Material 3 shell in [`crate::view`]: a nav rail down the
//! left, a sticky app bar per page, stat tiles for the figures, and settings
//! rows for anything with a control beside it.
use axum::extract::{Form, Path, Query, State};
use axum::http::HeaderMap;
use axum::response::Response;
use pro_core::{DomainKind, Need, ProError, Result, Tenant, TenantStatus};
use serde::Deserialize;
use std::collections::HashMap;

use crate::auth::{self, Acting};
use crate::reply::{self, redirect_with};
use crate::here::{Fields, Here, Side};
use crate::owner_site::Part;
use crate::state::AppState;
use crate::view::{self, attr, esc, BannerKind, Flash, NavItem, Page, PillKind, Theme, Who};

/// Which rail entry is lit.
#[derive(PartialEq, Clone, Copy)]
pub(crate) enum Tab {
    /// Behind the logo.
    Home,
    Sites,
    Domains,
    Usage,
    Billing,
    Team,
    Support,
    Account,
    Search,
}

/// The dashboard's navigation: what this person can do in this account. The
/// logo leads to the dashboard and the name at the foot to one's own account.
fn nav(active: Tab, who: &Acting) -> Vec<NavItem> {
    let mut items = vec![
        NavItem::new("Sites", "/dashboard/sites", "sites", "blue", active == Tab::Sites),
        NavItem::new("Domains", "/dashboard/domains", "globe", "amber", active == Tab::Domains),
        NavItem::new("Usage", "/dashboard/usage", "chart", "teal", active == Tab::Usage),
    ];
    if who.may(Need::Money) {
        items.push(NavItem::new("Billing", "/dashboard/billing", "billing", "green", active == Tab::Billing));
    }
    if who.may(Need::Own) {
        items.push(NavItem::new("Team", "/dashboard/team", "people", "pink", active == Tab::Team));
    }
    items.push(NavItem::new("Support", "/dashboard/support", "help", "teal", active == Tab::Support).waiting(who.answers));
    if who.others {
        items.push(NavItem::new("Switch account", "/dashboard/accounts", "swap", "slate", false));
    }
    items
}

pub(crate) fn shell(
    state: &AppState,
    theme: Theme,
    title: &str,
    tab: Tab,
    account: &Acting,
    flash: Option<&Flash>,
    body: &str,
) -> Response {
    let platform = state.platform_name();
    let nav = nav(tab, account);
    let who = Who {
        name: account.me.name.clone(),
        detail: account.me.email.clone(),
        href: Some("/dashboard/account".into()),
        signout: "/dashboard/signout".into(),
    };
    let allowed = match tab {
        Tab::Sites | Tab::Domains | Tab::Usage => account.may(Need::Work),
        _ => true,
    };
    let frozen = (!allowed).then(|| view::freeze(body));
    reply::html(view::page(Page {
        title,
        platform: &platform,
        // Whose account this is, when it is not one's own.
        tag: (!account.is_own()).then_some(account.name.as_str()),
        brand_href: "/dashboard",
        search: Some("/dashboard/search"),
        nav: &nav,
        who: Some(&who),
        flash,
        theme,
        body: frozen.as_deref().unwrap_or(body),
    }))
}

// ---------------------------------------------------------------------------
// Sites
// ---------------------------------------------------------------------------

pub async fn sites(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let chrome = state.chrome(&headers);
    reply::or_page_or_signin(
        "/dashboard/signin",
        &chrome,
        sites_inner(&state, chrome.theme, &headers, &query).await,
    )
}

async fn sites_inner(
    state: &AppState,
    theme: Theme,
    headers: &HeaderMap,
    query: &HashMap<String, String>,
) -> Result<Response> {
    let account = auth::account(state, headers, pro_core::Need::Look).await?;
    let tenants = account.sites(state).await?;
    let live = state.live();

    // A customer who has not confirmed their address cannot provision yet,
    // and saying so plainly is better than a Create button that refuses.
    let unverified = live.require_email_verification() && !account.is_verified();
    let mut notice = if unverified && account.is_own() {
        crate::public::verify_notice(&account.email, state.mailer().is_live())
    } else {
        String::new()
    };
    notice.push_str(&crate::notices::for_customer(state, &account).await?);
    let can_make = account.may(Need::Own);

    let body = if tenants.is_empty() {
        format!(
            "{head}{notice}{empty}",
            head = view::page_head(
                &if account.is_own() { "Your sites".to_string() } else { format!("The sites of {}", account.name) },
                "",
                ""
            ),
            notice = notice,
            empty = first_site(state, &account),
        )
    } else {
        let mut rows = String::new();
        for tenant in &tenants {
            let host = crate::own::host_of(state, tenant)
                .await
                .unwrap_or_else(|_| state.config.tenant_host(&tenant.slug));
            let running = state.supervisor.is_running(&tenant.id);
            let plan_name = live
                .config()
                .plan(&tenant.plan_slug)
                .map(|p| p.name.clone())
                .unwrap_or_else(|| tenant.plan_slug.clone());
            let address = state.config.public_authority(&host);

            rows.push_str(&format!(
                r#"<tr>
<td><a class="lead" href="/dashboard/sites/{id}">{name}</a>
<span class="sub mono">{address}</span></td>
<td>{status} {sleeping}</td>
<td>{plan}</td>
<td class="muted">{seen}</td>
<td class="end">{open}</td>
</tr>"#,
                id = view::attr(&tenant.id),
                name = esc(&tenant.name),
                address = esc(&address),
                open = if account.role_at(&tenant.id).is_some_and(|r| r.may(Need::Work)) {
                    format!(r#"<a class="btn tonal small" href="/dashboard/sites/{}/open" rel="noopener" target="_blank">{} Admin</a>"#, attr(&tenant.id), view::svg("open"))
                } else { String::new() },
                status = view::tenant_pill(tenant.status),
                sleeping = if tenant.status != TenantStatus::Active {
                    String::new()
                } else if running {
                    view::status_pill("Running", PillKind::Ok)
                } else {
                    view::status_pill("Sleeping", PillKind::Idle)
                },
                plan = esc(&plan_name),
                seen = esc(&view::when(tenant.last_request_at.as_deref())),
            ));
        }

        format!(
            r#"{head}{notice}{table}
<p class="footnote">Sites with no recent traffic are paused to save resources, and wake
automatically on the next visit — usually within a second.</p>"#,
            head = view::page_head(
                &if account.is_own() { "Your sites".to_string() } else { format!("The sites of {}", account.name) },
                &format!("{} site{}", tenants.len(), if tenants.len() == 1 { "" } else { "s" }),
                &if can_make { format!(
                    r#"<a class="btn" href="/dashboard/new">{} New site</a>"#,
                    view::svg("add")
                ) } else { String::new() },
            ),
            notice = notice,
            table = view::table(
                &["Site", "Status", "Plan", "Last visit", "end:"],
                &rows
            ),
        )
    };

    Ok(shell(
        state,
        theme,
        "Sites",
        Tab::Sites,
        &account,
        Flash::from_query(query).as_ref(),
        &body,
    ))
}

/// Instead of a list, when there is nothing to list.
pub(crate) fn first_site(state: &AppState, who: &Acting) -> String {
    let may = who.may(Need::Own) && (who.is_verified() || !state.live().require_email_verification());
    view::empty(
        "Install your first site",
        if who.is_own() && who.others {
            "You have no sites of your own yet. Those you were invited to are under “Switch account”."
        } else {
            "A Vuuut site on an address of its own, ready to write in, in a few seconds."
        },
        may.then_some(("Create a site", "/dashboard/new")),
    )
}

// ---------------------------------------------------------------------------
// Creating a site
// ---------------------------------------------------------------------------

pub async fn new_site_form(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let chrome = state.chrome(&headers);
    reply::or_page_or_signin(
        "/dashboard/signin",
        &chrome,
        new_site_form_inner(&state, chrome.theme, &headers, &query).await,
    )
}

async fn new_site_form_inner(
    state: &AppState,
    theme: Theme,
    headers: &HeaderMap,
    query: &HashMap<String, String>,
) -> Result<Response> {
    let account = auth::account(state, headers, pro_core::Need::Own).await?;
    let live = state.live();

    // Looking around needs no confirmed address. Making the site does.
    if let Some((title, body)) = crate::first_run::step(state, &account, query).await? {
        return Ok(shell(state, theme, title, Tab::Sites, &account, Flash::from_query(query).as_ref(), &body));
    }
    let unverified = live.require_email_verification() && !account.is_verified();

    let mut plans = live.purchasable_plans();
    let picked = crate::first_run::picked(state, query).await.filter(|_| query.get("start").is_some_and(|s| s == "theme"));
    if let Some((design, _)) = &picked {
        let has = pro_db::theme_rights::for_account(&state.db, &account.account.id).await?;
        plans.retain(|p| crate::first_run::may_start_with(design, p, &has));
    }
    if plans.is_empty() {
        return Err(ProError::Config("no plans are available".into()));
    }
    let chosen = query
        .get("plan")
        .and_then(|slug| plans.iter().find(|p| p.slug == *slug).cloned())
        .or_else(|| plans.first().cloned())
        .ok_or_else(|| ProError::Config("no plan to select".into()))?;

    let coupons = crate::selling::has_coupons(state).await?;
    let further = if picked.is_some() { Vec::new() } else { crate::selling::further_site(state, &account).await? };
    let mut plan_options: String = plans
        .iter()
        .map(|p| {
            format!(
                r#"<option value="{}"{}>{}, {} / {}</option>"#,
                view::attr(&p.slug),
                view::flag("selected", p.slug == chosen.slug),
                esc(&p.name),
                esc(&p.price_display()),
                esc(&p.interval),
            )
        })
        .collect();

    // First in the list: it is the cheaper way to the same thing.
    plan_options.insert_str(0, &further.iter().map(|(e, p)| format!(r#"<option value="{}{}">{} (your {} plan), {}</option>"#, pro_core::extras::PREFIX, view::attr(&e.slug), esc(&e.name), esc(&p.name), esc(&e.price_text()))).collect::<String>());

    let start = crate::building::start_part(state, &account, query).await?;
    let suggested = pro_core::ids::slugify(&account.name);
    let zone = esc(state.config.subdomain_base.trim_matches('.'));

    // On a platform that takes payment first, say so on the form rather than
    // at the end of it: the next screen is the provider's, not the site's, and
    // a customer who has typed a password expects to know that before the
    // button moves them somewhere they have to put a card in.
    let payment_first = live.require_payment_up_front() && live.billing_provider() != "none";
    let (lede, action, note) = if payment_first {
        (
            "Payment first, then your site opens.",
            "Continue to payment",
            format!(
                r#"<p class="hint" style="margin:0 0 16px">Your address is reserved as soon as you
continue. The site stays closed to the public until the payment for
<b>{price} / {interval}</b> is confirmed, which is usually immediate.</p>"#,
                price = esc(&chosen.price_display()),
                interval = esc(&chosen.interval),
            ),
        )
    } else {
        ("This takes a few seconds.", "Create site", String::new())
    };

    let head = view::page_head(if picked.is_some() { "Name your site" } else { "New site" }, lede, "");
    let choices = crate::first_run::chosen(state, query, &start.key).await?;
    if unverified {
        let body = format!("{head}{choices}{}", crate::public::verify_notice(&account.email, state.mailer().is_live()));
        return Ok(shell(state, theme, "New site", Tab::Sites, &account, Flash::from_query(query).as_ref(), &format!(r#"{body}<p class="hint">What you chose is in this page's address. Reload it once you have confirmed.</p>"#)));
    }
    let body = if start.upload_first {
        format!("{head}{choices}{}{}", view::section("Your file"), crate::building::upload_form("/dashboard/upload"))
    } else {
        let people = if start.whole {
            r#"<p class="hint" style="margin:0 0 16px">Everybody who could sign in to the site can sign in to the new one, with the same password.</p>"#.to_string()
        } else {
            format!(
                r#"<details class="login"><summary>{}<span><b>Your site's login</b><span>You open the admin from here with one click. Change this only if somebody else runs the site, or to sign in at the site itself.</span></span></summary><div>{}{}{}</div></details>"#,
                view::svg("chevron"),
                view::field("owner_name", "Your name", "text", &account.name, None, true),
                view::field("owner_email", "Email", "email", &account.email, Some("You will sign in to your site's admin with this."), true),
                view::field_full("owner_password", "Site password", "password", "", Some("At least 10 characters. Empty is fine: you can set one later in the admin."), r#" minlength="10" autocomplete="new-password""#),
            )
        };
        let its = if start.fields.is_empty() { String::new() } else {
            format!(r#"<div class="card padded" style="margin-bottom:16px">{}</div>"#, start.fields)
        };
        format!(
            r#"{head}{choices}
<form method="post" action="/dashboard/new" id="new-site"><input type="hidden" name="start" value="{key}">{its}<div class="card padded">{title}
{slug}
<p class="hint" style="margin-top:-10px;margin-bottom:16px">Your address will be
<code>{suggested_host}</code>. Lowercase letters, numbers and hyphens; you can add your own
domain afterwards.</p>
{plan}{coupon}
{people}
{note}
<button class="btn block" type="submit">{rocket} {action}</button></div></form>"#,
            key = attr(&start.key),
            title = view::field("title", "Site title", "text", "", None, true),
            slug = view::field_full(
                "slug",
                &format!("Address (.{zone})"),
                "text",
                &suggested,
                None,
                r#" required pattern="[a-z0-9\-]+" maxlength="63" autocapitalize="none" spellcheck="false""#,
            ),
            suggested_host = esc(&format!("{suggested}.{zone}")),
            plan = view::select("plan", "Plan", &plan_options, None, false),
            coupon = if payment_first && coupons { crate::selling::coupon_field(query.get("coupon").map(String::as_str).unwrap_or("")) } else { String::new() },
            rocket = view::svg("rocket"),
        )
    };

    Ok(shell(
        state,
        theme,
        "New site",
        Tab::Sites,
        &account,
        Flash::from_query(query).as_ref(),
        &body,
    ))
}

pub async fn create_site(State(state): State<AppState>, headers: HeaderMap, body: String) -> Response {
    let form = Fields::parse(&body);
    // Back to the same form, with what the site starts with still chosen.
    let mut back = "/dashboard/new".to_string();
    for (n, key) in ["start", "upload", "backup", "for", "theme", "plan"].into_iter().chain(crate::building::BRING_FIELDS).filter(|k| !form.get(k).is_empty()).enumerate() {
        back.push_str(&format!("{}{key}={}", if n == 0 { '?' } else { '&' }, view::urlencode(&form.get(key))));
    }
    let chrome = state.chrome(&headers);
    reply::or_redirect(&back, &chrome, create_site_inner(&state, &headers, form).await)
}

async fn create_site_inner(
    state: &AppState,
    headers: &HeaderMap,
    form: Fields,
) -> Result<Response> {
    auth::require_same_origin(headers, &state.config.host())?;
    let account = auth::account(state, headers, pro_core::Need::Own).await?;
    let coupon = form.get("coupon");
    let made = make_site(state, &account, &form, &account.actor()).await?;
    if let Some(provider) = &made.pay {
        return to_checkout(state, provider.as_ref(), &account, &made.plan, &made.tenant, "site creation", &coupon).await;
    }
    let page = format!("/dashboard/sites/{}", made.tenant.id);
    Ok(if made.in_steps { reply::redirect(&page) } else { redirect_with(&page, Flash::ok("Your site is ready.")) })
}

/// A site somebody just asked for.
pub(crate) struct Made {
    pub tenant: Tenant,
    plan: pro_core::Plan,
    /// It is being built, and has a page that says how far it is.
    in_steps: bool,
    /// Who takes the payment it waits for.
    pub pay: Option<Box<dyn pro_billing::Provider>>,
}

/// Make a site for an account, from the form or the API.
pub(crate) async fn make_site(state: &AppState, account: &Acting, form: &Fields, actor: &str) -> Result<Made> {
    let live = state.live();

    if live.require_email_verification() && !account.is_verified() {
        return Err(ProError::Forbidden(
            "Please confirm your email address before creating a site.".into(),
        ));
    }

    // A plan, or one more site at its own price.
    let asked = form.get("plan");
    let (plan, sold_as) = match asked.strip_prefix(pro_core::extras::PREFIX) {
        Some(extra) => crate::selling::further_site(state, account).await?.into_iter().find(|(e, _)| e.slug == extra).map(|(e, p)| (p, Some(e))),
        None => live.plans().into_iter().find(|p| p.slug == asked).map(|p| (p, None)),
    }
    .ok_or_else(|| ProError::BadRequest("Choose a plan.".into()))?;

    let title = form.get("title");
    let title = title.as_str();
    if title.is_empty() {
        return Err(ProError::BadRequest("Give your site a title.".into()));
    }

    let slug = form.get("slug").to_lowercase();
    state.config.slug_available(&slug)?;
    // Checked before building anything, though the unique index is the real
    // authority — two signups can always race between here and the insert.
    if pro_db::tenants::find_by_slug(&state.db, &slug).await?.is_some() {
        return Err(ProError::Conflict(format!(
            "“{slug}” is taken. Please choose another address."
        )));
    }

    // Whether this site has to be paid for before it opens to the public.
    //
    // A platform on `provider = "none"` does not charge at all, so the setting
    // cannot mean anything there — asking for a payment nobody can make would
    // just stop sites being created. The provider is resolved *before* anything
    // is built, so a platform that demands payment it cannot actually take
    // fails here rather than leaving a site nobody can pay for.
    let payment_first = live.require_payment_up_front() && live.billing_provider() != "none";
    let provider = if payment_first {
        let provider = pro_billing::require(&live)?;
        if sold_as.is_none() && !plan.is_purchasable(provider.name()) {
            return Err(ProError::BadRequest("That plan is not available for checkout.".into()));
        }
        Some(provider)
    } else {
        None
    };

    let period_start = pro_core::now_iso();
    // An empty site is there in a second or two, so it is made right here.
    // Anything else is a job with steps to look at.
    // Nobody has to think of one: the admin opens from here with one click.
    let password = match form.raw("owner_password") {
        p if p.is_empty() => pro_core::ids::secret_token(),
        p => p,
    };
    let starts_with = crate::building::wanted(state, account, form, &plan).await?;
    let in_steps = starts_with.is_some();
    let tenant = match starts_with {
        Some((content, theme, key)) => {
            crate::building::start(state, crate::building::New {
                account,
                plan: &plan,
                slug: &slug,
                title,
                content,
                theme,
                key,
                owner_name: form.get("owner_name"),
                owner_email: form.get("owner_email"),
                password: password.clone(),
                pay_first: payment_first,
                purpose: form.get("for"),
            })
            .await?
        }
        None => {
            let new = crate::agent::NewSite {
                account: account.id.clone(),
                slug: slug.clone(),
                title: title.into(),
                plan: plan.clone(),
                owner_name: form.get("owner_name"),
                owner_email: form.get("owner_email"),
                owner_password: password,
                period_start: period_start.clone(),
            };
            let id = crate::agent::ask(state, crate::agent::Ask::CreateSite(Box::new(new))).await?;
            pro_db::tenants::get(&state.db, id.as_str().unwrap_or("")).await?
        }
    };

    // A paid design that came with the plan is this site's choice from it.
    if !tenant.theme.is_empty() && form.get("start") == "theme" && plan.paid_themes > 0 {
        let has = pro_db::theme_rights::for_account(&state.db, &account.account.id).await?;
        let paid = crate::own::themes(state).await.iter().any(|t| t.slug == tenant.theme && !t.is_free());
        if paid && !has.iter().any(|r| r.theme == tenant.theme && r.tenant_id.is_none()) {
            pro_db::theme_rights::add(&state.db, &account.account.id, Some(&tenant.id), &tenant.theme, "plan", "").await?;
        }
    }
    let tenant = match &sold_as {
        Some(e) => {
            pro_db::tenants::set_sold_as(&state.db, &tenant.id, Some(&e.slug)).await?;
            pro_db::tenants::get(&state.db, &tenant.id).await?
        }
        None => tenant,
    };

    // The edge caches hostname lookups, and this tenant's subdomain is new.
    state.tell(crate::state::News::Hosts);
    state.tell(crate::state::News::Certs);

    pro_db::audit::record(
        &state.db,
        actor,
        "tenant.created",
        Some(&tenant.id),
        Some(&account.id),
        serde_json::json!({"slug": slug, "plan": plan.slug, "paid_first": payment_first}),
    )
    .await;

    // Payment first: the site stays closed until it has come. One that is
    // built in steps is closed once it is built, unless the payment is quicker.
    if payment_first {
        if !in_steps {
            crate::agent::suspend_site(state, &tenant, pro_core::suspension::AWAITING_PAYMENT).await?;
        }
        let tenant = pro_db::tenants::get(&state.db, &tenant.id).await?;
        return Ok(Made { tenant, plan, in_steps, pay: provider });
    }

    // A trial subscription so the plan's periodic limits have a start date and
    // the billing screens have something to show. With no payment provider
    // configured this is simply a record that the site exists on a plan.
    let provider_name = live.billing_provider();
    if provider_name == "none" {
        let _ = pro_db::subscriptions::create_manual(
            &state.db,
            &account.id,
            Some(&tenant.id),
            &plan.slug,
        )
        .await;
    } else if plan.trial_days > 0 && !live.require_payment_up_front() {
        let _ = pro_db::subscriptions::upsert(
            &state.db,
            pro_db::subscriptions::Upsert {
                account_id: &account.id,
                tenant_id: Some(&tenant.id),
                plan_slug: Some(&plan.slug),
                provider: "manual",
                status: Some("trialing"),
                current_period_start: Some(&period_start),
                trial_ends_at: Some(&pro_core::days_from_now(plan.trial_days)),
                ..Default::default()
            },
        )
        .await;
    }

    if !in_steps {
        let site_url = state.config.tenant_url(&tenant.slug);
        let _ = state.send(pro_mail::templates::site_ready(&live.platform_name(), &account.email, &account.name, &site_url)).await;
    }
    Ok(Made { tenant, plan, in_steps, pay: None })
}

/// Hand the customer to the provider's checkout for this site's own plan.
///
/// Shared by the first payment and by resuming an abandoned one, because they
/// differ only in what has already happened — the request to the provider is
/// the same, and so is what has to be true afterwards.
async fn to_checkout(
    state: &AppState,
    provider: &dyn pro_billing::Provider,
    account: &Acting,
    plan: &pro_core::Plan,
    tenant: &Tenant,
    reason: &'static str,
    coupon: &str,
) -> Result<Response> {
    let here = format!("/dashboard/sites/{}", tenant.id);
    let done = format!("{here}?ok={}", view::urlencode(if tenant.status == TenantStatus::Active { "Thank you. Your subscription appears here as soon as the payment is confirmed." } else { "Thank you. Your site opens as soon as the payment is confirmed." }));

    let checkout = crate::selling::checkout(state, provider, crate::selling::Start {
        account,
        tenant,
        plan,
        coupon,
        // None for one that waits for its payment, and what is left of it for
        // one that is on it.
        trial_days: if tenant.status == TenantStatus::Active { crate::selling::trial_left(state, tenant, plan).await? } else { 0 },
        done: &done,
        back: &here,
    })
    .await;

    pro_db::audit::record(
        &state.db,
        &account.actor(),
        "checkout.started",
        Some(&tenant.id),
        Some(&account.id),
        serde_json::json!({
            "plan": plan.slug,
            "provider": provider.name(),
            "reason": reason,
            "started": checkout.is_ok(),
        }),
    )
    .await;

    match checkout {
        Ok(checkout) => Ok(reply::leave(&checkout.url)),
        // About the coupon, say: the customer can put that right.
        Err(e) if e.status() == 400 => Ok(redirect_with(&here, Flash::err(e.public_message()))),
        // Recoverable, not fatal. The site exists and is closed, so the
        // customer is shown it with the banner that offers the payment again.
        // Failing the request outright would leave them a site they could
        // neither see nor pay for.
        Err(e) => {
            tracing::error!(tenant = %tenant.slug, "could not start the checkout: {e}");
            Ok(redirect_with(
                &here,
                Flash::err(
                    "The checkout could not be started. Your site is reserved — \
                     please try the payment again.",
                ),
            ))
        }
    }
}

/// Start the payment for a site that is closed waiting for one.
///
/// Its own route rather than the billing screen's plan change, because that
/// one refuses a plan the site is already on — which is every site waiting for
/// its first payment.
pub async fn pay_site(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: String,
) -> Response {
    let chrome = state.chrome(&headers);
    let back = format!("/dashboard/sites/{id}");
    reply::or_redirect(&back, &chrome, pay_site_inner(&state, &headers, &id, Fields::parse(&body).get("coupon")).await)
}

async fn pay_site_inner(state: &AppState, headers: &HeaderMap, id: &str, coupon: String) -> Result<Response> {
    auth::require_same_origin(headers, &state.config.host())?;
    let account = auth::account(state, headers, pro_core::Need::Money).await?;
    let tenant = auth::owned_tenant(state, &account, id).await?;
    let live = state.live();

    let subscription = pro_db::subscriptions::for_tenant(&state.db, &tenant.id).await?;
    let open_polar_trial = tenant.status == TenantStatus::Active
        && live.billing_provider() == "polar"
        && subscription.as_ref().is_some_and(|sub| {
            sub.provider == "manual" && matches!(sub.status.as_str(), "trialing" | "past_due")
        });
    if !tenant.is_suspended_for_billing() && !open_polar_trial {
        return Err(ProError::BadRequest(
            "This site is not waiting for a payment.".into(),
        ));
    }

    let provider = pro_billing::require(&live)?;
    if let Some(subscription) = subscription.filter(|sub| {
        sub.is_entitled() && sub.provider_subscription_id.is_some()
    }) {
        if subscription.provider == "polar" {
            let billing = pro_billing::build("polar", &live).ok_or_else(|| {
                ProError::Unavailable("Polar is unavailable. Contact support for help with billing.".into())
            })?;
            if let Some(url) = billing.management_url(&subscription).await? {
                return Ok(reply::leave(&url));
            }
        } else if provider.name() == "polar" {
            return Err(ProError::Conflict(
                "This site still has a subscription with another provider. Contact support to move it.".into(),
            ));
        }
    }
    // What is sold now; one that is no longer sold can still be paid for.
    let plan = live
        .plan(&tenant.plan_slug)
        .or_else(|| live.plan_at(&tenant.plan_slug, tenant.plan_version))
        .ok_or_else(|| ProError::Config(format!("plan {:?} is gone", tenant.plan_slug)))?;

    to_checkout(state, provider.as_ref(), &account, &plan, &tenant, "resumed", &coupon).await
}

// ---------------------------------------------------------------------------
// One site
// ---------------------------------------------------------------------------

macro_rules! part {
    ($name:ident, $part:expr) => {
        pub async fn $name(
            State(state): State<AppState>,
            headers: HeaderMap,
            Path(id): Path<String>,
            Query(query): Query<HashMap<String, String>>,
        ) -> Response {
            let chrome = state.chrome(&headers);
            reply::or_page_or_signin(
                "/dashboard/signin",
                &chrome,
                site_inner(&state, chrome.theme, &headers, &id, &query, $part).await,
            )
        }
    };
}
part!(site, Part::Overview);
part!(site_resources, Part::Resources);
part!(site_domains, Part::Domains);
part!(site_backups, Part::Backups);
part!(site_staging, Part::Staging);
part!(site_themes, Part::Themes);
part!(site_logs, Part::Logs);
part!(site_schedule, Part::Schedule);
part!(site_settings, Part::Settings);

/// The tabs a subscriber has: the owner's, in the same order, without the ones
/// that are the owner's business.
pub(crate) const PARTS: [Part; 10] = [
    Part::Overview, Part::Resources, Part::Domains, Part::Backups, Part::Staging,
    Part::Themes, Part::Logs, Part::Schedule, Part::Security, Part::Settings,
];

/// The site's name, address and state, and whatever has to be said about it
/// before anything else.
pub(crate) async fn site_head(state: &AppState, tenant: &Tenant, can: bool, title: &str) -> Result<String> {
    let host = crate::own::host_of(state, tenant).await?;
    // The address as the customer would type it, and the origin to link to —
    // both carry the edge's port, which in development is not 80.
    let address = state.config.public_authority(&host);
    let origin = state.config.public_origin(&host);
    let running = state.supervisor.is_running(&tenant.id);
    // ---- header -----------------------------------------------------------
    let mut body = view::page_head(
        title,
        &format!(
            r#"<a href="{origin}" rel="noopener" target="_blank" class="mono">{address}</a>
&nbsp;{status} {sleeping}"#,
            origin = attr(&origin),
            address = esc(&address),
            status = view::tenant_pill(tenant.status),
            sleeping = if tenant.status != TenantStatus::Active {
                String::new()
            } else if running {
                view::status_pill("Running", PillKind::Ok)
            } else {
                view::status_pill("Sleeping", PillKind::Idle)
            },
        ),
        &if tenant.status.is_routable() { format!(
            r#"{admin}"#,
            admin = if can { format!(r#"<a class="btn" href="/dashboard/sites/{}/open" rel="noopener" target="_blank">{} Open admin</a>"#, attr(&tenant.id), view::svg("open")) } else { String::new() },
        ) } else { String::new() },
    );

    // A site that has never been paid for reads differently from one that
    // lapsed: there is nothing yet to reassure the owner about, and the thing
    // to do is finish the payment rather than go and inspect a subscription.
    let awaiting_payment = tenant.suspended_reason.as_deref()
        == Some(pro_core::suspension::AWAITING_PAYMENT);
    if tenant.status == TenantStatus::Suspended && awaiting_payment {
        body.push_str(&view::banner(
            BannerKind::Warn,
            &format!(
                r#"<strong>Waiting for your payment.</strong> Your address is reserved and the admin
is ready, but the site stays closed to the public until the payment is confirmed. {pay}"#,
                pay = view::action_button(
                    &format!("/dashboard/sites/{}/pay", tenant.id),
                    "Complete payment",
                    "small",
                    None
                ),
            ),
        ));
    } else if tenant.status == TenantStatus::Suspended {
        body.push_str(&view::banner(
            BannerKind::Error,
            &format!(
                r#"<strong>This site is not visible to the public.</strong> {reason} Nothing has been
deleted — your posts, members and settings are all intact, and the site comes back as soon
as this is resolved. <a href="/dashboard/billing">Go to billing</a>"#,
                reason = esc(tenant.suspended_reason.as_deref().unwrap_or("")),
            ),
        ));
    }
    if tenant.status == TenantStatus::PendingDeletion {
        body.push_str(&view::banner(
            BannerKind::Warn,
            &format!(
                r#"<strong>Scheduled for deletion {when}.</strong> You can still cancel this. {keep}"#,
                when = esc(&view::when(tenant.delete_after.as_deref())),
                keep = view::action_button(
                    &format!("/dashboard/sites/{}/restore", tenant.id),
                    "Keep this site",
                    "tonal small",
                    None
                ),
            ),
        ));
    }
    if tenant.status == TenantStatus::Failed && !crate::building::is_building(tenant) {
        body.push_str(&view::banner(
            BannerKind::Error,
            "<strong>Setup did not finish.</strong> Our team has been notified. Please contact \
             support — your site can usually be recovered without starting again.",
        ));
    }
    Ok(body)
}

async fn site_inner(
    state: &AppState,
    theme: Theme,
    headers: &HeaderMap,
    id: &str,
    query: &HashMap<String, String>,
    part: Part,
) -> Result<Response> {
    let account = auth::account(state, headers, pro_core::Need::Look).await?;
    let tenant = auth::owned_any(state, &account, id).await?;
    if let Some(to) = crate::staging::to_parent(Side::Customer, &tenant) {
        return Ok(to);
    }
    if crate::building::is_building(&tenant) {
        let body = format!("{}{}", site_head(state, &tenant, account.may(Need::Work), &tenant.name).await?, crate::building::unfinished(&tenant, Side::Customer, true));
        return Ok(shell(state, theme, &tenant.name, Tab::Sites, &account, Flash::from_query(query).as_ref(), &body));
    }
    let live = state.live();

    let plan = live.plan_for(&tenant).unwrap_or_else(|| {
        // A plan removed from the catalogue while a site is on it: show what
        // is known rather than failing the page.
        let mut placeholder = pro_core::plans::suspended_plan();
        placeholder.name = tenant.plan_slug.clone();
        placeholder
    });

    let domains = pro_db::domains::list_for_tenant(&state.db, &tenant.id).await?;
    let host = crate::own::host_of(state, &tenant).await?;
    let origin = state.config.public_origin(&host);
    let usage = pro_db::usage::latest(&state.db, &tenant.id).await.unwrap_or(None);
    let subscription = pro_db::subscriptions::for_tenant(&state.db, &tenant.id).await?;
    let mut body = String::new();

    // ---- usage ------------------------------------------------------------
    if part == Part::Overview {
    body.push_str(&crate::overuse::banners(state, &tenant).await?);
    body.push_str(&crate::first_run::first_steps(state, &account, &tenant).await?);
    let brought = crate::building::brought_row(&tenant);
    if !brought.is_empty() {
        body.push_str(&view::rows(&brought));
    }
    let members = usage.as_ref().map(|u| u.members).unwrap_or(0);
    let posts = usage.as_ref().map(|u| u.posts).unwrap_or(0);
    body.push_str(&view::section("This month"));
    body.push_str(r#"<div class="tiles">"#);
    body.push_str(&view::meter("Members", members, plan.max_members, view::number));
    body.push_str(&view::metric("Posts", &view::number(posts), None));
    body.push_str(&view::meter(
        "Storage",
        tenant.storage_bytes,
        plan.max_storage_bytes,
        pro_core::plans::bytes_display,
    ));
    body.push_str(&view::meter(
        "Emails",
        usage.as_ref().map(|u| u.emails_sent).unwrap_or(0),
        plan.max_emails_per_period,
        view::number,
    ));
    if plan.max_traffic_bytes.is_some() {
        body.push_str(&view::meter("Traffic", crate::usage::traffic_of(&pro_db::overuse::for_tenant(&state.db, &tenant.id).await?), plan.max_traffic_bytes, pro_core::plans::bytes_display));
    }
    body.push_str("</div>");
    body.push_str(&match &usage {
        Some(u) => format!(
            r#"<p class="hint">Measured {}.</p>"#,
            esc(&view::when(Some(&u.sampled_at)))
        ),
        None => r#"<p class="hint">Usage is measured daily; figures appear within a day of
creating a site.</p>"#
            .to_string(),
    });

    // ---- domains ----------------------------------------------------------
    }
    if part == Part::Resources {
        body.push_str(&crate::resources::site_part(state, &tenant, query, &format!("/dashboard/sites/{}", tenant.id), true).await?);
    }
    if part == Part::Domains {
        body.push_str(&domains_section(state, &tenant, &domains, &plan).await?);
        body.push_str(&crate::fronts::row(state, &tenant, &format!("/dashboard/sites/{}", tenant.id)).await?);
    }
    if part == Part::Overview {

    // ---- plan -------------------------------------------------------------
    body.push_str(&view::section("Plan"));
    body.push_str(&view::rows(&view::row(
        "billing",
        "green",
        &plan.name,
        &if tenant.billing_mode == pro_core::BillingMode::Complimentary {
            crate::dashboard::free_of_charge(&tenant)
        } else { format!(
            "{price}, {sub}",
            price = esc(&what_it_costs(&live, &tenant, &plan, subscription.as_ref())),
            sub = esc(&match &subscription {
                Some(s) if s.is_trialing() =>
                    format!("trial ends {}", view::when(s.trial_ends_at.as_deref())),
                Some(s) if s.status == "past_due" => "payment outstanding".to_string(),
                Some(s) if s.cancel_at_period_end =>
                    format!("ends {}", view::when(s.current_period_end.as_deref())),
                Some(s) if s.status == "active" && s.current_period_end.is_none() => "active".to_string(),
                Some(s) if s.status == "active" =>
                    format!("renews {}", view::when(s.current_period_end.as_deref())),
                Some(s) => s.status.clone(),
                None => "no subscription".to_string(),
            }),
        ) },
        r#"<a class="btn outlined small" href="/dashboard/billing">Change plan</a>"#,
    )));

    // ---- maintenance ------------------------------------------------------
    }
    if part == Part::Settings {
        let allowed = tenant.allows_support();
        body.push_str(&view::section("Help from support"));
        body.push_str(&view::rows(&view::row(
            "shield",
            if allowed { "green" } else { "slate" },
            if allowed { "Support can sign in to this site" } else { "Support cannot sign in to this site" },
            &esc(&if allowed {
                format!("Until {}. Each time is recorded.", view::when(tenant.support_until.as_deref()))
            } else {
                "Allow it when you have asked for help with something in your site's admin. It ends by itself after 7 days.".into()
            }),
            &format!(
                r#"<form method="post" action="/dashboard/sites/{}/support" class="inline"><button class="btn outlined small" name="allow" value="{}" type="submit">{}</button></form>"#,
                attr(&tenant.id),
                if allowed { "no" } else { "yes" },
                if allowed { "Stop now" } else { "Allow for 7 days" },
            ),
        )));
        body.push_str(&crate::access::visits_of_support(state, &tenant).await?);
    body.push_str(&crate::versions::settings_part(state, &tenant, &format!("/dashboard/sites/{}", tenant.id), true).await?);
    body.push_str(&view::section("Maintenance"));
    body.push_str(&view::rows(&format!(
        "{restart}{delete}",
        restart = view::row(
            "restart",
            "amber",
            "Restart",
            "Stops and starts the site. Visitors see a brief pause.",
            &view::action_button(
                &format!("/dashboard/sites/{}/restart", tenant.id),
                "Restart",
                "outlined small",
                None
            ),
        ),
        delete = if tenant.status == TenantStatus::PendingDeletion || !account.may(Need::Own) {
            String::new()
        } else {
            view::row(
                "delete",
                "red",
                "Delete this site",
                "Kept for 30 days first, so this can be undone.",
                &view::action_button(
                    &format!("/dashboard/sites/{}/delete", tenant.id),
                    "Delete site",
                    "danger small",
                    Some(
                        "Delete this site?|It will be kept for 30 days and can be restored \
                         within that time.",
                    ),
                ),
            )
        },
    )));

    if account.is_own() {
        body.push_str(&crate::team::transfer_part(state, &tenant).await?);
    }
    if pro_provision::click::Settings::load(&state.config)?.is_some() {
        body.push_str(&view::section("Vuuut Click analytics"));
        type ClickSyncRow=(String,i64,i64,Option<String>,Option<String>);
        let sync:Option<ClickSyncRow>=sqlx::query_as("SELECT state,revision,synced_revision,last_error,verification_token FROM click_sync WHERE tenant_id=?").bind(&tenant.id).fetch_optional(&state.db).await.map_err(ProError::internal)?;
        if let Some((status,revision,synced,error,verification))=sync {
            body.push_str(&format!("<p>Status: {} · revision {synced}/{revision}</p>",esc(&status)));
            if let Some(error)=error {body.push_str(&format!("<p role=\"status\">{}</p>",esc(&error)));}
            if status=="waiting_dns" {
                if let Some(token)=verification {body.push_str(&format!("<p>Add a TXT record at <code>_vuuut-click.{}</code> with value <code>vuuut-click={}</code>.</p>",esc(&host),esc(&token)));}
            }
        }
        body.push_str(&format!(r#"<p><a href="{origin}/vuuut/analytics/click/" target="_blank" rel="noopener">Open native analytics in your site's Admin</a></p><form method="post" action="/dashboard/sites/{id}/click"><button class="btn outlined small" name="action" value="retry">Retry sync</button> <button class="btn outlined small" name="action" value="rotate">Rotate credential</button> <button class="btn outlined small" name="action" value="disconnect">Disconnect</button> <button class="btn outlined small" name="action" value="connect">Reconnect</button></form>"#,origin=attr(&origin),id=attr(&tenant.id)));
    }
    }
    let here = Here::customer(account, tenant);
    match part {
        Part::Overview => body.push_str(&crate::health::section(state, &here).await?),
        Part::Backups => body.push_str(&crate::restores::part(state, &here).await?),
        Part::Staging => body.push_str(&crate::staging::part(state, &here).await?),
        Part::Themes => body.push_str(&crate::site_themes::part(state, &here).await?),
        Part::Logs => body.push_str(&crate::logs::part(state, &here.tenant, &here.base(), query).await?),
        Part::Schedule => body.push_str(&crate::site_themes::schedule_part(state, &here).await?),
        _ => {}
    }
    here.page(state, headers, part, query, &body).await
}

/// The domains card, including the DNS instructions for anything pending.
async fn domains_section(
    state: &AppState,
    tenant: &Tenant,
    domains: &[pro_core::Domain],
    plan: &pro_core::Plan,
) -> Result<String> {
    let custom_count = pro_db::domains::count_own(domains);
    let can_add = custom_count < plan.max_custom_domains;

    let mut rows = String::new();
    for domain in domains {
        let is_subdomain = domain.kind == DomainKind::Subdomain;
        rows.push_str(&format!(
            r#"<tr><td class="wrap"><a class="lead mono" href="/dashboard/domains/{id}">{domain}</a>{primary}{leads}</td>
<td>{status}</td><td class="muted">{kind}</td>
<td class="end">{actions}</td></tr>"#,
            leads = crate::www::leads_to(domain, domains),
            id = attr(&domain.id),
            domain = esc(&domain.domain),
            primary = if domain.is_primary {
                r#" <span class="chip tonal">Primary</span>"#
            } else {
                ""
            },
            status = if tenant.status.serves_public() {
                view::domain_pill(domain.status)
            } else {
                view::domain_pill_closed(domain.status)
            },
            kind = if is_subdomain { "Built in" } else { "Your domain" },
            actions = {
                let mut buttons = String::new();
                if !domain.is_primary && domain.status == pro_core::DomainStatus::Active {
                    buttons.push_str(&view::action_button(
                        &format!("/dashboard/sites/{}/domains/{}/primary", tenant.id, domain.id),
                        "Make primary",
                        "outlined small",
                        Some(
                            "Make this your main address?|Existing links will redirect to it.",
                        ),
                    ));
                }
                if !is_subdomain {
                    if domain.status != pro_core::DomainStatus::Active {
                        buttons.push_str(&view::action_button(
                            &format!("/dashboard/sites/{}/domains/{}/check", tenant.id, domain.id),
                            "Check now",
                            "tonal small",
                            None,
                        ));
                    }
                    buttons.push_str(&view::action_button(
                        &format!("/dashboard/sites/{}/domains/{}/remove", tenant.id, domain.id),
                        "Remove",
                        "text danger small",
                        Some("Remove this domain?|Visitors using it will stop reaching your site."),
                    ));
                }
                buttons
            },
        ));
    }

    // Instructions for whichever domain is still waiting.
    let pending = domains
        .iter()
        .find(|d| d.kind == DomainKind::Custom && d.status != pro_core::DomainStatus::Active);
    let instructions = match pending {
        Some(domain) => {
            let expect = crate::domain_expectation(state);
            let dns =
                pro_proxy::dns::instructions(&domain.domain, &domain.verification_token, &expect);
            // The other of the two, when it is waiting as well.
            let other = pro_db::domains::www_twin(&domain.domain);
            let more = domains
                .iter()
                .find(|d| d.domain == other && d.status != pro_core::DomainStatus::Active)
                .map(|d| pro_proxy::dns::instructions(&d.domain, &d.verification_token, &expect).records)
                .unwrap_or_default();
            let records: String = dns
                .records
                .iter()
                .chain(&more)
                .map(|r| {
                    format!(
                        r#"<tr><td><span class="chip outline">{}</span></td><td class="mono">{}</td>
<td class="mono wrap">{}</td><td class="muted wrap">{}</td></tr>"#,
                        esc(r.kind),
                        esc(&r.name),
                        esc(&r.value),
                        esc(r.note),
                    )
                })
                .collect();
            format!(
                r#"<div class="card padded" style="margin-bottom:12px">
<p class="pop-title" style="margin:0 0 4px;padding:0">Point {domain} here</p>
<p class="hint" style="margin:0 0 14px">Add these records with your DNS host. <a href="/dashboard/domains/{id}">Find your DNS host and see the setup steps</a>.{last_error}</p>
<div class="tbl-wrap"><table class="tbl">
<thead><tr><th>Type</th><th>Name</th><th>Value</th><th>Note</th></tr></thead>
<tbody>{records}</tbody></table></div>
<p class="hint">DNS changes can take up to an hour. We check automatically, and your
certificate is issued as soon as the records are visible.</p></div>"#,
                domain = esc(&domain.domain),
                id = attr(&domain.id),
                last_error = domain
                    .last_error
                    .as_deref()
                    .map(|e| format!(" Last check: {}", esc(e)))
                    .unwrap_or_default(),
                records = records,
            )
        }
        None => String::new(),
    };

    let add_form = if can_add {
        format!(
            r#"<div class="card padded">{}</div>"#,
            view::form(
                &format!("/dashboard/sites/{}/domains", tenant.id),
                &format!(
                    r#"<div class="inline-form">{field}
<button class="btn" type="submit">{add} Add domain</button></div>{www}
<p class="hint">For example <code>blog.yourcompany.com</code>, or <code>yourcompany.com</code>.</p>"#,
                    www = crate::www::tick(),
                    field = view::field("domain", "Your own domain", "text", "", None, true),
                    add = view::svg("add"),
                ),
            )
        )
    } else if plan.max_custom_domains == 0 {
        view::banner(
            BannerKind::Info,
            &format!(
                r#"Your {} plan uses the built-in address.
<a href="/dashboard/billing">Upgrade</a> to connect your own domain."#,
                esc(&plan.name)
            ),
        )
    } else {
        view::banner(
            BannerKind::Info,
            &format!(
                r#"You have used all {} custom domain{} on your {} plan.
<a href="/dashboard/billing">Upgrade</a> for more."#,
                plan.max_custom_domains,
                if plan.max_custom_domains == 1 { "" } else { "s" },
                esc(&plan.name)
            ),
        )
    };

    let www = crate::www::section(
        domains,
        None,
        true,
        |d| format!("/dashboard/sites/{}/domains/{}/www", tenant.id, d.id),
        |d| format!("/dashboard/domains/{}", d.id),
    );
    Ok(format!(
        "{section}{table}{www}{instructions}{add_form}",
        section = view::section("Addresses"),
        table = view::table(&["Domain", "Status", "Type", "end:"], &rows),
    ))
}

#[derive(Deserialize)]
pub struct AddDomainForm {
    pub domain: String,
    /// Ticked: the same address with or without `www`, too.
    pub www: Option<String>,
}

/// What a site costs: what the provider charges when it said so, or else the
/// price it would be sold for.
pub(crate) fn what_it_costs(live: &pro_core::Effective, tenant: &pro_core::Tenant, plan: &pro_core::Plan, sub: Option<&pro_core::Subscription>) -> String {
    match sub.filter(|s| s.provider != "manual").and_then(|s| Some((s.amount?, s.currency.as_deref()?, s.billing_interval.as_deref()?))) {
        Some((n, currency, every)) => format!("{} / {every}", crate::subscribers::amount(n, currency)),
        None => crate::plans_screen::price_of(&crate::selling::as_sold(live, tenant, plan)),
    }
}

/// What a site that was given to its customer costs them, and until when.
pub(crate) fn free_of_charge(tenant: &pro_core::Tenant) -> String {
    match tenant.complimentary_until.as_deref() {
        Some(until) => format!("Free of charge until {}. After that you choose whether to subscribe.", esc(&view::when(Some(until)))),
        None => "Free of charge".into(),
    }
}

/// Where a domain action sends the customer afterwards.
///
/// The same buttons sit on the site page and on the domain's own page, and
/// each should come back to whichever one it was pressed on. Only these two
/// fixed values are honoured, never a path from the query: a redirect target
/// taken from the request is an open redirect.
#[derive(Deserialize, Default)]
pub struct DomainBack {
    #[serde(default)]
    pub back: Option<String>,
}

impl DomainBack {
    fn path(&self, tenant_id: &str, domain_id: &str) -> String {
        match self.back.as_deref() {
            Some("domain") => format!("/dashboard/domains/{domain_id}"),
            Some("domains") => "/dashboard/domains".into(),
            _ => format!("/dashboard/sites/{tenant_id}/domains"),
        }
    }
}

pub async fn add_domain(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Form(form): Form<AddDomainForm>,
) -> Response {
    let chrome = state.chrome(&headers);
    let back = format!("/dashboard/sites/{id}/domains");
    reply::or_redirect(&back, &chrome, async {
        let (added, twin) = add_domain_inner(&state, &headers, &id, &form.domain, form.www.is_some()).await?;
        let account = auth::account(&state, &headers, pro_core::Need::Work).await?;
        let outcome = crate::dns_providers::auto_setup_both(&state, &account, &added, twin.as_ref()).await;
        Ok(redirect_with(&format!("/dashboard/domains/{}", added.id), outcome.flash(&added.domain)))
    }.await)
}

/// Attach a customer's own domain to one of their sites.
///
/// Shared by the site page's form and the Domains screen's, which differ only
/// in where the site id comes from.
pub(crate) async fn add_domain_inner(
    state: &AppState,
    headers: &HeaderMap,
    tenant_id: &str,
    domain: &str,
    www: bool,
) -> Result<(pro_core::Domain, Option<pro_core::Domain>)> {
    auth::require_same_origin(headers, &state.config.host())?;
    let account = auth::account(state, headers, pro_core::Need::Work).await?;
    let tenant = auth::owned_tenant(state, &account, tenant_id).await?;
    attach_with(state, &tenant, domain, www, &account.actor()).await
}

/// [`attach_domain`], and with `www` the same address with or without it. The
/// other one is a convenience: when somebody else has it, the domain that was
/// asked for is connected all the same.
pub(crate) async fn attach_with(
    state: &AppState,
    tenant: &Tenant,
    domain: &str,
    www: bool,
    actor: &str,
) -> Result<(pro_core::Domain, Option<pro_core::Domain>)> {
    let added = attach_domain(state, tenant, domain, actor).await?;
    let twin = if www {
        crate::www::add_both(state, tenant, &added, actor).await.unwrap_or_else(|e| {
            tracing::info!("{} without its other address: {e}", added.domain);
            None
        })
    } else {
        None
    };
    Ok((added, twin))
}

/// Attach a domain to a site and start looking for its DNS records. Shared by
/// both dashboards.
pub(crate) async fn attach_domain(state: &AppState, tenant: &Tenant, domain: &str, actor: &str) -> Result<pro_core::Domain> {
    let live = state.live();
    let plan = live
        .plan_for(tenant)
        .ok_or_else(|| ProError::Config("this site's plan is no longer in the catalogue".into()))?;

    // The platform's own allowance, which Vuuut knows nothing about — domains
    // are the platform's to route. With and without `www` is one of them.
    let normalised = pro_db::domains::validate_hostname(domain)?;
    let has = pro_db::domains::list_for_tenant(&state.db, &tenant.id).await?;
    let is_other = has.iter().any(|d| d.kind == DomainKind::Custom && d.domain == pro_db::domains::www_twin(&normalised));
    if !is_other && pro_db::domains::count_own(&has) >= plan.max_custom_domains {
        return Err(ProError::PlanLimit {
            message: if plan.max_custom_domains == 0 {
                format!("Your {} plan does not include a custom domain.", plan.name)
            } else {
                format!(
                    "Your {} plan includes {} custom domain{}.",
                    plan.name,
                    plan.max_custom_domains,
                    if plan.max_custom_domains == 1 { "" } else { "s" }
                )
            },
            upgrade_url: Some("/dashboard/billing".into()),
        });
    }

    connect_domain(state, tenant, &normalised, actor).await
}

/// The adding itself, once the plan has been asked.
pub(crate) async fn connect_domain(state: &AppState, tenant: &Tenant, domain: &str, actor: &str) -> Result<pro_core::Domain> {
    let live = state.live();
    // A hostname under the platform's own zone would shadow a tenant
    // subdomain — or the platform itself.
    let normalised = pro_db::domains::validate_hostname(domain)?;
    if state.hosts.is_tenant_zone(&normalised)
        || normalised == pro_core::normalize_host(&state.config.subdomain_base)
        || live.demo_zone().is_some_and(|z| normalised == z || normalised.ends_with(&format!(".{z}")))
        || normalised == state.config.host()
    {
        return Err(ProError::BadRequest(
            "That address belongs to this platform. Enter a domain you own.".into(),
        ));
    }

    let added =
        pro_db::domains::add(&state.db, &tenant.id, &normalised, DomainKind::Custom, false).await?;

    pro_db::audit::record(
        &state.db,
        actor,
        "domain.added",
        Some(&tenant.id),
        Some(&tenant.account_id),
        serde_json::json!({"domain": normalised, "domain_id": added.id}),
    )
    .await;

    // Check straight away: a customer who set their DNS up in advance should
    // not have to wait for the sweeper.
    pro_db::jobs::enqueue(
        &state.db,
        "verify_domain",
        Some(&tenant.id),
        serde_json::json!({"domain_id": added.id}),
    )
    .await?;

    Ok(added)
}

pub async fn check_domain(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((tenant_id, domain_id)): Path<(String, String)>,
    Query(to): Query<DomainBack>,
) -> Response {
    let chrome = state.chrome(&headers);
    let back = to.path(&tenant_id, &domain_id);
    reply::or_redirect(&back, &chrome, async {
        auth::require_same_origin(&headers, &state.config.host())?;
        let account = auth::account(&state, &headers, pro_core::Need::Work).await?;
        let tenant = auth::owned_tenant(&state, &account, &tenant_id).await?;
        let domain = crate::domains::of_tenant(&state, &tenant, &domain_id).await?;
        Ok(crate::domains::check_and_report(&state, &domain, &back).await?)
    }.await)
}

pub async fn set_primary_domain(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((tenant_id, domain_id)): Path<(String, String)>,
    Query(to): Query<DomainBack>,
) -> Response {
    let chrome = state.chrome(&headers);
    let back = to.path(&tenant_id, &domain_id);
    reply::or_redirect(&back, &chrome, async {
        auth::require_same_origin(&headers, &state.config.host())?;
        let account = auth::account(&state, &headers, pro_core::Need::Work).await?;
        let tenant = auth::owned_tenant(&state, &account, &tenant_id).await?;
        crate::domains::make_primary(&state, &tenant, &domain_id, &account.actor())
            .await?;
        Ok(redirect_with(&back, Flash::ok("Primary address updated.")))
    }.await)
}

/// `POST …/domains/{domain_id}/www`: which of the two is the main address.
pub async fn choose_www(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((tenant_id, domain_id)): Path<(String, String)>,
    Query(to): Query<DomainBack>,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    let chrome = state.chrome(&headers);
    let back = to.path(&tenant_id, &domain_id);
    reply::or_redirect(&back, &chrome, async {
        auth::require_same_origin(&headers, &state.config.host())?;
        let account = auth::account(&state, &headers, pro_core::Need::Work).await?;
        let tenant = auth::owned_tenant(&state, &account, &tenant_id).await?;
        let www = form.get("use").is_some_and(|v| v == "www");
        let chosen = crate::www::choose(&state, &tenant, &domain_id, www, &account.actor()).await?;
        // The new one's records, when its DNS host is connected.
        if let Some(added) = &chosen.added {
            crate::dns_providers::auto_setup(&state, &account, added).await;
        }
        Ok(redirect_with(&back, Flash::ok(chosen.says())))
    }.await)
}

pub async fn remove_domain(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((tenant_id, domain_id)): Path<(String, String)>,
    Query(to): Query<DomainBack>,
) -> Response {
    let chrome = state.chrome(&headers);
    let back = to.path(&tenant_id, &domain_id);
    // The domain's own page is gone once it is removed, so a removal started
    // there lands on the list instead.
    let after = if to.back.as_deref() == Some("domain") {
        "/dashboard/domains".to_string()
    } else {
        back.clone()
    };
    reply::or_redirect(&back, &chrome, async {
        auth::require_same_origin(&headers, &state.config.host())?;
        let account = auth::account(&state, &headers, pro_core::Need::Work).await?;
        let tenant = auth::owned_tenant(&state, &account, &tenant_id).await?;
        let removed =
            crate::domains::detach(&state, &tenant, &domain_id, &account.actor())
                .await?;
        Ok(redirect_with(&after, Flash::ok(format!("{} removed.", removed.domain))))
    }.await)
}

// ---------------------------------------------------------------------------
// Site maintenance
// ---------------------------------------------------------------------------

pub async fn restart_site(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    let chrome = state.chrome(&headers);
    let back = format!("/dashboard/sites/{id}/settings");
    reply::or_redirect(&back, &chrome, async {
        auth::require_same_origin(&headers, &state.config.host())?;
        let account = auth::account(&state, &headers, pro_core::Need::Work).await?;
        let tenant = auth::owned_tenant(&state, &account, &id).await?;
        state.supervisor.restart(&tenant).await?;
        Ok(redirect_with(&back, Flash::ok("Site restarted.")))
    }.await)
}

pub async fn backup_site(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    let chrome = state.chrome(&headers);
    let back = format!("/dashboard/sites/{id}/backups");
    reply::or_redirect(&back, &chrome, async {
        auth::require_same_origin(&headers, &state.config.host())?;
        let account = auth::account(&state, &headers, pro_core::Need::Work).await?;
        let tenant = auth::owned_tenant(&state, &account, &id).await?;

        // Queued rather than run inline: archiving a large site takes longer
        // than a request should, and two at once would race on one directory.
        match pro_db::jobs::enqueue_unique(
            &state.db,
            "backup_tenant",
            Some(&tenant.id),
            serde_json::json!({"reason": "manual"}),
        )
        .await?
        {
            Some(_) => Ok(redirect_with(
                &back,
                Flash::ok("Backup started. It will appear here shortly."),
            )),
            None => Ok(redirect_with(&back, Flash::ok("A backup is already in progress."))),
        }
    }.await)
}

/// Download one of this account's site archives.
pub async fn download_backup(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((id, backup_id)): Path<(String, String)>,
) -> Response {
    let chrome = state.chrome(&headers);
    let back = format!("/dashboard/sites/{id}/backups");
    reply::or_redirect(&back, &chrome, async {
        auth::require_same_origin(&headers, &state.config.host())?;
        let account = auth::account(&state, &headers, pro_core::Need::Work).await?;
        let tenant = auth::owned_tenant(&state, &account, &id).await?;

        let (backup, file) = crate::open_backup(&state, &tenant.id, &backup_id).await?;
        let filename = std::path::Path::new(&backup.path)
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| format!("{}.zip", tenant.slug));
        Ok(reply::download(&filename, file).await)
    }.await)
}

pub async fn delete_site(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    let chrome = state.chrome(&headers);
    let back = format!("/dashboard/sites/{id}");
    reply::or_redirect(&back, &chrome, async {
        auth::require_same_origin(&headers, &state.config.host())?;
        let account = auth::account(&state, &headers, pro_core::Need::Own).await?;
        let tenant = auth::owned_tenant(&state, &account, &id).await?;

        // A snapshot before the clock starts, so even a customer who deletes
        // and then changes their mind after the window has something to
        // restore from.
        let _ = pro_db::jobs::enqueue(
            &state.db,
            "backup_tenant",
            Some(&tenant.id),
            serde_json::json!({"reason": "pre_delete"}),
        )
        .await;

        pro_db::tenants::schedule_deletion(&state.db, &tenant.id, 30).await?;
        pro_db::audit::record(
            &state.db,
            &account.actor(),
            "tenant.deletion_scheduled",
            Some(&tenant.id),
            Some(&account.id),
            serde_json::json!({"grace_days": 30}),
        )
        .await;

        Ok(redirect_with(
            &back,
            Flash::ok("Site scheduled for deletion. You can undo this for 30 days."),
        ))
    }.await)
}

pub async fn restore_site(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    let chrome = state.chrome(&headers);
    let back = format!("/dashboard/sites/{id}");
    reply::or_redirect(&back, &chrome, async {
        auth::require_same_origin(&headers, &state.config.host())?;
        let account = auth::account(&state, &headers, pro_core::Need::Own).await?;
        let tenant = auth::owned_tenant(&state, &account, &id).await?;

        if tenant.status != TenantStatus::PendingDeletion {
            return Err(ProError::BadRequest("This site is not scheduled for deletion.".into()));
        }
        pro_db::tenants::clear_deletion(&state.db, &tenant.id).await?;
        pro_db::audit::record(
            &state.db,
            &account.actor(),
            "tenant.deletion_cancelled",
            Some(&tenant.id),
            Some(&account.id),
            serde_json::json!({}),
        )
        .await;
        Ok(redirect_with(&back, Flash::ok("Deletion cancelled. Your site is safe.")))
    }.await)
}

/// Customer controls are scoped through the same tenant ownership check as
/// restarts and billing; no remote or tenant credentials enter the response.
pub async fn click_action(State(state):State<AppState>,headers:HeaderMap,Path(id):Path<String>,Form(form):Form<HashMap<String,String>>)->Response {
    let chrome=state.chrome(&headers);
    let back=format!("/dashboard/sites/{id}/settings");
    reply::or_redirect(&back,&chrome,async {
        auth::require_same_origin(&headers,&state.config.host())?;
        let account=auth::account(&state, &headers, pro_core::Need::Work).await?;
        auth::owned_tenant(&state,&account,&id).await?;
        if pro_provision::click::Settings::load(&state.config)?.is_none() {return Err(ProError::BadRequest("The platform has not configured Click".into()));}
        let action=form.get("action").map(String::as_str).unwrap_or("");
        pro_provision::click::action(&state.db,&id,action).await?;
        pro_db::audit::record(&state.db,&account.actor(),&format!("click.{action}"),Some(&id),Some(&account.id),serde_json::json!({})).await;
        Ok(redirect_with(&back,Flash::ok("Analytics change queued.")))
    }.await)
}
