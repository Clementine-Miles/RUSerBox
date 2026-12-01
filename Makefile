.PHONY: test test-rust clippy build-android check-android monitor

test: test-rust

test-rust:
	tini -s -- cargo test --locked --workspace --no-fail-fast

clippy:
	cargo clippy --locked --workspace --all-targets -- -D warnings

check-android:
	scripts/build-native-apk.sh check

build-android:
	scripts/build-native-apk.sh debug

monitor:
	cargo build --locked --release -p server_box_monitor
