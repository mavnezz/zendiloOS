//! The relay's units as the package ships them (docs/architecture.md, 4.18):
//! its own account, no capabilities, nothing writable, the address families
//! it needs and no more; a control socket for zendiloosd's group; shipped
//! but not enabled by the package.

use std::path::Path;

fn read(path: &str) -> String {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    std::fs::read_to_string(root.join(path)).unwrap_or_else(|error| panic!("{path}: {error}"))
}

/// The values of `key=` in `text`, in their order.
fn values(text: &str, key: &str) -> Vec<String> {
    let prefix = format!("{key}=");
    text.lines().filter_map(|line| line.trim().strip_prefix(&prefix)).map(str::to_owned).collect()
}

fn value(text: &str, key: &str) -> String {
    let values = values(text, key);
    assert_eq!(values.len(), 1, "{key}: {values:?}");
    values[0].clone()
}

#[test]
fn the_relay_runs_hardened_as_its_own_account() {
    let unit = read("packaging/systemd/zendiloos-sandbox-relay.service");
    assert_eq!(value(&unit, "User"), "zendiloos-sandbox-relay");
    assert!(read("debian/zendiloos.sysusers").contains("u zendiloos-sandbox-relay - "));
    for (key, expected) in [
        ("CapabilityBoundingSet", ""),
        ("AmbientCapabilities", ""),
        ("NoNewPrivileges", "yes"),
        ("ProtectSystem", "strict"),
        ("ProtectHome", "yes"),
        ("PrivateDevices", "yes"),
        ("PrivateTmp", "yes"),
        ("MemoryDenyWriteExecute", "yes"),
        ("RestrictAddressFamilies", "AF_VSOCK AF_INET AF_INET6 AF_UNIX AF_NETLINK"),
    ] {
        assert_eq!(value(&unit, key), expected, "{key}");
    }
    // Descriptors for every connection of many sandboxes, and an end to
    // what guests can make it take of the NAS.
    let descriptors: usize = value(&unit, "LimitNOFILE").parse().unwrap();
    assert!(descriptors >= 32 * 3 * zendiloos_sandbox_relay::OPEN_PER_SANDBOX);
    assert_eq!((value(&unit, "MemoryMax").as_str(), value(&unit, "TasksMax").as_str()), ("2G", "1024"));
    // At a shutdown it stays until the guests are off.
    assert_eq!(value(&unit, "Before"), "virt-guest-shutdown.target libvirt-guests.service");
    // No place it may write, and no state of its own.
    for key in ["ReadWritePaths", "StateDirectory", "RuntimeDirectory", "LogsDirectory", "CacheDirectory"] {
        assert!(values(&unit, key).is_empty(), "{key}");
    }
    assert_eq!(values(&unit, "SystemCallFilter").first().map(String::as_str), Some("@system-service"));
    assert_eq!(value(&unit, "ExecStart"), "/usr/libexec/zendiloos/zendiloos-sandbox-relay");
    assert!(read("debian/rules").contains("debian/zendiloos/usr/libexec/zendiloos/zendiloos-sandbox-relay"));
}

#[test]
fn the_control_socket_is_zendiloosds_groups() {
    let socket = read("packaging/systemd/zendiloos-sandbox-relay.socket");
    assert_eq!(value(&socket, "ListenStream"), zendiloos_sandbox_relay::CONTROL_SOCKET);
    assert_eq!(value(&socket, "SocketUser"), "zendiloos-sandbox-relay");
    // zendiloosd's account and group (sysusers: u zendiloos).
    assert_eq!(value(&socket, "SocketGroup"), "zendiloos");
    assert_eq!(value(&socket, "SocketMode"), "0660");
    assert_eq!(value(&read("packaging/systemd/zendiloosd.service"), "Group"), "zendiloos");
}

#[test]
fn the_package_ships_the_relay_without_enabling_it() {
    let install = read("debian/zendiloos.install");
    for unit in ["zendiloos-sandbox-relay.service", "zendiloos-sandbox-relay.socket"] {
        assert!(install.contains(&format!("packaging/systemd/{unit} usr/lib/systemd/system/")), "{unit}");
    }
    let rules = read("debian/rules");
    assert!(
        rules.contains(
            "dh_installsystemd -Xzendiloos-sandbox-relay.service -Xzendiloos-sandbox-relay.socket\n"
        ),
        "every other unit is enabled, these are left out"
    );
    assert!(rules.contains("dh_installsystemd --no-enable --name=zendiloos-sandbox-relay"));
}

/// An update restarts a relay the plugin enabled once, by debhelper's part
/// of the postinst (`deb-systemd-invoke restart`, which leaves a disabled
/// relay that does not run alone): neither the postinst of our own nor an
/// option of `dh_installsystemd` adds a second restart, or takes the one.
#[test]
fn an_update_restarts_the_relay_once() {
    let postinst = read("debian/zendiloos.postinst");
    assert!(postinst.contains("#DEBHELPER#"));
    let ours: Vec<&str> = postinst
        .lines()
        .filter(|line| !line.trim_start().starts_with('#') && line.contains("sandbox-relay"))
        .collect();
    assert!(ours.is_empty(), "the postinst touches the relay itself: {ours:?}");
    let rules = read("debian/rules");
    let relay = rules
        .lines()
        .find(|line| line.contains("--name=zendiloos-sandbox-relay"))
        .expect("dh_installsystemd for the relay");
    for option in
        ["--no-start", "--no-restart-after-upgrade", "--no-stop-on-upgrade", "--restart-after-upgrade"]
    {
        assert!(!relay.contains(option), "{option}");
    }
}
