# Native client migration gates

## Rollback point

On 2026-11-28, the result of `git ls-remote origin refs/heads/main` and the local HEAD were both `bb15c850b1400ae0c4948e06920fb83750dea02c`. The tree diff was empty. This commit identifies the Flutter client and all its migration fixtures. Retrieve it by commit and run `git submodule update --init` to reproduce the source baseline. A source rollback cannot downgrade an installed Android database. Test upgrades on a dedicated device with a recoverable encrypted export.

| Property | Baseline |
| --- | --- |
| Client | Flutter/Riverpod, Kotlin, FRB 2.13.0, `server_box` 1.0.1925+1925 |
| Android | `tech.lolli.toolbox`, arm64-v8a, minimum API 24, release versionCode 192503 |
| Source dependencies | dartssh2 `d3cbea7cf1946d6b520e2e2b1553793e021138d1`, xterm.dart `dbb85324999bb6e339e364de1f8d2b03af0318e7` |
| Native workspaces | sbm_parser, sbm_virt, sbm_redfish and sbm_ffi in the root. The backup and sync workspace lives under `packages/fl_lib/rust`. |
| User data | SQLite3MultipleCiphers, schema 44 in `lib/data/store/schema.dart`. Drift manages DDL. Hive supplies historical input. |
| Monitor | External HTTP/WebSocket service. Protocol 2, minimum agent 2, minimum client 1. The historical commit `dfb7bede78cda1cff9923e24f309d41b171aead3` contains both `monitor/` and `crates/sbm_native/`. |

The build, architecture, storage and Monitor API documents describe the shipping baseline. The native APK is a development target. A signed build alone establishes neither upgrade compatibility nor runtime behavior.

## Retained behavior inventory

Paths below identify existing tests or implementation contracts at the rollback point. They give the port a regression target. A passing parser fixture exercises a narrower claim than operating a real host.

| Behavior to preserve | Evidence or device check |
| --- | --- |
| SSH trust, Host CA, password and key auth, encrypted keys, SSH agent, identity isolation | `test/unit/ssh/{host_key_verify,host_cert_authority,ssh_combined_auth,ssh_agent,ssh_key_unlock}_test.dart`. Exercise host-key changes and rejected prompts on each hop. |
| Jump/failover, SOCKS5, ProxyCommand, local and remote forwarding | `test/unit/ssh/{jump_chain,jump_failover,socks5,proxy_command,port_forward_provider,ssh_local_tunnel}_test.dart`. Existing ProxyCommand profiles need a visible migration boundary when local execution retires. |
| Dual transport, capability checks, SSH shell, Monitor PTY and TCP relay | `docs/ARCHITECTURE.md`, `docs/monitor-api.md`, `test/unit/ssh/{server_exec,server_tcp}_test.dart`, `test/unit/terminal/monitor_terminal_ws_test.dart`. Exercise SSH-only, agent-only and fallback paths separately. |
| Linux glibc, musl/BusyBox and BSD monitoring | `crates/sbm_parser/tests/{alpine_e2e,field_output,disk_sources,proc_compat}.rs` and their fixtures. Keep the unsupported Windows profile and its credentials. |
| CPU, memory, swap, disks, SMART, I/O, interfaces, GPU, battery, sensors, history, retention and alerts | `docs/monitor-api.md`, `test/unit/server/{disk_smart,status_history}_test.dart`, `test/e2e/monitor_overview_test.dart`. Distinguish missing device detail from a measured zero. |
| Remote terminal, independent tabs, resize, keyboard modifiers and Zellij | `test/unit/terminal/{session_manager,zellij,virt_key_semantics}_test.dart`, `test/unit/ssh/terminal_session_resize_test.dart`. Verify attach/detach, Unicode IME and reconnect without command replay on a device. |
| SFTP/SCP, replacement and privileged operations | `test/unit/file/{sftp_replace,sftp_file_backend,sftp_sudo,scp_protocol,scp_close}_test.dart`. Test SAF cancellation and interrupted large transfers before replacing the backend. |
| Docker/Podman, processes, systemd, users, firewall, storage, shares, cron and snippets | `test/unit/server/container_test.dart`, `crates/sbm_parser/tests/{proc_compat,service_compat,user_compat,firewall_change,cron_compat,snippet_compat}.rs` and the tests in `crates/sbm_parser/src/{storage,shares}.rs`. |
| Wake-on-LAN, YABS, iperf | Preserve configured MAC, destination and optional SecureOn password. Confirm receipt on a test LAN. Use `crates/sbm_parser/tests/bench_script.rs` and `crates/sbm_parser/src/iperf.rs` for benchmark launch, cancellation and results. |
| BMC/Redfish, libvirt/PVE management and text consoles | `crates/{sbm_redfish,sbm_virt}/tests/`, `test/unit/virt/{pve_termproxy,virt_text_consoles}_test.dart` and `test/e2e/virt_real_test.dart`. |
| Gruvbox families, Light/Dark/System, contrast, accents and both terminal fonts | `test/unit/app/gruvbox_test.dart`, `lib/data/res/gruvbox_palettes.g.dart` and `assets/fonts/`. Compare real-device captures at small sizes and check keyboard, chart and terminal colours. |
| Encrypted DB, biometric lock, historical import and unsupported data | `docs/STORAGE.md`, `test/widget/bio_auth_lock_test.dart`, `test/migration/hive_release_migration_test.dart`, `test/fixtures/hive_v{1466,1480,1491}/`. Verify key cancellation, invalidation and interrupted import against preserved originals. |
| age export/import, WebDAV, revisions, tombstones, categories and pass-through | `packages/fl_lib/rust`, `test/unit/store/{backup_v2,tombstone,segment_sync}_test.dart`, `test/e2e/{backup_sync,segment_sync}_test.dart`. Preserve IDs, child records, enum names and device-local timestamps. Test against an old peer. |

