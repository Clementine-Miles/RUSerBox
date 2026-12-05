//! Service units: the model, capability-aware manager detection and the
//! backends for systemd, OpenRC, Dinit, s6 and s6-rc.
//!
//! Pure like the rest of this crate: a parser takes the text commands printed
//! and returns units, and a command builder takes a unit and returns the text
//! to run. Nothing here runs anything or reads a clock.
//!
//! ## Several managers, one model
//!
//! Which managers a machine offers is a question the machine answers
//! ([`DETECT_SCRIPT`], [`parse_probe`]). Several can coexist — a Dinit user
//! instance on a systemd machine, s6-rc beside the s6 supervision tree it
//! drives — so detection reports every usable one, picks a default from PID 1
//! and a fixed preference, and lets the caller choose another explicitly
//! ([`ServiceManagerProbe::select`]). The listing is then assembled from that
//! manager's own commands ([`listing_commands`], [`parse_listing`]) and
//! arrives as [`ServiceUnit`]s, so a client draws one list.
//!
//! The managers do not share one lifecycle, and the model does not pretend
//! they do:
//!
//! - **systemd**: system and user scopes; enable/disable via unit files.
//! - **OpenRC**: system scope; enable/disable is runlevel membership
//!   (`rc-update add|delete`).
//! - **Dinit**: system (`dinitctl -s`) and user (`dinitctl -u`) daemons. Only
//!   loaded services appear in `dinitctl list`, so the service directories are
//!   walked as well. Enable/disable is offered only where the `boot` service
//!   declares a `waits-for.d` directory, which is what `dinitctl enable` edits.
//! - **s6** (supervision only): each service directory under the scan
//!   directory, read with `s6-svstat -o`. Start, stop and restart are
//!   `s6-svc -u|-d|-r`. Whether a service is normally up is shown, but no
//!   enable/disable is offered: a `down` file in a scan directory that is
//!   rebuilt at boot (s6-overlay, s6-linux-init) does not persist.
//! - **s6-rc**: atomic services of the live database. Start and stop are
//!   `s6-rc -u|-d change`; restart is offered for longruns only
//!   (`s6-svc -r` on the live service directory), because `-d change` would
//!   also stop dependents that `-u change` does not bring back. Persistent
//!   activation lives in the compiled source database, which is
//!   distribution-specific, so enable/disable is not offered.
//!
//! ## Privilege
//!
//! [`ServiceManagerType::needs_root`] answers per unit; the caller wraps with
//! `sudo -n`. A systemd or Dinit *user* unit must not be wrapped: it would
//! address root's user manager instead of this account's. Listings that only
//! root can read (the Dinit system socket, s6 supervise state) try root first
//! and fall back to the account itself ([`prefer_root`]).

use std::collections::{BTreeSet, HashMap};
use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::output::CommandOutput;
use crate::script::shell_quote_unix as single_quote;

// ---------------------------------------------------------------------------
// The model
// ---------------------------------------------------------------------------

/// Which service manager a machine runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ServiceManagerType {
    Systemd,
    Openrc,
    Dinit,
    S6,
    #[serde(rename = "s6-rc")]
    S6Rc,
}

impl ServiceManagerType {
    /// The one the clients draw. Not the detected word, which for an
    /// unsupported manager is that manager's own name.
    pub fn display_name(self) -> &'static str {
        match self {
            Self::Systemd => "systemd",
            Self::Openrc => "OpenRC",
            Self::Dinit => "Dinit",
            Self::S6 => "s6",
            Self::S6Rc => "s6-rc",
        }
    }

    /// The word [`DETECT_SCRIPT`] prints for it.
    pub fn id(self) -> &'static str {
        match self {
            Self::Systemd => "systemd",
            Self::Openrc => "openrc",
            Self::Dinit => "dinit",
            Self::S6 => "s6",
            Self::S6Rc => "s6-rc",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Some(match id {
            "systemd" => Self::Systemd,
            "openrc" => Self::Openrc,
            "dinit" => Self::Dinit,
            "s6" => Self::S6,
            "s6-rc" => Self::S6Rc,
            _ => return None,
        })
    }

    /// Whether this manager has a per-account scope. A user scope that cannot
    /// be reached is normal on a machine with no user session, so the listing
    /// carries a notice rather than failing.
    pub fn supports_user_scope(self) -> bool {
        matches!(self, Self::Systemd | Self::Dinit)
    }
}

/// What a unit is. A `.target` is not one of these, which is how
/// `list-units`'s other rows are dropped. `Oneshot` is an s6-rc oneshot; every
/// other non-systemd service is a `Service`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ServiceUnitType {
    Service,
    Socket,
    Mount,
    Timer,
    Oneshot,
}

impl ServiceUnitType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Service => "service",
            Self::Socket => "socket",
            Self::Mount => "mount",
            Self::Timer => "timer",
            Self::Oneshot => "oneshot",
        }
    }

    /// `None` for a suffix this model does not carry — the caller drops the
    /// row rather than inventing a type for it.
    pub fn parse(value: &str) -> Option<Self> {
        match value.to_ascii_lowercase().as_str() {
            "service" => Some(Self::Service),
            "socket" => Some(Self::Socket),
            "mount" => Some(Self::Mount),
            "timer" => Some(Self::Timer),
            _ => None,
        }
    }
}

/// Whose unit it is: the system manager or this account's own (systemd
/// `--user`, `dinitctl -u`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ServiceScope {
    System,
    User,
}

impl ServiceScope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::User => "user",
        }
    }
}

/// Where a unit is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ServiceState {
    Running,
    Stopped,
    Failed,
    Starting,
    Stopping,
    /// The manager did not say. Not the same as stopped, and not drawn as a
    /// state at all.
    Unknown,
}

impl ServiceState {
    /// Failed, or on its way somewhere. What a list shows first.
    pub fn needs_attention(self) -> bool {
        matches!(self, Self::Failed | Self::Starting | Self::Stopping)
    }

    /// systemd's `ActiveState`, which is one of five words or something this
    /// model does not carry.
    fn from_systemd_active(active: &str) -> Option<Self> {
        match active {
            "active" => Some(Self::Running),
            "inactive" => Some(Self::Stopped),
            "failed" => Some(Self::Failed),
            "activating" => Some(Self::Starting),
            "deactivating" => Some(Self::Stopping),
            _ => None,
        }
    }

    /// OpenRC's own words, which name the same states differently and add
    /// `crashed` for a failure and `inactive` for a stop. An unrecognised one
    /// is [`ServiceState::Unknown`] rather than dropped: OpenRC reports a state
    /// for exactly the services it knows about, and a row missing from the list
    /// would read as a service that does not exist.
    fn from_openrc(raw: &str) -> Self {
        let raw = raw.trim().to_ascii_lowercase();
        if raw.starts_with("started") {
            Self::Running
        } else if raw.starts_with("stopped") || raw.starts_with("inactive") {
            Self::Stopped
        } else if raw.starts_with("crashed") || raw.starts_with("failed") {
            Self::Failed
        } else if raw.starts_with("starting") {
            Self::Starting
        } else if raw.starts_with("stopping") {
            Self::Stopping
        } else {
            Self::Unknown
        }
    }
}

/// Something to do to a unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ServiceAction {
    Start,
    Stop,
    Restart,
    Enable,
    Disable,
}

impl ServiceAction {
    /// The word the manager takes. The shell's word rather than a label: an
    /// audit row naming the action is then the same vocabulary, and no client
    /// spells its own.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Stop => "stop",
            Self::Restart => "restart",
            Self::Enable => "enable",
            Self::Disable => "disable",
        }
    }

    /// Whether taking it can interrupt something that is working. Asked before
    /// it runs; starting or enabling a unit is not.
    pub fn destructive(self) -> bool {
        matches!(self, Self::Stop | Self::Restart | Self::Disable)
    }
}

