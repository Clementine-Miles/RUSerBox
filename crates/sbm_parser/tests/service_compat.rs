//! The service module against what `systemctl` printed on a real machine
//! (`tests/fixtures/systemd/`) and what OpenRC, Dinit, s6 and s6-rc printed
//! in an Alpine root (`tests/fixtures/init/`). Ported from the app's Dart
//! tests (`test/unit/server/service_manager_test.dart`, deleted with the Dart
//! managers once the FFI result was asserted identical on every input they
//! used).
//!
//! Read at runtime, not `include_str!`, like the other fixture suites here.

use std::collections::HashMap;

use sbm_parser::output::CommandOutput;
use sbm_parser::service::*;

const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/systemd/");

fn fixture(name: &str) -> String {
    let path = format!("{FIXTURES}{name}");
    std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("{path}: {error}"))
}

/// The systemd fixture's listing and details, as the agent would have them.
fn systemd_outputs(list: &str, details: &str) -> (CommandOutput, CommandOutput) {
    (CommandOutput::ok(list), CommandOutput::ok(details))
}

fn listing_of(
    system_list: &CommandOutput,
    system_details: &CommandOutput,
    user_list: &CommandOutput,
    user_details: &CommandOutput,
) -> Result<ServiceListing, ServiceLoadError> {
    parse_systemd_listing(&SystemdOutputs {
        system_list,
        system_details,
        user_list,
        user_details,
    })
}

#[test]
fn the_systemd_fixture_reads_as_one_listing() {
    let (list, details) = systemd_outputs(&fixture("list_units.txt"), &fixture("show.txt"));
    // The user scope on the machine this was captured from has nothing in it.
    let empty = CommandOutput::ok("");
    let listing = listing_of(&list, &details, &empty, &empty).expect("listed");

    assert!(listing.notice.is_none(), "{:?}", listing.notice);
    assert_eq!(listing.detail, None);
    assert_eq!(listing.units.len(), 11);
    // The machine's clock comes along, for the consumer to shift by.
    assert_eq!(listing.sampled_at_millis, Some(1_789_578_763_000));

    // Running first, then by name; the two scopes are the same here.
    let names: Vec<&str> = listing
        .units
        .iter()
        .map(|unit| unit.name.as_str())
        .collect();
    assert_eq!(
        names,
        [
            "dbus",
            "dbus",
            "nscd",
            "sbrun",
            "sbtimer",
            "systemd-journald",
            "systemd-journald",
            "systemd-tmpfiles-clean",
            "sbfail",
            "sbtimer",
            "systemd-tmpfiles-clean",
        ]
    );

    let by_key: HashMap<String, &ServiceUnit> = listing
        .units
        .iter()
        .map(|unit| (unit.key(), unit))
        .collect();

    // A transient unit that exited 3: every field the details sweep fills.
    let failed = by_key["system:sbfail.service"];
    assert_eq!(failed.unit_type, ServiceUnitType::Service);
    assert_eq!(failed.state, ServiceState::Failed);
    assert_eq!(failed.scope, ServiceScope::System);
    assert_eq!(failed.description.as_deref(), Some("Fails on purpose"));
    assert_eq!(failed.sub_state.as_deref(), Some("failed"));
    assert_eq!(failed.result.as_deref(), Some("exit-code"));
    assert_eq!(failed.exit_status, Some(3));
    assert_eq!(failed.unit_file_state.as_deref(), Some("transient"));
    // `transient` is neither enabled nor disabled, so neither is offered.
    assert_eq!(failed.enabled, None);
    assert_eq!(failed.startup(), Some("transient"));
    assert_eq!(failed.actions, [ServiceAction::Restart]);
    assert_eq!(failed.memory_bytes, None);
    // The instant as the machine printed it, with no shift: the Dart port moves
    // it onto the device's clock, and the fixture test asserts that shifted
    // value. 2026-09-16 17:12:26 UTC.
    assert_eq!(failed.since_millis, Some(1_789_578_746_000));

    let journald = by_key["system:systemd-journald.service"];
    assert_eq!(journald.state, ServiceState::Running);
    assert_eq!(journald.memory_bytes, Some(12_386_304));
    // `success` explains nothing, so it is not kept.
    assert_eq!(journald.result, None);
    assert_eq!(journald.exit_status, None);
    assert_eq!(journald.enabled, Some(true));
    assert_eq!(journald.startup(), Some("enabled"));
    assert_eq!(
        journald.actions,
        [
            ServiceAction::Stop,
            ServiceAction::Restart,
            ServiceAction::Disable
        ]
    );

    // `[not set]` is not zero bytes.
    assert_eq!(by_key["system:dbus.socket"].memory_bytes, None);
    assert_eq!(
        by_key["system:dbus.socket"].unit_type,
        ServiceUnitType::Socket
    );
    assert_eq!(by_key["system:dbus.socket"].enabled, None);
    assert_eq!(by_key["system:dbus.socket"].startup(), Some("linked"));

    // A timer, with no next elapse: the fixture's is monotonic, which systemd
    // prints as an empty value.
    let timer = by_key["system:sbtimer.timer"];
    assert_eq!(timer.unit_type, ServiceUnitType::Timer);
    assert_eq!(timer.state, ServiceState::Running);
    assert_eq!(timer.sub_state.as_deref(), Some("waiting"));
    assert_eq!(timer.next_elapse_millis, None);
    // Not a timer, so the column is not read for it at all.
    assert_eq!(by_key["system:sbrun.service"].next_elapse_millis, None);
    assert_eq!(by_key["system:sbrun.service"].memory_bytes, Some(950_272));

    let stopped = by_key["system:sbtimer.service"];
    assert_eq!(stopped.state, ServiceState::Stopped);
    assert_eq!(stopped.since_millis, None);
}

