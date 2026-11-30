# Android arm64 refactor record

This report covers the November 2026 Flutter refactor from `dfb7bed` through `bb15c850`. Current build and migration status are documented separately. [Original report](https://github.com/Clementine-Miles/RUSerBox/blob/bb15c850b1400ae0c4948e06920fb83750dea02c/docs/REFACTOR_REPORT.md) · [Native acceptance](TESTING.md)

## Scope

- Consolidated the app and release CI on Android arm64, alongside Linux host tests. Preserved the application ID and published arm64 versionCode formula. [Building](BUILDING.md)
- Removed AI/MCP, desktop/iOS/web clients, the Windows server backend, RDP/VNC, widgets, the theme store and the in-repository Monitor server. Preserved SSH Agent, the Monitor client and unsupported Windows profiles with their credentials. [Storage migration](STORAGE.md#retired-features-schema-v44-m043_retire_removed_featuresdart) · [Monitor API](monitor-api.md)
- Adopted generated Gruvbox palettes and two Nerd Fonts. Trimmed unused dependencies, CI jobs and translations. [Architecture](ARCHITECTURE.md#theme)

## Measurements at the checkpoint

| Measure | Baseline `dfb7bed` | Refactor result |
| --- | ---: | ---: |
| Tracked files | 2,808 | 2,258 |
| Hand-written Dart lines in `lib/` | 191,350 | 175,795 |
| Rust lines excluding FRB output | 170,121 | 97,326 |
| Git submodules | 5 | 2 |
| `Cargo.lock` packages | 678 | 278 |
| `pubspec.lock` packages | 278 | 249 |
| English strings (baseline `fa01ec2`) | 2,034 | 1,836 |

The recorded diff covered 888 files with 5,471 additions and 157,643 deletions. The debug-key-signed arm64 release check produced a 41.0 MB APK with 13 AArch64 libraries. Uncompressed sizes were 14.3 MB for `libsbm_ffi.so`, 7.4 MB for `libfl_lib_ffi.so` and 36.6 MB for `libapp.so`.

## Verification at the checkpoint

| Check | Result |
| --- | --- |
| Flutter analysis for the app and fl_lib | Clean |
| Non-E2E Flutter suite | Initial run had 3,618 passes, 11 skips and 11 failures. Seven tests of removed platform behavior were removed or ported. Two existing failures were fixed. The remaining two involved local file permissions and PVE multipart uploads in the sandbox. |
| Root Rust suite | One virtualization probe failure inside Docker |
| fl_lib Rust tests, workspace Clippy and Kotlin unit tests | 120 Rust tests and 17 Kotlin tests passed. Clippy was clean. |
| Android build, `verify-apk.sh` and `aapt2 dump badging` | VersionCode 192503, application ID `tech.lolli.toolbox`, target/compile SDK 36, ARM64 ELF and 16 KiB ELF/ZIP alignment passed. |

The checkpoint left device and upgrade checks, real service integrations, the release-signing workflow and GitHub workflow execution pending. See the original report for the failure details and the dependencies retained at the time.
