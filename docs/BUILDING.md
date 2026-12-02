# Building

## Native Android development target

Use the pinned Rust toolchain, the Android SDK command-line tools and Python
3.11 or newer. The Android toolchain TOML pins the JDK, SDK platforms, build
tools, NDK and Cargo extensions. Set `JAVA_HOME` to the pinned JDK and
`ANDROID_HOME` to the SDK. Set `ANDROID_NDK_HOME` if the pinned NDK lives outside
the SDK. You can override the NDK shader tool paths with `RUSERBOX_GLSLC` and
`RUSERBOX_SPIRV_VAL`. [Rust pins](../rust-toolchain.toml) · [Android pins](../android/toolchain.toml)

```bash
pins="$(python3 scripts/native_toolchain.py compile_sdk ndk_compat_sdk build_tools ndk cargo_apk2 cargo_ndk)"
read -r compile_sdk ndk_compat_sdk build_tools ndk cargo_apk2 cargo_ndk <<< "$pins"
"$ANDROID_HOME/cmdline-tools/latest/bin/sdkmanager" \
  "platforms;android-$compile_sdk" "platforms;android-$ndk_compat_sdk" \
  "build-tools;$build_tools" "ndk;$ndk"
rustup target add aarch64-linux-android
cargo install --locked --version "=$cargo_apk2" cargo-apk2
cargo install --locked --version "=$cargo_ndk" cargo-ndk
cargo fetch --locked --target host-tuple --target aarch64-linux-android
scripts/build-native-apk.sh check
scripts/build-native-apk.sh debug
```

The offline build needs both ARM64 dependencies and the dependencies for build
scripts and procedural macros that run on the host. The script uses cargo-ndk
to check API 33 and cargo-apk2 to package ARM64. Both use the configured NDK,
and packaging sees only the pinned SDK build-tools version even when the SDK
contains newer versions.
The verifier checks application ID `tech.lolli.toolbox`, runtime ABI, native
symbols, signature and 16 KiB alignment.

`scripts/build-native-apk.sh release` requires
`CARGO_APK_RELEASE_KEYSTORE` and `CARGO_APK_RELEASE_KEYSTORE_PASSWORD` in the
environment. Use the same signing lineage to update native installations.
[Verification](TESTING.md)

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

For deployment, both `password` and `serve` accept `--config /path/to/monitor.toml`.
The file can provide the data directory, listener and metrics retention.

```toml
data_dir = "/var/lib/ruserbox-monitor"
listen = "127.0.0.1:9527"
metrics_days = 30
```

Relative file paths in the TOML resolve from its directory. Explicit CLI
flags override file values. Supply the setup password through the environment
variable named by `--password-env`.

The default address is `127.0.0.1:9527`. A non-loopback listener requires PEM
files. Set `certificate` and `private_key` under `[tls]` in the TOML, or pass
both `--tls-cert` and `--tls-key`.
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
independent of the authentication transactions. The owner WebSocket endpoint
opens a remote Linux PTY. [Monitor API](monitor-api.md)
