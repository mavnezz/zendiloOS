use std::collections::HashMap;
use std::net::IpAddr;
use std::time::Duration;

use zendiloos_kernel::Timestamp;

use super::AccountName;

/// Wrong passwords one client gives for one account within this time are
/// one attempt …
pub const REPEATED_WITHIN: Duration = Duration::from_secs(60);
/// … but at most so many: a program that guesses is no client that repeats
/// itself.
pub const REPEATED_AT_MOST: u32 = 10;
/// Bounds memory when many addresses, or many accounts, are tried.
const MAX_TRACKED: usize = 10_000;

/// Gathers wrong passwords over SMB into attempts.
///
/// A client with an old password saved gives it again by itself, several
/// times within a second and then every time it looks for its drive. Each
/// would count as somebody typing a wrong password at the web interface,
/// and block a household's computer before anybody noticed. SMB does not
/// say whether a password given twice was the same one, so what is
/// gathered is told by time and number instead.
#[derive(Debug, Default)]
pub struct Repeats {
    /// By client (as blocks count them) and account.
    attempts: HashMap<(IpAddr, AccountName), Attempt>,
}

#[derive(Debug, Clone, Copy)]
struct Attempt {
    since: Timestamp,
    given: u32,
}

impl Repeats {
    /// Adds `given` wrong passwords of `client` for `account`, all at `at`;
    /// how many attempts begin with them.
    pub fn add(&mut self, client: IpAddr, account: &AccountName, at: Timestamp, given: u32) -> u32 {
        if given == 0 {
            return 0;
        }
        let key = (client, account.clone());
        let mut left = given;
        if let Some(attempt) = self.attempts.get_mut(&key)
            && at.duration_since(attempt.since) < REPEATED_WITHIN
        {
            let more = left.min(REPEATED_AT_MOST.saturating_sub(attempt.given));
            attempt.given += more;
            left -= more;
        }
        if left == 0 {
            return 0;
        }
        let begun = left.div_ceil(REPEATED_AT_MOST);
        self.attempts.insert(key, Attempt { since: at, given: left - (begun - 1) * REPEATED_AT_MOST });
        self.bound_memory(at);
        begun
    }

    fn bound_memory(&mut self, now: Timestamp) {
        if self.attempts.len() <= MAX_TRACKED {
            return;
        }
        self.attempts.retain(|_, attempt| now.duration_since(attempt.since) < REPEATED_WITHIN);
        while self.attempts.len() > MAX_TRACKED {
            let oldest =
                self.attempts.iter().min_by_key(|(_, attempt)| attempt.since).map(|(k, _)| k.clone());
            let Some(oldest) = oldest else { return };
            self.attempts.remove(&oldest);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(seconds: i64) -> Timestamp {
        Timestamp::from_unix_seconds(seconds)
    }

    fn name(name: &str) -> AccountName {
        AccountName::parse(name).unwrap()
    }

    fn ip(last: u8) -> IpAddr {
        IpAddr::from([192, 0, 2, last])
    }

    #[test]
    fn a_client_repeating_itself_makes_one_attempt_a_minute() {
        let mut repeats = Repeats::default();
        assert_eq!(repeats.add(ip(1), &name("anna"), at(100), 3), 1);
        assert_eq!(repeats.add(ip(1), &name("anna"), at(101), 2), 0);
        assert_eq!(repeats.add(ip(1), &name("anna"), at(159), 1), 0);
        assert_eq!(repeats.add(ip(1), &name("anna"), at(99), 1), 0, "told late");
        assert_eq!(repeats.add(ip(1), &name("anna"), at(160), 1), 1, "a minute after the first");
        assert_eq!(repeats.add(ip(1), &name("anna"), at(161), 0), 0);
    }

    #[test]
    fn another_account_or_client_is_another_attempt() {
        let mut repeats = Repeats::default();
        assert_eq!(repeats.add(ip(1), &name("anna"), at(100), 1), 1);
        assert_eq!(repeats.add(ip(1), &name("ben"), at(100), 1), 1);
        assert_eq!(repeats.add(ip(2), &name("anna"), at(100), 1), 1);
    }

    #[test]
    fn guessing_makes_an_attempt_of_every_ten() {
        let mut repeats = Repeats::default();
        assert_eq!(repeats.add(ip(1), &name("anna"), at(100), 10), 1);
        assert_eq!(repeats.add(ip(1), &name("anna"), at(100), 1), 1);
        assert_eq!(repeats.add(ip(1), &name("anna"), at(101), 9), 0);
        assert_eq!(repeats.add(ip(1), &name("anna"), at(102), 95), 10);
        // 95 are nine tens and five: five more fill the last.
        assert_eq!(repeats.add(ip(1), &name("anna"), at(102), 5), 0);
        assert_eq!(repeats.add(ip(1), &name("anna"), at(102), 1), 1);
        // The same one by one.
        let one_by_one: u32 = (0..100).map(|_| repeats.add(ip(2), &name("anna"), at(100), 1)).sum();
        assert_eq!(one_by_one, 10);
    }

    #[test]
    fn what_is_kept_is_bounded() {
        let mut repeats = Repeats::default();
        for i in 0..u32::try_from(MAX_TRACKED).unwrap() + 50 {
            repeats.add(IpAddr::from(i.to_be_bytes()), &name("anna"), at(i64::from(i) / 1000), 1);
        }
        assert_eq!(repeats.attempts.len(), MAX_TRACKED);
        repeats.add(ip(1), &name("anna"), at(1000), 1);
        assert_eq!(repeats.attempts.len(), 1, "what is over goes first");
    }
}