Local shell, PTY and PRoot still ship in this baseline. Their eventual removal is separate from remote PTY, remote BusyBox compatibility, SSH agent support and SAF. The retired AI, RDP/VNC, widget and theme-store names in migrations and fixtures carry historical meaning.

## Upstream references

* **foot 1.28.0** at `ab33c9a19d626f8d0ac0bd1adfdba21946ada948`. The full upstream export in Debian's `foot_1.28.0.orig.tar.xz` has SHA-256 `17621ad2e38a83688202117599857212a65434ae0562752a38167537a6c35cbd`. The hash matches the Sources index authenticated by Debian's signed sid InRelease. The commit comes from `xz -dc foot_1.28.0.orig.tar.xz | git get-tar-commit-id`. Direct Codeberg Git access returned HTTP 403. The top-level MIT license credits Daniel Eklöf (2019). The Unicode data carries a separate Unicode notice. Preserve those notices if porting or copying their respective material.
* Before porting, trace the state transitions in `vt.c`, dispatch in `csi.c`, `osc.c` and `dcs.c`, and the relationships between `grid.c`, `terminal.h`, sixel data and selection. Wayland, process spawning, fcft and SHM stay outside the host core. A complete source export is available for that review. Differential results and parser coverage are pending.
* **Conduit** at `9cd2ff9174e4ee8e9f0679d1da6aa4aa0edcf742`. Fetched the exact Git object and checked its Apache-2.0 LICENSE and THIRD_PARTY_NOTICES. The connection factory, attempt generation in `terminal_session_controller.dart` and prompt coordinator are design references. Conduit's third-party local-shell binaries have separate licenses.

## Android responsibilities at cutover

