//! libvirt guests through remote `virsh`: the scripts, their parsers and the
//! guest model the app draws.
//!
//! Pure, no I/O. The caller runs a script with `sh -c` over SSH and hands the
//! output back. Each script sets `LC_ALL=C`, prints the shared section markers
//! ([`script::cmd_marker`]) and ends every `virsh` call's section with
//! `SbVirtRc=<exit status>`, so a failed call is told apart from one that
//! printed nothing. Every `virsh` reads `/dev/null` so it cannot consume the
//! rest of a script fed on stdin.
//!
//! States come from `domstats --raw --state`, which reports `virDomainState`
//! and its reason as integers: locale-free, and more precise than
//! `domstate`'s text. Guests are identified by UUID, which survives renames;
//! `list --uuid --name` joins UUIDs to the names `domstats` prints.
//!
//! The connection URI is explicit. The app uses [`SYSTEM_URI`]; the tests use
//! libvirt's built-in `test:///default` driver, which is real libvirt code
//! with an in-memory hypervisor and needs no daemon.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::script::{self, shell_quote_unix};

/// The system QEMU connection: the guests a server manager is looking for.
/// Session guests (`qemu:///session`) are per user.
pub const SYSTEM_URI: &str = "qemu:///system";

/// Last line of every `virsh` call's section: the call's exit status.
pub const RC_PREFIX: &str = "SbVirtRc=";

pub const KEY_MISSING: &str = "virt.missing";
pub const KEY_VERSION: &str = "virt.version";
pub const KEY_CONTAINER: &str = "virt.container";
pub const KEY_LIST: &str = "virt.list";
pub const KEY_AUTOSTART: &str = "virt.autostart";
pub const KEY_PERSISTENT: &str = "virt.persistent";
pub const KEY_STATS: &str = "virt.stats";
pub const KEY_ACTION: &str = "virt.action";

/// `domstats` groups the overview asks for: state, vCPU counts and memory.
/// `--nowait` skips a domain whose stats would wait on a running job.
const DOMSTATS_ARGS: &str = "domstats --raw --nowait --state --balloon --vcpu";

/// libvirt's `VIR_DOMAIN_CRASHED`: stopped, with the QEMU process kept by
/// `on_crash=preserve`.
pub const STATE_CRASHED: i32 = 6;
/// libvirt's `VIR_DOMAIN_PMSUSPENDED`: paused, and not woken by `resume`.
pub const STATE_PMSUSPENDED: i32 = 7;

// ---------------------------------------------------------------------------
// Scripts
// ---------------------------------------------------------------------------

/// Shared preamble: C locale, the missing-`virsh` section, and `V`, which runs
/// one `virsh` call against `uri` and appends its exit status.
fn prelude(uri: &str) -> String {
    format!(
        "export LC_ALL=C\n\
         if ! command -v virsh >/dev/null 2>&1; then echo '{missing}'; exit 0; fi\n\
         V() {{ virsh --connect {uri} -q \"$@\" </dev/null 2>&1; printf '\\n{rc}%s\\n' \"$?\"; }}\n",
        missing = script::cmd_marker(KEY_MISSING),
        uri = shell_quote_unix(uri),
        rc = RC_PREFIX,
    )
}

fn section(key: &str, virsh_args: &str) -> String {
    format!("echo '{}'\nV {virsh_args}\n", script::cmd_marker(key))
}

