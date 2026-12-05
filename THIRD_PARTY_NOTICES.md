## Built-in Gruvbox themes

The Android APK includes the attribution and MIT notices for Gruvbox, Gruvbox
Material and the pinned ServerBox_Gruvbox_Theme adaptation. [Theme notices](android/native-assets/notices/Gruvbox-NOTICE.txt)

## Native terminal and fonts

- The VT parser, terminal state and legacy input encoder use foot 1.28.0 at
  `ab33c9a19d626f8d0ac0bd1adfdba21946ada948` as a behavior reference.
  Copyright (c) 2019 Daniel Eklöf. [MIT notice](crates/terminal/LICENSE-foot) · [Source](https://codeberg.org/dnkl/foot/src/commit/ab33c9a19d626f8d0ac0bd1adfdba21946ada948)
- The terminal takes grapheme and width tables from the locked Rust Unicode
  crates. Their distributions carry the MIT and Apache-2.0 notices.
  [unicode-segmentation](https://crates.io/crates/unicode-segmentation/1.13.3) · [unicode-width](https://crates.io/crates/unicode-width/0.2.3)
- HarfRust 0.16.2 carries the MIT notice for the HarfBuzz developers and
  Yevhenii Reizner, plus a separate Unicode data notice.
  [MIT notice](third_party/licenses/harfrust/LICENSE) · [Unicode notice](third_party/licenses/harfrust/LICENSE-UNICODE)
- Fontations supplies `skrifa` and `read-fonts` under MIT or Apache-2.0.
  Cantarell test data and the bundled Hack and JetBrains Mono Nerd Fonts
  retain their own licenses. [Fontations licenses](third_party/licenses/fontations/) · [Cantarell fixture](crates/fonts/tests/fixtures/) · [Bundled fonts](assets/fonts/)
- The font crate uses the simple edge-coloring approach in msdfgen v1.13 as a
  design reference. Copyright (c) 2014–2025 Viktor Chlumsky.
  [MIT notice](crates/fonts/licenses/msdfgen-MIT.txt) · [Source](https://github.com/Chlumsky/msdfgen/tree/1874bcf7d9624ccc85b4bc9a85d78116f690f35b)

## Native GUI

The Android application uses egui 0.36.2 under MIT or Apache-2.0 and
egui-ash-renderer 0.13.0 under MIT. The included epaint font files carry the Hack,
Ubuntu, Noto Emoji and emoji icon font notices. [egui](https://github.com/emilk/egui) · [Renderer and font notices](android/native-assets/notices/egui/)

## SFTP

`russh-sftp` 4.0.0 carries the Apache License, Version 2.0.
[License](third_party/licenses/russh-sftp/LICENSE) · [Source](https://github.com/AspectUnk/russh-sftp)

## Backup envelope

`crates/storage/src/envelope.rs` derives from the backup envelope of the
former `crates/sync`, which retained the GPL-3.0-only license of the original
`fl_lib` Rust components. That file keeps GPL-3.0-only terms; GPL-3.0 section 13
permits its combination with the AGPL-3.0-only storage crate. The rest of the
sync crate was removed in Stage II. [License](third_party/licenses/fl_lib/LICENSE)

## JNI macro generation

The Android build uses a patched `jni-macros` 0.22.4 with deterministic check
generation. [Provenance](vendor/jni-macros/PATCH.md) · [MIT](vendor/jni-macros/LICENSE-MIT) · [Apache 2.0](vendor/jni-macros/LICENSE-APACHE)
