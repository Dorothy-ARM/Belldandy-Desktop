# Belldandy Desktop

[![Download](https://img.shields.io/github/v/release/Dorothy-ARM/Belldandy-Desktop?label=Download&logo=github)](https://github.com/Dorothy-ARM/Belldandy-Desktop/releases/latest)
[![Build](https://github.com/Dorothy-ARM/Belldandy-Desktop/actions/workflows/publish.yml/badge.svg)](https://github.com/Dorothy-ARM/Belldandy-Desktop/actions/workflows/publish.yml)
[![License](https://img.shields.io/github/license/Dorothy-ARM/Belldandy-Desktop)](LICENSE)

[Belldandy Desktop](https://github.com/Dorothy-ARM/Belldandy-Desktop) is an English and Japanese EPUB reader for Windows and macOS. Read along with an audiobook, look up a word in context, and send the sentence and audio to Anki.

## Download

Choose the Windows x64 `-setup.exe` or the Apple Silicon `.dmg` for macOS 15+ from the [latest release](https://github.com/Dorothy-ARM/Belldandy-Desktop/releases/latest). The companion app is [Belldandy for Android](https://github.com/Dorothy-ARM/Belldandy).

## Features

- Read horizontally or vertically. Switch between English and Japanese profiles with separate dictionary and Anki settings.
- Look up terms, frequencies, pitch accents and kanji with Yomitan dictionaries.
- Follow audiobooks in Sasayaki. On Windows, Verdandi transcribes English offline after the model download and Nakuru transcribes Japanese. System speech transcription on Mac requires macOS 26 or later.
- Mine English cards with Lapis-EN and AnkiConnect, or use the Japanese mining templates.
- Track reading time, export books to Fushi as `.hoshi` files and sync your library through Google Drive.

## Upgrading to 1.0.0

Close the previous app before starting the new one. Allow space for a second copy of your library. On first launch, Belldandy copies the contents of `moe.dorothy1210.belldandy` to its sibling `misaka.dorothy1210.belldandy` if the new directory has no library or profile data. Existing files are preserved, links are skipped and the old directory remains available for rollback. A `.migrated-from-moe` marker prevents re-import.

Google Drive credentials transfer through the system keyring when first read. Signing out clears the login tokens for **both** identifiers. Clearing the custom OAuth configuration also removes its old keyring entries.

## Development

Use Rust 1.99+, Node.js 24, pnpm 11.5.0 and CMake 3.31+ with a C++23 compiler. Install Visual Studio's Desktop development with C++ workload on Windows or Xcode with the macOS SDK and Swift on macOS.

```sh
pnpm install --frozen-lockfile
pnpm check
pnpm tauri dev
```

Run `pnpm tauri build` to build platform bundles. For Google Drive, configure a desktop OAuth client in the app or provide `BELLDANDY_GOOGLE_CLIENT_ID` and `BELLDANDY_GOOGLE_CLIENT_SECRET` at build time.

Report problems in [Belldandy Desktop issues](https://github.com/Dorothy-ARM/Belldandy-Desktop/issues).

## Libraries

| Name | License |
| :--- | :--- |
| [hoshidicts-rs](https://github.com/Manhhao/hoshidicts-rs) | GPL-3.0 |
| [Tauri](https://github.com/tauri-apps/tauri) | Apache-2.0 / MIT |
| [Svelte](https://github.com/sveltejs/svelte) | MIT |
| [rbook](https://github.com/DevinSterling/rbook) | Apache-2.0 |
| [mp3lame-encoder](https://github.com/DoumanAsh/mp3lame-encoder) | LGPL-3.0 |
| [opus](https://github.com/SpaceManiac/opus-rs) | MIT / Apache-2.0 |
| [ogg](https://github.com/RustAudio/ogg) | BSD-3-Clause |
| [rubato](https://github.com/HEnquist/rubato) | MIT / Apache-2.0 |
| [Tailwind CSS](https://github.com/tailwindlabs/tailwindcss) | MIT |
| [daisyUI](https://github.com/saadeghi/daisyui) | MIT |
| [Lucide](https://github.com/lucide-icons/lucide) | ISC |

## Attribution

Belldandy Desktop is a GPLv3 fork of [Hoshi Reader Desktop by Manhhao](https://github.com/Manhhao/Hoshi-Reader-Desktop). Credit also goes to [Hoshi Reader by Manhhao](https://github.com/Manhhao/Hoshi-Reader) and [Hoshi Reader Android by HuangAntimony](https://github.com/HuangAntimony/Hoshi-Reader-Android) (GPLv3) and their contributors. The [Verdandi source and model notes](src-tauri/third_party/verdandi/PROVENANCE.md) document the engine and model licenses.

| Name | Description | License |
| :--- | :--- | :--- |
| [Ankiconnect Android](https://github.com/KamWithK/AnkiconnectAndroid) | Implementation for local audio database | GPL-3.0 |
| [Yomitan](https://github.com/yomidevs/yomitan) | Pop-up dictionary code and adapted [romaji conversion](https://github.com/yomidevs/yomitan/blob/dec411cbe08edb82547885aa4f511611006df734/ext/js/language/ja/japanese-wanakana.js) with [Mozc-based mappings](https://github.com/yomidevs/yomitan/blob/dec411cbe08edb82547885aa4f511611006df734/ext/js/language/ja/japanese-kana-romaji-dicts.js), © 2024–2026 Yomitan Authors | GPL-3.0-or-later |
| [@i_am_onizame](https://x.com/i_am_onizame/status/2074108413546807451) | Artwork | |

## License

Distributed under the GNU General Public License v3.0. See [LICENSE](LICENSE) for more information.
