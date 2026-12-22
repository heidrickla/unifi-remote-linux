//! Puts a `model::Page` on the screen. What stays the same keeps its place there: a group is made
//! again only when it gets other rows, and a row's buttons only when it gets others. So the keyboard
//! and a screen reader stay where they are, and nothing that is pressed goes away under the finger
//! because of something else.

use crate::{
    model::{Act, Button, Control, Group, Page, Row, Weight},
    sheet::choice,
};
use adw::prelude::*;
use gtk::glib::{self, markup_escape_text};
use std::{cell::RefCell, mem::discriminant, rc::Rc};

/// Does what a control stands for. The widget is where it came from.
type Doer = Rc<dyn Fn(Act, gtk::Widget)>;

pub struct View {
    pub root: adw::Bin,
    doer: Doer,
    last: RefCell<Option<Page>>,
    groups: RefCell<Vec<ShownGroup>>,
}

struct ShownGroup {
    key: String,
    widget: adw::PreferencesGroup,
    shape: Vec<String>,
    rows: Vec<Shown>,
}

struct Shown {
    widget: adw::ActionRow,
    state: Rc<RefCell<Row>>,
    buttons: Vec<gtk::Button>,
}

impl View {
    pub fn new(doer: impl Fn(Act, gtk::Widget) + 'static) -> Self {
        Self {
            root: adw::Bin::new(),
            doer: Rc::new(doer),
            last: RefCell::default(),
            groups: RefCell::default(),
        }
    }

    pub fn show(&self, page: Page) {
        match &page {
            Page::Groups(groups) => {
                let focus = self.focus();
                let keys = groups.iter().map(|group| &group.key);
                if !keys.eq(self.groups.borrow().iter().map(|shown| &shown.key)) {
                    self.build(groups);
                }
                for (shown, group) in self.groups.borrow_mut().iter_mut().zip(groups) {
                    self.update(shown, group);
                }
                let left = focus.filter(|_| self.focus().is_none());
                if let Some(row) = left.and_then(|(group, row)| self.row_of(&group, &row)) {
                    row.grab_focus();
                }
            }
            // Nothing in it changes by itself, except the words.
            Page::Empty { .. } if self.says(&page) => {}
            Page::Empty {
                icon,
                title,
                text,
                button,
            } => {
                self.groups.borrow_mut().clear();
                let status = adw::StatusPage::builder()
                    .icon_name(*icon)
                    .title(markup_escape_text(title))
                    .description(markup_escape_text(text))
                    .build();
                if let Some(button) = button {
                    let widget = self.button(button);
                    widget.add_css_class("pill");
                    widget.set_halign(gtk::Align::Center);
                    let act = button.act.clone();
                    let doer = self.doer.clone();
                    widget
                        .connect_clicked(move |widget| doer(act.clone(), widget.clone().upcast()));
                    status.set_child(Some(&widget));
                }
                self.root.set_child(Some(&status));
            }
        }
        self.last.replace(Some(page));
    }

    /// Shows again what is known, which puts back a control whose change was refused.
    pub fn again(&self) {
        let last = self.last.borrow().clone();
        if let Some(page) = last {
            self.show(page);
        }
    }

    fn says(&self, page: &Page) -> bool {
        let words = |page: &Page| match page {
            Page::Empty {
                title,
                text,
                button,
                ..
            } => Some((title.clone(), text.clone(), button.is_some())),
            Page::Groups(_) => None,
        };
        let now = words(page);
        now.is_some() && self.last.borrow().as_ref().and_then(words) == now
    }

    /// Makes a page with these groups, which `update` fills.
    fn build(&self, groups: &[Group]) {
        let place = self.scrolled();
        let page = adw::PreferencesPage::new();
        let shown = groups.iter().map(|group| {
            let widget = adw::PreferencesGroup::new();
            page.add(&widget);
            ShownGroup {
                key: group.key.clone(),
                widget,
                shape: Vec::new(),
                rows: Vec::new(),
            }
        });
        self.groups.replace(shown.collect());
        self.root.set_child(Some(&page));
        // Once the new page has its height.
        let root = self.root.clone();
        glib::idle_add_local_once(move || {
            if let (Some(place), Some(now)) = (place, scroller(root.upcast_ref())) {
                now.vadjustment().set_value(place);
            }
        });
    }

    fn update(&self, shown: &mut ShownGroup, group: &Group) {
        shown.widget.set_title(&markup_escape_text(&group.title));
        let text = markup_escape_text(&group.text);
        shown.widget.set_description(Some(&text));
        let shape: Vec<_> = group.rows.iter().map(shape).collect();
        if shown.shape == shape {
            for (shown, row) in shown.rows.iter_mut().zip(&group.rows) {
                self.put_buttons(shown, row);
                shown.update(row);
            }
            return;
        }
        for row in shown.rows.drain(..) {
            shown.widget.remove(&row.widget);
        }
        for row in &group.rows {
            let made = self.row(row);
            shown.widget.add(&made.widget);
            shown.rows.push(made);
        }
        shown.shape = shape;
    }

    /// The group and the row that the keyboard is in, by their keys.
    fn focus(&self) -> Option<(String, String)> {
        let has = |shown: &&Shown| {
            let state = shown.widget.state_flags();
            state.contains(gtk::StateFlags::FOCUS_WITHIN)
        };
        self.groups.borrow().iter().find_map(|group| {
            let row = group.rows.iter().find(has)?;
            Some((group.key.clone(), row.state.borrow().key.clone()))
        })
    }

