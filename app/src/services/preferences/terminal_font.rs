use ruserbox_storage::{ClientStore, Setting};
use toml_edit::{Document, Item};

use crate::services::terminal::font::{FontProfile, TerminalFont};

const NAME: &str = "terminal_font";
const VERSION: i64 = 1;
const MAX_BYTES: usize = 256;

pub(crate) fn load(store: &ClientStore) -> Result<FontProfile, String> {
    match store.setting(NAME).map_err(storage_error)? {
        Some(record) => decode(&record.toml).map_err(str::to_owned),
        None => Ok(FontProfile::default()),
    }
}

pub(crate) fn save(store: &ClientStore, profile: FontProfile) -> Result<(), String> {
    // An unrecognized stored schema must survive application downgrades.
    load(store)?;
    if !FontProfile::SIZE_RANGE.contains(&profile.size) {
        return Err("Terminal font size is out of range".into());
    }
    let family = match profile.family {
        TerminalFont::JetBrainsMono => "jetbrains_mono",
        TerminalFont::Hack => "hack",
    };
    store
        .put_setting(
            NAME,
            &Setting {
                toml: format!(
                    "version = {VERSION}\nfamily = \"{family}\"\nsize = {}\n",
                    profile.size
                ),
                updated_at: crate::services::timestamp_millis()?,
            },
        )
        .map_err(storage_error)
}

fn decode(input: &str) -> Result<FontProfile, &'static str> {
    if input.len() > MAX_BYTES {
        return Err("Terminal font settings exceed their size limit");
    }
    let document = Document::parse(input).map_err(|_| "Invalid terminal font settings")?;
    let values = document.as_table();
    if values.get("version").and_then(Item::as_integer) != Some(VERSION) {
        return Err("Unsupported terminal font settings version");
    }
    if values.len() != 3 {
        return Err("Invalid terminal font settings fields");
    }
    let family = match values.get("family").and_then(Item::as_str) {
        Some("jetbrains_mono") => TerminalFont::JetBrainsMono,
        Some("hack") => TerminalFont::Hack,
        _ => return Err("Invalid terminal font family"),
    };
    let size = values
        .get("size")
        .and_then(Item::as_integer)
        .and_then(|size| u8::try_from(size).ok())
        .filter(|size| FontProfile::SIZE_RANGE.contains(size))
        .ok_or("Terminal font size is out of range")?;
    Ok(FontProfile { family, size })
}

fn storage_error(error: ruserbox_storage::Error) -> String {
    format!("Terminal font storage: {error}")
}
