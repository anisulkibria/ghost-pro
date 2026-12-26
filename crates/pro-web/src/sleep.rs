//! Stopping sites nobody is visiting, and starting them again in time.
//!
//! A site's timers run inside the site, so one that is stopped publishes
//! nothing, reminds nobody and retries nothing. Before stopping a site the
//! platform therefore asks it two things: is it in the middle of something,
//! and when does it next have work. The answer to the second is kept in
//! `next_wake_at`, and the site is started a minute before.
//!
//! `next_wake_at` is empty while a site runs. So a platform that was killed
//! before it could ask anybody anything starts those sites again when it
//! comes back, asks them, and puts them to sleep properly.
use chrono::{DateTime, Duration, Utc};
use pro_core::{Result, Tenant, TenantStatus};

use crate::site;
use crate::state::AppState;

/// A site is started this long before its work is due: time enough to start,
/// and for its own timers to take their first look.
const EARLY: i64 = 75;
/// Not worth stopping a site that has to be back within this.
const SOON: i64 = 5 * 60;
/// Every site runs at least this often, for work it did not know to mention.
const AT_LEAST_EVERY: i64 = 24 * 3600;
/// After it starts, a site is left running this long before it can be put
/// back to sleep. Some timers take their first look after a minute and a half.
pub const SETTLE_SECS: i64 = 180;
/// Sites started per round. They are heaviest while starting, and after a
/// restart of the platform there can be many.
const WAKE_AT_ONCE: usize = 5;

/// What became of an attempt to put a site to sleep.
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    Asleep,
    /// Left running, and why.
    Awake(String),
}

/// What to do with a site, going by what it said. `None` when it could not
/// answer, as a CMS older than the platform cannot.
fn decide(answer: Option<&site::Status>, now: DateTime<Utc>) -> std::result::Result<Option<DateTime<Utc>>, String> {
    let Some(status) = answer else {
        return Err("it cannot say when it next has work".into());
    };
    if !status.busy.is_empty() {
        return Err(status.busy.join(" and "));
    }
    if status.next_work_at.is_some_and(|at| at < now + Duration::seconds(SOON)) {
        return Err("it has work in a moment".into());
    }
    let latest = now + Duration::seconds(AT_LEAST_EVERY);
    Ok(Some(status.next_work_at.map_or(latest, |at| at.min(latest))))
}

/// Put one site to sleep, unless it has a reason to stay up.
///
/// `insist` is for when somebody pressed Stop: the site is stopped whatever
/// it says, but still asked, so that it comes back on time.
pub async fn put_to_sleep(state: &AppState, tenant: &Tenant, insist: bool) -> Result<Outcome> {
    let answer = match site::status(state, tenant).await {
        Ok(status) => Some(status),
        Err(e) => {
            tracing::debug!(tenant = %tenant.slug, "{e}");
            None
        }
    };
    let wake_at = match decide(answer.as_ref(), Utc::now()) {
        Ok(at) => at,
        Err(why) if !insist => return Ok(Outcome::Awake(why)),
        Err(_) => answer.as_ref().and_then(|s| s.next_work_at),
    };
    // The last word on its usage until it runs again.
    if let Some(status) = &answer {
        if let Err(e) = site::remember(state, tenant, status).await {
            tracing::warn!(tenant = %tenant.slug, "could not keep its usage: {e}");
        }
    }
    state.supervisor.stop(&tenant.id).await?;
    pro_db::tenants::set_next_wake(&state.db, &tenant.id, Some(wake_at.unwrap_or_else(|| {
        // Stopped by hand without an answer: tomorrow, rather than at once.
        Utc::now() + Duration::seconds(AT_LEAST_EVERY)
    })))
    .await?;
    Ok(Outcome::Asleep)
}

/// Start a site, and note that its next wake is unknown again.
pub async fn wake(state: &AppState, tenant: &Tenant) -> Result<bool> {
    let started = state.supervisor.visit(tenant).await? == pro_supervisor::StartOutcome::Started;
    // Whoever started it notes this.
    if started && state.role.has_the_sites() {
        pro_db::tenants::set_next_wake(&state.db, &tenant.id, None).await?;
    }
    Ok(started)
}

