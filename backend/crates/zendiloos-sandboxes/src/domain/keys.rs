//! The keys the gateway adds for the sandboxes (docs/architecture.md, 4.17
//! *Keys*): kept by zendiloosd, write-only (shown as set, replaced,
//! removed, never shown again), handed to the relay for the running
//! sandboxes that were given them, never to a guest.

use std::fmt;

use zendiloos_kernel::Timestamp;

use super::Invalid;

/// The longest name of a key.
pub const MAX_KEY_NAME: usize = 64;
/// The longest secret: the relay's limit.
pub const MAX_SECRET: usize = 4096;

/// A provider the gateway has a route for: each sandbox picks one key per
/// provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Provider {
    Anthropic,
    Openai,
}

impl Provider {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Anthropic => "anthropic",
            Self::Openai => "openai",
        }
    }
}

/// What a key is, which decides its provider and the header it goes in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyKind {
    /// Anthropic's API key, sent as `x-api-key`.
    AnthropicApiKey,
    /// A Claude subscription token (`claude setup-token`), sent as
    /// `Authorization: Bearer` with the beta `oauth-2025-04-20`.
    ClaudeToken,
    /// OpenAI's API key, sent as `Authorization: Bearer`.
    OpenaiApiKey,
}

impl KeyKind {
    pub const ALL: [Self; 3] = [Self::AnthropicApiKey, Self::ClaudeToken, Self::OpenaiApiKey];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::AnthropicApiKey => "anthropic_api_key",
            Self::ClaudeToken => "claude_token",
            Self::OpenaiApiKey => "openai_api_key",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == text)
    }

    pub fn provider(self) -> Provider {
        match self {
            Self::AnthropicApiKey | Self::ClaudeToken => Provider::Anthropic,
            Self::OpenaiApiKey => Provider::Openai,
        }
    }

    /// A subscription token rather than an API key.
    pub fn token(self) -> bool {
        self == Self::ClaudeToken
    }
}

/// A key's secret: visible ASCII only (so it never breaks a header), 1 to
/// [`MAX_SECRET`] bytes, whitespace around it dropped. Its `Debug` shows
/// nothing of it.
#[derive(Clone, PartialEq, Eq)]
pub struct KeySecret(String);

impl KeySecret {
    pub fn new(text: &str) -> Result<Self, Invalid> {
        let text = text.trim();
        if (1..=MAX_SECRET).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_graphic()) {
            Ok(Self(text.to_owned()))
        } else {
            Err(Invalid(format!("a key is 1 to {MAX_SECRET} visible characters, without spaces")))
        }
    }

    /// The secret itself, for the database and the relay alone.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for KeySecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("KeySecret(…)")
    }
}

/// A secret as an administrator gave it, not checked yet ([`KeySecret`]
/// checks it): its `Debug` shows nothing of it, so neither does that of
/// whatever holds it.
#[derive(Clone, PartialEq, Eq)]
pub struct GivenSecret(String);

impl GivenSecret {
    /// The text as given, to be checked.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl From<String> for GivenSecret {
    fn from(text: String) -> Self {
        Self(text)
    }
}

impl From<&str> for GivenSecret {
    fn from(text: &str) -> Self {
        Self(text.to_owned())
    }
}

impl fmt::Debug for GivenSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("GivenSecret(…)")
    }
}

/// A key as it is shown: never its secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Key {
    pub id: i64,
    pub name: String,
    pub kind: KeyKind,
    pub created_at: Timestamp,
    /// When its secret was last replaced (or it was added).
    pub replaced_at: Timestamp,
}

/// A key's name: 1 to [`MAX_KEY_NAME`] characters, none a control
/// character, spaces around it dropped.
pub fn check_key_name(name: &str) -> Result<String, Invalid> {
    let name = name.trim();
    let fits = (1..=MAX_KEY_NAME).contains(&name.chars().count()) && !name.chars().any(char::is_control);
    if fits {
        Ok(name.to_owned())
    } else {
        Err(Invalid(format!("a key's name is 1 to {MAX_KEY_NAME} characters")))
    }
}

/// The key a sandbox uses for each provider, by id; none: the guest's own
/// credentials pass unchanged (a login inside the sandbox).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SandboxKeys {
    pub anthropic: Option<i64>,
    pub openai: Option<i64>,
}

impl SandboxKeys {
    pub fn of(&self, provider: Provider) -> Option<i64> {
        match provider {
            Provider::Anthropic => self.anthropic,
            Provider::Openai => self.openai,
        }
    }

    /// Whether it uses the key `id`.
    pub fn uses(&self, id: i64) -> bool {
        self.anthropic == Some(id) || self.openai == Some(id)
    }

    /// Each provider and the key chosen for it.
    pub fn chosen(&self) -> impl Iterator<Item = (Provider, i64)> {
        [(Provider::Anthropic, self.anthropic), (Provider::Openai, self.openai)]
            .into_iter()
            .filter_map(|(provider, id)| id.map(|id| (provider, id)))
    }
}

/// A key the relay adds for a running sandbox: what it is, and its secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GatewayKey {
    pub kind: KeyKind,
    pub secret: KeySecret,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_name_their_provider() {
        for kind in KeyKind::ALL {
            assert_eq!(KeyKind::parse(kind.as_str()), Some(kind));
        }
        assert_eq!(KeyKind::parse("github_token"), None);
        assert_eq!(KeyKind::AnthropicApiKey.provider(), Provider::Anthropic);
        assert_eq!(KeyKind::ClaudeToken.provider(), Provider::Anthropic);
        assert_eq!(KeyKind::OpenaiApiKey.provider(), Provider::Openai);
        assert!(KeyKind::ClaudeToken.token() && !KeyKind::OpenaiApiKey.token());
        assert_eq!((Provider::Anthropic.as_str(), Provider::Openai.as_str()), ("anthropic", "openai"));
    }

    #[test]
    fn secrets_are_visible_ascii_and_never_shown() {
        let secret = KeySecret::new("  sk-ant-api03-SECRET\n").unwrap();
        assert_eq!(secret.expose(), "sk-ant-api03-SECRET");
        assert_eq!(format!("{secret:?}"), "KeySecret(…)");
        let key = GatewayKey { kind: KeyKind::AnthropicApiKey, secret };
        assert!(!format!("{key:?}").contains("SECRET"));
        for bad in ["", "   ", "sk-ant with space", "sk-ant-ä", "a\r\nX-Evil: 1"] {
            assert!(KeySecret::new(bad).is_err(), "{bad:?}");
        }
        assert!(KeySecret::new(&"k".repeat(MAX_SECRET)).is_ok());
        assert!(KeySecret::new(&"k".repeat(MAX_SECRET + 1)).is_err());
        // The error says nothing of what was given.
        let error = KeySecret::new("sk-SECRET with space").unwrap_err();
        assert!(!error.0.contains("SECRET"));
    }

    #[test]
    fn names_and_choices() {
        assert_eq!(check_key_name("  Team key ").unwrap(), "Team key");
        assert!(check_key_name("Schlüssel für Claude").is_ok());
        for bad in ["", "  ", "a\nb", &"n".repeat(MAX_KEY_NAME + 1)] {
            assert!(check_key_name(bad).is_err(), "{bad:?}");
        }
        let keys = SandboxKeys { anthropic: Some(3), openai: None };
        assert!(keys.uses(3) && !keys.uses(4));
        assert_eq!(keys.of(Provider::Anthropic), Some(3));
        assert_eq!(keys.chosen().collect::<Vec<_>>(), [(Provider::Anthropic, 3)]);
        assert_eq!(SandboxKeys::default().chosen().count(), 0);
    }
}
