# Native client migration gates

## Rollback point

The audited Flutter baseline is `bb15c850b1400ae0c4948e06920fb83750dea02c`, verified against `origin/main` on 2026-11-28. Check out that commit and run `git submodule update --init` to reproduce the source. Test installed upgrades on a dedicated device with a recoverable encrypted export.

| Property | Baseline |
| --- | --- |
| Client | Flutter/Riverpod, Kotlin, FRB 2.13.0, `server_box` 1.0.1925+1925 |
| Android | `tech.lolli.toolbox`, arm64-v8a, minimum API 24, release versionCode 192503 |
| Submodules | dartssh2 `d3cbea7cf1946d6b520e2e2b1553793e021138d1`, xterm.dart `dbb85324999bb6e339e364de1f8d2b03af0318e7` |
| Root Rust workspace | `sbm_parser`, `sbm_virt`, `sbm_redfish` and `sbm_ffi`. Backup and sync build separately under `packages/fl_lib/rust`. |
| User data | SQLite3MultipleCiphers schema 44, Drift DDL, historical Hive import. [Storage](STORAGE.md) |
| Monitor | External HTTP/WebSocket service. Protocol 2, minimum agent 2, minimum client 1. Historical server source at `dfb7bede78cda1cff9923e24f309d41b171aead3` in `monitor/` and `crates/sbm_native/`. [Monitor API](monitor-api.md) |

## Retained behavior inventory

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

The rollback build includes local shell, PTY and PRoot. V9 retires those on-device features. It preserves remote PTY, BusyBox compatibility, SSH Agent and SAF. Historical migrations and their fixtures remain regression inputs.

## Upstream references

- **foot 1.28.0** at `ab33c9a19d626f8d0ac0bd1adfdba21946ada948`. The Codeberg tag and Debian source export agree. Debian's signed source index records SHA-256 `17621ad2e38a83688202117599857212a65434ae0562752a38167537a6c35cbd` for `foot_1.28.0.orig.tar.xz`. Preserve Daniel Eklöf's MIT notice and the Unicode data notice. Use `vt.c`, `csi.c`, `osc.c`, `dcs.c`, `grid.c` and `terminal.h` to trace terminal state, selection and Sixel. Differential testing remains pending.
- **Conduit** at `9cd2ff9174e4ee8e9f0679d1da6aa4aa0edcf742`. The checkout matches the pin and includes its Apache-2.0 license and third-party notices. Use its connection factory, prompt coordinator and `terminal_session_controller.dart` as design references. Bundled shell binaries carry separate licenses.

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

## Test commands

Run from the repository root. Tini reaps detached benchmark children in containers. A run without the subreaper failed eight benchmark-script tests in this environment. The Vulkan test uses an unobscured 24-bit X11 window, a Vulkan 1.3 driver and Khronos core and synchronization validation. It fails on diagnostics, pixel mismatches or a timeout. OpenSSH interop uses isolated loopback servers and temporary keys. Set `RUSERBOX_SSHD` to override the absolute server path.

```sh
tini -s -- cargo test --locked --workspace --no-fail-fast
tini -s -- cargo test --locked --workspace --manifest-path packages/fl_lib/rust/Cargo.toml --no-fail-fast
cargo test --locked -p ruserbox-ssh -p ruserbox-storage -p ruserbox
cargo test --locked -p ruserbox openssh -- --ignored --nocapture
xvfb-run -a -s '-screen 0 640x480x24' cargo test --locked -p ruserbox present_readback_and_resize -- --ignored --nocapture
cargo clippy --locked -p ruserbox -p ruserbox-ssh -p ruserbox-storage --all-targets -- -D warnings
cargo ndk -t arm64-v8a --platform 33 clippy --locked --manifest-path app/Cargo.toml -- -D warnings
flutter analyze --no-pub lib test integration_test
flutter test --no-pub -r expanded test/unit/store/db_rescue_test.dart \
  test/migration/hive_release_migration_test.dart test/widget/backup_password_mismatch_test.dart
```

