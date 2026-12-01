# Contributing

Keep Android framework callbacks in `android/java/`. The Android application
services, independently testable cores and Linux Monitor communicate through
their Rust interfaces and the shared wire protocol. [Architecture](docs/ARCHITECTURE.md)

Run locked host tests and Clippy. For Android integration changes,
run `scripts/build-native-apk.sh check` and `scripts/build-native-apk.sh debug`.
Report package and runtime observations separately. [Testing](docs/TESTING.md)

Keep genuine historical fixtures byte-identical. Use the legacy checkout
to reproduce historical behavior and the isolated checker for encrypted
v44 snapshots. [Migration](tools/migration/README.md)
