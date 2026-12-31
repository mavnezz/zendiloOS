# Testing

How zendiloOS is tested, and what has not been tested yet. Architecture and
terms: [architecture.md](architecture.md); what is still to be done is in
the [issues](https://github.com/mavnezz/zendiloOS/issues).

## Levels

| Level | Purpose | How |
|---|---|---|
| Unit tests | models, rules, parsers, protocol validation | parsers against real tool output as fixtures (lsblk, smartctl, mdstat, zpool); `just check` |
| Agent tests | the privileged agent's operations | the real agent against fake programs in a temporary root (a sandbox's checkpoints against a fake `zfs` that keeps the snapshots' properties, inherited ones apart, and writes warnings to stderr; the copy back of an undo run for real on plain folders standing in for the share and its snapshot, links planted to lead out of it, a folder of 20 000 files and trees nested too deeply; its unit still running against a fake `systemctl`); `just check` |
| API tests | endpoints, authentication, permissions | `zendiloosd` in-process with a temporary SQLite database and `zendiloos-sim`; `just check` |
| Frontend tests | components and pages | Vitest with the API answered in the test; `just check` |
| Architecture tests | module boundaries | `zendiloos-architecture`; `just check` |
| Sandbox tests | the sandboxes' relay, guest tools and protocol; zendiloosd's side of the relay's control socket and of the terminal's channel | the relay's services over Unix sockets standing in for vsock, against a stand-in resolver and stand-in providers (plain and TLS); the guest tools against a stand-in relay, with fake `ip` and `nft` and windows on real pseudo terminals; every decoder fed 20 000 random and mutated inputs (architecture.md, 4.18); zendiloosd's control client against a stand-in relay on a Unix socket (the running set with its keys, again after a reconnect), its connection log gathered into batches, its terminal connections against socket pairs standing in for the agent's hand-over (the agent's state, its installer asked for again); the agent's installer against `sh` standing in for runuser; `just check` |
| Development on a workstation | interface and API without root | `just dev` with the simulated agent: fake disks, arrays, users |
| Debian 13 test VMs | the real agent, real tools, destructive operations | QEMU/KVM with Debian's cloud image, 4 SATA and 1 NVMe disk; `just vm-*-test` below |
| Installation ISO | the installer and the first setup | a fresh QEMU machine installed from the ISO, unattended (`just iso-test`, for arm64 `just iso-test arm64`; on GitHub the workflow *ISO test*, by hand) |
| Real hardware | compatibility, performance, everyday use | not yet (see below) |

