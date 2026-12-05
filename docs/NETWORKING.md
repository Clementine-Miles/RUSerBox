# Native SSH connections

The native client opens verified SSH channels through an application service. Machines resolves saved logins and Workspace owns terminal tabs. [Architecture](ARCHITECTURE.md) · [Monitor API](monitor-api.md)

## Attempts and channel ownership

`ruserbox-ssh` runs on the caller's Tokio runtime. Each workspace session owns a `SessionSlot`. Opening a connection allocates an attempt ID, cancels the previous attempt in that slot, and progresses through TCP, host verification, authentication and channel open. Slot state and the current ID change under one short mutex. A late callback can only update the attempt that installed it.

russh spawns its network driver before returning its handle. The attempt retains a duplicate descriptor for the same socket. Cancellation shuts down that socket, wakes outstanding reads and rejects pending prompts. Dropping a connecting future also releases the transport. Once the server confirms the channel, the application service receives its ordered messages. `disconnect` waits for the driver to finish. The connection deadline includes name resolution, user interaction and channel confirmation. Keepalive is separately configurable.

## Remote applications

`Workspace` starts independent terminal tabs on the application Tokio runtime. A tab owns its SSH attempt, terminal and final screen. Only the focused tab is exposed through the focused-terminal accessor. Inactive tabs continue reading their SSH streams. The current budget is eight tabs, including opening tasks and connections still retiring. Disconnect keeps the tab and its last screen. Closing removes it and detaches the channel. Ending a Zellij session is a separate, explicit remote operation.

The same connection factory starts a remote shell, PTY command, short exec or SFTP subsystem. PTY allocation and program startup must be acknowledged within the connection deadline. The terminal task owns the channel and grid, keeps ordered input and replies in a bounded queue, and exposes an on-demand viewport snapshot and coalesced status updates. The caller chooses the terminal type. The OpenSSH fixtures use `vt100` for their tested exchanges.

Short exec uses a fresh verified connection, separate stdout and stderr, a shared 256 KiB output limit and a confirmed exit status. The connection deadline covers command execution. Losing the connection or cancelling after submission can leave the outcome unknown. The factory never repeats a command.

## Connection reuse

`ConnectionFactory::connect` returns an authenticated `Connection` that carries up to eight independent channels. Each command opens its own channel, so finishing or failing one command does not close another. The application's `ConnectionPool` keeps up to four such connections, keyed by `RouteIdentity`: every hop's stable profile ID, canonical endpoint and user, plus the SOCKS5 endpoint and username. Credentials are not part of the key, and a cached connection never serves another account or route. Connections close after five idle minutes, when the pool is cleared, or when their transport ends.

Remote operations on a saved machine, such as Zellij discovery, listing and termination, use the pool. The deadline covers connecting and execution. If a reused transport ended before the command's channel opened, the command was never sent, and the pool runs it once on a fresh connection. A transport lost after submission returns an unconfirmed outcome that is never repeated. Terminals, file transfers and port forwards keep dedicated connections with their own lifetimes.

## Android background operations

Use **Keep this SSH connection in background** for a connected tab, or **Continue transfer in background** while moving data through a granted Android document descriptor. Android notification permission and the Background remote operations channel must be enabled. After accepting the notification permission dialog, choose the operation again.

The app permits one background operation at a time. Android 14 and later use the `specialUse` foreground service type for the selected SSH tab. Android 13 uses its untyped service contract. Document transfers use `dataSync`. The notification's **Stop** action disconnects that tab or cancels that transfer. The SSH tab remains available with its last screen, and an attached Zellij session remains on the remote server. The notification ends when the operation finishes. Android can also stop the operation when its service limit is reached, the app task is removed or the process ends.

A download selects its Android destination when staging finishes. The background transfer option is available after the destination descriptor has been granted, or after an upload source descriptor has been granted.

## Remote Zellij

The Zellij service reuses the existing CLI command generators for discovery, listing, named creation and termination. A saved machine's **Remote Zellij** section finds the executable through the remote login PATH, lists live sessions, fills in an attach request and ends a session after explicit confirmation. An attach-only request checks the exact live name in its remote launcher before handing off to the CLI. A concurrent remote session change can still race the CLI's own name lookup. The Android connection form selects named attachment or creation and can set the remote working directory for creation. Dropping the terminal control closes the attachment. Explicit termination uses a separate verified command.

When a saved machine's Zellij program starts, the client remembers the session name and creation directory for that machine in the encrypted repository. Machines lists remembered sessions; **Use** fills in an attach-only request, which always opens a new verified SSH connection. Failed or cancelled attempts are not remembered, and no command is replayed. Forgetting an association or deleting the machine leaves the remote session running.

