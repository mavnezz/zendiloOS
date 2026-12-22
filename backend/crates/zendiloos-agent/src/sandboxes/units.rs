//! The transient units a running sandbox has (docs/architecture.md, 4.17):
//!
//! - `zendiloos-sandbox-<id>.service`, its run directory: this binary as
//!   `sandbox-up` makes `/run/zendiloos-sandboxes/<id>/` (root's, 0700,
//!   passed through by its QEMU's group and `zendiloos-files` by ACL) and
//!   pins the folder there, and as `sandbox-down` when it stops unpins it
//!   and removes the directory. In the host's mount namespace, or nobody
//!   else would see the pin.
//! - `zendiloos-sandbox-<id>-folder.socket` and `.service`: virtiofsd,
//!   started on QEMU's connect as the account the sandbox works for and the
//!   group `zendiloos-files`, no capabilities, with the faithful map of
//!   accounts (amendments 5 and 6 of the concept), the pools' folders
//!   hidden from it. Bound to the run unit, so it stops with it.

use std::path::{Path, PathBuf};

/// What `sandbox-up` and `sandbox-down` may do besides what root may on
/// its own files: mount the pin and unmount it (`CAP_SYS_ADMIN`), walk the
/// share to it (`CAP_DAC_READ_SEARCH`), give `config.json` the QEMU
/// account's group (`CAP_CHOWN`). The run unit and the agent's unit for
/// what a run left both have this set, so either may do all `sandbox-down`
/// does.
pub(crate) const RUN_CAPABILITIES: &str = "CAP_SYS_ADMIN CAP_DAC_READ_SEARCH CAP_CHOWN";

/// `zendiloos-sandbox-<id>.service`.
pub(crate) fn run_unit(id: &str) -> String {
    format!("zendiloos-sandbox-{id}.service")
}

/// `zendiloos-sandbox-<id>-folder` (`.socket` and `.service`).
pub(crate) fn folder_unit(id: &str) -> String {
    format!("zendiloos-sandbox-{id}-folder")
}

/// Stopped with the machine only once `libvirt-guests` shut the guests
/// down (systemd stops in the reverse of the order it starts in): until
/// then a guest works in its folder. libvirt has a target of its own for
/// this, which `libvirt-guests` comes after.
const UNTIL_THE_GUESTS_ARE_OFF: &str = "Before=virt-guest-shutdown.target libvirt-guests.service";

/// The highest ID there is: `u32::MAX` itself means none.
const MAX_ID: u64 = 4_294_967_295;

/// virtiofsd's `--translate-uid` (`kind` `uid`) or `--translate-gid`
/// (`gid`) arguments for the host's `host` id and the guest's 1000, in
/// ranges that never meet (virtiofsd refuses those that do): the host's
/// `host` is the guest's 1000 and back, every other guest id becomes
/// `host`, every other host id the guest's `nobody` (65534). So the guest's
/// own checks match the host's: a file of root's shows as `nobody`'s,
/// readable, not writable.
pub(crate) fn translate(kind: &str, host: u32) -> Vec<String> {
    let host = u64::from(host);
    let mut args = vec![
        format!("--translate-{kind}=map:1000:{host}:1"),
        format!("--translate-{kind}=squash-guest:0:{host}:1000"),
        format!("--translate-{kind}=squash-guest:1001:{host}:{}", MAX_ID - 1001),
    ];
    if host > 0 {
        args.push(format!("--translate-{kind}=squash-host:0:65534:{host}"));
    }
    if host < MAX_ID - 1 {
        args.push(format!("--translate-{kind}=squash-host:{}:65534:{}", host + 1, MAX_ID - host - 1));
    }
    args
}

/// What virtiofsd's unit is: the folder's pin `pin` served as `account`
/// (`uid`) and `zendiloos-files` (`files_gid`) to the sandbox's QEMU
/// account alone, through the socket `socket`; `hidden` are the pools'
/// folders (`/volume<N>`) mounted as the unit is made, which it never
/// needs: the pin is a mount of its own in the run directory.
pub(crate) struct FolderUnit<'a> {
    pub id: &'a str,
    pub qemu_account: &'a str,
    pub account: &'a str,
    pub uid: u32,
    pub files_gid: u32,
    pub socket: &'a Path,
    pub pin: &'a Path,
    pub read_only: bool,
    pub virtiofsd: &'a Path,
    pub hidden: &'a [PathBuf],
}

