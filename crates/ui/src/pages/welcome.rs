use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;
use libadwaita::subclass::prelude::*;
use std::path::Path;
use toml::Value;

use crate::{format_gib, set_a11y_label};
use parch_installer_core::config::{get_str, DistroBranding};
use parch_installer_core::model::{CheckStatus, NvidiaSupport, SystemProbe};

mod imp {
    use super::*;
    use std::cell::RefCell;

    #[derive(Default, gtk4::CompositeTemplate)]
    #[template(resource = "/com/parchlinux/installer/ui/welcome_page.ui")]
    pub struct WelcomePage {
        #[template_child]
        pub logo_image: TemplateChild<gtk4::Image>,
        #[template_child]
        pub title_label: TemplateChild<gtk4::Label>,
        #[template_child]
        pub subtitle_label: TemplateChild<gtk4::Label>,
        #[template_child]
        pub lang_btn: TemplateChild<gtk4::Button>,
        #[template_child]
        pub lang_btn_content: TemplateChild<adw::ButtonContent>,
        #[template_child]
        pub support_btn: TemplateChild<gtk4::LinkButton>,
        #[template_child]
        pub recheck_btn: TemplateChild<gtk4::Button>,
        #[template_child]
        pub specs_box: TemplateChild<gtk4::Box>,
        #[template_child]
        pub checks_group: TemplateChild<adw::PreferencesGroup>,
        #[template_child]
        pub gpu_row: TemplateChild<adw::ActionRow>,

        pub dynamic_rows: RefCell<Vec<adw::ActionRow>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for WelcomePage {
        const NAME: &'static str = "ParchWelcomePage";
        type Type = super::WelcomePage;
        type ParentType = adw::Bin;

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for WelcomePage {}
    impl WidgetImpl for WelcomePage {}
    impl BinImpl for WelcomePage {}
}

glib::wrapper! {
    pub struct WelcomePage(ObjectSubclass<imp::WelcomePage>)
        @extends adw::Bin, gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget;
}

impl WelcomePage {
    pub fn new(branding: &DistroBranding) -> Self {
        let obj: Self = glib::Object::new();
        let imp = obj.imp();

        obj.load_logo(branding);
        set_a11y_label(
            &*imp.logo_image,
            &format!("{} logo", branding.distro_label),
            None,
        );
        imp.support_btn.set_uri(&branding.support_url);
        obj.apply_translations(branding);
        obj
    }

    pub fn apply_translations(&self, branding: &DistroBranding) {
        let imp = self.imp();
        let (title, subtitle) = if crate::is_persian() {
            (
                crate::tr_args(
                    "welcome-title-distro",
                    &[("distro", &branding.distro_label)],
                ),
                crate::tr_args(
                    "welcome-subtitle-distro",
                    &[("distro", &branding.distro_label)],
                ),
            )
        } else {
            (
                branding.welcome_title.clone(),
                branding.welcome_subtitle.clone(),
            )
        };
        imp.title_label.set_text(&title);
        set_a11y_label(&*imp.title_label, &title, Some(&subtitle));
        imp.subtitle_label.set_text(&subtitle);

        imp.lang_btn_content
            .set_label(&crate::tr("lang-switch-label"));
        imp.lang_btn
            .set_tooltip_text(Some(&crate::tr("lang-switch-tip")));
        imp.support_btn.set_label(&crate::tr("support-forum"));
        imp.recheck_btn.set_label(&crate::tr("recheck-system"));
        imp.recheck_btn
            .set_tooltip_text(Some(&crate::tr("recheck-system-tip")));
        imp.checks_group.set_title(&crate::tr("checks-group-title"));
        imp.checks_group
            .set_description(Some(&crate::tr("checks-group-desc")));
        imp.gpu_row.set_title(&crate::tr("gpu-plan-title"));
    }

    pub fn focus_target(&self) -> gtk4::Widget {
        self.imp().title_label.clone().upcast()
    }

    pub fn connect_recheck<F: Fn() + 'static>(&self, cb: F) {
        self.imp().recheck_btn.connect_clicked(move |_| cb());
    }

    pub fn connect_language_toggle<F: Fn() + 'static>(&self, cb: F) {
        self.imp().lang_btn.connect_clicked(move |_| cb());
    }

