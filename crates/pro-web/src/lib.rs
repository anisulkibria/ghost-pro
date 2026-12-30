//! `pro-web` — the two panels, the public pages, and the edge's request
//! handler.
//!
//! ## Two panels, one process
//!
//! | Surface | Who | Prefix | Cookie |
//! |---|---|---|---|
//! | [`dashboard`] | subscribers | `/dashboard` | `pro_session` |
//! | [`console`] | the operator | `/owner` | `pro_staff` |
//! | [`public`] | anybody | `/`, `/signup`, `/pricing` | — |
//!
//! The split is not cosmetic. They are different populations in different
//! tables with different sessions, and the only way to reach the console is a
//! staff login — see [`auth`] and `pro_db::sessions`.
//!
//! ## Everything else is a tenant
//!
//! Any request whose `Host` is not the platform's own is a tenant's, and falls
//! through to [`tenant_request`]: resolve the hostname, wake the site if it is
//! asleep, and stream the request to it.
use axum::extract::{Request, State};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Router;
use pro_core::{ProError, Result};

pub mod access;
pub mod agent;
pub mod alerts;
pub mod analytics;
pub mod api;
pub mod auth;
pub mod backups_screen;
pub mod building;
pub mod charts;
pub mod certificates;
pub mod client_ip;
pub mod console;
pub mod updates;
pub mod versions;
pub mod usage;
pub mod dashboard;
pub mod database;
pub mod demos;
pub mod dashboard_billing;
pub mod dns_providers;
pub mod explore;
pub mod domains;
pub mod first_run;
pub mod fronts;
mod www;
pub mod health;
pub mod here;
pub mod home;
pub mod hooks;
mod invoice_pdf;
pub mod invoices;
pub mod lifecycle;
pub mod logs;
pub mod offsite;
pub mod metering;
pub mod modules;
pub mod my_account;
pub mod notices;
pub mod own;
pub mod owner_site;
pub mod overuse;
pub mod overview;
pub mod plans_screen;
pub mod public;
pub mod reply;
pub mod resources;
pub mod restores;
pub mod revenue;
pub mod rules;
pub mod search;
pub mod selling;
pub mod site;
pub mod site_themes;
pub mod sleep;
pub mod staging;
pub mod state;
pub mod support;
pub mod shop_window;
pub mod subscribers;
pub mod team;
pub mod throttle;
pub mod two_step;
pub mod view;
pub mod webhooks;
pub mod worker;
mod email_usage;

pub use state::AppState;

/// The platform's own routes.
///
/// Mounted behind the host check in [`entry`], so these are only reachable on
/// the platform's hostname — a tenant's domain cannot be used to reach the
/// console.
pub fn platform_router(state: AppState) -> Router {
    platform_routes().layer(axum::middleware::from_fn_with_state(state.clone(), auth::area_gate)).with_state(state)
}

