Built-in Gruvbox themes

Palettes and role derivation integrated from Clementine-Miles/ServerBox_Gruvbox_Theme
at revision d5089d64e7341d76fc538e57590d1b1adcea8ab4 (tools/gen_gruvbox.py).

The theme adaptation and its tools carry their own MIT license. Upstream palettes retain their licenses.

## Gruvbox Original

Source: [morhetz/gruvbox](https://github.com/morhetz/gruvbox/tree/ef8864bb42bf244f0295d1c5a403b27e3d139695).

Palette adapted from morhetz/gruvbox (https://github.com/morhetz/gruvbox).
Upstream README identifies the license as MIT/X11.
Upstream author: Pavel Pertsev (morhetz). No dated copyright line or
standalone LICENSE was found at the pinned revision; no date is inferred.
MIT/X11 permission and warranty notice (standard MIT form):

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.

## Gruvbox Material

Source: [sainnhe/gruvbox-material](https://github.com/sainnhe/gruvbox-material/tree/11d779b26a9ab2b3db8c22c6ac9fb6e8ed4fea79).

Palette adapted from sainnhe/gruvbox-material (https://github.com/sainnhe/gruvbox-material).
MIT License

Copyright (c) 2020 sainnhe

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.

## ServerBox_Gruvbox_Theme (adaptation and role derivation)

MIT License

Copyright (c) 2026 milesclem contributors

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.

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

## Sync and backup

The portable sync crates retain the GPL-3.0-only license of the original
`fl_lib` Rust components. [Merge rules license](crates/sync/LICENSE) · [Sync engine license](crates/sync_engine/LICENSE)
