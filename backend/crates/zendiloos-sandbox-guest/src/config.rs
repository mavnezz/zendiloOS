//! The guest's configuration ([`zendiloos_sandbox_proto::config`]): read
//! from fw_cfg as the guest starts and applied: the host name, the time
//! zone, the variables, and the agent's settings for the gateway: Codex's
//! and OpenCode's model providers, which they read from their settings
//! rather than the environment, and Claude Code's consent to the
//! placeholder key.
//!
//! The variables go to `/etc/environment`, which PAM's `pam_env` reads
//! (sshd, login, sudo), and to `/etc/profile.d/zendiloos-sandbox.sh`, which
//! every login shell reads: Debian's `runuser -l` (the terminal's windows)
//! has no `pam_env`, but its shell, and the shells tmux starts, are login
//! shells. The terminal also hands them to each window itself
//! ([`crate::terminal::Tmux`]), so they hold before any shell started.

use std::io::{self, Read};
use std::path::{Path, PathBuf};

use anyhow::Context;
use zendiloos_exec::{Limits, Program};
use zendiloos_sandbox_proto::config::{AgentKind, GuestConfig, MAX_DOCUMENT, PLACEHOLDER_KEY, gateway_url};

use crate::files;

/// Where QEMU's fw_cfg shows the configuration, once `qemu_fw_cfg` is
/// loaded; only root reads it.
pub const FW_CFG: &str = "/sys/firmware/qemu_fw_cfg/by_name/opt/org.zendiloos/config/raw";

/// Reads the configuration, loading `qemu_fw_cfg` first with `modprobe` if
/// one is given (built in or loaded already is as good).
pub async fn read(modprobe: Option<&Program>, path: &Path) -> anyhow::Result<GuestConfig> {
    if let Some(modprobe) = modprobe {
        let loaded = zendiloos_exec::run(modprobe, ["qemu_fw_cfg"], Limits::default()).await;
        if let Err(error) = loaded.and_then(|output| output.success(modprobe)) {
            tracing::debug!(%error, "qemu_fw_cfg not loaded");
        }
    }
    let mut raw = Vec::new();
    std::fs::File::open(path)
        .and_then(|file| file.take(MAX_DOCUMENT as u64 + 1).read_to_end(&mut raw))
        .with_context(|| format!("cannot read the configuration at {}", path.display()))?;
    Ok(GuestConfig::parse(&raw)?)
}

/// The tree the configuration is applied to: `/` in the guest, a folder in
/// the tests.
#[derive(Debug, Clone)]
pub struct Root(PathBuf);

impl Root {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self(path.into())
    }

    /// An absolute path of the guest, in this tree.
    fn at(&self, path: &str) -> PathBuf {
        self.0.join(path.trim_start_matches('/'))
    }
}

/// Applies `config` below `root`; `set_hostname` sets the running system's
/// name.
pub fn apply(
    config: &GuestConfig,
    root: &Root,
    set_hostname: &dyn Fn(&str) -> io::Result<()>,
) -> anyhow::Result<()> {
    files::replace(&root.at("/etc/hostname"), format!("{}\n", config.name).as_bytes(), 0o644)?;
    set_hostname(&config.name).context("cannot set the host name")?;
    let hosts = root.at("/etc/hosts");
    files::replace(&hosts, hosts_with(files::read(&hosts)?.as_deref(), &config.name).as_bytes(), 0o644)?;

    let zone = format!("/usr/share/zoneinfo/{}", config.time_zone);
    if root.at(&zone).is_file() {
        link(&root.at("/etc/localtime"), Path::new(&zone))?;
        files::replace(&root.at("/etc/timezone"), format!("{}\n", config.time_zone).as_bytes(), 0o644)?;
    } else {
        tracing::warn!(zone = config.time_zone, "a time zone the guest does not know; the last one stays");
    }

    let environment = root.at("/etc/environment");
    let merged = environment_with(files::read(&environment)?.as_deref(), &config.environment);
    files::replace(&environment, merged.as_bytes(), 0o644)?;
    let profile = root.at(PROFILE);
    if config.environment.is_empty() {
        match std::fs::remove_file(&profile) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error.into()),
            _ => {}
        }
    } else {
        if let Some(folder) = profile.parent() {
            std::fs::create_dir_all(folder)?;
        }
        files::replace(&profile, profile_script(&config.environment).as_bytes(), 0o644)?;
    }

    match config.agent {
        AgentKind::Codex => codex(root, &config.account)?,
        AgentKind::Opencode => opencode(root, &config.account)?,
        AgentKind::ClaudeCode => claude_code(root, &config.account)?,
        AgentKind::Shell => {}
    }
    Ok(())
}