/// The routes themselves, before state is applied.
///
/// Separate from [`platform_router`] because [`entry`] needs to attach the
/// host-gate middleware *and* the fallback before the state goes on — axum
/// takes a `Router<S>` for those and a `Router<()>` afterwards.
fn platform_routes() -> Router<AppState> {
    tools("/dashboard/sites/{id}")
        .merge(tools("/owner/sites/{id}"))
        .merge(signing_in("/dashboard"))
        .merge(signing_in("/owner"))
        .merge(keys_and_hooks("/dashboard/api"))
        .merge(keys_and_hooks("/owner/api"))
        .route("/api/v1/me", get(api::me))
        .route("/api/v1/plans", get(api::plans))
        .route("/api/v1/sites", get(api::sites).post(api::create))
        .route("/api/v1/sites/{site}", get(api::site).delete(api::delete))
        .route("/api/v1/sites/{site}/restart", post(api::restart))
        .route("/api/v1/sites/{site}/update", post(api::update))
        .route("/api/v1/sites/{site}/backups", get(api::backups).post(api::back_up))
        .route("/api/v1/sites/{site}/backups/{backup}", get(api::download))
        .route("/api/v1/sites/{site}/domains", get(api::domains).post(api::add_domain))
        .route("/api/v1/sites/{site}/domains/{domain}", axum::routing::delete(api::remove_domain))
        .route("/api/v1/sites/{site}/domains/{domain}/check", post(api::check_domain))
        .route("/api/v1/sites/{site}/domains/{domain}/www", post(api::choose_www))
        .route("/api/v1/{*rest}", axum::routing::any(api::nothing))
        .route("/owner/signin/setup", get(two_step::setup_form).post(two_step::setup))
        .route("/assets/passkey.js", get(two_step::script))
        .route("/dashboard/sites/{id}/backups/{backup_id}/restore", get(restores::form).post(restores::restore))
        .route("/console", axum::routing::any(legacy_console))
        .route("/console/", axum::routing::any(legacy_console))
        .route("/console/{*path}", axum::routing::any(legacy_console))
        .route("/owner", get(|| async { axum::response::Redirect::to("/owner/dashboard") }))
        // ---- public ------------------------------------------------------
        .route("/", get(shop_window::home))
        .route("/features", get(shop_window::features))
        // The landing page's two static files. Named paths rather than a
        // directory service: there are exactly two, they are compiled in, and
        // a served directory is a wider door than this needs.
        .route("/assets/landing.css", get(shop_window::css))
        .route("/assets/landing.js", get(shop_window::js))
        .route("/assets/shots/{name}", get(shop_window::shot))
        .route("/assets/designs/{slug}", get(shop_window::design))
        .route("/pricing", get(shop_window::pricing))
        .route("/signup", get(public::signup_form).post(public::signup))
        .route("/verify", get(public::verify))
        .route("/forgot", get(public::forgot_form).post(public::forgot))
        .route("/reset", get(public::reset_form).post(public::reset))
        .route("/health", get(public::health))
        .route("/.well-known/acme-challenge/{token}", get(certificates::challenge))
        // The appearance switcher, which every page's rail posts to. Not
        // inside either panel's prefix because both panels and the public
        // pages share it, and it needs no session: the choice is a cookie.
        .route("/appearance", post(public::appearance))
        // ---- customer dashboard ------------------------------------------
        .route("/dashboard", get(home::page))
        .route("/dashboard/sites", get(dashboard::sites))
        .route("/sites", get(|| async { reply::redirect("/dashboard/sites") }))
        .route("/dashboard/signin", get(public::signin_form).post(public::signin))
        .route("/dashboard/signout", get(public::signout).post(public::signout))
        .route("/dashboard/resend-verification", post(public::resend_verification))
        .route("/dashboard/new", get(dashboard::new_site_form).post(dashboard::create_site))
        .route("/dashboard/sites/{id}", get(dashboard::site))
        .route("/dashboard/sites/{id}/domains", get(dashboard::site_domains).post(dashboard::add_domain))
        .route("/dashboard/sites/{id}/resources", get(dashboard::site_resources))
        .route("/dashboard/sites/{id}/measure", post(resources::customer_measure))
        .route("/dashboard/sites/{id}/backups", get(dashboard::site_backups))
        .route("/dashboard/sites/{id}/settings", get(dashboard::site_settings))
        .route("/dashboard/upload", post(building::upload).layer(axum::extract::DefaultBodyLimit::disable()))
        .route("/dashboard/themes/{slug}/shot", get(demos::shot))
        .route("/dashboard/sites/{id}/staging", get(dashboard::site_staging))
        .route("/dashboard/sites/{id}/themes", get(dashboard::site_themes))
        .route("/dashboard/sites/{id}/logs", get(dashboard::site_logs))
        .route("/dashboard/sites/{id}/schedule", get(dashboard::site_schedule))
        .route("/dashboard/sites/{id}/discard", post(building::discard))
        .route("/dashboard/sites/{id}/open", get(access::customer_open))
        .route("/dashboard/sites/{id}/support", post(access::customer_support))
        .route("/dashboard/sites/{id}/restart", post(dashboard::restart_site))
        // Starting (or restarting) the payment a closed site is waiting for.
        // Not the billing screen's plan change, which refuses a plan the site
        // is already on.
        .route("/dashboard/sites/{id}/pay", post(dashboard::pay_site))
        .route("/dashboard/sites/{id}/backup", post(dashboard::backup_site))
        .route(
            "/dashboard/sites/{id}/backups/{backup_id}",
            get(dashboard::download_backup),
        )
        .route("/dashboard/sites/{id}/delete", post(dashboard::delete_site))
        .route("/dashboard/sites/{id}/restore", post(dashboard::restore_site))
        .route(
            "/dashboard/sites/{id}/domains/{domain_id}/check",
            post(dashboard::check_domain),
        )
        .route(
            "/dashboard/sites/{id}/domains/{domain_id}/primary",
            post(dashboard::set_primary_domain),
        )
        .route("/dashboard/sites/{id}/domains/{domain_id}/www", post(dashboard::choose_www))
        .route(
            "/dashboard/sites/{id}/domains/{domain_id}/remove",
            post(dashboard::remove_domain),
        )
        .route(
            "/dashboard/domains",
            get(domains::customer_list).post(domains::customer_connect),
        )
        .route("/dashboard/domains/{id}", get(domains::customer_detail))
        .route(
            "/dashboard/domains/{id}/dns/setup",
            get(domains::customer_dns_setup).post(domains::customer_dns_setup),
        )
        .route("/dashboard/domains/{id}/ssl/install", post(certificates::customer_install))
        .route("/dashboard/domains/{id}/ssl/upload", post(certificates::customer_upload))
        .route("/dashboard/domains/{id}/ssl/remove", post(certificates::customer_remove))
        .route("/dashboard/domains/{id}/dns/apply", post(domains::customer_dns_apply))
        .route("/dashboard/domains/{id}/dns/finish/{token}", get(domains::customer_dns_finished))
        .route(
            "/dashboard/dns-providers",
            get(dns_providers::page).post(dns_providers::save),
        )
        .route("/dashboard/dns-providers/{provider}/remove", post(dns_providers::remove))
        .route("/keep", get(my_account::keep_form).post(my_account::keep_now))
        .route("/dashboard/account/export", get(my_account::export))
        .route("/dashboard/account/emails", post(my_account::emails))
        .route("/dashboard/account/delete", post(my_account::delete))
        .route("/dashboard/support", get(support::page))
        .route("/dashboard/support/new", get(support::new_form).post(support::ask))
        .route("/dashboard/support/{id}", get(support::read).post(support::say))
        .route("/dashboard/support/{id}/close", post(support::close))
        .route("/owner/support", get(support::owner_list))
        .route("/owner/support/{id}", get(support::owner_read).post(support::owner_say))
        .route("/owner/support/{id}/{what}", post(support::owner_act))
        .route("/status", get(notices::status_page))
        .route("/status.json", get(notices::status_json))
        .route("/dashboard/notices/{id}/away", post(notices::put_away))
        .route("/owner/notices", get(notices::page).post(notices::add))
        .route("/owner/notices/emails", get(notices::emails_page).post(notices::save_emails))
        .route("/owner/notices/emails/{key}", get(notices::email_preview))
        .route("/owner/notices/{id}/{what}", post(notices::act))
        .route("/owner/status", get(notices::owner_status).post(notices::add_incident))
        .route("/owner/status/{id}", post(notices::say_more))
        .route("/owner/status/{id}/remove", post(notices::remove_incident))
        .route("/join", get(team::join_form).post(team::join))
        .route("/dashboard/team", get(team::page).post(team::invite))
        .route("/dashboard/team/{id}/{what}", post(team::act))
        .route("/dashboard/accounts", get(team::accounts).post(team::switch))
        .route("/dashboard/accounts/leave", post(team::leave))
        .route("/dashboard/sites/{id}/steps/away", post(first_run::away))
        .route("/dashboard/sites/{id}/transfer", post(team::transfer))
        .route("/dashboard/usage", get(usage::page))
        .route("/dashboard/billing", get(dashboard_billing::billing))
        .route("/dashboard/billing/change", post(dashboard_billing::change_plan))
        .route(
            "/dashboard/billing/manage/{id}",
            post(dashboard_billing::manage_subscription),
        )
        .route(
            "/dashboard/billing/cancel/{id}",
            post(dashboard_billing::cancel_subscription),
        )
        .route(
            "/dashboard/account",
            get(dashboard_billing::account_page).post(dashboard_billing::update_account),
        )
        .route("/dashboard/account/password", post(dashboard_billing::change_password))
        .route("/dashboard/account/email", post(dashboard_billing::change_email))
        .route(
            "/dashboard/account/sessions/{id}/revoke",
            post(dashboard_billing::revoke_session),
        )
        // ---- operator console --------------------------------------------
        .route("/owner/dashboard", get(overview::page))
        .route("/owner/signin", get(console::signin_form).post(console::signin))
        .route("/owner/signout", get(console::signout).post(console::signout))
        .route("/owner/sites", get(console::sites))
        .route("/owner/resources", get(resources::page))
        .route("/owner/alerts/{id}/hide", post(alerts::hide))
        .route("/owner/sites/{id}/resources", get(owner_site::resources))
        .route("/owner/sites/{id}/measure", post(resources::owner_measure))
        .route("/owner/mine", get(own::list))
        .route("/owner/mine/new", get(own::new_form).post(own::create))
        .route("/owner/bulk", post(own::bulk))
        .route("/owner/themes", get(demos::library))
        .route("/owner/themes/demos", post(demos::create_missing))
        .route("/owner/themes/refresh", post(demos::refresh))
        .route("/owner/themes/{slug}/shot", get(demos::shot))
        .route("/owner/themes/{slug}/demo", post(demos::create_one))
        .route("/owner/sites/{id}", get(owner_site::overview))
        .route("/owner/sites/{id}/domains", get(owner_site::domains).post(domains::console_add))
        .route("/owner/sites/{id}/backups", get(owner_site::backups))
        .route("/owner/sites/{id}/email", get(owner_site::email))
        .route("/owner/sites/{id}/settings", get(owner_site::settings))
        .route("/owner/sites/{id}/activity", get(owner_site::activity))
        .route("/owner/sites/{id}/open", get(access::owner_open).post(access::owner_open_why))
        .route("/owner/sites/{id}/hand-over", post(access::hand_over))
        .route("/owner/sites/{id}/reset", post(own::reset))
        .route("/owner/sites/{id}/rebuild", post(own::rebuild))
        .route("/owner/sites/{id}/options", post(own::options))
        .route("/owner/sites/{id}/delete", post(own::delete))
        .route("/owner/sites/{id}/keep", post(own::keep))
        .route("/owner/sites/{id}/plan", post(console::set_plan))
        .route("/owner/sites/{id}/email-policy", post(console::save_email_policy))
        .route("/owner/sites/{id}/email-usage", post(console::refresh_email_usage))
        .route("/owner/sites/{id}/suspend", post(console::suspend))
        .route("/owner/sites/{id}/unsuspend", post(console::unsuspend))
        .route("/owner/sites/{id}/restart", post(console::restart))
        .route("/owner/sites/{id}/stop", post(console::stop))
        .route("/owner/sites/{id}/backup", post(console::backup))
        .route(
            "/owner/sites/{id}/backups/{backup_id}",
            get(console::download_backup),
        )
        .route(
            "/owner/sites/{id}/backups/{backup_id}/restore",
            get(restores::form).post(restores::restore),
        )
        .route("/owner/sites/{id}/staging", get(owner_site::staging))
        .route("/owner/sites/{id}/themes", get(owner_site::themes))
        .route("/owner/sites/{id}/logs", get(owner_site::logs))
        .route("/owner/sites/{id}/schedule", get(owner_site::schedule))
        .route("/owner/sites/{id}/discard", post(building::discard))
        .route("/owner/sites/{id}/database", get(database::page))
        .route("/owner/sites/{id}/database/{table}", get(database::table).post(database::door))
        .route(
            "/owner/mine/upload",
            get(building::owner_upload_form).post(building::upload).layer(axum::extract::DefaultBodyLimit::disable()),
        )
        .route(
            "/owner/webhooks/{provider}/{event_id}/replay",
            post(console::replay_webhook),
        )
        .route(
            "/owner/subscriptions/{id}/attach",
            post(console::attach_subscription),
        )
        .route("/owner/domains", get(domains::console_list))
        .route("/owner/domains/{id}", get(domains::console_detail))
        .route("/owner/domains/{id}/check", post(domains::console_check))
        .route("/owner/domains/{id}/primary", post(domains::console_primary))
        .route("/owner/domains/{id}/www", post(domains::console_www))
        .route("/owner/domains/{id}/remove", post(domains::console_remove))
        .route("/owner/domains/{id}/ssl/install", post(certificates::owner_install))
        .route("/owner/domains/{id}/ssl/upload", post(certificates::owner_upload))
        .route("/owner/domains/{id}/ssl/remove", post(certificates::owner_remove))
        .route("/owner/analytics", get(analytics::screen))
        .route("/owner/certificates", get(certificates::owner_list))
        .route("/owner/certificates/install", post(certificates::owner_install_name))
        .route("/owner/certificates/upload", post(certificates::owner_upload_name))
        .route("/owner/certificates/remove", post(certificates::owner_remove_name))
        .route("/owner/customers", get(subscribers::list))
        .route("/owner/customers.csv", get(subscribers::csv))
        .route("/owner/customers/lists", post(subscribers::save_list))
        .route("/owner/customers/lists/{id}/remove", post(subscribers::remove_list))
        .route("/owner/customers/{id}", get(subscribers::overview))
        .route("/owner/customers/{id}/usage", get(subscribers::usage))
        .route("/owner/customers/{id}/payments", get(subscribers::payments))
        .route("/owner/customers/{id}/history", get(subscribers::history))
        .route("/owner/customers/{id}/manage", get(subscribers::manage))
        .route("/owner/customers/{id}/export", get(subscribers::export))
        .route("/owner/customers/{id}/toggle", post(subscribers::toggle))
        .route("/owner/customers/{id}/notes", post(subscribers::add_note))
        .route("/owner/customers/{id}/notes/{note}/remove", post(subscribers::remove_note))
        .route("/owner/customers/{id}/labels", post(subscribers::set_labels))
        .route("/owner/customers/{id}/time", post(subscribers::give_time))
        .route("/owner/customers/{id}/close", post(subscribers::close))
        .route("/owner/customers/{id}/keep", post(subscribers::keep))
        .route("/owner/revenue", get(revenue::page))
        .route("/owner/revenue/payments.csv", get(revenue::csv))
        .route("/owner/payments/{id}/pdf", get(invoices::pdf))
        .route("/owner/payments/{id}/invoice", get(invoices::theirs))
        .route("/owner/plans", get(plans_screen::list).post(plans_screen::add))
        .route("/owner/plans/new", get(plans_screen::edit))
        .route("/owner/plans/extras", get(plans_screen::extras).post(plans_screen::save_extra))
        .route("/owner/plans/coupons", get(plans_screen::coupon_list).post(plans_screen::add_coupon))
        .route("/owner/plans/coupons/{id}/{what}", post(plans_screen::switch_coupon))
        .route("/owner/plans/webhooks", get(plans_screen::webhooks))
        .route("/owner/plans/{slug}", get(plans_screen::edit).post(plans_screen::save))
        .route("/owner/plans/{slug}/{what}", post(plans_screen::act))
        .route("/owner/sites/{id}/extras", post(selling::owner_give))
        .route("/owner/sites/{id}/extras/{extra}/remove", post(selling::owner_take))
        .route("/owner/customers/{id}/themes", post(site_themes::give))
        .route("/owner/customers/{id}/themes/{right}/remove", post(site_themes::take))
        .route("/dashboard/billing/extras", post(selling::buy_extra))
        .route("/dashboard/billing/extras/{id}/cancel", post(selling::cancel_extra))
        .route("/dashboard/billing/details", post(invoices::save_details))
        .route("/dashboard/billing/payments/{id}/pdf", get(invoices::pdf))
        .route("/dashboard/billing/payments/{id}/invoice", get(invoices::theirs))
        .route("/dashboard/themes/find", post(site_themes::find))
        .route("/checkout/paddle", get(selling::paddle_page))
        .route("/checkout/paddle.js", get(selling::paddle_script))
        .route("/owner/settings", get(console::settings).post(console::save_settings))
        .route("/owner/settings/backups/check", post(offsite::check))
        .route("/owner/settings/backups/platform", post(offsite::platform_now))
        .route("/owner/settings/{section}", get(console::settings_group).post(console::save_settings_group))
        .route("/owner/staff", get(console::staff_page).post(console::create_staff))
        .route("/owner/staff/{id}", get(console::staff_areas).post(console::save_staff_areas))
        .route("/owner/staff/{id}/two-step", post(console::reset_staff_steps))
        .route("/owner/customers/{id}/two-step", post(subscribers::reset_steps))
        .route("/owner/staff/{id}/role", post(console::set_staff_role))
        .route("/owner/staff/{id}/toggle", post(console::toggle_staff))
        .route("/owner/modules", get(modules::page))
        .route("/owner/search", get(search::owner))
        .route("/dashboard/search", get(search::customer))
        .route("/owner/backups", get(backups_screen::page))
        .route("/owner/backups/connect", post(backups_screen::connect))
        .route("/owner/backups/recovery", post(backups_screen::recovery))
        .route("/owner/backups/{what}", post(backups_screen::act))
        .route("/owner/updates", get(updates::page))
        .route("/owner/updates/run", post(updates::run))
        .route("/owner/updates/keep", post(updates::keep))
        .route("/owner/updates/key", post(updates::new_key))
        .route("/owner/updates/versions/{id}/{what}", post(updates::version))
        .route("/owner/updates/rollout/{what}", post(updates::steer))
        .route("/owner/updates/platform/{id}", post(updates::switch))
        .route("/api/platform/explore", get(explore::sites))
        .route("/api/platform/builds", post(updates::receive).layer(axum::extract::DefaultBodyLimit::disable()))
        .route("/owner/account", get(console::account_page))
        .route("/owner/account/password", post(console::change_password))
        .route("/owner/activity", get(console::activity))
        .route("/owner/jobs/{id}/retry", post(console::retry_job))
        // ---- billing webhooks --------------------------------------------
        //
        // Outside both panels and unauthenticated by design: the authentication
        // *is* the signature, which is why `pro_billing::signature` fails
        // closed when a secret is missing.
        .route("/webhooks/{provider}", post(webhooks::receive))
}

