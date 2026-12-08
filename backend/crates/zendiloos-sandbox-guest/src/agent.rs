//! The sandbox's agent (docs/architecture.md, 4.18): Claude Code, Codex or
//! OpenCode, installed on the sandbox's first start from its publisher, as
//! the agent's account, onto the home disk (so *Reset system* keeps it),
//! through the relay like everything else the guest fetches; brought up to
//! date at every later start. What the installer writes goes to [`LOG`],
//! which the tmux session `install` shows; where the agent stands goes to
//! the host as the terminal's `Agent` frame, and the host's `Install`
//! frame runs the installer again (after a failure, or to repair one that
//! is there).
//!
//! The installer, its update and the agent's `--version` each run in a
//! transient unit of their own ([`INSTALL_UNIT`], [`VERSION_UNIT`]): its
//! cgroup holds whatever they start, sessions and daemons of their own
//! too, so `systemctl stop` ends all of it, and nothing of one attempt runs
//! beside the next. One that does nothing for [`STALL`] (no line written,
//! nothing read or written by its processes: waiting on a connection that
//! went away) is ended and tried again; a slow download is no stall.
//!
//! Then the command run at start, if the sandbox has one, in a tmux
//! session of its own (`run-at-start`), once a boot, after the installer
//! or update, whatever came of it (it need not be the agent).
//!
//! Nothing in the guest is a boundary: the account may change or remove
//! what is installed; the state said is what the guest tools found.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use tokio::sync::{mpsc, watch};
use zendiloos_exec::{Limits, Program, Surroundings};
use zendiloos_sandbox_proto::config::AgentKind;
use zendiloos_sandbox_proto::terminal::{AgentState, MAX_TEXT};

use crate::terminal::Tmux;

/// Where the installers' output goes: root's, readable by the account (the
/// session `install` shows it).
pub const LOG: &str = "/var/log/zendiloos-sandbox/agent.log";
/// The tmux session that runs the agent: "Start agent" opens it.
pub const AGENT_SESSION: &str = "agent";
/// The tmux session that shows the installer's output.
pub const INSTALL_SESSION: &str = "install";
/// The tmux session the command run at start runs in.
pub const RUN_AT_START_SESSION: &str = "run-at-start";
/// Where the guest tools note, once a boot, that the command run at start
/// was started (`/run` is empty after every boot).
pub const STARTED: &str = "/run/zendiloos-sandbox/run-at-start";
/// The transient unit the installer and the update run in.
pub const INSTALL_UNIT: &str = "zendiloos-sandbox-agent-install.service";
/// The transient unit the agent's `--version` runs in.
pub const VERSION_UNIT: &str = "zendiloos-sandbox-agent-version.service";
/// Where systemd keeps the cgroups of the system's services, the transient
/// ones among them.
const SLICE: &str = "/sys/fs/cgroup/system.slice";
/// How long an installer or update may take.
const INSTALL_WITHIN: Duration = Duration::from_secs(30 * 60);
/// How long `--version` may take.
const VERSION_WITHIN: Duration = Duration::from_secs(60);
/// How long the network may take to come up before the installer tries
/// anyway.
const NETWORK_WITHIN: Duration = Duration::from_secs(120);
/// How long an installer may do nothing (write no line, its processes read
/// and write nothing, none starts or ends) before it is taken for stuck
/// (waiting on a connection that went away), ended with what it started,
/// and tried again.
const STALL: Duration = Duration::from_secs(300);
/// How often an installer's processes are looked at, at most.
const LOOK_EVERY: Duration = Duration::from_secs(5);
/// How long a unit's processes have to end once it is stopped, before
/// systemd kills them.
const STOP_GRACE: Duration = Duration::from_secs(10);
/// How long a unit may take to be gone once stopped.
const STOP_WITHIN: Duration = Duration::from_secs(30);
/// How often an installer that got stuck is tried.
const ATTEMPTS: u32 = 3;

/// Why a run of an installer did not succeed.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Failure {
    /// It ended with an error, in its words.
    Said(String),
    /// It did nothing for the stall's time and was ended.
    Stalled,
}

/// An agent the guest tools install.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Agent {
    ClaudeCode,
    Codex,
    Opencode,
}

impl Agent {
    /// The sandbox's agent; none for a shell only.
    pub fn of(kind: AgentKind) -> Option<Self> {
        match kind {
            AgentKind::ClaudeCode => Some(Self::ClaudeCode),
            AgentKind::Codex => Some(Self::Codex),
            AgentKind::Opencode => Some(Self::Opencode),
            AgentKind::Shell => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::ClaudeCode => "Claude Code",
            Self::Codex => "Codex",
            Self::Opencode => "OpenCode",
        }
    }

    /// Its program, below the account's home, where its publisher's
    /// installer puts it: Claude Code's native installer and npm with the
    /// home as its prefix into `~/.local/bin`, OpenCode's into
    /// `~/.opencode/bin`.
    pub fn program(self) -> &'static str {
        match self {
            Self::ClaudeCode => ".local/bin/claude",
            Self::Codex => ".local/bin/codex",
            Self::Opencode => ".opencode/bin/opencode",
        }
    }

    /// Its publisher's installer, for the account's login shell.
    fn install(self) -> &'static str {
        match self {
            Self::ClaudeCode => "set -o pipefail; curl -fsSL https://claude.ai/install.sh | bash",
            Self::Codex => "npm install --global --prefix \"$HOME/.local\" @openai/codex@latest",
            Self::Opencode => "set -o pipefail; curl -fsSL https://opencode.ai/install | bash",
        }
    }

    /// What brings it up to date: its own updater (Claude Code updates
    /// itself in the background only without
    /// `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC`, which the gateway needs),
    /// npm again for Codex.
    fn update(self) -> String {
        match self {
            Self::ClaudeCode => format!("\"$HOME\"/{} update", self.program()),
            Self::Codex => self.install().to_owned(),
            Self::Opencode => format!("\"$HOME\"/{} upgrade", self.program()),
        }
    }
}

