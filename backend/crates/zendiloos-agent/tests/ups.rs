//! Network UPS Tools against a fake host: `systemctl` and `systemd-run`
//! replaced by scripts that record their arguments, NUT's folder in a
//! temporary directory.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use tempfile::TempDir;
use zendiloos_agent::config::Tools;
use zendiloos_agent::{Erasable, ErasePolicy, Operations, Paths, UpsPaths};
use zendiloos_agent_proto::{
    ErrorCode, Request, Response, Role, SnmpVersion, UpsAccount, UpsConfig, UpsHost, UpsServerPort,
    UpsShutdown, UpsSource, UpsWord, UsbDriver, UsbId,
};

struct Host {
    _dir: TempDir,
    root: PathBuf,
    agent: Operations,
}

/// What the fake scanner prints: an Eaton UPS on USB.
const LISTING: &str = "[nutdev1]\n\tdriver = \"usbhid-ups\"\n\tport = \"auto\"\n\tvendorid = \"0463\"\n\tproductid = \"FFFF\"\n\tproduct = \"Ellipse ECO\"\n\tvendor = \"EATON\"\n";

impl Host {
    /// A host with NUT installed (`installed`) and, with it, its SNMP
    /// driver (`snmp`).
    fn new(installed: bool, snmp: bool) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        let log = root.join("calls.log");
        let script = |name: &str, body: &str| -> PathBuf {
            let path = root.join(name);
            fs::write(&path, format!("#!/bin/sh\necho \"{name} $*\" >> {}\n{body}\n", log.display()))
                .unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
            path
        };
        let nut = root.join("nut");
        fs::create_dir(&nut).unwrap();
        let missing = root.join("missing");
        let tools = Tools {
            // The driver's unit does not start: no UPS is plugged in. The
            // monitor fails to restart once while `fail-monitor` exists, and
            // once while `slow-monitor` exists, only after `go-on` is there.
            systemctl: script(
                "systemctl",
                &format!(
                    "case \"$*\" in\n  'show --property=NeedDaemonReload'*) echo no;;\n  *' --no-block nut-driver@ups.service') exit 1;;\n  \
                     is-active*) [ ! -e {} ] || exit 3;;\n  \
                     'restart nut-monitor.service') [ ! -e {fail} ] || {{ rm {fail}; echo 'upsmon failed' >&2; exit 1; }}\n    \
                     [ ! -e {slow} ] || {{ rm {slow}; while [ ! -e {go} ]; do sleep 0.05; done; echo 'upsmon failed late' >&2; exit 1; }};;\nesac",
                    root.join("stopped").display(),
                    fail = root.join("fail-monitor").display(),
                    slow = root.join("slow-monitor").display(),
                    go = root.join("go-on").display()
                ),
            ),
            systemd_run: script("systemd-run", &format!("printf '%s' '{LISTING}'")),
            upsd: if installed { script("upsd", "") } else { missing.clone() },
            upsmon: if installed { script("upsmon", "") } else { missing.clone() },
            nut_scanner: if installed { script("nut-scanner", "") } else { missing.clone() },
            tailscale: missing.clone(),
            tailscaled: missing.clone(),
            ..Tools::default()
        };
        let snmp_driver = root.join("snmp-ups");
        if snmp {
            fs::write(&snmp_driver, "").unwrap();
        }
        // The top of the system, as the scanner's unit is to see it.
        let system = root.join("system");
        for folder in ["etc", "var", "run", "srv", "volume1", "usr", "lib", "proc", "sys", "dev", "tmp"] {
            fs::create_dir_all(system.join(folder)).unwrap();
        }
        fs::write(system.join("swapfile"), "").unwrap();
        let paths = Paths { ups: UpsPaths { dir: nut, snmp_driver, root: system }, ..Paths::default() };
        let agent =
            Operations::with_paths(Role::System, &tools, Erasable::Policy(ErasePolicy::Unused), paths)
                .unwrap();
        Self { _dir: dir, root, agent }
    }

    fn calls(&self) -> Vec<String> {
        let log = fs::read_to_string(self.root.join("calls.log")).unwrap_or_default();
        log.lines().map(str::to_owned).collect()
    }

    fn file(&self, name: &str) -> Option<String> {
        fs::read_to_string(self.root.join("nut").join(name)).ok()
    }

    fn mode(&self, name: &str) -> u32 {
        fs::metadata(self.root.join("nut").join(name)).unwrap().permissions().mode() & 0o777
    }

    /// A change on the page: put back should NUT not take it.
    async fn set(&self, config: Option<UpsConfig>) -> Response {
        self.agent.execute(&Request::SetUps { config, put_back: true }).await
    }

    /// Settings zendiloosd keeps already, at its start or after NUT's
    /// installation: they stay written should NUT not take them.
    async fn set_kept(&self, config: Option<UpsConfig>) -> Response {
        self.agent.execute(&Request::SetUps { config, put_back: false }).await
    }
}

