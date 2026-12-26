//! Plans, and the `hostSettings` block each one compiles into.
//!
//! This is the whole contract between the platform and a tenant. Vuuut
//! already enforces host limits — `vuuut_db::limits::Limits::load` reads
//! `hostSettings.limits` out of the site's config and every create path checks
//! against it. So the platform does not need to police tenants at the edge: it
//! only has to write the right JSON into the right config file, and the site
//! enforces its own plan from the inside.
//!
//! That is why the limit *names* here are not ours to choose. They are the
//! names Vuuut's `limit-service` knows, and anything else is dropped with a
//! warning by the site at boot. The set is:
//!
//! * counted ceilings — `members`, `staff`, `newsletters`, `limitAutomations`,
//!   `uploads`, `storage`
//! * per-period ceilings — `emails`, dated from `subscription.start`
//! * flags — `customIntegrations`, `customThemes`, `limitStripeConnect`,
//!   `limitAnalytics`, `limitSocialWeb`, `limitCustomFields`,
//!   `publicSiteAccess`
//! * allowlists — `customThemes` with a list of permitted theme names, and
//!   `limitApps` with the apps that may be used
//!
//! `customThemes` appears twice on purpose: as a flag it means "no themes but
//! the official ones", and as an allowlist it means "these themes only". The
//! site reads an allowlist in preference to a flag, which is what lets a plan
//! say either.
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;

/// A plan as the platform sells it.
///
/// Prices live here as integer minor units (cents) to keep money out of
/// floating point. These are the numbers the pricing page shows; the payment
/// provider is the source of truth for what was actually charged, and
/// `price_ids` is the link between the two.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Plan {
    /// Stable identifier used in the database and in URLs: `starter`,
    /// `creator`, `team`, `business`.
    pub slug: String,
    pub name: String,
    /// Shown on the pricing page.
    pub description: String,
    pub price_cents: i64,
    /// `month` or `year`.
    pub interval: String,
    pub currency: String,
    /// What this plan is called at each payment provider, keyed by provider
    /// slug: `stripe` → a price id (`price_…`), `paddle` → a price id
    /// (`pri_…`), `polar` → a recurring product UUID.
    ///
    /// A map because the platform can be pointed at
    /// any supported provider — and an operator who migrates between them wants
    /// both ids live at once during the changeover, with existing
    /// subscriptions still billing at the old provider while new signups go to
    /// the new one. A plan with no id for the *active* provider is not for
    /// sale and does not appear on the pricing page, which is also how an
    /// internal plan an operator assigns by hand stays unlisted.
    #[serde(default)]
    pub price_ids: BTreeMap<String, String>,

    // ---- what the plan includes -------------------------------------------
    /// Ceiling on members. `None` is unlimited.
    #[serde(default)]
    pub max_members: Option<i64>,
    /// Ceiling on staff users. Contributors are free in Vuuut's own counting,
    /// so this is editors and above plus pending invites.
    #[serde(default)]
    pub max_staff: Option<i64>,
    /// Ceiling on active newsletters.
    #[serde(default)]
    pub max_newsletters: Option<i64>,
    /// Ceiling on active automations.
    #[serde(default)]
    pub max_automations: Option<i64>,
    /// Emails per monthly anniversary, also on yearly subscriptions.
    #[serde(default)]
    pub max_emails_per_period: Option<i64>,
    /// Largest single upload, in bytes.
    #[serde(default)]
    pub max_upload_bytes: Option<i64>,

    /// May the tenant install themes of its own? `false` restricts it to the
    /// official set.
    #[serde(default)]
    pub custom_themes: bool,
    /// If set, the only themes that may be installed — a stricter form of
    /// `custom_themes` for plans that ship a curated list.
    #[serde(default)]
    pub theme_allowlist: Vec<String>,
    /// Custom integrations and the Admin API keys that come with them.
    #[serde(default)]
    pub custom_integrations: bool,
    /// May the tenant take paid member subscriptions at all?
    ///
    /// Named for the capability rather than the processor on purpose. Today
    /// the CMS has exactly one way to charge a member — Stripe Connect — so
    /// this compiles to Vuuut's `limitStripeConnect` flag and nothing else.
    /// When the CMS gains further processors, this plan field does not change:
    /// only [`Plan::host_settings`] does, emitting whichever limit names the
    /// CMS has by then. That keeps a stored plan, and every operator's
    /// `pro.json`, valid across that change.
    ///
    /// `stripe_connect` stays accepted as an alias so configs written against
    /// the earlier name keep loading.
    #[serde(default, alias = "stripe_connect", alias = "stripeConnect")]
    pub paid_memberships: bool,
    /// The analytics screens.
    #[serde(default)]
    pub analytics: bool,
    /// Social web / ActivityPub federation.
    #[serde(default)]
    pub social_web: bool,
    /// Custom fields on posts.
    #[serde(default)]
    pub custom_fields: bool,
    /// Whether the site is readable by the public at all. Turned off is how a
    /// suspended or unpaid site is kept online but closed — the admin still
    /// works, so the owner can pay and come back.
    #[serde(default = "yes")]
    pub public_site_access: bool,

    // ---- platform-side allowances -----------------------------------------
    /// How many custom domains the tenant may attach. Vuuut knows nothing
    /// about this one; it is enforced here, because domains are the platform's
    /// to route.
    #[serde(default)]
    pub max_custom_domains: i64,
    /// Storage for the whole site (content, database and its own backups), in
    /// bytes. The site refuses an upload that would go past it.
    #[serde(default)]
    pub max_storage_bytes: Option<i64>,
    /// Days of trial granted on signup. `0` means payment up front.
    #[serde(default)]
    pub trial_days: i64,
    /// Order on the pricing page; lower is first.
    #[serde(default)]
    pub sort_order: i64,
    /// Hidden plans still work for accounts already on them, but are not
    /// offered to anybody new — which is how a price rise leaves existing
    /// customers alone.
    #[serde(default)]
    pub hidden: bool,
    /// Hours between automatic backups. `None` is once a day.
    #[serde(default)]
    pub backup_hours: Option<i64>,
    /// How many automatic backups are kept. `None` is five.
    #[serde(default)]
    pub backups_kept: Option<i64>,
    /// Memory one site may use, in MB. `None` is the usual, 0 is no limit.
    #[serde(default)]
    pub memory_mb: Option<i64>,
    /// Processor time one site may use, in percent of one core. `None` is the
    /// usual, 0 is no limit.
    #[serde(default)]
    pub cpu_percent: Option<i64>,
    /// Traffic one site may have in a billing month, in bytes. A site that
    /// stays over it is slowed down, never closed. `None` is no limit.
    #[serde(default)]
    pub max_traffic_bytes: Option<i64>,
    /// Whether a staging copy may be made.
    #[serde(default = "yes")]
    pub staging: bool,
    /// The apps that can be used, by key (see [`APPS`]). `None` is all.
    #[serde(default)]
    pub apps: Option<Vec<String>>,
    /// Paid themes a site may choose at no extra cost; -1 is all of them.
    #[serde(default)]
    pub paid_themes: i64,
    /// Goes up when the plan changes for new customers only. Those who bought
    /// an earlier one keep it; see `Effective::plan_for`.
    #[serde(default = "first")]
    pub version: i64,
}

