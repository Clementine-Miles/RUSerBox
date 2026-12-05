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