CI runs `just check` on every push and pull request, runs the backend's
tests once more on an arm64 machine, and builds the packages for amd64 and
arm64 and, for a release, the ISOs. The VM tests run every night on GitHub
([below](#every-night-on-github)), and by hand before changes are merged;
the installation from the ISO has a workflow that is started by hand.
Neither holds up a pull request or a release.

## The VM tests

Each runs end to end against a test VM, through the HTTPS API as the
interface uses it, and looks inside the VM with the real tools. They change
and destroy things: run them in the second VM (`ZENDILOOS_VM=2`), or, where
noted, in a throwaway third one (`ZENDILOOS_VM=3`), never in the first,
which is for trying things by hand. Each script's header says what it
checks and how to run it.

| Test | What it covers |
|---|---|
| `vm-storage-test` | pools: create a mirror from a plan, a disk pulled out, the degraded pool reported, the disk replaced, resilver, scrub, delete |
| `vm-pool-delete-test` | deleting pools: refused while shares, Docker's data or VMs' storage are on them |
| `vm-enclosure-test` | where each disk sits: bays bound by port or serial number, a disk made to blink, the inventory |
| `vm-removable-test` | removable drives (FAT, exFAT, NTFS, ext4) plugged in, used, ejected (not while a unit holds one with mounts of its own or a folder of it bound in; beside the host's root bound in with `rslave`, as monitoring containers have it) and pulled out |
| `vm-sharing-test` | shares with real SMB and NFS clients inside the VM, snapshots and previous versions, the recycle bin; an account made read-only only reads, in a share its group may write to and in its personal folder, and its open connection ends |
| `vm-permissions-test` | share-level access: Samba, the file manager and NFS hold each account to its rule; one ACL on disk |
| `vm-services-test` | the file services' settings reaching Samba and NFS |
| `vm-accounts-test` | accounts, groups, personal folders, the password policy |
| `vm-two-factor-test` | two-factor sign-in with an authenticator app and recovery codes |
| `vm-security-test` | TLS, failed sign-ins and blocked addresses (automatic ones refuse sign-ins only, those set by hand everything), sessions, the session cookie alone refused; wrong passwords over SMB from a client in a network namespace of the VM: repeats and unknown names, the block with SMB as its reason in the list, the audit log and the notification, refused over SMB also after a restart, let in again when lifted |
| `vm-firewall-test` | the firewall with nftables, Docker's published ports, a change that goes back unless confirmed |
| `vm-ssh-test` | SSH as a service: port, rules, switching itself off |
| `vm-config-backup-test` | the configuration backup: downloaded, on a schedule into a share with retention by what the plan wrote (names put there by hand, one stamped years ahead, neither count nor go), refusals (passphrase, noise, a newer schema, a restore without a session answered before its body is through), restored on a fresh third VM instead of its setup with its accounts (UIDs, SMB passwords), name, time zone and SSH and without the backup's sessions, the Backup plugin's key and the projects' files the source's where it has them, acme.sh's account and certificate laid out as zendiloOS keeps them back as its account's alone with only what zendiloOS needs of their settings, and a backup whose acme.sh settings set a hook refused for those files; restored on VM 2 from while a share was being deleted, after a share of its name was made anew, which keeps its data (VM 2 and VM 3) |
| `vm-pool-import-test` | a configuration backup restored on its machine installed afresh (`vm.sh reinstall`: a new system disk and host id, the spare disks kept): the pool found by `zpool import`, offered as this machine's own by the restored host id, imported when asked, its share's file reachable over SMB again and mounted after a reboot; the network's settings set aside without drift; the firewall's defaults until the backup's rules are confirmed, back unconfirmed; the Backup plugin's SSH key the old one, a project's file back with its pinning unit, its folder pinned after the reboot; a VM made before the backup waiting for the plugin and its pool, then defined again with its UUID, its UEFI variables told as new (VM 3, about 25 minutes with the VM plugin's packages) |
| `vm-hostname-test` | renaming the machine: the host name, `/etc/hosts`, Samba's NetBIOS name, `<name>.local` through Avahi, the certificate; the name put back |
| `vm-web-server-test` | the web interface's ports and certificates (a new port confirmed after signing in again there), ACME, HSTS with an issued certificate and turned off again |
| `vm-notify-test` | notifications by e-mail and webhook |
| `vm-ups-test` | a UPS: Network UPS Tools installed from its page, NUT's simulated UPS followed, a power cut and its end told, its state passed on to other devices with their account, the VM powered off below the charge set and, following a second NUT server as another device's, after its minutes on battery, its shutdown told by the clock; started again, a UPS gone silent told |
| `vm-tailscale-test` | Tailscale's plugin: installed from its own archive and nothing else taken from there, the page to sign in at, a dead and a wrongly signed archive that do not stop a check for updates, a refusal of the firewall that stands against Tailscale's accept, nothing left after the removal; no sign-in, which takes an account (tried by hand on 2026-12-31: signed in, the web interface opened from a phone through Tailscale) |
| `vm-network-test` | changing a card's addresses, a change that cuts the VM off going back |
| `vm-network-takeover-test` | taking the network over from ifupdown, confirmed and not (VM 3) |
| `vm-network-bridge-test` | bridges, bonds and VLANs, frames bridged past Docker's FORWARD chain (VM 3, with spare cards) |
| `vm-docker-install-test` | installing Docker as the App Center's plugin |
| `vm-docker-test` | Docker projects, consent for what reaches beyond the containers, the terminal, image updates |
| `vm-project-pins-test` | a project runs as it was confirmed |
| `vm-docker-volumes-test` | Docker's volumes backed up, kept and restored |
| `vm-app-center-test` | an app from the catalog becoming an administrator's own project |
| `vm-vms-test` | virtual machines: the plugin, VMs with several disks and cards, editing, the image library, the console, live load |
| `vm-sandboxes-test` | sandboxes: the plugin's hardware check and packages (no network of libvirt's, QEMU's folder 0751, the SSH generator masked, the relay enabled where the package brings it, each step seen by the page), its storage on a pool with libvirt not bound to it, a second pool's dataset of the sandboxes' left unmounted and named, a base image built with mmdebstrap and its log (the zvol with `@ready`, the kernel and initramfs, the image's account, umask, the guest tools' three units and fstab read with debugfs); a sandbox on a folder of a share made from it and started in the nested VM (its QEMU account, zvols, kernel and domain; its run directory root's and its entries' owners and modes, which its QEMU account cannot add to, rename in or remove from; QEMU as its account and group, virtiofsd as its account with the pools' folders inaccessible; its serial log read), reached through its terminal's WebSocket (`scripts/vm-sandbox-terminal-probe.mjs`): a file written in `/workspace` belongs to the account and `zendiloos-files` with 0660, a public host answers, the NAS's address and a LAN address are refused; neither its own QEMU account, a second sandbox's nor `libvirt-qemu` connects to its terminal's socket, and only its own to its folder's; given an invalid Anthropic key while it runs, a request through the gateway without a credential of the guest's gets Anthropic's 401 for an invalid key (the stored key put in by the relay), also after the relay restarted; the NAS's and a LAN address asked of the relay straight over vsock refused; the connection log shows the public host, the gateway's request and the refusals; the key is in no file of the guest, no answer of the API and no journal line, and stays while used; Claude Code installed from its publisher on the first start onto the home disk and run as `agent`; stopped, reset with its home disk kept, removed without a trace; the base removed only once no zvol is cloned from it; builds cut off by the agent's restart and by the agent killed leave nothing; the storage taken off its pool once empty and set up again. Checkpoints: one taken at the start (a snapshot of the folder's share naming the sandbox, its properties read with `zfs get`, in the share's snapshots too) and one by hand while it runs; a file the guest changed and one it added show in Changes; an undo refused while it runs and with another name, then the folder brought back while stopped (the file's content, owner and mode back, the added file gone, the share's other folder and its snapshots untouched, no `rollback` in `zpool history`, no mount of the share's snapshots left in the host's namespace, its unit gone, and the checkpoint undone to destroyed by hand afterwards); fewer kept removes the sandbox's oldest alone, never the share's own snapshot nor another sandbox's. Through the relay: `git ls-remote` over SSH to github.com refused for want of a key (so reached) and `docker pull hello-world`. Started with the NAS: the test VM restarted (`ZENDILOOS_SANDBOXES_REBOOT=1`, which CI sets; by hand on a shared VM the agent is restarted as in a new boot instead) and the sandbox running again, with a checkpoint of that start. A configuration restored onto a NAS installed afresh, as one machine can show it: its domain, QEMU account and kept files removed, zendiloosd's restart defines it again; its home disk renamed away, it says its disks are missing and cannot start, and is defined again once it is back |
| `vm-vm-backup-test` | VMs' snapshots of all disks at once, rolled back and compared by checksum, backups into a share restored as a new VM and over the old one, a backup canceled; a TPM and Secure Boot with Microsoft's keys, those of 2023 among them (a boot loader signed only with one of 2023 is refused with Debian's UEFI variables and starts with zendiloOS's); the IOMMU reported, USB passthrough where the test VM has USB (PCI passthrough skipped: the test VM has no IOMMU) |
| `vm-backup-test` | backup tasks: the plugin, mirrors and versions between pools, a USB drive when plugged in, an rsync daemon and SSH with a pinned host key, a pull, restores, an encrypted backup with rclone |
| `vm-update-test` | updates of Debian and zendiloOS through the interface, signed releases, refusals, a newer kernel without its ZFS module never started |
| `vm-upgrade-test` | a machine set up with an older package keeps its accounts, pools, shares and files when a newer one is installed |
| `vm-remove-test` | the package removed: the firewall's rules stay in force; purged: they go, and so do the secrets zendiloOS made (the backup key, acme.sh's accounts, issued keys, NUT's passwords) and its units that run the agent |
| `iso-test` | installing from the ISO, the rescue entry in its menus, the first setup, a pool, the network managed by systemd-networkd, a configuration backup restored |

### Every night on GitHub

The workflow *VM tests* (`.github/workflows/vm-tests.yml`) runs the VM
tests every night on main, and by hand: Actions → VM tests → Run workflow,
with one group or all. CI runs all groups for every push to main and every
release tag, with the amd64 package it built, and publishes that release or
the development build only once they passed (docs/releases.md). One job
builds the commit's package (or takes CI's), and once more with a newer
version (`<version>.vmtest1`, a release's `<version>.1`) that
`vm-update-test` offers as an update. Then each group runs on a runner of
its own (4 vCPUs, 16 GB, KVM with nested virtualization), in test VMs made afresh there:
`scripts/vm-ci.sh <group>` creates and starts them, installs the package,
sets zendiloOS up (`admin`, "correct horse battery") with the setup code,
makes what the group's tests need and runs the tests in order, stopping at
the first that fails. A test that passed fails too if the system agent's
journal says it was refused a write ("Read-only file system"): its sandbox
writes only the folders of `/etc` its unit names (architecture, 4.6), and
an operation may only log what it could not write. The run's summary has each step's time; a group that
failed leaves an artifact with each test's output, each VM's console, and
from inside it the journals of `zendiloosd` and `zendiloos-agent` and the
whole journal of its boot. Debian's cloud image is kept in the cache for a
week.

On a workstation `just vm-ci <group>` does the same, in VMs it makes
itself (2, and 3 for a second one, or from `ZENDILOOS_VM` on: refused if
they exist); `just vm-ci list` names the groups. They are destroyed once
the group passed and keep running after a failure.

What the network does is not the test's to judge. The VMs' apt tries a
download five times, and their Docker fetches Docker Hub's images through
Google's mirror of it (`mirror.gcr.io`; `ZENDILOOS_VM_REGISTRY_MIRROR`
names another, empty for none): Docker Hub limits fetches without an
account per address, and a runner shares its address with others.

