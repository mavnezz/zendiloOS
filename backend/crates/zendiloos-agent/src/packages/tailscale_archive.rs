//! Tailscale's own archive, the one source of packages beside Debian's
//! (docs/architecture.md, 4.19): what is written to add it, how apt goes on
//! without it when it is broken, and what goes with the plugin.
//!
//! - The archive's key comes with zendiloOS's package, never over the
//!   network with the archive. A copy lies in `/etc/apt/keyrings`, so that
//!   apt still reads its sources once zendiloOS is removed.
//! - A preferences file lets apt take `tailscale` from there and nothing
//!   else, whatever the archive offers.
//! - tailscaled's settings go into a drop-in of its unit: its own file,
//!   `/etc/default/tailscaled`, is one its package asks about in an upgrade
//!   when it was changed.
//! - An archive that is gone or cannot be verified makes `apt-get update`
//!   fail as a whole, or, where lists of it are there from before, only
//!   warn. Debian's security updates must not hang on Tailscale, nor may
//!   Tailscale grow old unnoticed: the lists are then fetched without it,
//!   and the report names it.

use std::fs;
use std::io::{ErrorKind, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use super::{Debian, debian, run_text};

/// The archive's host, by which the report names it and the pin finds it.
pub(super) const ARCHIVE_HOST: &str = "pkgs.tailscale.com";
/// Below `/etc`.
const KEY: &str = "apt/keyrings/zendiloos-tailscale.gpg";
const SOURCE: &str = "apt/sources.list.d/zendiloos-tailscale.sources";
const PREFERENCES: &str = "apt/preferences.d/zendiloos-tailscale";
const DROP_IN: &str = "systemd/system/tailscaled.service.d/zendiloos.conf";
/// `apt-get update` that fails on what it else only warns of.
const UPDATE_STRICTLY: &[&str] = &["-o", "APT::Update::Error-Mode=any", "update"];
const HEADER: &str = "# Written by zendiloOS; changes made here are replaced.\n";

/// The archive in deb822 form; `enabled` is off only while the lists are
/// fetched without it.
fn source(key: &Path, enabled: bool) -> String {
    format!(
        "{HEADER}Enabled: {}\nTypes: deb\nURIs: https://{ARCHIVE_HOST}/stable/debian\nSuites: trixie\n\
         Components: main\nSigned-By: {}\n",
        if enabled { "yes" } else { "no" },
        key.display()
    )
}

/// Nothing from the archive but `tailscale`.
fn preferences() -> String {
    format!(
        "{HEADER}Package: *\nPin: origin {ARCHIVE_HOST}\nPin-Priority: -1\n\n\
         Package: tailscale\nPin: origin {ARCHIVE_HOST}\nPin-Priority: 500\n"
    )
}

/// tailscaled sends its log to Tailscale unless told not to.
fn drop_in() -> String {
    format!("{HEADER}[Service]\nEnvironment=TS_NO_LOGS_NO_SUPPORT=true\n")
}

/// Writes `path` whole, readable by everyone (apt reads as `_apt`).
fn put(path: &Path, content: &[u8]) -> Result<(), String> {
    let written = (|| {
        if let Some(folder) = path.parent() {
            fs::create_dir_all(folder)?;
        }
        // Not ending in what apt or systemd read, should it stay behind.
        let mut temporary = path.as_os_str().to_owned();
        temporary.push(".zendiloos-new");
        let temporary = PathBuf::from(temporary);
        let mut file =
            fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o644).open(&temporary)?;
        file.write_all(content)?;
        file.sync_all()?;
        fs::rename(&temporary, path)
    })();
    written.map_err(|e: std::io::Error| format!("{}: {e}", path.display()))
}

fn take_away(path: &Path) -> Result<(), String> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != ErrorKind::NotFound => Err(format!("{}: {error}", path.display())),
        _ => Ok(()),
    }
}

/// Whether apt complains about the archive, not only names it.
fn blames_the_archive(complaint: &str) -> bool {
    complaint
        .lines()
        .any(|line| ["E:", "W:", "Err:"].iter().any(|k| line.starts_with(k)) && line.contains(ARCHIVE_HOST))
}

impl Debian {
    /// apt's lists, fetched anew; without Tailscale's archive should they
    /// not come with it, whose host is then returned.
    pub(super) fn fetch_lists(&self) -> Result<Vec<String>, String> {
        let path = self.etc.join(SOURCE);
        if !path.exists() {
            return self.apt(&["update"]).map(|()| Vec::new());
        }
        let key = self.etc.join(KEY);
        // Its key as this zendiloOS brings it (the archive may have
        // changed it since), and on again after a run that was cut off.
        if let Ok(shipped) = fs::read(&self.tailscale_key) {
            put(&key, &shipped)?;
        }
        put(&path, source(&key, true).as_bytes())?;
        let Err(with_it) = self.apt(UPDATE_STRICTLY) else {
            return Ok(Vec::new());
        };
        if !blames_the_archive(&with_it) {
            // Another's: as it counts without Tailscale.
            return self.apt(&["update"]).map(|()| Vec::new());
        }
        put(&path, source(&key, false).as_bytes())?;
        let without = self.apt(&["update"]);
        put(&path, source(&key, true).as_bytes())?;
        match without {
            Ok(()) => {
                println!("apt's lists were fetched without {ARCHIVE_HOST}");
                Ok(vec![ARCHIVE_HOST.to_owned()])
            }
            // Not Tailscale's archive alone.
            Err(error) => Err(error),
        }
    }

