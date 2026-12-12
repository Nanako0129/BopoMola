//! `bopomola-settings`, the Linux settings program (docs/spec/linux.md §10; LINUX-C7 §2.1, §2.2, §2.5 item 1): one libadwaita
//! window with the pages of the macOS settings window (macos/Sources/Shanjie/SettingsWindow.swift). Every change is written at
//! once through `bopomola-settings-file` (no 套用 button); the engine reloads the file within about 2 s.
//!
//! Only APIs libadwaita 1.1 / GTK 4.6 already have (Ubuntu 22.04). This is enforced by the build, not by a list here:
//! Cargo.toml enables only the `v1_1` feature of the libadwaita crate and `v4_6` of gtk4, and those crates compile an API
//! newer than the enabled version only behind a newer feature, so using one fails to build; their system-deps metadata
//! requires libadwaita >= 1.1 and GTK >= 4.6 at link time. Row titles and subtitles are parsed as Pango markup (there is no
//! way to turn that off in 1.1), so every one is escaped ([`esc`]).
//!
//! Inputs: no command-line argument is parsed (`run_with_args` with the program name only; no `HANDLES_OPEN`), no application
//! action is exported, and no environment variable is read here (the settings file's path is `XDG_CONFIG_HOME` / `HOME`, read
//! by the shared crate). Never as root or set-uid.

use adw::prelude::*;
use bopomola_settings_file as sf;
use gtk::{gio, glib};
use shanjie_win_proto::settings::{self as ws, Settings};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

const APP_ID: &str = "dev.bopomola.Settings";
/// Labels for `Layout` 0..=3 (index is the stored `Layout` ID; layout 2 is Shuangpin).
const LAYOUT_LABELS: &[&str] = &["標準", "倚天", "雙拼", "漢語拼音"];
/// Labels for `PunctLayout` 0..=3 (index is the stored `PunctLayout` ID).
const PUNCT_LAYOUT_LABELS: &[&str] = &["macOS 注音", "小麥注音", "新酷音", "拼音／雙拼"];
/// The rows of settings the Linux engine does not use yet show this and are greyed (the value is kept).
const NEXT_VERSION: &str = "下一版提供";
/// docs/spec/linux.md §10: the installed path in the IBus component's `<setup>` and both desktop files (final path: packaging,
/// LINUX-C9a2). The test below keeps the three equal.
#[cfg(test)]
const SETUP_PATH: &str = "/usr/libexec/bopomola/bopomola-settings";
/// The model list the build ships (docs/spec/models.md §1.3), read at build time: `file  sha256  name  code` per line.
const MODELS_TSV: &str = include_str!("../../../data/models.tsv");

fn main() -> glib::ExitCode {
    if sf::running_as_root() {
        eprintln!("bopomola-settings: refusing to run as root or set-uid");
        return glib::ExitCode::FAILURE;
    }
    let app = adw::Application::builder().application_id(APP_ID).build();
    app.connect_activate(|app| match app.active_window() {
        Some(w) => w.present(),
        None => build(app),
    });
    app.run_with_args(&["bopomola-settings"])
}

/// Row titles and subtitles are markup in libadwaita 1.1.
fn esc(s: &str) -> String {
    glib::markup_escape_text(s).to_string()
}

/// What the file says now (the engine's reader); the Linux defaults when there is no file or it is refused.
fn current() -> Settings {
    sf::path().and_then(|p| sf::read_hardened(&p).ok()).map(|(t, _)| sf::parse(&t)).unwrap_or_else(|| sf::parse(""))
}

fn with_bit(mask: u32, bit: u32, on: bool) -> u32 {
    if on {
        mask | 1 << bit
    } else {
        mask & !(1 << bit)
    }
}

/// `(name, code)` of each model row; rows without four fields are skipped.
fn models(tsv: &str) -> Vec<(&str, &str)> {
    tsv.lines().filter_map(|l| {
        let f: Vec<&str> = l.split('\t').collect();
        (f.len() >= 4).then(|| (f[2], f[3]))
    }).collect()
}

type Refresh = Box<dyn Fn(&Settings)>;

struct Ctx {
    win: adw::PreferencesWindow,
    /// True while widgets are set from the file, so their handlers do not write it back.
    syncing: Cell<bool>,
    refresh: RefCell<Vec<Refresh>>,
    monitor: RefCell<Option<gio::FileMonitor>>,
}

