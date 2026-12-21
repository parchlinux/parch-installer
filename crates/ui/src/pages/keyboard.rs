use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;
use libadwaita::subclass::prelude::*;
use std::cell::RefCell;
use std::process::{Command, Stdio};
use std::rc::Rc;
use toml::Value;

use parch_installer_core::config::get_str;
use parch_installer_core::probe::discover_keyboard_layouts;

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

fn xkb_command(layout: &str, variant: &str, dry_run: bool) -> Option<Command> {
    if dry_run {
        return None;
    }
    let mut cmd = Command::new("setxkbmap");
    cmd.args(["-layout", layout]);
    if !variant.is_empty() {
        cmd.args(["-variant", variant]);
    }
    cmd.stdout(Stdio::null()).stderr(Stdio::null());
    Some(cmd)
}

impl KeyboardPage {
    pub fn new<F: Fn(&str, &str) + 'static>(cfg: &Value, on_change: F) -> Self {
        Self::new_with_dry_run(cfg, on_change, false)
    }

    pub fn new_with_dry_run<F: Fn(&str, &str) + 'static>(
        cfg: &Value,
        on_change: F,
        dry_run: bool,
    ) -> Self {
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
                if let Some(mut cmd) = xkb_command(layout, variant, dry_run) {
                    let _ = cmd.spawn();
                }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dry_run_does_not_build_setxkbmap_command() {
        assert!(xkb_command("us", "", true).is_none());

        let cmd = xkb_command("de", "nodeadkeys", false).expect("live command");
        let args: Vec<&str> = cmd
            .get_args()
            .map(|arg| arg.to_str().expect("utf-8 arg"))
            .collect();
        assert_eq!(cmd.get_program(), "setxkbmap");
        assert_eq!(args, ["-layout", "de", "-variant", "nodeadkeys"]);
    }
}