#[test]
fn the_details_sweep_reports_the_server_clock_it_was_taken_on() {
    let details = parse_details(&fixture("show.txt"));
    assert_eq!(details.sampled_at_millis, Some(1_789_578_763_000));
    assert_eq!(details.units.len(), 9);
    // The fixture's own timestamps are 17 s behind the clock line above, which
    // is what a caller differences against.
    assert_eq!(
        details.sampled_at_millis.unwrap()
            - details.units["sbfail.service"].active_enter_millis.unwrap(),
        17_000
    );

    // Without the clock line the properties are taken as they are, and there is
    // nothing to anchor a duration to.
    let without_clock = parse_details(
        "Id=nginx.service\nSubState=running\nActiveEnterTimestamp=Wed 2026-09-16 17:12:26 UTC\n\n",
    );
    assert_eq!(without_clock.sampled_at_millis, None);
    assert_eq!(
        without_clock.units["nginx.service"].active_enter_millis,
        Some(1_789_578_746_000)
    );
}

#[test]
fn a_unit_file_state_is_not_the_only_word_for_enabled() {
    let output = "Id=a.service\nUnitFileState=enabled-runtime\n\nId=b.service\nUnitFileState=disabled\n\nId=c.service\nUnitFileState=masked\n\nId=d.service\nUnitFileState=static\n\n";
    let details = parse_details(output);
    let running = |name: &str| {
        let mut unit = ServiceUnit::new(
            name,
            ServiceUnitType::Service,
            ServiceScope::System,
            ServiceState::Running,
        );
        unit.full_name = format!("{name}.service");
        with_details(&unit, details.units.get(&format!("{name}.service")))
    };

    assert_eq!(running("a").enabled, Some(true));
    assert_eq!(running("b").enabled, Some(false));
    assert_eq!(running("b").startup(), Some("disabled"));
    // `masked` and `static` are neither, and offering to enable either would
    // fail on the machine.
    assert_eq!(running("c").enabled, None);
    assert_eq!(running("c").startup(), Some("masked"));
    assert_eq!(running("d").enabled, None);
    assert_eq!(running("d").startup(), Some("static"));
    assert!(!running("c").actions.contains(&ServiceAction::Enable));
    assert!(!running("c").actions.contains(&ServiceAction::Disable));
}