impl Ctx {
    /// Writes one changed name over what the file holds now (LINUX-C7 §2.3 item 5); on failure says why and shows the file.
    fn save(self: &Rc<Self>, name: &str, value: u32) {
        if self.syncing.get() {
            return;
        }
        if let Err(e) = sf::write(&[(name, value)]) {
            self.win.add_toast(adw::Toast::new(e.message()));
            self.reload();
        }
    }

    fn reload(&self) {
        let s = current();
        self.syncing.set(true);
        for r in self.refresh.borrow().iter() {
            r(&s);
        }
        self.syncing.set(false);
    }

    fn on_refresh(&self, f: impl Fn(&Settings) + 'static) {
        self.refresh.borrow_mut().push(Box::new(f));
    }

    fn row(title: &str) -> adw::ActionRow {
        let row = adw::ActionRow::new();
        row.set_title(&esc(title));
        row
    }

    fn switch(self: &Rc<Self>, group: &adw::PreferencesGroup, title: &str, name: &'static str, get: fn(&Settings) -> bool) -> adw::ActionRow {
        let row = Self::row(title);
        let sw = gtk::Switch::new();
        sw.set_valign(gtk::Align::Center);
        row.add_suffix(&sw);
        row.set_activatable_widget(Some(&sw));
        let me = self.clone();
        sw.connect_active_notify(move |sw| me.save(name, u32::from(sw.is_active())));
        self.on_refresh(move |s| sw.set_active(get(s)));
        group.add(&row);
        row
    }

    /// A choice whose item index is the stored value.
    fn combo(self: &Rc<Self>, group: &adw::PreferencesGroup, title: &str, items: &[&str], name: &'static str, get: fn(&Settings) -> u8) -> adw::ComboRow {
        let row = adw::ComboRow::new();
        row.set_title(&esc(title));
        row.set_model(Some(&gtk::StringList::new(items)));
        let me = self.clone();
        row.connect_selected_notify(move |r| me.save(name, r.selected()));
        let r = row.clone();
        self.on_refresh(move |s| r.set_selected(u32::from(get(s))));
        group.add(&row);
        row
    }

    /// One bit of a mask setting; the mask is re-read from the file at the click, so only this bit changes.
    fn bit(self: &Rc<Self>, title: &str, name: &'static str, bit: u32, get: fn(&Settings) -> u32) -> adw::ActionRow {
        let row = Self::row(title);
        let cb = gtk::CheckButton::new();
        cb.set_valign(gtk::Align::Center);
        row.add_prefix(&cb);
        row.set_activatable_widget(Some(&cb));
        let me = self.clone();
        cb.connect_toggled(move |cb| {
            if !me.syncing.get() {
                me.save(name, with_bit(get(&current()), bit, cb.is_active()));
            }
        });
        self.on_refresh(move |s| cb.set_active(get(s) >> bit & 1 == 1));
        row
    }
}

/// Greys a row the Linux engine does not use yet.
fn not_yet(row: &(impl IsA<adw::ActionRow> + IsA<gtk::Widget>)) {
    row.set_subtitle(&esc(NEXT_VERSION));
    row.set_sensitive(false);
}

/// The second level (ⓘ): a flat button opening a popover with the note.
fn info(row: &impl IsA<adw::ActionRow>, note: &str) {
    let label = gtk::Label::new(Some(note));
    label.set_wrap(true);
    label.set_max_width_chars(40);
    label.set_margin_top(6);
    label.set_margin_bottom(6);
    label.set_margin_start(6);
    label.set_margin_end(6);
    let pop = gtk::Popover::new();
    pop.set_child(Some(&label));
    let b = gtk::MenuButton::new();
    b.set_icon_name("dialog-information-symbolic");
    b.set_valign(gtk::Align::Center);
    b.add_css_class("flat");
    b.set_popover(Some(&pop));
    // ponytail: a tooltip only (gtk4-rs gates `update_property` behind v4_10); what a screen reader announces is unverified.
    b.set_tooltip_text(Some("說明"));
    row.add_suffix(&b);
}

fn page(win: &adw::PreferencesWindow, title: &str, icon: &str) -> adw::PreferencesPage {
    let p = adw::PreferencesPage::new();
    p.set_title(title);
    p.set_icon_name(Some(icon));
    win.add(&p);
    p
}

fn group(page: &adw::PreferencesPage, title: &str) -> adw::PreferencesGroup {
    let g = adw::PreferencesGroup::new();
    g.set_title(title);
    page.add(&g);
    g
}

