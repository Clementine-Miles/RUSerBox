# RUSerBox engineering specification

This is the single authoritative specification. It is derived from V10.
`RUSerBox_V10.md` itself was never committed to this repository. The
specification is reconstructed from three sources:

- the V10 completion pass ([report at `10f29cb`](https://github.com/sketchain/RUSerBox/blob/10f29cb/docs/V10_COMPLETION_REPORT.md));
- the Stage I and Stage II requirements, which amend V10 and take precedence
  where they conflict;
- the implementation.

The topic documents hold the detail: [Building](BUILDING.md),
[Storage format](STORAGE.md), [Networking and trust](NETWORKING.md),
[Graphics](GRAPHICS.md), [Monitor protocol](monitor-api.md),
[Testing](TESTING.md) and [Security](../SECURITY.md).
[REPORT.md](REPORT.md) records evidence and measurements. The status column
below uses the verification levels defined there.

## 1. Principles

The project is Rust-native, native-first, Vulkan-first, remote-oriented,
local-first, a modular monolith, with explicit ownership, conscious of its
dependencies, and driven by evidence.

- **Language boundaries.** Java, JNI, GLSL and shell are limited to
  platform callbacks, shaders, interoperability and remote execution.
- **Libraries.** Mature cryptographic and low-level libraries are used, not
  rewritten.
- **Placeholders.** None count as delivery. Runtime behavior decides.

## 2. Frozen technology stack

| Subsystem | Required | Status |
| --- | --- | --- |
| Language / ABI / target | Rust; `arm64-v8a` only; `aarch64-linux-android`; API 33+ | packaged |
| Activity | NativeActivity + `android-activity`; minimal Java (IME `InputConnection`, SAF, Keystore, notifications, accessibility) | packaged |
| Build | `cargo-apk2`, `cargo-ndk`, NDK r28 Clang/LLD, SDK build-tools; `Cargo.lock` committed, `--locked` everywhere | packaged |
| Async | Tokio | host-tested |
| Graphics | Vulkan 1.3 via ash, `gpu-allocator`, Dynamic Rendering, legacy barriers / `vkQueueSubmit` / binary semaphores / fences (no Synchronization2), FIFO, 2 frames in flight | host-tested (lavapipe) |
| GUI | egui + egui-ash-renderer, sharing the one context and allocator | host-tested |
| Shaders | GLSL → `glslc` → `spirv-val`, at build time | packaged |
| Terminal | foot-derived Rust VT engine and cell grid; custom Vulkan renderer straight to the swapchain | host-tested |
| Fonts | NDK Font API discovery → HarfRust → skrifa/read-fonts → CPU outline prep and edge coloring → GPU compute MSDF → bounded paged atlas | host-tested (bundled faces); NDK path compiled only |
| SSH / SFTP / crypto | russh, russh-sftp, ring | host-tested (real sshd) |
| Multiplexer | remote Zellij only | host-tested (Zellij 0.46.1) |
| Client storage | redb native API (`=5.0.0`), rkyv + bytecheck (little-endian, aligned, 32-bit relative offsets), record AEAD (AES-256-GCM) + HKDF, Keystore-wrapped master key | host-tested |
| Backup | age passphrase envelope (scrypt, armored) around gzip, inside `crates/storage` | host-tested |
| Monitor | independent Linux service; own redb/rkyv database; existing HTTP/JSON/WebSocket contract | host-tested |
| Administration | systemd, OpenRC, Dinit, s6/s6-rc; libvirt only through `virsh` | host-tested (real Dinit, s6, s6-rc, OpenRC, libvirt test driver) |
| UI / theme | Conduit-inspired workspace; Gruvbox and Gruvbox Material only | compiled and packaged |

**Excluded and must not return:**
- Flutter, Dart and flutter_rust_bridge
- Kotlin business logic
- winit, GameActivity and wgpu
- OpenGL ES as a renderer or as a fallback
- SQLite and rusqlite
- any local Linux environment, local PTY or local terminal
- tmux
- Proxmox VE, Redfish/BMC and procd
- desktop clients and AI/MCP features
- RDP and VNC

## 3. Subsystem boundaries

| Subsystem | Location | Owns |
| --- | --- | --- |
| Android platform | `app/src/platform`, `android/java` | lifecycle, native window, input/IME, JNI, SAF, Keystore, system fonts |
| Runtime and services | `app/src/services` | tasks, cancellation, jobs; connection resolution, SSH/SFTP workflows, terminal tabs, Zellij, admin |
| UI | `app/src/ui` | egui layout; emits operations and presents state only |
| Graphics and glyph engine | `app/src/graphics` (`terminal/` = atlas, compute, renderer) | the one Vulkan context and allocator, surface, frames, synchronization, egui and terminal drawing |
| SSH | `crates/ssh` | transport, trust, authentication, channels, pool, SFTP |
| Terminal core | `crates/terminal` | VT parsing, grid, scrollback, reflow, selection, search, input encoding; no ash/egui/Android/redb/russh |
| Font CPU engine | `crates/fonts` | shaping, metrics, outlines, MSDF edge coloring; no Vulkan |
| Storage | `crates/storage` | redb transactions, rkyv archives, AEAD, migrations, backups |
| Administration | `crates/sbm_parser` | init detection and service management, libvirt, status programs and parsers |
| Protocol | `crates/protocol` | Monitor wire types, versions, capabilities |
| Monitor | `monitor`, `crates/sbm_native` | collection, API, authentication, history; links no Android/egui/Vulkan/font code |

## 4. Graphics requirements

1. **Shared context.** One instance, device, queue set and allocator are
   shared by egui, the terminal and the glyph compute.
2. **Adapter checks.** The loader version, device API, queue families,
   extensions, features, formats and present modes are checked before use.
3. **Unsupported devices.** These get a diagnostic naming their first missing
   requirement. There is no fallback API.
4. **Frame order.**
   1. Acquire (fenced).
   2. Upload.
   3. Run glyph compute outside rendering.
   4. Legacy barriers: transfer → shader read, compute → fragment, and
      previous-frame reads before a tile is overwritten.
   5. Begin Dynamic Rendering.
   6. Draw the terminal.
   7. Draw egui.
   8. End rendering.
   9. Transition to present.
   10. Submit and present.
5. **Present semaphores.** Each swapchain image has its own present-wait
   semaphore.
   - Presentation fences are used only when `swapchain_maintenance1` is
     offered.
   - Otherwise a semaphore is reused only after its image is reacquired, and
     swapchain retirement waits once for the present queue.
   - No per-frame device idle wait.
6. **Orientation.** `IDENTITY` pre-transform; the compositor rotates.
   SUBOPTIMAL caused only by the transform is accepted.
7. **Lifecycle.** Activity, surface, swapchain, device and SSH lifetimes are
   separate.
   - Surface loss or rotation never closes sessions.
   - Rendering pauses in the background and is event-driven.
   - Destruction is deferred behind fences.
8. **Validation.** Khronos validation with synchronization validation is
   required for host graphics tests. Findings are fixed, never suppressed.

## 5. Font, glyph and terminal requirements

1. **Pipeline.** Remote bytes → VT parser → cell grid → snapshot → HarfRust
   positions clusters inside their logical cell spans → Fontations contours →
   CPU edge coloring → `msdf.comp` → atlas tile → terminal quads in the
   swapchain pass.
2. **Atlas.**
   - Format and size: RGBA8 linear, 4 pages of 1,024², 1,024 tiles, at most
     12 new glyphs per submission.
   - Tile reuse: a tile is reused only after the frames that read it complete.
   - Cache key: glyph identity includes face, collection index, variation
     axes, glyph ID and the fixed unhinted generation scale.
   - Theme changes reuse tiles.
3. **Color glyphs.** They need a separate RGBA path. *Not implemented*;
   color glyphs render as monochrome fields.
4. **Terminal output.** Protocol bytes are ordered and backpressured; output
   is never dropped. Redraw notifications may coalesce.
5. **IME.** Composition stays local until commit.
6. **Advertising.** `TERM` and terminfo advertise no capability the engine
   lacks.
7. **Correctness oracle.** A rectangle with a reverse-wound hole and a
   zero-length edge goes through the production shader, and ten exact
   distances are read back from the atlas.

## 6. Storage and administration guarantees (Stage I, preserved)

1. **On-disk format.** The client database is schema `RUSerBox/client/1`
   with `RBXC` v1 record envelopes.
   - Records are AEAD-bound to table, row and key ID.
   - The on-disk format has been unchanged since the baseline.
   - The baseline fixtures must keep opening.
2. **Refused opens.** An open refused for a key, metadata or version reason
   leaves the file byte-identical. A redb panic during open is contained as
   `Damaged`.
3. **Commits.** Durable per-operation commits; a kill loses at most the
   transaction in flight. ENOSPC fails the commit and keeps committed data.
4. **Backups.**
   - They contain only portable records; host pins and Zellij sessions stay
     on the device.
   - A tampered or cancelled restore writes nothing.
   - Envelopes written by earlier releases must open; the age 0.11 fixture
     covers this.
5. **Administration.**
   - Manager detection is capability-based.
   - Actions run once with `sudo -n` and never prompt.
   - A command whose outcome is unknown is never repeated.
   - Every `virsh` section carries its exit status.
6. **Credential changes.** The connection pool is invalidated on host,
   credential and trust changes.

## 7. Build, packaging and identity

- **Identity.** Package `tech.lolli.toolbox`. `versionCode` increases with
  every distributed build (Stage I 193214, Stage II 193216). The signing
  lineage must be kept, and release keys come only from the environment.
- **APK checks.** Every APK is checked by `scripts/verify-native-apk.py`:
  - manifest, including the Vulkan 1.3 `uses-feature`;
  - DEX and JNI exports;
  - one arm64 library, stored and page-aligned;
  - 16 KiB ELF `LOAD` alignment;
  - signature.

## 8. Deviations and open items

- **V10 source.** `RUSerBox_V10.md` is unavailable; this file replaces it.
- **Removed by instruction.** Proxmox VE, Redfish, procd, Windows
  administration and the unused `sbm_parser` modules (Stage I); the unused
  WebDAV sync engine (Stage II).
  - `SystemType::Windows` stays as an inert stored value.
- **Not implemented.**
  - Monitor alerts.
  - Color-glyph rendering.
  - Remote and dynamic port forwards: stored but shown as unsupported.
  - Vulkan pre-rotation.
- **Duplicate font crates.** egui 0.36 (pinned by egui-ash-renderer 0.13)
  pulls HarfRust 0.12 and skrifa 0.44 beside the font engine's HarfRust 0.16
  and skrifa 0.50. Removing the duplicate needs an egui-ash-renderer release
  for a newer egui.
- **Device acceptance.** Not yet performed. See
  [TESTING.md](TESTING.md#device-acceptance-procedure).