#[test]
fn a_listing_that_failed_is_a_failure_and_a_details_sweep_that_failed_is_a_notice() {
    let (list, details) = systemd_outputs(&fixture("list_units.txt"), &fixture("show.txt"));
    let empty = CommandOutput::ok("");

    // The user scope is a notice: the machine has no user session, and every
    // system unit is still there.
    let user_failed = CommandOutput::new("", "channel closed\n", false);
    let listing = listing_of(&list, &details, &user_failed, &empty).expect("listed");
    assert_eq!(listing.units.len(), 11);
    assert_eq!(
        listing.notice,
        Some(ServiceListingNotice::UserScopeUnavailable)
    );
    assert_eq!(listing.detail.as_deref(), Some("channel closed"));

    // The details sweep is a notice too: the units are listed but not
    // described.
    let details_failed = CommandOutput::new("", "no such property\n", false);
    let listing = listing_of(&list, &details_failed, &empty, &empty).expect("listed");
    assert_eq!(listing.units.len(), 11);
    assert_eq!(
        listing.notice,
        Some(ServiceListingNotice::DetailsUnavailable)
    );
    // Nothing was read about them, so nothing is invented about them.
    let sshd = &listing.units[0];
    assert_eq!(sshd.enabled, None);
    assert_eq!(sshd.memory_bytes, None);

    // The system listing is the page: without it there is nothing to show.
    let system_failed = CommandOutput::new("", "systemctl: command not found\n", false);
    let error = listing_of(&system_failed, &details, &empty, &empty).expect_err("failed");
    assert!(error.detail.contains("systemctl: command not found"));
}

#[test]
fn only_the_managers_own_words_for_a_state_are_read() {
    // A row systemd printed for something this model does not carry, and one
    // whose state it does not name: both are dropped rather than guessed at.
    let units = parse_list_units(
        "unsupported.target loaded active active A target\n\
         odd.service loaded reloading reload A state no client draws\n\
         short.service loaded active\n\
         \n",
        ServiceScope::System,
    );
    assert!(units.is_empty());
}

#[test]
fn the_commands_are_the_ones_the_app_runs() {
    let system = ServiceManagerType::Systemd;
    assert_eq!(
        system.list_command(ServiceScope::System).unwrap(),
        "systemctl list-units --all --no-legend --no-pager --plain --type=service,socket,mount,timer"
    );
    assert_eq!(
        system.list_command(ServiceScope::User).unwrap(),
        "systemctl --user list-units --all --no-legend --no-pager --plain --type=service,socket,mount,timer"
    );
    let details = system.details_command(ServiceScope::System).unwrap();
    assert!(details.starts_with("date +%s; env TZ=UTC LC_ALL=C systemctl show --no-pager"));
    assert!(details.ends_with("-- '*.service' '*.socket' '*.mount' '*.timer'"));
    assert!(details.contains("--property=Id,UnitFileState,SubState"));
    assert!(
        system
            .details_command(ServiceScope::User)
            .unwrap()
            .contains("systemctl --user show")
    );
    // Not a systemd question at all.
    assert!(
        ServiceManagerType::Openrc
            .list_command(ServiceScope::System)
            .is_none()
    );

    // A system unit, and the user unit beside it: the second is the one that
    // must not be wrapped in sudo.
    let unit = ServiceUnit::new(
        "sshd",
        ServiceUnitType::Service,
        ServiceScope::System,
        ServiceState::Running,
    );
    assert_eq!(
        system.command_for(&unit, ServiceAction::Restart).unwrap(),
        "systemctl restart 'sshd.service'"
    );
    assert!(system.needs_root(&unit));
    assert_eq!(
        terminal_command(
            &system.command_for(&unit, ServiceAction::Restart).unwrap(),
            system.needs_root(&unit),
            false
        ),
        "sudo systemctl restart 'sshd.service'"
    );
    assert_eq!(
        terminal_command(
            &system.command_for(&unit, ServiceAction::Restart).unwrap(),
            system.needs_root(&unit),
            true
        ),
        "systemctl restart 'sshd.service'"
    );
    let mut user_unit = ServiceUnit::new(
        "gpg-agent",
        ServiceUnitType::Socket,
        ServiceScope::User,
        ServiceState::Running,
    );
    assert_eq!(user_unit.full_name, "gpg-agent.socket");
    assert_eq!(
        system
            .command_for(&user_unit, ServiceAction::Restart)
            .unwrap(),
        "systemctl --user restart 'gpg-agent.socket'"
    );
    assert!(!system.needs_root(&user_unit));

    // OpenRC names its own scripts and needs root.
    user_unit.scope = ServiceScope::System;
    user_unit.name = "nginx".to_string();
    user_unit.full_name = "nginx.service".to_string();
    assert!(ServiceManagerType::Openrc.needs_root(&user_unit));
    assert_eq!(
        ServiceManagerType::Openrc
            .command_for(&user_unit, ServiceAction::Start)
            .unwrap(),
        "rc-service 'nginx' start"
    );
    assert_eq!(
        ServiceManagerType::Openrc
            .command_for(&user_unit, ServiceAction::Stop)
            .unwrap(),
        "rc-service 'nginx' stop"
    );
    assert_eq!(
        ServiceManagerType::Openrc
            .command_for(&user_unit, ServiceAction::Enable)
            .unwrap(),
        "rc-update add 'nginx' default"
    );
    let disable = ServiceManagerType::Openrc
        .command_for(&user_unit, ServiceAction::Disable)
        .unwrap();
    assert!(
        disable.starts_with("sh -c ") && disable.contains("rc-update delete"),
        "{disable}"
    );
    assert!(
        !disable.contains("--all"),
        "--all fails for every runlevel without the service"
    );
}

