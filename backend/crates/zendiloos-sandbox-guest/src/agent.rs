//! The sandbox's agent (docs/architecture.md, 4.18): Claude Code, Codex or
//! OpenCode, installed on the sandbox's first start from its publisher, as
//! the agent's account, onto the home disk (so *Reset system* keeps it),
//! through the relay like everything else the guest fetches; brought up to
//! date at every later start. What the installer writes goes to [`LOG`],
//! which the tmux session `install` shows; where the agent stands goes to
//! the host as the terminal's `Agent` frame, and the host's `Install`
//! frame runs the installer again (after a failure) or the update.
//!
//! Then the command run at start, if the sandbox has one, in a tmux
//! session of its own (`run-at-start`), once a boot.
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
/// How long an installer or update may take.
const INSTALL_WITHIN: Duration = Duration::from_secs(30 * 60);
/// How long the network may take to come up before the installer tries
/// anyway.
const NETWORK_WITHIN: Duration = Duration::from_secs(120);
/// How long an installer may write nothing before it is taken for stuck
/// (waiting on a connection that went away), ended with what it started,
/// and tried again.
const STALL: Duration = Duration::from_secs(180);
/// How often an installer that got stuck is tried.
const ATTEMPTS: u32 = 3;

/// Why a run of an installer did not succeed.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Failure {
    /// It ended with an error, in its words.
    Said(String),
    /// It wrote nothing for the stall's time and was ended.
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

/// The installer of one sandbox's agent, and the command run at start.
pub struct Installer {
    agent: Option<Agent>,
    account: String,
    /// The account's home, as `/etc/passwd` says it.
    home: PathBuf,
    runuser: Program,
    /// Arguments before runuser's own: none but in tests, where `sh` with
    /// a script stands in for it.
    runuser_prefix: Vec<String>,
    systemctl: Option<Program>,
    tmux: Tmux,
    run_at_start: Option<String>,
    log: PathBuf,
    started: PathBuf,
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
            runuser: crate::program("runuser")?,
            runuser_prefix: Vec::new(),
            systemctl: crate::program("systemctl").ok(),
            tmux,
            run_at_start,
            log: PathBuf::from(LOG),
            started: PathBuf::from(STARTED),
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
    /// does it again whenever the host asks (`again`), until the host's
    /// side is gone.
    pub async fn run(self, status: watch::Sender<Option<Status>>, mut again: mpsc::Receiver<()>) {
        if self.agent.is_some() {
            self.wait_for_network().await;
            self.bring_up(&status).await;
        }
        self.start_run_at_start().await;
        while again.recv().await.is_some() {
            // Asked several times while it ran: once is enough.
            while again.try_recv().is_ok() {}
            self.bring_up(&status).await;
        }
    }

    /// runuser's arguments for `command` as the account's login.
    fn as_account<'a>(&'a self, command: &'a str) -> Vec<&'a str> {
        let mut args: Vec<&str> = self.runuser_prefix.iter().map(String::as_str).collect();
        args.extend(["-l", self.account.as_str(), "-c", command]);
        args
    }

