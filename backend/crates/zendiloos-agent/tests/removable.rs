//! Removable drives against a fake host: `lsblk`, `systemd-mount`,
//! `systemd-run` and `umount` replaced by scripts that record their
//! arguments and keep a mount table in a file, as the kernel would.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use serde_json::json;
use tempfile::TempDir;
use zendiloos_agent::config::Tools;
use zendiloos_agent::{
    AccountFiles, DevicePaths, Erasable, ErasePolicy, HostPaths, Operations, Paths, VmPaths,
};
use zendiloos_agent_proto::{ErrorCode, RemovableId, Request, Response, Role};

const ID: &str = "1A2B-3C4D";

struct Host {
    _dir: TempDir,
    root: PathBuf,
    agent: Operations,
}

impl Host {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        let log = root.join("calls.log");
        let mountinfo = root.join("mountinfo");
        fs::write(&mountinfo, "22 1 0:21 / / rw,relatime - ext4 /dev/vda2 rw\n").unwrap();
        fs::write(root.join("group"), "root:x:0:\nzendiloos-users:x:990:\n").unwrap();
        fs::create_dir_all(root.join("sys-block/sdf1")).unwrap();
        fs::write(root.join("sys-block/sdf1/dev"), "8:81\n").unwrap();
        // The host's processes, with the mounts of their namespaces.
        fs::create_dir_all(root.join("proc/1")).unwrap();
        let script = |name: &str, body: &str| -> PathBuf {
            let path = root.join(name);
            fs::write(&path, format!("#!/bin/sh\necho \"{name} $*\" >> {}\n{body}\n", log.display()))
                .unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
            path
        };
        let any = script("tool", "");
        let table = mountinfo.display();
        let tools = Tools {
            openssl: "/bin/false".into(),
            nginx: "/bin/false".into(),
            rm: "/bin/false".into(),
            nft: "/bin/false".into(),
            virsh: "/bin/false".into(),
            libvirtd: "/bin/false".into(),
            qemu: "/bin/false".into(),
            swtpm: "/bin/false".into(),
            virt_fw_vars: "/bin/false".into(),
            systemd_tmpfiles: "/bin/false".into(),
            qemu_arm: "/bin/false".into(),
            virtiofsd: "/bin/false".into(),
            mmdebstrap: "/bin/false".into(),
            mkfs_ext4: "/bin/false".into(),
            rsync: "/bin/false".into(),
            ssh: "/bin/false".into(),
            ssh_keygen: "/bin/false".into(),
            ssh_keyscan: "/bin/false".into(),
            upsd: "/bin/false".into(),
            upsmon: "/bin/false".into(),
            nut_scanner: "/bin/false".into(),
            tailscale: "/bin/false".into(),
            tailscaled: "/bin/false".into(),
            rclone: "/bin/false".into(),
            lsblk: script("lsblk", &format!("cat {}", root.join("lsblk.json").display())),
            // Refuses to write a drive while `read-only` exists, as for a
            // write-protected stick.
            systemd_mount: script(
                "systemd-mount",
                &format!(
                    "for a; do device=$place; place=$a; done\n\
                     case \"$*\" in *,rw,*) [ -f {ro} ] && {{ echo 'write-protected' >&2; exit 1; }} ;; esac\n\
                     options=$(printf '%s\\n' \"$@\" | sed -n 's/^--options=//p')\n\
                     case \",$options,\" in *,ro,*) fs=ro ;; *) fs=rw ;; esac\n\
                     mkdir -p \"$place\"\n\
                     echo \"90 22 8:81 / $place $options - vfat $device $fs\" >> {table}",
                    ro = root.join("read-only").display()
                ),
            ),
            // `--wait` runs the command, as the transient unit would.
            systemd_run: script(
                "systemd-run",
                "case \"$1\" in --wait) while [ \"${1#--}\" != \"$1\" ]; do shift; done; exec \"$@\" ;; esac",
            ),
            // Busy while `busy` exists, unless lazy. The kernel takes the
            // copies at the place in other namespaces with it; a unit whose
            // mounts are in `appears` gets them meanwhile.
            umount: script(
                "umount",
                &format!(
                    "for a; do place=$a; done\n\
                     [ \"$1\" != --lazy ] && [ -f {busy} ] && {{ echo \"umount: $place: target is busy.\" >&2; exit 32; }}\n\
                     grep -v \" $place \" {table} > {table}.new; mv {table}.new {table}\n\
                     for info in {proc}/*/mountinfo; do [ -f \"$info\" ] || continue; \
                     grep -v \" $place \" \"$info\" > \"$info.new\"; mv \"$info.new\" \"$info\"; done\n\
                     [ -f {appears} ] && mkdir -p {proc}/4343 && cp {appears} {proc}/4343/mountinfo\n\
                     exit 0",
                    busy = root.join("busy").display(),
                    proc = root.join("proc").display(),
                    appears = root.join("appears").display(),
                ),
            ),
            rmdir: script("rmdir", "rmdir \"$@\""),
            systemctl: any.clone(),
            smartctl: any.clone(),
            zpool: any.clone(),
            zfs: any.clone(),
            sgdisk: any.clone(),
            wipefs: any.clone(),
            udevadm: any.clone(),
            testparm: any.clone(),
            exportfs: any.clone(),
            smbcontrol: any.clone(),
            smbstatus: any.clone(),
            useradd: any.clone(),
            userdel: any.clone(),
            groupadd: any.clone(),
            groupdel: any.clone(),
            gpasswd: any.clone(),
            smbpasswd: any.clone(),
            pdbedit: any.clone(),
            busctl: any.clone(),
            ip: "/bin/false".into(),
            hostnamectl: "/bin/false".into(),
            timedatectl: any.clone(),
            sshd: any.clone(),
            docker: any.clone(),
            setsid: "/usr/bin/setsid".into(),
            dockerd: any,
        };
        let host = HostPaths {
            mountinfo,
            processes: root.join("proc"),
            removable: root.join("removable"),
            sys_block: root.join("sys-block"),
            agent: script("agent", ""),
            ..HostPaths::default()
        };
        let accounts = AccountFiles {
            passwd: root.join("passwd"),
            group: root.join("group"),
            high_water: root.join("high-water"),
        };
        // The VMs' domains and the host's USB devices, none of them yet.
        let vms = VmPaths {
            domains: root.join("vms"),
            devices: DevicePaths { usb: root.join("usb"), pci: root.join("pci"), ..DevicePaths::default() },
            ..VmPaths::default()
        };
        let paths = Paths { host, accounts, vms, ..Paths::default() };
        let agent =
            Operations::with_paths(Role::System, &tools, Erasable::Policy(ErasePolicy::None), paths).unwrap();
        let host = Self { _dir: dir, root, agent };
        host.plug(&json!([]));
        host
    }

    /// What lsblk lists.
    fn plug(&self, devices: &serde_json::Value) {
        let listing = json!({ "blockdevices": devices }).to_string();
        fs::write(self.root.join("lsblk.json"), listing).unwrap();
    }

    fn stick(&self, mounted: bool) {
        let place = self.place();
        let mount = mounted.then_some(place);
        self.plug(&json!([{
            "kname": "sdf", "type": "disk", "tran": "usb", "rm": true, "ro": false, "fstype": null,
            "uuid": null, "mountpoints": [null],
            "children": [{ "kname": "sdf1", "type": "part", "rm": true, "ro": false, "fstype": "vfat",
                           "uuid": ID, "mountpoints": [mount] }],
        }]));
    }

    fn place(&self) -> String {
        self.root.join("removable").join(ID).display().to_string()
    }

    fn calls(&self) -> Vec<String> {
        let log = fs::read_to_string(self.root.join("calls.log")).unwrap_or_default();
        log.lines().filter(|line| !line.starts_with("lsblk ")).map(str::to_owned).collect()
    }

    fn mountinfo(&self) -> String {
        fs::read_to_string(self.root.join("mountinfo")).unwrap()
    }
}