/// `systemd-run` for virtiofsd: a socket unit made by systemd as root,
/// owned 0600 by the sandbox's QEMU account, starting the service on
/// QEMU's connect with the socket as its descriptor 3. The service's
/// options are those the prototype found working with `--sandbox=namespace`
/// (never `RestrictSUIDSGID`, which fails a plain `chmod 755` of a folder in
/// a share, nor `ProtectKernelTunables`, `ProtectKernelLogs`,
/// `ProtectHostname`, `RestrictNamespaces` or `ProcSubset=pid`, which keep
/// its own namespaces from working); the pin is its one writable place, or
/// none for a folder read only. It reaches the pin through the run
/// directory by name (its ACL lets `zendiloos-files` pass) and needs no
/// group but that one. The pools' folders are inaccessible in its
/// namespace, so a virtiofsd that got out of its own namespace still finds
/// no share but the pin.
pub(crate) fn folder_unit_args(unit: &FolderUnit<'_>) -> Vec<String> {
    let run = run_unit(unit.id);
    let mut args = vec![
        format!("--unit={}", folder_unit(unit.id)),
        "--collect".to_owned(),
        "--quiet".to_owned(),
        format!("--description=zendiloOS: the folder of sandbox {}", unit.id),
    ];
    for property in [
        format!("ListenStream={}", unit.socket.display()),
        format!("SocketUser={}", unit.qemu_account),
        "SocketGroup=root".to_owned(),
        "SocketMode=0600".to_owned(),
        // A socket is before sockets.target by itself, which the run unit
        // comes after: a cycle, which systemd would break at a shutdown by
        // not stopping one of them in its turn.
        "DefaultDependencies=no".to_owned(),
        "Conflicts=shutdown.target".to_owned(),
        "Before=shutdown.target".to_owned(),
        format!("BindsTo={run}"),
        format!("After={run}"),
        UNTIL_THE_GUESTS_ARE_OFF.to_owned(),
    ] {
        args.push(format!("--socket-property={property}"));
    }
    let mut properties = vec![
        format!("User={}", unit.account),
        "Group=zendiloos-files".to_owned(),
        "SupplementaryGroups=".to_owned(),
        "CapabilityBoundingSet=".to_owned(),
        "AmbientCapabilities=".to_owned(),
        "NoNewPrivileges=yes".to_owned(),
        "ProtectSystem=strict".to_owned(),
    ];
    if !unit.read_only {
        properties.push(format!("ReadWritePaths={}", unit.pin.display()));
    }
    // "-": a pool exported meanwhile is no failure.
    properties.extend(unit.hidden.iter().map(|path| format!("InaccessiblePaths=-{}", path.display())));
    properties.extend(
        [
            "ProtectHome=yes",
            "PrivateTmp=yes",
            "PrivateDevices=yes",
            "PrivateNetwork=yes",
            "RestrictAddressFamilies=AF_UNIX",
            "ProtectKernelModules=yes",
            "ProtectControlGroups=yes",
            "ProtectClock=yes",
            "ProtectProc=invisible",
            "MemoryDenyWriteExecute=yes",
            "LockPersonality=yes",
            "SystemCallArchitectures=native",
            "UMask=0007",
            "SystemCallFilter=@system-service",
            "SystemCallFilter=@mount",
            "SystemCallFilter=unshare",
            // It holds a descriptor for every file and folder its guest
            // knows, and the kernel's memory for each counts as its own:
            // room for half a million of them, but not for all the NAS has.
            "LimitNOFILE=524288",
            "MemoryHigh=2G",
            "MemoryMax=4G",
            "TasksMax=256",
        ]
        .map(str::to_owned),
    );
    properties.extend([
        format!("BindsTo={run}"),
        format!("After={run}"),
        UNTIL_THE_GUESTS_ARE_OFF.to_owned(),
    ]);
    args.extend(properties.iter().map(|property| format!("--property={property}")));
    args.extend([
        unit.virtiofsd.display().to_string(),
        "--fd=3".to_owned(),
        format!("--shared-dir={}", unit.pin.display()),
        "--sandbox=namespace".to_owned(),
    ]);
    args.extend(translate("uid", unit.uid));
    args.extend(translate("gid", unit.files_gid));
    args.extend(["--inode-file-handles=never".to_owned(), "--cache=auto".to_owned()]);
    if unit.read_only {
        args.push("--readonly".to_owned());
    }
    args
}