/// Keys for the API and webhooks, in both dashboards.
fn keys_and_hooks(root: &str) -> Router<AppState> {
    let at = |rest: &str| format!("{root}{rest}");
    Router::new()
        .route(root, get(api::page))
        .route(&at("/keys"), post(api::make_key))
        .route(&at("/keys/{id}/remove"), post(api::remove_key))
        .route(&at("/webhooks"), get(api::webhooks_page))
        .route(&at("/guide"), get(api::guide_page))
        .route(&at("/hooks"), post(api::add_hook))
        .route(&at("/webhooks/{id}"), get(api::hook_page))
        .route(&at("/hooks/{id}/{what}"), post(api::hook_act))
}

/// How somebody signs in, the same for customers and staff.
fn signing_in(root: &str) -> Router<AppState> {
    let at = |rest: &str| format!("{root}{rest}");
    Router::new()
        .route(&at("/signin/step"), get(two_step::step_form).post(two_step::step))
        .route(&at("/signin/passkey"), post(two_step::sign_in))
        .route(&at("/signin/passkey/challenge"), post(two_step::challenge))
        .route(&at("/account/two-step"), get(two_step::app_form).post(two_step::app_on))
        .route(&at("/account/two-step/off"), post(two_step::app_off))
        .route(&at("/account/two-step/codes"), post(two_step::new_codes))
        .route(&at("/account/passkeys"), post(two_step::add_passkey))
        .route(&at("/account/passkeys/challenge"), post(two_step::new_challenge))
        .route(&at("/account/passkeys/{id}/remove"), post(two_step::remove_passkey))
}

