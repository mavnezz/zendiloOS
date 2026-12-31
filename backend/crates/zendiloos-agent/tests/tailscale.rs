//! Tailscale against a fake host: its command line replaced by a script
//! that records its arguments and answers from files.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use tempfile::TempDir;
use zendiloos_agent::config::Tools;
use zendiloos_agent::{Erasable, ErasePolicy, Operations, Paths};
use zendiloos_agent_proto::{ErrorCode, Request, Response, Role, TailscaleState, TailscaleStatus};

struct Host {
    _dir: TempDir,
    root: PathBuf,
    agent: Operations,
}

impl Host {
    fn new(installed: bool) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        let script = |name: &str, body: &str| -> PathBuf {
            let path = root.join(name);
            let text =
                format!("#!/bin/sh\nR={}\necho \"{name} $*\" >> $R/calls.log\n{body}\n", root.display());
            fs::write(&path, text).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
            path
        };
        let missing = root.join("missing");
        let tools = Tools {
            systemctl: script("systemctl", "echo NeedsLogin > $R/state"),
            // `up` gives a signed-out NAS a page and times out, as the
            // real one does while nobody signs in.
            tailscale: if installed {
                script(
                    "tailscale",
                    "case \"$1\" in\n\
                     status) [ -e $R/state ] || { echo 'failed to connect to local tailscaled' >&2; exit 1; }\n\
                       printf '{\"BackendState\": \"%s\", \"AuthURL\": \"%s\"}' \"$(cat $R/state)\" \"$(cat $R/url 2>/dev/null)\" ;;\n\
                     up) [ -e $R/up-fails ] && { echo 'backend error: no' >&2; exit 1; }\n\
                       if [ \"$(cat $R/state)\" = Stopped ]; then echo Running > $R/state; exit 0; fi\n\
                       echo https://login.tailscale.com/a/1 > $R/url\n\
                       echo 'timeout waiting for Tailscale service to enter a Running state; check health' >&2; exit 1 ;;\n\
                     down) echo Stopped > $R/state ;;\n\
                     logout) echo NeedsLogin > $R/state; rm -f $R/url ;;\n\
                     esac",
                )
            } else {
                missing.clone()
            },
            tailscaled: if installed { script("tailscaled", "") } else { missing },
            ..Tools::default()
        };
        let agent = Operations::with_paths(
            Role::System,
            &tools,
            Erasable::Policy(ErasePolicy::Unused),
            Paths::default(),
        )
        .unwrap();
        Self { _dir: dir, root, agent }
    }

    fn set(&self, file: &str, content: &str) {
        fs::write(self.root.join(file), content).unwrap();
    }

    /// The calls since the last look, but those that only read.
    fn calls(&self) -> Vec<String> {
        let log = self.root.join("calls.log");
        let calls = fs::read_to_string(&log).unwrap_or_default();
        let _ = fs::remove_file(log);
        calls.lines().filter(|call| !call.contains(" status ")).map(str::to_owned).collect()
    }

    async fn node(&self, request: Request) -> TailscaleStatus {
        match self.agent.execute(&request).await {
            Response::Tailscale { installed: true, node: Some(node) } => node,
            other => panic!("{other:?}"),
        }
    }
}

#[tokio::test]
async fn without_tailscale_there_is_nothing_to_connect() {
    let host = Host::new(false);
    let state = host.agent.execute(&Request::TailscaleState {}).await;
    assert_eq!(state, Response::Tailscale { installed: false, node: None });
    for request in
        [Request::ConnectTailscale {}, Request::DisconnectTailscale {}, Request::SignOutTailscale {}]
    {
        let refused = host.agent.execute(&request).await;
        assert!(matches!(refused, Response::Error { .. }), "{refused:?}");
    }
}

#[tokio::test]
async fn connecting_signs_in_and_takes_nothing_from_the_network() {
    let host = Host::new(true);
    host.set("state", "NeedsLogin");
    let node = host.node(Request::ConnectTailscale {}).await;
    assert_eq!(node.state, TailscaleState::NeedsLogin);
    assert_eq!(node.sign_in_url.as_deref(), Some("https://login.tailscale.com/a/1"));
    assert_eq!(
        host.calls(),
        ["tailscale up --timeout=6s --reset --accept-dns=false --accept-routes=false --ssh=false \
          --advertise-exit-node=false"]
    );

    // Disconnected and connected again: signed in still, with the
    // settings zendiloOS holds it to.
    host.set("state", "Running");
    assert_eq!(host.node(Request::DisconnectTailscale {}).await.state, TailscaleState::Stopped);
    assert_eq!(host.node(Request::ConnectTailscale {}).await.state, TailscaleState::Connected);
    assert_eq!(
        host.calls(),
        [
            "tailscale down",
            "tailscale set --accept-dns=false --accept-routes=false --ssh=false \
             --advertise-exit-node=false --advertise-routes=",
            "tailscale up --timeout=6s",
        ]
    );
    let out = host.node(Request::SignOutTailscale {}).await;
    assert_eq!((out.state, out.sign_in_url), (TailscaleState::NeedsLogin, None));
}

#[tokio::test]
async fn a_service_that_stands_still_is_started_and_a_failure_is_told() {
    let host = Host::new(true);
    assert_eq!(host.node(Request::TailscaleState {}).await.state, TailscaleState::NotRunning);
    host.node(Request::ConnectTailscale {}).await;
    assert_eq!(host.calls()[0], "systemctl start tailscaled.service");

    host.set("up-fails", "");
    match host.agent.execute(&Request::ConnectTailscale {}).await {
        Response::Error { code: ErrorCode::Failed, message } => {
            assert!(message.contains("tailscale up: backend error: no"), "{message}");
        }
        other => panic!("{other:?}"),
    }
}
