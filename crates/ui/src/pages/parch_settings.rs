use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;
use libadwaita::subclass::prelude::*;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use crate::{configure_combo_row, SharedState};
use parch_installer_core::config::{get_bool, get_f64, get_str, get_str_list, get_u64};
use parch_installer_core::model::{BootloaderBackend, GrubMode, NvidiaSupport, RtcMode};

mod imp {
    use super::*;

    #[derive(Default, gtk4::CompositeTemplate)]
    #[template(resource = "/org/parchlinux/Installer/ui/parch_settings_page.ui")]
    pub struct ParchSettingsPage {
        #[template_child]
        pub title_label: TemplateChild<gtk4::Label>,
        #[template_child]
        pub subtitle_label: TemplateChild<gtk4::Label>,
        #[template_child]
        pub online_group: TemplateChild<adw::PreferencesGroup>,
        #[template_child]
        pub online_mode_row: TemplateChild<adw::SwitchRow>,
        #[template_child]
        pub get_latest_row: TemplateChild<adw::SwitchRow>,
        #[template_child]
        pub nvidia_status_row: TemplateChild<adw::ActionRow>,
        #[template_child]
        pub bootloader_group: TemplateChild<adw::PreferencesGroup>,
        #[template_child]
        pub bootloader_row: TemplateChild<adw::ComboRow>,
        #[template_child]
        pub grub_mode_row: TemplateChild<adw::ComboRow>,
        #[template_child]
        pub migration_group: TemplateChild<adw::PreferencesGroup>,
        #[template_child]
        pub migration_row: TemplateChild<adw::SwitchRow>,
        #[template_child]
        pub migration_detected_row: TemplateChild<adw::ActionRow>,
        #[template_child]
        pub clock_group: TemplateChild<adw::PreferencesGroup>,
        #[template_child]
        pub rtc_auto_row: TemplateChild<adw::ActionRow>,
        #[template_child]
        pub rtc_auto_btn: TemplateChild<gtk4::CheckButton>,
        #[template_child]
        pub rtc_local_row: TemplateChild<adw::ActionRow>,
        #[template_child]
        pub rtc_local_btn: TemplateChild<gtk4::CheckButton>,
        #[template_child]
        pub rtc_utc_row: TemplateChild<adw::ActionRow>,
        #[template_child]
        pub rtc_utc_btn: TemplateChild<gtk4::CheckButton>,
        #[template_child]
        pub general_group: TemplateChild<adw::PreferencesGroup>,
        #[template_child]
        pub hidpi_row: TemplateChild<adw::SwitchRow>,
        #[template_child]
        pub zram_row: TemplateChild<adw::SwitchRow>,
        #[template_child]
        pub battery_group: TemplateChild<adw::PreferencesGroup>,
        #[template_child]
        pub battery_switch: TemplateChild<adw::SwitchRow>,
        #[template_child]
        pub battery_limit_row: TemplateChild<adw::SpinRow>,

        pub bootloader_choices: RefCell<Vec<BootloaderBackend>>,
        pub syncing_ui: Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for ParchSettingsPage {
        const NAME: &'static str = "ParchSettingsPage";
        type Type = super::ParchSettingsPage;
        type ParentType = adw::Bin;

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();
        }
        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }
    impl ObjectImpl for ParchSettingsPage {}
    impl WidgetImpl for ParchSettingsPage {}
    impl BinImpl for ParchSettingsPage {}
}

glib::wrapper! {
    pub struct ParchSettingsPage(ObjectSubclass<imp::ParchSettingsPage>)
        @extends adw::Bin, gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget;
}

impl ParchSettingsPage {
    pub fn new<F: Fn(bool) + 'static>(state: SharedState, on_online_changed: F) -> Self {
        let obj: Self = glib::Object::new();
        let imp = obj.imp();
        let on_online_cb = Rc::new(on_online_changed);
        *imp.bootloader_choices.borrow_mut() = vec![BootloaderBackend::Grub];