/// Whether `virsh` is installed and answers, and whether this machine is
/// itself a container. Parse with [`parse_probe`].
///
/// `root` prefixes every file the container checks read. It is empty in
/// production; tests point it at a directory they control, so the result
/// never depends on the machine the tests run on. The checks need no root:
/// `systemd-detect-virt -c`, `/run/systemd/container`, OpenRC's `openrc --sys`,
/// PID 1's environment where readable, and the Docker and Podman marker files.
pub fn probe_script(uri: &str, root: &str) -> String {
    let root = shell_quote_unix(root);
    let mut s = format!(
        "export LC_ALL=C\n\
         R={root}\n\
         echo '{container}'\n\
         if [ -z \"$R\" ]; then systemd-detect-virt -c 2>/dev/null </dev/null; fi\n\
         cat \"$R/run/systemd/container\" 2>/dev/null; echo\n\
         if [ -z \"$R\" ] && command -v openrc >/dev/null 2>&1; then openrc --sys 2>/dev/null </dev/null; fi\n\
         {{ tr '\\0' '\\n' <\"$R/proc/1/environ\"; }} 2>/dev/null | sed -n 's/^container=//p'\n\
         [ -f \"$R/.dockerenv\" ] && echo docker\n\
         [ -f \"$R/run/.containerenv\" ] && echo podman\n",
        container = script::cmd_marker(KEY_CONTAINER),
    );
    s.push_str(&prelude(uri));
    s.push_str(&section(KEY_VERSION, "version"));
    s
}

/// One round trip for the guest list: version, domains with UUIDs, the
/// autostart and persistent sets, and `domstats`. Five `virsh` calls however
/// many guests there are. Parse with [`parse_overview`].
pub fn overview_script(uri: &str) -> String {
    let mut s = prelude(uri);
    s.push_str(&section(KEY_VERSION, "version"));
    s.push_str(&section(KEY_LIST, "list --all --uuid --name"));
    s.push_str(&section(KEY_AUTOSTART, "list --all --uuid --autostart"));
    s.push_str(&section(KEY_PERSISTENT, "list --all --uuid --persistent"));
    // `--vcpu` prints every vCPU's own counters too; only the totals are kept.
    s.push_str(&format!(
        "echo '{}'\nV {DOMSTATS_ARGS} | grep -v '^ *vcpu\\.[0-9]'\n",
        script::cmd_marker(KEY_STATS)
    ));
    s
}

/// `--domain <quoted>`: the flag keeps a name starting with `-` from being
/// read as an option, the quoting keeps any name one literal argument.
fn domain_arg(domain: &str) -> String {
    format!("--domain {}", shell_quote_unix(domain))
}

/// One `virsh` lifecycle command.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VirtAction {
    Start,
    /// ACPI shutdown request; the guest may ignore it.
    Shutdown,
    /// ACPI reboot request.
    Reboot,
    /// `virsh destroy`: stops the QEMU process at once.
    ForceStop,
    /// Pause the vCPUs; memory stays allocated.
    Suspend,
    /// Resume a paused domain. Does not wake a `pmsuspended` one.
    Resume,
}

impl VirtAction {
    pub fn virsh_command(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Shutdown => "shutdown",
            Self::Reboot => "reboot",
            Self::ForceStop => "destroy",
            Self::Suspend => "suspend",
            Self::Resume => "resume",
        }
    }
}

/// The script running one lifecycle command on a domain (UUID preferred).
/// Parse with [`parse_action`].
pub fn action_script(uri: &str, action: VirtAction, domain: &str) -> String {
    let mut s = prelude(uri);
    s.push_str(&section(
        KEY_ACTION,
        &format!("{} {}", action.virsh_command(), domain_arg(domain)),
    ));
    s
}

/// An interactive serial console, for a terminal session (it needs a PTY).
/// Single-quoted arguments only, which POSIX shells and fish read alike.
pub fn console_command(uri: &str, domain: &str) -> String {
    format!(
        "virsh --connect {} console --force {}",
        shell_quote_unix(uri),
        domain_arg(domain)
    )
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/// Why a `virsh` call failed, classified so the caller can say what to do.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum VirtError {
    /// `virsh` is not on `PATH`.
    NotInstalled,
    /// The daemon refused this account: socket permissions, polkit or ACL.
    PermissionDenied { message: String },
    /// The daemon could not be reached: not running, socket missing.
    ConnectFailed { message: String },
    /// The domain does not exist (any more).
    DomainNotFound { message: String },
    /// The domain's state does not allow the operation.
    InvalidState { message: String },
    /// Any other `virsh` failure, with its error text.
    Command { message: String },
    /// Output that is not what the script prints: truncated, or a section
    /// missing.
    Malformed { message: String },
}

