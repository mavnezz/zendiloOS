//! The guest's configuration: one JSON document zendiloosd puts into the
//! sandbox's domain as the fw_cfg entry [`crate::CONFIG_ENTRY`], which only
//! the guest's root reads. It holds no secret: the keys stay with the relay.
//!
//! ```json
//! {"version": 1, "name": "website", "time_zone": "Europe/Berlin",
//!  "account": "agent", "agent": "claude-code",
//!  "environment": {"ANTHROPIC_BASE_URL": "http://127.0.0.1:3129/anthropic",
//!                  "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC": "1"}}
//! ```
//!
//! The tools disk and zendiloosd come from the same package, so the guest
//! tools read exactly this version and refuse fields they do not know.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// The document's version.
pub const VERSION: u32 = 1;
/// The longest document.
pub const MAX_DOCUMENT: usize = 64 * 1024;
/// The most environment variables.
pub const MAX_VARIABLES: usize = 64;
/// The longest command run at every start.
pub const MAX_RUN_AT_START: usize = 1024;
/// The longest value of a variable.
pub const MAX_VALUE: usize = 1024;

/// What a placeholder key says: the agent needs one set to talk to the
/// gateway at all, and the gateway puts the real key in its place.
pub const PLACEHOLDER_KEY: &str = "zendiloos-gateway";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GuestConfig {
    pub version: u32,
    /// The sandbox's name, which is the guest's host name.
    pub name: String,
    /// The NAS's time zone, as in `/usr/share/zoneinfo` (`Europe/Berlin`).
    pub time_zone: String,
    /// The account the agent works as (`agent`, UID 1000 in the base image).
    pub account: String,
    pub agent: AgentKind,
    /// Written to `/etc/environment` (processes that read it through PAM)
    /// and `/etc/profile.d/zendiloos-sandbox.sh` (login shells), and given
    /// to every window of the terminal.
    #[serde(default)]
    pub environment: BTreeMap<String, String>,
    /// A command the guest tools start in a tmux session of its own
    /// (`run-at-start`) at every start, as the account, once the agent is
    /// installed or brought up to date: for an agent meant to work
    /// unattended. The administrator's own text, run by the account's
    /// shell; printable, one line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_at_start: Option<String>,
}

/// Which agent the sandbox was made for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AgentKind {
    ClaudeCode,
    Codex,
    Opencode,
    Shell,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConfigError {
    #[error("the configuration is longer than {MAX_DOCUMENT} bytes")]
    TooLong,
    #[error("the configuration is not valid: {0}")]
    Malformed(String),
    #[error("the configuration has version {0}, not {VERSION}")]
    Version(u32),
    #[error("the sandbox's name is no host name")]
    BadName,
    #[error("not a time zone")]
    BadTimeZone,
    #[error("not an account name")]
    BadAccount,
    #[error("an environment variable's name or value is not allowed: {0}")]
    BadVariable(String),
    #[error("more than {MAX_VARIABLES} environment variables")]
    TooManyVariables,
    #[error(
        "the command run at start is empty, longer than {MAX_RUN_AT_START} bytes or not one printable line"
    )]
    BadRunAtStart,
}

impl GuestConfig {
    /// Reads and checks the document as fw_cfg gives it.
    pub fn parse(raw: &[u8]) -> Result<Self, ConfigError> {
        if raw.len() > MAX_DOCUMENT {
            return Err(ConfigError::TooLong);
        }
        // The version first, so an old or new document says so rather
        // than which field it has that this one does not know.
        #[derive(Deserialize)]
        struct Versioned {
            version: u32,
        }
        let versioned: Versioned =
            serde_json::from_slice(raw).map_err(|error| ConfigError::Malformed(error.to_string()))?;
        if versioned.version != VERSION {
            return Err(ConfigError::Version(versioned.version));
        }
        let config: Self =
            serde_json::from_slice(raw).map_err(|error| ConfigError::Malformed(error.to_string()))?;
        config.check()?;
        Ok(config)
    }

