English | [简体中文](README_zh.md)

# RUSerBox

RUSerBox develops a Rust-native Android workspace for remote server administration and an independent Linux Monitor. It is based on ServerBox. [ServerBox](https://github.com/lollipopkit/flutter_server_box)

The Android development build uses NativeActivity, Vulkan 1.3 and ARM64 on API 33 or later. Save SSH machines or use Quick connect to open a verified SSH shell or remote Zellij session. The terminal draws its grid into the swapchain using GPU-generated distance fields. Android Keystore protects the client repository, including saved machines, opted-in credentials and host keys. [Architecture](docs/ARCHITECTURE.md) · [Build](docs/BUILDING.md)

Monitor serves authenticated live and historical metrics over the shared HTTP protocol and persists them in redb. Open **Monitor** in the Android app and enter the HTTPS endpoint and an owner password or read-only watch token. The app validates the certificate against trusted roots and can additionally require a SHA-256 leaf certificate pin. The Linux service builds independently. [Monitor API](docs/monitor-api.md) · [Deployment](docs/BUILDING.md#independent-linux-monitor)

[Releases](https://github.com/Clementine-Miles/RUSerBox/releases) · [Specification](docs/SPECIFICATION.md) · [Report](docs/REPORT.md) · [Testing](docs/TESTING.md) · [Security](SECURITY.md) · [AGPL-3.0](LICENSE) · [Third-party licenses](THIRD_PARTY_NOTICES.md)
