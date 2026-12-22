//! Wrong passwords over SMB, and whom SMB refuses.

use std::sync::atomic::Ordering;

use zendiloos_kernel::Clock;

use super::*;

const CLIENT: &str = "192.0.2.50";

/// With the account anna, and what was given over SMB before read.
async fn started() -> TestIdentity {
    let t = TestIdentity::new();
    t.add_account("anna", PASSWORD, Role::User);
    t.smb.fail(CLIENT, "anna", t.clock.now(), 1000);
    follow(&t).await;
    assert_eq!(t.smb.take_calls(), ["refuse"], "told once at the start");
    t
}

async fn follow(t: &TestIdentity) {
    t.use_cases.follow_smb.execute().await.unwrap();
}

/// `count` wrong passwords for `account`, now.
async fn fail(t: &TestIdentity, address: &str, account: &str, count: u32) {
    t.smb.fail(address, account, t.clock.now(), count);
    follow(t).await;
}

fn blocked(t: &TestIdentity) -> Vec<(String, BlockReason)> {
    t.security.blocked().iter().map(|block| (block.range.to_string(), block.reason)).collect()
}

async fn web_sign_in(t: &TestIdentity, from: u8) -> Result<SignedIn, IdentityError> {
    password_login(&t.use_cases.login, login_input("anna", PASSWORD), &super::from(from)).await
}

#[tokio::test]
async fn guessing_over_smb_blocks_the_address_there_and_at_the_web_interface() {
    let t = started().await;
    assert!(blocked(&t).is_empty(), "what came before the first look does not count");

    fail(&t, CLIENT, "anna", 90).await;
    assert!(blocked(&t).is_empty(), "nine attempts of ten each");
    assert!(t.smb.take_calls().is_empty(), "nothing new to tell");
    fail(&t, CLIENT, "anna", 1).await;

    assert_eq!(blocked(&t), [(CLIENT.to_owned(), BlockReason::SmbSignIns)]);
    assert_eq!(t.smb.take_calls(), [format!("refuse {CLIENT}")]);
    assert!(matches!(web_sign_in(&t, 50).await, Err(IdentityError::AddressBlocked)));
    assert!(web_sign_in(&t, 51).await.is_ok(), "the account itself is not locked");
    let entry = t.audit.entries().into_iter().find(|e| e.action == "identity.address_block").unwrap();
    assert_eq!((entry.target.as_deref(), entry.reason), (Some(CLIENT), Some("automatic_smb")));
    assert_eq!(*t.block_observer.0.lock().unwrap(), [format!("{CLIENT} smb_sign_ins")]);

    // Lifted a day later, by itself.
    t.clock.advance(Duration::from_secs(86_400));
    follow(&t).await;
    assert_eq!(t.smb.take_calls(), ["refuse"]);
}

#[tokio::test]
async fn a_computer_with_an_old_password_is_not_blocked() {
    let t = started().await;
    // It tries three times at once, every fifteen seconds, for an hour.
    for _ in 0..240 {
        fail(&t, CLIENT, "anna", 3).await;
        t.clock.advance(Duration::from_secs(15));
    }
    assert!(blocked(&t).is_empty());
    assert!(web_sign_in(&t, 50).await.is_ok(), "nor is its owner kept out");
}

#[tokio::test]
async fn failures_at_the_web_interface_and_over_smb_add_up() {
    let t = started().await;
    for _ in 0..6 {
        let _ = password_login(&t.use_cases.login, login_input("nobody", PASSWORD), &from(50)).await;
    }
    fail(&t, CLIENT, "anna", 30).await;
    assert!(blocked(&t).is_empty());
    fail(&t, CLIENT, "anna", 1).await;
    assert_eq!(blocked(&t), [(CLIENT.to_owned(), BlockReason::SmbSignIns)]);

    // One blocked at the web interface is refused over SMB too.
    for _ in 0..10 {
        let _ = password_login(&t.use_cases.login, login_input("nobody", PASSWORD), &from(60)).await;
    }
    t.smb.take_calls();
    follow(&t).await;
    let calls = t.smb.take_calls();
    assert!(calls[0].contains("192.0.2.60") && !calls[0].contains("close"), "{calls:?}");
    let reasons = t.block_observer.0.lock().unwrap().clone();
    assert_eq!(reasons.last().unwrap(), "192.0.2.60 web_sign_ins");
}

#[tokio::test]
async fn unknown_users_allowed_addresses_and_old_failures_do_not_count() {
    let t = started().await;
    let admin = signed_in(&t, "admin", Role::Admin).await;
    fail(&t, CLIENT, "nobody-here", 1000).await;
    fail(&t, "127.0.0.1", "anna", 1000).await;
    let settings = SecuritySettings {
        allowed: vec![AddressRange::parse("198.51.100.0/24").unwrap()],
        ..SecuritySettings::default()
    };
    t.use_cases.set_security.execute(&admin, settings.clone(), &from(9)).await.unwrap();
    assert_eq!(t.smb.take_calls(), ["refuse except 198.51.100.0/24"]);
    fail(&t, "198.51.100.7", "anna", 1000).await;
    // Read late, after zendiloosd was away: longer ago than the limit looks.
    let long_ago = t.clock.now().saturating_sub(Duration::from_secs(301));
    t.smb.fail(CLIENT, "anna", long_ago, 1000);
    follow(&t).await;
    assert!(blocked(&t).is_empty());

    // No addresses are blocked at all.
    let off = SecuritySettings { auto_block: None, ..settings };
    t.use_cases.set_security.execute(&admin, off, &from(9)).await.unwrap();
    fail(&t, CLIENT, "anna", 1000).await;
    assert!(blocked(&t).is_empty());
}