    /// apt's lists for the installation, which needs the archive's.
    fn fetch_with_it(&self) -> Result<(), String> {
        match self.apt(UPDATE_STRICTLY) {
            Err(error) if !blames_the_archive(&error) => self.apt(&["update"]),
            fetched => fetched,
        }
    }

    /// Adds the archive and installs `tailscale` from it. What was added
    /// goes again where it was not installed.
    pub(super) fn install_tailscale(
        &self,
        step: &mut dyn FnMut(&str) -> Result<(), String>,
    ) -> Result<(), String> {
        step("lists")?;
        self.finish_interrupted()?;
        let shipped = fs::read(&self.tailscale_key)
            .map_err(|e| format!("the key of Tailscale's archive, {}: {e}", self.tailscale_key.display()))?;
        let installed = (|| {
            let key = self.etc.join(KEY);
            put(&key, &shipped)?;
            put(&self.etc.join(PREFERENCES), preferences().as_bytes())?;
            // Before the package, which starts tailscaled at once.
            put(&self.etc.join(DROP_IN), drop_in().as_bytes())?;
            put(&self.etc.join(SOURCE), source(&key, true).as_bytes())?;
            self.fetch_with_it()?;
            step("install")?;
            self.apt(&["install", "--yes", "--no-install-recommends", "tailscale"])
        })();
        if installed.is_err()
            && !self.installed("tailscale")
            && let Err(error) = self.remove_archive()
        {
            println!("what was added for Tailscale stays in part: {error}");
        }
        installed
    }

    /// Signs the NAS out, removes `tailscale` and all that was added for
    /// it, the NAS's key for the network included.
    pub(super) fn remove_tailscale(
        &self,
        step: &mut dyn FnMut(&str) -> Result<(), String>,
    ) -> Result<(), String> {
        step("remove")?;
        self.finish_interrupted()?;
        // The network's owner else keeps a device that is gone. Without a
        // connection it stays in their list, where they can remove it.
        if self.tailscale.exists()
            && let Err(error) = run_text(&self.timeout, &["30", &self.tailscale.to_string_lossy(), "logout"])
        {
            println!("the NAS was not signed out of Tailscale: {error}");
        }
        self.apt(&["purge", "--yes", "tailscale"])?;
        self.remove_archive()?;
        match fs::remove_dir_all(&self.tailscale_state) {
            Err(error) if error.kind() != ErrorKind::NotFound => {
                return Err(format!("{}: {error}", self.tailscale_state.display()));
            }
            _ => {}
        }
        debian(&self.systemctl, &["daemon-reload"])
    }

