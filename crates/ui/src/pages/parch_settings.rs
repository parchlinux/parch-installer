use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;
use libadwaita::subclass::prelude::*;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use crate::{configure_combo_row, SharedState};
use parch_installer_core::config::{get_bool, get_f64, get_str, get_str_list, get_u64};
use parch_installer_core::model::{BootloaderBackend, NvidiaSupport, RtcMode};

mod imp {
    use super::*;

    #[derive(Default, gtk4::CompositeTemplate)]
    #[template(resource = "/org/parchlinux/Installer/ui/parch_settings_page.ui")]
    pub struct ParchSettingsPage {
        #[template_child]
        pub title_label: TemplateChild<gtk4::Label>,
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
        pub migration_group: TemplateChild<adw::PreferencesGroup>,
        #[template_child]
        pub migration_row: TemplateChild<adw::SwitchRow>,
        #[template_child]
        pub migration_detected_row: TemplateChild<adw::ActionRow>,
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
        pub hidpi_row: TemplateChild<adw::SwitchRow>,
        #[template_child]
        pub zram_row: TemplateChild<adw::SwitchRow>,
        #[template_child]
        pub battery_group: TemplateChild<adw::PreferencesGroup>,
        #[template_child]
        pub battery_switch: TemplateChild<adw::SwitchRow>,
        #[template_child]
        pub battery_limit_row: TemplateChild<adw::SpinRow>,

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
        let bootloader_choices: Rc<RefCell<Vec<BootloaderBackend>>> =
            Rc::new(RefCell::new(vec![BootloaderBackend::Grub]));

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

            // Bootloader selector
            let exp_enabled = get_bool(&cfg, "bootloader", "experimental_enabled", true);
            let allow_sel = get_bool(&cfg, "bootloader", "allow_user_selection", true);
            let allowed = get_str_list(&cfg, "bootloader", "allowed_backends");

            if exp_enabled && allow_sel {
                let mut opts = Vec::new();
                let mut labels = Vec::new();
                for item in allowed {
                    match item.as_str() {
                        "refind" if st.probe.is_uefi => {
                            opts.push(BootloaderBackend::Refind);
                            labels.push("rEFInd (Default - UEFI Multi-Boot)");
                        }
                        "grub" => {
                            opts.push(BootloaderBackend::Grub);
                            if st.probe.is_uefi {
                                labels.push("GRUB (UEFI & BIOS, dual-boot os-prober)");
                            } else {
                                labels.push("GRUB (Legacy BIOS Default - rEFInd requires UEFI)");
                            }
                        }
                        _ => {}
                    }
                }
                if !opts.is_empty() {
                    let ref_lbls: Vec<&str> = labels.to_vec();
                    configure_combo_row(&imp.bootloader_row, false);
                    imp.bootloader_row
                        .set_model(Some(&gtk4::StringList::new(&ref_lbls)));
                    if let Some(pos) = opts.iter().position(|b| *b == st.request.parch.bootloader) {
                        imp.bootloader_row.set_selected(pos as u32);
                    }
                    *bootloader_choices.borrow_mut() = opts;
                    imp.bootloader_group.set_visible(true);
                }
            }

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

            let zram_frac = get_f64(&cfg, "parch", "zram_fraction", 0.5);
            let ram_gib = st.probe.total_ram_bytes as f64 / (1024.0 * 1024.0 * 1024.0);
            let zram_gib = (ram_gib * zram_frac).min(8.0);
            imp.zram_row.set_subtitle(&format!(
                "Compressed in-memory swap via zram-generator (~{zram_gib:.1} GiB allocated)."
            ));

            imp.battery_group.set_sensitive(st.probe.has_battery);
            if !st.probe.has_battery {
                imp.battery_group
                    .set_description(Some("No laptop battery detected on this machine."));
                st.request.parch.battery_guard = false;
            }
            imp.battery_switch
                .set_active(st.request.parch.battery_guard);
            imp.battery_limit_row
                .set_value(st.request.parch.battery_limit as f64);
            imp.battery_limit_row
                .set_sensitive(st.request.parch.battery_guard);
        }

        obj.refresh_from_shared(&state);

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
            let st_c = Rc::clone(&state);
            let bl_c = Rc::clone(&bootloader_choices);
            imp.bootloader_row.connect_selected_notify(move |r| {
                let idx = r.selected() as usize;
                if let Some(&b) = bl_c.borrow().get(idx) {
                    st_c.borrow_mut().request.parch.bootloader = b;
                }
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
        imp.online_mode_row.set_subtitle(if internet_ok {
            "Internet connected. Enable to fetch repository updates and nvidia-open."
        } else {
            "Unavailable offline — installing directly from the live image filesystem."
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
        imp.rtc_auto_row.set_subtitle(if windows_detected {
            "Windows detected — will set hardware clock to Local time."
        } else {
            "No Windows detected — will set hardware clock to UTC."
        });

        let nv_text = match nvidia_support {
            NvidiaSupport::None => "No NVIDIA GPU detected — standard open-source stack.",
            NvidiaSupport::LegacyDropped => {
                "Pre-Turing legacy NVIDIA GPU detected — using kernel nouveau (no extra driver)."
            }
            NvidiaSupport::SupportedOpen => {
                if nv_policy == "nouveau" || nv_policy == "none" {
                    "Configured by system policy to use nouveau."
                } else if online {
                    "Turing+ GPU + Online Mode: nvidia-open + PRIME/power services will be installed."
                } else {
                    "Turing+ GPU without Online Mode: using in-kernel nouveau driver."
                }
            }
        };
        imp.nvidia_status_row.set_subtitle(nv_text);
    }
}
