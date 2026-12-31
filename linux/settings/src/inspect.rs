//! GTK 4.6 / libadwaita 1.1 read-only homophone ranking inspector subpage (`詞彙排序查詢`,
//! docs/spec/linux.md §10.2).
//!
//! Strictly read-only: backed by `bopomola_settings_file::inspect::Inspector` (`ClientMsg::InspectReading`).
//! All dynamic text placed in `adw::ActionRow` titles/subtitles is Pango-escaped via [`esc`].
//! Uses ONLY GTK 4.6 (`v4_6`) and libadwaita 1.1 (`v1_1`) APIs.

use super::{esc, info_button, reading_keys, Ctx, SubpageKind, Subpages};
use adw::prelude::*;
use bopomola_settings_file::inspect::{text, InspectJob, InspectReply, Inspector};
use bopomola_settings_file::user_words::Env;
use gtk::{gio, glib};
use shanjie_win_proto::reading_keys::offered;
use shanjie_win_proto::settings::Settings;
use shanjie_win_proto::wipe::Zeroed;
use std::cell::RefCell;
use std::rc::Rc;

const PAGE_WIDTH: i32 = 600;
const SPACING: i32 = 12;

struct Ui {
    win: adw::PreferencesWindow,
    inspector: RefCell<Inspector>,
    settings: RefCell<Settings>,
    row: adw::ActionRow,
    page: RefCell<Option<Page>>,
    subpages: Rc<Subpages>,
}

#[derive(Clone)]
struct Page {
    waiting: gtk::Spinner,
    query: gtk::Entry,
    reading_keys: gtk::ToggleButton,
    left: gtk::Entry,
    search: gtk::Button,
    notices: gtk::Box,
    message: gtk::Label,
    scroller: gtk::ScrolledWindow,
    results: gtk::Box,
}

/// First-level row on the `選字記憶` page (`詞彙排序查詢`).
pub fn row(cx: &Ctx) -> adw::ActionRow {
    let ui = pages(&cx.win, &cx.subpages);
    let me = ui.clone();
    cx.on_refresh(move |s| {
        me.settings.replace(s.base.clone());
        me.sync_layout();
    });
    ui.row.clone()
}

fn pages(win: &adw::PreferencesWindow, subpages: &Rc<Subpages>) -> Rc<Ui> {
    let row = Ctx::row(text::ROW_TITLE);
    let open_btn = gtk::Button::with_label(text::OPEN_BTN);
    open_btn.set_valign(gtk::Align::Center);
    row.add_suffix(&open_btn);
    let ui = Rc::new(Ui {
        win: win.clone(),
        inspector: RefCell::new(Inspector::new()),
        settings: RefCell::default(),
        row,
        page: RefCell::default(),
        subpages: subpages.clone(),
    });
    let weak = Rc::downgrade(&ui);
    subpages.register(SubpageKind::Inspect, move || {
        if let Some(ui) = weak.upgrade() {
            ui.open();
        }
    });
    let me = ui.clone();
    open_btn.connect_clicked(move |_| me.open());
    ui
}

fn icon_button(icon: &str, name: &str) -> gtk::Button {
    let ui = format!(
        r#"<interface><object class="GtkButton" id="b"><property name="icon-name">{icon}</property><accessibility><property name="label">{}</property></accessibility></object></interface>"#,
        esc(name)
    );
    let b: gtk::Button = gtk::Builder::from_string(&ui).object("b").expect("icon button");
    b.set_tooltip_text(Some(name));
    b
}

fn wrapped_label() -> gtk::Label {
    let l = gtk::Label::new(None);
    l.set_use_markup(false);
    l.set_wrap(true);
    l.set_xalign(0.0);
    l
}

impl Ui {
    fn open(self: &Rc<Self>) {
        if self.page.borrow().is_some() || !self.subpages.try_open(SubpageKind::Inspect) {
            return;
        }
        let (page, root) = self.build();
        let subpages = self.subpages.clone();
        root.connect_root_notify(move |r| {
            if r.root().is_none() {
                subpages.left(SubpageKind::Inspect);
            }
        });
        self.page.replace(Some(page.clone()));
        self.sync_layout();
        self.show();
        self.win.present_subpage(&root);
        page.query.grab_focus();
    }

