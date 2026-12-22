use std::os::unix::fs::PermissionsExt as _;

use super::*;

fn range(text: &str) -> SmbClientRange {
    let (address, prefix) =
        text.split_once('/').unwrap_or((text, if text.contains(':') { "128" } else { "32" }));
    SmbClientRange::new(address.parse().unwrap(), prefix.parse().unwrap()).unwrap()
}

fn ranges(texts: &[&str]) -> SmbClientRanges {
    SmbClientRanges::new(texts.iter().map(|text| range(text)).collect()).unwrap()
}

/// A line of Samba 4.22's log, as it wrote it for a wrong password.
fn line(at: &str, status: &str, from: &str, account: &str, kind: &str) -> String {
    let json = serde_json::json!({
        "timestamp": format!("{at}.748055+0000"),
        "type": "Authentication",
        "Authentication": {
            "version": { "major": 1, "minor": 3 }, "eventId": 4625, "logonId": "0", "logonType": 3,
            "status": status, "localAddress": "ipv4:172.31.77.10:445", "remoteAddress": from,
            "serviceDescription": "SMB2", "authDescription": null, "clientDomain": "WORKGROUP",
            "clientAccount": account, "workstation": "PC", "becameAccount": null, "becameDomain": null,
            "becameSid": null, "mappedAccount": account, "mappedDomain": "WORKGROUP",
            "netlogonComputer": null, "netlogonTrustAccount": null, "netlogonNegotiateFlags": "0x00000000",
            "netlogonSecureChannelType": 0, "netlogonTrustAccountSid": null, "passwordType": kind,
            "clientPolicyAccessCheck": null, "serverPolicyAccessCheck": null, "duration": 5063,
        }
    });
    format!("  {json}\n")
}

fn wrong(at: &str, from: &str, account: &str) -> String {
    line(at, "NT_STATUS_WRONG_PASSWORD", from, account, "NTLMv2")
}

const T: &str = "2026-12-22T12:41:11";

#[test]
fn only_a_wrong_password_of_a_known_account_counts() {
    let read = |text: String| wrong_password(text.trim_end().as_bytes());
    let anna = UserName::parse("anna").unwrap();
    let at = 1_797_943_271;
    assert_eq!(
        read(wrong(T, "ipv4:192.0.2.7:55310", "anna")),
        Some((at, "192.0.2.7".parse().unwrap(), anna.clone()))
    );
    assert_eq!(
        read(wrong(T, "ipv6:fd77:1::20:48604", "ANNA")),
        Some((at, "fd77:1::20".parse().unwrap(), anna.clone())),
        "capitals are the same account"
    );
    for (status, account, kind) in [
        // Windows trying its own user or the computer's name.
        ("NT_STATUS_NO_SUCH_USER", "desktop-7$", "NTLMv2"),
        ("NT_STATUS_NO_SUCH_USER", "guest", "NTLMv2"),
        ("NT_STATUS_NO_SUCH_USER", "nobody-here", "NTLMv2"),
        // No password at all.
        ("NT_STATUS_WRONG_PASSWORD", "anna", "No-Password"),
        // Disabled, with the right password; signed in.
        ("NT_STATUS_ACCOUNT_DISABLED", "anna", "NTLMv2"),
        ("NT_STATUS_OK", "anna", "NTLMv2"),
        // No name zendiloOS gives.
        ("NT_STATUS_WRONG_PASSWORD", "a\"b\nc", "NTLMv2"),
        ("NT_STATUS_WRONG_PASSWORD", "../../etc", "NTLMv2"),
    ] {
        let said = read(line(T, status, "ipv4:192.0.2.7:55310", account, kind));
        assert_eq!(said, None, "{status} {account:?} {kind}");
    }
    for from in ["unix:", "ipv4:192.0.2.7", "ipv4:name:445", "192.0.2.7:445"] {
        assert_eq!(read(wrong(T, from, "anna")), None, "{from}");
    }
    for junk in ["", "{", "null", "{\"timestamp\":\"x\"}", "[2026/12/22 12:41:11.7,  0] smbd: panic"] {
        assert_eq!(wrong_password(junk.as_bytes()), None, "{junk}");
    }
}

