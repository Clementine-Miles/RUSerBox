use std::{collections::BTreeMap, time::Duration};

use sbm_parser::ServerStatus;

pub(super) type Counters<'a> = BTreeMap<&'a str, [u64; 2]>;

pub(super) fn network(status: &ServerStatus) -> Counters<'_> {
    status
        .net
        .iter()
        .filter(|row| row.device != "lo")
        .map(|row| (row.device.as_str(), [row.rx_bytes, row.tx_bytes]))
        .collect()
}

pub(super) fn diskio(status: &ServerStatus) -> Counters<'_> {
    status
        .diskio
        .iter()
        .filter_map(|row| {
            let read = u64::try_from(row.sectors_read).ok()?.checked_mul(512)?;
            let write = u64::try_from(row.sectors_write).ok()?.checked_mul(512)?;
            Some((row.dev.as_str(), [read, write]))
        })
        .collect()
}

pub(super) fn sum(counters: &Counters<'_>) -> Option<[u64; 2]> {
    if counters.is_empty() {
        return None;
    }
    counters.values().try_fold([0u64; 2], |total, row| {
        Some([total[0].checked_add(row[0])?, total[1].checked_add(row[1])?])
    })
}

pub(super) fn rates(
    previous: &Counters<'_>,
    current: &Counters<'_>,
    elapsed: Duration,
) -> [Option<f64>; 2] {
    if current.is_empty() || previous.len() != current.len() {
        return [None, None];
    }
    let Some(seconds) = elapsed_seconds(elapsed) else {
        return [None, None];
    };
    std::array::from_fn(|which| {
        let delta = current.iter().try_fold(0u64, |sum, (&dev, now)| {
            let before = previous.get(dev)?;
            sum.checked_add(now[which].checked_sub(before[which])?)
        })?;
        Some(delta as f64 / seconds)
    })
}

pub(super) fn elapsed_seconds(elapsed: Duration) -> Option<f64> {
    (!elapsed.is_zero() && elapsed < Duration::from_secs(30)).then_some(elapsed.as_secs_f64())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rates_use_elapsed_time_and_distinguish_idle_from_reset_or_missing_devices() {
        let old = Counters::from([("eth0", [200, 0]), ("eth1", [20, 20])]);
        let current = Counters::from([("eth0", [450, 25]), ("eth1", [20, 20])]);
        let elapsed = Duration::from_millis(2500);
        assert_eq!(rates(&old, &current, elapsed), [Some(100.0), Some(10.0)]);
        assert_eq!(rates(&current, &current, elapsed), [Some(0.0); 2]);
        let reset = Counters::from([("eth0", [5, 25]), ("eth1", [20, 20])]);
        assert_eq!(rates(&old, &reset, elapsed), [None, Some(10.0)]);
        let gone = Counters::from([("eth1", [20, 20])]);
        assert_eq!(rates(&old, &gone, elapsed), [None; 2]);
        assert_eq!(rates(&old, &current, Duration::from_secs(60)), [None; 2]);
    }
}
