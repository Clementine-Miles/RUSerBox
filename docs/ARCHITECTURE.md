# Implementation map

The primary workspace builds the ARM64 Android development app, portable cores
and independent Linux Monitor. [Building](BUILDING.md) · [Current evidence](TESTING.md)

| Source | Responsibility |
| --- | --- |
| `app/src/platform` and `android/java` | NativeActivity lifecycle, JNI, system fonts, Keystore and SAF |
| `app/src/graphics` | Shared Vulkan context, swapchain, synchronization, GPU SDF and egui composition |
| `app/src/ui` | egui application layout, machine form and list, appearance controls and touch handling |
| `app/src/services` | Saved machine connection resolution, verified SSH operations, SFTP, bounded terminal tabs and Zellij |
| `crates/terminal` | Deterministic parser, grid, scrollback, selection, input encoding and replies |
| `crates/fonts` | HarfRust and Fontations shaping and outlines, including MSDF edge coloring |
| `crates/ssh` | Transport, host trust, authentication and channels |
| `crates/storage` | Client redb transactions, versioned rkyv archives and record AEAD |
| `crates/sync` | Hybrid-clock merge rules, encrypted segments and passphrase-protected backup envelopes |
| `assets/locales` | TOML translation source catalogs |
| `crates/protocol` | Monitor wire types, capability responses and version negotiation |
| `crates/sbm_parser` | Remote command generators and parsers: status, service managers (systemd, OpenRC, Dinit, s6, s6-rc), libvirt through `virsh` |
| `crates/sbm_native` and `monitor` | Linux collection, authentication, metrics retention and HTTP service |

Application services mediate SSH bytes and the terminal core. Graphics receives
snapshots and owns the allocations and synchronization for rendering. Storage
receives a key provider instead of owning the Android platform. Monitor has
separate Linux collection and storage lifecycles. [Networking](NETWORKING.md) · [Graphics](GRAPHICS.md) · [Storage](STORAGE.md) · [Monitor](monitor-api.md)

Android touch exploration can focus and activate native navigation controls.
The Rust layout publishes only explicitly marked controls with fixed labels
to an Activity-scoped `AccessibilityNodeProvider`. Activation returns to the
egui event loop and is validated against the current screen generation.
Editable fields, remote text and terminal output remain outside this tree.
