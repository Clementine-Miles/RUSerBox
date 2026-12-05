use zeroize::Zeroizing;

use super::*;
use crate::{
    KnownHostEndpoint, PinnedHostKey, ZellijSession,
    profiles::{MonitorSettings, PortForward, SshSettings},
    tests::HostProvider,
};

fn profile(id: &str, address: &str) -> HostProfile {
    HostProfile {
        id: id.into(),
        name: format!("machine {id}"),
        system_type: None,
        auto_connect: false,
        is_local: false,
        preferred_transport: Some("ssh".into()),
        ssh: SshSettings {
            address: Some(address.into()),
            port: Some(22),
            user: Some("ops".into()),
            enabled: true,
            ..Default::default()
        },
        monitor: MonitorSettings::default(),
        tags: Vec::new(),
        updated_at: 1,
        rev: 1,
    }
}

fn password(id: &str) -> Credential {
    Credential {
        id: id.into(),
        kind: CredentialKind::SshPassword,
        secret: Zeroizing::new(format!("secret for {id}")),
        updated_at: 1,
        rev: 1,
    }
}

fn key(id: &str) -> PrivateKey {
    PrivateKey {
        id: id.into(),
        name: format!("key {id}"),
        key: Zeroizing::new("fixture key text".into()),
        comment: None,
        updated_at: 1,
        rev: 1,
    }
}

fn store(seed: u8) -> (tempfile::TempDir, std::path::PathBuf, ClientStore) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("client.redb");
    let store = ClientStore::create(&path, &HostProvider([seed; 32])).unwrap();
    (dir, path, store)
}

fn endpoint<'a>(id: &'a str, address: &'a str) -> KnownHostEndpoint<'a> {
    KnownHostEndpoint {
        profile_id: id,
        address,
        port: 22,
    }
}

#[test]
fn edits_check_revision_switch_credentials_and_reclaim_the_old_one() {
    let (_dir, path, store) = store(31);
    let mut host = profile("a", "one.test");
    host.ssh.password_id = Some("pw-1".into());
    store
        .create_host_profile(&host, Some(&password("pw-1")))
        .unwrap();

    host.name = "renamed".into();
    host.tags = vec!["prod".into(), "数据库".into()];
    host.ssh.password_id = None;
    host.ssh.private_key_id = Some("key-1".into());
    assert!(matches!(
        store.update_host_profile(edit(&host, 0, Some(&key("key-1")))),
        Err(Error::HostRevisionChanged)
    ));
    let stored = store
        .update_host_profile(edit(&host, 1, Some(&key("key-1"))))
        .unwrap();
    assert_eq!((stored.rev, stored.updated_at), (2, 50));
    assert!(store.credential("pw-1").unwrap().is_none());
    assert!(store.private_key("key-1").unwrap().is_some());

    // Replacing the key reclaims the old key and its name index.
    host.ssh.private_key_id = Some("key-2".into());
    store
        .update_host_profile(edit(&host, 2, Some(&key("key-2"))))
        .unwrap();
    assert!(store.private_key("key-1").unwrap().is_none());
    assert!(store.private_key_by_name("key key-1").unwrap().is_none());
    drop(store);

    let store = ClientStore::open(&path, &HostProvider([31; 32])).unwrap();
    let reopened = store.host_profile("a").unwrap().unwrap();
    assert_eq!(reopened.rev, 3);
    assert_eq!(reopened.name, "renamed");
    assert_eq!(reopened.tags, ["prod", "数据库"]);
    assert_eq!(store.host_tags().unwrap(), ["prod", "数据库"]);
}

fn edit<'a>(host: &'a HostProfile, revision: i64, key: Option<&'a PrivateKey>) -> HostEdit<'a> {
    HostEdit {
        host,
        expected_revision: revision,
        updated_at: 50,
        new_password: None,
        new_private_key: key,
        jumps: None,
    }
}

#[test]
fn shared_password_survives_until_its_last_reference_is_edited_away() {
    let (_dir, _path, store) = store(32);
    let mut a = profile("a", "a.test");
    a.ssh.password_id = Some("shared".into());
    store
        .create_host_profile(&a, Some(&password("shared")))
        .unwrap();
    let mut b = profile("b", "b.test");
    b.ssh.password_id = Some("shared".into());
    store.create_host_profile(&b, None).unwrap();

    a.ssh.password_id = None;
    store
        .update_host_profile(HostEdit {
            host: &a,
            expected_revision: 1,
            updated_at: 2,
            new_password: None,
            new_private_key: None,
            jumps: None,
        })
        .unwrap();
    assert!(store.credential("shared").unwrap().is_some());

    b.ssh.password_id = Some("fresh".into());
    store
        .update_host_profile(HostEdit {
            host: &b,
            expected_revision: 1,
            updated_at: 3,
            new_password: Some(&password("fresh")),
            new_private_key: None,
            jumps: None,
        })
        .unwrap();
    assert!(store.credential("shared").unwrap().is_none());
    assert!(store.credential("fresh").unwrap().is_some());

    // A new credential the host does not reference is refused atomically.
    assert!(matches!(
        store.update_host_profile(HostEdit {
            host: &b,
            expected_revision: 2,
            updated_at: 4,
            new_password: Some(&password("orphan")),
            new_private_key: None,
            jumps: None,
        }),
        Err(Error::CredentialReference)
    ));
    assert!(store.credential("orphan").unwrap().is_none());
    assert_eq!(store.host_profile("b").unwrap().unwrap().rev, 2);
}