/// `systemd-run` for the run unit: `sandbox-up` with the job `hex`, and
/// `sandbox-down <id>` when it stops. In the host's mount namespace (the
/// pin must be seen by virtiofsd's unit), with [`RUN_CAPABILITIES`] and
/// nothing else. It stops before `mount`, the mount unit of its folder's
/// share.
pub(crate) fn run_unit_args(id: &str, agent: &Path, hex: &str, mount: Option<&str>) -> Vec<String> {
    let agent = agent.display();
    let mut args = vec![
        format!("--unit={}", run_unit(id)),
        "--collect".to_owned(),
        "--quiet".to_owned(),
        format!("--description=zendiloOS: the run directory and folder of sandbox {id}"),
    ];
    for property in [
        "Type=oneshot".to_owned(),
        "RemainAfterExit=yes".to_owned(),
        format!("ExecStop={agent} sandbox-down {id}"),
        "NoNewPrivileges=yes".to_owned(),
        format!("CapabilityBoundingSet={RUN_CAPABILITIES}"),
        "RestrictAddressFamilies=AF_UNIX".to_owned(),
        "LockPersonality=yes".to_owned(),
        "MemoryDenyWriteExecute=yes".to_owned(),
        "TimeoutStartSec=60".to_owned(),
        "TimeoutStopSec=60".to_owned(),
        UNTIL_THE_GUESTS_ARE_OFF.to_owned(),
    ] {
        args.push(format!("--property={property}"));
    }
    // systemd-run takes a backslash (a `-` in the share's name is `\x2d`) for
    // an escape.
    args.extend(mount.map(|mount| format!("--property=After={}", mount.replace('\\', "\\\\"))));
    args.extend([agent.to_string(), "sandbox-up".to_owned(), hex.to_owned()]);
    args
}

/// `systemd-run` for `sandbox-down <id>` where a run directory is left
/// without its run unit (cut off, or its unit gone): waited for, with the
/// run unit's capabilities, so it does all its stop does.
pub(crate) fn down_unit_args(id: &str, agent: &Path) -> Vec<String> {
    let mut args: Vec<String> = [
        "--wait",
        "--pipe",
        "--collect",
        "--quiet",
        "--description=zendiloOS: what a sandbox's run left",
        "--property=NoNewPrivileges=yes",
    ]
    .map(str::to_owned)
    .to_vec();
    args.extend([
        format!("--property=CapabilityBoundingSet={RUN_CAPABILITIES}"),
        "--property=RestrictAddressFamilies=AF_UNIX".to_owned(),
        agent.display().to_string(),
        "sandbox-down".to_owned(),
        id.to_owned(),
    ]);
    args
}

