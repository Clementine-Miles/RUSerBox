# Storage

The v44 layout and sync rules below describe the historical migration input.
Use the original adapters in the [legacy checkout](BUILDING.md#legacy-rollback-checkout).


One encrypted SQLite file, not Hive. `KvStore` in fl_lib is `sealed`, so a new key-value backend goes there as another `part of 'iface.dart'`, not in this repo.

- **Two shapes, and which a store uses is a decision.** `setting` and `history` are rows in the shared `kv(store, key, value, updated_at)` table with JSON values — unrelated preferences with nothing queried by field, where adding one stays a one-line change. Everything with relations owns a table: `server`, `private_key`, `snippet`, `port_forward`, `conn_stat` and their children. The synced kv stores are listed in `SyncedStores.byName`. Saved sudo passwords, key passphrases and the WebDAV the backup syncs to (`SyncRemotes`) are kv stores too (`secret.dart`); which remote syncs stays a device-local pref. **What syncs is grouped by `SyncCategory`** (`lib/core/sync/category.dart`), one switch per kind on each device; a record of a kind turned off is kept as it came (`sync_passed`) and carried on in this device's snapshots. Finished benchmarks are records of their own (`BenchmarkStore.c`), stamped by what changed (`SyncRecorder.stampChanged`), and go through the log syncs only.
- **Drift owns the DDL and only the DDL** (`lib/data/store/db.dart`). Queries are hand-written and synchronous because the UI reads a store while building, and converting ~100 call sites to Drift's async API would be the change rather than the schema. `SqliteDb` opens the connection, applies the cipher and the per-connection `foreign_keys` pragma, then `createTables` takes the live handle.
  - `AppDb.schemaVersion` is 1 and stays there. Versioning is `SchemaVersion`, because the steps that matter read Hive boxes and remap ids — outside what a Drift migration can express.
- **A primary key is an id, never something the user typed.** A private key keyed by its name detached every server pointing at it on rename; a snippet was keyed by its name too. Both have generated ids and a `UNIQUE` name column now, so a rename is an `UPDATE` and a collision surfaces as `DuplicateNameException` from `EntityStore.put` rather than in whichever dialog remembered to check.
- **A list or map field is a child table**, not a JSON array: `server_tag`, `server_env`, `server_jump`, `snippet_tag`, `container_host`. A child carries no sync columns and moves with its parent, so editing one stamps the parent (`ContainerStore` writes through `Stores.server.synced.stamp`). Children come back ordered by primary key, so insertion order is not preserved.
- `Tables.syncRoots` is what sync moves as a unit. Each root has `updated_at` and `rev` — two edits in one millisecond are indistinguishable by the clock — and a delete writes a `tombstone` row, without which a peer reads the absence as an addition and restores the record. `conn_stat` is deliberately not a root: connecting is not an edit.
- **Enums are stored by name, never by index** — an index silently changes meaning when a case is inserted, and these values outlive the build that wrote them. A migration reading an older record translates explicitly: `ConnectionStat`'s `@JsonValue`s are snake_case while the column holds the enum's `name`, and three of five differ.
- A write that should not count as a user edit (migration flag, restore, device-local bookkeeping) passes `updateLastUpdateTsOnSet: false` for a kv store, or an explicit `at:` to `SyncedTable.stamp`. `Stores.lastModTime` reads those timestamps and decides which side of a sync wins.
- **A value passed to `SqliteStore.set` needs a `toJson`.** `set` encodes with `(value as dynamic).toJson()` and answers `false` instead of throwing, so a model without one is dropped silently on every write. Freezed generates it only with a `.g.dart`; `PortForwardConfig` has a hand-written `fromJson` and no `.g.dart`, so its `toJson` is hand-written and must be kept in step. Entity stores write columns directly and do not go through `set`, but still need `toJson`/`fromJson` for backup, which `EntityStore` declares.
- **`INSERT OR REPLACE` is wrong on a row with sync columns or children.** It deletes and reinserts, so every unnamed column returns to its default (`rev` to 0, defeating the point) and every `ON DELETE CASCADE` fires. Use `EntityStore.upsert`, which is `ON CONFLICT DO UPDATE` naming only the data columns.
- **A model that `lib/hive/` still has an adapter for gets a frozen type, never a regenerated one.** No Hive box ever carried a field added after the last Hive release, so an adapter that knows about one describes a shape no box is in — and when the field is non-nullable the generator emits `fields[n] as String`, the box fails to *open*, and its whole store is silently left behind. `Snippet`, `PrivateKeyInfo` and `SshCredential` are out of `@GenerateAdapters` and frozen in `lib/hive/legacy_adapters.dart`, each carrying the fields at the indexes its release wrote. A generated adapter that still compiles is not reassurance: `SshCredential.fileTransport` has a default, so the generator emitted a null check and the import kept working. `test/migration/hive_release_migration_test.dart` catches the fatal version.

## Migrations

- **A storage migration keeps a permanent regression test, fed by bytes the release being migrated *from* actually wrote.** A migration gets one pass over a user's records and is not repeatable, so a bug there is silence rather than a crash; seeding through today's adapters only proves the code agrees with itself.
  - `test/fixtures/hive_v{1466,1480,1491}/` hold boxes generated by those releases' own adapters (recipe in the shared README). `test/migration/hive_release_migration_test.dart` runs **both** steps against each — `HiveImport` then `KvToTablesMigration` — because the shape between them is one no build ships. `test/migration/hive_import_test.dart` covers import mechanics only (retry, idempotency, per-box progress), asserted against `kv`.
  - Their first run found `PortForwardConfig` lost during import (no `.g.dart`, so no generated `toJson`, which `SqliteStore.set` reports by returning `false`), then four field-name mismatches against m004 that each silently dropped a whole store.
  - Never regenerate a fixture to make a failing test pass.
- **A schema step is three edits**: the class, `SchemaVersion.current` (`lib/data/store/schema.dart`), and `kSchemaMigrations` (`lib/data/store/migrations/all.dart`). Missing the second leaves every install on the old version with a green suite; missing the third throws `Missing schema migration from vN` at launch on a user's device. Neither is visible in the step's own test, which calls `apply()` directly.
- **A step says whether the build before it still reads its result** (`SchemaMigration.olderBuildsRead`): true only for a column added nullable or with a default. The build that migrates records the oldest such reader (`schemaMinReader`); a build from `minReader` up to `current` opens storage a newer one wrote instead of refusing it, migrates nothing and syncs nothing (`SchemaVersion.readsAhead`): a sync op is a whole record, so one sent without the newer fields would clear them on every peer.
- **Changing a table *constraint* is a create-copy-drop-rename, not an `ALTER`** — see `m017_both_transports.dart`. `server` is the parent of six `ON DELETE CASCADE` tables, so `foreign_keys` must be off across the drop (or it takes every tag, jump, env and identity file with it) and on again after (or every cascade is disarmed for the connection's life). `PRAGMA foreign_keys` is a no-op inside a transaction, so set it outside one. `legacy_alter_table` is the other half: without it the rename rewrites children's foreign keys to point at a table about to not exist.

## Retired features (schema v44, `m043_retire_removed_features.dart`)

Features removed from this fork leave stored data that older releases wrote.
The policy: **active data is deleted locally, history is not rewritten, and
nothing is propagated or reactivated.**

- **AI / Agent / MCP**: the kv stores `chats`, `llm`, `tool`, `memory`,
  `llmCredential` (provider keys) and `mcpSecret` (MCP headers), the legacy
  `pi_chunks` table, and their `sync_record` / `sync_passed` stamps (and the
  skills collection's) are deleted by the v44 step. The setting keys
  (`agentLocalExec`, `agentRedact*`, `agentShell`, `askAi`) are dropped by
  `SettingStore.removeRetiredKeys`, which also runs after a restore.
- **Remote desktop (RDP/VNC)**: the `remote_desktop_profile` table (saved
  desktop passwords), its index, tombstones and stamps are dropped by the same
  step; its setting keys are retired. Drift no longer declares the table, so a
  fresh database never has it; m024 still creates it on the upgrade path so
  that later released steps run unchanged.
- **Home-screen widgets**: `autoUpdateHomeWidget` is retired; the Android
  side deletes the widget's shared preferences and Keystore key on launch
  (`RetiredWidgetData`), and the app revokes the `widget:<id>` Monitor tokens
  once, best effort (`RetiredWidgetTokens`).
- **Windows servers**: kept. `SystemType.windows` stays a valid stored
  value; such a server is shown as unsupported and is never sent a command.
  Its credentials and keys are untouched.
- **Themes and fonts**: `appThemePreset` keeps `original`/`material`; any
  other value (a store theme id, AMOLED) reads as Gruvbox Material. A stored
  retired terminal font reads as Hack.
- **Enum positions**: home tabs and the server function row resolve legacy
  integers through frozen tables (`AppTab._legacyIndexNames`,
  `ServerFuncBtn.currentLayoutIndexNames`, the Hive frozen adapters), so a
  removed entry resolves to nothing rather than re-pointing its neighbours.

Sync and backup: no tombstone is written for retired data and no op is sent,
so peers still on an older build keep their own copies and are not told to
delete anything. An op for a retired collection arriving from such a peer is
not kept by this build (`SyncRecords.keeps`), and a backup's AI stores,
`remoteDesktopProfiles` and retired settings are ignored on restore (or
dropped again by `removeRetiredKeys`).

The step is irreversible and `olderBuildsRead` is false: a build older than
v44 refuses the migrated database instead of reading it half-way. The
supported upgrade path is every released ServerBox Android build, including
Hive-era installs (`HiveImport`, kept).

## Encrypted migration snapshot from the Flutter client

In Backup, open Manual and choose **Export encrypted database for migration**. Enter an export password, then choose an Android share destination that saves the file. Preserve the password separately. The versioned filename identifies the source storage schema. This path copies the complete SQLite database, including device-local SQL rows and sync metadata. The existing age backups and WebDAV exchanges retain their own formats.

The exporter attaches a fresh SQLite3MultipleCiphers database with the ChaCha20 cipher and copies schema objects, rows and SQLite header version fields in one transaction. A separate connection holds a consistent source snapshot, including committed WAL pages. It stages beside the destination and renames only after the copy closes. It rejects the live file, journal paths and an empty encryption password. Platform Keystore entries, SharedPreferences and files outside SQLite have separate migration requirements. The encrypted SQLite file currently serves as migration input. Native redb restore and an accepted cross-signature upgrade remain pending.

## Native client settings format, version 1

`schema_metadata` holds the schema marker, a random 16-byte database ID, the active key ID and a wrapped 32-byte master key. `settings` maps the original UTF-8 setting name to an authenticated record. The archive contains the exact v44 JSON string and the signed 64-bit modification timestamp in milliseconds. The JSON is validated without reserializing it. This preserves the distinction between a missing row, JSON null and an empty list.

| Byte offsets | Contents |
| --- | --- |
| 0–3 | ASCII `RBXC` |
| 4, 5 | Envelope version 1, flags 0 |
| 6–7, 8–11 | Archive version 1 (u16), key ID (u32) |
| 12–43 | Random 256-bit writer salt |
| 44–55 | AES-GCM nonce, four zero bytes followed by a u64 sequence |
| 56–59 | Ciphertext byte length (u32), at most 16 MiB |
| 60 onward | Ciphertext followed by the 16-byte GCM tag |

Header integers are big-endian. HKDF-SHA256 extracts the master key with the writer salt and expands a 32-byte AES-256-GCM key. The expansion info concatenates the ASCII purpose `RUSerBox/client/settings/v1`, database ID and big-endian key ID. AAD concatenates that purpose, the database ID, the big-endian u32 byte length of the setting name, its UTF-8 bytes, and the entire 60-byte header. Changing the record name invalidates authentication.

Each writable open generates a fresh salt from the system random source. Concurrent writes within that open reserve independent counter values and refuse overflow. Restarting from a copied or restored file creates another derived key with a fresh counter. Separation across opens depends on the random salt. The reader checks versions and bounds, verifies the tag, then copies the authenticated plaintext into a 16-byte-aligned buffer for rkyv bytecheck and deserialization. The archive uses little-endian fields and 32-bit relative offsets. The Rust repository returns an owned setting after the read transaction has ended.

Table names, setting names, record lengths and database activity remain visible. A valid older record can be replayed at its original key, the database can be rolled back, and whole records can be deleted. The Android hardware wrapping provider, multi-key rotation, crash/restore tests on devices and the remaining entity repositories have separate acceptance gates. The client currently has one active key. Provisioning stages and reopens a new file before publishing it with a same-filesystem, no-replace hard link. An ordinary open propagates key-provider errors.

The isolated host checker round-trips settings, private keys, transport configuration, tags, transport passwords and ordered SSH jump links through a disposable redb file. Keep the original encrypted export as the recovery source. A successful check completes the staging verification. [Checker build and fixtures](../tools/migration/README.md)

### Android wrapping provider

The native adapter wraps a generated client master key with an Android Keystore AES-256-GCM key. The envelope carries the wrapping format version and provider-generated IV. Authentication binds the envelope to the database identity and key ID. Calls use a versioned alias and a scoped JNI attachment on the caller's storage worker. An unwrap propagates missing, invalidated and unauthenticated keys so an open failure can be surfaced without replacing the database.

The development APK packages the adapter. Native storage activation, biometric prompts and hardware behavior remain open. Auto Backup stays disabled while database recovery depends on an independent encrypted export.

### SSH private keys

`private_keys` maps the v44 stable ID to an authenticated archive containing the exact name, key text, nullable comment, modification time and revision. The version 1 envelope uses the purpose `RUSerBox/client/private_keys/v1` and authenticates the stable ID. Its archive limit is 1 MiB. The optional tables are created together on first write, so existing native stores can open without a rewrite.

`private_key_names` indexes exact UTF-8 name bytes using HMAC-SHA256. HKDF derives a per-database index key from the master key using the database ID as salt, the separate purpose `RUSerBox/client/private_key_names/v1` and the active key ID. The repository rechecks the authenticated name on lookup and updates the record and index in one write transaction. The index exposes stable IDs, entry counts and repeated tokens in copies of the same database. Rotating the active key will require rebuilding the index.

### Host profiles and transport passwords

`host_profiles` and `credentials` use independent version 1 purposes and stable IDs in HKDF and AAD. Profiles store both configured transports, their enabled flags, metadata and tags. Multiple profiles can reference a password of the same transport kind. Writes check password kinds and private-key references in the same transaction as the host. Imported v44 passwords receive IDs derived from the stable host ID and transport, with the source host timestamp and revision. The stored SSH options and device-local or Windows profile flags carry historical values for review during activation.

The archive bounds are 256 KiB and 1,024 tags per host and 64 KiB per password record. The checker exercises the generated encrypted export and verifies profile and credential counts after reopen. Other child records, separate passphrases, BMC/PVE, synchronization and atomic activation of a complete imported database remain open.

`host_jumps` stores the v44 owner ID and a version 1 encrypted list of target IDs with their original signed ordinals. A list can retain ordinal gaps and repeated targets. Older host archives open with an empty list when no links have been imported. The checker imports link lists after writing all hosts, then compares each list after reopen. Each write replaces one owner's list under a 256 KiB archive limit and a 1,024-link limit, and checks both endpoints inside that transaction. Historical topology is kept for review by future route activation and sync code.

The v44 checker also copies local, remote and dynamic port-forward profiles with their stable host references, nullable addresses and ports, timestamps and revisions. The isolated checker reopens the redb staging database and compares the records. It never activates a listener. The legacy regression from `3b589fb3` ran 48 tests over the genuine v1466, v1480 and v1491 exports with this checker.

Native profile creation can commit a new host and its optional reusable password credential atomically. It rejects duplicate IDs and mismatched references before publishing the transaction. Profile lists decode authenticated pages of up to 32 rows ordered by stable ID, using the previous page's last ID as the exclusive cursor.

### SSH host pins

The first confirmed host key creates the `known_hosts` table. Previous native stores with only settings can open and add their first pin without a rewrite. The redb key concatenates the profile ID and address (each prefixed with its u16 byte length), the u16 port, and the SSH algorithm name. These integers are big-endian. The encrypted rkyv archive contains the server's SSH wire public key. The envelope is version 1 with the purpose `RUSerBox/client/known_hosts/v1` in HKDF and AAD. Its archive limit is 64 KiB. The table key and envelope size remain visible.

The first insertion commits durably before SSH authentication. Competing confirmations serialize in redb's write transaction. If another writer already inserted a key, the repository verifies the existing record and accepts only matching wire bytes. A conflicting confirmation leaves the original pin in place. Listing algorithm names only reorders the client's modern SSH proposals. Trust decisions authenticate the actual record.

The v44 source of trust is the `sshKnownHostFingerprints` setting. Historical migration m012 recovered fingerprints from the `known_host` table into that setting and retained existing setting entries on conflicts. The key consists of the stable profile ID, `::` and the SSH public key type. The source records a fingerprint. Its endpoint and full public key at the time of confirmation cannot be recovered from that value.

When an endpoint has no native wire key, the native service checks the imported setting under the same profile ID. It recognizes the OpenSSH SHA256 string, colon-hex SHA256 digest bytes and colon-hex ASCII for the OpenSSH string. A match enables a prompt for the current endpoint. Confirmation checks the digest again, compares the encrypted setting with the snapshot inside the native pin's write transaction, then persists the wire key. A changed key fails verification. An MD5, malformed fingerprint or unrecognized algorithm for an imported profile requires a separate trust review. Original setting bytes and timestamps survive confirmation. The Flutter fixtures contain abbreviated fingerprint values, so a fixture round trip alone cannot establish successful SSH authentication.
