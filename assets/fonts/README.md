# Terminal fonts

Settings offers two bundled regular faces and an independent terminal size.
JetBrains Mono NL Nerd Font Mono is the default. Both faces are official Nerd
Fonts Mono builds for terminal cells. The renderer resolves missing clusters
through Android's system fonts and uses a placeholder when a color-only glyph
has no supported outline.

| Font asset | Source | License |
| --- | --- | --- |
| `HackNerdFontMono-Regular.ttf` | [Nerd Fonts v3.5.1](https://github.com/ryanoasis/nerd-fonts/releases/tag/v3.5.1), `Hack.tar.xz` | [Hack and Nerd Fonts notices](Hack-Nerd-Font-LICENSE.txt) |
| `JetBrainsMonoNLNerdFontMono-Regular.ttf` | [Nerd Fonts v3.5.1](https://github.com/ryanoasis/nerd-fonts/releases/tag/v3.5.1), `JetBrainsMono.tar.xz` (sha256 `04d5e8f9…10cf`) | [JetBrains Mono and Nerd Fonts notices](JetBrainsMono-Nerd-Font-LICENSE.txt) |

The JetBrains face is the **NL** (no-ligature) build: it has no `GSUB` table,
so `->` or `!=` never merge into one glyph spanning two cells. Both files are
byte-for-byte copies of the release files. The JetBrains face has SHA-256
`d9a80146bbf2ff23b187316a3e82ee2a2ceab8220267fe09ac150ca46ab2c3bd`.
