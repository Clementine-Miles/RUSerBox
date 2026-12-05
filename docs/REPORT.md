# Engineering report: Stage I and Stage II

This report holds the evidence for the [specification](SPECIFICATION.md). It
supersedes the V10 completion report and the Stage I report. Both remain in
history:
[V10 at `10f29cb`](https://github.com/sketchain/RUSerBox/blob/10f29cb/docs/V10_COMPLETION_REPORT.md) ·
[Stage I at `e289e9f`](https://github.com/sketchain/RUSerBox/blob/e289e9f/docs/STAGE_I_REPORT.md).
Commands are in [TESTING.md](TESTING.md).

**Levels used below:**
- **Implemented:** the code exists.
- **Compiled:** built for `aarch64-linux-android` API 33.
- **Linked:** in the release `.so`.
- **Packaged:** in the verified APK.
- **Host-tested:** run by tests on Linux x86-64. H means against real
  programs (sshd, Zellij, virsh, init systems, lavapipe Vulkan); F means
  against fakes or captured output.
- **Device-tested:** run on Android.
- **Fully validated:** all of the above in the target environment.

**No Android device or emulator was available in either stage. Nothing is
device-tested and nothing is fully validated. GitHub Actions did not run
(section 8). Every result here is a local run in a 4-vCPU Linux container.**
Vulkan results come from lavapipe, Mesa's software rasterizer. They
exercise the real API under Khronos validation, but they are not device
evidence.

## 1. Removed backends, modules, crates and dependency paths

| Stage | Removed | Why |
| --- | --- | --- |
| I | `crates/sbm_redfish` (Redfish/BMC, reqwest, x509-cert) | out of scope; no UI used it |
| I | `crates/sbm_virt` (Proxmox VE client, old libvirt layer) | Proxmox removed; libvirt rewritten in `sbm_parser` |
| I | `sbm_parser` modules: bench, container(+backup), cron, exec_session, files, iperf, monitor_agent, shares, snippet, users, firewall; procd; log/unit-definition helpers; Windows administration | no caller in the native app, or out of scope |
| II | `crates/sync`: hybrid-clock merge and WebDAV engine, 4,284 lines | the app used only the backup envelope, which moved into `crates/storage` |
| II | Test-only SDF pipeline: `graphics/{sdf,preview,sdf_validation}.rs`, `sdf.comp`, `sdf_quad.{vert,frag}`, the frame "title" layer | duplicated the production `msdf.comp`; the oracle now checks the production shader |
| II | `assets/locales` (17 Flutter-era catalogs), `assets/distro`, `assets/yabs.b64`, `assets/app_icon.png`, `scripts/{update-yabs,check-lfs}.sh`, `docs/notes`, `third_party/proto` | nothing read, built or packaged them |
| II | age 0.11 and the RustCrypto generation it pinned | upgraded to age 0.13, which shares russh's generation |

**Dependency paths cut from the Android closure:**
- **Stage I:** reqwest, x509-cert, tokio-tungstenite, semver.
- **Stage II** (`cargo tree`, Stage I final vs Stage II final): 44 packages
  left and 16 arrived.
  - **Gone:** `ruserbox-sync`, `blake3`, `rand` 0.8 / `rand_chacha` /
    `rand_core` 0.6, and the whole older RustCrypto generation (`digest` 0.10,
    `cipher` 0.4, `aead` 0.5, `sha2` 0.10, `hmac` 0.12, `hkdf` 0.12, `pbkdf2`,
    `scrypt` 0.11, `salsa20` 0.10, `chacha20` 0.9, `poly1305`,
    `generic-array`, …), which age 0.11 pinned beside russh's.
  - **Arrived:** age 0.13 brings newer `bech32`, `x25519-dalek`,
    `chacha20poly1305`, `i18n-embed`/`fluent`, `nom` 8, and `hpke`/`x-wing`/
    `turboshake`. age 0.13 makes these non-optional even for scrypt-only use.

## 2. Service management and libvirt

`sbm_parser::service` uses one model for systemd, OpenRC, Dinit (system and
user), s6 and s6-rc:
- `ServiceUnit` with scope, state, startup and offered actions;
- `ServiceListing`;
- `ServiceLoadError`.

Detection is capability-based and reports every usable manager. The default
follows PID 1. Actions run once with `sudo -n`, never with a password
prompt, and a command whose outcome is unknown is never repeated.

`sbm_parser::libvirt` runs `virsh` with an explicit URI over the existing SSH
connection:
- one overview round trip;
- UUID identity;
- `virDomainState` mapping;
- power plans per state;
- classified errors;
- an exit status for every section.

**Host-tested (H):**
- Dinit, s6, s6-rc and OpenRC in an Alpine chroot (Stage I);
- the libvirt 10.0 test driver (both stages);
- the admin flow through real sshd with fake `dinitctl`/`virsh`.

**Not tested:** systemd actions on a systemd PID 1, and a real
`qemu:///system`. `sbm_parser` is unchanged in Stage II.

## 3. redb, rkyv, bytecheck, ring and Keystore compatibility

- **Versions:** redb `=5.0.0` since its introduction (file format v3), rkyv
  0.8 with bytecheck, ring AES-256-GCM and HKDF.
- **Format:** client schema `RUSerBox/client/1`, `RBXC` v1 envelopes,
  unchanged in both stages.
- **Fixtures:** authentic baseline files (`client-v1.redb`,
  `monitor-metrics-v2.redb`) written by the unmodified baseline code still
  open (H).
- **Keystore:** wrapping is tested against a software provider for every
  `KeyError` (F). The real Android Keystore is *not tested*.
- **Backups (Stage II):** a backup written by the Stage I code (age 0.11)
  is a fixture (`test/fixtures/backup/backup-age011.age`) and opens with age
  0.13 (H). New backups use the same `age -p -a` format at scrypt work
  factor 17; files above work factor 20 are refused.

## 4. Migration, encryption, integrity and recovery

Stage I made these changes:
- Opens refused for a key, metadata or version reason leave files
  byte-identical (before, a refused open rewrote header bytes).
- redb open panics are contained as `Damaged`.
- Stale create staging is cleaned.
- The SSH pool is invalidated on host, credential and trust changes.

Tests, all H:
- 71 damaged-file cases: no panic escapes and no file is replaced;
- 6 Keystore refusals;
- SIGKILL at 3 points loses at most the transaction in flight;
- read-only refusal;
- real ENOSPC on tmpfs (re-run in Stage II, passed);
- 8 × 25 concurrent commits;
- per-byte tamper, truncation and cross-table substitution;
- cross-device backup restore that writes nothing on tamper or cancel.

There is no legacy data migration, by instruction. The Stage II backup move
changed no on-disk format.

## 5. Storage benchmarks and bottlenecks

`cargo run --release -p ruserbox-storage --example storage_bench`. The
figures are medians of 5 rounds on ext4 in the container. Baseline
(`e289e9f`) and Stage II were run back to back.

| Measure | Stage I final, run 1 / 2 | Stage II final, run 1 / 2 |
| --- | --- | --- |
| `create` (new store, µs) | 2,142.8 / 2,251.2 | 2,271.2 / 1,983.0 |
| `put_setting`, one durable commit (µs) | 224.5 / 216.4 | 221.2 / 187.0 |
| `setting` read (µs) | 2.35 / 2.39 | 2.39 / 2.36 |
| reopen with 1,000 settings (µs) | 780.5 / 766.0 | 799.9 / 651.2 |
| open baseline fixture (µs) | 522.2 / 676.3 | 583.5 / 495.3 |
| `host_profile` read (µs) | 1.77 / 1.79 | 1.79 / 1.75 |
| file size, 1,000 inserts + 1,000 overwrites | 622,592 B | 622,592 B |
| growth during the overwrite pass | 0 B | 0 B |
| disk bytes per payload byte, insert / overwrite | 135.1 / 147.6 | 135.1 / 147.6 |
| peak RSS of the benchmark | 4,508 / 4,560 KiB | 4,456 / 4,452 KiB |

Stage II did not touch the redb path. The differences are within the
run-to-run spread of about ±10 % that Stage I recorded. File size, write
amplification and memory are identical. For comparison, the Stage I
baseline (`33a7756`) measured `put_setting` at 235.6 µs and reads at 2.54 µs
in an earlier container.

**Bottleneck:** every `put_*` is its own durable redb commit. About 135
bytes reach the disk per payload byte, and the commit dominates write
latency. That is acceptable for the client's rare writes; a bulk import must
batch its records. Reads, at about 2.5 µs including AES-GCM and bytecheck,
are not a bottleneck. *Not measured:* Android flash latency and app memory
on a device.

## 6. Vulkan rendering milestone

All six milestones (A–F) are implemented, compiled, linked and packaged:
- surface;
- pipeline;
- egui;
- terminal geometry;
- GPU glyphs;
- integrated workspace with real SSH/Zellij output.

**Host-tested on lavapipe** with Khronos core and synchronization
validation (zero messages required):
- presentation with readback;
- three resizes;
- 64 unread frames, then retirement;
- swapchain replacement on a new window;
- the production distance-field oracle;
- terminal SGR backgrounds, GPU glyph colors and atlas updates;
- the egui overlay order.

These run twice: with presentation fences, and on the Android 13 fallback
path without `swapchain_maintenance1`. `openssh_terminal_output_reaches_the_vulkan_renderer`
and the Zellij test render live remote output and check pixels.

**Stage II fixes:**
- Devices without `VK_EXT_swapchain_maintenance1` were refused; that
  includes stock Android 13, the minimum SDK.
- Rotated displays used `currentTransform` without pre-rotation.
- Adapter rejection now names the missing requirement.
- Retirement now waits for the present queue (2 of 21 runs failed
  validation before, 0 of 60 after).
- A failing Vulkan test corrupted the heap through a dangling
  debug-messenger pointer instead of reporting its assertion.

**Highest level reached:** host-tested on software Vulkan. *Not
device-tested.*

## 7. GPU SDF/MSDF, glyph atlas and terminal renderer

| Component | Level |
| --- | --- |
| NDK Font API discovery (`ASystemFontIterator`, `AFont`) | implemented, compiled, linked, packaged; not host-testable |
| HarfRust shaping in cell spans, Fontations outlines, collections and variation axes | host-tested |
| CPU contour prep and MSDF edge coloring (msdfgen-derived) | host-tested |
| `msdf.comp` distance fields (lines, quadratics, cubics, holes, degenerate edges) | host-tested (H, lavapipe): 10 exact distances read back from the atlas; a wrong expectation fails the test with the texel |
| Paged atlas: RGBA8, 4 × 1,024², 1,024 tiles, ≤ 12 new glyphs per submission, fence-safe reuse | host-tested |
| Direct terminal rendering in the swapchain pass with egui on top | host-tested (H) with real sshd and Zellij output |
| Color glyphs | *not implemented* |
| Device quality at small sizes, DPI, GPU variety | *not tested* |

**Measured (ignored measurement tests, release build, host):**
- **Glyph preparation:** a full screen of mixed text needed 102 glyphs over
  9 layouts, at about 100 µs of CPU per glyph (2,879 edges).
- **Warm layout:** about 119 µs for 1,921 quads; atlas residency 102 of
  1,024 tiles. Every warm glyph was a cache hit.
- **VT throughput** (Stage II row-map ring; it replaced a full-grid rotate
  per line feed): 4.0 → 15.9 MiB/s ASCII and 4.4 → 20.6 MiB/s mixed SGR/CJK.
  A differential test over 300 random VT streams gave identical screens.
- **Remaining VT cost:** one heap `String` per cell. It is documented, not
  changed.

GPU time per frame, idle activity and device frame latency were not measured
on a device.

## 8. Android build, packaging, device tests and CI

| Item | Stage I final | Stage II final |
| --- | --- | --- |
| versionCode | 193214 | 193216 (193215 at Phase IV) |
| Debug APK bytes | 94,768,060 | 94,481,340 |
| Debug APK SHA-256 | `15929186…218c1` | `7265faec…a4434` |
| Release stripped `.so` bytes (same container, back to back) | 24,358,296 | 24,332,696 |
| Release `.so` cold build | 148 s (cold, release profile) | 136 s (cold release profile; −25,600 B smaller `.so`) |
| ELF `LOAD` alignment | 0x4000 | 0x4000 |
| `NEEDED` | libdl, libandroid, liblog, libm, libc | same; Vulkan is loaded at run time |
| `verify-native-apk.py` | passed | passed: package `tech.lolli.toolbox`, Vulkan 1.3 `uses-feature`, DEX classes, JNI exports, one stored page-aligned arm64 library, signature |
| Device-tested | no | no: blocked, no device or emulator ([procedure](TESTING.md#device-acceptance-procedure)) |

**CI.** The single workflow, "Native verification" (`analysis.yml`), is
`active` and triggers on `push` to `main`, `pull_request` and
`workflow_dispatch`.
- **Runs:** GitHub reports **0 workflow runs in the repository**, for this
  stage's pushes to `main` (`1a5e63b`, `366d025`, `1e7ead5`) and for every
  earlier commit. There are no check runs or statuses either.
- **Blocker:** reading `actions/permissions` returns HTTP 403 from this
  session's proxy ("Access to this GitHub Actions path is not permitted
  through this proxy"), so the repository's Actions setting could not be
  read.
- **Cause:** a valid workflow that triggers on `main` yet never runs means
  Actions is disabled for this fork or its owner. Forks have Actions off
  until it is enabled in Settings → Actions. Nothing in the repository can
  change that.
- **Workflow file:** the Stage I repair stands, and it needs no Stage II
  change. It never named `crates/sync`, the locales or the removed
  shaders, and builds the same test, Clippy, libvirt, ENOSPC, init-backend
  and APK steps.
- **Status:** none of the results here are CI results.

## 9. Consolidation and dependency reduction

`scripts/measure-deps.sh`:

| Measure | Stage I start | Stage I final | Stage II final |
| --- | --- | --- | --- |
| Workspace members | 12 | 10 | 9 |
| `Cargo.lock` packages | 474 | 429 | 388 |
| Host normal+build closure | 351 | 309 | 277 |
| Android normal closure | 381 | 340 | 312 |
| Android normal+build closure | 389 | 349 | 321 |
| Monitor closure | 105 | 104 | 104 |
| Android feature-closure lines | 1,767 | 1,580 | 1,557 |
| Android duplicate crate names | 30 | 30 | 9 |

**Remaining Android duplicates and their causes:**
- `harfrust`, `skrifa`, `read-fonts`: egui 0.36, pinned by
  egui-ash-renderer 0.13, embeds an older Fontations. Downgrading the font
  engine was rejected because the APIs differ too much.
- `getrandom`, `hashbrown`, `syn`, `thiserror`(-impl), `jni-sys`: upstream
  version splits.

**Kept, with evidence:**
- `hyper`, `rustls` and `webpki-roots`: the Monitor client.
- `roxmltree`: nvidia-smi XML.
- `regex`: 12 BSD/macOS `top`/`vm_stat` patterns. Hand-parsing them would
  trade 4 crates for parser risk on output no host test can reproduce.

**Stage II source change:**
- Rust: +1,096 / −5,253 lines.
- All files: +1,370 / −42,565, mostly unused locale catalogs.

**Consolidation:**
- One backup envelope instead of two layers. Its error mapping is folded
  into `BackupError`.
- One distance-field shader and pipeline instead of two.
- One validation messenger helper for all Vulkan tests.
- `draw_terminal_and_check` is shared by the fixture and the remote render
  tests.

**Stage I consolidation:**
- one service model for five managers;
- one libvirt module;
- one SSH pool path for terminal and admin.

## 10. Limitations, failures, blocked tests and V10 deviations

**Blocked:**
- All device acceptance (no device or emulator).
- GitHub Actions (section 8).
- Stage II re-run of `init_backends`: the Alpine root download was refused
  in this session. It passed in Stage I, and `sbm_parser` has not changed
  since.

**Not tested:**
- systemd actions on a systemd PID 1;
- `qemu:///system`;
- Keystore on hardware;
- Vim/Emacs on device;
- IME and physical keyboards;
- SAF;
- accessibility;
- device performance and memory.

**Known limitations:**
- Color glyphs are not implemented.
- There is no Vulkan pre-rotation; the compositor rotates.
- The duplicate Fontations version remains.
- One `String` per terminal cell.
- redb 5.0.0 can panic on a damaged file; the panic is contained.
- SFTP replace cannot preserve hard links, ACLs or xattrs, and has a
  check-to-rename window.
- Remote and dynamic forwards are stored but not run.
- No Monitor alerts.

**Failures:** none open in the recorded runs.

**Deviations:**
- `RUSerBox_V10.md` is absent; [SPECIFICATION.md](SPECIFICATION.md)
  replaces it.
- The removals in section 1, made by instruction. The WebDAV sync engine is
  removed rather than wired, because it was unused and V10 sync is out of
  scope for this milestone.
- OpenJDK 21 instead of the pinned Temurin 25 for packaging.

**Licensing:**
- AGPL-3.0 is kept.
- The GPL-3.0-only notice of the former sync crate is preserved for the
  derived `envelope.rs`.
- foot, Conduit, msdfgen, egui and font notices are unchanged.

## 11. Reproduction, artifacts and commits

```sh
source env.sh   # ANDROID_HOME, JAVA_HOME, NDK, RUSERBOX_GLSLC, RUSERBOX_SPIRV_VAL, CARGO_PROFILE_DEV_DEBUG=0
cargo fmt --all --check
tini -s -- cargo test --locked --workspace --no-fail-fast
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo clippy --locked -p ruserbox --all-targets --features sdf-validation -- -D warnings
cargo ndk -t arm64-v8a --platform 33 clippy --locked --manifest-path app/Cargo.toml -- -D warnings
mkdir -p /run/sshd && cargo test --locked -p ruserbox openssh -- --ignored --skip zellij_keeps_live_pane
VK_ICD_FILENAMES=…/lvp_icd.json xvfb-run -a -s '-screen 0 640x480x24' \
  cargo test --locked -p ruserbox --features sdf-validation present_ -- --ignored --test-threads=1
VK_ICD_FILENAMES=… RUSERBOX_ZELLIJ=/path/to/zellij xvfb-run -a -s '-screen 0 640x480x24' \
  cargo test --locked -p ruserbox --features sdf-validation openssh_terminal_output -- --ignored
cargo test --locked -p sbm_parser --test libvirt_driver -- --ignored
sudo cargo test --locked -p ruserbox-storage --test recovery -- --ignored
cargo run --release --locked -p ruserbox-storage --example storage_bench
scripts/measure-deps.sh
scripts/build-native-apk.sh debug
cargo ndk -t arm64-v8a --platform 33 build --locked --release --manifest-path app/Cargo.toml --lib
```

**Artifacts:** the debug APK is at `target/debug/apk/ruserbox.apk` (not
committed; SHA-256 in [TESTING.md](TESTING.md#recorded-results)). The
fixtures are:
- `test/fixtures/storage/*.redb`;
- `test/fixtures/backup/backup-age011.age` (password `fixture-password`);
- `crates/sbm_parser/tests/fixtures/libvirt/node.xml`.

| Commit | Content |
| --- | --- |
| `10f29cb` | V10 completion (Stage I baseline) |
| `33a7756`, `a741bfe`, `6ea77f5`, `7529b34`, `e289e9f` | Stage I: fixtures; backend pruning; storage safety; rustfmt; final report |
| `1a5e63b` | Stage II Phase IV: presentation without `swapchain_maintenance1`, identity pre-transform, adapter diagnostics |
| `366d025` | Stage II Phase V: SSH→Vulkan and Zellij render tests, VT row-map ring |
| `1e7ead5` | Stage II Phase VI: backup into storage on age 0.13, sync and SDF-oracle pipelines removed, messenger unwind fix |
| this commit | final measurements, specification, report, device procedure |
