//! Invoices and receipts, and who they are made out to.
//!
//! Polar, Paddle and Gumroad sell to the customer themselves and handle the
//! tax, so the invoice that counts is theirs and ours is a receipt. With
//! Stripe the platform is the seller and the document is the invoice.
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::response::Response;
use pro_core::{Account, BilledTo, ProError, Result, StaffRole};
use pro_db::payments::Payment;
use serde_json::json;

use crate::auth;
use crate::here::{Fields, Side};
use crate::invoice_pdf::{self, Document};
use crate::reply::{self, redirect_with};
use crate::state::AppState;
use crate::owner_site::capital;
use crate::subscribers::amount;
use crate::view::{self, Flash};

/// Our own number, the same length for all.
pub fn number(p: &Payment) -> String {
    if p.number > 0 { format!("{:05}", p.number) } else { p.invoice_number.clone().unwrap_or_else(|| p.provider_payment_id.clone()) }
}

fn seller_is_provider(state: &AppState, provider: &str) -> bool {
    pro_billing::build(provider, &state.live()).map_or(provider != "stripe", |p| p.is_seller())
}

/// What a payment was for: “Creator plan, monthly” and the site.
async fn what_for(state: &AppState, p: &Payment) -> Result<(String, String)> {
    let live = state.live();
    let site = match &p.tenant_id {
        Some(id) => pro_db::tenants::get(&state.db, id).await.ok(),
        None => None,
    };
    let about = site.as_ref().map(|t| format!("For {} ({})", t.name, state.config.tenant_host(&t.slug))).unwrap_or_default();
    if let Some(id) = &p.provider_subscription_id {
        if let Some(e) = pro_db::extras::find_by_provider_id(&state.db, &p.provider, id).await? {
            return Ok((e.name, about));
        }
        if let Some(s) = pro_db::subscriptions::find_by_provider_id(&state.db, &p.provider, id).await? {
            let plan = live.plan(&s.plan_slug).or_else(|| live.plan_at(&s.plan_slug, 1));
            return Ok((plan.map(|p| format!("{} plan, {}", p.name, if p.interval == "year" { "yearly" } else { "monthly" })).unwrap_or_else(|| "Hosting".into()), about));
        }
    }
    Ok(("Hosting".into(), about))
}

async fn document(state: &AppState, account: &Account, p: &Payment) -> Result<Document> {
    let live = state.live();
    let theirs = seller_is_provider(state, &p.provider);
    let provider = capital(&p.provider);
    let [name, address, tax_id, note] = live.seller();
    let mut from = vec![name];
    from.extend(address.split(',').map(|l| l.trim().to_string()));
    from.push(tax_id);
    let to: BilledTo = p.billed_to.as_deref().and_then(|b| serde_json::from_str(b).ok()).unwrap_or_else(|| account.billed_to());
    let person = if to.name.is_empty() { account.name.clone() } else { to.name.clone() };
    let mut lines = if to.company.is_empty() { vec![person] } else { vec![to.company.clone(), person] };
    lines.extend(to.address.lines().map(|l| l.trim().to_string()));
    lines.extend([to.country.clone(), to.tax_id.clone(), account.email.clone()]);

    let money = |n: i64| amount(if p.is_refund() { -n } else { n }, &p.currency);
    let (what, about) = what_for(state, p).await?;
    let before_tax = p.amount - p.tax;
    let mut sums = Vec::new();
    if p.discount > 0 {
        sums.push(("Price".to_string(), money(before_tax + p.discount)));
        sums.push(("Coupon".into(), amount(-p.discount, &p.currency)));
    }
    if p.tax > 0 {
        sums.push(("Before tax".into(), money(before_tax)));
        sums.push(("Tax".into(), money(p.tax)));
    }
    sums.push((if p.is_refund() { "Given back" } else { "Total" }.into(), money(p.amount)));
    let mut notes = vec![match (p.is_refund(), p.is_paid()) {
        (true, _) => "This amount was given back the way it was paid.".to_string(),
        (_, true) => "Paid. Nothing is owed.".into(),
        _ => "This payment failed.".into(),
    }];
    if theirs {
        notes.push(format!("{provider} sold this to you for us and handles the tax. For your tax office, use {provider}'s own invoice: it is linked beside this payment under Billing."));
    }
    if !note.is_empty() {
        notes.push(note);
    }
    let mut details = vec![(if p.is_refund() { "Given back on" } else { "Paid on" }.to_string(), pro_core::parse_iso(&p.paid_at).map(|d| d.format("%-d %B %Y").to_string()).unwrap_or_default()), ("Paid through".into(), provider)];
    if let Some(n) = p.invoice_number.as_ref().filter(|n| !n.is_empty()) {
        details.push(("Their number".into(), n.clone()));
    }
    Ok(Document {
        title: if p.is_refund() { "Refund" } else if theirs { "Receipt" } else { "Invoice" }.into(),
        number: number(p),
        from,
        to: lines,
        details,
        line: (what, about, money(if p.discount > 0 { before_tax + p.discount } else { before_tax })),
        sums,
        notes,
    })
}

