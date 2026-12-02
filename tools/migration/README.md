# Check an encrypted v44 snapshot

`ruserbox-check-v44` reads a detached, password-protected migration export from the Flutter Backup screen. It checks the schema version and minimum reader, copies settings, private keys, SSH and Monitor host configuration, tags, transport passwords, ordered SSH jump links and port forwards into a temporary encrypted redb store, then reopens it and compares the values and references. It skips retired AI, remote-desktop and widget settings. It keeps the wrapping key in memory for the check and retains the report format expected by the pinned fixtures. The forward check verifies stable IDs, host references, nullable endpoints, signed port values, kind names, timestamps and revisions. Other host children, credentials, sync history and installed-database activation have separate migration work.

## Build on Linux

Run these commands from the repository root. A C compiler, `ar`, Cargo, `curl`, `unzip` and `sha256sum` are required. The path below keeps SQLite3MultipleCiphers in the host tool's build directory. The Android workspace and the Monitor build independently.

```sh
set -e
mc_dir="$PWD/tools/migration/target/sqlite3mc"
mkdir -p "$mc_dir"
curl --fail --location --output "$mc_dir/source.zip" \
  https://github.com/utelle/SQLite3MultipleCiphers/releases/download/v2.6.1/sqlite3mc-2.6.1-sqlite-3.54.0-amalgamation.zip
(
  cd "$mc_dir"
  echo '3f25af603566a23c821d8e581778b5ece2a541d2435776de57b8d845c176815a  source.zip' | sha256sum -c -
  unzip -o source.zip
  cc -O2 -fPIC -c sqlite3mc_amalgamation.c -o sqlite3mc.o
  ar rcs libsqlite3.a sqlite3mc.o
)
SQLITE3_NO_PKG_CONFIG=1 SQLITE3_STATIC=1 SQLITE3_LIB_DIR="$mc_dir" \
  cargo build --locked --manifest-path tools/migration/Cargo.toml
```

The release uses SQLite 3.54.0 and SQLite3MultipleCiphers 2.6.1. Keep upstream's license text with any redistributed build. The checker requires the library's `sqlite3_key` symbol and checks its version at runtime.

## Verify the historical fixtures

Build the checker first. Open the separate [legacy checkout](../../docs/BUILDING.md#legacy-rollback-checkout)
at `3b589fb31c52cbeb1bad4bdcea796e9976512785`. Run this from that checkout,
with the absolute path to the checker from the native tree.

```sh
RUSERBOX_V44_CHECKER=/path/to/RUSerBox/tools/migration/target/debug/ruserbox-check-v44 \
  flutter test --no-pub -r expanded test/migration/hive_release_migration_test.dart \
    --name 'encrypted v44 migration snapshot'
```

The fixture test supplies the raw UTF-8 password bytes on a private stdin pipe and compares the entire source file before and after checking. For another detached export, invoke the checker with the snapshot path as its only argument and supply its exact password the same way. A trailing newline is part of the password. Keep the original export for the remaining migration stages.
