//! The widgets of 自訂詞 (docs/spec/linux.md §10.2, docs/spec/user-words.md §6): the row on the 選字記憶 page and the page behind it. What they say, which
//! button works and what a press does is `sf::user_words::Model`'s; here it is only shown (`Ui::show`) and passed on.
//!
//! The words are in GTK's labels while the page is there, and GTK does not zero them when it goes.

use super::{deletion_dialog, esc, info_button, Ctx};
use adw::prelude::*;
use bopomola_settings_file::user_words::{
    self as words, text, Buttons, Click, Done, DoubleClick, Env, Exit, Focus, Job, Keyboard, Model, On, Pressed, Presses, Question, Subpage, Word,
};
use gtk::{gdk, gio, glib};
use shanjie_win_proto::settings::Settings;
use shanjie_win_proto::user_words::Button;
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Instant;

/// The widest the page gets, as the other pages of the window (`AdwPreferencesPage`).
const PAGE_WIDTH: i32 = 600;
const SPACING: i32 = 12;

struct Ui {
    win: adw::PreferencesWindow,
    model: RefCell<Model>,
    presses: RefCell<Presses>,
    /// Those of the other pages, for what an empty list says.
    settings: RefCell<Settings>,
    /// On the first level.
    row: adw::ActionRow,
    page: RefCell<Option<Page>>,
    subpage: RefCell<Subpage>,
    /// Kept until it is answered.
    #[allow(deprecated)]
    dialog: RefCell<Option<gtk::MessageDialog>>,
}

/// The widgets of the second level that change. There are none while it is not shown.
#[derive(Clone)]
struct Page {
    back: gtk::Button,
    waiting: gtk::Spinner,
    notices: gtk::Box,
    search: gtk::SearchEntry,
    list: gtk::Overlay,
    view: gtk::ListView,
    store: gio::ListStore,
    /// The words of `store`, in the same order.
    shown: Rc<RefCell<Vec<Word>>>,
    buttons: Rc<RefCell<Buttons<gtk::Button>>>,
    placeholder: gtk::Label,
    said: gtk::Label,
    clear: gtk::Button,
    /// Keeps the clear button at the bottom, away from a notice, while there is no list to do so.
    gap: gtk::Box,
}

/// The row for the first level. The window asks for the number of words when it comes to the front, and does not close before a change has its result.
pub fn row(cx: &Ctx) -> adw::ActionRow {
    let ui = pages(&cx.win);
    let me = ui.clone();
    cx.on_refresh(move |s| {
        me.settings.replace(s.base.clone());
        me.show();
    });
    ui.row.clone()
}

/// The window keeps both pages.
fn pages(win: &adw::PreferencesWindow) -> Rc<Ui> {
    let row = Ctx::row(text::TITLE);
    let manage = gtk::Button::with_label(text::MANAGE);
    manage.set_valign(gtk::Align::Center);
    row.add_suffix(&manage);
    let ui = Rc::new(Ui {
        win: win.clone(),
        model: RefCell::default(),
        presses: RefCell::default(),
        settings: RefCell::default(),
        row,
        page: RefCell::default(),
        subpage: RefCell::default(),
        dialog: RefCell::default(),
    });
    let me = ui.clone();
    manage.connect_clicked(move |_| me.open());
    let me = ui.clone();
    win.connect_is_active_notify(move |w| {
        if w.is_active() {
            me.go(Model::activated);
        } else if me.dialog.borrow().is_none() {
            me.presses.borrow_mut().keyboard_left();
        }
    });
    let me = ui.clone();
    win.connect_close_request(move |_| me.close_request());
    ui.watch(win, false);
    ui.go(Model::activated);
    ui
}

/// A button with only an icon: `name` is what a screen reader says and what the tooltip shows. The name goes through a builder: gtk4-rs has the call for it
/// only from GTK 4.10 on.
fn icon_button(icon: &str, name: &str) -> gtk::Button {
    let ui = format!(
        r#"<interface><object class="GtkButton" id="b"><property name="icon-name">{icon}</property><accessibility><property name="label">{}</property></accessibility></object></interface>"#,
        esc(name)
    );
    let b: gtk::Button = gtk::Builder::from_string(&ui).object("b").expect("the button of the text above");
    b.set_tooltip_text(Some(name));
    b
}

