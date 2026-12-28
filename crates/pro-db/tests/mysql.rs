//! The control plane on MySQL, exercised against a real server.
//!
//! These are the tests the SQLite suite cannot stand in for. Everything in
//! `pro-db`'s unit tests runs on an in-memory SQLite database, which proves
//! the queries are *correct* but says nothing about whether MySQL will accept
//! them — and the ways the two engines differ are exactly the ways that do not
//! show up until production: a reserved word, a `TEXT` column that cannot be a
//! key, a duplicate-key error worded differently, an upsert MySQL has no
//! syntax for.
//!
//! Skipped unless `PRO_TEST_MYSQL_URL` names a server, so a checkout with no
//! MySQL still passes `cargo test`. To run them:
//!
//! ```sh
//! docker run -d --name vuuut-pro-mysql -e MYSQL_ROOT_PASSWORD=rootpw -p 13306:3306 mysql:8
//! PRO_TEST_MYSQL_URL='mysql://root:rootpw@127.0.0.1:13306' cargo test -p pro-db --test mysql
//! ```
//!
//! The URL names a *server*, with no database: each test creates its own and
//! drops it afterwards, so they neither interfere with each other nor leave
//! anything behind.
use pro_core::DbTarget;
use pro_db::Db;

/// The server to test against, or `None` to skip.
fn server() -> Option<String> {
    std::env::var("PRO_TEST_MYSQL_URL").ok().filter(|u| !u.trim().is_empty())
}

/// A fresh, migrated database of its own, and the name to drop afterwards.
async fn fixture() -> Option<(Db, String, String)> {
    let server = server()?;
    let name = format!("pro_test_{}", pro_core::ids::object_id());
    let url = format!("{}/{name}", server.trim_end_matches('/'));
    let target = DbTarget::parse(&url).expect("a mysql:// url");
    // `open` creates the database, so there is no setup step here — which is
    // the behaviour an operator depends on, and this is where it is tested.
    let pool = pro_db::open(&target, 4).await.expect("open mysql");
    Some((pool, name, server))
}

async fn teardown(pool: Db, name: &str, server: &str) {
    pool.close().await;
    let admin = format!("{}/mysql", server.trim_end_matches('/'));
    if let Ok(p) = sqlx::AnyPool::connect(&admin).await {
        let _ = sqlx::query(&format!("DROP DATABASE IF EXISTS `{name}`")).execute(&p).await;
        p.close().await;
    }
}

/// `$pool` is bound to a live MySQL pool, or the test returns early.
macro_rules! mysql_test {
    ($name:ident, |$pool:ident| $body:block) => {
        #[tokio::test]
        async fn $name() {
            let Some(($pool, db_name, srv)) = fixture().await else {
                eprintln!("skipping {}: PRO_TEST_MYSQL_URL is not set", stringify!($name));
                return;
            };
            $body
            teardown($pool, &db_name, &srv).await;
        }
    };
}

// ---------------------------------------------------------------------------
// The schema itself
// ---------------------------------------------------------------------------

// The migration runs at all, and produces the tables the queries expect.
//
// This is the test that catches a `TEXT PRIMARY KEY` or a `CREATE INDEX IF
// NOT EXISTS` surviving into the MySQL file — both are accepted by SQLite and
// rejected outright here.
mysql_test!(the_schema_applies, |pool| {
    let expected = [
        "accounts", "audit_events", "backups", "domains", "jobs",
        "platform_settings", "sessions", "staff", "subscriptions", "tenants",
        "tokens", "usage_samples", "webhook_events",
    ];
    for table in expected {
        let (n,): (i64,) = sqlx::query_as(&format!("SELECT COUNT(*) FROM {table}"))
            .fetch_one(&pool)
            .await
            .unwrap_or_else(|e| panic!("{table} is not usable on MySQL: {e}"));
        assert_eq!(n, 0, "{table} should start empty");
    }
});

// ---------------------------------------------------------------------------
// The constructs that differ between engines
// ---------------------------------------------------------------------------

