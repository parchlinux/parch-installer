use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::subclass::prelude::*;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use crate::{announce_text, is_english, set_a11y_label, tr, tr_args};

mod inst_imp {
    use super::*;

    #[derive(Default, gtk4::CompositeTemplate)]
    #[template(resource = "/com/parchlinux/installer/ui/install_page.ui")]
    pub struct InstallPage {
        #[template_child]
        pub title_label: TemplateChild<gtk4::Label>,
        #[template_child]
        pub subtitle_label: TemplateChild<gtk4::Label>,
        #[template_child]
        pub slideshow_frame: TemplateChild<gtk4::Box>,
        #[template_child]
        pub carousel: TemplateChild<adw::Carousel>,
        #[template_child]
        pub nav_box: TemplateChild<gtk4::Box>,
        #[template_child]
        pub prev_slide_btn: TemplateChild<gtk4::Button>,
        #[template_child]
        pub dots_box: TemplateChild<gtk4::Box>,
        #[template_child]
        pub next_slide_btn: TemplateChild<gtk4::Button>,
        #[template_child]
        pub stepper_box: TemplateChild<gtk4::Box>,
        #[template_child]
        pub phase_label: TemplateChild<gtk4::Label>,
        #[template_child]
        pub progress_bar: TemplateChild<gtk4::ProgressBar>,
        #[template_child]
        pub log_expander: TemplateChild<gtk4::Expander>,
        #[template_child]
        pub copy_log_btn: TemplateChild<gtk4::Button>,
        #[template_child]
        pub log_view: TemplateChild<gtk4::TextView>,

        pub slide_cards: RefCell<Vec<gtk4::Widget>>,
        pub slide_dots: RefCell<Vec<gtk4::Button>>,
        pub stepper_pills: RefCell<Vec<gtk4::Label>>,
        pub timer_id: RefCell<Option<glib::SourceId>>,
        pub user_paused: Cell<bool>,
        pub dry_run: Rc<Cell<bool>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for InstallPage {
        const NAME: &'static str = "ParchInstallPage";
        type Type = super::InstallPage;
        type ParentType = adw::Bin;

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();
        }
        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }
    impl ObjectImpl for InstallPage {}
    impl WidgetImpl for InstallPage {}
    impl BinImpl for InstallPage {}
}

glib::wrapper! {
    pub struct InstallPage(ObjectSubclass<inst_imp::InstallPage>)
        @extends adw::Bin, gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget;
}

const INSTALL_STEP_KEYS: [&str; 6] = [
    "install-step-1",
    "install-step-2",
    "install-step-3",
    "install-step-4",
    "install-step-5",
    "install-step-6",
];

impl InstallPage {
    pub fn new(cfg: &toml::Value) -> Self {
        Self::new_with_dry_run(cfg, false)
    }

