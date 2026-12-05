//! A Linux machine's block devices as `lsblk -J` reports them: disks,
//! partitions and what is built on them, with filesystems and mounts.
//!
//! Read-only filesystem information for the status page and the Monitor.
//! Storage management (partitioning, RAID, ZFS) was removed in Stage I.

use serde::{Deserialize, Serialize};
use serde_json::Value;

// -----------------------------------------------------------------------------
// Block devices
// -----------------------------------------------------------------------------

/// Every block device as a tree (disks, their partitions, what is built on
/// them), sizes in bytes; read by [`parse_lsblk`].
pub const LSBLK_COMMAND: &str = "lsblk -J -b -o NAME,PATH,TYPE,SIZE,MODEL,SERIAL,ROTA,TRAN,RM,RO,PARTTYPE,FSTYPE,LABEL,UUID,MOUNTPOINTS,FSSIZE,FSAVAIL,FSUSED";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockDevice {
    pub name: String,
    pub path: String,
    /// `disk`, `part`, `raid1`…, `lvm`, `crypt`, `loop`, `rom`.
    pub kind: String,
    pub size: u64,
    pub model: Option<String>,
    pub serial: Option<String>,
    pub rotational: bool,
    /// `sata`, `nvme`, `usb`…
    pub transport: Option<String>,
    pub removable: bool,
    pub read_only: bool,
    /// The partition table's type: a GPT GUID or an MBR `0x..` id.
    #[serde(default)]
    pub part_type: Option<String>,
    pub fstype: Option<String>,
    pub label: Option<String>,
    pub uuid: Option<String>,
    /// `[SWAP]` for swap.
    pub mountpoints: Vec<String>,
    /// A filesystem on it is mounted (swap is not).
    #[serde(default)]
    pub mounted: bool,
    /// It holds a filesystem one can mount and nothing mounts it: not swap,
    /// not a member of an array, pool or volume group ([`is_member_fs`]).
    #[serde(default)]
    pub mountable: bool,
    /// A mounted filesystem [`growable`] well smaller than the device (10%,
    /// and at least 256 MiB, past what the filesystem keeps for itself): the
    /// device grew under it.
    #[serde(default)]
    pub expandable: bool,
    /// The filesystem's size, mounted only: below the device's after the
    /// device grew, until the filesystem is expanded.
    #[serde(default)]
    pub fs_size: Option<u64>,
    pub available: Option<u64>,
    pub used: Option<u64>,
    pub children: Vec<BlockDevice>,
}

fn text(v: &Value) -> Option<String> {
    match v {
        Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_string()),
        _ => None,
    }
}

/// A number lsblk prints as a number or (older util-linux) as text.
fn number(v: &Value) -> Option<u64> {
    match v {
        Value::Number(n) => n.as_u64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

/// A flag lsblk prints as a boolean or as `0`/`1`.
fn flag(v: &Value) -> bool {
    match v {
        Value::Bool(b) => *b,
        Value::String(s) => s.trim() == "1",
        Value::Number(n) => n.as_u64() == Some(1),
        _ => false,
    }
}

fn device(v: &Value) -> Option<BlockDevice> {
    let name = text(&v["name"])?;
    // Older lsblk prints one `mountpoint`.
    let mountpoints: Vec<String> = match &v["mountpoints"] {
        Value::Array(items) => items.iter().filter_map(text).collect(),
        _ => text(&v["mountpoint"]).into_iter().collect(),
    };
    let fstype = text(&v["fstype"]);
    let mounted = mountpoints.iter().any(|m| m.starts_with('/'));
    let mountable = !mounted
        && fstype
            .as_deref()
            .is_some_and(|f| f != "swap" && !is_member_fs(f));
    let mut dev = BlockDevice {
        path: text(&v["path"]).unwrap_or_else(|| format!("/dev/{name}")),
        name,
        kind: text(&v["type"]).unwrap_or_default(),
        size: number(&v["size"]).unwrap_or(0),
        model: text(&v["model"]),
        serial: text(&v["serial"]),
        rotational: flag(&v["rota"]),
        transport: text(&v["tran"]),
        removable: flag(&v["rm"]),
        read_only: flag(&v["ro"]),
        part_type: text(&v["parttype"]).map(|t| t.to_ascii_lowercase()),
        fstype,
        label: text(&v["label"]),
        uuid: text(&v["uuid"]),
        mountpoints,
        mounted,
        mountable,
        expandable: false,
        fs_size: number(&v["fssize"]),
        available: number(&v["fsavail"]),
        used: number(&v["fsused"]),
        children: v["children"]
            .as_array()
            .map(|c| c.iter().filter_map(device).collect())
            .unwrap_or_default(),
    };
    dev.expandable = growable(&dev)
        && dev
            .fs_size
            .is_some_and(|fs| dev.size.saturating_sub(fs) > (dev.size / 10).max(256 << 20));
    Some(dev)
}

/// Reads [`LSBLK_COMMAND`]'s JSON; nothing when it is not that.
pub fn parse_lsblk(stdout: &str) -> Vec<BlockDevice> {
    serde_json::from_str::<Value>(stdout).map_or_else(|_| Vec::new(), |v| block_devices(&v))
}

/// The devices of any `lsblk -J` output, whichever columns it asked for: a
/// missing one reads as absent (the status command's, `commands::DISK`, has
/// no SERIAL, ROTA, RM, RO, PARTTYPE or LABEL).
pub fn block_devices(lsblk: &Value) -> Vec<BlockDevice> {
    lsblk["blockdevices"]
        .as_array()
        .map(|d| d.iter().filter_map(device).collect())
        .unwrap_or_default()
}

/// A filesystem signature that makes a device part of something else — an
/// LVM volume group, an md array, a LUKS container, a ZFS pool, a Ceph OSD —
/// whether or not `lsblk` lists what is built on it. Never mounted itself.
pub fn is_member_fs(fs_type: &str) -> bool {
    matches!(
        fs_type,
        "LVM2_member"
            | "linux_raid_member"
            | "crypto_LUKS"
            | "zfs_member"
            | "ceph_bluestore"
            | "bcache"
            | "drbd"
    )
}

impl BlockDevice {
    /// This device and everything under it.
    pub fn walk(&self) -> Vec<&BlockDevice> {
        let mut out = vec![self];
        for c in &self.children {
            out.extend(c.walk());
        }
        out
    }
}

/// [path] anywhere in [devices].
pub fn find<'a>(devices: &'a [BlockDevice], path: &str) -> Option<&'a BlockDevice> {
    devices
        .iter()
        .flat_map(BlockDevice::walk)
        .find(|d| d.path == path)
}
/// A mounted filesystem that can grow online: ext2/3/4, xfs, btrfs.
pub fn growable(dev: &BlockDevice) -> bool {
    dev.mountpoints.iter().any(|m| m.starts_with('/'))
        && matches!(
            dev.fstype.as_deref(),
            Some("ext2" | "ext3" | "ext4" | "xfs" | "btrfs")
        )
}
