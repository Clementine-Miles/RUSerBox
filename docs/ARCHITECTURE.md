# Implementation map

The primary workspace builds the ARM64 Android development app, portable cores
and independent Linux Monitor. The encrypted v44 checker is an isolated Cargo
workspace. [Building](BUILDING.md) · [Current evidence](TESTING.md)

| Source | Responsibility |
| --- | --- |
| `app/src/platform` and `android/java` | NativeActivity lifecycle, JNI, system fonts, Keystore and SAF |
| `app/src/graphics` | Shared Vulkan context, swapchain, synchronization, GPU SDF and egui composition |
| `app/src/ui` | egui application layout, appearance controls and touch handling |
| `app/src/services` | Verified SSH operations, SFTP, bounded terminal tab ownership, terminal snapshots and Zellij |
| `crates/terminal` | Deterministic parser, grid, scrollback, selection, input encoding and replies |
| `crates/fonts` | HarfRust and Fontations shaping and outlines, including MSDF edge coloring |
| `crates/ssh` | Transport, host trust, authentication and channels |
| `crates/storage` | Client redb transactions, versioned rkyv archives and record AEAD |
| `crates/sync` and `crates/sync_engine` | Hybrid-clock merge rules, encrypted segments and compatible backup envelopes |
| `crates/sbm_parser`, `crates/sbm_redfish`, `crates/sbm_virt` | Shared remote command generators, protocol, parser and API clients |
| `crates/sbm_native` and `monitor` | Linux collection, authentication, metrics retention and HTTP service |

Application services mediate SSH bytes and the terminal core. Graphics receives
snapshots and owns the allocations and synchronization for rendering. Storage
receives a key provider instead of owning the Android platform. Monitor has
separate Linux collection and storage lifecycles. [Networking](NETWORKING.md) · [Graphics](GRAPHICS.md) · [Storage](STORAGE.md) · [Monitor](monitor-api.md)

The Flutter runtime and its FFI adapters are available in the legacy
checkout for reproducing migration and release behavior. [Legacy checkout](BUILDING.md#legacy-rollback-checkout)