/// What to offer for a unit in one state.
///
/// Derived rather than taken from the client, because it is a rule about a
/// manager and a state and a client that worked it out would be a second
/// implementation of it. `enabled` is the startup registration: `Some(true)`
/// adds a way to turn it off, `Some(false)` a way to turn it on, and `None`
/// adds neither — a manager that cannot report it, or a unit that is neither.
pub fn service_actions(state: ServiceState, enabled: Option<bool>) -> Vec<ServiceAction> {
    let mut actions = match state {
        ServiceState::Running => vec![ServiceAction::Stop, ServiceAction::Restart],
        ServiceState::Stopped => vec![ServiceAction::Start],
        ServiceState::Failed => vec![ServiceAction::Restart],
        ServiceState::Starting => vec![ServiceAction::Stop],
        ServiceState::Stopping => vec![ServiceAction::Start],
        ServiceState::Unknown => vec![ServiceAction::Start, ServiceAction::Restart],
    };
    match enabled {
        Some(true) => actions.push(ServiceAction::Disable),
        Some(false) => actions.push(ServiceAction::Enable),
        None => {}
    }
    actions
}

/// One unit, as both clients draw it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ServiceUnit {
    /// Without the type suffix: `sshd`, not `sshd.service`.
    pub name: String,
    /// `name` with the type suffix, which is what every command names.
    pub full_name: String,
    #[serde(rename = "type")]
    pub unit_type: ServiceUnitType,
    pub scope: ServiceScope,
    pub state: ServiceState,
    /// What the manager says the unit is for, where it says anything.
    pub description: Option<String>,
    /// Startup registration. `None` where the manager cannot report it: a
    /// `Some(false)` is a manager that did report "not registered".
    pub enabled: Option<bool>,
    /// systemd's own word for startup registration, which says more than
    /// [`enabled`](Self::enabled) can: a `static` or `masked` unit cannot be
    /// enabled at all, and offering to would fail.
    pub unit_file_state: Option<String>,
    /// systemd's finer state: `running`, `exited`, `dead`, `start-pre`.
    pub sub_state: Option<String>,
    /// Why the last run ended, where systemd says: `exit-code`, `signal`,
    /// `timeout`. `success` is not kept — it explains nothing.
    pub result: Option<String>,
    /// The main process's exit status, kept only where [`result`] is
    /// `exit-code`: otherwise it is a zero, or the number of a signal already
    /// named there.
    ///
    /// [`result`]: ServiceUnit::result
    pub exit_status: Option<i32>,
    pub memory_bytes: Option<i64>,
    /// When the unit entered its current state, in Unix milliseconds as the
    /// machine reported it. See the module note on the clock shift.
    pub since_millis: Option<i64>,
    /// When a timer next fires, in Unix milliseconds.
    pub next_elapse_millis: Option<i64>,
    /// Where the manager controls it, when that is not implied by the name:
    /// the s6 service directory, or the s6-rc live directory.
    #[serde(default)]
    pub control: Option<String>,
    /// What may be done to it, derived from the state and `enabled` above —
    /// never passed in, so a unit cannot be built with a set that disagrees
    /// with them.
    pub actions: Vec<ServiceAction>,
    /// [`ServiceState::needs_attention`], derived from `state` the same way:
    /// what both clients list first.
    #[serde(default)]
    pub needs_attention: bool,
}

impl ServiceUnit {
    pub fn new(
        name: impl Into<String>,
        unit_type: ServiceUnitType,
        scope: ServiceScope,
        state: ServiceState,
    ) -> Self {
        let name = name.into();
        Self {
            full_name: format!("{name}.{}", unit_type.as_str()),
            name,
            unit_type,
            scope,
            state,
            description: None,
            enabled: None,
            unit_file_state: None,
            sub_state: None,
            result: None,
            exit_status: None,
            memory_bytes: None,
            since_millis: None,
            next_elapse_millis: None,
            control: None,
            actions: service_actions(state, None),
            needs_attention: state.needs_attention(),
        }
    }

    /// Tells apart a system and a user unit of the same name.
    ///
    /// Public and derived rather than spelled by each caller: a client keys a
    /// list by it, and two spellings of the same key are two entries.
    pub fn key(&self) -> String {
        format!("{}:{}", self.scope.as_str(), self.full_name)
    }

    /// [`unit_file_state`](Self::unit_file_state) where the manager has one,
    /// [`enabled`](Self::enabled) in the same words where it does not.
    pub fn startup(&self) -> Option<&str> {
        self.unit_file_state.as_deref().or(match self.enabled {
            Some(true) => Some("enabled"),
            Some(false) => Some("disabled"),
            None => None,
        })
    }

    /// Sets the startup registration and the actions together, so the two
    /// cannot be left disagreeing.
    pub fn set_enabled(&mut self, enabled: Option<bool>) {
        self.enabled = enabled;
        self.actions = service_actions(self.state, enabled);
    }
}

/// A list's order: the account's own units first, then what is running, then
/// by name.
///
/// The user scope leads because it is the short one and the one a person is
/// usually looking for; running before stopped because a page is opened to see
/// what is up.
pub fn compare_services(a: &ServiceUnit, b: &ServiceUnit) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    if a.scope != b.scope {
        return if a.scope == ServiceScope::User {
            Ordering::Less
        } else {
            Ordering::Greater
        };
    }
    if a.state != b.state {
        if a.state == ServiceState::Running {
            return Ordering::Less;
        }
        if b.state == ServiceState::Running {
            return Ordering::Greater;
        }
    }
    a.name.cmp(&b.name)
}

/// What a listing could not be read at all as.
///
/// Its own type rather than a string, so a caller cannot pass a notice's
/// detail where a failure belongs: the two read the same from the machine and
/// mean opposite things about the page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceLoadError {
    /// What the machine said, verbatim. The only thing that distinguishes one
    /// failure from another.
    pub detail: String,
}

impl std::fmt::Display for ServiceLoadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.detail)
    }
}

impl std::error::Error for ServiceLoadError {}

/// A part of the listing that is missing, with the whole list still readable.
///
/// A notice rather than an error: a machine with no user session has no user
/// units, and every other unit is still there to show.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServiceListingNotice {
    /// The user scope (systemd `--user`, `dinitctl -u`) could not be reached.
    UserScopeUnavailable,
    /// Dinit's system daemon could not be reached while a user one could.
    SystemScopeUnavailable,
    /// The units are listed but not described: the details call failed, the
    /// startup registration could not be read, or a catalog walk did not
    /// finish.
    DetailsUnavailable,
}

/// One manager's answer about every unit it has.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ServiceListing {
    pub units: Vec<ServiceUnit>,
    pub notice: Option<ServiceListingNotice>,
    /// What the machine said about the notice, verbatim.
    pub detail: Option<String>,
    /// The machine's own clock when it was read, in Unix milliseconds — the
    /// instant its timestamps are against (see the module note on the clock
    /// shift). `None` where the manager reports no times.
    pub sampled_at_millis: Option<i64>,
}

// ---------------------------------------------------------------------------
// Detecting the managers
// ---------------------------------------------------------------------------

