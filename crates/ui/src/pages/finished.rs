use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::subclass::prelude::*;
use std::cell::{Cell, RefCell};
use std::fs;
use std::path::PathBuf;

use crate::{announce_text, is_english, tr, tr_args};
use parch_installer_core::config::DistroBranding;

mod fin_imp {
    use super::*;

    #[derive(Default, gtk4::CompositeTemplate)]
    #[template(resource = "/com/parchlinux/installer/ui/finished_page.ui")]
    pub struct FinishedPage {
        #[template_child]
        pub status_page: TemplateChild<adw::StatusPage>,
        #[template_child]
        pub save_log_btn: TemplateChild<gtk4::Button>,
        #[template_child]
        pub support_btn: TemplateChild<gtk4::Button>,
        #[template_child]
        pub close_btn: TemplateChild<gtk4::Button>,
        #[template_child]
        pub reboot_btn: TemplateChild<gtk4::Button>,

        pub latest_error: RefCell<String>,
        pub branding_title: RefCell<String>,
        pub branding_subtitle: RefCell<String>,
        pub result_ok: Cell<Option<bool>>,
        pub dry_run: Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for FinishedPage {
        const NAME: &'static str = "ParchFinishedPage";
        type Type = super::FinishedPage;
        type ParentType = adw::Bin;

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();
        }
        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }
    impl ObjectImpl for FinishedPage {}
    impl WidgetImpl for FinishedPage {}
    impl BinImpl for FinishedPage {}
}

glib::wrapper! {
    pub struct FinishedPage(ObjectSubclass<fin_imp::FinishedPage>)
        @extends adw::Bin, gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget;
}

