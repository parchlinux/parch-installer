use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;
use libadwaita::subclass::prelude::*;
use std::collections::BTreeSet;

use super::{DiskSlot, ExtendedContainer, PartitionPage};
use crate::{format_gib, format_mib, set_a11y_label, SharedState};
use parch_installer_core::model::{is_mbr_table, DiskInfo, PartitionOpKind, PartitionOperation};

impl PartitionPage {
    pub(super) fn active_manual_disk(&self) -> Option<DiskInfo> {
        let idx = self.imp().manual_disk_row.selected() as usize;
        self.imp().eligible_disks.borrow().get(idx).cloned()
    }

    pub(super) fn render_manual_editor(&self, state: &SharedState) {
        let imp = self.imp();
        while let Some(ch) = imp.partitions_list.first_child() {
            imp.partitions_list.remove(&ch);
        }

        let Some(disk) = self.active_manual_disk() else {
            imp.manual_disk_meta_row
                .set_subtitle("No eligible disk device available.");
            imp.manual_partition_bar.queue_draw();
            self.update_editor_buttons(state);
            return;
        };

        let slots = imp
            .disk_slots
            .borrow()
            .get(&disk.path)
            .cloned()
            .unwrap_or_default();
        let (tbl, is_mbr) = {
            let tables = imp.disk_tables.borrow();
            let tbl_raw = tables.get(&disk.path).map(String::as_str).unwrap_or("none");
            (tbl_raw.to_uppercase(), is_mbr_table(tbl_raw))
        };
        let kind = if disk.is_rotational {
            "HDD"
        } else {
            "SSD/NVMe"
        };
        let mbr_note = if is_mbr {
            let ext_opt = imp.disk_extended.borrow().get(&disk.path).cloned();
            let used = Self::used_mbr_primary_slots(&slots, ext_opt.as_ref()).len();
            format!(" ({used}/4 primary slots)")
        } else {
            String::new()
        };
        imp.manual_disk_meta_row.set_subtitle(&format!(
            "Table: {tbl}{mbr_note} | Capacity: {} | Media: {kind}",
            format_gib(disk.size_bytes)
        ));

        for slot in &slots {
            let row = if slot.is_free {
                let title = if slot.in_extended {
                    "Unallocated Free Space (in Extended, Logical)"
                } else {
                    "Unallocated Free Space"
                };
                let r = adw::ActionRow::builder()
                    .title(title)
                    .subtitle(format!(
                        "Offset {} MiB | Size {}",
                        slot.start_mib,
                        format_mib(slot.size_mib)
                    ))
                    .activatable(true)
                    .build();
                r.add_prefix(&gtk4::Image::from_icon_name("list-add-symbolic"));
                r
            } else {
                let mut meta = vec![slot.filesystem.clone(), format_mib(slot.size_mib)];
                if slot.part_type == "extended" {
                    meta = vec![
                        "Extended container (holds Logical #5+)".into(),
                        format_mib(slot.size_mib),
                    ];
                } else if is_mbr {
                    if slot.part_type == "logical" {
                        meta.push("Logical".into());
                    } else {
                        meta.push("Primary".into());
                    }
                }
                if !slot.label.is_empty() {
                    meta.push(format!("Label: {}", slot.label));
                }
                if !slot.flags.is_empty() {
                    meta.push(format!("Flags: {}", slot.flags.join(",")));
                }
                let r = adw::ActionRow::builder()
                    .title(if slot.partition_path.is_empty() {
                        format!("New Partition #{}", slot.number)
                    } else {
                        slot.partition_path.clone()
                    })
                    .subtitle(meta.join(" | "))
                    .activatable(true)
                    .build();
                r.add_prefix(&gtk4::Image::from_icon_name("drive-harddisk-symbolic"));
                if !slot.mountpoint.is_empty() {
                    let pill = gtk4::Label::builder()
                        .label(&slot.mountpoint)
                        .valign(gtk4::Align::Center)
                        .build();
                    pill.add_css_class("status-pill");
                    pill.add_css_class("status-pass");
                    r.add_suffix(&pill);
                }
                if slot.is_new || slot.format_pending {
                    let pill = gtk4::Label::builder()
                        .label(if slot.is_new { "New" } else { "Format" })
                        .valign(gtk4::Align::Center)
                        .build();
                    pill.add_css_class("status-pill");
                    pill.add_css_class(if slot.format_pending {
                        "status-warn"
                    } else {
                        "status-info"
                    });
                    r.add_suffix(&pill);
                }
                r
            };
            set_a11y_label(&row, &row.title(), row.subtitle().as_deref());
            imp.partitions_list.append(&row);
        }

        let cur_sel = imp.selected_slot_idx.get();
        if cur_sel >= 0 && (cur_sel as usize) < slots.len() {
            if let Some(row) = imp.partitions_list.row_at_index(cur_sel as i32) {
                imp.partitions_list.select_row(Some(&row));
            }
        }

        imp.manual_partition_bar.queue_draw();
        self.refresh_pending_ops_ui(state);
        self.update_editor_buttons(state);
    }