#[test]
fn openrc_merges_its_catalog_its_statuses_and_its_runlevels() {
    let catalog = "acpid\nchronyd\nlocalmount\nnetworking\nsshd\n";
    let status = "\
 acpid                  [  started  ]
 chronyd                [  stopped  ]
 localmount             [  crashed  ]
 networking             [  starting ]
";
    let startup = "\
             acpid | default
        localmount | boot
";
    let listing = parse_openrc_listing(&OpenRcOutputs {
        catalog: &CommandOutput::ok(catalog),
        status: &CommandOutput::ok(status),
        startup: &CommandOutput::ok(startup),
    })
    .expect("listed");

    assert_eq!(listing.notice, None);
    let names: Vec<&str> = listing
        .units
        .iter()
        .map(|unit| unit.name.as_str())
        .collect();
    // Every name either source knows, running first. `sshd` is in the catalog
    // with no state, which is unknown rather than absent.
    assert_eq!(
        names,
        ["acpid", "chronyd", "localmount", "networking", "sshd"]
    );

    let by_name: HashMap<&str, &ServiceUnit> = listing
        .units
        .iter()
        .map(|unit| (unit.name.as_str(), unit))
        .collect();
    assert_eq!(by_name["acpid"].state, ServiceState::Running);
    assert_eq!(by_name["chronyd"].state, ServiceState::Stopped);
    assert_eq!(by_name["localmount"].state, ServiceState::Failed);
    assert_eq!(by_name["networking"].state, ServiceState::Starting);
    assert_eq!(by_name["sshd"].state, ServiceState::Unknown);
    assert_eq!(by_name["acpid"].enabled, Some(true));
    assert_eq!(by_name["localmount"].enabled, Some(true));
    // `rc-update show` answered and did not name it.
    assert_eq!(by_name["chronyd"].enabled, Some(false));
    assert_eq!(by_name["sshd"].enabled, Some(false));
}

#[test]
fn openrc_does_not_read_its_own_table_header_as_a_service() {
    let startup = "\
          service |     runlevels
                  |
            acpid |     default
";
    let enabled = parse_openrc_enabled(startup);
    assert_eq!(enabled.len(), 1);
    assert!(enabled.contains("acpid"));

    // A row with no runlevel names nothing to register.
    let empty_runlevel = parse_openrc_enabled("    acpid |     \n");
    assert!(empty_runlevel.is_empty());
}

