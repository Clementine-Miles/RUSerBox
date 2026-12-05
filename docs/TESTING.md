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

- **Stage II final tree** (local runs, not CI): 447 workspace tests passed,
  0 failed, 41 ignored by default.
  - The 36 tests of the removed sync crate are gone, and 4 envelope tests
    were added.
  - fmt, host Clippy, `sdf-validation` Clippy and Android Clippy are clean.
  - 18 OpenSSH tests passed, plus the live Zellij test (Zellij 0.46.1).
  - The OpenSSH-to-Vulkan render test and the `present_` pair passed on
    lavapipe under synchronization validation.
  - 3 libvirt-driver tests, the root ENOSPC test and 28 Monitor tests passed.
  - `init_backends` was not re-run, because no Alpine root could be prepared
    in this container. `sbm_parser` is unchanged since Stage I.
  - Debug APK `193216` SHA-256:
    `7265faecbbad59b88c39b30d4ad24754674abe674e7db39cb3cb323a2f8a4434`.
  - Details: [REPORT.md](REPORT.md).
- **Stage I final tree:** 479 passed, 39 ignored; APK `193214` SHA-256
  `15929186f0f1c7e464a142691aaa60c36ba9d44cd7344419fcb05d3068f218c1`.
  [Stage I report](https://github.com/sketchain/RUSerBox/blob/e289e9f/docs/STAGE_I_REPORT.md)
- **Earlier checkpoints:**
  - V10 completion: 1,514 tests.
  - Integrated native checkpoint `723b2d81`: the only GitHub Actions run on
    record. [Run](https://github.com/Clementine-Miles/RUSerBox/actions/runs/46879907833)
  - Earlier APKs `193211`–`193214`.
  - Evidence: [earlier TESTING.md](https://github.com/sketchain/RUSerBox/blob/e289e9f/docs/TESTING.md#recorded-results)

A previous clean-checkout comparison found differences in three
`android-activity` Java API initializers. The local `jni-macros` patch orders
the generated checks deterministically. [Patch provenance](../vendor/jni-macros/PATCH.md)

## Device acceptance procedure

No Android device has run RUSerBox yet. Use a real ARM64 phone with
Vulkan 1.3 and Android 13 or later, and record the following:

- the commit and APK SHA-256;
- `adb shell getprop ro.product.model` and `ro.build.version.release`;
- the Vulkan line of `adb shell dumpsys gpu`, or
  `adb shell cmd gpu vkjson | head`.

```sh
scripts/build-native-apk.sh debug
adb install -r target/debug/apk/ruserbox.apk   # an upgrade from 193214 must keep the data
adb logcat -c
adb shell am start -n tech.lolli.toolbox/.NativeClientActivity
adb logcat -s RUSerBox:V AndroidRuntime:E DEBUG:V vulkan:V '*:F'
```

Pass each item and note the logcat result.

1. **Startup.** The app starts with no fatal error or tombstone.
   - An unsupported GPU must show "this device cannot run RUSerBox's Vulkan
     1.3 renderer (…)" naming the missing requirement.
2. **Storage.**
   - Create a machine.
   - Force-stop with `adb shell am force-stop tech.lolli.toolbox` and
     relaunch: the machine is still there. This covers redb creation,
     Keystore wrapping and encrypted reads.
3. **Rendering.**
   - egui renders and responds to touch.
   - Switch the theme family, mode and accent: colors change at once and the
     terminal glyphs stay resident.
4. **Terminal.**
   - Connect to an SSH server and verify the host key.
   - Run `printf '\e[41m R \e[0m 中文 ✓\n'; ls --color; vim`, then exit vim.
   - Text is sharp at 10 pt and 32 pt; CJK, the red background and the
     cursor are correct.
5. **Remote Zellij.** Attach, create, detach, reattach after toggling
   airplane mode, and terminate.
6. **Rotation.** Rotate both ways several times: there is no stretched or
   rotated frame, and the session stays connected.
7. **Background and foreground.**
   - Press Home and wait 30 s, then return. Repeat with the screen locked.
   - Rendering resumes and the session survives, with the foreground service
     shown while operations run.
8. **Input.**
   - Soft keyboard: Latin, then Chinese pinyin with candidate selection.
     Nothing is sent before commit.
   - Physical keyboard: Ctrl, Alt and arrows in vim.
   - Paste.
9. **Files and backup.** SAF import of a private key; write a backup, then
   restore it on a fresh install.
10. **Resources.** Run `adb shell dumpsys meminfo tech.lolli.toolbox` before
    and after 10 minutes of `yes | head -c 50M` scrolling plus 20 rotations;
    the totals should return to steady state.
11. **Optional validation layers.** Install the Khronos layers APK and run
    `adb shell settings put global enable_gpu_debug_layers 1`,
    `gpu_debug_app tech.lolli.toolbox` and
    `gpu_debug_layers VK_LAYER_KHRONOS_validation`. Repeat items 3, 6 and 7
    with zero validation messages.

## Physical-device coverage

The recorded checks cover Linux host execution and Android packaging. Device
acceptance remains open for signing-lineage updates, Vulkan presentation,
rotation, resume, physical keyboards, Chinese IME, SAF, accessibility,
Keystore, and performance. [Graphics](GRAPHICS.md#presentation-completion)
