use ruserbox_storage::{
    ClientStore, Credential, CredentialKind, HostProfile, MAX_HOST_FIELD_BYTES, MAX_HOST_TAGS,
    MonitorSettings, SshSettings,
};
use rusqlite::{Connection, Row};
use zeroize::Zeroizing;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Counts {
    pub hosts: u64,
    pub tags: u64,
    pub passwords: u64,
}

pub(super) fn copy(source: &Connection, store: &ClientStore) -> Result<Counts, &'static str> {
    visit(source, |host, credentials| {
        for credential in credentials {
            store
                .put_credential(credential)
                .map_err(|_| "could not archive host password")?;
        }
        store
            .put_host_profile(host)
            .map_err(|_| "could not archive host profile")
    })
}

pub(super) fn verify(
    source: &Connection,
    store: &ClientStore,
    expected: Counts,
) -> Result<(), &'static str> {
    let actual = visit(source, |host, credentials| {
        let copy = store
            .host_profile(&host.id)
            .map_err(|_| "could not authenticate host profile")?
            .ok_or("missing host profile after reopen")?;
        if copy != *host {
            return Err("host profile or tags changed during import");
        }
        for credential in credentials {
            let copy = store
                .credential(&credential.id)
                .map_err(|_| "could not authenticate host password")?
                .ok_or("missing host password after reopen")?;
            if copy.kind != credential.kind
                || copy.secret.as_str() != credential.secret.as_str()
                || copy.updated_at != credential.updated_at
                || copy.rev != credential.rev
            {
                return Err("host password changed during import");
            }
        }
        Ok(())
    })?;
    if actual != expected
        || store
            .host_count()
            .map_err(|_| "could not count host profiles")?
            != expected.hosts
        || store
            .credential_count()
            .map_err(|_| "could not count host passwords")?
            != expected.passwords
    {
        return Err("host profile counts changed during import");
    }
    Ok(())
}

fn visit(
    source: &Connection,
    mut visit: impl FnMut(&HostProfile, &[Credential]) -> Result<(), &'static str>,
) -> Result<Counts, &'static str> {
    let mut hosts = source.prepare(
        "SELECT id,name,system_type,auto_connect,is_local,preferred_transport, \
         ssh_ip,ssh_port,ssh_user,ssh_pwd,ssh_key_id,ssh_key_path,ssh_alter_url, \
         ssh_proxy_command,ssh_file_transport,ssh_identity_agent,ssh_control_path, \
         ssh_allow_legacy_algorithms,ssh_forward_agent,ssh_enabled, \
         monitor_addr,monitor_fallback_addr,monitor_user,monitor_pwd,monitor_cert_sha256, \
         monitor_allow_insecure,monitor_enabled,updated_at,rev FROM server ORDER BY id COLLATE BINARY"
    ).map_err(|_| "unexpected v44 host schema")?;
    let mut tags = source
        .prepare("SELECT tag FROM server_tag WHERE server_id=? ORDER BY tag COLLATE BINARY")
        .map_err(|_| "unexpected v44 host tag schema")?;
    let mut rows = hosts.query([]).map_err(|_| "host profile read failed")?;
    let mut count = Counts {
        hosts: 0,
        tags: 0,
        passwords: 0,
    };
    while let Some(row) = rows.next().map_err(|_| "invalid host row")? {
        let (mut host, credentials) = profile(row).map_err(|_| "invalid host field type")?;
        let mut tag_rows = tags.query([&host.id]).map_err(|_| "host tag read failed")?;
        let mut tag_bytes = 0usize;
        while let Some(tag) = tag_rows.next().map_err(|_| "invalid host tag row")? {
            if host.tags.len() == MAX_HOST_TAGS {
                return Err("host has too many tags");
            }
            let tag = tag
                .get_ref(0)
                .and_then(|value| value.as_str().map_err(Into::into))
                .map_err(|_| "invalid host tag type")?;
            tag_bytes = tag_bytes.saturating_add(tag.len());
            if tag_bytes > MAX_HOST_FIELD_BYTES {
                return Err("host tags exceed their size bound");
            }
            host.tags.push(tag.to_owned());
        }
        visit(&host, &credentials)?;
        count.hosts += 1;
        count.tags += host.tags.len() as u64;
        count.passwords += credentials.len() as u64;
    }
    let source_tags: i64 = source
        .query_row("SELECT COUNT(*) FROM server_tag", [], |row| row.get(0))
        .map_err(|_| "could not count source host tags")?;
    if u64::try_from(source_tags) != Ok(count.tags) {
        return Err("source host tags have missing parents");
    }
    Ok(count)
}

fn profile(row: &Row<'_>) -> rusqlite::Result<(HostProfile, Vec<Credential>)> {
    let mut host = HostProfile {
        id: row.get("id")?,
        name: row.get("name")?,
        system_type: row.get("system_type")?,
        auto_connect: row.get("auto_connect")?,
        is_local: row.get("is_local")?,
        preferred_transport: row.get("preferred_transport")?,
        ssh: SshSettings {
            address: row.get("ssh_ip")?,
            port: row.get("ssh_port")?,
            user: row.get("ssh_user")?,
            password_id: None,
            private_key_id: row.get("ssh_key_id")?,
            key_path: row.get("ssh_key_path")?,
            alternate_url: row.get("ssh_alter_url")?,
            proxy_command: row.get("ssh_proxy_command")?,
            file_transport: row.get("ssh_file_transport")?,
            identity_agent: row.get("ssh_identity_agent")?,
            control_path: row.get("ssh_control_path")?,
            allow_legacy_algorithms: row.get("ssh_allow_legacy_algorithms")?,
            forward_agent: row.get("ssh_forward_agent")?,
            enabled: row.get("ssh_enabled")?,
        },
        monitor: MonitorSettings {
            address: row.get("monitor_addr")?,
            fallback_address: row.get("monitor_fallback_addr")?,
            user: row.get("monitor_user")?,
            password_id: None,
            cert_sha256: row.get("monitor_cert_sha256")?,
            allow_insecure: row.get("monitor_allow_insecure")?,
            enabled: row.get("monitor_enabled")?,
        },
        tags: Vec::new(),
        updated_at: row.get("updated_at")?,
        rev: row.get("rev")?,
    };
    let mut credentials = Vec::with_capacity(2);
    for (column, transport, kind, reference) in [
        (
            "ssh_pwd",
            "ssh",
            CredentialKind::SshPassword,
            &mut host.ssh.password_id,
        ),
        (
            "monitor_pwd",
            "monitor",
            CredentialKind::MonitorPassword,
            &mut host.monitor.password_id,
        ),
    ] {
        if let Some(secret) = row.get::<_, Option<String>>(column)? {
            let id = format!("v44/{transport}/{}", host.id);
            *reference = Some(id.clone());
            credentials.push(Credential {
                id,
                kind,
                secret: Zeroizing::new(secret),
                updated_at: host.updated_at,
                rev: host.rev,
            });
        }
    }
    Ok((host, credentials))
}
