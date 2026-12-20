use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;
use libadwaita::subclass::prelude::*;
use std::cell::RefCell;
use std::process::{Command, Stdio};
use std::rc::Rc;
use toml::Value;

use crate::configure_combo_row;
use parch_installer_core::config::get_str;
use parch_installer_core::probe::{discover_keyboard_layouts, discover_timezones};

const COMMON_LOCALES: &[&str] = &[
    "en_US.UTF-8",
    "en_GB.UTF-8",
    "de_DE.UTF-8",
    "fr_FR.UTF-8",
    "es_ES.UTF-8",
    "fa_IR.UTF-8",
    "ja_JP.UTF-8",
    "zh_CN.UTF-8",
    "ru_RU.UTF-8",
    "tr_TR.UTF-8",
    "ar_SA.UTF-8",
];

mod locale_imp {
    use super::*;

    #[derive(Default, gtk4::CompositeTemplate)]
    #[template(resource = "/com/parchlinux/installer/ui/locale_page.ui")]
    pub struct LocalePage {
        #[template_child]
        pub title_label: TemplateChild<gtk4::Label>,
        #[template_child]
        pub subtitle_label: TemplateChild<gtk4::Label>,
        #[template_child]
        pub locale_group: TemplateChild<adw::PreferencesGroup>,
        #[template_child]
        pub locale_row: TemplateChild<adw::ComboRow>,
        #[template_child]
        pub live_clock_row: TemplateChild<adw::ActionRow>,
        #[template_child]
        pub tz_group: TemplateChild<adw::PreferencesGroup>,
        #[template_child]
        pub search_entry: TemplateChild<gtk4::SearchEntry>,
        #[template_child]
        pub tz_list: TemplateChild<gtk4::ListBox>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for LocalePage {
        const NAME: &'static str = "ParchLocalePage";
        type Type = super::LocalePage;
        type ParentType = adw::Bin;

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();
        }
        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }
    impl ObjectImpl for LocalePage {}
    impl WidgetImpl for LocalePage {}
    impl BinImpl for LocalePage {}
}

glib::wrapper! {
    pub struct LocalePage(ObjectSubclass<locale_imp::LocalePage>)
        @extends adw::Bin, gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget;
}

impl LocalePage {
    pub fn new<F: Fn(&str, &str) + 'static>(cfg: &Value, on_change: F) -> Self {
        let obj: Self = glib::Object::new();
        let imp = obj.imp();

        let default_tz = get_str(cfg, "locale", "default_timezone", "UTC");
        let default_loc = get_str(cfg, "locale", "default_locale", "en_US.UTF-8");

        let mut locales: Vec<String> = COMMON_LOCALES.iter().map(|s| (*s).to_string()).collect();
        if !locales.iter().any(|l| l == default_loc) {
            locales.insert(0, default_loc.to_string());
        }
        let loc_refs: Vec<&str> = locales.iter().map(String::as_str).collect();
        configure_combo_row(&imp.locale_row, false);
        imp.locale_row
            .set_model(Some(&gtk4::StringList::new(&loc_refs)));
        let initial_loc = if locales.iter().any(|l| l == default_loc) {
            default_loc.to_string()
        } else {
            locales
                .first()
                .cloned()
                .unwrap_or_else(|| "en_US.UTF-8".to_string())
        };
        if let Some(pos) = locales.iter().position(|l| l == &initial_loc) {
            imp.locale_row.set_selected(pos as u32);
        }

        let zones = discover_timezones();
        let initial_tz = if zones.iter().any(|z| z == default_tz) {
            default_tz.to_string()
        } else {
            "UTC".to_string()
        };
        on_change(&initial_tz, &initial_loc);

        let mut rows: Vec<(String, adw::ActionRow)> = Vec::new();
        for z in &zones {
            let r = adw::ActionRow::builder().title(z).activatable(true).build();
            imp.tz_list.append(&r);
            if z == &initial_tz {
                imp.tz_list.select_row(Some(&r));
            }
            rows.push((z.clone(), r));
        }

