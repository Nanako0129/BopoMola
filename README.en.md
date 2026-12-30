<p align="center"><a href="README.md">繁體中文</a> · <b>English</b></p>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/images/banner-en-dark.png">
    <source media="(prefers-color-scheme: light)" srcset="docs/images/banner-en-light.png">
    <img src="docs/images/banner-en-light.png" alt="BopoMola (善解輸入法) — open-source Bopomofo input method for macOS, Windows, and Linux" width="840">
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
  <img src="https://img.shields.io/badge/Linux-Ubuntu%20%2F%20Debian%20%2F%20Fedora%20%2F%20Arch-FCC624?style=flat-square&logo=linux&logoColor=black" alt="Linux Ubuntu / Debian / Fedora / Arch">
  <a href="LICENSE"><img src="https://img.shields.io/badge/License-Apache--2.0-blue?style=flat-square" alt="Apache-2.0 License"></a>
  <a href="#installation"><img src="https://img.shields.io/badge/Signed%20%26%20Notarized-macOS%20%C2%B7%20Windows%20%C2%B7%20Linux-2E7D32?style=flat-square" alt="Signed and Notarized on macOS, Windows, and Linux"></a>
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

**BopoMola (善解輸入法)** (formerly `shanjie`) is an open-source Traditional Chinese input method (Standard/Eten Bopomofo, Double Pinyin, and toneless continuous Hanyu Pinyin) for macOS, Windows, and Linux focused on picking the right homophone on the first pass.

On every keystroke, BopoMola decodes the entire sentence locally using text already committed before the cursor. When you pause or commit, a compact on-device language model reranks the top candidates in the background. Other than checking for updates, BopoMola does not connect to the internet.

