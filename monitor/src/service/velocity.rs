use std::{collections::VecDeque, sync::Mutex, time::Instant};

use chrono::{DateTime, SecondsFormat, Utc};
use serde::Serialize;

use super::LIVE_SAMPLE_MAX_AGE;

const CAPACITY: usize = 1000;

#[derive(Clone, Copy)]
pub(super) struct Sample {
    pub taken: Instant,
    pub timestamp: DateTime<Utc>,
    pub network_rate: [Option<f64>; 2],
    pub network_total: Option<[u64; 2]>,
    pub cpu_usage_percent: Option<f32>,
    pub is_ready: bool,
}

#[derive(Default)]
pub(super) struct Velocity {
    samples: Mutex<VecDeque<Sample>>,
}

impl Velocity {
    pub fn record(&self, sample: Sample) {
        let mut samples = self
            .samples
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if samples.len() == CAPACITY {
            samples.pop_front();
        }
        samples.push_back(sample);
    }

    pub fn current(&self) -> Current {
        let last = self
            .samples
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .back()
            .copied();
        let last = last.filter(|sample| sample.taken.elapsed() < LIVE_SAMPLE_MAX_AGE);
        let [rx_speed, tx_speed] = last.map_or([None; 2], |sample| sample.network_rate);
        let totals = last.and_then(|sample| sample.network_total);
        Current {
            timestamp: timestamp(Utc::now()),
            network: Network {
                rx_speed,
                tx_speed,
                rx_speed_formatted: rx_speed.map(format_speed),
                tx_speed_formatted: tx_speed.map(format_speed),
                rx_total: totals.map(|[rx, _]| rx),
                tx_total: totals.map(|[_, tx]| tx),
            },
            cpu_usage_percent: last.and_then(|sample| sample.cpu_usage_percent),
            is_ready: last.is_some_and(|sample| sample.is_ready),
        }
    }

    pub fn history(&self, query: &str) -> Vec<Point> {
        let limit = query
            .split('&')
            .find_map(|part| part.strip_prefix("limit="))
            .and_then(|raw| raw.parse::<u64>().ok())
            .unwrap_or(CAPACITY as u64)
            .min(CAPACITY as u64) as usize;
        let samples = self
            .samples
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        samples
            .iter()
            .skip(samples.len().saturating_sub(limit))
            .map(|sample| Point {
                timestamp: timestamp(sample.timestamp),
                network_rx_speed: sample.network_rate[0],
                network_tx_speed: sample.network_rate[1],
                cpu_usage_percent: sample.cpu_usage_percent,
            })
            .collect()
    }
}

#[derive(Serialize)]
pub(super) struct Current {
    timestamp: String,
    network: Network,
    cpu_usage_percent: Option<f32>,
    is_ready: bool,
}

#[derive(Serialize)]
struct Network {
    rx_speed: Option<f64>,
    tx_speed: Option<f64>,
    rx_speed_formatted: Option<String>,
    tx_speed_formatted: Option<String>,
    rx_total: Option<u64>,
    tx_total: Option<u64>,
}

#[derive(Serialize)]
pub(super) struct Point {
    timestamp: String,
    network_rx_speed: Option<f64>,
    network_tx_speed: Option<f64>,
    cpu_usage_percent: Option<f32>,
}

fn timestamp(value: DateTime<Utc>) -> String {
    value.to_rfc3339_opts(SecondsFormat::AutoSi, true)
}

fn format_speed(value: f64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = KIB * KIB;
    const GIB: f64 = KIB * MIB;
    let (scale, unit) = if value >= GIB {
        (GIB, "GB/s")
    } else if value >= MIB {
        (MIB, "MB/s")
    } else if value >= KIB {
        (KIB, "KB/s")
    } else {
        (1.0, "B/s")
    };
    format!("{:.2} {unit}", value / scale)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(taken: Instant, seconds: i64) -> Sample {
        Sample {
            taken,
            timestamp: DateTime::from_timestamp(seconds, 0).unwrap(),
            network_rate: [None, Some(0.0)],
            network_total: Some([(1 << 54) + 1, 0]),
            cpu_usage_percent: Some(19.5),
            is_ready: true,
        }
    }

    #[test]
    fn live_response_distinguishes_idle_missing_and_stale_readings() {
        let velocity = Velocity::default();
        assert!(!velocity.current().is_ready);
        let now = Instant::now();
        velocity.record(entry(now - LIVE_SAMPLE_MAX_AGE, 1));
        assert!(!velocity.current().is_ready);
        assert!(velocity.current().network.tx_speed.is_none());
        assert_eq!(velocity.history("").len(), 1);
        velocity.record(entry(now, 2));
        let sample = velocity.current();
        assert!(sample.is_ready);
        assert!(sample.network.rx_speed.is_none());
        assert_eq!(sample.network.tx_speed, Some(0.0));
        assert_eq!(
            sample.network.tx_speed_formatted.as_deref(),
            Some("0.00 B/s")
        );
        assert_eq!(sample.network.rx_total, Some((1 << 54) + 1));
    }

    #[test]
    fn velocity_history_keeps_the_latest_thousand_cycles_and_honors_last_n() {
        let velocity = Velocity::default();
        let now = Instant::now();
        for sequence in 0..CAPACITY as i64 + 2 {
            velocity.record(entry(now, sequence));
        }
        let full = velocity.history("limit=9999999999999999999");
        assert_eq!(full.len(), CAPACITY);
        assert_eq!(full[0].timestamp, "1970-01-01T00:00:02Z");
        let last = velocity.history("unused=true&limit=1");
        assert_eq!(last.len(), 1);
        assert_eq!(last[0].timestamp, full.last().unwrap().timestamp);
        assert!(velocity.history("limit=0").is_empty());
        assert_eq!(velocity.history("limit=invalid").len(), CAPACITY);
    }
}
