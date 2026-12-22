//! Virtual machines against a fake host: `virsh`, `zfs`, `systemctl`,
//! `systemd-run` and `busctl` (systemd-networkd's view of the host's links)
//! replaced by scripts that record their arguments and keep what they made
//! as files, the units, `/proc`, `/sys`, the volumes and the consoles'
//! folder in a temporary directory.

use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};

use tempfile::TempDir;
use zendiloos_agent::config::Tools;
use zendiloos_agent::{DevicePaths, Erasable, ErasePolicy, HostPaths, Operations, Paths, VmPaths};
use zendiloos_agent_proto::{
    ErrorCode, InterfaceName, MacAddress, PoolName, Request, Response, Role, ShareLocation, ShareName,
    SharePath, VM_IMAGE_UPLOAD_MAX, VmAction, VmBoot, VmCpus, VmDevices, VmDisk, VmDiskBus, VmDiskSize,
    VmDiskSlot, VmDrive, VmDriveSlot, VmFirmware, VmId, VmImageFile, VmImageId, VmIsoSource, VmMemory,
    VmNetwork, VmNic, VmNicModel, VmNicSlot, VmOs, VmSpec, VmStorage, VmUuid, VolumeNumber,
};

const ID: &str = "0a1b2c3d4e5f";
const IMAGE: &str = "00000000000a";

struct Host {
    _dir: TempDir,
    root: PathBuf,
    operations: Operations,
}

impl Host {
    fn path(&self, relative: &str) -> PathBuf {
        self.root.join(relative)
    }

    fn calls(&self) -> Vec<String> {
        let log = fs::read_to_string(self.path("calls.log")).unwrap_or_default();
        log.lines().map(|line| line.replace(&self.root.display().to_string(), "")).collect()
    }

    /// The calls since `from`.
    fn calls_since(&self, from: usize) -> Vec<String> {
        self.calls().split_off(from)
    }

    async fn run(&self, request: Request) -> Response {
        self.operations.execute(&request).await
    }

    /// What libvirt's fake says the domain does.
    fn state(&self) -> String {
        fs::read_to_string(self.path(&format!("state/zendiloos-{ID}"))).unwrap_or_default().trim().to_owned()
    }

    /// The zvols there are, by name: `tank/zendiloos.vms/<id>-disk0`.
    fn zvols(&self) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(self.path("state/zvols"))
            .map(|entries| {
                entries.flatten().map(|e| e.file_name().to_string_lossy().replace('+', "/")).collect()
            })
            .unwrap_or_default();
        names.sort();
        names
    }

    fn put_image(&self, image: &str) {
        fs::create_dir_all(self.path("volume1/@vms/isos")).unwrap();
        fs::write(self.path(&format!("volume1/@vms/isos/{image}.iso")), "iso").unwrap();
    }
}

fn script(root: &Path, name: &str, body: &str) -> PathBuf {
    let path = root.join(name);
    let log = root.join("calls.log");
    fs::write(&path, format!("#!/bin/sh\necho {name} \"$@\" >> {}\n{body}\n", log.display())).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    path
}

/// The pools `tank` (volume 1) and `cold` (volume 2), zendiloOS's; libvirt
/// and QEMU installed unless `installed` is false. systemd-networkd knows
/// the host's links: a bridge `br0`, a card `enp1s0`, a bridge `vms0` it
/// does not describe, a bond `bond0`, a VLAN `enp1s0.10`, a `veth` and the
/// internal network `vmnet0`, which zendiloOS's files make a bridge
/// without members or an address.
fn host(installed: bool) -> Host {
    let dir = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    for sub in ["units", "iommu", "state/zvols", "volume1/media/isos", "network"] {
        fs::create_dir_all(root.join(sub)).unwrap();
    }
    fs::write(root.join("kvm"), "").unwrap();
    fs::write(root.join("cpuinfo"), "processor : 0\nflags : fpu vmx\nprocessor : 1\nflags : fpu vmx\n")
        .unwrap();
    fs::write(root.join("meminfo"), "MemTotal:        2027168 kB\n").unwrap();
    fs::write(root.join("volume1/media/isos/debian.iso"), "iso").unwrap();
    let state = root.join("state");
    // Domains defined are files in state/ holding what they do; zvols are
    // files in state/zvols holding their size.
    let virsh = script(
        &root,
        "virsh",
        &format!(
            "state={state}\nshift 2\n\
             case \"$1\" in\n\
             domstate) if [ -f \"$state/$2\" ]; then cat \"$state/$2\"; else \
                       echo \"error: failed to get domain '$2'\" >&2; exit 1; fi ;;\n\
             dumpxml) eval last=\\${{$#}}; cat \"$state/xml.$last\" ;;\n\
             define) name=$(sed -n 's/.*<name>\\(.*\\)<\\/name>.*/\\1/p' \"$3\"); cp \"$3\" \"$state/xml.$name\"; \
                     uuid=$(sed -n 's/.*<uuid>\\(.*\\)<\\/uuid>.*/\\1/p' \"$3\"); \
                     if [ -f \"$state/$name\" ]; then [ \"$uuid\" = \"$(cat \"$state/uuid.$name\")\" ] || \
                       {{ echo \"error: operation failed: domain '$name' already exists with uuid $(cat \"$state/uuid.$name\")\" >&2; exit 1; }}; \
                     else echo 'shut off' > \"$state/$name\"; echo ${{uuid:-8b45cec4-586f-4885-973a-9e24c63b82fe}} > \"$state/uuid.$name\"; fi ;;\n\
             domuuid) cat \"$state/uuid.$2\" ;;\n\
             undefine) eval last=\\${{$#}}; rm \"$state/$last\" \"$state/uuid.$last\" ;;\n\
             list) if [ \"$3\" = --name ]; then for f in \"$state\"/zendiloos-*; do [ -e \"$f\" ] && basename \"$f\"; done; exit 0; fi\n\
                   printf ' Id   Name                     State\\n----------------------------------------\\n'\n\
                   for f in \"$state\"/zendiloos-*; do [ -e \"$f\" ] && printf ' -    %s   %s\\n' \"$(basename \"$f\")\" \"$(cat \"$f\")\"; done\n\
                   printf ' 3    win10                    running\\n' ;;\n\
             start) grep -q running \"$state/$2\" && {{ echo 'error: Requested operation is not valid: domain is already active' >&2; exit 1; }}; echo running > \"$state/$2\" ;;\n\
             destroy) [ -f \"$state/$2\" ] && echo 'shut off' > \"$state/$2\" ;;\n\
             shutdown) echo 'shut off' > \"$state/$4\" ;;\n\
             domstats) printf \"Domain: 'win10'\\n  cpu.time=1\\n\\nDomain: 'zendiloos-{ID}'\\n  cpu.time=2\\n\" ;;\n\
             esac",
            state = state.display()
        ),
    );
    // Datasets are files state/vms.<pool>; zvols files in state/zvols
    // named by the zvol with + for /, holding their size.
    let zfs = script(
        &root,
        "zfs",
        &format!(
            "state={state}\neval last=\\${{$#}}\nzv=\"$state/zvols/$(echo \"$last\" | tr / +)\"\n\
             missing() {{ echo \"cannot open '$last': dataset does not exist\" >&2; exit 1; }}\n\
             case \"$*\" in\n\
             *'-s local -d 0'*) echo 1 ;;\n\
             'get -H -o value zendiloos:volume tank') echo 1 ;;\n\
             'get -H -o value zendiloos:volume cold') echo 2 ;;\n\
             'list -H -o name tank'|'list -H -o name cold') [ -f \"$state/exported.$last\" ] && missing; exit 0 ;;\n\
             'list -H -o name -d 1 '*) echo \"$last\"; if [ -f \"$state/vms.$last\" ]; then echo \"$last/zendiloos.vms\"; fi ;;\n\
             'list -H -o name -t volume -r '*) for f in \"$state/zvols/${{last%%/*}}+\"*; do [ -e \"$f\" ] && basename \"$f\" | tr + /; done; true ;;\n\
             'list -H -o name '*/zendiloos.vms) test -f \"$state/vms.${{last%%/*}}\" || missing ;;\n\
             'list -H -o name '*/zendiloos.vms/*) [ -f \"$state/exported.${{last%%/*}}\" ] && missing; test -f \"$zv\" || missing ;;\n\
             'list -H -p -r -t '*) for d in \"$@\"; do last=${{d%%/*}}; [ -f \"$state/exported.$last\" ] && missing; done ;;\n\
             esac\n\
             case \"$*\" in\n\
             'list -H -p -r -t snapshot '*) for d in \"$@\"; do case \"$d\" in */zendiloos.vms) echo \"snapshots of $d\" ;; esac; done ;;\n\
             'list -H -p -r -t filesystem,volume '*) for d in \"$@\"; do case \"$d\" in */zendiloos.vms) \
                 printf '%s\\tfilesystem\\t4096\\t1024\\t1024\\t1000000\\t-\\n' \"$d\"; \
                 for f in \"$state/zvols/${{d%%/*}}+\"*; do [ -e \"$f\" ] && printf '%s\\tvolume\\t2048\\t2048\\t2048\\t1000000\\t%s\\n' \"$(basename \"$f\" | tr + /)\" \"$(cat \"$f\")\"; done ;; esac; done ;;\n\
             'get -H -p -o value volsize '*) if [ -f \"$zv\" ]; then cat \"$zv\"; else missing; fi ;;\n\
             'create -s -V '*) echo $(( ${{4%G}} * 1073741824 )) > \"$zv\" ;;\n\
             create*zendiloos.vms) touch \"$state/vms.${{last%%/*}}\" ;;\n\
             'set volsize='*) v=${{2#volsize=}}; echo $(( ${{v%G}} * 1073741824 )) > \"$zv\" ;;\n\
             'destroy '*/zendiloos.vms/*) rm \"$zv\" ;;\n\
             'destroy '*/zendiloos.vms) rm \"$state/vms.${{last%%/*}}\" ;;\n\
             esac",
            state = state.display()
        ),
    );
    let systemd_run = script(
        &root,
        "systemd-run",
        &format!(
            "eval last=\\${{$#}}\n\
             case \"$*\" in\n\
             *copy-vm-iso*) echo '{{\"progress\":{{\"step\":\"copying_iso\",\"percent\":40}}}}'; echo '{{\"done\":{{\"bytes\":3}}}}' ;;\n\
             *receive-vm-image*) cat > {root}/received; n=$(wc -c < {root}/received); echo \"{{\\\"done\\\":{{\\\"bytes\\\":$n}}}}\" ;;\n\
             *'rm --force'*) rm -f \"$last\" ;;\n\
             esac",
            root = root.display()
        ),
    );
    let link = |index: u8, kind: Option<&str>, kind_of_type: &str| {
        let kind = kind.map(|kind| format!(",\\\"Kind\\\":\\\"{kind}\\\"")).unwrap_or_default();
        format!(
            "*'DescribeLink i {index}') echo '{{\"type\":\"s\",\"data\":[\"{{\\\"Index\\\":{index}{kind},\\\"Type\\\":\\\"{kind_of_type}\\\"}}\"]}}' ;;\n"
        )
    };
    let busctl = script(
        &root,
        "busctl",
        &format!(
            "case \"$*\" in\n\
             *'GetLinkByName s br0') echo 'io 5 \"/org/freedesktop/network1/link/_35\"' ;;\n\
             *'GetLinkByName s enp1s0') echo 'io 2 \"/org/freedesktop/network1/link/_32\"' ;;\n\
             *'GetLinkByName s vms0') echo 'io 6 \"/org/freedesktop/network1/link/_36\"' ;;\n\
             *'GetLinkByName s bond0') echo 'io 7 \"/org/freedesktop/network1/link/_37\"' ;;\n\
             *'GetLinkByName s enp1s0.10') echo 'io 8 \"/org/freedesktop/network1/link/_38\"' ;;\n\
             *'GetLinkByName s veth1a2b') echo 'io 9 \"/org/freedesktop/network1/link/_39\"' ;;\n\
             *'GetLinkByName s vmnet0') echo 'io 10 \"/org/freedesktop/network1/link/_310\"' ;;\n\
             {}{}{}{}{}{}\
             *) exit 1 ;;\n\
             esac",
            link(5, Some("bridge"), "bridge"),
            link(2, None, "ether"),
            link(7, Some("bond"), "ether"),
            link(8, Some("vlan"), "ether"),
            link(9, Some("veth"), "ether"),
            link(10, Some("bridge"), "bridge"),
        ),
    );
    // vmnet0: a bridge of zendiloOS's without members or an address.
    fs::write(root.join("network/05-zendiloos-vmnet0.netdev"), "[NetDev]\nName=vmnet0\nKind=bridge\n")
        .unwrap();
    fs::write(
        root.join("network/05-zendiloos-vmnet0.network"),
        "[Match]\nName=vmnet0\n\n[Network]\nDHCP=no\nIPv6AcceptRA=no\nLinkLocalAddressing=no\n",
    )
    .unwrap();
    fs::write(root.join("network/05-zendiloos-br0.netdev"), "[NetDev]\nName=br0\nKind=bridge\n").unwrap();
    fs::write(root.join("network/05-zendiloos-enp1s0.network"), "[Network]\nBridge=br0\n").unwrap();
    let _ = (virsh, busctl, zfs, systemd_run, script(&root, "zpool", ""), script(&root, "systemctl", ""));
    if installed {
        for name in ["libvirtd", "qemu-system-x86_64", "swtpm"] {
            fs::write(root.join(name), "").unwrap();
        }
    }
    let operations = operations_at(&root, installed);
    Host { _dir: dir, root, operations }
}

