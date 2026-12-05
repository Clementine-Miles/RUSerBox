use std::collections::BTreeSet;

use ruserbox_storage::HostJump;

use super::*;
use crate::services::openssh_tests::TestDevice;

fn draft(name: &str, password: Option<&str>) -> NewHost {
    NewHost {
        endpoint: Endpoint::new("quick-connect", "Example.ORG", 2222, "  admin ").unwrap(),
        name: name.into(),
        tags: Vec::new(),
        password: password.map(|p| Zeroizing::new(p.into())),
        jumps: Vec::new(),
    }
}

#[test]
fn saved_profiles_keep_stable_ids_and_only_retain_opted_in_passwords() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("client.redb");
    let device = TestDevice::default();
    let secret = "stored fixture credential that must not appear in the database";
    let (a, b) = {
        let db = ClientStore::create(&file, &device).unwrap();
        let a = save(&db, draft(" Home lab  ", Some(secret))).unwrap();
        let b = save(&db, draft("", None)).unwrap();
        assert_ne!(a.id, b.id);
        assert_eq!(db.credential_count().unwrap(), 1);
        (a, b)
    };
    assert!(
        !std::fs::read(&file)
            .unwrap()
            .windows(secret.len())
            .any(|window| window == secret.as_bytes())
    );
    let db = ClientStore::open(&file, &device).unwrap();
    let records = page(&db, None).unwrap();
    assert!(records.after.is_none());
    assert!(records.next.is_none());
    let saved = records.hosts.iter().find(|row| row.id == a.id).unwrap();
    assert_eq!(saved.name, "Home lab");
    assert_eq!(
        saved.ssh.as_ref().unwrap().endpoint.label(),
        "admin@example.org:2222"
    );
    let (name, login) = login(&db, saved.clone(), None).unwrap();
    assert_eq!(name, "Home lab");
    assert_eq!(login.login.host.profile_id(), a.id);
    assert_eq!(login.login.user, "admin");
    assert!(login.route.jumps.is_empty());
    assert!(
        matches!(login.login.credential, Credential::Password(value) if value.as_str() == secret)
    );
    let (_, alternate) =
        super::login(&db, saved.clone(), Some(Zeroizing::new("other".into()))).unwrap();
    assert!(
        matches!(alternate.login.credential, Credential::Password(value) if value.as_str() == "other")
    );

    let saved = records
        .hosts
        .into_iter()
        .find(|row| row.id == b.id)
        .unwrap();
    assert_eq!(saved.name, "example.org");
    assert!(matches!(
        saved.ssh.as_ref().unwrap().authentication,
        SavedAuth::Password { remembered: false }
    ));
    assert!(super::login(&db, saved.clone(), None).is_err());
    let (_, one_time) = super::login(&db, saved, Some(Zeroizing::new("one time".into()))).unwrap();
    assert_eq!(one_time.login.host.profile_id(), b.id);
    assert!(
        matches!(one_time.login.credential, Credential::Password(value) if value.as_str() == "one time")
    );
    assert_eq!(db.credential_count().unwrap(), 1);
}

#[test]
fn machine_pages_have_a_stable_exclusive_cursor() {
    let dir = tempfile::tempdir().unwrap();
    let db = ClientStore::create(&dir.path().join("client.redb"), &TestDevice::default()).unwrap();
    let ids = (0..PAGE_SIZE * 2)
        .map(|index| save(&db, draft(&index.to_string(), None)).unwrap().id)
        .collect::<BTreeSet<_>>();
    let first = page(&db, None).unwrap();
    let second = page(&db, first.next.clone()).unwrap();
    assert_eq!(first.hosts.len(), PAGE_SIZE);
    assert_eq!(second.hosts.len(), PAGE_SIZE);
    assert_eq!(second.after, first.next);
    assert!(second.next.is_none());
    assert_eq!(
        first
            .hosts
            .into_iter()
            .chain(second.hosts)
            .map(|host| host.id)
            .collect::<Vec<_>>(),
        ids.into_iter().collect::<Vec<_>>()
    );
}