/// Where the agent stands, as the host is told it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    pub state: AgentState,
    /// Its version once installed, or why its installer failed.
    pub detail: String,
}

impl Status {
    fn new(state: AgentState, detail: &str) -> Self {
        let mut detail: String =
            detail.chars().filter(|c| !c.is_control()).collect::<String>().trim().to_owned();
        detail.truncate(detail.floor_char_boundary(MAX_TEXT));
        Self { state, detail }
    }
}

/// What a pass of the installer is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pass {
    /// The sandbox started: the installer where the agent is missing, else
    /// its update.
    Start,
    /// The host asked: the installer, also over an agent that is there (a
    /// repair).
    Asked,
}

/// What a unit's processes did, as far as it shows: which run, and the
/// bytes they read and wrote (also through sockets and pipes).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct Activity {
    processes: Vec<u32>,
    bytes: u64,
}

/// The installer of one sandbox's agent, and the command run at start.
pub struct Installer {
    agent: Option<Agent>,
    account: String,
    /// The account's home, as `/etc/passwd` says it.
    home: PathBuf,
    systemd_run: Program,
    systemctl: Program,
    /// Arguments before systemd-run's and systemctl's own: none but in
    /// tests, where `sh` with a script stands in for each.
    systemd_run_prefix: Vec<String>,
    systemctl_prefix: Vec<String>,
    /// The account's shell for the units' commands: bash, as a login.
    bash: PathBuf,
    tmux: Tmux,
    run_at_start: Option<String>,
    log: PathBuf,
    started: PathBuf,
    /// [`SLICE`]; elsewhere in tests.
    slice: PathBuf,
    /// [`STALL`], shorter in tests.
    stall: Duration,
}

impl Installer {
    pub fn new(
        agent: Option<Agent>,
        account: &str,
        home: PathBuf,
        tmux: Tmux,
        run_at_start: Option<String>,
    ) -> anyhow::Result<Self> {
        Ok(Self {
            agent,
            account: account.to_owned(),
            home,
            systemd_run: crate::program("systemd-run")?,
            systemctl: crate::program("systemctl")?,
            systemd_run_prefix: Vec::new(),
            systemctl_prefix: Vec::new(),
            bash: crate::program("bash")?.path().to_owned(),
            tmux,
            run_at_start,
            log: PathBuf::from(LOG),
            started: PathBuf::from(STARTED),
            slice: PathBuf::from(SLICE),
            stall: STALL,
        })
    }

    /// The agent's program, if the agent is one.
    pub fn program(&self) -> Option<PathBuf> {
        self.agent.map(|agent| self.home.join(agent.program()))
    }

    fn installed(&self) -> bool {
        self.program().is_some_and(|program| program.is_file())
    }

    /// Installs or updates the agent, starts the command run at start, then
    /// runs the installer again whenever the host asks (`again`), until the
    /// host's side is gone. What was asked while a pass ran is that pass.
    pub async fn run(self, status: watch::Sender<Option<Status>>, mut again: mpsc::Receiver<()>) {
        if self.agent.is_some() {
            self.wait_for_network().await;
            self.bring_up(&status, Pass::Start).await;
            while again.try_recv().is_ok() {}
        }
        self.start_run_at_start().await;
        while again.recv().await.is_some() {
            self.bring_up(&status, Pass::Asked).await;
            while again.try_recv().is_ok() {}
        }
    }

    /// systemd-run's arguments for `command` in the transient unit `unit`,
    /// as the account's login shell in its home, ended by systemd after
    /// `within` should nothing here end it first.
    fn in_unit(&self, unit: &str, command: &str, within: Duration) -> Vec<String> {
        let mut args = self.systemd_run_prefix.clone();
        args.extend([
            format!("--unit={unit}"),
            format!("--uid={}", self.account),
            "--pipe".to_owned(),
            "--wait".to_owned(),
            "--collect".to_owned(),
            "--quiet".to_owned(),
            // The home; `/` where it is missing.
            "--property=WorkingDirectory=-~".to_owned(),
            format!("--property=RuntimeMaxSec={}", (within + STOP_WITHIN).as_secs()),
            format!("--property=TimeoutStopSec={}", STOP_GRACE.as_secs()),
            "--".to_owned(),
            self.bash.to_string_lossy().into_owned(),
            "-l".to_owned(),
            "-c".to_owned(),
            command.to_owned(),
        ]);
        args
    }