fn wrapped() -> gtk::Label {
    let l = gtk::Label::new(None);
    l.set_wrap(true);
    l.set_xalign(0.0);
    l
}

/// `wrapped`, without the hyphen that Pango puts where it breaks a word. As a description, not through the functions of Pango: the program would need
/// that library by name (`packaging/linux/expected`).
fn wrapped_whole() -> gtk::Label {
    let ui = r#"<interface><object class="GtkLabel" id="l"><property name="wrap">1</property><property name="xalign">0</property><attributes><attribute name="insert-hyphens" value="false"/></attributes></object></interface>"#;
    gtk::Builder::from_string(ui).object("l").expect("the label of the text above")
}

/// The widget with the keyboard.
fn focused(win: &adw::PreferencesWindow) -> Option<gtk::Widget> {
    gtk::prelude::GtkWindowExt::focus(win)
}

impl Ui {
    /// Does `f` to the model, runs the job it gives and those that follow, and shows what there is now.
    fn go(self: &Rc<Self>, f: impl FnOnce(&mut Model) -> Option<Job>) {
        let job = f(&mut self.model.borrow_mut());
        if let Some(job) = job {
            self.run(job);
        }
        self.show();
    }

    fn run(self: &Rc<Self>, first: Job) {
        let me = self.clone();
        glib::MainContext::default().spawn_local(async move {
            let mut next = Some(first);
            while let Some(job) = next {
                let id = job.id();
                let done = gio::spawn_blocking(move || job.run(&Env::of_process())).await.unwrap_or_else(|_| Done::lost(id));
                next = me.model.borrow_mut().finished(done);
                me.show();
            }
        });
    }

    fn show(self: &Rc<Self>) {
        let left = self.model.borrow_mut().take_left();
        let summary = self.model.borrow().summary();
        self.row.set_subtitle(&esc(&summary));
        match left {
            Some(Exit::Back) => {
                self.page.replace(None);
                self.subpage.borrow_mut().close();
                self.win.close_subpage();
            }
            Some(Exit::Close) => self.win.close(),
            None => {}
        }
        let Some(p) = self.page.borrow().clone() else { return };
        // Before the row it is in goes.
        let keyboard = self.keyboard(&p);
        self.show_page(&p);
        let focus = self.model.borrow_mut().take_focus(&keyboard);
        if let Some(f) = focus {
            self.focus(&p, f);
        }
    }

    fn show_page(self: &Rc<Self>, p: &Page) {
        let m = self.model.borrow();

        while let Some(old) = p.notices.first_child() {
            p.notices.remove(&old);
        }
        for n in m.view().iter().flat_map(|v| &v.notices) {
            let line = gtk::Box::new(gtk::Orientation::Horizontal, SPACING);
            let label = wrapped();
            label.set_text(&n.text);
            label.set_hexpand(true);
            line.append(&label);
            if let Some(button) = n.button {
                let b = gtk::Button::with_label(button.label());
                b.set_valign(gtk::Align::Center);
                b.set_sensitive(m.can_change());
                let me = self.clone();
                b.connect_clicked(move |_| me.press(button));
                line.append(&b);
            }
            p.notices.append(&line);
        }
        p.notices.set_visible(p.notices.first_child().is_some());

        p.search.set_visible(m.has_list());
        p.list.set_visible(m.has_list());
        p.gap.set_visible(!m.has_list());
        p.placeholder.set_text(m.placeholder(&self.settings.borrow()).unwrap_or(""));
        p.said.set_text(m.said().unwrap_or(""));
        p.said.set_visible(m.said().is_some());
        p.clear.set_sensitive(m.can_clear());
        p.back.set_sensitive(!m.is_leaving());
        p.waiting.set_spinning(m.is_leaving());

        // Only the rows that are not as before: the list keeps its place, and the rows above their buttons.
        let rows = m.rows();
        let (at, go, come) = words::changed_rows(&p.shown.borrow(), &rows);
        let new: Vec<glib::BoxedAnyObject> = rows[at..at + come].iter().map(|w| glib::BoxedAnyObject::new(w.clone())).collect();
        p.shown.replace(rows);
        if go + come > 0 {
            let on = focused(&self.win).and_then(|f| p.buttons.borrow().word(|b| *b == f));
            p.store.splice(at as u32, go as u32, &new);
            // GTK builds the rows below the change again (4.14), and the button that had the keyboard is another one now.
            let button = on.and_then(|w| p.buttons.borrow().of(&w));
            if let Some(b) = button {
                b.grab_focus();
            }
        }
        let buttons = p.buttons.borrow().all();
        for (w, b) in buttons {
            b.set_sensitive(m.can_remove(&w));
        }
    }