    fn close(self: &Rc<Self>) {
        self.inspector.borrow_mut().clear();
        self.page.replace(None);
        self.subpages.close(SubpageKind::Inspect);
        self.win.close_subpage();
    }

    fn sync_layout(&self) {
        let Some(p) = self.page.borrow().clone() else { return };
        let layout = self.settings.borrow().layout;
        let show_toggle = offered(layout);
        p.reading_keys.set_visible(show_toggle);
        let active = self.inspector.borrow().effective_reading_keys(layout);
        p.query.set_placeholder_text(Some(if active {
            text::QUERY_PLACEHOLDER_BOPOMOFO
        } else {
            text::QUERY_PLACEHOLDER
        }));
    }

    fn search(self: &Rc<Self>) {
        let Some(p) = self.page.borrow().clone() else { return };
        let q = p.query.text();
        let l = p.left.text();
        let job = self.inspector.borrow_mut().ask(&q, &l);
        self.show();
        if let Some(job) = job {
            self.run(job);
        }
    }

    fn run(self: &Rc<Self>, job: InspectJob) {
        let me = self.clone();
        let id = job.id();
        glib::MainContext::default().spawn_local(async move {
            let reply = gio::spawn_blocking(move || job.run(&Env::of_process()))
                .await
                .unwrap_or_else(|_| InspectReply::lost(id));
            let updated = me.inspector.borrow_mut().take(reply);
            if updated {
                me.show();
            }
        });
    }

    fn show(&self) {
        let Some(p) = self.page.borrow().clone() else { return };
        let ins = self.inspector.borrow();
        p.waiting.set_spinning(ins.is_asking());
        p.search.set_sensitive(!ins.is_asking());

        while let Some(child) = p.notices.first_child() {
            p.notices.remove(&child);
        }
        for notice in ins.notices() {
            let l = wrapped_label();
            l.set_text(notice);
            l.add_css_class("dim-label");
            p.notices.append(&l);
        }
        p.notices.set_visible(p.notices.first_child().is_some());

        if let Some(msg) = ins.message() {
            p.message.set_text(msg);
            p.message.set_visible(true);
        } else {
            p.message.set_text("");
            p.message.set_visible(false);
        }

        while let Some(child) = p.results.first_child() {
            p.results.remove(&child);
        }
        let groups = ins.groups();
        if groups > 0 {
            let hint = wrapped_label();
            hint.set_text(text::SCORE_HINT);
            hint.add_css_class("caption");
            hint.add_css_class("dim-label");
            p.results.append(&hint);
        }
        for g in 0..groups {
            if let Some(reading) = ins.reading(g) {
                let heading = gtk::Label::new(None);
                heading.set_use_markup(false);
                heading.set_text(&reading);
                heading.add_css_class("heading");
                heading.set_xalign(0.0);
                p.results.append(&heading);
            }
            let list = gtk::ListBox::new();
            list.add_css_class("boxed-list");
            list.set_selection_mode(gtk::SelectionMode::None);
            for r in 0..ins.rows(g) {
                let row = adw::ActionRow::new();
                let rank = ins.rank(g, r).unwrap_or(0);
                let word = ins.word(g, r);
                let title = Zeroed::new(match word.as_deref() {
                    Some(w) => format!("{rank}. {w}"),
                    None => format!("{rank}."),
                });
                let escaped_title = Zeroed::new(esc(&title));
                row.set_title(&escaped_title);
                if let Some(detail) = ins.detail(g, r) {
                    let escaped_detail = Zeroed::new(esc(&detail));
                    row.set_subtitle(&escaped_detail);
                }
                let tags = gtk::Box::new(gtk::Orientation::Horizontal, 6);
                tags.set_valign(gtk::Align::Center);
                if let Some(src) = ins.source(g, r) {
                    let lbl = gtk::Label::new(None);
                    lbl.set_use_markup(false);
                    lbl.set_text(src);
                    lbl.add_css_class("caption");
                    tags.append(&lbl);
                }
                for badge in ins.badges(g, r) {
                    let lbl = gtk::Label::new(None);
                    lbl.set_use_markup(false);
                    lbl.set_text(badge);
                    lbl.add_css_class("caption");
                    lbl.add_css_class("dim-label");
                    tags.append(&lbl);
                }
                row.add_suffix(&tags);
                list.append(&row);
            }
            p.results.append(&list);
        }
        p.scroller.set_visible(groups > 0);
    }

