//! Starting a payment, and what was bought besides the plan.
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::response::Response;
use pro_billing::{Checkout, CheckoutRequest, Discount, Provider, SubscriptionState};
use pro_core::extras::{Extra, Kind, PREFIX};
use pro_core::{Account, Effective, Plan, ProError, Result, StaffRole, Subscription, Tenant, TenantStatus};
use pro_db::coupons::{self, Coupon};
use pro_db::extras::SiteExtra;
use serde_json::json;

use crate::auth;
use crate::here::{Fields, Here, Side};
use crate::reply::{self, redirect_with};
use crate::state::AppState;
use crate::view::{self, attr, esc, Flash};

// ---------------------------------------------------------------------------
// Checkout
// ---------------------------------------------------------------------------

/// A payment about to be started for one site.
pub struct Start<'a> {
    pub account: &'a Account,
    pub tenant: &'a Tenant,
    pub plan: &'a Plan,
    /// As typed, or empty.
    pub coupon: &'a str,
    pub trial_days: i64,
    /// Where the customer comes back to, on our own address.
    pub done: &'a str,
    pub back: &'a str,
}

/// What a site is sold for: its plan's price, or that of the extra it was
/// made as.
pub fn as_sold(live: &Effective, tenant: &Tenant, plan: &Plan) -> Plan {
    let extra = tenant.sold_as.as_deref().filter(|_| tenant.plan_slug == plan.slug).and_then(|s| live.extra(s));
    match extra {
        Some(e) => Plan { price_cents: e.price_cents, currency: e.currency, interval: e.interval, price_ids: e.price_ids, hidden: false, ..plan.clone() },
        None => plan.clone(),
    }
}

pub async fn checkout(state: &AppState, provider: &dyn Provider, start: Start<'_>) -> Result<Checkout> {
    let live = state.live();
    let plan = as_sold(&live, start.tenant, start.plan);
    let coupon = coupon_for(state, provider, start.coupon, &start.plan.slug).await?;
    provider
        .create_checkout(CheckoutRequest {
            account_id: &start.account.id,
            account_email: &start.account.email,
            tenant_id: Some(&start.tenant.id),
            plan: &plan,
            success_url: &state.url(start.done),
            cancel_url: &state.url(start.back),
            trial_days: start.trial_days,
            coupon: coupon.as_ref().map(|(code, id)| (code.as_str(), id.as_str())),
            pay_page: &state.url(&format!("/checkout/paddle?to={}", view::urlencode(start.done))),
        })
        .await
}

/// Free days for somebody who starts paying: the rest of the trial they are
/// on, the plan's trial when the site never had one, and otherwise none.
/// Whoever pays early loses nothing, and nobody gets a trial twice.
pub async fn trial_left(state: &AppState, tenant: &Tenant, plan: &Plan) -> Result<i64> {
    if state.live().require_payment_up_front() {
        return Ok(0);
    }
    let had: Vec<Subscription> = pro_db::subscriptions::list_for_account(&state.db, &tenant.account_id).await?.into_iter().filter(|s| s.tenant_id.as_ref() == Some(&tenant.id)).collect();
    if had.is_empty() {
        return Ok(plan.trial_days);
    }
    let left = had.iter().filter(|s| s.is_trialing()).filter_map(|s| pro_core::parse_iso(s.trial_ends_at.as_deref()?)).max();
    Ok(left.map_or(0, |end| (end - chrono::Utc::now()).num_hours().max(0).div_euclid(24)))
}

pub fn discount(c: &Coupon) -> Discount {
    Discount {
        name: c.code.clone(),
        percent: c.percent,
        amount: c.amount.unwrap_or(0),
        currency: c.currency.clone(),
        payments: match c.lasts.as_str() { "forever" => None, "months" => Some(c.months.unwrap_or(1)), _ => Some(1) },
        max_uses: c.max_uses,
        ends_at: c.ends_at.clone(),
    }
}