#[test]
fn stale_identity_and_missing_jump_credential_block_saved_login_resolution() {
    let dir = tempfile::tempdir().unwrap();
    let db = ClientStore::create(&dir.path().join("client.redb"), &TestDevice::default()).unwrap();
    let saved = save(&db, draft("proxy target", Some("fixture password"))).unwrap();
    let jump = save(&db, draft("gateway", None)).unwrap();
    let mut profile = db.host_profile(&saved.id).unwrap().unwrap();
    profile.ssh.port = Some(2223);
    db.put_host_profile(&profile).unwrap();
    assert_eq!(
        login(&db, saved, None).err().unwrap(),
        "The machine changed. Select it again before connecting"
    );
    db.import_host_jumps(
        &profile.id,
        &[HostJump {
            ordinal: 1,
            target_id: jump.id,
        }],
    )
    .unwrap();
    assert!(
        login(&db, SavedHost::from_profile(profile), None)
            .err()
            .unwrap()
            .starts_with("Jump host gateway:")
    );
}

#[test]
fn saved_route_resolves_in_order_and_cannot_skip_a_required_hop() {
    let dir = tempfile::tempdir().unwrap();
    let db = ClientStore::create(&dir.path().join("client.redb"), &TestDevice::default()).unwrap();
    let first = save(&db, draft("first gateway", Some("first password"))).unwrap();
    let mut second = draft("second gateway", Some("second password"));
    second.endpoint = Endpoint::new("quick-connect", "middle.example.org", 22, "jump").unwrap();
    second.jumps.push(first.id.clone());
    let second = save(&db, second).unwrap();

    let mut target = draft("target", Some("target password"));
    target.endpoint = Endpoint::new("quick-connect", "target.example.org", 22, "operator").unwrap();
    target.jumps.extend([first.id.clone(), second.id.clone()]);
    let target = save(&db, target).unwrap();
    let (_, resolved) = login(&db, target.clone(), None).unwrap();
    assert_eq!(resolved.login.host.profile_id(), target.id);
    assert_eq!(
        resolved
            .route
            .jumps
            .iter()
            .map(|login| login.host.profile_id())
            .collect::<Vec<_>>(),
        [first.id.as_str(), second.id.as_str()]
    );

    db.import_host_jumps(
        &target.id,
        &[HostJump {
            ordinal: 0,
            target_id: second.id,
        }],
    )
    .unwrap();
    assert!(
        login(&db, target, None)
            .err()
            .unwrap()
            .contains("required route")
    );
}

#[test]
fn forgetting_saved_password_keeps_endpoint_pins_and_requires_entry() {
    let dir = tempfile::tempdir().unwrap();
    let db = ClientStore::create(&dir.path().join("client.redb"), &TestDevice::default()).unwrap();
    let saved = save(&db, draft("known machine", Some("fixture password"))).unwrap();
    let endpoint = crate::services::endpoint(&saved.ssh.as_ref().unwrap().endpoint.host);
    db.remember_host_key(endpoint, "ssh-ed25519", b"test public key")
        .unwrap();
    let updated = forget_password(&db, saved.clone()).unwrap();
    assert_eq!(updated.id, saved.id);
    assert!(
        matches!(db.host_key(endpoint, "ssh-ed25519").unwrap(), Some(key) if key == b"test public key")
    );
    assert_eq!(db.credential_count().unwrap(), 0);
    assert!(login(&db, saved.clone(), None).is_err());
    assert!(forget_password(&db, saved).is_err());
    assert!(login(&db, updated.clone(), None).is_err());
    let (_, login) = login(&db, updated, Some(Zeroizing::new("typed".into()))).unwrap();
    assert!(
        matches!(login.login.credential, Credential::Password(password) if password.as_str() == "typed")
    );
}
