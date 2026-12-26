//! Polar hosted checkout, customer sessions, and subscription webhooks.
use pro_core::{Plan, ProError, Result, Subscription};
use reqwest::Method;
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::{json, Value};
use std::time::Duration;

use pro_db::payments::New;

use crate::{
    cents, moment, words, Money,
    signature, BillingEvent, Checkout, CheckoutRequest, Provider, SubscriptionState, WebhookHeaders,
};

pub struct Polar {
    access_token: String,
    webhook_secret: String,
    pub(crate) api: String,
}

impl Polar {
    pub fn new(access_token: String, webhook_secret: String, sandbox: bool) -> Self {
        Self {
            access_token,
            webhook_secret,
            api: if sandbox {
                "https://sandbox-api.polar.sh/v1".into()
            } else {
                "https://api.polar.sh/v1".into()
            },
        }
    }

    async fn request<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: Value,
    ) -> Result<T> {
        let request = |b: reqwest::RequestBuilder| if body.is_null() { b } else { b.json(&body) };
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(20))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(ProError::internal)?;
        let response = request(client.request(method, format!("{}{path}", self.api)).bearer_auth(&self.access_token))
            .send()
            .await
            .map_err(|e| ProError::Unavailable(format!("Could not reach Polar: {e}")))?;

        let status = response.status();
        if !status.is_success() {
            tracing::warn!(%status, "Polar rejected a billing request");
            return Err(ProError::Unavailable(format!(
                "Polar rejected the billing request ({status})."
            )));
        }

        response.json().await.map_err(|e| {
            ProError::Unavailable(format!(
                "Polar returned an unexpected billing response: {e}"
            ))
        })
    }
}

/// The name of a product as it is sold, without what it is.
fn order_of(data: &Value) -> Option<crate::Order> {
    Some(crate::Order {
        id: words(&data["id"])?,
        product: words(&data["product"]["name"])?,
        email: words(&data["customer"]["email"]).unwrap_or_default().to_lowercase(),
    })
}

impl Polar {
    /// What somebody bought once, going by their email address, and did not
    /// give back.
    pub async fn orders_of(&self, email: &str) -> Result<Vec<crate::Order>> {
        let q = percent_encoding::utf8_percent_encode(email, percent_encoding::NON_ALPHANUMERIC);
        let people: Value = self.request(Method::GET, &format!("/customers/?email={q}&limit=10"), Value::Null).await?;
        let mut out = Vec::new();
        for id in people["items"].as_array().into_iter().flatten().filter_map(|c| c["id"].as_str()) {
            let id = percent_encoding::utf8_percent_encode(id, PATH_ID);
            let orders: Value = self.request(Method::GET, &format!("/orders/?customer_id={id}&limit=100"), Value::Null).await?;
            out.extend(orders["items"].as_array().into_iter().flatten().filter(|o| {
                o["subscription_id"].is_null() && o["paid"].as_bool() != Some(false) && cents(&o["refunded_amount"]) == 0
            }).filter_map(order_of));
        }
        Ok(out)
    }
}

/// A webhook about something bought once: the order, and whether the money
/// went back. `None` for anything else.
pub fn single_order(body: &Value) -> Option<(crate::Order, bool)> {
    let back = match body["type"].as_str()? {
        "order.paid" => false,
        "order.refunded" => true,
        _ => return None,
    };
    let data = &body["data"];
    data["subscription_id"].is_null().then(|| order_of(data)).flatten().map(|o| (o, back))
}

const PATH_ID: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC.remove(b'-');

fn product_id(plan: &Plan) -> Result<&str> {
    plan.price_id("polar").ok_or_else(|| {
        ProError::Config(format!(
            "plan {:?} has no Polar product ID — set plans[].priceIds.polar",
            plan.slug
        ))
    })
}

fn subscription_path(subscription: &Subscription) -> Result<String> {
    let id = subscription
        .provider_subscription_id
        .as_deref()
        .ok_or_else(|| ProError::BadRequest("This subscription has no Polar ID.".into()))?;
    let id = percent_encoding::utf8_percent_encode(id, PATH_ID);
    Ok(format!("/subscriptions/{id}"))
}

#[derive(Deserialize)]
struct CheckoutSession {
    url: String,
}

#[derive(Deserialize)]
struct CustomerSession {
    customer_portal_url: String,
}

#[derive(Deserialize)]
struct Cancellation {
    cancel_at_period_end: bool,
}