/// The agent on the fake host at `root`: another one, as after a restart.
fn operations_at(root: &Path, installed: bool) -> Operations {
    let root = root.to_path_buf();
    let mut tools = Tools {
        virsh: root.join("virsh"),
        busctl: root.join("busctl"),
        zfs: root.join("zfs"),
        zpool: root.join("zpool"),
        systemctl: root.join("systemctl"),
        systemd_run: root.join("systemd-run"),
        libvirtd: root.join("libvirtd"),
        qemu: root.join("qemu-system-x86_64"),
        swtpm: root.join("swtpm"),
        virt_fw_vars: root.join("no-virt-fw-vars"),
        systemd_tmpfiles: PathBuf::from("/usr/bin/systemd-tmpfiles"),
        rm: PathBuf::from("/bin/rm"),
        ..Tools::default()
    };
    if !installed {
        tools.virsh = root.join("no-virsh");
    }
    let paths = Paths {
        host: HostPaths {
            units: root.join("units"),
            volumes: root.clone(),
            agent: PathBuf::from("/usr/libexec/zendiloos/zendiloos-agent"),
            share_mounts: false,
            ..HostPaths::default()
        },
        vms: VmPaths {
            kvm: root.join("kvm"),
            cpuinfo: root.join("cpuinfo"),
            meminfo: root.join("meminfo"),
            devices: DevicePaths {
                usb: root.join("sys/bus/usb/devices"),
                pci: root.join("sys/bus/pci/devices"),
                iommu_groups: root.join("iommu"),
                cmdline: root.join("cmdline"),
                pci_ids: root.join("pci.ids"),
                ups_conf: root.join("ups.conf"),
                udev: root.join("udev"),
            },
            firmware: root.join("firmware"),
            own_firmware: root.join("etc-firmware"),
            variables: root.join("variables"),
            certificates: root.join("certs"),
            nvram: root.join("nvram"),
            swtpm: root.join("swtpm-state"),
            transient: root.join("transient"),
            passwd: root.join("passwd"),
            domains: root.join("domains"),
            consoles: root.join("consoles"),
            tmpfiles: root.join("tmpfiles.d/zendiloos-vms.conf"),
            apparmor: root.join("apparmor/abstractions/libvirt-qemu.d/zendiloos-consoles"),
            zvols: PathBuf::from("/dev/zvol"),
            network: root.join("network"),
            internal: root.join("internal-networks.nft"),
            user_network: root.join("passt.nft"),
            routes: root.join("route"),
            routes6: root.join("ipv6_route"),
            libvirt_autostart: root.join("libvirt-autostart"),
            boot_id: root.join("boot_id"),
            started: root.join("started"),
        },
        ..Paths::default()
    };
    Operations::with_paths(Role::System, &tools, Erasable::Policy(ErasePolicy::None), paths).unwrap()
}

fn pool() -> PoolName {
    PoolName::parse("tank").unwrap()
}

fn volume() -> VolumeNumber {
    VolumeNumber::new(1).unwrap()
}

fn tank() -> VmStorage {
    VmStorage { pool: pool(), volume: volume() }
}

/// The second location.
fn cold() -> VmStorage {
    VmStorage { pool: PoolName::parse("cold").unwrap(), volume: VolumeNumber::new(2).unwrap() }
}

fn id() -> VmId {
    VmId::parse(ID).unwrap()
}

fn image() -> VmImageId {
    VmImageId::parse(IMAGE).unwrap()
}

fn disk(slot: u8, gib: u32) -> VmDisk {
    disk_on(slot, gib, tank())
}

fn disk_on(slot: u8, gib: u32, location: VmStorage) -> VmDisk {
    VmDisk {
        slot: VmDiskSlot::new(slot).unwrap(),
        size: VmDiskSize::new(gib).unwrap(),
        bus: VmDiskBus::Virtio,
        location,
    }
}

fn nic(slot: u8, network: VmNetwork) -> VmNic {
    VmNic {
        slot: VmNicSlot::new(slot).unwrap(),
        model: VmNicModel::Virtio,
        network,
        mac: MacAddress::parse(&format!("52:54:00:00:00:0{slot}")).unwrap(),
    }
}

fn bridge(name: &str) -> VmNetwork {
    VmNetwork::Bridge { bridge: InterfaceName::parse(name).unwrap() }
}

fn drive(slot: u8, image: Option<VmImageId>) -> VmDrive {
    VmDrive { slot: VmDriveSlot::new(slot).unwrap(), image }
}

/// One disk of 1 GiB, a passt card and an empty drive, booted from the
/// disk; or other devices.
fn devices() -> VmDevices {
    VmDevices {
        disks: vec![disk(0, 1)],
        nics: vec![nic(0, VmNetwork::User)],
        drives: vec![drive(0, None)],
        boot: vec![VmBoot::Disk(VmDiskSlot::new(0).unwrap())],
        ..VmDevices::default()
    }
}

fn spec_with(devices: VmDevices, autostart: bool) -> VmSpec {
    VmSpec::new(
        id(),
        VmOs::Linux,
        VmCpus::new(1).unwrap(),
        VmMemory::new(256).unwrap(),
        VmFirmware::Uefi,
        devices,
        autostart,
        volume(),
    )
    .unwrap()
}

fn spec() -> VmSpec {
    spec_with(devices(), false)
}

fn refused(response: Response, code: ErrorCode, says: &str) {
    match response {
        Response::Error { code: got, message } => {
            assert_eq!(got, code, "{message}");
            assert!(message.contains(says), "{message:?} does not say {says:?}");
        }
        other => panic!("not refused: {other:?}"),
    }
}

async fn set_up(host: &Host) {
    assert_eq!(host.run(Request::EnableVms { pool: pool(), volume: volume() }).await, Response::Done);
    // The dataset's mount, which the fake does not make.
    fs::create_dir_all(host.path("volume1/@vms")).unwrap();
}

/// The second location, on `cold`.
async fn add_cold(host: &Host) {
    let location = cold();
    assert_eq!(
        host.run(Request::EnableVms { pool: location.pool, volume: location.volume }).await,
        Response::Done
    );
    fs::create_dir_all(host.path("volume2/@vms")).unwrap();
}

#[tokio::test]
async fn the_machine_says_what_it_offers() {
    let host = host(true);
    let Response::VmHost {
        architecture,
        kvm,
        cpu_virtualization,
        iommu,
        installed,
        cores,
        memory_bytes,
        locations,
        swtpm,
        secure_boot,
        secure_boot_2023,
    } = host.run(Request::VmHost {}).await
    else {
        panic!("no facts")
    };
    assert_eq!(architecture, zendiloos_agent_proto::ARCHITECTURE);
    assert!(kvm && installed && !iommu);
    assert!(swtpm && !secure_boot && !secure_boot_2023, "swtpm there, no OVMF with Microsoft's keys");
    assert_eq!(cpu_virtualization.as_deref(), Some("vmx"));
    assert_eq!((cores, memory_bytes), (2, 2_027_168 * 1024));
    assert!(locations.is_empty());

    add_cold(&host).await;
    set_up(&host).await;
    let Response::VmHost { locations, .. } = host.run(Request::VmHost {}).await else { panic!("no facts") };
    assert_eq!(locations, [tank(), cold()], "by volume");
}