/// Makes `path` a symbolic link to `target`.
fn link(path: &Path, target: &Path) -> io::Result<()> {
    let new = path.with_extension("zendiloos-new");
    let _ = std::fs::remove_file(&new);
    std::os::unix::fs::symlink(target, &new)?;
    std::fs::rename(&new, path)
}

/// `/etc/hosts` with the host name on 127.0.1.1, as Debian has it, so that
/// it resolves (sudo asks).
fn hosts_with(existing: Option<&str>, name: &str) -> String {
    let existing = existing.unwrap_or("127.0.0.1\tlocalhost\n::1\tlocalhost ip6-localhost ip6-loopback\n");
    let mut out: String = existing
        .lines()
        .filter(|line| line.split_whitespace().next() != Some("127.0.1.1"))
        .map(|line| format!("{line}\n"))
        .collect();
    out.push_str(&format!("127.0.1.1\t{name}\n"));
    out
}

const BEGIN: &str = "# zendiloOS: the sandbox's settings, written at every start";
const END: &str = "# zendiloOS: end";

/// `/etc/environment` with the sandbox's variables in a block of their
/// own, replacing the block before and any line setting one of them.
fn environment_with(
    existing: Option<&str>,
    variables: &std::collections::BTreeMap<String, String>,
) -> String {
    let mut out = String::new();
    let mut inside = false;
    for line in existing.unwrap_or("").lines() {
        match line {
            BEGIN => inside = true,
            END if inside => inside = false,
            _ if inside => {}
            _ => {
                let name = line.split('=').next().unwrap_or("").trim();
                if !variables.contains_key(name) {
                    out.push_str(line);
                    out.push('\n');
                }
            }
        }
    }
    if !variables.is_empty() {
        out.push_str(BEGIN);
        out.push('\n');
        for (name, value) in variables {
            out.push_str(&format!("{name}={value}\n"));
        }
        out.push_str(END);
        out.push('\n');
    }
    out
}

/// The login shells' part of the variables.
pub const PROFILE: &str = "/etc/profile.d/zendiloos-sandbox.sh";

/// The variables as a script for `sh`, each value in single quotes (a
/// quote in it closed, escaped and opened again), so whatever a value
/// holds is taken as it is.
fn profile_script(variables: &std::collections::BTreeMap<String, String>) -> String {
    let mut out = String::from(
        "# Written by zendiloOS's guest tools at every start: the sandbox's settings,\n\
         # for login shells (also /etc/environment, for what reads it through PAM).\n",
    );
    for (name, value) in variables {
        if zendiloos_sandbox_proto::config::variable_name(name) {
            out.push_str(&format!("export {name}='{}'\n", value.replace('\'', "'\\''")));
        }
    }
    out
}

/// Codex reads no base URL from the environment: its `~/.codex/config.toml`
/// names the gateway as its model provider. Written if it does not say so
/// yet; the agent's own settings there stay.
fn codex(root: &Root, account: &str) -> anyhow::Result<()> {
    in_home(root, account, ".codex/config.toml", "Codex", codex_config)
}

/// OpenCode reads its providers' addresses from its settings,
/// `~/.config/opencode/opencode.json`: Anthropic's and OpenAI's are the
/// gateway's routes (with `/v1`, as its clients want them), each with the
/// placeholder key. Written where a provider names no address yet; the
/// agent's own settings stay, and a file that is not JSON is left alone.
fn opencode(root: &Root, account: &str) -> anyhow::Result<()> {
    in_home(root, account, ".config/opencode/opencode.json", "OpenCode", opencode_config)
}