The scripts run with `set -o pipefail`, so a check never pipes into
`grep -q` (or `-m`) in the script's own shell: grep leaves at the first
match, the command still writing gets SIGPIPE, and the pipeline fails
although the line was there; a negated check then passes although it was.
Such a check reads the output first, `grep -q PATTERN <<<"$(vm '…')"`; a
pipe inside the VM's command (`vm 'a | grep -q b'`) is fine, the VM's
shell has no pipefail. `just check` refuses such pipes
(`scripts/check-test-pipes.mjs`).

| Group | Its VMs | Tests, in order | Time |
|---|---|---|---|
| storage | the pool tank on the NVMe disk | storage, pool-delete, enclosure, removable, notify | 17 min |
| sharing | the pools apps (NVMe) and tank (a SATA disk), Docker on apps, NFS on | sharing, permissions, services, accounts, two-factor, backup | 14 min |
| security | set up only | security, ssh, hostname, web-server, ups, tailscale | 25 min |
| docker | the pool apps (NVMe), Docker on it, Uptime Kuma from the App Center as a project | docker-install, docker, app-center, project-pins, docker-volumes, firewall | 19 min |
| vms | the pools apps and tank; Debian's kernel instead of the cloud one, for a USB controller | network, vms, vm-backup | 15 min |
| sandboxes | the pools apps (NVMe) and tank; 8 GiB and 4 CPUs (`ZENDILOOS_VM_MEMORY`, `ZENDILOOS_VM_CPUS`), for a sandbox of 2 GiB beside the NAS's reserve; `ZENDILOOS_SANDBOXES_REBOOT=1`, so the test restarts it for the start with the NAS | sandboxes | 30 min |
| network | two spare cards | network-takeover, network-bridge | 12 min |
| restore | a second VM, installed and never set up; the first with tank and a share | config-backup | 12 min |
| pool-import | one VM (3), installed and never set up | pool-import | 14 min |
| upgrade | nothing installed; 0.2.0's package from GitHub's releases, the last before share-level permissions | upgrade, update, remove | 6 min |