#[tokio::test]
async fn the_storage_goes_on_a_pool_and_libvirt_follows_it() {
    let host = host(true);
    set_up(&host).await;
    let calls = host.calls();
    let at = |wanted: &str| {
        calls.iter().position(|call| call == wanted).unwrap_or_else(|| panic!("{wanted}: {calls:?}"))
    };
    at("zfs create -o mountpoint=legacy -o setuid=off -o devices=off -o exec=off tank/zendiloos.vms");
    let enabled = at("systemctl start volume1-\\x40vms.mount");
    assert!(enabled < at("systemctl enable --now virtlogd.socket"));
    assert!(at("systemctl enable --now virtlogd.socket") < at("systemctl enable --now libvirtd.socket"));
    assert!(at("systemctl enable libvirtd.service") < at("systemctl restart libvirtd.service"));
    assert!(
        calls.iter().any(|call| call.starts_with("systemd-run")
            && call.contains("--create /tmpfiles.d/zendiloos-vms.conf"))
    );
    let unit = fs::read_to_string(host.path("units/volume1-\\x40vms.mount")).unwrap();
    assert!(unit.contains("What=tank/zendiloos.vms\nWhere=/volume1/@vms\nType=zfs\n"), "{unit}");
    assert!(unit.contains("Before=libvirtd.service"), "{unit}");
    // libvirt is not bound to it: without this pool, the VMs on others run.
    let drop_in = host.path("units/libvirtd.service.d/zendiloos.conf");
    assert!(!drop_in.exists());
    let tmpfiles = fs::read_to_string(host.path("tmpfiles.d/zendiloos-vms.conf")).unwrap();
    assert!(tmpfiles.contains("consoles 2770 libvirt-qemu root -"), "{tmpfiles}");
    let apparmor =
        fs::read_to_string(host.path("apparmor/abstractions/libvirt-qemu.d/zendiloos-consoles")).unwrap();
    assert!(apparmor.contains("/consoles/ r,"), "no leave to look into the consoles' folder");
    // Each VM's profile names its own socket: no QEMU uses another's console.
    assert!(!apparmor.contains(".vnc"), "every QEMU may use every console");
    // What cards through passt reach is in force before any VM runs.
    assert!(host.path("passt.nft").exists());
    assert!(
        at("systemctl reload-or-restart zendiloos-passt.service") < at("systemctl restart libvirtd.service")
    );
    // No network of libvirt's is ever started or defined.
    assert!(!calls.iter().any(|call| call.contains("net-") || call.contains("nwfilter")), "{calls:?}");

    // A pool with the VMs on it is not destroyed.
    let destroy = host.run(Request::DestroyPool { name: pool(), volume: volume() }).await;
    refused(destroy, ErrorCode::Forbidden, "virtual machines' storage lies on this pool");

    // A second location, on another pool: neither pool is destroyed. The
    // drop-in earlier versions wrote goes.
    fs::create_dir_all(drop_in.parent().unwrap()).unwrap();
    fs::write(&drop_in, "[Unit]\nRequiresMountsFor=/volume1/@vms\n").unwrap();
    add_cold(&host).await;
    assert!(!drop_in.exists());
    let unit = fs::read_to_string(host.path("units/volume2-\\x40vms.mount")).unwrap();
    assert!(unit.contains("What=cold/zendiloos.vms\nWhere=/volume2/@vms\n"), "{unit}");
    for location in [tank(), cold()] {
        let destroy = host.run(Request::DestroyPool { name: location.pool, volume: location.volume }).await;
        refused(destroy, ErrorCode::Forbidden, "virtual machines' storage lies on this pool");
    }
    // Set up again is no failure.
    assert_eq!(host.run(Request::EnableVms { pool: pool(), volume: volume() }).await, Response::Done);
    // A pool not zendiloOS's holds none.
    let foreign =
        Request::EnableVms { pool: PoolName::parse("other").unwrap(), volume: VolumeNumber::new(3).unwrap() };
    assert!(matches!(host.run(foreign).await, Response::Error { .. }));
    // Two units naming one pool are a hand's work: neither counts.
    fs::write(host.path("units/volume4-\\x40vms.mount"), "[Mount]\nWhat=cold/zendiloos.vms\n").unwrap();
    let Response::VmHost { locations, .. } = host.run(Request::VmHost {}).await else { panic!("no facts") };
    assert_eq!(locations, [tank()]);
}

#[tokio::test]
async fn a_location_goes_only_once_empty_and_libvirt_stops_waiting_for_it_first() {
    let host = host(true);
    set_up(&host).await;
    add_cold(&host).await;
    let remove = |location: VmStorage| Request::DisableVms { pool: location.pool, volume: location.volume };

    // A VM's disk on it keeps it.
    let on_cold = VmDevices { disks: vec![disk_on(0, 1, cold())], ..devices() };
    assert_eq!(host.run(Request::DefineVm { spec: spec_with(on_cold, false) }).await, Response::Done);
    let from = host.calls().len();
    refused(host.run(remove(cold())).await, ErrorCode::Forbidden, &format!("cold/zendiloos.vms/{ID}-disk0"));
    assert!(!host.calls_since(from).iter().any(|call| call.contains("stop ") || call.contains("destroy")));
    assert_eq!(host.run(Request::DeleteVm { id: id() }).await, Response::Done);

    // So does an image in its library.
    fs::create_dir_all(host.path("volume2/@vms/isos")).unwrap();
    fs::write(host.path(&format!("volume2/@vms/isos/{IMAGE}.iso")), "iso").unwrap();
    refused(host.run(remove(cold())).await, ErrorCode::Forbidden, "holds 1 images");
    fs::remove_file(host.path(&format!("volume2/@vms/isos/{IMAGE}.iso"))).unwrap();
    // A file the library left half written is none.
    fs::write(host.path(&format!("volume2/@vms/isos/.{IMAGE}.iso.part")), "is").unwrap();

    // Bound to it by an earlier version, libvirt would stop with its mount.
    let drop_in = host.path("units/libvirtd.service.d/zendiloos.conf");
    fs::create_dir_all(drop_in.parent().unwrap()).unwrap();
    fs::write(&drop_in, "[Unit]\nRequiresMountsFor=/volume2/@vms\n").unwrap();
    let from = host.calls().len();
    assert_eq!(host.run(remove(cold())).await, Response::Done);
    let calls = host.calls_since(from);
    let at = |wanted: &str| {
        calls.iter().position(|call| call == wanted).unwrap_or_else(|| panic!("{wanted}: {calls:?}"))
    };
    let reloaded = at("systemctl daemon-reload");
    let stopped = at("systemctl stop volume2-\\x40vms.mount");
    let destroyed = at("zfs destroy cold/zendiloos.vms");
    let disabled = at("systemctl disable --no-reload --now volume2-\\x40vms.mount");
    assert!(reloaded < stopped && stopped < destroyed && destroyed < disabled, "{calls:?}");
    assert!(!host.path("units/volume2-\\x40vms.mount").exists());
    assert!(!drop_in.exists());
    refused(host.run(remove(cold())).await, ErrorCode::Forbidden, "no location");

    // The last one too.
    assert_eq!(host.run(remove(tank())).await, Response::Done);
    let Response::VmHost { locations, .. } = host.run(Request::VmHost {}).await else { panic!("no facts") };
    assert!(locations.is_empty());
}

#[tokio::test]
async fn a_busy_location_stays() {
    let host = host(true);
    set_up(&host).await;
    add_cold(&host).await;
    // The mount is in use: systemctl fails to stop it.
    let systemctl = host.path("systemctl");
    let text = fs::read_to_string(&systemctl).unwrap();
    fs::write(&systemctl, format!("{text}\ncase \"$*\" in 'stop volume2-'*) exit 1 ;; esac\n")).unwrap();
    let location = cold();
    let refusal = host.run(Request::DisableVms { pool: location.pool, volume: location.volume }).await;
    assert!(matches!(refusal, Response::Error { .. }), "{refusal:?}");
    assert!(host.path("units/volume2-\\x40vms.mount").exists());
    assert!(host.zvols().is_empty() && host.path("state/vms.cold").exists(), "nothing destroyed");
}

#[tokio::test]
async fn nothing_is_set_up_before_libvirt_is_installed() {
    let host = host(false);
    let refusal = host.run(Request::EnableVms { pool: pool(), volume: volume() }).await;
    refused(refusal, ErrorCode::Forbidden, "not installed");
    let Response::VmStates { virsh_list } = host.run(Request::VmStates {}).await else { panic!("no states") };
    assert!(virsh_list.is_empty());
    let Response::VmStats { domstats } = host.run(Request::VmStats {}).await else { panic!("no stats") };
    assert!(domstats.is_empty());
}

#[tokio::test]
async fn a_vm_gets_its_sparse_zvols_and_a_domain_of_its_own() {
    let host = host(true);
    let define = |spec: VmSpec| Request::DefineVm { spec };
    refused(host.run(define(spec())).await, ErrorCode::Forbidden, "not set up");
    set_up(&host).await;

    let with_image = VmDevices { drives: vec![drive(0, Some(image()))], ..devices() };
    refused(
        host.run(define(spec_with(with_image.clone(), false))).await,
        ErrorCode::Forbidden,
        "not in the library",
    );
    // The host's links, asked of systemd-networkd: a card is no bridge,
    // nor is a link it does not know.
    for other in ["enp1s0", "br7"] {
        let card = VmDevices { nics: vec![nic(0, bridge(other))], ..devices() };
        refused(host.run(define(spec_with(card, false))).await, ErrorCode::Forbidden, "no bridge");
    }
    assert!(!host.calls().iter().any(|call| call.starts_with("zfs create -s")), "nothing made for a refusal");
    let asked = host.calls();
    assert!(
        asked.iter().any(|call| call.ends_with("org.freedesktop.network1.Manager GetLinkByName s enp1s0"))
            && asked.iter().any(
                |call| call.starts_with("busctl --json=short call") && call.ends_with("DescribeLink i 2")
            ),
        "{asked:?}"
    );

    host.put_image(IMAGE);
    let two = VmDevices {
        disks: vec![disk(0, 1), disk(1, 4)],
        nics: vec![nic(0, VmNetwork::User), nic(1, bridge("br0"))],
        ..with_image
    };
    assert_eq!(host.run(define(spec_with(two, true))).await, Response::Done);
    let calls = host.calls();
    for wanted in [
        format!("zfs create -s -V 1G -o volmode=dev tank/zendiloos.vms/{ID}-disk0"),
        format!("zfs create -s -V 4G -o volmode=dev tank/zendiloos.vms/{ID}-disk1"),
        format!("virsh --connect qemu:///system define --validate /domains/zendiloos-{ID}.xml.new"),
    ] {
        assert!(calls.contains(&wanted), "{wanted}: {calls:?}");
    }
    // It starts with the machine through the agent, never libvirt's own autostart.
    assert!(host.path(&format!("domains/zendiloos-{ID}.autostart")).exists());
    assert!(!calls.iter().any(|call| call.contains(" autostart ")), "libvirt's own autostart was asked for");
    assert_eq!(
        host.zvols(),
        [format!("tank/zendiloos.vms/{ID}-disk0"), format!("tank/zendiloos.vms/{ID}-disk1")]
    );
    let xml = fs::read_to_string(host.path(&format!("domains/zendiloos-{ID}.xml"))).unwrap();
    assert!(!host.path(&format!("domains/zendiloos-{ID}.xml.new")).exists());
    for part in [
        format!("<source dev='/dev/zvol/tank/zendiloos.vms/{ID}-disk1'/>"),
        format!("<source file='{}/volume1/@vms/isos/{IMAGE}.iso'/>", host.root.display()),
        "<source bridge='br0'/>".into(),
        "<mac address='52:54:00:00:00:01'/>".into(),
        format!("consoles/{ID}.vnc'/>"),
    ] {
        assert!(xml.contains(&part), "{part} missing in {xml}");
    }

    refused(host.run(define(spec())).await, ErrorCode::Conflict, "taken");

    assert_eq!(host.run(Request::SetVmAutostart { id: id(), autostart: false }).await, Response::Done);
    assert!(!host.path(&format!("domains/zendiloos-{ID}.autostart")).exists());
    // libvirt's own autostart, as an older version left it on, goes off.
    fs::create_dir_all(host.path("libvirt-autostart")).unwrap();
    fs::write(host.path(&format!("libvirt-autostart/zendiloos-{ID}.xml")), "").unwrap();
    assert_eq!(host.run(Request::SetVmAutostart { id: id(), autostart: true }).await, Response::Done);
    assert!(host.path(&format!("domains/zendiloos-{ID}.autostart")).exists());
    assert_eq!(
        host.calls().last().unwrap(),
        &format!("virsh --connect qemu:///system autostart --disable zendiloos-{ID}")
    );
}

