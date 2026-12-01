use std::{
    fs::{self, File},
    io::Read,
    path::{Path, PathBuf},
};

use sbm_parser::{
    linux::parse_batteries,
    types::{Battery, GpuItem, GpuMem},
};

const MAX_ENTRIES: usize = 256;
const MAX_SYSFS_BYTES: u64 = 4096;
const MIB: i64 = 1_048_576;

pub(super) fn amd_gpus(root: &Path) -> Vec<GpuItem> {
    entries(root)
        .into_iter()
        .filter_map(|path| {
            let card = path.file_name()?.to_str()?;
            let index = card.strip_prefix("card")?;
            if index.is_empty() || !index.bytes().all(|digit| digit.is_ascii_digit()) {
                return None;
            }
            let device = path.join("device");
            if read(&device.join("vendor"))?.trim() != "0x1002" {
                return None;
            }
            let resolved = fs::canonicalize(&device).ok();
            let id = resolved
                .as_deref()
                .and_then(Path::file_name)
                .and_then(|name| name.to_str())
                .filter(|name| name.contains(':'))
                .unwrap_or(card);
            let value = |name| read(&device.join(name))?.trim().parse::<i64>().ok();
            let memory = match (value("mem_info_vram_used"), value("mem_info_vram_total")) {
                (Some(used), Some(total)) if used >= 0 && total > 0 => Some(GpuMem {
                    used: used / MIB,
                    total: total / MIB,
                    unit: "MiB".into(),
                    processes: Vec::new(),
                }),
                _ => None,
            };
            Some(GpuItem {
                id: id.to_owned(),
                vendor: "amd".into(),
                name: "AMD GPU".into(),
                utilization: value("gpu_busy_percent")
                    .filter(|usage| (0..=100).contains(usage))
                    .map(|value| value as f64),
                temperature: None,
                power: None,
                memory,
                fan_speed: None,
                clock_speed: None,
            })
        })
        .collect()
}

pub(super) fn batteries(root: &Path) -> Vec<Battery> {
    entries(root)
        .into_iter()
        .filter_map(|path| read(&path.join("uevent")))
        .flat_map(|uevent| parse_batteries(&uevent, true))
        .collect()
}

fn entries(root: &Path) -> Vec<PathBuf> {
    let mut entries: Vec<_> = fs::read_dir(root)
        .into_iter()
        .flatten()
        .take(MAX_ENTRIES)
        .filter_map(|entry| entry.ok().map(|value| value.path()))
        .collect();
    entries.sort_unstable();
    entries
}

fn read(path: &Path) -> Option<String> {
    let mut text = String::new();
    let mut file = File::open(path).ok()?.take(MAX_SYSFS_BYTES + 1);
    file.read_to_string(&mut text).ok()?;
    (text.len() as u64 <= MAX_SYSFS_BYTES).then_some(text)
}