#[async_trait::async_trait]
impl Provider for Polar {
    fn name(&self) -> &'static str {
        "polar"
    }

    async fn create_checkout(&self, req: CheckoutRequest<'_>) -> Result<Checkout> {
        let mut body = json!({
            "products": [product_id(req.plan)?],
            "external_customer_id": req.account_id,
            "customer_email": req.account_email,
            "success_url": req.success_url,
            "return_url": req.cancel_url,
            "allow_trial": req.trial_days > 0,
            // Codes are entered and checked in our own form.
            "allow_discount_codes": false,
        });
        if let Some(tenant_id) = req.tenant_id {
            body["metadata"] = json!({ "tenant_id": tenant_id });
        }
        if let Some((code, id)) = req.coupon {
            body["discount_id"] = json!(id);
            body["metadata"]["coupon"] = json!(code);
        }
        if req.trial_days > 0 {
            body["trial_interval"] = json!("day");
            body["trial_interval_count"] = json!(req.trial_days);
        }

        let checkout: CheckoutSession = self.request(Method::POST, "/checkouts/", body).await?;
        Ok(Checkout { url: checkout.url })
    }

    fn verify_webhook(&self, body: &[u8], headers: &WebhookHeaders) -> Result<()> {
        signature::verify_polar(body, headers, &self.webhook_secret)
    }

    fn event_id(&self, _body: &Value, headers: &WebhookHeaders) -> String {
        headers.webhook_id.clone().unwrap_or_default()
    }

    fn interpret(&self, body: &Value, catalogue: &[Plan]) -> Result<BillingEvent> {
        let event_type = body["type"]
            .as_str()
            .ok_or_else(|| ProError::BadRequest("Polar webhook has no event type".into()))?;
        let ignored = || BillingEvent::Ignored {
            event_type: event_type.into(),
        };
        if !matches!(
            event_type,
            "subscription.created"
                | "subscription.updated"
                | "subscription.active"
                | "subscription.canceled"
                | "subscription.uncanceled"
                | "subscription.revoked"
                | "subscription.past_due"
        ) {
            return Ok(ignored());
        }

        let data = &body["data"];
        let raw_status = data["status"].as_str().unwrap_or_default();
        // An incomplete first payment never opens a site or starts dunning.
        if matches!(raw_status, "incomplete" | "incomplete_expired") {
            return Ok(ignored());
        }
        let status = crate::normalise_status("polar", raw_status).ok_or_else(|| {
            ProError::BadRequest(format!(
                "Unrecognised Polar subscription status {raw_status:?}"
            ))
        })?;

        let id = data["id"]
            .as_str()
            .filter(|id| !id.is_empty())
            .ok_or_else(|| ProError::BadRequest("Polar webhook has no subscription ID".into()))?;
        let plan_slug = data["product_id"]
            .as_str()
            .and_then(|id| crate::plan_for_price(catalogue, "polar", id))
            .map(|p| p.slug.clone());
        let read_date = |field: &str| {
            data[field]
                .as_str()
                .and_then(pro_core::parse_iso)
                .map(|date| date.format("%Y-%m-%dT%H:%M:%SZ").to_string())
        };
        let provider_version = data["modified_at"]
            .as_str()
            .or_else(|| data["created_at"].as_str())
            .or_else(|| body["timestamp"].as_str())
            .and_then(pro_core::parse_iso)
            .map(|date| date.format("%Y-%m-%dT%H:%M:%S%.6fZ").to_string());

        Ok(BillingEvent::SubscriptionChanged(SubscriptionState {
            provider_subscription_id: id.into(),
            provider_customer_id: data["customer_id"].as_str().map(str::to_owned),
            status: status.into(),
            plan_slug,
            current_period_start: read_date("current_period_start"),
            current_period_end: read_date("current_period_end"),
            trial_ends_at: read_date("trial_end"),
            cancel_at_period_end: data["cancel_at_period_end"].as_bool(),
            canceled_at: read_date("canceled_at"),
            account_id: data
                .pointer("/customer/external_id")
                .and_then(Value::as_str)
                .map(str::to_owned),
            tenant_id: data
                .pointer("/metadata/tenant_id")
                .and_then(Value::as_str)
                .map(str::to_owned),
            provider_version,
            amount: data["amount"].as_i64(),
            currency: words(&data["currency"]),
            interval: crate::every(&data["recurring_interval"]),
            coupon: words(&data["metadata"]["coupon"]),
        }))
    }

    fn money(&self, body: &Value) -> Option<Money> {
        let refund = match body["type"].as_str()? {
            "order.paid" => false,
            "order.refunded" => true,
            _ => return None,
        };
        let data = &body["data"];
        let (amount, tax) = if refund {
            let tax = cents(&data["refunded_tax_amount"]);
            (cents(&data["refunded_amount"]) + tax, tax)
        } else {
            // `amount` is what older messages called the total before tax.
            let tax = cents(&data["tax_amount"]);
            let total = data.get("total_amount").map(cents).unwrap_or_else(|| cents(&data["amount"]) + tax);
            (total, tax)
        };
        Some(Money {
            payment: New {
                provider_payment_id: words(&data["id"])?,
                provider_subscription_id: words(&data["subscription_id"]),
                refund,
                paid: true,
                amount,
                tax,
                discount: if refund { 0 } else { cents(&data["discount_amount"]) },
                currency: words(&data["currency"]).unwrap_or_else(|| "usd".into()),
                invoice_number: words(&data["invoice_number"]),
                invoice_url: None,
                paid_at: moment(if refund { &data["modified_at"] } else { &data["created_at"] }),
            },
            account_id: words(&data["customer"]["external_id"]),
            tenant_id: words(&data["metadata"]["tenant_id"]),
            provider_customer_id: words(&data["customer_id"]),
        })
    }

    async fn management_url(&self, subscription: &Subscription) -> Result<Option<String>> {
        let body = match subscription.provider_customer_id.as_deref() {
            Some(id) => json!({ "customer_id": id }),
            None => json!({ "external_customer_id": subscription.account_id }),
        };
        let session: CustomerSession = self
            .request(Method::POST, "/customer-sessions/", body)
            .await?;
        Ok(Some(session.customer_portal_url))
    }

    async fn change_plan(&self, subscription: &Subscription, plan: &Plan) -> Result<()> {
        let _: Value = self
            .request(
                Method::PATCH,
                &subscription_path(subscription)?,
                json!({
                    "product_id": product_id(plan)?,
                }),
            )
            .await?;
        Ok(())
    }

    async fn make_discount(&self, d: &crate::Discount) -> Result<String> {
        let mut body = json!({"name": d.name});
        match d.percent {
            Some(p) => { body["type"] = json!("percentage"); body["basis_points"] = json!(p * 100); }
            None => { body["type"] = json!("fixed"); body["amount"] = json!(d.amount); body["currency"] = json!(d.currency.to_lowercase()); }
        }
        match d.payments {
            None => body["duration"] = json!("forever"),
            Some(1) => body["duration"] = json!("once"),
            Some(n) => { body["duration"] = json!("repeating"); body["duration_in_months"] = json!(n); }
        }
        if let Some(n) = d.max_uses { body["max_redemptions"] = json!(n); }
        if let Some(at) = &d.ends_at { body["ends_at"] = json!(at); }
        let made: Value = self.request(Method::POST, "/discounts/", body).await?;
        words(&made["id"]).ok_or_else(|| ProError::Unavailable("Polar did not say what the discount is called.".into()))
    }

    /// Polar draws an invoice the first time somebody asks for it.
    async fn invoice_url(&self, payment_id: &str) -> Result<Option<String>> {
        let path = format!("/orders/{}/invoice", percent_encoding::utf8_percent_encode(payment_id, PATH_ID));
        for wait in [0, 700, 1500, 2500] {
            if wait == 700 {
                let _: Result<Value> = self.request(Method::POST, &path, Value::Null).await;
            }
            tokio::time::sleep(Duration::from_millis(wait)).await;
            if let Ok(answer) = self.request::<Value>(Method::GET, &path, Value::Null).await {
                if let Some(url) = words(&answer["url"]).filter(|u| u.starts_with("https://")) {
                    return Ok(Some(url));
                }
            }
        }
        Ok(None)
    }

    async fn cancel_subscription(&self, subscription: &Subscription) -> Result<bool> {
        let response: Cancellation = self
            .request(
                Method::PATCH,
                &subscription_path(subscription)?,
                json!({
                    "cancel_at_period_end": true,
                }),
            )
            .await?;
        if !response.cancel_at_period_end {
            return Err(ProError::Unavailable(
                "Polar did not confirm scheduled cancellation.".into(),
            ));
        }
        Ok(true)
    }
}
