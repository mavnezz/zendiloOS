//! Sandboxes against a fake host: `zfs`, `systemctl`, `systemd-run` and
//! `udevadm` replaced by scripts that record their arguments and keep what
//! they made as files; the units, `/dev`, `/proc`, the volumes and apt's
//! sources in a temporary directory.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use tempfile::TempDir;
use zendiloos_agent::config::Tools;
use zendiloos_agent::{Erasable, ErasePolicy, HostPaths, Operations, Paths, SandboxPaths, Server, serve};
use zendiloos_agent_proto::{
    AgentTransport, ErrorCode, PoolName, Request, Response, Role, SandboxBase, SandboxBaseFacts,
    SandboxStorage, UnixTransport, VolumeNumber,
};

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

    async fn run(&self, request: Request) -> Response {
        self.operations.execute(&request).await
    }

    async fn facts(&self) -> (Vec<String>, Option<SandboxStorage>, Vec<SandboxBaseFacts>) {
        match self.run(Request::SandboxHost {}).await {
            Response::SandboxHost { missing, storage, bases, .. } => (missing, storage, bases),
            other => panic!("{other:?}"),
        }
    }

    /// Installs the plugin's programs, as its packages would.
    fn install(&self) {
        for name in
            ["libvirtd", "virsh", "qemu", "qemu-arm", "virtiofsd", "mmdebstrap", "mkfs.ext4", "qboot.rom"]
        {
            fs::write(self.path(name), "").unwrap();
        }
    }
}

fn script(root: &Path, name: &str, body: &str) -> PathBuf {
    let path = root.join(name);
    let log = root.join("calls.log");
    fs::write(&path, format!("#!/bin/sh\necho {name} \"$@\" >> {}\n{body}\n", log.display())).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    path
}