fn word(text: &str) -> UpsWord {
    UpsWord::parse(text).unwrap()
}

fn config(source: UpsSource) -> UpsConfig {
    UpsConfig {
        source,
        shutdown: UpsShutdown::LowBattery,
        cut_power: false,
        serve: None,
        local_password: word("local-pw"),
    }
}

fn usb() -> UpsSource {
    UpsSource::Usb {
        driver: UsbDriver::UsbHid,
        vendor_id: Some(UsbId::parse("0463").unwrap()),
        product_id: Some(UsbId::parse("ffff").unwrap()),
        serial: None,
    }
}

fn server() -> UpsSource {
    UpsSource::Server {
        host: UpsHost::parse("192.168.1.9").unwrap(),
        port: UpsServerPort::new(3493).unwrap(),
        ups: word("ups"),
        user: word("monuser"),
        password: word("secret"),
    }
}

#[tokio::test]
async fn the_facts_say_what_of_nut_is_there() {
    let host = Host::new(true, false);
    assert!(matches!(
        host.agent.execute(&Request::UpsFacts {}).await,
        Response::UpsFacts { installed: true, snmp: false }
    ));
    let bare = Host::new(false, false);
    assert!(matches!(
        bare.agent.execute(&Request::UpsFacts {}).await,
        Response::UpsFacts { installed: false, snmp: false }
    ));
    assert!(bare.calls().is_empty(), "looked for, nothing run");
}

#[tokio::test]
async fn a_usb_ups_gets_its_files_driver_server_and_monitor() {
    let host = Host::new(true, false);
    let served = UpsConfig {
        shutdown: UpsShutdown::AfterMinutes { minutes: 5 },
        cut_power: true,
        serve: Some(UpsAccount { user: word("monuser"), password: word("for-others") }),
        ..config(usb())
    };
    assert!(matches!(host.set(Some(served)).await, Response::Done));

    assert_eq!(host.file("nut.conf").unwrap().lines().last(), Some("MODE=netserver"));
    let ups = host.file("ups.conf").unwrap();
    assert!(ups.contains(
        "[ups]\n    driver = usbhid-ups\n    port = auto\n    vendorid = 0463\n    productid = ffff\n"
    ));
    assert!(host.file("upsd.conf").unwrap().ends_with("LISTEN 0.0.0.0 3493\n"));
    let users = host.file("upsd.users").unwrap();
    assert!(users.contains("[upsmon_local]\n    password = local-pw\n    upsmon primary\n"));
    assert!(users.contains("[monuser]\n    password = for-others\n    upsmon secondary\n"));
    // The devices that follow may only follow: NUT lets an account force
    // a shutdown of every device only as `upsmon primary` or with
    // `actions = FSD`, and set or run anything only with `actions` and
    // `instcmds`.
    let followers = users.split("[monuser]").nth(1).unwrap();
    assert_eq!(
        followers, "\n    password = for-others\n    upsmon secondary\n",
        "the followers' account only follows"
    );
    let monitor = host.file("upsmon.conf").unwrap();
    assert!(monitor.contains("MONITOR ups@localhost 1 upsmon_local local-pw primary\n"));
    assert!(monitor.contains("POWERDOWNFLAG /etc/killpower\n"));
    assert!(monitor.contains("NOTIFYCMD /usr/sbin/upssched\n"));
    let timer = host.root.join("nut/zendiloos-timer");
    let sched = host.file("upssched.conf").unwrap();
    assert!(sched.contains(&format!("CMDSCRIPT {}\n", timer.display())));
    assert!(sched.contains("AT ONBATT * START-TIMER onbatt 300\n"));
    assert!(host.file("zendiloos-timer").unwrap().contains("upsmon -c fsd"));
    // The files hold passwords: for root and NUT's group only; the script runs.
    for name in ["nut.conf", "ups.conf", "upsd.conf", "upsd.users", "upsmon.conf", "upssched.conf"] {
        assert_eq!(host.mode(name), 0o640, "{name}");
    }
    assert_eq!(host.mode("zendiloos-timer"), 0o750);
    assert_eq!(host.file("zendiloos-simulated.dev"), None, "no simulated UPS");

    // The driver's unit cannot be started (nothing is plugged in); the rest goes on.
    assert_eq!(
        host.calls(),
        [
            "systemctl restart --no-block nut-driver-enumerator.service",
            "systemctl enable --no-reload nut-server.service nut-monitor.service",
            "systemctl show --property=NeedDaemonReload --value nut-server.service",
            "systemctl restart --no-block nut-driver@ups.service",
            "systemctl restart nut-server.service",
            "systemctl restart nut-monitor.service",
        ]
    );
}