| Baseline component | Native disposition |
| --- | --- |
| MainActivity | Reimplement Framework callbacks in Java/JNI, including validated intents, lifecycle, privacy cover, insets and IME. |
| AppLocale, AppShortcuts, KeyboardShortcuts | Reimplement the Android locale, launcher and physical keyboard integration. Preserve host IDs in shortcuts. |
| ForegroundService, SessionsTileService, TransferNotification | Reimplement the foreground session notification, session tile and transfer progress. Keep stop and cancellation explicit. |
| IncomingActivity, IncomingFiles, DropListener | Reimplement share/drop boundaries with validated content URIs, grants and bounded FD streaming. |
| RetiredWidgetData | Reimplement the one-time preference and Keystore cleanup for direct upgrades. Pair it with the remote retired-token revocation behavior. |
| ImpellerCompatibility | Retire with Flutter after the Vulkan replacement passes device gates. |
| GuestPath, LinuxDocumentsProvider | Retire with the on-device Linux userland after replacement acceptance. Keep the SFTP document picker. |

## Evidence and remaining gates

The baseline host commands were `tini -s -- cargo test --locked --workspace --no-fail-fast` and `tini -s -- cargo test --locked --workspace --manifest-path packages/fl_lib/rust/Cargo.toml --no-fail-fast`. On this host the root suite passed 1,342 tests with 13 ignored. The separate workspace passed 120 with one ignored. Tini reaps the detached benchmark processes inside the cloud container.

Record the device model, Android/API version, GPU driver, actual display refresh rate, thermal state, signing identity and workload alongside every device run. Compare the baseline and candidate on the same device for cold start, input-to-display percentiles, output throughput, memory, idle and sustained power. For the candidate, also capture atlas hits/misses, GPU timestamp queries, database growth and write amplification. No device measurements have been recorded.

### First native APK checkpoint

The native target at `539efe7e` built with cargo-apk2 1.5.0, cargo-ndk 4.1.2 and NDK r28c. The APK verifier checked the local debug signature, manifest, launcher DEX class, exported native entry points, ELF LOAD alignment and ZIP alignment. Its uncompressed arm64 library starts at ZIP offset 16384. The native activity currently probes the surface and reports the result through JNI.

| Command | Observed result |
| --- | --- |
| `cargo test --locked -p ruserbox` | All three window lifecycle scheduling tests passed. |
| `cargo ndk -t arm64-v8a --platform 33 clippy --locked --manifest-path app/Cargo.toml -- -D warnings` | Passed for the Android target. |
| `(cd app && cargo apk2 build --lib)` followed by `python3 scripts/verify-native-apk.py target/debug/apk/ruserbox.apk` | Verified the signed development artifact with versionCode 192603. |
| `tini -s -- cargo test --locked --workspace --no-fail-fast` | 1,345 passed, 13 ignored in the root workspace. |
| `flutter analyze --no-pub lib test integration_test` | No issues found with Flutter 3.50.0. |
| `flutter test --no-pub -r expanded test/migration/hive_release_migration_test.dart` | 45 passed across the 1466, 1480 and 1491 fixtures. These exercise the shipping Hive-to-SQLite migration. The native redb importer is pending. |

ADB listed no attached device. Installation, runtime Vulkan support, physical input, IME composition, SAF, Keystore, accessibility, lifecycle behavior and power have no device results. The development APK does not complete P1 or P2.

### Vulkan presentation checkpoint

Live `main` at `fa87c3118ccb268e07b40f8af675cd5ae6c82f5a` was three commits and eleven changed paths ahead of the Flutter rollback point. The changes introduced the native window probe, its APK packaging and the audit evidence above. No shipping Dart, Kotlin, schema or fixture path changed in that range. A direct clone of Codeberg's foot 1.28.0 tag resolved to the same commit as the Debian export. The Conduit checkout also matched the pin.

The Linux test uses the Android renderer's queue selection, swapchain, recording, legacy submission and present code. Xlib supplies a test window and reads the displayed pixels. The test explicitly enables Khronos core and synchronization validation and fails on a warning, error, pixel mismatch or progress timeout. An unobscured 24-bit X11 display, Vulkan 1.3 driver and Vulkan validation layers are required.

```sh
cargo test --locked -p ruserbox
xvfb-run -s '-screen 0 640x480x24' cargo test --locked -p ruserbox present_readback_and_resize -- --ignored --nocapture
cargo ndk -t arm64-v8a --platform 33 clippy --locked --manifest-path app/Cargo.toml -- -D warnings
(cd app && cargo apk2 build --lib)
python3 scripts/verify-native-apk.py target/debug/apk/ruserbox.apk
```

