# Native client migration gates

## Rollback point

The legacy client, migration tests and fixture generators are available at
`3b589fb31c52cbeb1bad4bdcea796e9976512785`. Paths to Dart tests and platform
components below refer to that historical tree. [Legacy checkout](BUILDING.md#legacy-rollback-checkout)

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

| Behavior to preserve | Evidence or device check | V10 native status |
| --- | --- | --- |
| SSH trust, Host CA, password and key auth, encrypted keys, SSH agent, identity isolation | `test/unit/ssh/{host_key_verify,host_cert_authority,ssh_combined_auth,ssh_agent,ssh_key_unlock}_test.dart`. Exercise host-key changes and rejected prompts on each hop. | Host verified. Android trust and credential screens are open. |
| Jump/failover, SOCKS5, ProxyCommand, local and remote forwarding | `test/unit/ssh/{jump_chain,jump_failover,socks5,proxy_command,port_forward_provider,ssh_local_tunnel}_test.dart`. Existing ProxyCommand profiles need a visible migration boundary when local execution retires. | Jump chains and SOCKS5 are host verified. Forwarding, alternate routes and ProxyCommand migration are open. |
| Dual transport, capability checks, SSH shell, Monitor PTY and TCP relay | `docs/ARCHITECTURE.md`, `docs/monitor-api.md`, `test/unit/ssh/{server_exec,server_tcp}_test.dart`, `test/unit/terminal/monitor_terminal_ws_test.dart`. Exercise SSH-only, agent-only and fallback paths separately. | SSH PTY is host verified. Monitor transport and capability fallback are open. |
| Linux glibc, musl/BusyBox and BSD monitoring | `crates/sbm_parser/tests/{alpine_e2e,field_output,disk_sources,proc_compat}.rs` and their fixtures. Keep the unsupported Windows profile and its credentials. | Shared parser regressions and Debian native collection ran. The full remote interoperability matrix and native Windows profile import are open. |
| CPU, memory, swap, disks, SMART, I/O, interfaces, GPU, battery, sensors, history, retention and alerts | `docs/monitor-api.md`, `test/unit/server/{disk_smart,status_history}_test.dart`, `test/e2e/monitor_overview_test.dart`. Distinguish missing device detail from a measured zero. | Linux aggregate and device history are host verified. AMD DRM and supported battery inputs have sysfs fixture coverage. Other GPU collectors, SMART, alerts and Android display are open. |
| Remote terminal, independent tabs, resize, keyboard modifiers and Zellij | `test/unit/terminal/{session_manager,zellij,virt_key_semantics}_test.dart`, `test/unit/ssh/terminal_session_resize_test.dart`. Verify attach/detach, Unicode IME and reconnect without command replay on a device. | Core reflow, PTY resize and live Zellij reattachment over a new OpenSSH connection are host verified. Android workspace, persisted session recovery and full foot comparison are open. |
| SFTP/SCP, replacement and privileged operations | `test/unit/file/{sftp_replace,sftp_file_backend,sftp_sudo,scp_protocol,scp_close}_test.dart`. Test SAF cancellation and interrupted large transfers before replacing the backend. | OpenSSH verifies listing, streaming in both directions, create-only publication and confirmed replacement. SCP, SAF, editor metadata and privileged operations are open. |
| Docker/Podman, processes, systemd, users, firewall, storage, shares, cron and snippets | `test/unit/server/container_test.dart`, `crates/sbm_parser/tests/{proc_compat,service_compat,user_compat,firewall_change,cron_compat,snippet_compat}.rs` and the tests in `crates/sbm_parser/src/{storage,shares}.rs`. | Shared Rust regressions ran. Native administration workflows and their target coverage are open. |
| Wake-on-LAN, YABS, iperf | Preserve configured MAC, destination and optional SecureOn password. Confirm receipt on a test LAN. Use `crates/sbm_parser/tests/bench_script.rs` and `crates/sbm_parser/src/iperf.rs` for benchmark launch, cancellation and results. | Benchmark script regressions ran. Native workflows and a Wake-on-LAN device test are open. |
| BMC/Redfish, libvirt/PVE management and text consoles | `crates/{sbm_redfish,sbm_virt}/tests/`, `test/unit/virt/{pve_termproxy,virt_text_consoles}_test.dart` and `test/e2e/virt_real_test.dart`. | Library regressions ran. Native workflows and real-device integration are open. |
| Gruvbox families, Light/Dark/System, contrast, accents and both terminal fonts | `test/unit/app/gruvbox_test.dart`, `lib/data/res/gruvbox_palettes.g.dart` and `assets/fonts/`. Compare real-device captures at small sizes and check keyboard, chart and terminal colours. | Font CPU tests and a Vulkan background probe passed on the host. Palette controls, egui, atlas and physical-device quality are open. |
| Encrypted DB, biometric lock, historical import and unsupported data | `docs/STORAGE.md`, `test/widget/bio_auth_lock_test.dart`, `test/migration/hive_release_migration_test.dart`, `test/fixtures/hive_v{1466,1480,1491}/`. Verify key cancellation, invalidation and interrupted import against preserved originals. | Host tests cover a subset of v44 entities and Android includes the wrapping adapter. Full activation, device Keystore and upgrade recovery are open. |
| age export/import, WebDAV, revisions, tombstones, categories and pass-through | `packages/fl_lib/rust`, `test/unit/store/{backup_v2,tombstone,segment_sync}_test.dart`, `test/e2e/{backup_sync,segment_sync}_test.dart`. Preserve IDs, child records, enum names and device-local timestamps. Test against an old peer. | Legacy backup/sync Rust and fixture tests ran. Native restore and peer synchronization are open. |

The rollback build includes local shell, PTY and PRoot. The native source tree has retired those on-device features. It preserves remote PTY, BusyBox compatibility, SSH Agent and SAF. Historical migrations and their fixtures remain regression inputs.

## Upstream references

- **foot 1.28.0** at `ab33c9a19d626f8d0ac0bd1adfdba21946ada948`. The Codeberg tag and Debian source export agree. Debian's signed source index records SHA-256 `17621ad2e38a83688202117599857212a65434ae0562752a38167537a6c35cbd` for `foot_1.28.0.orig.tar.xz`. Preserve Daniel Eklöf's MIT notice and the Unicode data notice. The pinned differential harness exercises parser actions and DEC Special Graphics. Full grid, reflow and specialized sequence comparisons remain open.
- **Conduit** at `9cd2ff9174e4ee8e9f0679d1da6aa4aa0edcf742`. The checkout matches the pin and includes its Apache-2.0 license and third-party notices. Use its connection factory, prompt coordinator and `terminal_session_controller.dart` as design references. Bundled shell binaries carry separate licenses.

## Android responsibilities at cutover

| Baseline component | Native disposition |
| --- | --- |
| MainActivity | Reimplement Framework callbacks in Java/JNI, including validated intents, lifecycle, privacy cover, insets and IME. |
| AppLocale, AppShortcuts, KeyboardShortcuts | Reimplement the Android locale, launcher and physical keyboard integration. Preserve host IDs in shortcuts. |
| ForegroundService, SessionsTileService, TransferNotification | Reimplement the foreground session notification, session tile and transfer progress. Keep stop and cancellation explicit. |
| IncomingActivity, IncomingFiles, DropListener | Native SAF open and create can return a user-authorized descriptor. Share/drop intents, persisted grants and the SFTP UI remain open. |
| RetiredWidgetData | Reimplement the one-time preference and Keystore cleanup for direct upgrades. Pair it with the remote retired-token revocation behavior. |
| ImpellerCompatibility | Retire with Flutter after the Vulkan replacement passes device gates. |
| GuestPath, LinuxDocumentsProvider | Retire with the on-device Linux userland after replacement acceptance. Keep the SFTP document picker. |

## Test commands

Run from the repository root. Tini reaps detached benchmark children in containers. A run without the subreaper failed eight benchmark-script tests in this environment. The Vulkan test uses an unobscured 24-bit X11 window, a Vulkan 1.3 driver and Khronos core and synchronization validation. It fails on diagnostics, pixel mismatches or a timeout. OpenSSH interop uses isolated loopback servers and temporary keys. Set `RUSERBOX_SSHD` to override the absolute server path.

```sh
tini -s -- cargo test --locked --workspace --no-fail-fast
cargo test --locked -p ruserbox-ssh -p ruserbox-storage -p ruserbox
cargo test --locked -p ruserbox openssh -- --ignored --skip zellij_keeps_live_pane --nocapture
RUSERBOX_ZELLIJ=/path/to/zellij cargo test --locked -p ruserbox zellij_keeps_live_pane -- --ignored --nocapture
xvfb-run -a -s '-screen 0 640x480x24' cargo test --locked -p ruserbox present_readback_and_resize -- --ignored --nocapture
RUSERBOX_GLSLC=/path/to/glslc RUSERBOX_SPIRV_VAL=/path/to/spirv-val \
  xvfb-run -a -s '-screen 0 640x480x24' cargo test --locked -p ruserbox \
  --features sdf-validation present_readback_and_resize -- --ignored --nocapture
RUSERBOX_FOOT_ARCHIVE=/path/to/foot_1.28.0.orig.tar.xz \
  cargo test --locked -p ruserbox-terminal --test foot_parser -- --ignored --nocapture
cargo test --locked -p sbm_native -p server_box_monitor
cargo clippy --locked -p ruserbox -p ruserbox-ssh -p ruserbox-storage --all-targets -- -D warnings
cargo ndk -t arm64-v8a --platform 33 clippy --locked --manifest-path app/Cargo.toml -- -D warnings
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

## V10 verification checkpoint

Implementation commit `a9470fc8b95aeb3f19295d2d30f0a4dd88178a31` was built from a clean checkout based on GitHub `main` at `61b0251358a0ecb0dcb6a9f333f8c28467094b3c`. Both legacy submodule pins were resolved. The earlier checkpoints and Flutter rollback remain in Git history. The live `main` baseline and PR #2 were checked independently. PR #2 is closed and unmerged.

| Verification | Observed result |
| --- | --- |
| Rust host workspace | Debian 13 x86-64, Rust 1.98.1, `tini -s -- cargo test --locked --workspace --no-fail-fast`. 1,429 passed, zero failed, 24 ignored in the default run. The same command on the `main` baseline passed 1,365 with 20 ignored. |
| Clippy | Locked workspace, Vulkan SDF feature and legacy backup/sync checks passed with `-D warnings`. Cargo reported a future-compatibility warning for the legacy `proc-macro-error2` dependency. |
| OpenSSH interoperability | Nine separate cases passed on OpenSSH 10.0p2. These include acknowledged PTY and resize, the app terminal task with a wide cell, synchronized cursor reply, paste and committed UTF-8, and SFTP paging, binary filename, byte limits and cancellation of a blocked sink. |
| Foot parser | One opt-in test passed against VT transitions compiled from the checksum-verified foot 1.28.0 source. The harness compares parser events with action shims. Full terminal behavior, resize/reflow and interactive application compatibility remain open. |
| Linux graphics | One combined Khronos synchronization-validation test passed on Mesa llvmpipe 25.0.7 with LLVM 19.1.7. It checked presentation retirement, pixel readback after resize and window replacement, and ten analytical GPU SDF distances on a 32×32 RGBA8 image. |
| Legacy fixtures | Flutter 3.50.0 analysis found no issues. The three Flutter backup, restore and genuine Hive suites passed all 72 tests with the SQLite3MultipleCiphers 2.6.1 checker. The checker includes exact v44 private-key bytes, names, identifiers, timestamps and revisions through redb reopen. The separate legacy Rust backup/sync workspace passed 120 tests with one ignored. |
| Monitor components | Twelve collector tests and five history repository tests passed in the host run. The Monitor library also built offline with `cargo build --locked --release --manifest-path monitor/Cargo.toml`. The current Android native and Monitor library dependency trees contain no SQLite or Flutter runtime packages. |
| Android cross-build | API 33 ARM64 Clippy passed with `-D warnings`. The offline debug build used Rust 1.98.1, NDK 28.2.13676358, SDK 35/36, build-tools 36.1.0, Temurin 25.0.5.1, cargo-apk2 1.5.0 and cargo-ndk 4.1.2. |
| Android package | `tech.lolli.toolbox`, versionCode `193203`, min API 33, target API 36, `arm64-v8a`. The verifier passed manifest, DEX, native entry points, signature and 16 KiB ELF and ZIP alignment for the one library. Two offline builds in the same clean checkout with the same key were byte-identical. |
| Physical Android | `adb devices -l` returned an empty device list. Installation, real GPU behavior, lifecycle, IME, SAF, Keystore, accessibility, power and upgrade remain unverified. |

The signed development APK SHA-256 is `b231bc3e139916ef8ae987a4d1e1cdaba8bc5db1a09d4e5099056a781c595bc8`. Its Android Debug certificate SHA-256 is `20f52a6d36926ec3b089641ea3f482663c52c76f91dc298aad8c3760c03461d5`.

The offline build in a second clean checkout also passed the APK verifier. Its SHA-256 was `dd2dd206f3274c841b3048ffd094c0e2f0eab7c6eaaeba0b8bce9b51623d5b44`. The manifest, resources and DEX matched exactly. The native library differed in debug data, symbols and 84 bytes of `.text`. Disassembly located those instructions in three `android-activity` Java API initializers. `jni-macros` 0.22.4 emits the type-mapping checks in hash-table iteration order. Independent release reproducibility remains open. [JNI macro source](https://docs.rs/crate/jni-macros/0.22.4/source/src/types.rs)

An isolated prototype sorted the emitted checks with `type_checks.sort_by_cached_key(ToString::to_string)` before code generation returned its tokens. With `CARGO_PROFILE_DEV_DEBUG=0`, `CARGO_PROFILE_DEV_STRIP=symbols` and the same debug key, two fresh offline builds from different paths passed the APK verifier and produced the same SHA-256 `87c8236ddf0ebfa70177678d4a9825aa01afc8316423845c3873bfa6497e41e3`. The stock dependency remains the checkpoint pin. Production verification still requires a reproducible dependency fix and the release signing lineage.

The Monitor at this checkpoint contained a Linux collector and a separately buildable redb/rkyv history library. The native Android terminal service passed the host PTY round trip. Source rollback is available at `bb15c850`. Database rollback depends on a preserved original or a verified encrypted restore.

## Terminal resize checkpoint

The normal grid repacks soft wraps across visible rows and bounded scrollback. The alternate grid keeps row and column positions and crops at the new edges. The app PTY task applies the latest viewport size before queuing the SSH window change.

Linux with Rust 1.98.1 passed 35 terminal core tests, 16 SSH crate integration tests, and five app tests. The opt-in foot parser comparison passed against the checksum-verified 1.28.0 archive. The nine separately run OpenSSH cases passed, including a live app resize to 12 rows by 60 columns verified inside the remote PTY with `stty size`. Host and API 33 ARM64 Clippy passed. The resize grid cases are host assertions. A differential reflow harness and Android viewport integration remain open.

## SFTP upload checkpoint

Ten separately executed OpenSSH cases passed, including a 150,000-byte streaming upload, a racing destination, confirmed replacement, a byte-limit failure and cancellation while the source was blocked. The fixture checked the destination and staging directory after each failure class. Host tests and Clippy passed. [Native transfer contract](NETWORKING.md#remote-applications)

## Monitor service checkpoint

`cargo test --locked -p server_box_monitor -p sbm_native` passed on Linux with Rust 1.98.1. The integration test ran the binary, negotiated both protocol versions, read a live sample through a watch token, checked scope, restarted the process, and checked revocation, password changes and retry delays. The missing-key test preserved the control database, and the envelope test rejected corruption and cross-database substitution. Host Clippy passed.

The independent locked release binary passed a TLS login and capability query with an explicitly trusted fixture certificate. The TCP listener refused plaintext off loopback, and the test client rejected the untrusted certificate. The Linux production dependency tree excluded SQLite and Android client dependencies.

## Monitor history checkpoint

The service test collected a live Linux sample, queried it through an exact time range using a watch token, checked a legacy minutes query and reopened the same history after a process restart. Missing history returned a gap. Unauthenticated and malformed requests were refused. Storage tests covered bounded deletion, timestamp endpoints, idempotent writes, weighted device detail and the redb metrics schema 1 upgrade. A counter test distinguished a measured idle rate from a reset, a disappeared device and a stale sample.

The locked workspace run on Linux with Rust 1.98.1 passed 1,446 tests, with 27 ignored. Monitor and API 33 ARM64 Clippy passed. The independent offline release binary had SHA-256 `70a63f134fffc7e814be41d8f98870d0e3db178eae36d6c02ff30ee2b0e14b4e` and no production SQLite or Android dependencies.

The next collection run matched live mount sizes in bytes to the history endpoint. Tests checked time-weighted short stretches, idle and missing-device gaps, the one-hour cap and atomic rollback of the aggregate and detail together when a batch exceeds capacity. AMD DRM readings and the legacy Li-poly battery filter were exercised against sysfs fixtures. The Linux test host had no DRM devices.

## Client host profile staging checkpoint

The storage suite passed 11 tests on Linux. The new repository test exercised reimport of the same stable ID, sharing a password between two hosts, rejection of missing keys and a credential-kind change, and exact values after reopen. Host and API 33 ARM64 Clippy passed.

Using the isolated SQLite3MultipleCiphers 2.6.1 checker, 73 Flutter backup and migration tests passed. All three genuine Hive release fixtures produced encrypted v44 exports that retained settings, private keys, SSH and Monitor configuration, host tags, passwords, revisions and the private-key references. The checker rejected an incorrect export password and each source file remained byte-identical. This records temporary staging behavior. Android activation and the remaining data graph require separate acceptance.

## Terminal text and Android package checkpoint

The terminal's selection and exact search use physical row and cell coordinates across scrollback and the active grid. They keep graphemes whole, discard wrap padding and cap a search at 1,024 query bytes and 256 matches. The session checks the snapshot revision before extracting text. Clearing scrollback advances that revision.

Linux passed 38 terminal tests, five app tests and ten separate OpenSSH cases. The app PTY case checked copying and finding a wide character and rejecting its old revision after resize. Host and API 33 ARM64 Clippy passed. The Linux llvmpipe Dynamic Rendering and synchronization check passed, including SDF compute readback.

The offline native development APK has application ID `tech.lolli.toolbox`, versionCode `193204`, min API 33, target API 36 and one `arm64-v8a` library. The package verifier checked the manifest, DEX, native entry points, debug signature and 16 KiB ELF and ZIP alignment. APK SHA-256 `c9d60bf5c7d147c19ab5a709f7994e6c912c23bf1fc2c7ab378dde99a3af2db3`. Debug certificate SHA-256 `20f52a6d36926ec3b089641ea3f482663c52c76f91dc298aad8c3760c03461d5`.

## Remote Zellij checkpoint

Twelve OpenSSH cases passed with an actual Zellij 0.46.1 executable running on the SSH fixture side. The test discovered the executable, created a named session in a path containing a space and apostrophe, detached the local terminal, rejected an incomplete name, reattached over a new verified connection and read the original pane's contents. A separate management connection terminated it. The fixture requires a Zellij executable and uses temporary socket and configuration directories. [Test release](https://github.com/zellij-org/zellij/releases/tag/v0.46.1)

Short exec preserved separate output streams and exit status, enforced the output limit, and reported an unconfirmed outcome when the test cancelled after a side effect. The fixture observed one execution. Host and API 33 ARM64 Clippy passed.

## Direct TCP forwarding checkpoint

Linux passed 17 SSH loopback tests and 15 separately selected OpenSSH 10.0p2 cases. The direct-channel cases sent binary data through a verified jump route, exercised both TCP half-close orders, enforced the server's destination allowlist and cancelled a blocked relay. Host Clippy passed. The client API starts one direct channel on a verified route. Listener management remains open.

## Native document picker checkpoint

The Kotlin-free development target can request a readable or newly created
document with Android's SAF. The framework result must carry a `content://`
URI. One process-wide worker opens the provider descriptor off the Java main
thread, and Rust owns the transferred FD. The bridge leaves permissions
transient. Host tests checked admission, cancellation, stale-result FD closure
and input validation. Transfer UI and provider tests on Android are open.

Host and ARM64 API 33 Clippy passed. The offline ARM64 debug APK has versionCode
`193205` and SHA-256
`e88529d0959b0aacdc83ec08533b63215ca5f8edcabacc5daa3650b0458ed6b9`.
The verifier checked the SAF DEX class and JNI export, absence of broad storage
permissions, debug signature, manifest and 16 KiB ELF and ZIP alignment.

## Direct Vulkan distance-field checkpoint

The Android renderer allocates the title's contour buffer and RGBA8 field with
the shared Vulkan allocator, generates the signed distances on GPU compute and
samples the field inside Dynamic Rendering on the swapchain. Linux llvmpipe
passed the Khronos synchronization validation. Readback matched 10 analytical
distances on a 32 × 32 field and verified the hole, clipping, resize and theme
color changes. The title is the exercised workload. The terminal atlas, MSDF,
egui composition and physical Android GPU validation remain open.

The offline ARM64 debug APK at versionCode `193206` passed the package verifier,
including the bundled font notice, JNI export and 16 KiB alignment. APK SHA-256
`263b52f7290d268c102f83510b74122648c1db8d8459068cc4f39300e753b2d0`.

The following integration checkpoint passed 1,465 locked workspace tests on
Linux, with 31 ignored. This includes the 15 font-crate tests and the new
bounded MSDF edge-coloring cases. API 33 ARM64 Clippy passed on this tree.

## Native source cutover checkpoint

The cutover removes tracked Dart sources, Flutter Rust Bridge, the Dart submodules and the Flutter/Gradle build from the active tree. The complete Flutter client and its build instructions remain available at `3b589fb31c52cbeb1bad4bdcea796e9976512785`. The retained migration fixtures match that revision byte for byte.

- `tini -s -- cargo test --locked --workspace --no-fail-fast` with `RUST_TEST_THREADS=2` passed 1,470 tests, with 31 ignored.
- `cargo clippy --locked --workspace --all-targets -- -D warnings` passed. The regular Android ARM64 dependency graph contains no Flutter Rust Bridge, SQLite or SQLx. The isolated historical checker still uses SQLite3MultipleCiphers.
- The Rust backup reader decoded the retained AGE, PBKDF2-SHA256 and AES-256-GCM fixtures. Lossless import into all native repositories and WebDAV integration remain open.
- `scripts/build-native-apk.sh debug` produced the debug-signed ARM64 APK `193207`. Manifest, DEX, signature, ELF and ZIP alignment verification passed. SHA-256 `f32be43e7f0a0977fa28e1e095140e6c981802a0844532a0583f8c0bd1fe72a0`.

## Native Gruvbox checkpoint

The native palette resolves all 16 historical combinations, with the original Gruvbox family using medium contrast. Android's system appearance drives foreground and canvas colors. The theme module also resolves terminal ANSI, extended and true-color values and preserves the chart accents.

- `cargo test --locked -p ruserbox` passed 10 tests, with 16 ignored. Host Clippy with `sdf-validation` and ARM64-target Clippy passed.
- The Linux Vulkan readback test verified the actual light and dark foreground pixels, the SDF glyph hole and the surface resize with Khronos synchronization validation enabled.
- The ARM64 debug-signed APK `193208` passed package verification. SHA-256 `8850d91d30a12edf606e30353b32e04690b6bccceede1385210c3f4dbf8c8de8`.

## Native workspace checkpoint

Each tab uses its own verified SSH attempt and terminal task. The workspace bounds opening, connected and retiring tabs together. A disconnect preserves the final grid. Closing a local Zellij tab detaches its SSH channel, and users can explicitly attach again or terminate the remote session.

- The regular Rust workspace suite passed 1,474 tests, with 32 ignored. The workspace budget test exercises cancellation before the SSH attempt runs. Host and Android-target Clippy passed for the app.
- `cargo test --locked -p ruserbox openssh -- --ignored --nocapture` passed 16 separate OpenSSH tests on Linux with Zellij 0.46.1. Two verified connections to the same host exchanged independent input, retained the disconnected screen and kept the other tab connected. A Zellij pane survived a local tab close, accepted a fresh verified attachment and stopped after an explicit termination request.
- The debug-signed ARM64 APK `193209` passed package verification. SHA-256 `fe90501288d2dbafa0bc3918f2ff830830c05ac3aa454f03b784a3e5e9502ef1`.

## egui swapchain checkpoint

The Android build composes egui appearance controls and the GPU SDF title in one dynamic-rendering pass. It passes touch input through the NativeActivity event loop and rebuilds the shared theme when the user changes appearance.

- The egui texture test verified that a partial update preserves old pixels and the complete image seen by the prior frame. The Linux Vulkan presentation test used llvmpipe and Khronos synchronization validation. It read both overlay colors from the final swapchain image while retaining the existing SDF and resize checks.
- Host Clippy with `sdf-validation` and Android-target Clippy passed. The ARM64 debug APK `193210` passed package verification. SHA-256 `9ffe235d806f7c622b9ea2c92f91ec1b5f6ad1d9cfc46ca82dae1baf368dc0ba`.

## Interactive native workspace checkpoint

The app connects the egui workspace to the authenticated SSH and Zellij services. The Android Keystore unlock is performed by a storage worker. The terminal viewport records GPU-generated multichannel glyphs, cursor shapes and cell colors into the same swapchain attachment as the egui controls. Android editor leases separate field edits from terminal preedit and commits.

- Host Clippy and 16 app tests with `sdf-validation` passed, with 18 opt-in tests ignored in that run. Separate runs passed 17 OpenSSH cases and the Vulkan readback with Khronos synchronization validation. The pinned foot oracle passed three comparisons, including cursor styles and their replies. The atlas tests exercise abandonment, eviction protection and cursor composition.
- Java compilation and API 33 DEX generation passed. ARM64 Clippy and the debug-signed APK `193211` passed package checks, including the new IME JNI export. APK SHA-256 `ed69c69c80f0ece6b5b5d5234281c8f1c8bdedb55af214f4e2dadff8685d047b`.
- The Android path currently exposes password quick connect and remote Zellij. The multichannel shader is an initial field generator. Per-channel endpoint correction, color glyphs and the msdfgen reference comparison remain open. Neither the IME bridge nor the workspace was run on an Android device in this checkpoint.

## Monitor WebSocket checkpoint

The independent Linux service issues single-use owner tickets and runs the
login shell in a bounded remote PTY. `cargo test --locked -p server_box_monitor`
passed 20 tests including the live HTTP/WebSocket integration. It exercises
watch-token refusal, origin checks, ticket replay, PTY resize, binary output,
shell exit and durable password-change revocation of live sessions and tickets.
Package-scoped Clippy passed with warnings denied. Retained-session attachment
and the Android Monitor terminal client remain open.

## Integrated native checkpoint

The code revision `723b2d8111b1ac689e9e4e2c181f1b3fa92968be` passed the Rust workspace suite with 1,485 tests passed and 34 ignored. Workspace Clippy completed with warnings denied. Cargo reports a future Rust compatibility warning in the transitive `proc-macro-error2` dependency.

The ARM64 debug APK `193211` passed manifest, DEX, JNI, signature and ELF/ZIP alignment checks. SHA-256 `79f1bb01fcb73bae60fc1d4d47dae1737d666412928380a0f8801ae294c20f9e`. The Android and Linux Monitor normal dependency closures contain no SQLite or Flutter runtime. The Monitor closure contains no Android, egui or Vulkan dependency.

## Remaining device checks

The recorded runs had no Android device attached. Check installation and upgrade with the release signing lineage, Vulkan features and synchronization logs, rotation/background/resume, `uiMode`, physical keys and Chinese IME, accessibility, SAF, Android Keystore, cross-signature import and power-loss recovery. Release Vulkan support for devices without presentation fences remains open. [Graphics](GRAPHICS.md#presentation-completion)

Record device, API, GPU/driver, refresh rate, thermal state, signing identity and workload. On the same device compare baseline and candidate cold start, input-to-display p50/p95/p99, throughput, CPU/GPU memory and idle/sustained power. Record candidate glyph cache hits/misses, GPU timings, database growth and write amplification.