    fn remove_archive(&self) -> Result<(), String> {
        // The source first: without its key or its pin it would do harm.
        for file in [SOURCE, PREFERENCES, KEY, DROP_IN] {
            take_away(&self.etc.join(file))?;
        }
        // Only an empty one.
        if let Some(folder) = self.etc.join(DROP_IN).parent() {
            let _ = fs::remove_dir(folder);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{called, host, recorded};
    use super::super::{STATE_FILE, run_with};
    use super::*;
    use zendiloos_agent_proto::PackageRunState;

    fn read(root: &Path, file: &str) -> String {
        fs::read_to_string(root.join("etc").join(file)).unwrap_or_default()
    }

    const STRICTLY: &str = "-o APT::Update::Error-Mode=any update";

    /// apt's calls, without the options every one has.
    fn apt(root: &Path) -> Vec<String> {
        called(root)
            .into_iter()
            .filter(|call| call.starts_with("apt-get"))
            .map(|call| call.rsplit("--force-confold ").next().unwrap_or_default().to_owned())
            .collect()
    }

    #[test]
    fn tailscale_comes_from_its_archive_and_nothing_else_does() {
        let root = tempfile::tempdir().unwrap();
        let (paths, debian) = host(root.path());
        run_with(&paths, &debian, "ab01", "install-tailscale", None, None).unwrap();
        assert_eq!(apt(root.path()), [STRICTLY, "install --yes --no-install-recommends tailscale"]);
        let source = read(root.path(), SOURCE);
        assert!(source.contains("Enabled: yes\n") && source.contains("URIs: https://pkgs.tailscale.com/"));
        assert!(source.contains(&format!("Signed-By: {}\n", root.path().join("etc").join(KEY).display())));
        assert_eq!(read(root.path(), KEY), "the archive's key");
        let pin = read(root.path(), PREFERENCES);
        assert!(pin.contains("Package: *\nPin: origin pkgs.tailscale.com\nPin-Priority: -1\n"), "{pin}");
        assert!(read(root.path(), DROP_IN).contains("TS_NO_LOGS_NO_SUPPORT=true"));
        let run = recorded(&paths, STATE_FILE);
        assert_eq!((run.state, run.step.as_str()), (PackageRunState::Succeeded, "install"));
    }

    #[test]
    fn an_installation_that_fails_leaves_no_archive_behind() {
        let root = tempfile::tempdir().unwrap();
        let (paths, debian) = host(root.path());
        fs::write(root.path().join("apt-fails"), "").unwrap();
        run_with(&paths, &debian, "ab01", "install-tailscale", None, None).unwrap_err();
        for file in [SOURCE, PREFERENCES, KEY, DROP_IN] {
            assert!(!root.path().join("etc").join(file).exists(), "{file}");
        }

        // Without the key nothing is added at all.
        fs::remove_file(root.path().join("apt-fails")).unwrap();
        fs::remove_file(&debian.tailscale_key).unwrap();
        let error = run_with(&paths, &debian, "ab02", "install-tailscale", None, None).unwrap_err();
        assert!(error.contains("the key of Tailscale's archive"), "{error}");
        assert!(!root.path().join("etc").join(SOURCE).exists());
    }

    #[test]
    fn a_broken_archive_does_not_hold_debians_updates_back() {
        let root = tempfile::tempdir().unwrap();
        let (paths, debian) = host(root.path());
        run_with(&paths, &debian, "ab01", "install-tailscale", None, None).unwrap();
        fs::write(root.path().join("tailscale-archive-fails"), "").unwrap();
        // As a run killed between the two leaves it.
        put(&root.path().join("etc").join(SOURCE), source(Path::new("/k"), false).as_bytes()).unwrap();

        let before = apt(root.path()).len();
        run_with(&paths, &debian, "ab02", "update", None, None).unwrap();
        let calls = apt(root.path()).split_off(before);
        assert_eq!(calls[..3], [STRICTLY, "update", "--with-new-pkgs --yes upgrade"], "{calls:?}");
        let report = recorded(&paths, STATE_FILE).report.unwrap();
        assert_eq!(report.skipped_archives, ["pkgs.tailscale.com"]);
        assert!(read(root.path(), SOURCE).contains("Enabled: yes\n"), "asked again the next time");

        // Well again: nothing left out.
        fs::remove_file(root.path().join("tailscale-archive-fails")).unwrap();
        run_with(&paths, &debian, "ab03", "check", None, None).unwrap();
        assert!(recorded(&paths, STATE_FILE).report.unwrap().skipped_archives.is_empty());

        // Another archive's trouble is not laid at Tailscale's door.
        fs::write(root.path().join("mirror-lags"), "").unwrap();
        run_with(&paths, &debian, "ab05", "check", None, None).unwrap();
        assert!(recorded(&paths, STATE_FILE).report.unwrap().skipped_archives.is_empty());

        // Debian's own failing is a failure, and the archive stays on.
        fs::write(root.path().join("apt-fails"), "").unwrap();
        run_with(&paths, &debian, "ab04", "check", None, None).unwrap_err();
        assert!(read(root.path(), SOURCE).contains("Enabled: yes\n"));
    }

    #[test]
    fn removing_tailscale_signs_it_out_and_leaves_nothing() {
        let root = tempfile::tempdir().unwrap();
        let (paths, debian) = host(root.path());
        run_with(&paths, &debian, "ab01", "install-tailscale", None, None).unwrap();
        fs::create_dir_all(&debian.tailscale_state).unwrap();
        fs::write(debian.tailscale_state.join("tailscaled.state"), "the NAS's key").unwrap();
        run_with(&paths, &debian, "ab02", "remove-tailscale", None, None).unwrap();
        let calls = called(root.path());
        let at = |what: &str| {
            calls.iter().position(|call| call.contains(what)).unwrap_or_else(|| panic!("{what}: {calls:?}"))
        };
        assert!(at("tailscale logout") < at("purge --yes tailscale"));
        assert!(at("purge --yes tailscale") < at("systemctl daemon-reload"));
        for file in [SOURCE, PREFERENCES, KEY, DROP_IN] {
            assert!(!root.path().join("etc").join(file).exists(), "{file}");
        }
        assert!(!root.path().join("etc/systemd/system/tailscaled.service.d").exists());
        assert!(!debian.tailscale_state.exists());

        // Not reaching Tailscale does not keep it on the NAS.
        fs::write(root.path().join("logout-fails"), "").unwrap();
        run_with(&paths, &debian, "ab03", "remove-tailscale", None, None).unwrap();
    }
}