    /// The document, after the same checks the guest makes.
    pub fn to_json(&self) -> Result<String, ConfigError> {
        if self.version != VERSION {
            return Err(ConfigError::Version(self.version));
        }
        self.check()?;
        let text = serde_json::to_string(self).map_err(|error| ConfigError::Malformed(error.to_string()))?;
        if text.len() > MAX_DOCUMENT { Err(ConfigError::TooLong) } else { Ok(text) }
    }

    fn check(&self) -> Result<(), ConfigError> {
        if !host_name(&self.name) {
            return Err(ConfigError::BadName);
        }
        if !time_zone(&self.time_zone) {
            return Err(ConfigError::BadTimeZone);
        }
        if !account(&self.account) {
            return Err(ConfigError::BadAccount);
        }
        if self.environment.len() > MAX_VARIABLES {
            return Err(ConfigError::TooManyVariables);
        }
        for (name, value) in &self.environment {
            if !variable_name(name) || !variable_value(value) {
                return Err(ConfigError::BadVariable(crate::log_name(name.as_bytes())));
            }
        }
        if self.run_at_start.as_deref().is_some_and(|command| !run_at_start(command)) {
            return Err(ConfigError::BadRunAtStart);
        }
        Ok(())
    }
}

/// A command run at start: 1 to [`MAX_RUN_AT_START`] bytes of one line,
/// no control character (so it is typed into no shell as two commands by
/// a line break, and shows as it is), not only spaces.
pub fn run_at_start(command: &str) -> bool {
    (1..=MAX_RUN_AT_START).contains(&command.len())
        && !command.trim().is_empty()
        && !command.chars().any(char::is_control)
}

/// A host name of one label: 1 to 63 lowercase letters, digits and `-`,
/// not at either end.
pub fn host_name(name: &str) -> bool {
    (1..=63).contains(&name.len())
        && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !name.starts_with('-')
        && !name.ends_with('-')
}

/// `UTC` or `Area/Location` as the time zone database names them: parts of
/// letters, digits, `_`, `+` and `-` between single slashes, so never a
/// path out of `/usr/share/zoneinfo`.
pub fn time_zone(zone: &str) -> bool {
    (1..=64).contains(&zone.len())
        && zone.split('/').all(|part| {
            !part.is_empty()
                && part.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'+' | b'-'))
                && part.as_bytes()[0] != b'-'
        })
}

