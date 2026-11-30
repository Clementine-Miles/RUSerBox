use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use chrono::Utc;
use sbm_native::NativeState;
use sbm_parser::{
    ServerStatus, SystemType,
    types::{CpuCore, disk_total},
};
use serde_json::{Value, json};
use tokio::{
    sync::watch,
    time::{self, MissedTickBehavior},
};

pub(super) struct Snapshot {
    pub taken: Instant,
    pub status: Value,
    pub metrics: Value,
}

#[derive(Default)]
struct Collector {
    native: NativeState,
    previous: Option<ServerStatus>,
    rounds: u64,
}

pub(super) async fn run(output: watch::Sender<Option<Arc<Snapshot>>>) {
    let mut collector = Collector::default();
    let mut interval = time::interval(Duration::from_secs(5));
    interval.set_missed_tick_behavior(MissedTickBehavior::Skip);
    loop {
        interval.tick().await;
        let sampled = tokio::task::spawn_blocking(move || {
            let snapshot = collector.sample();
            (collector, snapshot)
        })
        .await;
        let Ok((state, snapshot)) = sampled else {
            return;
        };
        collector = state;
        if let Some(snapshot) = snapshot {
            output.send_replace(Some(Arc::new(snapshot)));
        }
    }
}

impl Collector {
    fn sample(&mut self) -> Option<Snapshot> {
        if self.rounds.is_multiple_of(12) {
            sbm_native::refresh_block_devices(&mut self.native);
        }
        self.rounds = self.rounds.wrapping_add(1);
        let now = sbm_native::sample(&mut self.native, SystemType::Linux);
        let view = self
            .previous
            .as_ref()
            .and_then(|previous| snapshot(previous, &now));
        self.previous = Some(now);
        view
    }
}

fn snapshot(previous: &ServerStatus, now: &ServerStatus) -> Option<Snapshot> {
    let mem = now.mem.filter(|memory| memory.total != 0)?;
    let aggregate = now.cpu.iter().find(|core| core.id == "cpu")?;
    let cpu_usage = cpu_percent(previous, aggregate)?;
    let cores = now
        .cpu
        .iter()
        .filter(|core| core.id != "cpu")
        .map(|core| {
            json!({
                "used": core.total().saturating_sub(core.idle),
                "total": core.total(),
                "usage_percent": cpu_percent(previous, core),
            })
        })
        .collect::<Vec<_>>();
    let timestamp = Utc::now().to_rfc3339();
    let name = now.host.as_deref().unwrap_or("Monitor");
    let mem_total = mem.total.saturating_mul(1024);
    let mem_free = if mem.avail == 0 { mem.free } else { mem.avail };
    let mem_free = mem_free.min(mem.total).saturating_mul(1024);
    let mem_used = mem_total.saturating_sub(mem_free);
    let disk = disk_total(&now.disks, false);
    let disk_details = now
        .disks
        .iter()
        .map(|disk| {
            json!({
                "path": disk.path,
                "mount": disk.mount,
                "fs_type": disk.fs_type,
                "used": disk.used,
                "total": disk.size,
                "usage_percent": disk.used_percent,
            })
        })
        .collect::<Vec<_>>();
    let (rx, tx) = now.net.iter().filter(|iface| iface.device != "lo").fold(
        (0u64, 0u64),
        |(rx, tx), iface| {
            (
                rx.saturating_add(iface.rx_bytes),
                tx.saturating_add(iface.tx_bytes),
            )
        },
    );
    let ifaces = now
        .net
        .iter()
        .map(|iface| {
            json!({
                "name": iface.device,
                "rx_bytes": iface.rx_bytes,
                "tx_bytes": iface.tx_bytes,
                "rx_bytes_exact": iface.rx_bytes.to_string(),
                "tx_bytes_exact": iface.tx_bytes.to_string(),
            })
        })
        .collect::<Vec<_>>();
    let diskio = now
        .diskio
        .iter()
        .map(|disk| {
            json!({
                "dev": disk.dev,
                "sectors_read": disk.sectors_read,
                "sectors_write": disk.sectors_write,
                "sectors_read_exact": disk.sectors_read.to_string(),
                "sectors_write_exact": disk.sectors_write.to_string(),
            })
        })
        .collect::<Vec<_>>();
    let temperature = now.temps.first().filter(|value| value.is_finite());
    let temps = now
        .temps
        .0
        .iter()
        .filter(|(_, value)| value.is_finite())
        .map(|(device, value)| json!({"device": device, "value": value}))
        .collect::<Vec<_>>();
    let (swap_used, swap_total) = now.swap.map_or((0, 0), |swap| {
        (
            swap.total.saturating_sub(swap.free).saturating_mul(1024),
            swap.total.saturating_mul(1024),
        )
    });
    let memory_usage = percent(mem_used, mem_total);
    let disk_usage = percent(disk.used, disk.size);
    let metrics = json!({
        "timestamp": timestamp,
        "server_name": name,
        "cpu_usage": cpu_usage,
        "cpu_cores": cores,
        "memory": {
            "total": mem_total, "used": mem_used, "free": mem_free, "usage_percent": memory_usage,
        },
        "swap": {
            "total": swap_total, "used": swap_used, "usage_percent": percent(swap_used, swap_total),
        },
        "swap_areas": now.swap_areas,
        "disk": {
            "total": disk.size, "used": disk.used, "free": disk.avail, "usage_percent": disk_usage,
        },
        "disk_details": disk_details,
        "block_devices": now.block_devices,
        "network": {
            "rx_bytes": rx, "tx_bytes": tx,
            "rx_bytes_exact": rx.to_string(), "tx_bytes_exact": tx.to_string(),
        },
        "ifaces": ifaces,
        "diskio": diskio,
        "temperature": temperature,
        "temps": temps,
        "sys": now.sys,
        "os_id": now.os_id,
        "os_id_like": now.os_id_like,
        "uptime": now.uptime,
        "conn": now.conn,
        "ips": now.ips,
    });
    let status = json!({
        "name": name,
        "cpu": format!("{cpu_usage:.1}%"),
        "memory": format!("{memory_usage:.1}% ({} / {})", bytes(mem_used), bytes(mem_total)),
        "disk": format!("{disk_usage:.1}% ({} / {})", bytes(disk.used), bytes(disk.size)),
        "network": format!("RX: {} / TX: {}", bytes(rx), bytes(tx)),
        "temperature": temperature.map(|value| format!("{value:.1}°C")),
        "timestamp": timestamp,
    });
    Some(Snapshot {
        taken: Instant::now(),
        status,
        metrics,
    })
}

fn cpu_percent(previous: &ServerStatus, now: &CpuCore) -> Option<f64> {
    let before = previous.cpu.iter().find(|core| core.id == now.id)?;
    let total = now.total().checked_sub(before.total())?;
    let idle = now.idle.checked_sub(before.idle)?;
    let used = total.checked_sub(idle)?;
    (total != 0).then(|| percent(used, total))
}

fn percent(used: u64, total: u64) -> f64 {
    if total == 0 {
        0.0
    } else {
        used as f64 * 100.0 / total as f64
    }
}

fn bytes(bytes: u64) -> String {
    let mut value = bytes as f64;
    for unit in ["B", "KiB", "MiB", "GiB"] {
        if value < 1024.0 {
            return format!("{value:.1} {unit}");
        }
        value /= 1024.0;
    }
    format!("{value:.1} TiB")
}
