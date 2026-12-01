use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};

use sbm_parser::{
    ServerStatus,
    types::{Disk, GpuItem},
};
use serde::Serialize;
use serde_json::{Value, json};
use server_box_monitor::metrics::{INTERFACE_FLOOR_BPS, Reading};

use super::{counters, percent};

#[derive(Serialize)]
pub(super) struct DiskDetail<'a> {
    path: &'a str,
    mount: &'a str,
    fs_type: Option<&'a str>,
    used: u64,
    total: u64,
    usage_percent: f64,
}

/// Preserve each mount of the same device. Zero-size unmounted filesystems
/// may be listed in a live snapshot but have no usage history.
pub(super) fn disk_details(disks: &[Disk]) -> Vec<DiskDetail<'_>> {
    fn visit<'a>(
        disks: &'a [Disk],
        seen: &mut BTreeSet<(&'a str, &'a str)>,
        result: &mut Vec<DiskDetail<'a>>,
    ) {
        for disk in disks {
            let listed = disk.size != 0
                || (disk.mount.is_empty()
                    && disk.children.is_empty()
                    && disk
                        .fs_type
                        .as_deref()
                        .is_some_and(|name| !name.ends_with("_member") && name != "crypto_LUKS"));
            if listed && disk.is_storage() && seen.insert((&disk.path, &disk.mount)) {
                result.push(DiskDetail {
                    path: &disk.path,
                    mount: &disk.mount,
                    fs_type: disk.fs_type.as_deref(),
                    used: disk.used.saturating_mul(1024),
                    total: disk.size.saturating_mul(1024),
                    usage_percent: percent(disk.used, disk.size),
                });
            }
            visit(&disk.children, seen, result);
        }
    }
    let mut result = Vec::new();
    visit(disks, &mut BTreeSet::new(), &mut result);
    result
}

pub(super) fn gpu_details(gpus: &[GpuItem]) -> Value {
    Value::Array(
        gpus.iter()
            .map(|gpu| {
                let memory = gpu.memory.as_ref();
                json!({
                    "id": gpu.id, "vendor": gpu.vendor, "name": gpu.name,
                    "usage_percent": gpu.utilization, "temperature": gpu.temperature,
                    "power": gpu.power, "fan_speed": gpu.fan_speed, "clock_speed": gpu.clock_speed,
                    "memory_used": memory.map(|m| m.used), "memory_total": memory.map(|m| m.total),
                    "memory_unit": memory.map(|m| &m.unit),
                    "processes": memory.map_or(&[][..], |m| &m.processes),
                })
            })
            .collect(),
    )
}

pub(super) fn readings(
    previous: &ServerStatus,
    now: &ServerStatus,
    elapsed: Duration,
    mounts: &[DiskDetail<'_>],
) -> Vec<(String, Reading)> {
    let mut result = Vec::new();
    if let Some(seconds) = counters::elapsed_seconds(elapsed) {
        let before: BTreeMap<_, _> = previous
            .net
            .iter()
            .map(|iface| (&iface.device, (iface.rx_bytes, iface.tx_bytes)))
            .collect();
        result.extend(now.net.iter().filter_map(|iface| {
            let &(rx, tx) = before.get(&iface.device)?;
            let rx = iface.rx_bytes.checked_sub(rx)? as f64 / seconds;
            let tx = iface.tx_bytes.checked_sub(tx)? as f64 / seconds;
            (rx.max(tx) >= INTERFACE_FLOOR_BPS).then(|| {
                (
                    iface.device.clone(),
                    Reading::Interface {
                        rx_bytes_per_sec: rx,
                        tx_bytes_per_sec: tx,
                    },
                )
            })
        }));
    }
    result.extend(
        now.temps
            .0
            .iter()
            .filter(|(_, value)| value.is_finite())
            .map(|(name, &celsius)| (name.clone(), Reading::Temperature { celsius })),
    );
    result.extend(now.gpus.iter().map(|gpu| {
        let usage_percent = gpu
            .utilization
            .filter(|value| (0.0..=100.0).contains(value));
        let memory_used_mib = gpu.memory.as_ref().and_then(|m| to_mib(m.used, &m.unit));
        let memory_total_mib = gpu.memory.as_ref().and_then(|m| to_mib(m.total, &m.unit));
        (
            gpu.id.clone(),
            Reading::Gpu {
                name: gpu.name.clone(),
                usage_percent,
                memory_used_mib,
                memory_total_mib,
            },
        )
    }));
    result.extend(
        mounts
            .iter()
            .filter(|mount| !mount.mount.is_empty() && mount.total > 0)
            .map(|mount| {
                (
                    mount.mount.to_owned(),
                    Reading::Mount {
                        used_bytes: mount.used,
                        total_bytes: mount.total,
                    },
                )
            }),
    );
    result
}

fn to_mib(value: i64, unit: &str) -> Option<u64> {
    let value = u64::try_from(value).ok()?;
    match unit.trim().to_ascii_lowercase().as_str() {
        "b" => Some(value / 1_048_576),
        "kb" | "kib" => Some(value / 1024),
        "mb" | "mib" => Some(value),
        "gb" | "gib" => value.checked_mul(1024),
        _ => None,
    }
}
