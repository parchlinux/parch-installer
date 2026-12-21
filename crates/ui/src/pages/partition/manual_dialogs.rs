use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;
use libadwaita::subclass::prelude::*;
use std::rc::Rc;

use super::{DiskSlot, ExtendedContainer, PartitionPage};
use crate::{format_mib, SharedState};
use parch_installer_core::disk::partition_path;
use parch_installer_core::model::{is_mbr_table, PartitionOpKind, PartitionOperation};

impl PartitionPage {
    pub(super) fn prompt_new_table(&self, state: &SharedState) {
        let Some(disk) = self.active_manual_disk() else {
            return;
        };
        let dialog = adw::AlertDialog::builder()
            .heading(format!("Create New Partition Table on {}?", disk.path))
            .body("All existing partitions on this disk will be queued for wiping when installation starts.")
            .build();
        dialog.add_response("cancel", "Cancel");
        dialog.add_response("msdos", "MBR (DOS)");
        dialog.add_response("gpt", "GPT (Recommended)");
        dialog.set_response_appearance("gpt", adw::ResponseAppearance::Destructive);
        dialog.set_default_response(Some("cancel"));

        let obj_c = self.clone();
        let st_c = Rc::clone(state);
        if let Some(win) = self.parent_window() {
            dialog.choose(&win, None::<&gio::Cancellable>, move |resp| {
                let choice = resp.as_str();
                if choice != "gpt" && choice != "msdos" {
                    return;
                }
                {
                    let mut st = st_c.borrow_mut();
                    st.request
                        .storage
                        .operations
                        .retain(|op| op.disk_path != disk.path);
                    st.request.storage.operations.push(PartitionOperation {
                        kind: PartitionOpKind::NewTable,
                        disk_path: disk.path.clone(),
                        partition_path: String::new(),
                        partition_number: 0,
                        start_mib: 0,
                        new_start_mib: 0,
                        size_mib: 0,
                        new_size_mib: 0,
                        filesystem: String::new(),
                        mountpoint: String::new(),
                        label: String::new(),
                        flags: Vec::new(),
                        table_type: choice.to_string(),
                        part_type: String::new(),
                        summary: format!(
                            "Create new {} partition table on {}",
                            choice.to_uppercase(),
                            disk.path
                        ),
                    });
                }
                let total_mib = (disk.size_bytes / (1024 * 1024)).saturating_sub(1).max(2);
                obj_c
                    .imp()
                    .disk_tables
                    .borrow_mut()
                    .insert(disk.path.clone(), choice.to_string());
                obj_c.imp().disk_extended.borrow_mut().remove(&disk.path);
                obj_c.imp().disk_slots.borrow_mut().insert(
                    disk.path.clone(),
                    vec![DiskSlot::free(&disk.path, 1, total_mib - 1, false)],
                );
                obj_c.imp().selected_slot_idx.set(0);
                obj_c.render_manual_editor(&st_c);
                obj_c.sync_targets(&st_c);
            });
        }
    }