On Mesa llvmpipe 25.0.7 (LLVM 19.1.7), 24 frames passed pixel comparisons at the origin and the far corner over 80×64, 120×72 and 192×96 windows. The test then submitted 64 frames without intervening readback and retired the final swapchain with presentation fences enabled. Khronos validation 1.4.309 reported zero warnings or errors inside the capture. The four default app host tests, host and Android-target Clippy, and the signed versionCode 192703 APK verifier passed. The APK contains one 16 KiB-aligned arm64 library. The complete root Rust suite passed 1,346 tests with 14 ignored by default, including the separately executed WSI test. The backup/sync workspace passed 120 with one ignored.

Android device acceptance remains open. Check `adb devices -l` before installing on a dedicated device. Collect the GPU/driver name, frame presentation after rotate, resume, and screen unlock, and Android validation logs. The Linux test does not exercise Android native-window ownership, split queue families on hardware, Android GPU loss, power or input latency. The phone's baseline and candidate measurements remain pending.

For versionCode 192803 the pixel test presented the generated dark `#282828` and light `#FBF1C7` backgrounds consecutively at each of the three extents before exercising additional colors. The Mesa run passed with Khronos synchronization validation enabled. The APK signature and 16 KiB alignment checks passed. Delivery of Android's `uiMode` change and the resulting pixels on the phone require a physical-device run.

### Encrypted migration snapshot

`flutter test --no-pub -r expanded test/unit/store/db_rescue_test.dart test/migration/hive_release_migration_test.dart test/widget/backup_password_mismatch_test.dart` passed 72 tests with Flutter 3.50.0. Each of the three read-only Hive fixture sets was imported into a real on-disk v44 database. The encrypted export reopened with the test password and matched every application schema object and every table's rows, including duplicates. The tests also checked SQLite integrity, references and version fields.

A second connection committed a parent and child revision while the exporter was copying the parent. The live database contained the new revisions and the exported database contained both prior revisions. Additional cases cover refused live-file destinations, prior-copy preservation on failure, incorrect and empty passwords, and cancelling the password prompt. Android share-provider handoff, abrupt power loss and subsequent redb import have separate gates.

### Native settings import check

The same 72 Flutter tests passed with `RUSERBOX_V44_CHECKER` pointing to the isolated Linux checker statically linked against SQLite3MultipleCiphers 2.6.1. For releases 1466, 1480 and 1491 the tests supplied a wrong password, then the correct one. They checked the exact retained setting count against the source SQL, inserted one retired key into the disposable migrated copy to exercise exclusion, and compared the encrypted input bytes before and after. The checker compared exact JSON and timestamps after closing and reopening redb. Build instructions and the pinned amalgamation checksum are in [tools/migration](../tools/migration/README.md).

`cargo test --locked -p ruserbox-storage` passed five host tests. They exercise failed provisioning, wrong wrapping keys, altered or truncated envelopes, records moved between keys and databases, an authenticated malformed archive, concurrent writes, and reopening a copied database. `cargo test --locked --workspace --no-fail-fast` passed 1,351 tests with 14 ignored at this revision. The storage library also compiled for `aarch64-linux-android` at API 33. The device Keystore, crash recovery during activation and full client migration remain open.

### Direct native SSH and durable trust

```sh
cargo test --locked -p ruserbox-ssh -p ruserbox-storage -p ruserbox
cargo test --locked -p ruserbox openssh -- --ignored --nocapture
cargo ndk -t arm64-v8a --platform 33 clippy --locked -p ruserbox -- -D warnings
```

The direct-connection checkpoint passed eight loopback SSH tests, seven storage tests and four default app tests. The fixtures check ordered bytes and exit status, persistence before auth, conflicting keys, failed writes, password and keyboard-interactive auth, channel refusal, stale attempts and disposal of a displayed trust prompt. A peer that stalls after receiving the SSH key-exchange packet observes EOF on timeout and on cancellation. The storage race leaves one winning pin across a close and reopen.

