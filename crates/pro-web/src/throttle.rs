//! Slowing down people who guess.
//!
//! The sign-in, sign-up and password-reset forms are open to anybody, and
//! without a limit they are a password-guessing machine and a way to send
//! somebody a thousand emails. Each attempt is counted under a few keys at
//! once (see [`Rule`]), and refused while any of them is over its limit.
//!
//! In memory, because the platform is one process: a restart forgets the
//! counts, which costs an attacker nothing they could plan around and saves a
//! database write on every attempt.
//!
//! An address is never locked out on its own. If it were, anybody could keep
//! the owner out of their own console by typing their email with a wrong
//! password. The tight limit is on an address *from one place*; the limit on
//! the address alone is far higher.
use pro_core::{ProError, Result};
use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Up to `max` attempts in `window`.
#[derive(Debug, Clone, Copy)]
pub struct Rule {
    pub max: usize,
    pub window: Duration,
}

const fn rule(max: usize, minutes: u64) -> Rule {
    Rule { max, window: Duration::from_secs(minutes * 60) }
}

/// Wrong passwords for one email from one place.
pub const SIGNIN_PAIR: Rule = rule(8, 15);
/// Wrong passwords from one place, whatever the email.
pub const SIGNIN_IP: Rule = rule(30, 15);
/// Wrong passwords for one email from everywhere.
pub const SIGNIN_EMAIL: Rule = rule(100, 60);
/// New accounts from one place.
pub const SIGNUP_IP: Rule = rule(10, 60);
/// Reset links and confirmation links asked for from one place.
pub const MAIL_IP: Rule = rule(10, 60);
/// The same, to one email.
pub const MAIL_EMAIL: Rule = rule(4, 60);
/// Reset links that did not work, from one place.
pub const TOKEN_IP: Rule = rule(20, 60);

/// Requests to the API with one key.
pub const API: Rule = rule(300, 5);

/// Messages to support from one person.
pub const HELP: Rule = rule(20, 60);

/// Invitations from one account.
pub const INVITES: Rule = rule(30, 60);

/// Wrong codes and passwords for one person who is known already.
pub const CODE: Rule = rule(6, 15);

/// Wrong passwords at the door of one site, from one place.
pub const WALL_IP: Rule = rule(10, 15);

/// Keys held before old ones are cleared out. A flood of made-up addresses
/// must not become a flood of memory.
const SWEEP_AT: usize = 20_000;

#[derive(Default)]
pub struct Throttle {
    seen: Mutex<HashMap<String, Vec<Instant>>>,
}

impl Throttle {
    fn seen(&self) -> std::sync::MutexGuard<'_, HashMap<String, Vec<Instant>>> {
        self.seen.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Refuse if any of these keys has used up its attempts.
    pub fn check(&self, keys: &[(String, Rule)]) -> Result<()> {
        let now = Instant::now();
        let mut seen = self.seen();
        let mut wait = Duration::ZERO;
        for (key, rule) in keys {
            let Some(times) = seen.get_mut(key) else { continue };
            times.retain(|t| now.duration_since(*t) < rule.window);
            if times.len() >= rule.max {
                wait = wait.max(rule.window.saturating_sub(now.duration_since(times[0])));
            }
        }
        if wait.is_zero() {
            return Ok(());
        }
        let minutes = wait.as_secs().div_ceil(60).max(1);
        Err(ProError::TooManyRequests(format!(
            "Too many attempts. Please try again in {minutes} minute{}.",
            if minutes == 1 { "" } else { "s" }
        )))
    }

    /// Count one attempt against each key.
    pub fn count(&self, keys: &[(String, Rule)]) {
        let now = Instant::now();
        let mut seen = self.seen();
        if seen.len() > SWEEP_AT {
            seen.retain(|_, times| {
                times.last().is_some_and(|t| now.duration_since(*t) < Duration::from_secs(3600))
            });
        }
        for (key, rule) in keys {
            let times = seen.entry(key.clone()).or_default();
            // Never more than the limit: past it, the count says all it can.
            if times.len() < rule.max {
                times.push(now);
            }
        }
    }

    /// Check, then count, for forms where every submission costs something.
    pub fn take(&self, keys: &[(String, Rule)]) -> Result<()> {
        self.check(keys)?;
        self.count(keys);
        Ok(())
    }