// `key` is a reserved word in MySQL, and the settings upsert is spelled
// `ON DUPLICATE KEY UPDATE` rather than `ON CONFLICT`. Both are produced by
// `pro_db::dialect`, and this is the only place the MySQL spelling is ever
// actually run.
mysql_test!(settings_insert_and_update_in_place, |pool| {
    let config = std::sync::Arc::new(test_config());
    let store = pro_db::SettingsStore::load(&pool, config).await.unwrap();
    let role = pro_core::StaffRole::Owner;

    // `mail.fromAddress` rather than a billing key: switching provider is
    // refused unless its credentials are supplied in the same save, and this
    // test is about the upsert, not that rule.
    let set = |v: &str| vec![("mail.fromAddress".to_string(), Some(serde_json::json!(v)))];

    store.save(&pool, &set("first@example.com"), role, "staff:test").await.unwrap();
    assert_eq!(store.current().mail().from_address.as_deref(), Some("first@example.com"));

    // The second save is the half that matters: the row already exists, so
    // this takes the conflict branch MySQL spells `ON DUPLICATE KEY UPDATE`
    // and SQLite spells `ON CONFLICT … DO UPDATE`.
    store.save(&pool, &set("second@example.com"), role, "staff:test").await.unwrap();
    assert_eq!(store.current().mail().from_address.as_deref(), Some("second@example.com"));

    let (n,): (i64,) =
        sqlx::query_as("SELECT COUNT(*) FROM platform_settings WHERE `key` = 'mail.fromAddress'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(n, 1, "the upsert inserted a second row instead of updating in place");

    // Reading it back through the store also proves `value` decodes — it is a
    // VARCHAR here precisely because a MySQL TEXT would not.
    store.refresh(&pool).await.unwrap();
    assert_eq!(store.current().mail().from_address.as_deref(), Some("second@example.com"));

    // Clearing deletes the override, so the config file shows through again.
    let clear = vec![("mail.fromAddress".to_string(), None)];
    store.save(&pool, &clear, role, "staff:test").await.unwrap();
    let (n,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM platform_settings")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(n, 0);
});

// Every string column that the platform reads back has to decode.
//
// This is the guard for the trap described in `pro_db::dialect`: a MySQL
// `TEXT` column arrives as a blob and fails only at read time, so a column
// added as `TEXT` would pass migration, pass an insert, and break a page.
// Reading one row of every table is the cheapest way to prove the whole
// schema decodes.
mysql_test!(every_table_decodes_the_values_it_stores, |pool| {
    let account = seed_account(&pool).await;
    let tenant = pro_db::tenants::create(&pool, &account, "decode", "Decode", "starter", "2026-01-01T00:00:00Z", 21000, 21010)
        .await
        .unwrap();

    // tenants: suspended_reason and notes are both nullable strings.
    pro_db::tenants::suspend(&pool, &tenant.id, "unpaid").await.unwrap();
    let back = pro_db::tenants::get(&pool, &tenant.id).await.unwrap();
    assert_eq!(back.suspended_reason.as_deref(), Some("unpaid"));

    // domains: last_error.
    pro_db::domains::add(&pool, &tenant.id, "decode.example.com", pro_core::DomainKind::Custom, false)
        .await
        .unwrap();
    let domains = pro_db::domains::list_for_tenant(&pool, &tenant.id).await.unwrap();
    let custom = domains.iter().find(|d| d.kind == pro_core::DomainKind::Custom).unwrap();
    pro_db::domains::set_status(&pool, &custom.id, pro_core::DomainStatus::Failed, Some("no A record"))
        .await
        .unwrap();
    let checked = pro_db::domains::get(&pool, &custom.id).await.unwrap();
    assert_eq!(checked.last_error.as_deref(), Some("no A record"));

    // jobs: payload and last_error.
    let job_id =
        pro_db::jobs::enqueue(&pool, "backup_tenant", Some(&tenant.id), serde_json::json!({"a": 1}))
            .await
            .unwrap();
    let claimed = pro_db::jobs::claim(&pool, pro_db::jobs::Lane::Work).await.unwrap().expect("a queued job");
    assert_eq!(claimed.id, job_id);
    // Stored as a string and parsed back, so this proves both the decode and
    // that the round trip produced valid JSON rather than a blob of bytes.
    assert_eq!(claimed.payload["a"], 1, "job payload did not decode: {}", claimed.payload);
    pro_db::jobs::fail(&pool, &claimed, "boom").await.unwrap();

    // audit_events: meta.
    pro_db::audit::record(
        &pool,
        "staff:test",
        "tenant.suspend",
        Some(&tenant.id),
        None,
        serde_json::json!({"why": "test"}),
    )
    .await;
    let events = pro_db::audit::list(&pool, Some(&tenant.id), None, 10, 0).await.unwrap();
    assert!(
        events.iter().any(|e| e.meta["why"] == "test"),
        "audit meta did not decode: {events:?}"
    );

    // sessions: user_agent.
    let token = pro_db::sessions::create(
        &pool,
        pro_db::sessions::Subject::Account,
        &account,
        Some("127.0.0.1"),
        Some("Mozilla/5.0 (test)"),
        false,
    )
    .await
    .unwrap();
    assert!(!token.is_empty());
    let listed = pro_db::sessions::list_for(&pool, pro_db::sessions::Subject::Account, &account)
        .await
        .unwrap();
    assert!(
        listed.iter().any(|s| s.user_agent.as_deref() == Some("Mozilla/5.0 (test)")),
        "session user_agent did not decode"
    );
});

// A payload at the cap has to survive storage and come back as a String.
//
// `MAX_PAYLOAD_CHARS` exists because MySQL reports any string wider than
// about 16,000 characters as a blob, which sqlx's `Any` driver will not
// decode — so this is the test that pins the cap to something that works.
mysql_test!(a_large_webhook_payload_round_trips, |pool| {
    let big = "x".repeat(200_000);
    pro_db::audit::claim_webhook(&pool, "stripe", "evt_big", "invoice.paid", &big).await.unwrap();

    let stored = pro_db::audit::webhook_payload(&pool, "stripe", "evt_big")
        .await
        .unwrap()
        .expect("the payload was kept for replay");
    assert_eq!(
        stored.len(),
        pro_db::audit::MAX_PAYLOAD_CHARS,
        "the payload was truncated differently than MAX_PAYLOAD_CHARS promises"
    );
    assert!(stored.chars().all(|c| c == 'x'));
});

// The widest certificate the edge accepts has to come back as text, and the
// two texts beside it have to fit in the same row.
mysql_test!(a_certificate_round_trips, |pool| {
    use pro_db::certificates as c;
    let (chain, key) = ("c".repeat(c::MAX_CHAIN), "k".repeat(8000));
    c::save(&pool, c::Ready {
        hostname: "shop.example.com",
        source: c::UPLOADED,
        chain_pem: &chain,
        key_sealed: &key,
        names: "shop.example.com",
        issuer: "Société Générale de Confiance",
        not_before: "2026-01-01T00:00:00Z",
        not_after: "2027-01-01T00:00:00Z",
    }).await.unwrap();
    let back = c::find(&pool, "shop.example.com", c::UPLOADED).await.unwrap().unwrap();
    assert_eq!((back.chain_pem.len(), back.key_sealed.len()), (c::MAX_CHAIN, 8000));
    assert_eq!(back.issuer, "Société Générale de Confiance");
    c::failed(&pool, "shop.example.com", "no DNS").await.unwrap();
    assert_eq!(c::all(&pool).await.unwrap().len(), 2, "one per source");
});

// The copies' own queries: a join, a DISTINCT count and a correlated EXISTS.
mysql_test!(backup_copies_are_tracked, |pool| {
    use pro_db::backups as b;
    let account = pro_db::accounts::create(&pool, "b@example.com", "B", "h").await.unwrap();
    let t = pro_db::tenants::create(&pool, &account.id, "b", "B", "starter", "2026-01-01T00:00:00Z", 21000, 21010).await.unwrap();
    pro_db::tenants::set_status(&pool, &t.id, pro_core::TenantStatus::Active).await.unwrap();
    let one = b::record(&pool, &t.id, "/x.zip", 5, "auto").await.unwrap();
    assert_eq!(b::uncopied(&pool, "2026-01-01T00:00:00Z").await.unwrap().len(), 1);
    b::copy_failed(&pool, &one.id, "no answer").await.unwrap();
    assert_eq!(b::copy_health(&pool).await.unwrap(), (0, 1, Some("no answer".into())));
    b::copied(&pool, &one.id, "sites/x").await.unwrap();
    assert_eq!(b::copy_health(&pool).await.unwrap().0, 1);
    assert!(b::expired_copies(&pool, "2099-01-01T00:00:00Z").await.unwrap().is_empty(), "the last copy stays");
    let id = b::record_platform(&pool, "/p.zip", 9).await.unwrap();
    b::platform_copy(&pool, &id, Ok("platform/p")).await.unwrap();
    assert!(b::platform(&pool).await.unwrap()[0].remote_at.is_some());
    // And waking: an empty time first, then the soonest.
    assert_eq!(pro_db::tenants::due_to_wake(&pool, chrono::Utc::now()).await.unwrap(), [t.id.clone()]);
    pro_db::tenants::set_next_wake(&pool, &t.id, Some(chrono::Utc::now() + chrono::Duration::hours(1))).await.unwrap();
    assert!(pro_db::tenants::due_to_wake(&pool, chrono::Utc::now()).await.unwrap().is_empty());
});

// A duplicate key must read as a conflict, not as an internal error.
//
// MySQL words this as `Duplicate entry … for key …`, which shares no text
// with SQLite's `UNIQUE constraint failed`. If `pro_db::unique` does not know
// both, a customer taking an existing slug gets a 500 instead of "that
// address is taken", and a webhook retry is redelivered forever.
mysql_test!(a_duplicate_slug_is_a_conflict_not_a_fault, |pool| {
    let account = seed_account(&pool).await;
    pro_db::tenants::create(&pool, &account, "taken", "Taken", "starter", "2026-01-01T00:00:00Z", 21000, 21010)
        .await
        .unwrap();

    let err = pro_db::tenants::create(&pool, &account, "taken", "Again", "starter", "2026-01-01T00:00:00Z", 21000, 21010)
        .await
        .expect_err("the second site took the same slug");

    assert!(
        matches!(err, pro_core::ProError::Conflict(_)),
        "a duplicate slug on MySQL surfaced as {err:?} rather than a conflict — \
         pro_db::unique does not recognise MySQL's wording"
    );
});

// Slug uniqueness is case-insensitive. SQLite gets that from a `lower(slug)`
// index; MySQL gets it from the column's collation, which is a different
// mechanism for the same guarantee — so it has to be checked, not assumed.
mysql_test!(slug_uniqueness_ignores_case, |pool| {
    let account = seed_account(&pool).await;
    pro_db::tenants::create(&pool, &account, "acme", "Acme", "starter", "2026-01-01T00:00:00Z", 21000, 21010)
        .await
        .unwrap();
    let err = pro_db::tenants::create(&pool, &account, "ACME", "Acme Two", "starter", "2026-01-01T00:00:00Z", 21000, 21010)
        .await
        .expect_err("ACME and acme are the same hostname");
    assert!(matches!(err, pro_core::ProError::Conflict(_)), "{err:?}");
});

// The same for account addresses: `Owner@example.com` and
// `owner@example.com` must not be two logins.
//
// Inserted with raw SQL on purpose. `accounts::create` lowercases the address
// in Rust before it ever reaches the database, so going through it would test
// that `to_lowercase` works and prove nothing about the index. The index is
// the backstop — the thing that still holds if a future caller forgets — and
// on MySQL it is a different mechanism from SQLite's `lower(email)`.
mysql_test!(the_email_index_itself_ignores_case, |pool| {
    let insert = "INSERT INTO accounts (id, email, name, password_hash, status, created_at) \
                  VALUES (?, ?, 'Owner', 'hash', 'active', ?)";
    sqlx::query(insert)
        .bind(pro_core::ids::object_id())
        .bind("Owner@Example.com")
        .bind(pro_core::now_iso())
        .execute(&pool)
        .await
        .unwrap();

    let err = sqlx::query(insert)
        .bind(pro_core::ids::object_id())
        .bind("owner@example.com")
        .bind(pro_core::now_iso())
        .execute(&pool)
        .await
        .expect_err("the same address in different case was accepted");

    // And the error has to be recognisable as a duplicate, since that is what
    // turns it into "that address is already registered" rather than a 500.
    assert!(
        pro_db::unique::is_unique_violation(&err.to_string(), &["accounts_email_unique", "accounts.email"]),
        "unrecognised duplicate wording: {err}"
    );
});

// Pruning backups uses "every row after the first N", which SQLite spells
// `LIMIT -1 OFFSET ?` and MySQL rejects outright.
mysql_test!(backup_pruning_skips_the_newest, |pool| {
    let account = seed_account(&pool).await;
    let tenant = pro_db::tenants::create(&pool, &account, "site", "Site", "starter", "2026-01-01T00:00:00Z", 21000, 21010)
        .await
        .unwrap();

    for (i, at) in ["2026-01-01T00:00:00Z", "2026-01-02T00:00:00Z", "2026-01-03T00:00:00Z"]
        .iter()
        .enumerate()
    {
        sqlx::query(
            "INSERT INTO backups (id, tenant_id, path, size_bytes, reason, created_at) \
             VALUES (?, ?, ?, ?, 'auto', ?)",
        )
        .bind(pro_core::ids::object_id())
        .bind(&tenant.id)
        .bind(format!("/tmp/b{i}.zip"))
        .bind(10i64)
        .bind(*at)
        .execute(&pool)
        .await
        .unwrap();
    }

    let pruned = pro_db::backups::take_pruned(&pool, &tenant.id, 2, false).await.unwrap();
    assert_eq!(pruned.len(), 1, "keeping 2 of 3 should prune exactly 1");
    assert!(pruned[0].1.ends_with("b0.zip"), "the oldest should be pruned, got {:?}", pruned[0]);

    // And "keep more than exist" must prune nothing rather than erroring.
    assert!(pro_db::backups::take_pruned(&pool, &tenant.id, 10, false).await.unwrap().is_empty());
});

// What the tools on a site's page write down: rules, health, uptime, restores
// and staging copies.
mysql_test!(the_tools_of_a_site_keep_their_records, |pool| {
    let account = seed_account(&pool).await;
    let make = async |slug: &str| {
        pro_db::tenants::create(&pool, &account, slug, "Site", "starter", "2026-01-01T00:00:00Z", 21000, 21010).await.unwrap()
    };
    let (site, copy) = (make("site").await, make("site-staging").await);
    use pro_db::toolbox as tools;
    for text in ["first", "Zwölf 🎉"] {
        tools::save_rules(&pool, &site.id, &serde_json::json!({"closed_text": text})).await.unwrap();
        tools::save_health(&pool, &site.id, &serde_json::json!([text])).await.unwrap();
    }
    assert_eq!(tools::rules(&pool, &site.id).await.unwrap().unwrap()["closed_text"], "Zwölf 🎉");
    assert_eq!(tools::health(&pool, &site.id).await.unwrap().unwrap().0[0], "Zwölf 🎉");
    for ok in [true, true, false] {
        tools::count_check(&pool, &site.id, ok).await.unwrap();
    }
    assert_eq!(tools::uptime(&pool, &site.id, 30).await.unwrap().values().next(), Some(&(3, 1)));

    let id = pro_db::backups::begin_restore(&pool, &site.id, "b1", "theme:halogen:source", "push").await.unwrap();
    pro_db::backups::set_safety(&pool, &id, "b2").await.unwrap();
    pro_db::backups::finish_restore(&pool, &id, Some("It did not start.")).await.unwrap();
    let last = pro_db::backups::last_restore(&pool, &site.id).await.unwrap().unwrap();
    assert_eq!((last.status.as_str(), last.safety_id.as_deref(), last.problem.as_str()), ("failed", Some("b2"), "It did not start."));

    pro_db::tenants::make_staging(&pool, &copy.id, &site, "{}").await.unwrap();
    assert_eq!(pro_db::tenants::staging_of(&pool, &site.id).await.unwrap().unwrap().id, copy.id);
    assert_eq!(pro_db::tenants::list_for_account(&pool, &account).await.unwrap().len(), 1);

    pro_db::jobs::enqueue(&pool, "export_site", Some(&site.id), serde_json::json!({})).await.unwrap();
    assert!(pro_db::jobs::is_queued(&pool, "export_site", &site.id).await.unwrap());
    tools::forget(&pool, &site.id).await.unwrap();
    assert!(tools::rules(&pool, &site.id).await.unwrap().is_none());
    tools::purge(&pool).await.unwrap();
});

// Kept builds, their way to the sites, and the news between the programs.
mysql_test!(versions_and_rollouts_are_kept, |pool| {
    use pro_db::versions as v;
    let account = seed_account(&pool).await;
    let site = pro_db::tenants::create(&pool, &account, "site", "Site", "starter", "2026-01-01T00:00:00Z", 21000, 21010).await.unwrap();
    assert_eq!(site.version_id, None);
    for (id, sum) in [("v1", "aa"), ("v2", "bb")] {
        v::add(&pool, &v::Version { id: id.into(), kind: v::CMS.into(), number: "7.1.0".into(), commit_id: "0123456789".into(), notes: "Schöner 🎉".into(), sha256: sum.into(), size_bytes: 190 << 20, ..Default::default() }).await.unwrap();
    }
    v::set_current(&pool, v::CMS, "v1").await.unwrap();
    v::set_current(&pool, v::CMS, "v2").await.unwrap();
    assert_eq!(v::current(&pool, v::CMS).await.unwrap().unwrap().id, "v2");
    assert_eq!(v::by_sum(&pool, v::CMS, "aa").await.unwrap().unwrap().label(), "7.1.0 (0123456)");
    let new = pro_db::tenants::create(&pool, &account, "new", "New", "starter", "2026-01-01T00:00:00Z", 21000, 21010).await.unwrap();
    assert_eq!(new.version_id.as_deref(), Some("v2"), "a new site starts with it");
    v::set_hour(&pool, &site.id, Some(3)).await.unwrap();
    assert_eq!(pro_db::tenants::get(&pool, &site.id).await.unwrap().update_hour, Some(3));
    assert_eq!(v::in_use(&pool).await.unwrap()[""], 1);

    let r = v::begin(&pool, "v2", "staff:1", false, &[(site.id.clone(), "all"), (new.id.clone(), "own")]).await.unwrap();
    v::site_state(&pool, &r, &site.id, "working", "", Some("v1"), Some("b1")).await.unwrap();
    v::site_state(&pool, &r, &site.id, "failed", "It did not start.", None, None).await.unwrap();
    let sites = v::sites(&pool, &r).await.unwrap();
    assert_eq!((sites[0].stage.as_str(), sites[1].from_version.as_deref(), sites[1].backup_id.as_deref()), ("own", Some("v1"), Some("b1")));
    v::set_stage(&pool, &r, "few", Some("2026-01-01T00:00:00Z")).await.unwrap();
    v::set_state(&pool, &r, "paused", "x").await.unwrap();
    assert_eq!(v::active(&pool).await.unwrap().unwrap().state, "paused");
    v::set_state(&pool, &r, "done", "").await.unwrap();
    assert!(v::active(&pool).await.unwrap().is_none() && v::last(&pool).await.unwrap().unwrap().finished_at.is_some());

    v::raise(&pool, "hosts").await.unwrap();
    v::raise(&pool, "hosts").await.unwrap();
    assert_eq!(v::signals(&pool).await.unwrap()["hosts"], 2);
    // Two long names fit since 0015.
    pro_db::backups::begin_restore(&pool, &site.id, "b1", &format!("theme:{}:{}", "a".repeat(64), "b".repeat(64)), "push").await.unwrap();
});

// ---------------------------------------------------------------------------
// Types and values round-tripping through the `Any` driver
// ---------------------------------------------------------------------------

// `Any` carries a narrow set of types, and MySQL maps them differently from
// SQLite: `SMALLINT` for a boolean, `BIGINT` for an i64. A value that does
// not survive the round trip would corrupt a routing decision or a quota.
mysql_test!(booleans_and_big_integers_round_trip, |pool| {
    let account = seed_account(&pool).await;
    let tenant = pro_db::tenants::create(&pool, &account, "types", "Types", "starter", "2026-01-01T00:00:00Z", 21000, 21010)
        .await
        .unwrap();

    // `is_primary` is a TINYINT(1) here and an INTEGER on SQLite; both must
    // decode to `bool`.
    let host = "types.example.com";
    pro_db::domains::add(&pool, &tenant.id, host, pro_core::DomainKind::Subdomain, true)
        .await
        .unwrap();
    let primary = pro_db::domains::primary_for_tenant(&pool, &tenant.id).await.unwrap();
    let primary = primary.expect("a primary domain");
    assert!(primary.is_primary, "the primary flag did not survive MySQL");
    assert_eq!(primary.domain, host);

    // The main address going leaves the site at the same one without `www`,
    // and at the built-in one after that.
    for host in ["www.types.example.net", "types.example.net"] {
        let d = pro_db::domains::add(&pool, &tenant.id, host, pro_core::DomainKind::Custom, false).await.unwrap();
        pro_db::domains::set_status(&pool, &d.id, pro_core::DomainStatus::Active, None).await.unwrap();
        pro_db::domains::let_take_over(&pool, &tenant.id, &d.id).await.unwrap();
        assert!(pro_db::domains::get(&pool, &d.id).await.unwrap().takes_over);
    }
    let www = pro_db::domains::find_by_host(&pool, "www.types.example.net").await.unwrap().unwrap();
    pro_db::domains::set_primary(&pool, &tenant.id, &www.id).await.unwrap();
    for next in ["types.example.net", host] {
        let main = pro_db::domains::primary_for_tenant(&pool, &tenant.id).await.unwrap().unwrap();
        pro_db::domains::remove(&pool, &tenant.id, &main.id).await.unwrap();
        assert_eq!(pro_db::domains::primary_for_tenant(&pool, &tenant.id).await.unwrap().unwrap().domain, next);
    }

    // Beyond 2^31, which is why the column is BIGINT and not INT.
    let big = 9_000_000_000i64;
    pro_db::tenants::set_storage_bytes(&pool, &tenant.id, big).await.unwrap();
    let back = pro_db::tenants::get(&pool, &tenant.id).await.unwrap();
    assert_eq!(back.storage_bytes, big, "a large byte count was truncated");

    // The port is bound as i64 and read back as u16.
    assert_eq!(back.port, 21000);
});

// Unicode has to survive. MySQL's default `utf8` is three-byte and silently
// mangles anything outside the BMP, which is why the schema says `utf8mb4` —
// a site titled with an emoji is not exotic.
mysql_test!(four_byte_unicode_survives, |pool| {
    let name = "Café 🎉 日本語";
    let account = seed_account(&pool).await;
    let tenant = pro_db::tenants::create(&pool, &account, "uni", name, "starter", "2026-01-01T00:00:00Z", 21000, 21010)
        .await
        .unwrap();
    let back = pro_db::tenants::get(&pool, &tenant.id).await.unwrap();
    assert_eq!(back.name, name, "utf8mb4 is not in effect");
});

// Timestamps are ISO-8601 strings, not native `DATETIME`, so that `Any` can
// carry them and so that they sort as text. A `DATETIME` column would come
// back in MySQL's own format and break every comparison.
mysql_test!(timestamps_stay_sortable_strings, |pool| {
    let account = seed_account(&pool).await;
    for (slug, port) in [("a", 21000), ("b", 21001)] {
        pro_db::tenants::create(&pool, &account, slug, slug, "starter", "2026-01-01T00:00:00Z", port, port + 1)
            .await
            .unwrap();
    }
    let created: Vec<(String,)> =
        sqlx::query_as("SELECT created_at FROM tenants ORDER BY created_at")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(created.len(), 2);
    for (at,) in &created {
        assert!(at.ends_with('Z'), "{at} is not the ISO-8601 the platform writes");
        assert!(pro_core::parse_iso(at).is_some(), "{at} does not parse back");
    }
});

// ---------------------------------------------------------------------------
// Transactions and the races they protect
// ---------------------------------------------------------------------------

// Port allocation and the insert are one transaction, so two signups racing
// cannot be told to bind the same port. InnoDB's locking is not SQLite's, so
// this is worth proving here rather than inferring.
mysql_test!(ports_are_allocated_without_collision, |pool| {
    let account = seed_account(&pool).await;
    let mut handles = Vec::new();
    for i in 0..8 {
        let pool = pool.clone();
        let account = account.clone();
        handles.push(tokio::spawn(async move {
            pro_db::tenants::create(
                &pool,
                &account,
                &format!("race{i}"),
                "Race",
                "starter",
                "2026-01-01T00:00:00Z",
                21000,
                21100,
            )
            .await
        }));
    }

    let mut ports = Vec::new();
    for h in handles {
        // A loser of the race is allowed to come back as a conflict and be
        // retried; what is not allowed is two tenants on one port.
        if let Ok(Ok(t)) = h.await {
            ports.push(t.port);
        }
    }
    assert!(!ports.is_empty(), "every concurrent create failed");
    let mut sorted = ports.clone();
    sorted.sort_unstable();
    sorted.dedup();
    assert_eq!(sorted.len(), ports.len(), "two tenants were given the same port: {ports:?}");
});

// Webhook idempotency: claiming an event twice must fail the second time, or
// a provider's retry would grant a second subscription.
mysql_test!(a_webhook_event_can_only_be_claimed_once, |pool| {
    use pro_db::audit::WebhookClaim;

    let first = pro_db::audit::claim_webhook(&pool, "stripe", "evt_1", "invoice.paid", "{}")
        .await
        .unwrap();
    assert!(matches!(first, WebhookClaim::Fresh), "the first delivery should be claimed");

    // The duplicate is detected from the unique index, which means this also
    // depends on `pro_db::unique` knowing MySQL's wording. Getting it wrong
    // here does not just double-process — it returns an error to the provider,
    // which then redelivers the same event forever.
    let second = pro_db::audit::claim_webhook(&pool, "stripe", "evt_1", "invoice.paid", "{}")
        .await
        .unwrap();
    assert!(
        matches!(second, WebhookClaim::Duplicate),
        "a redelivery came back as {second:?} rather than Duplicate"
    );
});

// Foreign keys must actually be enforced, or a domain row could outlive the
// tenant it routes to and the proxy would serve a dangling hostname. InnoDB
// enforces them by default; this guards against a migration that forgot the
// constraint.
mysql_test!(foreign_keys_are_enforced, |pool| {
    let err = sqlx::query(
        "INSERT INTO domains (id, tenant_id, domain, kind, status, is_primary, \
         verification_token, created_at) VALUES (?, 'nosuchtenant000000000000', \
         'orphan.example.com', 'custom', 'pending', 0, '', ?)",
    )
    .bind(pro_core::ids::object_id())
    .bind(pro_core::now_iso())
    .execute(&pool)
    .await;
    assert!(err.is_err(), "a domain was inserted for a tenant that does not exist");
});

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

async fn seed_account(pool: &Db) -> String {
    pro_db::accounts::create(
        pool,
        &format!("{}@example.com", pro_core::ids::object_id()),
        "Test",
        "hash",
    )
    .await
    .unwrap()
    .id
}

fn test_config() -> pro_core::Config {
    let mut cfg: pro_core::Config = serde_json::from_value(serde_json::json!({
        "url": "https://pro.example.com",
        "subdomainBase": "sites.example.com",
    }))
    .unwrap();
    cfg.plans = pro_core::plans::default_plans();
    cfg
}

mysql_test!(native_click_changes_are_transactional_and_revisioned, |pool| {
    let account=pro_db::accounts::create(&pool,"click@mysql.test","Click","unused").await.unwrap();
    let t=pro_db::tenants::create(&pool,&account.id,"click","Click","starter",&pro_core::now_iso(),22000,23000).await.unwrap();
    let first:i64=sqlx::query_scalar("SELECT revision FROM click_sync WHERE tenant_id=?").bind(&t.id).fetch_one(&pool).await.unwrap();
    let mut tx=pool.begin().await.unwrap();
    sqlx::query("UPDATE tenants SET status='active' WHERE id=?").bind(&t.id).execute(&mut *tx).await.unwrap();
    tx.rollback().await.unwrap();
    assert_eq!(first,sqlx::query_scalar::<_,i64>("SELECT revision FROM click_sync WHERE tenant_id=?").bind(&t.id).fetch_one(&pool).await.unwrap());
    pro_db::tenants::set_status(&pool,&t.id,pro_core::TenantStatus::Active).await.unwrap();
    pro_db::domains::add(&pool,&t.id,"click.example.test",pro_core::DomainKind::Subdomain,true).await.unwrap();
    let revision:i64=sqlx::query_scalar("SELECT revision FROM click_sync WHERE tenant_id=?").bind(&t.id).fetch_one(&pool).await.unwrap();
    assert_eq!(first+2,revision);
});

// Everything migration 0013 added, through the functions that use it: sums
// come back as DECIMAL from MySQL, and rows are added up with its own upsert.
mysql_test!(measurements_payments_and_notes_work, |pool| {
    use pro_db::{alerts, metrics, payments, storage, subscribers, usage};
    let a = pro_db::accounts::create(&pool, "o@example.com", "O", "h").await.unwrap();
    let t = pro_db::tenants::create(&pool, &a.id, "alice", "Alice", "starter", "2026-01-01T00:00:00Z", 21000, 21010).await.unwrap();

    let at = chrono::Utc::now() - chrono::Duration::minutes(2);
    let one = metrics::Site { requests: 4, bytes_out: 5_000_000_000, slowest_ms: 40, ..Default::default() };
    let server = metrics::Server { readings: 1, cpu_sum: 250, disk_used: 7, ..Default::default() };
    for _ in 0..2 {
        metrics::record(&pool, at, &[(t.id.clone(), one.clone())], Some(&server)).await.unwrap();
    }
    for grain in [metrics::Grain::Minute, metrics::Grain::Hour, metrics::Grain::Day] {
        let span = metrics::Span::last(grain, chrono::Duration::days(1));
        assert_eq!(metrics::by_site(&pool, &span).await.unwrap()[&t.id].bytes_out, 10_000_000_000);
        assert_eq!(metrics::all_sites(&pool, &span).await.unwrap()[0].1.slowest_ms, 40);
        assert_eq!(metrics::site(&pool, &t.id, &span).await.unwrap()[0].1.requests, 8);
        assert_eq!(metrics::server(&pool, &span).await.unwrap()[0].1.cpu(), 2.5);
    }
    metrics::purge(&pool).await.unwrap();

    let parts = storage::Parts { images: 5, largest: vec![storage::File { path: "images/ü.jpg".into(), bytes: 5 }], ..Default::default() };
    for _ in 0..2 {
        storage::save(&pool, &t.id, &parts).await.unwrap();
        storage::save_report(&pool, &t.id, &serde_json::json!({"version": "1"})).await.unwrap();
    }
    assert_eq!(storage::get(&pool, &t.id).await.unwrap().unwrap().largest, parts.largest);
    assert_eq!(storage::report(&pool, &t.id).await.unwrap().unwrap().0["version"], "1");
    assert_eq!(storage::reports(&pool).await.unwrap().len(), 1);

    let mut pay = payments::New { provider_payment_id: "in_1".into(), amount: 1900, currency: "usd".into(), paid_at: pro_core::now_iso(), paid: true, ..Default::default() };
    payments::record(&pool, "stripe", &a.id, Some(&t.id), &pay).await.unwrap();
    payments::record(&pool, "stripe", &a.id, Some(&t.id), &pay).await.unwrap();
    pay.refund = true;
    pay.amount = 400;
    payments::record(&pool, "stripe", &a.id, Some(&t.id), &pay).await.unwrap();
    assert_eq!(payments::for_account(&pool, &a.id).await.unwrap().len(), 2);
    assert_eq!(payments::totals(&pool).await.unwrap()[&a.id]["USD"], 1500);

    subscribers::add_note(&pool, &a.id, "s1", "Called about the import").await.unwrap();
    assert_eq!(subscribers::notes(&pool, &a.id).await.unwrap().len(), 1);
    subscribers::set_labels(&pool, &a.id, "vip, , VIP, agency").await.unwrap();
    assert_eq!(subscribers::labels(&pool).await.unwrap()[&a.id], "vip, agency");
    subscribers::sent(&pool, "O@example.com", "Welcome", "").await;
    assert_eq!(subscribers::emails(&pool, &a.id, 10).await.unwrap().len(), 1);
    subscribers::save_filter(&pool, "Late", "show=late").await.unwrap();
    assert_eq!(subscribers::filters(&pool).await.unwrap()[0].2, "show=late");

    alerts::settle(&pool, &[alerts::Trouble { kind: "disk", tenant_id: String::new(), message: "Full".into() }]).await.unwrap();
    assert_eq!(alerts::open(&pool).await.unwrap().len(), 1);
    alerts::settle(&pool, &[]).await.unwrap();
    assert_eq!(alerts::recent(&pool, 5).await.unwrap().len(), 1);
    alerts::purge(&pool, 1).await.unwrap();

    usage::record(&pool, &t.id, 3, 2, 100, 1).await.unwrap();
    assert_eq!(usage::platform_totals(&pool).await.unwrap(), (3, 2, 100));
    assert_eq!(usage::latest_all(&pool).await.unwrap()[&t.id].members, 3);

    pro_db::accounts::set_status(&pool, &a.id, "closing").await.unwrap();
    assert!(subscribers::ready_to_forget(&pool).await.unwrap().is_empty(), "its site is still there");
    pro_db::tenants::mark_deleted(&pool, &t.id).await.unwrap();
    pro_db::tenants::release_names(&pool, &t.id).await.unwrap();
    assert_eq!(subscribers::ready_to_forget(&pool).await.unwrap(), vec![a.id.clone()]);
    subscribers::forget(&pool, &a.id).await.unwrap();
    assert!(pro_db::accounts::find_by_email(&pool, "o@example.com").await.unwrap().is_none());
    assert_eq!(payments::for_account(&pool, &a.id).await.unwrap().len(), 2, "the books stay");
});

// Selling: plans in versions, extras, coupons, revenue, themes, allowances.
mysql_test!(what_is_sold_is_kept, |pool| {
    use pro_db::{coupons, extras, overuse, payments, plans, revenue, subscriptions, tenants, theme_rights};
    let a = pro_db::accounts::create(&pool, "o@example.com", "O", "h").await.unwrap();
    let t = tenants::create(&pool, &a.id, "alice", "Alice", "starter", "2026-01-01T00:00:00Z", 21000, 21010).await.unwrap();
    assert_eq!((t.plan_version, t.extras.is_none(), t.sold_as.is_none()), (1, true, true));

    let all = pro_core::plans::default_plans();
    plans::begin(&pool, &all).await.unwrap();
    let mut next = all[0].clone();
    (next.version, next.apps) = (2, Some(vec!["events".into()]));
    for _ in 0..2 {
        plans::put(&pool, &next, "staff:1").await.unwrap();
    }
    plans::rewrite(&pool, &all[0]).await.unwrap();
    plans::retire(&pool, "business").await.unwrap();
    let (now, old) = plans::load(&pool).await.unwrap().unwrap();
    assert_eq!((now.len(), old.len()), (5, 2));

    tenants::set_sold_as(&pool, &t.id, Some("second")).await.unwrap();
    tenants::set_plan(&pool, &t.id, "starter", 2).await.unwrap();
    assert_eq!(tenants::get(&pool, &t.id).await.unwrap().sold_as.as_deref(), Some("second"), "the same plan keeps its price");
    tenants::set_plan(&pool, &t.id, "creator", 1).await.unwrap();
    assert!(tenants::get(&pool, &t.id).await.unwrap().sold_as.is_none());
    assert_eq!(tenants::count_by_plan(&pool).await.unwrap(), [("creator".to_string(), 1, 1)]);
    assert_eq!(tenants::on_plan(&pool, "creator").await.unwrap().len(), 1);

    let row = extras::save(&pool, &extras::SiteExtra {
        tenant_id: t.id.clone(), account_id: a.id.clone(), slug: "st".into(), name: "More".into(), kind: "storage".into(), adds: 5 << 30, provider: "polar".into(),
        provider_subscription_id: Some("s1".into()), status: "active".into(), amount: 500, currency: "USD".into(), billing_interval: "month".into(), ..Default::default()
    }).await.unwrap();
    assert!(extras::add_up(&pool, &t.id).await.unwrap() && !extras::add_up(&pool, &t.id).await.unwrap());
    assert_eq!(extras::find_by_provider_id(&pool, "polar", "s1").await.unwrap().unwrap().id, row.id);
    extras::save(&pool, &extras::SiteExtra { status: "past_due".into(), past_due_since: Some("2020-01-01T00:00:00Z".into()), ..row.clone() }).await.unwrap();
    assert_eq!(extras::past_due_beyond(&pool, 14).await.unwrap().len(), 1);
    assert_eq!((extras::for_account(&pool, &a.id).await.unwrap().len(), extras::all(&pool).await.unwrap().len()), (1, 1));

    let sub = subscriptions::upsert(&pool, subscriptions::Upsert {
        account_id: &a.id, tenant_id: Some(&t.id), plan_slug: Some("creator"), provider: "polar", provider_subscription_id: Some("p1"), status: Some("active"),
        amount: Some(1500), currency: Some("usd"), billing_interval: Some("month"), coupon: Some("SPRING"), ..Default::default()
    }).await.unwrap();
    assert_eq!((sub.per_month(), sub.coupon.as_deref()), (1500, Some("SPRING")));
    subscriptions::set_price(&pool, &sub.id, 1400, "USD", "month").await.unwrap();
    assert_eq!(revenue::since(&pool, "").await.unwrap().len(), 2);

    let id = coupons::add(&pool, &coupons::Coupon { code: "spring".into(), percent: Some(20), currency: "USD".into(), lasts: "once".into(), provider_ids: "{}".into(), ..Default::default() }).await.unwrap();
    let c = coupons::get(&pool, &id).await.unwrap();
    coupons::set_id_at(&pool, &c, "polar", "d1").await.unwrap();
    coupons::set_on(&pool, &id, false).await.unwrap();
    assert_eq!((coupons::list(&pool).await.unwrap()[0].is_on, coupons::uses(&pool).await.unwrap()["SPRING"]), (0, 1));

    assert!(theme_rights::add(&pool, &a.id, None, "halogen", "bought", "o1").await.unwrap());
    assert!(!theme_rights::add(&pool, &a.id, None, "halogen", "bought", "o1").await.unwrap());
    assert_eq!(theme_rights::take_back(&pool, "o1").await.unwrap(), 1);

    let mut o = overuse::Overuse { tenant_id: t.id.clone(), what: "traffic".into(), period: "2026-12-01".into(), used: 9, allowed: 10, level: 80, over_since: None };
    overuse::save(&pool, &o).await.unwrap();
    o.level = 100;
    overuse::save(&pool, &o).await.unwrap();
    assert_eq!(overuse::for_tenant(&pool, &t.id).await.unwrap(), [o]);
    assert_eq!(overuse::all(&pool).await.unwrap().len(), 1);

    pro_db::accounts::set_billed_to(&pool, &a.id, &pro_core::BilledTo { company: "Ltd".into(), ..Default::default() }).await.unwrap();
    for n in ["a", "b"] {
        let pay = payments::New { provider_payment_id: n.into(), amount: 100, paid: true, currency: "usd".into(), paid_at: pro_core::now_iso(), ..Default::default() };
        payments::record(&pool, "polar", &a.id, None, &pay).await.unwrap();
    }
    let mut numbers: Vec<i64> = payments::since(&pool, "").await.unwrap().iter().map(|p| p.number).collect();
    numbers.sort();
    assert_eq!(numbers, [1, 2]);
    assert!(payments::for_account(&pool, &a.id).await.unwrap()[0].billed_to.as_deref().unwrap().contains("Ltd"));
});

mysql_test!(people_and_what_they_are_told, |pool| {
    use pro_core::TeamRole;
    use pro_db::{accounts, api, extras, help, notices, second_steps as steps, sessions, staff, subscribers, team, tenants, tokens};
    let a = accounts::create(&pool, "ada@example.com", "Ada", "h").await.unwrap();
    let b = accounts::create(&pool, "ben@example.com", "Ben", "h").await.unwrap();
    let t = tenants::create(&pool, &a.id, "one", "One", "starter", &pro_core::now_iso(), 21000, 21010).await.unwrap();
    accounts::set_tips(&pool, &a.id, false).await.unwrap();
    assert!(!accounts::get(&pool, &a.id).await.unwrap().tips && a.tips);

    // ---- two steps ----
    let who = sessions::Subject::Account;
    steps::begin(&pool, who, &a.id, "sealed").await.unwrap();
    steps::confirm(&pool, who, &a.id, &["x".into(), "y".into()]).await.unwrap();
    assert!(steps::spend_step(&pool, who, &a.id, 5).await.unwrap() && !steps::spend_step(&pool, who, &a.id, 5).await.unwrap());
    assert_eq!(steps::spend_recovery(&pool, who, &a.id, "x").await.unwrap(), Some(1));
    // Told apart by upper and lower case.
    steps::add_passkey(&pool, who, &a.id, "AbC", "key", -7, 1, "Laptop").await.unwrap();
    steps::add_passkey(&pool, who, &a.id, "aBc", "key", -7, 1, "Phone").await.unwrap();
    assert_eq!(steps::add_passkey(&pool, who, &b.id, "AbC", "key", -7, 1, "x").await.unwrap_err().status(), 409);
    let k = steps::find_passkey(&pool, who, "AbC").await.unwrap().unwrap();
    assert_eq!(k.name, "Laptop");
    steps::used_passkey(&pool, &k.id, 9).await.unwrap();
    assert_eq!((steps::passkeys(&pool, who, &a.id).await.unwrap().len(), steps::who_has(&pool, who).await.unwrap().len()), (2, 1));
    let s = sessions::create(&pool, who, &a.id, None, None, true).await.unwrap();
    assert!(sessions::resolve_strong(&pool, who, &s).await.unwrap().1);
    let token = tokens::issue(&pool, tokens::SECOND_STEP, "account", &a.id, serde_json::json!({})).await.unwrap();
    assert_eq!(tokens::peek(&pool, tokens::SECOND_STEP, &token).await.unwrap().subject_id, a.id);

    // ---- staff, team ----
    let g = staff::create(&pool, "g@example.com", "Grace", "a-long-password", pro_core::StaffRole::Admin).await.unwrap();
    staff::set_areas(&pool, &g.id, &[(pro_core::Area::Money, pro_core::Level::None)].into()).await.unwrap();
    assert!(!staff::get(&pool, &g.id).await.unwrap().sees(pro_core::Area::Money));
    let m = team::invite(&pool, &a.id, Some(&t.id), "Ben@example.com", TeamRole::Viewer, "").await.unwrap();
    team::accept(&pool, &m.id, &b.id).await.unwrap();
    team::set_role(&pool, &m.id, TeamRole::Developer).await.unwrap();
    assert_eq!(team::of_member(&pool, &b.id).await.unwrap()[0].role, TeamRole::Developer);

    // ---- help ----
    let r = help::open(&pool, help::New { account_id: &a.id, tenant_id: Some(&t.id), by: &a.id, name: "Ada", subject: "Slow ü", body: "It is", facts: &serde_json::json!({"a": 1}) }).await.unwrap();
    help::staff_says(&pool, &r.id, &g.id, "Grace", "Better?", false).await.unwrap();
    help::customer_says(&pool, &r.id, &a.id, "Ada", "Yes").await.unwrap();
    help::assign(&pool, &r.id, None).await.unwrap();
    assert_eq!((help::list(&pool, "open", "1001", 9).await.unwrap().len(), help::messages(&pool, &r.id).await.unwrap().len()), (1, 3));
    assert_eq!((help::counts(&pool).await.unwrap()["open"], help::unread(&pool, &a.id).await.unwrap()), (1, 0));
    help::close_quiet(&pool, 1).await.unwrap();

    // ---- notices, status ----
    let id = notices::add(&pool, &notices::Notice { title: "Hi".into(), kind: "info".into(), audience: "show=x".into(), email: "asked".into(), starts_at: pro_core::now_iso(), ..Default::default() }).await.unwrap();
    notices::set_people(&pool, &id, &[&a.id]).await.unwrap();
    assert_eq!((notices::showing(&pool, &a.id).await.unwrap().len(), notices::showing(&pool, &b.id).await.unwrap().len(), notices::to_email(&pool).await.unwrap().len()), (1, 0, 1));
    notices::put_away(&pool, &id, &a.id).await.unwrap();
    notices::put_away(&pool, &id, &a.id).await.unwrap();
    notices::emailed(&pool, &id, 1, true).await.unwrap();
    assert!(notices::showing(&pool, &a.id).await.unwrap().is_empty());
    assert!(notices::first_time(&pool, &a.id, "w").await.unwrap() && !notices::first_time(&pool, &a.id, "w").await.unwrap());
    let i = notices::begin_incident(&pool, &notices::Incident { title: "Slow".into(), kind: "problem".into(), state: "looking".into(), parts: vec!["sites".into()], starts_at: pro_core::now_iso(), ..Default::default() }, "x").await.unwrap();
    notices::say(&pool, &i, "solved", "y").await.unwrap();
    assert_eq!(notices::incidents(&pool, 9).await.unwrap()[0].updates.len(), 2);

    // ---- the API ----
    let key = api::make_key(&pool, Some(&a.id), None, &format!("account:{}", b.id), "k", &["read"], Some(9)).await.unwrap();
    assert!(api::find_key(&pool, &key).await.unwrap().is_some());
    api::make_key(&pool, None, None, "staff:x", "all", &["read"], None).await.unwrap();
    assert_eq!((api::keys(&pool, Some(&a.id)).await.unwrap().len(), api::keys(&pool, None).await.unwrap().len()), (1, 1));
    api::remove_keys_of(&pool, Some(&a.id), &format!("account:{}", b.id)).await.unwrap();
    assert!(api::find_key(&pool, &key).await.unwrap().is_none());
    api::add_hook(&pool, "h", Some(&a.id), "https://example.com/", "s", "*").await.unwrap();
    api::raise(&pool, "site.down", &t.id, &serde_json::Value::Null).await;
    let msg = api::hook_messages(&pool, "h", 9).await.unwrap().remove(0);
    api::hook_result(&pool, &msg, false, "500", true).await.unwrap();
    assert_eq!((api::get_hook(&pool, "h").await.unwrap().failures, api::hook_message(&pool, &msg.id).await.unwrap().state.as_str()), (1, "failed"));
    assert!(pro_db::jobs::claim(&pool, pro_db::jobs::Lane::Dns).await.unwrap().is_some_and(|j| j.kind == "send_hook"));
    api::purge(&pool).await.unwrap();

    // ---- changing hands, leaving ----
    extras::change_hands(&pool, &t.id, &b.id).await.unwrap();
    pro_db::subscriptions::let_go(&pool, &t.id).await.unwrap();
    subscribers::forget(&pool, &a.id).await.unwrap();
    assert!(help::of_account(&pool, &a.id).await.unwrap().is_empty() && api::hooks(&pool, Some(&a.id)).await.unwrap().is_empty());
});
