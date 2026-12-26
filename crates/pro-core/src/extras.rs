//! What can be bought on top of a plan: more of something it limits, or one
//! more site at a lower price.
//!
//! At a payment provider an extra is a product like any plan, with a
//! subscription of its own. [`Extra::as_plan`] gives it the shape the
//! providers know, under a slug that cannot be a plan's.
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

use crate::plans::{gigabytes, price_display, Plan};

/// Before the slug of an extra wherever plans and extras are mixed.
pub const PREFIX: &str = "extra:";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Storage,
    Traffic,
    Emails,
    Domains,
    /// One more site on the plan the customer already pays for.
    Site,
}

impl Kind {
    pub const ALL: [Kind; 5] = [Kind::Storage, Kind::Traffic, Kind::Emails, Kind::Domains, Kind::Site];

    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Storage => "storage",
            Kind::Traffic => "traffic",
            Kind::Emails => "emails",
            Kind::Domains => "domains",
            Kind::Site => "site",
        }
    }

    pub fn parse(s: &str) -> Option<Kind> {
        Self::ALL.into_iter().find(|k| k.as_str() == s)
    }

    pub fn label(self) -> &'static str {
        match self {
            Kind::Storage => "More storage (GB)",
            Kind::Traffic => "More traffic a month (GB)",
            Kind::Emails => "More emails a month",
            Kind::Domains => "More domains",
            Kind::Site => "One more site",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Extra {
    pub slug: String,
    pub name: String,
    pub kind: Kind,
    /// How much more: GB, emails or domains. Nothing for a site.
    #[serde(default)]
    pub amount: i64,
    pub price_cents: i64,
    pub interval: String,
    pub currency: String,
    #[serde(default)]
    pub price_ids: BTreeMap<String, String>,
    #[serde(default)]
    pub hidden: bool,
}

impl Extra {
    pub fn as_plan(&self) -> Plan {
        Plan {
            price_cents: self.price_cents,
            interval: self.interval.clone(),
            currency: self.currency.clone(),
            price_ids: self.price_ids.clone(),
            hidden: self.hidden,
            ..Plan::open(&format!("{PREFIX}{}", self.slug), &self.name)
        }
    }

    /// What it adds, in the unit the plan counts in.
    pub fn adds(&self) -> i64 {
        match self.kind {
            Kind::Storage | Kind::Traffic => self.amount << 30,
            Kind::Emails | Kind::Domains => self.amount,
            Kind::Site => 0,
        }
    }

    pub fn adds_text(&self) -> String {
        adds_text(self.kind, self.adds())
    }

    pub fn price_text(&self) -> String {
        format!("{} / {}", price_display(self.price_cents, &self.currency), self.interval)
    }

    pub fn is_purchasable(&self, provider: &str) -> bool {
        self.as_plan().is_purchasable(provider)
    }
}

pub fn adds_text(kind: Kind, adds: i64) -> String {
    match kind {
        Kind::Storage => format!("{} more storage", gigabytes(adds)),
        Kind::Traffic => format!("{} more traffic a month", gigabytes(adds)),
        Kind::Emails => format!("{} more emails a month", crate::plans::thousands(adds)),
        Kind::Domains if adds == 1 => "1 more domain".into(),
        Kind::Domains => format!("{adds} more domains"),
        Kind::Site => "One more site, on the plan of your first".into(),
    }
}