    fn systemctl_args<'a>(&'a self, args: &[&'a str]) -> Vec<&'a str> {
        let mut all: Vec<&str> = self.systemctl_prefix.iter().map(String::as_str).collect();
        all.extend_from_slice(args);
        all
    }

    /// The processes in `unit`'s cgroup; none once it is gone.
    fn processes(&self, unit: &str) -> Vec<u32> {
        std::fs::read_to_string(self.slice.join(unit).join("cgroup.procs"))
            .map(|procs| procs.lines().filter_map(|pid| pid.trim().parse().ok()).collect())
            .unwrap_or_default()
    }

    /// What `unit`'s processes did so far.
    fn activity(&self, unit: &str) -> Activity {
        let mut processes = self.processes(unit);
        processes.sort_unstable();
        let bytes = processes.iter().map(|pid| io_bytes(*pid)).sum();
        Activity { processes, bytes }
    }

    /// Stops `unit` (one that is not there is stopped already), and says
    /// whether nothing of it runs any more: its cgroup empty or gone.
    async fn stop(&self, unit: &str) -> bool {
        let limits = Limits { timeout: STOP_WITHIN, max_stdout: 64 * 1024 };
        if let Err(error) =
            zendiloos_exec::run(&self.systemctl, self.systemctl_args(&["stop", unit]), limits).await
        {
            tracing::warn!(%error, unit, "agent: the unit could not be stopped");
        }
        let until = tokio::time::Instant::now() + STOP_WITHIN;
        loop {
            if self.processes(unit).is_empty() {
                return true;
            }
            if tokio::time::Instant::now() >= until {
                tracing::warn!(unit, "agent: the unit's processes stay after it was stopped");
                return false;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    /// The network unit says it is up (the relay is reached over vsock from
    /// then on), two minutes at most: the installer then tries anyway and
    /// says why it failed.
    async fn wait_for_network(&self) {
        let until = tokio::time::Instant::now() + NETWORK_WITHIN;
        while tokio::time::Instant::now() < until {
            let active = zendiloos_exec::run(
                &self.systemctl,
                self.systemctl_args(&["is-active", "--quiet", "zendiloos-sandbox-network.service"]),
                Limits::default(),
            )
            .await;
            if active.is_ok_and(|output| output.status.success()) {
                return;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }

    /// The installer where the agent is not there or the host asked for
    /// it, else its update; then where it stands.
    async fn bring_up(&self, status: &watch::Sender<Option<Status>>, pass: Pass) {
        let Some(agent) = self.agent else { return };
        let updating = pass == Pass::Start && self.installed();
        let (state, script, what) = if updating {
            (AgentState::Updating, agent.update(), "updating")
        } else {
            (AgentState::Installing, agent.install().to_owned(), "installing")
        };
        status.send_replace(Some(Status::new(state, "")));
        tracing::info!(agent = agent.name(), what, "agent: its installer runs");
        let title = format!("{what} {} from its publisher", agent.name());
        let mut attempt = 1;
        let ran = loop {
            match self.run_logged(&title, &script).await {
                Err(Failure::Stalled) if attempt < ATTEMPTS && !self.installed() => {
                    self.note(&format!(
                        "== zendiloOS: it did nothing for {} s and was ended; trying again ==",
                        self.stall.as_secs()
                    ));
                    tracing::warn!(
                        agent = agent.name(),
                        attempt,
                        "agent: its installer got stuck; tried again"
                    );
                    attempt += 1;
                }
                other => break other,
            }
        };
        let ran = ran.map_err(|failure| match failure {
            Failure::Said(why) => why,
            Failure::Stalled => {
                format!("its installer did nothing for {} s and was ended", self.stall.as_secs())
            }
        });
        let now = if self.installed() {
            match (self.version().await, ran) {
                (Ok(version), ran) => {
                    if let Err(error) = ran {
                        tracing::warn!(%error, agent = agent.name(), "agent: its {what} failed; the one there stays");
                    }
                    Status::new(AgentState::Installed, &version)
                }
                (Err(why), ran) => {
                    let why = ran.err().unwrap_or(why);
                    tracing::warn!(why, agent = agent.name(), "agent: its program does not work");
                    Status::new(AgentState::Failed, &why)
                }
            }
        } else {
            let why = match ran {
                Ok(()) => format!("the installer left no program at ~/{}", agent.program()),
                Err(error) => error,
            };
            tracing::warn!(why, agent = agent.name(), "agent: not installed");
            Status::new(AgentState::Failed, &why)
        };
        self.note(&format!("{}: {:?} {}", agent.name(), now.state, now.detail));
        status.send_replace(Some(now));
    }

    /// Runs `script` in the installer's unit, what it writes going to the
    /// log; when it fails, the error is the telling one of the last lines
    /// it wrote ([`telling`]). Nothing of an earlier run may run beside it,
    /// and nothing of it runs on once it ended, stalled or took too long.
    async fn run_logged(&self, title: &str, script: &str) -> Result<(), Failure> {
        if !self.stop(INSTALL_UNIT).await {
            return Err(Failure::Said("an earlier run of the installer could not be ended".to_owned()));
        }
        self.note(&format!("== zendiloOS: {title} =="));
        let mut log = self.open_log();
        let mut lasts: Vec<String> = Vec::new();
        let heard = std::sync::Mutex::new(tokio::time::Instant::now());
        let hear =
            || *heard.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = tokio::time::Instant::now();
        let mut line = |text: &str| {
            hear();
            if let Some(log) = log.as_mut() {
                let _ = writeln!(log, "{text}");
            }
            if !text.trim().is_empty() {
                if lasts.len() == LAST_LINES {
                    lasts.remove(0);
                }
                lasts.push(text.trim().to_owned());
            }
        };
        let limits = Limits { timeout: INSTALL_WITHIN, max_stdout: 0 };
        let surroundings = Surroundings::default();
        let look_every = (self.stall / 4).clamp(Duration::from_millis(50), LOOK_EVERY);
        let quiet = async {
            let mut seen = self.activity(INSTALL_UNIT);
            loop {
                tokio::time::sleep(look_every).await;
                let now = self.activity(INSTALL_UNIT);
                if now != seen {
                    seen = now;
                    hear();
                }
                let last = *heard.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                if tokio::time::Instant::now() >= last + self.stall {
                    return;
                }
            }
        };
        let args = self.in_unit(INSTALL_UNIT, script, INSTALL_WITHIN);
        let ran = tokio::select! {
            ran = zendiloos_exec::run_lines(&self.systemd_run, args, &surroundings, limits, &mut line) => Ok(ran),
            () = quiet => Err(Failure::Stalled),
        };
        drop(line);
        // systemd-run is gone; what it started is not, unless it ended.
        if !self.stop(INSTALL_UNIT).await {
            tracing::warn!("agent: the installer's processes could not all be ended");
        }
        match ran? {
            Ok(output) => match output.success(&self.systemd_run) {
                Ok(_) => Ok(()),
                Err(zendiloos_exec::ExecError::Failed { status, .. }) if !lasts.is_empty() => {
                    Err(Failure::Said(format!("{} ({status})", telling(&lasts))))
                }
                Err(error) => Err(Failure::Said(error.to_string())),
            },
            Err(zendiloos_exec::ExecError::Timeout { .. }) => Err(Failure::Said(format!(
                "its installer did not finish within {} minutes and was ended",
                INSTALL_WITHIN.as_secs() / 60
            ))),
            Err(error) => Err(Failure::Said(error.to_string())),
        }
    }

    /// The agent's version as it says it: the first line of `--version`;
    /// why not, where it says none.
    async fn version(&self) -> Result<String, String> {
        let Some(program) = self.program() else { return Err("no agent".to_owned()) };
        let shown = format!("~/{} --version", self.agent.map_or("", Agent::program));
        if !self.stop(VERSION_UNIT).await {
            return Err(format!("{shown} could not be run: an earlier one is still running"));
        }
        let command = format!("{} --version", quote(&program.to_string_lossy()));
        let limits = Limits { timeout: VERSION_WITHIN, max_stdout: 64 * 1024 };
        let ran = zendiloos_exec::run(
            &self.systemd_run,
            self.in_unit(VERSION_UNIT, &command, VERSION_WITHIN),
            limits,
        )
        .await;
        self.stop(VERSION_UNIT).await;
        let output = ran.map_err(|error| format!("{shown}: {error}"))?;
        let first = String::from_utf8_lossy(&output.stdout).lines().next().unwrap_or("").trim().to_owned();
        if !output.status.success() {
            let why = output.stderr.lines().rev().find(|line| !line.trim().is_empty()).unwrap_or("").trim();
            return Err(format!("{shown} failed ({}): {why}", output.status));
        }
        if first.is_empty() {
            return Err(format!("{shown} said no version"));
        }
        Ok(first)
    }

    /// The command run at start, in its tmux session, once a boot.
    async fn start_run_at_start(&self) {
        let Some(command) = &self.run_at_start else { return };
        if self.started.exists() {
            return;
        }
        if let Some(folder) = self.started.parent() {
            let _ = std::fs::create_dir_all(folder);
        }
        let _ = std::fs::write(&self.started, b"");
        self.note(&format!(
            "== zendiloOS: the command run at start, in the tmux session {RUN_AT_START_SESSION} =="
        ));
        match self.tmux.start_detached(RUN_AT_START_SESSION, command).await {
            Ok(()) => tracing::info!("agent: the command run at start was started"),
            Err(error) => {
                tracing::warn!(%error, "agent: the command run at start could not be started");
                self.note(&format!("it could not be started: {error}"));
            }
        }
    }

    /// The log, for appending: its folder made where it is missing.
    fn open_log(&self) -> Option<std::fs::File> {
        use std::os::unix::fs::OpenOptionsExt;
        if let Some(folder) = self.log.parent() {
            let _ = std::fs::create_dir_all(folder);
        }
        let opened = std::fs::OpenOptions::new().create(true).append(true).mode(0o644).open(&self.log);
        match opened {
            Ok(file) => Some(file),
            Err(error) => {
                tracing::warn!(%error, log = %self.log.display(), "agent: the installer's log cannot be written");
                None
            }
        }
    }

    /// A line of the guest tools' own in the log.
    fn note(&self, text: &str) {
        if let Some(mut log) = self.open_log() {
            let _ = writeln!(log, "{text}");
        }
    }
}

/// The bytes a process read and wrote so far, through files, pipes and
/// sockets alike (`rchar` and `wchar`); none where it cannot be read.
fn io_bytes(pid: u32) -> u64 {
    std::fs::read_to_string(format!("/proc/{pid}/io"))
        .map(|io| {
            io.lines()
                .filter_map(|line| line.split_once(':'))
                .filter(|(name, _)| matches!(*name, "rchar" | "wchar"))
                .filter_map(|(_, value)| value.trim().parse::<u64>().ok())
                .fold(0u64, u64::saturating_add)
        })
        .unwrap_or(0)
}

/// The last lines of an installer kept to tell why it failed.
const LAST_LINES: usize = 6;

/// Why an installer failed, of its last lines: the last that names an
/// error (installers end with advice, such as Claude Code's "Try running
/// with --force", after the line that says what went wrong), else the last.
fn telling(lines: &[String]) -> &str {
    const SAYING: [&str; 10] = [
        "error",
        "enospc",
        "no space",
        "denied",
        "not found",
        "could not",
        "couldn't",
        "failed",
        "unable",
        "timed out",
    ];
    lines
        .iter()
        .rev()
        .find(|line| {
            let lower = line.to_lowercase();
            SAYING.iter().any(|word| lower.contains(word))
        })
        .or(lines.last())
        .map_or("", String::as_str)
}

/// `text` in single quotes for a shell: a quote in it closed, escaped and
/// opened again.
pub fn quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

/// The account's home folder, as `passwd` says it.
pub fn home_of(passwd: &str, account: &str) -> Option<PathBuf> {
    passwd.lines().find_map(|line| {
        let fields: Vec<&str> = line.split(':').collect();
        match fields.as_slice() {
            [name, _, _, _, _, home, ..] if *name == account && home.starts_with('/') => {
                Some(Path::new(home).to_path_buf())
            }
            _ => None,
        }
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    #[test]
    fn each_agent_comes_from_its_publisher_into_the_home() {
        assert_eq!(Agent::of(AgentKind::Shell), None);
        assert_eq!(Agent::of(AgentKind::ClaudeCode), Some(Agent::ClaudeCode));
        assert_eq!(Agent::of(AgentKind::Codex), Some(Agent::Codex));
        assert_eq!(Agent::of(AgentKind::Opencode), Some(Agent::Opencode));
        assert!(Agent::ClaudeCode.install().contains("https://claude.ai/install.sh | bash"));
        assert!(Agent::ClaudeCode.install().starts_with("set -o pipefail;"));
        assert_eq!(Agent::ClaudeCode.update(), "\"$HOME\"/.local/bin/claude update");
        assert!(Agent::Codex.install().contains("--prefix \"$HOME/.local\" @openai/codex@latest"));
        assert_eq!(Agent::Codex.update(), Agent::Codex.install());
        assert!(Agent::Opencode.install().contains("https://opencode.ai/install | bash"));
        assert_eq!(Agent::Opencode.update(), "\"$HOME\"/.opencode/bin/opencode upgrade");
        for agent in [Agent::ClaudeCode, Agent::Codex, Agent::Opencode] {
            assert!(!agent.program().starts_with('/'), "below the home: {}", agent.program());
            assert!(!agent.name().is_empty());
        }
    }

    #[test]
    fn an_installers_telling_line_is_why_it_failed() {
        let lines = |all: &[&str]| all.iter().map(|line| (*line).to_owned()).collect::<Vec<_>>();
        // Claude Code's native installer out of space on the home disk.
        let full = lines(&[
            "Installing Claude Code native build latest",
            "_ Couldn't install Claude Code",
            "ENOSPC: no space left on device, copyfile '/home/agent/.cache/claude/staging/x'",
            "Try running with --force to override checks",
        ]);
        assert!(telling(&full).starts_with("ENOSPC: no space left on device"), "{}", telling(&full));
        assert_eq!(telling(&lines(&["one", "two"])), "two");
        assert_eq!(telling(&[]), "");
    }

    #[test]
    fn homes_and_quotes() {
        let passwd = "root:x:0:0:root:/root:/bin/bash\nagent:x:1000:1000:,,,:/home/agent:/bin/bash\nodd:x:1:1::relative:\n";
        assert_eq!(home_of(passwd, "agent"), Some(PathBuf::from("/home/agent")));
        assert_eq!(home_of(passwd, "odd"), None);
        assert_eq!(home_of(passwd, "none"), None);
        assert_eq!(quote("plain"), "'plain'");
        assert_eq!(quote("it's"), "'it'\\''s'");
        let status = Status::new(AgentState::Failed, &format!("  a\x1b[31m\n{}", "x".repeat(400)));
        assert!(status.detail.starts_with("a[31m") && status.detail.len() <= MAX_TEXT, "{}", status.detail);
    }

    /// systemd-run's stand-in: `sh` with this script runs the behaviour of
    /// the test's case with the unit's command, in a session of its own as
    /// systemd would (so ending systemd-run ends nothing of it), noting its
    /// pid in the unit's "cgroup" and its arguments beside.
    const RUN: &str = r#"dir='DIR'
unit=
for a in "$@"; do case "$a" in --unit=*) unit="${a#--unit=}";; esac; done
eval "command=\"\${$#}\""
printf '%s\n' "$@" > "$dir/args-$unit"
mkdir -p "$dir/slice/$unit"
setsid sh "$dir/behaviour.sh" "$command" &
pid=$!
echo "$pid" > "$dir/slice/$unit/cgroup.procs"
wait "$pid"
status=$?
: > "$dir/slice/$unit/cgroup.procs"
exit "$status"
"#;

    /// systemctl's stand-in: `stop` kills the unit's session as systemd
    /// kills its cgroup (and notes it); the network is up.
    const CTL: &str = r#"dir='DIR'
case "$1" in
stop)
  echo "$2" >> "$dir/stopped"
  procs="$dir/slice/$2/cgroup.procs"
  if [ -s "$procs" ]; then kill -9 "-$(cat "$procs")" 2>/dev/null; : > "$procs"; fi
  ;;
is-active) exit 0 ;;
esac
"#;

    /// An installer whose systemd-run and systemctl are `sh` with the
    /// scripts above, and whose units' command does what `behaviour` (a
    /// script for `sh`, given the command as `$1`) says. The scripts are run
    /// by `sh`, never executed themselves, so writing one and running it at
    /// once never meets a busy text file.
    fn installer(dir: &Path, agent: Option<Agent>, behaviour: &str, run_at_start: Option<&str>) -> Installer {
        let home = dir.join("home");
        std::fs::create_dir_all(&home).unwrap();
        let at = dir.display().to_string();
        std::fs::write(dir.join("behaviour.sh"), behaviour).unwrap();
        std::fs::write(dir.join("run.sh"), RUN.replace("DIR", &at)).unwrap();
        std::fs::write(dir.join("ctl.sh"), CTL.replace("DIR", &at)).unwrap();
        let tmux_script = dir.join("tmux-runuser.sh");
        std::fs::write(&tmux_script, format!("printf '%s\\n' \"$@\" > '{at}/tmux-args'\n")).unwrap();
        let mut tmux = Tmux::new("agent", &BTreeMap::new()).unwrap();
        tmux.stand_in(Program::new("/bin/sh").unwrap(), vec![tmux_script.display().to_string()]);
        Installer {
            agent,
            account: "agent".into(),
            home,
            systemd_run: Program::new("/bin/sh").unwrap(),
            systemctl: Program::new("/bin/sh").unwrap(),
            systemd_run_prefix: vec![dir.join("run.sh").display().to_string()],
            systemctl_prefix: vec![dir.join("ctl.sh").display().to_string()],
            bash: PathBuf::from("/bin/bash"),
            tmux,
            run_at_start: run_at_start.map(str::to_owned),
            log: dir.join("log/agent.log"),
            started: dir.join("run/run-at-start"),
            slice: dir.join("slice"),
            stall: STALL,
        }
    }

    /// What the installer says until its host is gone (asked for nothing),
    /// and its log.
    async fn states(installer: Installer) -> (Vec<Option<Status>>, String) {
        let log = installer.log.clone();
        let (status, mut seen) = watch::channel(None);
        let (again, asked) = mpsc::channel(4);
        drop(again);
        let running = tokio::spawn(installer.run(status, asked));
        let mut states = Vec::new();
        while seen.changed().await.is_ok() {
            states.push(seen.borrow_and_update().clone());
        }
        running.await.unwrap();
        (states, std::fs::read_to_string(log).unwrap_or_default())
    }

    fn state(wanted: AgentState) -> impl FnMut(&Option<Status>) -> bool {
        move |status: &Option<Status>| status.as_ref().is_some_and(|status| status.state == wanted)
    }

    /// Whether the process `pid` is gone (or a zombie: ended, not yet
    /// reaped), waiting a moment for it.
    async fn gone(pid: &str) -> bool {
        for _ in 0..50 {
            match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
                Err(_) => return true,
                Ok(stat) if stat.rsplit_once(") ").is_some_and(|(_, rest)| rest.starts_with('Z')) => {
                    return true;
                }
                Ok(_) => tokio::time::sleep(Duration::from_millis(50)).await,
            }
        }
        false
    }

    #[tokio::test]
    async fn a_missing_agent_is_installed_in_a_unit_of_its_own_and_says_its_version() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        // The installer makes the program; asked for its version, it says it.
        let behaviour = format!(
            "case \"$1\" in\n *install.sh*) echo 'Installing Claude Code native build'; mkdir -p '{home}/.local/bin'; : > '{home}/.local/bin/claude';;\n *--version) echo '2.1.400 (Claude Code)';;\n *) echo \"unexpected: $1\"; exit 3;;\nesac\n",
            home = home.display()
        );
        let installer = installer(dir.path(), Some(Agent::ClaudeCode), &behaviour, None);
        let (states, log) = states(installer).await;
        let last = states.last().cloned().flatten().unwrap();
        assert_eq!(last, Status { state: AgentState::Installed, detail: "2.1.400 (Claude Code)".into() });
        assert!(log.contains("== zendiloOS: installing Claude Code from its publisher =="), "{log}");
        assert!(log.contains("Installing Claude Code native build"), "{log}");
        // As the account's login shell, in a transient unit systemd ends
        // with all it started.
        let args = std::fs::read_to_string(dir.path().join(format!("args-{INSTALL_UNIT}"))).unwrap();
        let args: Vec<&str> = args.lines().collect();
        assert_eq!(
            &args[..6],
            [
                "--unit=zendiloos-sandbox-agent-install.service",
                "--uid=agent",
                "--pipe",
                "--wait",
                "--collect",
                "--quiet"
            ]
        );
        assert!(args.contains(&"--property=WorkingDirectory=-~"), "{args:?}");
        assert!(args.contains(&"--property=RuntimeMaxSec=1830"), "{args:?}");
        assert_eq!(&args[args.len() - 5..], ["--", "/bin/bash", "-l", "-c", Agent::ClaudeCode.install()]);
        let version = std::fs::read_to_string(dir.path().join(format!("args-{VERSION_UNIT}"))).unwrap();
        let wanted = format!("'{}/.local/bin/claude' --version\n", home.display());
        assert!(version.ends_with(&wanted), "{version}");
        // Nothing of either was left running: each unit was stopped before
        // and after its run.
        let stopped = std::fs::read_to_string(dir.path().join("stopped")).unwrap();
        assert_eq!(stopped.matches(INSTALL_UNIT).count(), 2, "{stopped}");
        assert_eq!(stopped.matches(VERSION_UNIT).count(), 2, "{stopped}");
    }

    #[tokio::test]
    async fn a_failed_installer_says_why_and_is_tried_again_when_asked() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let tries = dir.path().join("tries");
        // The first try fails, the second makes the program.
        let behaviour = format!(
            "case \"$1\" in\n *--version) echo 'codex-cli 0.200.0';;\n *) echo x >> '{tries}'; if [ $(wc -l < '{tries}') -eq 1 ]; then echo 'npm error network ETIMEDOUT'; exit 1; fi; mkdir -p '{home}/.local/bin'; : > '{home}/.local/bin/codex';;\nesac\n",
            tries = tries.display(),
            home = home.display()
        );
        let installer = installer(dir.path(), Some(Agent::Codex), &behaviour, None);
        let log = installer.log.clone();
        let (status, mut seen) = watch::channel(None);
        let (again, asked) = mpsc::channel(4);
        let running = tokio::spawn(installer.run(status, asked));
        let failed = seen.wait_for(state(AgentState::Failed)).await.unwrap().clone().unwrap();
        assert!(failed.detail.starts_with("npm error network ETIMEDOUT (exit status: 1)"), "{failed:?}");
        // The host asks for it again.
        again.send(()).await.unwrap();
        let installed = seen.wait_for(state(AgentState::Installed)).await.unwrap().clone().unwrap();
        assert_eq!(installed.detail, "codex-cli 0.200.0");
        drop(again);
        running.await.unwrap();
        let log = std::fs::read_to_string(log).unwrap();
        assert_eq!(log.matches("== zendiloOS: installing Codex").count(), 2, "{log}");
    }

    /// At a start an agent that is there is brought up to date (a failed
    /// update keeps it); asked for by the host, its installer runs over it
    /// (a repair).
    #[tokio::test]
    async fn an_installed_agent_is_updated_at_start_and_installed_again_when_asked() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        std::fs::create_dir_all(home.join(".opencode/bin")).unwrap();
        std::fs::write(home.join(".opencode/bin/opencode"), "").unwrap();
        let behaviour = "case \"$1\" in\n *--version) echo '0.15.2';;\n *upgrade) echo 'upgrade failed'; exit 2;;\n *opencode.ai/install*) echo 'installed over';;\nesac\n";
        let installer = installer(dir.path(), Some(Agent::Opencode), behaviour, None);
        let log = installer.log.clone();
        let (status, mut seen) = watch::channel(None);
        let (again, asked) = mpsc::channel(4);
        let running = tokio::spawn(installer.run(status, asked));
        let installed = seen.wait_for(state(AgentState::Installed)).await.unwrap().clone().unwrap();
        assert_eq!(installed.detail, "0.15.2");
        assert!(
            std::fs::read_to_string(&log)
                .unwrap()
                .contains("== zendiloOS: updating OpenCode from its publisher ==")
        );
        again.send(()).await.unwrap();
        seen.wait_for(state(AgentState::Installing)).await.unwrap();
        seen.wait_for(state(AgentState::Installed)).await.unwrap();
        drop(again);
        running.await.unwrap();
        let log = std::fs::read_to_string(&log).unwrap();
        assert!(
            log.contains("== zendiloOS: installing OpenCode from its publisher ==\ninstalled over"),
            "{log}"
        );
    }

    /// An installer that does nothing for the stall's time is ended (in the
    /// session it started, its child too) and tried again; one stuck every
    /// time fails, saying so.
    #[tokio::test]
    async fn a_stuck_installer_is_ended_with_what_it_started_and_tried_again() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let tries = dir.path().join("tries");
        let stuck = dir.path().join("stuck");
        // The first try writes a line, then waits for good on a child; the
        // second makes the program.
        let behaviour = format!(
            "case \"$1\" in\n *--version) echo '2.1.400 (Claude Code)';;\n *) echo x >> '{tries}'; if [ $(wc -l < '{tries}') -eq 1 ]; then echo 'Checking installation'; sleep 30 & echo $! > '{stuck}'; wait; fi; mkdir -p '{home}/.local/bin'; : > '{home}/.local/bin/claude';;\nesac\n",
            tries = tries.display(),
            stuck = stuck.display(),
            home = home.display()
        );
        let mut stuck_once = installer(dir.path(), Some(Agent::ClaudeCode), &behaviour, None);
        stuck_once.stall = Duration::from_millis(400);
        let started = std::time::Instant::now();
        let (said, log) = states(stuck_once).await;
        assert!(started.elapsed() < Duration::from_secs(20), "the stuck try was ended");
        let last = said.last().cloned().flatten().unwrap();
        assert_eq!(last.state, AgentState::Installed);
        assert!(log.contains("it did nothing for 0 s and was ended; trying again"), "{log}");
        assert_eq!(std::fs::read_to_string(&tries).unwrap().lines().count(), 2);
        let child = std::fs::read_to_string(&stuck).unwrap();
        assert!(gone(child.trim()).await, "the stuck try's child {child} runs on");
        // Stuck every time: failed after its attempts.
        let dir = tempfile::tempdir().unwrap();
        let mut stuck = installer(dir.path(), Some(Agent::Codex), "echo waiting; sleep 30\n", None);
        stuck.stall = Duration::from_millis(300);
        let (said, log) = states(stuck).await;
        let last = said.last().cloned().flatten().unwrap();
        assert_eq!(last.state, AgentState::Failed);
        assert!(last.detail.starts_with("its installer did nothing for"), "{}", last.detail);
        assert_eq!(log.matches("== zendiloOS: installing Codex").count(), ATTEMPTS as usize, "{log}");
    }

