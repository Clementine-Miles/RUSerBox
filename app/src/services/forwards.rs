//! Saved SSH local-forward rules for a machine. Runs on the storage worker.
//!
//! Only local forwards to an explicit destination run on Android. Stored
//! remote and dynamic rules are kept intact and reported as unsupported.

use std::net::{Ipv4Addr, SocketAddr};

use ruserbox_storage::{ClientStore, PortForward};

const MAX_NAME: usize = 128;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ForwardRule {
    pub id: String,
    pub host_id: String,
    pub name: String,
    pub kind: String,
    /// Zero selects an ephemeral loopback port when the listener starts.
    pub local_port: u16,
    pub destination: String,
    pub destination_port: u16,
}

impl ForwardRule {
    fn from_record(record: PortForward) -> Option<Self> {
        let local_port = u16::try_from(record.local_port).ok()?;
        let destination_port = record.remote_port.and_then(|p| u16::try_from(p).ok())?;
        Some(Self {
            id: record.id,
            host_id: record.host_id,
            name: record.name,
            kind: record.kind,
            local_port,
            destination: record.remote_host?,
            destination_port,
        })
    }

    pub fn supported(&self) -> bool {
        self.kind == "local" && self.destination_port != 0 && !self.destination.is_empty()
    }

    /// Listeners bind IPv4 loopback only.
    pub fn bind(&self) -> SocketAddr {
        SocketAddr::from((Ipv4Addr::LOCALHOST, self.local_port))
    }

    pub fn label(&self) -> String {
        let local = if self.local_port == 0 {
            "127.0.0.1:auto".to_owned()
        } else {
            format!("127.0.0.1:{}", self.local_port)
        };
        format!("{local} → {}:{}", self.destination, self.destination_port)
    }
}

/// A stored rule this client cannot run, kept for other clients.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct UnsupportedRule {
    pub name: String,
    pub kind: String,
}

pub(crate) struct HostForwards {
    pub host_id: String,
    pub rules: Vec<ForwardRule>,
    pub unsupported: Vec<UnsupportedRule>,
}

pub(crate) fn list(store: &ClientStore, host_id: &str) -> Result<HostForwards, String> {
    let mut rules = Vec::new();
    let mut unsupported = Vec::new();
    for record in store.port_forwards(host_id).map_err(storage_error)? {
        let (name, kind) = (record.name.clone(), record.kind.clone());
        match ForwardRule::from_record(record) {
            Some(rule) if rule.supported() => rules.push(rule),
            _ => unsupported.push(UnsupportedRule { name, kind }),
        }
    }
    Ok(HostForwards {
        host_id: host_id.to_owned(),
        rules,
        unsupported,
    })
}

/// Parse and validate a new local rule from form text.
pub(crate) fn parse(
    host_id: &str,
    name: &str,
    local_port: &str,
    destination: &str,
    destination_port: &str,
) -> Result<ForwardRule, &'static str> {
    let local_port = match local_port.trim() {
        "" | "0" => 0,
        text => text
            .parse::<u16>()
            .ok()
            .filter(|port| *port >= 1024)
            .ok_or("Use a local port from 1024 to 65535, or leave it empty")?,
    };
    let destination_port = destination_port
        .trim()
        .parse::<u16>()
        .ok()
        .filter(|port| *port != 0)
        .ok_or("Enter a destination port from 1 to 65535")?;
    let destination = destination.trim();
    if destination.is_empty()
        || destination.len() > 255
        || destination
            .chars()
            .any(|c| c.is_control() || c.is_whitespace())
    {
        return Err("Enter the destination host as the server resolves it");
    }
    let name = name.trim();
    if name.chars().count() > MAX_NAME || name.chars().any(char::is_control) {
        return Err("Enter a shorter forward name");
    }
    Ok(ForwardRule {
        id: String::new(),
        host_id: host_id.to_owned(),
        name: if name.is_empty() {
            format!("{destination}:{destination_port}")
        } else {
            name.to_owned()
        },
        kind: "local".into(),
        local_port,
        destination: destination.to_owned(),
        destination_port,
    })
}

pub(crate) fn add(store: &ClientStore, mut rule: ForwardRule) -> Result<HostForwards, String> {
    rule.id = super::hosts::random_id("forward")?;
    let record = PortForward {
        id: rule.id.clone(),
        host_id: rule.host_id.clone(),
        name: rule.name.clone(),
        kind: rule.kind.clone(),
        local_host: Some("127.0.0.1".into()),
        local_port: rule.local_port.into(),
        remote_host: Some(rule.destination.clone()),
        remote_port: Some(rule.destination_port.into()),
        updated_at: 0,
        rev: 0,
    };
    store
        .save_port_forward(&record, None, super::timestamp_millis()?)
        .map_err(|error| match error {
            ruserbox_storage::Error::Bounds => "This machine has too many forwarding rules".into(),
            ruserbox_storage::Error::PortForwardHost => "The saved machine was removed".into(),
            error => storage_error(error),
        })?;
    list(store, &rule.host_id)
}

pub(crate) fn delete(store: &ClientStore, host_id: &str, id: &str) -> Result<HostForwards, String> {
    store.delete_port_forward(id).map_err(storage_error)?;
    list(store, host_id)
}

fn storage_error(error: ruserbox_storage::Error) -> String {
    format!("Client storage: {error}")
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::services::{
        hosts::{Endpoint, NewHost, save},
        openssh_tests::TestDevice,
    };

    #[test]
    fn rules_validate_ports_and_keep_unsupported_kinds_intact() {
        let dir = tempfile::tempdir().unwrap();
        let db =
            ClientStore::create(&dir.path().join("client.redb"), &TestDevice::default()).unwrap();
        let host = save(
            &db,
            NewHost {
                endpoint: Endpoint::new("quick-connect", "a.example", 22, "ops").unwrap(),
                name: "a".into(),
                tags: Vec::new(),
                password: None,
                jumps: Vec::new(),
            },
        )
        .unwrap();
        assert!(parse(&host.id, "", "80", "db", "5432").is_err());
        assert!(parse(&host.id, "", "", "db", "0").is_err());
        assert!(parse(&host.id, "", "", "two words", "1").is_err());
        let rule = parse(&host.id, " ", "", "db.internal", "5432").unwrap();
        assert_eq!(rule.name, "db.internal:5432");
        assert_eq!(rule.bind().port(), 0);
        assert!(rule.bind().ip().is_loopback());

        let listed = add(&db, rule).unwrap();
        assert_eq!(listed.host_id, host.id);
        assert_eq!(listed.rules.len(), 1);
        assert!(listed.rules[0].id.starts_with("forward-"));
        assert_eq!(listed.rules[0].label(), "127.0.0.1:auto → db.internal:5432");

        db.import_port_forward(&PortForward {
            id: "dynamic-rule".into(),
            host_id: host.id.clone(),
            name: "socks".into(),
            kind: "dynamic".into(),
            local_host: None,
            local_port: 1080,
            remote_host: None,
            remote_port: None,
            updated_at: 1,
            rev: 1,
        })
        .unwrap();
        let listed = list(&db, &host.id).unwrap();
        assert_eq!(listed.rules.len(), 1);
        assert_eq!(
            listed.unsupported,
            [UnsupportedRule {
                name: "socks".into(),
                kind: "dynamic".into()
            }]
        );
        let id = listed.rules[0].id.clone();
        let listed = delete(&db, &host.id, &id).unwrap();
        assert!(listed.rules.is_empty());
        assert_eq!(listed.unsupported.len(), 1);
    }
}