/// Asks the machine which service managers it can use, without relying on
/// PID 1 or a command's presence alone. Each usable manager prints one
/// `cap` line; PID 1 and the OS name come along for the default choice and
/// the page's description; a known but unsupported manager prints `other`.
///
/// - systemd: `systemctl` and `/run/systemd/system` (what `sd_booted()` checks)
/// - OpenRC: `rc-status`, `rc-service` and its runtime directory `/run/openrc`
/// - Dinit: `dinitctl` and a control socket — the system one, or this account's
///   (`$XDG_RUNTIME_DIR/dinitctl`, `$HOME/.dinitctl`) — or PID 1 being `dinit`
/// - s6-rc: `s6-rc` and a live directory (`/run/s6-rc`) holding `servicedirs`
/// - s6: a scan directory with the `.s6-svscan` control directory that
///   `s6-svscan` creates: its working directory where readable, then the usual
///   locations
///
/// Handed to `sh`.
pub const DETECT_SCRIPT: &str = r#"
if [ -r /etc/os-release ]; then . /etc/os-release; fi
pid1=$(cat /proc/1/comm 2>/dev/null)
if [ -z "$pid1" ]; then pid1=$(ps -p 1 -o comm= 2>/dev/null); fi
pid1=$(printf '%s' "$pid1" | tr -d '[:space:]')
printf 'pid1\t%s\n' "$pid1"
printf 'os\t%s\n' "${PRETTY_NAME:-}"
have() { command -v "$1" >/dev/null 2>&1; }
if have systemctl && [ -d /run/systemd/system ]; then printf 'cap\tsystemd\n'; fi
if have rc-status && have rc-service && { [ -d /run/openrc ] || [ "$pid1" = openrc-init ]; }; then printf 'cap\topenrc\n'; fi
if have dinitctl && { [ -S /run/dinitctl ] || [ -S "${XDG_RUNTIME_DIR:-/nonexistent}/dinitctl" ] || [ -S "$HOME/.dinitctl" ] || [ "$pid1" = dinit ]; }; then printf 'cap\tdinit\n'; fi
if have s6-rc && have s6-rc-db; then
  for live in /run/s6-rc; do
    if [ -d "$live/servicedirs" ]; then printf 'cap\ts6-rc\t%s\n' "$live"; fi
  done
fi
if have s6-svstat && have s6-svc; then
  seen=
  for p in /proc/[0-9]*; do
    case "$(cat "$p/comm" 2>/dev/null)" in s6-svscan) ;; *) continue ;; esac
    dir=$(readlink "$p/cwd" 2>/dev/null) || continue
    seen="$seen $dir"
  done
  for dir in $seen /run/service /service /var/service /etc/service /run/s6/services /var/run/s6/services; do
    [ -d "$dir/.s6-svscan" ] || continue
    case " $printed " in *" $dir "*) continue ;; esac
    printed="$printed $dir"
    printf 'cap\ts6\t%s\n' "$dir"
  done
fi
if have sv && [ -d /etc/service ]; then printf 'other\trunit\n'; fi
if [ "$pid1" = launchd ]; then printf 'other\tlaunchd\n'; fi
"#;

/// One usable manager, and where it is controlled when that is not fixed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DetectedManager {
    pub kind: ServiceManagerType,
    /// The s6 scan directory or the s6-rc live directory.
    pub location: Option<String>,
}

/// What [`DETECT_SCRIPT`] answered.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ServiceManagerProbe {
    /// Every usable manager, in the order the script found them.
    pub available: Vec<DetectedManager>,
    /// PID 1's name.
    pub pid1: String,
    pub os_name: String,
    /// Managers that were recognized but are not supported (runit, launchd).
    pub unsupported: Vec<String>,
    /// The script's own output, verbatim.
    pub raw: String,
}

/// Preference when PID 1 does not decide.
const PREFERENCE: [ServiceManagerType; 5] = [
    ServiceManagerType::Systemd,
    ServiceManagerType::Dinit,
    ServiceManagerType::S6Rc,
    ServiceManagerType::Openrc,
    ServiceManagerType::S6,
];

impl ServiceManagerProbe {
    /// The manager to list: `preferred` when the machine offers it, else the
    /// one PID 1 is, else the first by [`PREFERENCE`].
    pub fn select(&self, preferred: Option<ServiceManagerType>) -> Option<&DetectedManager> {
        let find = |kind| self.available.iter().find(|found| found.kind == kind);
        if let Some(found) = preferred.and_then(find) {
            return Some(found);
        }
        let by_pid1 = match self.pid1.as_str() {
            "systemd" => find(ServiceManagerType::Systemd),
            "dinit" => find(ServiceManagerType::Dinit),
            "openrc-init" => find(ServiceManagerType::Openrc),
            "s6-svscan" => find(ServiceManagerType::S6Rc).or_else(|| find(ServiceManagerType::S6)),
            _ => None,
        };
        by_pid1.or_else(|| PREFERENCE.into_iter().find_map(find))
    }

    /// The default manager's kind, see [`select`](Self::select).
    pub fn manager_type(&self) -> Option<ServiceManagerType> {
        self.select(None).map(|found| found.kind)
    }

    /// `systemd (Debian GNU/Linux)`, naming what was found when nothing is
    /// supported.
    pub fn description(&self) -> String {
        let name = match self.select(None) {
            Some(found) => found.kind.display_name().to_string(),
            None => self.unsupported.join(", "),
        };
        match (name.is_empty(), self.os_name.is_empty()) {
            (true, _) => self.os_name.clone(),
            (false, true) => name,
            (false, false) => format!("{name} ({})", self.os_name),
        }
    }
}

pub fn parse_probe(raw: &str) -> ServiceManagerProbe {
    let mut probe = ServiceManagerProbe {
        available: Vec::new(),
        pid1: String::new(),
        os_name: String::new(),
        unsupported: Vec::new(),
        raw: raw.to_string(),
    };
    for line in raw.lines() {
        let mut fields = line.trim_end_matches('\r').split('\t');
        match (fields.next(), fields.next()) {
            (Some("pid1"), Some(value)) => probe.pid1 = value.trim().to_string(),
            (Some("os"), Some(value)) => probe.os_name = value.trim().to_string(),
            (Some("cap"), Some(id)) => {
                let Some(kind) = ServiceManagerType::from_id(id.trim()) else {
                    continue;
                };
                let location = fields
                    .next()
                    .map(str::trim)
                    .filter(|value| !value.is_empty());
                let found = DetectedManager {
                    kind,
                    location: location.map(str::to_string),
                };
                // A location-bound manager needs its location.
                if matches!(kind, ServiceManagerType::S6 | ServiceManagerType::S6Rc)
                    && found.location.is_none()
                {
                    continue;
                }
                if !probe.available.contains(&found) {
                    probe.available.push(found);
                }
            }
            (Some("other"), Some(name)) if !name.trim().is_empty() => {
                probe.unsupported.push(name.trim().to_string())
            }
            _ => {}
        }
    }
    probe
}

/// `program` as root: directly when the account is root, else through
/// `sudo -n`, which refuses instead of prompting.
pub fn as_root(program: &str) -> String {
    let quoted = single_quote(program);
    let wrapper =
        format!("if [ \"$(id -u)\" = 0 ]; then sh -c {quoted}; else sudo -n sh -c {quoted}; fi");
    format!("sh -c {}", single_quote(&wrapper))
}

/// A read-only `program` as root where possible, as the account otherwise:
/// for state only root may read on some machines. Never used for actions.
pub fn prefer_root(program: &str) -> String {
    let quoted = single_quote(program);
    let wrapper = format!(
        "if [ \"$(id -u)\" = 0 ]; then sh -c {quoted}; elif sudo -n true 2>/dev/null; then sudo -n sh -c {quoted}; else sh -c {quoted}; fi"
    );
    format!("sh -c {}", single_quote(&wrapper))
}

// ---------------------------------------------------------------------------
// systemd
// ---------------------------------------------------------------------------

const SYSTEMD_TYPES: &str = "service,socket,mount,timer";