/// Claude Code asks once whether to use a key it finds in the environment
/// (`ANTHROPIC_API_KEY`, the placeholder): its answer is kept in
/// `~/.claude.json` by the key's last 20 characters, which the placeholder
/// is whole. Said yes to where it was not asked yet; the rest of the file
/// stays, and one that is not JSON is left alone.
fn claude_code(root: &Root, account: &str) -> anyhow::Result<()> {
    in_home(root, account, ".claude.json", "Claude Code", claude_config)
}

/// Writes the file `relative` below the account's home as `change` makes
/// it of what is there (nothing where it says `None`), as the account's,
/// 0600, with the folders it needs.
fn in_home(
    root: &Root,
    account: &str,
    relative: &str,
    agent: &str,
    change: fn(Option<&str>) -> Option<String>,
) -> anyhow::Result<()> {
    let passwd = files::read(&root.at("/etc/passwd"))?.unwrap_or_default();
    let Some((uid, gid, home)) = passwd_entry(&passwd, account) else {
        tracing::warn!(account, agent, "no such account: the agent is not pointed at the gateway");
        return Ok(());
    };
    let home = root.at(&home);
    if !home.is_dir() {
        tracing::warn!(home = %home.display(), agent, "no home folder: the agent is not pointed at the gateway");
        return Ok(());
    }
    let path = home.join(relative);
    let Some(config) = change(files::read(&path)?.as_deref()) else { return Ok(()) };
    let mut folder = home.clone();
    for name in Path::new(relative).parent().into_iter().flat_map(Path::components) {
        folder.push(name);
        if !folder.is_dir() {
            std::fs::create_dir(&folder)?;
            std::os::unix::fs::chown(&folder, Some(uid), Some(gid))?;
        }
    }
    files::replace(&path, config.as_bytes(), 0o600)?;
    std::os::unix::fs::chown(&path, Some(uid), Some(gid))?;
    Ok(())
}

/// OpenCode's settings with the gateway as Anthropic's and OpenAI's
/// address, `None` if both name one already or the file is no JSON object.
fn opencode_config(existing: Option<&str>) -> Option<String> {
    use serde_json::{Map, Value, json};
    let mut settings = match existing {
        None => json!({ "$schema": "https://opencode.ai/config.json" }),
        Some(text) => match serde_json::from_str::<Value>(text) {
            Ok(value @ Value::Object(_)) => value,
            _ => {
                tracing::warn!("OpenCode's settings are not JSON: left as they are");
                return None;
            }
        },
    };
    let mut changed = existing.is_none();
    let object = settings.as_object_mut()?;
    let providers = object.entry("provider").or_insert_with(|| Value::Object(Map::new())).as_object_mut()?;
    for (provider, route) in [("anthropic", "anthropic"), ("openai", "openai")] {
        let entry = providers.entry(provider).or_insert_with(|| Value::Object(Map::new())).as_object_mut()?;
        let options = entry.entry("options").or_insert_with(|| Value::Object(Map::new())).as_object_mut()?;
        if !options.contains_key("baseURL") {
            options.insert("baseURL".into(), Value::String(format!("{}/v1", gateway_url(route))));
            options.entry("apiKey").or_insert_with(|| Value::String(PLACEHOLDER_KEY.to_owned()));
            changed = true;
        }
    }
    let text = serde_json::to_string_pretty(&settings).ok()?;
    changed.then(|| format!("{text}\n"))
}

/// Claude Code's state with the placeholder key's use said yes to, `None`
/// if it was already, or the file is no JSON object.
fn claude_config(existing: Option<&str>) -> Option<String> {
    use serde_json::{Map, Value};
    let mut state = match existing {
        None => Value::Object(Map::new()),
        Some(text) => match serde_json::from_str::<Value>(text) {
            Ok(value @ Value::Object(_)) => value,
            _ => {
                tracing::warn!("Claude Code's state is not JSON: left as it is");
                return None;
            }
        },
    };
    let responses = state
        .as_object_mut()?
        .entry("customApiKeyResponses")
        .or_insert_with(|| Value::Object(Map::new()))
        .as_object_mut()?;
    let approved = responses.entry("approved").or_insert_with(|| Value::Array(Vec::new())).as_array_mut()?;
    if approved.iter().any(|key| key.as_str() == Some(PLACEHOLDER_KEY)) {
        return None;
    }
    approved.push(Value::String(PLACEHOLDER_KEY.to_owned()));
    serde_json::to_string_pretty(&state).ok().map(|text| format!("{text}\n"))
}