/// The pools `tank` (volume 1) and `cold` (volume 2), zendiloOS's; nothing
/// of the plugin installed.
fn host() -> Host {
    let dir = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    for sub in [
        "units",
        "system-units",
        "state/zvols",
        "volume1/@sandboxes",
        "volume2",
        "dev/zvol",
        "apt/parts",
        "keyrings",
        "generators",
    ] {
        fs::create_dir_all(root.join(sub)).unwrap();
    }
    fs::write(root.join("keyrings/debian-archive-keyring.pgp"), "").unwrap();
    fs::write(root.join("kvm"), "").unwrap();
    fs::write(root.join("vhost-vsock"), "").unwrap();
    fs::write(root.join("cpuinfo"), "processor : 0\nflags : fpu svm\nprocessor : 1\nflags : fpu svm\n")
        .unwrap();
    fs::write(root.join("meminfo"), "MemTotal:        8000000 kB\n").unwrap();
    fs::write(root.join("os-release"), "ID=debian\nVERSION_CODENAME=trixie\n").unwrap();
    fs::write(
        root.join("apt/parts/debian.sources"),
        "Types: deb\nURIs: http://ftp.de.debian.org/debian\nSuites: trixie trixie-updates\nComponents: main\n\n\
         Types: deb\nURIs: http://security.debian.org/debian-security\nSuites: trixie-security\nComponents: main\n",
    )
    .unwrap();
    let state = root.join("state");
    // Datasets are files state/<dataset with + for />; zvols files in
    // state/zvols, their snapshots files beside them ending in @ready, and
    // `clones` in state/clones.<zvol>.
    script(
        &root,
        "zfs",
        &format!(
            "state={state}\nroot={root}\neval last=\\${{$#}}\nname=$(echo \"$last\" | tr / +)\n\
             missing() {{ echo \"cannot open '$last': dataset does not exist\" >&2; exit 1; }}\n\
             case \"$*\" in\n\
             *'-s local -d 0'*) echo 1 ;;\n\
             'get -H -o value zendiloos:volume tank') echo 1 ;;\n\
             'get -H -o value zendiloos:volume cold') echo 2 ;;\n\
             'list -H -o name tank'|'list -H -o name cold') exit 0 ;;\n\
             'list -H -o name -d 1 '*) echo \"$last\"; [ -f \"$state/$last+zendiloos.sandboxes\" ] && echo \"$last/zendiloos.sandboxes\"; true ;;\n\
             'list -H -o name -t filesystem -d 1') for p in tank cold; do echo $p; [ -f \"$state/$p+zendiloos.sandboxes\" ] && echo \"$p/zendiloos.sandboxes\"; done; true ;;\n\
             'list -H -o name -t volume -r '*) [ -f \"$state/$name\" ] || missing\n\
                 for f in \"$state/zvols/$name+\"*; do [ -e \"$f\" ] || continue; case \"$f\" in *@ready) ;; *) basename \"$f\" | tr + / ;; esac; done ;;\n\
             'list -H -p -r -t volume,snapshot -o name,referenced,clones '*) \
                 [ -f \"$state/$name\" ] || missing\n\
                 for f in \"$state/zvols/$name+\"*; do [ -e \"$f\" ] || continue; z=$(basename \"$f\" | tr + /); \
                 case \"$z\" in *@ready) printf '%s\\t810000000\\t%s\\n' \"$z\" \"$(cat \"$state/clones.$(echo \"${{z%@ready}}\" | tr / +)\" 2>/dev/null || echo -)\" ;; \
                 *) printf '%s\\t810000000\\t-\\n' \"$z\" ;; esac; done ;;\n\
             'list -H -o name '*) [ -f \"$state/$name\" ] || [ -f \"$state/zvols/$name\" ] || missing ;;\n\
             'get -H -p -o value referenced '*) echo 812000000 ;;\n\
             'create -s -V '*) [ -e $root/zvol-fails ] && {{ echo 'cannot create: out of space' >&2; exit 1; }}; \
                 touch \"$state/zvols/$name\"; mkdir -p \"$(dirname \"$root/dev/zvol/$last\")\"; \
                 touch $root/zd16; ln -sf $root/zd16 \"$root/dev/zvol/$last\" ;;\n\
             create*) touch \"$state/$name\" ;;\n\
             'snapshot '*) touch \"$state/zvols/$name\" ;;\n\
             'destroy -r '*) [ -e $root/destroy-fails ] && {{ echo 'dataset is busy' >&2; exit 1; }}; \
                 rm -f \"$state/$name\" \"$state/$name+\"* \"$state/zvols/$name\" \"$state/zvols/$name@ready\" ;;\n\
             esac",
            state = state.display(),
            root = root.display(),
        ),
    );
    // The build's unit: as mmdebstrap would, a line or two, then what the
    // unit says at its end; it fails where `build-fails` is.
    script(
        &root,
        "systemd-run",
        &format!(
            "eval last=\\${{$#}}\n\
             case \"$*\" in\n\
             *build-sandbox-base*) echo 'I: chroot architecture amd64 is equal to the host'\"'\"'s architecture'\n\
               echo 'I: downloading packages with apt...'\n\
               mkdir -p {root}/volume1/@sandboxes/build\n\
               [ -e {root}/build-hangs ] && sleep 30\n\
               if [ -e {root}/build-fails ]; then rmdir {root}/volume1/@sandboxes/build; echo '{{\"failed\":{{\"message\":\"mmdebstrap failed\",\"refused\":false}}}}'; exit 1; fi\n\
               mkdir -p {root}/volume1/@sandboxes/base-1; touch {root}/volume1/@sandboxes/base-1/vmlinuz {root}/volume1/@sandboxes/base-1/initrd.img\n\
               rmdir {root}/volume1/@sandboxes/build\n\
               echo '{{\"done\":{{\"debian\":\"13.2\",\"kernel\":\"6.12.57+deb13-cloud-amd64\",\"referenced_bytes\":0}}}}' ;;\n\
             *'rm --recursive'*) while [ \"$1\" != -- ]; do shift; done; shift; rm -rf \"$@\" ;;\n\
             esac",
            root = root.display(),
        ),
    );
    // A unit is active or enabled where a file says so.
    script(
        &root,
        "systemctl",
        &format!(
            "case \"$1\" in is-active) [ -e {root}/active ] ;; is-enabled) [ -e {root}/enabled ] ;; esac",
            root = root.display()
        ),
    );
    script(&root, "udevadm", "");
    script(&root, "zpool", "");
    let operations = operations_at(&root);
    Host { _dir: dir, root, operations }
}