        {
            let mut st = state.borrow_mut();
            let cfg = st.cfg.clone();
            let default_online = get_bool(&cfg, "parch", "default_online_mode", true);
            let default_latest = get_bool(&cfg, "parch", "default_get_latest_packages", true);
            let internet_ok = st.probe.internet_connected;

            st.request.parch.online_mode = internet_ok && default_online;
            st.request.parch.get_latest_packages = default_latest;
            st.request.parch.rtc_mode = match get_str(&cfg, "parch", "default_rtc_mode", "auto") {
                "localtime" => RtcMode::Localtime,
                "utc" => RtcMode::Utc,
                _ => RtcMode::Auto,
            };
            st.request.parch.hidpi_autoscale =
                get_bool(&cfg, "parch", "default_hidpi_autoscale", true);
            st.request.parch.battery_guard =
                get_bool(&cfg, "parch", "default_battery_guard", false);
            st.request.parch.battery_limit =
                get_u64(&cfg, "parch", "default_battery_limit", 80).clamp(50, 100) as u8;
            st.request.parch.enable_zram = get_bool(&cfg, "parch", "default_zram", true);

            let bl_default = match get_str(&cfg, "bootloader", "backend", "refind") {
                "grub" => BootloaderBackend::Grub,
                _ if st.probe.is_uefi => BootloaderBackend::Refind,
                _ => BootloaderBackend::Grub,
            };
            st.request.parch.bootloader = bl_default;
            let gm_default = match get_str(&cfg, "bootloader", "grub_mode", "auto") {
                "uefi" => GrubMode::Uefi,
                "bios" => GrubMode::Bios,
                _ if st.probe.is_uefi => GrubMode::Uefi,
                _ => GrubMode::Bios,
            };
            st.request.parch.grub_mode = gm_default;

            // Bootloader selector
            let exp_enabled = get_bool(&cfg, "bootloader", "experimental_enabled", true);
            let allow_sel = get_bool(&cfg, "bootloader", "allow_user_selection", true);
            let allowed = get_str_list(&cfg, "bootloader", "allowed_backends");
            let mut backend_selector_visible = false;

            if exp_enabled && allow_sel {
                let mut opts = Vec::new();
                for item in allowed {
                    match item.as_str() {
                        "refind" if st.probe.is_uefi => {
                            opts.push(BootloaderBackend::Refind);
                        }
                        "grub" => {
                            opts.push(BootloaderBackend::Grub);
                        }
                        _ => {}
                    }
                }
                if !opts.is_empty() {
                    configure_combo_row(&imp.bootloader_row, false);
                    *imp.bootloader_choices.borrow_mut() = opts;
                    backend_selector_visible = true;
                }
            }
            imp.bootloader_row.set_visible(backend_selector_visible);
            configure_combo_row(&imp.grub_mode_row, false);
            imp.bootloader_group.set_visible(
                backend_selector_visible || st.request.parch.bootloader == BootloaderBackend::Grub,
            );

            let allow_mig = get_bool(&cfg, "parch", "allow_migration", true);
            imp.migration_group.set_visible(allow_mig);
            imp.migration_row.set_visible(allow_mig);
            imp.migration_row
                .set_active(st.request.parch.enable_migration);

            match st.request.parch.rtc_mode {
                RtcMode::Auto => imp.rtc_auto_btn.set_active(true),
                RtcMode::Localtime => imp.rtc_local_btn.set_active(true),
                RtcMode::Utc => imp.rtc_utc_btn.set_active(true),
            }
            imp.rtc_auto_row
                .set_activatable_widget(Some(&*imp.rtc_auto_btn));
            imp.rtc_local_row
                .set_activatable_widget(Some(&*imp.rtc_local_btn));
            imp.rtc_utc_row
                .set_activatable_widget(Some(&*imp.rtc_utc_btn));

            imp.hidpi_row.set_active(st.request.parch.hidpi_autoscale);
            imp.zram_row.set_active(st.request.parch.enable_zram);

            imp.battery_group.set_sensitive(st.probe.has_battery);
            if !st.probe.has_battery {
                st.request.parch.battery_guard = false;
            }
            imp.battery_switch
                .set_active(st.request.parch.battery_guard);
            imp.battery_limit_row
                .set_value(st.request.parch.battery_limit as f64);
            imp.battery_limit_row
                .set_sensitive(st.request.parch.battery_guard);
        }

