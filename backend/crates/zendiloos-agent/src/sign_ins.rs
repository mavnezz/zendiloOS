//! Signing in over SMB: which clients Samba refuses, and the wrong
//! passwords it was given (docs/architecture.md, 4.5).
//!
//! Both are in a file of their own, included by the one with the shares:
//! blocking an address must not wait for the shares, nor touch NFS.
//!
//! Samba writes every failed sign-in as a line of JSON, for programs to
//! read (its class `auth_json_audit`; there is no password in it, nor
//! anything made from one), into a file only root and the group `adm` may
//! read. zendiloosd asks for what is new in it and says how far it got, so
//! nothing here has to be remembered and nothing is told twice.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{Read as _, Seek as _, SeekFrom};
use std::net::IpAddr;
use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde::Deserialize;
use zendiloos_agent_proto::{
    Response, SmbClientRange, SmbClientRanges, SmbSignInFile, SmbSignInPosition, SmbWrongPasswords, UserName,
};
use zendiloos_exec::{Limits, Program};

use crate::config::Tools;
use crate::operations::OperationError;
use crate::pools::{HostPaths, run};
use crate::sharing::SMBCONTROL_INTERFACES;

/// The file this module writes; `zendiloos.conf` includes it. Missing until
/// the first request, which Samba takes as empty.
pub(crate) const SIGN_INS_CONFIG: &str = "/etc/samba/zendiloos-sign-ins.conf";
const HEADER: &str = "# Written by zendiloOS. Changes here are overwritten; use the web interface.\n";
/// Samba's class for failed sign-ins as JSON. Level 2 is failures alone,
/// from 3 on it writes those that succeed too.
const AUDIT_CLASS: &str = "auth_json_audit";
/// Most read of each file at a time; the rest comes with the next request.
/// Samba starts a new file after about 1 MB (`max log size`), so this holds
/// everything unless someone changed that.
const READ_AT_ONCE: u64 = if cfg!(test) { 4 * 1024 } else { 4 * 1024 * 1024 };
/// The NAS itself is never refused: zendiloOS and its administrators check
/// the shares from there.
const LOOPBACK: &str = "127.0.0.0/8 ::1";

#[derive(Debug)]
pub(crate) struct SignIns {
    config: PathBuf,
    /// The administrator's own configuration, which includes the others.
    main: PathBuf,
    log: PathBuf,
    testparm: Program,
    systemctl: Program,
    smbcontrol: Program,
    smbstatus: Program,
    /// One writing of the configuration at a time.
    writing: tokio::sync::Mutex<()>,
}

impl SignIns {
    pub(crate) fn new(tools: &Tools, paths: &HostPaths) -> Result<Self, zendiloos_exec::ExecError> {
        Ok(Self {
            config: paths.samba_config.with_file_name("zendiloos-sign-ins.conf"),
            main: paths.samba_config.with_file_name("smb.conf"),
            log: paths.samba_sign_ins.clone(),
            testparm: Program::new(&tools.testparm)?,
            systemctl: Program::new(&tools.systemctl)?,
            smbcontrol: Program::new(&tools.smbcontrol)?,
            smbstatus: Program::new(&tools.smbstatus)?,
            writing: tokio::sync::Mutex::new(()),
        })
    }

    /// Has Samba refuse connections from `refused`, whoever signs in, and
    /// from nobody else; those of `except` stay welcome though they are
    /// among them. Then the connections open from `close` end: Samba asks
    /// who a client is only when it connects.
    pub(crate) async fn refuse(
        &self,
        refused: &SmbClientRanges,
        except: &SmbClientRanges,
        close: &SmbClientRanges,
    ) -> Result<Response, OperationError> {
        let _writing = crate::waiting::lock(&self.writing).await?;
        // Without a configuration of its own Samba runs with its defaults.
        let own = Own::read(&fs::read_to_string(&self.main).unwrap_or_default());
        let text = config(&own, &self.log, refused.as_slice(), except.as_slice());
        let before = fs::read(&self.config).ok();
        if before.as_deref() != Some(text.as_bytes()) {
            if !refused.as_slice().is_empty() && own.unsuited() {
                tracing::warn!(
                    "/etc/samba/smb.conf has its own hosts allow or hosts deny, which zendiloOS leaves as \
                     they are: blocked addresses are not refused over SMB"
                );
            }
            let candidate = self.config.with_extension("check");
            crate::durable::replace(&candidate, text.as_bytes())?;
            let checked = run(&self.testparm, &["--suppress-prompt", &candidate.to_string_lossy()]).await;
            let _ = fs::remove_file(&candidate);
            checked?;
            crate::durable::replace(&self.config, text.as_bytes())?;
            // smbd's main process takes every connection, and reads this
            // again when it reloads; nothing happens where it does not run.
            let reloaded = run(&self.systemctl, &["try-reload-or-restart", "smbd.service"]).await;
            if let Err(error) = reloaded {
                // As it was: the same request then does it again, rather
                // than finding nothing to change.
                let _ = match &before {
                    Some(before) => crate::durable::replace(&self.config, before).ok(),
                    None => fs::remove_file(&self.config).ok(),
                };
                return Err(error);
            }
        }
        self.close(close, except).await;
        Ok(Response::Done)
    }