## Remote files

Open **Files** from a selected saved machine, or from a terminal tab backed by a saved machine with an available credential. File operations use the same saved login, jump route and host trust as a terminal connection, with a dedicated SSH connection. Use Machines to supply a new password or key passphrase.

SFTP v3 runs on its own verified connection. The raw `russh-sftp` API bounds incoming packets, reads one directory page at a time and streams data in 32 KiB requests. `raw-string` preserves filenames and handles byte for byte. The caller supplies the byte limit and the staging sink for downloads.

Uploads use an exclusive sibling file with mode 0600. Create-only publication requires `hardlink@openssh.com`, and confirmed replacement requires `posix-rename@openssh.com`. When the server supports `fsync@openssh.com`, the client requests it before closing the file. Plain replacement publishes the staged inode and its mode. Editor replacement (`ReplaceUnchanged`) first gives the staged file the original's permission bits, owner and group with SETSTAT and confirms them with LSTAT. If the server refuses or changes any of them, the staging file is removed, the original stays untouched and the editor suggests saving as a new file. It never falls back to different ownership. Symlinks, directories and other non-regular files are refused. Other hard links, ACLs and extended attributes are not carried over; SFTP v3 cannot report them.

The Android file workspace lists directories, creates empty files and directories, downloads regular files, and deletes individual files or empty directories with confirmation. It keeps up to 2,048 entries within a 512 KiB directory-name budget and limits transfers to 1 GiB. Uploads stream from a user-selected SAF descriptor. Downloads stage in private storage before Android opens a destination. A provider write failure can leave a partial destination.

The caller cancels an upload through its transfer token and awaits the outcome so the verified connection can close and remove staging. Lost connections can leave a reported staging path or an uncertain publish result. Reconcile the remote file before retrying. The editor reads UTF-8 text up to 4,096 UTF-16 units with `read_stamped`: the file is described before and after the read, and the stamp records size, mtime, mode, owner, group and the SHA-256 of the content read. A writer during the read makes the editor ask to open the file again. **Save as new file** publishes through create-only publication and keeps the source. **Replace original…** requires a separate confirmation. Before the rename, the client compares the original's attributes and re-reads its content against the stamp. Any difference, including a same-size rewrite within one second, which SFTP v3 attributes cannot show, refuses the replacement with nothing published. The check and the rename are separate requests, so a writer between them is not detected. One stamp authorizes one replacement; open the file again to replace it again. Privileged operations and SCP remain outside the Android workspace’s operation set.

## Server administration

The **Server** section of a saved machine runs the shared `sbm_parser` generators over the connection pool and shows what their parsers return. Nothing is installed on the server.

- **Read status** runs `sbm_parser::script::status_program` through `sh -c`: the built-in fast probes behind the usual header, without the user's custom commands. The page shows host, OS, uptime, CPU, memory, filesystems and addresses. CPU use is the change between two readings, or the average since boot for the first reading.
- **List services** detects the service managers with `service::DETECT_SCRIPT`, then runs one manager's listing commands on the same connection (`ConnectionPool::execute_batch`). Detection is by capability, not by PID 1 or a command on `PATH` alone: systemd needs `/run/systemd/system`, OpenRC its runtime directory, Dinit a control socket, s6 a scan directory with `.s6-svscan`, s6-rc a live directory. Every usable manager is reported; the default follows PID 1, then the order systemd, Dinit, s6-rc, OpenRC, s6. When several coexist (a Dinit user instance beside systemd, s6-rc over its s6 tree) the page offers the others and lists the one chosen. Unsupported managers (runit, launchd) are reported by name.
  - systemd: system and user units; enable/disable through unit files.
  - OpenRC: services and runlevel registration (`rc-update`).
  - Dinit: the system daemon (`dinitctl -s`) and this account's user daemon (`dinitctl -u`). Services that are described but not loaded are listed as stopped. Enable/disable is offered only where the `boot` service declares `waits-for.d`.
  - s6: the services of a scan directory (`s6-svstat -o`, `s6-svc -u|-d|-r`). A service that wants up but keeps exiting is failed. "Normally up/down" is shown; enable/disable is not offered, because a `down` file in a scan directory rebuilt at boot does not persist.
  - s6-rc: atomic services of the live database (`s6-rc -u|-d change`); restart for longruns only (`s6-svc -r`), since `-d change` would also stop dependents. Persistent activation belongs to the compiled source database and is not offered.
- **List guests** runs `libvirt::overview_script` against `qemu:///system` as the login account, over the existing SSH connection: one round trip with five `virsh` calls, each ending in its exit status so a failed call is not read as an empty list. Guests are identified by UUID; states come from `domstats --raw` integers. libvirt is the only virtualization backend.

