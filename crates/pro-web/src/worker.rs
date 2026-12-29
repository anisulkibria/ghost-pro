//! The background loops.
//!
//! Three of them, deliberately separate because they want different cadences
//! and a slow one must not delay a fast one:
//!
//! * **jobs** — the durable queue: DNS checks, backups, deletions, storage
//!   measurement. Claimed from the database, so a restart loses nothing.
//!   Domain checks have a worker of their own.
//! * **hibernation** — stop sites with no traffic. Frequent and cheap.
//! * **housekeeping** — dunning, expired trials, purges. Hourly; each pass is
//!   a handful of queries.
//!
//! Every loop is written so that a failure in one iteration is logged and the
//! loop continues. A platform where the dunning sweep stops because one
//! customer's record is odd is worse than one that skips that customer and
//! says so.
use pro_core::{Result, TenantStatus};
use pro_db::jobs::Lane;
use std::time::Duration;

use crate::state::AppState;

/// Native analytics has its own cadence and persistent retry state, so a slow
/// report service never holds the provisioning/backup job queue.
pub async fn run_click(state: AppState) {
    match pro_provision::click::Settings::load(&state.config) {
        Ok(Some(settings)) => {
            if let Err(e)=pro_provision::click::reconcile(&state.db, &settings).await {tracing::error!("Click reconciliation: {e}");}
        },
        Ok(None)=>return,
        Err(_)=>{tracing::error!("Invalid native Click configuration");return;}
    }
    loop {
        if pro_provision::click::sync_once(&state.db,&state.config,&state.supervisor).await.is_err() {tracing::warn!("Click synchronization failed; pending state retained");}
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

/// Claim and run jobs, forever.
pub async fn run_jobs(state: AppState) {
    // Anything left `running` by a previous process would never be claimed
    // again, because claiming only looks at `pending`.
    if let Err(e) = pro_db::jobs::requeue_orphans(&state.db).await {
        tracing::error!("could not recover interrupted jobs: {e}");
    }

    if let Err(e) = crate::selling::fill_in_prices(&state).await {
        tracing::error!("could not note what subscriptions cost: {e}");
    }

    // Reconcile existing sites with file/owner/dashboard settings after deployment or a restart.
    if let Err(e) = pro_db::jobs::enqueue_unique(&state.db, "sync_tenant_mail", None, serde_json::json!({})).await {
        tracing::error!("could not queue tenant mail reconciliation: {e}");
    }
    // Two at a time, so that a large backup does not make everybody wait.
    tokio::join!(
        worker(&state, Lane::Dns),
        worker(&state, Lane::Work),
        worker(&state, Lane::Work),
    );
}

async fn worker(state: &AppState, lane: Lane) {
    loop {
        match pro_db::jobs::claim(&state.db, lane).await {
            Ok(Some(job)) => {
                let started = std::time::Instant::now();
                let outcome = run_job(state, &job).await;
                match outcome {
                    Ok(()) => {
                        tracing::debug!(
                            job = %job.kind,
                            "completed in {} ms",
                            started.elapsed().as_millis()
                        );
                        if let Err(e) = pro_db::jobs::complete(&state.db, &job.id).await {
                            tracing::error!("could not mark job {} done: {e}", job.id);
                        }
                    }
                    Err(e) => {
                        if let Err(inner) = pro_db::jobs::fail(&state.db, &job, &e.to_string()).await
                        {
                            tracing::error!("could not record job failure: {inner}");
                        }
                    }
                }
                // Straight on to the next: a queue with work in it should
                // drain rather than wait.
                continue;
            }
            Ok(None) => {}
            Err(e) => tracing::error!("could not claim a job: {e}"),
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

async fn run_job(state: &AppState, job: &pro_db::jobs::Job) -> Result<()> {
    match job.kind.as_str() {
        "sync_tenant_mail" => sync_tenant_mail_job(state, job).await,
        "apply_tenant_mail" => apply_tenant_mail_job(state, job).await,
        "verify_domain" => verify_domain_job(state, job).await,
        "backup_tenant" => backup_job(state, job).await,
        "copy_backup" => crate::offsite::copy(state, job.payload["backup_id"].as_str().unwrap_or_default()).await,
        "build_site" | "reset_demo" | "rebuild_demo" | "restart_site" => {
            let id = job.tenant_id.as_deref().unwrap_or_default();
            let tenant = pro_db::tenants::get(&state.db, id).await?;
            match job.kind.as_str() {
                "build_site" => crate::building::build_job(state, &tenant).await,
                "reset_demo" => crate::demos::reset_job(state, &tenant).await,
                "rebuild_demo" => crate::demos::rebuild_job(state, &tenant).await,
                // A sleeping one reads everything afresh when it next starts.
                _ if state.supervisor.is_running(&tenant.id) => state.supervisor.restart(&tenant).await,
                _ => Ok(()),
            }
        }
        "put_back" => crate::restores::put_back_job(state, &tenant_of(state, job).await?, job.payload["restore_id"].as_str().unwrap_or_default()).await,
        "renew_shares" => {
            state.set_shares();
            for t in pro_db::tenants::list(&state.db, None, None, 100_000, 0).await? {
                state.supervisor.renew_share(&t).await?;
            }
            Ok(())
        }
        "export_site" => crate::restores::make(state, &tenant_of(state, job).await?, "export").await.map(|_| ()),
        "email_notices" => crate::notices::send_emails(state).await,
        "send_hook" => crate::hooks::send(state, job.payload["message"].as_str().unwrap_or_default()).await,
        "update_site" => crate::versions::one(state, &tenant_of(state, job).await?).await,
        "sync_demos" => crate::demos::sync_job(state).await,
        "backup_platform" => crate::offsite::platform_backup(state).await,
        "restore_tenant" => restore_job(state, job).await,
        "delete_tenant" => delete_job(state, job).await,
        "sample_usage" => sample_usage_job(state, job).await,
        other => {
            // A job kind this version does not know is a downgrade, not a
            // transient failure — retrying it would never help.
            tracing::warn!("ignoring unknown job kind {other}");
            Ok(())
        }
    }
}

async fn sync_tenant_mail_job(state: &AppState, _job: &pro_db::jobs::Job) -> Result<()> {
    let mut offset = 0;
    loop {
        let tenants = pro_db::tenants::list(&state.db, None, None, 100, offset).await?;
        if tenants.is_empty() { break; }
        offset += tenants.len() as i64;
        for tenant in tenants {
            if matches!(tenant.status, TenantStatus::Deleted | TenantStatus::Failed) { continue; }
            // Individual durable jobs let one damaged site retry without holding
            // back credentials or credential revocation for every other tenant.
            pro_db::jobs::enqueue(&state.db, "apply_tenant_mail", Some(&tenant.id), serde_json::json!({})).await?;
        }
    }
    Ok(())
}

async fn apply_tenant_mail_job(state: &AppState, job: &pro_db::jobs::Job) -> Result<()> {
    let id = job.tenant_id.as_deref().ok_or_else(|| pro_core::ProError::BadRequest("mail job has no tenant".into()))?;
    let tenant = pro_db::tenants::get(&state.db, id).await?;
    if matches!(tenant.status, TenantStatus::Deleted | TenantStatus::Failed) { return Ok(()); }
    if tenant.status == TenantStatus::Provisioning {
        return Err(pro_core::ProError::Unavailable("Tenant is still provisioning; retry mail settings when it is ready".into()));
    }
    let live = state.live();
    let mut mail = live.mail();
    mail.auto_stop_at_limit = pro_db::email_usage::policy(&state.db, &tenant.id).await?.unwrap_or(mail.auto_stop_at_limit);
    mail.validate_managed()?;
    let allowance = if tenant.status == TenantStatus::Suspended {
        Some(0)
    } else {
        // No plan at all sends nothing; the owner's own has no limit.
        live.plan_for(&tenant).map(|p| p.email_limit()).unwrap_or(Some(0))
    };
    let feature_plan = if tenant.status == TenantStatus::Suspended {
        Some(pro_core::plans::suspended_plan())
    } else {
        live.plan_for(&tenant)
    };
    let dir = state.config.tenant_dir(&tenant.id);
    let changed = pro_provision::config_file::update(&dir, &state.config.tenants.env, |body| {
        pro_provision::config_file::apply_managed_mail(body, &mail);
        pro_provision::config_file::apply_email_allowance(body, allowance);
        if let Some(plan) = &feature_plan {
            pro_provision::config_file::apply_plan_access(body, plan);
        }
    }).await?;
    // Retry a failed restart even if the previous attempt already wrote the file.
    if (changed || job.attempts > 1) && state.supervisor.is_running(&tenant.id) {
        state.supervisor.restart(&tenant).await?;
    }
    Ok(())
}

async fn verify_domain_job(state: &AppState, job: &pro_db::jobs::Job) -> Result<()> {
    let Some(domain_id) = job.payload["domain_id"].as_str() else {
        return Err(pro_core::ProError::BadRequest("job has no domain_id".into()));
    };
    let domain = match pro_db::domains::get(&state.db, domain_id).await {
        Ok(d) => d,
        // Removed while the job was queued: nothing to do, and not a failure.
        Err(_) => return Ok(()),
    };
    let verdict = match crate::verify_domain_now(state, &domain).await {
        Ok(verdict) => verdict,
        Err(e) => {
            // The check itself could not run. Still counted as a look, or the
            // sweeper would put this domain first again every time.
            pro_db::domains::touch_checked(&state.db, &domain.id).await?;
            return Err(e);
        }
    };

    // Still waiting on DNS? Come back later. Re-queued with a delay rather
    // than retried as a failure, because "not propagated yet" is the expected
    // state for the first hour and is not an error worth alarming anybody
    // about.
    if !verdict.is_servable() {
        let attempts = job.payload["attempt"].as_i64().unwrap_or(0) + 1;
        // Roughly: every 2 minutes for the first while, then every 30, giving
        // up after a day. A customer who takes longer than that uses the
        // "Check now" button.
        if attempts <= 48 {
            let delay = if attempts <= 10 { 120 } else { 1800 };
            let run_after = (chrono::Utc::now() + chrono::Duration::seconds(delay))
                .format("%Y-%m-%dT%H:%M:%SZ")
                .to_string();
            pro_db::jobs::enqueue_at(
                &state.db,
                "verify_domain",
                job.tenant_id.as_deref(),
                serde_json::json!({"domain_id": domain_id, "attempt": attempts}),
                &run_after,
            )
            .await?;
        } else {
            tracing::info!(
                domain = %domain.domain,
                "stopped checking DNS after {attempts} attempts"
            );
        }
    }
    Ok(())
}

async fn backup_job(state: &AppState, job: &pro_db::jobs::Job) -> Result<()> {
    let tenant = tenant_of(state, job).await?;
    let reason = job.payload["reason"].as_str().unwrap_or("auto");
    match crate::restores::make(state, &tenant, reason).await {
        Ok(Some(b)) => pro_db::api::raise(&state.db, "backup.finished", &tenant.id, &serde_json::json!({"backup": b.id, "size": b.size_bytes})).await,
        Ok(None) => {}
        Err(e) => {
            // Once: it is tried again by itself.
            if job.attempts <= 1 {
                pro_db::api::raise(&state.db, "backup.failed", &tenant.id, &serde_json::Value::Null).await;
            }
            return Err(e);
        }
    }
    Ok(())
}

async fn tenant_of(state: &AppState, job: &pro_db::jobs::Job) -> Result<pro_core::Tenant> {
    let id = job.tenant_id.as_deref().ok_or_else(|| pro_core::ProError::BadRequest("the job names no site".into()))?;
    pro_db::tenants::get(&state.db, id).await
}

async fn delete_job(state: &AppState, job: &pro_db::jobs::Job) -> Result<()> {
    let Some(tenant_id) = job.tenant_id.as_deref() else {
        return Err(pro_core::ProError::BadRequest("delete job has no tenant".into()));
    };
    let tenant = pro_db::tenants::get(&state.db, tenant_id).await?;

    // Re-checked here rather than trusted from the queue: a customer may have
    // cancelled the deletion after the job was scheduled, and acting on a
    // stale instruction would destroy a site somebody chose to keep.
    if tenant.status != TenantStatus::PendingDeletion {
        tracing::info!(tenant = %tenant.slug, "deletion no longer scheduled; skipping");
        return Ok(());
    }
    if !pro_core::has_passed(tenant.delete_after.as_deref()) {
        tracing::info!(tenant = %tenant.slug, "deletion grace period has not expired; skipping");
        return Ok(());
    }

    crate::staging::remove(state, &tenant.id).await?;
    pro_provision::delete_site_files(&state.config, &state.supervisor, &tenant).await?;
    pro_db::tenants::mark_deleted(&state.db, &tenant.id).await?;
    // Another site may get this address one day, and must not find these.
    crate::logs::remove(state, &tenant.slug).await;
    pro_db::toolbox::forget(&state.db, &tenant.id).await?;
    state.tell(crate::state::News::Rules);
    if tenant.is_own() || tenant.is_staging() || crate::building::never_finished(&tenant) {
        pro_db::tenants::release_names(&state.db, &tenant.id).await?;
    }
    let _ = tokio::fs::remove_file(pro_provision::build::clean_copy(&state.config, &tenant.id)).await;
    state.tell(crate::state::News::Hosts);

    pro_db::audit::record(
        &state.db,
        "system",
        "tenant.deleted",
        Some(&tenant.id),
        Some(&tenant.account_id),
        serde_json::json!({"slug": tenant.slug}),
    )
    .await;
    Ok(())
}

/// Bring a site back from one of its archives.
///
/// Operator-initiated only: restoring overwrites whatever the site's
/// directory would hold, and the restore refuses to run while the directory
/// exists — so in practice this is for a site whose files are already gone,
/// such as one past its deletion window. The tenant row surviving its files
/// is what makes resurrection possible at all.
async fn restore_job(state: &AppState, job: &pro_db::jobs::Job) -> Result<()> {
    let Some(tenant_id) = job.tenant_id.as_deref() else {
        return Err(pro_core::ProError::BadRequest("restore job has no tenant".into()));
    };
    let Some(backup_id) = job.payload["backup_id"].as_str() else {
        return Err(pro_core::ProError::BadRequest("restore job has no backup_id".into()));
    };
    let backup = pro_db::backups::get(&state.db, backup_id).await?;
    if backup.tenant_id != tenant_id {
        return Err(pro_core::ProError::BadRequest(
            "that archive belongs to a different site".into(),
        ));
    }
    let tenant = pro_db::tenants::get(&state.db, tenant_id).await?;

    // Checked here rather than trusted from the button: a site whose files
    // came back — a cancelled deletion, an earlier restore — turns this job
    // into an overwrite, and no overwrite is wanted. Skipping is not failing:
    // the situation is not an error, and retrying would never help.
    if state.config.tenant_dir(&tenant.id).exists() {
        tracing::info!(tenant = %tenant.slug, "restore skipped: site has files");
        return Ok(());
    }

    let (archive, fetched) = crate::offsite::local_file(state, &backup).await?;
    let restored =
        pro_provision::restore_site(&state.config, &state.supervisor, &tenant, &archive).await;
    if fetched {
        let _ = tokio::fs::remove_file(&archive).await;
    }
    if let Err(e) = restored {
        // Half a site would count as “has files” and stop the next attempt.
        // There was nothing here before this job, so nothing is lost.
        let _ = tokio::fs::remove_dir_all(state.config.tenant_dir(&tenant.id)).await;
        return Err(e);
    }

    // Backups omit operator credentials. Reapply the current policy before
    // making the restored site available, including a rotation since the backup.
    let dir = state.config.tenant_dir(&tenant.id);
    pro_provision::config_file::update(&dir, &state.config.tenants.env, |body| {
        pro_provision::config_file::apply_mail(body, &state.live().mail());
    }).await?;

    // Closed for non-payment before the restore, closed after it.
    if tenant.status == TenantStatus::Suspended {
        let reason = tenant.suspended_reason.clone().unwrap_or_default();
        return crate::agent::suspend_site(state, &tenant, &reason).await;
    }

    // A restored site comes back active: whatever scheduled its deletion or
    // suspension is a fact about the lost directory, not about this one.
    pro_db::tenants::clear_deletion(&state.db, &tenant.id).await?;
    state.tell(crate::state::News::Hosts);

    // Re-apply the plan's host settings, so a site restored from before a
    // plan change does not keep serving with the old limits.
    // The plan as the console has it, not as pro.json was written.
    if let Some(plan) = state.live().plan_for(&tenant) {
        let tenant = pro_db::tenants::get(&state.db, tenant_id).await?;
        crate::agent::apply_plan(state, &tenant, &plan)
            .await?;
    }

    pro_db::audit::record(
        &state.db,
        "system",
        "tenant.restored",
        Some(&tenant.id),
        Some(&tenant.account_id),
        serde_json::json!({"backup": backup.id, "archive": backup.path}),
    )
    .await;
    Ok(())
}

/// Take a reading of one site's usage.
///
/// A sleeping site is not woken for it: its storage is measured from the
/// outside, and the rest is what it said when it went to sleep.
async fn sample_usage_job(state: &AppState, job: &pro_db::jobs::Job) -> Result<()> {
    let Some(tenant_id) = job.tenant_id.as_deref() else {
        return Err(pro_core::ProError::BadRequest("sample job has no tenant".into()));
    };
    let tenant = pro_db::tenants::get(&state.db, tenant_id).await?;
    if state.supervisor.is_running(&tenant.id) {
        if let Ok(status) = crate::site::status(state, &tenant).await {
            return crate::site::remember(state, &tenant, &status).await;
        }
    }
    let storage = crate::site::measure(state, &tenant).await?;
    let previous = pro_db::usage::latest(&state.db, &tenant.id).await?;
    let of = |f: fn(&pro_db::usage::Sample) -> i64| previous.as_ref().map(f).unwrap_or(0);
    pro_db::usage::record(
        &state.db,
        &tenant.id,
        of(|p| p.members),
        of(|p| p.posts),
        storage,
        of(|p| p.emails_sent),
    )
    .await
}

/// Once a minute: notice crashed sites, tidy logs, stop the idle ones and
/// start the ones with work to do.
pub async fn run_hibernation(state: AppState) {
    loop {
        tokio::time::sleep(Duration::from_secs(60)).await;

        // Notice crashed processes first, so the proxy does not forward to a
        // port nothing is listening on.
        let gone = state.supervisor.reap_exited().await;
        for id in &gone {
            tracing::warn!(tenant = %id, "tenant process had exited; it will restart on the next visit");
        }

        // Copying a log can take a moment, so not on this thread.
        let logs = state.config.log_dir();
        let _ = tokio::task::spawn_blocking(move || {
            pro_supervisor::logs::rotate_all(&logs, pro_supervisor::logs::MAX_BYTES)
        })
        .await;

        if let Err(e) = crate::sleep::round(&state).await {
            tracing::error!("could not check which sites to start or stop: {e}");
        }
    }
}

/// Dunning, trials, deletions and purges.
pub async fn run_housekeeping(state: AppState) {
    // A short delay before the first pass, so a restart does not do all of
    // this while the platform is still coming up.
    tokio::time::sleep(Duration::from_secs(30)).await;

    loop {
        if let Err(e) = housekeeping_pass(&state).await {
            tracing::error!("housekeeping pass failed: {e}");
        }
        tokio::time::sleep(Duration::from_secs(3600)).await;
    }
}

/// One housekeeping pass. Public so a test can run two and compare.
pub async fn housekeeping_pass(state: &AppState) -> Result<()> {
    let live = state.live();

    // ---- suspend sites past their dunning grace period --------------------
    let grace = live.dunning_grace_days();
    for (subscription, tenant_id) in
        pro_db::subscriptions::past_due_beyond_grace(&state.db, grace).await?
    {
        let Ok(tenant) = pro_db::tenants::get(&state.db, &tenant_id).await else { continue };
        tracing::info!(
            tenant = %tenant.slug,
            "suspending: payment outstanding for more than {grace} days"
        );

        if let Err(e) = crate::agent::suspend_site(state, &tenant,
            pro_core::suspension::PAYMENT_OUTSTANDING,
        )
        .await
        {
            tracing::error!(tenant = %tenant.slug, "could not suspend: {e}");
            continue;
        }

        if let Ok(account) = pro_db::accounts::get(&state.db, &subscription.account_id).await {
            crate::lifecycle::send(state, "suspended", pro_mail::templates::site_suspended(
                &live.platform_name(),
                &account.email,
                &account.name,
                &state.config.billing_url(),
            ))
            .await;
        }

        pro_db::audit::record(
            &state.db,
            "system",
            "tenant.suspended",
            Some(&tenant.id),
            Some(&subscription.account_id),
            serde_json::json!({"reason": "dunning", "grace_days": grace}),
        )
        .await;
    }

    // ---- sites given away for a time that is over ------------------------
    // Before the trials, so that the one below catches them in the same pass.
    for tenant in pro_db::tenants::complimentary_ended(&state.db).await? {
        // From here on like a trial that ended: the same grace, the same way
        // to start paying.
        pro_db::tenants::set_billing_mode(&state.db, &tenant.id, pro_core::BillingMode::Subscription).await?;
        pro_db::subscriptions::upsert(
            &state.db,
            pro_db::subscriptions::Upsert {
                account_id: &tenant.account_id,
                tenant_id: Some(&tenant.id),
                plan_slug: Some(&tenant.plan_slug),
                provider: "manual",
                status: Some("trialing"),
                trial_ends_at: tenant.complimentary_until.as_deref(),
                ..Default::default()
            },
        )
        .await?;
        tracing::info!(tenant = %tenant.slug, "its free time is over");
    }

    // ---- trials that have run out ----------------------------------------
    for (subscription, tenant_id) in pro_db::subscriptions::expired_trials(&state.db).await? {
        let Ok(tenant) = pro_db::tenants::get(&state.db, &tenant_id).await else { continue };
        // Nobody is asked to pay for a site that has gone.
        if matches!(
            tenant.status,
            TenantStatus::Deleted | TenantStatus::PendingDeletion | TenantStatus::Failed
        ) {
            pro_db::subscriptions::end_trial(&state.db, &subscription.id, "expired").await?;
            continue;
        }

        // A trial ending is not a payment failure: it moves the subscription
        // into dunning, which gives the customer the same grace period and the
        // same chance to add a card.
        if !pro_db::subscriptions::end_trial(&state.db, &subscription.id, "past_due").await? {
            continue;
        }

        if let Ok(account) = pro_db::accounts::get(&state.db, &subscription.account_id).await {
            crate::lifecycle::send(state, "suspended", pro_mail::templates::trial_ended(
                &live.platform_name(),
                &account.email,
                &account.name,
                &tenant.name,
                &state.config.billing_url(),
                grace,
            ))
            .await;
        }
        pro_db::audit::record(
            &state.db,
            "system",
            "subscription.trial_ended",
            Some(&tenant.id),
            Some(&subscription.account_id),
            serde_json::json!({"subscription": subscription.id, "grace_days": grace}),
        )
        .await;
        tracing::info!(tenant = %tenant.slug, "trial ended");
    }

    // ---- extras nobody pays for, and sites over their allowances ---------
    if let Err(e) = crate::selling::drop_unpaid(state).await {
        tracing::error!("could not end unpaid extras: {e}");
    }
    if let Err(e) = crate::overuse::round(state).await {
        tracing::error!("could not check the sites' allowances: {e}");
    }

    // ---- what customers are told -----------------------------------------
    if let Err(e) = crate::lifecycle::round(state).await {
        tracing::error!("could not send the automatic emails: {e}");
    }
    if let Err(e) = crate::notices::send_emails(state).await {
        tracing::error!("could not email the notices: {e}");
    }

    // ---- demos back to their clean copy ----------------------------------
    if let Err(e) = crate::demos::daily_resets(state).await {
        tracing::error!("could not check which demos to reset: {e}");
    }

    // ---- certificates somebody has to renew themselves -------------------
    if let Err(e) = crate::certificates::warn_expiring(state).await {
        tracing::error!("could not check expiring certificates: {e}");
    }

    // ---- copies of the backups, away from this server --------------------
    if let Err(e) = crate::offsite::housekeeping(state).await {
        tracing::error!("could not look after the copies of the backups: {e}");
    }

    // ---- accounts whose last site has gone -------------------------------
    if let Err(e) = crate::subscribers::forget_closed(state).await {
        tracing::error!("could not remove closed accounts: {e}");
    }

    // ---- sites whose deletion window has closed --------------------------
    for tenant in pro_db::tenants::due_for_deletion(&state.db).await? {
        pro_db::jobs::enqueue_unique(
            &state.db,
            "delete_tenant",
            Some(&tenant.id),
            serde_json::json!({}),
        )
        .await?;
    }

    // ---- custom domains still waiting on DNS ------------------------------
    //
    // The check button's own retry ladder gives up after about a day; a
    // customer who set their DNS a day *after* attaching the domain would
    // otherwise wait forever for a result they cannot force. The sweep
    // restarts the ladder for anything still unresolved, hourly, and
    // `enqueue_unique` keeps it from stacking on a ladder still climbing.
    for domain in pro_db::domains::pending_verification(&state.db, 200).await? {
        let _ = pro_db::jobs::enqueue_unique(
            &state.db,
            "verify_domain",
            Some(&domain.tenant_id),
            // One look, not a new day of retries: the sweeper itself comes
            // back at the pace the domain's age calls for.
            serde_json::json!({"domain_id": domain.id, "attempt": 48}),
        )
        .await?;
    }

    // ---- a daily usage reading per site ----------------------------------
    //
    // Queued rather than done here, so one slow directory walk does not hold
    // up the rest of the pass.
    let active = pro_db::tenants::list(&state.db, Some(TenantStatus::Active), None, 5_000, 0).await?;
    for tenant in &active {
        let due = match pro_db::usage::latest(&state.db, &tenant.id).await? {
            Some(sample) => pro_core::parse_iso(&sample.sampled_at)
                .map(|at| chrono::Utc::now().signed_duration_since(at).num_hours() >= 24)
                .unwrap_or(true),
            None => true,
        };
        if due {
            pro_db::jobs::enqueue_unique(
                &state.db,
                "sample_usage",
                Some(&tenant.id),
                serde_json::json!({}),
            )
            .await?;
        }
    }

    // ---- backups, as often as each plan says -------------------------------
    // A staging copy has nothing in it that its site has not.
    for tenant in active.iter().filter(|t| !t.is_staging()) {
        let every = state.live().plan_for(tenant).map(|p| p.backup_every()).unwrap_or(24);
        let last = pro_db::backups::last_backup_at(&state.db, &tenant.id).await?;
        // Rounded down to the hour this pass runs at, or “every 24 hours”
        // would slip an hour each day.
        let due = last
            .and_then(|at| pro_core::parse_iso(&at))
            .map(|at| chrono::Utc::now().signed_duration_since(at).num_minutes() >= every * 60 - 30)
            .unwrap_or(true);
        if due {
            pro_db::jobs::enqueue_unique(&state.db, "backup_tenant", Some(&tenant.id), serde_json::json!({"reason": "auto"})).await?;
        }
    }

    // ---- what nobody needs any more --------------------------------------
    crate::building::forget_uploads(state).await;
    let (tools, logs) = (state.tools.clone(), state.config.log_dir());
    let _ = tokio::task::spawn_blocking(move || tools.visits.forget_old(&logs)).await;

    // ---- purges ----------------------------------------------------------
    //
    // None of these affect correctness; they stop tables growing without
    // bound. Failures are logged and ignored.
    let _ = pro_db::sessions::purge_expired(&state.db).await;
    let _ = pro_db::tokens::purge(&state.db).await;
    let _ = pro_db::jobs::purge_done(&state.db, 14).await;
    let _ = pro_db::audit::purge_webhooks(&state.db, 60).await;
    let _ = pro_db::usage::purge(&state.db, 400).await;
    let _ = pro_db::metrics::purge(&state.db).await;
    let _ = pro_db::toolbox::purge(&state.db).await;
    let _ = pro_db::subscribers::purge_emails(&state.db, 400).await;
    let _ = pro_db::alerts::purge(&state.db, 90).await;
    let _ = pro_db::api::purge(&state.db).await;
    let _ = pro_db::audit::purge(&state.db, 400).await;

    Ok(())
}
