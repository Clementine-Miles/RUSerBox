[English](README.md) | 简体中文

# RUSerBox

RUSerBox 基于 ServerBox，开发 Rust 原生 Android 远程服务器管理工作区和可独立部署的 Linux Monitor。[ServerBox](https://github.com/lollipopkit/flutter_server_box)

Android 开发版本面向 ARM64 和 API 33 以上设备，使用 NativeActivity 和 Vulkan 1.3。egui 工作区提供经主机密钥验证的 SSH 密码登录、远程 Shell 和 Zellij 会话。GPU 生成字形距离场，终端网格直接绘制到交换链。客户端信任库由 Android Keystore 保护。[架构](docs/ARCHITECTURE.md) · [构建](docs/BUILDING.md)

Monitor 可独立构建，通过现有 HTTP 协议提供需验证身份的实时指标和历史查询，并使用 redb 持久化。[Monitor API](docs/monitor-api.md) · [部署](docs/BUILDING.md#independent-linux-monitor)

历史客户端可从 `3b589fb31c52cbeb1bad4bdcea796e9976512785` 复现，用于运行旧版回归或生成加密迁移快照。[迁移与回退](docs/BUILDING.md#legacy-rollback-checkout) · [历史版本](https://github.com/Clementine-Miles/RUSerBox/releases)

[测试](docs/TESTING.md) · [安全](SECURITY.md) · [AGPL-3.0](LICENSE) · [第三方许可](THIRD_PARTY_NOTICES.md)