impl std::fmt::Display for VirtError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotInstalled => f.write_str("virsh not found"),
            Self::PermissionDenied { message }
            | Self::ConnectFailed { message }
            | Self::DomainNotFound { message }
            | Self::InvalidState { message }
            | Self::Command { message }
            | Self::Malformed { message } => f.write_str(message),
        }
    }
}

impl std::error::Error for VirtError {}

/// Classify `virsh` error text. Permission is checked first: a refused
/// connection prints `failed to connect to the hypervisor` and the reason on
/// the next line, and the reason decides whether elevated access helps.
pub fn classify_error(text: &str) -> VirtError {
    let errors: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter_map(|line| line.strip_prefix("error:").map(str::trim))
        .filter(|line| !line.is_empty())
        .collect();
    let message = if errors.is_empty() {
        text.trim().to_string()
    } else {
        errors.join("\n")
    };
    let lower = message.to_ascii_lowercase();
    let has = |needles: &[&str]| needles.iter().any(|needle| lower.contains(needle));
    if has(&[
        "permission denied",
        "authentication unavailable",
        "authentication failed",
        "access denied",
        "not authorized",
        "operation not permitted",
        "polkit",
    ]) {
        VirtError::PermissionDenied { message }
    } else if has(&[
        "failed to connect",
        "no such file or directory",
        "connection refused",
        "cannot recv data",
        "unable to connect",
    ]) {
        VirtError::ConnectFailed { message }
    } else if has(&[
        "failed to get domain",
        "domain not found",
        "no domain with matching",
    ]) {
        VirtError::DomainNotFound { message }
    } else if has(&[
        "requested operation is not valid",
        "domain is not running",
        "domain is already running",
        "is already active",
        "not paused",
    ]) {
        VirtError::InvalidState { message }
    } else {
        VirtError::Command { message }
    }
}

// ---------------------------------------------------------------------------
// Sections
// ---------------------------------------------------------------------------

/// One `virsh` call's section: its output and exit status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    pub body: String,
    /// `None` when the status line is missing: the output was cut off.
    pub rc: Option<i32>,
}

impl Section {
    pub fn parse(raw: &str) -> Self {
        let trimmed = raw.trim_end();
        let (head, last) = match trimmed.rfind('\n') {
            Some(at) => (&trimmed[..at], &trimmed[at + 1..]),
            None => ("", trimmed),
        };
        match last
            .trim()
            .strip_prefix(RC_PREFIX)
            .and_then(|rc| rc.trim().parse().ok())
        {
            Some(rc) => Self {
                body: head.to_string(),
                rc: Some(rc),
            },
            None => Self {
                body: raw.to_string(),
                rc: None,
            },
        }
    }

    /// The body when the call succeeded, the classified error otherwise.
    pub fn ok(&self) -> Result<&str, VirtError> {
        match self.rc {
            Some(0) => Ok(&self.body),
            Some(_) => Err(classify_error(&self.body)),
            None => Err(VirtError::Malformed {
                message: format!("virsh output was cut off: {}", self.body.trim()),
            }),
        }
    }
}

fn sections(raw: &str) -> Result<Vec<(String, Section)>, VirtError> {
    let segments = script::parse_script_segments(raw);
    if segments.iter().any(|(key, _)| key == KEY_MISSING) {
        return Err(VirtError::NotInstalled);
    }
    Ok(segments
        .into_iter()
        .map(|(key, body)| (key, Section::parse(&body)))
        .collect())
}

fn take<'a>(
    sections: &'a [(String, Section)],
    key: &str,
    raw: &str,
) -> Result<&'a Section, VirtError> {
    sections
        .iter()
        .find(|(name, _)| name == key)
        .map(|(_, section)| section)
        .ok_or_else(|| {
            // No section at all is usually the shell itself failing, and its
            // own message is the useful part.
            let text = raw.trim();
            if text.is_empty() {
                VirtError::Malformed {
                    message: format!("no {key} section in output"),
                }
            } else {
                match classify_error(text) {
                    VirtError::Command { message } => VirtError::Malformed { message },
                    other => other,
                }
            }
        })
}