fn yes() -> bool {
    true
}

fn first() -> i64 {
    1
}

/// The CMS's apps, by the key its admin knows them by.
pub const APPS: &[(&str, &str)] = &[
    ("ecom", "Store"),
    ("booking", "Booking"),
    ("events", "Events"),
    ("lms", "Courses"),
    ("ims", "Institute"),
    ("forums", "Forum"),
    ("communities", "Social networking"),
    ("jobs", "Jobs"),
    ("directories", "Directory"),
    ("properties", "Properties"),
    ("podcast", "Podcast"),
    ("portfolio", "Portfolio"),
    ("docs", "Docs"),
];

impl Plan {
    /// Everything, without limits: what the others are described against.
    pub fn open(slug: &str, name: &str) -> Plan {
        Plan {
            slug: slug.into(),
            name: name.into(),
            description: String::new(),
            price_cents: 0,
            interval: "month".into(),
            currency: "USD".into(),
            price_ids: BTreeMap::new(),
            max_members: None,
            max_staff: None,
            max_newsletters: None,
            max_automations: None,
            max_emails_per_period: None,
            max_upload_bytes: None,
            custom_themes: true,
            theme_allowlist: vec![],
            custom_integrations: true,
            paid_memberships: true,
            analytics: true,
            social_web: true,
            custom_fields: true,
            public_site_access: true,
            max_custom_domains: i64::MAX,
            max_storage_bytes: None,
            trial_days: 0,
            sort_order: 0,
            hidden: false,
            backup_hours: None,
            backups_kept: None,
            memory_mb: None,
            cpu_percent: None,
            max_traffic_bytes: None,
            staging: true,
            apps: None,
            paid_themes: -1,
            version: 1,
        }
    }

    /// Old catalogues with an unset allowance adopt the tier default.
    pub fn email_allowance(&self) -> i64 {
        self.max_emails_per_period.unwrap_or_else(|| {
            if self.slug.starts_with("business") { 100_000 }
            else if self.slug.starts_with("creator") { 25_000 }
            else { 5_000 }
        }).max(0)
    }

    /// Emails a month, or `None` for as many as it likes: only the owner's
    /// own plan says that.
    pub fn email_limit(&self) -> Option<i64> {
        if self.slug == INTERNAL {
            self.max_emails_per_period
        } else {
            Some(self.email_allowance())
        }
    }

