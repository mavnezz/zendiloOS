//! A sandbox's libvirt domain (docs/architecture.md, 4.17), as the phase 0
//! prototype found it best: KVM, `q35` with qboot on amd64 and `virt` with
//! no firmware on arm64, the base's kernel started directly, memory shared
//! through `memfd` (virtiofs needs it), QEMU as the sandbox's own account
//! and group (a static DAC label: libvirt gives QEMU that account's groups,
//! `kvm` among them for `/dev/kvm`, and whatever it labels for the domain
//! that account's and group's), the system, home and tools disks, the folder
//! through virtiofs, vsock with a fixed CID, the terminal's channel, a
//! serial console into a file, virtio-rng and the balloon. No network
//! card, no USB, no graphics, no TPM. Built from the checked spec alone,
//! every value escaped.
//!
//! The guest's configuration goes to fw_cfg from a file in the run
//! directory (`config.json`, written at every start), not inline: libvirt
//! hands an inline entry to QEMU as `string=` without doubling its commas,
//! and QEMU would read a JSON document's commas as its own.
//!
//! The serial log and the terminal's socket are never labelled for the
//! sandbox's QEMU (`<seclabel model='dac' relabel='no'/>`): virtlogd writes
//! the log as root and QEMU writes into a pipe to it; libvirt makes the
//! socket and hands QEMU its descriptor, so it stays root's and only root
//! (the system agent) connects to it, never a QEMU.

use std::path::{Path, PathBuf};

use zendiloos_agent_proto::{SANDBOX_FOLDER_TAG, SANDBOXES_DATASET, SandboxSpec};

/// libvirt's `<shares>` and `<blkiotune><weight>`: half of the default
/// (cgroup v2's `cpu.weight` and `io.weight` of 100), so Samba and the NAS
/// stay responsive while an agent compiles. libvirt's schema knows only
/// cgroup v1's weights of 100 and more: the domain is defined without
/// validating against it.
pub(crate) const CPU_SHARES: u32 = 50;
pub(crate) const IO_WEIGHT: u32 = 50;

/// The name of the terminal's channel in the guest, as the guest tools
/// read it (`zendiloos_sandbox_proto::TERMINAL_CHANNEL`).
pub(crate) const TERMINAL_CHANNEL: &str = "org.zendiloos.terminal";
/// The fw_cfg entry of the guest's configuration
/// (`zendiloos_sandbox_proto::CONFIG_ENTRY`).
pub(crate) const CONFIG_ENTRY: &str = "opt/org.zendiloos/config";

/// Where a domain's files are.
#[derive(Debug, Clone)]
pub(crate) struct Places {
    /// `/dev/zvol`: the disks are `<pool>/zendiloos.sandboxes/<id>-system`
    /// and `-home` below it.
    pub zvols: PathBuf,
    /// The sandbox's own copies of its base's kernel and initramfs.
    pub kernel: PathBuf,
    pub initrd: PathBuf,
    /// The guest tools' read-only disk of this release.
    pub tools: PathBuf,
    /// The run directory: `term.sock`, `folder.sock`, `serial.log`,
    /// `config.json`.
    pub run: PathBuf,
    /// QEMU's program.
    pub emulator: PathBuf,
    /// qboot, on amd64.
    pub qboot: PathBuf,
    /// The sandbox's QEMU account and its own group, by number.
    pub uid: u32,
    pub gid: u32,
    /// Debian's name of the machine's architecture.
    pub architecture: &'static str,
    /// The CPU's virtualisation as the machine names it (`vmx`, `svm`),
    /// which the guest is not given: a hypervisor in the guest would reach
    /// far more of KVM than a sandbox needs.
    pub virtualization: Option<String>,
}

/// `&`, `<`, `>` and quotes as XML wants them. Checked values hold none of
/// these; escaped all the same.
pub(crate) fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('\'', "&apos;")
        .replace('"', "&quot;")
}

fn path(path: &Path) -> String {
    escape(&path.to_string_lossy())
}