#[tokio::test]
async fn a_vm_that_is_off_changes_its_hardware_and_disks_only_grow() {
    let host = host(true);
    set_up(&host).await;
    let two = VmDevices { disks: vec![disk(0, 1), disk(1, 4)], ..devices() };
    assert_eq!(host.run(Request::DefineVm { spec: spec_with(two, false) }).await, Response::Done);
    let slot = |n| VmDiskSlot::new(n).unwrap();

    // disk0 grown, disk1 removed, disk2 added, and two cards.
    let changed = VmDevices {
        disks: vec![disk(0, 3), disk(2, 5)],
        nics: vec![nic(0, VmNetwork::User), nic(1, bridge("br0"))],
        boot: vec![VmBoot::Disk(slot(2)), VmBoot::Disk(slot(0))],
        ..devices()
    };
    let from = host.calls().len();
    let update = |devices: VmDevices, remove: Vec<VmDiskSlot>| Request::UpdateVm {
        spec: spec_with(devices, false),
        remove,
    };
    assert_eq!(host.run(update(changed.clone(), vec![slot(1)])).await, Response::Done);
    let calls = host.calls_since(from);
    let at = |wanted: &str| {
        calls.iter().position(|call| call == wanted).unwrap_or_else(|| panic!("{wanted}: {calls:?}"))
    };
    let grown = at(&format!("zfs set volsize=3G tank/zendiloos.vms/{ID}-disk0"));
    let made = at(&format!("zfs create -s -V 5G -o volmode=dev tank/zendiloos.vms/{ID}-disk2"));
    let defined =
        at(&format!("virsh --connect qemu:///system define --validate /domains/zendiloos-{ID}.xml.new"));
    let removed = at(&format!("zfs destroy -r tank/zendiloos.vms/{ID}-disk1"));
    assert!(grown < defined && made < defined && defined < removed, "not in this order");
    assert!(!host.path(&format!("domains/zendiloos-{ID}.autostart")).exists());
    assert_eq!(
        host.zvols(),
        [format!("tank/zendiloos.vms/{ID}-disk0"), format!("tank/zendiloos.vms/{ID}-disk2")]
    );
    let xml = fs::read_to_string(host.path(&format!("domains/zendiloos-{ID}.xml"))).unwrap();
    assert!(
        xml.contains(&format!(
            "{ID}-disk2'/>\n      <target dev='vdc' bus='virtio'/>\n      <boot order='1'/>"
        )),
        "{xml}"
    );

    // A disk never shrinks; nothing is touched then.
    let from = host.calls().len();
    let smaller = VmDevices { disks: vec![disk(0, 2), disk(2, 5)], ..changed.clone() };
    refused(
        host.run(update(smaller, vec![])).await,
        ErrorCode::Forbidden,
        "disk 0 has 3 GiB: a disk only grows",
    );
    assert!(
        !host.calls_since(from).iter().any(|call| call.starts_with("zfs set") || call.contains(" define "))
    );
    refused(
        host.run(update(changed.clone(), vec![slot(0)])).await,
        ErrorCode::Forbidden,
        "both kept and removed",
    );

    // Nor does its hardware change while it runs.
    assert_eq!(host.run(Request::ControlVm { id: id(), action: VmAction::Start }).await, Response::Done);
    let from = host.calls().len();
    refused(host.run(update(changed, vec![])).await, ErrorCode::Forbidden, "not shut off");
    let changing = |call: &String| {
        ["zfs create", "zfs set", "zfs destroy"].iter().any(|start| call.starts_with(start))
            || call.contains(" define ")
    };
    assert!(!host.calls_since(from).iter().any(changing));

    let other = VmSpec::new(
        VmId::parse("00000000000f").unwrap(),
        VmOs::Linux,
        VmCpus::new(1).unwrap(),
        VmMemory::new(256).unwrap(),
        VmFirmware::Uefi,
        devices(),
        false,
        volume(),
    )
    .unwrap();
    refused(
        host.run(Request::UpdateVm { spec: other, remove: vec![] }).await,
        ErrorCode::Forbidden,
        "no virtual machine",
    );
}

#[tokio::test]
async fn a_drives_medium_changes_while_the_vm_runs() {
    let host = host(true);
    set_up(&host).await;
    host.put_image(IMAGE);
    assert_eq!(host.run(Request::DefineVm { spec: spec() }).await, Response::Done);
    let first = VmDriveSlot::new(0).unwrap();
    let with =
        |image: Option<VmImageId>| spec_with(VmDevices { drives: vec![drive(0, image)], ..devices() }, false);

    // Off: only the definition changes.
    let from = host.calls().len();
    let insert = Request::ChangeVmMedia { spec: with(Some(image())), drive: first };
    assert_eq!(host.run(insert.clone()).await, Response::Done);
    let calls = host.calls_since(from);
    assert!(calls.iter().any(|call| call.contains(" define --validate ")), "{calls:?}");
    assert!(!calls.iter().any(|call| call.contains("change-media")), "{calls:?}");

    assert_eq!(host.run(Request::ControlVm { id: id(), action: VmAction::Start }).await, Response::Done);
    assert_eq!(host.state(), "running");
    assert_eq!(host.run(insert).await, Response::Done);
    let file = format!("/volume1/@vms/isos/{IMAGE}.iso");
    assert_eq!(
        host.calls().last().unwrap(),
        &format!(
            "virsh --connect qemu:///system change-media zendiloos-{ID} sdi {file} --update --live --force"
        )
    );
    assert_eq!(host.run(Request::ChangeVmMedia { spec: with(None), drive: first }).await, Response::Done);
    assert_eq!(
        host.calls().last().unwrap(),
        &format!("virsh --connect qemu:///system change-media zendiloos-{ID} sdi --eject --live --force")
    );
    let xml = fs::read_to_string(host.path(&format!("domains/zendiloos-{ID}.xml"))).unwrap();
    assert!(!xml.contains(&file), "the definition follows: {xml}");

    let missing = Request::ChangeVmMedia { spec: with(None), drive: VmDriveSlot::new(2).unwrap() };
    refused(host.run(missing).await, ErrorCode::Forbidden, "no drive 2");
    let gone = with(Some(VmImageId::parse("00000000000b").unwrap()));
    refused(
        host.run(Request::ChangeVmMedia { spec: gone, drive: first }).await,
        ErrorCode::Forbidden,
        "not in the library",
    );
}

#[tokio::test]
async fn an_iso_is_copied_into_the_library_by_a_unit_that_may_write_only_the_vms_folder() {
    let host = host(true);
    set_up(&host).await;
    let source = VmIsoSource {
        share: ShareLocation { volume: volume(), share: ShareName::parse("media").unwrap() },
        path: SharePath::parse("isos/debian.iso").unwrap(),
    };
    let copy = Request::CopyVmImage { image: image(), volume: volume(), source };
    assert_eq!(host.run(copy).await, Response::VmImageStored { bytes: 3 });
    let call = host.calls().into_iter().find(|call| call.contains("copy-vm-iso")).expect("a unit");
    for part in [
        &format!("--unit=zendiloos-vm-iso-{IMAGE}.service") as &str,
        "--property=ReadWritePaths=/volume1/@vms ",
        "--property=CapabilityBoundingSet=CAP_DAC_READ_SEARCH ",
        "--property=ProtectSystem=strict",
        "--property=PrivateNetwork=yes",
        "/usr/libexec/zendiloos/zendiloos-agent copy-vm-iso ",
    ] {
        assert!(call.contains(part), "{part} missing in {call}");
    }
}

#[tokio::test]
async fn the_library_lists_its_images_and_removes_them_in_a_unit() {
    let host = host(true);
    set_up(&host).await;
    let listed = || async { host.run(Request::VmImages { volume: volume() }).await };
    assert_eq!(listed().await, Response::VmImages { files: vec![] });
    host.put_image(IMAGE);
    let isos = host.path("volume1/@vms/isos");
    fs::write(isos.join("notes.txt"), "x").unwrap();
    fs::write(isos.join(".00000000000c.iso.part"), "x").unwrap();
    symlink(host.path("volume1/media/isos/debian.iso"), isos.join("00000000000b.iso")).unwrap();
    assert_eq!(listed().await, Response::VmImages { files: vec![VmImageFile { image: image(), bytes: 3 }] });

    assert_eq!(host.run(Request::DeleteVmImage { image: image(), volume: volume() }).await, Response::Done);
    let rm = host.calls().into_iter().find(|call| call.contains("rm --force")).expect("removed in a unit");
    assert!(
        rm.contains("--property=ReadWritePaths=/volume1/@vms ")
            && rm.contains("--property=CapabilityBoundingSet= ")
            && rm.ends_with(&format!("-- /volume1/@vms/isos/{IMAGE}.iso")),
        "{rm}"
    );
    assert!(!isos.join(format!("{IMAGE}.iso")).exists());
    // Gone already is no failure.
    assert_eq!(host.run(Request::DeleteVmImage { image: image(), volume: volume() }).await, Response::Done);
    let elsewhere = Request::VmImages { volume: VolumeNumber::new(2).unwrap() };
    refused(host.run(elsewhere).await, ErrorCode::Forbidden, "on volume 2");
}