    pub(super) fn prompt_create_partition(&self, state: &SharedState) {
        let Some(disk) = self.active_manual_disk() else {
            return;
        };
        let Some(slot) = self.selected_slot() else {
            return;
        };
        if !slot.is_free && slot.part_type != "extended" {
            return;
        }
        let slot_idx = self.imp().selected_slot_idx.get() as usize;
        let tbl = self
            .imp()
            .disk_tables
            .borrow()
            .get(&disk.path)
            .cloned()
            .unwrap_or_else(|| "gpt".into());
        let is_mbr = is_mbr_table(&tbl);
        let ext_opt = self.imp().disk_extended.borrow().get(&disk.path).cloned();
        let slots_snap = self
            .imp()
            .disk_slots
            .borrow()
            .get(&disk.path)
            .cloned()
            .unwrap_or_default();
        let used_prim = Self::used_mbr_primary_slots(&slots_snap, ext_opt.as_ref());

        if is_mbr && !slot.in_extended && slot.part_type != "extended" && used_prim.len() >= 4 {
            let body = if ext_opt.is_some() {
                "This MBR (DOS) disk already uses all 4 primary/extended partition slots.\n\nSelect unallocated free space inside the Extended container to create Logical partitions (#5+), or delete an existing primary partition first."
            } else {
                "This MBR (DOS) disk already has 4 primary partitions, which is the maximum allowed by MBR.\n\nDelete a primary partition and create an Extended container (or choose Logical when creating) to hold additional Logical partitions (#5+)."
            };
            if let Some(win) = self.parent_window() {
                let alert = adw::AlertDialog::builder()
                    .heading("Maximum MBR Primary Partitions Reached (4/4)")
                    .body(body)
                    .build();
                alert.add_response("ok", "OK");
                alert.set_default_response(Some("ok"));
                alert.present(Some(&win));
            }
            return;
        }

        let inside_ext = is_mbr && (slot.in_extended || slot.part_type == "extended");
        let ebr_pad = if inside_ext {
            if slot.part_type == "extended" {
                1u64
            } else {
                let prev_is_logical = slot_idx > 0
                    && slots_snap
                        .get(slot_idx - 1)
                        .is_some_and(|p| p.part_type == "logical");
                let at_ext_start = ext_opt
                    .as_ref()
                    .is_some_and(|e| slot.start_mib <= e.start_mib);
                if prev_is_logical || at_ext_start {
                    1
                } else {
                    0
                }
            }
        } else {
            0
        };
        let avail_start = slot.start_mib + ebr_pad;
        let avail_max = slot.size_mib.saturating_sub(ebr_pad);
        if avail_max < 32 {
            return;
        }

        let dlg = adw::Dialog::builder()
            .title(if slot.part_type == "extended" {
                format!("Create Logical Partition in {}", slot.partition_path)
            } else {
                "Create Partition".into()
            })
            .content_width(470)
            .content_height(if is_mbr { 540 } else { 480 })
            .build();
        let tv = adw::ToolbarView::new();
        let hdr = adw::HeaderBar::new();
        let cancel_btn = gtk4::Button::with_label("Cancel");
        let apply_btn = gtk4::Button::with_label("Create");
        apply_btn.add_css_class("suggested-action");
        hdr.pack_start(&cancel_btn);
        hdr.pack_end(&apply_btn);
        tv.add_top_bar(&hdr);

        let content = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .spacing(14)
            .margin_top(18)
            .margin_bottom(18)
            .margin_start(18)
            .margin_end(18)
            .build();
        let mut group_builder = adw::PreferencesGroup::builder()
            .title(format!("Available Free Space: {}", format_mib(avail_max)));
        let mbr_desc = if !is_mbr {
            String::new()
        } else if inside_ext {
            "Creating a Logical partition inside the MBR Extended container (#5+).".to_string()
        } else if ext_opt.is_some() {
            format!(
                "MBR primary slots used: {}/4 (an Extended container already exists elsewhere on this disk).",
                used_prim.len()
            )
        } else if used_prim.len() == 3 {
            "MBR slots used: 3/4. Only 1 primary slot remains. Choose Logical or Extended if you need multiple partitions.".to_string()
        } else {
            format!("MBR primary slots used: {}/4.", used_prim.len())
        };
        if !mbr_desc.is_empty() {
            group_builder = group_builder.description(mbr_desc);
        }
        let group = group_builder.build();

        let (ptype_keys, ptype_labels, ptype_default, ptype_sensitive): (
            Vec<&'static str>,
            Vec<&'static str>,
            u32,
            bool,
        ) = if !is_mbr {
            (Vec::new(), Vec::new(), 0, false)
        } else if inside_ext {
            (
                vec!["logical"],
                vec!["Logical (inside Extended container, #5+)"],
                0,
                false,
            )
        } else if ext_opt.is_some() {
            (vec!["primary"], vec!["Primary (MBR #1–#4)"], 0, false)
        } else {
            let def = if used_prim.len() >= 3 { 1 } else { 0 };
            (
                vec!["primary", "logical", "extended"],
                vec![
                    "Primary (MBR #1–#4)",
                    "Logical (auto-creates Extended container, #5+)",
                    "Extended Container (holds Logical partitions)",
                ],
                def,
                true,
            )
        };

        let ptype_combo = if is_mbr {
            let row = adw::ComboRow::builder()
                .title("Partition Type (MBR)")
                .model(&gtk4::StringList::new(&ptype_labels))
                .sensitive(ptype_sensitive)
                .build();
            row.set_selected(ptype_default);
            Some(row)
        } else {
            None
        };

        let adj = gtk4::Adjustment::new(avail_max as f64, 32.0, avail_max as f64, 64.0, 256.0, 0.0);
        let size_row = adw::SpinRow::new(Some(&adj), 1.0, 0);
        size_row.set_title("Size (MiB)");
        let size_scale = gtk4::Scale::new(gtk4::Orientation::Horizontal, Some(&adj));
        size_scale.set_draw_value(false);

        let fs_opts = ["btrfs", "ext4", "fat32", "linux-swap", "xfs", "unformatted"];
        let fs_combo = adw::ComboRow::builder()
            .title("Filesystem")
            .model(&gtk4::StringList::new(&fs_opts))
            .build();
        let mp_opts = ["/", "/boot/efi", "/home", "/boot", "swap", "(none)"];
        let mp_combo = adw::ComboRow::builder()
            .title("Mountpoint")
            .model(&gtk4::StringList::new(&mp_opts))
            .build();
        let label_row = adw::EntryRow::builder()
            .title("Partition Label (optional)")
            .build();
        let esp_row = adw::SwitchRow::builder()
            .title("EFI / Boot Flag (esp, boot)")
            .active(false)
            .build();
        let bios_grub_row = adw::SwitchRow::builder()
            .title("BIOS Boot Flag (bios_grub, Legacy GRUB on GPT)")
            .active(false)
            .visible(!is_mbr)
            .build();

        if let Some(ref pt_row) = ptype_combo {
            let keys_c = ptype_keys.clone();
            let fs_c0 = fs_combo.clone();
            let mp_c0 = mp_combo.clone();
            let lbl_c0 = label_row.clone();
            let esp_c0 = esp_row.clone();
            let bg_c0 = bios_grub_row.clone();
            pt_row.connect_selected_notify(move |r| {
                let is_ext_sel = keys_c.get(r.selected() as usize).copied() == Some("extended");
                fs_c0.set_sensitive(!is_ext_sel);
                mp_c0.set_sensitive(!is_ext_sel);
                lbl_c0.set_sensitive(!is_ext_sel);
                esp_c0.set_sensitive(!is_ext_sel);
                bg_c0.set_sensitive(!is_ext_sel);
            });
        }

        {
            let fs_c = fs_combo.clone();
            let mp_c = mp_combo.clone();
            let esp_c = esp_row.clone();
            let bg_c = bios_grub_row.clone();
            fs_combo.connect_selected_notify(move |r| {
                let fs_s = fs_opts
                    .get(r.selected() as usize)
                    .copied()
                    .unwrap_or("btrfs");
                if fs_s == "linux-swap" {
                    mp_c.set_selected(4);
                } else if fs_s == "unformatted" {
                    mp_c.set_selected(5);
                } else if fs_s == "fat32" && mp_c.selected() == 1 {
                    esp_c.set_active(true);
                }
            });
            let esp_c2 = esp_row.clone();
            let bg_c2 = bios_grub_row.clone();
            mp_combo.connect_selected_notify(move |r| {
                let mp_s = mp_opts.get(r.selected() as usize).copied().unwrap_or("/");
                if mp_s == "/boot/efi" {
                    fs_c.set_selected(2);
                    bg_c2.set_active(false);
                    esp_c2.set_active(true);
                }
            });
            let esp_c3 = esp_row.clone();
            let fs_c3 = fs_combo.clone();
            let mp_c3 = mp_combo.clone();
            bios_grub_row.connect_active_notify(move |sw| {
                if sw.is_active() {
                    esp_c3.set_active(false);
                    fs_c3.set_selected(5);
                    mp_c3.set_selected(5);
                }
            });
            esp_row.connect_active_notify(move |sw| {
                if sw.is_active() {
                    bg_c.set_active(false);
                }
            });
        }

        if let Some(ref pt_row) = ptype_combo {
            group.add(pt_row);
        }
        group.add(&size_row);
        group.add(&fs_combo);
        group.add(&mp_combo);
        group.add(&label_row);
        group.add(&esp_row);
        group.add(&bios_grub_row);
        content.append(&group);
        content.append(&size_scale);
        tv.set_content(Some(&content));
        dlg.set_child(Some(&tv));

        {
            let d_c = dlg.clone();
            cancel_btn.connect_clicked(move |_| {
                d_c.close();
            });
        }

        {
            let obj_c = self.clone();
            let st_c = Rc::clone(state);
            let d_c = dlg.clone();
            let adj_c = adj.clone();
            let fs_c = fs_combo.clone();
            let mp_c = mp_combo.clone();
            let lbl_c = label_row.clone();
            let esp_c = esp_row.clone();
            let bg_c = bios_grub_row.clone();
            let pt_c = ptype_combo.clone();
            let tbl_c = tbl.clone();
            apply_btn.connect_clicked(move |_| {
                let req_mib = adj_c.value().round() as u64;
                let chosen_ptype = if let Some(ref ptr) = pt_c {
                    ptype_keys
                        .get(ptr.selected() as usize)
                        .copied()
                        .unwrap_or("primary")
                } else {
                    ""
                };
                let fs_val = fs_opts[fs_c.selected() as usize].to_string();
                let mp_raw = mp_opts[mp_c.selected() as usize];
                let mp_val = if mp_raw == "(none)" {
                    String::new()
                } else {
                    mp_raw.to_string()
                };
                let label_val = lbl_c.text().trim().to_string();
                let flags = if bg_c.is_active() {
                    vec!["bios_grub".into()]
                } else if esp_c.is_active() {
                    vec!["esp".into(), "boot".into()]
                } else {
                    Vec::new()
                };

                if chosen_ptype == "extended" {
                    let ext_num = obj_c.next_part_num_for(&disk.path, "extended");
                    let ext_path = partition_path(&disk.path, ext_num);
                    let ext_start = slot.start_mib;
                    let ext_size = req_mib.min(slot.size_mib);
                    let rem = slot.size_mib.saturating_sub(ext_size);
                    obj_c.imp().disk_extended.borrow_mut().insert(
                        disk.path.clone(),
                        ExtendedContainer {
                            number: ext_num,
                            path: ext_path.clone(),
                            start_mib: ext_start,
                            end_mib: ext_start + ext_size,
                            is_new: true,
                        },
                    );
                    {
                        let mut map = obj_c.imp().disk_slots.borrow_mut();
                        if let Some(slots) = map.get_mut(&disk.path) {
                            let mut repl = vec![DiskSlot {
                                disk_path: disk.path.clone(),
                                start_mib: ext_start,
                                size_mib: ext_size,
                                is_free: false,
                                partition_path: ext_path.clone(),
                                number: ext_num,
                                filesystem: "extended".into(),
                                label: String::new(),
                                mountpoint: String::new(),
                                format_pending: false,
                                is_new: true,
                                flags: Vec::new(),
                                part_type: "extended".into(),
                                in_extended: false,
                            }];
                            if rem >= 16 {
                                repl.push(DiskSlot::free(
                                    &disk.path,
                                    ext_start + ext_size,
                                    rem,
                                    false,
                                ));
                            }
                            slots.splice(slot_idx..=slot_idx, repl);
                        }
                    }
                    st_c.borrow_mut()
                        .request
                        .storage
                        .operations
                        .push(PartitionOperation {
                            kind: PartitionOpKind::Create,
                            disk_path: disk.path.clone(),
                            partition_path: ext_path.clone(),
                            partition_number: ext_num,
                            start_mib: ext_start,
                            new_start_mib: 0,
                            size_mib: ext_size,
                            new_size_mib: 0,
                            filesystem: String::new(),
                            mountpoint: String::new(),
                            label: String::new(),
                            flags: Vec::new(),
                            table_type: tbl_c.clone(),
                            part_type: "extended".into(),
                            summary: format!(
                                "Create {} Extended container {}",
                                format_mib(ext_size),
                                ext_path
                            ),
                        });
                } else if chosen_ptype == "logical" && !inside_ext {
                    // Auto-create Extended container across the entire free space slot first,
                    // then place the requested Logical partition inside it (#5+).
                    let ext_num = obj_c.next_part_num_for(&disk.path, "extended");
                    let ext_path = partition_path(&disk.path, ext_num);
                    let ext_start = slot.start_mib;
                    let ext_size = slot.size_mib;
                    let ext_end = ext_start + ext_size;
                    obj_c.imp().disk_extended.borrow_mut().insert(
                        disk.path.clone(),
                        ExtendedContainer {
                            number: ext_num,
                            path: ext_path.clone(),
                            start_mib: ext_start,
                            end_mib: ext_end,
                            is_new: true,
                        },
                    );

                    let log_start = ext_start + 1;
                    let log_size = req_mib.min(ext_size.saturating_sub(1));
                    let log_num = obj_c.next_part_num_for(&disk.path, "logical");
                    let log_path = partition_path(&disk.path, log_num);
                    let rem = ext_end.saturating_sub(log_start + log_size);

                    {
                        let mut map = obj_c.imp().disk_slots.borrow_mut();
                        if let Some(slots) = map.get_mut(&disk.path) {
                            let mut repl = vec![DiskSlot {
                                disk_path: disk.path.clone(),
                                start_mib: log_start,
                                size_mib: log_size,
                                is_free: false,
                                partition_path: log_path.clone(),
                                number: log_num,
                                filesystem: fs_val.clone(),
                                label: label_val.clone(),
                                mountpoint: mp_val.clone(),
                                format_pending: true,
                                is_new: true,
                                flags: flags.clone(),
                                part_type: "logical".into(),
                                in_extended: true,
                            }];
                            if rem >= 16 {
                                repl.push(DiskSlot::free(
                                    &disk.path,
                                    log_start + log_size,
                                    rem,
                                    true,
                                ));
                            }
                            slots.splice(slot_idx..=slot_idx, repl);
                        }
                    }

                    let mp_note = if mp_val.is_empty() {
                        String::new()
                    } else {
                        format!(" mounted at {mp_val}")
                    };
                    let mut st = st_c.borrow_mut();
                    st.request.storage.operations.push(PartitionOperation {
                        kind: PartitionOpKind::Create,
                        disk_path: disk.path.clone(),
                        partition_path: ext_path.clone(),
                        partition_number: ext_num,
                        start_mib: ext_start,
                        new_start_mib: 0,
                        size_mib: ext_size,
                        new_size_mib: 0,
                        filesystem: String::new(),
                        mountpoint: String::new(),
                        label: String::new(),
                        flags: Vec::new(),
                        table_type: tbl_c.clone(),
                        part_type: "extended".into(),
                        summary: format!(
                            "Create {} Extended container {}",
                            format_mib(ext_size),
                            ext_path
                        ),
                    });
                    st.request.storage.operations.push(PartitionOperation {
                        kind: PartitionOpKind::Create,
                        disk_path: disk.path.clone(),
                        partition_path: log_path.clone(),
                        partition_number: log_num,
                        start_mib: log_start,
                        new_start_mib: 0,
                        size_mib: log_size,
                        new_size_mib: 0,
                        filesystem: fs_val.clone(),
                        mountpoint: mp_val,
                        label: label_val,
                        flags,
                        table_type: tbl_c.clone(),
                        part_type: "logical".into(),
                        summary: format!(
                            "Create {} {fs_val} logical partition {log_path}{mp_note}",
                            format_mib(log_size)
                        ),
                    });
                } else {
                    let is_logical = chosen_ptype == "logical";
                    let num = obj_c.next_part_num_for(&disk.path, chosen_ptype);
                    let ppath = partition_path(&disk.path, num);
                    let create_start = avail_start;
                    let create_size = req_mib.min(avail_max);
                    let slot_end = slot.start_mib + slot.size_mib;
                    let rem = slot_end.saturating_sub(create_start + create_size);

                    {
                        let mut map = obj_c.imp().disk_slots.borrow_mut();
                        if let Some(slots) = map.get_mut(&disk.path) {
                            let new_slot = DiskSlot {
                                disk_path: disk.path.clone(),
                                start_mib: create_start,
                                size_mib: create_size,
                                is_free: false,
                                partition_path: ppath.clone(),
                                number: num,
                                filesystem: fs_val.clone(),
                                label: label_val.clone(),
                                mountpoint: mp_val.clone(),
                                format_pending: true,
                                is_new: true,
                                flags: flags.clone(),
                                part_type: chosen_ptype.to_string(),
                                in_extended: is_logical,
                            };
                            let mut repl = vec![new_slot];
                            if rem >= 16 {
                                repl.push(DiskSlot::free(
                                    &disk.path,
                                    create_start + create_size,
                                    rem,
                                    is_logical,
                                ));
                            }
                            slots.splice(slot_idx..=slot_idx, repl);
                        }
                    }

                    let mp_note = if mp_val.is_empty() {
                        String::new()
                    } else {
                        format!(" mounted at {mp_val}")
                    };
                    let kind_label = if is_logical { "logical " } else { "" };
                    st_c.borrow_mut()
                        .request
                        .storage
                        .operations
                        .push(PartitionOperation {
                            kind: PartitionOpKind::Create,
                            disk_path: disk.path.clone(),
                            partition_path: ppath.clone(),
                            partition_number: num,
                            start_mib: create_start,
                            new_start_mib: 0,
                            size_mib: create_size,
                            new_size_mib: 0,
                            filesystem: fs_val.clone(),
                            mountpoint: mp_val,
                            label: label_val,
                            flags,
                            table_type: tbl_c.clone(),
                            part_type: chosen_ptype.to_string(),
                            summary: format!(
                                "Create {} {fs_val} {kind_label}partition {ppath}{mp_note}",
                                format_mib(create_size)
                            ),
                        });
                }

                obj_c.imp().selected_slot_idx.set(slot_idx as isize);
                d_c.close();
                obj_c.render_manual_editor(&st_c);
                obj_c.sync_targets(&st_c);
            });
        }

        dlg.present(self.parent_window().as_ref());
    }

