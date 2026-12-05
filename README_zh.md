[English](README.md) | 简体中文

# RUSerBox

RUSerBox 基于 ServerBox，开发 Rust 原生 Android 远程服务器管理工作区和可独立部署的 Linux Monitor。[ServerBox](https://github.com/lollipopkit/flutter_server_box)

Android 开发版本面向 ARM64 和 API 33 及以上设备，使用 NativeActivity 和 Vulkan 1.3。从已保存的机器或快速连接进入经主机密钥验证的 SSH Shell 和远程 Zellij 会话。GPU 生成字形距离场，终端网格直接绘制到交换链。Android Keystore 保护客户端仓库中的主机信息、经用户选择保存的密码和 SSH 信任记录。[架构](docs/ARCHITECTURE.md) · [构建](docs/BUILDING.md)

Monitor 可独立构建，通过现有 HTTP 协议提供需验证身份的实时指标和历史查询，并使用 redb 持久化。[Monitor API](docs/monitor-api.md) · [部署](docs/BUILDING.md#independent-linux-monitor)

[历史版本](https://github.com/Clementine-Miles/RUSerBox/releases) · [规范](docs/SPECIFICATION.md) · [报告](docs/REPORT.md) · [测试](docs/TESTING.md) · [安全](SECURITY.md) · [AGPL-3.0](LICENSE) · [第三方许可](THIRD_PARTY_NOTICES.md)