/// The tools on a site's page that are the same in both dashboards. The
/// address says which one it is, see [`here::Side`].
fn tools(site: &str) -> Router<AppState> {
    let at = |rest: &str| format!("{site}{rest}");
    Router::new()
        .route(&at("/build"), post(building::again))
        .route(&at("/update"), post(versions::update_now))
        .route(&at("/update-hour"), post(versions::set_hour))
        .route(&at("/export"), post(restores::export))
        .route(&at("/backups/undo/{restore}"), post(restores::undo))
        .route(&at("/staging/log"), get(staging::log))
        .route(&at("/staging/{what}"), post(staging::act))
        .route(
            &at("/themes/upload"),
            post(site_themes::upload).layer(axum::extract::DefaultBodyLimit::disable()),
        )
        .route(&at("/themes/{what}"), post(site_themes::act))
        .route(&at("/logs/download"), get(logs::download))
        .route(&at("/health"), post(health::check_now))
        .route(&at("/click/{what}"), post(analytics::act))
        .route(&at("/security"), get(rules::page))
        .route(&at("/security/{what}"), post(rules::change))
        .route(&at("/look"), get(rules::look))
        .route(&at("/website"), get(fronts::page))
        .route(&at("/website/{what}"), post(fronts::act))
}

/// Preserve bookmarks and in-flight forms while all generated links use /owner.
async fn legacy_console(uri: axum::http::Uri) -> axum::response::Redirect {
    let suffix = uri.path().strip_prefix("/console").expect("legacy console route");
    let mut destination = if suffix.is_empty() || suffix == "/" {
        "/owner/dashboard".to_string()
    } else {
        format!("/owner{suffix}")
    };
    if let Some(query) = uri.query() {
        destination.push('?');
        destination.push_str(query);
    }
    axum::response::Redirect::permanent(&destination)
}