    /// Ends the connections open from `ranges`, signed in or not for single
    /// addresses, signed in for networks (Samba lists no others). They only
    /// end sooner by it, so what fails is noted.
    async fn close(&self, ranges: &SmbClientRanges, except: &SmbClientRanges) {
        let mut clients: Vec<IpAddr> =
            ranges.as_slice().iter().filter(|range| range.is_single()).map(|range| range.address()).collect();
        if ranges.as_slice().iter().any(|range| !range.is_single()) {
            match self.connected().await {
                Ok(connected) => clients.extend(connected.into_iter().filter(|ip| ranges.contain(*ip))),
                Err(error) => tracing::info!(%error, "the open SMB connections are unknown"),
            }
        }
        clients.retain(|ip| !except.contain(*ip) && !ip.is_loopback());
        clients.sort_unstable();
        clients.dedup();
        for ip in clients {
            let client = ip.to_string();
            let end = [SMBCONTROL_INTERFACES, "smbd", "kill-client-ip", &client];
            if let Err(error) = run(&self.smbcontrol, &end).await {
                tracing::info!(%error, client = %ip, "its SMB connections were not ended");
            }
        }
    }

    /// Where the signed-in clients are.
    async fn connected(&self) -> Result<Vec<IpAddr>, OperationError> {
        #[derive(Deserialize)]
        struct Status {
            #[serde(default)]
            sessions: BTreeMap<String, Session>,
        }
        #[derive(Deserialize)]
        struct Session {
            #[serde(default)]
            channels: BTreeMap<String, Channel>,
        }
        #[derive(Deserialize)]
        struct Channel {
            remote_address: String,
        }
        let limits = Limits { max_stdout: 16 * 1024 * 1024, ..Limits::default() };
        let output =
            zendiloos_exec::run(&self.smbstatus, [SMBCONTROL_INTERFACES, "--processes", "--json"], limits)
                .await?
                .success(&self.smbstatus)?;
        let status: Status = serde_json::from_slice(&output.stdout)
            .map_err(|e| OperationError::Failed(format!("smbstatus said something unexpected: {e}")))?;
        Ok(status
            .sessions
            .values()
            .flat_map(|session| session.channels.values())
            .filter_map(|channel| client(&channel.remote_address))
            .collect())
    }

    /// The wrong passwords given since `after`, for accounts Samba knows,
    /// and how far that is. Without `after` there are none yet: it starts
    /// with what comes from now on.
    pub(crate) fn failures(&self, after: Option<&SmbSignInPosition>) -> Result<Response, OperationError> {
        let mut found = BTreeMap::new();
        let mut files = Vec::with_capacity(2);
        // The one before first. Samba's processes write on in it until each
        // of them has noticed that a new one was begun.
        let mut before = self.log.clone().into_os_string();
        before.push(".old");
        for path in [Path::new(&before), &self.log] {
            let Some((mut file, seen)) = open(path)? else { continue };
            let end = seen.offset;
            let start = match after {
                None => end,
                Some(after) => after
                    .files
                    .iter()
                    .find(|known| (known.inode, known.made) == (seen.inode, seen.made))
                    .map(|known| known.offset)
                    // Shorter than it was: emptied, and begun again.
                    .filter(|offset| *offset <= end)
                    .unwrap_or(0),
            };
            let offset = if start == end {
                end
            } else {
                read_new(&mut file, start, &mut found)
                    .map_err(|e| OperationError::Read(path.to_owned(), e))?
            };
            files.push(SmbSignInFile { offset, ..seen });
        }
        let failures = found
            .into_iter()
            .map(|((at, address, account), count)| SmbWrongPasswords { address, account, at, count })
            .collect();
        Ok(Response::SmbSignInFailures { failures, position: SmbSignInPosition { files } })
    }
}

/// Wrong passwords by second, client and account.
type Found = BTreeMap<(i64, IpAddr, UserName), u32>;

