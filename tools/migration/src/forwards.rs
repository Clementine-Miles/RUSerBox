use ruserbox_storage::{ClientStore, PortForward};
use rusqlite::Connection;

pub(super) fn copy(source: &Connection, store: &ClientStore) -> Result<u64, &'static str> {
    visit(source, |forward| {
        store
            .import_port_forward(forward)
            .map_err(|_| "could not archive port forward")
    })
}

pub(super) fn verify(
    source: &Connection,
    store: &ClientStore,
    expected: u64,
) -> Result<(), &'static str> {
    let actual = visit(source, |forward| {
        let copy = store
            .port_forward(&forward.id)
            .map_err(|_| "could not authenticate port forward")?
            .ok_or("missing port forward after reopen")?;
        if &copy != forward {
            return Err("port forward changed during import");
        }
        Ok(())
    })?;
    if actual != expected
        || store
            .port_forward_count()
            .map_err(|_| "could not count port forwards")?
            != expected
    {
        return Err("port forward count changed during import");
    }
    Ok(())
}

fn visit(
    source: &Connection,
    mut visit: impl FnMut(&PortForward) -> Result<(), &'static str>,
) -> Result<u64, &'static str> {
    let mut query = source
        .prepare(
            "SELECT id,server_id,name,type,local_host,local_port,remote_host,remote_port,updated_at,rev \
             FROM port_forward ORDER BY id COLLATE BINARY",
        )
        .map_err(|_| "unexpected v44 port-forward schema")?;
    let mut rows = query.query([]).map_err(|_| "port forward read failed")?;
    let mut count = 0;
    let mut last_id = None;
    while let Some(row) = rows.next().map_err(|_| "invalid port forward row")? {
        let read = || -> rusqlite::Result<PortForward> {
            Ok(PortForward {
                id: row.get(0)?,
                host_id: row.get(1)?,
                name: row.get(2)?,
                kind: row.get(3)?,
                local_host: row.get(4)?,
                local_port: row.get(5)?,
                remote_host: row.get(6)?,
                remote_port: row.get(7)?,
                updated_at: row.get(8)?,
                rev: row.get(9)?,
            })
        };
        let forward = read().map_err(|_| "invalid port forward field type")?;
        if last_id.as_deref() == Some(forward.id.as_str()) {
            return Err("duplicate port-forward ID");
        }
        visit(&forward)?;
        last_id = Some(forward.id);
        count += 1;
    }
    Ok(count)
}