/// The domain's XML.
pub(crate) fn domain_xml(spec: &SandboxSpec, places: &Places) -> String {
    let amd64 = places.architecture != "arm64";
    let name = escape(&spec.id.domain());
    let dataset = format!("{}/{SANDBOXES_DATASET}", spec.storage.pool.as_str());
    let disk = |zvol: String| path(&places.zvols.join(&dataset).join(zvol));
    let run = |file: &str| path(&places.run.join(file));
    let (os_type, loader, console, features) = if amd64 {
        (
            "<type arch='x86_64' machine='q35'>hvm</type>",
            format!("\n    <loader type='rom' readonly='yes'>{}</loader>", path(&places.qboot)),
            "ttyS0",
            "  <features>\n    <acpi/>\n    <ps2 state='off'/>\n  </features>\n",
        )
    } else {
        ("<type arch='aarch64' machine='virt'>hvm</type>", String::new(), "ttyAMA0", "")
    };
    let cpu = "  <cpu mode='host-passthrough' check='none' migratable='off'";
    let cpu = match &places.virtualization {
        Some(name) => format!("{cpu}>\n    <feature policy='disable' name='{}'/>\n  </cpu>\n", escape(name)),
        None => format!("{cpu}/>\n"),
    };
    let serial_target = if amd64 { "\n      <target type='isa-serial' port='0'/>" } else { "" };
    let folder = match &spec.folder {
        Some(_) => format!(
            "    <filesystem type='mount'>\n      <driver type='virtiofs' queue='1024'/>\n      \
             <source socket='{}'/>\n      <target dir='{SANDBOX_FOLDER_TAG}'/>\n    </filesystem>\n",
            run("folder.sock")
        ),
        None => String::new(),
    };
    format!(
        "<!-- Written by zendiloOS for a sandbox (docs/architecture.md, 4.17); defined anew from its settings. -->\n\
<domain type='kvm'>\n\
  <name>{name}</name>\n\
  <uuid>{uuid}</uuid>\n\
  <memory unit='MiB'>{memory}</memory>\n\
  <currentMemory unit='MiB'>{memory}</currentMemory>\n\
  <memoryBacking>\n    <source type='memfd'/>\n    <access mode='shared'/>\n  </memoryBacking>\n\
  <vcpu placement='static'>{vcpus}</vcpu>\n\
  <cputune>\n    <shares>{CPU_SHARES}</shares>\n  </cputune>\n\
  <blkiotune>\n    <weight>{IO_WEIGHT}</weight>\n  </blkiotune>\n\
  <sysinfo type='fwcfg'>\n    <entry name='{CONFIG_ENTRY}' file='{config}'/>\n  </sysinfo>\n\
  <os>\n    {os_type}{loader}\n    <kernel>{kernel}</kernel>\n    <initrd>{initrd}</initrd>\n    \
<cmdline>root=/dev/vda rw rootfstype=ext4 console={console} quiet</cmdline>\n  </os>\n\
{features}\
{cpu}  <clock offset='utc'/>\n\
  <on_poweroff>destroy</on_poweroff>\n\
  <on_reboot>restart</on_reboot>\n\
  <on_crash>destroy</on_crash>\n\
  <pm>\n    <suspend-to-mem enabled='no'/>\n    <suspend-to-disk enabled='no'/>\n  </pm>\n\
  <seclabel type='static' model='dac' relabel='yes'>\n    <label>+{uid}:+{gid}</label>\n  </seclabel>\n\
  <devices>\n\
    <emulator>{emulator}</emulator>\n\
    <disk type='block' device='disk'>\n      <driver name='qemu' type='raw' cache='none' io='native' discard='unmap'/>\n      \
<source dev='{system}'/>\n      <target dev='vda' bus='virtio'/>\n    </disk>\n\
    <disk type='block' device='disk'>\n      <driver name='qemu' type='raw' cache='none' io='native' discard='unmap'/>\n      \
<source dev='{home}'/>\n      <target dev='vdb' bus='virtio'/>\n    </disk>\n\
    <disk type='file' device='disk'>\n      <driver name='qemu' type='raw'/>\n      \
<source file='{tools}'>\n        <seclabel model='dac' relabel='no'/>\n      </source>\n      \
<target dev='vdc' bus='virtio'/>\n      <readonly/>\n    </disk>\n\
{folder}\
    <controller type='usb' model='none'/>\n\
    <serial type='file'>\n      <source path='{serial}' append='off'>\n        <seclabel model='dac' relabel='no'/>\n      </source>{serial_target}\n    </serial>\n\
    <console type='file'>\n      <source path='{serial}' append='off'>\n        <seclabel model='dac' relabel='no'/>\n      </source>\n      \
<target type='serial' port='0'/>\n    </console>\n\
    <channel type='unix'>\n      <source mode='bind' path='{terminal}'>\n        <seclabel model='dac' relabel='no'/>\n      </source>\n      \
<target type='virtio' name='{TERMINAL_CHANNEL}'/>\n    </channel>\n\
    <rng model='virtio'>\n      <backend model='random'>/dev/urandom</backend>\n    </rng>\n\
    <memballoon model='virtio' freePageReporting='on'>\n      <stats period='5'/>\n    </memballoon>\n\
    <vsock model='virtio'>\n      <cid auto='no' address='{cid}'/>\n    </vsock>\n\
  </devices>\n\
</domain>\n",
        uuid = escape(spec.uuid.as_str()),
        memory = spec.memory_mib,
        vcpus = spec.vcpus,
        config = run("config.json"),
        kernel = path(&places.kernel),
        initrd = path(&places.initrd),
        uid = places.uid,
        gid = places.gid,
        emulator = path(&places.emulator),
        system = disk(spec.id.system_disk()),
        home = disk(spec.id.home_disk()),
        tools = path(&places.tools),
        serial = run("serial.log"),
        terminal = run("term.sock"),
        cid = spec.cid.get(),
    )
}

