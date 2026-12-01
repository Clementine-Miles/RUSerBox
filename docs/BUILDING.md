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

## Flutter release build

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

For an unsigned, offline F-Droid build, run `scripts/release/prepare-fdroid.sh`
then `FDROID_OFFLINE=true scripts/release/build-fdroid.sh`. The reproducibility
workflow compares APKs built from different paths. [Workflow](../.github/workflows/android-reproducible.yml)

## Flutter and host tests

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

## Independent Linux Monitor

Build the Linux binary with the pinned workspace dependencies.

```sh
cargo build --locked --release --manifest-path monitor/Cargo.toml
read -rsp 'Monitor password: ' RUSERBOX_MONITOR_PASSWORD
export RUSERBOX_MONITOR_PASSWORD
target/release/server_box_monitor password --data-dir ./monitor-data --password-env RUSERBOX_MONITOR_PASSWORD
unset RUSERBOX_MONITOR_PASSWORD
target/release/server_box_monitor serve --data-dir ./monitor-data
```

The default address is `127.0.0.1:9527`. To listen on a non-loopback address,
set `--listen` and pass both `--tls-cert` and `--tls-key` with PEM files.
Run the service as a dedicated unprivileged Linux user. The data directory
is private. Preserve `control.redb` and `credentials.key` together in a
protected backup. The server refuses to open an existing database if the key
is missing or fails authentication. Stop the server before an offline
password reset. The service creates a separate `metrics.redb` for history.
Use `--metrics-days DAYS` to set a retention period from 1 to 90 days.
The default is 30 days. Keep a stopped copy of `metrics.redb` when
backing up history.

The live service uses the single-account protocol. Passwords are verified
with ring PBKDF2-SHA256. The control archive is authenticated with
AES-256-GCM using a fresh HKDF derivation salt per write. Account, watch
and device credentials are persisted as SHA256 digests. Changing the password
invalidates them in one durable transaction. The metrics repository is
independent of the authentication transactions. Historical SQLite import,
WebSocket and host-management routes remain pending. [Monitor API](monitor-api.md)

## Native Android development target

The ARM64 development target uses NativeActivity, API 33+ and Vulkan 1.3.
It renders the system theme background and a GPU-generated title. Host tests
exercise the native SSH service. [Graphics](GRAPHICS.md) · [Networking](NETWORKING.md)

Use Rust 1.98.1, JDK 25, NDK 28.2.13676358 and build-tools 36.1.0. Install SDK
platforms 35 and 36. cargo-apk2 probes 35 for NDK compatibility and uses 36
for the manifest and Java compilation. Set `JAVA_HOME`, `ANDROID_HOME` and
`ANDROID_NDK_HOME`, and put the JDK and Cargo executables on PATH.

```sh
rustup target add --toolchain 1.98.1 aarch64-linux-android
cargo install --locked --version '=1.5.0' cargo-apk2
cargo install --locked --version '=4.1.2' cargo-ndk
cargo fetch --locked
export RUSERBOX_GLSLC="$ANDROID_NDK_HOME/shader-tools/linux-x86_64/glslc"
export RUSERBOX_SPIRV_VAL="$ANDROID_NDK_HOME/shader-tools/linux-x86_64/spirv-val"
cargo ndk -t arm64-v8a --platform 33 build --locked --manifest-path app/Cargo.toml
(cd app && CARGO_NET_OFFLINE=true cargo apk2 build --lib)
git diff --exit-code -- Cargo.lock
python3 scripts/verify-native-apk.py target/debug/apk/ruserbox.apk
```

The build uses the local debug key and the existing application ID
`tech.lolli.toolbox`. The bundled title font's notice is packaged under
`assets/notices/`. An in-place release upgrade requires the original signing
lineage and a recoverable encrypted export. Migrating between signing
identities requires export and import.

On a dedicated compatible device, run `adb -s SERIAL install -r target/debug/apk/ruserbox.apk`
and `adb -s SERIAL shell am start -n tech.lolli.toolbox/.NativeClientActivity`.
Check `adb -s SERIAL logcat -s RUSerBox` during rotation, background and resume.
[Acceptance gates](TESTING.md#remaining-device-checks)