    /// The network unit says it is up (the relay is reached over vsock from
    /// then on), two minutes at most: the installer then tries anyway and
    /// says why it failed.
    async fn wait_for_network(&self) {
        let Some(systemctl) = &self.systemctl else { return };
        let until = tokio::time::Instant::now() + NETWORK_WITHIN;
        while tokio::time::Instant::now() < until {
            let active = zendiloos_exec::run(
                systemctl,
                ["is-active", "--quiet", "zendiloos-sandbox-network.service"],
                Limits::default(),
            )
            .await;
            if active.is_ok_and(|output| output.status.success()) {
                return;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }

    /// The installer where the agent is not there, else its update; then
    /// where it stands.
    async fn bring_up(&self, status: &watch::Sender<Option<Status>>) {
        let Some(agent) = self.agent else { return };
        let updating = self.installed();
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
                        "== zendiloOS: it wrote nothing for {} s and was ended; trying again ==",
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
                format!("its installer wrote nothing for {} s and was ended", self.stall.as_secs())
            }
        });
        let now = if self.installed() {
            if let Err(error) = &ran {
                tracing::warn!(%error, agent = agent.name(), "agent: its update failed; the one there stays");
            }
            Status::new(AgentState::Installed, &self.version().await)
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

    /// Runs `script` with the account's login shell, what it writes going to
    /// the log; when it fails, the error is the telling one of the last lines
    /// it wrote ([`telling`]). One that writes nothing for the stall's time
    /// is ended, with every process it started.
    async fn run_logged(&self, title: &str, script: &str) -> Result<(), Failure> {
        self.note(&format!("== zendiloOS: {title} =="));
        let mut log = self.open_log();
        let mut lasts: Vec<String> = Vec::new();
        let heard = std::sync::Mutex::new(tokio::time::Instant::now());
        let mut line = |text: &str| {
            *heard.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = tokio::time::Instant::now();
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
        let quiet = async {
            loop {
                let last = *heard.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                if tokio::time::Instant::now() >= last + self.stall {
                    return;
                }
                tokio::time::sleep_until(last + self.stall).await;
            }
        };
        let ran = tokio::select! {
            ran = zendiloos_exec::run_lines(&self.runuser, self.as_account(script), &surroundings, limits, &mut line) => ran,
            // Dropping the run ends the installer's process group.
            () = quiet => return Err(Failure::Stalled),
        };
        drop(line);
        match ran.and_then(|output| output.success(&self.runuser)) {
            Ok(_) => Ok(()),
            Err(zendiloos_exec::ExecError::Failed { status, .. }) if !lasts.is_empty() => {
                Err(Failure::Said(format!("{} ({status})", telling(&lasts))))
            }
            Err(error) => Err(Failure::Said(error.to_string())),
        }
    }

    /// The agent's version as it says it: the first line of `--version`.
    async fn version(&self) -> String {
        let Some(program) = self.program() else { return String::new() };
        let command = format!("{} --version", quote(&program.to_string_lossy()));
        let limits = Limits { timeout: Duration::from_secs(60), max_stdout: 64 * 1024 };
        match zendiloos_exec::run(&self.runuser, self.as_account(&command), limits).await {
            Ok(output) if output.status.success() => {
                String::from_utf8_lossy(&output.stdout).lines().next().unwrap_or("").trim().to_owned()
            }
            _ => String::new(),
        }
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

    /// A stand-in for runuser: `sh` given a script that does what the
    /// test's case says with the arguments `-l <account> -c <command>`.
    /// The scripts are run by `sh`, never executed themselves, so writing
    /// one and running it at once never meets a busy text file.
    fn installer(dir: &Path, agent: Option<Agent>, behaviour: &str, run_at_start: Option<&str>) -> Installer {
        let home = dir.join("home");
        std::fs::create_dir_all(&home).unwrap();
        let script = dir.join("runuser.sh");
        std::fs::write(&script, behaviour).unwrap();
        let tmux_script = dir.join("tmux-runuser.sh");
        std::fs::write(&tmux_script, format!("printf '%s\\n' \"$@\" > '{}/tmux-args'\n", dir.display()))
            .unwrap();
        let mut tmux = Tmux::new("agent", &BTreeMap::new()).unwrap();
        tmux.stand_in(Program::new("/bin/sh").unwrap(), vec![tmux_script.display().to_string()]);
        Installer {
            agent,
            account: "agent".into(),
            home,
            runuser: Program::new("/bin/sh").unwrap(),
            runuser_prefix: vec![script.display().to_string()],
            systemctl: None,
            tmux,
            run_at_start: run_at_start.map(str::to_owned),
            log: dir.join("log/agent.log"),
            started: dir.join("run/run-at-start"),
            stall: STALL,
        }
    }

    async fn states(installer: Installer, rounds: usize) -> (Vec<Option<Status>>, String) {
        let log = installer.log.clone();
        let (status, mut seen) = watch::channel(None);
        let (again, asked) = mpsc::channel(4);
        for _ in 1..rounds {
            again.send(()).await.unwrap();
        }
        drop(again);
        let running = tokio::spawn(installer.run(status, asked));
        let mut states = Vec::new();
        while seen.changed().await.is_ok() {
            states.push(seen.borrow_and_update().clone());
        }
        running.await.unwrap();
        (states, std::fs::read_to_string(log).unwrap_or_default())
    }

    #[tokio::test]
    async fn a_missing_agent_is_installed_and_says_its_version() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        // The installer makes the program; asked for its version, it says it.
        let behaviour = format!(
            "case \"$4\" in\n *install.sh*) echo 'Installing Claude Code native build'; mkdir -p '{home}/.local/bin'; : > '{home}/.local/bin/claude';;\n *--version) echo '2.1.400 (Claude Code)';;\n *) echo \"unexpected: $4\"; exit 3;;\nesac\n",
            home = home.display()
        );
        let installer = installer(dir.path(), Some(Agent::ClaudeCode), &behaviour, None);
        let (states, log) = states(installer, 1).await;
        let last = states.last().cloned().flatten().unwrap();
        assert_eq!(last, Status { state: AgentState::Installed, detail: "2.1.400 (Claude Code)".into() });
        assert!(log.contains("== zendiloOS: installing Claude Code from its publisher =="), "{log}");
        assert!(log.contains("Installing Claude Code native build"), "{log}");
    }

    #[tokio::test]
    async fn a_failed_installer_says_why_and_is_tried_again_when_asked() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let tries = dir.path().join("tries");
        // The first try fails, the second makes the program.
        let behaviour = format!(
            "case \"$4\" in\n *--version) echo 'codex-cli 0.200.0';;\n *) echo x >> '{tries}'; if [ $(wc -l < '{tries}') -eq 1 ]; then echo 'npm error network ETIMEDOUT'; exit 1; fi; mkdir -p '{home}/.local/bin'; : > '{home}/.local/bin/codex';;\nesac\n",
            tries = tries.display(),
            home = home.display()
        );
        let installer = installer(dir.path(), Some(Agent::Codex), &behaviour, None);
        let log = installer.log.clone();
        let (status, mut seen) = watch::channel(None);
        let (again, asked) = mpsc::channel(4);
        let running = tokio::spawn(installer.run(status, asked));
        let state = |wanted: AgentState| {
            move |status: &Option<Status>| status.as_ref().is_some_and(|status| status.state == wanted)
        };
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

    #[tokio::test]
    async fn an_installed_agent_is_updated_and_a_failed_update_keeps_it() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        std::fs::create_dir_all(home.join(".opencode/bin")).unwrap();
        std::fs::write(home.join(".opencode/bin/opencode"), "").unwrap();
        let behaviour = "case \"$4\" in\n *--version) echo '0.15.2';;\n *upgrade) echo 'upgrade failed'; exit 2;;\nesac\n";
        let installer = installer(dir.path(), Some(Agent::Opencode), behaviour, None);
        let (states, log) = states(installer, 1).await;
        let last = states.last().cloned().flatten().unwrap();
        assert_eq!((last.state, last.detail.as_str()), (AgentState::Installed, "0.15.2"));
        assert!(log.contains("== zendiloOS: updating OpenCode from its publisher =="), "{log}");
    }

    /// An installer that writes nothing for the stall's time is ended (its
    /// processes too) and tried again; one stuck every time fails, saying so.
    #[tokio::test]
    async fn a_stuck_installer_is_ended_and_tried_again() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let tries = dir.path().join("tries");
        // The first try writes a line, then waits for good; the second makes the program.
        let behaviour = format!(
            "case \"$4\" in\n *--version) echo '2.1.400 (Claude Code)';;\n *) echo x >> '{tries}'; if [ $(wc -l < '{tries}') -eq 1 ]; then echo 'Checking installation'; sleep 30; fi; mkdir -p '{home}/.local/bin'; : > '{home}/.local/bin/claude';;\nesac\n",
            tries = tries.display(),
            home = home.display()
        );
        let mut stuck_once = installer(dir.path(), Some(Agent::ClaudeCode), &behaviour, None);
        stuck_once.stall = Duration::from_millis(400);
        let started = std::time::Instant::now();
        let (said, log) = states(stuck_once, 1).await;
        assert!(started.elapsed() < Duration::from_secs(20), "the stuck try was ended");
        let last = said.last().cloned().flatten().unwrap();
        assert_eq!(last.state, AgentState::Installed);
        assert!(log.contains("it wrote nothing for 0 s and was ended; trying again"), "{log}");
        assert_eq!(std::fs::read_to_string(&tries).unwrap().lines().count(), 2);
        // Stuck every time: failed after its attempts.
        let dir = tempfile::tempdir().unwrap();
        let mut stuck = installer(dir.path(), Some(Agent::Codex), "echo waiting; sleep 30\n", None);
        stuck.stall = Duration::from_millis(300);
        let (said, log) = states(stuck, 1).await;
        let last = said.last().cloned().flatten().unwrap();
        assert_eq!(last.state, AgentState::Failed);
        assert!(last.detail.starts_with("its installer wrote nothing for"), "{}", last.detail);
        assert_eq!(log.matches("== zendiloOS: installing Codex").count(), ATTEMPTS as usize, "{log}");
    }

