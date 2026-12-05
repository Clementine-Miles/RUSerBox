# Verification

## Test commands

Run from the repository root. Tini reaps detached test children on Linux.
OpenSSH tests start isolated servers with temporary keys. Set `RUSERBOX_SSHD`
to an absolute server path if needed. The Vulkan test uses a 24-bit X11 window,
a Vulkan 1.3 driver and Khronos core and synchronization validation.

```sh
tini -s -- cargo test --locked --workspace --no-fail-fast
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked -p ruserbox openssh -- --ignored --skip zellij_keeps_live_pane --nocapture
RUSERBOX_ZELLIJ=/path/to/zellij cargo test --locked -p ruserbox zellij_keeps_live_pane -- --ignored --nocapture
RUSERBOX_GLSLC=/path/to/glslc RUSERBOX_SPIRV_VAL=/path/to/spirv-val \
  xvfb-run -a -s '-screen 0 640x480x24' cargo test --locked -p ruserbox \
  --features sdf-validation present_ -- --ignored --nocapture --test-threads=1
RUSERBOX_GLSLC=… RUSERBOX_SPIRV_VAL=… RUSERBOX_ZELLIJ=/path/to/zellij \
  xvfb-run -a -s '-screen 0 640x480x24' cargo test --locked -p ruserbox \
  --features sdf-validation openssh_terminal_output zellij_keeps_live_pane -- --ignored --nocapture
cargo test --release --locked -p ruserbox-terminal --test throughput -- --ignored --nocapture
RUSERBOX_GLSLC=… RUSERBOX_SPIRV_VAL=… cargo test --release --locked -p ruserbox \
  --features sdf-validation measure_full_screen_layout -- --ignored --nocapture
RUSERBOX_FOOT_ARCHIVE=/path/to/foot_1.28.0.orig.tar.xz \
  cargo test --locked -p ruserbox-terminal --test foot_parser -- --ignored --nocapture
cargo test --locked -p server_box_monitor
cargo test --locked -p sbm_parser --test libvirt_driver -- --ignored
sudo RUSERBOX_INIT_ROOT=/path/to/alpine-root \
  cargo test --locked -p sbm_parser --test init_backends -- --ignored --test-threads=1
scripts/build-native-apk.sh check
scripts/build-native-apk.sh debug
```

