//! Server administration over pooled SSH connections, using the shared
//! `sbm_parser` generators and parsers.
//!
//! Status and service listings are read-only. A service action changes the
//! server, runs only after the person confirms it, and is never repeated when
//! its outcome is unknown. Root actions use `sudo -n`, so a machine that wants
//! a password refuses instead of prompting.

use std::collections::HashMap;

use ruserbox_ssh::{ExecError, ExecOutput};
use sbm_parser::{
    ServerStatus, SystemType,
    libvirt::{self, Guest, PowerAction, VirtError},
    output::CommandOutput,
    script::{parse_script_output, shell_quote_unix, status_program, sudo_password_rejected},
    service::{
        self, DetectedManager, ServiceAction, ServiceListing, ServiceManagerType, ServiceUnit,
        listing_commands, parse_listing, parse_probe,
    },
};

use super::connections::Batch;

/// Disks and services shown at once; the rest are summarized.
pub const MAX_SHOWN_DISKS: usize = 16;
const MAX_ERROR_CHARS: usize = 300;

/// One status reading, reduced to what the machine page shows.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StatusSummary {
    pub host: Option<String>,
    pub system: Option<String>,
    pub uptime: Option<String>,
    pub cpu_brand: Option<String>,
    pub cores: usize,
    /// Busy and total ticks of the summary CPU line, cumulative since boot.
    pub cpu_ticks: Option<(u64, u64)>,
    /// Used and total memory in KiB.
    pub memory: Option<(u64, u64)>,
    pub disks: Vec<DiskUse>,
    pub ips: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiskUse {
    pub mount: String,
    pub used_kib: u64,
    pub size_kib: u64,
    pub used_percent: u32,
}

impl StatusSummary {
    pub fn from_status(status: &ServerStatus) -> Self {
        let cpu_ticks = status.cpu.iter().find(|core| core.id == "cpu").map(|core| {
            let total = core.total();
            (total.saturating_sub(core.idle + core.iowait), total)
        });
        let mut disks: Vec<DiskUse> = status
            .disks
            .iter()
            .filter(|disk| disk.size > 0)
            .map(|disk| DiskUse {
                mount: disk.mount.clone(),
                used_kib: disk.used,
                size_kib: disk.size,
                used_percent: disk.used_percent,
            })
            .collect();
        disks.sort_by(|a, b| a.mount.cmp(&b.mount));
        disks.dedup_by(|a, b| a.mount == b.mount);
        Self {
            host: status.host.clone(),
            system: status.sys.clone(),
            uptime: status.uptime.clone(),
            cpu_brand: status.cpu_brand.first().map(|(brand, _)| brand.clone()),
            cores: status.cpu.iter().filter(|core| core.id != "cpu").count(),
            cpu_ticks,
            memory: status.mem.as_ref().map(|memory| {
                let avail = if memory.avail == 0 {
                    memory.free
                } else {
                    memory.avail
                };
                (memory.total.saturating_sub(avail), memory.total)
            }),
            disks,
            ips: status.ips.clone(),
        }
    }

    /// CPU use between an earlier reading and this one, in percent.
    pub fn cpu_percent_since(&self, earlier: &Self) -> Option<f64> {
        let ((busy, total), (busy0, total0)) = (self.cpu_ticks?, earlier.cpu_ticks?);
        let span = total.checked_sub(total0).filter(|span| *span > 0)?;
        Some(busy.checked_sub(busy0)? as f64 * 100.0 / span as f64)
    }

    /// Average CPU use since boot, for a first reading.
    pub fn cpu_percent_since_boot(&self) -> Option<f64> {
        let (busy, total) = self.cpu_ticks.filter(|(_, total)| *total > 0)?;
        Some(busy as f64 * 100.0 / total as f64)
    }
}

/// The status program, run through `sh` whatever the login shell is.
pub fn status_command() -> String {
    format!(
        "sh -c {}",
        shell_quote_unix(&status_program(SystemType::Linux))
    )
}

pub fn parse_status_output(output: &ExecOutput) -> Result<StatusSummary, String> {
    let raw = parse_script_output(&String::from_utf8_lossy(&output.stdout));
    let system = match raw.get(sbm_parser::commands::ECHO).map(|echo| echo.trim()) {
        Some("__linux") => SystemType::Linux,
        Some("__bsd") => SystemType::Bsd,
        _ => {
            return Err(format!(
                "The server did not run the status program (exit status {}){}",
                output.exit_status,
                stderr_suffix(&output.stderr)
            ));
        }
    };
    Ok(StatusSummary::from_status(&sbm_parser::parse_status(
        system, &raw,
    )))
}

