//! The widgets of 自訂詞 (docs/spec/linux.md §10.2, docs/spec/user-words.md §6): the row on the 選字記憶 page and the page behind it. What they say, which
//! button works and what a press does is `sf::user_words::Model`'s; here it is only shown (`Ui::show`) and passed on.
//!
//! The words are in GTK's labels while the page is there, and GTK does not zero them when it goes.

use super::{deletion_dialog, esc, info_button, Ctx};
use adw::prelude::*;
use bopomola_settings_file::user_words::{self as words, text, Click, DoubleClick, Done, Env, Exit, Focus, Job, Model, Pressed, Presses, Question, Word};
use gtk::{gdk, gio, glib};
use shanjie_win_proto::user_words::Button;
use std::cell::RefCell;
use std::rc::Rc;

/// The widest the page gets, as the other pages of the window (`AdwPreferencesPage`).
const PAGE_WIDTH: i32 = 600;
const SPACING: i32 = 12;

struct Ui {
    win: adw::PreferencesWindow,
    model: RefCell<Model>,
    presses: RefCell<Presses>,
    /// On the first level.
    row: adw::ActionRow,
    page: RefCell<Option<Page>>,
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
    buttons: Buttons,
    placeholder: gtk::Label,
    said: gtk::Label,
    clear: gtk::Button,
}

/// The remove buttons there are now, each with its word.
type Buttons = Rc<RefCell<Vec<(Word, gtk::Button)>>>;