        obj.apply_translations(&state);

        // Signals
        {
            let st_c = Rc::clone(&state);
            let obj_c = obj.clone();
            let cb = Rc::clone(&on_online_cb);
            imp.online_mode_row.connect_active_notify(move |r| {
                if obj_c.imp().syncing_ui.get() {
                    return;
                }
                let new_online = {
                    let mut st = st_c.borrow_mut();
                    let active = r.is_active() && st.probe.internet_connected;
                    st.request.parch.online_mode = active;
                    active
                };
                obj_c.refresh_from_shared(&st_c);
                cb(new_online);
            });
        }

        {
            let st_c = Rc::clone(&state);
            let obj_c = obj.clone();
            imp.get_latest_row.connect_active_notify(move |r| {
                if obj_c.imp().syncing_ui.get() {
                    return;
                }
                st_c.borrow_mut().request.parch.get_latest_packages = r.is_active();
            });
        }

        {
            let obj_c = obj.clone();
            let st_c = Rc::clone(&state);
            let gm_row = imp.grub_mode_row.clone();
            imp.bootloader_row.connect_selected_notify(move |r| {
                if obj_c.imp().syncing_ui.get() {
                    return;
                }
                let idx = r.selected() as usize;
                if let Some(&b) = obj_c.imp().bootloader_choices.borrow().get(idx) {
                    let mut st = st_c.borrow_mut();
                    st.request.parch.bootloader = b;
                    Self::update_grub_mode_ui(
                        &gm_row,
                        b,
                        st.request.parch.grub_mode,
                        st.probe.is_uefi,
                    );
                }
            });
        }

        {
            let obj_c = obj.clone();
            let st_c = Rc::clone(&state);
            imp.grub_mode_row.connect_selected_notify(move |r| {
                if obj_c.imp().syncing_ui.get() {
                    return;
                }
                let mode = if r.selected() == 1 {
                    GrubMode::Bios
                } else {
                    GrubMode::Uefi
                };
                let mut st = st_c.borrow_mut();
                st.request.parch.grub_mode = mode;
                Self::update_grub_mode_ui(r, st.request.parch.bootloader, mode, st.probe.is_uefi);
            });
        }

        {
            let st_c = Rc::clone(&state);
            let obj_c = obj.clone();
            imp.migration_row.connect_active_notify(move |r| {
                if obj_c.imp().syncing_ui.get() {
                    return;
                }
                let act = r.is_active();
                st_c.borrow_mut().request.parch.enable_migration = act;
                obj_c.imp().migration_detected_row.set_sensitive(act);
            });
        }

        for (btn, mode) in [
            (&*imp.rtc_auto_btn, RtcMode::Auto),
            (&*imp.rtc_local_btn, RtcMode::Localtime),
            (&*imp.rtc_utc_btn, RtcMode::Utc),
        ] {
            let st_c = Rc::clone(&state);
            let obj_c = obj.clone();
            btn.connect_toggled(move |b| {
                if obj_c.imp().syncing_ui.get() || !b.is_active() {
                    return;
                }
                st_c.borrow_mut().request.parch.rtc_mode = mode;
            });
        }

        {
            let st_c = Rc::clone(&state);
            imp.hidpi_row.connect_active_notify(move |r| {
                st_c.borrow_mut().request.parch.hidpi_autoscale = r.is_active();
            });
        }