    /// A correct password: that email from that place starts again.
    pub fn forget(&self, key: &str) {
        self.seen().remove(key);
    }
}

/// How one place is written in a key. An IPv6 customer holds a whole /64 and
/// can change address at will, so that is what is counted.
pub fn place(ip: Option<IpAddr>) -> Option<String> {
    Some(match ip? {
        IpAddr::V4(v4) => v4.to_string(),
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => v4.to_string(),
            None => {
                let s = v6.segments();
                format!("{:x}:{:x}:{:x}:{:x}::/64", s[0], s[1], s[2], s[3])
            }
        },
    })
}

/// The keys one sign-in attempt is counted under. The first is the one a
/// correct password clears. `who` keeps the two sign-in forms apart.
pub fn signin_keys(who: &str, email: &str, ip: Option<IpAddr>) -> Vec<(String, Rule)> {
    let email = email.trim().to_lowercase();
    let place = place(ip);
    let mut keys = vec![(
        format!("signin:{who}:{email}@{}", place.as_deref().unwrap_or("-")),
        SIGNIN_PAIR,
    )];
    if let Some(place) = place {
        keys.push((format!("signin:{who}:ip:{place}"), SIGNIN_IP));
    }
    keys.push((format!("signin:{who}:email:{email}"), SIGNIN_EMAIL));
    keys
}

/// The key for a form counted only by where it came from.
pub fn ip_keys(what: &str, ip: Option<IpAddr>, rule: Rule) -> Vec<(String, Rule)> {
    place(ip).map(|p| (format!("{what}:ip:{p}"), rule)).into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> Option<IpAddr> {
        Some(s.parse().unwrap())
    }

    #[test]
    fn guessing_is_stopped_and_a_correct_password_clears_it() {
        let t = Throttle::default();
        let keys = signin_keys("account", "A@Example.com ", ip("203.0.113.7"));
        for _ in 0..SIGNIN_PAIR.max {
            t.check(&keys).unwrap();
            t.count(&keys);
        }
        let err = t.check(&keys).unwrap_err();
        assert_eq!(err.status(), 429);
        assert!(err.public_message().contains("try again in"), "{err}");

        // The same person written differently is the same person.
        assert!(t.check(&signin_keys("account", "a@example.com", ip("203.0.113.7"))).is_err());
        t.forget(&keys[0].0);
        assert!(t.check(&keys).is_ok());
    }

    /// Somebody guessing at the owner's password must not lock the owner out.
    #[test]
    fn a_stranger_cannot_lock_somebody_out() {
        let t = Throttle::default();
        let stranger = signin_keys("staff", "owner@example.com", ip("198.51.100.9"));
        for _ in 0..SIGNIN_IP.max {
            t.count(&stranger);
        }
        assert!(t.check(&stranger).is_err());
        assert!(t.check(&signin_keys("staff", "owner@example.com", ip("203.0.113.7"))).is_ok());
    }

    #[test]
    fn many_emails_from_one_place_are_stopped() {
        let t = Throttle::default();
        for i in 0..SIGNIN_IP.max {
            t.count(&signin_keys("account", &format!("{i}@example.com"), ip("203.0.113.7")));
        }
        assert!(t.check(&signin_keys("account", "new@example.com", ip("203.0.113.7"))).is_err());
        assert!(t.check(&signin_keys("account", "new@example.com", ip("203.0.113.8"))).is_ok());
    }

    #[test]
    fn an_ipv6_customer_is_one_place() {
        assert_eq!(place(ip("2001:db8:1:2:aaaa::1")), place(ip("2001:db8:1:2:bbbb::9")));
        assert_ne!(place(ip("2001:db8:1:2::1")), place(ip("2001:db8:1:3::1")));
        assert_eq!(place(ip("::ffff:203.0.113.7")).as_deref(), Some("203.0.113.7"));
    }

    #[test]
    fn attempts_age_out() {
        let t = Throttle::default();
        let keys = vec![("k".to_string(), Rule { max: 1, window: Duration::from_millis(30) })];
        t.take(&keys).unwrap();
        assert!(t.take(&keys).is_err());
        std::thread::sleep(Duration::from_millis(40));
        assert!(t.take(&keys).is_ok());
    }
}
