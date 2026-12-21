use libadwaita::prelude::*;
use libadwaita::subclass::prelude::*;

use super::model::AlongsideOption;
use super::PartitionPage;
use crate::{format_gib, SharedState};
use parch_installer_core::model::{is_mbr_table, DiskInfo, PartitionInfo, SystemProbe};

impl PartitionPage {
    pub fn sync_from_probe(&self, probe: &SystemProbe, state: &SharedState) {
        let imp = self.imp();
        *imp.disks.borrow_mut() = probe.disks.clone();
        let eligible: Vec<DiskInfo> = probe
            .disks
            .iter()
            .filter(|d| !d.is_live_media)
            .cloned()
            .collect();
        *imp.eligible_disks.borrow_mut() = eligible;
        let eligible = imp.eligible_disks.borrow();

        let is_esp_part = |p: &PartitionInfo| {
            p.part_type
                .eq_ignore_ascii_case("c12a7328-f81f-11d2-ba4b-00a0c93ec93b")
                || p.flags
                    .iter()
                    .any(|f| f.eq_ignore_ascii_case("esp") || f.eq_ignore_ascii_case("boot"))
        };
        let is_vfat_efi_candidate = |p: &PartitionInfo| {
            p.fs_type.eq_ignore_ascii_case("vfat") && p.size_bytes <= 2 * 1024 * 1024 * 1024
        };
        let system_efi = eligible
            .iter()
            .flat_map(|d| d.partitions.iter())
            .find(|p| is_vfat_efi_candidate(p) && is_esp_part(p))
            .or_else(|| {
                eligible
                    .iter()
                    .flat_map(|d| d.partitions.iter())
                    .find(|p| is_vfat_efi_candidate(p))
            })
            .map(|p| p.path.clone());

        let mut d_labels = Vec::new();
        let mut part_choices = vec![String::new()];
        let mut part_labels = vec!["(None)".to_string()];

        imp.disk_slots.borrow_mut().clear();
        imp.disk_tables.borrow_mut().clear();
        imp.disk_extended.borrow_mut().clear();
        imp.alongside_options.borrow_mut().clear();
        imp.selected_slot_idx.set(-1);
        {
            let mut st = state.borrow_mut();
            st.request.storage.operations.clear();
            st.request.storage.manual_raid_ops.clear();
            st.request.storage.manual_lvm_ops.clear();
            st.request.storage.alongside = None;
            st.request.storage.manual = None;
        }
        imp.manual_lv_mounts.borrow_mut().clear();

        for d in eligible.iter() {
            let kind = if d.is_rotational { "HDD" } else { "SSD/NVMe" };
            d_labels.push(format!(
                "{}: {} ({}, {kind})",
                d.path,
                d.model,
                format_gib(d.size_bytes)
            ));
            let (init_slots, ext_info) = self.build_initial_slots_with_ext(d);
            imp.disk_slots
                .borrow_mut()
                .insert(d.path.clone(), init_slots);
            if let Some(ext) = ext_info {
                imp.disk_extended.borrow_mut().insert(d.path.clone(), ext);
            }
            imp.disk_tables.borrow_mut().insert(
                d.path.clone(),
                if d.partition_table.is_empty() {
                    "none".into()
                } else {
                    d.partition_table.clone()
                },
            );

            let efi_on_disk = d
                .partitions
                .iter()
                .find(|p| is_vfat_efi_candidate(p) && is_esp_part(p))
                .or_else(|| d.partitions.iter().find(|p| is_vfat_efi_candidate(p)))
                .map(|p| p.path.clone());

            let (chosen_efi, from_other) = match (&efi_on_disk, &system_efi) {
                (Some(local), _) => (local.clone(), false),
                (None, Some(sys)) => (sys.clone(), true),
                (None, None) => (String::new(), false),
            };

            let slots = self.build_initial_slots(d);
            for s in slots {
                if s.is_free && s.size_mib >= 10_240 && !d.partitions.is_empty() {
                    let (new_root_number, part_type, mbr_slots_full) =
                        Self::next_partition_alloc(d, s.in_extended);
                    imp.alongside_options.borrow_mut().push(AlongsideOption {
                        disk: d.clone(),
                        part: None,
                        efi_partition: chosen_efi.clone(),
                        efi_from_other_disk: from_other,
                        shrink_start_mib: s.start_mib,
                        orig_mib: s.size_mib,
                        min_existing_mib: 0,
                        new_root_number,
                        part_type,
                        mbr_slots_full,
                        hibernated: false,
                    });
                }
            }

            for p in &d.partitions {
                let p_in_ext = is_mbr_table(&d.partition_table) && p.number >= 5;
                let (new_root_number, part_type, mbr_slots_full) =
                    Self::next_partition_alloc(d, p_in_ext);
                let fs_desc = if p.fs_type.is_empty() {
                    "unformatted"
                } else {
                    &p.fs_type
                };
                part_choices.push(p.path.clone());
                part_labels.push(format!(
                    "{} ({}, {fs_desc})",
                    p.path,
                    format_gib(p.size_bytes)
                ));

                let p_mib = p.size_bytes / (1024 * 1024);
                let shrinkable_fs = matches!(
                    p.fs_type.to_lowercase().as_str(),
                    "ntfs" | "ntfs3" | "ext4" | "btrfs"
                );
                if shrinkable_fs && p_mib >= 20_480 {
                    let min_bytes = p
                        .estimated_min_bytes
                        .unwrap_or((p.size_bytes / 2).max(10 * 1024 * 1024 * 1024));
                    let min_mib = (min_bytes / (1024 * 1024)).max(8_192);
                    if p_mib >= min_mib + 10_240 {
                        imp.alongside_options.borrow_mut().push(AlongsideOption {
                            disk: d.clone(),
                            part: Some(p.clone()),
                            efi_partition: chosen_efi.clone(),
                            efi_from_other_disk: from_other,
                            shrink_start_mib: (p.start_bytes / (1024 * 1024)).max(1),
                            orig_mib: p_mib,
                            min_existing_mib: min_mib,
                            new_root_number,
                            part_type,
                            mbr_slots_full,
                            hibernated: p.hibernated_ntfs,
                        });
                    }
                }
            }
        }

        drop(eligible);

        if d_labels.is_empty() {
            d_labels.push("No eligible non-live disks detected".to_string());
        }
        let d_refs: Vec<&str> = d_labels.iter().map(String::as_str).collect();
        imp.syncing_ui.set(true);
        imp.disk_row
            .set_model(Some(&gtk4::StringList::new(&d_refs)));
        imp.manual_disk_row
            .set_model(Some(&gtk4::StringList::new(&d_refs)));
        let can_raid = imp.eligible_disks.borrow().len() >= 2;
        imp.erase_raid_row.set_sensitive(can_raid);
        if !can_raid {
            imp.erase_raid_row.set_active(false);
            imp.erase_raid_row
                .set_subtitle(&crate::tr("part-raid-need-more"));
        } else {
            imp.erase_raid_row.set_subtitle(&crate::tr("part-raid-sub"));
        }
        self.rebuild_raid_disk_checkboxes(state);

        *imp.part_choices.borrow_mut() = part_choices;
        let p_refs: Vec<&str> = part_labels.iter().map(String::as_str).collect();
        let p_model = gtk4::StringList::new(&p_refs);
        imp.refresh_root_row.set_model(Some(&p_model));
        imp.refresh_efi_row.set_model(Some(&p_model));
        imp.refresh_home_row.set_model(Some(&p_model));

        let al_opts = imp.alongside_options.borrow();
        let al_labels: Vec<String> = if al_opts.is_empty() {
            vec!["No shrinkable OS partition or free dual-boot space detected".to_string()]
        } else {
            al_opts
                .iter()
                .map(|o| {
                    if let Some(ref p) = o.part {
                        let os = if p.os_hint.is_empty() {
                            &p.fs_type
                        } else {
                            &p.os_hint
                        };
                        format!(
                            "Shrink {}: {} ({}, min {:.1} GiB)",
                            p.path,
                            os,
                            format_gib(p.size_bytes),
                            o.min_existing_mib as f64 / 1024.0
                        )
                    } else {
                        format!(
                            "Use Free Space on {} ({:.1} GiB unallocated)",
                            o.disk.path,
                            o.orig_mib as f64 / 1024.0
                        )
                    }
                })
                .collect()
        };
        drop(al_opts);
        let al_refs: Vec<&str> = al_labels.iter().map(String::as_str).collect();
        imp.alongside_target_row
            .set_model(Some(&gtk4::StringList::new(&al_refs)));
        imp.syncing_ui.set(false);

        self.configure_alongside_slider(state);
        self.configure_erase_home_slider(state);
        imp.refresh_home_probes.borrow_mut().clear();
        *imp.refresh_home_probing.borrow_mut() = None;
        self.rebuild_refresh_home_targets(state);
        self.update_refresh_home_ui(state);
        self.render_manual_editor(state);
        self.sync_targets(state);
    }
}
