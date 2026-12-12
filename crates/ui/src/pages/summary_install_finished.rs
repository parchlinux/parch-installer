use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;
use libadwaita::subclass::prelude::*;
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use crate::{announce_text, set_a11y_label, InstallerState};
use parch_installer_core::config::{get_str, DistroBranding};
use parch_installer_core::model::{NvidiaSupport, PartitionMode};
use parch_installer_core::plugins::{ChoicePluginSpec, LoadedScriptPlugin};

mod sum_imp {
    use super::*;

    #[derive(Default, gtk4::CompositeTemplate)]
    #[template(resource = "/org/parchlinux/Installer/ui/summary_page.ui")]
    pub struct SummaryPage {
        #[template_child]
        pub title_label: TemplateChild<gtk4::Label>,
        #[template_child]
        pub subtitle_label: TemplateChild<gtk4::Label>,
        #[template_child]
        pub disk_warning_banner: TemplateChild<adw::Banner>,
        #[template_child]
        pub summary_group: TemplateChild<adw::PreferencesGroup>,

        pub rows: RefCell<Vec<adw::ActionRow>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for SummaryPage {
        const NAME: &'static str = "ParchSummaryPage";
        type Type = super::SummaryPage;
        type ParentType = adw::Bin;

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();
        }
        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }
    impl ObjectImpl for SummaryPage {}
    impl WidgetImpl for SummaryPage {}
    impl BinImpl for SummaryPage {}
}

glib::wrapper! {
    pub struct SummaryPage(ObjectSubclass<sum_imp::SummaryPage>)
        @extends adw::Bin, gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget;
}

impl SummaryPage {
    pub fn new(branding: &DistroBranding) -> Self {
        let obj: Self = glib::Object::new();
        obj.imp().subtitle_label.set_text(&format!(
            "Review all configuration details before installing {}.",
            branding.distro_label
        ));
        obj
    }

    pub fn focus_target(&self) -> gtk4::Widget {
        self.imp().title_label.clone().upcast()
    }

    fn add_row(&self, title: &str, subtitle: &str, icon_name: &str) {
        let imp = self.imp();
        let row = adw::ActionRow::builder()
            .title(title)
            .subtitle(subtitle)
            .build();
        row.add_prefix(&gtk4::Image::from_icon_name(icon_name));
        set_a11y_label(&row, title, Some(subtitle));
        imp.summary_group.add(&row);
        imp.rows.borrow_mut().push(row);
    }

