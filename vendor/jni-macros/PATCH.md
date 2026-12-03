The source is `jni-macros` 0.22.4 from crates.io. The corresponding upstream
revision is `33045a124105c939d1e2cbdcb5a39e5d868ffa03`. The MIT and Apache-2.0
license files come from that revision. [Upstream source](https://github.com/jni-rs/jni-rs/tree/33045a124105c939d1e2cbdcb5a39e5d868ffa03/crates/jni-macros)

The patch in `src/types.rs` orders generated mapping checks before emitting
tokens, so random hash table iteration no longer affects their expansion.
The build dependencies and runtime checks are unchanged from upstream.