#[test]
fn a_machine_that_cannot_report_its_runlevels_offers_no_switch() {
    let listing = parse_openrc_listing(&OpenRcOutputs {
        catalog: &CommandOutput::ok("/etc/init.d/sshd\n"),
        status: &CommandOutput::ok("sshd [ started ]\n"),
        startup: &CommandOutput::failed("rc-update: not found\n"),
    })
    .expect("listed");

    assert_eq!(
        listing.notice,
        Some(ServiceListingNotice::DetailsUnavailable)
    );
    // Not `Some(false)`: "could not read it" is not "not registered", and a
    // false would offer to enable what may already be enabled.
    assert_eq!(listing.units[0].enabled, None);
    assert_eq!(
        listing.units[0].actions,
        [ServiceAction::Stop, ServiceAction::Restart]
    );
    assert!(listing.detail.unwrap().contains("rc-update: not found"));

    // The statuses are the page, as systemd's listing is.
    let error = parse_openrc_listing(&OpenRcOutputs {
        catalog: &CommandOutput::ok("/etc/init.d/sshd\n"),
        status: &CommandOutput::failed("rc-status: not found\n"),
        startup: &CommandOutput::ok(""),
    })
    .expect_err("failed");
    assert!(error.detail.contains("rc-status: not found"));
}

#[test]
fn the_timestamp_and_memory_parsers_refuse_what_they_cannot_read() {
    for value in ["", "n/a", "[not set]", "Wed 2026-09-16 12:04:31 CST"] {
        assert_eq!(parse_timestamp(value), None, "{value}");
    }
    assert_eq!(
        parse_timestamp("Wed 2026-09-16 17:12:26 UTC"),
        Some(1_789_578_746_000)
    );

    // What older systemd prints when there is no memory accounting at all.
    // The value is what a signed parse rejects, and the type is the check.
    for value in ["[not set]", "18446744073709551615", ""] {
        assert_eq!(parse_memory(value), None, "{value}");
    }
    assert_eq!(parse_memory(" 950272 "), Some(950_272));
}

// ---------------------------------------------------------------------------
// Dinit, s6, s6-rc and detection, from output captured in an Alpine 3.22 root
// (dinit 0.19, s6 2.13, s6-rc 0.5). tests/init_backends.rs runs the managers
// themselves.
// ---------------------------------------------------------------------------

#[test]
fn dinit_list_rows_read_as_captured() {
    let rows = [
        ("[[+]     ] boot", "boot", ServiceState::Running, None),
        (
            "[{+}     ] rbx-web (pid: 7844)",
            "rbx-web",
            ServiceState::Running,
            Some("pid: 7844"),
        ),
        (
            "[     {X}] rbx-broken (exit status: 1)",
            "rbx-broken",
            ServiceState::Failed,
            Some("exit status: 1"),
        ),
        (
            "[     {-}] rbx-idle",
            "rbx-idle",
            ServiceState::Stopped,
            None,
        ),
        (
            "[{ }<<   ] rbx-slow",
            "rbx-slow",
            ServiceState::Starting,
            None,
        ),
        (
            "[   >>{ }] rbx-going",
            "rbx-going",
            ServiceState::Stopping,
            None,
        ),
    ];
    for (line, name, state, detail) in rows {
        let (read_name, read_state, read_detail) =
            parse_dinit_row(line).unwrap_or_else(|| panic!("{line}"));
        assert_eq!(
            (read_name.as_str(), read_state, read_detail.as_deref()),
            (name, state, detail),
            "{line}"
        );
    }
    for line in [
        "",
        "dinitctl: service not loaded.",
        "[+] short",
        "[{+}     ]",
    ] {
        assert_eq!(parse_dinit_row(line), None, "{line:?}");
    }
}