/// What the list needs beyond `list-units`' four columns. Read in one call per
/// scope rather than one per unit: a machine has a few hundred.
const SYSTEMD_DETAIL_PROPERTIES: &[&str] = &[
    "Id",
    "UnitFileState",
    "SubState",
    "Result",
    "ExecMainStatus",
    "MemoryCurrent",
    "ActiveEnterTimestamp",
    "ActiveExitTimestamp",
    "InactiveEnterTimestamp",
    "InactiveExitTimestamp",
    "NextElapseUSecRealtime",
];

impl ServiceManagerType {
    fn systemctl(scope: ServiceScope) -> &'static str {
        match scope {
            ServiceScope::System => "systemctl",
            ServiceScope::User => "systemctl --user",
        }
    }

    fn dinitctl(scope: ServiceScope) -> &'static str {
        match scope {
            ServiceScope::System => "dinitctl -s",
            ServiceScope::User => "dinitctl -u",
        }
    }

    /// The systemd command that lists the units of one scope.
    pub fn list_command(self, scope: ServiceScope) -> Option<String> {
        (self == Self::Systemd).then(|| {
            format!(
                "{} list-units --all --no-legend --no-pager --plain --type={SYSTEMD_TYPES}",
                Self::systemctl(scope)
            )
        })
    }

    /// `systemctl show` for every loaded unit of the four types, preceded by
    /// the server's clock. Timestamps are printed in UTC and the C locale,
    /// which makes them one fixed format (`--timestamp=unix` arrived in
    /// systemd 251, after Debian 11 and RHEL 8).
    pub fn details_command(self, scope: ServiceScope) -> Option<String> {
        (self == Self::Systemd).then(|| {
            let patterns = SYSTEMD_TYPES
                .split(',')
                .map(|unit_type| format!("'*.{unit_type}'"))
                .collect::<Vec<_>>()
                .join(" ");
            format!(
                "date +%s; env TZ=UTC LC_ALL=C {} show --no-pager --property={} -- {patterns}",
                Self::systemctl(scope),
                SYSTEMD_DETAIL_PROPERTIES.join(","),
            )
        })
    }

    /// The command that performs one action on a unit, without privilege.
    /// Whether the caller wraps it is [`needs_root`](Self::needs_root)'s
    /// answer. `None` for an action this manager does not have for the unit.
    pub fn command_for(self, unit: &ServiceUnit, action: ServiceAction) -> Option<String> {
        let name = single_quote(&unit.name);
        Some(match self {
            Self::Systemd => format!(
                "{} {} {}",
                Self::systemctl(unit.scope),
                action.as_str(),
                single_quote(&unit.full_name)
            ),
            Self::Openrc => match action {
                // A service is registered for startup by its runlevel.
                ServiceAction::Enable => format!("rc-update add {name} default"),
                // From every runlevel that holds it. `rc-update --all delete`
                // exits non-zero for each runlevel that does not, which would
                // report a removal that worked as a failure.
                ServiceAction::Disable => format!(
                    "sh -c {}",
                    single_quote(&format!(
                        "n={name}; found=; for l in /etc/runlevels/*/; do l=${{l%/}}; \
                         if [ -e \"$l/$n\" ] || [ -L \"$l/$n\" ]; then found=1; rc-update delete \"$n\" \"${{l##*/}}\" || exit; fi; done; \
                         [ -n \"$found\" ] || {{ echo \"rc-update: $n is in no runlevel\" >&2; exit 1; }}"
                    ))
                ),
                _ => format!("rc-service {name} {}", action.as_str()),
            },
            Self::Dinit => format!("{} {} {name}", Self::dinitctl(unit.scope), action.as_str()),
            Self::S6 => {
                let directory = single_quote(unit.control.as_deref()?);
                match action {
                    ServiceAction::Start => format!("s6-svc -u {directory}"),
                    ServiceAction::Stop => format!("s6-svc -d {directory}"),
                    ServiceAction::Restart => format!("s6-svc -r {directory}"),
                    ServiceAction::Enable | ServiceAction::Disable => return None,
                }
            }
            Self::S6Rc => {
                let live = unit.control.as_deref()?;
                match action {
                    ServiceAction::Start => {
                        format!("s6-rc -l {} -u change {name}", single_quote(live))
                    }
                    ServiceAction::Stop => {
                        format!("s6-rc -l {} -d change {name}", single_quote(live))
                    }
                    ServiceAction::Restart if unit.unit_type == ServiceUnitType::Service => {
                        format!(
                            "s6-svc -r {}",
                            single_quote(&format!("{live}/servicedirs/{}", unit.name))
                        )
                    }
                    _ => return None,
                }
            }
        })
    }

    /// Whether [`command_for`](Self::command_for) must run as root. User-scope
    /// units must not: `sudo` would address root's own user manager.
    pub fn needs_root(self, unit: &ServiceUnit) -> bool {
        match self {
            Self::Systemd | Self::Dinit => unit.scope == ServiceScope::System,
            Self::Openrc | Self::S6 | Self::S6Rc => true,
        }
    }
}

/// [`command_for`](ServiceManagerType::command_for) as typed into a terminal:
/// prefixed with `sudo` where it needs root and the account is not root, so the
/// terminal asks for the password.
///
/// For the app's service page, which opens a terminal rather than running the
/// action itself. The agent does not use it — its privileged path takes the
/// un-prefixed text and supplies the password on stdin.
pub fn terminal_command(command: &str, needs_root: bool, is_root: bool) -> String {
    if needs_root && !is_root {
        format!("sudo {command}")
    } else {
        command.to_string()
    }
}

/// The four commands a systemd listing is assembled from — a listing and a
/// details sweep, in each of the two scopes.
pub struct SystemdOutputs<'a> {
    pub system_list: &'a CommandOutput,
    pub system_details: &'a CommandOutput,
    pub user_list: &'a CommandOutput,
    pub user_details: &'a CommandOutput,
}

/// One listing of the machine's units, or the reason there is none.
pub fn parse_systemd_listing(
    outputs: &SystemdOutputs<'_>,
) -> Result<ServiceListing, ServiceLoadError> {
    // The system listing is the page: without it there is nothing to show.
    if !outputs.system_list.succeeded {
        return Err(ServiceLoadError {
            detail: outputs.system_list.combined().trim().to_string(),
        });
    }
    let system_units = parse_list_units(&outputs.system_list.stdout, ServiceScope::System);

    // The user scope is optional, and missing it has a notice of its own
    // whether the command failed or could not be run at all.
    let user_failed = !outputs.user_list.succeeded;
    let user_units = if user_failed {
        Vec::new()
    } else {
        parse_list_units(&outputs.user_list.stdout, ServiceScope::User)
    };

    let mut details_failed = false;
    let mut sampled_at_millis = None;
    let mut by_key: HashMap<String, SystemdUnitDetails> = HashMap::new();
    for (scope, output) in [
        (ServiceScope::System, outputs.system_details),
        (ServiceScope::User, outputs.user_details),
    ] {
        if !output.succeeded {
            // The user scope's details fail for the same reason its listing
            // does, which already has a notice of its own.
            if scope == ServiceScope::System || !user_failed {
                details_failed = true;
            }
            continue;
        }
        let details = parse_details(&output.stdout);
        sampled_at_millis = sampled_at_millis.or(details.sampled_at_millis);
        for (id, detail) in details.units {
            by_key.insert(format!("{}:{id}", scope.as_str()), detail);
        }
    }

    let mut units: Vec<ServiceUnit> = user_units
        .iter()
        .chain(system_units.iter())
        .map(|unit| with_details(unit, by_key.get(&unit.key())))
        .collect();
    units.sort_by(compare_services);

    Ok(ServiceListing {
        units,
        notice: if user_failed {
            Some(ServiceListingNotice::UserScopeUnavailable)
        } else if details_failed {
            Some(ServiceListingNotice::DetailsUnavailable)
        } else {
            None
        },
        detail: if user_failed {
            outputs.user_list.detail()
        } else {
            None
        },
        sampled_at_millis,
    })
}