/// A machine's services as its manager reports them.
#[derive(Clone, Debug, PartialEq)]
pub struct Services {
    /// The manager this listing came from.
    pub manager: DetectedManager,
    /// Every manager the machine offers; more than one lets the person choose.
    pub available: Vec<DetectedManager>,
    pub description: String,
    pub listing: ServiceListing,
}

const SUPPORTED: &str = "systemd, OpenRC, Dinit, s6 or s6-rc";

/// Detect the service managers, then read the listing of `preferred` when
/// the machine offers it, else of the default one, on one connection.
pub async fn list_services(
    batch: &Batch,
    preferred: Option<&DetectedManager>,
) -> Result<Result<Services, String>, ExecError> {
    let detect = batch
        .execute(&format!(
            "sh -c {}",
            shell_quote_unix(service::DETECT_SCRIPT)
        ))
        .await?;
    let probe = parse_probe(&String::from_utf8_lossy(&detect.stdout));
    let manager = match preferred.filter(|wanted| probe.available.contains(wanted)) {
        Some(wanted) => wanted.clone(),
        None => match probe.select(None) {
            Some(found) => found.clone(),
            None => {
                return Ok(Err(if probe.unsupported.is_empty() {
                    format!("No supported service manager was found ({SUPPORTED})")
                } else {
                    format!(
                        "{} is not a supported service manager ({SUPPORTED})",
                        probe.unsupported.join(", ")
                    )
                }));
            }
        },
    };
    let mut outputs = HashMap::new();
    for (name, command) in listing_commands(&manager) {
        let output = batch.execute(&command).await?;
        outputs.insert(name.to_owned(), command_output(output));
    }
    let description = match &manager.location {
        Some(location) => format!("{} at {location}", probe.description()),
        None => probe.description(),
    };
    Ok(parse_listing(&manager, &outputs)
        .map(|listing| Services {
            manager,
            available: probe.available.clone(),
            description,
            listing,
        })
        .map_err(|error| format!("Could not read the service list: {error}")))
}

/// The command for one confirmed action. Root actions run directly as root
/// or through `sudo -n`.
pub fn action_command(
    manager: ServiceManagerType,
    unit: &ServiceUnit,
    action: ServiceAction,
) -> Result<String, String> {
    let refused = || {
        format!(
            "{} is not offered for {} in its current state",
            action.as_str(),
            unit.full_name
        )
    };
    if !unit.actions.contains(&action) {
        return Err(refused());
    }
    let command = manager.command_for(unit, action).ok_or_else(refused)?;
    Ok(if manager.needs_root(unit) {
        service::as_root(&command)
    } else {
        command
    })
}