/// Opens a file of the log, and says which it is and how long; `None` if
/// there is none.
fn open(path: &Path) -> Result<Option<(File, SmbSignInFile)>, OperationError> {
    let flags = rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK;
    let file = match File::options()
        .read(true)
        .custom_flags(i32::try_from(flags.bits()).unwrap_or_default())
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(OperationError::Read(path.to_owned(), error)),
    };
    let meta = file.metadata().map_err(|e| OperationError::Read(path.to_owned(), e))?;
    if !meta.is_file() {
        return Err(OperationError::Refused(format!("{} is not a file", path.display())));
    }
    let made = meta
        .created()
        .ok()
        .and_then(|made| made.duration_since(UNIX_EPOCH).ok())
        .and_then(|made| u64::try_from(made.as_nanos()).ok())
        .unwrap_or(0);
    Ok(Some((file, SmbSignInFile { inode: meta.ino(), made, offset: meta.len() })))
}

/// Adds the wrong passwords from `start` on, and returns where the next
/// reading goes on: after the last whole line, as one may just be written.
fn read_new(file: &mut File, start: u64, found: &mut Found) -> std::io::Result<u64> {
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::new();
    file.take(READ_AT_ONCE).read_to_end(&mut bytes)?;
    let whole = match bytes.iter().rposition(|byte| *byte == b'\n') {
        Some(last) => last + 1,
        // No line is that long; it is passed over, or nothing after it
        // would ever be read.
        None if bytes.len() as u64 == READ_AT_ONCE => bytes.len(),
        None => 0,
    };
    for line in bytes[..whole].split(|byte| *byte == b'\n') {
        if let Some(failure) = wrong_password(line) {
            let count = found.entry(failure).or_insert(0);
            *count = count.saturating_add(1);
        }
    }
    Ok(start + whole as u64)
}