    pub(super) fn select_slot_visual_only(&self, idx: isize, state: &SharedState) {
        self.imp().selected_slot_idx.set(idx);
        self.imp().manual_partition_bar.queue_draw();
        self.update_editor_buttons(state);
    }

    pub(super) fn selected_slot(&self) -> Option<DiskSlot> {
        let disk = self.active_manual_disk()?;
        let idx = self.imp().selected_slot_idx.get();
        if idx < 0 {
            return None;
        }
        self.imp()
            .disk_slots
            .borrow()
            .get(&disk.path)?
            .get(idx as usize)
            .cloned()
    }

    pub(super) fn max_partition_size_mib(&self, disk_path: &str, idx: usize) -> u64 {
        let slots_map = self.imp().disk_slots.borrow();
        let Some(slots) = slots_map.get(disk_path) else {
            return 0;
        };
        let Some(cur) = slots.get(idx) else {
            return 0;
        };
        let mut max = cur.size_mib;
        if let Some(next) = slots.get(idx + 1) {
            if next.is_free && next.in_extended == cur.in_extended {
                max += next.size_mib;
            }
        }
        max
    }

    pub(super) fn update_editor_buttons(&self, state: &SharedState) {
        let imp = self.imp();
        let disk = self.active_manual_disk();
        let slot = self.selected_slot();
        imp.new_table_btn.set_sensitive(disk.is_some());
        {
            let st = state.borrow();
            let sp = &st.request.storage;
            imp.revert_btn.set_sensitive(
                !(sp.operations.is_empty()
                    && sp.manual_raid_ops.is_empty()
                    && sp.manual_lvm_ops.is_empty()),
            );
        }

        match (disk, slot) {
            (Some(_), Some(s)) if s.is_free => {
                imp.create_btn.set_sensitive(s.size_mib >= 32);
                imp.edit_btn.set_sensitive(false);
                imp.resize_btn.set_sensitive(false);
                imp.delete_btn.set_sensitive(false);
            }
            (Some(_), Some(s)) if s.part_type == "extended" => {
                imp.create_btn.set_sensitive(s.size_mib >= 33);
                imp.edit_btn.set_sensitive(false);
                imp.resize_btn.set_sensitive(false);
                imp.delete_btn.set_sensitive(true);
            }
            (Some(d), Some(_)) => {
                imp.create_btn.set_sensitive(false);
                imp.edit_btn.set_sensitive(true);
                let idx = imp.selected_slot_idx.get() as usize;
                let slots = imp
                    .disk_slots
                    .borrow()
                    .get(&d.path)
                    .cloned()
                    .unwrap_or_default();
                imp.resize_btn
                    .set_sensitive(Self::is_slot_resizable(&slots, idx));
                imp.delete_btn.set_sensitive(true);
            }
            _ => {
                imp.create_btn.set_sensitive(false);
                imp.edit_btn.set_sensitive(false);
                imp.resize_btn.set_sensitive(false);
                imp.delete_btn.set_sensitive(false);
            }
        }
    }