    pub fn new_with_dry_run(cfg: &toml::Value, dry_run: bool) -> Self {
        let obj: Self = glib::Object::new();
        let imp = obj.imp();
        imp.dry_run.set(dry_run);
        imp.copy_log_btn.set_sensitive(!dry_run);

        for (idx, key) in INSTALL_STEP_KEYS.iter().enumerate() {
            let lbl = gtk4::Label::new(Some(&format!("{}. {}", idx + 1, tr(key))));
            lbl.add_css_class("stepper-pill");
            imp.stepper_box.append(&lbl);
            imp.stepper_pills.borrow_mut().push(lbl);
        }

        let slides = cfg
            .get("branding")
            .and_then(|b| b.get("slides"))
            .and_then(toml::Value::as_array)
            .cloned()
            .unwrap_or_default();

        if slides.is_empty() {
            imp.slideshow_frame.set_visible(false);
            imp.nav_box.set_visible(false);
        } else {
            let total = slides.len();
            for (idx, s) in slides.into_iter().enumerate() {
                let card = gtk4::Box::builder()
                    .orientation(gtk4::Orientation::Vertical)
                    .spacing(12)
                    .valign(gtk4::Align::Center)
                    .halign(gtk4::Align::Center)
                    .hexpand(true)
                    .vexpand(true)
                    .build();
                card.add_css_class("slide-card");

                if let Some(badge_txt) = s.get("badge").and_then(toml::Value::as_str) {
                    if !badge_txt.is_empty() {
                        let b = gtk4::Label::builder()
                            .label(badge_txt)
                            .halign(gtk4::Align::Center)
                            .build();
                        b.add_css_class("slide-badge");
                        card.append(&b);
                    }
                }

                let icon_wrap = gtk4::Box::builder()
                    .halign(gtk4::Align::Center)
                    .valign(gtk4::Align::Center)
                    .build();
                icon_wrap.add_css_class("slide-icon-wrap");
                let icon_name = s
                    .get("icon_name")
                    .and_then(toml::Value::as_str)
                    .unwrap_or("system-run-symbolic");
                let ico = gtk4::Image::from_icon_name(icon_name);
                ico.set_pixel_size(56);
                icon_wrap.append(&ico);
                card.append(&icon_wrap);

                let t_lbl = gtk4::Label::builder()
                    .label(s.get("title").and_then(toml::Value::as_str).unwrap_or(""))
                    .wrap(true)
                    .justify(gtk4::Justification::Center)
                    .build();
                t_lbl.add_css_class("slide-title");

                card.append(&t_lbl);
                let body_txt = s.get("body").and_then(toml::Value::as_str).unwrap_or("");
                if !body_txt.is_empty() {
                    let b_lbl = gtk4::Label::builder()
                        .label(body_txt)
                        .wrap(true)
                        .max_width_chars(60)
                        .justify(gtk4::Justification::Center)
                        .build();
                    b_lbl.add_css_class("slide-body");
                    card.append(&b_lbl);
                }
                imp.carousel.append(&card);
                imp.slide_cards.borrow_mut().push(card.upcast());

                let dot = gtk4::Button::builder()
                    .tooltip_text(format!("Slide {} of {total}", idx + 1))
                    .valign(gtk4::Align::Center)
                    .build();
                dot.add_css_class("slide-dot");
                if idx == 0 {
                    dot.add_css_class("active");
                }
                let obj_dot = obj.clone();
                dot.connect_clicked(move |_| {
                    let imp = obj_dot.imp();
                    imp.user_paused.set(true);
                    if let Some(target_card) = imp.slide_cards.borrow().get(idx) {
                        imp.carousel.scroll_to(target_card, true);
                    }
                });
                imp.dots_box.append(&dot);
                imp.slide_dots.borrow_mut().push(dot);
            }

            let obj_pos = obj.clone();
            imp.carousel.connect_position_notify(move |c| {
                let dots = obj_pos.imp().slide_dots.borrow();
                if dots.is_empty() {
                    return;
                }
                let active = c.position().round().clamp(0.0, (dots.len() - 1) as f64) as usize;
                for (i, dot) in dots.iter().enumerate() {
                    if i == active {
                        dot.add_css_class("active");
                    } else {
                        dot.remove_css_class("active");
                    }
                }
            });

            let obj_p = obj.clone();
            imp.prev_slide_btn.connect_clicked(move |_| {
                obj_p.imp().user_paused.set(true);
                obj_p.step_slide(-1);
            });
            let obj_n = obj.clone();
            imp.next_slide_btn.connect_clicked(move |_| {
                obj_n.imp().user_paused.set(true);
                obj_n.step_slide(1);
            });
        }

        let buf = imp.log_view.buffer();
        let copy_btn = imp.copy_log_btn.clone();
        let copy_dry_run = Rc::clone(&imp.dry_run);
        imp.copy_log_btn.connect_clicked(move |_| {
            if copy_dry_run.get() {
                return;
            }
            let text = buf.text(&buf.start_iter(), &buf.end_iter(), false);
            if let Some(display) = gtk4::gdk::Display::default() {
                display.clipboard().set_text(&text);
                copy_btn.set_label(&crate::tr("button-copied"));
            }
        });

        let obj_d = obj.clone();
        obj.connect_destroy(move |_| obj_d.stop_slideshow());
        obj
    }

    pub fn focus_target(&self) -> gtk4::Widget {
        self.imp().title_label.clone().upcast()
    }

