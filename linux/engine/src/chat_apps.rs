//! The Linux built-in chat apps (LINUX-C4+C5 §2.2 item 9; docs/spec/linux.md §7.6): program names and Wayland / Flatpak app
//! IDs as fcitx5 reports them in `program()`, compared case-insensitively. In the automatic profile mode an app on this list
//! types with the chat profile, every other one with the formal profile; the settings' per-app overrides still win. The
//! Windows list (`windows/host/src/profile.rs`) holds `.exe` names only and is left as it is. Choosing the profile is all
//! this list does: it never authorises anything.

pub const CHAT_APPS: [&str; 11] = [
    "discord",
    "com.discordapp.discord",
    "org.telegram.desktop",
    "telegram-desktop",
    "signal-desktop",
    "org.signal.signal",
    "slack",
    "com.slack.slack",
    "element",
    "im.riot.riot",
    "line",
];

/// `app` (any case) is on [`CHAT_APPS`].
pub fn is_chat_app(app: &str) -> bool {
    CHAT_APPS.iter().any(|c| app.eq_ignore_ascii_case(c))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_listed_ids_match_in_any_case_and_nothing_else() {
        for app in ["discord", "com.discordapp.Discord", "org.telegram.desktop", "telegram-desktop", "signal-desktop", "org.signal.Signal", "slack", "com.slack.Slack", "element", "im.riot.Riot", "line", "LINE"] {
            assert!(is_chat_app(app), "{app}");
        }
        for app in ["kate", "firefox", "discord.exe", "org.telegram", "", "lines"] {
            assert!(!is_chat_app(app), "{app}");
        }
    }
}