    pub(super) fn refresh_pending_ops_ui(&self, state: &SharedState) {
        let imp = self.imp();
        for r in imp.op_rows.borrow_mut().drain(..) {
            imp.pending_ops_group.remove(&r);
        }
        let st = state.borrow();
        let ops = &st.request.storage.operations;
        imp.pending_ops_group.set_visible(!ops.is_empty());
        for op in ops {
            let txt = if op.summary.is_empty() {
                format!("{:?} {}", op.kind, op.disk_path)
            } else {
                op.summary.clone()
            };
            let row = adw::ActionRow::builder().title(txt).build();
            row.add_prefix(&gtk4::Image::from_icon_name("system-run-symbolic"));
            imp.pending_ops_group.add(&row);
            imp.op_rows.borrow_mut().push(row);
        }
    }

    pub(super) fn parent_window(&self) -> Option<gtk4::Window> {
        self.root().and_then(|r| r.downcast::<gtk4::Window>().ok())
    }

    pub(super) fn used_mbr_primary_slots(
        slots: &[DiskSlot],
        ext: Option<&ExtendedContainer>,
    ) -> BTreeSet<u32> {
        let mut used: BTreeSet<u32> = slots
            .iter()
            .filter(|s| !s.is_free && s.part_type != "logical" && (1..=4).contains(&s.number))
            .map(|s| s.number)
            .collect();
        if let Some(e) = ext {
            if (1..=4).contains(&e.number) {
                used.insert(e.number);
            }
        }
        used
    }

    pub(super) fn next_part_num_for(&self, disk_path: &str, part_type: &str) -> u32 {
        let slots = self
            .imp()
            .disk_slots
            .borrow()
            .get(disk_path)
            .cloned()
            .unwrap_or_default();
        let ext = self.imp().disk_extended.borrow().get(disk_path).cloned();
        let mut used: BTreeSet<u32> = slots
            .iter()
            .filter(|s| !s.is_free && s.number > 0)
            .map(|s| s.number)
            .collect();
        if let Some(ref e) = ext {
            if e.number > 0 {
                used.insert(e.number);
            }
        }
        if part_type == "logical" {
            let mut n = 5u32;
            while used.contains(&n) {
                n += 1;
            }
            return n;
        }
        let mut n = 1u32;
        while used.contains(&n) {
            n += 1;
        }
        n
    }

