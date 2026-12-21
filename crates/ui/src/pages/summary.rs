use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;
use libadwaita::subclass::prelude::*;
use std::cell::RefCell;
use std::collections::BTreeMap;

use crate::{set_a11y_label, tr, tr_args, InstallerState};
use parch_installer_core::config::{get_str, DistroBranding};
use parch_installer_core::model::{NvidiaSupport, PartitionMode, RaidBackend};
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
                    if sp.luks_use_tpm2 {
                        extras.push_str(&tr("summary-extra-luks-tpm2"));
                    } else {
                        extras.push_str(&tr("summary-extra-luks"));
                    }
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
                let raid_disks_joined = sp.raid_disks.join(", ");
                let native_btrfs_raid = use_raid && sp.raid_backend == RaidBackend::Btrfs;
                if use_raid {
                    if native_btrfs_raid {
                        extras.push_str(&tr_args(
                            "summary-extra-raid-btrfs",
                            &[("disks", &raid_disks_joined)],
                        ));
                    } else {
                        extras.push_str(&tr_args(
                            "summary-extra-raid-mdadm",
                            &[
                                ("level", sp.raid_level.label()),
                                ("disks", &raid_disks_joined),
                            ],
                        ));
                    }
                }
                let target_label = if sp.raid_enabled && !sp.raid_disks.is_empty() {
                    if native_btrfs_raid {
                        tr_args(
                            "summary-btrfs-raid-target",
                            &[("disks", &raid_disks_joined)],
                        )
                    } else {
                        tr_args(
                            "summary-mdadm-raid-target",
                            &[("disks", &raid_disks_joined)],
                        )
                    }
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