pub fn action_result(output: &ExecOutput) -> Result<(), String> {
    if output.exit_status == 0 {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    if sudo_password_rejected(&stderr) || stderr.contains("sudo: a terminal is required") {
        return Err(
            "This action needs root, and sudo asked for a password. Run it from a \
                    terminal on this machine instead"
                .into(),
        );
    }
    Err(format!(
        "The service manager exited with status {}{}",
        output.exit_status,
        stderr_suffix(&output.stderr)
    ))
}

/// The libvirt guests this account can manage (`qemu:///system`).
pub fn guests_command() -> String {
    format!(
        "sh -c {}",
        shell_quote_unix(&libvirt::overview_script(libvirt::SYSTEM_URI))
    )
}

pub fn parse_guests(output: &ExecOutput) -> Result<Vec<Guest>, String> {
    libvirt::parse_overview(&String::from_utf8_lossy(&output.stdout))
        .map(|overview| libvirt::guests(&overview))
        .map_err(|error| virt_message(&error))
}

/// The `virsh` scripts for one confirmed power action, in order. A crashed
/// guest is destroyed before it starts.
pub fn power_scripts(guest: &Guest, action: PowerAction) -> Result<Vec<(bool, String)>, String> {
    let plan = libvirt::power_plan(guest, action).ok_or_else(|| {
        format!(
            "{action:?} is not offered for {} in its current state",
            guest.name
        )
    })?;
    let last = plan.len() - 1;
    Ok(plan
        .into_iter()
        .enumerate()
        .map(|(index, step)| {
            // Only a preparatory destroy may find the guest already gone.
            let tolerate_stopped = index < last;
            let script = libvirt::action_script(libvirt::SYSTEM_URI, step, &guest.id);
            (
                tolerate_stopped,
                format!("sh -c {}", shell_quote_unix(&script)),
            )
        })
        .collect())
}

pub fn power_result(output: &ExecOutput, tolerate_stopped: bool) -> Result<(), String> {
    match libvirt::parse_action(&String::from_utf8_lossy(&output.stdout)) {
        Ok(()) => Ok(()),
        Err(VirtError::InvalidState { .. }) if tolerate_stopped => Ok(()),
        Err(error) => Err(virt_message(&error)),
    }
}

fn virt_message(error: &VirtError) -> String {
    match error {
        VirtError::NotInstalled => "virsh is not installed on this machine".into(),
        VirtError::PermissionDenied { message } => format!(
            "libvirt refused this account ({message}). Add it to the libvirt group on the server"
        ),
        error => format!("libvirt: {error}"),
    }
}

fn command_output(output: ExecOutput) -> CommandOutput {
    CommandOutput {
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        succeeded: output.exit_status == 0,
    }
}

fn stderr_suffix(stderr: &[u8]) -> String {
    let text = String::from_utf8_lossy(stderr);
    let text = text.trim();
    if text.is_empty() {
        return String::new();
    }
    let short: String = text.chars().take(MAX_ERROR_CHARS).collect();
    format!(": {short}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use sbm_parser::service::{ServiceScope, ServiceState, ServiceUnitType};

    fn output(stdout: &str, stderr: &str, exit_status: u32) -> ExecOutput {
        ExecOutput {
            stdout: stdout.as_bytes().to_vec(),
            stderr: stderr.as_bytes().to_vec(),
            exit_status,
        }
    }

    #[test]
    fn status_program_output_is_summarized() {
        let program = std::process::Command::new("sh")
            .arg("-c")
            .arg(status_program(SystemType::Linux))
            .output()
            .unwrap();
        let first =
            parse_status_output(&output(&String::from_utf8_lossy(&program.stdout), "", 0)).unwrap();
        assert!(first.cores > 0);
        let (used, total) = first.memory.unwrap();
        assert!(used <= total && total > 0);
        let percent = first.cpu_percent_since_boot().unwrap();
        assert!((0.0..=100.0).contains(&percent));
        let mut later = first.clone();
        let (busy, total) = first.cpu_ticks.unwrap();
        later.cpu_ticks = Some((busy + 25, total + 100));
        assert_eq!(later.cpu_percent_since(&first), Some(25.0));
        assert_eq!(first.cpu_percent_since(&later), None);

        let error = parse_status_output(&output("", "sh: not found", 127)).unwrap_err();
        assert!(error.contains("exit status 127") && error.contains("sh: not found"));
    }

    #[test]
    fn libvirt_listing_and_power_plans_follow_the_shared_rules() {
        assert_eq!(
            parse_guests(&output(
                &format!("{}\n", sbm_parser::script::cmd_marker(libvirt::KEY_MISSING)),
                "",
                0
            ))
            .unwrap_err(),
            "virsh is not installed on this machine"
        );
        let mut guest = Guest {
            id: "8f1c-uuid".into(),
            name: "web".into(),
            state: libvirt::GuestState::Stopped,
            state_reason: Some("crashed".into()),
            vcpu: None,
            mem_bytes: None,
            autostart: false,
            persistent: true,
            actions: [PowerAction::Start, PowerAction::ForceStop].into(),
        };
        let scripts = power_scripts(&guest, PowerAction::Start).unwrap();
        assert_eq!(scripts.len(), 2);
        assert!(scripts[0].0 && scripts[0].1.contains("destroy"));
        assert!(!scripts[1].0 && scripts[1].1.contains("start"));
        assert!(scripts[1].1.contains("8f1c-uuid"));
        guest.actions.remove(&PowerAction::Start);
        assert!(power_scripts(&guest, PowerAction::Start).is_err());
    }

    #[test]
    fn root_actions_use_noninteractive_sudo_and_only_offered_actions_run() {
        let mut unit = ServiceUnit::new(
            "nginx",
            ServiceUnitType::Service,
            ServiceScope::System,
            ServiceState::Running,
        );
        unit.set_enabled(Some(true));
        let command =
            action_command(ServiceManagerType::Systemd, &unit, ServiceAction::Restart).unwrap();
        assert!(command.starts_with("sh -c "));
        assert!(command.contains("sudo -n sh -c"));
        assert!(command.contains("systemctl restart"));
        assert!(action_command(ServiceManagerType::Systemd, &unit, ServiceAction::Start).is_err());

        let user = ServiceUnit::new(
            "sync",
            ServiceUnitType::Service,
            ServiceScope::User,
            ServiceState::Stopped,
        );
        let command =
            action_command(ServiceManagerType::Systemd, &user, ServiceAction::Start).unwrap();
        assert!(!command.contains("sudo"));
        assert!(command.contains("--user"));

        assert_eq!(action_result(&output("", "", 0)), Ok(()));
        let refused = action_result(&output("", "sudo: a password is required\n", 1)).unwrap_err();
        assert!(refused.contains("asked for a password"));
        let failed = action_result(&output("", "Unit nginx.service not found.", 5)).unwrap_err();
        assert!(failed.contains("status 5") && failed.contains("not found"));
    }
}