    fn load_logo(&self, branding: &DistroBranding) {
        let imp = self.imp();
        if !branding.logo_path.is_empty() {
            let p = Path::new(&branding.logo_path);
            if p.is_file() {
                if let Ok(tex) = gtk4::gdk::Texture::from_file(&gio::File::for_path(p)) {
                    imp.logo_image.set_paintable(Some(&tex));
                    return;
                }
            }
        }
        if let Ok(bytes) = gio::resources_lookup_data(
            "/com/parchlinux/installer/assets/parch-logo.svg",
            gio::ResourceLookupFlags::NONE,
        ) {
            if let Ok(tex) = gtk4::gdk::Texture::from_bytes(&bytes) {
                imp.logo_image.set_paintable(Some(&tex));
                return;
            }
        }
        imp.logo_image.set_icon_name(Some(&branding.logo_icon));
    }

    pub fn update_probe(&self, probe: &SystemProbe, cfg: &Value, online_mode: bool) {
        let imp = self.imp();

        while let Some(child) = imp.specs_box.first_child() {
            imp.specs_box.remove(&child);
        }
        let primary_disk = probe
            .disks
            .iter()
            .find(|d| !d.is_live_media)
            .map(|d| format!("{} ({})", d.name, format_gib(d.size_bytes)))
            .unwrap_or_else(|| crate::tr("spec-no-disk"));
        let gpu_short = probe
            .gpus
            .first()
            .map(|g| g.vendor.to_uppercase())
            .unwrap_or_else(|| "VGA".to_string());
        let fw_chip = if probe.is_uefi { "UEFI" } else { "BIOS" };
        let specs = [
            fw_chip.to_string(),
            crate::tr_args("spec-cpu", &[("cores", &probe.cpu_cores.to_string())]),
            crate::tr_args("spec-ram", &[("ram", &format_gib(probe.total_ram_bytes))]),
            crate::tr_args("spec-gpu", &[("gpu", &gpu_short)]),
            crate::tr_args("spec-disk", &[("disk", &primary_disk)]),
        ];
        for text in specs {
            let lbl = gtk4::Label::new(Some(&text));
            lbl.add_css_class("spec-chip");
            imp.specs_box.append(&lbl);
        }

        let source_policy = get_str(cfg, "nvidia", "source", "auto").to_lowercase();
        let gpu_summary = match probe.nvidia_support {
            NvidiaSupport::None => crate::tr("gpu-none"),
            NvidiaSupport::LegacyDropped => crate::tr("gpu-legacy"),
            NvidiaSupport::SupportedOpen => {
                if source_policy == "nouveau" {
                    crate::tr("gpu-policy-nouveau")
                } else if source_policy == "none" {
                    crate::tr("gpu-policy-none")
                } else if !probe.internet_connected {
                    crate::tr("gpu-offline")
                } else if !online_mode {
                    crate::tr("gpu-online-off")
                } else {
                    let prime = if probe.has_hybrid_gpu {
                        " + PRIME hybrid"
                    } else {
                        ""
                    };
                    crate::tr_args("gpu-online-on", &[("prime", prime)])
                }
            }
        };
        imp.gpu_row.set_subtitle(&gpu_summary);
        set_a11y_label(
            &*imp.gpu_row,
            &crate::tr("gpu-plan-title"),
            Some(&gpu_summary),
        );

        let mut old_rows = imp.dynamic_rows.borrow_mut();
        for r in old_rows.drain(..) {
            imp.checks_group.remove(&r);
        }

        for chk in &probe.checks {
            let (icon_name, css_cls, tag_key) = match chk.status {
                CheckStatus::Pass => ("object-select-symbolic", "status-pass", "status-ok"),
                CheckStatus::Warn => ("emblem-important-symbolic", "status-warn", "status-warn"),
                CheckStatus::Fail => ("process-stop-symbolic", "status-fail", "status-fail"),
            };
            let tag_text = crate::tr(tag_key);
            let title_key = format!("check-title-{}", chk.key);
            let title_tr = crate::tr(&title_key);
            let display_title = if crate::is_persian() && title_tr != title_key {
                title_tr
            } else {
                chk.title.clone()
            };
            let row = adw::ActionRow::builder()
                .title(&display_title)
                .subtitle(&chk.details)
                .build();
            row.add_prefix(&gtk4::Image::from_icon_name(icon_name));
            let pill = gtk4::Label::builder()
                .label(&tag_text)
                .valign(gtk4::Align::Center)
                .build();
            pill.add_css_class("status-pill");
            pill.add_css_class(css_cls);
            row.add_suffix(&pill);
            set_a11y_label(
                &row,
                &format!("{display_title}: {tag_text}"),
                Some(&chk.details),
            );
            imp.checks_group.add(&row);
            old_rows.push(row);
        }
    }
}