fn operations_at(root: &Path) -> Operations {
    let root = root.to_path_buf();
    let tools = Tools {
        zfs: root.join("zfs"),
        zpool: root.join("zpool"),
        systemctl: root.join("systemctl"),
        systemd_run: root.join("systemd-run"),
        udevadm: root.join("udevadm"),
        libvirtd: root.join("libvirtd"),
        virsh: root.join("virsh"),
        qemu: root.join("qemu"),
        qemu_arm: root.join("qemu-arm"),
        virtiofsd: root.join("virtiofsd"),
        mmdebstrap: root.join("mmdebstrap"),
        mkfs_ext4: root.join("mkfs.ext4"),
        rm: PathBuf::from("/bin/rm"),
        ..Tools::default()
    };
    let paths = Paths {
        host: HostPaths {
            units: root.join("units"),
            volumes: root.clone(),
            agent: PathBuf::from("/usr/libexec/zendiloos/zendiloos-agent"),
            share_mounts: false,
            ..HostPaths::default()
        },
        sandboxes: SandboxPaths {
            kvm: root.join("kvm"),
            vsock: root.join("vhost-vsock"),
            cpuinfo: root.join("cpuinfo"),
            meminfo: root.join("meminfo"),
            qboot: root.join("qboot.rom"),
            system_units: root.join("system-units"),
            apt_sources: root.join("apt/sources.list"),
            apt_sources_parts: root.join("apt/parts"),
            os_release: root.join("os-release"),
            zvols: root.join("dev/zvol"),
            statoverride: root.join("statoverride"),
            libvirt_qemu: PathBuf::from("/var/lib/libvirt/qemu"),
            ssh_generator: root.join("generators/systemd-ssh-generator"),
            keyrings: root.join("keyrings"),
        },
        ..Paths::default()
    };
    Operations::with_paths(Role::System, &tools, Erasable::Policy(ErasePolicy::None), paths).unwrap()
}

fn tank() -> (PoolName, VolumeNumber) {
    (PoolName::parse("tank").unwrap(), VolumeNumber::new(1).unwrap())
}

fn base(number: u32) -> SandboxBase {
    SandboxBase::new(number).unwrap()
}

fn refused(response: Response, says: &str) {
    match response {
        Response::Error { code: ErrorCode::Forbidden, message } => {
            assert!(message.contains(says), "{message}")
        }
        other => panic!("not refused ({says}): {other:?}"),
    }
}

#[tokio::test]
async fn the_hardware_check_and_what_is_missing() {
    let host = host();
    let Response::SandboxHost {
        architecture,
        kvm,
        cpu_virtualization,
        vsock,
        cores,
        memory_bytes,
        missing,
        relay,
        relay_enabled,
        qemu_folder_overridden,
        ssh_generator_masked,
        storage,
        bases,
        unused_storage,
    } = host.run(Request::SandboxHost {}).await
    else {
        panic!("no facts")
    };
    assert!(!relay_enabled && !qemu_folder_overridden && !ssh_generator_masked && unused_storage.is_empty());
    assert_eq!(architecture, zendiloos_agent_proto::ARCHITECTURE);
    assert!(kvm && vsock && !relay);
    if architecture == "amd64" {
        assert_eq!(cpu_virtualization.as_deref(), Some("svm"));
        assert!(
            missing.contains(&"qemu-system-x86".to_owned())
                && missing.contains(&"qemu-system-data".to_owned())
        );
    }
    assert_eq!((cores, memory_bytes), (2, 8_000_000 * 1024));
    for package in ["libvirt-daemon", "libvirt-clients", "virtiofsd", "mmdebstrap", "e2fsprogs"] {
        assert!(missing.contains(&package.to_owned()), "{package}: {missing:?}");
    }
    assert_eq!((storage, bases), (None, Vec::new()));

    fs::remove_file(host.path("vhost-vsock")).unwrap();
    fs::write(host.path("system-units/zendiloos-sandbox-relay.service"), "").unwrap();
    host.install();
    let Response::SandboxHost { vsock, missing, relay, relay_enabled, .. } =
        host.run(Request::SandboxHost {}).await
    else {
        panic!("no facts")
    };
    assert!(!vsock && relay && !relay_enabled && missing.is_empty(), "{missing:?}");

    // What the installation does to the host, each as it is now.
    fs::write(host.path("enabled"), "").unwrap();
    fs::write(host.path("statoverride"), "root root 0751 /var/lib/libvirt/qemu\n").unwrap();
    std::os::unix::fs::symlink("/dev/null", host.path("generators/systemd-ssh-generator")).unwrap();
    let Response::SandboxHost { relay_enabled, qemu_folder_overridden, ssh_generator_masked, .. } =
        host.run(Request::SandboxHost {}).await
    else {
        panic!("no facts")
    };
    assert!(relay_enabled && qemu_folder_overridden && ssh_generator_masked);
}

