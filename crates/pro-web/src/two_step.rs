//! Signing in with more than a password: an authenticator app, recovery codes
//! and passkeys. The same for both dashboards; the address says which.
//!
//! A right password alone gives nothing but a short-lived cookie that lets
//! the browser answer the second question. The session begins after that.
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue};
use axum::response::Response;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use pro_core::secret_box::SecretBox;
use pro_core::two_step as codes;
use pro_core::{ProError, Result};
use pro_db::second_steps as rows;
use pro_db::sessions::{self, Subject};
use pro_db::tokens;
use std::collections::HashMap;

use crate::client_ip::ClientAddr;
use crate::here::{Fields, Side};
use crate::reply::{self, redirect_with};
use crate::state::AppState;
use crate::view::{self, attr, esc, Flash};
use crate::{auth, throttle};

const STEP_COOKIE: &str = "pro_step";
/// Where to go once signed in, for somebody who followed an invitation.
pub const NEXT_COOKIE: &str = "pro_next";

impl Side {
    pub fn who(self) -> Subject {
        match self {
            Side::Owner => Subject::Staff,
            Side::Customer => Subject::Account,
        }
    }
    fn root(self) -> &'static str {
        match self {
            Side::Owner => "/owner",
            Side::Customer => "/dashboard",
        }
    }
    fn home(self) -> &'static str {
        match self {
            Side::Owner => "/owner/dashboard",
            Side::Customer => "/dashboard",
        }
    }
}

/// Whoever this is about, customer or staff.
struct Them {
    side: Side,
    id: String,
    email: String,
    name: String,
    password_hash: String,
}

impl Them {
    async fn load(state: &AppState, side: Side, id: &str) -> Result<Them> {
        let (email, name, password_hash, active) = match side {
            Side::Owner => {
                let s = pro_db::staff::get(&state.db, id).await?;
                let active = s.is_active();
                (s.email, s.name, s.password_hash, active)
            }
            Side::Customer => {
                let a = pro_db::accounts::get(&state.db, id).await?;
                let active = a.is_active();
                (a.email, a.name, a.password_hash, active)
            }
        };
        if !active {
            return Err(ProError::Forbidden("This login has been closed.".into()));
        }
        Ok(Them { side, id: id.into(), email, name, password_hash })
    }

    async fn signed_in(state: &AppState, headers: &HeaderMap, side: Side) -> Result<Them> {
        let id = match side {
            Side::Owner => auth::staff(state, headers).await?.id,
            Side::Customer => auth::person(state, headers).await?.id,
        };
        Self::load(state, side, &id).await
    }

    /// A form on their own page, with their password: a stolen cookie is not
    /// enough to change how they sign in.
    async fn sure(state: &AppState, headers: &HeaderMap, side: Side, password: &str) -> Result<Them> {
        auth::require_same_origin(headers, &state.config.host())?;
        let them = Self::signed_in(state, headers, side).await?;
        let tries = [(format!("sure:{}:{}", side.who().as_str(), them.id), throttle::CODE)];
        state.throttle.check(&tries)?;
        if !pro_db::accounts::verify_password(password, &them.password_hash) {
            state.throttle.count(&tries);
            return Err(ProError::BadRequest("Your current password is not correct.".into()));
        }
        Ok(them)
    }

    fn who(&self) -> Subject {
        self.side.who()
    }

    async fn note(&self, state: &AppState, action: &str) {
        let (kind, account) = match self.side {
            Side::Owner => ("staff", None),
            Side::Customer => ("account", Some(self.id.as_str())),
        };
        pro_db::audit::record(&state.db, &format!("{kind}:{}", self.id), &format!("{kind}.{action}"), None, account, serde_json::json!({})).await;
    }

    /// Say by email that how they sign in has changed. Whoever did it without
    /// being them has not got their mailbox too.
    async fn tell(&self, state: &AppState, title: &str, body: &str) {
        let link = state.url(&format!("{}/account", self.side.root()));
        let sent = state.send(pro_mail::templates::about_a_site(&state.platform_name(), &self.email, &self.name, title,
            &[body, "If this was not you, change your password now and tell us."], "Open your account", &link)).await;
        if let Err(e) = sent {
            tracing::warn!("could not say that a sign-in changed: {e}");
        }
    }

    fn aad(&self) -> String {
        format!("two-step:{}:{}", self.who().as_str(), self.id)
    }