/// `list-units`' four columns, one unit per line.
///
/// A row whose type is not one of the four, whose state systemd does not name
/// in [`ServiceState`], or that has fewer than four columns is dropped rather
/// than guessed at — the listing printed it for a reason this model does not
/// carry, and a row with an invented state would be an action offered on a
/// guess.
pub fn parse_list_units(output: &str, scope: ServiceScope) -> Vec<ServiceUnit> {
    let mut units = Vec::new();
    for line in output.split('\n') {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let parts: Vec<&str> = trimmed.split_whitespace().collect();
        if parts.len() < 4 {
            continue;
        }
        let full_name = parts[0];
        // `<= 0` rather than `None`: a name that is nothing but a suffix names
        // no unit.
        let Some(last_dot) = full_name.rfind('.').filter(|index| *index > 0) else {
            continue;
        };
        let Some(unit_type) = ServiceUnitType::parse(&full_name[last_dot + 1..]) else {
            continue;
        };
        let Some(state) = ServiceState::from_systemd_active(&parts[2].to_ascii_lowercase()) else {
            continue;
        };

        let mut unit = ServiceUnit::new(&full_name[..last_dot], unit_type, scope, state);
        unit.sub_state = (!parts[3].is_empty()).then(|| parts[3].to_string());
        // The remaining columns are one description: `split_whitespace` broke
        // it apart, and what systemd printed was a sentence.
        unit.description = (parts.len() > 4).then(|| parts[4..].join(" "));
        units.push(unit);
    }
    units
}

/// What `systemctl show` said about one unit.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
pub struct SystemdUnitDetails {
    pub unit_file_state: Option<String>,
    pub sub_state: Option<String>,
    pub result: Option<String>,
    pub exit_status: Option<i32>,
    pub memory_bytes: Option<i64>,
    pub active_enter_millis: Option<i64>,
    pub active_exit_millis: Option<i64>,
    pub inactive_enter_millis: Option<i64>,
    pub inactive_exit_millis: Option<i64>,
    pub next_elapse_millis: Option<i64>,
}

/// Every unit `systemctl show` described, keyed by `Id`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SystemdDetails {
    /// The server's own clock, from the first line of the details command —
    /// `date +%s`. `None` where that line was absent, which is how a caller
    /// knows a duration worked out against it is not anchored.
    pub sampled_at_millis: Option<i64>,
    pub units: HashMap<String, SystemdUnitDetails>,
}

/// Blocks of `Key=value` lines separated by blank ones, keyed by `Id`.
///
/// The first line is the server's `date +%s`; without it the timestamps are
/// taken as they are.
pub fn parse_details(output: &str) -> SystemdDetails {
    let lines: Vec<&str> = output.split('\n').collect();
    let (sampled_at_millis, start) = match lines.first() {
        Some(first) => match first.trim().parse::<i64>() {
            Ok(seconds) => (Some(seconds * 1000), 1),
            Err(_) => (None, 0),
        },
        None => (None, 0),
    };

    let mut details = SystemdDetails {
        sampled_at_millis,
        units: HashMap::new(),
    };
    let mut block: HashMap<&str, &str> = HashMap::new();
    let mut flush = |block: &mut HashMap<&str, &str>| {
        // A block with no `Id` describes no unit.
        let id = block
            .get("Id")
            .filter(|id| !id.is_empty())
            .map(|id| id.to_string());
        if let Some(id) = id {
            details.units.insert(id, details_from_block(block));
        }
        block.clear();
    };

    for line in lines.into_iter().skip(start) {
        if line.trim().is_empty() {
            flush(&mut block);
            continue;
        }
        // `<= 0`: a line that begins with `=` has no key, and a line without
        // one is not a property.
        if let Some(eq) = line.find('=').filter(|index| *index > 0) {
            block.insert(&line[..eq], line[eq + 1..].trim());
        }
    }
    flush(&mut block);
    details
}

fn details_from_block(block: &HashMap<&str, &str>) -> SystemdUnitDetails {
    let text = |key: &str| -> Option<String> {
        block
            .get(key)
            .map(|value| value.trim())
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    };
    let time =
        |key: &str| -> Option<i64> { block.get(key).and_then(|value| parse_timestamp(value)) };

    let result = text("Result");
    SystemdUnitDetails {
        unit_file_state: text("UnitFileState"),
        sub_state: text("SubState"),
        // `success` is not kept: it explains nothing.
        result: result.filter(|value| value != "success"),
        exit_status: block
            .get("ExecMainStatus")
            .and_then(|value| value.trim().parse::<i32>().ok()),
        memory_bytes: block
            .get("MemoryCurrent")
            .and_then(|value| parse_memory(value)),
        active_enter_millis: time("ActiveEnterTimestamp"),
        active_exit_millis: time("ActiveExitTimestamp"),
        inactive_enter_millis: time("InactiveEnterTimestamp"),
        inactive_exit_millis: time("InactiveExitTimestamp"),
        next_elapse_millis: time("NextElapseUSecRealtime"),
    }
}

/// `Wed 2026-09-16 04:04:31 UTC`, as an instant in Unix milliseconds.
///
/// `None` for the empty value systemd prints for "never", for `n/a`, and for
/// anything not in UTC: a zone abbreviation names three different offsets, so a
/// value carrying one is not an instant.
pub fn parse_timestamp(value: &str) -> Option<i64> {
    static TIMESTAMP: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(\d{4})-(\d{2})-(\d{2}) (\d{2}):(\d{2}):(\d{2}) UTC$")
            .expect("timestamp regex")
    });
    let captures = TIMESTAMP.captures(value.trim())?;
    let part = |index: usize| captures[index].parse::<i64>().unwrap_or_default();
    let (year, month, day) = (part(1) as i32, part(2) as u32, part(3) as u32);
    Some(crate::common::utc_millis(
        year,
        month,
        day,
        part(4) as u32,
        part(5) as u32,
        part(6) as u32,
    ))
}

/// The number of bytes systemd says a unit is using.
///
/// `None` for `[not set]` — which is not zero bytes — and for the all-ones
/// value older systemd prints when a unit has no memory accounting,
/// `18446744073709551615`. That value is what a signed 64-bit parse rejects,
/// which is the whole of the reason it is read as signed: no unit is using
/// nine exabytes, and the type is the check.
pub fn parse_memory(value: &str) -> Option<i64> {
    value.trim().parse::<i64>().ok().filter(|bytes| *bytes >= 0)
}

/// One listed unit with what the details sweep said about it.
///
/// The state stays the listing's: `show` reports `ActiveState` in its own
/// spelling and the listing already read it, so a second reading would be a
/// second opinion about the same word.
pub fn with_details(unit: &ServiceUnit, details: Option<&SystemdUnitDetails>) -> ServiceUnit {
    let Some(details) = details else {
        return unit.clone();
    };
    let enabled = match details.unit_file_state.as_deref() {
        Some("enabled" | "enabled-runtime") => Some(true),
        Some("disabled") => Some(false),
        _ => None,
    };
    let failed = unit.state == ServiceState::Failed;
    let mut merged = unit.clone();
    merged.sub_state = details.sub_state.clone().or_else(|| unit.sub_state.clone());
    merged.unit_file_state = details.unit_file_state.clone();
    merged.set_enabled(enabled);
    merged.result = failed.then(|| details.result.clone()).flatten();
    merged.exit_status = (failed && details.result.as_deref() == Some("exit-code"))
        .then_some(details.exit_status)
        .flatten();
    merged.memory_bytes = details.memory_bytes;
    merged.since_millis = match unit.state {
        ServiceState::Running => details.active_enter_millis,
        ServiceState::Stopped | ServiceState::Failed => details.inactive_enter_millis,
        ServiceState::Starting => details.inactive_exit_millis,
        ServiceState::Stopping => details.active_exit_millis,
        ServiceState::Unknown => None,
    };
    merged.next_elapse_millis = (unit.unit_type == ServiceUnitType::Timer)
        .then_some(details.next_elapse_millis)
        .flatten();
    merged
}
// ---------------------------------------------------------------------------
// OpenRC
// ---------------------------------------------------------------------------