    fn keyboard(&self, p: &Page) -> Keyboard {
        let Some(f) = focused(&self.win) else { return Keyboard::Nowhere };
        if !f.is_ancestor(&p.view) {
            return Keyboard::Elsewhere;
        }
        // On the button, or on the row itself: GTK puts it there when the button that was pressed cannot be pressed any more.
        p.buttons.borrow().word(|b| *b == f || b.is_ancestor(&f)).map_or(Keyboard::Elsewhere, Keyboard::Row)
    }

    /// After a removal.
    fn focus(&self, p: &Page, to: Focus) {
        let Focus::Row(w) = to else {
            p.search.grab_focus();
            return;
        };
        let button = || p.buttons.borrow().of(&w);
        let place = p.shown.borrow().iter().position(|x| *x == w);
        if let (None, Some(at)) = (button(), place) {
            // The row is out of sight, and has no widgets yet.
            let _ = p.view.activate_action("list.scroll-to-item", Some(&(at as u32).to_variant()));
        }
        if let Some(b) = button() {
            b.grab_focus();
        }
    }

    fn open(self: &Rc<Self>) {
        if self.page.borrow().is_some() || !self.subpage.borrow_mut().open() {
            return;
        }
        let (page, root) = self.build();
        let me = self.clone();
        root.connect_root_notify(move |r| {
            if r.root().is_none() && me.subpage.borrow_mut().left() {
                // Not here: libadwaita is in the middle of taking the page off.
                let me = me.clone();
                glib::idle_add_local_once(move || me.open());
            }
        });
        self.page.replace(Some(page.clone()));
        self.win.present_subpage(&root);
        self.go(Model::open);
        page.search.grab_focus();
    }

    fn press(self: &Rc<Self>, b: Button) {
        let pressed = self.model.borrow_mut().press(b);
        match pressed {
            Pressed::Nothing => {}
            Pressed::Start(job) => self.go(|_| Some(job)),
            Pressed::Ask(q) => self.ask(q),
        }
    }

    fn ask(self: &Rc<Self>, q: Question) {
        let dlg = deletion_dialog(&self.win, &q.title(), q.body(), q.yes());
        self.watch(&dlg, true);
        self.presses.borrow_mut().asked();
        let me = self.clone();
        #[allow(deprecated)]
        dlg.connect_response(move |d, answer| {
            me.presses.borrow_mut().answered(Instant::now());
            me.dialog.replace(None);
            d.destroy();
            if answer == gtk::ResponseType::Accept {
                me.go(|m| m.accept(&q));
            }
        });
        self.dialog.replace(Some(dlg.clone()));
        dlg.present();
    }

    /// The window waits for what was asked for, and closes by itself then.
    fn close_request(self: &Rc<Self>) -> glib::Propagation {
        let left = {
            let mut m = self.model.borrow_mut();
            let _ = m.leave(Exit::Close);
            // Taken here: `show` would close the window that is closing.
            m.take_left()
        };
        if left.is_some() {
            return glib::Propagation::Proceed;
        }
        self.show();
        glib::Propagation::Stop
    }

    /// Looks at every event of `win`, this window or that of a confirmation, before the widget it is for: see `Presses`.
    fn watch(self: &Rc<Self>, win: &impl IsA<gtk::Widget>, dialog: bool) {
        let events = gtk::EventControllerLegacy::new();
        events.set_propagation_phase(gtk::PropagationPhase::Capture);
        let me = self.clone();
        events.connect_event(move |_, e| me.event(e, dialog));
        win.add_controller(events);
    }