/// Look a typed code up. An error is written for the customer.
async fn coupon_for(state: &AppState, provider: &dyn Provider, typed: &str, plan: &str) -> Result<Option<(String, String)>> {
    if coupons::tidy(typed).is_empty() {
        return Ok(None);
    }
    let unknown = || ProError::BadRequest("There is no such coupon. Check the code, or leave it empty.".into());
    let c = coupons::find(&state.db, typed).await?.ok_or_else(unknown)?;
    let used = coupons::uses(&state.db).await?.get(&c.code).copied().unwrap_or(0);
    if let Some(why) = c.refusal(plan, used) {
        return Err(ProError::BadRequest(why.into()));
    }
    let id = match c.id_at(provider.name()) {
        Some(id) => id,
        // The platform moved to another provider since it was made.
        None => {
            let id = provider.make_discount(&discount(&c)).await?;
            coupons::set_id_at(&state.db, &c, provider.name(), &id).await?;
            id
        }
    };
    Ok(Some((c.code, id)))
}

/// Whether there is any code a customer could enter.
pub async fn has_coupons(state: &AppState) -> Result<bool> {
    Ok(state.live().billing_provider() != "none" && coupons::list(&state.db).await?.iter().any(|c| c.is_on != 0 && !pro_core::has_passed(c.ends_at.as_deref())))
}