fn id() -> RemovableId {
    RemovableId::parse(ID).unwrap()
}

#[tokio::test]
async fn a_stick_is_mounted_at_its_place_with_safe_options() {
    let host = Host::new();
    host.stick(false);

    let answer = host.agent.execute(&Request::MountRemovable { id: id() }).await;

    assert_eq!(answer, Response::RemovableMounted { read_only: false });
    let place = host.place();
    assert_eq!(
        host.calls(),
        [format!(
            "systemd-mount --no-ask-password --collect --fsck=no --automount=no --type=vfat \
             --options=nosuid,nodev,noexec,noatime,rw,uid=0,gid=990,fmask=0117,dmask=0007,utf8,shortname=mixed,flush \
             --description=zendiloOS: removable drive {ID} -- /dev/sdf1 {place}"
        )]
    );
    // Asked again, it is mounted already.
    host.stick(true);
    assert_eq!(
        host.agent.execute(&Request::MountRemovable { id: id() }).await,
        Response::RemovableMounted { read_only: false }
    );
    assert_eq!(host.calls().len(), 1);
}

/// A stick on a USB device a VM is given is the VM's: mounted, it would
/// keep the VM from starting with it, so it is never mounted.
#[tokio::test]
async fn a_drive_on_a_usb_device_a_vm_is_given_is_not_mounted() {
    let host = Host::new();
    host.stick(false);
    // sdf1 below the USB device 1-2, a SanDisk stick.
    let device = host.root.join("sys/devices/pci0000:00/0000:00:14.0/usb1/1-2");
    let partition = device.join("1-2:1.0/host6/target6:0:0/6:0:0:0/block/sdf/sdf1");
    fs::create_dir_all(&partition).unwrap();
    for (file, value) in [("idVendor", "0781"), ("idProduct", "5583"), ("bDeviceClass", "00")] {
        fs::write(device.join(file), format!("{value}\n")).unwrap();
    }
    fs::create_dir_all(host.root.join("usb")).unwrap();
    std::os::unix::fs::symlink(&device, host.root.join("usb/1-2")).unwrap();
    fs::remove_dir_all(host.root.join("sys-block/sdf1")).unwrap();
    fs::write(partition.join("dev"), "8:81\n").unwrap();
    std::os::unix::fs::symlink(&partition, host.root.join("sys-block/sdf1")).unwrap();
    // A VM given another device: mounted as ever.
    fs::create_dir_all(host.root.join("vms")).unwrap();
    let domain = |vendor: &str, product: &str| {
        format!(
            "<domain>\n  <devices>\n    <hostdev mode='subsystem' type='usb' managed='yes'>\n      <source>\n        \
             <vendor id='0x{vendor}'/>\n        <product id='0x{product}'/>\n      </source>\n    </hostdev>\n  \
             </devices>\n</domain>\n"
        )
    };
    fs::write(host.root.join("vms/zendiloos-0a1b2c3d4e5f.xml"), domain("046d", "c31c")).unwrap();
    assert_eq!(
        host.agent.execute(&Request::MountRemovable { id: id() }).await,
        Response::RemovableMounted { read_only: false }
    );
    host.agent.execute(&Request::EjectRemovable { id: id(), power_off: false }).await;
    host.stick(false);
    let before = host.calls().len();
    // Given the stick: not mounted.
    fs::write(host.root.join("vms/zendiloos-0a1b2c3d4e5f.xml"), domain("0781", "5583")).unwrap();
    let Response::Error { code, message } = host.agent.execute(&Request::MountRemovable { id: id() }).await
    else {
        panic!("mounted")
    };
    assert_eq!(code, ErrorCode::Forbidden);
    assert!(message.contains("the virtual machine 0a1b2c3d4e5f is given"), "the refusal does not say why");
    assert!(
        !host.calls()[before..].iter().any(|call| call.starts_with("systemd-mount")),
        "a mount was asked for"
    );
}

