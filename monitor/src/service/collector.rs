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
use server_box_monitor::metrics::{Aggregate, Reading, StretchTracker};
use tokio::{
    sync::watch,
    time::{self, MissedTickBehavior},
};

use super::{LIVE_SAMPLE_MAX_AGE, history::History, velocity};

mod counters;
mod devices;

pub(super) struct Snapshot {
    pub taken: Instant,
    pub status: Value,
    pub metrics: Value,
    velocity: velocity::Sample,
}

struct Collection {
    snapshot: Snapshot,
    timestamp_ms: i64,
    aggregate: Aggregate,
    devices: Vec<(String, Reading)>,
}

#[derive(Default)]
struct Collector {
    native: NativeState,
    stretches: StretchTracker,
    previous: Option<(Instant, ServerStatus)>,
    rounds: u64,
}

pub(super) async fn run(
    output: watch::Sender<Option<Arc<Snapshot>>>,
    history: Arc<History>,
    velocity: Arc<velocity::Velocity>,
) {
    let mut collector = Collector::default();
    let mut interval = time::interval(Duration::from_secs(5));
    interval.set_missed_tick_behavior(MissedTickBehavior::Skip);
    loop {
        interval.tick().await;
        let history = history.clone();
        let sampled = tokio::task::spawn_blocking(move || {
            if collector.rounds.is_multiple_of(12)
                && let Err(error) = history.prune(Utc::now().timestamp_millis())
            {
                eprintln!("Monitor history cleanup failed: {error}");
            }
            let snapshot = match collector.sample() {
                Some(frame) => {
                    if let Err(error) = history.store(
                        &mut collector.stretches,
                        frame.timestamp_ms,
                        frame.aggregate,
                        frame.devices,
                    ) {
                        eprintln!("Monitor sample could not be saved: {error}");
                    }
                    Some(frame.snapshot)
                }
                None => {
                    collector.stretches.clear();
                    None
                }
            };
            (collector, snapshot)
        })
        .await;
        let Ok((state, snapshot)) = sampled else {
            return;
        };
        collector = state;
        if let Some(snapshot) = snapshot {
            velocity.record(snapshot.velocity);
            output.send_replace(Some(Arc::new(snapshot)));
        }
    }
}

impl Collector {
    fn sample(&mut self) -> Option<Collection> {
        if self.rounds.is_multiple_of(12) {
            sbm_native::refresh_block_devices(&mut self.native);
        }
        self.rounds = self.rounds.wrapping_add(1);
        let now = sbm_native::sample(&mut self.native, SystemType::Linux);
        let taken = Instant::now();
        let view = self.previous.as_ref().and_then(|(previous_at, previous)| {
            snapshot(previous, &now, taken, taken.duration_since(*previous_at))
        });
        self.previous = Some((taken, now));
        view
    }
}

fn snapshot(
    previous: &ServerStatus,
    now: &ServerStatus,
    taken: Instant,
    elapsed: Duration,
) -> Option<Collection> {
    let mem = now.mem.filter(|memory| memory.total != 0)?;
    let aggregate = now.cpu.iter().find(|core| core.id == "cpu")?;
    let cpu_usage = cpu_percent(previous, aggregate)?;
    let mut measured_cores = 0u32;
    let mut usage_sum = 0.0f32;
    let cores = now
        .cpu
        .iter()
        .filter(|core| core.id != "cpu")
        .map(|core| {
            let usage = cpu_percent(previous, core);
            if let Some(usage) = usage {
                measured_cores += 1;
                usage_sum += usage as f32;
            }
            json!({
                "used": core.total().saturating_sub(core.idle),
                "total": core.total(),
                "usage_percent": usage,
            })
        })
        .collect::<Vec<_>>();
    let cpu_usage_percent = (measured_cores > 0).then(|| usage_sum / measured_cores as f32);
    let at = Utc::now();
    let timestamp = at.to_rfc3339();
    let name = now.host.as_deref().unwrap_or("Monitor");
    let mem_total = mem.total.saturating_mul(1024);
    let mem_free = if mem.avail == 0 { mem.free } else { mem.avail };
    let mem_free = mem_free.min(mem.total).saturating_mul(1024);
    let mem_used = mem_total.saturating_sub(mem_free);
    let disk = disk_total(&now.disks, false);
    let disk_used = disk.used.saturating_mul(1024);
    let disk_size = disk.size.saturating_mul(1024);
    let disk_free = disk.avail.saturating_mul(1024);
    let disk_details = devices::disk_details(&now.disks);
    let network = counters::network(now);
    let previous_network = counters::network(previous);
    let network_bytes = counters::sum(&network);
    let network_rate = counters::rates(&previous_network, &network, elapsed);
    let [rx, tx] = network_bytes.unwrap_or_else(|| {
        network.values().fold([0u64; 2], |total, row| {
            [
                total[0].saturating_add(row[0]),
                total[1].saturating_add(row[1]),
            ]
        })
    });
    let diskio_counters = counters::diskio(now);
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
    let mut metrics = json!({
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
            "total": disk_size, "used": disk_used, "free": disk_free, "usage_percent": disk_usage,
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
    if !now.gpus.is_empty() {
        metrics["gpus"] = devices::gpu_details(&now.gpus);
    }
    if !now.batteries.is_empty() {
        metrics["batteries"] = json!(now.batteries);
    }
    let status = json!({
        "name": name,
        "cpu": format!("{cpu_usage:.1}%"),
        "memory": format!("{memory_usage:.1}% ({} / {})", bytes(mem_used), bytes(mem_total)),
        "disk": format!("{disk_usage:.1}% ({} / {})", bytes(disk_used), bytes(disk_size)),
        "network": format!("RX: {} / TX: {}", bytes(rx), bytes(tx)),
        "temperature": temperature.map(|value| format!("{value:.1}°C")),
        "timestamp": timestamp,
    });
    let aggregate = Aggregate {
        cpu_percent: cpu_usage,
        memory_percent: memory_usage,
        disk_percent: disk_usage,
        swap_percent: (swap_total != 0).then(|| percent(swap_used, swap_total)),
        temperature,
        battery_percent: now
            .batteries
            .first()
            .and_then(|battery| battery.percent)
            .filter(|value| (0..=100).contains(value))
            .map(|value| value as f64),
        network_bytes,
        network_rate,
        diskio_bytes: counters::sum(&diskio_counters),
        diskio_rate: counters::rates(&counters::diskio(previous), &diskio_counters, elapsed),
    };
    Some(Collection {
        snapshot: Snapshot {
            taken,
            status,
            metrics,
            velocity: velocity::Sample {
                taken,
                timestamp: at,
                network_rate,
                network_total: network_bytes,
                cpu_usage_percent,
                is_ready: cpu_usage_percent.is_some()
                    && network_bytes.is_some()
                    && counters::sum(&previous_network).is_some()
                    && !elapsed.is_zero()
                    && elapsed < LIVE_SAMPLE_MAX_AGE,
            },
        },
        timestamp_ms: at.timestamp_millis(),
        aggregate,
        devices: devices::readings(previous, now, elapsed, &disk_details),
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
