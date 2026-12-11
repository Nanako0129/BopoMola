cask "bopomola" do
  version "0.0.0"
  sha256 "0000000000000000000000000000000000000000000000000000000000000000"

  url "https://github.com/Nanako0129/BopoMola/releases/download/v#{version}/bopomola-#{version}-macos.zip"
  name "善解輸入法"
  name "BopoMola"
  desc "Zhuyin input method that converts whole sentences on the device"
  homepage "https://bopomola.dev/"

  # The input method updates itself with Sparkle (docs/spec/install-and-update.md §2.2, §3.7, §7.2–§7.4).
  # What a plain `brew upgrade` then does with this cask is to be measured;
  # naming it upgrades it (documented for auto_updates):
  # `brew upgrade --cask nanako0129/tap/bopomola`.
  auto_updates true
  depends_on arch: :arm64
  depends_on macos: :sonoma

  # The cask installs for the current account only (~/Library/Input Methods). The installer
  # app's "This Mac" option puts it in /Library/Input Methods instead
  # (docs/spec/install-and-update.md); with that copy present, a brew install adds a second
  # one, which is not blocked here.
  input_method "善解輸入法.app"

  # Upgrade and reinstall: stop the running old copy only once the new bundle is in place, so the
  # system starts the new one. Homebrew skips `uninstall signal` on upgrade, and `on_upgrade` did
  # not take effect when the installed cask was read back from its receipt (measured 2026-10-08,
  # Homebrew 7.0.7; docs/spec/install-and-update.md). The system starts the input method with no
  # arguments; `[^ ]*` keeps a command that merely names this path as an argument from matching
  # (a home directory containing a space is not matched either). An empty prefix covers a
  # system-wide /Library/Input Methods install.
  postflight_steps do
    terminate_process '^[^ ]*/Library/Input Methods/(善解輸入法|shanjie)\.app/Contents/MacOS/shanjie$',
                      match:   :full,
                      notices: ["Stopping any running copy of the input method so the new version is used"]
  end
  postflight do
    binary = cask.config.input_methoddir.join("善解輸入法.app/Contents/MacOS/shanjie").to_s
    script = <<~'BASH'
      refresh_keyboard_settings() {
        local owner cache_root cache_dir file attempt
        local settings_extension='^/System/Library/ExtensionKit/Extensions/KeyboardSettings\.appex/Contents/MacOS/KeyboardSettings( |$)'
        owner=$(id -u)
        if pkill -U "$owner" -x "System Settings" 2>/dev/null; then
          for attempt in 1 2 3 4 5 6 7 8 9 10; do
            pgrep -U "$owner" -x "System Settings" >/dev/null 2>&1 || break
            sleep 0.05
          done
        fi
        pkill -KILL -U "$owner" -f "$settings_extension" 2>/dev/null || true
        cache_root=$(getconf DARWIN_USER_CACHE_DIR 2>/dev/null) || cache_root=
        if [[ "$cache_root" == /* ]]; then
          cache_dir="${cache_root%/}/com.apple.Keyboard-Settings.extension"
          (
            [[ -d "$cache_dir" && ! -L "$cache_dir" ]] || exit 0
            cd -P -- "$cache_dir" || exit 0
            [[ "$PWD" == "$(cd -P -- "$cache_root" && pwd -P)/com.apple.Keyboard-Settings.extension" ]] || exit 0
            for file in com.apple.IntlDataCache*; do
              if [[ -f "$file" && ! -L "$file" ]]; then rm -f -- "$file" || true; fi
            done
          )
        fi
        pkill -KILL -U "$owner" -x TextInputSwitcher 2>/dev/null || true
        pkill -KILL -U "$owner" -x CursorUIViewService 2>/dev/null || true
        open 'x-apple.systempreferences:com.apple.Keyboard-Settings.extension' 2>/dev/null || true
      }

      rc=0
      "$1" install || rc=$?
      if [ "$rc" -ne 0 ] && [ "$rc" -ne 3 ]; then
        exit "$rc"
      fi
      refresh_keyboard_settings
    BASH
    system_command "/bin/bash",
                   args:         ["-c", script, "bopomola-postflight", binary],
                   env:          { "PATH" => "/usr/bin:/bin:/usr/sbin:/sbin" },
                   must_succeed: false
  end

  uninstall signal: ["TERM", "com.nyanako.inputmethod.shanjie"]

  # The learning data and preferences: unsandboxed versions keep them in the first and last paths;
  # the sandboxed version moves them into its container (docs/spec/install-and-update.md §9.2).
  zap trash: [
    "~/Library/Application Support/shanjie",
    "~/Library/Containers/com.nyanako.inputmethod.shanjie",
    "~/Library/Preferences/com.nyanako.inputmethod.shanjie.plist",
  ]

  caveats <<~EOS
    After the first install, go to System Settings > Keyboard > Input Sources >
    Edit… > + > Chinese (Traditional) / 繁體中文, choose 善解輸入法 (BopoMola), then press Add.
  EOS
end