#[tokio::test]
async fn the_storage_goes_on_one_pool_and_libvirt_never_waits_for_it() {
    let host = host();
    let (pool, volume) = tank();
    // Not before the plugin is installed.
    refused(
        host.run(Request::SetUpSandboxStorage { pool: pool.clone(), volume }).await,
        "install the plugin first",
    );
    host.install();
    // The VMs' drop-in is there already: it stays as it is. One an earlier
    // build wrote for the sandboxes goes: without the pool, libvirt and
    // every VM would not start.
    fs::create_dir_all(host.path("units/libvirtd.service.d")).unwrap();
    fs::write(host.path("units/libvirtd.service.d/zendiloos.conf"), "vms\n").unwrap();
    fs::write(
        host.path("units/libvirtd.service.d/zendiloos-sandboxes.conf"),
        "[Unit]\nRequiresMountsFor=/volume1/@sandboxes\n",
    )
    .unwrap();

    assert_eq!(host.run(Request::SetUpSandboxStorage { pool: pool.clone(), volume }).await, Response::Done);
    let calls = host.calls();
    assert!(
        calls.contains(
            &"zfs create -o mountpoint=legacy -o setuid=off -o devices=off -o exec=off tank/zendiloos.sandboxes"
                .to_owned()
        ),
        "{calls:?}"
    );
    let unit = fs::read_to_string(host.path("units/volume1-\\x40sandboxes.mount")).unwrap();
    assert!(unit.contains("What=tank/zendiloos.sandboxes\n") && unit.contains("Where=/volume1/@sandboxes\n"));
    assert!(unit.contains("Options=nosuid,nodev,noexec\n") && unit.contains("Before=libvirtd.service\n"));
    assert!(!host.path("units/libvirtd.service.d/zendiloos-sandboxes.conf").exists());
    assert_eq!(fs::read_to_string(host.path("units/libvirtd.service.d/zendiloos.conf")).unwrap(), "vms\n");
    // libvirt enabled and started as the VMs' set-up does.
    for wanted in [
        "systemctl enable --now virtlogd.socket",
        "systemctl enable --now libvirtd.socket",
        "systemctl enable libvirtd.service",
        "systemctl restart libvirtd.service",
    ] {
        assert!(calls.iter().any(|call| call == wanted), "{wanted}: {calls:?}");
    }
    let (_, storage, _) = host.facts().await;
    assert_eq!(storage, Some(SandboxStorage { pool: pool.clone(), volume }));

    // Again on the same pool: nothing new; on another: refused.
    assert_eq!(host.run(Request::SetUpSandboxStorage { pool: pool.clone(), volume }).await, Response::Done);
    let cold = Request::SetUpSandboxStorage {
        pool: PoolName::parse("cold").unwrap(),
        volume: VolumeNumber::new(2).unwrap(),
    };
    refused(host.run(cold).await, "on tank already");
    assert!(!host.path("units/volume2-\\x40sandboxes.mount").exists());
    assert!(!host.path("units/libvirtd.service.d/zendiloos-sandboxes.conf").exists());

    // A pool with the storage on it is not destroyed.
    let destroy = Request::DestroyPool { name: pool, volume };
    refused(host.run(destroy).await, "the sandboxes' storage lies on this pool");
}

async fn set_up(host: &Host) {
    host.install();
    let (pool, volume) = tank();
    assert_eq!(host.run(Request::SetUpSandboxStorage { pool, volume }).await, Response::Done);
}