#[tokio::test]
async fn another_devices_ups_needs_no_driver_and_no_server() {
    let host = Host::new(true, false);
    assert!(matches!(host.set(Some(config(server()))).await, Response::Done));
    assert_eq!(host.file("nut.conf").unwrap().lines().last(), Some("MODE=netclient"));
    assert!(!host.file("ups.conf").unwrap().contains("[ups]"));
    assert!(!host.file("upsd.users").unwrap().contains("password"));
    assert!(
        host.file("upsmon.conf")
            .unwrap()
            .contains("MONITOR ups@192.168.1.9:3493 1 monuser secret secondary\n")
    );
    assert_eq!(
        host.calls(),
        [
            "systemctl restart --no-block nut-driver-enumerator.service",
            "systemctl disable --no-reload --now nut-server.service",
            "systemctl enable --no-reload nut-monitor.service",
            "systemctl show --property=NeedDaemonReload --value nut-monitor.service",
            "systemctl restart nut-monitor.service",
        ]
    );
}

#[tokio::test]
async fn without_a_ups_nut_is_switched_off() {
    let host = Host::new(true, false);
    assert!(matches!(host.set(Some(config(UpsSource::Simulated))).await, Response::Done));
    assert!(host.file("zendiloos-simulated.dev").unwrap().starts_with("ups.status: OL\n"));
    assert!(host.file("upsd.users").unwrap().contains("actions = SET"));
    fs::write(host.root.join("calls.log"), "").unwrap();

    assert!(matches!(host.set(None).await, Response::Done));
    assert_eq!(host.file("nut.conf").unwrap().lines().last(), Some("MODE=none"));
    assert!(!host.file("ups.conf").unwrap().contains("[ups]"));
    assert!(!host.file("upsmon.conf").unwrap().contains("MONITOR"));
    assert_eq!(host.file("zendiloos-simulated.dev"), None, "the played UPS goes with its settings");
    assert_eq!(
        host.calls(),
        [
            "systemctl disable --no-reload --now nut-monitor.service nut-server.service",
            "systemctl show --property=NeedDaemonReload --value nut-server.service",
            "systemctl restart --no-block nut-driver-enumerator.service",
            "systemctl stop --no-block nut-driver@ups.service",
        ]
    );

    // Where NUT is not installed there is nothing to switch off.
    let bare = Host::new(false, false);
    assert!(matches!(bare.set(None).await, Response::Done));
    assert!(bare.calls().is_empty());
    assert_eq!(bare.file("nut.conf"), None);
}

