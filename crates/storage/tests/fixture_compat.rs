//! Opens databases written by earlier revisions and checks every record.
//!
//! `client-v1.redb` was written by `examples/client_fixture.rs` at the Stage I
//! baseline (`10f29cb`, redb 5.0.0, rkyv 0.8.18). Tests always work on a copy:
//! the committed file is never opened for writing.

mod support;

use std::path::{Path, PathBuf};

use ruserbox_storage::{ClientStore, CredentialKind, Error, KeyError, KnownHostEndpoint};
use support::fixture_provider::FixtureProvider;

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../test/fixtures/storage")
        .join(name)
}

fn copy_of(name: &str) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(name);
    std::fs::copy(fixture(name), &path).unwrap();
    (dir, path)
}

#[test]
fn baseline_client_database_reopens_with_every_record() {
    let (_dir, path) = copy_of("client-v1.redb");
    let store = ClientStore::open(&path, &FixtureProvider).unwrap();

    let appearance = store.setting("appearance").unwrap().unwrap();
    assert!(appearance.toml.contains("family = \"material\""));
    assert_eq!(appearance.updated_at, 1_760_000_000_001);

    assert_eq!(store.host_count().unwrap(), 3);
    assert_eq!(store.credential_count().unwrap(), 1);
    let web = store.host_profile("host-web").unwrap().unwrap();
    assert_eq!(web.ssh.address.as_deref(), Some("web.internal"));
    assert_eq!(web.ssh.password_id.as_deref(), Some("cred-shared"));
    assert_eq!(web.tags, ["prod", "web"]);
    let credential = store.credential("cred-shared").unwrap().unwrap();
    assert!(matches!(credential.kind, CredentialKind::SshPassword));
    assert_eq!(credential.secret.as_str(), "fixture-shared-password");

    let key = store.private_key("key-1").unwrap().unwrap();
    assert_eq!(key.name, "fixture ed25519");
    assert_eq!(
        store
            .private_key_by_name("fixture ed25519")
            .unwrap()
            .unwrap()
            .id,
        "key-1"
    );

    let jumps = store.host_jumps("host-db").unwrap();
    assert_eq!(jumps.len(), 1);
    assert_eq!(jumps[0].target_id, "host-bastion");
    let route = store.ssh_route_profile("host-db", 1, false).unwrap();
    assert_eq!(route.jumps.len(), 1);

    let pin = KnownHostEndpoint {
        profile_id: "host-bastion",
        address: "bastion.example",
        port: 22,
    };
    assert_eq!(store.host_key_algorithms(pin).unwrap(), ["ssh-ed25519"]);
    assert!(store.host_key(pin, "ssh-ed25519").unwrap().is_some());

    let forwards = store.port_forwards("host-db").unwrap();
    assert_eq!(forwards.len(), 1);
    assert_eq!(
        (forwards[0].local_port, forwards[0].remote_port),
        (15432, Some(5432))
    );

    let sessions = store.zellij_sessions("host-web").unwrap();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].working_directory.as_deref(), Some("/srv/app"));
}

#[test]
fn baseline_client_database_accepts_new_writes_and_reopens() {
    let (_dir, path) = copy_of("client-v1.redb");
    {
        let store = ClientStore::open(&path, &FixtureProvider).unwrap();
        assert!(store.forget_zellij_session("host-web", "deploy").unwrap());
        store
            .put_setting(
                "appearance",
                &ruserbox_storage::Setting {
                    toml: "version = 1\nmode = \"light\"\n".into(),
                    updated_at: 5,
                },
            )
            .unwrap();
    }
    let store = ClientStore::open(&path, &FixtureProvider).unwrap();
    assert!(store.zellij_sessions("host-web").unwrap().is_empty());
    assert_eq!(store.setting("appearance").unwrap().unwrap().updated_at, 5);
    // Untouched records written by the baseline still authenticate.
    assert!(store.credential("cred-shared").unwrap().is_some());
}

#[test]
fn baseline_client_database_refuses_a_different_wrapping_key() {
    struct OtherKey;
    impl ruserbox_storage::KeyProvider for OtherKey {
        fn wrap(&self, _: &[u8; 16], _: u32, _: &[u8; 32]) -> Result<Vec<u8>, KeyError> {
            Err(KeyError::Unavailable)
        }
        fn unwrap(
            &self,
            _: &[u8; 16],
            _: u32,
            _: &[u8],
        ) -> Result<zeroize::Zeroizing<[u8; 32]>, KeyError> {
            Err(KeyError::Missing)
        }
    }
    let (_dir, path) = copy_of("client-v1.redb");
    let before = std::fs::read(&path).unwrap();
    let refused = ClientStore::open(&path, &OtherKey)
        .err()
        .map(|error| error.to_string());
    assert_eq!(refused, Some(Error::Key(KeyError::Missing).to_string()));
    // The key is checked through a read-only handle: the file is untouched
    // (at the baseline, the read-write open changed its bytes).
    assert_eq!(std::fs::read(&path).unwrap(), before);
    // A failed open neither replaces the database nor loses its records.
    let store = ClientStore::open(&path, &FixtureProvider).unwrap();
    assert_eq!(store.host_count().unwrap(), 3);
}