#[test]
fn changing_the_endpoint_forgets_pins_for_the_old_identity() {
    let (_dir, _path, store) = store(33);
    let mut host = profile("a", "old.test");
    store.create_host_profile(&host, None).unwrap();
    store
        .remember_host_key(endpoint("a", "old.test"), "ssh-ed25519", b"old wire")
        .unwrap();
    host.name = "rename only".into();
    store
        .update_host_profile(HostEdit {
            host: &host,
            expected_revision: 1,
            updated_at: 2,
            new_password: None,
            new_private_key: None,
            jumps: None,
        })
        .unwrap();
    assert!(
        store
            .host_key(endpoint("a", "old.test"), "ssh-ed25519")
            .unwrap()
            .is_some()
    );
    host.ssh.address = Some("new.test".into());
    store
        .update_host_profile(HostEdit {
            host: &host,
            expected_revision: 2,
            updated_at: 3,
            new_password: None,
            new_private_key: None,
            jumps: None,
        })
        .unwrap();
    assert!(
        store
            .host_key(endpoint("a", "old.test"), "ssh-ed25519")
            .unwrap()
            .is_none()
    );
}

#[test]
fn deletion_cascades_but_keeps_jump_targets_in_use() {
    let (_dir, path, store) = store(34);
    let mut target = profile("target", "t.test");
    target.ssh.password_id = Some("pw".into());
    store
        .create_host_profile(&target, Some(&password("pw")))
        .unwrap();
    let bastion = profile("bastion", "b.test");
    store.create_host_profile(&bastion, None).unwrap();
    store
        .import_host_jumps(
            "target",
            &[HostJump {
                ordinal: 0,
                target_id: "bastion".into(),
            }],
        )
        .unwrap();
    store
        .import_port_forward(&PortForward {
            id: "fw".into(),
            host_id: "target".into(),
            name: "db".into(),
            kind: "local".into(),
            local_host: Some("127.0.0.1".into()),
            local_port: 5432,
            remote_host: Some("127.0.0.1".into()),
            remote_port: Some(5432),
            updated_at: 1,
            rev: 1,
        })
        .unwrap();
    store
        .remember_host_key(endpoint("target", "t.test"), "ssh-ed25519", b"wire")
        .unwrap();
    store
        .remember_zellij_session(&ZellijSession {
            host_id: "target".into(),
            session: "work".into(),
            working_directory: None,
            created_at: 1,
            last_attached_at: 1,
        })
        .unwrap();

    assert!(matches!(
        store.delete_host_profile("bastion", 1),
        Err(Error::HostInUse)
    ));
    assert!(matches!(
        store.delete_host_profile("target", 7),
        Err(Error::HostRevisionChanged)
    ));
    let removal = store.delete_host_profile("target", 1).unwrap();
    assert_eq!(
        removal,
        HostRemoval {
            forwards: 1,
            pins: 1,
            sessions: 1,
            credentials: 1,
        }
    );
    store.delete_host_profile("bastion", 1).unwrap();
    drop(store);

    let store = ClientStore::open(&path, &HostProvider([34; 32])).unwrap();
    assert_eq!(store.host_count().unwrap(), 0);
    assert_eq!(store.credential_count().unwrap(), 0);
    assert_eq!(store.port_forward_count().unwrap(), 0);
    assert!(store.host_jumps("target").unwrap().is_empty());
    assert!(store.zellij_sessions("target").unwrap().is_empty());
    assert!(matches!(
        store.delete_host_profile("target", 1),
        Err(Error::HostMissing)
    ));
}

#[test]
fn filtered_listing_pages_through_matches() {
    let (_dir, _path, store) = store(35);
    for (id, tag) in [("a", "web"), ("b", "db"), ("c", "web"), ("d", "web")] {
        let mut host = profile(id, &format!("{id}.test"));
        host.tags = vec![tag.into()];
        store.create_host_profile(&host, None).unwrap();
    }
    let web = |host: &HostProfile| host.tags.iter().any(|tag| tag == "web");
    let (first, cursor) = store.find_host_profiles(None, 2, web).unwrap();
    assert_eq!(
        first.iter().map(|h| h.id.as_str()).collect::<Vec<_>>(),
        ["a", "c"]
    );
    let cursor = cursor.expect("more rows remain");
    let (rest, cursor) = store.find_host_profiles(Some(&cursor), 2, web).unwrap();
    assert_eq!(rest.len(), 1);
    assert_eq!(rest[0].id, "d");
    assert!(cursor.is_none());
}