    pub fn refresh(
        &self,
        st: &InstallerState,
        choices: &BTreeMap<String, ChoicePluginSpec>,
        scripts: &BTreeMap<String, LoadedScriptPlugin>,
    ) {
        let imp = self.imp();
        for r in imp.rows.borrow_mut().drain(..) {
            imp.summary_group.remove(&r);
        }

        self.add_row(
            "Target Edition",
            &st.branding.distro_label,
            "applications-system-symbolic",
        );

        let is_online = st.request.parch.online_mode && st.probe.internet_connected;
        let mode_desc = if is_online && st.request.parch.get_latest_packages {
            "Online Mode (update outdated packages from repositories; keep up-to-date packages from live FS)"
        } else if is_online {
            "Online Mode (drivers/add-ons enabled; using live FS base packages)"
        } else {
            "Offline Mode (installing directly from live ISO filesystem)"
        };
        self.add_row(
            "Installation Source and Updates",
            mode_desc,
            "network-transmit-receive-symbolic",
        );

        self.add_row(
            "Location and Keyboard",
            &format!(
                "Timezone: {} | Locale: {} | Keyboard: {}",
                st.request.timezone, st.request.locale, st.request.keyboard_layout
            ),
            "preferences-desktop-locale-symbolic",
        );

        let sp = &st.request.storage;
        let storage_desc = match sp.mode {
            PartitionMode::Erase => {
                let enc = if sp.encrypt {
                    " + LUKS2 encryption"
                } else {
                    ""
                };
                let sep = if sp.erase_separate_home {
                    format!(
                        " + Separate ext4 /home (Root: {:.1} GiB)",
                        sp.erase_root_size_mib as f64 / 1024.0
                    )
                } else {
                    String::new()
                };
                format!(
                    "Erase {} | Filesystem: {}{sep}{enc} | Swap: {}",
                    sp.target_disk,
                    sp.filesystem.as_str(),
                    sp.swap_mode.as_str()
                )
            }
            PartitionMode::Alongside => {
                if let Some(ref al) = sp.alongside {
                    format!(
                        "Install Alongside on {} (Parch: {:.1} GiB {}, Existing EFI preserved)",
                        al.disk_path,
                        al.new_root_size_mib as f64 / 1024.0,
                        al.filesystem.as_str()
                    )
                } else {
                    "Install Alongside (Dual-Boot)".to_string()
                }
            }
            PartitionMode::Refresh => {
                if let Some(ref hm) = sp.refresh_home_migration {
                    format!(
                        "Refresh {} ({}) | Copy /home -> new separate partition {} ({:.1} GiB ext4)",
                        sp.refresh_root_partition,
                        sp.filesystem.as_str(),
                        hm.new_home_partition,
                        hm.new_home_size_mib as f64 / 1024.0
                    )
                } else if !sp.refresh_home_partition.is_empty() {
                    format!(
                        "Refresh {} ({}) | Preserve separate /home on {}",
                        sp.refresh_root_partition,
                        sp.filesystem.as_str(),
                        sp.refresh_home_partition
                    )
                } else {
                    format!(
                        "Refresh {} ({}) | Preserve /home user data",
                        sp.refresh_root_partition,
                        sp.filesystem.as_str()
                    )
                }
            }
            PartitionMode::Manual => {
                let root_p = sp
                    .manual
                    .as_ref()
                    .map(|m| m.root_partition.as_str())
                    .unwrap_or("");
                format!(
                    "Manual layout on root {root_p} ({}) | {} queued operation(s)",
                    sp.filesystem.as_str(),
                    sp.operations.len()
                )
            }
        };
        self.add_row(
            "Storage and Partitioning",
            &storage_desc,
            "drive-harddisk-symbolic",
        );

        for (i, op) in sp.operations.iter().enumerate() {
            let txt = if op.summary.is_empty() {
                format!("{:?}: {}", op.kind, op.disk_path)
            } else {
                op.summary.clone()
            };
            self.add_row(
                &format!("Disk Action {}", i + 1),
                &txt,
                "drive-harddisk-symbolic",
            );
        }

        self.add_row(
            "Account and Hostname",
            &format!(
                "User: {} (sudo via wheel; root locked) | Hostname: {}",
                st.request.user.username, st.request.user.hostname
            ),
            "avatar-default-symbolic",
        );

        let nv_policy = get_str(&st.cfg, "nvidia", "source", "auto");
        let nv_desc = match st.probe.nvidia_support {
            NvidiaSupport::None => "Standard open-source graphics (no NVIDIA GPU)",
            NvidiaSupport::LegacyDropped => "Legacy NVIDIA GPU detected (kernel nouveau)",
            NvidiaSupport::SupportedOpen => {
                if is_online && nv_policy == "auto" {
                    "NVIDIA Turing+ detected (nvidia-open will be installed online)"
                } else if nv_policy == "nouveau" {
                    "NVIDIA Turing+ detected (configured to use in-kernel nouveau)"
                } else if !st.probe.internet_connected {
                    "NVIDIA Turing+ detected (offline: using in-kernel nouveau)"
                } else {
                    "NVIDIA Turing+ detected (Online Mode off: using in-kernel nouveau)"
                }
            }
        };
        self.add_row("Graphics and Drivers", nv_desc, "video-display-symbolic");

        let bl_name = if st.request.parch.bootloader
            == parch_installer_core::model::BootloaderBackend::Refind
        {
            "rEFInd (UEFI)"
        } else {
            "GRUB"
        };
        self.add_row(
            "Bootloader and System Tuning",
            &format!(
                "Bootloader: {bl_name} | RTC: {} | ZRAM: {} | HiDPI: {} | Battery Guard: {}",
                st.request.parch.rtc_mode.as_str(),
                if st.request.parch.enable_zram {
                    "On"
                } else {
                    "Off"
                },
                if st.request.parch.hidpi_autoscale {
                    "On"
                } else {
                    "Off"
                },
                if st.request.parch.battery_guard {
                    format!("{}%", st.request.parch.battery_limit)
                } else {
                    "Off".to_string()
                }
            ),
            "preferences-system-symbolic",
        );

        for (pid, ans) in &st.request.plugin_answers {
            if let Some(spec) = choices.get(pid) {
                let sel_id = ans.get("selected").and_then(|v| v.as_str()).unwrap_or("");
                if let Some(opt) = spec.options.iter().find(|o| o.id == sel_id) {
                    let mut details = format!("Selected: {}", opt.title);
                    if !opt.packages_install.is_empty() && is_online {
                        details
                            .push_str(&format!(" | Install: {}", opt.packages_install.join(", ")));
                    }
                    if !opt.packages_remove.is_empty() {
                        details.push_str(&format!(" | Remove: {}", opt.packages_remove.join(", ")));
                    }
                    self.add_row(
                        &format!("Add-on: {}", spec.step_title),
                        &details,
                        "application-x-addon-symbolic",
                    );
                }
            } else if let Some(loaded) = scripts.get(pid) {
                let summary_vals: Vec<String> =
                    ans.iter().map(|(k, v)| format!("{k}={v}")).collect();
                self.add_row(
                    &format!("Plugin: {}", loaded.manifest.step_title),
                    &summary_vals.join(" | "),
                    "application-x-addon-symbolic",
                );
            }
        }
    }
}