#[tokio::test]
async fn a_drive_that_cannot_be_written_is_mounted_read_only() {
    let host = Host::new();
    host.stick(false);
    fs::write(host.root.join("read-only"), "").unwrap();

    let answer = host.agent.execute(&Request::MountRemovable { id: id() }).await;

    assert_eq!(answer, Response::RemovableMounted { read_only: true });
    let calls = host.calls();
    assert_eq!(calls.len(), 2, "{calls:?}");
    assert!(calls[1].contains(",ro,uid=0"), "{calls:?}");
}

#[tokio::test]
async fn what_the_checks_refuse_is_never_mounted() {
    let host = Host::new();
    // On a SATA disk: no removable drive.
    host.plug(&json!([{
        "kname": "sda", "type": "disk", "tran": "sata", "rm": false, "ro": false, "mountpoints": [null],
        "children": [{ "kname": "sda1", "type": "part", "fstype": "vfat", "uuid": ID, "mountpoints": [null] }],
    }]));

    let answer = host.agent.execute(&Request::MountRemovable { id: id() }).await;

    let Response::Error { code, message } = answer else { panic!("mounted") };
    assert_eq!(code, ErrorCode::Forbidden);
    assert!(message.contains("no USB or removable disk"), "{message}");
    assert_eq!(host.calls(), Vec::<String>::new());
}

