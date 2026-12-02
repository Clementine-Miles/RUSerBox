# Building

## Native Android development target

Use Rust 1.98.1, JDK 25, NDK 28.2.13676358, SDK 35/36 and build-tools 36.1.0.
Set `JAVA_HOME`, `ANDROID_HOME` and `ANDROID_NDK_HOME`. NDK shader tools provide
`glslc` and `spirv-val`. You can override their paths with `RUSERBOX_GLSLC`
and `RUSERBOX_SPIRV_VAL`.

```sh
rustup target add aarch64-linux-android
cargo install --locked --version '=1.5.0' cargo-apk2
cargo install --locked --version '=4.1.2' cargo-ndk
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
environment. Use the same signing lineage for installed upgrades and keep a
recoverable encrypted export. [Verification](TESTING.md)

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

## Legacy rollback checkout

The last source tree containing the previous Android client is
`3b589fb31c52cbeb1bad4bdcea796e9976512785`. Keep a separate checkout for
historical Gradle/Flutter builds, genuine fixture tests and encrypted
exports.

```sh
git worktree add --detach ../ruserbox-legacy 3b589fb31c52cbeb1bad4bdcea796e9976512785
git -C ../ruserbox-legacy submodule update --init
```

The historical build instructions apply to that checkout. A Git checkout
can recover source. For user data, use a detached encrypted export and a
staged migration. [Legacy build instructions](https://github.com/Clementine-Miles/RUSerBox/blob/3b589fb31c52cbeb1bad4bdcea796e9976512785/docs/BUILDING.md) · [Checker](../tools/migration/README.md)
