<p align="center"><a href="README.md">繁體中文</a> · <b>English</b></p>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/images/banner-en-dark.png">
    <source media="(prefers-color-scheme: light)" srcset="docs/images/banner-en-light.png">
    <img src="docs/images/banner-en-light.png" alt="BopoMola (善解輸入法) — open-source Bopomofo input method for macOS and Windows" width="840">
  </picture>
</p>

<h1 align="center">BopoMola (善解輸入法)</h1>

<p align="center">
  <strong>An open-source Traditional Chinese IME (Bopomofo, Double Pinyin, and Hanyu Pinyin) built for first-pass accuracy: whole-sentence decoding on every keystroke, local neural reranking on pause.</strong>
</p>

<p align="center">
  <a href="https://github.com/Nanako0129/BopoMola/releases/latest"><img src="https://img.shields.io/github/v/release/Nanako0129/BopoMola?style=flat-square&color=B83B28&label=Release" alt="GitHub Release"></a>
  <img src="https://img.shields.io/badge/macOS-14%2B%20Apple%20Silicon-111111?style=flat-square&logo=apple" alt="macOS 14+ Apple Silicon">
  <img src="https://img.shields.io/badge/Windows-10%2022H2%20%2F%2011%20x64%20%26%20ARM64-0078D4?style=flat-square" alt="Windows 10/11 x64 & ARM64">
  <a href="LICENSE"><img src="https://img.shields.io/badge/License-Apache--2.0-blue?style=flat-square" alt="Apache-2.0 License"></a>
  <a href="https://bopomola.dev/try"><img src="https://img.shields.io/badge/Try%20Online-bopomola.dev%2Ftry-2E6F95?style=flat-square" alt="Try Online at bopomola.dev/try"></a>
</p>

<p align="center">
  <a href="#real-machine-demos">Demos</a> ·
  <a href="#how-local-decoding-works">How It Works</a> ·
  <a href="#features">Features</a> ·
  <a href="#installation">Installation</a> ·
  <a href="#open-source-projects-that-benefit-from-bopomola">Beneficiaries</a> ·
  <a href="#for-vchewing-users">vChewing</a> ·
  <a href="#documentation-licensing--contributing">Docs &amp; Licensing</a> ·
  <a href="#star-history">Star History</a> ·
  <a href="#sponsor">Sponsor</a>
</p>

**BopoMola (善解輸入法)** (formerly `shanjie`) is an open-source Traditional Chinese input method (Standard/Eten Bopomofo, Double Pinyin, and toneless continuous Hanyu Pinyin) for macOS and Windows focused on picking the right homophone on the first pass.

On every keystroke, BopoMola decodes the entire sentence locally using text already committed before the cursor. When you pause or commit, a compact on-device language model reranks the top candidates in the background. Other than checking for updates, BopoMola does not connect to the internet.