#[tokio::test]
async fn ejecting_unmounts_removes_the_place_and_powers_the_disk_off() {
    let host = Host::new();
    host.stick(false);
    host.agent.execute(&Request::MountRemovable { id: id() }).await;
    host.stick(true);
    assert!(host.mountinfo().contains(&host.place()));

    let answer = host.agent.execute(&Request::EjectRemovable { id: id(), power_off: true }).await;

    assert_eq!(answer, Response::Done);
    let place = host.place();
    let calls = host.calls();
    let agent = host.root.join("agent").display().to_string();
    let umount = host.root.join("umount").display().to_string();
    let rmdir = host.root.join("rmdir").display().to_string();
    assert_eq!(
        calls[1..],
        [
            format!("systemd-run --wait --pipe --collect --quiet {umount} -- {place}"),
            format!("umount -- {place}"),
            format!("systemd-run --wait --pipe --collect --quiet {rmdir} -- {place}"),
            format!("rmdir -- {place}"),
            format!(
                "systemd-run --wait --pipe --collect --quiet --description=zendiloOS: power off sdf {agent} \
                 power-off-drive sdf"
            ),
            "agent power-off-drive sdf".to_owned(),
        ]
    );
    assert!(!host.mountinfo().contains(&place));
    assert!(!host.root.join("removable").join(ID).exists());
}

#[tokio::test]
async fn a_drive_in_use_is_not_ejected() {
    let host = Host::new();
    host.stick(false);
    host.agent.execute(&Request::MountRemovable { id: id() }).await;
    host.stick(true);
    fs::write(host.root.join("busy"), "").unwrap();

    let answer = host.agent.execute(&Request::EjectRemovable { id: id(), power_off: true }).await;

    let Response::Error { code, message } = answer else { panic!("ejected") };
    assert_eq!(code, ErrorCode::Conflict);
    assert!(message.contains("still open"), "{message}");
    assert!(host.mountinfo().contains(&host.place()), "still mounted");
    assert!(!host.calls().iter().any(|call| call.contains("power-off-drive")), "never powered off");
}

/// The backup plugin's units have mounts of their own (`MountFlags=private`)
/// with the folder they write bound in: the host's `umount` succeeds while
/// they write, and the file system lives on in their namespace. Such a
/// drive is neither unmounted nor powered off.
#[tokio::test]
async fn a_drive_a_unit_has_mounted_on_its_own_is_neither_unmounted_nor_powered_off() {
    let host = Host::new();
    host.stick(false);
    host.agent.execute(&Request::MountRemovable { id: id() }).await;
    host.stick(true);
    let unit = host.root.join("proc/4242");
    fs::create_dir_all(&unit).unwrap();
    let place = host.place();
    fs::write(
        unit.join("mountinfo"),
        format!("520 500 8:81 /nas {place}/nas rw,nosuid,nodev,noexec - vfat /dev/sdf1 rw\n"),
    )
    .unwrap();
    fs::write(unit.join("cgroup"), "0::/system.slice/zendiloos-backup-7-run.service\n").unwrap();

    for power_off in [true, false] {
        let answer = host.agent.execute(&Request::EjectRemovable { id: id(), power_off }).await;
        let Response::Error { code, message } = answer else { panic!("ejected") };
        assert_eq!(code, ErrorCode::Conflict);
        assert!(message.contains("zendiloos-backup-7-run.service"), "{message}");
    }
    assert!(host.mountinfo().contains(&place), "still mounted");
    assert!(!host.calls().iter().any(|call| call.starts_with("umount")), "{:?}", host.calls());
    assert!(!host.calls().iter().any(|call| call.contains("power-off-drive")), "never powered off");

    // The unit ended: ejected as ever.
    fs::remove_dir_all(&unit).unwrap();
    assert_eq!(
        host.agent.execute(&Request::EjectRemovable { id: id(), power_off: true }).await,
        Response::Done
    );
}