    pub(super) fn prompt_edit_partition(&self, state: &SharedState) {
        let Some(disk) = self.active_manual_disk() else {
            return;
        };
        let Some(slot) = self.selected_slot() else {
            return;
        };
        if slot.is_free || slot.part_type == "extended" {
            return;
        }
        let slot_idx = self.imp().selected_slot_idx.get() as usize;
        let tbl = self
            .imp()
            .disk_tables
            .borrow()
            .get(&disk.path)
            .cloned()
            .unwrap_or_else(|| "gpt".into());

        let dlg = adw::Dialog::builder()
            .title(format!("Edit {}", slot.partition_path))
            .content_width(460)
            .content_height(430)
            .build();
        let tv = adw::ToolbarView::new();
        let hdr = adw::HeaderBar::new();
        let cancel_btn = gtk4::Button::with_label("Cancel");
        let apply_btn = gtk4::Button::with_label("Apply");
        apply_btn.add_css_class("suggested-action");
        hdr.pack_start(&cancel_btn);
        hdr.pack_end(&apply_btn);
        tv.add_top_bar(&hdr);

        let content = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .spacing(14)
            .margin_top(18)
            .margin_bottom(18)
            .margin_start(18)
            .margin_end(18)
            .build();
        let group = adw::PreferencesGroup::builder()
            .title(format!("Partition Size: {}", format_mib(slot.size_mib)))
            .build();

        let mp_opts = ["(none)", "/", "/boot/efi", "/home", "/boot", "swap"];
        let mp_combo = adw::ComboRow::builder()
            .title("Mountpoint")
            .model(&gtk4::StringList::new(&mp_opts))
            .build();
        let cur_mp = mp_opts
            .iter()
            .position(|&m| m == slot.mountpoint)
            .unwrap_or(0) as u32;
        mp_combo.set_selected(cur_mp);

        let format_row = adw::SwitchRow::builder()
            .title("Format Partition")
            .active(slot.is_new || slot.format_pending)
            .sensitive(!slot.is_new)
            .build();
        let fs_opts = ["btrfs", "ext4", "fat32", "linux-swap", "xfs", "unformatted"];
        let fs_combo = adw::ComboRow::builder()
            .title("Target Filesystem")
            .model(&gtk4::StringList::new(&fs_opts))
            .sensitive(format_row.is_active())
            .build();
        let slot_fs_lower = slot.filesystem.to_lowercase();
        let norm_fs = match slot_fs_lower.as_str() {
            "vfat" | "fat" => "fat32",
            "swap" => "linux-swap",
            other => other,
        };
        let cur_fs = fs_opts.iter().position(|&f| f == norm_fs).unwrap_or(0) as u32;
        fs_combo.set_selected(cur_fs);

        let label_row = adw::EntryRow::builder()
            .title("Partition Label (optional)")
            .build();
        label_row.set_text(&slot.label);
        let esp_row = adw::SwitchRow::builder()
            .title("EFI / Boot Flag (esp, boot)")
            .active(slot.flags.iter().any(|f| f == "esp" || f == "boot"))
            .build();
        let bios_grub_row = adw::SwitchRow::builder()
            .title("BIOS Boot Flag (bios_grub, Legacy GRUB on GPT)")
            .active(slot.flags.iter().any(|f| f == "bios_grub"))
            .visible(!is_mbr_table(&tbl))
            .build();

        {
            let fs_c1 = fs_combo.clone();
            let fs_c2 = fs_combo.clone();
            let fmt_c = format_row.clone();
            let esp_c = esp_row.clone();
            let bg_c = bios_grub_row.clone();
            let orig_fs = slot.filesystem.to_lowercase();
            let is_new_slot = slot.is_new;
            format_row.connect_active_notify(move |r| fs_c1.set_sensitive(r.is_active()));
            mp_combo.connect_selected_notify(move |r| {
                let mp_s = mp_opts[r.selected() as usize];
                if mp_s == "(none)" || is_new_slot {
                    return;
                }
                let is_linux_fs =
                    matches!(orig_fs.as_str(), "btrfs" | "ext4" | "ext3" | "ext2" | "xfs");
                let is_fat = matches!(orig_fs.as_str(), "fat32" | "vfat");
                if orig_fs == "crypto_luks"
                    || orig_fs == "unformatted"
                    || ((mp_s == "/" || mp_s == "/boot") && !is_linux_fs)
                {
                    fmt_c.set_active(true);
                } else if mp_s == "/boot/efi" {
                    bg_c.set_active(false);
                    esp_c.set_active(true);
                    if !is_fat {
                        fmt_c.set_active(true);
                        fs_c2.set_selected(2);
                    }
                }
            });
            let esp_c2 = esp_row.clone();
            let mp_c2 = mp_combo.clone();
            bios_grub_row.connect_active_notify(move |sw| {
                if sw.is_active() {
                    esp_c2.set_active(false);
                    mp_c2.set_selected(0);
                }
            });
            let bg_c2 = bios_grub_row.clone();
            esp_row.connect_active_notify(move |sw| {
                if sw.is_active() {
                    bg_c2.set_active(false);
                }
            });
        }

        for w in [
            mp_combo.upcast_ref::<gtk4::Widget>(),
            format_row.upcast_ref(),
            fs_combo.upcast_ref(),
            label_row.upcast_ref(),
            esp_row.upcast_ref(),
            bios_grub_row.upcast_ref(),
        ] {
            group.add(w);
        }
        content.append(&group);
        tv.set_content(Some(&content));
        dlg.set_child(Some(&tv));

        {
            let d_c = dlg.clone();
            cancel_btn.connect_clicked(move |_| {
                d_c.close();
            });
        }

        {
            let obj_c = self.clone();
            let st_c = Rc::clone(state);
            let d_c = dlg.clone();
            let mp_c = mp_combo.clone();
            let fmt_c = format_row.clone();
            let fs_c = fs_combo.clone();
            let lbl_c = label_row.clone();
            let esp_c = esp_row.clone();
            let bg_c = bios_grub_row.clone();
            apply_btn.connect_clicked(move |_| {
                let mp_raw = mp_opts[mp_c.selected() as usize];
                let new_mp = if mp_raw == "(none)" {
                    String::new()
                } else {
                    mp_raw.to_string()
                };
                let new_fmt = fmt_c.is_active();
                let probed_fs = obj_c
                    .imp()
                    .disks
                    .borrow()
                    .iter()
                    .flat_map(|d| d.partitions.iter())
                    .find(|p| p.path == slot.partition_path)
                    .map(|p| {
                        if p.fs_type.is_empty() {
                            "unformatted".to_string()
                        } else {
                            p.fs_type.clone()
                        }
                    })
                    .unwrap_or_else(|| slot.filesystem.clone());
                let new_fs = if new_fmt {
                    fs_opts[fs_c.selected() as usize].to_string()
                } else {
                    probed_fs
                };
                let orig_flags = obj_c
                    .imp()
                    .disks
                    .borrow()
                    .iter()
                    .flat_map(|d| d.partitions.iter())
                    .find(|p| p.path == slot.partition_path)
                    .map(|p| p.flags.clone())
                    .unwrap_or_default();
                let new_lbl = lbl_c.text().trim().to_string();
                let new_flags = if bg_c.is_active() {
                    vec!["bios_grub".into()]
                } else if esp_c.is_active() {
                    vec!["esp".into(), "boot".into()]
                } else {
                    Vec::new()
                };

                {
                    let mut map = obj_c.imp().disk_slots.borrow_mut();
                    if let Some(slots) = map.get_mut(&disk.path) {
                        if let Some(target) = slots.get_mut(slot_idx) {
                            target.mountpoint = new_mp.clone();
                            target.format_pending = new_fmt;
                            target.filesystem = new_fs.clone();
                            target.label = new_lbl.clone();
                            target.flags = new_flags.clone();
                        }
                    }
                }

                let mut st = st_c.borrow_mut();
                if slot.is_new {
                    for op in &mut st.request.storage.operations {
                        if op.kind == PartitionOpKind::Create
                            && op.partition_path == slot.partition_path
                        {
                            op.filesystem = new_fs.clone();
                            op.mountpoint = new_mp.clone();
                            op.label = new_lbl.clone();
                            op.flags = new_flags.clone();
                            let mp_note = if new_mp.is_empty() {
                                String::new()
                            } else {
                                format!(" mounted at {new_mp}")
                            };
                            op.summary = format!(
                                "Create {} {} partition {}{mp_note}",
                                format_mib(op.size_mib),
                                op.filesystem,
                                op.partition_path
                            );
                        }
                    }
                } else {
                    st.request.storage.operations.retain(|op| {
                        !(op.partition_path == slot.partition_path
                            && matches!(
                                op.kind,
                                PartitionOpKind::Format | PartitionOpKind::EditFlags
                            ))
                    });
                    if new_fmt {
                        let mp_note = if new_mp.is_empty() {
                            String::new()
                        } else {
                            format!(" ({new_mp})")
                        };
                        st.request.storage.operations.push(PartitionOperation {
                            kind: PartitionOpKind::Format,
                            disk_path: disk.path.clone(),
                            partition_path: slot.partition_path.clone(),
                            partition_number: slot.number,
                            start_mib: 0,
                            new_start_mib: 0,
                            size_mib: slot.size_mib,
                            new_size_mib: 0,
                            filesystem: new_fs.clone(),
                            mountpoint: new_mp,
                            label: new_lbl,
                            flags: new_flags,
                            table_type: tbl.clone(),
                            part_type: slot.part_type.clone(),
                            summary: format!("Format {} as {new_fs}{mp_note}", slot.partition_path),
                        });
                    } else if !new_flags.is_empty() || !orig_flags.is_empty() {
                        st.request.storage.operations.push(PartitionOperation {
                            kind: PartitionOpKind::EditFlags,
                            disk_path: disk.path.clone(),
                            partition_path: slot.partition_path.clone(),
                            partition_number: slot.number,
                            start_mib: 0,
                            new_start_mib: 0,
                            size_mib: 0,
                            new_size_mib: 0,
                            filesystem: String::new(),
                            mountpoint: String::new(),
                            label: String::new(),
                            flags: new_flags.clone(),
                            table_type: tbl.clone(),
                            part_type: slot.part_type.clone(),
                            summary: if new_flags.is_empty() {
                                format!("Clear flags on {}", slot.partition_path)
                            } else {
                                format!(
                                    "Set flags {} on {}",
                                    new_flags.join(","),
                                    slot.partition_path
                                )
                            },
                        });
                    }
                }
                drop(st);

                d_c.close();
                obj_c.render_manual_editor(&st_c);
                obj_c.sync_targets(&st_c);
            });
        }

        dlg.present(self.parent_window().as_ref());
    }