#[tokio::test]
async fn an_upload_goes_through_a_pipe_into_a_unit_without_capabilities() {
    let host = host(true);
    set_up(&host).await;
    let open = |bytes| Request::OpenVmImageUpload { image: image(), volume: volume(), bytes };
    let (response, pipe) = host.operations.execute_with_file(&open(5)).await;
    assert_eq!(response, Response::VmImageUpload {});
    let mut pipe = fs::File::from(pipe.expect("the pipe's writing end comes along"));
    let (twice, none) = host.operations.execute_with_file(&open(5)).await;
    refused(twice, ErrorCode::Conflict, "taken");
    assert!(none.is_none());
    pipe.write_all(b"hello").unwrap();
    drop(pipe);
    let finish = Request::FinishVmImageUpload { image: image() };
    assert_eq!(host.run(finish.clone()).await, Response::VmImageStored { bytes: 5 });
    assert_eq!(fs::read(host.path("received")).unwrap(), b"hello");
    let call = host.calls().into_iter().find(|call| call.contains("receive-vm-image")).expect("a unit");
    for part in [
        &format!("--unit=zendiloos-vm-upload-{IMAGE}.service") as &str,
        "--pipe",
        "--property=ReadWritePaths=/volume1/@vms ",
        "--property=CapabilityBoundingSet= ",
        "--property=ProtectSystem=strict",
        "/usr/libexec/zendiloos/zendiloos-agent receive-vm-image ",
    ] {
        assert!(call.contains(part), "{part} missing in {call}");
    }
    refused(host.run(finish).await, ErrorCode::Forbidden, "no upload");

    for bytes in [0, VM_IMAGE_UPLOAD_MAX + 1] {
        let (refusal, pipe) = host.operations.execute_with_file(&open(bytes)).await;
        refused(refusal, ErrorCode::Forbidden, "1 byte to 32 GiB");
        assert!(pipe.is_none());
    }
    // An image of that name is in the library already.
    host.put_image(IMAGE);
    refused(host.operations.execute_with_file(&open(5)).await.0, ErrorCode::Conflict, "taken");
}

#[tokio::test]
async fn vms_are_started_and_stopped_only_by_their_domain() {
    let host = host(true);
    set_up(&host).await;
    let control = |action| Request::ControlVm { id: id(), action };
    refused(host.run(control(VmAction::Start)).await, ErrorCode::Forbidden, "no virtual machine");
    assert_eq!(host.run(Request::DefineVm { spec: spec() }).await, Response::Done);

    for (action, args) in [
        (VmAction::Start, "start"),
        (VmAction::Shutdown, "shutdown --mode acpi"),
        (VmAction::Reboot, "reboot --mode acpi"),
        (VmAction::ForceOff, "destroy"),
        (VmAction::Start, "start"),
    ] {
        assert_eq!(host.run(control(action)).await, Response::Done, "{action:?}");
        assert_eq!(
            host.calls().last().unwrap(),
            &format!("virsh --connect qemu:///system {args} zendiloos-{ID}")
        );
    }
    // libvirt's own words come back.
    refused(host.run(control(VmAction::Start)).await, ErrorCode::Forbidden, "domain is already active");

    let Response::VmStates { virsh_list } = host.run(Request::VmStates {}).await else { panic!("no states") };
    assert!(virsh_list.contains(&format!("zendiloos-{ID}   running")), "{virsh_list}");
    // One look at all, and only zendiloOS's domains in the answer.
    let Response::VmStats { domstats } = host.run(Request::VmStats {}).await else { panic!("no stats") };
    assert_eq!(domstats, format!("Domain: 'zendiloos-{ID}'\n  cpu.time=2\n"));
    assert_eq!(
        host.calls().last().unwrap(),
        "virsh --connect qemu:///system domstats --list-active --nowait --cpu-total --balloon --interface"
    );
}

#[tokio::test]
async fn deleting_a_vm_removes_its_domain_disks_and_xml_but_not_the_library() {
    let host = host(true);
    set_up(&host).await;
    host.put_image(IMAGE);
    let two =
        VmDevices { disks: vec![disk(0, 1), disk(3, 1)], drives: vec![drive(0, Some(image()))], ..devices() };
    assert_eq!(host.run(Request::DefineVm { spec: spec_with(two, false) }).await, Response::Done);

    assert_eq!(host.run(Request::DeleteVm { id: id() }).await, Response::Done);
    let calls = host.calls();
    let at = |prefix: &str| {
        calls
            .iter()
            .position(|call| call.starts_with(prefix))
            .unwrap_or_else(|| panic!("{prefix}: {calls:?}"))
    };
    let undefine = at(&format!(
        "virsh --connect qemu:///system undefine --nvram --tpm --managed-save --snapshots-metadata zendiloos-{ID}"
    ));
    assert!(at(&format!("virsh --connect qemu:///system destroy zendiloos-{ID}")) < undefine);
    assert!(undefine < at(&format!("zfs destroy -r tank/zendiloos.vms/{ID}-disk0")));
    assert!(undefine < at(&format!("zfs destroy -r tank/zendiloos.vms/{ID}-disk3")));
    assert!(host.zvols().is_empty());
    assert!(!calls.iter().any(|call| call.contains("rm --force")), "the library's images stay");
    assert!(host.path(&format!("volume1/@vms/isos/{IMAGE}.iso")).exists());
    assert!(!host.path(&format!("domains/zendiloos-{ID}.xml")).exists());

    // Gone already is no failure: a VM whose creation failed goes too.
    assert_eq!(host.run(Request::DeleteVm { id: id() }).await, Response::Done);
    // Without storage there is nothing to delete from.
    let bare = self::host(true);
    refused(bare.run(Request::DeleteVm { id: id() }).await, ErrorCode::Forbidden, "not set up");
}

#[tokio::test]
async fn the_console_is_handed_over_connected_and_never_through_a_link() {
    let host = host(true);
    fs::create_dir_all(host.path("consoles")).unwrap();
    let open = || Request::OpenVmConsole { id: id() };
    refused(host.operations.execute_with_file(&open()).await.0, ErrorCode::Forbidden, "not running");

    // Something not QEMU's put a link there: to Docker's socket, say.
    let elsewhere = std::os::unix::net::UnixListener::bind(host.path("docker.sock")).unwrap();
    symlink(host.path("docker.sock"), host.path(&format!("consoles/{ID}.vnc"))).unwrap();
    refused(host.operations.execute_with_file(&open()).await.0, ErrorCode::Forbidden, "no socket");
    drop(elsewhere);
    fs::remove_file(host.path(&format!("consoles/{ID}.vnc"))).unwrap();

    let qemu = std::os::unix::net::UnixListener::bind(host.path(&format!("consoles/{ID}.vnc"))).unwrap();
    let server = std::thread::spawn(move || {
        let (mut client, _) = qemu.accept().unwrap();
        client.write_all(b"RFB 003.008\n").unwrap();
        let mut answer = [0u8; 12];
        client.read_exact(&mut answer).unwrap();
        answer
    });
    let (response, socket) = host.operations.execute_with_file(&open()).await;
    assert_eq!(response, Response::VmConsole {});
    let mut socket = std::os::unix::net::UnixStream::from(socket.expect("the socket comes along"));
    let mut greeting = [0u8; 12];
    socket.read_exact(&mut greeting).unwrap();
    assert_eq!(&greeting, b"RFB 003.008\n");
    socket.write_all(b"RFB 003.008\n").unwrap();
    assert_eq!(&server.join().unwrap(), b"RFB 003.008\n");
}

/// A link systemd-networkd knows but does not describe is taken as it is:
/// libvirt refuses to start a VM on anything but a bridge.
#[tokio::test]
async fn a_bridge_systemd_networkd_does_not_describe_is_taken() {
    let host = host(true);
    set_up(&host).await;
    let card = VmDevices { nics: vec![nic(0, bridge("vms0"))], ..devices() };
    assert_eq!(host.run(Request::DefineVm { spec: spec_with(card, false) }).await, Response::Done);
    let xml = fs::read_to_string(host.path(&format!("domains/zendiloos-{ID}.xml"))).unwrap();
    assert!(xml.contains("<source bridge='vms0'/>"), "{xml}");
}

/// A VM's disks on two locations: each zvol on its pool, each found by the
/// domain there; deleted from both, and what they hold told per location.
#[tokio::test]
async fn disks_lie_on_the_locations_they_were_made_on() {
    let host = host(true);
    set_up(&host).await;
    let two = VmDevices { disks: vec![disk(0, 1), disk_on(1, 2, cold())], ..devices() };
    // Not before the second location is there.
    refused(
        host.run(Request::DefineVm { spec: spec_with(two.clone(), false) }).await,
        ErrorCode::Forbidden,
        "no location of the virtual machines' storage is on volume 2",
    );
    add_cold(&host).await;
    let elsewhere = VmDevices {
        disks: vec![disk_on(
            1,
            2,
            VmStorage { pool: PoolName::parse("tank").unwrap(), volume: VolumeNumber::new(2).unwrap() },
        )],
        boot: vec![VmBoot::Disk(VmDiskSlot::new(1).unwrap())],
        ..devices()
    };
    refused(
        host.run(Request::DefineVm { spec: spec_with(elsewhere, false) }).await,
        ErrorCode::Forbidden,
        "is not on pool tank",
    );
    assert_eq!(host.run(Request::DefineVm { spec: spec_with(two.clone(), false) }).await, Response::Done);
    assert_eq!(
        host.zvols(),
        [format!("cold/zendiloos.vms/{ID}-disk1"), format!("tank/zendiloos.vms/{ID}-disk0")]
    );
    let xml = fs::read_to_string(host.path(&format!("domains/zendiloos-{ID}.xml"))).unwrap();
    assert!(xml.contains(&format!("<source dev='/dev/zvol/tank/zendiloos.vms/{ID}-disk0'/>")), "{xml}");
    assert!(xml.contains(&format!("<source dev='/dev/zvol/cold/zendiloos.vms/{ID}-disk1'/>")), "{xml}");

    // What each location and its zvols hold, in one look.
    let Response::VmStorageUsage { zfs_list } = host.run(Request::VmStorageUsage {}).await else {
        panic!("no usage")
    };
    assert!(zfs_list.contains("tank/zendiloos.vms\tfilesystem"), "{zfs_list}");
    assert!(zfs_list.contains(&format!("cold/zendiloos.vms/{ID}-disk1\tvolume\t2048")), "{zfs_list}");
    let looked = host.calls().into_iter().rfind(|call| call.starts_with("zfs list -H -p -r")).unwrap();
    assert_eq!(
        looked,
        "zfs list -H -p -r -t filesystem,volume -o name,type,used,usedbydataset,referenced,available,volsize \
         tank/zendiloos.vms cold/zendiloos.vms"
    );

    // A disk stays where it was made: moved, it is refused; grown, it grows there.
    let slot = |n| VmDiskSlot::new(n).unwrap();
    let moved = VmDevices { disks: vec![disk(0, 1), disk(1, 2)], ..devices() };
    refused(
        host.run(Request::UpdateVm { spec: spec_with(moved, false), remove: vec![] }).await,
        ErrorCode::Forbidden,
        &format!("disk 1 lies on cold/zendiloos.vms/{ID}-disk1"),
    );
    let grown = VmDevices { disks: vec![disk(0, 1), disk_on(1, 3, cold())], ..devices() };
    assert_eq!(
        host.run(Request::UpdateVm { spec: spec_with(grown, false), remove: vec![] }).await,
        Response::Done
    );
    assert!(host.calls().contains(&format!("zfs set volsize=3G cold/zendiloos.vms/{ID}-disk1")));
    // Removed: destroyed on its own location.
    let one = VmDevices { disks: vec![disk(0, 1)], ..devices() };
    assert_eq!(
        host.run(Request::UpdateVm { spec: spec_with(one, false), remove: vec![slot(1)] }).await,
        Response::Done
    );
    assert!(host.calls().contains(&format!("zfs destroy -r cold/zendiloos.vms/{ID}-disk1")));
    assert_eq!(host.zvols(), [format!("tank/zendiloos.vms/{ID}-disk0")]);

    assert_eq!(
        host.run(Request::UpdateVm { spec: spec_with(two, false), remove: vec![] }).await,
        Response::Done
    );
    assert_eq!(host.run(Request::DeleteVm { id: id() }).await, Response::Done);
    assert!(host.zvols().is_empty(), "both locations: {:?}", host.zvols());
}