/// Every executable init script of both directories OpenRC reads.
pub const OPENRC_CATALOG_SCRIPT: &str = r#"
for directory in /etc/init.d /usr/local/etc/init.d; do
  [ -d "$directory" ] || continue
  for path in "$directory"/*; do
    [ -f "$path" ] && [ -x "$path" ] || continue
    printf '%s\n' "${path##*/}"
  done
done
"#;

/// `rc-status`'s own listing, without the live-service table: the states are
/// what this is for, and `-C` is what asks for them in the stable form.
pub const OPENRC_STATUS_COMMAND: &str = "rc-status -s -C";
pub const OPENRC_STARTUP_COMMAND: &str = "rc-update show";

/// The three commands an OpenRC listing is assembled from.
pub struct OpenRcOutputs<'a> {
    pub catalog: &'a CommandOutput,
    pub status: &'a CommandOutput,
    pub startup: &'a CommandOutput,
}

pub fn parse_openrc_listing(
    outputs: &OpenRcOutputs<'_>,
) -> Result<ServiceListing, ServiceLoadError> {
    // The statuses are the page, as systemd's listing is: a list of names with
    // no state has nothing to offer.
    if !outputs.status.succeeded {
        return Err(ServiceLoadError {
            detail: outputs.status.combined().trim().to_string(),
        });
    }
    let states = parse_openrc_status(&outputs.status.stdout);

    let can_report_startup = outputs.startup.succeeded;
    let enabled_names = if can_report_startup {
        parse_openrc_enabled(&outputs.startup.stdout)
    } else {
        BTreeSet::new()
    };
    let catalog = if outputs.catalog.succeeded {
        parse_openrc_catalog(&outputs.catalog.stdout)
    } else {
        BTreeSet::new()
    };

    // Every name either source knows: a script with no state is still a
    // service, and a state with no script is one whose file this account
    // cannot list.
    let names: BTreeSet<&String> = catalog.iter().chain(states.keys()).collect();
    let detail = [
        (!outputs.catalog.succeeded).then(|| outputs.catalog.combined().trim().to_string()),
        (!can_report_startup).then(|| outputs.startup.combined().trim().to_string()),
    ]
    .into_iter()
    .flatten()
    .filter(|part| !part.is_empty())
    .collect::<Vec<_>>()
    .join("\n");

    let mut units = names
        .into_iter()
        .map(|name| {
            let state = states.get(name).copied().unwrap_or(ServiceState::Unknown);
            let mut unit = ServiceUnit::new(
                name.as_str(),
                ServiceUnitType::Service,
                ServiceScope::System,
                state,
            );
            // Cannot report it is not the same as "not registered", and a
            // false would offer to enable what may already be enabled.
            unit.set_enabled(can_report_startup.then(|| enabled_names.contains(name)));
            unit
        })
        .collect::<Vec<_>>();
    units.sort_by(compare_services);

    let complete = can_report_startup && outputs.catalog.succeeded;
    Ok(ServiceListing {
        units,
        notice: (!complete).then_some(ServiceListingNotice::DetailsUnavailable),
        detail: (!detail.is_empty()).then_some(detail),
        sampled_at_millis: None,
    })
}

pub fn parse_openrc_catalog(output: &str) -> BTreeSet<String> {
    output
        .split('\n')
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect()
}

/// `acpid  [  started  ]` per line — `rc-status -s`'s own table.
pub fn parse_openrc_status(output: &str) -> HashMap<String, ServiceState> {
    static STATUS_LINE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^\s*(\S+)\s+\[\s*([^\]]+)\]\s*$").expect("rc-status regex"));
    let normalized = crate::common::normalize_newlines(output);
    let mut states = HashMap::new();
    for line in normalized.split('\n') {
        let Some(captures) = STATUS_LINE.captures(line) else {
            continue;
        };
        states.insert(
            captures[1].to_string(),
            ServiceState::from_openrc(&captures[2]),
        );
    }
    states
}

/// `rc-update show`'s `name | runlevel ...` table — the services registered for
/// startup.
///
/// The header row's own first column is the word `service`, and a service named
/// that would be indistinguishable from it; the runlevel column being empty is
/// what says a row carries nothing.
pub fn parse_openrc_enabled(output: &str) -> BTreeSet<String> {
    static STARTUP_LINE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^\s*([^\s|]+)\s*\|\s*(.+)$").expect("rc-update regex"));
    let normalized = crate::common::normalize_newlines(output);
    let mut services = BTreeSet::new();
    for line in normalized.split('\n') {
        let Some(captures) = STARTUP_LINE.captures(line) else {
            continue;
        };
        let name = &captures[1];
        if name.eq_ignore_ascii_case("service") {
            continue;
        }
        if !captures[2].trim().is_empty() {
            services.insert(name.to_string());
        }
    }
    services
}

// ---------------------------------------------------------------------------
// Dinit
// ---------------------------------------------------------------------------

/// Where Dinit looks for service descriptions, per daemon (dinit(8)).
fn dinit_directories(scope: ServiceScope) -> &'static str {
    match scope {
        ServiceScope::System => {
            "/etc/dinit.d /run/dinit.d /usr/local/lib/dinit.d /lib/dinit.d /usr/lib/dinit.d"
        }
        ServiceScope::User => {
            "\"${XDG_CONFIG_HOME:-$HOME/.config}/dinit.d\" /etc/dinit.d/user /usr/lib/dinit.d/user /usr/local/lib/dinit.d/user"
        }
    }
}

/// Every service description of one daemon (`svc` lines, templates ending in
/// `@` skipped), and the `boot` service's `waits-for.d` directory with what it
/// holds (`bootd`, `enabled` lines): what `dinitctl enable` adds to.
pub fn dinit_catalog_script(scope: ServiceScope) -> String {
    format!(
        r#"dirs="{dirs}"
eval "set -- $dirs"
for d in "$@"; do
  [ -d "$d" ] || continue
  for f in "$d"/*; do
    [ -f "$f" ] || continue
    case "${{f##*/}}" in *@) continue ;; esac
    printf 'svc\t%s\n' "${{f##*/}}"
  done
done
for d in "$@"; do
  [ -f "$d/boot" ] || continue
  w=$(sed -n 's/^[[:space:]]*waits-for\.d[[:space:]]*[=:][[:space:]]*//p' "$d/boot" | head -n 1)
  if [ -n "$w" ]; then
    case "$w" in /*) ;; *) w="$d/$w" ;; esac
    printf 'bootd\t%s\n' "$w"
    for f in "$w"/*; do
      if [ -e "$f" ] || [ -L "$f" ]; then printf 'enabled\t%s\n' "${{f##*/}}"; fi
    done
  fi
  break
done
"#,
        dirs = dinit_directories(scope)
    )
}

