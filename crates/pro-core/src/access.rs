//! Who may do what: the people a customer lets into their account, and the
//! parts of the console somebody on the staff is kept out of.
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

use crate::models::{Staff, StaffRole};

/// What an action in the customers' dashboard takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Need {
    /// See a site, its figures and its logs.
    Look,
    /// Change something about a site.
    Work,
    /// Plans, payments and invoices.
    Money,
    /// Make, delete or give away a site, and choose who else gets in.
    Own,
}

/// What somebody may do in an account that is not theirs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TeamRole {
    Owner,
    Billing,
    Developer,
    Viewer,
}

impl TeamRole {
    pub const ALL: [TeamRole; 4] = [TeamRole::Owner, TeamRole::Billing, TeamRole::Developer, TeamRole::Viewer];

    pub fn as_str(self) -> &'static str {
        match self {
            TeamRole::Owner => "owner",
            TeamRole::Billing => "billing",
            TeamRole::Developer => "developer",
            TeamRole::Viewer => "viewer",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|r| r.as_str() == s)
    }
    pub fn label(self) -> &'static str {
        match self {
            TeamRole::Owner => "Owner",
            TeamRole::Billing => "Billing",
            TeamRole::Developer => "Developer",
            TeamRole::Viewer => "Viewer",
        }
    }
    pub fn about(self) -> &'static str {
        match self {
            TeamRole::Owner => "Everything, including payments, new and deleted sites, and the team",
            TeamRole::Billing => "Plans, payments and invoices. Can look at the sites",
            TeamRole::Developer => "Everything about a site, including signing in to its admin. No payments, and no deleting",
            TeamRole::Viewer => "Can look, and change nothing",
        }
    }
    pub fn may(self, need: Need) -> bool {
        match (self, need) {
            (_, Need::Look) | (TeamRole::Owner, _) => true,
            (TeamRole::Developer, Need::Work) | (TeamRole::Billing, Need::Money) => true,
            _ => false,
        }
    }
}

/// A part of the owner's console that can be closed for somebody.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Area {
    Sites,
    People,
    Money,
    Domains,
    Backups,
    Help,
    Settings,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    None,
    Look,
    /// As much as the role allows.
    Change,
}

impl Level {
    pub const ALL: [Level; 3] = [Level::Change, Level::Look, Level::None];
    pub fn as_str(self) -> &'static str {
        match self {
            Level::None => "none",
            Level::Look => "look",
            Level::Change => "change",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|l| l.as_str() == s)
    }
    pub fn label(self) -> &'static str {
        match self {
            Level::None => "Closed",
            Level::Look => "Look only",
            Level::Change => "As their role",
        }
    }
}

impl Area {
    pub const ALL: [Area; 7] = [Area::Sites, Area::People, Area::Money, Area::Domains, Area::Backups, Area::Help, Area::Settings];

    pub fn key(self) -> &'static str {
        match self {
            Area::Sites => "sites",
            Area::People => "people",
            Area::Money => "money",
            Area::Domains => "domains",
            Area::Backups => "backups",
            Area::Help => "help",
            Area::Settings => "settings",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Area::Sites => "Sites and themes",
            Area::People => "Customers",
            Area::Money => "Revenue and plans",
            Area::Domains => "Domains and certificates",
            Area::Backups => "Backups",
            Area::Help => "Support and notices",
            Area::Settings => "Settings and updates",
        }
    }

    /// Which part of the console an address belongs to. `None` is open to
    /// everybody on the staff.
    pub fn of(path: &str) -> Option<Area> {
        let rest = path.strip_prefix("/owner/")?;
        let mut parts = rest.split('/');
        let first = parts.next().unwrap_or("");
        // One person's payments are money, wherever they are shown.
        if first == "customers" && matches!(parts.nth(1), Some("payments" | "time")) {
            return Some(Area::Money);
        }
        Some(match first {
            "sites" | "mine" | "bulk" | "themes" | "analytics" => Area::Sites,
            "customers" | "customers.csv" => Area::People,
            "revenue" | "plans" | "payments" | "webhooks" | "subscriptions" => Area::Money,
            "domains" | "certificates" => Area::Domains,
            "backups" => Area::Backups,
            "support" | "notices" | "status" => Area::Help,
            "settings" | "updates" | "api" => Area::Settings,
            _ => return None,
        })
    }
}

/// What a request in the console amounts to. Opening somebody's site and
/// taking a copy of it away are more than looking.
pub fn is_change(method_is_get: bool, path: &str) -> bool {
    !method_is_get || path.ends_with("/open") || path.ends_with("/export") || (path.contains("/backups/") && !path.ends_with("/restore")) || path.ends_with(".csv")
}

/// The areas somebody is kept out of, as they are stored.
pub fn read_areas(stored: Option<&str>) -> BTreeMap<Area, Level> {
    // One that cannot be read closes nothing: the role still holds.
    let named: BTreeMap<String, String> = stored.and_then(|s| serde_json::from_str(s).ok()).unwrap_or_default();
    Area::ALL.into_iter().filter_map(|a| Some((a, Level::parse(named.get(a.key())?)?))).collect()
}

impl Staff {
    pub fn level(&self, area: Area) -> Level {
        if self.role == StaffRole::Owner {
            return Level::Change;
        }
        self.areas.get(&area).copied().unwrap_or(Level::Change)
    }
    pub fn sees(&self, area: Area) -> bool {
        self.level(area) >= Level::Look
    }
    /// Their role, and the area open to them.
    pub fn may_change(&self, area: Area, role: StaffRole) -> bool {
        self.can(role) && self.level(area) == Level::Change
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_role_in_a_team_does_its_own_part() {
        let may = |r: TeamRole| [Need::Look, Need::Work, Need::Money, Need::Own].map(|n| r.may(n));
        assert_eq!(may(TeamRole::Owner), [true; 4]);
        assert_eq!(may(TeamRole::Developer), [true, true, false, false]);
        assert_eq!(may(TeamRole::Billing), [true, false, true, false]);
        assert_eq!(may(TeamRole::Viewer), [true, false, false, false]);
    }

    #[test]
    fn every_address_of_the_console_has_its_area() {
        for (path, area) in [
            ("/owner/sites/1/logs", Some(Area::Sites)),
            ("/owner/customers/1", Some(Area::People)),
            ("/owner/customers/1/payments", Some(Area::Money)),
            ("/owner/customers.csv", Some(Area::People)),
            ("/owner/plans/new", Some(Area::Money)),
            ("/owner/support/1", Some(Area::Help)),
            ("/owner/updates", Some(Area::Settings)),
            ("/owner/dashboard", None),
            ("/owner/account", None),
            ("/dashboard/sites/1", None),
        ] {
            assert_eq!(Area::of(path), area, "{path}");
        }
        assert!(is_change(true, "/owner/sites/1/open") && is_change(false, "/owner/plans") && is_change(true, "/owner/sites/1/backups/2"));
        assert!(!is_change(true, "/owner/sites/1/backups") && !is_change(true, "/owner/sites/1/backups/2/restore"));
    }
}