mod inst_imp {
    use super::*;

    #[derive(Default, gtk4::CompositeTemplate)]
    #[template(resource = "/org/parchlinux/Installer/ui/install_page.ui")]
    pub struct InstallPage {
        #[template_child]
        pub title_label: TemplateChild<gtk4::Label>,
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
        pub copy_log_btn: TemplateChild<gtk4::Button>,
        #[template_child]
        pub log_view: TemplateChild<gtk4::TextView>,

        pub slide_cards: RefCell<Vec<gtk4::Widget>>,
        pub slide_dots: RefCell<Vec<gtk4::Button>>,
        pub stepper_pills: RefCell<Vec<gtk4::Label>>,
        pub timer_id: RefCell<Option<glib::SourceId>>,
        pub user_paused: Cell<bool>,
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

impl InstallPage {
    pub fn new(cfg: &toml::Value) -> Self {
        let obj: Self = glib::Object::new();
        let imp = obj.imp();

        let step_names = [
            "1. Disks",
            "2. RootFS",
            "3. Updates",
            "4. System",
            "5. Bootloader",
            "6. Cleanup",
        ];
        for name in step_names {
            let lbl = gtk4::Label::new(Some(name));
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
                    .unwrap_or("system-software-install-symbolic");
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
        imp.copy_log_btn.connect_clicked(move |_| {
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
        imp.phase_label.set_text(title);
        let clamped = progress.clamp(0.0, 1.0);
        imp.progress_bar.set_fraction(clamped);
        imp.progress_bar
            .set_text(Some(&format!("{}%", (clamped * 100.0) as i32)));
        set_a11y_label(
            &*imp.progress_bar,
            &format!("Installation Progress: {}%", (clamped * 100.0) as i32),
            Some(title),
        );
        announce_text(&*imp.phase_label, title, false);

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

mod fin_imp {
    use super::*;

    #[derive(Default, gtk4::CompositeTemplate)]
    #[template(resource = "/org/parchlinux/Installer/ui/finished_page.ui")]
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

impl FinishedPage {
    pub fn new(branding: &DistroBranding) -> Self {
        let obj: Self = glib::Object::new();
        let imp = obj.imp();
        *imp.branding_title.borrow_mut() = branding.finished_title.clone();
        *imp.branding_subtitle.borrow_mut() = branding.finished_subtitle.clone();
        imp.status_page.set_title(&branding.finished_title);
        imp.status_page
            .set_description(Some(&branding.finished_subtitle));

        let obj_c = obj.clone();
        imp.save_log_btn.connect_clicked(move |btn| {
            let err_text = obj_c.imp().latest_error.borrow().clone();
            let home = std::env::var("HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|_| PathBuf::from("/tmp"));
            let desktop = home.join("Desktop");
            let out_dir = if desktop.is_dir() { desktop } else { home };
            let out_path = out_dir.join("parch-installer-error.log");
            let _ = fs::write(&out_path, &err_text);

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
        let t = title
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| {
                if ok {
                    imp.branding_title.borrow().clone()
                } else {
                    "Installation Failed".to_string()
                }
            });
        let d = details
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| imp.branding_subtitle.borrow().clone());

        *imp.latest_error.borrow_mut() = format!("{t}\n\n{d}\n\n--- Log ---\n{full_log}");

        if ok {
            imp.status_page.set_icon_name(Some("emblem-ok-symbolic"));
            imp.status_page.set_title(&t);
            imp.status_page.set_description(Some(&d));
            imp.save_log_btn.set_visible(false);
            imp.support_btn.set_visible(false);
            imp.reboot_btn.set_visible(true);
            announce_text(&*imp.status_page, &t, true);
        } else {
            imp.status_page.set_icon_name(Some("dialog-error-symbolic"));
            imp.status_page.set_title(&t);
            imp.status_page.set_description(Some(&d));
            imp.save_log_btn.set_visible(true);
            imp.support_btn.set_visible(true);
            imp.reboot_btn.set_visible(false);
            announce_text(
                &*imp.status_page,
                &format!("Installation failed: {t}"),
                true,
            );
        }
    }
}