#[test]
fn the_time_is_local_with_its_distance_from_utc() {
    assert_eq!(unix_seconds("1970-01-01T00:00:00.000000+0000"), Some(0));
    assert_eq!(unix_seconds("2000-02-29T12:00:00.000000+0000"), Some(951_825_600));
    assert_eq!(unix_seconds("2026-12-22T13:41:11.748055+0100"), Some(1_797_943_271));
    assert_eq!(unix_seconds("2026-12-22T09:11:11.748055-0330"), Some(1_797_943_271));
    for odd in
        ["", "2026-12-22", "2026-12-22T12:41:11", "2026-13-22T12:41:11.0+0000", "2026-12-22T12:41:1é.0+0000"]
    {
        assert_eq!(unix_seconds(odd), None, "{odd}");
    }
}

struct Fixture {
    dir: tempfile::TempDir,
    sign_ins: SignIns,
}

impl Fixture {
    /// The programs record how they were called; systemctl fails while the
    /// file `no-reload` is there.
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let script = |name: &str, body: &str| {
            let path = dir.path().join(name);
            let log = dir.path().join("calls.log");
            fs::write(&path, format!("#!/bin/sh\necho {name} \"$@\" >> {}\n{body}\n", log.display()))
                .unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
            path
        };
        let tools = Tools {
            testparm: script("testparm", ""),
            systemctl: script("systemctl", &format!("[ ! -f {} ]", dir.path().join("no-reload").display())),
            smbcontrol: script("smbcontrol", "[ \"$4\" != 192.0.2.99 ]"),
            smbstatus: script(
                "smbstatus",
                "echo '{ \"sessions\": { \"1\": { \"channels\": { \"1\": { \"remote_address\": \
                 \"ipv4:198.51.100.7:50123\" }, \"2\": { \"remote_address\": \"ipv4:198.51.100.8:50124\" } } }, \
                 \"2\": { \"channels\": { \"1\": { \"remote_address\": \"ipv4:203.0.113.5:50125\" } } } } }'",
            ),
            ..Tools::default()
        };
        fs::create_dir(dir.path().join("samba")).unwrap();
        let paths = HostPaths {
            samba_config: dir.path().join("samba/zendiloos.conf"),
            samba_sign_ins: dir.path().join("auth.log"),
            ..HostPaths::default()
        };
        let sign_ins = SignIns::new(&tools, &paths).unwrap();
        Self { dir, sign_ins }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn written(&self) -> String {
        fs::read_to_string(self.path("samba/zendiloos-sign-ins.conf")).unwrap()
    }

    /// What ran since the last time.
    fn calls(&self) -> Vec<String> {
        let calls = fs::read_to_string(self.path("calls.log")).unwrap_or_default();
        let _ = fs::remove_file(self.path("calls.log"));
        calls.lines().map(|line| line.replace(&format!("{}/", self.dir.path().display()), "")).collect()
    }

    fn append(&self, file: &str, text: &str) {
        use std::io::Write as _;
        let mut log = File::options().append(true).create(true).open(self.path(file)).unwrap();
        log.write_all(text.as_bytes()).unwrap();
    }

    fn read(&self, after: Option<&SmbSignInPosition>) -> (Vec<(String, String, u32)>, SmbSignInPosition) {
        let Response::SmbSignInFailures { failures, position } = self.sign_ins.failures(after).unwrap()
        else {
            panic!("another answer")
        };
        let said = failures
            .into_iter()
            .map(|f| (f.address.to_string(), f.account.as_str().to_owned(), f.count))
            .collect();
        (said, position)
    }
}

fn one(address: &str, account: &str, count: u32) -> (String, String, u32) {
    (address.to_owned(), account.to_owned(), count)
}

#[tokio::test]
async fn blocked_addresses_are_refused_and_let_in_again() {
    let f = Fixture::new();
    let none = SmbClientRanges::default();
    let refused = ranges(&["192.0.2.7", "198.51.100.0/24", "2001:db8:1::/64"]);

    f.sign_ins.refuse(&refused, &ranges(&["198.51.100.8"]), &none).await.unwrap();
    let log = f.path("auth.log");
    assert_eq!(
        f.written(),
        format!(
            "{HEADER}log level = 0 auth_json_audit:2@{}\n\
             hosts deny = 192.0.2.7 198.51.100.0/24 2001:db8:1::/64 EXCEPT 127.0.0.0/8 ::1 198.51.100.8\n",
            log.display()
        )
    );
    assert_eq!(
        f.calls(),
        [
            "testparm --suppress-prompt samba/zendiloos-sign-ins.check",
            "systemctl try-reload-or-restart smbd.service"
        ]
    );
    f.sign_ins.refuse(&refused, &ranges(&["198.51.100.8"]), &none).await.unwrap();
    assert!(f.calls().is_empty(), "nothing changed, nothing done");

    f.sign_ins.refuse(&none, &none, &none).await.unwrap();
    assert!(!f.written().contains("hosts"), "{}", f.written());
    assert_eq!(f.calls().len(), 2);
    assert!(!f.path("samba/zendiloos-sign-ins.check").exists());
}