The foot parser oracle uses foot 1.28.0, commit
`ab33c9a19d626f8d0ac0bd1adfdba21946ada948`. The Debian source archive SHA-256
is `17621ad2e38a83688202117599857212a65434ae0562752a38167537a6c35cbd`.
The Conduit design reference is `9cd2ff9174e4ee8e9f0679d1da6aa4aa0edcf742`.
[foot](https://codeberg.org/dnkl/foot) · [Conduit](https://github.com/gwitko/Conduit/tree/9cd2ff9174e4ee8e9f0679d1da6aa4aa0edcf742)

The `present_` pair runs the same presentation, production distance-field
oracle, terminal and egui fixture with and without `VK_EXT_swapchain_maintenance1` presentation fences.
`openssh_terminal_output_reaches_the_vulkan_renderer` takes the grid of a
live SSH session and checks the presented pixels; with `sdf-validation` and a
`DISPLAY`, the Zellij test also renders the reattached pane. Host Vulkan runs
use lavapipe (`VK_ICD_FILENAMES=…/lvp_icd.json`): software rendering, not
device evidence.

OpenSSH tests need sshd's privilege-separation directory (`/run/sshd`); a
fresh container may lack it.

### Service managers and libvirt against the real programs

`libvirt_driver` runs the generated `virsh` scripts against libvirt's
built-in test driver (`test:///…/tests/fixtures/libvirt/node.xml`): real
libvirt API code, an in-memory hypervisor, no daemon. Each `virsh` process
starts from the file, so actions are checked by their own exit status and
classified error. It needs `virsh` (libvirt-clients).

`init_backends` runs Dinit (system and user daemons), s6, s6-rc and OpenRC in
a Linux root through `chroot` and drives them only with the generated
detection, listing and action commands. It needs root. An Alpine root with
the managers installed is enough:

```sh
apk.static -X https://dl-cdn.alpinelinux.org/alpine/v3.22/main \
  -U --initdb --keys-dir /path/to/alpine-keys -p /path/to/alpine-root \
  add alpine-base dinit s6 s6-rc openrc
```

The tests create services named `rbx-*` and remove them and their daemons on
exit. `/proc` is not mounted in the root, so detection there falls back to
the fixed scan-directory list, as it would on a machine whose `/proc` hides
other users' processes.

## Recorded results

- Stage I final tree (local runs, not CI): 479 workspace tests passed with
  39 ignored by default; fmt, host and Android Clippy clean; 18 OpenSSH,
  3 real-manager, 3 libvirt-driver tests and the root ENOSPC test passed.
  The verified ARM64 debug APK `193214` had SHA-256
  `15929186f0f1c7e464a142691aaa60c36ba9d44cd7344419fcb05d3068f218c1`.
  GitHub Actions recorded no runs. See [STAGE_I_REPORT.md](STAGE_I_REPORT.md).
- The V10 completion head (`163d76b` plus its report) passed 1,514 workspace
  tests with 36 ignored by default. `sbm_virt`'s
  `probe_finds_pve_and_containers` fails only where `/run/systemd/container`
  exists, as in Docker build containers. Workspace and Android `arm64-v8a`
  clippy were clean, and 18 OpenSSH tests passed. No device run was made. See
  [V10_COMPLETION_REPORT.md](V10_COMPLETION_REPORT.md).
- The integrated native checkpoint `723b2d81` passed 1,485 workspace tests,
  with 34 ignored by default. Separate runs passed the OpenSSH, foot and Linux
  Vulkan checks. The Vulkan run checked rendered pixels and presentation
  retirement under Khronos synchronization validation. [Full baseline evidence](https://github.com/Clementine-Miles/RUSerBox/blob/7590ed8f5af7dc7c97091afbbb81f0724d242c50/docs/TESTING.md)
- The Linux Monitor suite in that checkpoint passed 20 tests. Its live
  HTTP/WebSocket case covered ticket replay, watch-token refusal, PTY resize,
  binary output, shell exit and password-change revocation.
- GitHub Actions validated a clean build for `7590ed8f`, including the ARM64
  `193211` development APK. The package check covers the manifest, DEX, JNI
  exports, debug signature, ABI and ELF/ZIP alignment. [GitHub Actions](https://github.com/Clementine-Miles/RUSerBox/actions/runs/46879907833)
- The TOML and legacy client cleanup passed 1,486 workspace tests with 33
  ignored by default, 16 separate OpenSSH tests including Zellij recovery,
  and host and Android Clippy. The verified ARM64 debug APK `193211` had
  SHA-256 `47de221820ec9360233ad258b2c3222e160db06076462aeb9847a66d71465c9c`. [GitHub Actions](https://github.com/Clementine-Miles/RUSerBox/actions/runs/46992587779)
- The saved machine checkpoint passed 1,489 workspace tests with 33 ignored
  by default, 16 separate OpenSSH tests, and host and Android Clippy. The
  repository tests verify stable IDs after reopening redb, opt-in password
  storage, paging, and refusal to connect with a stale endpoint or to bypass a
  configured jump route. The verified ARM64 debug APK `193212` had SHA-256
  `e150e4272396f5199fd2d88f30db031ced570cec60dfceffc3370933887e492d`. [GitHub Actions](https://github.com/Clementine-Miles/RUSerBox/actions/runs/46994461335)
- The appearance checkpoint passed 1,491 workspace tests with 33 ignored by
  default. The stored TOML tests cover all enum combinations, reopening the
  database and preserving a record from a future schema. Host and Android
  Clippy, three foot comparisons and the Linux Vulkan synchronization test
  passed. The verified ARM64 debug APK `193213` had SHA-256
  `31dc8c93ede03825d3aa698b8c55d027124239a116bffc16bdeb434d71729023`. [GitHub Actions](https://github.com/Clementine-Miles/RUSerBox/actions/runs/46995187047)
- The Monitor configuration checkpoint passed 1,494 workspace tests with 33
  ignored by default, 16 separate OpenSSH tests and workspace Clippy. The live
  Monitor test provisions and starts a service from TOML and checks retention
  through the protocol. A separate Linux release build served verified HTTPS
  with relative certificate paths and an 11-day retention setting. The release
  binary SHA-256 was `72f6b6966fc31e08e4cb75aefde2388a8553e1a81bf55db1f7fbea6b671f4b26`. [GitHub Actions](https://github.com/Clementine-Miles/RUSerBox/actions/runs/46996176454)
- The saved password removal checkpoint passed 1,496 workspace tests with 33
  ignored by default, 16 separate OpenSSH tests and host and Android Clippy.
  The new regression tests verify shared-credential retention, last-reference
  removal across reopening, stale revision refusal and preserved host pins.
  The verified ARM64 debug APK `193214` had SHA-256
  `68b7dfd7d15de724d0c46427c9bfad46fe9b08597cfc900d6f485ff854f1718a`.

A previous clean-checkout comparison found differences in three
`android-activity` Java API initializers. The local `jni-macros` patch orders
the generated checks deterministically. [Patch provenance](../vendor/jni-macros/PATCH.md)

## Physical-device coverage

The recorded checks cover Linux host execution and Android packaging. Device
acceptance remains open for signing-lineage updates, Vulkan presentation,
rotation, resume, physical keyboards, Chinese IME, SAF, accessibility,
Keystore, and performance. [Graphics](GRAPHICS.md#presentation-completion)