        let selected_tz = Rc::new(RefCell::new(initial_tz.clone()));
        let on_change = Rc::new(on_change);
        let update_clock = {
            let row = imp.live_clock_row.clone();
            move |tz: &str| {
                // Use TZ lookup via date with Jiff as a timezone-aware fallback.
                let out = Command::new("date")
                    .env("TZ", tz)
                    .arg("+%Y-%m-%d  %H:%M (%Z)")
                    .output()
                    .ok()
                    .filter(|o| o.status.success())
                    .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                    .unwrap_or_else(|| {
                        jiff::Timestamp::now()
                            .in_tz(tz)
                            .map(|date_time| date_time.strftime("%Y-%m-%d  %H:%M (%Z)").to_string())
                            .unwrap_or_else(|_| {
                                jiff::Timestamp::now()
                                    .to_zoned_datetime(jiff::tz::TimeZone::UTC)
                                    .strftime("%Y-%m-%d  %H:%M UTC")
                                    .to_string()
                            })
                    });
                row.set_subtitle(&format!("{tz}: {out}"));
            }
        };
        update_clock(&initial_tz);

        let rows_rc = Rc::new(rows);
        {
            let rows_c = Rc::clone(&rows_rc);
            imp.search_entry.connect_search_changed(move |entry| {
                let q = entry.text().trim().to_lowercase();
                for (name, r) in rows_c.iter() {
                    r.set_visible(q.is_empty() || name.to_lowercase().contains(&q));
                }
            });
        }

        {
            let rows_c = Rc::clone(&rows_rc);
            let sel_tz = Rc::clone(&selected_tz);
            let loc_row = imp.locale_row.clone();
            let locales_c = locales.clone();
            let cb = Rc::clone(&on_change);
            let clk = update_clock.clone();
            imp.tz_list.connect_row_selected(move |_, row| {
                if let Some(row) = row {
                    let idx = row.index() as usize;
                    if let Some((tz_name, _)) = rows_c.get(idx) {
                        *sel_tz.borrow_mut() = tz_name.clone();
                        clk(tz_name);
                        let li = loc_row.selected() as usize;
                        let loc_v = locales_c
                            .get(li)
                            .map(String::as_str)
                            .unwrap_or("en_US.UTF-8");
                        cb(tz_name, loc_v);
                    }
                }
            });
        }

        {
            let sel_tz = Rc::clone(&selected_tz);
            let locales_c = locales;
            let cb = Rc::clone(&on_change);
            imp.locale_row.connect_selected_notify(move |r| {
                let li = r.selected() as usize;
                let loc_v = locales_c
                    .get(li)
                    .map(String::as_str)
                    .unwrap_or("en_US.UTF-8");
                cb(&sel_tz.borrow(), loc_v);
            });
        }

        obj.apply_translations();
        obj
    }

    pub fn apply_translations(&self) {
        let imp = self.imp();
        imp.title_label.set_text(&crate::tr("locale-page-title"));
        imp.subtitle_label
            .set_text(&crate::tr("locale-page-subtitle"));
        imp.locale_group.set_title(&crate::tr("locale-group-title"));
        imp.locale_row.set_title(&crate::tr("locale-row-title"));
        imp.live_clock_row.set_title(&crate::tr("live-clock-title"));
        imp.tz_group.set_title(&crate::tr("tz-group-title"));
        imp.search_entry
            .set_placeholder_text(Some(&crate::tr("tz-search-placeholder")));
    }

    pub fn focus_target(&self) -> gtk4::Widget {
        self.imp().search_entry.clone().upcast()
    }
}

mod kb_imp {
    use super::*;

    #[derive(Default, gtk4::CompositeTemplate)]
    #[template(resource = "/com/parchlinux/installer/ui/keyboard_page.ui")]
    pub struct KeyboardPage {
        #[template_child]
        pub title_label: TemplateChild<gtk4::Label>,
        #[template_child]
        pub subtitle_label: TemplateChild<gtk4::Label>,
        #[template_child]
        pub layout_group: TemplateChild<adw::PreferencesGroup>,
        #[template_child]
        pub search_entry: TemplateChild<gtk4::SearchEntry>,
        #[template_child]
        pub kb_list: TemplateChild<gtk4::ListBox>,
        #[template_child]
        pub variant_group: TemplateChild<adw::PreferencesGroup>,
        #[template_child]
        pub active_xkb_row: TemplateChild<adw::ActionRow>,
        #[template_child]
        pub variant_row: TemplateChild<adw::EntryRow>,
        #[template_child]
        pub test_row: TemplateChild<adw::EntryRow>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for KeyboardPage {
        const NAME: &'static str = "ParchKeyboardPage";
        type Type = super::KeyboardPage;
        type ParentType = adw::Bin;

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();
        }
        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }
    impl ObjectImpl for KeyboardPage {}
    impl WidgetImpl for KeyboardPage {}
    impl BinImpl for KeyboardPage {}
}

