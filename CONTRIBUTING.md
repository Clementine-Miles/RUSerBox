# Contributing

Keep Android framework callbacks in `android/java/`. The Android application
services, independently testable cores and Linux Monitor communicate through
their Rust interfaces and the shared wire protocol. [Architecture](docs/ARCHITECTURE.md)

Run locked host tests and Clippy. For Android integration changes,
run `scripts/build-native-apk.sh check` and `scripts/build-native-apk.sh debug`.
Report package and runtime observations separately. [Testing](docs/TESTING.md)

Use TOML for project-owned configuration. GitHub Actions and Dependabot use
GitHub's YAML format. Keep recorded service responses in their wire format so
the parser tests exercise the data emitted by real servers.
