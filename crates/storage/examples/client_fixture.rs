//! Writes the client database fixture used by `tests/fixture_compat.rs`.
//!
//! The committed fixture `test/fixtures/storage/client-v1.redb` was written by
//! this program at the Stage I baseline (`10f29cb`), before any Stage I change.
//! Regenerating it with newer code would no longer test compatibility with that
//! revision, so only regenerate it to add a *new* fixture under a new name.
//!
//! Usage: `cargo run -p ruserbox-storage --example client_fixture -- <new path>`

use ruserbox_storage::{
    ClientStore, Credential, CredentialKind, HostJump, HostProfile, KnownHostEndpoint,
    MonitorSettings, PortForward, PrivateKey, Setting, SshSettings, ZellijSession,
};
use zeroize::Zeroizing;

#[path = "../tests/support/fixture_provider.rs"]
mod fixture_provider;
use fixture_provider::FixtureProvider;

fn host(
    id: &str,
    name: &str,
    address: &str,
    password: Option<&str>,
    key: Option<&str>,
    tags: &[&str],
) -> HostProfile {
    HostProfile {
        id: id.into(),
        name: name.into(),
        system_type: Some("linux".into()),
        auto_connect: false,
        is_local: false,
        preferred_transport: Some("ssh".into()),
        ssh: SshSettings {
            address: Some(address.into()),
            port: Some(22),
            user: Some("admin".into()),
            password_id: password.map(Into::into),
            private_key_id: key.map(Into::into),
            enabled: true,
            ..SshSettings::default()
        },
        monitor: MonitorSettings::default(),
        tags: tags.iter().map(|tag| tag.to_string()).collect(),
        updated_at: 1_760_000_000_000,
        rev: 1,
    }
}

fn main() {
    let path = std::env::args_os()
        .nth(1)
        .expect("usage: client_fixture <new path>");
    let store = ClientStore::create(std::path::Path::new(&path), &FixtureProvider).unwrap();
    store
        .put_setting(
            "appearance",
            &Setting {
                toml: "version = 1\nmode = \"dark\"\nfamily = \"material\"\ncontrast = \"medium\"\naccent = \"aqua\"\n".into(),
                updated_at: 1_760_000_000_001,
            },
        )
        .unwrap();
    let shared = Credential {
        id: "cred-shared".into(),
        kind: CredentialKind::SshPassword,
        secret: Zeroizing::new("fixture-shared-password".into()),
        updated_at: 1_760_000_000_002,
        rev: 1,
    };
    let key = PrivateKey {
        id: "key-1".into(),
        name: "fixture ed25519".into(),
        key: Zeroizing::new("-----BEGIN OPENSSH PRIVATE KEY-----\nZml4dHVyZQ==\n-----END OPENSSH PRIVATE KEY-----\n".into()),
        comment: Some("fixture@ruserbox".into()),
        updated_at: 1_760_000_000_003,
        rev: 1,
    };
    store
        .create_host_profile(
            &host(
                "host-bastion",
                "Bastion",
                "bastion.example",
                Some("cred-shared"),
                None,
                &["edge"],
            ),
            Some(&shared),
        )
        .unwrap();
    store
        .create_host_profile(
            &host(
                "host-web",
                "Web",
                "web.internal",
                Some("cred-shared"),
                None,
                &["prod", "web"],
            ),
            None,
        )
        .unwrap();
    store
        .create_host_profile_with_route(
            &host(
                "host-db",
                "Database",
                "db.internal",
                None,
                Some("key-1"),
                &["prod"],
            ),
            None,
            Some(&key),
            &[HostJump {
                ordinal: 0,
                target_id: "host-bastion".into(),
            }],
        )
        .unwrap();
    store
        .remember_host_key(
            KnownHostEndpoint {
                profile_id: "host-bastion",
                address: "bastion.example",
                port: 22,
            },
            "ssh-ed25519",
            b"\x00\x00\x00\x0bssh-ed25519\x00\x00\x00\x20fixture-host-key-material-32byte",
        )
        .unwrap();
    store
        .save_port_forward(
            &PortForward {
                id: "fwd-1".into(),
                host_id: "host-db".into(),
                name: "postgres".into(),
                kind: "local".into(),
                local_host: Some("127.0.0.1".into()),
                local_port: 15432,
                remote_host: Some("127.0.0.1".into()),
                remote_port: Some(5432),
                updated_at: 1_760_000_000_004,
                rev: 1,
            },
            None,
            1_760_000_000_004,
        )
        .unwrap();
    store
        .remember_zellij_session(&ZellijSession {
            host_id: "host-web".into(),
            session: "deploy".into(),
            working_directory: Some("/srv/app".into()),
            created_at: 1_760_000_000_005,
            last_attached_at: 1_760_000_000_006,
        })
        .unwrap();
}
