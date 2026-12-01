use ruserbox_storage::{ClientStore, HostJump, MAX_HOST_FIELD_BYTES, MAX_HOST_JUMPS};
use rusqlite::{Connection, Row};

pub(super) fn copy(source: &Connection, store: &ClientStore) -> Result<u64, &'static str> {
    visit(source, |owner, jumps| {
        store
            .import_host_jumps(owner, jumps)
            .map_err(|_| "could not archive ordered SSH jumps")
    })
}

pub(super) fn verify(
    source: &Connection,
    store: &ClientStore,
    expected: u64,
) -> Result<(), &'static str> {
    let actual = visit(source, |owner, jumps| {
        if store
            .host_jumps(owner)
            .map_err(|_| "could not authenticate SSH jumps")?
            != jumps
        {
            return Err("SSH jump relationships changed during import");
        }
        Ok(())
    })?;
    if actual != expected {
        return Err("SSH jump count changed during import");
    }
    Ok(())
}

fn visit(
    source: &Connection,
    mut visit: impl FnMut(&str, &[HostJump]) -> Result<(), &'static str>,
) -> Result<u64, &'static str> {
    let mut query = source
        .prepare(
            "SELECT server_id,ord,jump_id FROM server_jump ORDER BY server_id COLLATE BINARY,ord",
        )
        .map_err(|_| "unexpected v44 host jump schema")?;
    let mut rows = query.query([]).map_err(|_| "host jump read failed")?;
    let mut count = 0;
    let mut owner = String::new();
    let mut jumps = Vec::new();
    let mut target_bytes = 0usize;
    while let Some(row) = rows.next().map_err(|_| "invalid host jump row")? {
        let owner_id = read_id(row, 0)?;
        if owner_id != owner {
            if !jumps.is_empty() {
                visit(&owner, &jumps)?;
                jumps.clear();
            }
            owner.clear();
            owner.push_str(owner_id);
            target_bytes = 0;
        }
        let target_id = read_id(row, 2)?;
        target_bytes += target_id.len();
        if target_bytes > MAX_HOST_FIELD_BYTES || jumps.len() == MAX_HOST_JUMPS {
            return Err("host jump list exceeds its size bound");
        }
        jumps.push(HostJump {
            ordinal: row.get(1).map_err(|_| "invalid SSH jump ordinal")?,
            target_id: target_id.to_owned(),
        });
        count += 1;
    }
    if !jumps.is_empty() {
        visit(&owner, &jumps)?;
    }
    Ok(count)
}

fn read_id<'a>(row: &'a Row<'_>, column: usize) -> Result<&'a str, &'static str> {
    let id = row
        .get_ref(column)
        .and_then(|value| value.as_str().map_err(Into::into))
        .map_err(|_| "invalid SSH jump profile ID")?;
    if id.is_empty() || id.len() > MAX_HOST_FIELD_BYTES {
        return Err("SSH jump profile ID exceeds its size bound");
    }
    Ok(id)
}