#[tokio::test]
async fn a_base_is_built_in_its_unit_and_kept_with_ready() {
    let host = host();
    let (pool, volume) = tank();
    let build = || Request::BuildSandboxBase { pool: pool.clone(), volume, base: base(1) };
    refused(host.run(build()).await, "not installed");
    host.install();
    refused(host.run(build()).await, "not set up");
    set_up(&host).await;
    let before = host.calls().len();

    let Response::SandboxBaseBuilt { built } = host.run(build()).await else { panic!("not built") };
    assert_eq!((built.debian.as_str(), built.kernel.as_str()), ("13.2", "6.12.57+deb13-cloud-amd64"));
    assert_eq!(built.referenced_bytes, 812_000_000);
    let calls = host.calls().split_off(before);
    let position = |wanted: &str| {
        calls
            .iter()
            .position(|call| call.starts_with(wanted))
            .unwrap_or_else(|| panic!("{wanted}: {calls:?}"))
    };
    // The tree's dataset may run programs, never set-user-ID ones; the
    // zvol is thin and shows no partitions.
    let tree = position(
        "zfs create -o mountpoint=legacy -o exec=on -o setuid=off -o devices=off -o compression=lz4 \
         tank/zendiloos.sandboxes/build",
    );
    let zvol = position(
        "zfs create -s -V 4G -o volblocksize=16k -o compression=lz4 -o volmode=dev tank/zendiloos.sandboxes/base-1",
    );
    let unit = position("systemd-run --unit=zendiloos-sandbox-base.service");
    let ready = position("zfs snapshot tank/zendiloos.sandboxes/base-1@ready");
    let gone = position("zfs destroy -r tank/zendiloos.sandboxes/build");
    assert!(tree < zvol && zvol < unit && unit < ready && ready < gone, "{calls:?}");
    // The unit may write the sandboxes' folder and open the zvol alone.
    assert!(calls[unit].contains("--property=ReadWritePaths=/volume1/@sandboxes "), "{}", calls[unit]);
    assert!(calls[unit].contains("--property=DeviceAllow=/zd16 rw"), "{}", calls[unit]);
    assert!(calls[unit].contains(" build-sandbox-base "), "{}", calls[unit]);

    let (_, _, bases) = host.facts().await;
    assert_eq!(bases.len(), 1);
    assert!(bases[0].ready && bases[0].clones == 0, "{bases:?}");
    // Not twice.
    refused(host.run(build()).await, "base-1 is there already");
}

#[tokio::test]
async fn what_a_failed_build_leaves_goes() {
    let host = host();
    set_up(&host).await;
    let (pool, volume) = tank();
    fs::write(host.path("build-fails"), "").unwrap();
    let build = || Request::BuildSandboxBase { pool: pool.clone(), volume, base: base(2) };
    match host.run(build()).await {
        Response::Error { code: ErrorCode::Failed, message } => {
            assert!(message.contains("mmdebstrap failed"), "{message}")
        }
        other => panic!("{other:?}"),
    }
    let calls = host.calls();
    assert!(!calls.iter().any(|call| call.contains("@ready")), "{calls:?}");
    assert!(calls.contains(&"zfs destroy -r tank/zendiloos.sandboxes/base-2".to_owned()), "{calls:?}");
    assert!(calls.contains(&"zfs destroy -r tank/zendiloos.sandboxes/build".to_owned()), "{calls:?}");
    let (_, _, bases) = host.facts().await;
    assert!(bases.is_empty(), "{bases:?}");

    // A zvol that could not be made leaves no tree behind either.
    fs::remove_file(host.path("build-fails")).unwrap();
    fs::write(host.path("zvol-fails"), "").unwrap();
    assert!(matches!(host.run(build()).await, Response::Error { code: ErrorCode::Failed, .. }));
    assert!(!host.path("state/tank+zendiloos.sandboxes+build").exists());
    fs::remove_file(host.path("zvol-fails")).unwrap();
    assert!(matches!(host.run(build()).await, Response::SandboxBaseBuilt { .. }));
}

