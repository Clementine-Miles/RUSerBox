# Architecture

The released Android client uses Flutter for UI, Rust for server commands
and native work, and Kotlin for Android integration.

## Layers

| Layer | Where | Owns |
| --- | --- | --- |
| Rust | `crates/sbm_parser` | every server command, script and output parser (pure, no I/O; raw counters, rates stay with the caller); process kill, users, firewall, storage, cron, shares, Zellij, benchmarks |
| | `crates/sbm_virt` | the virtualization model: libvirt commands and the Proxmox VE API client (sessions, TOTP, tickets, certificate pinning, text consoles) |
| | `crates/sbm_redfish` | the BMC (Redfish) client; also decides PVE certificate pins |
| | `crates/sbm_ffi` | flutter_rust_bridge bindings (`src/api/*`), SSH record-layer and signature crypto (`docs/notes/ssh-crypto.md`) |
| | `packages/fl_lib/rust` | encrypted sync engine, LK Cloud client (disabled at build: `Lkc.enabled = false`), age encryption |
| Dart | `lib/` | UI, navigation, Riverpod state, stores (`lib/data/store`), transports (dartssh2, Monitor HTTP), terminal (xterm) |
| | `packages/fl_lib` | shared widgets, sheets, storage base (`SqliteStore`), sync engine host |
| | `packages/fl_tty` | the shell on this device: PTY (`src/flutter_pty.c`), PRoot, rootfs manifest and installer |
| Kotlin | `android/app/src/main/kotlin` | foreground service and session notification, transfer notification, quick-settings tile, launcher shortcuts, incoming shares/drops, Linux DocumentsProvider, keyboard shortcut list, per-app language |

Server commands, parsers and HTTP APIs such as PVE belong in Rust. Keep
`ScriptConstants.version` in sync with the `v<N>` in `ScriptConstants.scriptFile`.
Use the same flutter_rust_bridge version in Dart, Rust and codegen. Regenerate
bindings under `lib/src/rust` using the existing integration. [Code generation](BUILDING.md#code-generation)

## Connections

A server is reached over SSH, an independently deployed Monitor agent (HTTP,
`docs/monitor-api.md`), both, or is this device (`Spi.local`).

- `ServerNotifier.ensureExec()` is the one place a command reaches a server,
  falling back to the other transport. `ensureShellClient()` is SSH-only.
- `ServerTcpDialer` is the one place a TCP connection from the server's side
  is made (SSH direct-tcpip, the agent's `/stream/ws`, or local).
- Ask `ServerCapabilities`, never the transport.
- SSH: direct, jump hosts or `ProxyCommand`; host keys are always verified.
- A Windows host (detected by `ver`) is shown as unsupported and never sent a
  script or status command.

## Theme

`lib/data/res/gruvbox.dart` is the only palette: two families, eight variants
(classic Gruvbox Medium; Gruvbox Material Hard/Medium/Soft; each Green or Blue)
from the generated table `gruvbox_palettes.g.dart`. `ColorScheme`
(`app_theme.dart`), chart and status colours (`chart_palette.dart`) and the
terminal ANSI table (`terminal.dart`) all derive from it.

## UI rules

- **Pages**: in `lib/`, a page is `AppRoute.go`, `AppPageRoute` or `AppPage`
  (fl_lib), never a bare `MaterialPageRoute`/`MaterialPage`, so Android's
  predictive back pops only the page on screen. A pushed page keeps a way back
  at every width, decided by `ModalRoute.canPopOf`, never by the width
  (`test/widget/pushed_page_way_back_test.dart`).
- **Tabs**: a narrow tab bar is a `SwitcherBar`; a tab's single column is the
  subject and the list moves behind a bar button. `AppTab` is stored by name.
- **Dialog rules — no dialogs**: a question is a bottom sheet
  (`context.showSheet`, `showInputSheet`, `showPickSheet`, …). Close a sheet
  with `context.popSheet()` or a returning `Btn.ok`/`Btnx.cancelOk`, never
  `context.pop()`. No sheet stands over a sheet: what is raised from one is
  its next page (`SheetStack`). `showResizableSheet(standalone: true)` is the
  one way to a second sheet, argued in a comment.
- No interface copy that narrates the interface.
- GetIt for stores and services; split UI into build/actions/utils with
  `extension on`.

## Storage

The released client uses a single encrypted SQLite3MultipleCiphers file, Drift
DDL, synchronous SQL, stable IDs, named enums and age-encrypted backups.
[Storage and migrations](STORAGE.md)

## Rust migration status

| Area | Flutter release | V9 development |
| --- | --- | --- |
| SSH and SFTP | dartssh2 with native record and signature crypto | russh with host trust, jump routes, SOCKS5 and agent authentication. SFTP and remaining compatibility gates are open. [Networking](NETWORKING.md) |
| Terminal | xterm.dart | A foot-derived Rust core and GPU glyph pipeline are planned. [Graphics](GRAPHICS.md) |
| Local shell and PTY | C and PRoot in `fl_tty` | Retire after migration acceptance. Preserve remote PTY and SAF. |
| Monitor | HTTP/WebSocket via dio | The planned client port will reuse `sbm_parser::protocol` and preserve the wire contract. Independent server work has a separate scope. [Monitor API](monitor-api.md) |
| Storage | SQLite3MultipleCiphers with Hive import | redb settings and host trust, plus an isolated v44 checker. Full import and Android Keystore remain open. [Storage](STORAGE.md) |

[Native acceptance and regression inventory](TESTING.md)