    /// Compile this plan into the `hostSettings` object a tenant's
    /// `config.production.json` carries.
    ///
    /// `subscription_start` must be an ISO-8601 date: the periodic email limit
    /// is dated from it, and a site whose config has a `maxPeriodic` limit but
    /// no `subscription.start` drops that limit at boot with a warning. So an
    /// email ceiling only takes effect once the platform knows when the
    /// billing period began — which is exactly the right behaviour, but it
    /// means this argument is not optional in practice.
    ///
    /// `billing_url` is where the site's own admin screens send an owner who
    /// hits a limit. Ghost falls back to `https://ghost.org/help/` when the
    /// host supplies none, which would be wrong here — on this platform the
    /// owner's billing page is ours, not Vuuut's.
    pub fn host_settings(&self, subscription_start: &str, billing_url: &str) -> Value {
        let mut limits = Map::new();

        // Counted ceilings. A plan that leaves one unset is unlimited for it,
        // and the key is omitted entirely rather than set high — an absent
        // limit costs the site one map lookup, where a present one costs a
        // COUNT(*) on every create.
        if let Some(max) = self.max_members {
            limits.insert(
                "members".into(),
                json!({
                    "max": max,
                    "error": format!(
                        "Your {} plan includes {{{{max}}}} members. You currently have {{{{count}}}}. \
                         Upgrade to add more.",
                        self.name
                    ),
                }),
            );
        }
        if let Some(max) = self.max_staff {
            limits.insert(
                "staff".into(),
                json!({
                    "max": max,
                    "error": format!(
                        "Your {} plan includes {{{{max}}}} staff users. Upgrade to invite more.",
                        self.name
                    ),
                }),
            );
        }
        if let Some(max) = self.max_newsletters {
            limits.insert(
                "newsletters".into(),
                json!({
                    "max": max,
                    "error": format!("Your {} plan includes {{{{max}}}} newsletters.", self.name),
                }),
            );
        }
        if let Some(max) = self.max_automations {
            limits.insert(
                "limitAutomations".into(),
                json!({
                    "max": max,
                    "error": format!("Your {} plan includes {{{{max}}}} active automations.", self.name),
                }),
            );
        }
        if let Some(max) = self.max_upload_bytes {
            limits.insert(
                "uploads".into(),
                json!({
                    "max": max,
                    "error": "This file is larger than your plan allows.",
                }),
            );
        }

        if let Some(max) = self.max_storage_bytes {
            limits.insert(
                "storage".into(),
                json!({
                    "max": max,
                    "error": format!(
                        "Your {} plan includes {{{{max}}}} of storage, and this would go over it. \
                         Delete files you no longer need, or upgrade.",
                        self.name
                    ),
                }),
            );
        }

        // The one periodic limit. Dated from the subscription anniversary, so
        // a tenant's email allowance resets on their own billing day rather
        // than on the first of the month.
        if let Some(max) = self.email_limit() {
            limits.insert(
                "emails".into(),
                json!({
                    "maxPeriodic": max,
                    "error": format!(
                        "Your {} plan includes {{{{max}}}} emails per month. You have sent {{{{count}}}}.",
                        self.name
                    ),
                }),
            );
        }

        // Flags. These are written only when the plan *withholds* the feature:
        // `disabled: false` and an absent key mean the same thing to the site,
        // and leaving it absent keeps the config readable — what is listed is
        // what is restricted.
        if let Some(apps) = &self.apps {
            // An empty list would read as no limit at all.
            let allowed: Vec<&str> = if apps.is_empty() { vec!["none"] } else { apps.iter().map(String::as_str).collect() };
            limits.insert(
                "limitApps".into(),
                json!({"allowlist": allowed, "error": format!("Your {} plan does not include this app.", self.name)}),
            );
        }
        let mut flag = |name: &str, included: bool, message: &str| {
            if !included {
                limits.insert(name.into(), json!({"disabled": true, "error": message}));
            }
        };
        flag(
            "limitStripeConnect",
            self.paid_memberships,
            "Connecting Stripe to take payments is available on a higher plan.",
        );
        flag("limitAnalytics", self.analytics, "Analytics are available on a higher plan.");
        flag("limitSocialWeb", self.social_web, "The social web is available on a higher plan.");
        flag("limitCustomFields", self.custom_fields, "Custom fields are available on a higher plan.");
        flag(
            "customIntegrations",
            self.custom_integrations,
            "Custom integrations are available on a higher plan.",
        );
        flag(
            "publicSiteAccess",
            self.public_site_access,
            "This site is not currently published.",
        );

        // Themes: an allowlist if the plan names one, otherwise a flag. The
        // site prefers the allowlist when both are present, so writing only
        // one of the two keeps the intent unambiguous.
        if !self.theme_allowlist.is_empty() {
            limits.insert(
                "customThemes".into(),
                json!({
                    "allowlist": self.theme_allowlist,
                    "error": "This theme is not available on your plan.",
                }),
            );
        } else if !self.custom_themes {
            limits.insert(
                "customThemes".into(),
                json!({
                    "disabled": true,
                    "error": "Uploading your own theme is available on a higher plan.",
                }),
            );
        }

        json!({
            "siteId": Value::Null,
            // Nobody is asked to pay for the owner's own site.
            "billing": { "enabled": self.slug != INTERNAL, "url": billing_url },
            "subscription": { "start": subscription_start },
            "limits": Value::Object(limits),
            "emailQuota": {"autoStop":true},
            // Named so an operator reading a tenant's config can see which
            // plan produced these numbers without consulting the database.
            "plan": { "slug": self.slug, "name": self.name },
        })
    }