pub fn coupon_field(value: &str) -> String {
    view::field_full("coupon", "Coupon, if you have one", "text", value, None, r#" maxlength="40" autocapitalize="characters" autocomplete="off" spellcheck="false""#)
}

// ---------------------------------------------------------------------------
// What a subscription is worth
// ---------------------------------------------------------------------------

/// Give subscriptions from before their price was kept the price of their
/// plan, so that they count.
pub async fn fill_in_prices(state: &AppState) -> Result<()> {
    let live = state.live();
    for s in pro_db::subscriptions::all(&state.db).await?.iter().filter(|s| s.amount.is_none() && s.provider != "manual" && s.is_entitled()) {
        let version = match &s.tenant_id {
            Some(id) => pro_db::tenants::get(&state.db, id).await.map(|t| t.plan_version).unwrap_or(1),
            None => 1,
        };
        if let Some(p) = live.plan_at(&s.plan_slug, version) {
            pro_db::subscriptions::set_price(&state.db, &s.id, p.price_cents, &p.currency, &p.interval).await?;
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Extras
// ---------------------------------------------------------------------------

/// Give a site what is added to its plan now.
pub async fn settle(state: &AppState, tenant_id: &str) -> Result<()> {
    if !pro_db::extras::add_up(&state.db, tenant_id).await? {
        return Ok(());
    }
    let tenant = pro_db::tenants::get(&state.db, tenant_id).await?;
    // One that is closed is given everything when it opens again.
    if tenant.status == TenantStatus::Active {
        if let Some(plan) = state.live().plan_for(&tenant) {
            crate::agent::apply_plan(state, &tenant, &plan).await?;
        }
    }
    Ok(())
}

/// What a provider said about the subscription of an extra. `None` when it is
/// not about one.
pub async fn extra_changed(state: &AppState, provider: &str, incoming: &SubscriptionState) -> Result<Option<String>> {
    let live = state.live();
    let there = pro_db::extras::find_by_provider_id(&state.db, provider, &incoming.provider_subscription_id).await?;
    let sold = incoming.plan_slug.as_deref().and_then(|s| s.strip_prefix(PREFIX)).and_then(|s| live.extra(s)).filter(|e| e.kind != Kind::Site);
    let mut row = match (there, &sold) {
        (Some(row), _) => row,
        (None, None) => return Ok(None),
        (None, Some(_)) => {
            let id = incoming.tenant_id.as_deref().ok_or_else(|| ProError::BadRequest("an extra was paid for, but not for which site".into()))?;
            let tenant = pro_db::tenants::get(&state.db, id).await?;
            if incoming.account_id.as_ref().is_some_and(|a| *a != tenant.account_id) {
                return Err(ProError::BadRequest("an extra was paid for a site of somebody else".into()));
            }
            SiteExtra {
                tenant_id: tenant.id,
                account_id: tenant.account_id,
                provider: provider.into(),
                provider_subscription_id: Some(incoming.provider_subscription_id.clone()),
                ..Default::default()
            }
        }
    };
    if let Some(e) = &sold {
        (row.slug, row.name, row.kind, row.adds) = (e.slug.clone(), e.name.clone(), e.kind.as_str().into(), e.adds());
        if row.id.is_empty() {
            (row.amount, row.currency, row.billing_interval) = (e.price_cents, e.currency.clone(), e.interval.clone());
        }
    }
    if let Some(n) = incoming.amount {
        row.amount = n;
    }
    row.currency = incoming.currency.clone().unwrap_or(row.currency).to_uppercase();
    row.billing_interval = incoming.interval.clone().unwrap_or(row.billing_interval);
    row.provider_customer_id = incoming.provider_customer_id.clone().or(row.provider_customer_id);
    row.current_period_end = incoming.current_period_end.clone().or(row.current_period_end);
    row.cancel_at_period_end = incoming.cancel_at_period_end.unwrap_or(row.cancel_at_period_end);
    set_status(&mut row, &incoming.status);
    let row = pro_db::extras::save(&state.db, &row).await?;
    settle(state, &row.tenant_id).await?;
    pro_db::audit::record(&state.db, &format!("webhook:{provider}"), "extra.updated", Some(&row.tenant_id), Some(&row.account_id), json!({"extra": row.name, "status": row.status})).await;
    Ok(Some(format!("extra {} {}", row.name, row.status)))
}

fn set_status(row: &mut SiteExtra, status: &str) {
    row.past_due_since = (status == "past_due").then(|| row.past_due_since.clone().unwrap_or_else(pro_core::now_iso));
    row.status = status.into();
}

/// A payment for an extra came in, or did not.
pub async fn extra_paid(state: &AppState, provider: &str, subscription: &str, paid: bool) -> Result<bool> {
    let Some(mut row) = pro_db::extras::find_by_provider_id(&state.db, provider, subscription).await? else { return Ok(false) };
    if row.is_on() || paid {
        set_status(&mut row, if paid { "active" } else { "past_due" });
        let row = pro_db::extras::save(&state.db, &row).await?;
        settle(state, &row.tenant_id).await?;
    }
    Ok(true)
}

/// Extras nobody paid for any more, after the same grace as a plan.
pub async fn drop_unpaid(state: &AppState) -> Result<()> {
    for mut row in pro_db::extras::past_due_beyond(&state.db, state.live().dunning_grace_days()).await? {
        set_status(&mut row, "expired");
        pro_db::extras::save(&state.db, &row).await?;
        settle(state, &row.tenant_id).await?;
        pro_db::audit::record(&state.db, "system", "extra.ended", Some(&row.tenant_id), Some(&row.account_id), json!({"extra": row.name, "reason": "not paid"})).await;
    }
    Ok(())
}

/// One extra a site has, as a row.
fn row(e: &SiteExtra, end: &str) -> String {
    let kind = Kind::parse(&e.kind).unwrap_or(Kind::Storage);
    let how = if e.is_given() { "Free of charge".to_string() } else {
        let price = format!("{} / {}", pro_core::plans::price_display(e.amount, &e.currency), e.billing_interval);
        match e.status.as_str() {
            "past_due" => format!("{price}. The last payment failed."),
            _ if e.cancel_at_period_end => format!("{price}. Ends {}.", view::when(e.current_period_end.as_deref())),
            _ => price,
        }
    };
    let name = if e.name.is_empty() { pro_core::extras::adds_text(kind, e.adds) } else { e.name.clone() };
    view::row("add", if e.status == "past_due" { "amber" } else { "green" }, &name, &esc(&format!("{}. {how}", pro_core::extras::adds_text(kind, e.adds))), end)
}

/// The extras of one site on the customer's Billing screen: what it has, and
/// what can be added.
pub async fn customer_part(state: &AppState, tenant: &Tenant, subscription: Option<&Subscription>) -> Result<String> {
    let live = state.live();
    let provider = live.billing_provider();
    let has: Vec<SiteExtra> = pro_db::extras::for_tenant(&state.db, &tenant.id).await?.into_iter().filter(SiteExtra::is_on).collect();
    let mut rows: String = has
        .iter()
        .map(|e| {
            let can = !e.is_given() && !e.cancel_at_period_end && pro_billing::build(&e.provider, &live).is_some_and(|p| p.can_cancel());
            row(e, &if can { view::action_button(&format!("/dashboard/billing/extras/{}/cancel", e.id), "Cancel", "text danger small", Some("Cancel this extra?|You keep it to the end of what you paid for.")) } else { String::new() })
        })
        .collect();
    // On a plan that is paid for, or on a platform that charges nothing.
    let may = tenant.status == TenantStatus::Active && !tenant.is_own() && (provider == "none" || subscription.is_some_and(|s| s.is_entitled() && s.provider != "manual"));
    let plan = live.plan_for(tenant);
    for e in live.extras().iter().filter(|e| may && e.kind != Kind::Site && helps(plan.as_ref(), e) && if provider == "none" { !e.hidden } else { e.is_purchasable(&provider) }) {
        rows.push_str(&view::row("add", "blue", &e.name, &esc(&format!("{} for {}", e.adds_text(), e.price_text())),
            &format!(r#"<form method="post" action="/dashboard/billing/extras" class="inline"><input type="hidden" name="tenant_id" value="{}"><input type="hidden" name="extra" value="{}"><button class="btn tonal small" type="submit">Add</button></form>"#, attr(&tenant.id), attr(&e.slug))));
    }
    Ok(if rows.is_empty() { String::new() } else { format!("{}{}", view::section(&format!("Extras for {}", tenant.name)), view::rows(&rows)) })
}

/// Whether an extra adds anything: more of the unlimited is nothing.
fn helps(plan: Option<&Plan>, e: &Extra) -> bool {
    plan.is_some_and(|p| match e.kind {
        Kind::Storage => p.max_storage_bytes.is_some(),
        Kind::Traffic => p.max_traffic_bytes.is_some(),
        Kind::Emails => p.email_limit().is_some(),
        Kind::Domains => true,
        Kind::Site => false,
    })
}

/// `POST /dashboard/billing/extras`.
pub async fn buy_extra(State(state): State<AppState>, headers: HeaderMap, body: String) -> Response {
    let form = Fields::parse(&body);
    let back = format!("/dashboard/billing?site={}", view::urlencode(&form.get("tenant_id")));
    reply::or_redirect(&back, &state.chrome(&headers), async {
        auth::require_same_origin(&headers, &state.config.host())?;
        let account = auth::account(&state, &headers).await?;
        let tenant = auth::owned_tenant(&state, &account, &form.get("tenant_id")).await?;
        let live = state.live();
        let extra = live.extra(&form.get("extra")).filter(|e| !e.hidden && e.kind != Kind::Site && helps(live.plan_for(&tenant).as_ref(), e))
            .ok_or_else(|| ProError::BadRequest("That extra is not on offer for this site.".into()))?;
        if tenant.status != TenantStatus::Active {
            return Err(ProError::BadRequest("This site has to be up for that.".into()));
        }
        if live.billing_provider() == "none" {
            give(&state, &tenant, &extra.name, extra.kind, extra.adds(), &extra.slug).await?;
            pro_db::audit::record(&state.db, &format!("account:{}", account.id), "extra.added", Some(&tenant.id), Some(&account.id), json!({"extra": extra.name})).await;
            return Ok(redirect_with(&back, Flash::ok(format!("{} is added.", extra.name))));
        }
        let paying = pro_db::subscriptions::for_tenant(&state.db, &tenant.id).await?.is_some_and(|s| s.is_entitled() && s.provider != "manual");
        if !paying {
            return Err(ProError::BadRequest("Extras are added to a plan that is paid for. Start paying for the plan first.".into()));
        }
        let provider = pro_billing::require(&live)?;
        let as_plan = extra.as_plan();
        if !as_plan.is_purchasable(provider.name()) {
            return Err(ProError::BadRequest("That extra cannot be bought at the moment.".into()));
        }
        let done = format!("{back}&ok={}", view::urlencode("Thank you. The extra is added as soon as the payment is confirmed."));
        let started = checkout(&state, provider.as_ref(), Start { account: &account, tenant: &tenant, plan: &as_plan, coupon: "", trial_days: 0, done: &done, back: &back }).await?;
        pro_db::audit::record(&state.db, &format!("account:{}", account.id), "checkout.started", Some(&tenant.id), Some(&account.id), json!({"plan": extra.name, "provider": provider.name()})).await;
        Ok(reply::leave(&started.url))
    }.await)
}

/// `POST /dashboard/billing/extras/{id}/cancel`.
pub async fn cancel_extra(State(state): State<AppState>, headers: HeaderMap, Path(id): Path<String>) -> Response {
    let mut back = "/dashboard/billing".to_string();
    let result = async {
        auth::require_same_origin(&headers, &state.config.host())?;
        let account = auth::account(&state, &headers).await?;
        let mut row = pro_db::extras::get(&state.db, &id).await?;
        if row.account_id != account.id || row.is_given() || !row.is_on() {
            return Err(ProError::NotFound("No such extra.".into()));
        }
        back = format!("/dashboard/billing?site={}", row.tenant_id);
        let provider = pro_billing::build(&row.provider, &state.live()).ok_or_else(|| ProError::Unavailable("Its payment provider cannot be reached at the moment. Please contact support.".into()))?;
        let at_the_end = provider.cancel_subscription(&row.as_subscription()).await?;
        // The provider says so too, and may have been quicker.
        row = pro_db::extras::get(&state.db, &id).await?;
        if at_the_end {
            row.cancel_at_period_end = true;
        } else {
            set_status(&mut row, "canceled");
        }
        let row = pro_db::extras::save(&state.db, &row).await?;
        settle(&state, &row.tenant_id).await?;
        pro_db::audit::record(&state.db, &format!("account:{}", account.id), "extra.cancelled", Some(&row.tenant_id), Some(&account.id), json!({"extra": row.name})).await;
        Ok(redirect_with(&back, Flash::ok(if at_the_end { format!("{} ends {}.", row.name, view::when(row.current_period_end.as_deref())) } else { format!("{} has ended.", row.name) })))
    }
    .await;
    reply::or_redirect(&back, &state.chrome(&headers), result)
}

/// Add something to a site without a payment.
async fn give(state: &AppState, tenant: &Tenant, name: &str, kind: Kind, adds: i64, slug: &str) -> Result<()> {
    pro_db::extras::save(&state.db, &SiteExtra {
        tenant_id: tenant.id.clone(), account_id: tenant.account_id.clone(), slug: slug.into(), name: name.into(), kind: kind.as_str().into(), adds,
        provider: "manual".into(), status: "active".into(), currency: "USD".into(), billing_interval: "month".into(), ..Default::default()
    })
    .await?;
    settle(state, &tenant.id).await
}

/// The extras of one site on its page in the owner's dashboard.
pub async fn owner_part(state: &AppState, tenant: &Tenant, can: bool) -> Result<String> {
    let has: Vec<SiteExtra> = pro_db::extras::for_tenant(&state.db, &tenant.id).await?.into_iter().filter(SiteExtra::is_on).collect();
    let base = format!("/owner/sites/{}/extras", tenant.id);
    let rows: String = has
        .iter()
        .map(|e| row(e, &if can && e.is_given() { view::action_button(&format!("{base}/{}/remove", e.id), "Take back", "text danger small", None) } else { String::new() }))
        .collect();
    let mut out = view::section("Extras");
    if !rows.is_empty() {
        out.push_str(&view::rows(&rows));
    }
    if can {
        let kinds: String = Kind::ALL.iter().filter(|k| **k != Kind::Site).map(|k| format!(r#"<option value="{}">{}</option>"#, k.as_str(), k.label())).collect();
        out.push_str(&format!(
            r#"<div class="card padded"><form method="post" action="{base}"><div class="inline-form">{}{}<button class="btn" type="submit">Give</button></div><p class="hint">On top of the plan and free of charge, for this site only.</p></form></div>"#,
            view::select("kind", "What", &kinds, None, false),
            view::field_full("amount", "How much", "number", "10", None, r#" min="1" required"#),
        ));
    }
    Ok(out)
}

/// `POST /owner/sites/{id}/extras`.
pub async fn owner_give(State(state): State<AppState>, headers: HeaderMap, Path(id): Path<String>, body: String) -> Response {
    let back = format!("/owner/sites/{id}/settings");
    reply::or_redirect(&back, &state.chrome(&headers), async {
        let here = Here::act(&state, &headers, Side::Owner, &id, StaffRole::Admin).await?;
        if here.tenant.is_own() {
            return Err(ProError::BadRequest("Your own sites have no limits.".into()));
        }
        let form = Fields::parse(&body);
        let kind = Kind::parse(&form.get("kind")).filter(|k| *k != Kind::Site).ok_or_else(|| ProError::BadRequest("Choose what to give.".into()))?;
        let most = if matches!(kind, Kind::Storage | Kind::Traffic) { 100_000 } else { 1_000_000_000 };
        let amount = form.get("amount").parse::<i64>().ok().filter(|n| (1..=most).contains(n)).ok_or_else(|| ProError::BadRequest("Say how much, as a whole number.".into()))?;
        let extra = Extra { slug: String::new(), name: String::new(), kind, amount, price_cents: 0, interval: "month".into(), currency: "USD".into(), price_ids: Default::default(), hidden: true };
        give(&state, &here.tenant, "", kind, extra.adds(), "").await?;
        here.note(&state, "extra.given", json!({"extra": extra.adds_text()})).await;
        Ok(redirect_with(&back, Flash::ok(format!("Added {}.", extra.adds_text()))))
    }.await)
}

/// `POST /owner/sites/{id}/extras/{extra}/remove`.
pub async fn owner_take(State(state): State<AppState>, headers: HeaderMap, Path((id, extra)): Path<(String, String)>) -> Response {
    let back = format!("/owner/sites/{id}/settings");
    reply::or_redirect(&back, &state.chrome(&headers), async {
        let here = Here::act(&state, &headers, Side::Owner, &id, StaffRole::Admin).await?;
        let mut row = pro_db::extras::get(&state.db, &extra).await?;
        if row.tenant_id != id || !row.is_given() {
            return Err(ProError::NotFound("No such extra.".into()));
        }
        set_status(&mut row, "canceled");
        pro_db::extras::save(&state.db, &row).await?;
        settle(&state, &id).await?;
        here.note(&state, "extra.taken_back", json!({"extra": row.kind})).await;
        Ok(redirect_with(&back, Flash::ok("Taken back.")))
    }.await)
}

// ---------------------------------------------------------------------------
// One more site
// ---------------------------------------------------------------------------

/// How a customer who already pays for a site may add another: the extra, and
/// the plan it is on.
pub async fn further_site(state: &AppState, account: &Account) -> Result<Vec<(Extra, Plan)>> {
    let live = state.live();
    let provider = live.billing_provider();
    let extras: Vec<Extra> = live.extras().into_iter().filter(|e| e.kind == Kind::Site && provider != "none" && e.is_purchasable(&provider)).collect();
    if extras.is_empty() {
        return Ok(Vec::new());
    }
    let subs = pro_db::subscriptions::list_for_account(&state.db, &account.id).await?;
    // The best plan they pay full price for.
    let best = pro_db::tenants::list_for_account(&state.db, &account.id)
        .await?
        .into_iter()
        .filter(|t| t.sold_as.is_none() && t.status == TenantStatus::Active && subs.iter().any(|s| s.tenant_id.as_ref() == Some(&t.id) && s.status == "active" && s.provider != "manual"))
        .filter_map(|t| live.plan(&t.plan_slug).or_else(|| live.plan_at(&t.plan_slug, t.plan_version)))
        .max_by_key(Plan::per_month);
    Ok(best.map(|p| extras.into_iter().map(|e| (e, p.clone())).collect()).unwrap_or_default())
}

// ---------------------------------------------------------------------------
// Paddle
// ---------------------------------------------------------------------------

/// `GET /checkout/paddle?_ptxn=…`: Paddle has no page of its own to pay on,
/// only a script that opens one over ours.
pub async fn paddle_page(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let chrome = state.chrome(&headers);
    let body = format!(
        r#"{}<p>The payment opens in a moment. If nothing happens, reload this page.</p><p><a class="btn text" href="/dashboard/billing">Back to Billing</a></p><script src="https://cdn.paddle.com/paddle/v2/paddle.js"></script><script src="/checkout/paddle.js"></script>"#,
        view::page_head("Payment", "", "")
    );
    reply::paddle(view::public_page(view::Page { title: "Payment", ..view::Page::new("Payment", &state.platform_name(), chrome.theme, &body) }))
}

/// `GET /checkout/paddle.js`. Paddle's token for the browser is made to be
/// seen.
pub async fn paddle_script(State(state): State<AppState>) -> Response {
    let paddle = state.live().paddle();
    let script = format!(
        r#"(function(){{
var q=new URLSearchParams(location.search),txn=q.get("_ptxn"),to=q.get("to")||"";
if(!txn||!window.Paddle)return;
if(!/^\/dashboard[\/?]/.test(to))to="/dashboard/billing";
{sandbox}Paddle.Initialize({{token:{token}}});
Paddle.Checkout.open({{transactionId:txn,settings:{{successUrl:location.origin+to}}}});
}})();"#,
        sandbox = if paddle.sandbox { r#"Paddle.Environment.set("sandbox");"# } else { "" },
        token = serde_json::to_string(paddle.client_token.as_deref().unwrap_or("")).unwrap_or_default().replace('<', "\\u003c"),
    );
    reply::script(script)
}
