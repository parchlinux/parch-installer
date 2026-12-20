use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;
use libadwaita::subclass::prelude::*;
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use crate::{announce_text, is_english, set_a11y_label, tr, tr_args, InstallerState};
use parch_installer_core::config::{get_str, DistroBranding};
use parch_installer_core::model::{NvidiaSupport, PartitionMode};
use parch_installer_core::plugins::{ChoicePluginSpec, LoadedScriptPlugin};

mod sum_imp {
    use super::*;

    #[derive(Default, gtk4::CompositeTemplate)]
    #[template(resource = "/com/parchlinux/installer/ui/summary_page.ui")]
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
        obj.apply_translations(branding);
        obj
    }

    pub fn apply_translations(&self, branding: &DistroBranding) {
        let imp = self.imp();
        imp.title_label.set_text(&tr("summary-page-title"));
        imp.subtitle_label.set_text(&tr_args(
            "summary-subtitle",
            &[("distro", &branding.distro_label)],
        ));
        imp.disk_warning_banner.set_title(&tr("summary-warning"));
        imp.summary_group.set_title(&tr("summary-group"));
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
        self.apply_translations(&st.branding);
        let imp = self.imp();
        for r in imp.rows.borrow_mut().drain(..) {
            imp.summary_group.remove(&r);
        }

        self.add_row(
            &tr("summary-row-distro"),
            &st.branding.distro_label,
            "applications-system-symbolic",
        );

        let is_online = st.request.parch.online_mode && st.probe.internet_connected;
        let mode_desc = if is_online && st.request.parch.get_latest_packages {
            tr("summary-src-online-latest")
        } else if is_online {
            tr("summary-src-online-drivers")
        } else {
            tr("summary-src-offline")
        };
        self.add_row(
            &tr("summary-row-source"),
            &mode_desc,
            "preferences-system-network-symbolic",
        );

        self.add_row(
            &tr("summary-row-locale"),
            &tr_args(
                "summary-loc-details",
                &[
                    ("tz", &st.request.timezone),
                    ("locale", &st.request.locale),
                    ("kb", &st.request.keyboard_layout),
                ],
            ),
            "preferences-desktop-locale-symbolic",
        );

        let sp = &st.request.storage;
        let storage_desc = match sp.mode {
            PartitionMode::Erase => {
                let mut extras = String::new();
                if sp.erase_separate_home {
                    let gib = format!("{:.1}", sp.erase_root_size_mib as f64 / 1024.0);
                    extras.push_str(&tr_args("summary-extra-sep-home", &[("gib", &gib)]));
                }
                if sp.encrypt {
                    extras.push_str(&tr("summary-extra-luks"));
                }
                let use_raid = sp.raid_enabled
                    && sp.raid_level != parch_installer_core::model::RaidLevel::None;
                let need_lvm = sp.erase_use_lvm
                    || (sp.encrypt && (sp.swap_mode.is_partition() || sp.erase_separate_home))
                    || (use_raid && (sp.swap_mode.is_partition() || sp.erase_separate_home));
                if need_lvm {
                    let vg = if sp.erase_vg_name.trim().is_empty() {
                        "vgparch"
                    } else {
                        sp.erase_vg_name.trim()
                    };
                    extras.push_str(&tr_args("summary-extra-lvm", &[("vg", vg)]));
                }
                if use_raid {
                    let disks_joined = sp.raid_disks.join(", ");
                    extras.push_str(&tr_args(
                        "summary-extra-raid",
                        &[("level", sp.raid_level.label()), ("disks", &disks_joined)],
                    ));
                }
                let target_label = if sp.raid_enabled && !sp.raid_disks.is_empty() {
                    format!("RAID ({})", sp.raid_disks.join(", "))
                } else {
                    sp.target_disk.clone()
                };
                tr_args(
                    "summary-storage-erase",
                    &[
                        ("disk", &target_label),
                        ("fs", sp.filesystem.as_str()),
                        ("extras", &extras),
                        ("swap", sp.swap_mode.as_str()),
                    ],
                )
            }
            PartitionMode::Alongside => {
                if let Some(ref al) = sp.alongside {
                    let gib = format!("{:.1}", al.new_root_size_mib as f64 / 1024.0);
                    tr_args(
                        "summary-storage-alongside",
                        &[
                            ("disk", &al.disk_path),
                            ("gib", &gib),
                            ("fs", al.filesystem.as_str()),
                        ],
                    )
                } else {
                    tr("summary-storage-alongside-short")
                }
            }
            PartitionMode::Refresh => {
                if let Some(ref hm) = sp.refresh_home_migration {
                    let gib = format!("{:.1}", hm.new_home_size_mib as f64 / 1024.0);
                    tr_args(
                        "summary-storage-refresh-mig",
                        &[
                            ("root", &sp.refresh_root_partition),
                            ("fs", sp.filesystem.as_str()),
                            ("home", &hm.new_home_partition),
                            ("gib", &gib),
                        ],
                    )
                } else if !sp.refresh_home_partition.is_empty() {
                    tr_args(
                        "summary-storage-refresh-sep",
                        &[
                            ("root", &sp.refresh_root_partition),
                            ("fs", sp.filesystem.as_str()),
                            ("home", &sp.refresh_home_partition),
                        ],
                    )
                } else {
                    tr_args(
                        "summary-storage-refresh",
                        &[
                            ("root", &sp.refresh_root_partition),
                            ("fs", sp.filesystem.as_str()),
                        ],
                    )
                }
            }
            PartitionMode::Manual => {
                let root_p = sp
                    .manual
                    .as_ref()
                    .map(|m| m.root_partition.as_str())
                    .unwrap_or("");
                tr_args(
                    "summary-storage-manual",
                    &[
                        ("root", root_p),
                        ("fs", sp.filesystem.as_str()),
                        ("ops", &sp.operations.len().to_string()),
                    ],
                )
            }
        };
        self.add_row(
            &tr("summary-row-storage"),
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
                &tr_args("summary-row-action", &[("num", &(i + 1).to_string())]),
                &txt,
                "drive-harddisk-symbolic",
            );
        }

        self.add_row(
            &tr("summary-row-user"),
            &tr_args(
                "summary-user-details",
                &[
                    ("user", &st.request.user.username),
                    ("host", &st.request.user.hostname),
                ],
            ),
            "avatar-default-symbolic",
        );

        let nv_policy = get_str(&st.cfg, "nvidia", "source", "auto").to_lowercase();
        let nv_desc = match st.probe.nvidia_support {
            NvidiaSupport::None => tr("summary-gpu-none"),
            NvidiaSupport::LegacyDropped => tr("summary-gpu-legacy"),
            NvidiaSupport::SupportedOpen => {
                if nv_policy == "nouveau" || nv_policy == "none" {
                    tr("summary-gpu-policy")
                } else if is_online && matches!(nv_policy.as_str(), "auto" | "open") {
                    tr("summary-gpu-online")
                } else if !st.probe.internet_connected {
                    tr("summary-gpu-offline")
                } else {
                    tr("summary-gpu-online-off")
                }
            }
        };
        self.add_row(&tr("summary-row-gpu"), &nv_desc, "computer-symbolic");

        let bl_name = match st.request.parch.bootloader {
            parch_installer_core::model::BootloaderBackend::Refind if st.probe.is_uefi => {
                tr("summary-bl-refind")
            }
            parch_installer_core::model::BootloaderBackend::Refind => tr("summary-bl-grub-bios"),
            parch_installer_core::model::BootloaderBackend::Grub => {
                if st.request.parch.effective_target_uefi(&st.probe) {
                    tr("summary-bl-grub-uefi")
                } else {
                    tr("summary-bl-grub-bios")
                }
            }
        };
        let on_txt = tr("summary-on");
        let off_txt = tr("summary-off");
        let bat_txt = if st.request.parch.battery_guard {
            format!("{}%", st.request.parch.battery_limit)
        } else {
            off_txt.clone()
        };
        self.add_row(
            &tr("summary-row-boot"),
            &tr_args(
                "summary-boot-details",
                &[
                    ("bl", &bl_name),
                    ("rtc", st.request.parch.rtc_mode.as_str()),
                    (
                        "zram",
                        if st.request.parch.enable_zram {
                            &on_txt
                        } else {
                            &off_txt
                        },
                    ),
                    (
                        "hidpi",
                        if st.request.parch.hidpi_autoscale {
                            &on_txt
                        } else {
                            &off_txt
                        },
                    ),
                    ("bat", &bat_txt),
                ],
            ),
            "preferences-system-symbolic",
        );

        for (pid, ans) in &st.request.plugin_answers {
            if let Some(spec) = choices.get(pid) {
                let sel_id = ans.get("selected").and_then(|v| v.as_str()).unwrap_or("");
                if let Some(opt) = spec.options.iter().find(|o| o.id == sel_id) {
                    let mut details = tr_args("summary-selected", &[("opt", &opt.title)]);
                    if !opt.packages_install.is_empty() && is_online {
                        details.push_str(&tr_args(
                            "summary-install-pkgs",
                            &[("pkgs", &opt.packages_install.join(", "))],
                        ));
                    }
                    if !opt.packages_remove.is_empty() {
                        details.push_str(&tr_args(
                            "summary-remove-pkgs",
                            &[("pkgs", &opt.packages_remove.join(", "))],
                        ));
                    }
                    self.add_row(
                        &tr_args("summary-addon", &[("title", &spec.step_title)]),
                        &details,
                        "system-run-symbolic",
                    );
                }
            } else if let Some(loaded) = scripts.get(pid) {
                let summary_vals: Vec<String> =
                    ans.iter().map(|(k, v)| format!("{k}={v}")).collect();
                self.add_row(
                    &tr_args("summary-plugin", &[("title", &loaded.manifest.step_title)]),
                    &summary_vals.join(" | "),
                    "system-run-symbolic",
                );
            }
        }
    }
}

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
        let obj: Self = glib::Object::new();
        let imp = obj.imp();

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
        obj.apply_translations(branding);

        let obj_c = obj.clone();
        obj.imp().save_log_btn.connect_clicked(move |btn| {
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
            imp.status_page.set_title(&title);
            imp.status_page.set_description(Some(&subtitle));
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
        let t = title
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| {
                if ok {
                    imp.branding_title.borrow().clone()
                } else {
                    tr("finished-failed")
                }
            });
        let d = details
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| imp.branding_subtitle.borrow().clone());

        *imp.latest_error.borrow_mut() = format!("{t}\n\n{d}\n\n--- Log ---\n{full_log}");

        if ok {
            imp.status_page
                .set_icon_name(Some("object-select-symbolic"));
            imp.status_page.set_title(&t);
            imp.status_page.set_description(Some(&d));
            imp.save_log_btn.set_visible(false);
            imp.support_btn.set_visible(false);
            imp.reboot_btn.set_visible(true);
            announce_text(&*imp.status_page, &t, true);
        } else {
            imp.status_page.set_icon_name(Some("process-stop-symbolic"));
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