/// Directly on a card (macvtap): a wired card or a bond, as systemd-networkd
/// describes it, never a bridge, VLAN, veth or a link it does not know.
#[tokio::test]
async fn a_card_goes_directly_only_on_a_wired_card_or_bond() {
    let host = host(true);
    set_up(&host).await;
    let direct = |card: &str| VmDevices {
        nics: vec![nic(0, VmNetwork::Direct { card: InterfaceName::parse(card).unwrap() })],
        ..devices()
    };
    for other in ["br0", "enp1s0.10", "veth1a2b", "eth9"] {
        refused(
            host.run(Request::DefineVm { spec: spec_with(direct(other), false) }).await,
            ErrorCode::Forbidden,
            "no wired card or bond",
        );
    }
    assert_eq!(
        host.run(Request::DefineVm { spec: spec_with(direct("enp1s0"), false) }).await,
        Response::Done
    );
    let xml = fs::read_to_string(host.path(&format!("domains/zendiloos-{ID}.xml"))).unwrap();
    assert!(
        xml.contains(
            "<interface type='direct'>\n      <!-- card 0 -->\n      <mac address='52:54:00:00:00:00'/>\n      \
             <source dev='enp1s0' mode='bridge'/>\n      <model type='virtio'/>\n    </interface>"
        ),
        "{xml}"
    );
    assert!(!xml.contains("type='network'"), "{xml}");
    let bonded = spec_with(direct("bond0"), false);
    assert_eq!(host.run(Request::UpdateVm { spec: bonded, remove: vec![] }).await, Response::Done);
    let xml = fs::read_to_string(host.path(&format!("domains/zendiloos-{ID}.xml"))).unwrap();
    assert!(xml.contains("<source dev='bond0' mode='bridge'/>"), "{xml}");
}

/// An internal network: a bridge of zendiloOS's without members or an
/// address, taken only while the rules that keep the NAS off it are in
/// force; on the domain, a bridge as any other.
#[tokio::test]
async fn a_card_goes_on_an_internal_network_only_while_the_nas_is_kept_off_it() {
    let host = host(true);
    set_up(&host).await;
    let internal = |bridge: &str| VmDevices {
        nics: vec![nic(0, VmNetwork::Internal { bridge: InterfaceName::parse(bridge).unwrap() })],
        ..devices()
    };
    // Not written yet.
    refused(
        host.run(Request::DefineVm { spec: spec_with(internal("vmnet0"), false) }).await,
        ErrorCode::Forbidden,
        "no internal network the NAS keeps itself off",
    );
    fs::write(
        host.path("internal-networks.nft"),
        "# Written by zendiloOS: what the NAS keeps off its internal networks for VMs.\n\
         # Changes made here are replaced.\n\
         table bridge zendiloos_internal\ndelete table bridge zendiloos_internal\n\
         table bridge zendiloos_internal {\n\
         \tchain input {\n\t\ttype filter hook input priority filter; policy accept;\n\
         \t\t# Nothing on an internal network reaches the NAS.\n\t\tmeta ibrname { \"vmnet0\" } drop\n\t}\n\
         \tchain output {\n\t\ttype filter hook output priority filter; policy accept;\n\
         \t\t# Nor does the NAS send anything onto one.\n\t\tmeta obrname { \"vmnet0\" } drop\n\t}\n}\n",
    )
    .unwrap();
    // br0 has a card: the LAN's, no internal network.
    refused(
        host.run(Request::DefineVm { spec: spec_with(internal("br0"), false) }).await,
        ErrorCode::Forbidden,
        "br0 is no internal network",
    );
    refused(
        host.run(Request::DefineVm { spec: spec_with(internal("enp1s0"), false) }).await,
        ErrorCode::Forbidden,
        "no bridge",
    );
    assert_eq!(
        host.run(Request::DefineVm { spec: spec_with(internal("vmnet0"), false) }).await,
        Response::Done
    );
    let xml = fs::read_to_string(host.path(&format!("domains/zendiloos-{ID}.xml"))).unwrap();
    assert!(
        xml.contains("<interface type='bridge'>\n      <!-- card 0 -->\n      <mac address='52:54:00:00:00:00'/>\n      <source bridge='vmnet0'/>"),
        "the card is on the internal network's bridge"
    );
    assert!(
        host.calls().contains(&"systemctl is-active --quiet zendiloos-internal-networks.service".to_owned())
    );

    // A card put in it since: the rules no longer those for the files, nor is it internal.
    fs::write(host.path("network/05-zendiloos-enp2s0.network"), "[Network]\nBridge=vmnet0\n").unwrap();
    refused(
        host.run(Request::UpdateVm { spec: spec_with(internal("vmnet0"), false), remove: vec![] }).await,
        ErrorCode::Forbidden,
        "no internal network",
    );
}