#[test]
fn trust_replacement_requires_the_reviewed_pins() {
    let (_dir, _path, store) = store(36);
    store
        .create_host_profile(&profile("a", "a.test"), None)
        .unwrap();
    let at = endpoint("a", "a.test");
    store
        .remember_host_key(at, "ssh-ed25519", b"first")
        .unwrap();
    let reviewed = store.pinned_host_keys(at).unwrap();
    assert_eq!(
        reviewed,
        [PinnedHostKey {
            algorithm: "ssh-ed25519".into(),
            wire_key: b"first".to_vec(),
        }]
    );
    store
        .remember_host_key(at, "ecdsa-sha2-nistp256", b"second")
        .unwrap();
    assert!(matches!(
        store.forget_host_keys(at, &reviewed),
        Err(Error::HostKeysChanged)
    ));
    let reviewed = store.pinned_host_keys(at).unwrap();
    assert_eq!(store.forget_host_keys(at, &reviewed).unwrap(), 2);
    assert!(store.pinned_host_keys(at).unwrap().is_empty());
    // After forgetting, a different key can be pinned on explicit confirmation.
    store
        .remember_host_key(at, "ssh-ed25519", b"replacement")
        .unwrap();
}

#[test]
fn zellij_associations_are_bounded_ordered_and_keep_creation_time() {
    let (_dir, path, store) = store(37);
    store
        .create_host_profile(&profile("a", "a.test"), None)
        .unwrap();
    let session = |name: &str, attached| ZellijSession {
        host_id: "a".into(),
        session: name.into(),
        working_directory: Some("/srv".into()),
        created_at: attached,
        last_attached_at: attached,
    };
    assert!(matches!(
        store.remember_zellij_session(&ZellijSession {
            host_id: "missing".into(),
            ..session("x", 1)
        }),
        Err(Error::HostMissing)
    ));
    store.remember_zellij_session(&session("old", 10)).unwrap();
    store.remember_zellij_session(&session("new", 20)).unwrap();
    let mut refreshed = session("old", 30);
    refreshed.working_directory = None;
    store.remember_zellij_session(&refreshed).unwrap();
    drop(store);
    let store = ClientStore::open(&path, &HostProvider([37; 32])).unwrap();
    let listed = store.zellij_sessions("a").unwrap();
    assert_eq!(listed[0].session, "old");
    assert_eq!((listed[0].created_at, listed[0].last_attached_at), (10, 30));
    assert_eq!(listed[0].working_directory.as_deref(), Some("/srv"));
    assert_eq!(listed[1].session, "new");
    assert!(store.forget_zellij_session("a", "new").unwrap());
    assert!(!store.forget_zellij_session("a", "new").unwrap());
    assert!(matches!(
        store.remember_zellij_session(&session("bad\nname", 1)),
        Err(Error::Bounds)
    ));
    for index in 1..MAX_ZELLIJ_SESSIONS_PER_HOST {
        store
            .remember_zellij_session(&session(&format!("s{index}"), 40))
            .unwrap();
    }
    assert!(matches!(
        store.remember_zellij_session(&session("overflow", 50)),
        Err(Error::SessionLimit)
    ));
}

use crate::MAX_ZELLIJ_SESSIONS_PER_HOST;

#[test]
fn forward_rules_are_listed_per_host_and_revision_checked() {
    let (_dir, _path, store) = store(38);
    store
        .create_host_profile(&profile("a", "a.test"), None)
        .unwrap();
    store
        .create_host_profile(&profile("b", "b.test"), None)
        .unwrap();
    let rule = |id: &str, host: &str| PortForward {
        id: id.into(),
        host_id: host.into(),
        name: "db".into(),
        kind: "local".into(),
        local_host: Some("127.0.0.1".into()),
        local_port: 15432,
        remote_host: Some("127.0.0.1".into()),
        remote_port: Some(5432),
        updated_at: 0,
        rev: 0,
    };
    let first = store.save_port_forward(&rule("f1", "a"), None, 10).unwrap();
    assert_eq!((first.rev, first.updated_at), (1, 10));
    store.save_port_forward(&rule("f2", "b"), None, 11).unwrap();
    assert!(matches!(
        store.save_port_forward(&rule("f1", "a"), None, 12),
        Err(Error::CredentialAlreadyExists)
    ));
    let mut changed = rule("f1", "a");
    changed.remote_port = Some(5433);
    assert!(matches!(
        store.save_port_forward(&changed, Some(7), 13),
        Err(Error::HostRevisionChanged)
    ));
    let updated = store.save_port_forward(&changed, Some(1), 14).unwrap();
    assert_eq!((updated.rev, updated.remote_port), (2, Some(5433)));
    assert!(matches!(
        store.save_port_forward(&rule("f3", "missing"), None, 15),
        Err(Error::PortForwardHost)
    ));
    assert_eq!(store.port_forwards("a").unwrap(), [updated]);
    assert!(store.delete_port_forward("f1").unwrap());
    assert!(!store.delete_port_forward("f1").unwrap());
    assert!(store.port_forwards("a").unwrap().is_empty());
    assert_eq!(store.port_forwards("b").unwrap().len(), 1);
}