#[tokio::test]
async fn a_base_goes_only_while_no_disk_is_cloned_from_it() {
    let host = host();
    set_up(&host).await;
    let (pool, volume) = tank();
    let built = host.run(Request::BuildSandboxBase { pool: pool.clone(), volume, base: base(1) }).await;
    assert!(matches!(built, Response::SandboxBaseBuilt { .. }), "{built:?}");
    let remove = || Request::RemoveSandboxBase { pool: pool.clone(), volume, base: base(1) };

    // A sandbox's system disk is a clone of its @ready.
    let clones = host.path("state/clones.tank+zendiloos.sandboxes+base-1");
    fs::write(&clones, "tank/zendiloos.sandboxes/0a1b2c3d4e5f-system").unwrap();
    refused(host.run(remove()).await, "the system disk of 1 sandboxes");
    assert!(host.path("volume1/@sandboxes/base-1/vmlinuz").exists());

    fs::remove_file(&clones).unwrap();
    assert_eq!(host.run(remove()).await, Response::Done);
    assert!(!host.path("volume1/@sandboxes/base-1").exists(), "its kernel goes too");
    let calls = host.calls();
    assert!(calls.contains(&"zfs destroy -r tank/zendiloos.sandboxes/base-1".to_owned()), "{calls:?}");
    let rm = calls.iter().find(|call| call.contains("rm --recursive")).unwrap();
    assert!(rm.contains("--property=ReadWritePaths=/volume1/@sandboxes "), "{rm}");
    assert!(rm.ends_with("--one-file-system -- /volume1/@sandboxes/base-1"), "{rm}");
    let (_, _, bases) = host.facts().await;
    assert!(bases.is_empty());
    // One that is gone already is no failure.
    assert_eq!(host.run(remove()).await, Response::Done);
}

#[tokio::test]
async fn the_storage_is_mounted_again_with_its_pool() {
    let host = host();
    set_up(&host).await;
    fs::remove_file(host.path("units/volume1-\\x40sandboxes.mount")).unwrap();
    let (pool, volume) = tank();
    let mounted = host.run(Request::MountVolume { pool, volume, shares: Vec::new() }).await;
    assert!(matches!(mounted, Response::VolumeMounted { .. }), "{mounted:?}");
    assert!(host.path("units/volume1-\\x40sandboxes.mount").exists());
    assert!(!host.path("units/libvirtd.service.d/zendiloos-sandboxes.conf").exists(), "libvirt never waits");
}

/// A second pool that carries the dataset (imported from another
/// installation) keeps it unmounted: the storage zendiloOS set up stays
/// the one, its plugin works on, and the second pool can be deleted.
#[tokio::test]
async fn a_second_pool_with_the_dataset_leaves_the_storage_as_it_is() {
    let host = host();
    set_up(&host).await;
    fs::write(host.path("state/cold+zendiloos.sandboxes"), "").unwrap();
    let cold = (PoolName::parse("cold").unwrap(), VolumeNumber::new(2).unwrap());
    let mounted =
        host.run(Request::MountVolume { pool: cold.0.clone(), volume: cold.1, shares: Vec::new() }).await;
    assert!(matches!(mounted, Response::VolumeMounted { .. }), "{mounted:?}");
    assert!(!host.path("units/volume2-\\x40sandboxes.mount").exists());
    let Response::SandboxHost { storage, unused_storage, .. } = host.run(Request::SandboxHost {}).await
    else {
        panic!("no facts")
    };
    let (pool, volume) = tank();
    assert_eq!(storage, Some(SandboxStorage { pool: pool.clone(), volume }), "the storage stays");
    assert_eq!(unused_storage, std::slice::from_ref(&cold.0), "the page says the other");
    // Set up again on its pool: still one; builds go on.
    assert_eq!(host.run(Request::SetUpSandboxStorage { pool: pool.clone(), volume }).await, Response::Done);
    let built = host.run(Request::BuildSandboxBase { pool, volume, base: base(1) }).await;
    assert!(matches!(built, Response::SandboxBaseBuilt { .. }), "{built:?}");
    // The second pool is not held by the sandboxes.
    if let Response::Error { message, .. } =
        host.run(Request::DestroyPool { name: cold.0, volume: cold.1 }).await
    {
        assert!(!message.contains("sandboxes"), "{message}");
    }
}