/// The row for the first level. The window asks for the number of words when it comes to the front, and does not close before a change has its result.
pub fn row(win: &adw::PreferencesWindow) -> adw::ActionRow {
    let row = Ctx::row(text::TITLE);
    let manage = gtk::Button::with_label(text::MANAGE);
    manage.set_valign(gtk::Align::Center);
    row.add_suffix(&manage);
    let ui = Rc::new(Ui {
        win: win.clone(),
        model: RefCell::default(),
        presses: RefCell::default(),
        row: row.clone(),
        page: RefCell::default(),
        dialog: RefCell::default(),
    });
    let me = ui.clone();
    manage.connect_clicked(move |_| me.open());
    let me = ui.clone();
    win.connect_is_active_notify(move |w| {
        if w.is_active() {
            me.go(Model::activated);
        }
    });
    let me = ui.clone();
    win.connect_close_request(move |_| me.close_request());
    let events = gtk::EventControllerLegacy::new();
    events.set_propagation_phase(gtk::PropagationPhase::Capture);
    let me = ui.clone();
    events.connect_event(move |_, e| me.event(e));
    win.add_controller(events);
    ui.go(Model::activated);
    row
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
                self.win.close_subpage();
            }
            Some(Exit::Close) => self.win.close(),
            None => {}
        }
        let Some(p) = self.page.borrow().clone() else { return };
        self.show_page(&p);
        let focus = self.model.borrow_mut().take_focus();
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
        p.placeholder.set_text(m.placeholder().unwrap_or(""));
        p.said.set_text(m.said().unwrap_or(""));
        p.said.set_visible(m.said().is_some());
        p.clear.set_sensitive(m.can_clear());
        p.back.set_sensitive(!m.is_leaving());
        p.waiting.set_spinning(m.is_leaving());

        // Only the rows that are not as before: the others keep their buttons, and the list its place.
        let rows = m.rows();
        let (at, go, come) = words::changed_rows(&p.shown.borrow(), &rows);
        let new: Vec<glib::BoxedAnyObject> = rows[at..at + come].iter().map(|w| glib::BoxedAnyObject::new(w.clone())).collect();
        p.shown.replace(rows);
        if go + come > 0 {
            p.store.splice(at as u32, go as u32, &new);
        }
        let buttons = p.buttons.borrow().clone();
        for (w, b) in buttons {
            b.set_sensitive(m.can_remove(&w));
        }
    }

    /// After a removal. Not when the user has gone on to type in the search box.
    fn focus(&self, p: &Page, to: Focus) {
        if focused(&self.win).is_some_and(|f| f.is_ancestor(&p.search)) {
            return;
        }
        let Focus::Row(w) = to else {
            p.search.grab_focus();
            return;
        };
        let button = || p.buttons.borrow().iter().find(|(x, _)| *x == w).map(|(_, b)| b.clone());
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
        if self.page.borrow().is_some() {
            return;
        }
        let (page, root) = self.build();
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
        let me = self.clone();
        #[allow(deprecated)]
        dlg.connect_response(move |d, answer| {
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

    /// Every event of the window, before the widget it is for: see `Presses`.
    fn event(&self, e: &gdk::Event) -> glib::Propagation {
        let page = self.page.borrow();
        let in_list = |w: Option<gtk::Widget>| page.as_ref().zip(w).is_some_and(|(p, w)| w.is_ancestor(&p.view));
        let mut presses = self.presses.borrow_mut();
        let pass = match e.event_type() {
            gdk::EventType::ButtonPress | gdk::EventType::TouchBegin => {
                let Some((x, y)) = e.position() else { return glib::Propagation::Proceed };
                let s = self.win.settings();
                let double = DoubleClick { time: s.gtk_double_click_time().max(0) as u32, distance: f64::from(s.gtk_double_click_distance()) };
                // The events have their place on the surface, and the window has a shadow around it there.
                let (dx, dy) = self.win.surface_transform();
                let under = self.win.pick(x - dx, y - dy, gtk::PickFlags::DEFAULT);
                presses.click(Click { time: e.time(), x, y }, in_list(under), double)
            }
            gdk::EventType::KeyPress | gdk::EventType::KeyRelease => {
                use gdk::Key;
                let Some(k) = e.downcast_ref::<gdk::KeyEvent>() else { return glib::Propagation::Proceed };
                if e.event_type() == gdk::EventType::KeyRelease {
                    presses.key_up(k.keycode());
                    true
                } else {
                    let presses_buttons = matches!(k.keyval(), Key::space | Key::KP_Space | Key::Return | Key::KP_Enter | Key::ISO_Enter);
                    !presses_buttons || presses.key_down(k.keycode(), in_list(focused(&self.win)))
                }
            }
            _ => true,
        };
        if pass { glib::Propagation::Proceed } else { glib::Propagation::Stop }
    }

    /// The page: what needs doing, the search box, the list, what came of the last change, the notes and the button that clears everything.
    fn build(self: &Rc<Self>) -> (Page, gtk::Box) {
        let store = gio::ListStore::new::<glib::BoxedAnyObject>();
        let buttons = Buttons::default();
        let view = gtk::ListView::new(Some(gtk::NoSelection::new(Some(store.clone()))), Some(self.rows(&buttons)));
        view.set_show_separators(true);
        let scroller = gtk::ScrolledWindow::new();
        scroller.set_has_frame(true);
        scroller.set_vexpand(true);
        scroller.set_child(Some(&view));
        let placeholder = gtk::Label::new(None);
        placeholder.add_css_class("dim-label");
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

        let notes = gtk::Box::new(gtk::Orientation::Horizontal, SPACING / 2);
        let note = wrapped();
        note.set_text(text::PINYIN_NOTE);
        note.add_css_class("dim-label");
        notes.append(&note);
        notes.append(&info_button(text::REMOVE_NOTE).0);
        let clear = gtk::Button::with_label(text::CLEAR);
        clear.set_halign(gtk::Align::Start);
        let me = self.clone();
        clear.connect_clicked(move |_| {
            let q = me.model.borrow().ask_clear();
            if let Some(q) = q {
                me.ask(q);
            }
        });

        let notices = gtk::Box::new(gtk::Orientation::Vertical, SPACING);
        let said = wrapped();
        let body = gtk::Box::new(gtk::Orientation::Vertical, SPACING);
        body.append(&notices);
        body.append(&search);
        body.append(&list);
        body.append(&said);
        body.append(&notes);
        body.append(&clear);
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
        (Page { back, waiting, notices, search, list, view, store, shown: Rc::default(), buttons, placeholder, said, clear }, root)
    }

    /// A row is built for its word and thrown away with it. GTK gives the widgets of a word that is gone to the next one, and a press that began on the
    /// button of the first must not end on the second.
    fn rows(self: &Rc<Self>, buttons: &Buttons) -> gtk::SignalListItemFactory {
        let factory = gtk::SignalListItemFactory::new();
        let (me, all) = (self.clone(), buttons.clone());
        factory.connect_bind(move |_, item| {
            let Some(word) = word_of(item) else { return };
            let line = gtk::Box::new(gtk::Orientation::Horizontal, SPACING);
            line.set_margin_start(SPACING / 2);
            line.append(&gtk::Label::new(Some(&word.word())));
            // Nothing is cut off: what does not fit beside the word takes another line, without a hyphen.
            let whole = gtk::pango::AttrList::new();
            whole.insert(gtk::pango::AttrInt::new_insert_hyphens(false));
            let quiet = |s: &str| {
                let l = wrapped();
                l.set_attributes(Some(&whole));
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
            all.borrow_mut().push((word, b));
        });
        let all = buttons.clone();
        factory.connect_unbind(move |_, item| {
            let Some(word) = word_of(item) else { return };
            all.borrow_mut().retain(|(w, _)| *w != word);
            item.set_child(gtk::Widget::NONE);
        });
        factory
    }
}

fn word_of(item: &gtk::ListItem) -> Option<Word> {
    Some(item.item()?.downcast_ref::<glib::BoxedAnyObject>()?.borrow::<Word>().clone())
}