/// A process of a unit, with the mounts of its namespace.
fn unit(host: &Host, pid: &str, name: &str, mountinfo: &str) -> PathBuf {
    let process = host.root.join("proc").join(pid);
    fs::create_dir_all(&process).unwrap();
    fs::write(process.join("mountinfo"), mountinfo).unwrap();
    fs::write(process.join("cgroup"), format!("0::/system.slice/{name}\n")).unwrap();
    process
}

/// A VM's backup writes to a folder of the drive bound in for its unit
/// (`ReadWritePaths=`): the bind mount and the copy of the drive's mount
/// below it follow the host's, yet the host's `umount` reaches neither and
/// succeeds. Such a drive is not unmounted at all; a mere copy at its place
/// (a sandboxed service's) goes with the host's.
#[tokio::test]
async fn a_drive_with_a_folder_bound_in_for_a_unit_is_not_unmounted() {
    let host = Host::new();
    host.stick(false);
    host.agent.execute(&Request::MountRemovable { id: id() }).await;
    host.stick(true);
    let place = host.place();
    let root = "380 1 0:21 / / ro shared:70 master:1 - ext4 /dev/vda2 rw\n";
    let copy = format!("411 380 8:81 / {place} rw,nosuid shared:71 master:61 - vfat /dev/sdf1 rw\n");
    let bound = format!("412 411 8:81 /vms {place}/vms rw,nosuid shared:72 master:61 - vfat /dev/sdf1 rw\n");
    let elsewhere = "413 380 8:81 /vms /srv/vms rw,nosuid shared:73 master:61 - vfat /dev/sdf1 rw\n";
    let service = unit(&host, "300", "smbd.service", &format!("{root}{copy}"));

    for (name, mounts) in [
        ("zendiloos-vm-backup-0a1b2c3d4e5f.service", format!("{root}{copy}{bound}")),
        ("bound-elsewhere.service", format!("{root}{copy}{elsewhere}")),
    ] {
        let holder = unit(&host, "4242", name, &mounts);
        let answer = host.agent.execute(&Request::EjectRemovable { id: id(), power_off: true }).await;
        let Response::Error { code, message } = answer else { panic!("ejected") };
        assert_eq!(code, ErrorCode::Conflict);
        assert!(message.contains(name) && !message.contains("smbd"), "{message}");
        assert!(host.mountinfo().contains(&place), "still mounted");
        assert!(!host.calls().iter().any(|call| call.starts_with("umount")), "{:?}", host.calls());
        assert!(!host.calls().iter().any(|call| call.contains("power-off-drive")), "never powered off");
        fs::remove_dir_all(&holder).unwrap();
    }

    // The units ended: the sandboxed service's copy goes with the host's.
    assert_eq!(
        host.agent.execute(&Request::EjectRemovable { id: id(), power_off: true }).await,
        Response::Done
    );
    assert!(!fs::read_to_string(service.join("mountinfo")).unwrap().contains(&place));
}