/// Two set-ups at once on two pools: one storage, one unit.
#[tokio::test]
async fn two_set_ups_at_once_make_one_storage() {
    let host = host();
    host.install();
    let (pool, volume) = tank();
    let tank = Request::SetUpSandboxStorage { pool, volume };
    let cold = Request::SetUpSandboxStorage {
        pool: PoolName::parse("cold").unwrap(),
        volume: VolumeNumber::new(2).unwrap(),
    };
    let (first, second) = tokio::join!(host.run(tank), host.run(cold));
    let done = [&first, &second].iter().filter(|answer| ***answer == Response::Done).count();
    assert_eq!(done, 1, "{first:?} {second:?}");
    let units = fs::read_dir(host.path("units"))
        .unwrap()
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().ends_with("-\\x40sandboxes.mount"))
        .count();
    assert_eq!(units, 1);
}

/// The storage comes off its pool once nothing is on it, and the pool can
/// be deleted then.
#[tokio::test]
async fn the_storage_comes_off_its_pool_once_empty() {
    let host = host();
    set_up(&host).await;
    let (pool, volume) = tank();
    let built = host.run(Request::BuildSandboxBase { pool: pool.clone(), volume, base: base(1) }).await;
    assert!(matches!(built, Response::SandboxBaseBuilt { .. }), "{built:?}");
    let remove = || Request::RemoveSandboxStorage { pool: pool.clone(), volume };
    refused(host.run(remove()).await, "tank/zendiloos.sandboxes/base-1 is on the sandboxes' storage");
    assert!(host.path("units/volume1-\\x40sandboxes.mount").exists());
    // Nor on another pool than the storage's.
    let cold = Request::RemoveSandboxStorage {
        pool: PoolName::parse("cold").unwrap(),
        volume: VolumeNumber::new(2).unwrap(),
    };
    refused(host.run(cold).await, "the sandboxes' storage is on tank");

    let removed = host.run(Request::RemoveSandboxBase { pool: pool.clone(), volume, base: base(1) }).await;
    assert_eq!(removed, Response::Done);
    // What a build cut off left goes along.
    fs::write(host.path("state/zvols/tank+zendiloos.sandboxes+base-2"), "").unwrap();
    let before = host.calls().len();
    assert_eq!(host.run(remove()).await, Response::Done);
    let calls = host.calls().split_off(before);
    let position = |wanted: &str| {
        calls.iter().position(|call| call == wanted).unwrap_or_else(|| panic!("{wanted}: {calls:?}"))
    };
    let stopped = position("systemctl stop volume1-\\x40sandboxes.mount");
    let destroyed = position("zfs destroy -r tank/zendiloos.sandboxes");
    assert!(stopped < destroyed, "{calls:?}");
    assert!(!calls.iter().any(|call| call.contains("destroy -R") || call.contains("destroy -r tank ")));
    assert!(!host.path("units/volume1-\\x40sandboxes.mount").exists());
    assert!(!host.path("state/tank+zendiloos.sandboxes").exists());
    let (_, storage, _) = host.facts().await;
    assert_eq!(storage, None);
    // The pool is not held by the sandboxes any more.
    if let Response::Error { message, .. } = host.run(Request::DestroyPool { name: pool, volume }).await {
        assert!(!message.contains("sandboxes"), "{message}");
    }
}

/// The agent behind its socket, on `host`'s fake machine.
fn serving(host: &Host) -> (PathBuf, tokio::sync::oneshot::Sender<()>) {
    use std::os::unix::fs::MetadataExt;
    let socket = host.path("agent.sock");
    let listener = tokio::net::UnixListener::bind(&socket).unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let uid = fs::metadata(&host.root).unwrap().uid();
    let server = Server::new(operations_at(&host.root), uid);
    tokio::spawn(serve(listener, server, async {
        let _ = stopped.await;
    }));
    (socket, stop)
}

