//! Selling, from the button to the site, at every provider.
//!
//! The providers' APIs are played by a small server that answers the way
//! their documentation says and remembers what it was asked. Their messages
//! are signed as they sign them and go through the real router. What this
//! cannot show is whether a real account is set up right: that takes a payment
//! in each provider's test mode.
use axum::body::Body;
use axum::extract::Request as Asked;
use axum::http::{header, Method, Request, StatusCode};
use axum::response::IntoResponse;
use pro_core::{Config, Tenant, TenantStatus};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tower::ServiceExt;

const HOST: &str = "localhost:8080";
const SECRET: &str = "a-signing-secret";

type Calls = Arc<Mutex<Vec<(String, String)>>>;

/// Every provider's API under its own name.
async fn stand_in() -> (String, Calls) {
    let calls: Calls = Default::default();
    let kept = calls.clone();
    let app = axum::Router::new().fallback(move |req: Asked| {
        let kept = kept.clone();
        async move {
            let (parts, body) = req.into_parts();
            let body = String::from_utf8(axum::body::to_bytes(body, 1 << 20).await.unwrap().to_vec()).unwrap();
            let path = parts.uri.path_and_query().unwrap().to_string();
            kept.lock().unwrap().push((format!("{} {path}", parts.method), body));
            let post = parts.method == Method::POST;
            let answer = match path.split('?').next().unwrap() {
                "/stripe/checkout/sessions" => json!({"url": "https://checkout.stripe.example/pay"}),
                "/stripe/coupons" => json!({"id": "co_1"}),
                p if p.starts_with("/stripe/subscriptions/") => json!({"cancel_at_period_end": post, "items": {"data": [{"id": "si_1"}]}}),
                "/paddle/transactions" => json!({"data": {"checkout": {"url": "http://localhost:8080/checkout/paddle?_ptxn=txn_1"}}}),
                "/paddle/discounts" => json!({"data": {"id": "dsc_1"}}),
                p if p.starts_with("/paddle/subscriptions/") => json!({"data": {"scheduled_change": {"action": "cancel"}}}),
                "/polar/checkouts/" => json!({"url": "https://polar.example/pay"}),
                "/polar/discounts/" => json!({"id": "dis_1"}),
                "/polar/customers/" => json!({"items": [{"id": "cus-9"}]}),
                "/polar/orders/" => json!({"items": [
                    {"id": "o1", "paid": true, "subscription_id": null, "refunded_amount": 0, "product": {"name": "Halogen"}, "customer": {"email": "b@example.com"}},
                    {"id": "o2", "paid": true, "subscription_id": null, "refunded_amount": 900, "product": {"name": "Trug"}, "customer": {"email": "b@example.com"}},
                    {"id": "o3", "paid": true, "subscription_id": "s", "product": {"name": "Cassis"}, "customer": {"email": "b@example.com"}},
                ]}),
                p if p.starts_with("/polar/subscriptions/") => json!({"cancel_at_period_end": true}),
                _ => return StatusCode::NOT_FOUND.into_response(),
            };
            axum::Json(answer).into_response()
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (at, calls)
}

struct Shop {
    state: pro_web::AppState,
    provider: &'static str,
    calls: Calls,
    account: pro_core::Account,
    cookie: String,
    site: Tenant,
    sent: Mutex<i64>,
    dir: std::path::PathBuf,
}

impl Drop for Shop {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn theme(dir: &std::path::Path, slug: &str) {
    std::fs::create_dir_all(dir.join(slug)).unwrap();
    std::fs::write(dir.join(slug).join("package.json"), format!(r#"{{"name":"{slug}","version":"1.0.0"}}"#)).unwrap();
}

/// A platform that sells through one provider, with a customer on a trial.
async fn shop(provider: &'static str) -> Shop {
    let (api, calls) = stand_in().await;
    let dir = std::env::temp_dir().join(format!("pro-selling-{}", pro_core::ids::object_id()));
    for t in ["halogen", "trug", "plain"] {
        theme(&dir.join("themes"), t);
    }
    // The CMS, as far as its list of themes goes.
    let cms = dir.join("vuuut");
    std::fs::write(&cms, "#!/bin/sh\necho '{\"themes\":[{\"slug\":\"halogen\",\"name\":\"Halogen\",\"kind\":\"Eyewear store\",\"price\":149},{\"slug\":\"trug\",\"name\":\"Trug\",\"kind\":\"Grocery store\",\"price\":149},{\"slug\":\"plain\",\"name\":\"Plain\",\"kind\":\"Blog\",\"price\":0}]}'\n").unwrap();
    std::fs::set_permissions(&cms, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let mut config: Config = serde_json::from_value(json!({
        "url": format!("http://{HOST}"),
        "subdomainBase": "localhost",
        "paths": { "vuuutBinary": cms.to_str().unwrap(), "themeSource": dir.join("themes").to_str().unwrap(), "dataDir": dir.join("data").to_str().unwrap() },
        "ssl": { "enabled": false },
        "mail": { "transport": "log" },
        "billing": {
            "provider": provider, "testApi": api, "dunningGraceDays": 14,
            "stripe": {"secretKey": "sk_test", "webhookSecret": SECRET},
            "paddle": {"apiKey": "pdl", "webhookSecret": SECRET, "clientToken": "test_abc", "sandbox": true},
            "polar": {"accessToken": "polar_oat", "webhookSecret": SECRET},
            "gumroad": {"accessToken": "gum", "pingToken": SECRET},
        },
    }))
    .unwrap();
    config.plans = pro_core::plans::default_plans();
    for p in &mut config.plans {
        for name in ["stripe", "paddle", "polar", "gumroad"] {
            p.price_ids.insert(name.into(), format!("{}-at-{name}", p.slug));
        }
    }
    let config = Arc::new(config);
    let db = pro_db::pool::open_in_memory().await.unwrap();
    let settings = Arc::new(pro_db::SettingsStore::load(&db, config.clone()).await.unwrap());
    let supervisor = Arc::new(pro_supervisor::Supervisor::new(config.clone()).unwrap());
    let state = pro_web::AppState {
        hosts: Arc::new(pro_proxy::Router::new(config.host(), config.subdomain_base.clone())),
        db, config, settings, supervisor,
        forwarder: pro_proxy::Forwarder::new(),
        throttle: Default::default(),
        proxies: Default::default(),
        certs: Default::default(),
        metering: Default::default(),
        tools: Default::default(),
        role: Default::default(),
    };
    let hash = pro_db::accounts::hash_password("a-long-enough-password").unwrap();
    let account = pro_db::accounts::create(&state.db, "b@example.com", "Bea Buyer", &hash).await.unwrap();
    pro_db::accounts::mark_verified(&state.db, &account.id).await.unwrap();
    let mut s = Shop { state, provider, calls, account, cookie: String::new(), site: seed_none(), sent: Mutex::new(0), dir };
    let (_, headers, _) = s.ask("POST", "/dashboard/signin", "email=b@example.com&password=a-long-enough-password").await;
    s.cookie = headers[header::SET_COOKIE].to_str().unwrap().split(';').next().unwrap().to_string();
    s.site = s.new_site("beas").await;
    pro_db::subscriptions::upsert(&s.state.db, pro_db::subscriptions::Upsert {
        account_id: &s.account.id, tenant_id: Some(&s.site.id), plan_slug: Some("starter"), provider: "manual", status: Some("trialing"),
        trial_ends_at: Some(&pro_core::days_from_now(10)), ..Default::default()
    }).await.unwrap();
    s
}

fn seed_none() -> Tenant {
    serde_json::from_value(json!({
        "id": "", "slug": "", "name": "", "account_id": "", "plan_slug": "", "status": "active", "port": 1, "period_start": "", "created_at": "", "updated_at": "",
        "storage_bytes": 0, "billing_mode": "subscription", "always_on": false, "noindex": false, "labels": "", "theme": "", "setup": "", "storage_warned": 0,
    }))
    .unwrap()
}

impl Shop {
    async fn new_site(&self, slug: &str) -> Tenant {
        let t = pro_db::tenants::create(&self.state.db, &self.account.id, slug, "Bea's site", "starter", &pro_core::now_iso(), 21_000, 28_999).await.unwrap();
        pro_db::tenants::set_status(&self.state.db, &t.id, TenantStatus::Active).await.unwrap();
        let dir = self.state.config.tenant_dir(&t.id);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(format!("config.{}.json", self.state.config.tenants.env)), r#"{"url":"http://x.localhost","hostSettings":{}}"#).unwrap();
        pro_db::tenants::get(&self.state.db, &t.id).await.unwrap()
    }

    async fn ask(&self, method: &str, path: &str, form: &str) -> (StatusCode, axum::http::HeaderMap, String) {
        self.ask_as(&self.cookie, method, path, form).await
    }

    async fn ask_as(&self, cookie: &str, method: &str, path: &str, form: &str) -> (StatusCode, axum::http::HeaderMap, String) {
        let request = Request::builder().method(method).uri(path).header(header::HOST, HOST).header("origin", format!("http://{HOST}"))
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded").header(header::COOKIE, cookie).body(Body::from(form.to_string())).unwrap();
        self.run(request).await
    }

    async fn run(&self, request: Request<Body>) -> (StatusCode, axum::http::HeaderMap, String) {
        let response = pro_web::entry(self.state.clone()).oneshot(request).await.unwrap();
        let (status, headers) = (response.status(), response.headers().clone());
        let bytes = axum::body::to_bytes(response.into_body(), 4 << 20).await.unwrap();
        (status, headers, String::from_utf8_lossy(&bytes).to_string())
    }

    /// Where a form leads, readable.
    async fn post(&self, path: &str, form: &str) -> String {
        let (status, headers, body) = self.ask("POST", path, form).await;
        // To another site it goes by a page: a browser refuses a form that is
        // redirected away from this one.
        if let Some(at) = body.split(r#"http-equiv="refresh" content="0;url="#).nth(1).filter(|_| status == StatusCode::OK) {
            return at.split('"').next().unwrap().replace("&amp;", "&");
        }
        assert_eq!(status, StatusCode::SEE_OTHER, "{path}: {body}");
        percent(headers[header::LOCATION].to_str().unwrap())
    }

    fn last_call(&self, starts: &str) -> String {
        self.calls.lock().unwrap().iter().rev().find(|(c, _)| c.starts_with(starts)).unwrap_or_else(|| panic!("{} was not asked {starts}", self.provider)).1.clone()
    }

    async fn deliver(&self, body: Vec<u8>, kind: &str) -> String {
        use hmac::{Hmac, Mac};
        let now = chrono::Utc::now().timestamp();
        let mac = |signed: Vec<u8>| {
            let mut m = Hmac::<sha2::Sha256>::new_from_slice(SECRET.as_bytes()).unwrap();
            m.update(&signed);
            m.finalize().into_bytes().to_vec()
        };
        let n = { let mut n = self.sent.lock().unwrap(); *n += 1; *n };
        let id = format!("wh_{n}");
        let with = |sep: String| [sep.into_bytes(), body.clone()].concat();
        let mut r = Request::builder().method("POST").header(header::HOST, HOST).header(header::CONTENT_TYPE, kind);
        r = match self.provider {
            "stripe" => r.uri("/webhooks/stripe").header("stripe-signature", format!("t={now},v1={}", hex::encode(mac(with(format!("{now}.")))))),
            "paddle" => r.uri("/webhooks/paddle").header("paddle-signature", format!("ts={now};h1={}", hex::encode(mac(with(format!("{now}:")))))),
            "polar" => {
                use base64::{engine::general_purpose::STANDARD, Engine};
                r.uri("/webhooks/polar").header("webhook-id", &id).header("webhook-timestamp", now.to_string())
                    .header("webhook-signature", format!("v1,{}", STANDARD.encode(mac(with(format!("{id}.{now}."))))))
            }
            _ => r.uri(format!("/webhooks/gumroad?token={SECRET}")),
        };
        let (status, _, body) = self.run(r.body(Body::from(body)).unwrap()).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(body.contains(r#""status":"ok""#), "{}: {body}", self.provider);
        body
    }

    /// The message a provider sends about the subscription `id`.
    async fn says(&self, what: Say, id: &str, site: &str, product: &str) -> String {
        let n = *self.sent.lock().unwrap();
        let (cents, every) = price(product);
        let price_id = format!("{product}-at-{}", self.provider);
        let (account, soon) = (self.account.id.as_str(), pro_core::days_from_now(30));
        let state = match what { Say::Ended => "canceled", Say::Trial => "trialing", _ => "active" };
        let ending = what == Say::Ending;
        let body = match self.provider {
            "stripe" => {
                let meta = json!({"account_id": account, "tenant_id": site, "plan_slug": "starter", "coupon": "SPRING20"});
                let (kind, object) = match what {
                    Say::Paid | Say::Failed => (if what == Say::Paid { "invoice.payment_succeeded" } else { "invoice.payment_failed" },
                        json!({"id": format!("in_{id}_{n}"), "subscription": id, "amount_paid": cents, "amount_due": cents, "currency": "usd", "number": "A-1", "hosted_invoice_url": "https://stripe.example/i"})),
                    Say::Back => ("charge.refunded", json!({"id": format!("ch_{id}"), "amount_refunded": cents, "currency": "usd", "customer": "cus_1"})),
                    _ => (if what == Say::Ended { "customer.subscription.deleted" } else { "customer.subscription.updated" },
                        json!({"id": id, "status": state, "customer": "cus_1", "cancel_at_period_end": ending, "metadata": meta,
                            "items": {"data": [{"price": {"id": price_id, "unit_amount": cents, "currency": "usd", "recurring": {"interval": every}}}]}})),
                };
                json!({"id": format!("evt_{n}"), "type": kind, "created": chrono::Utc::now().timestamp(), "data": {"object": object}})
            }
            "paddle" => {
                let meta = json!({"account_id": account, "tenant_id": site, "plan_slug": "starter", "coupon": "SPRING20"});
                let (kind, data) = match what {
                    Say::Paid | Say::Failed => (if what == Say::Paid { "transaction.completed" } else { "transaction.payment_failed" },
                        json!({"id": format!("txn_{id}_{n}"), "subscription_id": id, "currency_code": "USD", "details": {"totals": {"grand_total": cents.to_string(), "tax": "0", "discount": "0"}}})),
                    Say::Back => ("adjustment.updated", json!({"id": format!("adj_{id}"), "action": "refund", "status": "approved", "subscription_id": id, "currency_code": "USD", "totals": {"total": cents.to_string(), "tax": "0"}})),
                    _ => (if what == Say::Ended { "subscription.canceled" } else { "subscription.updated" },
                        json!({"id": id, "status": state, "customer_id": "ctm_1", "custom_data": meta, "scheduled_change": if ending { json!({"action": "cancel"}) } else { Value::Null },
                            "billing_cycle": {"interval": every, "frequency": 1}, "items": [{"price": {"id": price_id, "unit_price": {"amount": cents.to_string(), "currency_code": "USD"}}}]})),
                };
                json!({"event_id": format!("evt_{n}"), "event_type": kind, "occurred_at": pro_core::now_iso(), "data": data})
            }
            "polar" => {
                let customer = json!({"id": "cus-1", "external_id": account, "email": "b@example.com"});
                let (kind, data) = match what {
                    Say::Paid => ("order.paid", json!({"id": format!("ord-{id}-{n}"), "subscription_id": id, "total_amount": cents, "tax_amount": 0, "currency": "usd", "customer": customer, "created_at": pro_core::now_iso()})),
                    Say::Back => ("order.refunded", json!({"id": format!("ord-{id}"), "subscription_id": id, "refunded_amount": cents, "refunded_tax_amount": 0, "currency": "usd", "customer": customer})),
                    // Polar says it with the subscription itself.
                    _ => ("subscription.updated", json!({"id": id, "status": if what == Say::Failed { "past_due" } else { state }, "customer_id": "cus-1", "customer": customer,
                        "product_id": price_id, "amount": cents, "currency": "usd", "recurring_interval": every, "cancel_at_period_end": ending,
                        "metadata": {"tenant_id": site, "coupon": "SPRING20"}, "modified_at": chrono::Utc::now().to_rfc3339(), "current_period_end": soon,
                        "trial_end": if what == Say::Trial { json!(soon) } else { Value::Null }})),
                };
                json!({"type": kind, "timestamp": pro_core::now_iso(), "data": data})
            }
            _ => {
                let who = format!("subscription_id={id}&url_params%5Baccount_id%5D={account}&url_params%5Btenant_id%5D={site}&url_params%5Bcoupon%5D=SPRING20");
                let sale = format!("sale_id=sale-{id}-{n}&price={cents}&currency=usd&product_permalink={price_id}&recurrence={every}ly&sale_timestamp={}", pro_core::now_iso());
                let body = match what {
                    Say::Ending => format!("{who}&cancelled_at={}", pro_core::now_iso()),
                    Say::Ended => format!("{who}&ended_at={}&ended_reason=cancelled", pro_core::now_iso()),
                    Say::Failed => format!("{who}&resource_name=dispute&sale_id=late-{n}"),
                    Say::Back => format!("{who}&{sale}&resource_name=refund"),
                    _ => format!("{who}&{sale}"),
                };
                return self.deliver(body.into_bytes(), "application/x-www-form-urlencoded").await;
            }
        };
        self.deliver(serde_json::to_vec(&body).unwrap(), "application/json").await
    }

    async fn now(&self) -> (Tenant, pro_core::Subscription) {
        (pro_db::tenants::get(&self.state.db, &self.site.id).await.unwrap(), pro_db::subscriptions::for_tenant(&self.state.db, &self.site.id).await.unwrap().unwrap())
    }

    async fn limit(&self, name: &str) -> Value {
        let body = pro_provision::config_file::read(&self.state.config.tenant_dir(&self.site.id), &self.state.config.tenants.env).await.unwrap();
        body["hostSettings"]["limits"][name].clone()
    }

    async fn sell(&self, extras: Value) {
        self.state.settings.save(&self.state.db, &[("billing.extras".into(), Some(extras))], pro_core::StaffRole::Owner, "test").await.unwrap();
    }

    fn extra(&self, slug: &str, kind: &str, amount: i64) -> Value {
        json!({"slug": slug, "name": slug, "kind": kind, "amount": amount, "priceCents": 500, "interval": "month", "currency": "USD", "priceIds": {self.provider: format!("{slug}-at-{}", self.provider)}})
    }

    async fn staff(&self) -> String {
        pro_db::staff::create(&self.state.db, "ops@example.com", "Grace", "a-very-long-operator-password", pro_core::StaffRole::Owner).await.unwrap();
        let (_, headers, _) = self.ask_as("", "POST", "/owner/signin", "email=ops@example.com&password=a-very-long-operator-password").await;
        headers[header::SET_COOKIE].to_str().unwrap().split(';').next().unwrap().to_string()
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Say {
    Active,
    Trial,
    Paid,
    Failed,
    Ending,
    Ended,
    Back,
}

fn price(product: &str) -> (i64, &'static str) {
    match product {
        "starter" => (900, "month"),
        "creator" => (1500, "month"),
        "creator-yearly" => (13200, "year"),
        "business" => (4900, "month"),
        _ => (500, "month"),
    }
}

fn percent(s: &str) -> String {
    let mut out = Vec::new();
    let mut bytes = s.bytes();
    while let Some(b) = bytes.next() {
        out.push(if b == b'%' { u8::from_str_radix(&String::from_utf8(vec![bytes.next().unwrap(), bytes.next().unwrap()]).unwrap(), 16).unwrap() } else { b });
    }
    String::from_utf8(out).unwrap()
}

/// Buy, renew, fail, recover, upgrade, downgrade, cancel, refund, and what is
/// left of the revenue after each.
async fn every_path(provider: &'static str) {
    let s = shop(provider).await;
    let site = s.site.id.clone();
    let revenue = async || pro_web::revenue::monthly(&s.state).await.unwrap().get("USD").copied().unwrap_or(0);
    let change = async |plan: &str| s.post("/dashboard/billing/change", &format!("tenant_id={site}&plan={plan}")).await;

    // ---- buy --------------------------------------------------------------
    let to = change("creator").await;
    assert!(!to.starts_with('/'), "{provider} takes the customer away to pay: {to}");
    match provider {
        "stripe" => assert!(s.last_call("POST /stripe/checkout").contains("creator-at-stripe")),
        "paddle" => {
            let asked = s.last_call("POST /paddle/transactions");
            assert!(asked.contains("creator-at-paddle") && asked.contains("/checkout/paddle?to="), "{asked}");
            let (_, headers, page) = s.ask("GET", "/checkout/paddle?_ptxn=txn_1&to=/dashboard/billing", "").await;
            assert!(page.contains("cdn.paddle.com") && headers["content-security-policy"].to_str().unwrap().contains("https://cdn.paddle.com"));
            assert!(s.ask("GET", "/checkout/paddle.js", "").await.2.contains(r#"token:"test_abc""#));
        }
        "polar" => {
            let asked = s.last_call("POST /polar/checkouts");
            assert!(asked.contains("creator-at-polar") && asked.contains(r#""trial_interval_count":9"#), "the rest of the trial, not another one: {asked}");
        }
        _ => assert!(to.contains("creator-at-gumroad") && to.contains(&site), "{to}"),
    }
    assert_eq!(s.now().await.0.plan_slug, "starter", "nothing is given before it is paid");
    s.says(Say::Active, "sub1", &site, "creator").await;
    s.says(Say::Paid, "sub1", &site, "creator").await;
    let (t, sub) = s.now().await;
    assert_eq!((t.plan_slug.as_str(), sub.status.as_str(), sub.amount), ("creator", "active", Some(1500)), "{provider}");
    assert_eq!((revenue().await, sub.coupon.as_deref()), (1500, Some("SPRING20")));
    assert_eq!(s.limit("staff").await["max"], 7);

    // ---- renew ------------------------------------------------------------
    s.says(Say::Paid, "sub1", &site, "creator").await;
    let paid = pro_db::payments::for_account(&s.state.db, &s.account.id).await.unwrap();
    // A sale at Gumroad starts the subscription and is a payment at once.
    assert_eq!(paid.len(), if provider == "gumroad" { 3 } else { 2 }, "{provider}");

    // ---- fail, and recover ------------------------------------------------
    s.says(Say::Failed, "sub1", &site, "creator").await;
    let (t, sub) = s.now().await;
    assert_eq!((t.status, sub.status.as_str()), (TenantStatus::Active, "past_due"), "{provider}: the site stays up");
    assert_eq!(revenue().await, 1500, "late is not lost");
    // Nothing for longer than the grace period: closed, and open again when it is paid.
    sqlx::query("UPDATE subscriptions SET past_due_since = '2020-01-01T00:00:00Z' WHERE id = ?").bind(&sub.id).execute(&s.state.db).await.unwrap();
    pro_web::worker::housekeeping_pass(&s.state).await.unwrap();
    assert_eq!(s.now().await.0.status, TenantStatus::Suspended, "{provider}");
    s.says(if provider == "polar" { Say::Active } else { Say::Paid }, "sub1", &site, "creator").await;
    let (t, sub) = s.now().await;
    assert_eq!((t.status, sub.status.as_str(), t.plan_slug.as_str()), (TenantStatus::Active, "active", "creator"), "{provider}");

    // ---- up, and down -----------------------------------------------------
    for (plan, staff) in [("business", Value::Null), ("creator-yearly", json!(7)), ("starter", json!(3))] {
        let to = change(plan).await;
        match provider {
            "gumroad" => assert!(to.contains("err=") && to.contains("receipt"), "{to}"),
            _ => assert!(to.contains("ok=Your plan is being changed"), "{provider}: {to}"),
        }
        let price = format!("{plan}-at-{provider}");
        match provider {
            "stripe" => assert!(s.last_call("POST /stripe/subscriptions/sub1").contains(&format!("si_1&items%5B0%5D%5Bprice%5D={price}"))),
            "paddle" => assert!(s.last_call("PATCH /paddle/subscriptions/sub1").contains(&price)),
            "polar" => assert!(s.last_call("PATCH /polar/subscriptions/sub1").contains(&price)),
            _ => {}
        }
        s.says(Say::Active, "sub1", &site, plan).await;
        let (t, sub) = s.now().await;
        assert_eq!((t.plan_slug.as_str(), sub.plan_slug.as_str()), (plan, plan), "{provider}");
        assert_eq!(s.limit("staff").await["max"], staff, "{provider} {plan}");
        assert_eq!(revenue().await, match plan { "business" => 4900, "starter" => 900, _ => 1100 });
    }
    let subs = pro_db::subscriptions::list_for_account(&s.state.db, &s.account.id).await.unwrap();
    assert_eq!(subs.iter().filter(|x| x.provider != "manual").count(), 1, "one subscription all along, never two");

    // ---- cancel -----------------------------------------------------------
    let (_, sub) = s.now().await;
    let to = s.post(&format!("/dashboard/billing/cancel/{}", sub.id), "").await;
    if provider == "gumroad" {
        assert!(to.contains("err="), "{to}");
    } else {
        assert!(to.contains("ok=Your subscription will end"), "{provider}: {to}");
    }
    s.says(Say::Ending, "sub1", &site, "starter").await;
    let (t, sub) = s.now().await;
    assert!(sub.cancel_at_period_end && t.status == TenantStatus::Active, "{provider}: what was paid for is kept");
    s.says(Say::Ended, "sub1", &site, "starter").await;
    let (t, sub) = s.now().await;
    assert_eq!((t.status, sub.is_entitled()), (TenantStatus::Suspended, false), "{provider}");
    assert_eq!(revenue().await, 0);

    // ---- refund -----------------------------------------------------------
    s.says(Say::Back, "sub1", &site, "starter").await;
    let paid = pro_db::payments::for_account(&s.state.db, &s.account.id).await.unwrap();
    let back: Vec<_> = paid.iter().filter(|p| p.is_refund()).collect();
    assert_eq!((back.len(), back[0].amount), (1, 900), "{provider}");
    assert_eq!(s.now().await.0.status, TenantStatus::Suspended, "{provider}: giving money back opens nothing");

    let what: Vec<String> = pro_db::revenue::since(&s.state.db, "").await.unwrap().iter().map(|c| c.what.clone()).collect();
    for w in ["new", "up", "down", "lost"] {
        assert!(what.iter().any(|x| x == w), "{provider}: {w} is missing in {what:?}");
    }
    let owner = s.staff().await;
    let (status, _, page) = s.ask_as(&owner, "GET", "/owner/revenue", "").await;
    assert_eq!(status, StatusCode::OK);
    assert!(page.contains("Trials that went on to pay") && page.contains("Downgraded"));

    // ---- come back --------------------------------------------------------
    assert!(!change("creator").await.starts_with('/'), "{provider}: a new checkout, for there is nothing to change");
    if provider == "polar" {
        assert!(s.last_call("POST /polar/checkouts").contains(r#""allow_trial":false"#), "no second trial");
    }
    s.says(Say::Active, "sub2", &site, "creator").await;
    let (t, _) = s.now().await;
    assert_eq!((t.status, t.plan_slug.as_str(), revenue().await), (TenantStatus::Active, "creator", 1500), "{provider}");
}

#[tokio::test]
async fn every_billing_path_at_polar() {
    every_path("polar").await;
}
#[tokio::test]
async fn every_billing_path_at_stripe() {
    every_path("stripe").await;
}
#[tokio::test]
async fn every_billing_path_at_paddle() {
    every_path("paddle").await;
}
#[tokio::test]
async fn every_billing_path_at_gumroad() {
    every_path("gumroad").await;
}

/// More storage is a payment of its own, adds to the plan, and never decides
/// whether the site is up.
#[tokio::test]
async fn an_extra_is_bought_added_and_ends() {
    for provider in ["polar", "stripe", "paddle"] {
        let s = shop(provider).await;
        let site = s.site.id.clone();
        s.sell(json!([s.extra("storage-10", "storage", 10), s.extra("second", "site", 0)])).await;
        let buy = async || s.post("/dashboard/billing/extras", &format!("tenant_id={site}&extra=storage-10")).await;
        assert!(buy().await.contains("Start paying for the plan first"), "not on a trial");
        s.says(Say::Active, "sub1", &site, "starter").await;
        assert_eq!(s.limit("storage").await["max"], Value::Null, "the plan was not rewritten yet");

        let (_, _, page) = s.ask("GET", &format!("/dashboard/billing?site={site}"), "").await;
        assert!(page.contains("10 GB more storage for $5 / month"));
        assert!(!buy().await.starts_with('/'));
        s.says(Say::Active, "ext1", &site, "storage-10").await;
        s.says(Say::Paid, "ext1", &site, "storage-10").await;
        assert_eq!(s.limit("storage").await["max"], 15i64 << 30, "{provider}");
        let (t, sub) = s.now().await;
        assert_eq!((t.plan_slug.as_str(), sub.provider_subscription_id.as_deref()), ("starter", Some("sub1")), "{provider}: the plan is as it was");
        assert_eq!(pro_web::revenue::monthly(&s.state).await.unwrap()["USD"], 1400);

        // A larger plan keeps it on top.
        s.says(Say::Active, "sub1", &site, "creator").await;
        assert_eq!(s.limit("storage").await["max"], 25i64 << 30, "{provider}");

        // Cancelled by the customer, and over when the provider says so.
        let row = pro_db::extras::for_tenant(&s.state.db, &site).await.unwrap().remove(0);
        assert!(s.post(&format!("/dashboard/billing/extras/{}/cancel", row.id), "").await.contains("ends"));
        assert_eq!(s.limit("storage").await["max"], 25i64 << 30, "{provider}: paid for until then");
        s.says(Say::Ended, "ext1", &site, "storage-10").await;
        assert_eq!(s.limit("storage").await["max"], 15i64 << 30, "{provider}");
        assert_eq!(s.now().await.0.status, TenantStatus::Active, "{provider}: the site has nothing to do with it");

        // Another, never paid again: it goes, the site stays.
        s.says(Say::Active, "ext2", &site, "storage-10").await;
        s.says(Say::Failed, "ext2", &site, "storage-10").await;
        sqlx::query("UPDATE site_extras SET past_due_since = '2020-01-01T00:00:00Z' WHERE status = 'past_due'").execute(&s.state.db).await.unwrap();
        pro_web::worker::housekeeping_pass(&s.state).await.unwrap();
        assert_eq!((s.limit("storage").await["max"].clone(), s.now().await.0.status), (json!(15i64 << 30), TenantStatus::Active), "{provider}");
    }
}

/// One more site at its own price is on the plan it was made with.
#[tokio::test]
async fn one_more_site_costs_what_the_extra_costs() {
    let s = shop("polar").await;
    s.sell(json!([s.extra("second", "site", 0)])).await;
    assert!(pro_web::selling::further_site(&s.state, &s.account).await.unwrap().is_empty(), "only for those who pay for a site");
    s.says(Say::Active, "sub1", &s.site.id, "creator").await;
    let (_, _, page) = s.ask("GET", "/dashboard/new?start=empty", "").await;
    assert!(page.contains("second (your Creator plan), $5 / month"));

    let other = s.new_site("beas-second").await;
    pro_db::tenants::set_plan(&s.state.db, &other.id, "creator", 1).await.unwrap();
    pro_db::tenants::set_sold_as(&s.state.db, &other.id, Some("second")).await.unwrap();
    pro_db::subscriptions::upsert(&s.state.db, pro_db::subscriptions::Upsert {
        account_id: &s.account.id, tenant_id: Some(&other.id), plan_slug: Some("creator"), provider: "manual", status: Some("trialing"), ..Default::default()
    }).await.unwrap();
    let to = s.post(&format!("/dashboard/sites/{}/pay", other.id), "").await;
    assert!(to.starts_with("https://polar.example"), "{to}");
    assert!(s.last_call("POST /polar/checkouts").contains("second-at-polar"));
    s.says(Say::Active, "sub2", &other.id, "second").await;
    let t = pro_db::tenants::get(&s.state.db, &other.id).await.unwrap();
    let sub = pro_db::subscriptions::for_tenant(&s.state.db, &other.id).await.unwrap().unwrap();
    assert_eq!((t.plan_slug.as_str(), sub.plan_slug.as_str(), sub.amount), ("creator", "creator", Some(500)));
    assert_eq!(pro_web::revenue::monthly(&s.state).await.unwrap()["USD"], 2000);
}

/// A coupon is made at the provider, checked here, and counted.
#[tokio::test]
async fn a_coupon_is_made_at_the_provider_and_used_at_checkout() {
    for (provider, path, needle) in [("polar", "POST /polar/discounts/", "\"basis_points\":2000"), ("stripe", "POST /stripe/coupons", "percent_off=20"), ("paddle", "POST /paddle/discounts", "\"amount\":\"20\"")] {
        let s = shop(provider).await;
        let owner = s.staff().await;
        let make = "code=spring20&off=20&unit=percent&lasts=months&months=3&max_uses=1&plan.creator=1";
        let (_, headers, _) = s.ask_as(&owner, "POST", "/owner/plans/coupons", make).await;
        let said = percent(headers[header::LOCATION].to_str().unwrap());
        assert!(said.contains("SPRING20 takes 20% off for 3 months"), "{said}");
        assert!(s.last_call(path).contains(needle), "{}", s.last_call(path));
        let (_, _, page) = s.ask("GET", "/dashboard/billing", "").await;
        assert!(page.contains(r#"name="coupon""#));

        let buy = async |plan: &str, code: &str| s.post("/dashboard/billing/change", &format!("tenant_id={}&plan={plan}&coupon={code}", s.site.id)).await;
        assert!(buy("creator", "nope").await.contains("There is no such coupon"));
        assert!(buy("business", "SPRING20").await.contains("for another plan"));
        assert!(!buy("creator", "+spring20+").await.starts_with('/'));
        let asked = s.last_call(match provider { "polar" => "POST /polar/checkouts", "stripe" => "POST /stripe/checkout", _ => "POST /paddle/transactions" });
        assert!(asked.contains(match provider { "polar" => "dis_1", "stripe" => "co_1", _ => "dsc_1" }), "{asked}");
        s.says(Say::Active, "sub1", &s.site.id, "creator").await;
        assert_eq!(pro_db::coupons::uses(&s.state.db).await.unwrap()["SPRING20"], 1);
        let c = pro_db::coupons::find(&s.state.db, "SPRING20").await.unwrap().unwrap();
        assert!(c.refusal("creator", 1).unwrap().contains("used up"));
    }
}

/// A paid theme comes with a plan, or from the shop.
#[tokio::test]
async fn a_theme_from_the_shop_is_found_and_given_back() {
    let s = shop("polar").await;
    let has = async || { let mut v: Vec<String> = pro_db::theme_rights::for_account(&s.state.db, &s.account.id).await.unwrap().into_iter().map(|r| r.theme).collect(); v.sort(); v };
    let to = s.post("/dashboard/themes/find", &format!("site={}", s.site.id)).await;
    assert!(to.contains("Yours: Halogen."), "one given back and one that is a subscription are not: {to}");
    assert_eq!(has().await, ["halogen"]);
    let order = |kind: &str| serde_json::to_vec(&json!({"type": kind, "timestamp": pro_core::now_iso(), "data": {"id": "o7", "subscription_id": null, "total_amount": 14900,
        "product": {"name": "Trug theme"}, "customer": {"email": "B@example.com"}}})).unwrap();
    assert!(s.deliver(order("order.paid"), "application/json").await.contains("Trug is unlocked"));
    assert_eq!(has().await, ["halogen", "trug"]);
    s.deliver(order("order.refunded"), "application/json").await;
    assert_eq!(has().await, ["halogen"]);
    assert!(pro_db::payments::for_account(&s.state.db, &s.account.id).await.unwrap().is_empty(), "a theme is not hosting income");

    let install = async |theme: &str| s.post(&format!("/dashboard/sites/{}/themes/install?name={theme}", s.site.id), "").await;
    let to = install("trug").await;
    assert!(to.contains("Trug is not in your plan"), "{to}");
    assert!(install("halogen").await.contains("Halogen is installed"));
    // Creator lets each site choose one.
    pro_db::tenants::set_plan(&s.state.db, &s.site.id, "creator", 1).await.unwrap();
    assert!(install("trug").await.contains("Trug is installed"));
    assert_eq!(has().await, ["halogen", "trug"]);
    assert!(s.state.config.tenant_dir(&s.site.id).join("content/themes/trug/package.json").exists());
}

/// Told at 80%, told at 100%, slowed after the days it was told, and as fast
/// as before when there is room again. Never closed.
#[tokio::test]
async fn too_much_traffic_is_said_first_and_slowed_later() {
    let s = shop("polar").await;
    let mut plan = s.state.live().plan("starter").unwrap();
    plan.max_traffic_bytes = Some(10 << 30);
    pro_db::plans::begin(&s.state.db, &s.state.live().plans()).await.unwrap();
    pro_db::plans::put(&s.state.db, &plan, "").await.unwrap();
    s.state.settings.refresh(&s.state.db).await.unwrap();
    let now = chrono::Utc::now();
    sqlx::query("UPDATE tenants SET period_start = ? WHERE id = ?").bind((now - chrono::Duration::days(9)).format("%Y-%m-%dT%H:%M:%SZ").to_string()).bind(&s.site.id).execute(&s.state.db).await.unwrap();
    let more = async |gb: i64| {
        let used = pro_db::metrics::Site { requests: 1, bytes_out: gb << 30, ..Default::default() };
        pro_db::metrics::record(&s.state.db, now, &[(s.site.id.clone(), used)], None).await.unwrap();
        pro_web::overuse::round(&s.state).await.unwrap();
        (s.now().await.0, pro_db::overuse::for_tenant(&s.state.db, &s.site.id).await.unwrap().remove(0))
    };
    let (t, o) = more(5).await;
    assert_eq!((o.level, t.slowed_at.is_some()), (0, false));
    let (_, o) = more(4).await;
    assert_eq!((o.level, o.over_since.is_some()), (80, false));
    let (t, o) = more(3).await;
    assert_eq!((o.level, o.over_since.is_some(), t.slowed_at.is_some()), (100, true, false), "told, not slowed");
    let (_, _, page) = s.ask("GET", &format!("/dashboard/sites/{}", s.site.id), "").await;
    assert!(page.contains("12 GB of the 10 GB of traffic for this month is used"), "and it says so on the site");
    assert!(page.contains("The Creator plan has unlimited traffic a month, for $15 / month."));

    sqlx::query("UPDATE overuse SET over_since = ?").bind(pro_core::days_from_now(-8)).execute(&s.state.db).await.unwrap();
    let (t, _) = more(1).await;
    assert!(t.slowed_at.is_some());
    assert_eq!(t.status, TenantStatus::Active, "slower is not closed");
    // More of it, given by staff, ends that.
    let owner = s.staff().await;
    s.ask_as(&owner, "POST", &format!("/owner/sites/{}/extras", s.site.id), "kind=traffic&amount=50").await;
    let (t, o) = more(1).await;
    assert_eq!((t.slowed_at.is_some(), o.level, o.over_since.is_some()), (false, 0, false));
}

/// What the customer gets for their books, and nobody else does.
#[tokio::test]
async fn a_payment_has_a_document_with_the_customers_details() {
    for (provider, title) in [("polar", "receipt"), ("stripe", "invoice")] {
        let s = shop(provider).await;
        s.post("/dashboard/billing/details", "name=Bea+Buyer&company=Buyer+Ltd&country=Portugal&tax_id=PT123&address=1+Street%0A2+Town").await;
        s.says(Say::Active, "sub1", &s.site.id, "creator").await;
        s.says(Say::Paid, "sub1", &s.site.id, "creator").await;
        let p = pro_db::payments::for_account(&s.state.db, &s.account.id).await.unwrap().remove(0);
        assert!(p.number == 1 && p.billed_to.as_deref().unwrap().contains("Buyer Ltd"));
        let (_, _, page) = s.ask("GET", "/dashboard/billing", "").await;
        assert!(page.contains(&format!("/dashboard/billing/payments/{}/pdf", p.id)) && page.contains("Buyer Ltd"));
        let at = format!("/dashboard/billing/payments/{}/pdf", p.id);
        let (status, headers, body) = s.ask("GET", &at, "").await;
        assert_eq!((status, headers[header::CONTENT_TYPE].to_str().unwrap()), (StatusCode::OK, "application/pdf"));
        assert!(headers[header::CONTENT_DISPOSITION].to_str().unwrap().contains(&format!("{title}-00001.pdf")) && body.starts_with("%PDF"));

        let hash = pro_db::accounts::hash_password("a-long-enough-password").unwrap();
        let other = pro_db::accounts::create(&s.state.db, "c@example.com", "Cy", &hash).await.unwrap();
        pro_db::accounts::mark_verified(&s.state.db, &other.id).await.unwrap();
        let (_, headers, _) = s.ask_as("", "POST", "/dashboard/signin", "email=c@example.com&password=a-long-enough-password").await;
        let theirs = headers[header::SET_COOKIE].to_str().unwrap().split(';').next().unwrap().to_string();
        for path in [at.clone(), at.replace("/pdf", "/invoice")] {
            let (_, _, body) = s.ask_as(&theirs, "GET", &path, "").await;
            assert!(!body.starts_with("%PDF"), "somebody else's");
        }
        assert_eq!(s.ask_as(&theirs, "GET", &at, "").await.0, StatusCode::NOT_FOUND);
        let owner = s.staff().await;
        let (_, _, csv) = s.ask_as(&owner, "GET", "/owner/revenue/payments.csv", "").await;
        assert!(csv.contains(r#""00001","payment","paid","15.00""#) && csv.contains("Buyer Ltd"), "{csv}");
    }
}