#[test]
fn a_dinit_listing_merges_loaded_services_with_the_catalog() {
    let list = CommandOutput::ok(
        "[[+]     ] boot\n[{+}     ] web (pid: 12)\n[     {X}] db (exit status: 1)\n",
    );
    let catalog = CommandOutput::ok(
        "svc\tboot\nsvc\tweb\nsvc\tdb\nsvc\tidle\nbootd\t/etc/dinit.d/boot.d\nenabled\tweb\n",
    );
    let user_failed = CommandOutput::new(
        "",
        "dinitctl: connecting to socket: No such file or directory\n",
        false,
    );
    let listing = parse_dinit_listing(&DinitOutputs {
        system_list: &list,
        system_catalog: &catalog,
        user_list: &user_failed,
        user_catalog: &CommandOutput::ok(""),
    })
    .expect("listed");
    assert_eq!(
        listing.notice,
        Some(ServiceListingNotice::UserScopeUnavailable)
    );
    let by_name: HashMap<&str, &ServiceUnit> = listing
        .units
        .iter()
        .map(|unit| (unit.name.as_str(), unit))
        .collect();
    assert_eq!(by_name["web"].enabled, Some(true));
    assert_eq!(
        by_name["web"].actions,
        [
            ServiceAction::Stop,
            ServiceAction::Restart,
            ServiceAction::Disable
        ]
    );
    assert_eq!(by_name["db"].state, ServiceState::Failed);
    assert_eq!(by_name["idle"].state, ServiceState::Stopped);
    assert_eq!(
        by_name["idle"].actions,
        [ServiceAction::Start, ServiceAction::Enable]
    );
    assert_eq!(by_name["boot"].enabled, None);

    // Without a boot waits-for.d there is nowhere to enable into.
    let listing = parse_dinit_listing(&DinitOutputs {
        system_list: &list,
        system_catalog: &CommandOutput::ok("svc\tweb\n"),
        user_list: &user_failed,
        user_catalog: &CommandOutput::ok(""),
    })
    .expect("listed");
    assert!(listing.units.iter().all(|unit| unit.enabled.is_none()));

    // Neither daemon: a failure.
    let system_failed = CommandOutput::new(
        "",
        "dinitctl: connecting to socket /run/dinitctl: Permission denied\n",
        false,
    );
    let error = parse_dinit_listing(&DinitOutputs {
        system_list: &system_failed,
        system_catalog: &catalog,
        user_list: &user_failed,
        user_catalog: &CommandOutput::ok(""),
    })
    .expect_err("failed");
    assert!(error.detail.contains("Permission denied"));

    let unit = &by_name["web"];
    assert_eq!(
        ServiceManagerType::Dinit
            .command_for(unit, ServiceAction::Restart)
            .unwrap(),
        "dinitctl -s restart 'web'"
    );
    assert!(ServiceManagerType::Dinit.needs_root(unit));
}

#[test]
fn s6_status_words_read_as_captured() {
    let cases = [
        (
            "true true true 7867 -1 NA",
            ServiceState::Running,
            Some(true),
        ),
        (
            "false false true -1 -1 SIGTERM",
            ServiceState::Stopped,
            Some(true),
        ),
        (
            "false false false -1 -1 NA",
            ServiceState::Stopped,
            Some(false),
        ),
        ("false true true -1 3 NA", ServiceState::Failed, Some(true)),
        (
            "false true true -1 0 NA",
            ServiceState::Starting,
            Some(true),
        ),
        ("unknown", ServiceState::Unknown, None),
    ];
    for (fields, state, normally) in cases {
        assert_eq!(parse_s6_status(fields), (state, normally), "{fields}");
    }
    let listing = parse_s6_listing(
        "/run/service",
        &CommandOutput::ok(
            "web\ttrue true true 12 -1 NA\nidle\tfalse false false -1 -1 NA\nghost\tunknown\n",
        ),
    )
    .expect("listed");
    assert_eq!(
        listing.notice,
        Some(ServiceListingNotice::DetailsUnavailable)
    );
    let web = listing
        .units
        .iter()
        .find(|unit| unit.name == "web")
        .unwrap();
    assert_eq!(web.control.as_deref(), Some("/run/service/web"));
    assert_eq!(web.actions, [ServiceAction::Stop, ServiceAction::Restart]);
    assert_eq!(
        ServiceManagerType::S6
            .command_for(web, ServiceAction::Restart)
            .unwrap(),
        "s6-svc -r '/run/service/web'"
    );
    assert_eq!(
        ServiceManagerType::S6.command_for(web, ServiceAction::Enable),
        None
    );
}

