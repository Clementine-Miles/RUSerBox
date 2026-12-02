English | [简体中文](README_zh.md)

# RUSerBox

RUSerBox develops a Rust-native Android workspace for remote server administration and an independent Linux Monitor. It is based on ServerBox. [ServerBox](https://github.com/lollipopkit/flutter_server_box)

The Android development build uses NativeActivity, Vulkan 1.3 and ARM64 on API 33 or later. Its egui workspace opens verified password-authenticated SSH shells and remote Zellij sessions. The terminal draws its grid into the swapchain using GPU-generated distance fields. Android Keystore protects the client trust repository. [Architecture](docs/ARCHITECTURE.md) · [Build](docs/BUILDING.md)

Monitor serves authenticated live and historical metrics over the shared HTTP protocol and persists them in redb. It builds independently of the client. [Monitor API](docs/monitor-api.md) · [Deployment](docs/BUILDING.md#independent-linux-monitor)

The previous client is reproducible at commit `3b589fb31c52cbeb1bad4bdcea796e9976512785`. Use that checkout to reproduce legacy tests or export an encrypted migration snapshot. [Migration and rollback](docs/BUILDING.md#legacy-rollback-checkout) · [Releases](https://github.com/Clementine-Miles/RUSerBox/releases)

[Testing](docs/TESTING.md) · [Security](SECURITY.md) · [AGPL-3.0](LICENSE) · [Third-party licenses](THIRD_PARTY_NOTICES.md)