// ---------------------------------------------------------------------------
// Parsed records
// ---------------------------------------------------------------------------

/// libvirt's name for a state reason, as `virsh domstate --reason` prints it.
/// `unknown` for a code this build does not know.
pub fn reason_name(state: i32, reason: i32) -> &'static str {
    const RUNNING: &[&str] = &[
        "unknown",
        "booted",
        "migrated",
        "restored",
        "from_snapshot",
        "unpaused",
        "migration_canceled",
        "save_canceled",
        "wakeup",
        "crashed",
        "postcopy",
        "postcopy_failed",
    ];
    const PAUSED: &[&str] = &[
        "unknown",
        "user",
        "migration",
        "save",
        "dump",
        "ioerror",
        "watchdog",
        "from_snapshot",
        "shutting_down",
        "snapshot",
        "crashed",
        "starting_up",
        "postcopy",
        "postcopy_failed",
        "api_error",
    ];
    const SHUTDOWN: &[&str] = &["unknown", "user"];
    const SHUTOFF: &[&str] = &[
        "unknown",
        "shutdown",
        "destroyed",
        "crashed",
        "migrated",
        "saved",
        "failed",
        "from_snapshot",
        "daemon",
    ];
    const CRASHED: &[&str] = &["unknown", "panicked"];
    let table: &[&str] = match state {
        1 => RUNNING,
        3 => PAUSED,
        4 => SHUTDOWN,
        5 => SHUTOFF,
        6 => CRASHED,
        _ => &[],
    };
    usize::try_from(reason)
        .ok()
        .and_then(|index| table.get(index))
        .copied()
        .unwrap_or("unknown")
}

/// `virsh version`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VirtVersion {
    /// `Using library: libvirt X`
    pub libvirt: Option<String>,
    /// `Running hypervisor: <name> X`, e.g. `QEMU`.
    pub hypervisor: Option<String>,
    pub hypervisor_version: Option<String>,
}

pub fn parse_version(raw: &str) -> Option<VirtVersion> {
    let mut version = VirtVersion::default();
    for line in raw.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let mut words = value.split_whitespace();
        match key.trim() {
            "Using library" => version.libvirt = words.nth(1).map(str::to_string),
            "Running hypervisor" => {
                let parts: Vec<&str> = words.collect();
                if let Some((number, name)) = parts.split_last() {
                    version.hypervisor_version = Some((*number).to_string());
                    if !name.is_empty() {
                        version.hypervisor = Some(name.join(" "));
                    }
                }
            }
            _ => {}
        }
    }
    (version != VirtVersion::default()).then_some(version)
}

fn is_uuid(value: &str) -> bool {
    value.len() == 36
        && value.bytes().enumerate().all(|(index, byte)| match index {
            8 | 13 | 18 | 23 => byte == b'-',
            _ => byte.is_ascii_hexdigit(),
        })
}

/// `list --uuid --name`: `(uuid, name)` in order. libvirt < 7.0 right-padded
/// the name, so it is everything after the separating space.
pub fn parse_uuid_names(raw: &str) -> Vec<(String, String)> {
    raw.lines()
        .filter_map(|line| {
            let line = line.strip_suffix('\r').unwrap_or(line);
            let uuid = line.get(..36)?;
            if !is_uuid(uuid) {
                return None;
            }
            let name = line[36..].strip_prefix(' ')?;
            (!name.trim().is_empty()).then(|| (uuid.to_ascii_lowercase(), name.to_string()))
        })
        .collect()
}

/// `list --uuid`: one UUID per line.
pub fn parse_uuids(raw: &str) -> Vec<String> {
    raw.lines()
        .map(str::trim)
        .filter(|line| is_uuid(line))
        .map(str::to_ascii_lowercase)
        .collect()
}