/// The commands of one Dinit scope: `dinitctl list` (as root where possible
/// for the system daemon, whose socket is usually root-only) and the catalog.
fn dinit_commands(scope: ServiceScope) -> [(&'static str, String); 2] {
    let list = format!("{} list", ServiceManagerType::dinitctl(scope));
    let catalog = dinit_catalog_script(scope);
    match scope {
        ServiceScope::System => [
            ("system_list", prefer_root(&list)),
            (
                "system_catalog",
                format!("sh -c {}", single_quote(&catalog)),
            ),
        ],
        ServiceScope::User => [
            ("user_list", list),
            ("user_catalog", format!("sh -c {}", single_quote(&catalog))),
        ],
    }
}

/// One `dinitctl list` row: `[{+}     ] web (pid: 28069)`.
///
/// The eight characters inside the brackets are three columns: started
/// (`+`, or `s` when skipped), a transition (`<<` starting, `>>` stopping)
/// and stopped (`-`, or `X` when it failed to start); braces mark the target
/// state. What follows the name in parentheses is the process or its exit.
pub fn parse_dinit_row(line: &str) -> Option<(String, ServiceState, Option<String>)> {
    let line = line.trim_end_matches('\r');
    let rest = line.strip_prefix('[')?;
    let inner: Vec<char> = rest.chars().take(8).collect();
    if inner.len() != 8 || rest.chars().nth(8) != Some(']') {
        return None;
    }
    let after: String = rest.chars().skip(9).collect();
    let mut words = after.trim_start().splitn(2, ' ');
    let name = words.next().filter(|name| !name.is_empty())?.to_string();
    let detail = words
        .next()
        .map(str::trim)
        .and_then(|tail| {
            tail.strip_prefix('(')
                .and_then(|tail| tail.strip_suffix(')'))
        })
        .map(str::to_string);
    let transition: String = inner[3..5].iter().collect();
    let state = if matches!(inner[1], '+' | 's') {
        ServiceState::Running
    } else if transition == "<<" {
        ServiceState::Starting
    } else if transition == ">>" {
        ServiceState::Stopping
    } else if inner[6] == 'X' {
        ServiceState::Failed
    } else if inner[6] == '-' {
        ServiceState::Stopped
    } else {
        ServiceState::Unknown
    };
    Some((name, state, detail))
}

/// What a Dinit catalog walk printed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DinitCatalog {
    pub services: BTreeSet<String>,
    /// The `boot` service's `waits-for.d`, when it declares one.
    pub boot_directory: Option<String>,
    pub enabled: BTreeSet<String>,
}

pub fn parse_dinit_catalog(output: &str) -> DinitCatalog {
    let mut catalog = DinitCatalog::default();
    for line in output.lines() {
        match line.trim_end_matches('\r').split_once('\t') {
            Some(("svc", name)) if !name.is_empty() => {
                catalog.services.insert(name.to_string());
            }
            Some(("bootd", dir)) if !dir.is_empty() => {
                catalog.boot_directory = Some(dir.to_string())
            }
            Some(("enabled", name)) if !name.is_empty() => {
                catalog.enabled.insert(name.to_string());
            }
            _ => {}
        }
    }
    catalog
}

fn dinit_scope_units(
    list: &CommandOutput,
    catalog: &CommandOutput,
    scope: ServiceScope,
) -> (Vec<ServiceUnit>, bool) {
    let catalog_read = catalog.succeeded;
    let catalog = if catalog_read {
        parse_dinit_catalog(&catalog.stdout)
    } else {
        DinitCatalog::default()
    };
    let mut loaded = HashMap::new();
    for line in list.stdout.lines() {
        if let Some((name, state, detail)) = parse_dinit_row(line) {
            loaded.insert(name, (state, detail));
        }
    }
    let names: BTreeSet<&String> = catalog.services.iter().chain(loaded.keys()).collect();
    let units = names
        .into_iter()
        .map(|name| {
            // A description that is not loaded is a stopped service.
            let (state, detail) = loaded
                .get(name)
                .cloned()
                .unwrap_or((ServiceState::Stopped, None));
            let mut unit = ServiceUnit::new(name.as_str(), ServiceUnitType::Service, scope, state);
            if state == ServiceState::Failed {
                unit.result = detail;
            } else {
                unit.sub_state = detail;
            }
            if catalog.boot_directory.is_some() && name != "boot" {
                unit.set_enabled(Some(catalog.enabled.contains(name)));
            }
            unit
        })
        .collect();
    (units, catalog_read)
}

/// The four commands a Dinit listing is assembled from.
pub struct DinitOutputs<'a> {
    pub system_list: &'a CommandOutput,
    pub system_catalog: &'a CommandOutput,
    pub user_list: &'a CommandOutput,
    pub user_catalog: &'a CommandOutput,
}

/// Either daemon may be absent — a user instance on a systemd machine, or no
/// user session — so the listing fails only when neither answered.
pub fn parse_dinit_listing(outputs: &DinitOutputs<'_>) -> Result<ServiceListing, ServiceLoadError> {
    let system_ok = outputs.system_list.succeeded;
    let user_ok = outputs.user_list.succeeded;
    if !system_ok && !user_ok {
        return Err(ServiceLoadError {
            detail: outputs.system_list.combined().trim().to_string(),
        });
    }
    let mut units = Vec::new();
    let mut complete = true;
    for (ok, list, catalog, scope) in [
        (
            system_ok,
            outputs.system_list,
            outputs.system_catalog,
            ServiceScope::System,
        ),
        (
            user_ok,
            outputs.user_list,
            outputs.user_catalog,
            ServiceScope::User,
        ),
    ] {
        if ok {
            let (scope_units, catalog_read) = dinit_scope_units(list, catalog, scope);
            complete &= catalog_read;
            units.extend(scope_units);
        }
    }
    units.sort_by(compare_services);
    let (notice, detail) = if !user_ok {
        (
            Some(ServiceListingNotice::UserScopeUnavailable),
            outputs.user_list.detail(),
        )
    } else if !system_ok {
        (
            Some(ServiceListingNotice::SystemScopeUnavailable),
            outputs.system_list.detail(),
        )
    } else if !complete {
        (Some(ServiceListingNotice::DetailsUnavailable), None)
    } else {
        (None, None)
    };
    Ok(ServiceListing {
        units,
        notice,
        detail,
        sampled_at_millis: None,
    })
}

// ---------------------------------------------------------------------------
// s6 supervision
// ---------------------------------------------------------------------------

/// Every service directory of a scan directory with `s6-svstat -o`'s answer:
/// `name\tup wantedup normallyup pid exitcode signal`, or `name\tunknown`
/// where the supervisor is not running or its state is unreadable.
pub fn s6_listing_script(scandir: &str) -> String {
    format!(
        r#"D={dir}
cd "$D" || exit 1
for s in *; do
  [ -d "$s" ] || continue
  st=$(s6-svstat -o up,wantedup,normallyup,pid,exitcode,signal "$D/$s" 2>/dev/null) || st=unknown
  printf '%s\t%s\n' "$s" "$st"
done
"#,
        dir = single_quote(scandir)
    )
}

/// One row's state. A service that wants to be up and is down after a
/// non-zero exit or a signal is in a crash loop: failed. A deliberate stop
/// (`s6-svc -d`) also ends in SIGTERM, but then it no longer wants up.
pub fn parse_s6_status(fields: &str) -> (ServiceState, Option<bool>) {
    let parts: Vec<&str> = fields.split_whitespace().collect();
    let [up, wanted, normally, _pid, exit, signal] = parts[..] else {
        return (ServiceState::Unknown, None);
    };
    let flag = |value: &str| match value {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    };
    let (Some(up), Some(wanted)) = (flag(up), flag(wanted)) else {
        return (ServiceState::Unknown, None);
    };
    let crashed =
        exit.parse::<i64>().is_ok_and(|code| code > 0) || (signal != "NA" && !signal.is_empty());
    let state = match (up, wanted) {
        (true, true) => ServiceState::Running,
        (true, false) => ServiceState::Stopping,
        (false, true) if crashed => ServiceState::Failed,
        (false, true) => ServiceState::Starting,
        (false, false) => ServiceState::Stopped,
    };
    (state, flag(normally))
}