    pub fn apply_translations(&self) {
        let imp = self.imp();
        imp.title_label.set_text(&tr("install-page-title"));
        imp.subtitle_label.set_text(&tr("install-page-subtitle"));
        imp.prev_slide_btn
            .set_tooltip_text(Some(&tr("install-prev-slide-tip")));
        imp.next_slide_btn
            .set_tooltip_text(Some(&tr("install-next-slide-tip")));
        imp.log_expander
            .set_label(Some(&tr("install-log-expander")));
        imp.copy_log_btn.set_label(&tr("install-copy-log"));
        if imp.progress_bar.fraction() < 0.03 {
            imp.phase_label.set_text(&tr("install-phase-prep"));
        }
        for (idx, pill) in imp.stepper_pills.borrow().iter().enumerate() {
            if let Some(key) = INSTALL_STEP_KEYS.get(idx) {
                pill.set_text(&format!("{}. {}", idx + 1, tr(key)));
            }
        }
    }

    pub fn step_slide(&self, delta: isize) {
        let imp = self.imp();
        let cards = imp.slide_cards.borrow();
        if cards.len() <= 1 {
            return;
        }
        let len = cards.len() as isize;
        let cur = imp.carousel.position().round() as isize;
        let next = ((cur + delta).rem_euclid(len)) as usize;
        imp.carousel.scroll_to(&cards[next], true);
    }

    pub fn start_slideshow(&self) {
        self.stop_slideshow();
        if self.imp().slide_cards.borrow().len() <= 1 {
            return;
        }
        let obj_c = self.clone();
        let id = glib::timeout_add_local(Duration::from_secs(5), move || {
            let imp = obj_c.imp();
            if imp.user_paused.replace(false) {
                return glib::ControlFlow::Continue;
            }
            obj_c.step_slide(1);
            glib::ControlFlow::Continue
        });
        *self.imp().timer_id.borrow_mut() = Some(id);
    }

    pub fn stop_slideshow(&self) {
        if let Some(id) = self.imp().timer_id.borrow_mut().take() {
            id.remove();
        }
    }

    /// Returns `(dot_count, prev_min_width, dots_min_width, next_min_width, first_dot_min_width)`.
    pub fn nav_geometry_for_test(&self) -> (usize, i32, i32, i32, i32) {
        let imp = self.imp();
        let dots = imp.slide_dots.borrow();
        let first_w = dots
            .first()
            .map(|d| d.measure(gtk4::Orientation::Horizontal, -1).0)
            .unwrap_or(0);
        (
            dots.len(),
            imp.prev_slide_btn
                .measure(gtk4::Orientation::Horizontal, -1)
                .0,
            imp.dots_box.measure(gtk4::Orientation::Horizontal, -1).0,
            imp.next_slide_btn
                .measure(gtk4::Orientation::Horizontal, -1)
                .0,
            first_w,
        )
    }

    pub fn append_log(&self, line: &str) {
        let buf = self.imp().log_view.buffer();
        let mut end = buf.end_iter();
        buf.insert(&mut end, &format!("{line}\n"));
        let mark = buf.get_insert();
        self.imp().log_view.scroll_mark_onscreen(&mark);
    }

    pub fn set_phase(&self, step_index: usize, title: &str, progress: f64) {
        let imp = self.imp();
        let display_title = if !is_english() {
            if title == "Installation finished" {
                tr("install-phase-done")
            } else if step_index <= 5 {
                tr(&format!("install-phase-{step_index}"))
            } else {
                title.to_string()
            }
        } else {
            title.to_string()
        };

        imp.phase_label.set_text(&display_title);
        let clamped = progress.clamp(0.0, 1.0);
        let pct = (clamped * 100.0) as i32;
        imp.progress_bar.set_fraction(clamped);
        imp.progress_bar.set_text(Some(&format!("{pct}%")));
        set_a11y_label(
            &*imp.progress_bar,
            &tr_args("install-progress-bar-a11y", &[("pct", &pct.to_string())]),
            Some(&display_title),
        );
        announce_text(&*imp.phase_label, &display_title, false);

        for (i, pill) in imp.stepper_pills.borrow().iter().enumerate() {
            pill.remove_css_class("active");
            pill.remove_css_class("done");
            if i < step_index || (clamped >= 1.0 && i <= step_index) {
                pill.add_css_class("done");
            } else if i == step_index {
                pill.add_css_class("active");
            }
        }
    }
}