#[tokio::test]
async fn settings_in_force_already_interrupt_nothing() {
    let host = Host::new(true, false);
    assert!(matches!(host.set(Some(config(usb()))).await, Response::Done));
    fs::write(host.root.join("calls.log"), "").unwrap();

    // The same again, as at every start of zendiloosd: only looked at.
    assert!(matches!(host.set(Some(config(usb()))).await, Response::Done));
    assert_eq!(
        host.calls(),
        ["systemctl is-active --quiet nut-server.service", "systemctl is-active --quiet nut-monitor.service",]
    );
    // Unless NUT does not run, as after someone stopped it: started again,
    // the driver too, which is not started anew for a section that stayed.
    fs::write(host.root.join("stopped"), "").unwrap();
    assert!(matches!(host.set(Some(config(usb()))).await, Response::Done));
    let calls = host.calls();
    assert!(calls.contains(&"systemctl restart nut-monitor.service".to_owned()), "{calls:?}");
    assert!(calls.contains(&"systemctl start --no-block nut-driver@ups.service".to_owned()), "{calls:?}");
    fs::remove_file(host.root.join("stopped")).unwrap();

    // Another rule for the shutdown that the driver has to know: started
    // anew, as its live reload would leave the old rule in force.
    fs::write(host.root.join("calls.log"), "").unwrap();
    let charge = UpsConfig { shutdown: UpsShutdown::ChargeBelow { percent: 40 }, ..config(usb()) };
    assert!(matches!(host.set(Some(charge.clone())).await, Response::Done));
    assert!(host.file("ups.conf").unwrap().contains("    ignorelb\n    override.battery.charge.low = 40\n"));
    let calls = host.calls();
    assert!(calls.contains(&"systemctl restart --no-block nut-driver@ups.service".to_owned()), "{calls:?}");
    // One the driver has nothing to do with: the monitor's alone.
    fs::write(host.root.join("calls.log"), "").unwrap();
    let cut = UpsConfig { cut_power: true, ..charge };
    assert!(matches!(host.set(Some(cut)).await, Response::Done));
    let calls = host.calls();
    assert!(calls.contains(&"systemctl start --no-block nut-driver@ups.service".to_owned()), "{calls:?}");
    assert!(calls.contains(&"systemctl restart nut-monitor.service".to_owned()), "{calls:?}");

    // No UPS, asked for twice: switched off once.
    assert!(matches!(host.set(None).await, Response::Done));
    fs::write(host.root.join("stopped"), "").unwrap();
    fs::write(host.root.join("calls.log"), "").unwrap();
    assert!(matches!(host.set(None).await, Response::Done));
    assert_eq!(host.calls(), ["systemctl is-active --quiet nut-monitor.service nut-server.service"]);
}

#[tokio::test]
async fn a_nut_set_up_by_hand_is_left_alone_until_a_ups_is_set_and_then_kept_beside() {
    let host = Host::new(true, false);
    let by_hand = "MODE=standalone\n";
    fs::write(host.root.join("nut/nut.conf"), by_hand).unwrap();
    fs::write(host.root.join("nut/ups.conf"), "[apc]\n  driver = apcsmart\n  port = /dev/ttyS0\n").unwrap();

    // No UPS in zendiloOS: not its NUT to switch off.
    assert!(matches!(host.set(None).await, Response::Done));
    assert_eq!(host.file("nut.conf").as_deref(), Some(by_hand));
    assert!(host.calls().is_empty());

    // A UPS set in zendiloOS takes the files; what they said stays beside them.
    assert!(matches!(host.set(Some(config(usb()))).await, Response::Done));
    assert!(host.file("ups.conf").unwrap().contains("driver = usbhid-ups"));
    assert_eq!(host.file("nut.conf.before-zendiloos").as_deref(), Some(by_hand));
    assert!(host.file("ups.conf.before-zendiloos").unwrap().contains("apcsmart"));
    assert_eq!(host.mode("ups.conf.before-zendiloos"), 0o640);
    assert_eq!(host.file("upsd.users.before-zendiloos"), None, "there was none");
    // Once only: zendiloOS's own files are not kept as what was before.
    assert!(matches!(host.set(Some(config(UpsSource::Simulated))).await, Response::Done));
    assert!(host.file("ups.conf.before-zendiloos").unwrap().contains("apcsmart"));
    // Now it is zendiloOS's to switch off.
    assert!(matches!(host.set(None).await, Response::Done));
    assert_eq!(host.file("nut.conf").unwrap().lines().last(), Some("MODE=none"));
}