    fn secret(&self, state: &AppState, app: &rows::App) -> Result<String> {
        SecretBox::load_or_create(&state.config.data_dir())?
            .open(&app.secret, &self.aad())
            .ok_or_else(|| ProError::Unavailable("Your authenticator app cannot be checked here. Use a recovery code or a passkey, or ask for help.".into()))
    }
}

// ---------------------------------------------------------------------------
// Signing in
// ---------------------------------------------------------------------------

/// The password was right: begin the session, or ask for the second step.
pub async fn after_password(state: &AppState, headers: &HeaderMap, client: ClientAddr, side: Side, id: &str) -> Result<Response> {
    let app = rows::app(&state.db, side.who(), id).await?.is_some_and(|a| a.confirmed);
    let has = app || !rows::passkeys(&state.db, side.who(), id).await?.is_empty();
    let page = if has {
        "step"
    } else if side == Side::Owner && auth::staff_must(state) {
        "setup"
    } else {
        return enter(state, headers, client, side, id, false).await;
    };
    let token = tokens::reissue(&state.db, tokens::SECOND_STEP, side.who().as_str(), id, serde_json::json!({})).await?;
    let mut to = reply::redirect(&format!("{}/signin/{page}", side.root()));
    add_cookie(&mut to, &auth::set_cookie(STEP_COOKIE, &token, state.secure_cookies(), 1));
    Ok(to)
}

fn add_cookie(response: &mut Response, cookie: &str) {
    if let Ok(value) = HeaderValue::from_str(cookie) {
        response.headers_mut().append(header::SET_COOKIE, value);
    }
}

/// Where somebody wanted to go before they had to sign in.
pub fn next(headers: &HeaderMap) -> Option<String> {
    let to = auth::cookie(headers, NEXT_COOKIE)?;
    // Only ever set by the invitation page, and read as if it were not.
    (to.starts_with("/join?token=") && to[12..].bytes().all(|b| b.is_ascii_alphanumeric())).then_some(to)
}

/// Begin a session.
async fn enter(state: &AppState, headers: &HeaderMap, client: ClientAddr, side: Side, id: &str, strong: bool) -> Result<Response> {
    let mut to = reply::redirect(&next(headers).filter(|_| side == Side::Customer).unwrap_or_else(|| side.home().into()));
    begin(state, headers, client, side, id, strong, &mut to).await?;
    Ok(to)
}

async fn begin(state: &AppState, headers: &HeaderMap, client: ClientAddr, side: Side, id: &str, strong: bool, response: &mut Response) -> Result<()> {
    let ip = state.visitor_ip(headers, client).map(|ip| ip.to_string());
    let agent = headers.get("user-agent").and_then(|v| v.to_str().ok());
    let token = sessions::create(&state.db, side.who(), id, ip.as_deref(), agent, strong).await?;
    let (name, days, action, account) = match side {
        Side::Owner => (sessions::staff_cookie_name(state.secure_cookies()), sessions::STAFF_TTL_DAYS, "staff.signed_in", None),
        Side::Customer => (sessions::account_cookie_name(state.secure_cookies()), sessions::ACCOUNT_TTL_DAYS, "account.signed_in", Some(id)),
    };
    pro_db::audit::record(&state.db, &format!("{}:{id}", side.who().as_str()), action, None, account, serde_json::json!({"ip": ip, "two_steps": strong})).await;
    if side == Side::Customer {
        pro_db::accounts::touch_login(&state.db, id).await?;
    }
    add_cookie(response, &auth::set_cookie(name, &token, state.secure_cookies(), days));
    for old in [STEP_COOKIE, NEXT_COOKIE] {
        if auth::cookie(headers, old).is_some() {
            add_cookie(response, &auth::clear_cookie(old, state.secure_cookies()));
        }
    }
    Ok(())
}

/// Whoever got the password right a moment ago.
async fn halfway(state: &AppState, headers: &HeaderMap, side: Side) -> Result<(Them, String)> {
    let token = auth::cookie(headers, STEP_COOKIE).ok_or_else(|| ProError::Unauthorized("Please sign in.".into()))?;
    let claim = tokens::peek(&state.db, tokens::SECOND_STEP, &token).await.map_err(|e| ProError::Unauthorized(e.public_message()))?;
    if claim.subject_type != side.who().as_str() {
        return Err(ProError::Unauthorized("Please sign in.".into()));
    }
    Ok((Them::load(state, side, &claim.subject_id).await?, token))
}