/// Make room for one more running site, if the platform is at its ceiling.
///
/// The one visited longest ago goes first. A busy one is never chosen: going
/// one over the ceiling for a few minutes is better than half a newsletter.
pub async fn make_room(state: &AppState) -> Result<()> {
    let most = state.live().max_running();
    if state.supervisor.running_count() < most {
        return Ok(());
    }
    let all = pro_db::tenants::list(&state.db, None, None, 100_000, 0).await?;
    for id in state.supervisor.oldest_first(&all) {
        if state.supervisor.running_count() < most {
            return Ok(());
        }
        let Some(tenant) = all.iter().find(|t| t.id == id && !t.always_on) else { continue };
        match site::status(state, tenant).await {
            Ok(status) if !status.busy.is_empty() => continue,
            _ => {}
        }
        tracing::info!(tenant = %tenant.slug, "at the ceiling of {most} running sites; putting this one to sleep");
        put_to_sleep(state, tenant, true).await?;
    }
    if state.supervisor.running_count() >= most {
        tracing::warn!("every one of the {most} running sites is busy; going over the ceiling");
    }
    Ok(())
}

/// One round of the sweeper: start what has work, stop what has not.
pub async fn round(state: &AppState) -> Result<()> {
    let live = state.live();
    let tenants = pro_db::tenants::list(&state.db, None, None, 100_000, 0).await?;

    let due = pro_db::tenants::due_to_wake(&state.db, Utc::now() + Duration::seconds(EARLY)).await?;
    let mut woken = 0;
    for id in due {
        if woken >= WAKE_AT_ONCE || state.supervisor.running_count() >= live.max_running() {
            break;
        }
        let Some(tenant) = tenants.iter().find(|t| t.id == id && t.status == TenantStatus::Active) else { continue };
        if state.supervisor.is_running(&tenant.id) {
            continue;
        }
        woken += 1;
        match wake(state, tenant).await {
            Ok(_) => tracing::info!(tenant = %tenant.slug, "started: it has work to do"),
            Err(e) => {
                // Broken, most likely. Tried again, but not every minute.
                tracing::warn!(tenant = %tenant.slug, "could not start it for its work: {e}");
                let later = Utc::now() + Duration::minutes(30);
                pro_db::tenants::set_next_wake(&state.db, &tenant.id, Some(later)).await?;
            }
        }
    }

    for id in state.supervisor.idle_candidates(&tenants, live.idle_timeout_secs(), SETTLE_SECS) {
        let Some(tenant) = tenants.iter().find(|t| t.id == id && !t.always_on) else { continue };
        match put_to_sleep(state, tenant, false).await {
            Ok(Outcome::Asleep) => tracing::info!(tenant = %tenant.slug, "nobody is visiting; asleep"),
            Ok(Outcome::Awake(why)) => tracing::debug!(tenant = %tenant.slug, "kept running: {why}"),
            Err(e) => tracing::warn!(tenant = %tenant.slug, "could not put it to sleep: {e}"),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn says(busy: &[&str], next_in: Option<i64>) -> site::Status {
        site::Status {
            busy: busy.iter().map(|s| s.to_string()).collect(),
            next_work_at: next_in.map(|s| Utc::now() + Duration::seconds(s)),
            ..Default::default()
        }
    }

    #[test]
    fn a_site_sleeps_until_its_next_work() {
        let now = Utc::now();
        let s = says(&[], Some(7200));
        assert_eq!(decide(Some(&s), now).unwrap(), s.next_work_at);
    }

    #[test]
    fn a_site_with_nothing_ahead_still_runs_once_a_day() {
        let now = Utc::now();
        let tomorrow = Some(now + Duration::seconds(AT_LEAST_EVERY));
        assert_eq!(decide(Some(&says(&[], None)), now).unwrap(), tomorrow);
        assert_eq!(decide(Some(&says(&[], Some(30 * 86400))), now).unwrap(), tomorrow);
    }

    #[test]
    fn a_site_stays_up_when_it_is_busy_nearly_due_or_too_old_to_ask() {
        let now = Utc::now();
        assert_eq!(decide(Some(&says(&["sending a newsletter"], None)), now).unwrap_err(), "sending a newsletter");
        assert!(decide(Some(&says(&[], Some(60))), now).is_err());
        assert!(decide(None, now).is_err());
    }
}