#[test]
fn s6_rc_lists_atomic_services_without_its_internals() {
    let output = CommandOutput::ok(
        "#longruns\ns6rc-oneshot-runner\ns6rc-fdholder\nrbx-lr\n#oneshots\nrbx-os\n#active\nrbx-lr\ns6rc-oneshot-runner\n",
    );
    let listing = parse_s6rc_listing("/run/s6-rc", &output).expect("listed");
    let names: Vec<&str> = listing
        .units
        .iter()
        .map(|unit| unit.name.as_str())
        .collect();
    assert_eq!(names, ["rbx-lr", "rbx-os"]);
    let lr = &listing.units[0];
    assert_eq!(
        (lr.state, lr.unit_type),
        (ServiceState::Running, ServiceUnitType::Service)
    );
    assert_eq!(lr.actions, [ServiceAction::Stop, ServiceAction::Restart]);
    let os = &listing.units[1];
    assert_eq!(
        (os.state, os.unit_type),
        (ServiceState::Stopped, ServiceUnitType::Oneshot)
    );
    assert_eq!(os.actions, [ServiceAction::Start]);
    assert_eq!(
        ServiceManagerType::S6Rc
            .command_for(lr, ServiceAction::Stop)
            .unwrap(),
        "s6-rc -l '/run/s6-rc' -d change 'rbx-lr'"
    );
    assert_eq!(
        ServiceManagerType::S6Rc
            .command_for(lr, ServiceAction::Restart)
            .unwrap(),
        "s6-svc -r '/run/s6-rc/servicedirs/rbx-lr'"
    );
    assert!(
        parse_s6rc_listing(
            "/run/s6-rc",
            &CommandOutput::failed("s6-rc-db: fatal: unable to take lock")
        )
        .is_err()
    );
}

#[test]
fn detection_reports_every_manager_and_pid1_decides_the_default() {
    let raw = "pid1\tsystemd\nos\tDebian GNU/Linux 13 (trixie)\ncap\tsystemd\ncap\tdinit\n";
    let probe = parse_probe(raw);
    assert_eq!(probe.available.len(), 2);
    assert_eq!(probe.manager_type(), Some(ServiceManagerType::Systemd));
    assert_eq!(
        probe.description(),
        "systemd (Debian GNU/Linux 13 (trixie))"
    );
    // An explicit choice wins when the machine offers it, and only then.
    assert_eq!(
        probe.select(Some(ServiceManagerType::Dinit)).unwrap().kind,
        ServiceManagerType::Dinit
    );
    assert_eq!(
        probe.select(Some(ServiceManagerType::S6)).unwrap().kind,
        ServiceManagerType::Systemd
    );

    // An s6-based init with s6-rc: s6-rc, then the bare scan directory.
    let probe = parse_probe(
        "pid1\ts6-svscan\ncap\ts6\t/run/service\ncap\ts6-rc\t/run/s6-rc\ncap\topenrc\n",
    );
    assert_eq!(probe.manager_type(), Some(ServiceManagerType::S6Rc));
    assert_eq!(
        probe.select(None).unwrap().location.as_deref(),
        Some("/run/s6-rc")
    );

    // PID 1 is unknown (a container's shell): the fixed preference.
    let probe = parse_probe("pid1\tsh\ncap\ts6\t/run/service\ncap\topenrc\n");
    assert_eq!(probe.manager_type(), Some(ServiceManagerType::Openrc));

    // A command on PATH is not a manager: no cap line, nothing to list.
    let probe = parse_probe("pid1\trunit\nos\tVoid Linux\nother\trunit\n");
    assert_eq!(probe.manager_type(), None);
    assert_eq!(probe.description(), "runit (Void Linux)");
    // A location-bound manager without its location is dropped.
    assert!(parse_probe("cap\ts6\n").available.is_empty());
}