    pub(super) fn prompt_resize_partition(&self, state: &SharedState) {
        let Some(disk) = self.active_manual_disk() else {
            return;
        };
        let Some(slot) = self.selected_slot() else {
            return;
        };
        if slot.is_free || slot.part_type == "extended" {
            return;
        }
        let slot_idx = self.imp().selected_slot_idx.get() as usize;
        let max_right_mib = self.max_partition_size_mib(&disk.path, slot_idx);
        let prev_free_mib = self
            .imp()
            .disk_slots
            .borrow()
            .get(&disk.path)
            .and_then(|v| {
                if slot_idx > 0
                    && v.get(slot_idx - 1)
                        .is_some_and(|p| p.is_free && p.in_extended == slot.in_extended)
                {
                    Some(v[slot_idx - 1].size_mib)
                } else {
                    None
                }
            })
            .unwrap_or(0);
        let max_mib = max_right_mib + prev_free_mib;
        let part_meta = state
            .borrow()
            .probe
            .disks
            .iter()
            .flat_map(|d| d.partitions.iter())
            .find(|p| p.path == slot.partition_path)
            .cloned();
        let mut min_mib = slot
            .size_mib
            .min(if slot.size_mib > 256 { 128 } else { 32 });
        if !slot.is_new && !slot.format_pending {
            if let Some(p_min) = part_meta
                .as_ref()
                .and_then(|p| p.estimated_min_bytes)
                .map(|b| b.div_ceil(1024 * 1024).max(128))
            {
                min_mib = min_mib.max(p_min.min(slot.size_mib));
            }
            if part_meta.as_ref().is_some_and(|p| p.hibernated_ntfs) {
                min_mib = slot.size_mib;
            }
        }

        let dlg = adw::Dialog::builder()
            .title(format!("Resize {}", slot.partition_path))
            .content_width(450)
            .content_height(310)
            .build();
        let tv = adw::ToolbarView::new();
        let hdr = adw::HeaderBar::new();
        let cancel_btn = gtk4::Button::with_label("Cancel");
        let apply_btn = gtk4::Button::with_label("Resize");
        apply_btn.add_css_class("suggested-action");
        hdr.pack_start(&cancel_btn);
        hdr.pack_end(&apply_btn);
        tv.add_top_bar(&hdr);

        let content = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .spacing(14)
            .margin_top(18)
            .margin_bottom(18)
            .margin_start(18)
            .margin_end(18)
            .build();
        let group = adw::PreferencesGroup::builder()
            .title(format!(
                "Current: {} (Max available: {})",
                format_mib(slot.size_mib),
                format_mib(max_mib)
            ))
            .build();

        let adj = gtk4::Adjustment::new(
            slot.size_mib as f64,
            min_mib as f64,
            max_mib as f64,
            128.0,
            512.0,
            0.0,
        );
        let size_row = adw::SpinRow::new(Some(&adj), 1.0, 0);
        size_row.set_title("New Size (MiB)");
        let size_scale = gtk4::Scale::new(gtk4::Orientation::Horizontal, Some(&adj));
        size_scale.set_draw_value(false);

        group.add(&size_row);
        content.append(&group);
        content.append(&size_scale);
        tv.set_content(Some(&content));
        dlg.set_child(Some(&tv));

        {
            let d_c = dlg.clone();
            cancel_btn.connect_clicked(move |_| {
                d_c.close();
            });
        }

        {
            let obj_c = self.clone();
            let st_c = Rc::clone(state);
            let d_c = dlg.clone();
            let adj_c = adj.clone();
            apply_btn.connect_clicked(move |_| {
                let new_mib = adj_c.value().round() as u64;
                d_c.close();
                let new_start_mib = if new_mib > max_right_mib {
                    slot.start_mib
                        .saturating_sub(new_mib - max_right_mib)
                        .max(1)
                } else {
                    slot.start_mib
                };
                obj_c.apply_manual_resize(&st_c, &disk, slot_idx, new_start_mib, new_mib);
            });
        }

        dlg.present(self.parent_window().as_ref());
    }

