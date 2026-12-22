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
use zendiloos_agent::{
    AccountFiles, Erasable, ErasePolicy, HostPaths, Operations, Paths, SandboxPaths, Server, serve,
};
use zendiloos_agent_proto::{
    AgentTransport, AppFolder, CheckpointWhy, ErrorCode, PoolName, Request, Response, Role, SandboxBase,
    SandboxBaseFacts, SandboxChangeKind, SandboxId, SandboxShare, SandboxSpec, SandboxStorage, ShareName,
    SnapshotLabel, SnapshotNote, UnixTransport, VolumeNumber,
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
             if [ -e $root/pool-gone ]; then case \"$last\" in tank*) missing ;; esac; fi\n\
             case \"$*\" in\n\
             *'-s local -d 0'*) echo 1 ;;\n\
             'get -H -o value zendiloos:volume tank') echo 1 ;;\n\
             'get -H -o value zendiloos:volume cold') echo 2 ;;\n\
             'list -H -o name tank'|'list -H -o name cold') exit 0 ;;\n\
             'list -H -o name -d 1 '*) echo \"$last\"; for f in \"$state/$last+\"*; do [ -f \"$f\" ] || continue; \
                 rest=${{f#\"$state/$last+\"}}; case \"$rest\" in *+*|*@*) ;; *) echo \"$last/$rest\" ;; esac; done; true ;;\n\
             'get -H -p -d 1 -t snapshot -o name,property,value,source creation,used,zendiloos:sandbox,zendiloos:checkpoint '*) \
                 for f in \"$state/$name@\"*; do case \"$f\" in *.props|*.inherited) continue ;; esac; [ -f \"$f\" ] || continue; \
                 snap=$(basename \"$f\" | tr + /); props=$(cat \"$f.props\" 2>/dev/null); source=local; \
                 [ -f \"$f.inherited\" ] && {{ props=$(cat \"$f.inherited\"); source=\"inherited from $last\"; }}; \
                 sandbox=$(echo \"$props\" | sed -n 's/.*zendiloos:sandbox=\\([0-9a-f]*\\).*/\\1/p'); \
                 why=$(echo \"$props\" | sed -n 's/.*zendiloos:checkpoint=\\([a-z]*\\).*/\\1/p'); \
                 printf '%s\\tcreation\\t%s\\t-\\n%s\\tused\\t4096\\t-\\n' \"$snap\" \"$(stat -c %Y \"$f\")\" \"$snap\"; \
                 printf '%s\\tzendiloos:sandbox\\t%s\\t%s\\n' \"$snap\" \"${{sandbox:--}}\" \"$([ -n \"$sandbox\" ] && echo \"$source\" || echo -)\"; \
                 printf '%s\\tzendiloos:checkpoint\\t%s\\t%s\\n' \"$snap\" \"${{why:--}}\" \"$([ -n \"$why\" ] && echo \"$source\" || echo -)\"; \
                 done; true ;;\n\
             'get -H -p -o value creation '*) [ -f \"$state/$name\" ] || missing; stat -c %Y \"$state/$name\" ;;\n\
             'get -H -o value,source zendiloos:sandbox '*) [ -f \"$state/$name\" ] || missing; \
                 sandbox=$(sed -n 's/.*zendiloos:sandbox=\\([0-9a-f]*\\).*/\\1/p' \"$state/$name.props\" 2>/dev/null); \
                 inherited=$(sed -n 's/.*zendiloos:sandbox=\\([0-9a-f]*\\).*/\\1/p' \"$state/$name.inherited\" 2>/dev/null); \
                 if [ -n \"$sandbox\" ]; then printf '%s\\tlocal\\n' \"$sandbox\"; \
                 elif [ -n \"$inherited\" ]; then printf '%s\\tinherited from %s\\n' \"$inherited\" \"${{last%@*}}\"; \
                 else printf -- '-\\t-\\n'; fi ;;\n\
             'diff -H -F '*) cat $root/diff.out; [ -f $root/diff.err ] && cat $root/diff.err >&2; true ;;\n\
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
             'get -H -p -o value volsize '*) [ -f \"$state/zvols/$name\" ] || missing; cat \"$state/zvols/$name\" ;;\n\
             'set volsize='*) v=${{2#volsize=}}; echo $(( ${{v%G}} * 1073741824 )) > \"$state/zvols/$name\" ;;\n\
             'clone '*) v=$(echo \"$*\" | sed -n 's/.*volsize=\\([0-9]*\\)G.*/\\1/p'); \
                 echo $(( ${{v:-4}} * 1073741824 )) > \"$state/zvols/$name\"; ln -sf $root/zd16 \"$root/dev/zvol/$last\" ;;\n\
             'create -s -V '*) [ -e $root/zvol-fails ] && {{ echo 'cannot create: out of space' >&2; exit 1; }}; \
                 echo $(( ${{4%G}} * 1073741824 )) > \"$state/zvols/$name\"; mkdir -p \"$(dirname \"$root/dev/zvol/$last\")\"; \
                 touch $root/zd16; ln -sf $root/zd16 \"$root/dev/zvol/$last\" ;;\n\
             create*) touch \"$state/$name\" ;;\n\
             'snapshot -o zendiloos:note='*) touch \"$state/$name\"; echo \"$*\" > \"$state/$name.props\" ;;\n\
             'snapshot '*) touch \"$state/zvols/$name\" ;;\n\
             'destroy '*@*) rm -f \"$state/$name\" \"$state/$name.props\" ;;\n\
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
             *sandbox-up*) if [ -e {root}/no-pins ]; then mkdir -p {root}/run/$(echo \"$*\" | sed -n 's/.*sandbox-down \\([0-9a-f]*\\).*/\\1/p'); exit 0; fi\n\
               while [ \"${{1#--}}\" != \"$1\" ]; do shift; done; exec \"$@\" ;;\n\
             *' on the accounts '*|*sandbox-files*|*sandbox-undo*) while [ \"${{1#--}}\" != \"$1\" ]; do shift; done; exec \"$@\" ;;\n\
             *sandbox-down*) rm -rf {root}/run/\"$last\" ;;\n\
             *'-folder '*) [ -e {root}/folder-unit-fails ] && exit 1; true ;;\n\
             esac",
            root = root.display(),
        ),
    );
    // A unit is active or enabled where a file says so.
    script(
        &root,
        "systemctl",
        &format!(
            "case \"$1\" in is-active) [ -e {root}/active ] ;; is-enabled) [ -e {root}/enabled ] ;;\n\
             show) if [ -e \"{root}/active-$4\" ]; then echo active; else echo inactive; fi ;;\n\
             list-units) cat {root}/units.list 2>/dev/null; true ;;\n\
             stop) rm -f \"{root}/active-$2\"; case \"$2\" in *-folder.*|*-undo.service) ;; zendiloos-sandbox-*.service) id=${{2#zendiloos-sandbox-}}; rm -rf {root}/run/${{id%.service}} ;; esac ;; esac",
            root = root.display()
        ),
    );
    script(&root, "udevadm", "");
    script(
        &root,
        "zpool",
        &format!(
            "[ \"$*\" = 'list -H -o name' ] && {{ [ -e {}/pool-gone ] || echo tank; echo cold; }}; true",
            root.display()
        ),
    );
    // The accounts, and the shadow tools on them.
    fs::write(
        root.join("passwd"),
        "root:x:0:0::/root:/bin/bash\nalice:x:2001:989::/nonexistent:/usr/sbin/nologin\n",
    )
    .unwrap();
    fs::write(root.join("group"), "root:x:0:\nkvm:x:992:\nzendiloos-files:x:990:\nzendiloos-users:x:989:\n")
        .unwrap();
    let (passwd, group) = (root.join("passwd"), root.join("group"));
    let (passwd, group) = (passwd.display(), group.display());
    script(&root, "groupadd", &format!("eval name=\\${{$#}}\necho \"$name:x:996:\" >> {group}"));
    script(
        &root,
        "useradd",
        &format!(
            "eval name=\\${{$#}}\nwhile [ \"$1\" != --groups ]; do shift; done; own=$2\n\
             echo \"$name:x:995:992:zendiloOS sandbox:/nonexistent:/usr/sbin/nologin\" >> {passwd}\n\
             sed -i \"s/^$own:x:\\([0-9]*\\):\\$/$own:x:\\1:$name/\" {group}"
        ),
    );
    script(&root, "userdel", &format!("eval name=\\${{$#}}\nsed -i \"/^$name:/d\" {passwd}"));
    script(&root, "groupdel", &format!("eval name=\\${{$#}}\nsed -i \"/^$name:/d\" {group}"));
    fs::write(root.join("arcstats"), "name type data\nc_min 4 536870912\n").unwrap();
    fs::write(root.join("boot_id"), "boot-1\n").unwrap();
    fs::create_dir_all(root.join("guest")).unwrap();
    fs::write(root.join("guest/zendiloos-sandbox-guest"), "").unwrap();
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
        useradd: root.join("useradd"),
        userdel: root.join("userdel"),
        groupadd: root.join("groupadd"),
        groupdel: root.join("groupdel"),
        ..Tools::default()
    };
    let paths = Paths {
        host: HostPaths {
            units: root.join("units"),
            volumes: root.clone(),
            // Its units' commands run for real where they touch nothing of
            // the host's: the run directory, a kernel's copy, the tools disk.
            agent: PathBuf::from(env!("CARGO_BIN_EXE_zendiloos-agent")),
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
            run: root.join("run"),
            guest_files: root.join("guest"),
            domains: root.join("domains"),
            arcstats: root.join("arcstats"),
            boot_id: root.join("boot_id"),
            started: root.join("started"),
            localtime: root.join("localtime"),
        },
        accounts: AccountFiles {
            passwd: root.join("passwd"),
            group: root.join("group"),
            high_water: root.join("high-water"),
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

/// What a start answers that took no checkpoint.
const STARTED: Response = Response::SandboxStarted { checkpoint: None };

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
        bases_known,
        unused_storage,
    } = host.run(Request::SandboxHost {}).await
    else {
        panic!("no facts")
    };
    assert!(!relay_enabled && !qemu_folder_overridden && !ssh_generator_masked && unused_storage.is_empty());
    assert_eq!(architecture, zendiloos_agent_proto::ARCHITECTURE);
    assert!(kvm && vsock && !relay && !bases_known);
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
    // The drop-ins earlier builds wrote for the VMs' locations and for the
    // sandboxes go: without one of the pools, libvirt and every VM would
    // not start.
    fs::create_dir_all(host.path("units/libvirtd.service.d")).unwrap();
    fs::write(
        host.path("units/libvirtd.service.d/zendiloos.conf"),
        "[Unit]\nRequiresMountsFor=/volume1/@vms\n",
    )
    .unwrap();
    fs::write(
        host.path("units/libvirtd.service.d/zendiloos-sandboxes.conf"),
        "[Unit]\nRequiresMountsFor=/volume1/@sandboxes\n",
    )
    .unwrap();

    assert_eq!(host.run(Request::SetUpSandboxStorage { pool: pool.clone(), volume }).await, Response::Done);
    let calls = host.calls();
    assert!(
        calls.contains(
            &"zfs create -o mountpoint=legacy -o setuid=off -o devices=off -o exec=off -o volmode=dev tank/zendiloos.sandboxes"
                .to_owned()
        ),
        "{calls:?}"
    );
    let unit = fs::read_to_string(host.path("units/volume1-\\x40sandboxes.mount")).unwrap();
    assert!(unit.contains("What=tank/zendiloos.sandboxes\n") && unit.contains("Where=/volume1/@sandboxes\n"));
    assert!(unit.contains("Options=nosuid,nodev,noexec\n") && unit.contains("Before=libvirtd.service\n"));
    assert!(!host.path("units/libvirtd.service.d/zendiloos-sandboxes.conf").exists());
    assert!(!host.path("units/libvirtd.service.d/zendiloos.conf").exists());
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
    let remove = || Request::RemoveSandboxStorage { pool: pool.clone(), volume, pool_gone: false };
    refused(host.run(remove()).await, "tank/zendiloos.sandboxes/base-1 is on the sandboxes' storage");
    assert!(host.path("units/volume1-\\x40sandboxes.mount").exists());
    // Nor on another pool than the storage's.
    let cold = Request::RemoveSandboxStorage {
        pool: PoolName::parse("cold").unwrap(),
        volume: VolumeNumber::new(2).unwrap(),
        pool_gone: false,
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
    let left = [
        "state/zvols/tank+zendiloos.sandboxes+base-3",
        "state/tank+zendiloos.sandboxes+build",
        "volume1/@sandboxes/base-3",
        "volume1/@sandboxes/base-2",
        "volume1/@sandboxes/build",
    ];
    let gone = |host: &Host| {
        for left in left {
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
    // The recovery goes on in the background: everything it removes is
    // waited for, not only the zvol (the folders go last, in a unit).
    for _ in 0..200 {
        if left.iter().all(|left| !host.path(left).exists()) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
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

// A sandbox's life.

/// libvirt as a script: a domain's state is the file `domains-state/<name>`.
fn fake_virsh(root: &Path) {
    let states = root.join("domain-states");
    fs::create_dir_all(&states).unwrap();
    script(
        root,
        "virsh",
        &format!(
            "states={states}\nroot={root}\nshift 2\neval last=\\${{$#}}\n\
             case \"$1\" in\n\
             domstate) [ -f \"$states/$last\" ] || {{ echo \"error: failed to get domain '$last'\" >&2; exit 1; }}; cat \"$states/$last\" ;;\n\
             list) if [ \"$2 $3\" = '--all --name' ]; then ls \"$states\"; else echo ' Id   Name   State'; echo '----'; \
               for f in \"$states\"/*; do [ -e \"$f\" ] || continue; echo \" -    $(basename \"$f\")   $(cat \"$f\")\"; done; fi ;;\n\
             define) name=$(sed -n 's/.*<name>\\(.*\\)<\\/name>.*/\\1/p' \"$last\"); cp \"$last\" \"$root/defined.$name.xml\"; \
               [ -f \"$states/$name\" ] || echo 'shut off' > \"$states/$name\" ;;\n\
             start) [ -e $root/start-fails ] && {{ echo 'error: unsupported configuration' >&2; exit 1; }}; echo running > \"$states/$last\" ;;\n\
             shutdown) [ -e $root/guest-ignores-shutdown ] || echo 'shut off' > \"$states/$last\" ;;\n\
             destroy) [ -f \"$states/$last\" ] && echo 'shut off' > \"$states/$last\" ;;\n\
             resume) echo running > \"$states/$last\" ;;\n\
             undefine) rm -f \"$states/$last\" ;;\n\
             dumpxml) if [ -f \"$root/running.$last.xml\" ]; then cat \"$root/running.$last.xml\"; else cat \"$root/defined.$last.xml\"; fi ;;\n\
             domstats) for f in \"$states\"/*; do [ -e \"$f\" ] || continue; [ \"$(cat \"$f\")\" = running ] || continue; \
               echo \"Domain: '$(basename \"$f\")'\"; echo '  cpu.time=1000'; echo '  balloon.maximum=4194304'; echo; done; \
               [ -f $root/vm-running ] && {{ echo \"Domain: 'zendiloos-0a1b2c3d4e6f'\"; echo '  balloon.maximum=2097152'; }}; true ;;\n\
             esac",
            states = states.display(),
            root = root.display(),
        ),
    );
}

/// Installed, the storage on tank, base 1 built, libvirt a script, mkfs
/// one that makes nothing.
async fn life_host() -> Host {
    let host = host();
    set_up(&host).await;
    let (pool, volume) = tank();
    let built = host.run(Request::BuildSandboxBase { pool, volume, base: base(1) }).await;
    assert!(matches!(built, Response::SandboxBaseBuilt { .. }), "{built:?}");
    fake_virsh(&host.root);
    script(&host.root, "mkfs.ext4", "");
    host
}

fn spec(id: &str, change: impl FnOnce(&mut serde_json::Value)) -> SandboxSpec {
    let mut json = serde_json::json!({
        "id": id,
        "uuid": "8b45cec4-586f-4885-973a-9e24c63b82fe",
        "storage": {"pool": "tank", "volume": 1},
        "base": 1,
        "cid": 1000,
        "vcpus": 2,
        "memory_mib": 4096,
        "system_gib": 32,
        "home_gib": 8,
        "account": "alice",
        "folder": null,
        "autostart": false,
        "guest": "{\"version\":1,\"name\":\"website\"}"
    });
    change(&mut json);
    serde_json::from_value(json).unwrap()
}

const ID: &str = "0a1b2c3d4e5f";

fn sandbox_id() -> SandboxId {
    SandboxId::parse(ID).unwrap()
}

fn state(host: &Host) -> String {
    fs::read_to_string(host.path(&format!("domain-states/zendiloos-sandbox-{ID}"))).unwrap_or_default()
}

#[tokio::test]
async fn a_sandbox_is_made_with_its_account_disks_kernel_and_domain() {
    let host = life_host().await;
    let made = host.run(Request::CreateSandbox { spec: spec(ID, |_| {}) }).await;
    assert_eq!(made, Response::Done);
    let calls = host.calls();
    let has = |wanted: &str| calls.iter().any(|call| call.contains(wanted));
    assert!(
        has(
            "zfs clone -o volsize=32G -o volmode=dev -o compression=lz4 tank/zendiloos.sandboxes/base-1@ready tank/zendiloos.sandboxes/0a1b2c3d4e5f-system"
        ),
        "{calls:#?}"
    );
    // Grown as it is cloned, never after: ZFS makes its device meanwhile.
    assert!(!has("zfs set volsize=32G tank/zendiloos.sandboxes/0a1b2c3d4e5f-system"));
    assert!(has(
        "zfs create -s -V 8G -o volblocksize=16k -o compression=lz4 -o volmode=dev tank/zendiloos.sandboxes/0a1b2c3d4e5f-home"
    ));
    let mkfs = calls.iter().find(|call| call.contains("mkfs.ext4 -q -F -L zendiloos-home")).unwrap();
    assert!(
        mkfs.contains("root_owner=1000:1000") && mkfs.contains("--property=DeviceAllow=/zd16 rw"),
        "{mkfs}"
    );
    // Its QEMU's account, in kvm and its own group, which the domain's label
    // names.
    let passwd = fs::read_to_string(host.path("passwd")).unwrap();
    assert!(passwd.contains("zdl-sbx-0a1b2c3d4e5f:x:995:992:"), "{passwd}");
    let group = fs::read_to_string(host.path("group")).unwrap();
    assert!(group.contains("zdl-sbx-0a1b2c3d4e5f:x:996:zdl-sbx-0a1b2c3d4e5f"), "{group}");
    assert!(
        has("useradd --system") && has("--gid kvm --groups zdl-sbx-0a1b2c3d4e5f -- zdl-sbx-0a1b2c3d4e5f")
    );
    // Its own copies of the base's kernel and initramfs.
    assert!(host.path("volume1/@sandboxes/0a1b2c3d4e5f/vmlinuz").is_file());
    assert!(host.path("volume1/@sandboxes/0a1b2c3d4e5f/initrd.img").is_file());
    // The domain, defined and kept with its spec.
    let xml = fs::read_to_string(host.path("defined.zendiloos-sandbox-0a1b2c3d4e5f.xml")).unwrap();
    assert!(
        xml.contains("<label>+995:+996</label>") && xml.contains("<cid auto='no' address='1000'/>"),
        "{xml}"
    );
    assert!(xml.contains("/volume1/@sandboxes/0a1b2c3d4e5f/vmlinuz"));
    assert!(host.path("domains/zendiloos-sandbox-0a1b2c3d4e5f.json").is_file());
    // libvirt's schema would refuse the I/O weight below cgroup v1's 100.
    let define =
        calls.iter().find(|call| call.starts_with("virsh --connect qemu:///system define ")).unwrap();
    assert!(!define.contains("--validate"), "{define}");
    assert!(!host.path("domains/zendiloos-sandbox-0a1b2c3d4e5f.autostart").exists());
    assert_eq!(state(&host), "shut off\n");
    // Twice: refused.
    refused(host.run(Request::CreateSandbox { spec: spec(ID, |_| {}) }).await, "there already");
}

#[tokio::test]
async fn a_failed_making_leaves_nothing() {
    let host = life_host().await;
    fs::write(host.path("zvol-fails"), "").unwrap();
    let made = host.run(Request::CreateSandbox { spec: spec(ID, |_| {}) }).await;
    assert!(matches!(made, Response::Error { code: ErrorCode::Failed, .. }), "{made:?}");
    assert!(!host.path("state/zvols/tank+zendiloos.sandboxes+0a1b2c3d4e5f-system").exists());
    assert!(!fs::read_to_string(host.path("passwd")).unwrap().contains("zdl-sbx"));
    assert!(!fs::read_to_string(host.path("group")).unwrap().contains("zdl-sbx"));
    // A base that is not ready is refused before anything is made.
    refused(
        host.run(Request::CreateSandbox { spec: spec(ID, |json| json["base"] = 7.into()) }).await,
        "base-7 is not ready",
    );
}

#[tokio::test]
async fn a_start_makes_the_tools_disk_and_the_run_directory_and_a_stop_takes_them_away() {
    let host = life_host().await;
    assert_eq!(host.run(Request::CreateSandbox { spec: spec(ID, |_| {}) }).await, Response::Done);
    assert_eq!(host.run(Request::StartSandbox { spec: spec(ID, |_| {}) }).await, STARTED);
    assert_eq!(state(&host), "running\n");
    let tools = format!("volume1/@sandboxes/tools-{}.img", env!("CARGO_PKG_VERSION"));
    assert!(host.path(&tools).is_file(), "the tools disk of this release");
    let run = host.path(&format!("run/{ID}"));
    assert!(run.join("serial.log").is_file());
    let config = fs::read_to_string(run.join("config.json")).unwrap();
    assert_eq!(config, "{\"version\":1,\"name\":\"website\"}", "the guest's configuration, for fw_cfg");
    let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(
        (mode(&run), mode(&run.join("config.json"))),
        (0o710, 0o440),
        "root's, passed through by its QEMU's group and zendiloos-files (ACL)"
    );
    let calls = host.calls();
    assert!(calls.iter().any(|call| call.contains("--unit=zendiloos-sandbox-0a1b2c3d4e5f.service")));
    assert!(
        !calls.iter().any(|call| call.contains("--unit=zendiloos-sandbox-0a1b2c3d4e5f-folder")),
        "no virtiofsd"
    );
    // Twice: refused.
    refused(host.run(Request::StartSandbox { spec: spec(ID, |_| {}) }).await, "runs already");
    // Its serial log, printable.
    fs::write(run.join("serial.log"), "\x1b[0;32mOK\x1b[0m booted\r\n").unwrap();
    assert_eq!(
        host.run(Request::SandboxSerialLog { id: sandbox_id() }).await,
        Response::SandboxSerialLog { text: "OK booted\n".into() }
    );
    // Its use, and what every domain was given.
    match host.run(Request::SandboxStats {}).await {
        Response::SandboxStats { virsh_list, domstats, given_bytes, memory_bytes, arc_min_bytes, kept } => {
            let kept: Vec<_> =
                kept.iter().map(|kept| (kept.id.as_str(), kept.cid.get(), kept.name.as_deref())).collect();
            assert_eq!(kept, [(ID, 1000, Some("website"))]);
            assert!(virsh_list.contains("zendiloos-sandbox-0a1b2c3d4e5f"), "{virsh_list}");
            assert!(domstats.contains("cpu.time=1000"));
            assert_eq!((given_bytes, memory_bytes, arc_min_bytes), (4 << 30, 8_000_000 * 1024, 512 << 20));
        }
        other => panic!("{other:?}"),
    }
    // The guest shuts down at once.
    assert_eq!(
        host.run(Request::StopSandbox { id: sandbox_id(), force: false, unmark: false }).await,
        Response::Done
    );
    assert_eq!(state(&host), "shut off\n");
    assert!(!run.exists(), "the run directory goes with its unit");
    let calls = host.calls();
    assert!(calls.iter().any(|call| call.ends_with("shutdown --mode acpi zendiloos-sandbox-0a1b2c3d4e5f")));
    assert!(!calls.iter().any(|call| call.ends_with("destroy zendiloos-sandbox-0a1b2c3d4e5f")));
    // Stopped already: only what is left goes.
    assert_eq!(
        host.run(Request::StopSandbox { id: sandbox_id(), force: true, unmark: false }).await,
        Response::Done
    );
    assert_eq!(
        host.run(Request::SandboxSerialLog { id: sandbox_id() }).await,
        Response::SandboxSerialLog { text: String::new() }
    );
}

#[tokio::test]
async fn a_folder_is_served_by_virtiofsd_and_a_failed_start_leaves_no_units() {
    let host = life_host().await;
    fs::create_dir_all(host.path("volume1/projects/website")).unwrap();
    // The pin needs a share mounted, and root: its unit's work is the VM
    // test's.
    fs::write(host.path("no-pins"), "").unwrap();
    let with_folder = || {
        spec(ID, |json| {
            json["folder"] =
                serde_json::json!({"volume": 1, "share": "projects", "path": "website", "read_only": true})
        })
    };
    assert_eq!(host.run(Request::CreateSandbox { spec: with_folder() }).await, Response::Done);
    fs::write(host.path("start-fails"), "").unwrap();
    let started = host.run(Request::StartSandbox { spec: with_folder() }).await;
    assert!(matches!(started, Response::Error { code: ErrorCode::Failed, .. }), "{started:?}");
    let calls = host.calls();
    let folder = calls
        .iter()
        .find(|call| call.contains("--unit=zendiloos-sandbox-0a1b2c3d4e5f-folder"))
        .unwrap_or_else(|| panic!("{started:?} {calls:#?}"));
    assert!(folder.contains("--property=User=alice") && folder.contains("--readonly"), "{folder}");
    // Its run unit lets go of the folder before the share is unmounted.
    let run =
        calls.iter().find(|call| call.contains("--unit=zendiloos-sandbox-0a1b2c3d4e5f.service")).unwrap();
    assert!(run.contains("--property=After=volume1-projects.mount "), "{run}");
    assert!(
        folder.contains("--translate-uid=map:1000:2001:1")
            && folder.contains("--translate-gid=map:1000:990:1")
    );
    assert!(folder.contains("--socket-property=SocketUser=zdl-sbx-0a1b2c3d4e5f"));
    // The pools' folders are hidden from it; the pin is in the run directory.
    assert!(folder.contains("--property=InaccessiblePaths=-/volume1 "), "{folder}");
    assert!(folder.contains("--property=SupplementaryGroups= "), "{folder}");
    assert!(calls.iter().any(|call| call == "systemctl stop zendiloos-sandbox-0a1b2c3d4e5f-folder.socket"));
    assert!(!host.path(&format!("run/{ID}")).exists(), "nothing of the start is left");
    let xml = fs::read_to_string(host.path("defined.zendiloos-sandbox-0a1b2c3d4e5f.xml")).unwrap();
    assert!(xml.contains("<target dir='workspace'/>"));
    // An account zendiloOS does not manage is refused.
    fs::remove_file(host.path("start-fails")).unwrap();
    let root_account = spec(ID, |json| json["account"] = "root".into());
    let refusal = host.run(Request::StartSandbox { spec: root_account }).await;
    assert!(matches!(refusal, Response::Error { .. }), "{refusal:?}");
}

#[tokio::test]
async fn a_start_leaves_the_nas_its_memory() {
    let host = life_host().await;
    assert_eq!(host.run(Request::CreateSandbox { spec: spec(ID, |_| {}) }).await, Response::Done);
    // A VM of 2 GiB runs: 7.6 GiB, less 2.5 for the NAS and ZFS, less 2,
    // leaves no 4 GiB.
    fs::write(host.path("vm-running"), "").unwrap();
    refused(host.run(Request::StartSandbox { spec: spec(ID, |_| {}) }).await, "not enough memory");
    assert_eq!(state(&host), "shut off\n");
    fs::remove_file(host.path("vm-running")).unwrap();
    assert_eq!(host.run(Request::StartSandbox { spec: spec(ID, |_| {}) }).await, STARTED);
}

#[tokio::test]
async fn a_guest_that_does_not_shut_down_is_destroyed() {
    let host = life_host().await;
    assert_eq!(host.run(Request::CreateSandbox { spec: spec(ID, |_| {}) }).await, Response::Done);
    assert_eq!(host.run(Request::StartSandbox { spec: spec(ID, |_| {}) }).await, STARTED);
    assert_eq!(
        host.run(Request::StopSandbox { id: sandbox_id(), force: true, unmark: false }).await,
        Response::Done
    );
    assert!(host.calls().iter().any(|call| call.ends_with("destroy zendiloos-sandbox-0a1b2c3d4e5f")));
    assert!(!host.calls().iter().any(|call| call.contains("shutdown --mode")), "forced: no shutdown asked");
}

#[tokio::test]
async fn editing_grows_disks_only_while_stopped_and_never_shrinks_them() {
    let host = life_host().await;
    assert_eq!(host.run(Request::CreateSandbox { spec: spec(ID, |_| {}) }).await, Response::Done);
    let bigger = || {
        spec(ID, |json| {
            json["home_gib"] = 16.into();
            json["autostart"] = true.into();
        })
    };
    assert_eq!(host.run(Request::DefineSandbox { spec: bigger() }).await, Response::Done);
    assert!(
        host.calls().contains(&"zfs set volsize=16G tank/zendiloos.sandboxes/0a1b2c3d4e5f-home".to_owned())
    );
    assert!(host.path("domains/zendiloos-sandbox-0a1b2c3d4e5f.autostart").exists());
    refused(host.run(Request::DefineSandbox { spec: spec(ID, |_| {}) }).await, "never shrinks");
    assert_eq!(host.run(Request::StartSandbox { spec: bigger() }).await, STARTED);
    let more_memory = spec(ID, |json| {
        json["home_gib"] = 16.into();
        json["memory_mib"] = 2048.into();
    });
    refused(host.run(Request::DefineSandbox { spec: more_memory }).await, "only while it is stopped");
    let renamed = spec(ID, |json| {
        json["home_gib"] = 16.into();
        json["guest"] = "{\"version\":1,\"name\":\"renamed\"}".into();
    });
    assert_eq!(host.run(Request::DefineSandbox { spec: renamed }).await, Response::Done);
}

#[tokio::test]
async fn a_reset_clones_the_system_disk_anew_and_keeps_the_home_disk() {
    let host = life_host().await;
    assert_eq!(host.run(Request::CreateSandbox { spec: spec(ID, |_| {}) }).await, Response::Done);
    assert_eq!(host.run(Request::StartSandbox { spec: spec(ID, |_| {}) }).await, STARTED);
    refused(host.run(Request::ResetSandboxSystem { spec: spec(ID, |_| {}) }).await, "stop it first");
    assert_eq!(
        host.run(Request::StopSandbox { id: sandbox_id(), force: true, unmark: false }).await,
        Response::Done
    );
    let before = host.calls().len();
    assert_eq!(host.run(Request::ResetSandboxSystem { spec: spec(ID, |_| {}) }).await, Response::Done);
    let calls = host.calls()[before..].to_vec();
    assert!(
        calls.contains(&"zfs destroy -r tank/zendiloos.sandboxes/0a1b2c3d4e5f-system".to_owned()),
        "{calls:#?}"
    );
    assert!(calls.iter().any(|call| call.starts_with("zfs clone")));
    assert!(!calls.iter().any(|call| call.contains("0a1b2c3d4e5f-home")), "{calls:#?}");
}

#[tokio::test]
async fn a_removed_sandbox_leaves_nothing() {
    let host = life_host().await;
    assert_eq!(host.run(Request::CreateSandbox { spec: spec(ID, |_| {}) }).await, Response::Done);
    assert_eq!(host.run(Request::StartSandbox { spec: spec(ID, |_| {}) }).await, STARTED);
    let (pool, volume) = tank();
    let storage = SandboxStorage { pool, volume };
    let remove = || Request::RemoveSandbox { id: sandbox_id(), storage: storage.clone(), pool_gone: false };
    assert_eq!(host.run(remove()).await, Response::Done);
    assert_eq!(state(&host), "", "undefined");
    for gone in [
        "state/zvols/tank+zendiloos.sandboxes+0a1b2c3d4e5f-system",
        "state/zvols/tank+zendiloos.sandboxes+0a1b2c3d4e5f-home",
        "volume1/@sandboxes/0a1b2c3d4e5f",
        "domains/zendiloos-sandbox-0a1b2c3d4e5f.xml",
        "domains/zendiloos-sandbox-0a1b2c3d4e5f.json",
        "run/0a1b2c3d4e5f",
    ] {
        assert!(!host.path(gone).exists(), "{gone}");
    }
    assert!(!fs::read_to_string(host.path("passwd")).unwrap().contains("zdl-sbx"));
    assert!(!fs::read_to_string(host.path("group")).unwrap().contains("zdl-sbx"));
    // Again: nothing is left to go.
    assert_eq!(host.run(remove()).await, Response::Done);
}

/// Its pool not imported, nothing of a sandbox goes: its disks would stay
/// on the pool with nothing left that names them.
#[tokio::test]
async fn a_sandbox_is_not_removed_while_its_pool_is_not_imported() {
    let host = life_host().await;
    assert_eq!(host.run(Request::CreateSandbox { spec: spec(ID, |_| {}) }).await, Response::Done);
    let (pool, volume) = tank();
    let storage = SandboxStorage { pool, volume };
    let remove = || Request::RemoveSandbox { id: sandbox_id(), storage: storage.clone(), pool_gone: false };
    fs::write(host.path("pool-gone"), "").unwrap();
    let removed = host.run(remove()).await;
    assert!(
        matches!(&removed, Response::Error { code: ErrorCode::Failed, message } if message.contains("tank is not imported")),
        "{removed:?}"
    );
    assert_eq!(state(&host), "shut off\n", "still defined");
    assert!(host.path(&format!("domains/zendiloos-sandbox-{ID}.json")).exists());
    // Nor are the bases said to be gone: they could not be looked for.
    let Response::SandboxHost { bases, bases_known, .. } = host.run(Request::SandboxHost {}).await else {
        panic!("no facts")
    };
    assert!(bases.is_empty() && !bases_known);
    // The pool is back.
    fs::remove_file(host.path("pool-gone")).unwrap();
    assert_eq!(host.run(remove()).await, Response::Done);
    assert!(!host.path(&format!("state/zvols/tank+zendiloos.sandboxes+{ID}-home")).exists());
}

/// The pool's disks died: its sandboxes and the storage are let go without
/// it, and the storage can be set up on another pool.
#[tokio::test]
async fn the_storage_is_let_go_of_with_a_pool_that_is_gone_for_good() {
    let host = life_host().await;
    assert_eq!(host.run(Request::CreateSandbox { spec: spec(ID, |_| {}) }).await, Response::Done);
    let (pool, volume) = tank();
    let storage = SandboxStorage { pool: pool.clone(), volume };
    let remove = || Request::RemoveSandbox { id: sandbox_id(), storage: storage.clone(), pool_gone: true };
    let off = || Request::RemoveSandboxStorage { pool: pool.clone(), volume, pool_gone: true };
    // Imported after all: nothing is passed by.
    refused(host.run(remove()).await, "tank is imported");
    refused(host.run(off()).await, "tank is imported");
    assert_eq!(state(&host), "shut off\n");

    fs::write(host.path("pool-gone"), "").unwrap();
    refused(host.run(off()).await, "is kept there: remove it first");
    let before = host.calls().len();
    assert_eq!(host.run(remove()).await, Response::Done);
    assert_eq!(state(&host), "", "undefined");
    assert!(!host.path(&format!("domains/zendiloos-sandbox-{ID}.json")).exists());
    assert!(!fs::read_to_string(host.path("passwd")).unwrap().contains("zdl-sbx"));
    assert_eq!(host.run(off()).await, Response::Done);
    assert!(!host.path("units/volume1-\\x40sandboxes.mount").exists());
    let calls = host.calls().split_off(before);
    assert!(!calls.iter().any(|call| call.starts_with("zfs ")), "{calls:#?}");
    let cold = Request::SetUpSandboxStorage {
        pool: PoolName::parse("cold").unwrap(),
        volume: VolumeNumber::new(2).unwrap(),
    };
    assert_eq!(host.run(cold).await, Response::Done);
}

#[tokio::test]
async fn a_paused_sandbox_goes_on_and_another_is_not_resumed() {
    let host = life_host().await;
    assert_eq!(host.run(Request::CreateSandbox { spec: spec(ID, |_| {}) }).await, Response::Done);
    assert_eq!(host.run(Request::StartSandbox { spec: spec(ID, |_| {}) }).await, STARTED);
    let resume = || Request::ResumeSandbox { id: sandbox_id() };
    refused(host.run(resume()).await, "not paused");
    fs::write(host.path(&format!("domain-states/zendiloos-sandbox-{ID}")), "paused\n").unwrap();
    assert_eq!(host.run(resume()).await, Response::Done);
    assert_eq!(state(&host), "running\n");
}

#[tokio::test]
async fn a_stop_can_take_the_mark_to_start_with_the_machine_along() {
    let host = life_host().await;
    let marked = spec(ID, |json| json["autostart"] = true.into());
    assert_eq!(host.run(Request::CreateSandbox { spec: marked }).await, Response::Done);
    let mark = host.path(&format!("domains/zendiloos-sandbox-{ID}.autostart"));
    let stop = |unmark| Request::StopSandbox { id: sandbox_id(), force: true, unmark };
    assert_eq!(host.run(stop(false)).await, Response::Done);
    assert!(mark.exists());
    assert_eq!(host.run(stop(true)).await, Response::Done);
    assert!(!mark.exists());
}

#[tokio::test]
async fn a_start_with_the_machine_gives_the_guest_the_time_zone_of_now() {
    let host = life_host().await;
    let marked = spec(ID, |json| {
        json["autostart"] = true.into();
        json["guest"] = "{\"version\":1,\"name\":\"website\",\"time_zone\":\"Europe/Berlin\"}".into();
    });
    assert_eq!(host.run(Request::CreateSandbox { spec: marked }).await, Response::Done);
    std::os::unix::fs::symlink("/usr/share/zoneinfo/America/New_York", host.path("localtime")).unwrap();
    host.operations.recover().await;
    for _ in 0..200 {
        if state(&host) == "running\n" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let config = fs::read_to_string(host.path(&format!("run/{ID}/config.json"))).unwrap();
    let config: serde_json::Value = serde_json::from_str(&config).unwrap();
    assert_eq!(config["time_zone"], "America/New_York");
    assert_eq!(config["name"], "website");
}

#[tokio::test]
async fn sandboxes_marked_start_with_the_machine_once_a_boot() {
    let host = life_host().await;
    let marked = || spec(ID, |json| json["autostart"] = true.into());
    assert_eq!(host.run(Request::CreateSandbox { spec: marked() }).await, Response::Done);
    let other = spec("0a1b2c3d4e6f", |json| json["cid"] = 1001.into());
    assert_eq!(host.run(Request::CreateSandbox { spec: other }).await, Response::Done);
    host.operations.recover().await;
    for _ in 0..200 {
        if state(&host) == "running\n" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(state(&host), "running\n");
    let other = fs::read_to_string(host.path("domain-states/zendiloos-sandbox-0a1b2c3d4e6f")).unwrap();
    assert_eq!(other, "shut off\n", "not marked");
    // Once a boot: stopped again, a restart of the agent starts none.
    assert_eq!(
        host.run(Request::StopSandbox { id: sandbox_id(), force: true, unmark: false }).await,
        Response::Done
    );
    for _ in 0..20 {
        let started = fs::read_to_string(host.path("started")).unwrap_or_default();
        if started.contains("\"pending\":[]") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let again = operations_at(&host.root);
    again.recover().await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(state(&host), "shut off\n");
}

#[tokio::test]
async fn an_older_tools_disk_stays_while_a_running_sandbox_started_with_it() {
    let host = life_host().await;
    let other = "0a1b2c3d4e6f";
    assert_eq!(host.run(Request::CreateSandbox { spec: spec(ID, |_| {}) }).await, Response::Done);
    let second = || {
        spec(other, |json| {
            json["cid"] = 1001.into();
            json["memory_mib"] = 1024.into();
        })
    };
    assert_eq!(host.run(Request::CreateSandbox { spec: second() }).await, Response::Done);
    assert_eq!(host.run(Request::StartSandbox { spec: spec(ID, |_| {}) }).await, STARTED);
    // It started before an update, with the tools of 0.0.1; an edit since
    // pointed its kept XML at this release's.
    let old = host.path("volume1/@sandboxes/tools-0.0.1.img");
    fs::write(&old, "").unwrap();
    let defined = fs::read_to_string(host.path(&format!("defined.zendiloos-sandbox-{ID}.xml"))).unwrap();
    let current = format!("tools-{}.img", env!("CARGO_PKG_VERSION"));
    assert!(defined.contains(&current));
    let running = defined.replace(&format!("{current}'"), "tools-0.0.1.img' index='3'");
    fs::write(host.path(&format!("running.zendiloos-sandbox-{ID}.xml")), running).unwrap();
    // Another sandbox's start and stop look for old ones: this one stays.
    assert_eq!(host.run(Request::StartSandbox { spec: second() }).await, STARTED);
    let other_id = SandboxId::parse(other).unwrap();
    assert_eq!(
        host.run(Request::StopSandbox { id: other_id, force: true, unmark: false }).await,
        Response::Done
    );
    assert!(old.exists(), "the running sandbox's tools disk went");
    // Once it stopped, none uses it.
    fs::remove_file(host.path(&format!("running.zendiloos-sandbox-{ID}.xml"))).unwrap();
    assert_eq!(
        host.run(Request::StopSandbox { id: sandbox_id(), force: true, unmark: false }).await,
        Response::Done
    );
    assert!(!old.exists(), "the old tools disk stays");
    assert!(host.path(&format!("volume1/@sandboxes/{current}")).exists());
}

// Checkpoints: the share's snapshots, named for the sandbox.

/// The share `projects` on tank with the folder `website`, a sandbox on it
/// made (its pin left to the VM test, which runs as root).
async fn checkpoint_host() -> Host {
    let host = life_host().await;
    fs::write(host.path("state/tank+projects"), "").unwrap();
    fs::create_dir_all(host.path("volume1/projects/website")).unwrap();
    fs::write(host.path("no-pins"), "").unwrap();
    assert_eq!(host.run(Request::CreateSandbox { spec: with_folder(true) }).await, Response::Done);
    host
}

fn with_folder(checkpoint: bool) -> SandboxSpec {
    spec(ID, |json| {
        json["folder"] =
            serde_json::json!({"volume": 1, "share": "projects", "path": "website", "read_only": false});
        if checkpoint {
            json["checkpoint"] = serde_json::json!({"pool": "tank", "note": "sandbox website"});
        }
    })
}

fn projects() -> SandboxShare {
    SandboxShare {
        pool: PoolName::parse("tank").unwrap(),
        volume: VolumeNumber::new(1).unwrap(),
        share: ShareName::parse("projects").unwrap(),
    }
}

fn label_now(later: i64) -> SnapshotLabel {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    SnapshotLabel::parse(SnapshotLabel::at_unix(i64::try_from(now).unwrap() + later).unwrap().as_str())
        .unwrap()
}

async fn checkpoint(host: &Host, why: CheckpointWhy) -> Response {
    let note = SnapshotNote::parse("sandbox website").unwrap();
    host.run(Request::CheckpointSandbox { sandbox: sandbox_id(), share: projects(), why, note }).await
}

#[tokio::test]
async fn a_start_takes_a_checkpoint_and_one_by_hand_never_takes_a_label_twice() {
    let host = checkpoint_host().await;
    let Response::SandboxStarted { checkpoint: Some(at_start) } =
        host.run(Request::StartSandbox { spec: with_folder(true) }).await
    else {
        panic!("no checkpoint at the start")
    };
    let snapshot = format!(
        "zfs snapshot -o zendiloos:note=sandbox website -o zendiloos:sandbox={ID} -o zendiloos:checkpoint=start \
         tank/projects@{}",
        at_start.as_str()
    );
    assert!(host.calls().contains(&snapshot), "{:#?}", host.calls());
    // By hand, while it runs, within the same second: the next second's.
    let Response::SandboxCheckpoint { label: by_hand } = checkpoint(&host, CheckpointWhy::Hand).await else {
        panic!("no checkpoint by hand")
    };
    assert_ne!(by_hand, at_start);
    // Three seconds taken already: a conflict, nothing taken.
    for later in 0..6 {
        fs::write(host.path(&format!("state/tank+projects@{}", label_now(later).as_str())), "").unwrap();
    }
    let taken = checkpoint(&host, CheckpointWhy::Hand).await;
    assert!(matches!(taken, Response::Error { code: ErrorCode::Conflict, .. }), "{taken:?}");
    // A start without a checkpoint (a read-only folder, a spec kept before
    // checkpoints were) takes none.
    assert_eq!(
        host.run(Request::StopSandbox { id: sandbox_id(), force: true, unmark: false }).await,
        Response::Done
    );
    assert_eq!(host.run(Request::StartSandbox { spec: with_folder(false) }).await, STARTED);
    // A share zendiloOS did not make, or a pool that is not its own: refused.
    let mut elsewhere = projects();
    elsewhere.share = ShareName::parse("other").unwrap();
    let note = SnapshotNote::parse("sandbox website").unwrap();
    refused(
        host.run(Request::CheckpointSandbox {
            sandbox: sandbox_id(),
            share: elsewhere,
            why: CheckpointWhy::Hand,
            note,
        })
        .await,
        "no share",
    );
}

#[tokio::test]
async fn a_sandbox_lists_and_releases_only_its_own_checkpoints() {
    let host = checkpoint_host().await;
    let Response::SandboxCheckpoint { label: mine } = checkpoint(&host, CheckpointWhy::Undo).await else {
        panic!("no checkpoint")
    };
    // The share's own snapshot (by hand, on a schedule) and another
    // sandbox's.
    let label = |text: &str| SnapshotLabel::parse(text).unwrap();
    let own = label("zdl-2026-01-01_00.00.00");
    fs::write(host.path(&format!("state/tank+projects@{}", own.as_str())), "").unwrap();
    let other = label("zdl-2026-01-02_00.00.00");
    fs::write(host.path(&format!("state/tank+projects@{}", other.as_str())), "").unwrap();
    fs::write(
        host.path(&format!("state/tank+projects@{}.props", other.as_str())),
        "snapshot -o zendiloos:note=sandbox api -o zendiloos:sandbox=0a1b2c3d4e6f -o zendiloos:checkpoint=hand",
    )
    .unwrap();
    // A snapshot that only inherits a sandbox's name from its share (set
    // there by hand) is none of its checkpoints.
    let inherits = label("zdl-2026-01-03_00.00.00");
    fs::write(host.path(&format!("state/tank+projects@{}", inherits.as_str())), "").unwrap();
    fs::write(
        host.path(&format!("state/tank+projects@{}.inherited", inherits.as_str())),
        format!("zendiloos:sandbox={ID} zendiloos:checkpoint=hand"),
    )
    .unwrap();
    let Response::SandboxCheckpoints { checkpoints } =
        host.run(Request::SandboxCheckpoints { share: projects() }).await
    else {
        panic!("no list")
    };
    let mut listed: Vec<(String, String, Option<CheckpointWhy>)> = checkpoints
        .iter()
        .map(|found| (found.label.as_str().to_owned(), found.sandbox.as_str().to_owned(), found.why))
        .collect();
    listed.sort();
    assert_eq!(
        listed,
        [
            (other.as_str().to_owned(), "0a1b2c3d4e6f".to_owned(), Some(CheckpointWhy::Hand)),
            (mine.as_str().to_owned(), ID.to_owned(), Some(CheckpointWhy::Undo)),
        ]
    );
    assert!(checkpoints.iter().all(|found| found.created > 0 && found.used_bytes == 4096));
    let release = |label: SnapshotLabel| Request::ReleaseSandboxCheckpoint {
        sandbox: sandbox_id(),
        share: projects(),
        label,
    };
    // Never another's, nor the share's own.
    refused(host.run(release(other.clone())).await, "no checkpoint of sandbox");
    refused(host.run(release(own.clone())).await, "no checkpoint of sandbox");
    refused(host.run(release(inherits.clone())).await, "no checkpoint of sandbox");
    assert!(host.path(&format!("state/tank+projects@{}", inherits.as_str())).exists());
    assert!(host.path(&format!("state/tank+projects@{}", other.as_str())).exists());
    assert!(host.path(&format!("state/tank+projects@{}", own.as_str())).exists());
    assert_eq!(host.run(release(mine.clone())).await, Response::Done);
    assert!(!host.path(&format!("state/tank+projects@{}", mine.as_str())).exists());
    // Gone already: no failure.
    assert_eq!(host.run(release(mine)).await, Response::Done);
    assert!(!host.calls().iter().any(|call| call.contains("rollback")));
}

#[tokio::test]
async fn the_changes_since_a_checkpoint_are_the_folders_alone() {
    let host = checkpoint_host().await;
    let Response::SandboxCheckpoint { label } = checkpoint(&host, CheckpointWhy::Hand).await else {
        panic!("no checkpoint")
    };
    let share = host.path("volume1/projects");
    // A name of 900 bytes outside printable ASCII, as `zfs diff` escapes
    // it: a rename within the folder over 9000 bytes long, more than a line
    // of run_lines' pieces, read whole.
    let long = "\\0303\\0274".repeat(900);
    fs::write(
        host.path("diff.out"),
        format!(
            "M\t/\t{share}/website\n+\tF\t{share}/website/new.txt\n-\tF\t{share}/website/old.txt\n\
             M\tF\t{share}/other/notes.txt\n+\tF\t{share}/websites/x\n\
             R\tF\t{share}/website/{long}\t{share}/website/sub/{long}\n\
             M\tF\t{share}/website/linked.txt\t(+1)\n",
            share = share.display()
        ),
    )
    .unwrap();
    // Its warnings, on stderr, are never taken for lines.
    fs::write(
        host.path("diff.err"),
        format!(
            "-\tF\t{share}/website/warning.txt\nUnable to determine path or stats for object 99\n",
            share = share.display()
        ),
    )
    .unwrap();
    let changes = |limit: u32| Request::SandboxChanges {
        share: projects(),
        label: label.clone(),
        folder: AppFolder::parse("website").unwrap(),
        limit,
    };
    let Response::SandboxChanges { changes: listed, total, more } = host.run(changes(100)).await else {
        panic!("no changes")
    };
    let paths: Vec<(SandboxChangeKind, &str)> =
        listed.iter().map(|change| (change.kind, change.path.as_str())).collect();
    let name = "ü".repeat(900);
    assert_eq!(
        paths,
        [
            (SandboxChangeKind::Added, "new.txt"),
            (SandboxChangeKind::Removed, "old.txt"),
            (SandboxChangeKind::Renamed, name.as_str()),
            (SandboxChangeKind::Changed, "linked.txt"),
        ]
    );
    assert_eq!(listed[2].to.as_deref(), Some(format!("sub/{name}").as_str()));
    assert_eq!((total, more), (4, false));
    let Response::SandboxChanges { changes: listed, total, more } = host.run(changes(1)).await else {
        panic!("no changes")
    };
    assert_eq!((listed.len(), total, more), (1, 4, true));
    assert!(host.calls().contains(&format!("zfs diff -H -F tank/projects@{}", label.as_str())));
    // A snapshot that is not there.
    let missing = Request::SandboxChanges {
        share: projects(),
        label: SnapshotLabel::parse("zdl-2001-01-01_00.00.00").unwrap(),
        folder: AppFolder::parse("website").unwrap(),
        limit: 10,
    };
    refused(host.run(missing).await, "no snapshot");
}

#[tokio::test]
async fn undo_copies_the_folder_back_in_its_unit_while_the_sandbox_is_stopped_and_never_rolls_back() {
    let host = checkpoint_host().await;
    let Response::SandboxStarted { checkpoint: Some(label) } =
        host.run(Request::StartSandbox { spec: with_folder(true) }).await
    else {
        panic!("no checkpoint at the start")
    };
    // The checkpoint as ZFS shows it in `.zfs/snapshot`, and the folder now.
    let then = host.path(&format!("volume1/projects/.zfs/snapshot/{}/website", label.as_str()));
    fs::create_dir_all(&then).unwrap();
    fs::write(then.join("index.html"), "then").unwrap();
    let now = host.path("volume1/projects/website");
    fs::write(now.join("index.html"), "broken").unwrap();
    fs::write(now.join("extra"), "added").unwrap();
    fs::create_dir_all(host.path("volume1/projects/other")).unwrap();
    fs::write(host.path("volume1/projects/other/notes"), "mine").unwrap();
    let undo = |label: SnapshotLabel| Request::UndoSandboxFolder {
        sandbox: sandbox_id(),
        share: projects(),
        label,
        folder: AppFolder::parse("website").unwrap(),
    };
    refused(host.run(undo(label.clone())).await, "runs");
    assert_eq!(
        host.run(Request::StopSandbox { id: sandbox_id(), force: true, unmark: false }).await,
        Response::Done
    );
    // Only a checkpoint of this sandbox's.
    let own = SnapshotLabel::parse("zdl-2026-01-01_00.00.00").unwrap();
    fs::write(host.path(&format!("state/tank+projects@{}", own.as_str())), "").unwrap();
    refused(host.run(undo(own)).await, "no checkpoint of sandbox");

    assert_eq!(
        host.run(undo(label.clone())).await,
        Response::SandboxFolderUndone { written: 1, removed: 1, kept: 0 }
    );
    assert_eq!(fs::read_to_string(now.join("index.html")).unwrap(), "then");
    assert!(!now.join("extra").exists());
    assert_eq!(fs::read_to_string(host.path("volume1/projects/other/notes")).unwrap(), "mine");
    // What a run that was cut off left goes first.
    fs::create_dir_all(host.path(&format!("run/{ID}/folder"))).unwrap();
    let again = host.run(undo(label.clone())).await;
    assert!(matches!(again, Response::SandboxFolderUndone { removed: 0, .. }), "{again:?}");
    assert!(!host.path(&format!("run/{ID}")).exists());
    // Refused, not failed, where nothing was changed: the checkpoint is
    // older than the folder.
    fs::remove_dir_all(&then).unwrap();
    refused(host.run(undo(label.clone())).await, "nothing was changed");
    assert_eq!(fs::read_to_string(now.join("index.html")).unwrap(), "then");
    let calls = host.calls();
    let unit = calls
        .iter()
        .find(|call| call.contains("--unit=zendiloos-sandbox-0a1b2c3d4e5f-undo.service"))
        .unwrap_or_else(|| panic!("{calls:#?}"));
    assert!(unit.contains("--property=ReadWritePaths=/volume1/projects "), "{unit}");
    assert!(unit.contains("--property=ProtectSystem=strict"), "{unit}");
    // systemd stops it itself before zendiloosd's two hours are up.
    assert!(unit.contains("--property=RuntimeMaxSec=6600 --property=TimeoutStopSec=60 "), "{unit}");
    assert!(!calls.iter().any(|call| call.contains("rollback")));
}

#[tokio::test]
async fn a_copy_back_still_running_holds_off_another_and_a_start_and_goes_with_a_stop() {
    let host = checkpoint_host().await;
    let Response::SandboxCheckpoint { label } = checkpoint(&host, CheckpointWhy::Hand).await else {
        panic!("no checkpoint")
    };
    // A copy back the agent no longer waits for (it restarted while one
    // ran): another is not started, nor is the sandbox.
    let running = host.path(&format!("active-zendiloos-sandbox-{ID}-undo.service"));
    fs::write(&running, "").unwrap();
    let undo = Request::UndoSandboxFolder {
        sandbox: sandbox_id(),
        share: projects(),
        label,
        folder: AppFolder::parse("website").unwrap(),
    };
    let busy = host.run(undo).await;
    assert!(
        matches!(&busy, Response::Error { code: ErrorCode::Conflict, message } if message.contains("copied back")),
        "{busy:?}"
    );
    let started = host.run(Request::StartSandbox { spec: with_folder(true) }).await;
    assert!(
        matches!(&started, Response::Error { code: ErrorCode::Conflict, message } if message.contains("copied back")),
        "{started:?}"
    );
    assert_eq!(state(&host), "shut off\n");
    // A stop takes it with the sandbox's other units.
    assert_eq!(
        host.run(Request::StopSandbox { id: sandbox_id(), force: true, unmark: false }).await,
        Response::Done
    );
    assert!(!running.exists());
    assert!(host.calls().contains(&format!("systemctl stop zendiloos-sandbox-{ID}-undo.service")));
    let started = host.run(Request::StartSandbox { spec: with_folder(true) }).await;
    assert!(matches!(started, Response::SandboxStarted { checkpoint: Some(_) }), "{started:?}");
}

#[tokio::test]
async fn the_agents_start_stops_a_copy_back_nobody_waits_for() {
    let host = checkpoint_host().await;
    let running = host.path(&format!("active-zendiloos-sandbox-{ID}-undo.service"));
    fs::write(&running, "").unwrap();
    fs::write(
        host.path("units.list"),
        format!(
            "zendiloos-sandbox-{ID}-undo.service loaded active running zendiloOS: the folder of sandbox {ID} copied back\n\
             zendiloos-sandbox-0a1b2c3d4e6f-undo.service loaded inactive dead zendiloOS: done\n\
             zendiloos-sandbox-{ID}.service loaded active running zendiloOS: its run directory\n"
        ),
    )
    .unwrap();
    host.operations.recover().await;
    for _ in 0..200 {
        if !running.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(!running.exists(), "the copy back still runs");
    let calls = host.calls();
    assert!(calls.contains(&format!("systemctl stop zendiloos-sandbox-{ID}-undo.service")), "{calls:#?}");
    // Neither one that ended nor the sandbox's other units.
    assert!(
        !calls.iter().any(|call| call.contains("stop zendiloos-sandbox-0a1b2c3d4e6f-undo")),
        "{calls:#?}"
    );
    assert!(!calls.contains(&format!("systemctl stop zendiloos-sandbox-{ID}.service")), "{calls:#?}");
}

#[tokio::test]
async fn a_sandbox_is_defined_again_only_while_its_disks_are_there() {
    let host = life_host().await;
    assert_eq!(host.run(Request::CreateSandbox { spec: spec(ID, |_| {}) }).await, Response::Done);
    // A NAS installed afresh: libvirt, the kept files and the QEMU account
    // are gone; the pool, with the disks and the kernel's copy, came back,
    // the tools disk of this release is not there yet.
    fs::remove_file(host.path(&format!("domain-states/zendiloos-sandbox-{ID}"))).unwrap();
    fs::remove_dir_all(host.path("domains")).unwrap();
    for file in ["passwd", "group"] {
        let text = fs::read_to_string(host.path(file)).unwrap();
        let kept: Vec<&str> = text.lines().filter(|line| !line.starts_with("zdl-sbx-")).collect();
        fs::write(host.path(file), kept.join("\n") + "\n").unwrap();
    }
    fs::remove_file(host.path(&format!("volume1/@sandboxes/{ID}/vmlinuz"))).unwrap();
    let again = || Request::DefineSandboxAgain { spec: spec(ID, |_| {}) };
    assert_eq!(host.run(again()).await, Response::SandboxDomainAgain { defined: true, missing: Vec::new() });
    assert_eq!(state(&host), "shut off\n");
    assert!(fs::read_to_string(host.path("passwd")).unwrap().contains("zdl-sbx-0a1b2c3d4e5f:"));
    assert!(host.path(&format!("volume1/@sandboxes/{ID}/vmlinuz")).is_file());
    let tools = format!("volume1/@sandboxes/tools-{}.img", env!("CARGO_PKG_VERSION"));
    assert!(host.path(&tools).is_file());
    assert!(host.path(&format!("domains/zendiloos-sandbox-{ID}.json")).is_file());
    // There: left as it is.
    assert_eq!(host.run(again()).await, Response::SandboxDomainAgain { defined: false, missing: Vec::new() });
    // Its home disk gone (another pool, never imported): nothing defined.
    fs::remove_file(host.path(&format!("domain-states/zendiloos-sandbox-{ID}"))).unwrap();
    fs::remove_file(host.path(&format!("state/zvols/tank+zendiloos.sandboxes+{ID}-home"))).unwrap();
    assert_eq!(
        host.run(again()).await,
        Response::SandboxDomainAgain { defined: false, missing: vec![format!("{ID}-home")] }
    );
    assert_eq!(state(&host), "");
}

#[tokio::test]
async fn a_sandbox_started_with_the_machine_takes_its_checkpoint_too() {
    let host = life_host().await;
    fs::write(host.path("state/tank+projects"), "").unwrap();
    fs::create_dir_all(host.path("volume1/projects/website")).unwrap();
    fs::write(host.path("no-pins"), "").unwrap();
    let mut marked = with_folder(true);
    marked.autostart = true;
    assert_eq!(host.run(Request::CreateSandbox { spec: marked }).await, Response::Done);
    host.operations.recover().await;
    for _ in 0..200 {
        if state(&host) == "running\n" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(state(&host), "running\n");
    let Response::SandboxCheckpoints { checkpoints } =
        host.run(Request::SandboxCheckpoints { share: projects() }).await
    else {
        panic!("no list")
    };
    assert_eq!(checkpoints.len(), 1);
    assert_eq!((checkpoints[0].sandbox.as_str(), checkpoints[0].why), (ID, Some(CheckpointWhy::Start)));
}