    fn event(&self, e: &gdk::Event, dialog: bool) -> glib::Propagation {
        let page = self.page.borrow();
        let on = |w: Option<gtk::Widget>| match page.as_ref().zip(w) {
            _ if dialog => On::Dialog,
            Some((p, w)) if w.is_ancestor(&p.view) => On::List,
            _ => On::Elsewhere,
        };
        let mut presses = self.presses.borrow_mut();
        let pass = match e.event_type() {
            gdk::EventType::ButtonPress | gdk::EventType::TouchBegin => {
                let Some((x, y)) = e.position() else { return glib::Propagation::Proceed };
                let s = self.win.settings();
                let double = DoubleClick { time: s.gtk_double_click_time().max(0) as u32, distance: f64::from(s.gtk_double_click_distance()) };
                // The events have their place on the surface, and the window has a shadow around it there.
                let (dx, dy) = self.win.surface_transform();
                let under = self.win.pick(x - dx, y - dy, gtk::PickFlags::DEFAULT);
                presses.click(Click { time: e.time(), at: Instant::now(), x, y }, on(under), double)
            }
            gdk::EventType::KeyPress | gdk::EventType::KeyRelease => {
                use gdk::Key;
                let Some(k) = e.downcast_ref::<gdk::KeyEvent>() else { return glib::Propagation::Proceed };
                if e.event_type() == gdk::EventType::KeyRelease {
                    presses.key_up(k.keycode());
                    true
                } else {
                    let presses_buttons = matches!(k.keyval(), Key::space | Key::KP_Space | Key::Return | Key::KP_Enter | Key::ISO_Enter);
                    !presses_buttons || presses.key_down(k.keycode(), on(focused(&self.win)))
                }
            }
            _ => true,
        };
        if pass { glib::Propagation::Proceed } else { glib::Propagation::Stop }
    }

    /// The page: what needs doing, the search box, the list, what came of the last change, and below a line the button that clears everything, with the note.
    fn build(self: &Rc<Self>) -> (Page, gtk::Box) {
        let store = gio::ListStore::new::<glib::BoxedAnyObject>();
        let buttons = Rc::default();
        let view = gtk::ListView::new(Some(gtk::NoSelection::new(Some(store.clone()))), Some(self.rows(&buttons)));
        view.set_show_separators(true);
        let scroller = gtk::ScrolledWindow::new();
        scroller.set_has_frame(true);
        scroller.set_vexpand(true);
        scroller.set_child(Some(&view));
        let placeholder = gtk::Label::new(None);
        placeholder.add_css_class("dim-label");
        placeholder.set_wrap(true);
        placeholder.set_justify(gtk::Justification::Center);
        placeholder.set_can_target(false);
        let list = gtk::Overlay::new();
        list.set_child(Some(&scroller));
        list.add_overlay(&placeholder);

        let search = gtk::SearchEntry::new();
        search.set_placeholder_text(Some(text::SEARCH));
        let me = self.clone();
        search.connect_search_changed(move |s| {
            me.go(|m| {
                m.search(&s.text());
                None
            });
        });

        let clear = gtk::Button::with_label(text::CLEAR);
        clear.set_halign(gtk::Align::Start);
        clear.set_hexpand(true);
        let me = self.clone();
        clear.connect_clicked(move |_| {
            let q = me.model.borrow().ask_clear();
            if let Some(q) = q {
                me.ask(q);
            }
        });

        let bottom = gtk::Box::new(gtk::Orientation::Horizontal, SPACING);
        bottom.append(&clear);
        bottom.append(&info_button("移除自訂詞", text::REMOVE_NOTE).0);
        let gap = gtk::Box::new(gtk::Orientation::Vertical, 0);
        gap.set_vexpand(true);

        let notices = gtk::Box::new(gtk::Orientation::Vertical, SPACING);
        let said = wrapped();
        let body = gtk::Box::new(gtk::Orientation::Vertical, SPACING);
        body.append(&notices);
        body.append(&search);
        body.append(&list);
        body.append(&said);
        body.append(&gap);
        body.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        body.append(&bottom);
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
        back.connect_clicked(move |_| me.go(|m| m.leave(Exit::Back)));
        header.pack_start(&back);
        let waiting = gtk::Spinner::new();
        header.pack_start(&waiting);
        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        root.append(&header);
        root.append(&clamp);
        (Page { back, waiting, notices, search, list, view, store, shown: Rc::default(), buttons, placeholder, said, clear, gap }, root)
    }

