English | [简体中文](README_zh.md)

# RUSerBox

RUSerBox is an Android server administration app forked from ServerBox. The released client uses Flutter, Rust and Kotlin. [ServerBox](https://github.com/lollipopkit/flutter_server_box)

## Install

Download an arm64 APK for Android 7.0 (API 24) or later. An in-place update requires the same signing lineage and application ID (`tech.lolli.toolbox`). [Releases](https://github.com/Clementine-Miles/RUSerBox/releases)

## Features

- **Connections** — SSH with jump hosts, `ProxyCommand`, host verification, Ed25519/ECDSA/RSA and encrypted keys, SSH Agent and agent forwarding. An independently deployed Monitor agent can provide HTTP/WebSocket access and transport fallback. [Monitor API](docs/monitor-api.md)
- **Monitoring** — Live and historical CPU, memory, swap, disk, I/O, network, sensors, GPUs, battery and S.M.A.R.T. for Linux (glibc, musl/BusyBox, with or without systemd) and BSD hosts.
- **Remote work** — Zellij attach and reconnect, split-pane terminal with virtual keys and hardware shortcuts, SFTP/SCP browser and editor. Docker/Podman, processes, systemd, users, firewall, storage, shares, cron, port forwarding, snippets, Wake-on-LAN, Redfish, libvirt and Proxmox VE text consoles, YABS and iperf.
- **On-device tools** — Local shell and PRoot with verified aarch64 rootfs downloads.
- **Appearance** — Classic Gruvbox Medium and Gruvbox Material Hard/Medium/Soft, green or blue accents, light/dark/system modes, and Hack or JetBrainsMono Nerd Font. Works offline.
- **Data** — Encrypted SQLite3MultipleCiphers database, biometric lock, age backups and WebDAV sync.

## Documentation

- Flutter release and native development builds. [Building](docs/BUILDING.md)
- Shipping client and Android integration. [Architecture](docs/ARCHITECTURE.md) · [Android](docs/ANDROID.md)
- Database, migration, backup and sync. [Storage](docs/STORAGE.md)
- Native Rust development and acceptance status. [Testing](docs/TESTING.md)
- Vulnerability reporting. [Security](SECURITY.md)

## Credits

Built on ServerBox by lollipopkit and contributors, dartssh2 and xterm.dart. The palettes come from the pinned theme generator. [dartssh2](https://github.com/TerminalStudio/dartssh2) · [xterm.dart](https://github.com/TerminalStudio/xterm.dart) · [Gruvbox](https://github.com/morhetz/gruvbox) · [Gruvbox Material](https://github.com/sainnhe/gruvbox-material) · [ServerBox_Gruvbox_Theme](https://github.com/Clementine-Miles/ServerBox_Gruvbox_Theme)

## License

AGPL v3, lollipopkit and contributors. [LICENSE](LICENSE) · [THIRD_PARTY_NOTICES](THIRD_PARTY_NOTICES.md) · [Font notices](assets/fonts/README.md)
