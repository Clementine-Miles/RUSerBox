# Native client storage

`schema_metadata` contains a schema marker, a random 16-byte database ID, the
active key ID and the wrapped 32-byte master key. The repository provisions a
new database in a temporary directory on the same filesystem, reopens it and
publishes it using a no-replace hard link. Opening an existing database
propagates key-provider errors.

## Opening, failure and recovery

Versions: redb `=5.0.0` (file format v3), rkyv 0.8 with bytecheck, ring
AES-256-GCM/HKDF-SHA256. redb has been pinned at 5.0.0 since it was
introduced, so every client database ever written uses the same file format;
`test/fixtures/storage/client-v1.redb`, written by the Stage I baseline code,
is reopened by the tests.

- **Open never creates.** The app calls `ClientStore::create` only when the
  path does not exist; `ClientStore::open` on a missing path is an I/O error.
  An empty or damaged file is refused, never initialized.
- **Refusals leave the file untouched.** `open` reads `schema_metadata` and
  unwraps the master key through a read-only redb handle first. A missing,
  cancelled, invalidated or wrong key, a later schema (`RUSerBox/client/2…`
  is `Version`), a redb file that is not a client database (`Metadata`) or
  malformed metadata returns an error with the file byte-for-byte unchanged.
  Only then is the file opened for writing, and its metadata must equal what
  was verified.
- **Crash recovery is redb's.** A file not closed cleanly (the app was
  killed) cannot be read read-only; redb then rebuilds its allocator state on
  the read-write open, before the key is checked. Every committed
  transaction survives: a writer killed with SIGKILL loses at most the
  transaction in flight (`tests/recovery.rs`, three kill points).
- **Damage.** redb 5.0.0 can panic, rather than return an error, while
  repairing some damaged files (an `unwrap` in `TableTree::visit_all_pages`).
  `open` contains that panic and returns `Damaged`. A read on an already-open
  damaged file has not been seen to panic in the tests, but the storage worker
  also turns a panic into an error ("Client storage worker stopped") instead
  of crashing the app.
- **Write failures.** A failed commit (disk full, I/O error) returns an error
  and leaves the previous committed state; nothing is retried automatically.
  Tested with a real full tmpfs. A file the account can read but not write is
  refused on open (tested as an unprivileged account).
- **Interrupted provisioning.** A `create` killed before publishing leaves a
  `.ruserbox-create-*` directory; the next `create` removes ones older than
  15 minutes. They hold an unpublished database and the wrapped form of a key
  that was never used.
- **Backups.** The portable age backup (below) is the supported export and
  restore path; restoring needs no key from the source device. Copying a
  closed database file keeps it usable only with the same wrapping key.
  Legacy Hive/Drift imports were retired before Stage I and are not restored.

### What the encryption covers

Record envelopes give confidentiality and integrity of each record's contents
and bind each record to its table (purpose), its row identity and this
database. They do not hide table names, index keys (host IDs, private-key
name HMACs, pin endpoints), record sizes or activity, and they do not detect
deletion or rollback of whole records or of the whole file by someone with
filesystem access. The master key exists unwrapped only in process memory
(zeroized on drop); the Keystore key never leaves the Keystore. Storage errors
are fixed strings without record contents, and no secret-bearing type
(`Credential`, `PrivateKey`, `Setting`) implements `Debug`.

Not verified on a device: Keystore wrapping, user-authentication-bound keys
and invalidation behave as the Java provider is written to, but Stage I had no
Android device or emulator; the host tests use software providers.

## Record encryption

| Byte offsets | Contents |
| --- | --- |
| 0–3 | ASCII `RBXC` |
| 4, 5 | Envelope version 1, flags 0 |
| 6–7, 8–11 | Archive version (u16), key ID (u32) |
| 12–43 | Random 256-bit writer salt |
| 44–55 | AES-GCM nonce, four zero bytes followed by a u64 sequence |
| 56–59 | Ciphertext byte length (u32), bounded by the record type |
| 60 onward | Ciphertext followed by the 16-byte GCM tag |

Header integers are big-endian. HKDF-SHA256 extracts the master key with the
writer salt and expands a 32-byte AES-256-GCM key. Its info includes the record
purpose, database ID and key ID. The authenticated data includes the purpose,
database ID, record identity length and bytes, and the 60-byte header.

Each open obtains a fresh salt from the system random source. Concurrent
writes reserve independent counter values and refuse overflow. Reopening a
copied file uses a fresh salt. Readers check the envelope and authenticate the
ciphertext before decoding a 16-byte-aligned, bytechecked rkyv archive with
little-endian fields and 32-bit relative offsets.