Build and verify the APK using the commands in the build guide. For the fixture command, set `RUSERBOX_V44_CHECKER` to the path of the isolated checker built against SQLite3MultipleCiphers 2.6.1. [Native build](BUILDING.md#native-android-development-target) · [Checker build](../tools/migration/README.md#build-on-linux)

## Recorded results

| Checkpoint | Host results |
| --- | --- |
| Flutter rollback `bb15c850` | Root Rust 1,342 passed, 13 ignored. Separate backup/sync workspace 120 passed, 1 ignored. |
| Native APK probe `539efe7e`, versionCode 192603 | Three lifecycle tests passed. Root Rust 1,345 passed, 13 ignored. Flutter 3.50.0 analysis clean and 45 Hive migration tests passed on 1466, 1480 and 1491. Debug APK passed manifest, DEX, entry point, signature, and ELF/ZIP alignment checks. Arm64 library at ZIP offset 16384. |
| Vulkan `48113ed4`, versionCode 192703 | Root Rust 1,346 passed, 14 ignored. Backup/sync workspace 120 passed, 1 ignored. Mesa llvmpipe 25.0.7 (LLVM 19.1.7) displayed 24 frames at 80×64, 120×72 and 192×96. The test checked two pixels per frame, submitted 64 more frames and waited for presentation fences before teardown. No warnings or errors from Khronos validation 1.4.309. |
| Migration export `bbb6c331` and settings checker `0cac5f14` | 72 Flutter tests passed across the three Hive fixtures. SQLite schema, rows, version fields and references matched the source snapshot, including during concurrent WAL writes. Wrong and empty passwords, live-file destinations and cancelled prompts were covered. Failed exports preserved existing copies. The checker reopened redb and compared exact retained JSON and timestamps, excluded a retired key and verified the input was byte-identical. Five storage tests passed, covering key failures, envelope tampering, authenticated malformed archives, concurrent writes and reopening a copy. Root Rust 1,351 passed, 14 ignored. |
| System brightness `f501e13c`, versionCode 192803 | The Linux Vulkan run checked dark `#282828` and light `#FBF1C7` at all three extents with synchronization validation. APK signature and alignment passed. |
| Direct SSH and agent through `7041bb62`, versionCode 193003 | Root Rust 1,364 passed, 19 ignored. Five OpenSSH cases, Linux Vulkan readback, host/Android Clippy and debug APK verification passed. |
| Imported trust `800fac18`, versionCode 193103 | Root Rust 1,365 passed, 20 ignored. Six OpenSSH cases, 72 Flutter backup/migration tests with the checker, Linux Vulkan readback, host/Android Clippy and the clean-checkout ARM64 debug APK verifier passed. |

The direct SSH checkpoint passed eight loopback, seven storage and four app tests. Coverage includes password and keyboard-interactive auth, ordered output and exit status, channel refusal, stale attempts, disposed prompts and conflicting pin writes. A stalled peer observed EOF after timeout or cancellation. OpenSSH 10.0p2 tests cover encrypted Ed25519/RSA/ECDSA keys, CA checks, pin persistence and key changes, two verified jump hosts, a destination-constrained agent key and the explicit legacy agent mode. SOCKS5 fixtures verify banner preservation and refusal of auth downgrades before sending credentials or a destination. Route tests reject repeated IDs and equivalent endpoints. A wrong middle-hop CA stopped the two-jump test before the destination received a connection.

For imported trust, a real key identified by `ssh-keygen` required endpoint confirmation. A changed key, an abbreviated historical fingerprint or a pin removed during the prompt blocked authentication. After confirmation and a database reopen, the original endpoint connected without a new prompt.

## Remaining device checks

The recorded runs had no Android device attached. Check installation and upgrade with the release signing lineage, Vulkan features and synchronization logs, rotation/background/resume, `uiMode`, physical keys and Chinese IME, accessibility, SAF, Android Keystore, cross-signature import and power-loss recovery. Release Vulkan support for devices without presentation fences remains open. [Graphics](GRAPHICS.md#presentation-completion)

Record device, API, GPU/driver, refresh rate, thermal state, signing identity and workload. On the same device compare baseline and candidate cold start, input-to-display p50/p95/p99, throughput, CPU/GPU memory and idle/sustained power. Record candidate glyph cache hits/misses, GPU timings, database growth and write amplification.