    /// What this plan is called at `provider`, if it is sold there.
    pub fn price_id(&self, provider: &str) -> Option<&str> {
        self.price_ids.get(provider).map(String::as_str).filter(|s| !s.trim().is_empty())
    }

    /// Whether a customer can buy this plan through `provider` right now.
    ///
    /// A hidden plan stays usable for accounts already on it — this only
    /// governs whether it is offered to somebody new.
    pub fn is_purchasable(&self, provider: &str) -> bool {
        !self.hidden && self.price_id(provider).is_some()
    }

    /// Price formatted for display: `$12` or `$12.50`.
    pub fn price_display(&self) -> String {
        price_display(self.price_cents, &self.currency)
    }

    /// What it brings in a month, in cents.
    pub fn per_month(&self) -> i64 {
        per_month(self.price_cents, &self.interval)
    }

    /// The same limits and features, whatever it is called and costs. Decides
    /// whether a change to a plan matters to those already on it.
    pub fn same_terms(&self, other: &Plan) -> bool {
        let bare = |p: &Plan| {
            let mut p = p.clone();
            (p.name, p.description, p.price_ids) = Default::default();
            (p.sort_order, p.hidden, p.trial_days, p.version) = (0, false, 0, 1);
            serde_json::to_value(p).unwrap_or_default()
        };
        bare(self) == bare(other)
    }

    /// The plan with what was added to it for one site.
    pub fn with_extras(mut self, extras: &BTreeMap<String, i64>) -> Plan {
        let of = |kind: &str| extras.get(kind).copied().unwrap_or(0).max(0);
        self.max_storage_bytes = self.max_storage_bytes.map(|n| n.saturating_add(of("storage")));
        self.max_traffic_bytes = self.max_traffic_bytes.map(|n| n.saturating_add(of("traffic")));
        if of("emails") > 0 && self.slug != INTERNAL {
            self.max_emails_per_period = Some(self.email_allowance().saturating_add(of("emails")));
        }
        self.max_custom_domains = self.max_custom_domains.saturating_add(of("domains"));
        self
    }

    /// How often a site on this plan is backed up, in hours.
    pub fn backup_every(&self) -> i64 {
        self.backup_hours.unwrap_or(24).clamp(1, 24 * 7)
    }

    /// How many of those are kept.
    pub fn backups_to_keep(&self) -> i64 {
        self.backups_kept.unwrap_or(5).clamp(1, 90)
    }

    /// What one site on this plan may take of the server: memory in MB and
    /// processor in percent of one core. `None` is as much as there is. The
    /// owner's own sites have no limit.
    pub fn share(&self) -> (Option<i64>, Option<i64>) {
        if self.slug == INTERNAL {
            return (None, None);
        }
        let of = |set: Option<i64>, usual: i64| Some(set.unwrap_or(usual)).filter(|n| *n > 0);
        (of(self.memory_mb, 1024), of(self.cpu_percent, 100))
    }

    /// Human-readable feature bullets for a pricing page.
    pub fn features(&self) -> Vec<String> {
        let mut out = Vec::new();
        out.push(match self.max_members {
            Some(n) => format!("{} members", thousands(n)),
            None => "Unlimited members".into(),
        });
        out.push(match self.max_staff {
            Some(1) => "1 staff user".into(),
            Some(n) => format!("{n} staff users"),
            None => "Unlimited staff users".into(),
        });
        {
            let n = self.email_allowance();
            out.push(format!("{} emails / month", thousands(n)));
        }
        out.push(match self.max_custom_domains {
            0 => "Subdomain only".into(),
            1 => "Custom domain".into(),
            n => format!("{n} custom domains"),
        });
        if let Some(bytes) = self.max_storage_bytes {
            out.push(format!("{} storage", gigabytes(bytes)));
        }
        if let Some(bytes) = self.max_traffic_bytes {
            out.push(format!("{} traffic / month", gigabytes(bytes)));
        }
        out.push(match &self.apps {
            None => "Every app: store, booking, courses, events and more".into(),
            Some(keys) if keys.is_empty() => "Publishing only, without the apps".into(),
            Some(keys) => APPS.iter().filter(|(k, _)| keys.iter().any(|x| x == k)).map(|(_, n)| *n).collect::<Vec<_>>().join(", "),
        });
        out.push(match self.backup_every() {
            24 => format!("Daily backups, {} kept", self.backups_to_keep()),
            n => format!("Backups every {n} hours, {} kept", self.backups_to_keep()),
        });
        if self.staging {
            out.push("Staging copy".into());
        }
        match self.paid_themes {
            0 => {}
            1 => out.push("1 paid theme included".into()),
            n if n < 0 => out.push("Every paid theme included".into()),
            n => out.push(format!("{n} paid themes included")),
        }
        if self.paid_memberships {
            out.push("Paid memberships via Stripe".into());
        }
        if self.custom_themes || !self.theme_allowlist.is_empty() {
            out.push("Custom themes".into());
        }
        if self.custom_integrations {
            out.push("Custom integrations & API access".into());
        }
        if self.social_web && self.custom_fields {
            out.push("Social web & custom fields".into());
        } else {
            if self.social_web {
                out.push("Social web".into());
            }
            if self.custom_fields {
                out.push("Custom fields".into());
            }
        }
        if self.analytics {
            out.push("Analytics".into());
        }
        out
    }
}