#[tokio::test]
async fn a_reload_that_failed_is_done_the_next_time() {
    let f = Fixture::new();
    let none = SmbClientRanges::default();
    let refused = ranges(&["192.0.2.7"]);
    fs::write(f.path("no-reload"), "").unwrap();
    assert!(f.sign_ins.refuse(&refused, &none, &none).await.is_err());
    f.calls();

    fs::remove_file(f.path("no-reload")).unwrap();
    f.sign_ins.refuse(&refused, &none, &none).await.unwrap();
    assert_eq!(f.calls().len(), 2);
    assert!(f.written().contains("hosts deny = 192.0.2.7 EXCEPT"));
}

#[tokio::test]
async fn open_connections_of_the_refused_end_but_not_those_of_the_allowed() {
    let f = Fixture::new();
    let end = |ip: &str| format!("smbcontrol {SMBCONTROL_INTERFACES} smbd kill-client-ip {ip}");
    // The first cannot be ended (its smbd is gone): the others are still.
    let close = ranges(&["192.0.2.99", "192.0.2.100", "127.0.0.1", "198.51.100.0/24"]);

    f.sign_ins.refuse(&close, &ranges(&["198.51.100.8"]), &close).await.unwrap();

    let calls = f.calls();
    assert_eq!(calls[2], format!("smbstatus {SMBCONTROL_INTERFACES} --processes --json"));
    assert_eq!(calls[3..], [end("192.0.2.99"), end("192.0.2.100"), end("198.51.100.7")]);
}

#[test]
fn an_administrators_own_rules_keep_their_meaning() {
    let log = Path::new("/l");
    let text = |smb_conf: &str, refused: &[&str], except: &[&str]| {
        let text = config(&Own::read(smb_conf), log, ranges(refused).as_slice(), ranges(except).as_slice());
        text.strip_prefix(HEADER).unwrap().to_owned()
    };
    let audit = "auth_json_audit:2@/l";
    let blocked = ["192.0.2.7", "10.0.0.0/8"];

    assert_eq!(
        text("[global]\n log level = 1 auth:3\n", &[], &[]),
        format!("log level = 1 auth:3 {audit}\n")
    );
    assert_eq!(
        text(
            "[global]\nDebug Level = auth_json_audit:3\n[docs]\nhosts allow = 10.1.1.1\n",
            &blocked[..1],
            &[]
        ),
        format!("log level = 0 {audit}\nhosts deny = 192.0.2.7 EXCEPT 127.0.0.0/8 ::1\n"),
        "a share's own rule is not a global one"
    );
    // Who is allowed at all, without the blocked; a deny would let in all others.
    assert_eq!(
        text("[global]\nhosts allow = 10. \\\n 192.0.2.\n", &blocked, &["10.9.9.9"]),
        format!("log level = 0 {audit}\nhosts allow = 10.   192.0.2. EXCEPT 192.0.2.7\n"),
        "one level of exceptions: the network with an allowed address stays"
    );
    for own in
        ["hosts deny = ALL", "allow hosts = 10. EXCEPT 10.1.", "deny hosts = 1.2.3.4\nhosts allow = 10."]
    {
        assert_eq!(
            text(&format!("[global]\n{own}\n"), &blocked, &[]),
            format!("log level = 0 {audit}\n"),
            "{own}"
        );
    }
    for unset in ["# hosts deny = ALL", "; hosts allow = 10.", "hosts allow ="] {
        assert!(
            text(&format!("[global]\n{unset}\n"), &blocked, &[]).contains("hosts deny = 192.0.2.7"),
            "{unset}"
        );
    }
}

