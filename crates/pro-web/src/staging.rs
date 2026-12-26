//! A copy of a site to try things out on.
//!
//! It is a site like any other, at an address of its own, so everything that
//! runs a site runs it too. What makes it a copy is `staging_of`: it has no
//! page of its own, is not billed, sends no email, takes no payments, asks
//! visitors for a password, and goes away with the site it was made of.
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::response::Response;
use pro_core::{DomainKind, ProError, Result, StaffRole, Tenant, TenantStatus};
use pro_provision::build::{Content, Setup};
use pro_provision::putback::What;
use serde_json::{json, Value};

use crate::here::{Fields, Here, Side};
use crate::reply::{self, redirect_with};
use crate::rules::{self, Rules};
use crate::state::AppState;
use crate::view::{self, attr, esc, BannerKind, Flash};

/// What is counted when a copy is made and again before it goes live.
const COUNTED: [(&str, &str, &str); 4] =
    [("members", "member", "members"), ("orders", "order", "orders"), ("posts", "post", "posts"), ("pages", "page", "pages")];

pub async fn part(state: &AppState, here: &Here) -> Result<String> {
    let t = &here.tenant;
    let base = here.base();
    let can = here.can(StaffRole::Admin);
    let mut out = crate::restores::progress(state, here, &format!("{base}/staging")).await?;
    let Some(copy) = pro_db::tenants::staging_of(&state.db, &t.id).await? else {
        let has = here.is_owner_side() || state.live().plan_for(t).is_none_or(|p| p.staging);
        out.push_str(&if !has {
            view::empty("Not in your plan", "A staging copy, to try changes on before they are live, comes with a larger plan.", Some(("See the plans", "/dashboard/billing#plans")))
        } else if t.is_demo() {
            view::empty("A demo needs no staging copy", "It goes back to its clean copy every day.", None)
        } else if t.status != TenantStatus::Active {
            view::empty("Not right now", "This site has to be up before a copy of it can be made.", None)
        } else {
            format!(
                r#"<div class="card padded lead-in"><h2>Try it on a copy first</h2>
<p>Make a copy of this site to change its theme, move things around or test an update. The live site does not notice. When it is right, put the theme, the files or everything live.</p>
<ul class="plain"><li>The copy sends no emails and takes no payments.</li><li>Visitors need a password, and search engines are kept out.</li><li>It is not a second site on your plan, and costs nothing.</li></ul>{}</div>"#,
                if can { view::action_button(&format!("{base}/staging/create"), "Make a copy", "", None) } else { String::new() }
            )
        });
        return Ok(out);
    };

    if copy.status == TenantStatus::PendingDeletion {
        out.push_str(&format!(r#"<meta http-equiv="refresh" content="3;url={base}/staging">{}"#, view::banner(BannerKind::Info, "The copy is being deleted.")));
        return Ok(out);
    }
    if copy.status != TenantStatus::Active {
        let again = can.then(|| view::action_button(&format!("{base}/staging/refresh"), "Try again", "small", None)).unwrap_or_default();
        out.push_str(&crate::building::progress(&copy, &format!("{base}/staging"), &again));
        if copy.status == TenantStatus::Failed && can {
            out.push_str(&view::action_button(&format!("{base}/staging/delete"), "Delete the copy", "text danger", None));
        }
        return Ok(out);
    }

    let host = crate::own::host_of(state, &copy).await?;
    let its = here.side.site(&copy.id);
    let password = rules::open_password(state, &copy.id, &rules::load(state, &copy.id).await?);
    out.push_str(&view::rows(&format!(
        "{}{}",
        view::row("sites", "blue", "The copy",
            &format!(r#"<span class="mono">{}</span><br>Made {}."#, esc(&state.config.public_authority(&host)), esc(&view::when(Setup::of(&copy).had["at"].as_str().or(Some(&copy.created_at))))),
            &format!(
                r#"<a class="btn outlined small" href="{its}/look" target="_blank" rel="noopener">Visit</a>{}<a class="btn text small" href="{base}/staging/log">Log</a>"#,
                if can { format!(r#"<a class="btn small" href="{its}/open" target="_blank" rel="noopener">Open admin</a>"#) } else { String::new() },
            )),
        view::row("key", "amber", "Password for visitors", &format!(r#"<code class="long">{}</code> For anybody you want to show the copy to."#, esc(&password)), ""),
    )));
    if !can {
        return Ok(out);
    }

    out.push_str(&view::section("Put it live"));
    let news = news(state, t, &copy).await;
    out.push_str(&match &news {
        Ok(list) if list.is_empty() => String::new(),
        Ok(list) => view::banner(BannerKind::Warn, &format!(
            "<strong>The live site has changed since the copy was made:</strong> {}. “Everything” replaces them with what the copy has. The theme and the files leave them alone.",
            esc(&list.join(", "))
        )),
        Err(_) => view::banner(BannerKind::Warn, "The live site could not be asked what is new on it since the copy was made. “Everything” replaces its members, orders and posts with the copy’s."),
    });
    let choice = |key: &str, title: &str, about: &str, on: bool| {
        format!(r#"<label class="choice"><input type="radio" name="what" value="{key}"{}><span><b>{title}</b><span>{about}</span></span></label>"#, view::flag("checked", on))
    };
    out.push_str(&format!(
        r#"<form method="post" action="{base}/staging/push"><div class="card padded"><div class="choices">{}{}{}</div>
<label class="tick spaced"><input type="checkbox" name="sure" value="1"> Replace the live site’s members, orders and posts, when I choose “Everything”</label>
<p class="hint">A backup of the live site is made first, so this can be undone.</p>
<button class="btn" type="submit">Put it live</button></div></form>"#,
        choice("theme", "Only the theme", "The theme the copy wears, with the changes made to its files.", true),
        choice("files", "All files", "Pictures, other uploads and every theme.", false),
        choice("everything", "Everything", "The live site becomes what the copy is, content and settings included.", false),
    ));

    out.push_str(&view::section("The copy itself"));
    out.push_str(&view::rows(&format!(
        "{}{}",
        view::row("replay", "purple", "Start over", "Throw away what was done on the copy and copy the live site again.",
            &view::action_button(&format!("{base}/staging/refresh"), "Copy again", "outlined small", Some("Copy the live site again?|Everything that was changed on the copy is lost."))),
        view::row("delete", "red", "Delete the copy", "The live site stays as it is.",
            &view::action_button(&format!("{base}/staging/delete"), "Delete", "danger small", Some("Delete the copy?|Everything that was changed on it is lost."))),
    )));
    Ok(out)
}

/// What a site has now, for comparing later.
async fn counts(state: &AppState, tenant: &Tenant) -> Result<Value> {
    crate::sleep::wake(state, tenant).await?;
    let mut counts = crate::site::status(state, tenant).await?.counts;
    if counts.is_object() {
        counts["at"] = json!(pro_core::now_iso());
    }
    Ok(counts)
}

/// “3 new members, 1 new order”.
async fn news(state: &AppState, live: &Tenant, copy: &Tenant) -> Result<Vec<String>> {
    Ok(difference(&Setup::of(copy).had, &counts(state, live).await?))
}

fn difference(had: &Value, has: &Value) -> Vec<String> {
    COUNTED
        .iter()
        .filter_map(|(key, one, many)| {
            let n = has[*key].as_i64()? - had[*key].as_i64()?;
            match n {
                0 => None,
                1 => Some(format!("1 new {one}")),
                n if n > 0 => Some(format!("{n} new {many}")),
                -1 => Some(format!("1 {one} fewer")),
                n => Some(format!("{} {many} fewer", -n)),
            }
        })
        .collect()
}

async fn create(state: &AppState, here: &Here) -> Result<()> {
    let t = &here.tenant;
    if t.is_demo() {
        return Err(ProError::BadRequest("A demo has a clean copy of its own.".into()));
    }
    if !here.is_owner_side() && !state.live().plan_for(t).is_none_or(|p| p.staging) {
        return Err(ProError::PlanLimit { message: "A staging copy comes with a larger plan.".into(), upgrade_url: Some("/dashboard/billing".into()) });
    }
    if pro_db::tenants::staging_of(&state.db, &t.id).await?.is_some() {
        return Err(ProError::Conflict("This site has a staging copy already.".into()));
    }
    let had = counts(state, t).await?;
    let short: String = t.slug.chars().take(50).collect();
    let slug = crate::own::free_slug(state, &format!("{}-staging", short.trim_end_matches('-'))).await?;
    let host = state.config.tenant_host(&slug);
    if pro_db::domains::find_by_host(&state.db, &host).await?.is_some() {
        return Err(ProError::Conflict(format!("{host} is in use by another site.")));
    }
    let copy = pro_db::tenants::create(
        &state.db, &t.account_id, &slug, &format!("{} (staging)", t.name), &t.plan_slug, &pro_core::now_iso(),
        state.config.tenants.port_floor, state.config.tenants.port_ceiling,
    )
    .await?;
    pro_db::domains::add(&state.db, &copy.id, &host, DomainKind::Subdomain, true).await?;
    let setup = Setup { content: Content::CopyOf(t.id.clone()), had, ..Default::default() };
    pro_db::tenants::make_staging(&state.db, &copy.id, t, &serde_json::to_string(&setup)?).await?;
    // Its real members are in it, so nobody just walks in.
    let password: String = pro_core::ids::secret_token().chars().filter(|c| c.is_ascii_alphanumeric()).take(10).collect::<String>().to_lowercase();
    rules::save(state, &copy.id, &Rules { wall: true, password: rules::seal_password(state, &copy.id, &password)?, ..Default::default() }).await?;
    pro_db::jobs::enqueue_unique(&state.db, "build_site", Some(&copy.id), json!({})).await?;
    state.tell(crate::state::News::Hosts);
    Ok(())
}

async fn copy_of(state: &AppState, here: &Here) -> Result<Tenant> {
    pro_db::tenants::staging_of(&state.db, here.id()).await?.ok_or_else(|| ProError::NotFound("This site has no staging copy.".into()))
}

/// Delete a site's staging copy, if it has one.
pub async fn remove(state: &AppState, tenant_id: &str) -> Result<()> {
    if let Some(copy) = pro_db::tenants::staging_of(&state.db, tenant_id).await? {
        pro_db::tenants::schedule_deletion(&state.db, &copy.id, 0).await?;
        state.supervisor.stop(&copy.id).await?;
        pro_db::jobs::enqueue_unique(&state.db, "delete_tenant", Some(&copy.id), json!({})).await?;
        state.tell(crate::state::News::Hosts);
    }
    Ok(())
}

/// `POST …/staging/{create|refresh|delete|push}`.
pub async fn act(side: Side, State(state): State<AppState>, headers: HeaderMap, Path((id, what)): Path<(String, String)>, body: String) -> Response {
    let back = format!("{}/staging", side.site(&id));
    reply::or_redirect(&back, &state.chrome(&headers), async {
        let here = Here::act(&state, &headers, side, &id, StaffRole::Admin).await?;
        here.is_up()?;
        match what.as_str() {
            "create" => {
                create(&state, &here).await?;
                here.note(&state, "tenant.staging_made", json!({})).await;
            }
            "refresh" => {
                let copy = copy_of(&state, &here).await?;
                if copy.status == TenantStatus::Provisioning {
                    return Err(ProError::Conflict("The copy is being made right now.".into()));
                }
                let setup = Setup { content: Content::CopyOf(id.clone()), had: counts(&state, &here.tenant).await?, ..Default::default() };
                pro_db::tenants::set_setup(&state.db, &copy.id, &serde_json::to_string(&setup)?).await?;
                pro_db::tenants::set_status(&state.db, &copy.id, TenantStatus::Provisioning).await?;
                pro_db::jobs::enqueue_unique(&state.db, "build_site", Some(&copy.id), json!({})).await?;
                here.note(&state, "tenant.staging_made", json!({"again": true})).await;
            }
            "delete" => {
                remove(&state, &id).await?;
                here.note(&state, "tenant.staging_deleted", json!({})).await;
            }
            "push" => {
                let form = Fields::parse(&body);
                let copy = copy_of(&state, &here).await?;
                if copy.status != TenantStatus::Active {
                    return Err(ProError::BadRequest("The copy is not ready.".into()));
                }
                let chosen = match form.get("what").as_str() {
                    "theme" => {
                        crate::sleep::wake(&state, &copy).await?;
                        crate::sleep::wake(&state, &here.tenant).await?;
                        let new = crate::site::status(&state, &copy).await?.theme;
                        let old = crate::site::status(&state, &here.tenant).await?.theme;
                        format!("theme:{new}:{old}")
                    }
                    "everything" if !form.has("sure") => {
                        return Err(ProError::BadRequest("“Everything” replaces the live site’s members, orders and posts. Tick the box to say that is all right.".into()));
                    }
                    other => other.to_string(),
                };
                crate::restores::queue(&state, &here, "", &chosen, "push").await?;
            }
            _ => return Err(ProError::NotFound("No such page.".into())),
        }
        Ok(reply::redirect(&back))
    }.await)
}

/// `GET …/staging/log`: the log of the copy, which has no page of its own.
pub async fn log(side: Side, State(state): State<AppState>, headers: HeaderMap, Path(id): Path<String>) -> Response {
    let back = format!("{}/staging", side.site(&id));
    reply::or_redirect(&back, &state.chrome(&headers), async {
        let here = Here::look(&state, &headers, side, &id, StaffRole::Support).await?;
        let copy = copy_of(&state, &here).await?;
        Ok(reply::redirect(&format!("{}/logs/download?log=site", side.site(&copy.id))))
    }.await)
}

/// The copy's part of going live: pack it, and put that over the live site.
pub async fn put_live(state: &AppState, live: &Tenant, what: &What) -> Result<()> {
    let copy = pro_db::tenants::staging_of(&state.db, &live.id)
        .await?
        .filter(|c| c.status == TenantStatus::Active)
        .ok_or_else(|| ProError::NotFound("The staging copy is gone.".into()))?;
    let dir = state.config.tenant_dir(&copy.id);
    let tmp = state.config.data_dir().join("tmp");
    let database = pro_provision::backup::copy_database(&dir, &state.config.tenants.env, &tmp.join(format!("push-{}", live.id))).await?;
    let archive = tmp.join(format!("push-{}.zip", live.id));
    let done = async {
        pro_provision::pack(&dir, &archive, database.clone()).await?;
        pro_provision::putback::put_over(&state.config, &state.supervisor, live, &archive, what).await
    }
    .await;
    let _ = tokio::fs::remove_file(&archive).await;
    if let Some(path) = database {
        let _ = tokio::fs::remove_file(path).await;
    }
    done?;
    if *what == What::Everything {
        // Both have the same content now, so nothing is new since the copy.
        let mut setup = Setup::of(&copy);
        if let Ok(had) = counts(state, live).await {
            setup.had = had;
            pro_db::tenants::set_setup(&state.db, &copy.id, &serde_json::to_string(&setup)?).await?;
        }
    }
    Ok(())
}

/// `redirect_with` for the page a staging copy does not have.
pub fn to_parent(side: Side, copy: &Tenant) -> Option<Response> {
    let parent = copy.staging_of.as_deref()?;
    Some(redirect_with(&format!("{}/staging", side.site(&attr(parent))), Flash::ok("This is the staging copy of this site.")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_new_is_said_in_words() {
        let had = json!({"members": 10, "orders": 2, "posts": 5, "pages": 1});
        let has = json!({"members": 13, "orders": 3, "posts": 5, "pages": 0});
        assert_eq!(difference(&had, &has), ["3 new members", "1 new order", "1 page fewer"]);
        assert!(difference(&had, &had).is_empty());
        assert!(difference(&Value::Null, &has).is_empty(), "nothing is claimed about a copy that did not count");
    }
}
