use super::super::{NewHost, login, save};
use super::*;
use crate::services::openssh_tests::TestDevice;

fn draft(name: &str, address: &str, password: Option<&str>) -> NewHost {
    NewHost {
        endpoint: Endpoint::new("quick-connect", address, 22, "ops").unwrap(),
        name: name.into(),
        tags: vec!["lab".into()],
        password: password.map(|p| Zeroizing::new(p.into())),
        jumps: Vec::new(),
    }
}

fn store() -> (tempfile::TempDir, ClientStore) {
    let dir = tempfile::tempdir().unwrap();
    let db = ClientStore::create(&dir.path().join("client.redb"), &TestDevice::default()).unwrap();
    (dir, db)
}

fn edit_of(host: &SavedHost, address: &str, authentication: AuthChange) -> HostDraft {
    HostDraft {
        endpoint: Endpoint::new(&host.id, address, 2222, "admin").unwrap(),
        name: "edited".into(),
        tags: parse_tags("prod, 数据库,prod").unwrap(),
        authentication,
        jumps: None,
    }
}

fn ed25519_wire(seed: u8) -> Vec<u8> {
    let mut wire = Vec::new();
    wire.extend_from_slice(&11u32.to_be_bytes());
    wire.extend_from_slice(b"ssh-ed25519");
    wire.extend_from_slice(&32u32.to_be_bytes());
    wire.extend_from_slice(&[seed; 32]);
    wire
}

#[test]
fn tags_are_trimmed_deduplicated_and_bounded() {
    assert_eq!(
        parse_tags(" a ,b，a,, ").unwrap(),
        ["a".to_owned(), "b".to_owned()]
    );
    assert!(parse_tags(&"x".repeat(65)).is_err());
    let many = (0..=MAX_TAGS).map(|i| i.to_string()).collect::<Vec<_>>();
    assert!(parse_tags(&many.join(",")).is_err());
}

#[test]
fn edits_keep_identity_require_the_reviewed_revision_and_switch_credentials() {
    let (_dir, db) = store();
    let saved = save(&db, draft("before", "a.example", Some("old password"))).unwrap();
    let edited = update(&db, &saved, edit_of(&saved, "b.example", AuthChange::Keep)).unwrap();
    assert_eq!(edited.id, saved.id);
    assert_eq!(edited.name, "edited");
    assert_eq!(edited.tags, ["prod", "数据库"]);
    assert_eq!(
        edited.ssh.as_ref().unwrap().endpoint.label(),
        "admin@b.example:2222"
    );
    assert_eq!(
        update(&db, &saved, edit_of(&saved, "c.example", AuthChange::Keep)).err(),
        Some("The machine changed. Select it again before editing".into())
    );
    // The stored password follows the edit.
    let (_, resolved) = login(&db, edited.clone(), None).unwrap();
    assert!(matches!(
        resolved.login.credential,
        Credential::Password(p) if p.as_str() == "old password"
    ));

    let prompted = update(
        &db,
        &edited,
        edit_of(&edited, "b.example", AuthChange::PromptPassword),
    )
    .unwrap();
    assert_eq!(db.credential_count().unwrap(), 0);
    assert!(login(&db, prompted.clone(), None).is_err());

    let stored = update(
        &db,
        &prompted,
        edit_of(
            &prompted,
            "b.example",
            AuthChange::StorePassword(Zeroizing::new("new password".into())),
        ),
    )
    .unwrap();
    let (_, resolved) = login(&db, stored.clone(), None).unwrap();
    assert!(matches!(
        resolved.login.credential,
        Credential::Password(p) if p.as_str() == "new password"
    ));
    assert!(
        update(
            &db,
            &stored,
            edit_of(
                &stored,
                "b.example",
                AuthChange::ImportKey(Zeroizing::new("not a key".into()))
            )
        )
        .is_err()
    );
    assert_eq!(db.credential_count().unwrap(), 1);

    let mut wrong = edit_of(&stored, "b.example", AuthChange::Keep);
    wrong.endpoint = Endpoint::new("another-id", "b.example", 22, "admin").unwrap();
    assert!(update(&db, &stored, wrong).is_err());
}

