use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;
use libadwaita::subclass::prelude::*;
use std::rc::Rc;

use super::super::PartitionPage;
use super::backend::{retain_eligible_raid_disks, set_raid_disk_selected};
use crate::{format_gib, SharedState};
use parch_installer_core::disk::sanitize_md_name;
use parch_installer_core::model::{ManualRaidOp, RaidLevel};

impl PartitionPage {
    pub(crate) fn open_manual_raid_dialog(&self, state: &SharedState) {
        let devices = self.collect_manual_block_devices(state);
        if devices.len() < 2 {
            let dlg = adw::AlertDialog::builder()
                .heading("Create Software RAID")
                .body("At least 2 non-live disks or partitions are required.")
                .build();
            dlg.add_response("ok", "OK");
            dlg.present(Some(self));
            return;
        }
        let body = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .spacing(10)
            .build();
        let name_entry = adw::EntryRow::builder()
            .title("Array Name")
            .text("parch_root")
            .build();
        let level_labels: Vec<&str> = RaidLevel::SELECTABLE.iter().map(RaidLevel::label).collect();
        let level_row = adw::ComboRow::builder()
            .title("RAID Level")
            .model(&gtk4::StringList::new(&level_labels))
            .selected(1)
            .build();
        let list = gtk4::ListBox::builder()
            .selection_mode(gtk4::SelectionMode::None)
            .build();
        list.add_css_class("boxed-list");
        list.append(&name_entry);
        list.append(&level_row);
        body.append(&list);

        let checks_box = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .spacing(4)
            .build();
        let mut checks = Vec::new();
        for dev in &devices {
            let cb = gtk4::CheckButton::builder()
                .label(dev)
                .active(false)
                .build();
            checks_box.append(&cb);
            checks.push((dev.clone(), cb));
        }
        body.append(&checks_box);

        let dlg = adw::AlertDialog::builder()
            .heading("Create Software RAID (mdadm)")
            .extra_child(&body)
            .build();
        dlg.add_response("cancel", "Cancel");
        dlg.add_response("create", "Queue RAID Array");
        dlg.set_response_appearance("create", adw::ResponseAppearance::Suggested);
        let obj_c = self.clone();
        let st_c = Rc::clone(state);
        dlg.connect_response(None, move |_, resp| {
            if resp != "create" {
                return;
            }
            let level = RaidLevel::SELECTABLE
                .get(level_row.selected() as usize)
                .copied()
                .unwrap_or(RaidLevel::Raid1);
            let members: Vec<String> = checks
                .iter()
                .filter(|(_, cb)| cb.is_active())
                .map(|(p, _)| p.clone())
                .collect();
            if members.len() < level.min_disks() {
                return;
            }
            let name = sanitize_md_name(&name_entry.text());
            st_c.borrow_mut()
                .request
                .storage
                .manual_raid_ops
                .push(ManualRaidOp::Create {
                    name,
                    level,
                    members,
                });
            obj_c.imp().revert_btn.set_sensitive(true);
            obj_c.sync_targets(&st_c);
        });
        dlg.present(Some(self));
    }

    pub(crate) fn rebuild_raid_disk_checkboxes(&self, state: &SharedState) {
        let imp = self.imp();
        while let Some(child) = imp.erase_raid_disks_box.first_child() {
            imp.erase_raid_disks_box.remove(&child);
        }
        imp.raid_disk_checkboxes.borrow_mut().clear();
        let el_disks = imp.eligible_disks.borrow();
        {
            let mut selected = imp.raid_selected_disks.borrow_mut();
            retain_eligible_raid_disks(&mut selected, &el_disks);
        }

        for d in el_disks.iter() {
            let label = format!("{} ({})", d.path, format_gib(d.size_bytes));
            let is_active = imp.raid_selected_disks.borrow().contains(&d.path);
            let cb = gtk4::CheckButton::builder()
                .label(&label)
                .active(is_active)
                .build();
            let obj_c = self.clone();
            let st_c = Rc::clone(state);
            let path_c = d.path.clone();
            cb.connect_toggled(move |btn| {
                let imp = obj_c.imp();
                if imp.syncing_ui.get() || imp.syncing_raid_controls.get() {
                    return;
                }
                {
                    let mut sel = imp.raid_selected_disks.borrow_mut();
                    set_raid_disk_selected(&mut sel, &path_c, btn.is_active());
                }
                obj_c.sync_targets(&st_c);
            });
            imp.erase_raid_disks_box.append(&cb);
            imp.raid_disk_checkboxes
                .borrow_mut()
                .push((d.path.clone(), cb));
        }
    }
}