/// `systemd-run` for `mkfs.ext4` of a home disk at `device`: labelled
/// `zendiloos-home`, its root `agent`'s (1000:1000), that one device its
/// only one.
pub(crate) fn home_mkfs_args(mkfs: &Path, device: &Path) -> Vec<String> {
    let mut args: Vec<String> =
        ["--wait", "--pipe", "--collect", "--quiet", "--description=zendiloOS: the home disk of a sandbox"]
            .map(str::to_owned)
            .to_vec();
    args.extend(crate::volumes::SANDBOX.iter().map(|property| (*property).to_owned()));
    args.retain(|arg| arg != "--property=PrivateDevices=yes");
    args.extend([
        "--property=DevicePolicy=closed".to_owned(),
        format!("--property=DeviceAllow={} rw", device.display()),
        "--property=CapabilityBoundingSet=".to_owned(),
        mkfs.display().to_string(),
        "-q".to_owned(),
        "-F".to_owned(),
        "-L".to_owned(),
        zendiloos_agent_proto::SANDBOX_HOME_LABEL.to_owned(),
        "-E".to_owned(),
        format!(
            "root_owner={id}:{id},lazy_itable_init=1,discard",
            id = zendiloos_agent_proto::SANDBOX_ACCOUNT_ID
        ),
        device.display().to_string(),
    ]);
    args
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_map_is_faithful_and_its_ranges_never_meet() {
        let args = translate("uid", 1001);
        assert_eq!(
            args,
            [
                "--translate-uid=map:1000:1001:1",
                "--translate-uid=squash-guest:0:1001:1000",
                "--translate-uid=squash-guest:1001:1001:4294966294",
                "--translate-uid=squash-host:0:65534:1001",
                "--translate-uid=squash-host:1002:65534:4294966293",
            ]
        );
        // Each range ends where the next begins, up to u32::MAX - 1.
        for (kind, host) in [("uid", 1001_u32), ("gid", 990), ("gid", 1), ("uid", 4_294_967_294)] {
            let mut guest = Vec::new();
            let mut hosts = Vec::new();
            for arg in translate(kind, host) {
                let rule = arg.split_once('=').unwrap().1;
                let parts: Vec<&str> = rule.split(':').collect();
                let (from, to, count): (u64, u64, u64) =
                    (parts[1].parse().unwrap(), parts[2].parse().unwrap(), parts[3].parse().unwrap());
                match parts[0] {
                    "map" => {
                        guest.push((from, from + count));
                        hosts.push((to, to + count));
                    }
                    "squash-guest" => guest.push((from, from + count)),
                    _ => hosts.push((from, from + count)),
                }
            }
            for ranges in [&mut guest, &mut hosts] {
                ranges.sort_unstable();
                assert_eq!(ranges[0].0, 0, "{kind} {host}: {ranges:?}");
                for pair in ranges.windows(2) {
                    assert_eq!(pair[0].1, pair[1].0, "{kind} {host}: {ranges:?}");
                }
                assert_eq!(ranges.last().unwrap().1, MAX_ID, "{kind} {host}: {ranges:?}");
            }
        }
    }

    #[test]
    fn virtiofsd_runs_unprivileged_with_the_options_that_work() {
        let unit = FolderUnit {
            id: "0a1b2c3d4e5f",
            qemu_account: "zdl-sbx-0a1b2c3d4e5f",
            account: "alice",
            uid: 1001,
            files_gid: 990,
            socket: Path::new("/run/zendiloos-sandboxes/0a1b2c3d4e5f/folder.sock"),
            pin: Path::new("/run/zendiloos-sandboxes/0a1b2c3d4e5f/folder"),
            read_only: false,
            virtiofsd: Path::new("/usr/libexec/virtiofsd"),
            hidden: &[PathBuf::from("/volume1"), PathBuf::from("/volume2")],
        };
        let args = folder_unit_args(&unit);
        let has = |wanted: &str| args.iter().any(|arg| arg == wanted);
        for wanted in [
            "--unit=zendiloos-sandbox-0a1b2c3d4e5f-folder",
            "--socket-property=ListenStream=/run/zendiloos-sandboxes/0a1b2c3d4e5f/folder.sock",
            "--socket-property=SocketUser=zdl-sbx-0a1b2c3d4e5f",
            "--socket-property=SocketMode=0600",
            "--socket-property=BindsTo=zendiloos-sandbox-0a1b2c3d4e5f.service",
            // Not taken away at a shutdown while the guest still works.
            "--socket-property=Before=virt-guest-shutdown.target libvirt-guests.service",
            "--property=Before=virt-guest-shutdown.target libvirt-guests.service",
            "--property=LimitNOFILE=524288",
            "--property=MemoryMax=4G",
            "--property=User=alice",
            "--property=Group=zendiloos-files",
            "--property=CapabilityBoundingSet=",
            "--property=ProtectSystem=strict",
            "--property=ReadWritePaths=/run/zendiloos-sandboxes/0a1b2c3d4e5f/folder",
            "--property=SupplementaryGroups=",
            "--property=InaccessiblePaths=-/volume1",
            "--property=InaccessiblePaths=-/volume2",
            "--property=PrivateNetwork=yes",
            "--property=RestrictAddressFamilies=AF_UNIX",
            "--property=SystemCallFilter=@system-service",
            "--property=SystemCallFilter=@mount",
            "--property=SystemCallFilter=unshare",
            "--fd=3",
            "--shared-dir=/run/zendiloos-sandboxes/0a1b2c3d4e5f/folder",
            "--sandbox=namespace",
            "--cache=auto",
            "--translate-uid=map:1000:1001:1",
            "--translate-gid=map:1000:990:1",
        ] {
            assert!(has(wanted), "{wanted}: {args:?}");
        }
        // Amendment 5: never these.
        for never in [
            "RestrictSUIDSGID",
            "ProtectKernelTunables",
            "ProtectKernelLogs",
            "ProtectHostname",
            "RestrictNamespaces",
            "ProcSubset",
        ] {
            assert!(!args.iter().any(|arg| arg.contains(never)), "{never}");
        }
        assert!(!has("--readonly"));
        // No QEMU's group: the run directory is entered by name.
        assert!(!args.iter().any(|arg| arg.contains("zdl-sbx-") && !arg.starts_with("--socket-property=")));
        let read_only = folder_unit_args(&FolderUnit { read_only: true, ..unit });
        assert!(read_only.iter().any(|arg| arg == "--readonly"));
        assert!(!read_only.iter().any(|arg| arg.starts_with("--property=ReadWritePaths=")));
    }

    #[test]
    fn the_run_unit_stops_into_sandbox_down() {
        let agent = Path::new("/usr/libexec/zendiloos/zendiloos-agent");
        let args = run_unit_args("0a1b2c3d4e5f", agent, "7b7d", Some("volume1-my\\x2dshare.mount"));
        assert!(
            args.contains(&"--property=Before=virt-guest-shutdown.target libvirt-guests.service".to_owned())
        );
        // As systemd-run reads it: one backslash is left of two.
        assert!(args.contains(&"--property=After=volume1-my\\\\x2dshare.mount".to_owned()), "{args:?}");
        assert!(!run_unit_args("0a1b2c3d4e5f", agent, "7b7d", None).iter().any(|arg| arg.contains("After=")));
        assert!(args.contains(&"--unit=zendiloos-sandbox-0a1b2c3d4e5f.service".to_owned()));
        assert!(
            args.contains(
                &"--property=ExecStop=/usr/libexec/zendiloos/zendiloos-agent sandbox-down 0a1b2c3d4e5f"
                    .to_owned()
            )
        );
        assert!(args.contains(&"--property=RemainAfterExit=yes".to_owned()));
        assert_eq!(args[args.len() - 2..], ["sandbox-up", "7b7d"]);
        // What a run left is cleared by the agent with the very capabilities
        // of the run unit's stop.
        let bounding = |args: &[String]| -> Vec<String> {
            args.iter()
                .filter_map(|arg| arg.strip_prefix("--property=CapabilityBoundingSet="))
                .map(str::to_owned)
                .collect()
        };
        let down = down_unit_args("0a1b2c3d4e5f", Path::new("/usr/libexec/zendiloos/zendiloos-agent"));
        assert_eq!(bounding(&args), [RUN_CAPABILITIES]);
        assert_eq!(bounding(&down), bounding(&args));
        assert!(down.contains(&"--wait".to_owned()));
        assert_eq!(
            down[down.len() - 3..],
            ["/usr/libexec/zendiloos/zendiloos-agent", "sandbox-down", "0a1b2c3d4e5f"]
        );
        let mkfs = home_mkfs_args(Path::new("/usr/sbin/mkfs.ext4"), Path::new("/dev/zd32"));
        assert!(mkfs.contains(&"--property=DeviceAllow=/dev/zd32 rw".to_owned()));
        assert!(mkfs.contains(&"root_owner=1000:1000,lazy_itable_init=1,discard".to_owned()));
        assert!(!mkfs.contains(&"--property=PrivateDevices=yes".to_owned()));
        assert_eq!(mkfs.last().unwrap(), "/dev/zd32");
    }
}