#[test]
fn deletion_refuses_jump_targets_and_search_filters_by_terms_and_tags() {
    let (_dir, db) = store();
    let bastion = save(&db, draft("Bastion", "gw.example", None)).unwrap();
    let mut target = draft("Database primary", "db1.example", None);
    target.tags = vec!["DB".into(), "prod".into()];
    target.jumps.push(bastion.id.clone());
    let target = save(&db, target).unwrap();
    assert_eq!(target.jumps, std::slice::from_ref(&bastion.id));

    let found = search(&db, None, &HostFilter::parse("tag:db primary")).unwrap();
    assert_eq!(found.hosts.len(), 1);
    assert_eq!(found.hosts[0].id, target.id);
    assert!(
        search(&db, None, &HostFilter::parse("tag:db gw"))
            .unwrap()
            .hosts
            .is_empty()
    );
    assert_eq!(
        search(&db, None, &HostFilter::parse("EXAMPLE"))
            .unwrap()
            .hosts
            .len(),
        2
    );
    assert_eq!(
        db.host_tags().unwrap(),
        ["DB", "lab", "prod"].map(String::from)
    );

    assert_eq!(
        delete(&db, &bastion).err(),
        Some("Another machine uses this one as a jump host".into())
    );
    // Dropping the route releases the bastion.
    let mut route = edit_of(&target, "db1.example", AuthChange::Keep);
    route.jumps = Some(Vec::new());
    let target = update(&db, &target, route).unwrap();
    assert!(target.jumps.is_empty());
    assert!(db.host_jumps(&target.id).unwrap().is_empty());
    delete(&db, &bastion).unwrap();
    delete(&db, &target).unwrap();
    assert_eq!(db.host_count().unwrap(), 0);
}

#[test]
fn trust_replacement_forgets_only_reviewed_pins() {
    let (_dir, db) = store();
    let saved = save(&db, draft("pinned", "pin.example", None)).unwrap();
    let endpoint = crate::services::endpoint(&saved.ssh.as_ref().unwrap().endpoint.host);
    db.remember_host_key(endpoint, "ssh-ed25519", &ed25519_wire(1))
        .unwrap();
    let review = trust_review(&db, saved.clone()).unwrap();
    assert_eq!(review.fingerprints.len(), 1);
    assert_eq!(review.fingerprints[0].0, "ssh-ed25519");
    assert!(review.fingerprints[0].1.starts_with("SHA256:"));

    // A pin that appears after the review blocks the replacement.
    db.remember_host_key(endpoint, "ssh-rsa", b"opaque")
        .unwrap();
    assert!(replace_trust(&db, review).is_err());
    let review = trust_review(&db, saved.clone()).unwrap();
    assert!(
        review
            .fingerprints
            .iter()
            .any(|(_, fingerprint)| fingerprint == "unreadable stored key")
    );
    assert_eq!(replace_trust(&db, review).unwrap(), 2);
    assert!(trust_review(&db, saved).unwrap().fingerprints.is_empty());
}

#[test]
fn zellij_associations_belong_to_a_saved_machine() {
    let (_dir, db) = store();
    let saved = save(&db, draft("zellij", "z.example", None)).unwrap();
    remember_session(&db, &saved.id, "work", Some("/srv/app")).unwrap();
    remember_session(&db, &saved.id, "logs", None).unwrap();
    let names = sessions(&db, &saved.id)
        .unwrap()
        .into_iter()
        .map(|s| s.session)
        .collect::<Vec<_>>();
    assert_eq!(names.len(), 2);
    assert!(names.contains(&"work".to_owned()));
    forget_session(&db, &saved.id, "work").unwrap();
    assert_eq!(sessions(&db, &saved.id).unwrap().len(), 1);
    assert!(remember_session(&db, "host-missing", "x", None).is_err());
    delete(&db, &saved).unwrap();
    assert!(sessions(&db, &saved.id).unwrap().is_empty());
}