    pub(super) fn delete_selected_partition(&self, state: &SharedState) {
        let Some(disk) = self.active_manual_disk() else {
            return;
        };
        let Some(slot) = self.selected_slot() else {
            return;
        };
        if slot.is_free {
            return;
        }
        let slot_idx = self.imp().selected_slot_idx.get() as usize;
        let tbl = self
            .imp()
            .disk_tables
            .borrow()
            .get(&disk.path)
            .cloned()
            .unwrap_or_else(|| "gpt".into());
        let was_extended = slot.part_type == "extended";
        let was_logical = slot.part_type == "logical";
        let deleted_num = slot.number;

        if was_extended {
            self.imp().disk_extended.borrow_mut().remove(&disk.path);
        }

        {
            let mut st = state.borrow_mut();
            if slot.is_new {
                st.request.storage.operations.retain(|op| {
                    !(op.kind == PartitionOpKind::Create
                        && op.partition_path == slot.partition_path)
                });
            } else {
                // Keep previously queued Delete ops (on MBR, renumbering may reuse an earlier deleted number).
                st.request.storage.operations.retain(|op| {
                    !(op.disk_path == disk.path
                        && op.partition_path == slot.partition_path
                        && op.kind != PartitionOpKind::Delete)
                });
                st.request.storage.operations.push(PartitionOperation {
                    kind: PartitionOpKind::Delete,
                    disk_path: disk.path.clone(),
                    partition_path: slot.partition_path.clone(),
                    partition_number: slot.number,
                    start_mib: 0,
                    new_start_mib: 0,
                    size_mib: slot.size_mib,
                    new_size_mib: 0,
                    filesystem: String::new(),
                    mountpoint: String::new(),
                    label: String::new(),
                    flags: Vec::new(),
                    table_type: tbl,
                    part_type: slot.part_type.clone(),
                    summary: format!(
                        "Delete partition {} ({})",
                        slot.partition_path,
                        format_mib(slot.size_mib)
                    ),
                });
            }
        }

        {
            let mut map = self.imp().disk_slots.borrow_mut();
            if let Some(mut slots) = map.remove(&disk.path) {
                slots[slot_idx] =
                    DiskSlot::free(&disk.path, slot.start_mib, slot.size_mib, was_logical);

                if was_logical {
                    // Kernel / parted shifts logical partition numbers (> deleted_num) down by 1.
                    for s in &mut slots {
                        if !s.is_free && s.part_type == "logical" && s.number > deleted_num {
                            let old_path = s.partition_path.clone();
                            s.number -= 1;
                            s.partition_path = partition_path(&disk.path, s.number);
                            let mut st = state.borrow_mut();
                            for op in &mut st.request.storage.operations {
                                if op.partition_path == old_path {
                                    op.partition_number = s.number;
                                    op.partition_path = s.partition_path.clone();
                                }
                            }
                        }
                    }
                }

                let mut merged = self.coalesce_free(slots);
                if was_logical {
                    let has_inner_parts = merged.iter().any(|s| !s.is_free && s.in_extended);
                    if !has_inner_parts {
                        if let Some(ext) =
                            self.imp().disk_extended.borrow().get(&disk.path).cloned()
                        {
                            if let Some(first_ext) = merged.iter().position(|s| s.in_extended) {
                                let last_ext = merged
                                    .iter()
                                    .rposition(|s| s.in_extended)
                                    .unwrap_or(first_ext);
                                let span_size = ext
                                    .end_mib
                                    .saturating_sub(ext.start_mib)
                                    .max(merged[first_ext].size_mib);
                                merged.splice(
                                    first_ext..=last_ext,
                                    [DiskSlot {
                                        disk_path: disk.path.clone(),
                                        start_mib: ext.start_mib,
                                        size_mib: span_size,
                                        is_free: false,
                                        partition_path: ext.path,
                                        number: ext.number,
                                        filesystem: "extended".into(),
                                        label: String::new(),
                                        mountpoint: String::new(),
                                        format_pending: false,
                                        is_new: ext.is_new,
                                        flags: Vec::new(),
                                        part_type: "extended".into(),
                                        in_extended: false,
                                    }],
                                );
                            }
                        }
                    }
                }
                map.insert(disk.path.clone(), merged);
            }
        }

        self.imp().selected_slot_idx.set(-1);
        self.render_manual_editor(state);
        self.sync_targets(state);
    }

    pub(super) fn revert_changes(&self, state: &SharedState) {
        {
            let mut st = state.borrow_mut();
            st.request.storage.operations.clear();
            st.request.storage.manual_raid_ops.clear();
            st.request.storage.manual_lvm_ops.clear();
        }
        self.imp().manual_lv_mounts.borrow_mut().clear();
        let probe = state.borrow().probe.clone();
        self.sync_from_probe(&probe, state);
    }
}