Service and guest actions are limited to what the shared rules (`service_actions`, `power_plan`) offer for the unit's or guest's current state, and each needs a confirmation dialog. Root service actions run directly as root or through `sudo -n`. A server that asks for a password refuses, and the app tells the person to use a terminal. An action whose outcome is unknown is reported as such and never repeated. A crashed guest's start runs `destroy` and then `start` on one connection, and stops at the first failing step. After an action, list again to see the new state.

Proxmox VE, Redfish/BMC, Windows administration and procd were removed in Stage I.

## Trust and authentication

The Machines page saves SSH endpoints under random stable IDs. A saved machine
can use an entered password, an explicitly stored password or an imported
OpenSSH private key with a per-connection passphrase. Each saved machine has its own pin scope.
Quick connect uses an endpoint-scoped namespace. The storage worker checks
the saved identity and connection policy before loading a credential.
Use **Forget password** on a saved machine to return it to per-connection
password entry. [Credential retention](STORAGE.md#settings-hosts-and-credentials)

First-use prompts identify the profile, endpoint, port, SSH algorithm and SHA256 fingerprint. Authentication follows explicit confirmation and a durable pin. Reconnects prefer pinned algorithms. A mismatch, store error or disposed prompt ends the attempt. [Stored pins](STORAGE.md#ssh-host-pins)

A mismatch never replaces a pin automatically. **Review pinned host keys** on a saved machine lists each stored algorithm and fingerprint. **Forget pinned keys** removes exactly the reviewed pins in one transaction and refuses if a pin changed after the review. The next connection then shows the presented key for the normal first-use confirmation. Changing a machine's address or port forgets the pins of its previous endpoint.

Host CA rules support comma-separated patterns, `*`, `?`, negation and bracketed non-default ports. For an endpoint covered by a rule the client requires a host certificate and checks the signer, signature, validity interval, type, critical options and host principal. An empty principal list matches any host within the configured authority's scope, following the shipping client's behavior.

russh 0.65.4 is locked with its `ring` and `rsa` features. The client keeps russh's required RustCrypto algorithms. The native default excludes RSA/SHA-1 signatures. Password authentication, encrypted private-key decoding and keyboard-interactive challenges use the same trust path. Private-key decoding and synchronous pin transactions run on blocking workers. Every keyboard-interactive response belongs to a single attempt.

The Unix agent credential takes an explicit absolute socket path that the application can access. After host verification, the default binding policy sends the server's session proof to the agent before asking for identities. If the agent refuses the proof, the attempt ends. Profiles for older agents can explicitly select unbound authentication. An optional SHA256 fingerprint restricts the offered identity. Agent forwarding is disabled. Access to an Android agent socket still requires a device test.

## Routes

The local-forward service owns one verified route, one loopback listener and up to eight channels to the explicitly configured destination. The caller supplies a bind address and capacity. Closing the service cancels active relays and releases the listening socket. A channel-open deadline closes the underlying route so a late server acceptance cannot leave an orphaned channel. Processes with access to the loopback port can use the listener.

A saved machine's **Port forwarding** section stores local rules and starts or stops their listeners on `127.0.0.1`. A rule's local port is 1024–65535 or automatic. Up to four listeners run at once across machines, and each has its own verified connection. A listener whose transport ends is reported and removed. Stored remote and dynamic rules are preserved but do not run on Android. An OpenSSH `ProxyCommand` profile is not dialed: the client never runs a local shell command, and such machines report that they need a different connection policy.

`ConnectionFactory::open_route` accepts an ordered list of jump logins and an optional upstream SOCKS5 proxy. The factory rejects a repeated stable profile ID or canonical address/port before dialing. Each hop completes host verification and authentication before it opens a `direct-tcpip` channel to the next configured endpoint. The final host also goes through the full trust path. Closing the owning session shuts the physical socket and waits for the authenticated drivers.

SOCKS5 supports IPv4, IPv6 and proxy-resolved hostnames. A username/password configuration offers only that method. The client reads exactly the bind-address reply and leaves the SSH identification bytes in the stream. RFC 1929 transmits the proxy password on the connection to the proxy. Link-local IPv6 scope identifiers have no representation in a SOCKS5 IP address.

The factory can also open an explicitly addressed `direct-tcpip` channel on a new verified route. The owner relays a caller-provided stream with bounded buffers and independent half-closes. Cancellation ends the SSH attempt. After both EOFs, the relay waits for the peer's channel close within the connection policy deadline so that queued data can drain.

Multiple authentication methods per login, remote and dynamic forwarding, keeping listeners alive in the Android background service, and Monitor fallback remain open.