/// A unit that mounts the drive for itself while it is unmounted keeps the
/// file system alive: the drive is mounted at its place again, as it was,
/// and refused as busy.
#[tokio::test]
async fn a_drive_mounted_elsewhere_meanwhile_is_mounted_at_its_place_again() {
    let host = Host::new();
    host.stick(false);
    host.agent.execute(&Request::MountRemovable { id: id() }).await;
    host.stick(true);
    let place = host.place();
    fs::write(host.root.join("appears"), format!("520 500 8:81 /nas {place}/nas rw - vfat /dev/sdf1 rw\n"))
        .unwrap();

    let answer = host.agent.execute(&Request::EjectRemovable { id: id(), power_off: true }).await;

    let Response::Error { code, message } = answer else { panic!("ejected") };
    assert_eq!(code, ErrorCode::Conflict);
    assert!(message.contains("still mounted"), "{message}");
    let mounts = host.calls().iter().filter(|call| call.starts_with("systemd-mount ")).count();
    assert_eq!(mounts, 2, "mounted again: {:?}", host.calls());
    assert!(host.mountinfo().contains(&format!(" {place} ")), "mounted at its place again");
    assert!(host.mountinfo().contains(",rw,"), "writable as before: {}", host.mountinfo());
    assert!(!host.calls().iter().any(|call| call.contains("power-off-drive")), "never powered off");
}

/// A drive mounted before the agent started shows in the agent's own
/// sandbox (`ProtectSystem=strict`) as a read-only copy, while its file
/// system is writable: it is said to be writable, and once an eject was
/// refused after unmounting it, it is mounted at its place again writable,
/// as it was.
#[tokio::test]
async fn a_drive_the_agents_sandbox_shows_read_only_is_writable_all_the_same() {
    let host = Host::new();
    host.stick(true);
    let place = host.place();
    fs::create_dir_all(&place).unwrap();
    fs::write(
        host.root.join("mountinfo"),
        format!(
            "22 1 0:21 / / ro,relatime master:1 - ext4 /dev/vda2 rw\n\
             90 22 8:81 / {place} ro,nosuid,nodev,noexec,noatime master:61 - vfat /dev/sdf1 rw,fmask=0117\n"
        ),
    )
    .unwrap();

    assert_eq!(
        host.agent.execute(&Request::MountRemovable { id: id() }).await,
        Response::RemovableMounted { read_only: false }
    );
    fs::write(host.root.join("appears"), format!("520 500 8:81 /nas {place}/nas rw - vfat /dev/sdf1 rw\n"))
        .unwrap();
    let answer = host.agent.execute(&Request::EjectRemovable { id: id(), power_off: true }).await;
    let Response::Error { code, .. } = answer else { panic!("ejected") };
    assert_eq!(code, ErrorCode::Conflict);
    let again: Vec<String> =
        host.calls().into_iter().filter(|call| call.starts_with("systemd-mount ")).collect();
    assert_eq!(again.len(), 1, "mounted again: {:?}", host.calls());
    assert!(again[0].contains(",rw,") && !again[0].contains(",ro,"), "writable as before: {}", again[0]);
}

#[tokio::test]
async fn drives_pulled_out_are_let_go_of_and_stray_places_removed() {
    let host = Host::new();
    let removable = host.root.join("removable");
    // Pulled out while mounted: its device is gone.
    let pulled = removable.join("9F00-0001");
    fs::create_dir_all(&pulled).unwrap();
    let line = format!("91 22 8:97 / {} rw,nosuid - vfat /dev/sdz1 rw\n", pulled.display());
    fs::write(host.root.join("mountinfo"), host.mountinfo() + &line).unwrap();
    // Still there and mounted: stays.
    host.stick(false);
    host.agent.execute(&Request::MountRemovable { id: id() }).await;
    // Empty, from before; and something that is no place of a drive.
    fs::create_dir_all(removable.join("ABCD-0002")).unwrap();
    fs::create_dir_all(removable.join("not a drive")).unwrap();

    let answer = host.agent.execute(&Request::CleanRemovable {}).await;

    let ids = |list: &[&str]| list.iter().map(|id| RemovableId::parse(id).unwrap()).collect();
    assert_eq!(answer, Response::RemovableCleaned { ids: ids(&["9F00-0001", "ABCD-0002"]) });
    let umount = host.root.join("umount").display().to_string();
    assert!(
        host.calls().contains(&format!(
            "systemd-run --wait --pipe --collect --quiet {umount} --lazy -- {}",
            pulled.display()
        )),
        "{:?}",
        host.calls()
    );
    assert!(!pulled.exists());
    assert!(removable.join(ID).exists() && host.mountinfo().contains(&host.place()));
    assert!(removable.join("not a drive").exists(), "left alone");
}