/// An account's UID, GID and home folder in `/etc/passwd`.
fn passwd_entry(passwd: &str, account: &str) -> Option<(u32, u32, String)> {
    passwd.lines().find_map(|line| {
        let fields: Vec<&str> = line.split(':').collect();
        match fields.as_slice() {
            [name, _, uid, gid, _, home, ..] if *name == account => {
                Some((uid.parse().ok()?, gid.parse().ok()?, (*home).to_owned()))
            }
            _ => None,
        }
    })
}

const PROVIDER: &str = "[model_providers.zendiloos]";

/// Codex's settings with the gateway as provider, `None` if they name it
/// already. The choice of provider is added only if the settings make none
/// (a top-level key must come before every table, so it goes first).
fn codex_config(existing: Option<&str>) -> Option<String> {
    let existing = existing.unwrap_or("");
    if existing.lines().any(|line| line.trim() == PROVIDER) {
        return None;
    }
    let chosen = existing
        .lines()
        .take_while(|line| !line.trim_start().starts_with('['))
        .any(|line| line.split('=').next().is_some_and(|key| key.trim() == "model_provider"));
    let mut out = String::new();
    if !chosen {
        out.push_str("# The zendiloOS gateway: the sandbox's key is added on the NAS.\nmodel_provider = \"zendiloos\"\n\n");
    }
    out.push_str(existing);
    if !out.ends_with('\n') {
        out.push('\n');
    }
    if !out.ends_with("\n\n") {
        out.push('\n');
    }
    out.push_str(&format!(
        "{PROVIDER}\nname = \"zendiloOS gateway\"\nbase_url = \"{}/v1\"\nenv_key = \"OPENAI_API_KEY\"\nwire_api = \"responses\"\n",
        gateway_url("openai")
    ));
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::BTreeMap;

    fn config(agent: AgentKind) -> GuestConfig {
        GuestConfig {
            version: 1,
            name: "website".to_owned(),
            time_zone: "Europe/Berlin".to_owned(),
            account: "agent".to_owned(),
            agent,
            environment: [("ANTHROPIC_BASE_URL", "http://127.0.0.1:3129/anthropic"), ("OPENAI_API_KEY", "x")]
                .into_iter()
                .map(|(name, value)| (name.to_owned(), value.to_owned()))
                .collect(),
            run_at_start: None,
        }
    }

    /// A guest's tree: passwd with `agent` as the test's own account, a
    /// home folder and a time zone.
    fn tree() -> (tempfile::TempDir, Root) {
        let dir = tempfile::tempdir().unwrap();
        let root = Root::new(dir.path());
        let (uid, gid) = (rustix::process::getuid().as_raw(), rustix::process::getgid().as_raw());
        std::fs::create_dir_all(root.at("/etc")).unwrap();
        std::fs::create_dir_all(root.at("/home/agent")).unwrap();
        std::fs::create_dir_all(root.at("/usr/share/zoneinfo/Europe")).unwrap();
        std::fs::write(root.at("/usr/share/zoneinfo/Europe/Berlin"), "TZif").unwrap();
        let passwd = format!("root:x:0:0:root:/root:/bin/bash\nagent:x:{uid}:{gid}::/home/agent:/bin/bash\n");
        std::fs::write(root.at("/etc/passwd"), passwd).unwrap();
        std::fs::write(root.at("/etc/environment"), "LANG=C.UTF-8\nOPENAI_API_KEY=old\n").unwrap();
        (dir, root)
    }

    #[test]
    fn the_configuration_is_applied() {
        let (_dir, root) = tree();
        let named = RefCell::new(String::new());
        let set = |name: &str| {
            *named.borrow_mut() = name.to_owned();
            Ok(())
        };
        apply(&config(AgentKind::Codex), &root, &set).unwrap();
        assert_eq!(named.borrow().as_str(), "website");
        assert_eq!(std::fs::read_to_string(root.at("/etc/hostname")).unwrap(), "website\n");
        assert!(std::fs::read_to_string(root.at("/etc/hosts")).unwrap().ends_with("127.0.1.1\twebsite\n"));
        assert_eq!(
            std::fs::read_link(root.at("/etc/localtime")).unwrap(),
            Path::new("/usr/share/zoneinfo/Europe/Berlin")
        );
        assert_eq!(std::fs::read_to_string(root.at("/etc/timezone")).unwrap(), "Europe/Berlin\n");
        let environment = std::fs::read_to_string(root.at("/etc/environment")).unwrap();
        assert_eq!(
            environment,
            format!(
                "LANG=C.UTF-8\n{BEGIN}\nANTHROPIC_BASE_URL=http://127.0.0.1:3129/anthropic\nOPENAI_API_KEY=x\n{END}\n"
            )
        );
        let profile = std::fs::read_to_string(root.at(PROFILE)).unwrap();
        assert!(
            profile.ends_with(
                "export ANTHROPIC_BASE_URL='http://127.0.0.1:3129/anthropic'\nexport OPENAI_API_KEY='x'\n"
            ),
            "{profile}"
        );
        let codex = std::fs::read_to_string(root.at("/home/agent/.codex/config.toml")).unwrap();
        assert!(codex.contains("base_url = \"http://127.0.0.1:3129/openai/v1\""), "{codex}");
        // Applied again at the next start: the same.
        apply(&config(AgentKind::Codex), &root, &set).unwrap();
        assert_eq!(std::fs::read_to_string(root.at("/etc/environment")).unwrap(), environment);
        assert_eq!(std::fs::read_to_string(root.at(PROFILE)).unwrap(), profile);
        // Without variables, no script.
        let mut bare = config(AgentKind::Shell);
        bare.environment.clear();
        apply(&bare, &root, &set).unwrap();
        assert!(!root.at(PROFILE).exists());
        apply(&bare, &root, &set).unwrap();
        assert_eq!(std::fs::read_to_string(root.at("/home/agent/.codex/config.toml")).unwrap(), codex);
    }

    #[test]
    fn an_unknown_time_zone_and_other_agents_change_less() {
        let (_dir, root) = tree();
        let mut config = config(AgentKind::Shell);
        config.time_zone = "Mars/Olympus".to_owned();
        apply(&config, &root, &|_| Ok(())).unwrap();
        assert!(!root.at("/etc/localtime").exists());
        assert!(!root.at("/home/agent/.codex").exists());
        assert!(!root.at("/home/agent/.claude.json").exists());
        assert!(!root.at("/home/agent/.config").exists());
        let failed = apply(&config, &root, &|_| Err(io::Error::from(io::ErrorKind::PermissionDenied)));
        assert!(failed.is_err());
    }

    #[test]
    fn codex_without_account_or_home_is_left_alone() {
        let (_dir, root) = tree();
        let mut other = config(AgentKind::Codex);
        other.account = "nobody".to_owned();
        apply(&other, &root, &|_| Ok(())).unwrap();
        std::fs::remove_dir(root.at("/home/agent")).unwrap();
        apply(&config(AgentKind::Codex), &root, &|_| Ok(())).unwrap();
        assert!(!root.at("/home/agent").exists());
    }

    /// Claude Code: the placeholder said yes to; OpenCode: the gateway as
    /// both providers' address, its folders made for the account.
    #[test]
    fn claude_code_and_opencode_are_pointed_at_the_gateway() {
        let (_dir, root) = tree();
        apply(&config(AgentKind::ClaudeCode), &root, &|_| Ok(())).unwrap();
        let state = std::fs::read_to_string(root.at("/home/agent/.claude.json")).unwrap();
        let state: serde_json::Value = serde_json::from_str(&state).unwrap();
        assert_eq!(state["customApiKeyResponses"]["approved"], serde_json::json!(["zendiloos-gateway"]));
        apply(&config(AgentKind::Opencode), &root, &|_| Ok(())).unwrap();
        let path = root.at("/home/agent/.config/opencode/opencode.json");
        let settings: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(
            settings["provider"]["anthropic"]["options"]["baseURL"],
            "http://127.0.0.1:3129/anthropic/v1"
        );
        assert_eq!(settings["provider"]["openai"]["options"]["baseURL"], "http://127.0.0.1:3129/openai/v1");
        assert_eq!(settings["provider"]["openai"]["options"]["apiKey"], "zendiloos-gateway");
        let me = rustix::process::getuid().as_raw();
        for made in ["/home/agent/.config", "/home/agent/.config/opencode"] {
            assert_eq!(std::os::unix::fs::MetadataExt::uid(&std::fs::metadata(root.at(made)).unwrap()), me);
        }
        let mode = std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(&path).unwrap().permissions());
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn the_agents_own_settings_stay() {
        // Claude Code's state: the rest kept, said yes to once.
        let own = r#"{"theme":"dark","customApiKeyResponses":{"approved":["abc"],"rejected":[]}}"#;
        let merged = claude_config(Some(own)).unwrap();
        let state: serde_json::Value = serde_json::from_str(&merged).unwrap();
        assert_eq!(state["theme"], "dark");
        assert_eq!(
            state["customApiKeyResponses"]["approved"],
            serde_json::json!(["abc", "zendiloos-gateway"])
        );
        assert_eq!(claude_config(Some(&merged)), None);
        assert_eq!(claude_config(Some("not json")), None);
        assert_eq!(claude_config(Some("[1]")), None);
        // OpenCode: an address the owner set stays, the other provider gets
        // the gateway; written once.
        let own = r#"{"model":"anthropic/claude-sonnet-4","provider":{"anthropic":{"options":{"baseURL":"https://example.com/v1"}}}}"#;
        let merged = opencode_config(Some(own)).unwrap();
        let settings: serde_json::Value = serde_json::from_str(&merged).unwrap();
        assert_eq!(settings["model"], "anthropic/claude-sonnet-4");
        assert_eq!(settings["provider"]["anthropic"]["options"]["baseURL"], "https://example.com/v1");
        assert!(settings["provider"]["anthropic"]["options"].get("apiKey").is_none());
        assert_eq!(settings["provider"]["openai"]["options"]["baseURL"], "http://127.0.0.1:3129/openai/v1");
        assert_eq!(opencode_config(Some(&merged)), None);
        assert_eq!(opencode_config(Some("{")), None);
        let fresh = opencode_config(None).unwrap();
        assert!(fresh.contains("\"$schema\": \"https://opencode.ai/config.json\""), "{fresh}");
    }

    #[test]
    fn hosts_name_the_sandbox_once() {
        assert_eq!(
            hosts_with(None, "a"),
            "127.0.0.1\tlocalhost\n::1\tlocalhost ip6-localhost ip6-loopback\n127.0.1.1\ta\n"
        );
        assert_eq!(
            hosts_with(Some("127.0.0.1 localhost\n127.0.1.1 old\n"), "b"),
            "127.0.0.1 localhost\n127.0.1.1\tb\n"
        );
    }

    /// What a login shell gets from the script is each value as it is.
    #[test]
    fn the_profile_script_quotes_every_value() {
        let variables: BTreeMap<String, String> = [
            ("PLAIN", "http://127.0.0.1:3129/anthropic"),
            ("ODD", "it's $HOME `id` \\ \"x\" ;exit"),
            ("EMPTY", ""),
            ("bad name", "dropped"),
        ]
        .into_iter()
        .map(|(name, value)| (name.to_owned(), value.to_owned()))
        .collect();
        let script = profile_script(&variables);
        assert!(!script.contains("dropped"), "{script}");
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("profile.sh");
        std::fs::write(&path, &script).unwrap();
        let shown = std::process::Command::new("sh")
            .arg("-c")
            .arg(format!(". '{}' && printf '%s|%s|%s' \"$PLAIN\" \"$ODD\" \"$EMPTY\"", path.display()))
            .env_clear()
            .output()
            .unwrap();
        assert!(shown.status.success(), "{shown:?}");
        assert_eq!(
            String::from_utf8(shown.stdout).unwrap(),
            "http://127.0.0.1:3129/anthropic|it's $HOME `id` \\ \"x\" ;exit|"
        );
    }

    #[test]
    fn the_environment_block_is_replaced() {
        let variables: BTreeMap<String, String> = [("A".to_owned(), "1".to_owned())].into();
        let first = environment_with(Some("PATH=/x\nA=0"), &variables);
        assert_eq!(first, format!("PATH=/x\n{BEGIN}\nA=1\n{END}\n"));
        let changed: BTreeMap<String, String> = [("B".to_owned(), "2".to_owned())].into();
        assert_eq!(environment_with(Some(&first), &changed), format!("PATH=/x\n{BEGIN}\nB=2\n{END}\n"));
        assert_eq!(environment_with(Some(&first), &BTreeMap::new()), "PATH=/x\n");
        assert_eq!(environment_with(None, &BTreeMap::new()), "");
    }

    #[test]
    fn codex_gets_the_gateway_as_provider() {
        let fresh = codex_config(None).unwrap();
        assert!(fresh.starts_with("# The zendiloOS gateway"), "{fresh}");
        assert!(fresh.contains("model_provider = \"zendiloos\"\n\n[model_providers.zendiloos]\n"), "{fresh}");
        assert!(fresh.contains("env_key = \"OPENAI_API_KEY\"\nwire_api = \"responses\"\n"));
        assert_eq!(codex_config(Some(&fresh)), None, "written once");
        // Settings of the agent's own: kept, the choice added before them.
        let own = "model = \"gpt-5\"\n[projects.\"/workspace\"]\ntrust_level = \"trusted\"";
        let merged = codex_config(Some(own)).unwrap();
        assert!(
            merged.contains("model_provider = \"zendiloos\"\n\nmodel = \"gpt-5\"\n[projects"),
            "{merged}"
        );
        assert!(merged.contains("trust_level = \"trusted\"\n\n[model_providers.zendiloos]"), "{merged}");
        // A provider chosen by the agent's owner stays chosen.
        let chosen = codex_config(Some("model_provider = \"openai\"\n")).unwrap();
        assert!(chosen.starts_with("model_provider = \"openai\"\n\n[model_providers.zendiloos]"), "{chosen}");
        // A key named so inside a table is no choice.
        let in_table = codex_config(Some("[profiles.x]\nmodel_provider = \"openai\"\n")).unwrap();
        assert!(in_table.starts_with("# The zendiloOS gateway"), "{in_table}");
    }

    #[test]
    fn passwd_entries() {
        let passwd = "root:x:0:0:root:/root:/bin/bash\nagent:x:1000:1000:,,,:/home/agent:/bin/bash\nbroken:x:a:1::/x:\n";
        assert_eq!(passwd_entry(passwd, "agent"), Some((1000, 1000, "/home/agent".to_owned())));
        assert_eq!(passwd_entry(passwd, "broken"), None);
        assert_eq!(passwd_entry(passwd, "none"), None);
        assert_eq!(passwd_entry("agent:x:1", "agent"), None);
    }

    #[tokio::test]
    async fn the_document_is_read_and_checked() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("raw");
        std::fs::write(&path, config(AgentKind::Shell).to_json().unwrap()).unwrap();
        let modprobe = Program::new("/bin/false").unwrap();
        assert_eq!(read(Some(&modprobe), &path).await.unwrap(), config(AgentKind::Shell));
        let modprobe = Program::new("/bin/true").unwrap();
        assert_eq!(read(Some(&modprobe), &path).await.unwrap().name, "website");
        std::fs::write(&path, vec![b' '; MAX_DOCUMENT + 10]).unwrap();
        assert!(read(None, &path).await.is_err());
        assert!(read(None, &dir.path().join("none")).await.is_err());
    }
}