glib::wrapper! {
    pub struct KeyboardPage(ObjectSubclass<kb_imp::KeyboardPage>)
        @extends adw::Bin, gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget;
}

impl KeyboardPage {
    pub fn new<F: Fn(&str, &str) + 'static>(cfg: &Value, on_change: F) -> Self {
        let obj: Self = glib::Object::new();
        let imp = obj.imp();

        let default_layout = get_str(cfg, "locale", "default_keyboard_layout", "us");
        let default_variant = get_str(cfg, "locale", "default_keyboard_variant", "");
        imp.variant_row.set_text(default_variant);

        let layouts = discover_keyboard_layouts();
        let mut rows = Vec::new();
        for (code, title) in &layouts {
            let r = adw::ActionRow::builder()
                .title(title)
                .subtitle(crate::tr_args("kb-layout-code", &[("code", code)]))
                .activatable(true)
                .build();
            imp.kb_list.append(&r);
            if code == default_layout {
                imp.kb_list.select_row(Some(&r));
            }
            rows.push((code.clone(), title.clone(), r));
        }

        let current_layout = Rc::new(RefCell::new(default_layout.to_string()));
        let on_change = Rc::new(on_change);
        let apply_xkb = {
            let xkb_row = imp.active_xkb_row.clone();
            let cb = Rc::clone(&on_change);
            move |layout: &str, variant: &str| {
                let desc = if variant.is_empty() {
                    crate::tr_args("kb-selected-layout", &[("layout", layout)])
                } else {
                    crate::tr_args(
                        "kb-selected-layout-variant",
                        &[("layout", layout), ("variant", variant)],
                    )
                };
                xkb_row.set_subtitle(&desc);
                cb(layout, variant);
                let mut cmd = Command::new("setxkbmap");
                cmd.args(["-layout", layout]);
                if !variant.is_empty() {
                    cmd.args(["-variant", variant]);
                }
                let _ = cmd.stdout(Stdio::null()).stderr(Stdio::null()).spawn();
            }
        };
        apply_xkb(default_layout, default_variant);

        let rows_rc = Rc::new(rows);
        {
            let rows_c = Rc::clone(&rows_rc);
            imp.search_entry.connect_search_changed(move |entry| {
                let q = entry.text().trim().to_lowercase();
                for (code, title, r) in rows_c.iter() {
                    let vis = q.is_empty()
                        || code.to_lowercase().contains(&q)
                        || title.to_lowercase().contains(&q);
                    r.set_visible(vis);
                }
            });
        }

        {
            let rows_c = Rc::clone(&rows_rc);
            let cur_l = Rc::clone(&current_layout);
            let v_row = imp.variant_row.clone();
            let ap = apply_xkb.clone();
            imp.kb_list.connect_row_selected(move |_, row| {
                if let Some(row) = row {
                    let idx = row.index() as usize;
                    if let Some((code, _, _)) = rows_c.get(idx) {
                        *cur_l.borrow_mut() = code.clone();
                        ap(code, v_row.text().trim());
                    }
                }
            });
        }

        {
            let cur_l = Rc::clone(&current_layout);
            imp.variant_row.connect_changed(move |entry| {
                apply_xkb(&cur_l.borrow(), entry.text().trim());
            });
        }

        obj.apply_translations();
        obj
    }

    pub fn apply_translations(&self) {
        let imp = self.imp();
        imp.title_label.set_text(&crate::tr("kb-page-title"));
        imp.subtitle_label.set_text(&crate::tr("kb-page-subtitle"));
        imp.layout_group.set_title(&crate::tr("kb-layout-group"));
        imp.search_entry
            .set_placeholder_text(Some(&crate::tr("kb-search-placeholder")));
        imp.variant_group.set_title(&crate::tr("kb-variant-group"));
        imp.active_xkb_row
            .set_title(&crate::tr("kb-selected-title"));
        imp.variant_row.set_title(&crate::tr("kb-variant-title"));
        imp.test_row.set_title(&crate::tr("kb-test-title"));
    }

    pub fn focus_target(&self) -> gtk4::Widget {
        self.imp().search_entry.clone().upcast()
    }
}