/// `$12`, or `$12.50`.
pub fn price_display(cents: i64, currency: &str) -> String {
    let symbol = match currency.to_uppercase().as_str() {
        "USD" => "$",
        "EUR" => "€",
        "GBP" => "£",
        other => return format!("{:.2} {other}", cents as f64 / 100.0),
    };
    if cents % 100 == 0 {
        format!("{symbol}{}", cents / 100)
    } else {
        format!("{symbol}{:.2}", cents as f64 / 100.0)
    }
}

pub fn per_month(cents: i64, interval: &str) -> i64 {
    if interval == "year" { cents / 12 } else { cents }
}

pub fn thousands(n: i64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// An allowance: whole gigabytes without a decimal, as it is sold.
pub fn gigabytes(bytes: i64) -> String {
    const GB: i64 = 1 << 30;
    match bytes / GB {
        n if n > 0 && bytes % GB == 0 && n % 1024 == 0 => format!("{} TB", n / 1024),
        n if n > 0 && bytes % GB == 0 => format!("{} GB", thousands(n)),
        _ => bytes_display(bytes),
    }
}

/// Bytes as the nearest sensible unit. Used for quotas and backup sizes.
pub fn bytes_display(bytes: i64) -> String {
    const UNITS: [(&str, i64); 4] =
        [("TB", 1 << 40), ("GB", 1 << 30), ("MB", 1 << 20), ("KB", 1 << 10)];
    for (unit, size) in UNITS {
        if bytes >= size {
            let v = bytes as f64 / size as f64;
            return if v >= 10.0 {
                format!("{:.0} {unit}", v)
            } else {
                format!("{:.1} {unit}", v)
            };
        }
    }
    format!("{bytes} B")
}

/// The plans the platform ships with: three tiers, each sold monthly or
/// yearly.
///
/// Defaults an operator is expected to edit — prices, ceilings and price ids
/// are all theirs. `pro.json` overrides this list wholesale when it carries a
/// `plans` array, so changing the catalogue does not mean changing this file.
///
/// **A tier is two plans, not one.** `starter` and `starter-yearly` are
/// separate entries sharing a `sort_order`, because a plan is what gets
/// bought: it carries one price, one interval and one `price_ids` map, and a
/// subscription records the slug it was sold at. Giving `Plan` a second
/// yearly price instead would mean every provider's checkout, every webhook
/// lookup and every stored subscription had to start carrying an interval
/// beside the slug to stay unambiguous. Two rows cost nothing and the rest of
/// the platform already treats them as ordinary plans.
///
/// Member lists are unlimited. Each tier has a monthly email allowance shared
/// by newsletter and transactional sends, including on yearly subscriptions.
pub fn default_plans() -> Vec<Plan> {
    const GB: i64 = 1 << 30;
    let starter = Plan {
        description: "A publication for one person, on your own domain.".into(),
        price_cents: 900,
        max_staff: Some(3),
        max_newsletters: Some(1),
        max_automations: Some(3),
        max_emails_per_period: Some(5_000),
        max_upload_bytes: Some(10 << 20),
        max_custom_domains: 1,
        max_storage_bytes: Some(5 * GB),
        trial_days: 14,
        sort_order: 1,
        paid_themes: 0,
        ..Plan::open("starter", "Starter")
    };
    let creator = Plan {
        description: "A growing publication with a small team behind it.".into(),
        price_cents: 1_500,
        max_staff: Some(7),
        max_newsletters: Some(3),
        max_automations: Some(10),
        max_emails_per_period: Some(25_000),
        max_upload_bytes: Some(50 << 20),
        max_custom_domains: 3,
        max_storage_bytes: Some(15 * GB),
        trial_days: 14,
        sort_order: 2,
        backups_kept: Some(10),
        memory_mb: Some(1_536),
        cpu_percent: Some(150),
        paid_themes: 1,
        ..Plan::open("creator", "Creator")
    };
    let business = Plan {
        description: "Unlimited hands, every feature, priority support.".into(),
        price_cents: 4_900,
        max_emails_per_period: Some(100_000),
        max_upload_bytes: Some(100 << 20),
        max_custom_domains: 10,
        max_storage_bytes: Some(50 * GB),
        trial_days: 14,
        sort_order: 3,
        backup_hours: Some(12),
        backups_kept: Some(20),
        memory_mb: Some(3_072),
        cpu_percent: Some(200),
        ..Plan::open("business", "Business")
    };
    let yearly = |p: &Plan, price_cents| Plan { slug: format!("{}-yearly", p.slug), price_cents, interval: "year".into(), ..p.clone() };
    let years = [yearly(&starter, 8_400), yearly(&creator, 13_200), yearly(&business, 39_600)];
    [starter, creator, business].into_iter().chain(years).collect()
}

/// The plan the owner's own sites are on.
pub const INTERNAL: &str = "internal";

/// Everything, without limits. Built in rather than in the catalogue, so it is
/// never sold, listed or edited by accident.
pub fn internal_plan() -> Plan {
    Plan { description: "For the platform's own sites.".into(), hidden: true, ..Plan::open(INTERNAL, "Own site") }
}

/// The plan a site is put on when its subscription lapses.
///
/// Not a plan anybody buys: it keeps the admin reachable so the owner can fix
/// their billing, while `publicSiteAccess` closes the public site and every
/// ceiling drops to what already exists. The site stays whole — nothing is
/// deleted — which is the difference between suspended and cancelled.
pub fn suspended_plan() -> Plan {
    Plan {
        description: "Billing needs attention.".into(),
        max_members: Some(0),
        max_newsletters: Some(0),
        max_automations: Some(0),
        max_emails_per_period: Some(0),
        max_upload_bytes: Some(0),
        custom_themes: false,
        custom_integrations: false,
        paid_memberships: false,
        analytics: false,
        social_web: false,
        custom_fields: false,
        // The point of the whole plan.
        public_site_access: false,
        max_custom_domains: 0,
        max_storage_bytes: Some(0),
        paid_themes: 0,
        sort_order: 99,
        hidden: true,
        ..Plan::open("suspended", "Suspended")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The names written into `hostSettings.limits` have to be ones Vuuut's
    /// limit service knows; anything else is dropped at boot with a warning,
    /// which would turn a paid ceiling into no ceiling at all. This is the
    /// list from `vuuut_db::limits`.
    #[test]
    fn only_emits_limit_names_vuuut_understands() {
        const KNOWN: &[&str] = &[
            "members",
            "staff",
            "newsletters",
            "limitAutomations",
            "emails",
            "uploads", "storage", "limitApps",
            "customIntegrations",
            "customThemes",
            "limitStripeConnect",
            "limitAnalytics",
            "limitSocialWeb",
            "limitCustomFields",
            "publicSiteAccess",
        ];
        for plan in default_plans().into_iter().chain([suspended_plan(), internal_plan()]) {
            let hs = plan.host_settings("2026-01-01T00:00:00Z", "https://pro.example/billing");
            for name in hs["limits"].as_object().unwrap().keys() {
                assert!(KNOWN.contains(&name.as_str()), "plan {} emitted unknown limit {name}", plan.slug);
            }
        }
    }

    /// A periodic limit with no `subscription.start` is discarded by the site,
    /// so the two have to travel together.
    ///
    /// The limit is set here rather than taken from the catalogue: no shipped
    /// plan meters email any more, so there is nothing periodic left in
    /// `default_plans` to test this contract against. The contract still
    /// holds for any operator who sets one in `pro.json`, which is what this
    /// pins.
    #[test]
    fn periodic_limit_ships_with_a_start_date() {
        let mut plan = default_plans().into_iter().next().unwrap();
        plan.max_emails_per_period = Some(10_000);
        let hs = plan.host_settings("2026-03-04T00:00:00Z", "https://pro.example/billing");
        assert!(hs["limits"]["emails"]["maxPeriodic"].is_i64());
        assert_eq!(hs["subscription"]["start"], "2026-03-04T00:00:00Z");
    }

    #[test]
    fn every_shipped_plan_has_a_monthly_email_allowance() {
        for plan in default_plans() {
            assert!(plan.email_allowance() > 0);
            let host = plan.host_settings("2026-01-01T00:00:00Z", "https://pro.example/billing");
            assert_eq!(host["limits"]["emails"]["maxPeriodic"], plan.email_allowance());
            assert!(!host["limits"].as_object().unwrap().contains_key("members"));
        }
    }

    /// Every tier is sold both ways, and the two halves differ only in price
    /// and interval — a yearly subscriber must not quietly get a smaller
    /// plan.
    #[test]
    fn every_tier_is_sold_monthly_and_yearly() {
        let plans = default_plans();
        assert_eq!(plans.len(), 6, "three tiers, two intervals each");

        for slug in ["starter", "creator", "business"] {
            let monthly = plans.iter().find(|p| p.slug == slug).expect(slug);
            let yearly = plans
                .iter()
                .find(|p| p.slug == format!("{slug}-yearly"))
                .unwrap_or_else(|| panic!("{slug} has no yearly plan"));

            assert_eq!(monthly.interval, "month");
            assert_eq!(yearly.interval, "year");
            assert_eq!(monthly.sort_order, yearly.sort_order, "{slug}: sorts apart");
            assert_eq!(monthly.name, yearly.name, "{slug}: shown under one name");
            assert_eq!(monthly.max_storage_bytes, yearly.max_storage_bytes, "{slug}: storage");
            assert_eq!(monthly.max_staff, yearly.max_staff, "{slug}: staff");
            let staff = match slug { "starter" => Some(3), "creator" => Some(7), _ => None };
            assert_eq!(monthly.max_staff, staff, "{slug}: staff allowance");
            assert_eq!(monthly.custom_themes, yearly.custom_themes, "{slug}: themes");

            // Paying for a year costs less than paying twelve times.
            assert!(
                yearly.price_cents < monthly.price_cents * 12,
                "{slug}: the yearly price is not a discount"
            );
        }
    }

    /// An unlimited plan must omit the key rather than send a large number —
    /// a present limit costs a COUNT(*) on every create.
    #[test]
    fn unlimited_omits_the_limit() {
        let business = default_plans().into_iter().find(|p| p.slug == "business").unwrap();
        let hs = business.host_settings("2026-01-01T00:00:00Z", "https://pro.example/billing");
        let limits = hs["limits"].as_object().unwrap();
        assert!(!limits.contains_key("members"));
        assert!(!limits.contains_key("staff"));
    }

    /// Features the plan grants must not appear as restrictions.
    #[test]
    fn granted_features_are_not_written_as_flags() {
        let creator = default_plans().into_iter().find(|p| p.slug == "creator").unwrap();
        let hs = creator.host_settings("2026-01-01T00:00:00Z", "https://pro.example/billing");
        let limits = hs["limits"].as_object().unwrap();
        for granted in ["limitStripeConnect", "limitAnalytics", "customIntegrations", "customThemes"] {
            assert!(!limits.contains_key(granted), "{granted} should be absent on creator");
        }
    }

    #[test]
    fn all_public_plans_include_integrations_social_payments_and_analytics() {
        for plan in default_plans() {
            let host = plan.host_settings("2026-01-01T00:00:00Z", "https://pro.example/billing");
            for name in ["customIntegrations", "limitSocialWeb", "limitCustomFields", "limitStripeConnect", "limitAnalytics"] {
                assert!(host["limits"][name].is_null(), "{} restricts {name}", plan.slug);
            }
            let features = plan.features();
            for feature in ["Custom integrations & API access", "Social web & custom fields", "Paid memberships via Stripe", "Analytics"] {
                assert!(features.iter().any(|f| f == feature), "{} is missing {feature}", plan.slug);
            }
        }
    }

    /// A feature a plan does not grant has to be sent as a disabled flag, not
    /// left out — absent means "allowed" to the site.
    ///
    /// Explicit restrictions on a custom catalogue must still work even
    /// though every shipped tier includes these features.
    #[test]
    fn withheld_features_are_disabled() {
        let mut starter = default_plans().into_iter().find(|p| p.slug == "starter").unwrap();
        starter.social_web = false;
        starter.custom_integrations = false;
        let hs = starter.host_settings("2026-01-01T00:00:00Z", "https://pro.example/billing");
        assert_eq!(hs["limits"]["limitSocialWeb"]["disabled"], true);
        assert_eq!(hs["limits"]["customIntegrations"]["disabled"], true);
        // Granted, so it must not appear as a restriction.
        assert!(hs["limits"]["customThemes"]["disabled"].is_null());
    }

    /// An allowlist and a flag both claim `customThemes`; only one may be
    /// written, because the site silently prefers the allowlist.
    #[test]
    fn theme_allowlist_replaces_the_flag() {
        let mut plan = default_plans().into_iter().next().unwrap();
        plan.theme_allowlist = vec!["casper".into(), "source".into()];
        let hs = plan.host_settings("2026-01-01T00:00:00Z", "https://pro.example/billing");
        assert!(hs["limits"]["customThemes"]["allowlist"].is_array());
        assert!(hs["limits"]["customThemes"]["disabled"].is_null());
    }

    /// Suspension closes the public site and nothing else about it is
    /// destructive — the staff ceiling stays open so the owner can still sign
    /// in and pay.
    #[test]
    fn suspension_closes_the_site_but_keeps_the_admin() {
        let hs = suspended_plan().host_settings("2026-01-01T00:00:00Z", "https://pro.example/billing");
        assert_eq!(hs["limits"]["publicSiteAccess"]["disabled"], true);
        assert!(hs["limits"]["staff"].is_null());
    }

    /// The billing link has to be the platform's, not ghost.org's — the site
    /// falls back to Vuuut's help page when the host sends none.
    #[test]
    fn billing_url_is_the_platforms() {
        let hs = default_plans()[0].host_settings("2026-01-01T00:00:00Z", "https://pro.example/billing");
        assert_eq!(hs["billing"]["enabled"], true);
        assert_eq!(hs["billing"]["url"], "https://pro.example/billing");
    }

    /// A plan is only for sale where it has an id, so the same catalogue can
    /// be live at two providers during a migration without offering a plan
    /// neither of them can charge for.
    #[test]
    fn purchasable_only_where_a_price_id_exists() {
        let mut plan = default_plans().into_iter().next().unwrap();
        assert!(!plan.is_purchasable("stripe"), "no ids configured yet");

        plan.price_ids.insert("stripe".into(), "price_123".into());
        plan.price_ids.insert("polar".into(), "07521167-2b19-420a-9714-754d4b1d84ac".into());
        assert_eq!(plan.price_id("stripe"), Some("price_123"));
        assert_eq!(plan.price_id("polar"), Some("07521167-2b19-420a-9714-754d4b1d84ac"));
        assert!(plan.is_purchasable("stripe"));
        assert!(plan.is_purchasable("polar"));
        // Not sold at Paddle, so a Paddle-configured platform must not list it.
        assert!(!plan.is_purchasable("paddle"));

        // A blank id is a half-finished config, not a price.
        plan.price_ids.insert("paddle".into(), "  ".into());
        assert!(!plan.is_purchasable("paddle"));

        plan.hidden = true;
        assert!(!plan.is_purchasable("stripe"), "hidden plans are not offered");
    }

    #[test]
    fn extras_add_to_what_the_plan_has_and_never_limit_the_unlimited() {
        let extras: BTreeMap<String, i64> = [("storage", 10i64 << 30), ("emails", 5_000), ("domains", 2), ("traffic", 1 << 30)].map(|(k, v)| (k.to_string(), v)).into();
        let p = default_plans()[0].clone().with_extras(&extras);
        assert_eq!((p.max_storage_bytes, p.email_allowance(), p.max_custom_domains, p.max_traffic_bytes), (Some(15 << 30), 10_000, 3, None));
        assert_eq!(internal_plan().with_extras(&extras).email_limit(), None);
    }

    #[test]
    fn a_plan_without_some_apps_says_which_it_has() {
        let mut p = default_plans()[0].clone();
        let limit = |p: &Plan| p.host_settings("2026-01-01", "")["limits"]["limitApps"]["allowlist"].clone();
        assert!(limit(&p).is_null());
        p.apps = Some(vec!["events".into()]);
        assert_eq!(limit(&p), json!(["events"]));
        assert!(p.features().contains(&"Events".to_string()));
        p.apps = Some(vec![]);
        assert_eq!(limit(&p), json!(["none"]), "an empty list would be no limit");
    }

    #[test]
    fn a_name_or_a_price_id_is_not_new_terms_and_a_limit_is() {
        let was = default_plans()[0].clone();
        let mut now = was.clone();
        (now.name, now.hidden, now.version) = ("First".into(), true, 4);
        now.price_ids.insert("polar".into(), "x".into());
        assert!(was.same_terms(&now));
        now.max_staff = Some(4);
        assert!(!was.same_terms(&now));
    }

    #[test]
    fn formats_money_and_bytes() {
        let p = &default_plans()[0];
        assert_eq!(p.price_display(), "$9");
        assert_eq!(bytes_display(2 << 30), "2.0 GB");
        assert_eq!(thousands(1_000_000), "1,000,000");
        assert_eq!((gigabytes(5 << 30), gigabytes(1 << 40), gigabytes(1 << 29)), ("5 GB".into(), "1 TB".into(), "512 MB".into()));
    }

    #[test]
    fn the_owners_own_plan_limits_nothing_and_asks_for_nothing() {
        let host = internal_plan().host_settings("2026-01-01T00:00:00Z", "https://pro.example/billing");
        assert_eq!(host["limits"], json!({}));
        assert_eq!(host["billing"]["enabled"], false);
        assert!(!internal_plan().is_purchasable("stripe"));
        let mut demo = internal_plan();
        demo.max_emails_per_period = Some(0);
        let host = demo.host_settings("2026-01-01T00:00:00Z", "https://pro.example/billing");
        assert_eq!(host["limits"]["emails"]["maxPeriodic"], 0);
    }
}