The times, of a run in November 2026, include making the VMs: about four
minutes each, most of it DKMS building ZFS. `vm-security-test` and
`vm-two-factor-test` fail sign-ins on purpose, which zendiloosd counts per
address (20 in 15 minutes): they run in different groups, and nginx's limit
of sign-ins gets a minute's rest after each. What a test skips by itself
it skips in CI too: PCI passthrough in `vm-vm-backup-test` (the test VM has
no IOMMU), apps installed the earlier way in `vm-app-center-test` (none can
be installed so any more), and Debian's updates in `vm-update-test` when the
cloud image is up to date.

## arm64

What is tested of the arm64 build, and how:

- **The backend's tests run natively on arm64** in CI (*Rust on arm64*, on
  GitHub's `ubuntu-24.04-arm`, warnings failing too): what can differ
  between the architectures (ioctl numbers and struct sizes through
  `rustix`, the `zendiloos-exec` sandbox, `stat` fields, the C the crates
  bring) runs there, not only compiled. A release waits for it. `just
  check`, with the coverage, the frontend and the other gates, runs on
  amd64 only: the same code.
- **The package** is cross-compiled for arm64 in CI as on a workstation
  (`just deb arm64`); its programs are `aarch64` ELF files, its
  dependencies told by `dpkg-shlibdeps` from arm64's C library.
