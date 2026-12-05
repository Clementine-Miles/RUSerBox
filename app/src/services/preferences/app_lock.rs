use ruserbox_storage::{ClientStore, Setting};
use toml_edit::{Document, Item};

const NAME: &str = "app_lock";
const VERSION: i64 = 1;
const MAX_BYTES: usize = 64;

pub(crate) fn load(store: &ClientStore) -> Result<bool, String> {
    let Some(record) = store.setting(NAME).map_err(storage_error)? else {
        return Ok(false);
    };
    if record.toml.len() > MAX_BYTES {
        return Err("App lock configuration exceeds its size limit".into());
    }
    let document = Document::parse(&record.toml).map_err(|_| "Invalid app lock configuration")?;
    let fields = document.as_table();
    if fields.get("version").and_then(Item::as_integer) != Some(VERSION) {
        return Err("Unsupported app lock configuration version".into());
    }
    if fields.len() != 2 {
        return Err("Invalid app lock configuration fields".into());
    }
    fields
        .get("enabled")
        .and_then(Item::as_bool)
        .ok_or_else(|| "Invalid app lock policy".into())
}

pub(crate) fn save(store: &ClientStore, enabled: bool) -> Result<(), String> {
    // Protect unavailable or unsupported settings from replacement.
    load(store)?;
    store
        .put_setting(
            NAME,
            &Setting {
                toml: format!("version = {VERSION}\nenabled = {enabled}\n"),
                updated_at: crate::services::timestamp_millis()?,
            },
        )
        .map_err(storage_error)
}

fn storage_error(error: ruserbox_storage::Error) -> String {
    format!("App lock storage: {error}")
}