/// One `Domain: '<name>'` record of `domstats --raw`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VirtStatsRecord {
    pub name: String,
    pub state_code: Option<i32>,
    pub reason_code: Option<i32>,
    pub vcpu_current: Option<u32>,
    pub vcpu_max: Option<u32>,
    /// KiB
    pub mem_current_kib: Option<u64>,
    /// KiB
    pub mem_max_kib: Option<u64>,
}

pub fn parse_domstats(raw: &str) -> Vec<VirtStatsRecord> {
    let mut records: Vec<VirtStatsRecord> = Vec::new();
    for line in raw.lines() {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if let Some(rest) = line.strip_prefix("Domain: '") {
            // The name is printed unescaped; only the last quote closes it.
            let name = rest.strip_suffix('\'').unwrap_or(rest);
            records.push(VirtStatsRecord {
                name: name.to_string(),
                ..Default::default()
            });
            continue;
        }
        let Some(record) = records.last_mut() else {
            continue;
        };
        let Some((key, value)) = line.trim().split_once('=') else {
            continue;
        };
        let value = value.trim();
        match key {
            "state.state" => record.state_code = value.parse().ok(),
            "state.reason" => record.reason_code = value.parse().ok(),
            "balloon.current" => record.mem_current_kib = value.parse().ok(),
            "balloon.maximum" => record.mem_max_kib = value.parse().ok(),
            "vcpu.current" => record.vcpu_current = value.parse().ok(),
            "vcpu.maximum" => record.vcpu_max = value.parse().ok(),
            _ => {}
        }
    }
    records
}

/// One domain of the overview, as libvirt reported it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VirtDomain {
    pub uuid: String,
    pub name: String,
    /// Raw `virDomainState`; -1 when `domstats` did not report the domain.
    pub state_code: i32,
    pub reason_code: i32,
    pub autostart: bool,
    /// Defined (survives shutdown), as opposed to transient.
    pub persistent: bool,
    pub vcpu_current: Option<u32>,
    pub vcpu_max: Option<u32>,
    pub mem_current_kib: Option<u64>,
    pub mem_max_kib: Option<u64>,
}

/// What [`overview_script`] yields.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VirtOverview {
    /// `None` when `virsh version` failed while the listing did not.
    pub version: Option<VirtVersion>,
    pub domains: Vec<VirtDomain>,
}

pub fn parse_overview(raw: &str) -> Result<VirtOverview, VirtError> {
    let sections = sections(raw)?;
    let list = parse_uuid_names(take(&sections, KEY_LIST, raw)?.ok()?);
    let autostart = parse_uuids(take(&sections, KEY_AUTOSTART, raw)?.ok()?);
    let persistent = parse_uuids(take(&sections, KEY_PERSISTENT, raw)?.ok()?);
    let stats = parse_domstats(take(&sections, KEY_STATS, raw)?.ok()?);
    let version = sections
        .iter()
        .find(|(key, _)| key == KEY_VERSION)
        .and_then(|(_, section)| section.ok().ok())
        .and_then(parse_version);
    let domains = list
        .into_iter()
        .map(|(uuid, listed)| {
            let record = stats
                .iter()
                .find(|record| record.name == listed)
                .or_else(|| {
                    stats
                        .iter()
                        .find(|record| record.name.trim_end() == listed.trim_end())
                });
            let (state_code, reason_code) = record
                .and_then(|record| Some((record.state_code?, record.reason_code.unwrap_or(0))))
                .unwrap_or((-1, 0));
            VirtDomain {
                autostart: autostart.contains(&uuid),
                persistent: persistent.contains(&uuid),
                name: record.map_or_else(
                    || listed.trim_end().to_string(),
                    |record| record.name.clone(),
                ),
                uuid,
                state_code,
                reason_code,
                vcpu_current: record.and_then(|record| record.vcpu_current),
                vcpu_max: record.and_then(|record| record.vcpu_max),
                mem_current_kib: record.and_then(|record| record.mem_current_kib),
                mem_max_kib: record.and_then(|record| record.mem_max_kib),
            }
        })
        .collect();
    Ok(VirtOverview { version, domains })
}