    /// An installer that writes no line for longer than the stall's time but
    /// reads and writes all along (a large download on a slow link) is no
    /// stall.
    #[tokio::test]
    async fn a_quiet_installer_that_reads_and_writes_is_not_stuck() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let data = dir.path().join("data");
        std::fs::write(&data, "a line of the download\n").unwrap();
        let behaviour = format!(
            "case \"$1\" in\n *--version) echo '2.1.400 (Claude Code)';;\n *) i=0; while [ $i -lt 40 ]; do read -r x < '{data}'; sleep 0.05; i=$((i + 1)); done; mkdir -p '{home}/.local/bin'; : > '{home}/.local/bin/claude';;\nesac\n",
            data = data.display(),
            home = home.display()
        );
        let mut quiet = installer(dir.path(), Some(Agent::ClaudeCode), &behaviour, None);
        quiet.stall = Duration::from_millis(400);
        let (said, log) = states(quiet).await;
        let last = said.last().cloned().flatten().unwrap();
        assert_eq!(last.state, AgentState::Installed, "{log}");
        assert_eq!(log.matches("== zendiloOS: installing Claude Code").count(), 1, "{log}");
    }

    /// A program that does not say its version is no installed agent; the
    /// installer asked for again repairs it.
    #[tokio::test]
    async fn an_agent_whose_version_fails_failed_and_is_repaired_when_asked() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let fixed = dir.path().join("fixed");
        let behaviour = format!(
            "case \"$1\" in\n *--version) if [ -e '{fixed}' ]; then echo '2.1.401 (Claude Code)'; else echo 'Illegal instruction' >&2; exit 132; fi;;\n *) if [ -e '{home}/.local/bin/claude' ]; then : > '{fixed}'; fi; mkdir -p '{home}/.local/bin'; : > '{home}/.local/bin/claude';;\nesac\n",
            fixed = fixed.display(),
            home = home.display()
        );
        let installer = installer(dir.path(), Some(Agent::ClaudeCode), &behaviour, None);
        let (status, mut seen) = watch::channel(None);
        let (again, asked) = mpsc::channel(4);
        let running = tokio::spawn(installer.run(status, asked));
        let failed = seen.wait_for(state(AgentState::Failed)).await.unwrap().clone().unwrap();
        assert!(failed.detail.starts_with("~/.local/bin/claude --version failed"), "{failed:?}");
        assert!(failed.detail.ends_with("Illegal instruction"), "{failed:?}");
        again.send(()).await.unwrap();
        let installed = seen.wait_for(state(AgentState::Installed)).await.unwrap().clone().unwrap();
        assert_eq!(installed.detail, "2.1.401 (Claude Code)");
        drop(again);
        running.await.unwrap();
    }

    /// Asked for while it runs, the installer is that run: no second pass
    /// follows; asked for afterwards, it runs again.
    #[tokio::test]
    async fn an_install_asked_for_while_one_runs_is_that_one() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let behaviour = format!(
            "case \"$1\" in\n *--version) echo 'codex-cli 0.200.0';;\n *) echo 'adding packages'; sleep 0.5; mkdir -p '{home}/.local/bin'; : > '{home}/.local/bin/codex';;\nesac\n",
            home = home.display()
        );
        let installer = installer(dir.path(), Some(Agent::Codex), &behaviour, None);
        let log = installer.log.clone();
        let (status, mut seen) = watch::channel(None);
        let (again, asked) = mpsc::channel(4);
        let running = tokio::spawn(installer.run(status, asked));
        seen.wait_for(state(AgentState::Installing)).await.unwrap();
        again.send(()).await.unwrap();
        again.send(()).await.unwrap();
        seen.wait_for(state(AgentState::Installed)).await.unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(
            std::fs::read_to_string(&log).unwrap().matches("== zendiloOS: installing Codex").count(),
            1
        );
        again.send(()).await.unwrap();
        seen.wait_for(state(AgentState::Installing)).await.unwrap();
        seen.wait_for(state(AgentState::Installed)).await.unwrap();
        drop(again);
        running.await.unwrap();
        assert_eq!(
            std::fs::read_to_string(&log).unwrap().matches("== zendiloOS: installing Codex").count(),
            2
        );
    }

    #[tokio::test]
    async fn an_installer_that_leaves_no_program_failed() {
        let dir = tempfile::tempdir().unwrap();
        let installer = installer(dir.path(), Some(Agent::ClaudeCode), "echo done\n", None);
        let (states, _) = states(installer).await;
        let last = states.last().cloned().flatten().unwrap();
        assert_eq!(last.state, AgentState::Failed);
        assert_eq!(last.detail, "the installer left no program at ~/.local/bin/claude");
    }

    /// The command run at start runs once the installer is done, whatever
    /// came of it: it need not be the agent.
    #[tokio::test]
    async fn the_command_run_at_start_runs_after_a_failed_installer_too() {
        let dir = tempfile::tempdir().unwrap();
        let installer = installer(
            dir.path(),
            Some(Agent::ClaudeCode),
            "echo 'curl: (6) no host'; exit 6\n",
            Some("make serve"),
        );
        let (said, _) = states(installer).await;
        assert_eq!(said.last().cloned().flatten().unwrap().state, AgentState::Failed);
        let args = std::fs::read_to_string(dir.path().join("tmux-args")).unwrap();
        assert!(args.ends_with("tmux new-session -d -s run-at-start 'make serve'\n"), "{args}");
    }

    #[tokio::test]
    async fn a_shell_only_has_no_agent_but_its_command_run_at_start_once_a_boot() {
        let dir = tempfile::tempdir().unwrap();
        let installer = installer(dir.path(), None, "exit 9\n", Some("npm run dev -- --port 3000"));
        let (said, log) = states(installer).await;
        assert!(said.is_empty(), "nothing said for a shell only: {said:?}");
        let args = std::fs::read_to_string(dir.path().join("tmux-args")).unwrap();
        assert_eq!(
            args,
            "-w\nLANG\n-l\nagent\n-c\ntmux new-session -d -s run-at-start 'npm run dev -- --port 3000'\n"
        );
        assert!(log.contains("run-at-start"), "{log}");
        assert!(!dir.path().join("stopped").exists(), "no unit for a shell only");
        // Started once a boot: the guest tools started again leave it be.
        std::fs::remove_file(dir.path().join("tmux-args")).unwrap();
        let again = installer_again(dir.path());
        let _ = states(again).await;
        assert!(!dir.path().join("tmux-args").exists());
    }

    fn installer_again(dir: &Path) -> Installer {
        installer(dir, None, "exit 9\n", Some("npm run dev -- --port 3000"))
    }
}