#[tokio::test]
async fn who_goes_on_over_an_open_connection_loses_it() {
    let t = started().await;
    t.smb.fail(CLIENT, "anna", t.clock.now(), 100);
    // The rest of a flood, told in the same look.
    t.smb.fail(CLIENT, "anna", t.clock.now(), 100);
    follow(&t).await;
    assert_eq!(t.smb.take_calls(), [format!("refuse {CLIENT} close {CLIENT}")]);
    assert_eq!(blocked(&t).len(), 1);
    follow(&t).await;
    assert!(t.smb.take_calls().is_empty());
    fail(&t, CLIENT, "anna", 1).await;
    assert_eq!(t.smb.take_calls(), [format!("refuse {CLIENT} close {CLIENT}")]);
}

#[tokio::test]
async fn a_block_by_hand_holds_over_smb_at_once_until_it_is_lifted() {
    let t = started().await;
    let admin = signed_in(&t, "admin", Role::Admin).await;
    let network = "198.51.100.0/24";
    t.use_cases.block_address.execute(&admin, network, &from(9)).await.unwrap();
    assert_eq!(
        t.smb.take_calls(),
        [format!("refuse {network} close {network}")],
        "and its connections end, as the web interface refuses its every request"
    );
    follow(&t).await;
    assert!(t.smb.take_calls().is_empty(), "SMB knows already");
    t.use_cases.unblock_address.execute(&admin, network, &from(9)).await.unwrap();
    assert_eq!(t.smb.take_calls(), ["refuse"]);
    assert!(t.block_observer.0.lock().unwrap().is_empty(), "nobody is notified of what they did");
}

#[tokio::test]
async fn what_smb_could_not_be_told_it_is_told_later() {
    let t = started().await;
    let admin = signed_in(&t, "admin", Role::Admin).await;
    t.smb.down.store(true, Ordering::SeqCst);
    t.use_cases.block_address.execute(&admin, "198.51.100.7", &from(9)).await.unwrap();
    assert_eq!(blocked(&t).len(), 1, "it holds for the web interface");
    assert!(t.use_cases.follow_smb.execute().await.is_err());

    t.smb.down.store(false, Ordering::SeqCst);
    follow(&t).await;
    assert_eq!(t.smb.take_calls(), ["refuse 198.51.100.7"]);
}

#[tokio::test]
async fn a_restart_counts_nothing_twice_and_keeps_the_blocks() {
    let mut t = started().await;
    fail(&t, CLIENT, "anna", 100).await;
    fail(&t, "192.0.2.51", "anna", 90).await;
    t.smb.take_calls();
    // While zendiloosd is away.
    t.smb.fail("192.0.2.52", "anna", t.clock.now(), 100);
    t.restart();

    follow(&t).await;

    let addresses: Vec<String> = blocked(&t).into_iter().map(|(address, _)| address).collect();
    assert_eq!(addresses, [CLIENT, "192.0.2.52"], "what came meanwhile counts, what was read does not again");
    assert_eq!(t.smb.take_calls(), [format!("refuse 192.0.2.52 {CLIENT}")]);
}

#[tokio::test]
async fn an_ipv6_client_is_its_64_unless_it_is_on_the_nas_own_network() {
    let t = started().await;
    *t.networks.0.lock().unwrap() = vec![AddressRange::parse("2001:db8:1::/64").unwrap()];
    fail(&t, "2001:db8:1::7", "anna", 100).await;
    fail(&t, "2001:db8:2::7", "anna", 50).await;
    fail(&t, "2001:db8:2::8", "anna", 50).await;
    let addresses: Vec<String> = blocked(&t).into_iter().map(|(address, _)| address).collect();
    assert_eq!(addresses, ["2001:db8:1::7", "2001:db8:2::/64"]);
}

#[tokio::test]
async fn a_device_that_takes_one_address_after_another_is_blocked_with_its_network() {
    let t = started().await;
    *t.networks.0.lock().unwrap() = vec![AddressRange::parse("2001:db8:0:1::/64").unwrap()];
    // Five on the day before do not matter: a computer whose address changes daily.
    for last in 1..=5 {
        fail(&t, &format!("2001:db8:0:1::a{last}"), "anna", 100).await;
    }
    t.clock.advance(Duration::from_secs(86_400));
    for last in 1..=5 {
        fail(&t, &format!("2001:db8:0:1::{last}"), "anna", 100).await;
    }
    let ranges =
        |t: &TestIdentity| -> Vec<String> { blocked(t).into_iter().map(|(range, _)| range).collect() };
    assert!(ranges(&t).iter().all(|range| !range.contains('/')), "{:?}", ranges(&t));

    fail(&t, "2001:db8:0:1::6", "anna", 100).await;

    assert!(ranges(&t).contains(&"2001:db8:0:1::/64".to_owned()), "{:?}", ranges(&t));
    let count = ranges(&t).len();
    fail(&t, "2001:db8:0:1::7", "anna", 1000).await;
    assert_eq!(ranges(&t).len(), count, "no block more, whatever address comes next");
}

#[tokio::test]
async fn smb_is_told_again_each_minute() {
    let t = started().await;
    fail(&t, CLIENT, "anna", 100).await;
    t.smb.take_calls();

    t.clock.advance(Duration::from_secs(59));
    follow(&t).await;
    assert!(t.smb.take_calls().is_empty());

    // An administrator may have changed smb.conf, which only the agent reads.
    t.clock.advance(Duration::from_secs(1));
    follow(&t).await;
    assert_eq!(t.smb.take_calls(), [format!("refuse {CLIENT}")]);
}