    fn row_of(&self, group: &str, row: &str) -> Option<adw::ActionRow> {
        let groups = self.groups.borrow();
        let group = groups.iter().find(|shown| shown.key == group)?;
        let row = group
            .rows
            .iter()
            .find(|shown| shown.state.borrow().key == row)?;
        Some(row.widget.clone())
    }

    fn scrolled(&self) -> Option<f64> {
        scroller(self.root.upcast_ref()).map(|scroller| scroller.vadjustment().value())
    }

    fn row(&self, row: &Row) -> Shown {
        let state = Rc::new(RefCell::new(row.clone()));
        let widget: adw::ActionRow = match &row.control {
            Control::None => adw::ActionRow::new(),
            Control::Switch { .. } => {
                let widget = adw::SwitchRow::new();
                let (state, doer) = (state.clone(), self.doer.clone());
                widget.connect_active_notify(move |widget| {
                    let wanted = widget.is_active();
                    let act = match &state.borrow().control {
                        Control::Switch { on, .. } if *on == wanted => return,
                        Control::Switch { turn_on, .. } if wanted => turn_on.clone(),
                        Control::Switch { turn_off, .. } => turn_off.clone(),
                        _ => return,
                    };
                    doer(act, widget.clone().upcast());
                });
                widget.upcast()
            }
            Control::Choice { .. } => {
                let widget = choice(&row.title, &[]);
                let (state, doer) = (state.clone(), self.doer.clone());
                widget.connect_selected_notify(move |widget| {
                    let wanted = widget.selected() as usize;
                    let act = match &state.borrow().control {
                        Control::Choice { from, chosen } if *chosen != wanted => {
                            from.get(wanted).map(|(_, act)| act.clone())
                        }
                        _ => None,
                    };
                    if let Some(act) = act {
                        doer(act, widget.clone().upcast());
                    }
                });
                widget.upcast()
            }
        };
        widget.set_use_markup(false);
        let mut shown = Shown {
            widget,
            state,
            buttons: Vec::new(),
        };
        self.put_buttons(&mut shown, row);
        shown.update(row);
        shown
    }

    fn put_buttons(&self, shown: &mut Shown, row: &Row) {
        let there = shown.buttons.iter().map(|one| one.label());
        if there.eq(row.buttons.iter().map(|one| Some(one.label.into()))) {
            return;
        }
        for old in shown.buttons.drain(..) {
            shown.widget.remove(&old);
        }
        for (i, button) in row.buttons.iter().enumerate() {
            let suffix = self.button(button);
            suffix.set_valign(gtk::Align::Center);
            let (state, doer) = (shown.state.clone(), self.doer.clone());
            suffix.connect_clicked(move |suffix| {
                let act = state.borrow().buttons.get(i).map(|one| one.act.clone());
                if let Some(act) = act {
                    doer(act, suffix.clone().upcast());
                }
            });
            shown.widget.add_suffix(&suffix);
            shown.buttons.push(suffix);
        }
    }

    fn button(&self, button: &Button) -> gtk::Button {
        let widget = gtk::Button::with_mnemonic(button.label);
        match button.weight {
            Weight::Plain => {}
            Weight::Suggested => widget.add_css_class("suggested-action"),
            Weight::Destructive => widget.add_css_class("destructive-action"),
        }
        widget
    }
}

impl Shown {
    fn update(&self, row: &Row) {
        // First, so that the changes below are not taken for the person's.
        self.state.replace(row.clone());
        self.widget.set_title(&row.title);
        self.widget.set_sensitive(!row.off);
        match &row.control {
            Control::Choice { from, chosen } => {
                let Some(widget) = self.widget.downcast_ref::<adw::ComboRow>() else {
                    return;
                };
                let texts: Vec<_> = from.iter().map(|(text, _)| text.as_str()).collect();
                if !lists(widget, &texts) {
                    // A new list begins with its first entry, which nobody chose.
                    self.state.borrow_mut().control = Control::None;
                    widget.set_model(Some(&gtk::StringList::new(&texts)));
                    widget.set_selected(*chosen as u32);
                    self.state.replace(row.clone());
                }
                widget.set_selected(*chosen as u32);
            }
            control => {
                self.widget.set_subtitle(&row.text);
                if let Control::Switch { on, .. } = control
                    && let Some(widget) = self.widget.downcast_ref::<adw::SwitchRow>()
                {
                    widget.set_active(*on);
                }
            }
        }
    }
}

/// Whether a list to choose from has just these entries.
fn lists(widget: &adw::ComboRow, texts: &[&str]) -> bool {
    let list = widget.model().and_downcast::<gtk::StringList>();
    list.is_some_and(|list| {
        let there = (0..list.n_items()).filter_map(|i| list.string(i));
        list.n_items() as usize == texts.len() && there.zip(texts).all(|(a, b)| a == *b)
    })
}

/// Rows with the same shape differ only in what they say and in their buttons.
fn shape(row: &Row) -> String {
    format!("{} {:?}", row.key, discriminant(&row.control))
}

fn scroller(from: &gtk::Widget) -> Option<gtk::ScrolledWindow> {
    if let Some(found) = from.downcast_ref::<gtk::ScrolledWindow>() {
        return Some(found.clone());
    }
    let mut child = from.first_child();
    while let Some(one) = child {
        if let Some(found) = scroller(&one) {
            return Some(found);
        }
        child = one.next_sibling();
    }
    None
}