fn write_error_log(dry_run: bool, home: &std::path::Path, err_text: &str) -> PathBuf {
    let desktop = home.join("Desktop");
    let out_dir = if desktop.is_dir() {
        desktop
    } else {
        home.to_path_buf()
    };
    let out_path = out_dir.join("parch-installer-error.log");
    if !dry_run {
        let _ = fs::write(&out_path, err_text);
    }
    out_path
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FinishedControls {
    reboot_visible: bool,
    save_log_visible: bool,
    support_visible: bool,
}

fn finished_controls(result_ok: Option<bool>, dry_run: bool) -> FinishedControls {
    let reboot_visible = !dry_run && result_ok == Some(true);
    let failure_actions_visible = !dry_run && result_ok == Some(false);
    FinishedControls {
        reboot_visible,
        save_log_visible: failure_actions_visible,
        support_visible: failure_actions_visible,
    }
}

impl FinishedPage {
    pub fn new(branding: &DistroBranding) -> Self {
        let obj: Self = glib::Object::new();
        obj.apply_translations(branding);
        obj.sync_side_effect_controls();

        let obj_c = obj.clone();
        obj.imp().save_log_btn.connect_clicked(move |btn| {
            let dry_run = obj_c.imp().dry_run.get();
            if dry_run {
                return;
            }
            let err_text = obj_c.imp().latest_error.borrow().clone();
            let home = std::env::var("HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|_| PathBuf::from("/tmp"));
            let out_path = write_error_log(dry_run, &home, &err_text);

            if let Some(display) = gtk4::gdk::Display::default() {
                display.clipboard().set_text(&err_text);
            }
            btn.set_label(&crate::tr("button-saved"));
            announce_text(
                btn,
                &format!("Error log saved to {}", out_path.display()),
                false,
            );
        });

        obj
    }

    pub fn set_dry_run(&self, dry_run: bool) {
        self.imp().dry_run.set(dry_run);
        self.sync_side_effect_controls();
    }

    pub fn is_dry_run(&self) -> bool {
        self.imp().dry_run.get()
    }

    pub fn reboot_allowed(&self) -> bool {
        let imp = self.imp();
        !imp.dry_run.get() && imp.result_ok.get() == Some(true)
    }

    fn sync_side_effect_controls(&self) {
        let imp = self.imp();
        let controls = finished_controls(imp.result_ok.get(), imp.dry_run.get());
        imp.reboot_btn.set_visible(controls.reboot_visible);
        imp.reboot_btn.set_sensitive(controls.reboot_visible);
        imp.save_log_btn.set_visible(controls.save_log_visible);
        imp.save_log_btn.set_sensitive(controls.save_log_visible);
        imp.support_btn.set_visible(controls.support_visible);
        imp.support_btn.set_sensitive(controls.support_visible);
    }

    pub fn apply_translations(&self, branding: &DistroBranding) {
        let imp = self.imp();
        let (title, subtitle) = if !is_english() {
            (
                tr_args(
                    "finished-title-distro",
                    &[("distro", &branding.distro_label)],
                ),
                tr_args(
                    "finished-subtitle-distro",
                    &[("distro", &branding.distro_label)],
                ),
            )
        } else {
            (
                branding.finished_title.clone(),
                branding.finished_subtitle.clone(),
            )
        };
        *imp.branding_title.borrow_mut() = title.clone();
        *imp.branding_subtitle.borrow_mut() = subtitle.clone();
        if imp.result_ok.get() != Some(false) {
            if imp.result_ok.get() == Some(true) && imp.dry_run.get() {
                imp.status_page.set_title(&tr("dry-run-badge"));
                imp.status_page.set_description(None);
            } else {
                imp.status_page.set_title(&title);
                imp.status_page.set_description(Some(&subtitle));
            }
        }
        imp.save_log_btn.set_label(&tr("finished-save-log"));
        imp.support_btn.set_label(&tr("finished-open-forum"));
        imp.close_btn.set_label(&tr("finished-close"));
        imp.reboot_btn.set_label(&tr("finished-reboot"));
    }

    pub fn close_button(&self) -> gtk4::Button {
        self.imp().close_btn.clone()
    }

    pub fn reboot_button(&self) -> gtk4::Button {
        self.imp().reboot_btn.clone()
    }

    pub fn support_button(&self) -> gtk4::Button {
        self.imp().support_btn.clone()
    }

    pub fn title_text(&self) -> String {
        self.imp().status_page.title().to_string()
    }

    pub fn show_result(
        &self,
        ok: bool,
        title: Option<&str>,
        details: Option<&str>,
        full_log: &str,
    ) {
        let imp = self.imp();
        imp.result_ok.set(Some(ok));
        let dry_success = ok && imp.dry_run.get();
        let t = if dry_success {
            tr("dry-run-badge")
        } else {
            title
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| {
                    if ok {
                        imp.branding_title.borrow().clone()
                    } else {
                        tr("finished-failed")
                    }
                })
        };
        let d = if dry_success {
            String::new()
        } else {
            details
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| imp.branding_subtitle.borrow().clone())
        };

        *imp.latest_error.borrow_mut() = format!("{t}\n\n{d}\n\n--- Log ---\n{full_log}");

        if ok {
            imp.status_page
                .set_icon_name(Some("object-select-symbolic"));
            imp.status_page.set_title(&t);
            if dry_success {
                imp.status_page.set_description(None);
            } else {
                imp.status_page.set_description(Some(&d));
            }
            self.sync_side_effect_controls();
            announce_text(&*imp.status_page, &t, true);
        } else {
            imp.status_page.set_icon_name(Some("process-stop-symbolic"));
            imp.status_page.set_title(&t);
            imp.status_page.set_description(Some(&d));
            self.sync_side_effect_controls();
            announce_text(
                &*imp.status_page,
                &format!("Installation failed: {t}"),
                true,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn finished_controls_hide_side_effects_during_dry_run() {
        let dry_success = finished_controls(Some(true), true);
        assert_eq!(
            dry_success,
            FinishedControls {
                reboot_visible: false,
                save_log_visible: false,
                support_visible: false,
            }
        );

        let dry_failure = finished_controls(Some(false), true);
        assert_eq!(
            dry_failure,
            FinishedControls {
                reboot_visible: false,
                save_log_visible: false,
                support_visible: false,
            }
        );

        let live_success = finished_controls(Some(true), false);
        assert_eq!(
            live_success,
            FinishedControls {
                reboot_visible: true,
                save_log_visible: false,
                support_visible: false,
            }
        );

        let live_failure = finished_controls(Some(false), false);
        assert_eq!(
            live_failure,
            FinishedControls {
                reboot_visible: false,
                save_log_visible: true,
                support_visible: true,
            }
        );
    }

    #[test]
    fn dry_run_save_log_never_writes_to_filesystem() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let tmp = std::env::temp_dir().join(format!(
            "parch-installer-save-log-test-{}-{unique}",
            std::process::id()
        ));
        fs::create_dir_all(&tmp).expect("create temp dir");

        let dry_path = write_error_log(true, &tmp, "sensitive dry run log");
        assert!(!dry_path.exists());
        assert!(!tmp.join("parch-installer-error.log").exists());

        let live_path = write_error_log(false, &tmp, "live error log");
        assert!(live_path.exists());
        assert_eq!(
            fs::read_to_string(&live_path).expect("read written log"),
            "live error log"
        );

        let _ = fs::remove_dir_all(&tmp);
    }
}