/// What a line of the log says, if it is a wrong password for an account
/// Samba knows. Everything in it a client may have chosen (the account's
/// name) is checked; other lines, and whatever is no such line, are passed
/// over. Not counted:
///
/// - names Samba does not know (`NT_STATUS_NO_SUCH_USER`): Windows tries
///   the name of its own user, or of the computer, before it asks;
/// - guests and sign-ins without a password, which clients try by
///   themselves too (`No-Password`);
/// - the right password of a disabled account.
fn wrong_password(line: &[u8]) -> Option<(i64, IpAddr, UserName)> {
    #[derive(Deserialize)]
    struct Line {
        timestamp: String,
        #[serde(rename = "Authentication")]
        authentication: Authentication,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Authentication {
        status: String,
        remote_address: String,
        /// As Samba looked it up; a client may write it in capitals.
        mapped_account: String,
        password_type: String,
    }
    let line: Line = serde_json::from_slice(line).ok()?;
    let sign_in = line.authentication;
    if sign_in.status != "NT_STATUS_WRONG_PASSWORD" || sign_in.password_type == "No-Password" {
        return None;
    }
    let account = UserName::parse(&sign_in.mapped_account.to_lowercase()).ok()?;
    Some((unix_seconds(&line.timestamp)?, client(&sign_in.remote_address)?, account))
}

/// The address in Samba's `ipv4:192.0.2.7:50123` or `ipv6:2001:db8::7:50123`.
fn client(text: &str) -> Option<IpAddr> {
    let address = text.strip_prefix("ipv4:").or_else(|| text.strip_prefix("ipv6:"))?;
    let (address, port) = address.rsplit_once(':')?;
    port.parse::<u16>().ok()?;
    address.parse::<IpAddr>().ok().map(|ip| ip.to_canonical())
}

/// Unix seconds of `2026-12-22T12:41:11.748055+0000`, as Samba writes the
/// time: local, with its distance from UTC.
fn unix_seconds(text: &str) -> Option<i64> {
    let bytes = text.as_bytes();
    let number = |from: usize, to: usize| {
        let digits = bytes.get(from..to)?;
        digits
            .iter()
            .try_fold(0i64, |sum, digit| digit.is_ascii_digit().then(|| sum * 10 + i64::from(digit - b'0')))
    };
    let separators = [(4, b'-'), (7, b'-'), (10, b'T'), (13, b':'), (16, b':')];
    if separators.iter().any(|(at, separator)| bytes.get(*at) != Some(separator)) {
        return None;
    }
    let (year, month, day) = (number(0, 4)?, number(5, 7)?, number(8, 10)?);
    let (hour, minute, second) = (number(11, 13)?, number(14, 16)?, number(17, 19)?);
    let zone = bytes.len().checked_sub(5).filter(|zone| *zone >= 19)?;
    let east = match bytes[zone] {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let offset = east * (number(zone + 1, zone + 3)? * 3600 + number(zone + 3, zone + 5)? * 60);
    if !(1970..=9999).contains(&year) || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    // Days since 1970-01-01, in years that start in March so that the leap
    // day is a year's last.
    let (year, month) = if month > 2 { (year, month - 3) } else { (year - 1, month + 9) };
    let days = year * 365 + year / 4 - year / 100 + year / 400 + (month * 153 + 2) / 5 + day - 1 - 719_468;
    Some(days * 86_400 + hour * 3600 + minute * 60 + second - offset)
}

/// What an administrator set in `/etc/samba/smb.conf` that this file's
/// settings would replace.
#[derive(Debug, Default, PartialEq, Eq)]
struct Own {
    allow: Option<String>,
    deny: Option<String>,
    log_level: Option<String>,
}

impl Own {
    fn read(text: &str) -> Self {
        let mut own = Self::default();
        let mut global = true;
        // A line ending with a backslash goes on in the next.
        for line in text.replace("\\\r\n", " ").replace("\\\n", " ").lines().map(str::trim) {
            if let Some(section) = line.strip_prefix('[') {
                global = section.trim_end_matches(']').trim().eq_ignore_ascii_case("global");
                continue;
            }
            let Some((name, value)) = line.split_once('=') else { continue };
            if !global || line.starts_with(['#', ';']) {
                continue;
            }
            // Samba takes a setting's name in any case and spacing.
            let name: String = name.chars().filter(|c| !c.is_whitespace()).collect();
            let place = match name.to_ascii_lowercase().as_str() {
                "hostsallow" | "allowhosts" => &mut own.allow,
                "hostsdeny" | "denyhosts" => &mut own.deny,
                "loglevel" | "debuglevel" => &mut own.log_level,
                _ => continue,
            };
            let value = value.trim();
            *place = (!value.is_empty()).then(|| value.to_owned());
        }
        own
    }

    fn has_exceptions(&self) -> bool {
        self.allow.as_deref().is_some_and(|allow| {
            allow.split([' ', '\t', ',', ';']).any(|word| word.eq_ignore_ascii_case("except"))
        })
    }

    /// Whether what is refused cannot be added to the administrator's own
    /// rules: a list takes one `EXCEPT`, and one `hosts deny` of ours would
    /// replace theirs and let in whom they keep out.
    fn unsuited(&self) -> bool {
        self.deny.is_some() || self.has_exceptions()
    }
}

/// The settings: Samba's log of failed sign-ins, at `log`, and who is
/// refused. `hosts deny` among the global settings holds for every share,
/// the personal folders' too, before anybody signs in.
///
/// With an own `hosts allow` in smb.conf, a `hosts deny` would turn its
/// meaning around: whoever is in neither list gets in. There the refused
/// are taken out of whom it allows.
fn config(own: &Own, log: &Path, refused: &[SmbClientRange], except: &[SmbClientRange]) -> String {
    // An own level stays; without one, only errors are logged, as before.
    let level = own.log_level.as_deref().unwrap_or("0");
    let level: Vec<&str> = level.split_whitespace().filter(|class| !class.starts_with(AUDIT_CLASS)).collect();
    let level = if level.is_empty() { "0".to_owned() } else { level.join(" ") };
    let mut text = format!("{HEADER}log level = {level} {AUDIT_CLASS}:2@{}\n", log.display());
    let list = |ranges: &mut dyn Iterator<Item = &SmbClientRange>| {
        ranges.map(ToString::to_string).collect::<Vec<_>>().join(" ")
    };
    if refused.is_empty() || own.unsuited() {
        return text;
    }
    if let Some(allow) = &own.allow {
        // One level of exceptions is all a list has, so a network with
        // allowed addresses in it stays allowed as a whole.
        let loopback = |range: &SmbClientRange| {
            range.contains(IpAddr::from([127, 0, 0, 1]))
                || range.contains(std::net::Ipv6Addr::LOCALHOST.into())
        };
        let (left, taken): (Vec<&SmbClientRange>, Vec<_>) = refused
            .iter()
            .partition(|range| loopback(range) || except.iter().any(|allowed| allowed.overlaps(**range)));
        if !left.is_empty() {
            tracing::warn!(
                ranges = list(&mut left.into_iter()),
                "not refused over SMB: allowed addresses are among them, and smb.conf has its own hosts allow"
            );
        }
        if !taken.is_empty() {
            text.push_str(&format!("hosts allow = {allow} EXCEPT {}\n", list(&mut taken.into_iter())));
        }
        return text;
    }
    text.push_str(&format!("hosts deny = {} EXCEPT {LOOPBACK}", list(&mut refused.iter())));
    if !except.is_empty() {
        text.push(' ');
        text.push_str(&list(&mut except.iter()));
    }
    text.push('\n');
    text
}

#[cfg(test)]
mod tests;