Try it in your browser at [bopomola.dev/try](https://bopomola.dev/try), or visit [bopomola.dev](https://bopomola.dev) for guides and documentation.

---

## Real-Machine Demos

Each clip below was recorded unedited (BopoMola v0.9.1) inside a macOS virtual machine by sending the exact same keystroke sequence into Apple's built-in Bopomofo IME and BopoMola side by side.

<table>
  <tr>
    <td align="center" width="50%">
      <img src="docs/images/demo-github.gif" alt="macOS VM recording comparing Apple Bopomofo and BopoMola on mixed English and brand casing" width="400"><br>
      <sub><b>Mixed English &amp; Brand Casing</b><br>Keys: <code>ㄨㄛˇ push ␣ ㄉㄠˋ GitHub ␣ ㄌㄜ˙ ↵</code><br>Apple Bopomofo: <code>我調Ｇㄌㄧㄜ˙</code> · BopoMola: <code>我 push 到 GitHub 了</code></sub>
    </td>
    <td align="center" width="50%">
      <img src="docs/images/demo-pr.gif" alt="macOS VM recording comparing Apple Bopomofo and BopoMola on inline English in chat" width="400"><br>
      <sub><b>Inline English in Chat</b><br>Keys: <code>ㄅㄤ ㄨㄛˇ review ␣ ㄓㄜˋ ㄍㄜ˙ PR ␣ ↵</code><br>Apple Bopomofo: <code>幫我這個ＰＲ</code> · BopoMola: <code>幫我 review 這個 PR</code></sub>
    </td>
  </tr>
  <tr>
    <td align="center" width="50%">
      <img src="docs/images/demo-bug.gif" alt="macOS VM recording comparing Apple Bopomofo and BopoMola on homophone disambiguation after English" width="400"><br>
      <sub><b>Homophone Resolution After English</b><br>Keys: <code>ㄓㄜˋ ㄍㄜ˙ bug ␣ ㄇㄧㄥˊ ㄊㄧㄢ ㄗㄞˋ ㄒㄧㄡ ↵</code><br>Apple Bopomofo: <code>這個咪贏天在修</code> · BopoMola: <code>這個 bug 明天再修</code></sub>
    </td>
    <td align="center" width="50%">
      <img src="docs/images/demo-anime.gif" alt="macOS VM recording comparing Apple Bopomofo and BopoMola on Anime and Games proper nouns" width="400"><br>
      <sub><b>Domain-Pack Proper Nouns</b><br>Keys: <code>ㄙㄢ ㄐㄧㄠˇ ㄔㄨ ㄏㄨㄚˊ ㄏㄠˇ ㄨㄣ ㄖㄡˊ ↵</code><br>Apple Bopomofo: <code>三角出華好溫柔</code> · BopoMola: <code>三角初華好溫柔</code></sub>
    </td>
  </tr>
</table>

<p align="center">
  <img src="docs/images/demo-win11.gif" alt="Windows 11 Notepad recording showing BopoMola native TSF composition and candidate popup" width="720"><br>
  <sub><b>Windows 11 Notepad</b> — native TSF composition and candidate popup running the shared core engine and models.</sub>
</p>

---

## How Local Decoding Works

```mermaid
flowchart LR
  K["Keystrokes and cursor context
(up to 64 chars on same line)"] --> D["Whole-sentence decoder
(every keystroke, 3.28 ms p95 on M1)
Bigram, trigram, word-class, KN models"]
  D -->|"Top 64 paths"| M["Local selection memory
(per-context corrections
and 2-4 char learned words)"]
  D -->|"Top 8 on pause"| R["Semantic reranker SJ-SR-10-31M
(~30.57M params, up to 62-char context)
Background pass, no unseen words"]
  R --> C["Candidate and composition state
(on-device only)"]
  M --> C
```

1. **Whole-sentence decoding**: Every keystroke scores word sequences across the composition buffer using the lexicon, bigram (`SJ-LM-7-9.7M`), word-class (`SJ-WC-6-512C`), Kneser–Ney (`SJ-KN-2-397K`), trigram (`SJ-CX-2-7.7M` / `SJ-CX-2-950K`), and colloquial (`SJ-CL-2-69K`) tables, alongside pronunciation priors and same-line context repetition (up to 64 characters before the cursor, 2 characters in terminals, none in password fields).
2. **Background semantic reranking**: On a typing pause or before commit, the ~30.57M-parameter character language model (`SJ-SR-10-31M`) reads up to 62 characters before the cursor and reranks the top 8 candidates without introducing unseen characters.
3. **Local selection memory**: Corrections made in the candidate window and picks from prediction are saved per context inside the local app sandbox and never leave the device.

On v1.1.0 measured on AWS EC2 mac2 (Apple M1), replaying `dev302` gives **3.28 ms** (Chat) / **3.33 ms** (Formal) per-key p95 latency, **67.8 MiB** (no packs) / **77.7 MiB** (default 4 packs) private memory footprint (`phys_footprint`, with TinyLM loaded), **382 MiB** (Chat) / **378 MiB** (Formal) replay-process peak RSS (`bench.py`, without TinyLM), and **95.7%** (Chat) / **96.4%** (Formal) whole-sentence accuracy. A separate full-engine `vmmap` measurement (with default 4 packs + TinyLM loaded and 299 reranks completed) has an engine resident sum of **390.0 MiB** (excluding macOS shared system libraries), of which **312.3 MiB** is clean, OS-reclaimable read-only `mmap` model and lexicon page cache (`0 KB dirty`). Full methodology, proportion chart, and benchmark tables live at [bopomola.dev/how#memory](https://bopomola.dev/how#memory) and [bopomola.dev/benchmark](https://bopomola.dev/benchmark).

### Memory Breakdown (v1.1.0)

Why is total RSS ~380–390 MiB when the int8 semantic reranker (`tinylm.sjtl`) is only ~29.5 MiB (`30.9 MB` on disk)? Because RSS counts every clean read-only `mmap` page cached from disk. The table below is a full-engine `vmmap` breakdown (default 4 packs + TinyLM loaded and 299 reranks completed, `390.0 MiB` engine resident sum excluding macOS shared system libraries); macOS Activity Monitor's Memory column (`phys_footprint`) only charges private dirty memory (**under 80 MiB**):

| Component | Contents / Files | Size (MiB) | Share | Nature |
|---|---|---:|---:|---|
| Private resident (`phys_footprint`) | Engine runtime, default 4 packs, English/digit tables, allocator pages (`36.2 MiB` live allocations in local `vmmap`; AWS EC2 mac2 with TinyLM: `67.8 MiB` without packs / `77.7 MiB` with default 4 packs) | `77.7` | `19.9%` | Private (dirty), charged to Activity Monitor |
| Trigram LMs (`SJ-CX`) | `trigram.sjt3` (Formal `127.1`) + `trigram-chat.sjt3` (Chat `14.4`) | `141.5` | `36.3%` | Read-only `mmap` (`0 KB dirty`, OS-reclaimable) |
| Bigram & statistical tables | `bigram.sjlm` (`84.4`) + `classes.sjc` (`5.8`) + `colloquial.sjlm` (`4.5`) + `kn.sjkn` (`1.5`) | `96.2` | `24.7%` | Read-only `mmap` (`0 KB dirty`, OS-reclaimable) |
| Precompiled lexicon & prediction index | `lexicon-core.sjlx` (`25.5`) + `predidx-core.sjpi` (`19.5`) | `45.1` | `11.6%` | Read-only `mmap` (`0 KB dirty`, OS-reclaimable) |
| Semantic reranker weights (`SJ-SR`) | `tinylm.sjtl` (int8 weights, `30.9 MB` on disk) | `29.5` | `7.6%` | Read-only `mmap` (`0 KB dirty`, OS-reclaimable) |
| Reranker working slabs | Apple Mach `VM_PURGABLE_VOLATILE` (33 slabs, `101.1 MiB` virtual; `0 KB` resident in this `vmmap` run) | `0.0` (this run) | — | Purgeable volatile (`0 KB dirty`, excluded from `phys_footprint`, OS-reclaimable under pressure) |

---

## Features

| Area | What BopoMola provides |
|---|---|
| **Keyboard & Punctuation** | Standard and Eten Bopomofo layouts, Double Pinyin (built-in Microsoft and GB/T schemes; Xiaohe and other custom schemes can be imported), and toneless continuous Hanyu Pinyin (abbreviations, typo tolerance, apostrophe separator); Microsoft Bopomofo key habits option on Windows; optional Wheat Bopomofo (`小麥注音`) punctuation layout; customizable half-width symbol keys; `Option` + symbol full-width characters and Chinese punctuation on macOS; and an optional macOS "full-width punctuation with Ctrl" (`用 Ctrl 打全形標點`, off by default: `Ctrl` + `,` `.` `;` `'` `[` `]` and `Ctrl+Shift` + `1` `/` `;` `[` `]` type full-width marks, as in the Windows Microsoft Bopomofo key scheme; see the [key spec](docs/spec/keys-and-composition.md#411-按鍵習慣-1-的-m-規則)) |
| **Decoding & Profiles** | Per-keystroke whole-sentence decoding with pronunciation priors, tone-sandhi and colloquial reading support, and Chat / Formal profiles (automatic per-app switching or manual override) |
| **Semantic Reranking** | Background ~30.57M-parameter character LM (`SJ-SR-10-31M`) reranking the top 8 candidates with selectable strength: Conservative, Standard, Aggressive, or Off |
| **Prediction & Fuzzy Input** | Live next-word and multi-syllable prediction (`Tab` to enter, `↓` to expand); optional omit-finals prediction (initials-only or toneless); optional fuzzy pairs (`ㄣ`/`ㄥ`, `ㄓ`/`ㄗ`, `ㄔ`/`ㄘ`, `ㄕ`/`ㄙ`), adjacent-key tolerance on Standard layout, and single-symbol typo recovery |
| **Mixed English** | Inline English without switching input modes (`Shift`-started words with completions and automatic detection when keys cannot form Bopomofo), canonical casing for 200+ brands and acronyms, 82 EN–ZH hybrid terms (84 readings, `K書`, `CP值`), optional single-`Shift` toggle (left, right, or both on macOS and Windows), optional auto-spacing, and an optional macOS "show raw keys for unfinished syllables" (`未完成音節顯示原始按鍵`, off by default, Standard layout with omit-finals off; see the [mixing spec](docs/spec/english-mixed.md#17-未完成音節顯示原始按鍵)) |
| **Lexicon & Domain Packs** | 6 built-in packs on macOS—Anime & Games, Tech & AI, Beauty & Skincare, Memes & Streaming, Movie Quotes, and Medical & Drug Names (the last two off by default; 5 packs on Windows, excluding Medical & Drug Names)—plus an 8,516-entry proper-noun layer |
| **Candidate Window & Memory** | Horizontal or vertical candidate window, light/dark appearance (plus Liquid Glass depth on macOS), per-context correction memory, 2–4 character word learning, `⌘⌫` (macOS) to forget an entry, and an optional "pick from the right of the cursor" on macOS and Windows under the Mac key scheme (`從游標右側選字`, off by default: Space and `↓` list candidates starting at the character after the cursor, as `↓` does in the Windows Microsoft Bopomofo key scheme; see the [key spec](docs/spec/keys-and-composition.md#61-候選範圍與排序)) |

---

## Installation

### macOS

Requires **macOS 14 (Sonoma) or later** on **Apple Silicon**. Choose one installation method below and do not mix them. Full installation, switching, and uninstall steps are at [bopomola.dev/install](https://bopomola.dev/install).

**Installer (recommended)**: Download `bopomola-<version>-macos-installer.zip` (`bopomola-installer-<version>.zip` for v1.0.0, `shanjie-installer-<version>.zip` for v0.9.1 and earlier) from [GitHub Releases](https://github.com/Nanako0129/BopoMola/releases/latest), unzip it, and open **安裝善解輸入法** (BopoMola Installer). The welcome screen offers two installation scopes:

- **This Mac** (`/Library/Input Methods`): available to every account on the Mac and stays active when an app enables Secure Input (password managers, Terminal secure keyboard entry); prompts for an administrator password on install and update.
- **Only my account** (`~/Library/Input Methods`): installs without a password and updates in one click; macOS pauses user-scoped input methods while Secure Input is active.

**Homebrew** (current user account only):

```sh
brew install --cask nanako0129/tap/bopomola
"$HOME/Library/Input Methods/善解輸入法.app/Contents/MacOS/shanjie" install
```

The second command registers and enables BopoMola if macOS has not registered it yet. If it exits with code `3`, open **System Settings → Keyboard → Input Sources**, click **+**, select **善解輸入法** under **Traditional Chinese**, and click **Add**.

**Manual** (current user account only): Download `bopomola-<version>-macos.zip` (`bopomola-<version>.zip` for v1.0.0, `shanjie-<version>.zip` for v0.9.1 and earlier) from Releases, unzip it in Finder, and run `scripts/install-ime.sh <path to extracted 善解輸入法.app>` from the repository root.

After installing, select **善解輸入法** from the menu bar input menu and open **善解設定…** (Settings) from the same menu. Built-in Sparkle updates are available under **Settings → About** and the input menu; when enabled, BopoMola checks GitHub at most once per day and verifies the EdDSA signature before installing.

### Windows

Supports **Windows 10 22H2** and **Windows 11** (64-bit, **x64** and **ARM64**; the x64 installer also includes 32-bit WOW64 support for 32-bit desktop apps on 64-bit Windows, while 32-bit Windows OS is unsupported). Installation requires administrator privileges and installs BopoMola for all users on the machine. **Systems with UAC disabled are not supported.**

> **Unsigned installer notice:** The Windows installers are currently **unsigned**. Windows SmartScreen will block execution—click **"More info" → "Run anyway"**—and the UAC prompt will show **"Unknown publisher"**. Check the `.sha256` file on the release page before installing (`Get-FileHash .\<installer-file> -Algorithm SHA256` in PowerShell).

- **x64**: Download `bopomola-<version>-x64-setup.exe` from [GitHub Releases](https://github.com/Nanako0129/BopoMola/releases/latest) and run it. For bulk deployment, use `bopomola-<version>-x64.msi` with `msiexec /i bopomola-<version>-x64.msi /qn`.
- **ARM64**: Download `bopomola-<version>-arm64-setup.exe` from the same page and run it. For bulk deployment, use `bopomola-<version>-arm64.msi` with `msiexec /i bopomola-<version>-arm64.msi /qn`. On an ARM64 PC use the `arm64` files: the x64 installer shows a notice on ARM64 and exits.
- **Using & updating**: Press `Win + Space` to select **善解輸入法 (BopoMola)**. Left-click the taskbar **解 / 英** icon to toggle Chinese/English, right-click for quick switches and settings, or open **善解輸入法設定** from the Start menu. Updating on Windows is manual by running a newer installer; settings and selection memory are preserved. Full Windows guide: [bopomola.dev/install#windows](https://bopomola.dev/install#windows).

---

## Official Distribution Channels

Official builds are distributed only through:

- This GitHub repository's [Releases](https://github.com/Nanako0129/BopoMola/releases/latest)
- Homebrew cask `nanako0129/tap/bopomola`
- [bopomola.dev](https://bopomola.dev)

---

## FAQ

| Question | Answer |
|---|---|
| Pressing `Tab` to enter the prediction row in Chrome / Edge on Threads, Facebook, Messenger, or Instagram moves focus away? | Chromium still forwards `Tab` during composition (`keyCode 229`, `isComposing: true`) to the page, and Meta's focus trap moves focus and commits the preedit (Safari is unaffected). Install our MIT-licensed userscript via Tampermonkey / Violentmonkey from [Greasy Fork](https://greasyfork.org/scripts/604618) or [Nanako0129/shanjie-userscripts](https://github.com/Nanako0129/shanjie-userscripts). On recent Chrome, enable **"Allow User Scripts"** in Tampermonkey's details on `chrome://extensions`. |
| BopoMola is missing from the input menu, or an app stops accepting input after an update? | **macOS**: Add **善解輸入法** under **System Settings → Keyboard → Input Sources → +** (a first-time "For This Mac" install requires logging out and back in); quit (`⌘Q`) and reopen any app that stops accepting input. **Windows**: Press `Win + Space`, or add it under Language Options → **Add a keyboard** without removing Microsoft Bopomofo. |
| Why does BopoMola gray out and fall back to ABC on macOS? | When an app enables Secure Input (password fields, password managers, Secure Keyboard Entry in Terminal), macOS disables user-account input methods. Reinstall choosing **"For This Mac"** to keep BopoMola active during Secure Input. |
| Will picking a character once permanently hijack future conversions? | No. Selection memory is scoped by preceding context. Press `⌘⌫` in the macOS candidate window to forget a single item, or clear all memory from the menu / settings on macOS and Windows. |

More troubleshooting tips (Chinese): [bopomola.dev/faq](https://bopomola.dev/faq).

---

## Open-Source Projects That Benefit from BopoMola

BopoMola's lexicon, models, and published specifications are open for other Bopomofo input methods to reuse. These projects use or can load BopoMola's lexicon and models, or draw on its published model design and specifications; each is maintained independently by its author:

| Project | Description |
|---|---|
| [FeatherKey (輕羽注音)](https://github.com/tavricccc/featherkey) | Windows Bopomofo IME built on BopoMola's input core, lexicon, and models; please report issues in that repository |
| [vChewing (唯音輸入法)](https://github.com/vChewing/vChewing-macOS) | Does not bundle BopoMola data, but can load a BopoMola dictionary built specifically in vChewing's own dictionary build format (see the next section). |
| [Project Key](https://github.com/KoukeNeko/Project-Key) | Open-source Bopomofo IME whose models, lexicon, and code are trained and written independently of BopoMola; its neural reranker architecture and sizes, binary header naming, Traditional/Simplified guard test sentences, and other designs draw on BopoMola's published specifications. Technical comparison (Chinese): [bopomola.dev/project-key](https://bopomola.dev/project-key) |

## For vChewing Users

vChewing can load [`vchewing-dict-2`](https://github.com/Nanako0129/BopoMola/releases/tag/vchewing-dict-2), a dictionary exported from BopoMola's lexicon and models using vChewing's 5.1.0 third-party build specification (its Traditional column preserves BopoMola's own orthography without `ChtOrthographySpec.md` adjustments; see the Release notes). It supports both Traditional and Simplified modes and requires vChewing 5.1.2+ (5.1.3 recommended; 5.1.1 is only recommended on Apple Silicon Macs, and the earlier Traditional-only `vchewing-dict-1` has been retired). Background on the collaboration and loading instructions are documented in [issue #143](https://github.com/Nanako0129/BopoMola/issues/143).

---

## Documentation, Licensing & Contributing

| Topic | Links & Paths |
|---|---|
| Website & Online Try | [bopomola.dev](https://bopomola.dev) (overview, installation, user guide, FAQ) and [bopomola.dev/try](https://bopomola.dev/try) |
| Architecture, Models & Benchmarks | [bopomola.dev/how](https://bopomola.dev/how) and [bopomola.dev/benchmark](https://bopomola.dev/benchmark) |
| Release History & Known Issues | [bopomola.dev/updates](https://bopomola.dev/updates) and [`docs/releases/`](docs/releases/) |
| Specifications & Contributing | [`docs/spec/`](docs/spec/) and [`CONTRIBUTING.md`](CONTRIBUTING.md) (development setup and reporting misselected characters) |
| Licenses | Code: Apache-2.0 ([`LICENSE`](LICENSE)); bundled Sparkle updater (macOS): MIT ([`LICENSES/Sparkle-MIT.txt`](LICENSES/Sparkle-MIT.txt), including third-party notices); lexicon and model data sources: [`LICENSES/data.md`](LICENSES/data.md) and [bopomola.dev/licenses](https://bopomola.dev/licenses) |

---

## Star History

<a href="https://www.star-history.com/?repos=nanako0129%2Fbopomola&type=date&legend=top-left">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://api.star-history.com/chart?repos=nanako0129%2Fbopomola&type=date&theme=dark&legend=top-left">
    <source media="(prefers-color-scheme: light)" srcset="https://api.star-history.com/chart?repos=nanako0129%2Fbopomola&type=date&legend=top-left">
    <img alt="Star History Chart" src="https://api.star-history.com/chart?repos=nanako0129%2Fbopomola&type=date&legend=top-left">
  </picture>
</a>

Star history growth over time for Nanako0129/BopoMola.

---

## Sponsor

BopoMola is an independent, free open-source project developed in spare time. Sponsorship helps cover cloud compute for model training, testing and release infrastructure, and ongoing work on selection accuracy.

[![Support BopoMola on Patreon](https://img.shields.io/badge/Support_on_Patreon-FF424D?style=for-the-badge&logo=patreon&logoColor=white)](https://www.patreon.com/cw/Nanako0129/membership)