#[test]
fn every_wrong_password_is_told_once() {
    let f = Fixture::new();
    f.append("auth.log", &wrong(T, "ipv4:192.0.2.1:1000", "anna"));
    let (said, start) = f.read(None);
    assert!(said.is_empty(), "it starts with what comes from now on: {said:?}");

    let mail = "2026-12-22T12:41:12";
    f.append("auth.log", &wrong(T, "ipv4:192.0.2.7:1000", "anna").repeat(3));
    f.append("auth.log", &wrong(mail, "ipv4:192.0.2.7:1000", "anna"));
    f.append("auth.log", &wrong(T, "ipv4:192.0.2.7:1001", "ben"));
    let half = wrong(mail, "ipv6:fd77:1::20:48604", "anna");
    f.append("auth.log", &half[..100]);
    let (said, position) = f.read(Some(&start));
    assert_eq!(said, [one("192.0.2.7", "anna", 3), one("192.0.2.7", "ben", 1), one("192.0.2.7", "anna", 1)]);

    // The same position again, as after a restart that kept it, tells the same.
    assert_eq!(f.read(Some(&start)).0.len(), 3);
    assert!(f.read(Some(&position)).0.is_empty());
    // The line that was half written comes once it is whole.
    f.append("auth.log", &half[100..]);
    let (said, position) = f.read(Some(&position));
    assert_eq!(said, [one("fd77:1::20", "anna", 1)]);

    // Samba begins a new file; one of its processes still writes to the old.
    fs::rename(f.path("auth.log"), f.path("auth.log.old")).unwrap();
    f.append("auth.log", &wrong(mail, "ipv4:192.0.2.8:1000", "anna"));
    f.append("auth.log.old", &wrong(mail, "ipv4:192.0.2.9:1000", "anna"));
    let (said, position) = f.read(Some(&position));
    assert_eq!(said, [one("192.0.2.8", "anna", 1), one("192.0.2.9", "anna", 1)]);
    f.append("auth.log.old", &wrong(mail, "ipv4:192.0.2.9:1000", "anna"));
    let (said, position) = f.read(Some(&position));
    assert_eq!(said, [one("192.0.2.9", "anna", 1)]);
    assert!(f.read(Some(&position)).0.is_empty());

    // Emptied by hand: from its start.
    fs::write(f.path("auth.log"), wrong(T, "ipv4:192.0.2.7:1", "ben")).unwrap();
    let shorter = SmbSignInPosition {
        files: position
            .files
            .iter()
            .map(|file| SmbSignInFile { offset: file.offset + 9_999, ..*file })
            .collect(),
    };
    assert!(f.read(Some(&shorter)).0.contains(&one("192.0.2.7", "ben", 1)));
}

#[test]
fn a_flood_is_read_piece_by_piece() {
    let f = Fixture::new();
    let (_, mut position) = f.read(None);
    let flood = 40;
    f.append("auth.log", &wrong(T, "ipv4:192.0.2.7:1000", "anna").repeat(flood));
    // A line without an end is passed over, not waited for.
    f.append("auth.log", &"x".repeat(3 * 4096));
    f.append("auth.log", &format!("\n{}", wrong(T, "ipv4:192.0.2.8:1000", "anna")));
    let mut counts: BTreeMap<String, u32> = BTreeMap::new();
    let mut rounds = 0;
    loop {
        let (said, next) = f.read(Some(&position));
        for (address, _, count) in said {
            *counts.entry(address).or_default() += count;
        }
        if next == position {
            break;
        }
        position = next;
        rounds += 1;
    }
    assert!(rounds > 5, "{rounds}: at most so much at a time");
    assert_eq!(counts["192.0.2.7"], 40);
    assert_eq!(counts["192.0.2.8"], 1);
}

#[test]
fn no_log_yet_and_none_that_is_no_file() {
    let f = Fixture::new();
    let (said, position) = f.read(None);
    assert!(said.is_empty() && position.files.is_empty());
    // Samba writes the first one: all of it is new.
    f.append("auth.log", &wrong(T, "ipv4:192.0.2.7:1000", "anna"));
    assert_eq!(f.read(Some(&position)).0, [one("192.0.2.7", "anna", 1)]);

    fs::remove_file(f.path("auth.log")).unwrap();
    fs::create_dir(f.path("auth.log")).unwrap();
    assert!(f.sign_ins.failures(None).is_err());
}