/// The payment, when whoever asks may see it.
async fn find(state: &AppState, headers: &HeaderMap, side: Side, id: &str) -> Result<(Account, Payment)> {
    let p = pro_db::payments::get(&state.db, id).await?;
    let account = match side {
        Side::Owner => {
            auth::staff_with(state, headers, StaffRole::Support).await?;
            pro_db::accounts::get(&state.db, &p.account_id).await?
        }
        Side::Customer => {
            let account = auth::account(state, headers, pro_core::Need::Money).await?;
            if account.id != p.account_id {
                return Err(ProError::NotFound("No such payment.".into()));
            }
            account.account
        }
    };
    Ok((account, p))
}

/// `GET /dashboard/billing/payments/{id}/pdf`, and the owner's.
pub async fn pdf(side: Side, State(state): State<AppState>, headers: HeaderMap, Path(id): Path<String>) -> Response {
    reply::or_page_or_signin(side.sign_in(), &state.chrome(&headers), async {
        let (account, p) = find(&state, &headers, side, &id).await?;
        if !p.is_paid() {
            return Err(ProError::BadRequest("There is no receipt for a payment that failed.".into()));
        }
        let d = document(&state, &account, &p).await?;
        let name = format!("{}-{}.pdf", d.title.to_lowercase(), d.number.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').collect::<String>());
        Ok(crate::subscribers::file(&name, "application/pdf", invoice_pdf::render(&d)))
    }.await)
}

/// `GET /dashboard/billing/payments/{id}/invoice`: the provider's own.
pub async fn theirs(side: Side, State(state): State<AppState>, headers: HeaderMap, Path(id): Path<String>) -> Response {
    let back = if side == Side::Owner { "/owner/revenue" } else { "/dashboard/billing" };
    reply::or_redirect(back, &state.chrome(&headers), async {
        let (_, p) = find(&state, &headers, side, &id).await?;
        let url = match p.invoice_url.clone().filter(|u| u.starts_with("https://")) {
            Some(url) => Some(url),
            None => match pro_billing::build(&p.provider, &state.live()) {
                Some(provider) => provider.invoice_url(&p.provider_payment_id).await?,
                None => None,
            },
        };
        match url {
            Some(url) => Ok(reply::redirect(&url)),
            None => Err(ProError::Unavailable(format!(
                "{} has no invoice for this payment yet. Under “Manage payment” you can enter your billing address there, and then download it.", capital(&p.provider)))),
        }
    }.await)
}

/// Who invoices are made out to, on the Billing screen.
pub fn details_form(account: &Account) -> String {
    let to = account.billed_to();
    format!(
        r#"{}<form method="post" action="/dashboard/billing/details"><div class="card padded"><div class="grid2">{}{}{}{}</div>{}<button class="btn" type="submit">Save</button></div></form>"#,
        view::section("Your details on receipts"),
        view::field("name", "Name", "text", &to.name, None, true),
        view::field("company", "Company, if it is for one", "text", &to.company, None, false),
        view::field("country", "Country", "text", &to.country, None, false),
        view::field("tax_id", "Tax or VAT number", "text", &to.tax_id, None, false),
        view::area("address", "Address", &to.address, 3, "Used from the next payment on, and on earlier ones made before you filled this in."),
    )
}

/// `POST /dashboard/billing/details`.
pub async fn save_details(State(state): State<AppState>, headers: HeaderMap, body: String) -> Response {
    let back = "/dashboard/billing";
    reply::or_redirect(back, &state.chrome(&headers), async {
        auth::require_same_origin(&headers, &state.config.host())?;
        let account = auth::account(&state, &headers, pro_core::Need::Money).await?;
        let form = Fields::parse(&body);
        let line = |k: &str, most: usize| form.get(k).chars().filter(|c| !c.is_control()).take(most).collect::<String>();
        let to = BilledTo {
            name: line("name", 120),
            company: line("company", 120),
            address: form.raw("address").lines().map(str::trim).filter(|l| !l.is_empty()).take(5).map(|l| l.chars().take(100).collect::<String>()).collect::<Vec<_>>().join("\n"),
            country: line("country", 80),
            tax_id: line("tax_id", 60),
        };
        pro_db::accounts::set_billed_to(&state.db, &account.id, &to).await?;
        pro_db::audit::record(&state.db, &account.actor(), "account.billing_details", None, Some(&account.id), json!({})).await;
        Ok(redirect_with(back, Flash::ok("Saved.")))
    }.await)
}