    pub(super) fn apply_manual_resize(
        &self,
        state: &SharedState,
        disk: &DiskInfo,
        slot_idx: usize,
        new_start_mib: u64,
        new_mib: u64,
    ) {
        let Some(slot) = self
            .imp()
            .disk_slots
            .borrow()
            .get(&disk.path)
            .and_then(|v| v.get(slot_idx).cloned())
        else {
            return;
        };
        let old_start = slot.start_mib;
        let old_mib = slot.size_mib;
        if (new_mib == old_mib && new_start_mib == old_start) || slot.is_free {
            self.imp().manual_partition_bar.queue_draw();
            return;
        }

        let old_end = old_start + old_mib;
        let new_end = new_start_mib + new_mib;
        let mut new_sel_idx = slot_idx;

        {
            let mut map = self.imp().disk_slots.borrow_mut();
            if let Some(mut slots) = map.remove(&disk.path) {
                if let Some(cur) = slots.get_mut(slot_idx) {
                    cur.start_mib = new_start_mib;
                    cur.size_mib = new_mib;
                }

                // Adjust following free space if right edge moved.
                if new_end > old_end {
                    let grow_delta = new_end - old_end;
                    if let Some(nxt) = slots.get_mut(slot_idx + 1) {
                        if nxt.is_free {
                            nxt.start_mib = new_end;
                            nxt.size_mib = nxt.size_mib.saturating_sub(grow_delta);
                        }
                    }
                } else if new_end < old_end {
                    let shrink_delta = old_end - new_end;
                    let has_next_free = slots.get(slot_idx + 1).is_some_and(|n| n.is_free);
                    if has_next_free {
                        let nxt = &mut slots[slot_idx + 1];
                        nxt.start_mib = new_end;
                        nxt.size_mib += shrink_delta;
                    } else {
                        slots.insert(
                            slot_idx + 1,
                            DiskSlot::free(&disk.path, new_end, shrink_delta, slot.in_extended),
                        );
                    }
                }

                // Adjust preceding free space if left edge moved.
                if new_start_mib < old_start {
                    let left_grow = old_start - new_start_mib;
                    if slot_idx > 0 {
                        if let Some(prev) = slots.get_mut(slot_idx - 1) {
                            if prev.is_free {
                                prev.size_mib = prev.size_mib.saturating_sub(left_grow);
                            }
                        }
                    }
                } else if new_start_mib > old_start {
                    let left_shrink = new_start_mib - old_start;
                    let has_prev_free = slot_idx > 0 && slots[slot_idx - 1].is_free;
                    if has_prev_free {
                        slots[slot_idx - 1].size_mib += left_shrink;
                    } else {
                        slots.insert(
                            slot_idx,
                            DiskSlot::free(&disk.path, old_start, left_shrink, slot.in_extended),
                        );
                    }
                }

                let merged = self.coalesce_free(slots);
                if let Some(pos) = merged.iter().position(|s| {
                    !s.is_free && s.number == slot.number && s.partition_path == slot.partition_path
                }) {
                    new_sel_idx = pos;
                }
                map.insert(disk.path.clone(), merged);
            }
        }
        self.imp().selected_slot_idx.set(new_sel_idx as isize);

        {
            let mut st = state.borrow_mut();
            if slot.is_new {
                for op in &mut st.request.storage.operations {
                    if op.kind == PartitionOpKind::Create
                        && op.partition_path == slot.partition_path
                    {
                        op.start_mib = new_start_mib;
                        op.size_mib = new_mib;
                        let mp_note = if op.mountpoint.is_empty() {
                            String::new()
                        } else {
                            format!(" mounted at {}", op.mountpoint)
                        };
                        op.summary = format!(
                            "Create {} {} partition {}{mp_note}",
                            format_mib(new_mib),
                            op.filesystem,
                            op.partition_path
                        );
                    }
                }
            } else {
                let prev_orig = st
                    .request
                    .storage
                    .operations
                    .iter()
                    .find(|op| {
                        op.kind == PartitionOpKind::Resize
                            && op.partition_path == slot.partition_path
                    })
                    .map(|op| (op.start_mib, op.size_mib));
                let (orig_start, orig_size) = prev_orig.unwrap_or((old_start, old_mib));

                st.request.storage.operations.retain(|op| {
                    !(op.kind == PartitionOpKind::Resize
                        && op.partition_path == slot.partition_path)
                });
                let tbl = self
                    .imp()
                    .disk_tables
                    .borrow()
                    .get(&disk.path)
                    .cloned()
                    .unwrap_or_else(|| "gpt".into());
                if new_start_mib != orig_start || new_mib != orig_size {
                    let summary = if new_start_mib != orig_start {
                        format!(
                            "Move/Resize {}: {} -> {} (start {} MiB)",
                            slot.partition_path,
                            format_mib(orig_size),
                            format_mib(new_mib),
                            new_start_mib
                        )
                    } else {
                        format!(
                            "Resize {}: {} -> {}",
                            slot.partition_path,
                            format_mib(orig_size),
                            format_mib(new_mib)
                        )
                    };
                    st.request.storage.operations.push(PartitionOperation {
                        kind: PartitionOpKind::Resize,
                        disk_path: disk.path.clone(),
                        partition_path: slot.partition_path.clone(),
                        partition_number: slot.number,
                        start_mib: orig_start,
                        new_start_mib: if new_start_mib != orig_start {
                            new_start_mib
                        } else {
                            0
                        },
                        size_mib: orig_size,
                        new_size_mib: new_mib,
                        filesystem: slot.filesystem.clone(),
                        mountpoint: String::new(),
                        label: String::new(),
                        flags: Vec::new(),
                        table_type: tbl,
                        part_type: slot.part_type.clone(),
                        summary,
                    });
                }
            }
        }

        self.render_manual_editor(state);
        self.sync_targets(state);
    }
}