- **The update runner** takes only the package of its own architecture:
  the agent's tests refuse an amd64 package on an arm64 machine and a
  package whose name and `Architecture` disagree; zendiloosd picks each
  architecture's package from a release that holds both.
- **The installation ISO** for arm64 (`just iso-test arm64`, or the
  workflow *ISO test* with `arm64`) installs into QEMU's `virt` machine with
  UEFI (AAVMF) and runs the same checks as amd64's. Without KVM, on an x86
  machine and on GitHub's arm64 runners alike, QEMU emulates the CPU
  (TCG), which is far slower. Measured once on an x86 workstation (six
  cores, four of them emulating; 2026-11-12): the installer took 76
  minutes from its start to GRUB (the CD found on virtio-scsi, the disk
  partitioned for UEFI, the base system, `linux-headers-arm64`, the
  upgrade, SSH); zendiloOS's package, DKMS building ZFS and the first start
  come after that and were not waited for. The whole run takes some hours,
  so it is not part of CI: run it by hand (the workflow gives it 5½ hours)
  before a release that changes the installer, the package's dependencies
  or the ISO.
- **Not offered on arm64 and refused there**: virtual machines (the plugin
  says so, the runner refuses to install QEMU for x86), and apps of a
  catalog whose images are not made for arm64.

Not tested on arm64 yet: the installation from the ISO to its end (the
package installed, ZFS built, the first start and the checks after it;
the workflow *ISO test* with `arm64` does it), the programs running on
arm64 (only the tests have), real boards (the firmware, U-Boot's UEFI
without boot entries, SATA controllers and network cards of the boards), the VM
tests (the test VMs are amd64's), Docker apps actually running on arm64,
and updating an arm64 NAS from one release to the next (the checks are the
same as amd64's and tested in the agent's tests; the whole path needs an
arm64 release first).

## Not tested yet

- **Real hardware.** zendiloOS has run only in QEMU machines. Trial
  operation on a real NAS with data one can lose is still to come; on
  arm64 no real board at all (see [arm64](#arm64)).
- **A real UPS, beyond one.** An Eaton Ellipse PRO 1200 on USB has been
  followed on x86-64 (2026-11-14): found by *Detect*, its
  reading shown, a power cut and its end told, the timer dropped when the
  power was back in time, the NAS shut down after its minute on battery.
  Not tried on a real UPS yet: the shutdown at a low battery or below a
  charge, a UPS cutting its output after the shutdown, SNMP, and another
  make of NAS following zendiloOS's UPS. For those the VM test's simulated
  UPS (`dummy-ups`) is all there is.
- **Windows and macOS as clients.** SMB has been tested with `smbclient`
  inside the test VM, and discovery (WS-Discovery, Bonjour) is set up, but
  no Windows or macOS machine has used a share yet.
- **The bay order of the built-in NAS models** (the UGREEN DXP4800 Plus
  first) has not been confirmed on the real machine.
- **Sandboxes on a NAS rather than nested.** The VM test group runs a
  sandbox inside a test VM, itself under KVM: boot times, the folder's
  speed and the memory a sandbox holds are those of nested virtualisation.
  arm64 sandboxes have not run under KVM (the base image's approach was
  booted under emulation in the prototype only).
- **Sandboxes after a real restore.** Defining sandboxes again after a
  configuration was restored onto a NAS installed afresh is tested by the
  use cases, the agent's tests and, in the `sandboxes` group, on one
  machine whose domain, QEMU account and kept files are removed by hand;
  the `pool-import` group (a real reinstall) does not make a sandbox, as
  building a base image there would take as long as the group itself.
- **Backups to Google Drive and OneDrive.** Their sign-in and rclone's
  backends are tested against fakes only; no backup has gone to a real
  account yet.
