# Building

## Toolchain (verified)

| Tool | Version |
| --- | --- |
| Flutter / Dart | 3.50.0 / 3.14.0 (`.github/actions/setup-flutter`) |
| JDK running Gradle | Temurin 27 (JDK 25 LTS also works); Java/Kotlin bytecode target 17 |
| Gradle / AGP / Kotlin | 9.8.0 / 9.4.1 / 2.3.21 |
| Android SDK | compile 36, build-tools 36.1.0, minSdk 24 (Flutter default) |
| NDK | 28.2.13676358 (`android/ndk-version.txt`) |
| Rust | 1.98.1 (`crates/sbm_ffi/rust-toolchain.toml`), targets `aarch64-linux-android`, `x86_64-unknown-linux-gnu` (tests) |
| Host tools | GNU awk (proot's build), Python 3 (palette generator) |

Point Flutter at the JDK with `flutter config --jdk-dir <jdk>` and check with
`flutter doctor -v`; Flutter does not necessarily use `JAVA_HOME`.

## Build

```sh
git submodule update --init          # packages/dartssh2, packages/xterm
flutter pub get
make build-android                   # scripts/release/build-android.sh
```

`build-android.sh` builds the arm64-v8a release APK
(`build/app/outputs/flutter-apk/<name>_v1.0.<build>_arm64.apk` and `.sha256`)
and runs `scripts/release/verify-apk.sh`. It signs with the release key from
1Password; for a local check set `ORG_GRADLE_PROJECT_allowDebugReleaseSigning=true`
(debug key) or `ORG_GRADLE_PROJECT_allowUnsignedRelease=true`. The build number
is `BuildData.build` (`lib/data/res/build_data.dart`), bumped with
`pubspec.yaml`'s version for a release; the version code is `build * 100 + 3`.

Any Android ABI other than arm64-v8a is refused (`hook/build.dart`), so an
x86_64 emulator cannot be targeted; use an arm64 device or emulator image.

Reproducible/F-Droid build: `scripts/release/prepare-fdroid.sh` then
`FDROID_OFFLINE=true scripts/release/build-fdroid.sh` (unsigned, offline);
`.github/workflows/android-reproducible.yml` builds twice from different paths
and compares.

## Test

```sh
flutter analyze lib test
flutter test --timeout 60s
cargo test --workspace
(cd android && ./gradlew :app:testDebugUnitTest -x :app:compileFlutterBuildDebug)
```

`flutter test` builds the Rust and C libraries for the Linux host into
`build/native_assets/linux/`. Opt-in end-to-end tests (real SSH hosts,
libvirt, PVE, WebDAV) are skipped unless their environment variables are set;
see the headers of `test/e2e/*` and `crates/*/tests/*_e2e.rs`.

## Code generation

```sh
flutter_rust_bridge_codegen generate   # after changing crates/sbm_ffi/src/api
dart run build_runner build            # freezed / json / riverpod / drift
flutter gen-l10n                       # after editing lib/l10n/*.arb
python3 tools/gen_gruvbox.py <ServerBox_Gruvbox_Theme checkout at the pinned revision>
```

## Native Android development target

The native development target opens a NativeActivity, selects a Vulkan 1.3 device and draws a full-surface background using dynamic rendering. It submits on redraw, resize and resume. The `RUSerBox` logcat tag reports the first presentation and initialization failures. The development rendering path requires presentation fences for teardown. See [GRAPHICS.md](GRAPHICS.md) for the capability check. Host tests exercise the native SSH service. The Android screen currently has no connection controls.

Use Rust 1.98.1, the arm64 Rust target, JDK 25, NDK 28.2.13676358 and Android build-tools 36.1.0. Install Android SDK platforms 35 and 36. cargo-apk2 probes installed platforms in the NDK-supported range (through 35), then uses platform 36 for the app manifest and Java compilation. Point `JAVA_HOME`, `ANDROID_HOME` and `ANDROID_NDK_HOME` at those installations, with the JDK and Cargo executables on PATH.

```sh
rustup target add --toolchain 1.98.1 aarch64-linux-android
cargo install --locked --version '=1.5.0' cargo-apk2
cargo install --locked --version '=4.1.2' cargo-ndk
cargo ndk -t arm64-v8a --platform 33 build --locked --manifest-path app/Cargo.toml
(cd app && cargo apk2 build --lib)
python3 scripts/verify-native-apk.py target/debug/apk/ruserbox.apk
```

The debug APK uses the local Android debug key. Its manifest specifies the existing application ID and versionCode 193103, above the agent-authentication build (193003) and shipping Flutter client (192503). It declares Android's Internet permission for the SSH service. Release upgrade testing requires the existing release signing lineage and a recoverable copy of the old data. A device with an unrelated signing identity needs the export/import path before switching installations.

On a dedicated compatible test device, install the debug APK with `adb -s SERIAL install -r target/debug/apk/ruserbox.apk` and launch with `adb -s SERIAL shell am start -n tech.lolli.toolbox/.NativeClientActivity`. Check `adb -s SERIAL logcat -s RUSerBox` through rotation, background and resume. See [the migration gates](TESTING.md) for the scope of these checks.
