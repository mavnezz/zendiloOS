//! Setting up the guest's network: it has no network card. A dummy
//! interface carries the default route (a `connect()` needs a route before
//! netfilter can redirect it), nftables redirects what would leave to the
//! guest tools ([`crate::forward`]), and the resolver is their DNS stub.

use std::path::Path;

use anyhow::Context;
use zendiloos_exec::{Limits, Program};

use crate::files;

/// The dummy interface and its address, in the benchmarking range, which
/// is closed to every sandbox anyway.
pub const DUMMY: &str = "sbx0";
pub const DUMMY_ADDRESS: &str = "198.18.0.1/32";
/// The nftables ruleset, loaded with `nft -f`.
pub const RULES: &str = include_str!("sandbox.nft");
/// The guest's resolver: the guest tools' stub. EDNS lets answers up to the
/// client's buffer come over UDP.
pub const RESOLV_CONF: &str = "# Written by zendiloOS's guest tools: the DNS stub, which asks the NAS.\n\
                               nameserver 127.0.0.1\noptions edns0 trust-ad\n";

/// The programs the setup runs: iproute2's `ip` and `nft`.
#[derive(Debug, Clone)]
pub struct Programs {
    pub ip: Program,
    pub nft: Program,
}

impl Programs {
    pub fn find() -> anyhow::Result<Self> {
        Ok(Self { ip: crate::program("ip")?, nft: crate::program("nft")? })
    }
}

/// Sets the network up; what is there already is replaced, so a restart of
/// the guest tools sets it up again.
pub async fn set_up(programs: &Programs, resolv_conf: &Path) -> anyhow::Result<()> {
    ip(programs, &["link", "set", "lo", "up"]).await?;
    if ip(programs, &["link", "show", "dev", DUMMY]).await.is_err() {
        ip(programs, &["link", "add", DUMMY, "type", "dummy"]).await?;
    }
    ip(programs, &["address", "replace", DUMMY_ADDRESS, "dev", DUMMY]).await?;
    ip(programs, &["link", "set", DUMMY, "up"]).await?;
    ip(programs, &["route", "replace", "default", "dev", DUMMY]).await?;
    zendiloos_exec::run_with_input(&programs.nft, ["-f", "-"], RULES.as_bytes(), Limits::default())
        .await
        .and_then(|output| output.success(&programs.nft))
        .context("nft cannot load the sandbox's rules")?;
    files::replace(resolv_conf, RESOLV_CONF.as_bytes(), 0o644)
        .with_context(|| format!("cannot write {}", resolv_conf.display()))
}

async fn ip(programs: &Programs, args: &[&str]) -> anyhow::Result<()> {
    zendiloos_exec::run(&programs.ip, args, Limits::default())
        .await
        .and_then(|output| output.success(&programs.ip))
        .with_context(|| format!("ip {}", args.join(" ")))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    use zendiloos_sandbox_proto::address::NEVER_OPEN_V4;

    /// A fake program that logs its arguments (and its input) to `log`,
    /// failing for arguments that contain `fail`.
    fn fake(dir: &Path, name: &str, fail: &str) -> Program {
        let path = dir.join(name);
        let log = dir.join("log");
        let script = format!(
            "#!/bin/sh\necho \"{name} $*\" >> '{}'\ncase \"$*\" in *{fail}*) exit 1 ;; esac\n\
             if [ \"$1\" = -f ]; then cat >> '{}'; fi\n",
            log.display(),
            log.display()
        );
        std::fs::write(&path, script).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        Program::new(path).unwrap()
    }

    #[tokio::test]
    async fn sets_up_the_dummy_route_rules_and_resolver() {
        let dir = tempfile::tempdir().unwrap();
        let programs = Programs { ip: fake(dir.path(), "ip", "show"), nft: fake(dir.path(), "nft", "never") };
        let resolv = dir.path().join("resolv.conf");
        std::fs::write(&resolv, "nameserver 10.0.2.3\n").unwrap();
        set_up(&programs, &resolv).await.unwrap();
        let log = std::fs::read_to_string(dir.path().join("log")).unwrap();
        let calls: Vec<&str> =
            log.lines().filter(|line| line.starts_with("ip ") || line.starts_with("nft ")).collect();
        assert_eq!(
            calls,
            [
                "ip link set lo up",
                "ip link show dev sbx0",
                "ip link add sbx0 type dummy",
                "ip address replace 198.18.0.1/32 dev sbx0",
                "ip link set sbx0 up",
                "ip route replace default dev sbx0",
                "nft -f -",
            ]
        );
        assert!(log.contains("table inet zendiloos_sandbox {"), "the rules went to nft");
        assert_eq!(std::fs::read_to_string(&resolv).unwrap(), RESOLV_CONF);
        // Set up again: the dummy is there and is not added twice.
        let programs = Programs { ip: fake(dir.path(), "ip", "dummy"), nft: programs.nft };
        set_up(&programs, &resolv).await.unwrap();
    }

    #[tokio::test]
    async fn a_failing_step_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let resolv = dir.path().join("resolv.conf");
        let programs =
            Programs { ip: fake(dir.path(), "ip", "route"), nft: fake(dir.path(), "nft", "never") };
        let error = set_up(&programs, &resolv).await.unwrap_err();
        assert!(format!("{error:#}").contains("ip route replace default dev sbx0"), "{error:#}");
        let programs = Programs { ip: fake(dir.path(), "ip", "never"), nft: fake(dir.path(), "nft", "-f") };
        let error = set_up(&programs, &resolv).await.unwrap_err();
        assert!(format!("{error:#}").contains("nft"), "{error:#}");
        assert!(!resolv.exists());
    }

    /// The guest refuses early what the relay never opens: the same
    /// networks.
    #[test]
    fn the_rules_mirror_what_the_relay_never_opens() {
        let start = RULES.find("elements = {").unwrap() + "elements = {".len();
        let end = start + RULES[start..].find('}').unwrap();
        let mirrored: Vec<String> =
            RULES[start..end].split(',').map(|element| element.trim().to_owned()).collect();
        let never: Vec<String> = NEVER_OPEN_V4.iter().map(ToString::to_string).collect();
        assert_eq!(mirrored, never);
    }

    #[test]
    fn the_rules_redirect_to_the_guest_tools() {
        let tcp = format!("redirect to :{}", crate::forward::TRANSPARENT_PORT);
        assert_eq!(RULES.matches(&tcp).count(), 2);
        assert_eq!(RULES.matches("udp dport 53 redirect to :53").count(), 2);
        assert_eq!(RULES.matches(&format!("oifname \"{DUMMY}\"")).count(), 8);
        assert!(RULES.contains("ct status dnat accept"));
    }
}