/// A change NUT does not take (its monitor does not restart with the new
/// files) puts the files from before back, and NUT follows them again: what
/// runs is what the page still shows. The change fails as NUT did.
#[tokio::test]
async fn a_change_nut_does_not_take_puts_the_files_from_before_back() {
    let host = Host::new(true, false);
    assert!(matches!(host.set(Some(config(usb()))).await, Response::Done));
    let names = [
        "ups.conf",
        "nut.conf",
        "upsd.conf",
        "upsd.users",
        "upsmon.conf",
        "upssched.conf",
        "zendiloos-timer",
    ];
    let files = names.map(|name| host.file(name));
    let mode = host.mode("upsd.users");
    fs::write(host.root.join("fail-monitor"), "").unwrap();
    let before = host.calls().len();

    let answer = host.set(Some(config(server()))).await;

    let Response::Error { code, message } = answer else { panic!("taken: {answer:?}") };
    assert_eq!(code, ErrorCode::Failed);
    assert!(message.contains("upsmon failed"), "{message}");
    assert_eq!(names.map(|name| host.file(name)), files, "the files from before");
    assert_eq!(host.mode("upsd.users"), mode);
    let calls = host.calls()[before..].to_vec();
    assert_eq!(
        calls,
        [
            // The other device's UPS, which the monitor does not take.
            "systemctl restart --no-block nut-driver-enumerator.service",
            "systemctl disable --no-reload --now nut-server.service",
            "systemctl enable --no-reload nut-monitor.service",
            "systemctl show --property=NeedDaemonReload --value nut-monitor.service",
            "systemctl restart nut-monitor.service",
            // The UPS on USB again, as before.
            "systemctl restart --no-block nut-driver-enumerator.service",
            "systemctl enable --no-reload nut-server.service nut-monitor.service",
            "systemctl show --property=NeedDaemonReload --value nut-server.service",
            "systemctl restart --no-block nut-driver@ups.service",
            "systemctl restart nut-server.service",
            "systemctl restart nut-monitor.service",
        ]
    );
    // Asked again, it is taken.
    assert!(matches!(host.set(Some(config(server()))).await, Response::Done));
    assert_eq!(host.file("nut.conf").unwrap().lines().last(), Some("MODE=netclient"));
}