/// The edge's entry point.
///
/// Every request arrives here, and the `Host` header decides what it is: the
/// platform's own hostname is routed by [`platform_router`], and everything
/// else is a tenant's and is proxied.
///
/// One listener rather than two because there is one certificate store, one
/// port, and one place where hibernation has to be woken — splitting it would
/// mean duplicating all three.
///
/// The host decision is a **middleware**, not a fallback, and that distinction
/// is the security-relevant part. A fallback is only reached when no route
/// matches, so `https://a-customers-domain.com/owner/dashboard` would have matched the
/// console route and been served. It would still have demanded a staff login,
/// but the console must not be *addressable* from a hostname a customer
/// controls: that is enough to host a convincing copy of its sign-in page on a
/// domain their own visitors already trust. Deciding before routing means
/// those paths do not exist on any host but the platform's.
pub fn entry(state: AppState) -> Router {
    platform_routes()
        // The platform's own 404, for a path it genuinely does not serve.
        .fallback(platform_not_found)
        .layer(axum::middleware::from_fn_with_state(state.clone(), auth::area_gate))
        .layer(axum::middleware::from_fn_with_state(state.clone(), host_gate))
        .with_state(state)
}

/// Decide, before routing, whether this request belongs to the platform.
async fn host_gate(
    State(state): State<AppState>,
    client: client_ip::ClientAddr,
    mut request: Request,
    next: axum::middleware::Next,
) -> Response {
    // HTTP/2 (what every browser negotiates over TLS) carries the hostname in
    // the `:authority` pseudo-header, which hyper exposes as the URI's
    // authority — there is no `Host` header at all. Copy it across first, so
    // this gate, every handler and the tenant proxy all see one `Host`.
    if !request.headers().contains_key(axum::http::header::HOST) {
        let authority = request
            .uri()
            .authority()
            .and_then(|a| axum::http::HeaderValue::from_str(a.as_str()).ok());
        if let Some(value) = authority {
            request.headers_mut().insert(axum::http::header::HOST, value);
        }
    }
    // HTTP/2 also lets a browser send each cookie as its own `cookie` header
    // (RFC 9113 §8.2.3), and Chrome does once there is more than one. Every
    // reader here — and the HTTP/1.1 tenant behind the proxy — expects the
    // single `a=1; b=2` form, so join them back into one.
    if request.headers().get_all(axum::http::header::COOKIE).iter().count() > 1 {
        let joined = request
            .headers()
            .get_all(axum::http::header::COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .collect::<Vec<_>>()
            .join("; ");
        if let Ok(value) = axum::http::HeaderValue::from_str(&joined) {
            request.headers_mut().insert(axum::http::header::COOKIE, value);
        }
    }

    let host = request
        .headers()
        .get(axum::http::header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();

    // ACME's HTTP-01 challenge must be answerable on *any* hostname, since it
    // is how a custom domain's certificate is obtained in the first place.
    // Nothing else is shared between the two worlds.
    if request.uri().path().starts_with("/.well-known/acme-challenge/") {
        return next.run(request).await;
    }

    if state.role == state::Role::Panel {
        // Only the edge can reach it, and sends it nothing but its own.
        return only_https(&state, next.run(request).await);
    }
    if pro_core::normalize_host(&host) == state.hosts.platform_host() {
        if state.role != state::Role::Edge {
            return only_https(&state, next.run(request).await);
        }
        let behind_proxy = state.behind_proxy();
        let ip = state.visitor_ip(request.headers(), client);
        let scheme = pro_proxy::client_scheme(request.headers(), state.config.ssl.enabled, behind_proxy);
        let chrome = state.chrome(request.headers());
        let sent = pro_proxy::to_panel(&state.config.panel_socket(), request, ip, &host, scheme).await;
        return sent.unwrap_or_else(|e| {
            let mut answer = reply::error_page(&chrome, &e);
            answer.headers_mut().insert(axum::http::header::RETRY_AFTER, axum::http::HeaderValue::from_static("5"));
            answer
        });
    }

    // A hostname the operator hands to its own server on this machine
    // (`passthrough` in the config): forwarded as is, no tenant involved.
    if let Some(main) = state.config.passthrough_main(&host) {
        let path = request.uri().path_and_query().map_or("/", |p| p.as_str());
        return moved(&state, &main, request.method(), path);
    }
    if let Some(port) = state.config.passthrough_port(&host) {
        let behind_proxy = state.behind_proxy();
        let client_ip = state.visitor_ip(request.headers(), client);
        let scheme = pro_proxy::client_scheme(request.headers(), state.config.ssl.enabled, behind_proxy);
        let chrome = state.chrome(request.headers());
        return match state.forwarder.send(request, port, client_ip, &host, scheme).await {
            Ok(response) => response,
            Err(e) => {
                tracing::error!("passthrough {host} -> {port}: {e}");
                reply::error_page(&chrome, &e)
            }
        };
    }

    // Read before the request is consumed by the proxy, so the error page for
    // a hostname we do not serve still honours the visitor's colour scheme.
    let chrome = state.chrome(request.headers());

    match serve_tenant(&state, &host, client, request).await {
        Ok(response) => response,
        Err(e) => {
            if e.status() >= 500 {
                tracing::error!("serving {host}: {e}");
            }
            unknown_host_page(&state, &chrome, &host, &e)
        }
    }
}

/// Tell the browser to come here over HTTPS only, once it has. The sites are
/// left out: whether a domain has HTTPS everywhere is for its owner to say.
fn only_https(state: &AppState, mut response: Response) -> Response {
    if state.secure_cookies() {
        response.headers_mut().insert(axum::http::header::STRICT_TRANSPORT_SECURITY, axum::http::HeaderValue::from_static("max-age=31536000"));
    }
    response
}

/// A path the platform does not serve, on the platform's own host.
async fn platform_not_found(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
) -> Response {
    reply::error_page(
        &state.chrome(&headers),
        &ProError::NotFound("No such page.".into()),
    )
}

async fn serve_tenant(
    state: &AppState,
    host: &str,
    mut client: client_ip::ClientAddr,
    mut request: Request,
) -> Result<Response> {
    // The platform's own way into a site. It needs a secret as well, but
    // there is no reason for it to be reachable from outside at all.
    // Unlocking a site with a password is for visitors, and so is seeing
    // whether another website passes that folder on.
    let path = request.uri().path();
    if path.starts_with(site::PRIVATE_PREFIX) && path != rules::UNLOCK && path != fronts::CHECK_UNLOCK {
        return Err(ProError::NotFound("No such page.".into()));
    }
    let route = state.hosts.resolve(&state.db, host).await;

    let tenant_id = match route {
        pro_proxy::Route::Tenant { tenant_id } => tenant_id,
        // The platform's own host reaching the fallback means a path the
        // platform does not serve.
        pro_proxy::Route::Platform => {
            return Err(ProError::NotFound("No such page.".into()))
        }
        pro_proxy::Route::Unknown => {
            return Err(ProError::NotFound("No site is configured here.".into()))
        }
    };

    let target = pro_proxy::target(&state.db, &tenant_id)
        .await
        .ok_or_else(|| ProError::NotFound("No site is configured here.".into()))?;

    // A site in folders of another website is asked for by that website.
    let mut host = std::borrow::Cow::Borrowed(host);
    let passed_on = match fronts::at_the_door(state, &target.tenant, &mut request, &mut client).await? {
        fronts::Door::Through(there) => {
            host = there.into();
            true
        }
        fronts::Door::Answer(answer) => return Ok(answer),
        fronts::Door::Usual => false,
    };
    let host = &*host;

    // Before waking anything: a secondary hostname is only ever a redirect.
    // (Method and path are copied out: a `&Request` held across an await
    // would make this future `!Send`.)
    let method = request.method().clone();
    let path = request.uri().path_and_query().map(|p| p.as_str()).unwrap_or("/").to_string();
    if !passed_on {
        if let Some(redirect) = canonical_redirect(state, &tenant_id, host, &method, &path).await {
            return Ok(redirect);
        }
    }

    // A staging copy is only there while its site is.
    if let Some(parent) = &target.tenant.staging_of {
        let up = pro_db::tenants::get(&state.db, parent).await.is_ok_and(|p| p.status == pro_core::TenantStatus::Active);
        if !up {
            return Err(ProError::NotFound("No site is configured here.".into()));
        }
    }

    let ip = state.visitor_ip(request.headers(), client);
    let agent = request.headers().get(axum::http::header::USER_AGENT).and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
    let only_path = request.uri().path().to_string();
    let slug = target.tenant.slug.clone();
    let started = std::time::Instant::now();
    // Before waking anything as well: somebody who is blocked, or sees the
    // maintenance page, does not start the site.
    let answer = match rules::guard(state, &target.tenant, ip, request).await {
        Ok(request) => tenant_answer(state, target.tenant, host, client, request).await,
        Err(instead) => Ok(instead),
    };
    state.tools.visits.note(&slug, logs::Visit {
        ip,
        method: method.as_str(),
        path: &only_path,
        agent: &agent,
        status: match &answer {
            Ok(r) => r.status().as_u16(),
            Err(e) => e.status(),
        },
        ms: started.elapsed().as_millis() as i64,
    });
    if answer.is_err() {
        state.metering.site(&tenant_id, |s| {
            s.requests += 1;
            s.errors += 1;
        });
    }
    answer
}

/// Hand a request to a site, waking it first, and count what it took.
async fn tenant_answer(
    state: &AppState,
    tenant: pro_core::Tenant,
    host: &str,
    client: client_ip::ClientAddr,
    request: Request,
) -> Result<Response> {
    // Hibernation, made invisible: start the site and wait rather than
    // failing. The visitor sees a slow page, which is the whole bargain that
    // lets one machine hold far more sites than it can run at once.
    // (When the sites are another program's, that one makes the room.)
    if state.role.has_the_sites() && !state.supervisor.is_running(&tenant.id) {
        sleep::make_room(state).await?;
    }
    // Asked on every request, not only when the site is thought to be asleep:
    // this is what notices a process that has died since the last one. The
    // sweeper only looks once a minute, and until it did every visitor was
    // sent to a port nobody was listening on.
    let started = std::time::Instant::now();
    if sleep::wake(state, &tenant).await? {
        let ms = started.elapsed().as_millis() as i64;
        tracing::info!(tenant = %tenant.slug, "woke a sleeping site in {ms} ms");
        state.metering.site(&tenant.id, |s| {
            s.wakes += 1;
            s.wake_ms += ms;
        });
    }

    // Stamped for the hibernation sweeper. Deliberately not awaited on the
    // critical path — a write per request would serialise traffic on SQLite,
    // and being a few seconds stale costs nothing here.
    if state.metering.should_touch(&tenant.id) {
        let pool = state.db.clone();
        let id = tenant.id.clone();
        tokio::spawn(async move {
            let _ = pro_db::tenants::touch(&pool, &id).await;
        });
    }

    let behind_proxy = state.behind_proxy();
    let client_ip = state.visitor_ip(request.headers(), client);
    let scheme = pro_proxy::client_scheme(
        request.headers(),
        state.config.ssl.enabled,
        behind_proxy,
    );

    let path = request.uri().path().to_string();
    let asked = metering::Asked::of(request.method(), &path, request.headers());
    // Kept for a second try. Only for what has no body and changes nothing.
    let again = matches!(*request.method(), axum::http::Method::GET | axum::http::Method::HEAD)
        .then(|| (request.method().clone(), request.uri().clone(), request.headers().clone()));
    let request = request.map(|body| state.metering.counted(&tenant.id, body, false));
    let sent = std::time::Instant::now();
    let response = match (state.forwarder.send(request, tenant.port, client_ip, host, scheme).await, again) {
        // It stopped between the question whether it runs and the request: it
        // was restarted, or it crashed. Started once more, it can answer.
        (Err(e), Some((method, uri, headers))) => {
            tracing::debug!(tenant = %tenant.slug, "trying once more: {e}");
            state.supervisor.doubt(&tenant.id);
            sleep::wake(state, &tenant).await?;
            let mut request = Request::new(axum::body::Body::empty());
            *request.method_mut() = method;
            *request.uri_mut() = uri;
            *request.headers_mut() = headers;
            state.forwarder.send(request, tenant.port, client_ip, host, scheme).await?
        }
        (sent, _) => {
            if sent.is_err() {
                state.supervisor.doubt(&tenant.id);
            }
            sent?
        }
    };
    // To the first byte. How long the rest takes says more about the
    // visitor's connection than about the site.
    let ms = sent.elapsed().as_millis() as i64;
    let status = response.status();
    let page = asked.is_page(status, response.headers());
    state.metering.site(&tenant.id, |s| {
        s.requests += 1;
        s.pages += i64::from(page);
        s.refused += i64::from(status.is_client_error());
        s.errors += i64::from(status.is_server_error());
        s.answer_ms += ms;
        s.slowest_ms = s.slowest_ms.max(ms);
    });
    let mut response = response.map(|body| state.metering.counted(&tenant.id, body, true));
    if tenant.slowed_at.is_some() {
        response = response.map(|body| state.tools.slow.body(&tenant.id, body, state.live().slow_speed()));
    }
    if tenant.noindex {
        // Every kind of answer, images included: a page can keep itself out
        // of a search engine with a tag, a picture cannot.
        response
            .headers_mut()
            .insert("x-robots-tag", axum::http::HeaderValue::from_static("noindex, nofollow"));
    }
    Ok(response)
}

/// The page shown for a hostname this platform does not serve.
///
/// Three different situations, and a customer debugging their DNS deserves to
/// be told which:
///
/// * a mistyped tenant subdomain — no such site;
/// * a domain pointed here that nobody has attached — the commonest real case,
///   and the one where the message has to say what to do;
/// * a site that is not currently routable.
fn unknown_host_page(
    state: &AppState,
    chrome: &crate::state::Chrome,
    host: &str,
    error: &ProError,
) -> Response {
    if error.status() >= 500 {
        return reply::error_page(chrome, error);
    }

    let platform = &chrome.platform;
    let in_zone = state.hosts.is_tenant_zone(host);
    let (heading, message) = if in_zone {
        (
            "No site here",
            "This address is not in use. If you have just created a site, give it a \
             few seconds and reload."
                .to_string(),
        )
    } else {
        (
            "Domain not connected",
            format!(
                "{} points at {platform}, but no site here is using it yet. If this is \
                 your domain, add it to your site in your dashboard.",
                if host.is_empty() { "This address" } else { host }
            ),
        )
    };

    let card = format!(
        r#"<a class="btn tonal block" href="{}">Go to {}</a>"#,
        view::attr(&state.config.canonical_url()),
        view::esc(platform),
    );

    reply::html_status(
        axum::http::StatusCode::NOT_FOUND,
        // `auth_page` escapes `heading` and `sub` itself, so the hostname
        // inside the message is handed over raw and escaped there — escaping
        // it twice is what would print `&amp;` to a customer debugging DNS.
        view::auth_page(
            heading,
            platform,
            chrome.theme,
            heading,
            &message,
            None,
            &card,
            "",
        ),
    )
}

// ---------------------------------------------------------------------------
// Shared helpers used by the dashboard and the worker
// ---------------------------------------------------------------------------

/// What the platform expects a customer's DNS to say.
///
/// The addresses come from `ssl.domains`-style configuration if an operator
/// has set them, and otherwise from resolving the platform's own hostname —
/// which is right far more often than it looks, because the platform's
/// hostname is already pointed at the machine that serves tenants.
pub fn domain_expectation(state: &AppState) -> pro_proxy::dns::Expectation {
    let configured: Vec<std::net::IpAddr> = state
        .config
        .public_addresses
        .iter()
        .filter_map(|s| s.trim().parse().ok())
        .collect();

    pro_proxy::dns::Expectation {
        addresses: configured,
        // A CNAME to the tenant zone is the recommended setup: it keeps
        // working when the platform's address changes.
        cname_target: state.config.subdomain_base.trim_matches('.').to_string(),
    }
}


/// Open a tenant's archive for download, checked for that tenant.
///
/// Shared by both panels: the customer's right to a copy and the operator's
/// are the same file behind the same checks. The path in the row was written
/// by this platform, but it is re-anchored under the backups directory
/// anyway — a tampered database must not turn the platform into a file
/// server, and `canonicalize` resolving the file doubles as its existence
/// check.
pub async fn open_backup(
    state: &AppState,
    tenant_id: &str,
    backup_id: &str,
) -> Result<(pro_db::backups::Backup, tokio::fs::File)> {
    let backup = pro_db::backups::get(&state.db, backup_id).await?;
    if backup.tenant_id != tenant_id {
        // 404, not 403: an id that belongs to somebody else is
        // indistinguishable from one that was never issued.
        return Err(ProError::NotFound("No such backup.".into()));
    }

    let gone = || ProError::NotFound("That backup is no longer available.".into());
    let (path, fetched) = offsite::local_file(state, &backup).await?;
    if !fetched {
        let base = state.config.backup_dir().canonicalize().map_err(|_| gone())?;
        if !path.canonicalize().map_err(|_| gone())?.starts_with(&base) {
            return Err(gone());
        }
    }
    let file = tokio::fs::File::open(&path).await.map_err(|_| gone())?;
    if fetched {
        // Open, it can still be read to the end; the name is not needed.
        let _ = tokio::fs::remove_file(&path).await;
    }
    Ok((backup, file))
}

/// Check one domain now and apply the result.
///
/// Shared by the dashboard's "Check now" button and the background sweeper, so
/// both reach the same conclusion and write the same state.
/// A site still on its built-in subdomain takes its first connected custom
/// domain as its address, the way Ghost(Pro) does: connecting a domain means
/// "this is my site's address now". Once a custom domain is primary, a later
/// one is left alone — the customer chooses between their own domains. One
/// that was chosen already, while its DNS was still being set up, takes over
/// now (see [`www`]).
///
/// Best effort: the domain is already live and routable, so a failure here is
/// logged and leaves the customer the "Make primary" button.
#[doc(hidden)]
pub async fn promote_first_custom_domain(state: &AppState, domain: &pro_core::Domain) {
    if domain.kind != pro_core::DomainKind::Custom || domain.is_primary {
        return;
    }
    let result: Result<bool> = async {
        let current = pro_db::domains::primary_for_tenant(&state.db, &domain.tenant_id).await?;
        let all = pro_db::domains::list_for_tenant(&state.db, &domain.tenant_id).await?;
        let to_come = all.into_iter().find(|d| d.takes_over);
        let chosen = to_come.as_ref().is_some_and(|d| d.id == domain.id);
        if !chosen && current.is_some_and(|p| p.kind == pro_core::DomainKind::Custom) {
            return Ok(false);
        }
        let tenant = pro_db::tenants::get(&state.db, &domain.tenant_id).await?;
        pro_db::domains::set_primary(&state.db, &tenant.id, &domain.id).await?;
        // This one was only the first to be ready: the one that was chosen
        // still takes over when it is.
        if let Some(other) = to_come.filter(|d| d.id != domain.id) {
            pro_db::domains::let_take_over(&state.db, &tenant.id, &other.id).await?;
        }
        crate::agent::update_primary_domain(state, &tenant)
            .await?;
        state.tell(crate::state::News::Hosts);
        Ok(true)
    }
    .await;
    match result {
        Ok(true) => {
            pro_db::audit::record(
                &state.db,
                "system",
                "domain.primary_changed",
                Some(&domain.tenant_id),
                None,
                serde_json::json!({"domain_id": domain.id, "domain": domain.domain, "automatic": true}),
            )
            .await;
        }
        Ok(false) => {}
        Err(e) => tracing::warn!("could not make {} the primary domain: {e}", domain.domain),
    }
}

/// Where a request for `host` should be sent instead, when it is one of a
/// site's secondary hostnames. A site answers on exactly one address — its
/// primary domain — and every other hostname it owns (the built-in
/// subdomain, a `www.` alias) redirects there with the path intact. Serving
/// the same site on several origins splits its sign-in cookies and members
/// API across them, and duplicates every page for search engines.
async fn canonical_redirect(
    state: &AppState,
    tenant_id: &str,
    host: &str,
    method: &axum::http::Method,
    path: &str,
) -> Option<Response> {
    let primary = pro_db::domains::primary_for_tenant(&state.db, tenant_id).await.ok()??;
    if primary.status != pro_core::DomainStatus::Active
        || pro_core::normalize_host(host) == pro_core::normalize_host(&primary.domain)
    {
        return None;
    }
    Some(moved(state, &primary.domain, method, path))
}

/// The same path on another hostname, which is the main one.
fn moved(state: &AppState, host: &str, method: &axum::http::Method, path: &str) -> Response {
    let location = format!("{}{}", state.config.public_origin(host), path);
    // 301 for reads; 308 keeps a form POST a POST rather than turning it into
    // a GET that drops its body.
    let status = if matches!(*method, axum::http::Method::GET | axum::http::Method::HEAD) {
        axum::http::StatusCode::MOVED_PERMANENTLY
    } else {
        axum::http::StatusCode::PERMANENT_REDIRECT
    };
    // Which of two addresses leads to the other can be changed. A browser that
    // remembered both answers would go round in circles.
    let headers = [(axum::http::header::LOCATION, location), (axum::http::header::CACHE_CONTROL, "no-cache".to_string())];
    (status, headers).into_response()
}

pub async fn verify_domain_now(
    state: &AppState,
    domain: &pro_core::Domain,
) -> Result<pro_proxy::dns::Verdict> {
    let expect = domain_expectation(state);
    let verdict =
        pro_proxy::dns::check(&domain.domain, &domain.verification_token, &expect).await?;

    use pro_core::DomainStatus;
    use pro_proxy::dns::Verdict;

    let (status, error) = match &verdict {
        Verdict::PointsHere => (DomainStatus::Active, None),
        Verdict::OwnershipProven => (DomainStatus::Verified, Some(verdict.message())),
        Verdict::PointsElsewhere { .. } => (DomainStatus::Failed, Some(verdict.message())),
        Verdict::NotFound => (DomainStatus::Pending, Some(verdict.message())),
    };

    pro_db::domains::set_status(&state.db, &domain.id, status, error.as_deref()).await?;

    if status == DomainStatus::Active && domain.status != DomainStatus::Active {
        // Now routable, so the edge's cache has to let go of its "unknown".
        state.tell(crate::state::News::Hosts);
        state.tell(crate::state::News::Certs);

        pro_db::audit::record(
            &state.db,
            "system",
            "domain.verified",
            Some(&domain.tenant_id),
            None,
            serde_json::json!({"domain": domain.domain}),
        )
        .await;

        promote_first_custom_domain(state, domain).await;

        // Tell the customer, since this is the step they were waiting on and
        // DNS propagation means they have no idea when it finished.
        // Once for an address with and without `www`.
        let told = www::twin_of(state, domain).await.ok().flatten().is_some_and(|t| t.status == DomainStatus::Active);
        if let (false, Ok(tenant)) = (told, pro_db::tenants::get(&state.db, &domain.tenant_id).await) {
            if let Ok(account) = pro_db::accounts::get(&state.db, &tenant.account_id).await {
                let live = state.live();
                let _ = state.send(pro_mail::templates::domain_live(
                        &live.platform_name(),
                        &account.email,
                        &account.name,
                        &domain.domain,
                    ))
                    .await;
            }
        }
    }

    Ok(verdict)
}
