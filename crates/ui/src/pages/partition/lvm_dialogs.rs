use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;
use libadwaita::subclass::prelude::*;
use std::rc::Rc;

use super::PartitionPage;
use crate::SharedState;
use parch_installer_core::disk::sanitize_md_name;
use parch_installer_core::model::{ManualLvmOp, ManualRaidOp};

impl PartitionPage {
    pub(super) fn collect_manual_block_devices(&self, state: &SharedState) -> Vec<String> {
        let mut devs = Vec::new();
        let st = state.borrow();
        for d in &st.probe.disks {
            if d.is_live_media {
                continue;
            }
            for p in &d.partitions {
                if !p.path.is_empty() && !devs.contains(&p.path) {
                    devs.push(p.path.clone());
                }
            }
            if !devs.contains(&d.path) {
                devs.push(d.path.clone());
            }
        }
        for arr in &st.probe.raid_arrays {
            if !devs.contains(&arr.path) {
                devs.push(arr.path.clone());
            }
        }
        for op in &st.request.storage.manual_raid_ops {
            if let ManualRaidOp::Create { name, .. } = op {
                let p = format!("/dev/md/{}", sanitize_md_name(name));
                if !devs.contains(&p) {
                    devs.push(p);
                }
            }
        }
        devs
    }

    pub(super) fn collect_manual_vg_names(&self, state: &SharedState) -> Vec<String> {
        let mut vgs = Vec::new();
        let st = state.borrow();
        for vg in &st.probe.lvm_vgs {
            if !vgs.contains(&vg.name) {
                vgs.push(vg.name.clone());
            }
        }
        for op in &st.request.storage.manual_lvm_ops {
            if let ManualLvmOp::VgCreate { vg_name, .. } = op {
                if !vgs.contains(vg_name) {
                    vgs.push(vg_name.clone());
                }
            }
        }
        vgs
    }

    pub(super) fn open_manual_vg_dialog(&self, state: &SharedState) {
        let devices = self.collect_manual_block_devices(state);
        if devices.is_empty() {
            let dlg = adw::AlertDialog::builder()
                .heading("Create LVM Volume Group")
                .body("No eligible non-live disks, partitions, or RAID arrays found.")
                .build();
            dlg.add_response("ok", "OK");
            dlg.present(Some(self));
            return;
        }
        let body = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .spacing(10)
            .build();
        let vg_entry = adw::EntryRow::builder()
            .title("Volume Group Name")
            .text("vgparch")
            .build();
        let list = gtk4::ListBox::builder()
            .selection_mode(gtk4::SelectionMode::None)
            .build();
        list.add_css_class("boxed-list");
        list.append(&vg_entry);
        body.append(&list);

        let checks_box = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .spacing(4)
            .build();
        let mut checks = Vec::new();
        for (idx, dev) in devices.iter().enumerate() {
            let cb = gtk4::CheckButton::builder()
                .label(dev)
                .active(idx == 0)
                .build();
            checks_box.append(&cb);
            checks.push((dev.clone(), cb));
        }
        body.append(&checks_box);

        let dlg = adw::AlertDialog::builder()
            .heading("Create LVM Volume Group")
            .extra_child(&body)
            .build();
        dlg.add_response("cancel", "Cancel");
        dlg.add_response("create", "Queue VG");
        dlg.set_response_appearance("create", adw::ResponseAppearance::Suggested);
        let obj_c = self.clone();
        let st_c = Rc::clone(state);
        dlg.connect_response(None, move |_, resp| {
            if resp != "create" {
                return;
            }
            let pvs: Vec<String> = checks
                .iter()
                .filter(|(_, cb)| cb.is_active())
                .map(|(p, _)| p.clone())
                .collect();
            let vg_name = vg_entry.text().trim().to_string();
            if pvs.is_empty() || vg_name.is_empty() {
                return;
            }
            st_c.borrow_mut()
                .request
                .storage
                .manual_lvm_ops
                .push(ManualLvmOp::VgCreate { vg_name, pvs });
            obj_c.imp().revert_btn.set_sensitive(true);
            obj_c.sync_targets(&st_c);
        });
        dlg.present(Some(self));
    }