    fn build(self: &Rc<Self>) -> (Page, gtk::Box) {
        let query = gtk::Entry::new();
        query.set_placeholder_text(Some(text::QUERY_PLACEHOLDER));
        query.set_hexpand(true);

        let reading_keys_btn = gtk::ToggleButton::with_label(text::READING_KEYS_LABEL);
        reading_keys_btn.set_active(false);
        reading_keys_btn.set_valign(gtk::Align::Center);
        reading_keys_btn.set_tooltip_text(Some(text::READING_KEYS_TOOLTIP));
        {
            let me = self.clone();
            let q = query.clone();
            reading_keys_btn.connect_toggled(move |b| {
                me.inspector.borrow_mut().set_reading_keys(b.is_active());
                me.sync_layout();
                q.grab_focus();
            });
        }
        {
            let me = self.clone();
            reading_keys::attach_direct_bopomofo(&query, move || {
                let layout = me.settings.borrow().layout;
                me.inspector.borrow().effective_reading_keys(layout).then_some(layout)
            });
        }

        let query_row = gtk::Box::new(gtk::Orientation::Horizontal, SPACING / 2);
        query_row.append(&query);
        query_row.append(&reading_keys_btn);

        let left = gtk::Entry::new();
        left.set_placeholder_text(Some(text::LEFT_PLACEHOLDER));
        left.set_hexpand(true);

        let search = gtk::Button::with_label(text::SEARCH_BTN);
        search.add_css_class("suggested-action");
        search.set_valign(gtk::Align::Center);

        let left_row = gtk::Box::new(gtk::Orientation::Horizontal, SPACING / 2);
        left_row.append(&left);
        left_row.append(&search);

        {
            let me = self.clone();
            search.connect_clicked(move |_| me.search());
        }
        {
            let me = self.clone();
            query.connect_activate(move |_| me.search());
        }
        {
            let me = self.clone();
            left.connect_activate(move |_| me.search());
        }

        let notices = gtk::Box::new(gtk::Orientation::Vertical, SPACING / 2);
        notices.set_visible(false);

        let message = wrapped_label();
        message.add_css_class("dim-label");
        message.set_visible(false);

        let results = gtk::Box::new(gtk::Orientation::Vertical, SPACING);
        let scroller = gtk::ScrolledWindow::new();
        scroller.set_vexpand(true);
        scroller.set_hexpand(true);
        scroller.set_child(Some(&results));
        scroller.set_visible(false);

        let body = gtk::Box::new(gtk::Orientation::Vertical, SPACING);
        body.append(&query_row);
        body.append(&left_row);
        body.append(&notices);
        body.append(&message);
        body.append(&scroller);
        body.set_margin_top(SPACING);
        body.set_margin_bottom(SPACING);
        body.set_margin_start(SPACING);
        body.set_margin_end(SPACING);

        let clamp = adw::Clamp::new();
        clamp.set_maximum_size(PAGE_WIDTH);
        clamp.set_vexpand(true);
        clamp.set_child(Some(&body));

        let header = adw::HeaderBar::new();
        header.set_title_widget(Some(&adw::WindowTitle::new(text::TITLE, "")));
        let back = icon_button("go-previous-symbolic", "返回");
        let me = self.clone();
        back.connect_clicked(move |_| me.close());
        header.pack_start(&back);
        let waiting = gtk::Spinner::new();
        header.pack_start(&waiting);
        header.pack_end(&info_button(text::TITLE, text::HELP_NOTE).0);

        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        root.append(&header);
        root.append(&clamp);
        (Page { waiting, query, reading_keys: reading_keys_btn, left, search, notices, message, scroller, results }, root)
    }
}