    #[tokio::test]
    async fn an_installer_that_leaves_no_program_failed() {
        let dir = tempfile::tempdir().unwrap();
        let installer = installer(dir.path(), Some(Agent::ClaudeCode), "echo done\n", None);
        let (states, _) = states(installer, 1).await;
        let last = states.last().cloned().flatten().unwrap();
        assert_eq!(last.state, AgentState::Failed);
        assert_eq!(last.detail, "the installer left no program at ~/.local/bin/claude");
    }

    #[tokio::test]
    async fn a_shell_only_has_no_agent_but_its_command_run_at_start_once_a_boot() {
        let dir = tempfile::tempdir().unwrap();
        let installer = installer(dir.path(), None, "exit 9\n", Some("npm run dev -- --port 3000"));
        let (said, log) = states(installer, 1).await;
        assert!(said.is_empty(), "nothing said for a shell only: {said:?}");
        let args = std::fs::read_to_string(dir.path().join("tmux-args")).unwrap();
        assert_eq!(args, "-l\nagent\n-c\ntmux new-session -d -s run-at-start 'npm run dev -- --port 3000'\n");
        assert!(log.contains("run-at-start"), "{log}");
        // Started once a boot: the guest tools started again leave it be.
        std::fs::remove_file(dir.path().join("tmux-args")).unwrap();
        let again = installer_again(dir.path());
        let _ = states(again, 1).await;
        assert!(!dir.path().join("tmux-args").exists());
    }

    fn installer_again(dir: &Path) -> Installer {
        installer(dir, None, "exit 9\n", Some("npm run dev -- --port 3000"))
    }
}