/// A build cut off because the agent stops (an update, a restart) leaves
/// nothing: its unit stopped, its zvol and tree destroyed, though the
/// request no longer waits for a turn.
#[tokio::test]
async fn a_build_cut_off_by_the_agents_stop_leaves_nothing() {
    let host = host();
    set_up(&host).await;
    let (pool, volume) = tank();
    fs::write(host.path("build-hangs"), "").unwrap();
    let (socket, stop) = serving(&host);
    let client = UnixTransport::new(&socket, Duration::from_secs(60));
    let building = tokio::spawn(async move {
        client.call(Request::BuildSandboxBase { pool, volume, base: base(1) }, None).await
    });
    for _ in 0..100 {
        if host.path("volume1/@sandboxes/build").exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(host.path("state/zvols/tank+zendiloos.sandboxes+base-1").exists(), "being built");
    let _ = stop.send(());
    let answer = building.await.unwrap().unwrap();
    assert!(matches!(&answer, Response::Error { message, .. } if message.contains("stopped")), "{answer:?}");
    let calls = host.calls();
    assert!(calls.contains(&"systemctl stop zendiloos-sandbox-base.service".to_owned()), "{calls:?}");
    assert!(!host.path("state/zvols/tank+zendiloos.sandboxes+base-1").exists(), "{calls:?}");
    assert!(!host.path("state/tank+zendiloos.sandboxes+build").exists(), "{calls:?}");
    assert!(!host.path("volume1/@sandboxes/build").exists(), "the tree's folder goes too: {calls:?}");
    assert!(!calls.iter().any(|call| call.contains("@ready")), "{calls:?}");
}

/// What a build cut off by a power loss left (a zvol without `@ready`, the
/// tree's dataset, their folders) goes at the agent's start, and before
/// the next build where it is still there.
#[tokio::test]
async fn what_a_cut_off_build_left_goes_at_the_start_and_before_the_next_build() {
    let leave = |host: &Host| {
        fs::write(host.path("state/zvols/tank+zendiloos.sandboxes+base-3"), "").unwrap();
        fs::write(host.path("state/tank+zendiloos.sandboxes+build"), "").unwrap();
        fs::create_dir_all(host.path("volume1/@sandboxes/base-3")).unwrap();
        fs::write(host.path("volume1/@sandboxes/base-3/vmlinuz"), "").unwrap();
        fs::create_dir_all(host.path("volume1/@sandboxes/build")).unwrap();
        // A removal cut off before the kernel's folder went.
        fs::create_dir_all(host.path("volume1/@sandboxes/base-2")).unwrap();
    };
    let gone = |host: &Host| {
        for left in [
            "state/zvols/tank+zendiloos.sandboxes+base-3",
            "state/tank+zendiloos.sandboxes+build",
            "volume1/@sandboxes/base-3",
            "volume1/@sandboxes/base-2",
            "volume1/@sandboxes/build",
        ] {
            assert!(!host.path(left).exists(), "{left}: {:?}", host.calls());
        }
    };
    let host = host();
    set_up(&host).await;
    let (pool, volume) = tank();
    let built = host.run(Request::BuildSandboxBase { pool: pool.clone(), volume, base: base(1) }).await;
    assert!(matches!(built, Response::SandboxBaseBuilt { .. }), "{built:?}");

    // At the start: a unit nobody waits for is stopped first.
    leave(&host);
    fs::write(host.path("active"), "").unwrap();
    host.operations.recover().await;
    for _ in 0..100 {
        if !host.path("state/zvols/tank+zendiloos.sandboxes+base-3").exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    gone(&host);
    assert!(host.calls().contains(&"systemctl stop zendiloos-sandbox-base.service".to_owned()));
    assert!(host.path("state/zvols/tank+zendiloos.sandboxes+base-1@ready").exists(), "a ready one stays");
    assert!(host.path("volume1/@sandboxes/base-1/vmlinuz").exists(), "its kernel too");

    // Before the next build.
    fs::remove_file(host.path("active")).unwrap();
    leave(&host);
    let built = host.run(Request::BuildSandboxBase { pool, volume, base: base(4) }).await;
    assert!(matches!(built, Response::SandboxBaseBuilt { .. }), "{built:?}");
    gone(&host);
    let (_, _, bases) = host.facts().await;
    let numbers: Vec<u32> = bases.iter().map(|facts| facts.base.get()).collect();
    assert_eq!(numbers, [1, 4]);
}