/// [`action_script`]'s output.
pub fn parse_action(raw: &str) -> Result<(), VirtError> {
    let sections = sections(raw)?;
    take(&sections, KEY_ACTION, raw)?.ok().map(|_| ())
}

/// Container kinds [`parse_probe`] recognizes, as the various checks print
/// them.
const CONTAINER_KINDS: &[&str] = &[
    "lxc",
    "lxc-libvirt",
    "docker",
    "podman",
    "openvz",
    "systemd-nspawn",
    "rkt",
    "wsl",
    "proot",
    "container-other",
];

/// What [`probe_script`] found.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VirtHostProbe {
    /// The container this machine runs in, when it is one.
    pub container: Option<String>,
    /// `virsh version`, when `virsh` is installed and answered.
    pub libvirt: Option<VirtVersion>,
}

/// `Err` only when libvirt is there and refused or could not be reached; no
/// `virsh` is `Ok` with [`VirtHostProbe::libvirt`] unset.
pub fn parse_probe(raw: &str) -> Result<VirtHostProbe, VirtError> {
    let segments = script::parse_script_segments(raw);
    let container = segments
        .iter()
        .find(|(key, _)| key == KEY_CONTAINER)
        .and_then(|(_, body)| {
            body.lines()
                .map(|line| line.trim().to_ascii_lowercase())
                .find(|line| CONTAINER_KINDS.contains(&line.as_str()))
        });
    let libvirt = match sections(raw) {
        Err(VirtError::NotInstalled) => None,
        Err(error) => return Err(error),
        Ok(sections) => {
            let body = take(&sections, KEY_VERSION, raw)?.ok()?;
            Some(parse_version(body).ok_or_else(|| VirtError::Malformed {
                message: format!("unrecognized virsh version output: {}", body.trim()),
            })?)
        }
    };
    Ok(VirtHostProbe { container, libvirt })
}

// ---------------------------------------------------------------------------
// Guests
// ---------------------------------------------------------------------------

/// A guest's state as the app shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GuestState {
    Running,
    Paused,
    Stopped,
    Starting,
    Stopping,
    Migrating,
    Unknown,
}

impl GuestState {
    /// From `virDomainState` and its reason.
    ///
    /// - `RUNNING` (1), `BLOCKED` (2) → running
    /// - `PAUSED` (3) → paused, except `STARTING_UP` (11) → starting,
    ///   `SHUTTING_DOWN` (8) → stopping and `MIGRATION` (2) → migrating
    /// - `SHUTDOWN` (4, in progress) → stopping
    /// - `SHUTOFF` (5), `CRASHED` (6) → stopped
    /// - `PMSUSPENDED` (7) → paused (woken by `dompmwakeup`, not `resume`)
    /// - `NOSTATE` (0) and anything newer → unknown
    pub fn from_libvirt(state: i32, reason: i32) -> Self {
        match (state, reason) {
            (1 | 2, _) => Self::Running,
            (3, 11) => Self::Starting,
            (3, 8) => Self::Stopping,
            (3, 2) => Self::Migrating,
            (3, _) | (7, _) => Self::Paused,
            (4, _) => Self::Stopping,
            (5 | 6, _) => Self::Stopped,
            _ => Self::Unknown,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Paused => "paused",
            Self::Stopped => "stopped",
            Self::Starting => "starting",
            Self::Stopping => "stopping",
            Self::Migrating => "migrating",
            Self::Unknown => "unknown",
        }
    }
}

/// A lifecycle action a person can confirm.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PowerAction {
    Start,
    Shutdown,
    Reboot,
    /// Stops the guest at once, like pulling the plug (`virsh destroy`).
    ForceStop,
    Suspend,
    Resume,
}

impl PowerAction {
    /// Loses the guest's unsaved state, so a client asks more insistently.
    pub fn destructive(self) -> bool {
        self == Self::ForceStop
    }

