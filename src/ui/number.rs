//! A number field with "+" and "-" ([gtk::SpinButton], [adw::SpinRow]): what is typed is saved, or it is refused in sight.
//! (GTK makes the nearest number of a text that is none of its own, without a word: "71" became the hour 23.)
//!
//! [guard] a field, then ask [Field::number] when it is saved: None means that what stands there can't be saved. The text
//! stays as it was typed, marked with the style class `wrong`, until it is corrected or "+" or "-" is pressed.
//! Needs in the style sheet: spinbutton.wrong, row.wrong { color: var(--error-color); box-shadow: inset 0 0 0 2px var(--error-color); }

use adw::prelude::*;
use gtk::glib;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

/// What the two kinds of field have in common.
pub trait Spin: IsA<gtk::Widget> + IsA<gtk::Editable> + IsA<glib::Object> {
    fn now(&self) -> f64;
    fn range(&self) -> (f64, f64);
    fn on_input(&self, f: Box<dyn Fn(&Self) -> Option<Result<f64, ()>>>);
    fn on_output(&self, f: Box<dyn Fn(&Self)>);
    fn on_value(&self, f: Box<dyn Fn(&Self)>);
}
impl Spin for gtk::SpinButton {
    fn now(&self) -> f64 {
        self.value()
    }
    fn range(&self) -> (f64, f64) {
        (self.adjustment().lower(), self.adjustment().upper())
    }
    fn on_input(&self, f: Box<dyn Fn(&Self) -> Option<Result<f64, ()>>>) {
        self.set_numeric(false); // (else GTK leaves out what it doesn't like: "1.5" became 15)
        self.connect_input(move |s| f(s));
    }
    fn on_output(&self, f: Box<dyn Fn(&Self)>) {
        self.connect_output(move |s| {
            f(s);
            glib::Propagation::Stop
        });
    }
    fn on_value(&self, f: Box<dyn Fn(&Self)>) {
        self.connect_value_changed(move |s| f(s));
    }
}
impl Spin for adw::SpinRow {
    fn now(&self) -> f64 {
        self.value()
    }
    fn range(&self) -> (f64, f64) {
        (self.adjustment().lower(), self.adjustment().upper())
    }
    fn on_input(&self, f: Box<dyn Fn(&Self) -> Option<Result<f64, ()>>>) {
        self.set_numeric(false);
        self.connect_input(move |s| f(s));
    }
    fn on_output(&self, f: Box<dyn Fn(&Self)>) {
        self.connect_output(move |s| {
            f(s);
            true
        });
    }
    fn on_value(&self, f: Box<dyn Fn(&Self)>) {
        self.connect_value_notify(move |s| f(s));
    }
}

/// A text's number, if it is one.
type Read = Rc<dyn Fn(&str) -> Option<f64>>;

/// Who wants to hear about a change.
type Heard = RefCell<Vec<Rc<dyn Fn()>>>;

/// (Owns nothing of the field: a [Field] may be kept in the field's own handlers, and what listens goes when the field does.)
pub struct Field<S: Spin> {
    spin: glib::WeakRef<S>,
    read: Read,
    wrong: Rc<Cell<bool>>,
    heard: Weak<Heard>,
}
impl<S: Spin> Clone for Field<S> {
    fn clone(&self) -> Self {
        Field { spin: self.spin.clone(), read: self.read.clone(), wrong: self.wrong.clone(), heard: self.heard.clone() }
    }
}

fn whole(text: &str) -> Option<f64> {
    let t = text.trim();
    (!t.is_empty() && t.chars().all(|c| c.is_ascii_digit())).then(|| t.parse().ok()).flatten()
}

fn within<S: Spin>(s: &S, read: &Read) -> Option<f64> {
    let (lo, hi) = s.range();
    read(&s.text()).filter(|n| (lo..=hi).contains(n))
}

/// Watches [spin], a field for whole numbers, shown with at least [digits] digits ("07"). Call it before the value is set.
pub fn guard<S: Spin>(spin: &S, digits: usize) -> Field<S> {
    let field = guard_as(spin, whole, move |n| format!("{:0digits$}", n as i64));
    if let Some(text) = inner(spin) {
        text.set_input_purpose(gtk::InputPurpose::Digits);
        if digits > 1 {
            begin_anew(&text, digits);
        }
    }
    field
}