fn gate(state: &AppState, headers: &HeaderMap, title: &str, sub: &str, flash: Option<&Flash>, card: &str, foot: &str) -> Response {
    let html = view::auth_page(title, &state.platform_name(), auth::theme(headers), title, sub, flash, card, foot);
    let mut response = reply::with_passkeys(html);
    response.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// `GET …/signin/step`.
pub async fn step_form(side: Side, State(state): State<AppState>, headers: HeaderMap, Query(query): Query<HashMap<String, String>>) -> Response {
    reply::or_page_or_signin(side.sign_in(), &state.chrome(&headers), async {
        let (them, _) = halfway(&state, &headers, side).await?;
        let app = rows::app(&state.db, them.who(), &them.id).await?.is_some_and(|a| a.confirmed);
        let keys = !rows::passkeys(&state.db, them.who(), &them.id).await?.is_empty();
        let mut card = String::new();
        if app {
            card.push_str(&view::form(&format!("{}/signin/step", side.root()), &format!(
                r#"{}<button class="btn block" type="submit">Continue</button>"#,
                view::field_full("code", "Code", "text", "", Some("The 6 digits in your authenticator app, or one of your recovery codes."), r#" required autocomplete="one-time-code" autocapitalize="none" spellcheck="false" autofocus maxlength="20""#),
            )));
        }
        if keys {
            card.push_str(&sign_in_button(side, !app));
        }
        Ok(gate(&state, &headers, "One more step", &format!("Signing in as {}.", them.email), Flash::from_query(&query).as_ref(), &card,
            &format!(r#"<p class="auth-foot"><a href="{}">Start again</a></p>"#, side.sign_in())))
    }.await)
}

/// `POST …/signin/step`.
pub async fn step(side: Side, State(state): State<AppState>, headers: HeaderMap, client: ClientAddr, body: String) -> Response {
    let back = format!("{}/signin/step", side.root());
    reply::or_redirect(&back, &state.chrome(&headers), async {
        auth::require_same_origin(&headers, &state.config.host())?;
        let (them, token) = halfway(&state, &headers, side).await?;
        let typed = Fields::parse(&body).get("code");
        let tries = [(format!("code:{}:{}", them.who().as_str(), them.id), throttle::CODE)];
        state.throttle.check(&tries)?;
        let wrong = || {
            state.throttle.count(&tries);
            ProError::BadRequest("That code is not right. Codes change every 30 seconds, and each works once.".into())
        };
        let app = rows::app(&state.db, them.who(), &them.id).await?.filter(|a| a.confirmed).ok_or_else(wrong)?;
        let mut left = None;
        if typed.chars().filter(char::is_ascii_alphanumeric).count() == 6 {
            let step = codes::check(&them.secret(&state, &app)?, &typed, chrono::Utc::now().timestamp(), app.last_step).ok_or_else(wrong)?;
            if !rows::spend_step(&state.db, them.who(), &them.id, step).await? {
                return Err(wrong());
            }
        } else {
            left = Some(rows::spend_recovery(&state.db, them.who(), &them.id, &codes::recovery_hash(&typed)).await?.ok_or_else(wrong)?);
        }
        tokens::consume(&state.db, tokens::SECOND_STEP, &token).await?;
        state.throttle.forget(&tries[0].0);
        let to = enter(&state, &headers, client, side, &them.id, true).await?;
        if let Some(left) = left {
            them.note(&state, "recovery_code_used").await;
            them.tell(&state, "A recovery code was used to sign in", &format!("{left} of your recovery codes are left. You can make new ones under Account.")).await;
        }
        Ok(to)
    }.await)
}

// ---- when staff have to, and have not yet --------------------------------

/// The picture and the letters to put into the app.
fn secret_card(state: &AppState, them: &Them, secret: &str, action: &str) -> Result<String> {
    let picture = qr(&codes::address(&state.platform_name(), &them.email, secret))?;
    let spaced = secret.as_bytes().chunks(4).map(|c| String::from_utf8_lossy(c).into_owned()).collect::<Vec<_>>().join(" ");
    Ok(format!(
        r#"<p class="flat">Open an authenticator app on your phone, such as 1Password, Google Authenticator or Apple's Passwords, and scan this:</p>
<div class="qr">{picture}</div><p class="hint" style="text-align:center">Or type it in: <code>{spaced}</code></p>{}"#,
        view::form(action, &format!(
            r#"{}<button class="btn block" type="submit">Turn it on</button>"#,
            view::field_full("code", "The 6 digits it shows", "text", "", None, r#" required inputmode="numeric" autocomplete="one-time-code" maxlength="7""#),
        )),
    ))
}

/// The secret they are setting up. The same one until it is confirmed, so
/// that reloading the page does not undo the scan.
async fn unconfirmed(state: &AppState, them: &Them) -> Result<String> {
    if let Some(app) = rows::app(&state.db, them.who(), &them.id).await? {
        if app.confirmed {
            return Err(ProError::Conflict("Two-step sign-in is on already.".into()));
        }
        if let Ok(secret) = them.secret(state, &app) {
            return Ok(secret);
        }
    }
    let secret = codes::new_secret()?;
    let sealed = SecretBox::load_or_create(&state.config.data_dir())?.seal(&secret, &them.aad())?;
    rows::begin(&state.db, them.who(), &them.id, &sealed).await?;
    Ok(secret)
}

/// Check the first code and turn it on. The recovery codes, to show once.
async fn turn_on(state: &AppState, them: &Them, typed: &str) -> Result<Vec<String>> {
    let tries = [(format!("code:{}:{}", them.who().as_str(), them.id), throttle::CODE)];
    state.throttle.check(&tries)?;
    let secret = unconfirmed(state, them).await?;
    let Some(step) = codes::check(&secret, typed, chrono::Utc::now().timestamp(), 0) else {
        state.throttle.count(&tries);
        return Err(ProError::BadRequest("That code is not right. Check that your phone's clock is, and try the next code.".into()));
    };
    let new = codes::recovery_codes()?;
    rows::confirm(&state.db, them.who(), &them.id, &new.iter().map(|c| codes::recovery_hash(c)).collect::<Vec<_>>()).await?;
    rows::spend_step(&state.db, them.who(), &them.id, step).await?;
    them.note(state, "two_step_on").await;
    Ok(new)
}

fn codes_card(new: &[String], on: &str) -> String {
    format!(
        r#"<p class="flat">Each of these signs you in once, when your phone is not there. Keep them where you keep important papers. They are not shown again.</p>
<pre class="codes">{}</pre><a class="btn block" href="{on}">I have kept them</a>"#,
        esc(&new.join("\n")),
    )
}

pub async fn setup_form(State(state): State<AppState>, headers: HeaderMap, Query(query): Query<HashMap<String, String>>) -> Response {
    reply::or_page_or_signin(Side::Owner.sign_in(), &state.chrome(&headers), async {
        let (them, _) = halfway(&state, &headers, Side::Owner).await?;
        let secret = unconfirmed(&state, &them).await?;
        Ok(gate(&state, &headers, "Set up two steps", "Everybody on the staff signs in with a code as well as a password.", Flash::from_query(&query).as_ref(),
            &secret_card(&state, &them, &secret, "/owner/signin/setup")?, ""))
    }.await)
}

pub async fn setup(State(state): State<AppState>, headers: HeaderMap, client: ClientAddr, body: String) -> Response {
    reply::or_redirect("/owner/signin/setup", &state.chrome(&headers), async {
        auth::require_same_origin(&headers, &state.config.host())?;
        let (them, token) = halfway(&state, &headers, Side::Owner).await?;
        let new = turn_on(&state, &them, &Fields::parse(&body).get("code")).await?;
        tokens::consume(&state.db, tokens::SECOND_STEP, &token).await?;
        let mut page = gate(&state, &headers, "Keep these codes", "Two-step sign-in is on.", None, &codes_card(&new, "/owner/dashboard"), "");
        begin(&state, &headers, client, Side::Owner, &them.id, true, &mut page).await?;
        Ok(page)
    }.await)
}

// ---------------------------------------------------------------------------
// Passkeys
// ---------------------------------------------------------------------------

/// The button on the sign-in pages. The script shows it where the browser can
/// do it.
pub fn sign_in_button(side: Side, only: bool) -> String {
    format!(
        r#"{}<form method="post" action="{root}/signin/passkey" data-passkey="{root}/signin/passkey/challenge" hidden>{fields}<button class="btn {} block" type="submit">{} Sign in with a passkey</button><p class="hint bad" data-passkey-said role="alert" hidden></p></form><script src="/assets/passkey.js" defer></script>"#,
        if only { r#"<p class="hint" data-passkey-none>Your passkey is needed here, and this browser cannot use one.</p>"# } else { "" },
        if only { "" } else { "tonal" },
        view::svg("key"),
        root = side.root(),
        fields = hidden(&["id", "client", "data", "signature"]),
    )
}

fn hidden(names: &[&str]) -> String {
    names.iter().map(|n| format!(r#"<input type="hidden" name="{n}" value="">"#)).collect()
}

const SCRIPT: &str = include_str!("../assets/passkey.js");

pub async fn script() -> Response {
    reply::landing_asset(SCRIPT, "text/javascript; charset=utf-8")
}

/// `POST …/signin/passkey/challenge`.
pub async fn challenge(State(state): State<AppState>, headers: HeaderMap, client: ClientAddr) -> Response {
    json_or(async {
        auth::require_same_origin(&headers, &state.config.host())?;
        state.throttle.take(&throttle::ip_keys("passkey", state.visitor_ip(&headers, client), throttle::SIGNIN_IP))?;
        let challenge = tokens::issue(&state.db, tokens::PASSKEY, "anybody", "", serde_json::json!({})).await?;
        Ok(serde_json::json!({"challenge": challenge, "host": state.config.host()}))
    }.await)
}

fn json_or(result: Result<serde_json::Value>) -> Response {
    match result {
        Ok(v) => reply::json(axum::http::StatusCode::OK, v),
        Err(e) => reply::json_error(&e),
    }
}

/// Where the browser says it is, without a path.
fn origin(state: &AppState) -> String {
    let url = state.config.canonical_url();
    let end = url.find("://").and_then(|at| url[at + 3..].find('/').map(|n| at + 3 + n)).unwrap_or(url.len());
    url[..end].to_string()
}

/// Check what came back, and use up the question it answers.
async fn answer(state: &AppState, f: &Fields, kind: &str, whose: (&str, &str)) -> Result<codes::Seen> {
    let (client, data) = (f.get("client"), f.get("data"));
    let seen = codes::read(&codes::Answer { client_data: &client, authenticator_data: &data }, kind, &origin(state), &state.config.host())?;
    let claim = tokens::consume(&state.db, tokens::PASSKEY, &seen.challenge).await?;
    if (claim.subject_type.as_str(), claim.subject_id.as_str()) != whose {
        return Err(ProError::Unauthorized("That passkey was not accepted. Please try again.".into()));
    }
    Ok(seen)
}

/// `POST …/signin/passkey`: a passkey is both steps in one.
pub async fn sign_in(side: Side, State(state): State<AppState>, headers: HeaderMap, client: ClientAddr, body: String) -> Response {
    reply::or_redirect(side.sign_in(), &state.chrome(&headers), async {
        auth::require_same_origin(&headers, &state.config.host())?;
        let tries = throttle::ip_keys("passkey-wrong", state.visitor_ip(&headers, client), throttle::SIGNIN_IP);
        state.throttle.check(&tries)?;
        let f = Fields::parse(&body);
        let checked = async {
            let seen = answer(&state, &f, "webauthn.get", ("anybody", "")).await?;
            let key = rows::find_passkey(&state.db, side.who(), &f.get("id")).await?.ok_or_else(|| {
                ProError::Unauthorized("That passkey is not known here. It may have been removed, or belong to the other dashboard.".into())
            })?;
            seen.signed_by(&codes::unb64(&key.public_key)?, key.alg, &codes::unb64(&f.get("signature"))?)?;
            // Keys that count do so upwards. Going back means there are two.
            if seen.counter != 0 && seen.counter <= key.counter {
                return Err(ProError::Unauthorized("That passkey was not accepted. Please use another way to sign in.".into()));
            }
            Ok((key, seen.counter))
        }
        .await;
        let (key, counter) = checked.inspect_err(|_| state.throttle.count(&tries))?;
        let them = Them::load(&state, side, &key.subject_id).await?;
        rows::used_passkey(&state.db, &key.id, counter).await?;
        enter(&state, &headers, client, side, &them.id, true).await
    }.await)
}

/// `POST …/account/passkeys/challenge`.
pub async fn new_challenge(side: Side, State(state): State<AppState>, headers: HeaderMap) -> Response {
    json_or(async {
        auth::require_same_origin(&headers, &state.config.host())?;
        let them = Them::signed_in(&state, &headers, side).await?;
        let challenge = tokens::reissue(&state.db, tokens::PASSKEY, side.who().as_str(), &them.id, serde_json::json!({})).await?;
        let have: Vec<String> = rows::passkeys(&state.db, them.who(), &them.id).await?.into_iter().map(|k| k.credential_id).collect();
        Ok(serde_json::json!({
            "challenge": challenge, "host": state.config.host(), "platform": state.platform_name(), "algs": codes::ALGS, "have": have,
            // Which of the two dashboards is part of the name the browser
            // shows, for an owner who is a customer as well.
            "user": {"id": format!("{}:{}", side.who().as_str(), them.id), "email": if side == Side::Owner { format!("{} (console)", them.email) } else { them.email.clone() }, "name": them.name},
        }))
    }.await)
}

/// `POST …/account/passkeys`.
pub async fn add_passkey(side: Side, State(state): State<AppState>, headers: HeaderMap, body: String) -> Response {
    let back = format!("{}/account", side.root());
    reply::or_redirect(&back, &state.chrome(&headers), async {
        let f = Fields::parse(&body);
        let them = Them::sure(&state, &headers, side, &f.raw("password")).await?;
        let seen = answer(&state, &f, "webauthn.create", (side.who().as_str(), &them.id)).await?;
        let alg: i64 = f.get("alg").parse().unwrap_or(0);
        let (id, key) = (f.get("id"), f.get("key"));
        if id.is_empty() || id.len() > 1_400 || !codes::is_usable_key(&codes::unb64(&key)?, alg) {
            return Err(ProError::BadRequest("This kind of passkey cannot be used here.".into()));
        }
        let name = f.get("name").chars().take(60).collect::<String>();
        rows::add_passkey(&state.db, them.who(), &them.id, &id, &key, alg, seen.counter, if name.is_empty() { "Passkey" } else { &name }).await?;
        them.note(&state, "passkey_added").await;
        them.tell(&state, "A passkey was added to your account", "It can be used to sign in without your password.").await;
        Ok(redirect_with(&back, Flash::ok("Passkey added. You can sign in with it from now on.")))
    }.await)
}

pub async fn remove_passkey(side: Side, State(state): State<AppState>, headers: HeaderMap, Path(id): Path<String>) -> Response {
    let back = format!("{}/account", side.root());
    reply::or_redirect(&back, &state.chrome(&headers), async {
        auth::require_same_origin(&headers, &state.config.host())?;
        let them = Them::signed_in(&state, &headers, side).await?;
        let app = rows::app(&state.db, them.who(), &them.id).await?.is_some_and(|a| a.confirmed);
        if !app && rows::passkeys(&state.db, them.who(), &them.id).await?.len() == 1 && side == Side::Owner && auth::staff_must(&state) {
            return Err(ProError::BadRequest("Staff sign in with two steps here. Set up an app or another passkey before you remove this one.".into()));
        }
        rows::remove_passkey(&state.db, them.who(), &them.id, &id).await?;
        them.note(&state, "passkey_removed").await;
        Ok(redirect_with(&back, Flash::ok("Passkey removed. Delete it on your device as well.")))
    }.await)
}

// ---------------------------------------------------------------------------
// On the account page
// ---------------------------------------------------------------------------

/// The part of an account page about signing in.
pub async fn section(state: &AppState, side: Side, id: &str) -> Result<String> {
    let root = side.root();
    let app = rows::app(&state.db, side.who(), id).await?.filter(|a| a.confirmed);
    let must = side == Side::Owner && auth::staff_must(state);
    let mut list = String::new();
    list.push_str(&match &app {
        None => view::row("shield", "slate", "Authenticator app", "Not set up. With it, somebody who learns your password still cannot get in.",
            &format!(r#"<a class="btn small" href="{root}/account/two-step">Set up</a>"#)),
        Some(a) => view::row("shield", "green", "Authenticator app", &format!("On since {}. {} recovery codes left.", esc(&view::when(Some(&a.since))), a.recovery.len()),
            &format!(
                "{}{}",
                with_password(&format!("{root}/account/two-step/codes"), "New recovery codes", "outlined small", "Make new recovery codes?", "The old ones stop working."),
                if must { String::new() } else { with_password(&format!("{root}/account/two-step/off"), "Turn off", "text danger small", "Turn it off?", "Your password alone will be enough to sign in again.") },
            )),
    });
    let keys = rows::passkeys(&state.db, side.who(), id).await?;
    for k in &keys {
        list.push_str(&view::row("key", "purple", &k.name, &format!("Passkey, added {}. {}", esc(&view::when(Some(&k.created_at))),
            match &k.last_used_at { Some(at) => format!("Last used {}.", esc(&view::when(Some(at)))), None => "Not used yet.".into() }),
            &view::action_button(&format!("{root}/account/passkeys/{}/remove", k.id), "Remove", "text danger small", Some("Remove this passkey?|It no longer signs you in. The one on your device stays there until you delete it."))));
    }
    Ok(format!(
        r#"{}{}<div class="card padded"><p class="card-title">Add a passkey</p><p class="hint">Sign in with your fingerprint, your face or your device's PIN, without a password.</p>
<p class="hint" data-passkey-none>This browser cannot make one, or it needs the address to be secure (https).</p>
<form method="post" action="{root}/account/passkeys" data-passkey="{root}/account/passkeys/challenge" hidden>{}{}<button class="btn outlined" type="submit">{} Add a passkey</button><p class="hint bad" data-passkey-said role="alert" hidden></p></form></div><script src="/assets/passkey.js" defer></script>"#,
        view::section("Two-step sign-in"),
        view::rows(&list),
        hidden(&["id", "client", "data", "key", "alg"]),
        view::grid(&[
            view::field_full("name", "Name", "text", "", Some("So that you know it again, such as “Work laptop”."), r#" maxlength="60" required"#),
            view::field_full("password", "Current password", "password", "", None, r#" required autocomplete="current-password""#),
        ]),
        view::svg("key"),
    ))
}

/// A button that asks for the password in its small window.
fn with_password(action: &str, label: &str, class: &str, question: &str, text: &str) -> String {
    let id = attr(&action.replace('/', "-"));
    format!(
        r#"<form method="post" action="{}" class="inline"><details class="confirm"><summary class="btn {class}">{label}</summary><div class="pop"><p class="pop-title">{question}</p><p>{text}</p>
<label class="field" for="pw{id}"><input type="password" id="pw{id}" name="password" placeholder=" " required autocomplete="current-password"><span>Current password</span></label><div><button class="btn {class}" type="submit">{label}</button></div></div></details></form>"#,
        attr(action),
    )
}

fn in_dashboard(state: &AppState, headers: &HeaderMap, side: Side, who: &Shown, flash: Option<&Flash>, body: &str) -> Response {
    let theme = auth::theme(headers);
    let mut response = match who {
        Shown::Staff(m) => crate::console::shell(state, theme, "Two-step sign-in", crate::console::Tab::Account, m, flash, body),
        Shown::Account(a) => crate::dashboard::shell(state, theme, "Two-step sign-in", crate::dashboard::Tab::Account, a, flash, body),
    };
    let _ = side;
    response.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

enum Shown {
    Staff(Box<pro_core::Staff>),
    Account(Box<auth::Acting>),
}

async fn shown(state: &AppState, headers: &HeaderMap, side: Side) -> Result<Shown> {
    Ok(match side {
        Side::Owner => Shown::Staff(Box::new(auth::staff(state, headers).await?)),
        Side::Customer => Shown::Account(Box::new(auth::account(state, headers, pro_core::Need::Look).await?)),
    })
}

/// `GET …/account/two-step`.
pub async fn app_form(side: Side, State(state): State<AppState>, headers: HeaderMap, Query(query): Query<HashMap<String, String>>) -> Response {
    reply::or_page_or_signin(side.sign_in(), &state.chrome(&headers), async {
        let who = shown(&state, &headers, side).await?;
        let them = Them::signed_in(&state, &headers, side).await?;
        if rows::app(&state.db, them.who(), &them.id).await?.is_some_and(|a| a.confirmed) {
            return Ok(reply::redirect(&format!("{}/account", side.root())));
        }
        let secret = unconfirmed(&state, &them).await?;
        let body = format!(
            r#"{}<div class="card padded narrow">{}</div>"#,
            view::page_head("Set up an authenticator app", "From then on you type a code from your phone after your password.", ""),
            secret_card(&state, &them, &secret, &format!("{}/account/two-step", side.root()))?,
        );
        Ok(in_dashboard(&state, &headers, side, &who, Flash::from_query(&query).as_ref(), &body))
    }.await)
}

pub async fn app_on(side: Side, State(state): State<AppState>, headers: HeaderMap, body: String) -> Response {
    let back = format!("{}/account/two-step", side.root());
    reply::or_redirect(&back, &state.chrome(&headers), async {
        auth::require_same_origin(&headers, &state.config.host())?;
        let who = shown(&state, &headers, side).await?;
        let them = Them::signed_in(&state, &headers, side).await?;
        let new = turn_on(&state, &them, &Fields::parse(&body).get("code")).await?;
        them.tell(&state, "Two-step sign-in is on", "From now on you type a code from your authenticator app after your password.").await;
        Ok(show_codes(&state, &headers, side, &who, &new, "Two-step sign-in is on"))
    }.await)
}

fn show_codes(state: &AppState, headers: &HeaderMap, side: Side, who: &Shown, new: &[String], title: &str) -> Response {
    let body = format!(
        r#"{}<div class="card padded narrow">{}</div>"#,
        view::page_head(title, "Keep these recovery codes.", ""),
        codes_card(new, &format!("{}/account", side.root())),
    );
    in_dashboard(state, headers, side, who, None, &body)
}

pub async fn new_codes(side: Side, State(state): State<AppState>, headers: HeaderMap, body: String) -> Response {
    let back = format!("{}/account", side.root());
    reply::or_redirect(&back, &state.chrome(&headers), async {
        let them = Them::sure(&state, &headers, side, &Fields::parse(&body).raw("password")).await?;
        let who = shown(&state, &headers, side).await?;
        if !rows::app(&state.db, them.who(), &them.id).await?.is_some_and(|a| a.confirmed) {
            return Err(ProError::BadRequest("Set up an authenticator app first.".into()));
        }
        let new = codes::recovery_codes()?;
        rows::confirm(&state.db, them.who(), &them.id, &new.iter().map(|c| codes::recovery_hash(c)).collect::<Vec<_>>()).await?;
        them.note(&state, "recovery_codes_made").await;
        Ok(show_codes(&state, &headers, side, &who, &new, "New recovery codes"))
    }.await)
}

pub async fn app_off(side: Side, State(state): State<AppState>, headers: HeaderMap, body: String) -> Response {
    let back = format!("{}/account", side.root());
    reply::or_redirect(&back, &state.chrome(&headers), async {
        let them = Them::sure(&state, &headers, side, &Fields::parse(&body).raw("password")).await?;
        if side == Side::Owner && auth::staff_must(&state) && rows::passkeys(&state.db, them.who(), &them.id).await?.is_empty() {
            return Err(ProError::BadRequest("Staff sign in with two steps here.".into()));
        }
        rows::remove(&state.db, them.who(), &them.id).await?;
        them.note(&state, "two_step_off").await;
        them.tell(&state, "Two-step sign-in was turned off", "Your password alone is enough to sign in again.").await;
        Ok(redirect_with(&back, Flash::ok("The authenticator app is no longer asked for.")))
    }.await)
}

/// Take every second step away from somebody who lost it. By staff, or by an
/// owner for one of the staff.
pub async fn reset(state: &AppState, side: Side, id: &str, by: &str) -> Result<()> {
    rows::reset(&state.db, side.who(), id).await?;
    sessions::destroy_all(&state.db, side.who(), id).await?;
    let (action, account) = if side == Side::Owner { ("staff.two_step_reset", None) } else { ("account.two_step_reset", Some(id)) };
    pro_db::audit::record(&state.db, by, action, None, account, serde_json::json!({"for": id})).await;
    if let Ok(them) = Them::load(state, side, id).await {
        them.tell(state, "Two-step sign-in was reset", "Support removed your authenticator app and passkeys because you asked for it. Your password is enough to sign in until you set them up again.").await;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// The picture
// ---------------------------------------------------------------------------

/// A QR code as SVG, dark on light in both colour schemes: many cameras do
/// not read the other way round.
fn qr(text: &str) -> Result<String> {
    let code = qrcode::QrCode::with_error_correction_level(text, qrcode::EcLevel::M).map_err(ProError::internal)?;
    let width = code.width();
    let mut path = String::new();
    for (i, colour) in code.to_colors().into_iter().enumerate() {
        if colour == qrcode::Color::Dark {
            path.push_str(&format!("M{} {}h1v1h-1z", i % width + 4, i / width + 4));
        }
    }
    let all = width + 8;
    Ok(format!(
        r##"<svg viewBox="0 0 {all} {all}" role="img" aria-label="QR code for your authenticator app" shape-rendering="crispEdges"><rect width="{all}" height="{all}" fill="#fff"/><path fill="#000" d="{path}"/></svg>"##
    ))
}

/// A question for tests that play the browser's part.
pub fn b64(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}