/// Waits a little for `done`, which the agent does in the background.
async fn eventually(done: impl Fn() -> bool) -> bool {
    for _ in 0..100 {
        if done() {
            return true;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    done()
}

/// What the agent recorded of this boot's starts with the machine: the boot
/// and the VMs still to start.
fn started(host: &Host) -> Option<(String, Vec<String>)> {
    let record: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(host.path("started")).ok()?).ok()?;
    let pending =
        record["pending"].as_array()?.iter().filter_map(|id| id.as_str().map(str::to_owned)).collect();
    Some((record["boot"].as_str()?.to_owned(), pending))
}

/// libvirt's own autostart would start a VM past the checks of a start; the
/// agent starts those that start with the machine itself, once a boot.
#[tokio::test]
async fn vms_start_with_the_machine_through_the_agent_once_a_boot() {
    let host = host(true);
    set_up(&host).await;
    assert_eq!(host.run(Request::DefineVm { spec: spec_with(devices(), true) }).await, Response::Done);
    // An older version had libvirt start it with the machine.
    fs::create_dir_all(host.path("libvirt-autostart")).unwrap();
    fs::write(host.path(&format!("libvirt-autostart/zendiloos-{ID}.xml")), "").unwrap();
    fs::remove_file(host.path(&format!("domains/zendiloos-{ID}.autostart"))).unwrap();

    // The agent's first start after the update: libvirt's autostart is
    // taken over, which started the VM in this boot already.
    fs::write(host.path("boot_id"), "first-boot\n").unwrap();
    host.operations.recover().await;
    assert!(eventually(|| started(&host).is_some()).await);
    assert_eq!(started(&host), Some(("first-boot".to_owned(), vec![])));
    assert!(host.path(&format!("domains/zendiloos-{ID}.autostart")).exists(), "taken over");
    assert!(
        host.calls().contains(&format!("virsh --connect qemu:///system autostart --disable zendiloos-{ID}"))
    );
    assert_eq!(host.state(), "shut off");

    // The next boot: started, checked as any start.
    fs::remove_file(host.path(&format!("libvirt-autostart/zendiloos-{ID}.xml"))).unwrap();
    fs::write(host.path("boot_id"), "second-boot\n").unwrap();
    let agent = operations_at(&host.root, true);
    agent.recover().await;
    assert!(eventually(|| host.state() == "running").await, "started with the machine");
    assert!(eventually(|| started(&host) == Some(("second-boot".to_owned(), vec![]))).await);

    // The agent restarted in the same boot starts nothing again.
    fs::write(host.path(&format!("state/zendiloos-{ID}")), "shut off\n").unwrap();
    let from = host.calls().len();
    let again = operations_at(&host.root, true);
    again.recover().await;
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(!host.calls_since(from).iter().any(|call| call.ends_with(&format!(" start zendiloos-{ID}"))));

    // Cut off before it got to the VM: started once the agent is back.
    fs::write(host.path("started"), format!("{{\"boot\":\"second-boot\",\"pending\":[\"{ID}\"]}}")).unwrap();
    operations_at(&host.root, true).recover().await;
    assert!(eventually(|| host.state() == "running").await, "the rest started after a restart");
    assert!(eventually(|| started(&host) == Some(("second-boot".to_owned(), vec![]))).await);

    // Without the marker it stays off at the next boot too.
    fs::write(host.path(&format!("state/zendiloos-{ID}")), "shut off\n").unwrap();
    assert_eq!(host.run(Request::SetVmAutostart { id: id(), autostart: false }).await, Response::Done);
    fs::write(host.path("boot_id"), "third-boot\n").unwrap();
    let from = host.calls().len();
    operations_at(&host.root, true).recover().await;
    assert!(eventually(|| started(&host).is_some_and(|(boot, _)| boot == "third-boot")).await);
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(!host.calls_since(from).iter().any(|call| call.ends_with(&format!(" start zendiloos-{ID}"))));
    assert_eq!(host.state(), "shut off");
    // Deleting the VM takes its marker and its devices' record.
    assert_eq!(host.run(Request::SetVmAutostart { id: id(), autostart: true }).await, Response::Done);
    assert_eq!(host.run(Request::DeleteVm { id: id() }).await, Response::Done);
    assert!(!host.path(&format!("domains/zendiloos-{ID}.autostart")).exists());
}

/// What a start with the machine needs may come a little later (a pool, a
/// USB device, libvirt itself): a VM that did not start is tried again,
/// unless it is not to start any more.
#[tokio::test]
async fn a_vm_that_did_not_start_with_the_machine_is_tried_again() {
    let host = host(true);
    set_up(&host).await;
    assert_eq!(host.run(Request::DefineVm { spec: spec_with(devices(), true) }).await, Response::Done);
    fs::write(host.path("boot_id"), "a-boot\n").unwrap();
    fs::write(host.path("state/exported.tank"), "").unwrap();
    let agent = operations_at(&host.root, true);
    agent.recover().await;
    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    assert_eq!(host.state(), "shut off", "its pool is not imported");
    assert_eq!(started(&host), Some(("a-boot".to_owned(), vec![ID.to_owned()])), "still to start");

    fs::remove_file(host.path("state/exported.tank")).unwrap();
    assert!(eventually(|| host.state() == "running").await || eventually(|| host.state() == "running").await);
    assert!(eventually(|| started(&host) == Some(("a-boot".to_owned(), vec![]))).await);
    assert_eq!(
        agent.execute(&Request::TakeVmStartFailures {}).await,
        Response::VmStartFailures { vms: vec![] }
    );
}

/// The agent restarted while a VM was still to start: what someone did with
/// it since is theirs.
#[tokio::test]
async fn a_vm_someone_decided_about_is_not_started_with_the_machine() {
    let host = host(true);
    set_up(&host).await;
    assert_eq!(host.run(Request::DefineVm { spec: spec_with(devices(), true) }).await, Response::Done);
    fs::write(host.path("boot_id"), "a-boot\n").unwrap();
    let pending = || {
        fs::write(host.path("started"), format!("{{\"boot\":\"a-boot\",\"pending\":[\"{ID}\"]}}")).unwrap();
    };
    let control = |action| Request::ControlVm { id: id(), action };
    let stays_off = async || {
        let from = host.calls().len();
        operations_at(&host.root, true).recover().await;
        assert!(eventually(|| started(&host) == Some(("a-boot".to_owned(), vec![]))).await);
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        let calls = host.calls_since(from);
        assert!(!calls.iter().any(|call| call.ends_with(&format!(" start zendiloos-{ID}"))), "{calls:#?}");
    };

    // Started and powered off again.
    pending();
    assert_eq!(host.run(control(VmAction::Start)).await, Response::Done);
    assert_eq!(started(&host), Some(("a-boot".to_owned(), vec![])));
    pending();
    assert_eq!(host.run(control(VmAction::ForceOff)).await, Response::Done);
    stays_off().await;

    // Not to start with the machine any more.
    pending();
    assert_eq!(host.run(Request::SetVmAutostart { id: id(), autostart: false }).await, Response::Done);
    stays_off().await;
}

/// libvirt waited for every pool of the VMs before: with the only one gone,
/// it would never run again.
#[tokio::test]
async fn libvirt_waits_for_no_pool_once_the_agent_starts() {
    let host = host(true);
    let drop_in = host.path("units/libvirtd.service.d/zendiloos.conf");
    fs::create_dir_all(drop_in.parent().unwrap()).unwrap();
    fs::write(&drop_in, "[Unit]\nRequiresMountsFor=/volume1/@vms\n").unwrap();
    host.operations.recover().await;
    assert!(!drop_in.exists());
    assert!(host.calls().iter().any(|call| call == "systemctl daemon-reload"));
}

/// Those that stayed off are kept until zendiloosd asked for them, once.
#[tokio::test]
async fn the_vms_that_stayed_off_are_told_once() {
    let host = host(true);
    let none = Response::VmStartFailures { vms: vec![] };
    assert_eq!(host.run(Request::TakeVmStartFailures {}).await, none, "none recorded");
    fs::write(host.path("started"), format!("{{\"boot\":\"a-boot\",\"pending\":[],\"failed\":[\"{ID}\"]}}"))
        .unwrap();
    assert_eq!(
        host.run(Request::TakeVmStartFailures {}).await,
        Response::VmStartFailures { vms: vec![id()] }
    );
    assert_eq!(host.run(Request::TakeVmStartFailures {}).await, none);
    assert_eq!(started(&host), Some(("a-boot".to_owned(), vec![])), "the boot stays recorded");
}

/// A pool missing keeps off only the VMs on it: those on other pools are
/// listed, changed, started and deleted as ever.
#[tokio::test]
async fn a_pool_missing_leaves_the_vms_on_others_alone() {
    let host = host(true);
    set_up(&host).await;
    add_cold(&host).await;
    let two = VmDevices { disks: vec![disk(0, 1), disk(1, 1)], ..devices() };
    assert_eq!(host.run(Request::DefineVm { spec: spec_with(two, false) }).await, Response::Done);
    fs::write(host.path("state/exported.cold"), "").unwrap();

    let Response::VmStorageUsage { zfs_list } = host.run(Request::VmStorageUsage {}).await else {
        panic!("no usage")
    };
    assert!(zfs_list.contains("tank/zendiloos.vms\t") && !zfs_list.contains("cold/"), "{zfs_list}");
    assert_eq!(
        host.run(Request::VmSnapshots {}).await,
        Response::VmSnapshots { zfs_list: "snapshots of tank/zendiloos.vms\n".to_owned() }
    );
    let start = |action| Request::ControlVm { id: id(), action };
    assert_eq!(host.run(start(VmAction::Start)).await, Response::Done);
    assert_eq!(host.run(start(VmAction::ForceOff)).await, Response::Done);
    let update =
        Request::UpdateVm { spec: spec_with(devices(), false), remove: vec![VmDiskSlot::new(1).unwrap()] };
    assert_eq!(host.run(update).await, Response::Done);
    assert_eq!(host.zvols(), [format!("tank/zendiloos.vms/{ID}-disk0")]);
    assert_eq!(host.run(Request::DeleteVm { id: id() }).await, Response::Done);
    assert!(host.zvols().is_empty());
}

/// A VM on a pool that is not imported does not start, whatever libvirt
/// would do. It is deleted only where the pool is on no disk any more: with
/// the pool only to be imported, its disks would stay behind there.
#[tokio::test]
async fn a_vm_on_a_missing_pool_stays_off_and_goes_only_with_the_pool_gone() {
    let host = host(true);
    set_up(&host).await;
    add_cold(&host).await;
    let there = VmDevices { disks: vec![disk(0, 1), disk_on(1, 1, cold())], ..devices() };
    assert_eq!(host.run(Request::DefineVm { spec: spec_with(there, false) }).await, Response::Done);
    fs::write(host.path("state/exported.cold"), "").unwrap();
    let from = host.calls().len();
    refused(
        host.run(Request::ControlVm { id: id(), action: VmAction::Start }).await,
        ErrorCode::Forbidden,
        "the pool cold",
    );
    assert!(!host.calls_since(from).iter().any(|call| call.contains(" start zendiloos-")));

    script(
        &host.root,
        "zpool",
        "[ \"$1\" = import ] && printf '   pool: cold\\n     id: 42\\n  state: ONLINE\\n'; true",
    );
    refused(host.run(Request::DeleteVm { id: id() }).await, ErrorCode::Forbidden, "import it first");
    assert_eq!(host.state(), "shut off", "still there");
    assert_eq!(host.zvols().len(), 2);

    script(&host.root, "zpool", "");
    assert_eq!(host.run(Request::DeleteVm { id: id() }).await, Response::Done);
    assert_eq!(host.state(), "", "its domain is gone");
    assert_eq!(host.zvols(), [format!("cold/zendiloos.vms/{ID}-disk1")], "what is on tank is gone");
}

/// The boot is recorded also before the plugin is installed: a VM made
/// since starts with the machine at the next boot.
#[tokio::test]
async fn vms_start_at_the_first_boot_after_the_plugin_came() {
    let host = host(false);
    fs::write(host.path("boot_id"), "before-the-plugin\n").unwrap();
    host.operations.recover().await;
    assert!(eventually(|| started(&host) == Some(("before-the-plugin".to_owned(), vec![]))).await);
    // The plugin comes, a VM that starts with the machine is made.
    for name in ["libvirtd", "qemu-system-x86_64", "swtpm"] {
        fs::write(host.path(name), "").unwrap();
    }
    let host = Host { operations: operations_at(&host.root, true), ..host };
    set_up(&host).await;
    assert_eq!(host.run(Request::DefineVm { spec: spec_with(devices(), true) }).await, Response::Done);
    fs::write(host.path("boot_id"), "with-the-plugin\n").unwrap();
    operations_at(&host.root, true).recover().await;
    assert!(eventually(|| host.state() == "running").await, "the first boot with the plugin starts it");
}

/// A card through passt makes its connections as QEMU's account: the VM
/// starts only while the rules that hold that account are in force.
#[tokio::test]
async fn a_vm_through_passt_starts_only_with_the_rules_of_what_passt_reaches_in_force() {
    let host = host(true);
    set_up(&host).await;
    assert_eq!(host.run(Request::DefineVm { spec: spec() }).await, Response::Done);
    // The plugin brings QEMU's account.
    fs::write(
        host.path("passwd"),
        "root:x:0:0::/root:/bin/sh\nlibvirt-qemu:x:64055:108::/var/lib/libvirt:/bin/false\n",
    )
    .unwrap();
    let from = host.calls().len();
    let start = Request::ControlVm { id: id(), action: VmAction::Start };
    assert_eq!(host.run(start.clone()).await, Response::Done);
    let calls = host.calls_since(from);
    let at = |wanted: &str| {
        calls.iter().position(|call| call == wanted).unwrap_or_else(|| panic!("{wanted} was not called"))
    };
    assert!(
        at("systemctl reload-or-restart zendiloos-passt.service")
            < at(&format!("virsh --connect qemu:///system start zendiloos-{ID}"))
    );
    let rules = fs::read_to_string(host.path("passt.nft")).unwrap();
    assert!(rules.contains("meta skuid 64055 jump passt"), "the rules are not for QEMU's account");

    // Rules that cannot be put in force keep it off.
    assert_eq!(host.run(Request::ControlVm { id: id(), action: VmAction::ForceOff }).await, Response::Done);
    fs::write(host.path("passwd"), "libvirt-qemu:x:64056:108::/var/lib/libvirt:/bin/false\n").unwrap();
    let systemctl = host.path("systemctl");
    fs::write(
        &systemctl,
        format!(
            "#!/bin/sh\necho systemctl \"$@\" >> {}\ncase \"$1\" in reload-or-restart|is-active) exit 1 ;; esac\n",
            host.path("calls.log").display()
        ),
    )
    .unwrap();
    refused(host.run(start).await, ErrorCode::Forbidden, "card through passt");
    assert_eq!(host.state(), "shut off");
}

#[tokio::test]
async fn a_missing_domain_is_defined_again_with_its_uuid_only_while_its_disks_are_there() {
    let host = host(true);
    set_up(&host).await;
    let uuid = VmUuid::parse("3f2504e0-4f89-41d3-9a0c-0305e82c3301").unwrap();
    let again = |spec: VmSpec| Request::DefineVmAgain { spec };
    let two = VmDevices { disks: vec![disk(0, 1), disk(1, 4)], ..devices() };
    let spec = spec_with(two, true).with_uuid(Some(uuid.clone()));

    // A restore onto a machine installed afresh: the pool, its zvols, no domain.
    assert_eq!(
        host.run(again(spec.clone())).await,
        Response::VmDomainAgain {
            uuid: None,
            defined: false,
            missing: vec![VmDiskSlot::new(0).unwrap(), VmDiskSlot::new(1).unwrap()],
        }
    );
    for slot in 0..2 {
        fs::write(host.path(&format!("state/zvols/tank+zendiloos.vms+{ID}-disk{slot}")), "1073741824")
            .unwrap();
    }
    fs::remove_file(host.path(&format!("state/zvols/tank+zendiloos.vms+{ID}-disk1"))).unwrap();
    let Response::VmDomainAgain { missing, .. } = host.run(again(spec.clone())).await else { panic!() };
    assert_eq!(missing, [VmDiskSlot::new(1).unwrap()], "one is still missing");
    assert!(!host.calls().iter().any(|call| call.contains(" define ")), "nothing defined meanwhile");
    assert!(!host.calls().iter().any(|call| call.starts_with("zfs create -s")), "no disk made");

    fs::write(host.path(&format!("state/zvols/tank+zendiloos.vms+{ID}-disk1")), "4294967296").unwrap();
    // A bridge it was on that is not there yet is left to its start.
    let mut on_bridge = spec.clone();
    on_bridge = VmSpec::new(
        on_bridge.id.clone(),
        on_bridge.os,
        on_bridge.cpus,
        on_bridge.memory,
        on_bridge.firmware,
        VmDevices { nics: vec![nic(0, bridge("br7"))], disks: vec![disk(0, 1), disk(1, 4)], ..devices() },
        true,
        volume(),
    )
    .unwrap()
    .with_uuid(Some(uuid.clone()));
    assert_eq!(
        host.run(again(on_bridge)).await,
        Response::VmDomainAgain { uuid: Some(uuid.clone()), defined: true, missing: vec![] }
    );
    let xml = fs::read_to_string(host.path(&format!("domains/zendiloos-{ID}.xml"))).unwrap();
    assert!(xml.contains(&format!("<uuid>{}</uuid>", uuid.as_str())), "{xml}");
    assert!(xml.contains("<source bridge='br7'/>"), "{xml}");
    assert_eq!(host.state(), "shut off");
    // It starts with the machine through the agent, with the checks of a start.
    assert!(host.path(&format!("domains/zendiloos-{ID}.autostart")).exists());
    assert!(!host.calls().iter().any(|call| call.contains(" autostart ")), "libvirt's own autostart");

    // There now: its UUID said, nothing defined again.
    let defines = host.calls().iter().filter(|call| call.contains(" define ")).count();
    assert_eq!(
        host.run(again(spec.with_uuid(None))).await,
        Response::VmDomainAgain { uuid: Some(uuid), defined: false, missing: vec![] }
    );
    assert_eq!(host.calls().iter().filter(|call| call.contains(" define ")).count(), defines);
}

/// A deletion cut off once the domain is gone, the disks still there,
/// leaves the VM marked: it is not defined again from the records (nor
/// started with the machine) until it is deleted again.
#[tokio::test]
async fn a_vm_whose_deletion_was_cut_off_is_not_defined_again() {
    let host = host(true);
    set_up(&host).await;
    assert_eq!(host.run(Request::DefineVm { spec: spec_with(devices(), true) }).await, Response::Done);
    // ZFS does not destroy the disk: the deletion stops between the two.
    let zfs = host.path("zfs");
    let script = fs::read_to_string(&zfs).unwrap();
    fs::write(&zfs, script.replacen("case \"$*\" in\n", "case \"$*\" in\n'destroy -r '*) exit 1 ;;\n", 1))
        .unwrap();
    assert!(matches!(host.run(Request::DeleteVm { id: id() }).await, Response::Error { .. }));
    assert!(!host.path(&format!("state/zendiloos-{ID}")).exists(), "its domain is gone");
    assert_eq!(host.zvols().len(), 1, "its disk is not");

    refused(
        host.run(Request::DefineVmAgain { spec: spec_with(devices(), true) }).await,
        ErrorCode::Forbidden,
        "was being deleted",
    );
    assert!(!host.path(&format!("state/zendiloos-{ID}")).exists(), "not defined again");

    fs::write(&zfs, script).unwrap();
    assert_eq!(host.run(Request::DeleteVm { id: id() }).await, Response::Done);
    assert!(host.zvols().is_empty());
    assert!(!host.path(&format!("domains/zendiloos-{ID}.deleting")).exists());
    // A VM made again of that id later is one like any other.
    assert_eq!(host.run(Request::DefineVm { spec: spec() }).await, Response::Done);
}

/// An undefinition that fails leaves the VM marked as being deleted unless
/// libvirt says its domain is still there: virsh cut off by its time limit
/// while libvirtd went on undefined it all the same.
#[tokio::test]
async fn a_deletion_whose_undefinition_failed_keeps_its_mark_unless_the_domain_stays() {
    let host = host(true);
    set_up(&host).await;
    assert_eq!(host.run(Request::DefineVm { spec: spec_with(devices(), true) }).await, Response::Done);
    let virsh = host.path("virsh");
    let script = fs::read_to_string(&virsh).unwrap();
    let undefine = |what: &str| {
        fs::write(
            &virsh,
            script.replacen("case \"$1\" in\n", &format!("case \"$1\" in\nundefine) {what} ;;\n"), 1),
        )
        .unwrap();
    };
    let deleting = host.path(&format!("domains/zendiloos-{ID}.deleting"));
    let domain = host.path(&format!("state/zendiloos-{ID}"));
    // libvirt refuses: the domain stays, and the VM with it.
    undefine("echo 'error: Requested operation is not valid' >&2; exit 1");
    assert!(matches!(host.run(Request::DeleteVm { id: id() }).await, Response::Error { .. }));
    assert!(domain.exists() && !deleting.exists(), "the VM is as it was");
    // Undefined, though virsh fails.
    undefine("eval last=\\${$#}; rm \"$state/$last\" \"$state/uuid.$last\"; exit 124");
    assert!(matches!(host.run(Request::DeleteVm { id: id() }).await, Response::Error { .. }));
    assert!(!domain.exists(), "its domain is gone");
    assert!(deleting.exists(), "the deletion is still marked");
    refused(
        host.run(Request::DefineVmAgain { spec: spec_with(devices(), true) }).await,
        ErrorCode::Forbidden,
        "was being deleted",
    );
    assert!(!domain.exists(), "not defined again");
    fs::write(&virsh, &script).unwrap();
    assert_eq!(host.run(Request::DeleteVm { id: id() }).await, Response::Done);
    assert!(host.zvols().is_empty() && !deleting.exists());
}

/// A disk on a pool that is not imported is missing, as ZFS says of every
/// dataset of it: the VM waits for its pool rather than failing.
#[tokio::test]
async fn a_disk_on_a_pool_not_imported_is_missing_until_the_pool_is_there() {
    let host = host(true);
    set_up(&host).await;
    add_cold(&host).await;
    let two = VmDevices { disks: vec![disk(0, 1), disk_on(1, 1, cold())], ..devices() };
    let spec = spec_with(two, false);
    for (pool, slot) in [("tank", 0), ("cold", 1)] {
        fs::write(host.path(&format!("state/zvols/{pool}+zendiloos.vms+{ID}-disk{slot}")), "1073741824")
            .unwrap();
    }
    fs::write(host.path("state/exported.cold"), "").unwrap();

    assert_eq!(
        host.run(Request::DefineVmAgain { spec: spec.clone() }).await,
        Response::VmDomainAgain { uuid: None, defined: false, missing: vec![VmDiskSlot::new(1).unwrap()] }
    );
    assert!(!host.path(&format!("state/zendiloos-{ID}")).exists(), "nothing defined");

    fs::remove_file(host.path("state/exported.cold")).unwrap();
    let Response::VmDomainAgain { defined, missing, .. } = host.run(Request::DefineVmAgain { spec }).await
    else {
        panic!("not defined again")
    };
    assert!(defined && missing.is_empty());
}

#[tokio::test]
async fn a_new_vm_gets_the_uuid_zendiloosd_keeps_and_an_internal_network_must_still_keep_the_nas_off() {
    let host = host(true);
    set_up(&host).await;
    let uuid = VmUuid::parse("3f2504e0-4f89-41d3-9a0c-0305e82c3301").unwrap();
    assert_eq!(
        host.run(Request::DefineVm { spec: spec().with_uuid(Some(uuid.clone())) }).await,
        Response::Done
    );
    let xml = fs::read_to_string(host.path(&format!("domains/zendiloos-{ID}.xml"))).unwrap();
    assert!(xml.contains("<uuid>3f2504e0-4f89-41d3-9a0c-0305e82c3301</uuid>"), "{xml}");
    assert_eq!(
        fs::read_to_string(host.path(&format!("state/uuid.zendiloos-{ID}"))).unwrap().trim(),
        uuid.as_str()
    );

    let host = self::host(true);
    set_up(&host).await;
    fs::write(host.path(&format!("state/zvols/tank+zendiloos.vms+{ID}-disk0")), "1073741824").unwrap();
    // vmnet0 is there, but its rules are not: the NAS would not be kept off it.
    let internal = VmDevices {
        nics: vec![nic(0, VmNetwork::Internal { bridge: InterfaceName::parse("vmnet0").unwrap() })],
        ..devices()
    };
    refused(
        host.run(Request::DefineVmAgain { spec: spec_with(internal, false) }).await,
        ErrorCode::Forbidden,
        "no internal network the NAS keeps itself off",
    );
    assert!(!host.path(&format!("state/zendiloos-{ID}")).exists());

    let host = self::host(false);
    refused(host.run(Request::DefineVmAgain { spec: spec() }).await, ErrorCode::Forbidden, "not installed");
}
