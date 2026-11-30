# Native SSH connections

The Flutter client implements the shipping connection and Monitor contracts described in [ARCHITECTURE.md](ARCHITECTURE.md) and [monitor-api.md](monitor-api.md). The native development client now has an application service for opening a verified SSH session channel. The Android screen still displays the Vulkan surface. It has no host editor or terminal input path yet.

## Attempts and channel ownership

`ruserbox-ssh` runs on the caller's Tokio runtime. Each workspace session owns a `SessionSlot`. Opening a connection allocates an attempt ID, cancels the previous attempt in that slot, and progresses through TCP, host verification, authentication and channel open. Slot state and the current ID change under one short mutex. A late callback can only update the attempt that installed it.

russh spawns its network driver before returning its handle. The attempt retains a duplicate descriptor for the same socket. Cancellation shuts down that socket, wakes outstanding reads and rejects pending prompts. Dropping a connecting future also releases the transport. Once the server confirms the channel, the application service receives its ordered messages. `disconnect` waits for the driver to finish. The connection deadline includes name resolution, user interaction and channel confirmation. Keepalive is separately configurable.

## Trust and authentication

The application injects an opened, unlocked client store. On first use, the prompt contains the profile ID, endpoint, port, key algorithm and OpenSSH SHA256 fingerprint. The connection stores the full SSH wire key after explicit confirmation. A concurrent confirmation may accept an identical key. A conflicting key, a pin storage error or a disposed prompt prevents authentication. Reconnecting prefers algorithms already pinned for that endpoint. A mismatch fails the attempt and preserves the existing pin.

A v44 profile may have an imported SHA256 fingerprint without an endpoint-bound wire key. A matching fingerprint marks the prompt as an imported match and requires confirmation of the current endpoint. A different fingerprint fails before authentication. Unusable historical pins require trust review. The source encodings and concurrent-write behavior are documented in [STORAGE.md](STORAGE.md).

Host CA rules support comma-separated patterns, `*`, `?`, negation and bracketed non-default ports. For an endpoint covered by a rule the client requires a host certificate and checks the signer, signature, validity interval, type, critical options and host principal. An empty principal list matches any host within the configured authority's scope, following the shipping client's behavior.

russh 0.65.4 is locked with its `ring` and `rsa` features. The client keeps russh's required RustCrypto algorithms. The native default excludes RSA/SHA-1 signatures. Password authentication, encrypted private-key decoding and keyboard-interactive challenges use the same trust path. Private-key decoding and synchronous pin transactions run on blocking workers. Every keyboard-interactive response belongs to a single attempt.

The Unix agent credential takes an explicit absolute socket path that the application can access. After host verification, the default binding policy sends the server's session proof to the agent before asking for identities. If the agent refuses the proof, the attempt ends. Profiles for older agents can explicitly select unbound authentication. An optional SHA256 fingerprint restricts the offered identity. Agent forwarding is disabled. Access to an Android agent socket still requires a device test.

## Routes

`ConnectionFactory::open_route` accepts an ordered list of jump logins and an optional upstream SOCKS5 proxy. The factory rejects a repeated stable profile ID or canonical address/port before dialing. Each hop completes host verification and authentication before it opens a `direct-tcpip` channel to the next configured endpoint. The final host also goes through the full trust path. Closing the owning session shuts the physical socket and waits for the authenticated drivers.

SOCKS5 supports IPv4, IPv6 and proxy-resolved hostnames. A username/password configuration offers only that method. The client reads exactly the bind-address reply and leaves the SSH identification bytes in the stream. RFC 1929 transmits the proxy password on the connection to the proxy. Link-local IPv6 scope identifiers have no representation in a SOCKS5 IP address.

Connection reuse, multiple authentication methods per login, opt-in agent forwarding, local and remote forwarding listeners, SFTP/SAF, trust replacement UI and Monitor fallback have separate gates. The native route accepts an explicit chain. Importing the old client's alternative jump candidates and local-process ProxyCommand profiles still needs a migration path.