    /// A row is built for its word and thrown away with it. GTK gives the widgets of a word that is gone to the next one, and a press that began on the
    /// button of the first must not end on the second.
    fn rows(self: &Rc<Self>, buttons: &Rc<RefCell<Buttons<gtk::Button>>>) -> gtk::SignalListItemFactory {
        let factory = gtk::SignalListItemFactory::new();
        let (me, all) = (self.clone(), buttons.clone());
        factory.connect_bind(move |_, item| {
            let Some(word) = word_of(item) else { return };
            let line = gtk::Box::new(gtk::Orientation::Horizontal, SPACING);
            line.set_margin_start(SPACING / 2);
            line.append(&gtk::Label::new(Some(&word.word())));
            // Nothing is cut off: what does not fit beside the word takes another line, without a hyphen.
            let quiet = |s: &str| {
                let l = wrapped_whole();
                l.set_text(s);
                l.add_css_class("dim-label");
                l
            };
            let reading = quiet(&word.reading());
            reading.set_hexpand(true);
            line.append(&reading);
            if word.unfinished() {
                line.append(&quiet(text::UNFINISHED));
            }
            let b = icon_button("user-trash-symbolic", &word.remove_label());
            b.add_css_class("flat");
            b.set_valign(gtk::Align::Center);
            b.set_sensitive(me.model.borrow().can_remove(&word));
            let (me, w) = (me.clone(), word.clone());
            b.connect_clicked(move |_| me.go(|m| m.remove(&w)));
            line.append(&b);
            item.set_child(Some(&line));
            all.borrow_mut().came(word, b);
        });
        let all = buttons.clone();
        factory.connect_unbind(move |_, item| {
            let Some(line) = item.child() else { return };
            all.borrow_mut().gone(|b| b.is_ancestor(&line));
            item.set_child(gtk::Widget::NONE);
        });
        factory
    }
}

fn word_of(item: &gtk::ListItem) -> Option<Word> {
    Some(item.item()?.downcast_ref::<glib::BoxedAnyObject>()?.borrow::<Word>().clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// libadwaita crashed the program here. `XDG_RUNTIME_DIR=$(mktemp -d) xvfb-run -a cargo test --manifest-path linux/settings/Cargo.toml -- --ignored`: with
    /// that folder there is no engine to ask.
    #[test]
    #[ignore = "needs a display"]
    fn the_page_opens_again_while_the_old_one_slides_out() {
        adw::init().expect("a display");
        let win = adw::PreferencesWindow::new();
        let ui = pages(&win);
        let (page, group) = (adw::PreferencesPage::new(), adw::PreferencesGroup::new());
        group.add(&ui.row);
        page.add(&group);
        win.add(&page);
        win.present();
        let run = |ms: u64| {
            let end = Instant::now() + Duration::from_millis(ms);
            while Instant::now() < end {
                glib::MainContext::default().iteration(false);
                std::thread::sleep(Duration::from_millis(1));
            }
        };
        let shown = || ui.page.borrow().as_ref().is_some_and(|p| p.back.is_mapped());
        run(500);
        for after in [0, 20, 100, 200] {
            ui.open();
            run(800);
            assert!(shown());
            ui.go(|m| m.leave(Exit::Back));
            run(after);
            ui.open();
            ui.open();
            run(1_200);
            assert!(shown(), "after {after} ms");
            ui.go(|m| m.leave(Exit::Back));
            run(800);
            assert!(ui.page.borrow().is_none(), "asked for twice, opened once");
        }
    }
}