/// Two changes at once: one that NUT does not take puts back the files
/// from before it, never those of a change that came meanwhile, which
/// waits and is then in force.
#[tokio::test]
async fn a_change_that_comes_while_another_one_fails_waits_and_holds() {
    let host = Host::new(true, false);
    assert!(matches!(host.set(Some(config(usb()))).await, Response::Done));
    fs::write(host.root.join("slow-monitor"), "").unwrap();
    let other = UpsConfig { local_password: word("other-pw"), ..config(usb()) };

    let first = host.set(Some(config(server())));
    let second = async {
        while host.root.join("slow-monitor").exists() {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        host.set(Some(other)).await
    };
    let go_on = async {
        while host.root.join("slow-monitor").exists() {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        tokio::time::sleep(std::time::Duration::from_millis(700)).await;
        fs::write(host.root.join("go-on"), "").unwrap();
    };
    let (first, second, ()) = tokio::join!(first, second, go_on);

    let Response::Error { message, .. } = first else { panic!("taken: {first:?}") };
    assert!(message.contains("upsmon failed late"), "{message}");
    assert!(matches!(second, Response::Done), "{second:?}");
    assert_eq!(host.file("nut.conf").unwrap().lines().last(), Some("MODE=standalone"));
    assert!(host.file("upsd.users").unwrap().contains("other-pw"), "the change that came after holds");
}

/// Settings zendiloosd keeps already (after a configuration was restored,
/// the database says another UPS than NUT's files): should NUT not take
/// them, the files stay as the database describes them, and NUT is not
/// sent back to the files from before.
#[tokio::test]
async fn settings_kept_already_stay_written_when_nut_does_not_take_them() {
    let host = Host::new(true, false);
    assert!(matches!(host.set(Some(config(usb()))).await, Response::Done));
    fs::write(host.root.join("fail-monitor"), "").unwrap();
    let before = host.calls().len();

    let answer = host.set_kept(Some(config(server()))).await;

    let Response::Error { code, message } = answer else { panic!("taken: {answer:?}") };
    assert_eq!(code, ErrorCode::Failed);
    assert!(message.contains("upsmon failed"), "{message}");
    assert_eq!(host.file("nut.conf").unwrap().lines().last(), Some("MODE=netclient"), "as written");
    let calls = host.calls()[before..].to_vec();
    assert_eq!(calls.last().map(String::as_str), Some("systemctl restart nut-monitor.service"));
    assert!(!calls.iter().any(|call| call.contains("nut-server.service nut-monitor.service")), "{calls:?}");
}

#[tokio::test]
async fn what_is_missing_or_does_not_fit_writes_nothing() {
    let bare = Host::new(false, false);
    let refused = bare.set(Some(config(usb()))).await;
    assert!(
        matches!(&refused, Response::Error { message, .. } if message.contains("not installed")),
        "{refused:?}"
    );
    assert_eq!(bare.file("ups.conf"), None);

    let host = Host::new(true, false);
    let snmp = config(UpsSource::Snmp {
        address: UpsHost::parse("10.0.0.9").unwrap(),
        community: word("public"),
        version: SnmpVersion::V2c,
    });
    let refused = host.set(Some(snmp.clone())).await;
    assert!(
        matches!(&refused, Response::Error { message, .. } if message.contains("nut-snmp")),
        "{refused:?}"
    );
    // A UPS at another device cannot be told to cut its output.
    let refused = host.set(Some(UpsConfig { cut_power: true, ..config(server()) })).await;
    assert!(
        matches!(&refused, Response::Error { code: ErrorCode::Forbidden, message } if message.starts_with("refused: ")),
        "{refused:?}"
    );
    assert_eq!(host.file("ups.conf"), None);
    assert!(host.calls().is_empty());

    // With the driver there, SNMP is set up like any UPS of the NAS's own.
    let with_snmp = Host::new(true, true);
    assert!(matches!(with_snmp.set(Some(snmp)).await, Response::Done));
    assert!(with_snmp.file("ups.conf").unwrap().contains("driver = snmp-ups\n    port = 10.0.0.9\n"));
}

/// The scanner parses what any USB device plugged in says of itself, as
/// root: in a unit of its own that sees, of the system, the programs, the
/// kernel's file systems, the USB devices and udev's data, and nothing it
/// could read, write or talk to besides.
#[tokio::test]
async fn the_scanner_runs_in_a_sandbox_of_its_own_and_its_devices_come_back() {
    let host = Host::new(true, false);
    let found = host.agent.execute(&Request::ScanUps {}).await;
    let Response::UpsFound { devices } = found else { panic!("{found:?}") };
    assert_eq!(devices.len(), 1);
    assert_eq!(devices[0].driver, "usbhid-ups");
    assert_eq!(devices[0].product.as_deref(), Some("Ellipse ECO"));
    let scanner = host.root.join("nut-scanner").display().to_string();
    let system = host.root.join("system").display().to_string();
    let calls = host.calls();
    assert_eq!(calls.len(), 1, "one unit");
    let call = &calls[0];
    assert!(call.starts_with("systemd-run --wait --pipe --collect --quiet "), "the unit waited for");
    assert!(call.ends_with(&format!(" {scanner} -U -q")), "the scanner run");
    let mut wanted: Vec<String> = [
        "--property=CapabilityBoundingSet= ",
        "--property=NoNewPrivileges=yes ",
        "--property=ProtectSystem=strict ",
        "--property=ProtectHome=yes ",
        "--property=PrivateTmp=yes ",
        "--property=PrivatePIDs=yes ",
        "--property=DevicePolicy=closed ",
        "--property=DeviceAllow=char-usb_device rw ",
        "--property=RestrictAddressFamilies=AF_UNIX AF_NETLINK ",
        "--property=IPAddressDeny=any ",
        "--property=SystemCallFilter=@system-service --property=SystemCallFilter=~connect:EPERM ",
        "--property=BindReadOnlyPaths=-/etc/ld.so.cache -/etc/passwd -/etc/group -/etc/nsswitch.conf -/run/udev/data ",
        "--property=RuntimeMaxSec=50 ",
    ]
    .map(str::to_owned)
    .into();
    for hidden in ["etc", "run", "srv", "var", "volume1"] {
        wanted.push(format!("--property=TemporaryFileSystem={system}/{hidden}:ro "));
    }
    wanted.push(format!("--property=InaccessiblePaths=-{system}/swapfile "));
    for property in &wanted {
        assert!(call.contains(property.as_str()), "{property:?} missing");
    }
    for kept in ["usr", "lib", "proc", "sys", "dev", "tmp"] {
        assert!(!call.contains(&format!("={system}/{kept}:ro")), "{kept} is the unit's");
    }

    let bare = Host::new(false, false);
    assert!(matches!(bare.agent.execute(&Request::ScanUps {}).await, Response::Error { .. }));
}

/// A unit systemd does not start (a property this systemd does not know)
/// is a failure, not "no UPS found".
#[tokio::test]
async fn a_scanner_whose_unit_does_not_start_fails() {
    let host = Host::new(true, false);
    fs::write(
        host.root.join("systemd-run"),
        format!(
            "#!/bin/sh\necho \"systemd-run $*\" >> {}\necho 'Failed to start transient service unit: Unknown assignment' >&2\nexit 1\n",
            host.root.join("calls.log").display()
        ),
    )
    .unwrap();
    let failed = host.agent.execute(&Request::ScanUps {}).await;
    assert!(
        matches!(&failed, Response::Error { code: ErrorCode::Failed, message } if message.contains("Unknown assignment")),
        "{failed:?}"
    );
}