fn build(app: &adw::Application) {
    let win = adw::PreferencesWindow::new();
    win.set_application(Some(app));
    win.set_title(Some("善解設定"));
    win.set_search_enabled(false);
    let cx = Rc::new(Ctx { win: win.clone(), syncing: Cell::new(false), refresh: RefCell::new(Vec::new()), monitor: RefCell::new(None) });

    // 一般
    let p = page(&win, "一般", "preferences-system-symbolic");
    let g = group(&p, "鍵盤");
    cx.combo(&g, "按鍵習慣", &["Mac", "微軟注音", "新酷音"], ws::VAL_KEY_SCHEME, |s| s.key_scheme);
    cx.combo(&g, "鍵盤排列", LAYOUT_LABELS, ws::VAL_LAYOUT, |s| s.layout);
    let r = cx.combo(&g, "標點排列", PUNCT_LAYOUT_LABELS, ws::VAL_PUNCT_LAYOUT, |s| s.punct_layout);
    info(&r, "拼音／雙拼僅於雙拼與漢語拼音生效（微軟注音習慣除外）；注音排列下依按鍵習慣自動套用 macOS 注音或新酷音標點。");
    let r = cx.switch(&g, "部分符號使用半形", ws::VAL_HALF_PUNCT, |s| s.half_punct);
    info(&r, "開啟後，下方勾選的符號鍵一律直接送出半形（中英混打關著也有效）；原本的全形仍可按 ↓ 選取。");
    let exp = adw::ExpanderRow::new();
    exp.set_title(&esc("自訂半形符號"));
    for &(bit, label) in ws::HALF_PUNCT_ITEMS.iter() {
        exp.add_row(&cx.bit(label, ws::VAL_HALF_PUNCT_MASK, u32::from(bit), |s| s.half_punct_mask));
    }
    let reset = Ctx::row("倚天排列下 '、= 為注音鍵，維持注音。");
    let b = gtk::Button::with_label("回復預設勾選");
    b.set_valign(gtk::Align::Center);
    reset.add_suffix(&b);
    let me = cx.clone();
    b.connect_clicked(move |_| {
        me.save(ws::VAL_HALF_PUNCT_MASK, ws::HALF_PUNCT_DEFAULT_MASK);
        me.reload();
    });
    exp.add_row(&reset);
    g.add(&exp);
    let g = group(&p, "聊天／書面");
    let r = cx.combo(&g, "切換方式", &["依 App 自動", "一律聊天", "一律書面"], ws::VAL_PROFILE_MODE, |s| s.profile_mode);
    // Linux: no app identity (docs/spec/linux.md §5), so auto resolves to formal (windows/host/src/profile.rs).
    info(&r, "Linux 版認不出是哪個 App，「依 App 自動」一律用書面設定。");

    // 選字
    let p = page(&win, "選字", "input-keyboard-symbolic");
    let g = group(&p, "選字");
    not_yet(&cx.switch(&g, "即時預測", ws::VAL_PREDICTION, |s| s.prediction));
    not_yet(&cx.switch(&g, "可省略韻母", ws::VAL_ABBREVIATION, |s| s.abbreviation));
    let r = cx.switch(&g, "中英混打（實驗）", ws::VAL_ENGLISH, |s| s.english);
    info(&r, "打英文不用切換輸入法：打的字不可能是注音時直接變成英文，留在組字區；按空白才發現音節不存在（例如 so）也一樣，那一種要用 Backspace 修，不能按 Esc 變回注音；數字列的鍵也會打出數字（例如 2026年、3.14）。");
    let r = cx.switch(&g, "快打時鍵序顛倒不當英文", ws::VAL_ENGLISH_REVERSAL_GUARD, |s| s.english_reversal_guard);
    info(&r, "快打時，同一個字的注音鍵先後顛倒（例如 ㄍㄜˋ 打成 ㄜㄍˋ）照注音處理，不會變成英文。關掉而且「依按鍵順序判斷英文」開著時，ls、mv 這類字不用按 Shift，但快打容易誤觸。");
    let r = cx.switch(&g, "依按鍵順序判斷英文", ws::VAL_ENGLISH_KEY_ORDER, |s| s.english_key_order);
    info(&r, "打了聲調鍵才發現音節不存在時，整段變成英文（馬上按 Esc 變回注音）；「快打時鍵序顛倒不當英文」關著時，注音鍵沒照順序也會變成英文。");
    let r = cx.switch(&g, "重複打同一個位置算英文", ws::VAL_ENGLISH_OVERWRITE, |s| s.english_overwrite);
    info(&r, "ok、rust、gta6 這類字要靠它。開了之後，用重打同一個位置來改錯的注音也會變成英文（馬上按 Esc 變回注音）。");
    let r = cx.switch(&g, "單按 Shift 切換中英", ws::VAL_SHIFT_TOGGLE, |s| s.shift_toggle);
    info(&r, "fcitx5 只認右邊的 Shift；GNOME 上中英提示顯示在頂列。");
    not_yet(&r);
    not_yet(&cx.combo(&g, "用哪一側的 Shift", &["左右都可", "只有右邊", "只有左邊"], ws::VAL_SHIFT_SIDE, |s| s.shift_side));
    not_yet(&cx.switch(&g, "中英文之間自動加空格", ws::VAL_CJK_SPACING, |s| s.cjk_spacing));
    cx.switch(&g, "避免把敏感字詞排在前面", ws::VAL_DEMOTE_SENSITIVE, |s| s.demote_sensitive);
    cx.switch(&g, "語意校正", ws::VAL_RERANK, |s| s.rerank);
    cx.combo(&g, "強度", &["保守", "標準", "積極"], ws::VAL_RERANK_LEVEL, |s| s.rerank_level);
    let g = group(&p, "詞包");
    cx.switch(&g, "動漫與遊戲詞", ws::VAL_PACK_ACG, |s| s.pack_acg);
    cx.switch(&g, "經典台詞", ws::VAL_PACK_QUOTES, |s| s.pack_quotes);
    cx.switch(&g, "資訊與 AI 詞", ws::VAL_PACK_IT, |s| s.pack_it);
    cx.switch(&g, "美妝與保養詞", ws::VAL_PACK_BEAUTY, |s| s.pack_beauty);
    cx.switch(&g, "迷因與實況用語", ws::VAL_PACK_MEME, |s| s.pack_meme);
    let g = group(&p, "模糊輸入");
    for (bit, title) in ["ㄣ／ㄥ", "ㄓ／ㄗ", "ㄔ／ㄘ", "ㄕ／ㄙ"].into_iter().enumerate() {
        g.add(&cx.bit(title, ws::VAL_FUZZY_FLAGS, bit as u32, |s| s.fuzzy_flags));
    }
    let r = cx.bit("鄰鍵打錯", ws::VAL_FUZZY_FLAGS, 4, |s| s.fuzzy_flags);
    info(&r, "鄰鍵打錯：打出詞庫沒有的讀音時，改用鍵盤上左右相鄰的鍵來猜；只適用標準鍵盤排列。開著時 go、cp、cup 這類字會被收成中文，不會變英文；要英文就按住 Shift 打，或把這個關掉。");
    g.add(&r);
    let r = cx.bit("單一注音打錯", ws::VAL_FUZZY_FLAGS, 5, |s| s.fuzzy_flags);
    info(&r, "單一注音打錯：打出詞庫沒有的讀音時，把聲母、介音或韻母換一個符號來猜（標準與倚天排列皆適用）。單獨開著時，多鍵小寫英文（如 line、steam）維持英文，部分簡短小寫英文（如 go、cp、cpu）會收成中文；同時開啟「鄰鍵打錯」時由鄰鍵規則優先；要英文可按住 Shift 打，或關閉此項。");
    g.add(&r);
    let r = cx.switch(&g, "變調與口語讀音", ws::VAL_TONE3_SANDHI, |s| s.tone3_sandhi);
    info(&r, "變調與口語讀音：照實際讀音打的變調（眨眼打 ㄓㄚˊ ㄧㄢˇ、小姐打 ㄒㄧㄠˊ ˙ㄐㄧㄝ）與口語讀音（厲害打 ㄌㄧˋ ˙ㄏㄞ、熱騰騰打 ㄖㄜˋ ㄊㄥ ㄊㄥ）也解得出來。");

    // 外觀
    let p = page(&win, "外觀", "preferences-desktop-appearance-symbolic");
    let g = group(&p, "外觀");
    cx.combo(&g, "候選窗方向", &["橫排", "直排"], ws::VAL_CANDIDATE_VERTICAL, |s| u8::from(s.candidate_vertical));

    // 選字記憶: clearing comes with the next PR (LINUX-C7 §2.4); the button is shown greyed.
    let p = page(&win, "選字記憶", "user-trash-symbolic");
    let g = group(&p, "選字記憶");
    let r = Ctx::row("清除選字記憶…");
    let b = gtk::Button::with_label("清除");
    b.set_valign(gtk::Align::Center);
    r.add_suffix(&b);
    not_yet(&r);
    g.add(&r);

    // 診斷: only the engine's switch (no Linux diagnostics viewer).
    let p = page(&win, "診斷", "utilities-system-monitor-symbolic");
    let g = group(&p, "診斷");
    cx.switch(&g, "記錄偶發問題的診斷資料", ws::VAL_DIAG_LOG, |s| s.diag_log);

    // 關於: no update check (the package manager updates Linux).
    let p = page(&win, "關於", "help-about-symbolic");
    let g = group(&p, "善解輸入法");
    let r = Ctx::row("版本");
    r.set_subtitle(&esc(option_env!("BOPOMOLA_VERSION").unwrap_or("開發版")));
    g.add(&r);
    let g = group(&p, "模型");
    for (name, code) in models(MODELS_TSV) {
        let r = Ctx::row(name);
        r.set_subtitle(&esc(code));
        g.add(&r);
    }

    // Follow the file: another window, the editor, or a failed write puts the widgets back to what the file says.
    if let Some(path) = sf::path() {
        if let Ok(m) = gio::File::for_path(&path).monitor_file(gio::FileMonitorFlags::WATCH_MOVES, gio::Cancellable::NONE) {
            let me = cx.clone();
            m.connect_changed(move |_, _, _, _| me.reload());
            cx.monitor.replace(Some(m));
        }
    }
    cx.reload();
    win.present();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bits_and_models() {
        assert_eq!(with_bit(0b100, 0, true), 0b101);
        assert_eq!(with_bit(0b101, 2, false), 0b001);
        let m = models(MODELS_TSV);
        assert!(!m.is_empty() && m.iter().all(|(n, c)| !n.is_empty() && c.starts_with("SJ-")));
        assert_eq!(models("a\tb\n\nx\ty\tz\tw\n"), vec![("z", "w")]);
    }

    #[test]
    fn every_choice_is_a_valid_value() {
        // The item index is the stored value: the last item is the largest value the writer takes.
        for (name, n) in [(ws::VAL_KEY_SCHEME, 3), (ws::VAL_LAYOUT, LAYOUT_LABELS.len() as u32), (ws::VAL_PUNCT_LAYOUT, PUNCT_LAYOUT_LABELS.len() as u32), (ws::VAL_PROFILE_MODE, 3), (ws::VAL_SHIFT_SIDE, 3), (ws::VAL_RERANK_LEVEL, 3), (ws::VAL_CANDIDATE_VERTICAL, 2)] {
            assert!(sf::valid(name, n - 1) && !sf::valid(name, n), "{name}");
        }
        assert_eq!(LAYOUT_LABELS[2], "雙拼");
        assert_eq!(PUNCT_LAYOUT_LABELS[3], "拼音／雙拼");
        for (bit, _) in ws::HALF_PUNCT_ITEMS {
            assert!(sf::valid(ws::VAL_HALF_PUNCT_MASK, 1 << bit));
        }
        assert!(sf::valid(ws::VAL_FUZZY_FLAGS, 1 << 5));
        assert!(sf::valid(ws::VAL_HALF_PUNCT_MASK, ws::HALF_PUNCT_DEFAULT_MASK));
    }

    #[test]
    fn entry_points_name_one_absolute_path() {
        // LINUX-C7 §2.5 item 1: no arguments, no field codes, no D-Bus activation.
        for desktop in [include_str!("../data/dev.bopomola.Settings.desktop"), include_str!("../data/ibus-setup-bopomola.desktop")] {
            let execs: Vec<&str> = desktop.lines().filter_map(|l| l.strip_prefix("Exec=")).collect();
            assert_eq!(execs, vec![SETUP_PATH]);
            assert!(!desktop.contains("DBusActivatable") && !desktop.contains('%'));
        }
        assert!(include_str!("../data/ibus-setup-bopomola.desktop").contains("\nNoDisplay=true\n"));
        let component = include_str!("../../engine/data/bopomola.xml.in");
        assert!(component.contains(&format!("<setup>{SETUP_PATH}</setup>")));
        assert!(!SETUP_PATH.contains(' ') && SETUP_PATH.starts_with('/'));
    }
}