/// The same for other numbers: [read] makes one of a text, [say] a text of one.
pub fn guard_as<S: Spin>(spin: &S, read: impl Fn(&str) -> Option<f64> + 'static, say: impl Fn(f64) -> String + 'static) -> Field<S> {
    let read: Read = Rc::new(read);
    // (Only the field's own handlers below hold this one.)
    let heard: Rc<Heard> = Rc::default();
    let field = Field { spin: spin.downgrade(), read: read.clone(), wrong: Rc::default(), heard: Rc::downgrade(&heard) };
    let ours = Rc::new(Cell::new(false));
    let show = {
        let ours = ours.clone();
        Rc::new(move |s: &S| {
            let text = say(s.now());
            if s.text() != text {
                ours.set(true);
                s.set_text(&text);
                ours.set(false);
            }
        })
    };
    // What can't be a number here leaves the value as it is, and stays to be seen.
    spin.on_input(Box::new(move |s| Some(Ok(within(s, &read).unwrap_or(s.now())))));
    {
        let (wrong, show) = (field.wrong.clone(), show.clone());
        spin.on_output(Box::new(move |s| {
            if !wrong.get() {
                show(s)
            }
        }));
    }
    {
        let (f, ours, heard) = (field.clone(), ours.clone(), heard.clone());
        spin.connect_changed(move |s| {
            if !ours.get() {
                f.mark(s, within(s, &f.read).is_none());
                tell(&heard);
            }
        });
    }
    {
        // Only "+", "-" and the program change the value while the text is wrong: the number shows again.
        let f = field.clone();
        spin.on_value(Box::new(move |s| {
            if f.wrong.get() {
                f.mark(s, false);
                show(s);
            }
            tell(&heard);
        }));
    }
    // The normal keyboard stays. InputPurpose::Number is for the app to set, and only for what both of the phone's keyboards
    // can write with it: Squeekboard 1.43 has a minus there but neither comma nor dot, Stevia 0.59 a decimal sign but no minus.
    field
}

fn tell(heard: &Heard) {
    let all = heard.borrow().clone();
    all.iter().for_each(|f| f());
}

/// The entry inside the field.
fn inner(spin: &impl IsA<gtk::Editable>) -> Option<gtk::Text> {
    let d = spin.delegate()?;
    d.clone().downcast::<gtk::Text>().ok().or_else(|| d.delegate().and_downcast())
}

/// One digit more than there is room for begins a new number: without this, what was typed landed behind the old one.
fn begin_anew(text: &gtk::Text, digits: usize) {
    text.connect_insert_text(move |text, new, at| {
        if text.text_length() > 0 && usize::from(text.text_length()) + new.chars().count() > digits && new.chars().all(|c| c.is_ascii_digit()) {
            text.stop_signal_emission_by_name("insert-text");
            text.delete_text(0, -1);
            *at = 0;
            let last = new.len().saturating_sub(digits);
            text.insert_text(&new[last..], at);
        }
    });
}

impl<S: Spin> Field<S> {
    /// The number that stands there, also when it was typed just now; None: it can't be one.
    pub fn number(&self) -> Option<f64> {
        within(&self.spin.upgrade()?, &self.read)
    }
    /// What stands there, for the sentence that refuses it ("--": nothing).
    pub fn typed(&self) -> String {
        let t = self.spin.upgrade().map(|s| s.text()).unwrap_or_default();
        if t.is_empty() { "--".into() } else { t.into() }
    }
    /// Told at every change, also while it is being typed.
    pub fn on_change(&self, f: impl Fn() + 'static) {
        if let Some(heard) = self.heard.upgrade() {
            heard.borrow_mut().push(Rc::new(f));
        }
    }
    fn mark(&self, s: &S, wrong: bool) {
        self.wrong.set(wrong);
        if wrong {
            s.add_css_class("wrong");
        } else {
            s.remove_css_class("wrong");
        }
    }
    /// The cursor goes to it, all of it selected, so that the right number can be typed at once.
    #[allow(dead_code)] // (for pages with a Save button that refuses)
    pub fn correct(&self) {
        if let Some(s) = self.spin.upgrade() {
            s.grab_focus();
            s.select_region(0, -1);
        }
    }
}

/// An hour or a minute of a clock: one above the other, two digits, 59 is followed by 00.
pub fn clock(lo: f64, hi: f64, value: f64) -> (gtk::SpinButton, Field<gtk::SpinButton>) {
    let s = gtk::SpinButton::with_range(lo, hi, 1.0);
    s.set_orientation(gtk::Orientation::Vertical);
    s.set_wrap(true);
    let f = guard(&s, 2);
    s.set_value(value);
    (s, f)
}

/// Two fields as a time: the time (hour, minute), or the text that isn't one ("71:30").
pub fn time(hour: &Field<gtk::SpinButton>, minute: &Field<gtk::SpinButton>) -> Result<(u32, u32), String> {
    match (hour.number(), minute.number()) {
        (Some(h), Some(m)) => Ok((h as u32, m as u32)),
        _ => Err(format!("{}:{}", hour.typed(), minute.typed())),
    }
}