        {
            let st_c = Rc::clone(&state);
            imp.zram_row.connect_active_notify(move |r| {
                st_c.borrow_mut().request.parch.enable_zram = r.is_active();
            });
        }

        {
            let st_c = Rc::clone(&state);
            let spin = imp.battery_limit_row.clone();
            imp.battery_switch.connect_active_notify(move |r| {
                let act = r.is_active();
                st_c.borrow_mut().request.parch.battery_guard = act;
                spin.set_sensitive(act);
            });
        }

        {
            let st_c = Rc::clone(&state);
            imp.battery_limit_row.connect_value_notify(move |r| {
                st_c.borrow_mut().request.parch.battery_limit = r.value().clamp(50.0, 100.0) as u8;
            });
        }

        obj
    }

    pub fn apply_translations(&self, state: &SharedState) {
        let imp = self.imp();
        imp.title_label.set_text(&crate::tr("settings-page-title"));
        imp.subtitle_label
            .set_text(&crate::tr("settings-page-subtitle"));
        imp.online_group
            .set_title(&crate::tr("settings-online-group"));
        imp.online_group
            .set_description(Some(&crate::tr("settings-online-desc")));
        imp.online_mode_row
            .set_title(&crate::tr("settings-online-title"));
        imp.get_latest_row
            .set_title(&crate::tr("settings-latest-title"));
        imp.get_latest_row
            .set_subtitle(&crate::tr("settings-latest-desc"));
        imp.nvidia_status_row
            .set_title(&crate::tr("settings-nvidia-title"));
        imp.bootloader_group
            .set_title(&crate::tr("settings-bl-group"));
        imp.bootloader_group
            .set_description(Some(&crate::tr("settings-bl-desc")));
        imp.bootloader_row
            .set_title(&crate::tr("settings-bl-backend"));
        imp.grub_mode_row
            .set_title(&crate::tr("settings-grub-mode"));
        imp.migration_group
            .set_title(&crate::tr("settings-mig-group"));
        imp.migration_group
            .set_description(Some(&crate::tr("settings-mig-desc")));
        imp.migration_row.set_title(&crate::tr("settings-mig-row"));
        imp.migration_row
            .set_subtitle(&crate::tr("settings-mig-row-sub"));
        imp.migration_detected_row
            .set_title(&crate::tr("settings-mig-detected"));
        imp.clock_group
            .set_title(&crate::tr("settings-clock-group"));
        imp.clock_group
            .set_description(Some(&crate::tr("settings-clock-desc")));
        imp.rtc_auto_row.set_title(&crate::tr("settings-rtc-auto"));
        imp.rtc_local_row
            .set_title(&crate::tr("settings-rtc-local"));
        imp.rtc_utc_row.set_title(&crate::tr("settings-rtc-utc"));
        imp.rtc_utc_row
            .set_subtitle(&crate::tr("settings-rtc-utc-sub"));
        imp.general_group
            .set_title(&crate::tr("settings-general-group"));
        imp.hidpi_row.set_title(&crate::tr("settings-hidpi-title"));
        imp.hidpi_row.set_subtitle(&crate::tr("settings-hidpi-sub"));
        imp.zram_row.set_title(&crate::tr("settings-zram-title"));
        imp.battery_group
            .set_title(&crate::tr("settings-battery-group"));
        imp.battery_switch
            .set_title(&crate::tr("settings-battery-switch"));
        imp.battery_limit_row
            .set_title(&crate::tr("settings-battery-limit"));

        let (bootloader, grub_mode, host_uefi, has_battery, zram_gib) = {
            let st = state.borrow();
            let zram_frac = get_f64(&st.cfg, "parch", "zram_fraction", 0.5);
            let ram_gib = st.probe.total_ram_bytes as f64 / (1024.0 * 1024.0 * 1024.0);
            (
                st.request.parch.bootloader,
                st.request.parch.grub_mode,
                st.probe.is_uefi,
                st.probe.has_battery,
                (ram_gib * zram_frac).min(8.0),
            )
        };
        imp.zram_row.set_subtitle(&crate::tr_args(
            "settings-zram-sub",
            &[("gib", &format!("{zram_gib:.1}"))],
        ));
        if has_battery {
            imp.battery_group
                .set_description(Some(&crate::tr("settings-battery-desc")));
        } else {
            imp.battery_group
                .set_description(Some(&crate::tr("settings-battery-no-bat")));
        }

        imp.syncing_ui.set(true);
        let opts = imp.bootloader_choices.borrow().clone();
        if imp.bootloader_row.is_visible() && !opts.is_empty() {
            let labels: Vec<String> = opts
                .iter()
                .map(|b| match b {
                    BootloaderBackend::Refind => crate::tr("settings-bl-refind"),
                    BootloaderBackend::Grub if host_uefi => crate::tr("settings-bl-grub-uefi"),
                    BootloaderBackend::Grub => crate::tr("settings-bl-grub-bios"),
                })
                .collect();
            let refs: Vec<&str> = labels.iter().map(String::as_str).collect();
            imp.bootloader_row
                .set_model(Some(&gtk4::StringList::new(&refs)));
            if let Some(pos) = opts.iter().position(|b| *b == bootloader) {
                imp.bootloader_row.set_selected(pos as u32);
            }
        }
        let gm_uefi = crate::tr("settings-grub-uefi-opt");
        let gm_bios = crate::tr("settings-grub-bios-opt");
        imp.grub_mode_row
            .set_model(Some(&gtk4::StringList::new(&[&gm_uefi, &gm_bios])));
        imp.grub_mode_row
            .set_selected(if grub_mode == GrubMode::Bios { 1 } else { 0 });
        imp.syncing_ui.set(false);

        Self::update_grub_mode_ui(&imp.grub_mode_row, bootloader, grub_mode, host_uefi);
        self.refresh_from_shared(state);
    }

    pub fn focus_target(&self) -> gtk4::Widget {
        self.imp().title_label.clone().upcast()
    }

    pub fn refresh_from_shared(&self, state: &SharedState) {
        let (internet_ok, online_mode, get_latest, nv_support, nv_policy, win_det, mig_summary) = {
            let st = state.borrow();
            (
                st.probe.internet_connected,
                st.request.parch.online_mode,
                st.request.parch.get_latest_packages,
                st.probe.nvidia_support,
                get_str(&st.cfg, "nvidia", "source", "auto").to_string(),
                st.probe.windows_detected,
                Self::format_detected_systems(&st.probe),
            )
        };
        self.apply_network_and_nvidia_ui(
            internet_ok,
            online_mode,
            get_latest,
            nv_support,
            &nv_policy,
            win_det,
            &mig_summary,
        );
    }

    pub fn refresh_network_and_nvidia(&self, st: &crate::InstallerState) {
        let nv_policy = get_str(&st.cfg, "nvidia", "source", "auto").to_string();
        let mig_summary = Self::format_detected_systems(&st.probe);
        self.apply_network_and_nvidia_ui(
            st.probe.internet_connected,
            st.request.parch.online_mode,
            st.request.parch.get_latest_packages,
            st.probe.nvidia_support,
            &nv_policy,
            st.probe.windows_detected,
            &mig_summary,
        );
    }

    fn format_detected_systems(probe: &parch_installer_core::model::SystemProbe) -> String {
        let mut win_parts = Vec::new();
        let mut linux_parts = Vec::new();
        for d in &probe.disks {
            if d.is_live_media {
                continue;
            }
            for p in &d.partitions {
                let fs_l = p.fs_type.to_lowercase();
                let lbl = p.label.trim();
                let lbl_suffix = if lbl.is_empty() {
                    String::new()
                } else {
                    format!(" \"{lbl}\"")
                };
                if matches!(fs_l.as_str(), "ntfs" | "ntfs3") {
                    win_parts.push(format!("{}{lbl_suffix}", p.path));
                } else if matches!(fs_l.as_str(), "ext4" | "btrfs" | "xfs")
                    && !matches!(lbl, "EFI" | "BOOT")
                {
                    let is_home_lbl = lbl.to_lowercase().contains("home");
                    if is_home_lbl {
                        linux_parts.push(format!("/home on {}{lbl_suffix}", p.path));
                    } else {
                        linux_parts.push(format!("Linux ({fs_l}) on {}{lbl_suffix}", p.path));
                    }
                }
            }
        }
        let mut found = Vec::new();
        if !win_parts.is_empty() {
            found.push(format!("Windows: {}", win_parts.join(", ")));
        } else if probe.windows_detected {
            found.push("Windows (EFI Boot Manager)".to_string());
        }
        if !linux_parts.is_empty() {
            found.push(linux_parts.join(", "));
        }
        if found.is_empty() {
            "No existing Windows or Linux /home partitions detected on this computer.".to_string()
        } else {
            format!("Detected: {}", found.join("  |  "))
        }
    }

    pub fn set_online_mode_active(&self, active: bool) {
        self.imp().online_mode_row.set_active(active);
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_network_and_nvidia_ui(
        &self,
        internet_ok: bool,
        req_online: bool,
        get_latest: bool,
        nvidia_support: NvidiaSupport,
        nv_policy: &str,
        windows_detected: bool,
        mig_summary: &str,
    ) {
        let imp = self.imp();
        let online = req_online && internet_ok;

        imp.syncing_ui.set(true);
        imp.online_mode_row.set_sensitive(internet_ok);
        if imp.online_mode_row.is_active() != online {
            imp.online_mode_row.set_active(online);
        }
        imp.online_mode_row.set_subtitle(&if internet_ok {
            crate::tr("settings-online-ok")
        } else {
            crate::tr("settings-online-off")
        });

        imp.get_latest_row.set_sensitive(online);
        let want_latest = online && get_latest;
        if imp.get_latest_row.is_active() != want_latest {
            imp.get_latest_row.set_active(want_latest);
        }
        imp.syncing_ui.set(false);

        imp.migration_detected_row.set_subtitle(mig_summary);
        imp.migration_detected_row
            .set_sensitive(imp.migration_row.is_active());
        imp.rtc_auto_row.set_subtitle(&if windows_detected {
            crate::tr("settings-rtc-auto-win")
        } else {
            crate::tr("settings-rtc-auto-utc")
        });

        let nv_text = match nvidia_support {
            NvidiaSupport::None => crate::tr("settings-nvidia-none"),
            NvidiaSupport::LegacyDropped => crate::tr("settings-nvidia-legacy"),
            NvidiaSupport::SupportedOpen => {
                if nv_policy == "nouveau" || nv_policy == "none" {
                    crate::tr("settings-nvidia-policy")
                } else if online {
                    crate::tr("settings-nvidia-online")
                } else {
                    crate::tr("settings-nvidia-offline")
                }
            }
        };
        imp.nvidia_status_row.set_subtitle(&nv_text);
    }

    fn update_grub_mode_ui(
        row: &adw::ComboRow,
        bootloader: BootloaderBackend,
        grub_mode: GrubMode,
        host_uefi: bool,
    ) {
        row.set_visible(bootloader == BootloaderBackend::Grub);
        let subtitle = if grub_mode == GrubMode::Uefi && !host_uefi {
            crate::tr("settings-grub-desc-cross-uefi")
        } else if grub_mode == GrubMode::Bios && host_uefi {
            crate::tr("settings-grub-desc-cross-bios")
        } else {
            crate::tr("settings-grub-desc-default")
        };
        row.set_subtitle(&subtitle);
    }
}