Three additional Linux tests ran against OpenSSH 10.0p2 using one-shot servers bound to accepted loopback connections, disposable keys and an isolated authorized-keys file. The native application service authenticated with encrypted Ed25519, RSA and ECDSA OpenSSH keys, verified the host CA and read the expected output and exit status. It rejected a wrong principal, expired certificate, wrong issuer and bare-key downgrade. The first-use test compared the displayed fingerprint with `ssh-keygen`, closed the client store, reopened it with the test device-key provider, connected with the prompt receiver disposed, and rejected a replacement server key. Tests for Android Keystore and the real-device connection UI remain open. Use `RUSERBOX_SSHD` to specify an alternative absolute path to OpenSSH's server executable.

The route tests add three host regressions and one OpenSSH interop case. The SOCKS5 peer checked the destination domain and port on the wire and delivered its bind reply and the real SSH banner in a single write. Both authentication modes reached the SSH server. A proxy selecting anonymous access when only password authentication was offered received no credentials or destination request. Route validation caught equivalent IPv6 spellings and duplicate profile IDs. With two independent OpenSSH bastions, the test verified each fingerprint and read command output from the third server. Replacing the middle hop's trusted CA stopped the attempt before the final listener received a connection.

The agent interop test runs an isolated OpenSSH agent with an Ed25519 key restricted by `ssh-add -h` to one of two trusted OpenSSH servers. Both authorize the same public key. After removing the fixture private key from disk, the native client connected to the permitted server, rejected the other server and rejected an unrelated selected identity. A test socket simulating an older agent refused the session-binding extension. The required-binding connection closed immediately. With explicit unbound mode, the client successfully used an unrestricted key through the same socket.

At versionCode 193003, `tini -s -- cargo test --locked --workspace --no-fail-fast` passed 1,364 tests with 19 ignored by default. In separate runs all five OpenSSH cases and the Vulkan pixel-readback test with synchronization validation passed. Clippy passed for the SSH, storage and app targets on Linux and the app on Android. The debug APK verifier checked the signature, manifest, ARM64 library and 16 KiB ELF and ZIP alignment. No physical device was attached.

### v44 host trust on the first native connection

| Command | Result for versionCode 193103 |
| --- | --- |
| `tini -s -- cargo test --locked --workspace --no-fail-fast` | 1,365 passed, 20 ignored by default. The storage regression covers all three historical SHA256 encodings, invalid or duplicate entries, stable ID scoping, an unrecognized algorithm, a changed setting and a database reopen. |
| `cargo test --locked -p ruserbox openssh -- --ignored --nocapture` | Six passed against OpenSSH. The new case stopped authentication on a changed fingerprint and on the abbreviated value used by the old fixture. A matching fingerprint required explicit confirmation of the endpoint. Removing it during that prompt prevented insertion. After a successful confirmation and reopen, the same endpoint connected with the prompt receiver closed. |
| `flutter test --no-pub -r expanded test/unit/store/db_rescue_test.dart test/migration/hive_release_migration_test.dart test/widget/backup_password_mismatch_test.dart` | 72 passed with the isolated, statically linked SQLite3MC checker supplied via `RUSERBOX_V44_CHECKER`. The run used the 1466, 1480 and 1491 fixtures. |
| Host and ARM64 Clippy, Linux Vulkan readback and APK verification commands above | Passed. The APK carried a debug signature and one ARM64 library. The check covered ELF and ZIP alignment. |

The OpenSSH test generates an actual host key and obtains its expected SHA256 fingerprint from `ssh-keygen`. The historical fixtures retain their original abbreviated values. The phone's upgrade flow, Keystore, trust prompt and trust replacement UI still require acceptance. Running the root tests directly in this container previously left detached benchmark children unreaped and failed eight benchmark-script tests. The documented Tini invocation supplied the subreaper and passed the complete suite.