/// A Debian account name: a lowercase letter or `_` first, then lowercase
/// letters, digits, `_` and `-`, 32 at most.
pub fn account(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes.next().is_some_and(|b| b.is_ascii_lowercase() || b == b'_')
        && name.len() <= 32
        && bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

/// A variable's name: a letter or `_` first, then letters, digits and `_`.
pub fn variable_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes.next().is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && name.len() <= 64
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// A variable's value: printable ASCII without space, quotes, backslash,
/// `$` or backtick, so `/etc/environment` needs no quoting and no shell
/// that reads it expands anything.
pub fn variable_value(value: &str) -> bool {
    value.len() <= MAX_VALUE
        && value.bytes().all(|b| b.is_ascii_graphic() && !matches!(b, b'"' | b'\'' | b'\\' | b'$' | b'`'))
}

/// The gateway's base URL for a provider's route, as the agents are given
/// it: `http://127.0.0.1:3129/anthropic`.
pub fn gateway_url(route: &str) -> String {
    format!("{}/{route}", crate::GUEST_GATEWAY)
}

/// What a sandbox's environment says so its agent talks to the gateway
/// (docs/architecture.md, 4.18): Claude Code its base URL, no traffic of
/// its own past it, and a placeholder of the kind of key the sandbox was
/// given (an API key goes as `x-api-key`, a subscription token as
/// `Authorization: Bearer`, so Claude Code must hold a placeholder of the
/// same kind); the OpenAI side its base URL and a placeholder key, which
/// Codex reads through its `model_providers` entry.
pub fn gateway_environment(anthropic_token: bool) -> BTreeMap<String, String> {
    let anthropic_key = if anthropic_token { "CLAUDE_CODE_OAUTH_TOKEN" } else { "ANTHROPIC_API_KEY" };
    [
        ("ANTHROPIC_BASE_URL", gateway_url("anthropic")),
        ("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1".to_owned()),
        (anthropic_key, PLACEHOLDER_KEY.to_owned()),
        ("OPENAI_BASE_URL", format!("{}/v1", gateway_url("openai"))),
        ("OPENAI_API_KEY", PLACEHOLDER_KEY.to_owned()),
    ]
    .into_iter()
    .map(|(name, value)| (name.to_owned(), value))
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fuzz::{ROUNDS, Rng};

    fn example() -> GuestConfig {
        GuestConfig {
            version: VERSION,
            name: "website".to_owned(),
            time_zone: "Europe/Berlin".to_owned(),
            account: "agent".to_owned(),
            agent: AgentKind::ClaudeCode,
            environment: gateway_environment(false),
            run_at_start: None,
        }
    }

    #[test]
    fn the_document_goes_both_ways() {
        let text = example().to_json().unwrap();
        assert_eq!(GuestConfig::parse(text.as_bytes()), Ok(example()));
        assert!(text.contains(r#""agent":"claude-code""#), "{text}");
        let minimal = br#"{"version":1,"name":"a","time_zone":"UTC","account":"agent","agent":"shell"}"#;
        let config = GuestConfig::parse(minimal).unwrap();
        assert!(config.environment.is_empty());
        assert_eq!(config.run_at_start, None);
        assert!(!text.contains("run_at_start"), "said only when there is one: {text}");
        let mut unattended = example();
        unattended.run_at_start = Some("claude -p 'review the open pull requests' > ~/review.txt".to_owned());
        let text = unattended.to_json().unwrap();
        assert_eq!(GuestConfig::parse(text.as_bytes()), Ok(unattended));
        for (kind, text) in [
            (AgentKind::ClaudeCode, "claude-code"),
            (AgentKind::Codex, "codex"),
            (AgentKind::Opencode, "opencode"),
            (AgentKind::Shell, "shell"),
        ] {
            assert_eq!(serde_json::to_string(&kind).unwrap(), format!("\"{text}\""));
        }
    }

    #[test]
    fn the_gateway_environment_follows_the_key_kind() {
        let api = gateway_environment(false);
        assert_eq!(api["ANTHROPIC_BASE_URL"], "http://127.0.0.1:3129/anthropic");
        assert_eq!(api["CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC"], "1");
        assert_eq!(api["ANTHROPIC_API_KEY"], PLACEHOLDER_KEY);
        assert!(!api.contains_key("CLAUDE_CODE_OAUTH_TOKEN"));
        assert_eq!(api["OPENAI_BASE_URL"], "http://127.0.0.1:3129/openai/v1");
        let token = gateway_environment(true);
        assert_eq!(token["CLAUDE_CODE_OAUTH_TOKEN"], PLACEHOLDER_KEY);
        assert!(!token.contains_key("ANTHROPIC_API_KEY"));
        for (name, value) in api.iter().chain(&token) {
            assert!(variable_name(name) && variable_value(value), "{name}={value}");
        }
    }

    #[test]
    fn other_versions_and_unknown_fields_are_refused() {
        let mut config = example();
        config.version = 2;
        let text = serde_json::to_string(&config).unwrap();
        assert_eq!(GuestConfig::parse(text.as_bytes()), Err(ConfigError::Version(2)));
        assert_eq!(config.to_json(), Err(ConfigError::Version(2)));
        let extra =
            br#"{"version":1,"name":"a","time_zone":"UTC","account":"agent","agent":"shell","key":"x"}"#;
        assert!(matches!(GuestConfig::parse(extra), Err(ConfigError::Malformed(_))));
        assert!(matches!(GuestConfig::parse(b"{"), Err(ConfigError::Malformed(_))));
        assert!(matches!(GuestConfig::parse(br#"{"version":1}"#), Err(ConfigError::Malformed(_))));
        let robot = br#"{"version":1,"name":"a","time_zone":"UTC","account":"agent","agent":"robot"}"#;
        assert!(matches!(GuestConfig::parse(robot), Err(ConfigError::Malformed(_))));
        assert_eq!(GuestConfig::parse(&vec![b' '; MAX_DOCUMENT + 1]), Err(ConfigError::TooLong));
    }

    #[test]
    fn values_are_checked() {
        let with = |change: &dyn Fn(&mut GuestConfig)| {
            let mut config = example();
            change(&mut config);
            config.to_json()
        };
        assert_eq!(with(&|c| c.name = "Website".to_owned()), Err(ConfigError::BadName));
        assert_eq!(with(&|c| c.name = "-a".to_owned()), Err(ConfigError::BadName));
        assert_eq!(with(&|c| c.name = "a-".to_owned()), Err(ConfigError::BadName));
        assert_eq!(with(&|c| c.name = "a.b".to_owned()), Err(ConfigError::BadName));
        assert_eq!(with(&|c| c.name = "a".repeat(64)), Err(ConfigError::BadName));
        assert_eq!(with(&|c| c.name = String::new()), Err(ConfigError::BadName));
        for zone in ["../etc/passwd", "/UTC", "Europe//Berlin", "Europe/", "Europe/Ber lin", "", "-x"] {
            assert_eq!(with(&|c| c.time_zone = zone.to_owned()), Err(ConfigError::BadTimeZone), "{zone}");
        }
        for zone in ["UTC", "Etc/GMT+1", "America/Argentina/Buenos_Aires", "Etc/GMT-14"] {
            assert!(time_zone(zone), "{zone}");
        }
        for name in ["Agent", "1agent", "", "a b", &"a".repeat(33)] {
            assert_eq!(with(&|c| c.account = name.to_owned()), Err(ConfigError::BadAccount), "{name}");
        }
        assert!(account("_apt") && account("agent-2"));
        for (name, value) in
            [("1X", "1"), ("A-B", "1"), ("", "1"), ("X", "a b"), ("X", "$HOME"), ("X", "\"q\"")]
        {
            let result = with(&|c| {
                c.environment.insert(name.to_owned(), value.to_owned());
            });
            assert!(matches!(result, Err(ConfigError::BadVariable(_))), "{name}={value}");
        }
        assert!(matches!(
            with(&|c| {
                c.environment.insert("X".to_owned(), "v".repeat(MAX_VALUE + 1));
            }),
            Err(ConfigError::BadVariable(_))
        ));
        assert!(matches!(
            with(&|c| {
                c.environment.insert("N".repeat(65), "1".to_owned());
            }),
            Err(ConfigError::BadVariable(_))
        ));
        let many = with(&|c| {
            c.environment = (0..=MAX_VARIABLES).map(|i| (format!("V{i}"), "1".to_owned())).collect();
        });
        assert_eq!(many, Err(ConfigError::TooManyVariables));
        for command in ["", "   ", "a\nb", "a\rb", "a\u{7f}", &"x".repeat(MAX_RUN_AT_START + 1)] {
            let result = with(&|c| c.run_at_start = Some(command.to_owned()));
            assert_eq!(result, Err(ConfigError::BadRunAtStart), "{command:?}");
        }
        assert!(run_at_start("npm run dev -- --port 3000 && echo \"done\" ünd $HOME"));
        assert!(run_at_start(&"x".repeat(MAX_RUN_AT_START)));
        // The same checks when the guest reads it.
        let bad = br#"{"version":1,"name":"A","time_zone":"UTC","account":"agent","agent":"shell"}"#;
        assert_eq!(GuestConfig::parse(bad), Err(ConfigError::BadName));
    }

    #[test]
    fn no_input_makes_the_reader_panic() {
        let valid = vec![example().to_json().unwrap().into_bytes()];
        let mut rng = Rng::new(0xf0c);
        for _ in 0..ROUNDS / 4 {
            let input = rng.input(&valid, 200);
            if let Ok(config) = GuestConfig::parse(&input) {
                assert_eq!(GuestConfig::parse(config.to_json().unwrap().as_bytes()), Ok(config));
            }
        }
    }
}