    pub(super) fn open_manual_lv_dialog(&self, state: &SharedState) {
        let vgs = self.collect_manual_vg_names(state);
        if vgs.is_empty() {
            let dlg = adw::AlertDialog::builder()
                .heading("Create LVM Logical Volume")
                .body("Create or detect a Volume Group (VG) first.")
                .build();
            dlg.add_response("ok", "OK");
            dlg.present(Some(self));
            return;
        }
        let vg_refs: Vec<&str> = vgs.iter().map(String::as_str).collect();
        let vg_row = adw::ComboRow::builder()
            .title("Volume Group")
            .model(&gtk4::StringList::new(&vg_refs))
            .build();
        let lv_entry = adw::EntryRow::builder()
            .title("Logical Volume Name")
            .text("root")
            .build();
        let size_row = adw::SpinRow::with_range(0.0, 16384.0, 1.0);
        size_row.set_title("Size (GiB, 0 = 100%FREE)");
        size_row.set_value(0.0);
        let fs_row = adw::ComboRow::builder()
            .title("Filesystem")
            .model(&gtk4::StringList::new(&["btrfs", "ext4", "xfs", "swap"]))
            .selected(0)
            .build();
        let mp_row = adw::ComboRow::builder()
            .title("Mountpoint")
            .model(&gtk4::StringList::new(&["/", "/home", "swap", "(none)"]))
            .selected(0)
            .build();
        let list = gtk4::ListBox::builder()
            .selection_mode(gtk4::SelectionMode::None)
            .build();
        list.add_css_class("boxed-list");
        list.append(&vg_row);
        list.append(&lv_entry);
        list.append(&size_row);
        list.append(&fs_row);
        list.append(&mp_row);

        let dlg = adw::AlertDialog::builder()
            .heading("Create LVM Logical Volume")
            .extra_child(&list)
            .build();
        dlg.add_response("cancel", "Cancel");
        dlg.add_response("create", "Queue LV");
        dlg.set_response_appearance("create", adw::ResponseAppearance::Suggested);
        let obj_c = self.clone();
        let st_c = Rc::clone(state);
        let vgs_c = vgs.clone();
        dlg.connect_response(None, move |_, resp| {
            if resp != "create" {
                return;
            }
            let Some(vg_name) = vgs_c.get(vg_row.selected() as usize).cloned() else {
                return;
            };
            let lv_name = lv_entry.text().trim().to_string();
            if lv_name.is_empty() {
                return;
            }
            let size_gib = size_row.value().round() as u64;
            let use_all_free = size_gib == 0;
            let filesystem = match fs_row.selected() {
                1 => "ext4",
                2 => "xfs",
                3 => "swap",
                _ => "btrfs",
            }
            .to_string();
            let mp = match mp_row.selected() {
                0 => "/",
                1 => "/home",
                2 => "swap",
                _ => "",
            };
            if mp == "/" && !matches!(filesystem.as_str(), "btrfs" | "ext4") {
                let err = adw::AlertDialog::builder()
                    .heading("Unsupported Root Filesystem")
                    .body("Root (/) currently supports only btrfs or ext4.")
                    .build();
                err.add_response("ok", "OK");
                err.present(Some(&obj_c));
                return;
            }
            if mp == "/home" && filesystem == "swap" {
                let err = adw::AlertDialog::builder()
                    .heading("Invalid /home Filesystem")
                    .body("Swap cannot be mounted at /home.")
                    .build();
                err.add_response("ok", "OK");
                err.present(Some(&obj_c));
                return;
            }
            if mp == "swap" && filesystem != "swap" {
                let err = adw::AlertDialog::builder()
                    .heading("Invalid Swap Filesystem")
                    .body("Select the 'swap' filesystem when assigning the swap mountpoint.")
                    .build();
                err.add_response("ok", "OK");
                err.present(Some(&obj_c));
                return;
            }
            let lv_path = format!("/dev/{vg_name}/{lv_name}");
            st_c.borrow_mut()
                .request
                .storage
                .manual_lvm_ops
                .push(ManualLvmOp::LvCreate {
                    vg_name,
                    lv_name,
                    size_mib: size_gib.saturating_mul(1024),
                    use_all_free,
                    filesystem: filesystem.clone(),
                    label: String::new(),
                });
            if !mp.is_empty() {
                obj_c
                    .imp()
                    .manual_lv_mounts
                    .borrow_mut()
                    .insert(mp.to_string(), (lv_path, filesystem));
            }
            obj_c.imp().revert_btn.set_sensitive(true);
            obj_c.sync_targets(&st_c);
        });
        dlg.present(Some(self));
    }

    pub(super) fn chosen_refresh_part(&self, row: &adw::ComboRow) -> String {
        self.imp()
            .part_choices
            .borrow()
            .get(row.selected() as usize)
            .cloned()
            .unwrap_or_default()
    }
}
