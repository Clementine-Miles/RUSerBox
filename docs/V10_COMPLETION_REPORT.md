# V10 completion report

Engineering report for the V10 completion pass. Base: `c017279`. Head: the commit that adds this file.
The V10 specification file (`RUSerBox_V10.md`) is not in the repository. The requirements in the task
prompt served as the specification.

**No Android device or emulator validation was performed.** Everything below was verified on Linux:
host unit and integration tests, live OpenSSH servers, and `cargo ndk` clippy for `arm64-v8a`. None of
it ran on a device.

## Compliance matrix

| Requirement | Status | Where | Verification |
|---|---|---|---|
| SSH connection reuse | Done | `crates/ssh/src/connection.rs`, `app/src/services/connections.rs` | `openssh_pool_reuses_…` (reuse, concurrency, clear, loss, no repeat) |
| Port-forwarding controls | Done (local forwards) | `app/src/services/forwards.rs`, `client/forwarding.rs`, `ui/workspace/forwarding.rs` | `forwards::tests`, storage tests. Remote/dynamic rules kept, shown as unsupported |
| Host edit / delete / search / tags | Done | `crates/storage/src/profiles/edit.rs`, `app/src/services/hosts/edit.rs`, `ui/workspace/machine_edit.rs` | `edit::tests` (storage + app) |
| Host-key trust replacement | Done | `known_hosts::forget_host_keys`, `hosts::edit::{trust_review, replace_trust}` | reviewed-pin mismatch refusal tests |
| Credentials (keep / prompt / store / import key on edit) | Done | `hosts::edit::AuthChange`, `update_host_profile` (reclaims unreferenced credentials) | `edit::tests` |
| Remote Zellij: discovery, list, attach, create, terminate | Done | `services/zellij.rs`, `services/remote.rs`, `ui/workspace/remote_zellij.rs` | zellij unit tests. Live Zellij test **not run** (see blockers) |
| Persistent Zellij associations | Done | `crates/storage/src/profiles/sessions.rs` | `sessions` tests |
| SFTP safe in-place editing with metadata preservation | Done | `crates/ssh/src/sftp/upload.rs` (`ReplaceUnchanged`, `read_stamped`), `services/files.rs`, `ui/files/editor.rs` | `openssh_sftp_replace_unchanged_…` |
| Server admin via `sbm_parser` | Done: status, services, service actions | `app/src/services/admin.rs`, `ui/workspace/server_admin.rs`, `sbm_parser::script::status_program` | `admin::tests`, `status_program`, `openssh_server_admin_…` |
| Server admin via `sbm_virt` | Partial: libvirt guest list and power actions | same as above | `openssh_server_admin_…` (fake `virsh`) |
| Server admin via `sbm_redfish` | **Not done** | none | none |
| Monitor alerts / events | **Not done** | none | none |
| WebDAV sync wiring | **Not done** (`crates/sync` exists, app does not use it) | none | none |
| Graphics / terminal items | No change in this pass | none | existing suites pass |
| Frozen architecture, no Flutter/Dart/FRB/Kotlin logic/SQLite/local PTY/PRoot/tmux/AI-MCP/RDP/VNC | Kept | the workflow's source-boundary step checks this | no new dependency of those kinds; `sbm_virt` added to the app (pure scripts and parsers) |
| No automatic repeat of commands with unknown outcome | Kept | `ConnectionPool::execute` retries only an unsent command on a reused connection; `execute_batch` never retries | pool test asserts `Unconfirmed` is not repeated; admin test asserts exactly-once actions |
| No legacy data migration | Kept (per instruction) | new tables are created fresh | none |
| AGPL | Unchanged: all new code is in AGPL-3.0-only crates | none | none |

## Changes by stage

1. `9a1820b`: edit, search and delete saved machines; review host-key replacement; remember Zellij sessions.
   22 files, +2278/−44.
   - Storage: `HostEdit` with revision checks, cascading `delete_host_profile` that refuses jump-target
     hosts, paged search, tags, the `zellij_sessions` table and reviewed pin removal.