Try it in your browser at [bopomola.dev/try](https://bopomola.dev/try), or visit [bopomola.dev](https://bopomola.dev) for guides and documentation.

> **Signed & notarized on all three platforms:** The **macOS** app and installer are signed with Apple Developer ID, Apple-notarized, and stapled, with EdDSA-verified Sparkle updates; **Windows** (from v1.3.0) installers, MSI packages, and binaries carry Authenticode signatures (verified publisher `Open Source Developer Tsung-Han Tsai`) with an EdDSA-signed update manifest; **Linux** official APT/DNF/pacman repositories and release checksums are signed by a subkey certified by an offline Ed25519 GPG primary key. See [Installation](#installation) below for verification details.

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

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/images/architecture-flow-dark.png">
    <source media="(prefers-color-scheme: light)" srcset="docs/images/architecture-flow-light.png">
    <img src="docs/images/architecture-flow-light.png" alt="BopoMola local decoding architecture: keystrokes enter whole-sentence decoding, pause triggers SJ-SR-11-31M semantic reranking of the top 8 candidates, and learning and user words stay in the local sandbox" width="840">
  </picture>
</p>

1. **Whole-sentence decoding**: Every keystroke scores word sequences across the composition buffer using the lexicon, bigram (`SJ-LM-8-18M`), word-class (`SJ-WC-7-512C`), Kneser–Ney (`SJ-KN-3-650K`), and trigram (`SJ-CX-4-11M`) tables, alongside pronunciation priors and same-line context repetition (up to 64 characters before the cursor, 2 characters in terminals, none in password fields).
2. **Background semantic reranking**: On a typing pause or before commit, the ~30.57M-parameter character language model (`SJ-SR-11-31M`) reads up to 62 characters before the cursor and reranks the top 8 candidates without introducing unseen characters.
3. **Local selection memory**: Corrections made in the candidate window and picks from prediction are saved per context inside the local app sandbox and never leave the device.

On v1.4.0 the whole RSS of the real input-method process on macOS peaks at about **91 MiB** while typing (Activity Monitor `phys_footprint` about **28 MiB**) and **78 MiB** RSS 100 seconds after typing stops (`phys_footprint` **12–19 MiB**; default memory-first mode, measured in a macOS VM on Apple silicon). In a separate run of about 5.3 hours of continuous typing, under other conditions, `phys_footprint` peaks at **60.6 MiB** (v1.4.0). On Windows (v1.4.0) the background process has a working set of about **20 MiB** right after typing (about **23 MiB** private commit) and about **12 MiB** of private commit after typing stops. On Linux (v1.4.0) the engine process RSS has a median of about **29 MiB** while typing and **18 MiB** after it stops (both measured in x64 VMs). `dev302` whole-sentence accuracy is **97.4%** (Chat) / **97.4%** (Formal). Counting the engine alone on an Apple M6, the p95 per key is **0.62 ms** until the composition updates and **1.03 ms** until the display stops changing (v1.4.0, `dev302`, Chat). Full methodology and benchmark tables live at [bopomola.dev/how#memory](https://bopomola.dev/how#memory) and [bopomola.dev/benchmark](https://bopomola.dev/benchmark).

### Memory Breakdown (v1.4.0)

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/images/memory-breakdown-dark.png">
    <source media="(prefers-color-scheme: light)" srcset="docs/images/memory-breakdown-light.png">
    <img src="docs/images/memory-breakdown-light.png" alt="BopoMola memory breakdown across the macOS core engine and platform shell right after typing and 100 s after typing stops, plus Windows and Linux memory figures" width="840">
  </picture>
</p>

v1.4.0 defaults to memory-first mode: model and lexicon files are read a section at a time as needed instead of being kept in memory whole. BopoMola's memory falls into two parts. The **core engine** turns Bopomofo into text and is the same Rust code on all three platforms. The **UI and platform shell** receives keys and draws the candidate window, and is written separately for each platform. The table shows the `phys_footprint` (Activity Monitor's Memory column) of the input-method process on macOS with default settings.

| Part | Contents | Right after typing (MiB) | 100 s after typing stops (MiB) |
|---|---|---:|---:|
| **Core engine** | Lexicon and packs, language models and prediction index, TinyLM rerank buffers | `16.5` | `4.1` |
| **UI and platform shell** | AppKit and the input-method framework, font caches, Swift runtime; the candidate window was already closed when this was measured | `11.3` | `11.0` |
| **Whole input-method process** | Both parts | **`27.8`** | **`15.1`** |

The settings window is a separate program on every platform and runs only while settings are open, so it is not part of the input-method process. Each platform keeps its UI in a different place, and the Windows background-process and Linux engine-process figures exclude the candidate window:

| Platform | Where the core engine runs | What draws the candidate window |
|---|---|---|
| macOS | The input-method process | The same process (AppKit) |
| Windows | The background process `shanjie-host.exe`, one per signed-in user | The text service (TSF), using Direct2D inside the App you are typing in; its memory counts toward that App |
| Linux | The engine process | The desktop's IBus panel, or fcitx5 |

#### Inside the core engine

The `phys_footprint` added at each loading stage: `16.5 MiB` in total; under the same setup v1.3.2 is `21.3 MiB`. The "Speed first" setting (macOS and Windows) keeps the files in memory and uses more. Charts and full conditions are at [bopomola.dev/how#memory](https://bopomola.dev/how#memory).

| Stage | Contents | Added (MiB) | Share |
|---|---|---:|---:|
| Process baseline | Before the engine is built | `1.5` | `9.1%` |
| Engine and packs | Building the engine with the default 4 packs | `1.0` | `6.1%` |
| Language models | Loading the bigram and trigram models, word classes and smoothing tables, and the prediction index, and building the reading table | `1.3` | `7.9%` |
| TinyLM | Loading the small model and applying settings (weights are read during inference) | `0.4` | `2.4%` |
| After typing | Added after typing five chat sentences, reranks included | `12.3` | `74.5%` |
| **Total** | Right after typing | **`16.5`** | `100%` |

### Performance & Efficiency Benchmarks

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/images/perf-aa-dark.png">
    <source media="(prefers-color-scheme: light)" srcset="docs/images/perf-aa-light.png">
    <img src="docs/images/perf-aa-light.png" alt="BopoMola performance and memory benchmarks, including the 5.3-hour Project Key fair-eval peak memory and three-condition accuracy/CER run plus Apple M6 engine p95 latency" width="840">
  </picture>
</p>

Full measurement conditions, version comparisons, and startup load trade-offs are documented at [bopomola.dev/benchmark](https://bopomola.dev/benchmark) and [bopomola.dev/how#memory](https://bopomola.dev/how#memory).

---

## Features

| Area | What BopoMola provides |
|---|---|
| **Keyboard & Punctuation** | Standard and Eten Bopomofo layouts, Double Pinyin (built-in Microsoft and GB/T schemes; custom schemes can be imported, such as Rime's public [Xiaohe scheme file](https://raw.githubusercontent.com/rime/rime-double-pinyin/master/double_pinyin_flypy.schema.yaml)), and toneless continuous Hanyu Pinyin (abbreviations, typo tolerance, apostrophe separator); Microsoft Bopomofo key habits option on Windows; optional Wheat Bopomofo (`小麥注音`) punctuation layout; customizable half-width symbol keys; a choice of what `` ` `` does in Bopomofo layouts (a middle dot, full width for the next key, or a two-level special symbol menu; see the [key spec](docs/spec/keys-and-composition.md#412-按鍵習慣-2新酷音key_scheme--2)); a non-activating 2D floating punctuation pad on Windows (`Ctrl+Alt+,` in Chinese mode) that types each symbol with the matching key; four key groups that can be set apart from the key scheme on Windows and Linux ([key spec](docs/spec/keys-and-composition.md#415-按鍵習慣的細項)); `Option` + symbol full-width characters and Chinese punctuation on macOS; and an optional macOS "full-width punctuation with Ctrl" (`用 Ctrl 打全形標點`, off by default: `Ctrl` + `,` `.` `;` `'` `[` `]` and `Ctrl+Shift` + `1` `/` `;` `[` `]` type full-width marks, as in the Windows Microsoft Bopomofo key scheme; see the [key spec](docs/spec/keys-and-composition.md#411-按鍵習慣-1-的-m-規則)); the macOS Space key (`空白鍵`) can commit with a trailing space at the end of the text or insert a space in the composition, with ↓ choosing words (default: Space chooses words as before; [key spec](docs/spec/keys-and-composition.md#414-空白鍵set_space_behavior三種按鍵習慣共用)) |
| **macOS Composition Editing** | In Standard and Eten Bopomofo, Double Pinyin, and Hanyu Pinyin, `Option+Delete` removes the unfinished input or previous word from the composition. When the composition is empty, the app handles the key. |
| **Decoding** | Per-keystroke whole-sentence decoding with pronunciation priors, and tone-sandhi and colloquial reading support |
| **Semantic Reranking** | Background ~30.57M-parameter character LM (`SJ-SR-11-31M`) reranking the top 8 candidates with selectable strength: Conservative, Standard, Aggressive, or Off |
| **Prediction & Fuzzy Input** | Live next-word and multi-syllable prediction (`Tab` to enter, `↓` to expand); optional omit-finals prediction (initials-only or toneless); optional fuzzy pairs (`ㄣ`/`ㄥ`, `ㄓ`/`ㄗ`, `ㄔ`/`ㄘ`, `ㄕ`/`ㄙ`), adjacent-key tolerance on Standard layout, and single-symbol typo recovery |
| **Mixed English** | Inline English without switching input modes (`Shift`-started words with completions and automatic detection when keys cannot form Bopomofo), canonical casing for 200+ brands and acronyms, 82 EN–ZH hybrid terms (84 readings, `K書`, `CP值`), optional single-`Shift` toggle (left, right, or both on macOS, Windows, and Linux), optional auto-spacing, an optional lower-case first letter for words started with `Shift`, and an optional "show raw keys for unfinished syllables" on all three platforms (`未完成音節顯示原始按鍵`, off by default, Standard layout with omit-finals off; see the [mixing spec](docs/spec/english-mixed.md#17-未完成音節顯示原始按鍵)) |
| **Bopomofo after English** | In mixed mode on the Standard layout, type `hellosu3cl3` for `hello你好` without a separator. At the start of a composition, `10` previews ㄅㄢ. Press Space for 班, `4` for 辦, or Enter for the number `10`. See the [mixing rules](docs/spec/english-mixed.md#431-英文單字直接接注音). |
| **Medial typed late** | On the Standard layout with the key reversal guard enabled, if `20` shows ㄉㄢ, typing `j` fills in ㄨ. Both `20j` and `2j0` then show ㄉㄨㄢ. Press Space for 端, `3` for 短, or `4` for 段. The rule leaves visible digits alone. |
| **Lexicon & Domain Packs** | Built-in domain packs (Anime & Games, Tech & AI, Beauty & Skincare, Memes & Streaming, Classic Quotes, Medical & Drug Names, Legal & Regulations, Astrology & Divination, Anime Meme Quotes—the last five off by default) and an 8,861-entry proper-noun layer |
| **Candidate Window & Memory** | Horizontal or vertical candidate window, light/dark appearance (plus Liquid Glass depth on macOS), per-context correction memory, 2–4 character word learning, `⌘⌫` (macOS) to forget an entry, and an optional "pick from the right of the cursor" on macOS and Windows under the Mac key scheme (`從游標右側選字`, off by default: Space and `↓` list candidates starting at the character after the cursor, as `↓` does in the Windows Microsoft Bopomofo key scheme; see the [key spec](docs/spec/keys-and-composition.md#61-候選範圍與排序)) |
| **Simplified Chinese Output** | Optional toggle (`簡體中文輸出`, off by default): macOS via the input menu, Settings, or `⌃⌘G`; Windows and Linux via `Ctrl+Alt+G` or Settings (the Windows taskbar icon shows `簡` while it is on). Composition and candidates remain Traditional; committed text is converted to Simplified using OpenCC `t2s` phrase and character tables |
| **Prediction Row** | Live suggestions for what you are likely to type next; after picking a word from the row it predicts the next one, so `Tab` can keep picking (Standard and ETen layouts) |
| **Your Own Words & Selection Keys** | From v1.4.0, hold `Shift` and use `←` `→` to mark 2 to 8 characters in the composition, then press `Enter` to add them to your own words (on by default under the Windows Microsoft Bopomofo key scheme, off by default on macOS and Linux; Standard and Eten layouts); search, remove, or clear them in Settings ([user words spec](docs/spec/user-words.md)). A setting lets `A S D F G H J K L` pick candidates as well (default: number keys only) |
| **Commit & Memory Settings** | On all three platforms: "Shift + Enter only confirms composition" (off by default: commit without an extra newline) and the Space key behaviour (pick candidates / commit with a trailing space at the end of a sentence / insert a space). macOS and Windows also have "Speed first" (off by default: lexicon and model files are read only when used, so less memory stays resident; when on they stay in memory; both modes pick the same candidates) |
| **Signing, Notarization & Privacy** | Decoding, prediction, and selection memory stay on-device (disabled in password fields); macOS app and installer are Developer ID-signed and Apple-notarized, Windows installers and binaries carry Authenticode signatures, and Linux repositories and release checksums are signed with an Ed25519 GPG signing subkey (certified by an offline primary key); all three platforms share one core engine |

---

## Installation

### macOS

Requires **macOS 14 (Sonoma) or later** on **Apple Silicon**. Choose one installation method below and do not mix them. Full installation, switching, and uninstall steps are at [bopomola.dev/install](https://bopomola.dev/install).

> **Signed & notarized:** Both `善解輸入法.app` and `安裝善解輸入法.app` are signed with Apple Developer ID Application (Hardened Runtime), Apple-notarized, and stapled, passing macOS Gatekeeper; built-in Sparkle updates verify the EdDSA signature before installing.

**Installer (recommended)**: Download `bopomola-<version>-macos-installer.zip` (`bopomola-installer-<version>.zip` for v1.0.0, `shanjie-installer-<version>.zip` for v0.9.1 and earlier) from [GitHub Releases](https://github.com/Nanako0129/BopoMola/releases/latest), unzip it, and open **安裝善解輸入法** (BopoMola Installer). The welcome screen offers two installation scopes:

- **This Mac** (`/Library/Input Methods`): available to every account on the Mac and stays active when an app enables Secure Input (password managers, Terminal secure keyboard entry); prompts for an administrator password on install and update.
- **Only my account** (`~/Library/Input Methods`): installs without a password and updates in one click; macOS pauses user-scoped input methods while Secure Input is active.

**Homebrew** (current user account only):

```sh
brew install --cask nanako0129/tap/bopomola
"$HOME/Library/Input Methods/善解輸入法.app/Contents/Helpers/善解輸入法"
```

The second command registers and enables BopoMola: when macOS asks whether to allow "善解輸入法" to enable it, click **Allow**. If it exits with code `3` and BopoMola is still not in the input menu, open **System Settings → Keyboard → Input Sources**, click **+**, select **善解輸入法** under **Traditional Chinese**, and click **Add**.

**Manual** (current user account only): Download `bopomola-<version>-macos.zip` (`bopomola-<version>.zip` for v1.0.0, `shanjie-<version>.zip` for v0.9.1 and earlier) from Releases, unzip it in Finder, and run `scripts/install-ime.sh <path to extracted 善解輸入法.app>` from the repository root.

After installing, select **善解輸入法** from the menu bar input menu and open **善解設定…** (Settings) from the same menu. Built-in Sparkle updates are available under **Settings → About** and the input menu; when enabled, BopoMola checks GitHub at most once per day and verifies the EdDSA signature before installing.

### Windows

Supports **Windows 10 22H2** and **Windows 11** (64-bit, **x64** and **ARM64**; both installers include 32-bit WOW64 support for 32-bit desktop apps on 64-bit Windows, and the ARM64 installer also covers x64 apps emulated on ARM64, while 32-bit Windows OS is unsupported). Installation requires administrator privileges and installs BopoMola for all users on the machine. **Systems with UAC disabled are not supported.**

> **Signed installers:** From v1.3.0 the installers, MSI packages, and program files carry Authenticode signatures; the UAC prompt shows the verified publisher **Open Source Developer Tsung-Han Tsai**. Check the `.sha256` file on the release page before installing (`Get-FileHash .\<installer-file> -Algorithm SHA256` in PowerShell).

- **x64**: Download `bopomola-<version>-x64-setup.exe` from [GitHub Releases](https://github.com/Nanako0129/BopoMola/releases/latest) and run it. For bulk deployment, use `bopomola-<version>-x64.msi` with `msiexec /i bopomola-<version>-x64.msi /qn`.
- **ARM64**: Download `bopomola-<version>-arm64-setup.exe` from the same page and run it. For bulk deployment, use `bopomola-<version>-arm64.msi` with `msiexec /i bopomola-<version>-arm64.msi /qn`. On an ARM64 PC use the `arm64` files: the x64 installer shows a notice on ARM64 and exits.
- **Using & updating**: Press `Win + Space` to select **善解輸入法 (BopoMola)**. Left-click the taskbar **解 / 英** icon to toggle Chinese/English, right-click for quick switches and settings, or open **善解輸入法設定** from the Start menu. Updating on Windows is manual by running a newer installer; settings and selection memory are preserved. Full Windows guide: [bopomola.dev/install#windows](https://bopomola.dev/install#windows).

### Linux

Supports **Ubuntu 22.04 / 24.04 / 26.04**, **Debian 12 / 13**, **Fedora 44 / 45**, and **Arch Linux** (`x86_64` and `arm64`/`aarch64`), with both **IBus** (GNOME) and **fcitx5** (KDE Plasma, etc.) frontends. Official APT, DNF, and pacman repositories are hosted at [pkg.bopomola.dev](https://pkg.bopomola.dev) and signed with an offline Ed25519 primary key whose fingerprint is `4B8BB98026FF13EF7843713890B6CBC9051F9E24`. Full Linux guide: [bopomola.dev/install#linux](https://bopomola.dev/install#linux).

**Ubuntu / Debian (official APT repository)**:

```sh
# 1. Download the signing key to a temp file, verify primary fingerprint 4B8BB98026FF13EF7843713890B6CBC9051F9E24, then install
tmp="$(mktemp)"
curl -fsSL https://pkg.bopomola.dev/gpg.asc -o "$tmp" &&
  gpg --show-keys --with-fingerprint "$tmp" &&
  keys="$(gpg --batch --show-keys --with-colons --with-fingerprint "$tmp")" &&
  printf '%s\n' "$keys" | awk -F: '$1=="sec"||$1=="ssb"{bad=1} $1=="pub"{p++; want=1} $1=="fpr"&&want{f=$10; want=0} END{exit !(p==1 && !bad && f=="4B8BB98026FF13EF7843713890B6CBC9051F9E24")}' &&
  sudo install -D -m 0644 "$tmp" /usr/share/keyrings/bopomola.asc
rm -f "$tmp"

# 2. Add the deb822 repository source
cat <<EOF | sudo tee /etc/apt/sources.list.d/bopomola.sources >/dev/null
Types: deb
URIs: https://pkg.bopomola.dev/apt
Suites: $(. /etc/os-release && echo "$VERSION_CODENAME")
Components: main
By-Hash: force
Signed-By: /usr/share/keyrings/bopomola.asc
EOF

# 3. Install (also install bopomola-fcitx5 for fcitx5)
sudo apt update && sudo apt install bopomola-engine bopomola-settings
# sudo apt install bopomola-fcitx5
```

Upgrade with `sudo apt update && sudo apt upgrade`. Uninstall (removes packages, repository config, keyring, and user data; honors only absolute XDG paths and falls back to `~/.config`, `~/.local/share`, and `~/.cache` otherwise):

```sh
sudo apt purge 'bopomola-*'
sudo rm -f /etc/apt/sources.list.d/bopomola.sources /usr/share/keyrings/bopomola.asc
case "${XDG_CONFIG_HOME:-}" in /*) c="$XDG_CONFIG_HOME" ;; *) c="$HOME/.config" ;; esac
case "${XDG_DATA_HOME:-}" in /*) d="$XDG_DATA_HOME" ;; *) d="$HOME/.local/share" ;; esac
case "${XDG_CACHE_HOME:-}" in /*) k="$XDG_CACHE_HOME" ;; *) k="$HOME/.cache" ;; esac
for p in "$c" "$d" "$k"; do case "$p" in /*) rm -rf "$p/bopomola" ;; esac; done
```

**Fedora 44 / 45 (official DNF repository)**:

```sh
# 1. Download the signing key to a temp file, verify primary fingerprint 4B8BB98026FF13EF7843713890B6CBC9051F9E24, then install
tmp="$(mktemp)"
curl -fsSL https://pkg.bopomola.dev/gpg.asc -o "$tmp" &&
  gpg --show-keys --with-fingerprint "$tmp" &&
  keys="$(gpg --batch --show-keys --with-colons --with-fingerprint "$tmp")" &&
  printf '%s\n' "$keys" | awk -F: '$1=="sec"||$1=="ssb"{bad=1} $1=="pub"{p++; want=1} $1=="fpr"&&want{f=$10; want=0} END{exit !(p==1 && !bad && f=="4B8BB98026FF13EF7843713890B6CBC9051F9E24")}' &&
  sudo install -D -m 0644 "$tmp" /etc/pki/rpm-gpg/RPM-GPG-KEY-bopomola
rm -f "$tmp"

# 2. Add the repository with local-only key pinning and package + metadata signature checks
sudo tee /etc/yum.repos.d/bopomola.repo >/dev/null <<'EOF'
[bopomola]
name=BopoMola
baseurl=https://pkg.bopomola.dev/rpm/fedora/$releasever/$basearch/
enabled=1
gpgcheck=1
repo_gpgcheck=1
gpgkey=file:///etc/pki/rpm-gpg/RPM-GPG-KEY-bopomola
EOF

# 3. Install (also install bopomola-fcitx5 for fcitx5)
sudo dnf install bopomola-engine bopomola-settings
# sudo dnf install bopomola-fcitx5
```

Upgrade with `sudo dnf upgrade`. Uninstall (removes packages, repository config, keyring, and user data; honors only absolute XDG paths and falls back to `~/.config`, `~/.local/share`, and `~/.cache` otherwise):

```sh
sudo dnf remove 'bopomola-*'
sudo rm -f /etc/yum.repos.d/bopomola.repo /etc/pki/rpm-gpg/RPM-GPG-KEY-bopomola
case "${XDG_CONFIG_HOME:-}" in /*) c="$XDG_CONFIG_HOME" ;; *) c="$HOME/.config" ;; esac
case "${XDG_DATA_HOME:-}" in /*) d="$XDG_DATA_HOME" ;; *) d="$HOME/.local/share" ;; esac
case "${XDG_CACHE_HOME:-}" in /*) k="$XDG_CACHE_HOME" ;; *) k="$HOME/.cache" ;; esac
for p in "$c" "$d" "$k"; do case "$p" in /*) rm -rf "$p/bopomola" ;; esac; done
```

**Arch Linux (official pacman repository)**:

```sh
# 1. Download the signing key to a temp file, verify primary fingerprint 4B8BB98026FF13EF7843713890B6CBC9051F9E24, then locally sign it in pacman's keyring
tmp="$(mktemp)"
curl -fsSL https://pkg.bopomola.dev/gpg.asc -o "$tmp" &&
  gpg --show-keys --with-fingerprint "$tmp" &&
  keys="$(gpg --batch --show-keys --with-colons --with-fingerprint "$tmp")" &&
  printf '%s\n' "$keys" | awk -F: '$1=="sec"||$1=="ssb"{bad=1} $1=="pub"{p++; want=1} $1=="fpr"&&want{f=$10; want=0} END{exit !(p==1 && !bad && f=="4B8BB98026FF13EF7843713890B6CBC9051F9E24")}' &&
  sudo pacman-key --add "$tmp" &&
  sudo pacman-key --lsign-key 4B8BB98026FF13EF7843713890B6CBC9051F9E24
rm -f "$tmp"

# 2. Add the official repository with required package and database signature verification
sudo tee -a /etc/pacman.conf >/dev/null <<'EOF'

[bopomola]
SigLevel = Required DatabaseRequired
Server = https://pkg.bopomola.dev/arch/$arch
EOF

# 3. Install (also install bopomola-fcitx5 for fcitx5)
sudo pacman -Syu bopomola-engine bopomola-settings
# sudo pacman -S bopomola-fcitx5
```

Official AUR split packaging (`bopomola-bin`) is verified in CI but temporarily paused while `aur.archlinux.org` has new account registration closed; use the official signed `[bopomola]` pacman repository above in the meantime.

**Manual download & first use**: Release tarballs (`bopomola-<version>-linux-<distro>-<arch>.tar.gz`), shared `bopomola-data` packages (`.deb`, `.noarch.rpm`, or `-any.pkg.tar.zst`), and `bopomola-linux-<version>-SHA256SUMS{,.asc}` are also published on [GitHub Releases](https://github.com/Nanako0129/BopoMola/releases/latest) and can be verified with the same public key. After installing, log out and back in (or run `ibus restart`), add BopoMola in GNOME **Settings → Keyboard → Input Sources** or fcitx5 configuration, and open BopoMola Settings (`善解設定`) from the app launcher or `/usr/libexec/bopomola/bopomola-settings` (`/usr/lib/bopomola/bopomola-settings` on Arch Linux).

---

## Official Distribution Channels

Official builds are distributed only through:

- This GitHub repository's [Releases](https://github.com/Nanako0129/BopoMola/releases/latest)
- Official Linux APT/DNF/pacman repository at [pkg.bopomola.dev](https://pkg.bopomola.dev)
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

BopoMola's lexicon, models, and published specifications are open for other Bopomofo input methods to reuse. These projects use or can load BopoMola's lexicon and models, draw on its published model design and specifications, or collaborate on corpus and evaluation methodology; each is maintained independently by its author:

| Project | Description |
|---|---|
| [FeatherKey (輕羽注音)](https://github.com/tavricccc/featherkey) | Windows Bopomofo IME built on BopoMola's input core, lexicon, and models; please report issues in that repository |
| [vChewing (唯音輸入法)](https://github.com/vChewing/vChewing-macOS) | Does not bundle BopoMola data, but can load a BopoMola dictionary built specifically in vChewing's own dictionary build format (see the next section). |
| [Project Key](https://github.com/KoukeNeko/Project-Key) | Open-source Bopomofo IME whose models, lexicon, and code are trained and written independently of BopoMola; its neural reranker architecture and sizes, binary header naming, Traditional/Simplified guard test sentences, and other designs draw on BopoMola's published specifications. Technical comparison (Chinese): [bopomola.dev/project-key](https://bopomola.dev/project-key) |
| [pinyin-ime-tw](https://github.com/alstonhsiao/pinyin-ime-tw) | Community reference fork (archived): prototype adding Traditional Hanyu Pinyin and Simplified output mode on top of BopoMola; since v1.2.0 ships built-in Traditional Hanyu Pinyin, the author has archived the fork and directs users to official BopoMola releases |
| [ChiaKey](https://github.com/chiakich/ChiaKey) | Open-source Bopomofo IME with an independently built engine, lexicon, and statistical model; collaborated with BopoMola on corpus methodology and evaluation practices for v2.0 |

## For vChewing Users

vChewing can load [`vchewing-dict-2`](https://github.com/Nanako0129/BopoMola/releases/tag/vchewing-dict-2), a dictionary exported from BopoMola's lexicon and models using vChewing's 5.1.0 third-party build specification (its Traditional column preserves BopoMola's own orthography without `ChtOrthographySpec.md` adjustments; see the Release notes). It supports both Traditional and Simplified modes and is meant for vChewing 5.1.2 to 5.1.4 (5.1.3 recommended; 5.1.1 is only recommended on Apple Silicon Macs, and the earlier Traditional-only `vchewing-dict-1` has been retired). With anything newer, we suggest vChewing 5.2.3 or later and its built-in dictionary: `vchewing-dict-2` was more accurate than the built-in dictionary of 5.1.4 on all five evaluation sets, but the one in 5.2.3 beats it on four of the five (see the [benchmark page](https://bopomola.dev/benchmark#ime-acc)). Background on the collaboration and loading instructions are documented in [issue #143](https://github.com/Nanako0129/BopoMola/issues/143).

---

## Documentation, Licensing & Contributing

| Topic | Links & Paths |
|---|---|
| Website & Online Try | [bopomola.dev](https://bopomola.dev) (overview, installation, user guide, FAQ) and [bopomola.dev/try](https://bopomola.dev/try) |
| Architecture, Models & Benchmarks | [bopomola.dev/how](https://bopomola.dev/how) and [bopomola.dev/benchmark](https://bopomola.dev/benchmark) |
| Release History & Known Issues | [bopomola.dev/updates](https://bopomola.dev/updates) and [`docs/releases/`](docs/releases/) |
| Specifications & Contributing | [`docs/spec/`](docs/spec/) and [`CONTRIBUTING.md`](CONTRIBUTING.md) (development setup and reporting misselected characters) |
| Licenses | Code: Apache-2.0 ([`LICENSE`](LICENSE)); bundled Sparkle updater (macOS): MIT ([`LICENSES/Sparkle-MIT.txt`](LICENSES/Sparkle-MIT.txt), including third-party notices); lexicon and model data sources: [`LICENSES/data.md`](LICENSES/data.md) and [bopomola.dev/licenses](https://bopomola.dev/licenses) |
| Community Pack Acknowledgements | **Anime Meme Quotes Pack (off by default)**: MyGO!!!!! / Ave Mujica candidate quote discovery referenced [miyago9267/mygo-searcher](https://github.com/miyago9267/mygo-searcher) by [@miyago9267](https://github.com/miyago9267) (used strictly as a non-copied discovery clue; no upstream data files were copied, and every 2–10 character clause was independently verified against public dialogue); SpongeBob quote candidates were contributed by the community |
| Cloud Compute Acknowledgements | Model training, evaluation, and cross-platform test builds also benefited from free cloud credit programs from AWS, Google Cloud, and Nirvana Labs |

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

## Cloud Compute Acknowledgements

Model training, evaluation runs, and cross-platform test builds benefited from free cloud credit programs provided by:

- **Amazon Web Services (AWS)**
- **Google Cloud**
- **Nirvana Labs**

---

## Sponsor

BopoMola is an independent, free open-source project developed in spare time. Sponsorship helps cover cloud compute for model training, testing and release infrastructure, and ongoing work on selection accuracy.

[![Support BopoMola on Patreon](https://img.shields.io/badge/Support_on_Patreon-FF424D?style=for-the-badge&logo=patreon&logoColor=white)](https://www.patreon.com/cw/Nanako0129/membership)