    fn virsh(self) -> VirtAction {
        match self {
            Self::Start => VirtAction::Start,
            Self::Shutdown => VirtAction::Shutdown,
            Self::Reboot => VirtAction::Reboot,
            Self::ForceStop => VirtAction::ForceStop,
            Self::Suspend => VirtAction::Suspend,
            Self::Resume => VirtAction::Resume,
        }
    }
}

/// What a guest in `state` offers. `resumable` false is a paused guest that
/// `resume` does not wake (`pmsuspended`). A guest in transition can still be
/// force-stopped, the way out of a shutdown the guest ignores; a migrating
/// one offers nothing.
pub fn offered_actions(state: GuestState, resumable: bool) -> BTreeSet<PowerAction> {
    use PowerAction::*;
    match state {
        GuestState::Running => BTreeSet::from([Shutdown, Reboot, ForceStop, Suspend]),
        GuestState::Paused if resumable => BTreeSet::from([Resume, ForceStop]),
        GuestState::Paused => BTreeSet::from([ForceStop]),
        GuestState::Stopped => BTreeSet::from([Start]),
        GuestState::Starting | GuestState::Stopping => BTreeSet::from([ForceStop]),
        GuestState::Migrating | GuestState::Unknown => BTreeSet::new(),
    }
}

/// One libvirt domain as the app draws it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Guest {
    /// The domain's UUID: stable across renames within the host.
    pub id: String,
    pub name: String,
    pub state: GuestState,
    /// libvirt's reason behind the state (`crashed`, `pmsuspended`, `user`),
    /// `None` when it adds nothing.
    pub state_reason: Option<String>,
    pub vcpu: Option<u32>,
    /// Memory assigned to the guest, bytes.
    pub mem_bytes: Option<u64>,
    pub autostart: bool,
    pub persistent: bool,
    /// The actions this guest offers now.
    pub actions: BTreeSet<PowerAction>,
}

impl Guest {
    /// `crashed` is stopped with the QEMU process kept, so force stop is
    /// offered and [`power_plan`] destroys it before starting; `pmsuspended`
    /// is paused but not woken by `resume`.
    pub fn from_domain(domain: &VirtDomain) -> Self {
        let state = GuestState::from_libvirt(domain.state_code, domain.reason_code);
        let pm_suspended = domain.state_code == STATE_PMSUSPENDED;
        let crashed = domain.state_code == STATE_CRASHED;
        let mut actions = offered_actions(state, !pm_suspended);
        if crashed {
            actions.insert(PowerAction::ForceStop);
        }
        let reason = reason_name(domain.state_code, domain.reason_code);
        let state_reason = if pm_suspended {
            Some("pmsuspended".to_owned())
        } else if crashed {
            Some("crashed".to_owned())
        } else {
            (reason != "unknown").then(|| reason.to_owned())
        };
        Self {
            id: domain.uuid.clone(),
            name: domain.name.clone(),
            state,
            state_reason,
            vcpu: domain.vcpu_current.or(domain.vcpu_max),
            mem_bytes: domain
                .mem_max_kib
                .or(domain.mem_current_kib)
                .map(|kib| kib * 1024),
            autostart: domain.autostart,
            persistent: domain.persistent,
            actions,
        }
    }
}

/// Every guest of an overview, sorted by name.
pub fn guests(overview: &VirtOverview) -> Vec<Guest> {
    let mut guests: Vec<Guest> = overview.domains.iter().map(Guest::from_domain).collect();
    guests.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.id.cmp(&b.id)));
    guests
}

/// The `virsh` commands that carry out `action`, in order, or `None` when the
/// guest does not offer it. A crashed domain is destroyed before it starts:
/// `start` refuses a domain whose process is still there. That `destroy`
/// failing with [`VirtError::InvalidState`] means it is already gone.
pub fn power_plan(guest: &Guest, action: PowerAction) -> Option<Vec<VirtAction>> {
    if !guest.actions.contains(&action) {
        return None;
    }
    let crashed = guest.state_reason.as_deref() == Some("crashed");
    Some(if action == PowerAction::Start && crashed {
        vec![VirtAction::ForceStop, VirtAction::Start]
    } else {
        vec![action.virsh()]
    })
}