2. `69ea4a8`: shared authenticated `Connection` (8 channels) and `ConnectionPool` keyed by `RouteIdentity`
   (4 identities, 300 s idle); remote Zellij over the pool; saved local-forward rules with loopback
   listeners (4 at once). 26 files, +1568/−53.
3. `7ae7e6c`: `RemoteStamp` (size, mtime, mode, uid, gid, content SHA-256), `read_stamped` and
   `UploadMode::ReplaceUnchanged`. 8 files, +581/−36.
   - The staged file gets the original's mode, owner and group via SETSTAT, checked by LSTAT. A refusal
     discards staging with the original untouched.
   - Attributes and content are re-checked before `posix-rename`.
   - The editor gets "Replace original…" behind a confirmation.
4. `163d76b`: one-shot status program; service manager detection and listing on one connection
   (`execute_batch`); confirmed service actions with `sudo -n`; libvirt guest list and power plans.
   16 files, +1166/−38.

Total since `c017279`: 49 files, +5544/−122, before this report.

### Removed or consolidated code

- `services/zellij.rs`: inline command building and output handling were factored into `FIND_COMMAND`,
  `list_command`, `kill_command`, `found`, `sessions` and `terminated`, shared by the terminal launcher and
  the pool path.
- `ConnectionPool::execute`: connection acquisition and release were factored into `acquire` and
  `release_if_closed`, which the new batch path shares.
- `Browser::send_new` in `services/files.rs` was folded into a generic `send` that both create-only and
  replace uploads use.
- Dead code found by clippy during Stage 1 (an unused tag lookup, an unused `TrustReplaced` payload) was
  removed.
- No modules were deleted. The 2,811-hunk global `cargo fmt` drift was left alone; only new or touched
  files were formatted.

## Test commands and results (final head)

```sh
tini -s -- cargo test --locked --workspace --no-fail-fast
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo ndk -t arm64-v8a --platform 33 clippy --locked --manifest-path app/Cargo.toml -- -D warnings
cargo test --locked -p ruserbox openssh -- --ignored --skip zellij_keeps_live_pane
```

| Check | Result |
|---|---|
| Workspace tests | 1,514 passed, 1 failed (environment-specific, below), 36 ignored by default |
| Workspace clippy, `-D warnings` | clean |
| Android `arm64-v8a` clippy, `-D warnings` | clean |
| OpenSSH live suite | 18 passed, including new pool, SFTP replace and server-admin tests |
| New tests repeated for flakiness | pool test 6 runs, replace test 5 runs: all passed |

The one failure is `sbm_virt --test libvirt probe_finds_pve_and_containers`. The test stubs `openrc --sys`,
but the probe reads the real `/run/systemd/container` first, and in this build container that file says
`docker`. A machine without that file, such as a GitHub-hosted runner VM, is not affected. The failure is
present at the base commit and was left as is.

## Blockers and limits

- **No device validation.** No Android device or emulator was available. UI flows were type-checked and
  linted for Android, never run.
- **CI never ran.** The repository's "Native verification" workflow is active, yet GitHub shows no runs for
  any commit, these pushes included. The Actions permission endpoint is not reachable from this
  environment (HTTP 403 from the proxy), so the cause could not be confirmed. Actions may be disabled for
  the repository. All results above are local.
- **Live Zellij test not run.** Downloading a Zellij binary was refused in this environment, so
  `zellij_keeps_live_pane` was skipped. Zellij command generation and parsing are unit-tested.
- **Not implemented:**
  - Redfish administration: needs its own HTTPS trust and credential UI.
  - Proxmox VE: an HTTP API client exists in `sbm_virt::pve` but is not wired.
  - Monitor alerts and events.
  - WebDAV sync.
- **SFTP limits.** SFTP v3 cannot show other hard links, ACLs or extended attributes, so a replacement
  does not preserve them; the confirmation dialog says so. The final check and the rename are separate
  requests, so a writer between them is not detected.
- **Service actions** never prompt for a sudo password: `sudo -n` refuses, and the app says to use a
  terminal.
