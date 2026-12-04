use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use chrono::Utc;
use ruserbox_protocol::metrics::{
    CpuReading, DiskIoCounters, InterfaceReading, LiveMetrics, NetworkCounters, StatusSummary,
    TemperatureReading, Usage,
};
use sbm_native::NativeState;
use sbm_parser::{
    ServerStatus, SystemType,
    types::{BlockDevice, Conn, CpuCore, SwapArea, disk_total},
};
use serde::Serialize;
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
    pub status: StatusSummary,
    pub metrics: CollectedMetrics,
    velocity: velocity::Sample,
}

#[derive(Serialize)]
pub(super) struct CollectedMetrics {
    #[serde(flatten)]
    readings: LiveMetrics,
    swap_areas: Vec<SwapArea>,
    block_devices: Vec<BlockDevice>,
    os_id: Option<String>,
    os_id_like: Vec<String>,
    conn: Option<Conn>,
    ips: Vec<String>,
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
            CpuReading {
                used: core.total().saturating_sub(core.idle),
                total: core.total(),
                usage_percent: usage,
            }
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
        .map(|iface| InterfaceReading {
            name: iface.device.clone(),
            counters: NetworkCounters::new(iface.rx_bytes, iface.tx_bytes),
        })
        .collect::<Vec<_>>();
    let diskio = now
        .diskio
        .iter()
        .map(|disk| DiskIoCounters {
            dev: disk.dev.clone(),
            sectors_read: disk.sectors_read,
            sectors_write: disk.sectors_write,
            sectors_read_exact: disk.sectors_read.to_string(),
            sectors_write_exact: disk.sectors_write.to_string(),
        })
        .collect::<Vec<_>>();
    let temperature = now.temps.first().filter(|value| value.is_finite());
    let temps = now
        .temps
        .0
        .iter()
        .filter(|(_, value)| value.is_finite())
        .map(|(device, &value)| TemperatureReading {
            device: device.clone(),
            value,
        })
        .collect::<Vec<_>>();
    let (swap_used, swap_total) = now.swap.map_or((0, 0), |swap| {
        (
            swap.total.saturating_sub(swap.free).saturating_mul(1024),
            swap.total.saturating_mul(1024),
        )
    });
    let memory_usage = percent(mem_used, mem_total);
    let disk_usage = percent(disk.used, disk.size);
    let device_readings = devices::readings(previous, now, elapsed, &disk_details);
    let metrics = CollectedMetrics {
        readings: LiveMetrics {
            timestamp: timestamp.clone(),
            server_name: name.to_owned(),
            cpu_usage,
            cpu_cores: cores,
            memory: Usage {
                total: mem_total,
                used: mem_used,
                free: Some(mem_free),
                usage_percent: memory_usage,
            },
            swap: Usage {
                total: swap_total,
                used: swap_used,
                free: None,
                usage_percent: percent(swap_used, swap_total),
            },
            disk: Usage {
                total: disk_size,
                used: disk_used,
                free: Some(disk_free),
                usage_percent: disk_usage,
            },
            disk_details,
            network: NetworkCounters::new(rx, tx),
            ifaces,
            diskio,
            temperature,
            temps,
            sys: now.sys.clone(),
            uptime: now.uptime.clone(),
            gpus: (!now.gpus.is_empty()).then(|| devices::gpu_details(&now.gpus)),
            batteries: (!now.batteries.is_empty())
                .then(|| devices::battery_details(&now.batteries)),
        },
        swap_areas: now.swap_areas.clone(),
        block_devices: now.block_devices.clone(),
        os_id: now.os_id.clone(),
        os_id_like: now.os_id_like.clone(),
        conn: now.conn,
        ips: now.ips.clone(),
    };
    let status = StatusSummary {
        name: name.to_owned(),
        cpu: format!("{cpu_usage:.1}%"),
        memory: format!(
            "{memory_usage:.1}% ({} / {})",
            bytes(mem_used),
            bytes(mem_total)
        ),
        disk: format!(
            "{disk_usage:.1}% ({} / {})",
            bytes(disk_used),
            bytes(disk_size)
        ),
        network: format!("RX: {} / TX: {}", bytes(rx), bytes(tx)),
        temperature: temperature.map(|value| format!("{value:.1}°C")),
        timestamp,
    };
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
        devices: device_readings,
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