/// The tools disks a domain's XML names: whether a running sandbox still
/// uses an older release's. Read in ours and in libvirt's own (`virsh
/// dumpxml`, which adds attributes after the file's name): every file a
/// `<source file=…>` names whose name is `tools-….img`.
pub(crate) fn tools_in(xml: &str) -> impl Iterator<Item = &str> {
    xml.split("<source file=").skip(1).filter_map(|rest| {
        let quote = rest.chars().next().filter(|c| matches!(c, '\'' | '"'))?;
        let path = &rest[1..1 + rest[1..].find(quote)?];
        let name = path.rsplit('/').next()?;
        (name.starts_with("tools-") && name.ends_with(".img")).then_some(path)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use zendiloos_agent_proto::SandboxSpec;

    pub(crate) fn spec(folder: bool) -> SandboxSpec {
        let mut json = serde_json::json!({
            "id": "0a1b2c3d4e5f",
            "uuid": "8b45cec4-586f-4885-973a-9e24c63b82fe",
            "storage": {"pool": "tank", "volume": 1},
            "base": 2,
            "cid": 1000,
            "vcpus": 2,
            "memory_mib": 4096,
            "system_gib": 32,
            "home_gib": 8,
            "account": "alice",
            "folder": {"volume": 1, "share": "projects", "path": "website", "read_only": false},
            "autostart": false,
            "guest": "{\"version\":1,\"name\":\"web<site>\",\"agent\":\"claude-code\"}"
        });
        if !folder {
            json["folder"] = serde_json::Value::Null;
        }
        serde_json::from_value(json).unwrap()
    }

    fn places(architecture: &'static str) -> Places {
        Places {
            zvols: PathBuf::from("/dev/zvol"),
            kernel: PathBuf::from("/volume1/@sandboxes/0a1b2c3d4e5f/vmlinuz"),
            initrd: PathBuf::from("/volume1/@sandboxes/0a1b2c3d4e5f/initrd.img"),
            tools: PathBuf::from("/volume1/@sandboxes/tools-0.6.0.img"),
            run: PathBuf::from("/run/zendiloos-sandboxes/0a1b2c3d4e5f"),
            emulator: PathBuf::from("/usr/bin/qemu-system-x86_64"),
            qboot: PathBuf::from("/usr/share/qemu/qboot.rom"),
            uid: 995,
            gid: 980,
            architecture,
            virtualization: (architecture == "amd64").then(|| "svm".to_owned()),
        }
    }

    #[test]
    fn a_sandbox_is_the_prototypes_tuned_domain() {
        let xml = domain_xml(&spec(true), &places("amd64"));
        for wanted in [
            "<name>zendiloos-sandbox-0a1b2c3d4e5f</name>",
            "<uuid>8b45cec4-586f-4885-973a-9e24c63b82fe</uuid>",
            "<memory unit='MiB'>4096</memory>",
            "<source type='memfd'/>\n    <access mode='shared'/>",
            "<vcpu placement='static'>2</vcpu>",
            "<shares>50</shares>",
            "<weight>50</weight>",
            "<type arch='x86_64' machine='q35'>hvm</type>",
            "<loader type='rom' readonly='yes'>/usr/share/qemu/qboot.rom</loader>",
            "<kernel>/volume1/@sandboxes/0a1b2c3d4e5f/vmlinuz</kernel>",
            "console=ttyS0",
            "<cpu mode='host-passthrough' check='none' migratable='off'>\n    <feature policy='disable' name='svm'/>\n  </cpu>",
            "<seclabel type='static' model='dac' relabel='yes'>\n    <label>+995:+980</label>",
            "<source dev='/dev/zvol/tank/zendiloos.sandboxes/0a1b2c3d4e5f-system'/>",
            "<source dev='/dev/zvol/tank/zendiloos.sandboxes/0a1b2c3d4e5f-home'/>",
            "cache='none' io='native' discard='unmap'",
            "<source file='/volume1/@sandboxes/tools-0.6.0.img'>\n        <seclabel model='dac' relabel='no'/>",
            "<readonly/>",
            "<source socket='/run/zendiloos-sandboxes/0a1b2c3d4e5f/folder.sock'/>",
            "<target dir='workspace'/>",
            "<controller type='usb' model='none'/>",
            "<source path='/run/zendiloos-sandboxes/0a1b2c3d4e5f/serial.log' append='off'>\n        \
             <seclabel model='dac' relabel='no'/>\n      </source>\n      <target type='isa-serial' port='0'/>",
            "<console type='file'>\n      <source path='/run/zendiloos-sandboxes/0a1b2c3d4e5f/serial.log' append='off'>\n        \
             <seclabel model='dac' relabel='no'/>",
            "<source mode='bind' path='/run/zendiloos-sandboxes/0a1b2c3d4e5f/term.sock'>\n        \
             <seclabel model='dac' relabel='no'/>\n      </source>",
            "<target type='virtio' name='org.zendiloos.terminal'/>",
            "<memballoon model='virtio' freePageReporting='on'>",
            "<cid auto='no' address='1000'/>",
            "<entry name='opt/org.zendiloos/config' file='/run/zendiloos-sandboxes/0a1b2c3d4e5f/config.json'/>",
        ] {
            assert!(xml.contains(wanted), "{wanted}\n{xml}");
        }
        for never in ["<interface", "<graphics", "<video", "<tpm", "<hostdev", "autostart"] {
            assert!(!xml.contains(never), "{never}");
        }
        assert_eq!(tools_in(&xml).collect::<Vec<_>>(), ["/volume1/@sandboxes/tools-0.6.0.img"]);
        // As libvirt writes a running domain's: double quotes or attributes
        // after the name, and other files beside it.
        let live = "<disk type=\"file\"><source file=\"/volume1/@sandboxes/tools-0.5.9.img\" index=\"1\"/></disk>\n\
                    <disk><source file='/volume1/@sandboxes/0a1b2c3d4e5f/other.img'/></disk>";
        assert_eq!(tools_in(live).collect::<Vec<_>>(), ["/volume1/@sandboxes/tools-0.5.9.img"]);
    }

    #[test]
    fn without_a_folder_there_is_no_virtiofs_and_arm64_has_no_firmware() {
        let xml = domain_xml(&spec(false), &places("arm64"));
        assert!(!xml.contains("<filesystem") && !xml.contains("folder.sock"));
        assert!(xml.contains("<type arch='aarch64' machine='virt'>hvm</type>"));
        assert!(xml.contains("  <cpu mode='host-passthrough' check='none' migratable='off'/>\n  <clock"));
        assert!(!xml.contains("<loader") && !xml.contains("<acpi/>") && !xml.contains("ps2"));
        assert!(xml.contains("console=ttyAMA0"));
    }

    #[test]
    fn values_are_escaped() {
        assert_eq!(escape("<a href='x'>&\"</a>"), "&lt;a href=&apos;x&apos;&gt;&amp;&quot;&lt;/a&gt;");
    }
}