pub fn parse_s6_listing(
    scandir: &str,
    output: &CommandOutput,
) -> Result<ServiceListing, ServiceLoadError> {
    if !output.succeeded {
        return Err(ServiceLoadError {
            detail: output.combined().trim().to_string(),
        });
    }
    let mut unreadable = false;
    let mut units: Vec<ServiceUnit> = output
        .stdout
        .lines()
        .filter_map(|line| line.trim_end_matches('\r').split_once('\t'))
        .filter(|(name, _)| !name.is_empty() && !name.starts_with('.'))
        .map(|(name, fields)| {
            let (state, normally_up) = parse_s6_status(fields);
            unreadable |= state == ServiceState::Unknown;
            let mut unit =
                ServiceUnit::new(name, ServiceUnitType::Service, ServiceScope::System, state);
            unit.control = Some(format!("{}/{name}", scandir.trim_end_matches('/')));
            unit.unit_file_state =
                normally_up.map(|up| if up { "normally up" } else { "normally down" }.to_string());
            unit.actions.retain(|action| s6_offers(*action, state));
            unit
        })
        .collect();
    units.sort_by(compare_services);
    Ok(ServiceListing {
        units,
        notice: unreadable.then_some(ServiceListingNotice::DetailsUnavailable),
        detail: None,
        sampled_at_millis: None,
    })
}

/// `s6-svc -r` signals a running process; on a down service it does nothing.
fn s6_offers(action: ServiceAction, state: ServiceState) -> bool {
    match action {
        ServiceAction::Restart => state == ServiceState::Running,
        ServiceAction::Enable | ServiceAction::Disable => false,
        ServiceAction::Start | ServiceAction::Stop => true,
    }
}

// ---------------------------------------------------------------------------
// s6-rc
// ---------------------------------------------------------------------------

/// The live database's longruns and oneshots and the active set, as three
/// marked sections. Internal `s6rc-*` services are dropped by the parser.
pub fn s6rc_listing_script(live: &str) -> String {
    format!(
        r#"L={live}
echo '#longruns'; s6-rc-db -l "$L" list longruns || exit 1
echo '#oneshots'; s6-rc-db -l "$L" list oneshots || exit 1
echo '#active'; s6-rc -l "$L" -a list || exit 1
"#,
        live = single_quote(live)
    )
}

pub fn parse_s6rc_listing(
    live: &str,
    output: &CommandOutput,
) -> Result<ServiceListing, ServiceLoadError> {
    if !output.succeeded {
        return Err(ServiceLoadError {
            detail: output.combined().trim().to_string(),
        });
    }
    let mut section = "";
    let (mut longruns, mut oneshots, mut active) =
        (BTreeSet::new(), BTreeSet::new(), BTreeSet::new());
    for line in output
        .stdout
        .lines()
        .map(|line| line.trim_end_matches('\r').trim())
    {
        if let Some(name) = line.strip_prefix('#') {
            section = match name {
                "longruns" => "longruns",
                "oneshots" => "oneshots",
                "active" => "active",
                _ => "",
            };
            continue;
        }
        if line.is_empty() || line.starts_with("s6rc-") {
            continue;
        }
        match section {
            "longruns" => longruns.insert(line.to_string()),
            "oneshots" => oneshots.insert(line.to_string()),
            "active" => active.insert(line.to_string()),
            _ => false,
        };
    }
    let mut units: Vec<ServiceUnit> = longruns
        .iter()
        .map(|name| (name, ServiceUnitType::Service))
        .chain(oneshots.iter().map(|name| (name, ServiceUnitType::Oneshot)))
        .map(|(name, unit_type)| {
            let state = if active.contains(name) {
                ServiceState::Running
            } else {
                ServiceState::Stopped
            };
            let mut unit = ServiceUnit::new(name.as_str(), unit_type, ServiceScope::System, state);
            unit.control = Some(live.to_string());
            unit.actions.retain(|action| match action {
                ServiceAction::Restart => {
                    unit_type == ServiceUnitType::Service && state == ServiceState::Running
                }
                ServiceAction::Enable | ServiceAction::Disable => false,
                ServiceAction::Start | ServiceAction::Stop => true,
            });
            unit
        })
        .collect();
    units.sort_by(compare_services);
    Ok(ServiceListing {
        units,
        notice: None,
        detail: None,
        sampled_at_millis: None,
    })
}

// ---------------------------------------------------------------------------
// One listing, whichever the manager
// ---------------------------------------------------------------------------

/// The commands one listing of `manager` is read from, by the name
/// [`parse_listing`] reads each output under. They are independent of each
/// other. Each is a complete command line for the account's login shell.
pub fn listing_commands(manager: &DetectedManager) -> Vec<(&'static str, String)> {
    let script = |program: &str| format!("sh -c {}", single_quote(program));
    match manager.kind {
        ServiceManagerType::Systemd => [ServiceScope::System, ServiceScope::User]
            .into_iter()
            .flat_map(|scope| {
                let (list, details) = match scope {
                    ServiceScope::System => ("system_list", "system_details"),
                    ServiceScope::User => ("user_list", "user_details"),
                };
                [
                    (list, manager.kind.list_command(scope).unwrap_or_default()),
                    (
                        details,
                        manager.kind.details_command(scope).unwrap_or_default(),
                    ),
                ]
            })
            .collect(),
        ServiceManagerType::Openrc => vec![
            ("catalog", script(OPENRC_CATALOG_SCRIPT)),
            ("status", OPENRC_STATUS_COMMAND.to_string()),
            ("startup", OPENRC_STARTUP_COMMAND.to_string()),
        ],
        ServiceManagerType::Dinit => dinit_commands(ServiceScope::System)
            .into_iter()
            .chain(dinit_commands(ServiceScope::User))
            .collect(),
        ServiceManagerType::S6 => match &manager.location {
            Some(scandir) => vec![("listing", prefer_root(&s6_listing_script(scandir)))],
            None => Vec::new(),
        },
        ServiceManagerType::S6Rc => match &manager.location {
            Some(live) => vec![("listing", script(&s6rc_listing_script(live)))],
            None => Vec::new(),
        },
    }
}

/// The listing [`listing_commands`]' outputs make, by their names. One not
/// given counts as a command that failed.
pub fn parse_listing(
    manager: &DetectedManager,
    outputs: &HashMap<String, CommandOutput>,
) -> Result<ServiceListing, ServiceLoadError> {
    let not_run = CommandOutput::failed("not run");
    let out = |name: &str| outputs.get(name).unwrap_or(&not_run);
    let location = manager.location.as_deref().unwrap_or_default();
    match manager.kind {
        ServiceManagerType::Systemd => parse_systemd_listing(&SystemdOutputs {
            system_list: out("system_list"),
            system_details: out("system_details"),
            user_list: out("user_list"),
            user_details: out("user_details"),
        }),
        ServiceManagerType::Openrc => parse_openrc_listing(&OpenRcOutputs {
            catalog: out("catalog"),
            status: out("status"),
            startup: out("startup"),
        }),
        ServiceManagerType::Dinit => parse_dinit_listing(&DinitOutputs {
            system_list: out("system_list"),
            system_catalog: out("system_catalog"),
            user_list: out("user_list"),
            user_catalog: out("user_catalog"),
        }),
        ServiceManagerType::S6 => parse_s6_listing(location, out("listing")),
        ServiceManagerType::S6Rc => parse_s6rc_listing(location, out("listing")),
    }
}
