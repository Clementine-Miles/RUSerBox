//! Linux host metrics for the Monitor's local collection path. This collector
//! reads the same data that the SSH status script passes to `sbm_parser` and
//! returns the shared `ServerStatus` type. The caller owns sampling state and
//! must derive rates from successive raw counters and actual elapsed time.
//!
//! Recovered from the historical Monitor at
//! `dfb7bede78cda1cff9923e24f309d41b171aead3`.

#![cfg(target_os = "linux")]

use sbm_parser::types::{BlockDevice, GpuMemProcess};
use sbm_parser::{ServerStatus, SystemType};

mod linux;

/// Block-device inventory to reuse across samples. A sampling worker owns its
/// state and refreshes the inventory at a slower cadence than the counters.
#[derive(Default)]
pub struct NativeState {
    block_devices: String,
    device_tree: Vec<BlockDevice>,
}

impl NativeState {
    pub fn new() -> Self {
        Self::default()
    }
}

/// Sample the Linux host. Fields outside this collector's scope, such as
/// batteries and GPU metrics, retain their shared type's defaults.
pub fn sample(state: &mut NativeState, system: SystemType) -> ServerStatus {
    match system {
        SystemType::Linux => linux::sample(&state.block_devices, &state.device_tree),
        _ => ServerStatus::default(),
    }
}

/// Find the WSL2 processes holding its GPU device. The OS does not expose a
/// per-process memory figure through this path.
pub fn wsl_gpu_processes() -> Vec<GpuMemProcess> {
    if linux::wsl() {
        return linux::dxg_processes();
    }
    Vec::new()
}

/// Refresh the device hierarchy and filesystem metadata used by subsequent
/// samples. Filesystem usage is collected independently on each sample.
pub fn refresh_block_devices(state: &mut NativeState) {
    state.block_devices = linux::block_devices();
    state.device_tree = sbm_parser::linux::parse_block_devices(&state.block_devices);
}

/// Total physical memory in bytes, when available.
pub fn total_memory() -> Option<u64> {
    linux::total_memory()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sample_exposes_the_shared_status_with_cached_devices() {
        let mut state = NativeState::new();
        refresh_block_devices(&mut state);
        let status = sample(&mut state, SystemType::Linux);
        assert!(!status.cpu.is_empty());
        assert!(status.mem.is_some());
        assert_eq!(status.block_devices, state.device_tree);
    }

    #[test]
    fn total_memory_is_plausible_or_absent() {
        if let Some(total) = total_memory() {
            assert!(total >= 64 * 1024 * 1024);
        }
    }
}
