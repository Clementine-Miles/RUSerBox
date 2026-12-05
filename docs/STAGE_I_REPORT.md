# Stage I report: backend pruning, dependency reduction and storage stabilization

This report records the Stage I baseline and its results so that Stage II can
compare against both. It amends the V10 completion report
([V10_COMPLETION_REPORT.md](V10_COMPLETION_REPORT.md)); where they differ, this
report is current. `RUSerBox_V10.md` is not in the repository; the Stage I
task prompt served as the specification.

Terms used below: *host-tested* means run by `cargo test` on Linux x86-64;
*cross-built* means compiled and linked for `aarch64-linux-android` API 33;
*packaged* means a signed debug APK built and checked by
`scripts/verify-native-apk.py`; *device-tested* means run on an Android device.
**Nothing in Stage I was device-tested: no Android device or emulator was
available.**

## 1. Baseline

Baseline commit: `10f29cb` ("Add the V10 completion report and record
verification results"), on `main`, working tree clean.

Environment: Linux x86-64 container, 4 vCPU, Rust 1.98.1 (pinned by
`rust-toolchain.toml`), Android NDK 28.2.13676358, SDK build-tools 36.1.0,
platforms 35 and 36, cargo-ndk 4.1.2, cargo-apk2 1.5.0, OpenJDK 21 (the pin is
Temurin 25; 21 built and verified the APK), OpenSSH server from Ubuntu 24.04.

### Workspace

| Member | Role at baseline |
| --- | --- |
| `app` (`ruserbox`, cdylib) | NativeActivity client: Vulkan, egui, terminal, SSH/SFTP services, admin |
| `crates/fonts` | HarfRust + Fontations shaping and outlines |
| `crates/protocol` | Monitor HTTP/JSON/WebSocket wire types |
| `crates/sbm_native` | Linux native metrics collection for the Monitor |
| `crates/sbm_parser` | Remote command generators and output parsers (31 kLOC incl. tests) |
| `crates/sbm_redfish` | Redfish/BMC client (reqwest, x509-cert); not used by any UI |
| `crates/sbm_virt` | libvirt command layer (6 kLOC module) and Proxmox VE HTTP client |
| `crates/ssh` | russh transport, trust, pool, SFTP |
| `crates/storage` | Client redb repositories, rkyv archives, record AEAD |
| `crates/sync` | Hybrid-clock merge and age backup envelopes |
| `crates/terminal` | foot-derived VT engine |
| `monitor` | Independent Linux Monitor (HTTP/WebSocket, redb metrics) |

The app used only a small part of `sbm_virt` (the libvirt guest overview and
power actions) but linked all of it, and through it `sbm_redfish`, `reqwest`,
`h2`, `x509-cert` and `tokio-tungstenite` into the Android library.

### Dependency measurements (`scripts/measure-deps.sh`)

| Measure | Baseline |
| --- | --- |
| Workspace members | 12 |
| `Cargo.lock` packages | 474 |
| Workspace normal+build closure (host) | 351 |
| Android app normal closure | 381 |
| Android app normal+build closure | 389 |
| Monitor normal closure (Linux) | 105 |
| Android app feature-closure lines (`cargo tree -e features`) | 1,767 |
| Android closure contains | reqwest, hyper, tokio-tungstenite, webpki-roots, x509-cert, sha2, roxmltree, regex, sbm_redfish, sbm_virt |
| Duplicate crate names, Android closure | aead base64 block-buffer chacha20 cipher cpufeatures crypto-common curve25519-dalek digest getrandom harfrust hashbrown hkdf hmac inout jni-sys pbkdf2 poly1305 rand rand_core read-fonts rustc-hash salsa20 scrypt self_cell sha2 skrifa syn thiserror thiserror-impl universal-hash |

`harfrust`/`skrifa`/`read-fonts` are duplicated because egui's default fonts
pull older Fontations releases beside the V10 font engine's; that is Stage II
work. The RustCrypto duplicates come from `age` (backup), `russh` and
`sbm_redfish` resolving different digest generations.

### Build and package measurements

Clean Android target directory, `CARGO_PROFILE_DEV_DEBUG=0` as in CI.

| Measure | Baseline |
| --- | --- |
| Host `cargo build --workspace --all-targets` (cold, 4 vCPU) | 2 min 12 s |
| `scripts/build-native-apk.sh check` (Android Clippy, cold) | 49.5 s, clean |
| `scripts/build-native-apk.sh debug` (incremental after check) | 1 min 10 s, verified |
| Debug APK | 96,246,716 bytes |
| Debug `libruserbox.so` (stored uncompressed, page-aligned) | 96,021,576 bytes |
| `cargo ndk … build --release --lib` (after debug) | 2 min 36 s |
| Release `libruserbox.so` (stripped) | 24,688,616 bytes |
| Release ELF `LOAD` alignment | 0x4000 (16 KiB) on all four segments |
| Release `NEEDED` | libdl, libandroid, liblog, libm, libc |

### Tests at baseline

`tini -s -- cargo test --locked --workspace --no-fail-fast`: **1,514 passed,
1 failed, 36 ignored** in 39 s (after the build). The failure is
`sbm_virt --test libvirt probe_finds_pve_and_containers`: the probe script
reads the real `/run/systemd/container`, which says `docker` in this build
container. This reproduces the V10 report's finding.

GitHub Actions: the "Native verification" workflow exists, but the V10 report
recorded no runs for any commit. That is reassessed in section 9.

### Storage at baseline

- Client database: one redb 5.0.0 file, schema marker `RUSerBox/client/1` in
  `schema_metadata`, tables `toml_settings`, `host_profiles`, `credentials`,
  `private_keys`, `private_key_names`, `host_jumps`, `port_forwards`,
  `known_hosts`, `zellij_sessions`; record envelope `RBXC` v1 (see
  [STORAGE.md](STORAGE.md)).
- Monitor metrics: separate redb file, `metrics_schema` = 2 (opens 1 and
  upgrades in place), tables `device_stretches`, `stretches_by_end`,
  `aggregate_samples`; `SBMH`/`SBMA` rkyv envelopes. Monitor control state:
  `control.redb`, sealed `RBMC` records.
- redb has been pinned at `=5.0.0` since redb was introduced (`51db057`), so
  every RUSerBox database ever written uses redb's v3 file format and 5.0 type
  encodings. No table key or value uses the `Option<&str>`/`Option<String>`/
  `Option<bool>`/`Option<char>` encodings that redb 5.0 changed.
- Legacy Hive/Drift imports and their fixtures were retired in `4ee9824` by an
  earlier explicit instruction; they are recoverable from history
  (`git show 4ee9824^:tools/migration`).

Authentic fixtures were written by the unmodified baseline code and committed:

| Fixture | Writer | Contents |
| --- | --- | --- |
| `test/fixtures/storage/client-v1.redb` | `crates/storage/examples/client_fixture.rs` | settings, 3 hosts, shared password, private key + name index, jump route, host-key pin, port forward, Zellij session |
| `test/fixtures/storage/monitor-metrics-v2.redb` | `monitor/examples/metrics_fixture.rs` | 120 aggregate samples, 5 device stretches |

`crates/storage/tests/fixture_compat.rs` and `monitor/tests/metrics_fixture.rs`
reopen copies of them. Writing the fixture test exposed one baseline behavior:
a `ClientStore::open` that fails at key unwrapping still modifies the redb
file's bytes, because the database is opened read-write before the key is
checked. Records stay intact. Phase III addresses this.

### Reproduction

```sh
scripts/measure-deps.sh
tini -s -- cargo test --locked --workspace --no-fail-fast
ANDROID_HOME=… JAVA_HOME=… CARGO_PROFILE_DEV_DEBUG=0 scripts/build-native-apk.sh check
ANDROID_HOME=… JAVA_HOME=… CARGO_PROFILE_DEV_DEBUG=0 scripts/build-native-apk.sh debug
RUSERBOX_GLSLC=$NDK/shader-tools/linux-x86_64/glslc ANDROID_NDK_HOME=$NDK \
  cargo ndk -t arm64-v8a --platform 33 build --locked --release --manifest-path app/Cargo.toml --lib
```

## 2. Phase II: backend pruning and service management

### Removed

| Removed | What it was |
| --- | --- |
| `crates/sbm_redfish` | Redfish/BMC HTTPS client (reqwest, x509-cert); no UI used it |
| `crates/sbm_virt` | libvirt command layer and the Proxmox VE HTTP client; the app used only the guest overview and power actions |
| `sbm_parser` modules `bench`, `container`, `container_backup`, `cron`, `exec_session`, `files`, `iperf`, `monitor_agent`, `shares`, `snippet`, `users`, `firewall` | Generators/parsers with no caller in the native app |
| procd backend, `journalctl`/`logread` log parsing, unit status/definition/log command helpers | procd is out of scope; the app never ran the log helpers |
| 146 Proxmox/BMC/Redfish/procd strings in each of the 17 `assets/locales` catalogs | Source catalogs only; nothing reads or packages them |
| `semver` dependency of `sbm_parser`, `sbm_virt` dependency of the app | No longer used |

The diff removes 84,742 lines and adds 2,514. Windows remains only as an
inert `SystemType` value that is never sent a command, so a stored profile
keeps its meaning; the client already refused to connect to such profiles.

### Service management (`sbm_parser::service`)

One model for every backend: `ServiceUnit` (identity = scope + full name,
display name, normalized `ServiceState`, startup registration, the s6/s6-rc
control location, offered `ServiceAction`s), `ServiceListing` (units, a
notice when part of the listing is unavailable, the manager's detail), and
`ServiceLoadError` for a listing that failed.

- **Detection is capability-based** (`DETECT_SCRIPT`): systemd needs
  `/run/systemd/system`; OpenRC its runtime directory; Dinit a control
  socket (system, or the account's own); s6 a scan directory holding the
  `.s6-svscan` control directory, found from a running `s6-svscan`'s working
  directory or the usual locations; s6-rc a live directory with
  `servicedirs`. Every usable manager is reported. The default follows PID 1,
  then the order systemd, Dinit, s6-rc, OpenRC, s6; the page offers the
  others and keeps the person's choice (`Request::Services(Some(manager))`).
  runit and launchd are named as unsupported.
- **Dinit**: system (`dinitctl -s`) and user (`dinitctl -u`) scopes, listed
  from `dinitctl list` merged with the service-description directories (only
  loaded services appear in `list`; templates are skipped). A user daemon
  that is absent is a notice. Enable/disable is offered only when the `boot`
  service declares `waits-for.d`, which `dinitctl enable` edits.
- **s6**: per scan directory, `s6-svstat -o up,wantedup,normallyup,pid,
  exitcode,signal`; wanted-up-but-down after an exit or signal is failed.
  Start/stop/restart only (`s6-svc -u|-d|-r`, restart only when running).
- **s6-rc**: longruns and oneshots of the live database minus internal
  `s6rc-*` services; start/stop by `s6-rc -u|-d change`; restart only for a
  running longrun (`s6-svc -r` on its live service directory) because
  `-d change` would also stop dependents.
- **systemd, OpenRC**: unchanged parsers. OpenRC's disable was wrong at
  baseline: `rc-update --all delete` exits non-zero for every runlevel that
  does not hold the service, so a successful disable was reported as a
  failure. It now deletes from each runlevel that holds it. The real OpenRC
  test found this.
- **Privilege**: `needs_root` per unit; user-scope systemd and Dinit units
  are never wrapped. Root actions use `as_root` (`sudo -n`, never a prompt);
  listings that only root can read on some machines use `prefer_root`, which
  falls back to the account. Actions run once; the app never repeats one
  whose outcome is unknown (`ExecError::Unconfirmed`).

### libvirt (`sbm_parser::libvirt`)

Rewritten from the parts of `sbm_virt` the app used: explicit connection URI
(the app uses `qemu:///system`, over the existing SSH connection), one
overview round trip (version, `list --uuid --name`, autostart and persistent
sets, `domstats --raw`), UUID identity, integer `virDomainState`/reason
mapping (crashed and pmsuspended handled), offered power actions per state,
a destroy-then-start plan for a crashed guest, and classified errors
(`NotInstalled`, `PermissionDenied`, `ConnectFailed`, `DomainNotFound`,
`InvalidState`, `Command`, `Malformed`). Every `virsh` call's section ends
with its exit status, so a failed call is never read as an empty list.
Domain arguments are quoted and passed with `--domain`.

The container check in `probe_script` now takes a filesystem root: tests
point it at a temporary directory, so the result no longer depends on
`/.dockerenv` or `/run/systemd/container` of the machine running the tests.
The baseline failure `probe_finds_pve_and_containers` is gone with the code
it tested; `container_detection_reads_only_the_given_root` covers the
replacement.

### Verification

| Check | Result |
| --- | --- |
| `tini -s -- cargo test --locked --workspace --no-fail-fast` | 464 passed, 0 failed, 35 ignored |
| `cargo clippy --locked --workspace --all-targets` | clean |
| `scripts/build-native-apk.sh check` (Android clippy) | clean, 45 s incremental |
| `init_backends` (real Dinit 0.19 system+user, s6 2.13, s6-rc 0.5, OpenRC; Alpine 3.22 root via chroot) | 3 passed |
| `libvirt_driver` (real virsh/libvirt 10.0.0, test driver) | 3 passed |
| OpenSSH integration (`openssh` ignored tests, real sshd) | 18 passed; the Zellij test was not run (no Zellij binary) |

The admin OpenSSH test now drives a Dinit user instance (fake `dinitctl`
behind a real control socket) and a fake `virsh` through real sshd: listing,
refusal of an action not offered, a confirmed restart, a reported failure,
and the guest power plan.

Not verified: systemd service actions on a real systemd machine (no systemd
PID 1 here; the systemd parsers are tested on captured output), libvirt
against a real `qemu:///system` daemon, and anything on a device.

### Dependencies after Phase II (`scripts/measure-deps.sh`)

| Measure | Baseline | Phase II |
| --- | --- | --- |
| Workspace members | 12 | 10 |
| `Cargo.lock` packages | 474 | 429 |
| Workspace normal+build closure (host) | 351 | 309 |
| Android app normal closure | 381 | 340 |
| Android app normal+build closure | 389 | 349 |
| Monitor normal closure | 105 | 104 |
| Android feature-closure lines | 1,767 | 1,580 |
| Android closure contains reqwest / x509-cert / tokio-tungstenite / sbm_redfish / sbm_virt | yes | no |

`hyper`, `webpki-roots` and `rustls` remain in the Android closure for the
Monitor client.