Table names, index keys, envelope sizes and database activity remain visible.
An attacker with filesystem access can delete or roll back records. The
current schema has one active key.

## Android key wrapping

The native storage worker uses an Android Keystore AES-256-GCM key to wrap the
client master key. The wrapped envelope carries its format version and the
provider-generated IV. Authentication binds the envelope to its database ID
and key ID. Problems with missing, invalidated or unauthenticated keys surface
as storage errors. Android Auto Backup is disabled for this device-bound store.

## Android app lock

Settings stores the opt-in `app_lock` policy as encrypted TOML. Android
authenticates policy changes and access to a locked workspace with a strong
biometric or the device screen-lock credential. Leaving the foreground
relocks the workspace. Android's `FLAG_SECURE` protects window contents from
system screenshots and the Recents preview while the policy is enabled.

The workspace stays hidden while the client reads its policy or if that read
fails. An unavailable or cancelled authentication prompt leaves it locked.
The app lock gates application access independently of the Android Keystore
wrapping key and database encryption.

## Settings, hosts and credentials

`toml_settings` maps a UTF-8 setting name to the exact TOML document text and
a signed millisecond timestamp. The `RUSerBox/client/toml_settings/v1` purpose
separates these settings from other records. A missing table or entry is read
as an absent setting. The repository validates TOML syntax on writes and
after authenticating reads.

Settings saves display mode, palette family, Material contrast and accent in
the version 1 `appearance` document. Android reads it on the storage worker
when opening the repository. Saving commits the current selection explicitly
and refuses to overwrite an unreadable or unsupported document.

Host profiles, SSH private keys and transport passwords are encrypted with
separate record purposes. Records use stable IDs. Reusable credentials can be
referenced by multiple profiles. Host writes check credential kinds and key
references in the same transaction. The repository can create a host with
its new password atomically and list host profiles in pages of up to 32.
Port forwards and jump links check host references before committing.

Forgetting a saved SSH password checks the reviewed host revision, detaches
the password from that host and removes the credential when its last
reference is gone. These operations share one redb writer transaction.

Machines can be edited, tagged, searched and deleted. An edit names the
reviewed revision, stores the next revision and replaces the endpoint, user,
tags, jump route and credential choice together. A new password or key is
inserted in the same transaction, and a password or key that loses its last
reference is removed. Deleting a machine also removes its jump route, port
forwards, host-key pins and remembered Zellij sessions. The repository refuses
to delete a machine that another machine uses as a jump host. Search filters
by name, address, user and `tag:` terms while authenticating at most 4,096
rows per request.

`zellij_sessions` records the host ID, session name, optional creation
directory and timestamps under the `RUSerBox/client/zellij_sessions/v1`
purpose. Keys contain the u16 length-prefixed host ID followed by the session
name. Each machine keeps at most 64 associations.

The private-key name index uses HMAC-SHA256 with a database-specific HKDF key.
The repository checks the authenticated name on lookup and updates the index
and record in a single transaction.

## Portable encrypted backups

Settings exports and restores current native backups through Android's document
picker. An export captures one consistent repository snapshot of machine IDs,
reusable credentials, private keys, jump routes, forwarding rules and
appearance. Choose a strong backup passphrase and store the file securely.
Device wrapping keys and host-key pins stay on the source device. Confirm host
fingerprints when connecting from a restored device.

The age passphrase envelope wraps gzip-compressed newline-delimited JSON with
the `RUSerBox/portable-backup/1` header. Limits are 12 MiB encrypted, 8 MiB
decoded and 16,384 records. The client authenticates the archive before applying
it and validates references and the appearance schema. Restore adds missing
records, reuses identical rows and rolls back the transaction if a record
conflicts. Each restored record is encrypted using the destination database key.

## SSH host pins

`known_hosts` keys contain the profile ID and address, each prefixed with its
u16 byte length, followed by the u16 port and the SSH algorithm name. Integers
are big-endian. The `RUSerBox/client/known_hosts/v1` archive stores and
authenticates the full SSH wire public key.

The first approved key commits durably before authentication. Concurrent
confirmations serialize in the redb write transaction and compare the stored
wire key. A conflicting confirmation preserves the existing pin and fails
the connection. Algorithm listing informs the client proposals while key
verification authenticates the record. [SSH trust](NETWORKING.md#trust-and-authentication)
