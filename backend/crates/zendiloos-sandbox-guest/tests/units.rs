//! The guest tools' units as the package ships them in
//! `/usr/lib/zendiloos/sandbox-guest/`, beside the program, for the tools
//! disk mounted at `/opt/zendiloos-guest` in every sandbox.

use std::path::{Path, PathBuf};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..")
}

fn read(path: &str) -> String {
    std::fs::read_to_string(root().join(path)).unwrap_or_else(|error| panic!("{path}: {error}"))
}

const UNITS: [(&str, &str); 3] = [
    ("zendiloos-sandbox-config.service", "config"),
    ("zendiloos-sandbox-network.service", "network"),
    ("zendiloos-sandbox-terminal.service", "terminal"),
];

#[test]
fn each_unit_runs_the_program_from_the_tools_disk() {
    let install = read("debian/zendiloos.install");
    for (unit, command) in UNITS {
        let text = read(&format!("packaging/sandbox-guest/{unit}"));
        let exec: Vec<&str> = text.lines().filter_map(|line| line.strip_prefix("ExecStart=")).collect();
        assert_eq!(exec, [format!("/opt/zendiloos-guest/zendiloos-sandbox-guest {command}")], "{unit}");
        assert!(text.contains("RequiresMountsFor=/opt/zendiloos-guest\n"), "{unit}");
        assert!(text.contains("WantedBy=multi-user.target\n"), "{unit}");
        assert!(
            install.contains(&format!("packaging/sandbox-guest/{unit} usr/lib/zendiloos/sandbox-guest/\n")),
            "{unit}"
        );
    }
    // Every unit there is one of these.
    let shipped = std::fs::read_dir(root().join("packaging/sandbox-guest")).unwrap().count();
    assert_eq!(shipped, UNITS.len());
    assert!(
        read("debian/rules")
            .contains("debian/zendiloos/usr/lib/zendiloos/sandbox-guest/zendiloos-sandbox-guest")
    );
}

#[test]
fn the_network_is_up_before_docker_and_the_terminal_keeps_its_sessions() {
    let network = read("packaging/sandbox-guest/zendiloos-sandbox-network.service");
    assert!(network.contains("Type=notify\n"));
    assert!(network.contains("Before=network-online.target docker.service\n"));
    // Never before a socket: a socket belongs to sockets.target, before
    // basic.target, which this service comes after; systemd broke that
    // ordering cycle by dropping a job at random at the guest's boot.
    assert!(
        !network.lines().any(|line| line.starts_with("Before=") && line.contains(".socket")),
        "{network}"
    );
    let terminal = read("packaging/sandbox-guest/zendiloos-sandbox-terminal.service");
    assert!(terminal.contains("KillMode=process\n"));
    let config = read("packaging/sandbox-guest/zendiloos-sandbox-config.service");
    assert!(config.contains("Before=zendiloos-sandbox-network.service zendiloos-sandbox-terminal.service"));
}
