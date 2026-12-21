use gtk4::prelude::*;
use libadwaita::prelude::*;
use libadwaita::subclass::prelude::*;
use std::cell::{Cell, RefCell};
use std::f64::consts::FRAC_PI_2;
use std::rc::Rc;

use super::{DiskSlot, DragPreview, PartitionPage, RenderedSegment, ResizeEdge};
use crate::{format_mib, SharedState};
use parch_installer_core::model::DiskInfo;

fn draw_rounded_rect(cr: &gtk4::cairo::Context, x: f64, y: f64, w: f64, h: f64, r: f64) {
    let radius = r.min(w / 2.0).min(h / 2.0).max(0.0);
    cr.new_sub_path();
    cr.arc(x + w - radius, y + radius, radius, -FRAC_PI_2, 0.0);
    cr.arc(x + w - radius, y + h - radius, radius, 0.0, FRAC_PI_2);
    cr.arc(
        x + radius,
        y + h - radius,
        radius,
        FRAC_PI_2,
        std::f64::consts::PI,
    );
    cr.arc(
        x + radius,
        y + radius,
        radius,
        std::f64::consts::PI,
        3.0 * FRAC_PI_2,
    );
    cr.close_path();
}

fn fs_rgba(slot: &DiskSlot) -> (f64, f64, f64, f64) {
    if slot.is_free {
        return (0.48, 0.50, 0.54, 0.16);
    }
    match slot.filesystem.to_lowercase().as_str() {
        "btrfs" => (0.18, 0.76, 0.49, 0.42),
        fs if fs.starts_with("ext") && fs != "extended" => (0.21, 0.52, 0.89, 0.42),
        "extended" => (0.18, 0.58, 0.72, 0.24),
        "fat32" | "vfat" => (0.90, 0.65, 0.04, 0.42),
        fs if fs.contains("swap") => (0.75, 0.38, 0.80, 0.42),
        "ntfs" | "ntfs3" => (0.85, 0.48, 0.18, 0.38),
        _ => (0.55, 0.55, 0.58, 0.36),
    }
}

impl PartitionPage {
    pub(super) fn setup_alongside_bar(&self, _state: &SharedState) {
        let obj_c = self.clone();
        self.imp()
            .alongside_split_bar
            .set_draw_func(move |_da, cr, w, h| {
                let wf = w as f64;
                let hf = h as f64;
                let imp = obj_c.imp();
                let opts = imp.alongside_options.borrow();
                let idx = imp.alongside_target_row.selected() as usize;
                let Some(opt) = opts.get(idx) else {
                    draw_rounded_rect(cr, 0.0, 2.0, wf, hf - 4.0, 10.0);
                    cr.set_source_rgba(0.5, 0.5, 0.54, 0.20);
                    let _ = cr.fill();
                    return;
                };

                let total_gib = (opt.orig_mib as f64 / 1024.0).max(1.0);
                let parch_gib = imp.alongside_spin_row.value().clamp(1.0, total_gib);
                let left_gib = (total_gib - parch_gib).max(0.0);
                let left_ratio = if opt.part.is_some() {
                    (left_gib / total_gib).clamp(0.03, 0.97)
                } else {
                    (left_gib / total_gib).clamp(0.0, 0.97)
                };

                let gap = 10.0;
                let usable_w = (wf - gap).max(20.0);
                let left_w = usable_w * left_ratio;
                let right_x = left_w + gap;
                let right_w = (wf - right_x).max(10.0);
                let bar_y = 4.0;
                let bar_h = hf - 8.0;

                // Left segment (Existing OS / Remaining free)
                if left_w >= 2.0 {
                    draw_rounded_rect(cr, 0.0, bar_y, left_w, bar_h, 10.0);
                    cr.set_source_rgba(0.90, 0.65, 0.04, 0.34);
                    let _ = cr.fill_preserve();
                    cr.set_source_rgba(0.90, 0.65, 0.04, 0.85);
                    cr.set_line_width(1.5);
                    let _ = cr.stroke();
                }

                // Right segment (Parch Linux)
                draw_rounded_rect(cr, right_x, bar_y, right_w, bar_h, 10.0);
                cr.set_source_rgba(0.18, 0.76, 0.49, 0.36);
                let _ = cr.fill_preserve();
                cr.set_source_rgba(0.18, 0.76, 0.49, 0.90);
                cr.set_line_width(1.5);
                let _ = cr.stroke();

                // Interactive drag handle pill between bars
                let hx = left_w + 1.5;
                let hw = gap - 3.0;
                draw_rounded_rect(cr, hx, bar_y + 4.0, hw, bar_h - 8.0, 4.0);
                cr.set_source_rgba(0.85, 0.88, 0.94, 0.90);
                let _ = cr.fill();

                // Text labels inside bars
                cr.set_font_size(12.5);
                let left_text = if opt.part.is_some() {
                    format!("{left_gib:.1} GiB")
                } else {
                    format!("Free {left_gib:.1} GiB")
                };
                let right_text = format!("Parch {parch_gib:.1} GiB");

                cr.set_source_rgba(0.96, 0.96, 0.98, 0.95);
                if let Ok(ext) = cr.text_extents(&left_text) {
                    if ext.width() + 14.0 < left_w {
                        cr.move_to((left_w - ext.width()) / 2.0, bar_y + bar_h / 2.0 + 4.5);
                        let _ = cr.show_text(&left_text);
                    }
                }
                if let Ok(ext) = cr.text_extents(&right_text) {
                    if ext.width() + 14.0 < right_w {
                        cr.move_to(
                            right_x + (right_w - ext.width()) / 2.0,
                            bar_y + bar_h / 2.0 + 4.5,
                        );
                        let _ = cr.show_text(&right_text);
                    }
                }
            });

        // Mouse drag support on Alongside bar
        self.imp()
            .alongside_split_bar
            .set_cursor_from_name(Some("ew-resize"));
        let drag = gtk4::GestureDrag::new();
        let drag_start_parch = Rc::new(Cell::new(0.0_f64));
        {
            let obj_c = self.clone();
            let sp_c = Rc::clone(&drag_start_parch);
            drag.connect_drag_begin(move |_, _, _| {
                sp_c.set(obj_c.imp().alongside_spin_row.value());
            });
        }
        {
            let obj_c = self.clone();
            let sp_c = Rc::clone(&drag_start_parch);
            drag.connect_drag_update(move |_, offset_x, _| {
                let imp = obj_c.imp();
                let w = imp.alongside_split_bar.width().max(100) as f64;
                let opts = imp.alongside_options.borrow();
                let idx = imp.alongside_target_row.selected() as usize;
                let Some(opt) = opts.get(idx) else {
                    return;
                };
                let total_gib = (opt.orig_mib as f64 / 1024.0).max(1.0);
                // Dragging right grows Left (shrinks Parch); dragging left grows Parch
                let delta_gib = -(offset_x / w) * total_gib;
                let adj = imp.alongside_spin_row.adjustment();
                let clamped = (sp_c.get() + delta_gib).clamp(adj.lower(), adj.upper());
                drop(opts);
                imp.alongside_spin_row
                    .set_value((clamped * 10.0).round() / 10.0);
            });
        }
        self.imp().alongside_split_bar.add_controller(drag);
    }

    fn is_fs_or_slot_resizable(slot: &DiskSlot) -> bool {
        if slot.is_free || slot.part_type == "extended" {
            return false;
        }
        slot.is_new
            || slot.format_pending
            || matches!(
                slot.filesystem.to_lowercase().as_str(),
                "btrfs"
                    | "ext4"
                    | "ext3"
                    | "ext2"
                    | "ntfs"
                    | "ntfs3"
                    | "fat32"
                    | "vfat"
                    | "unformatted"
                    | "linux-swap"
                    | "swap"
            )
    }

    fn can_resize_left(disk_slots: &[DiskSlot], idx: usize) -> bool {
        let Some(s) = disk_slots.get(idx) else {
            return false;
        };
        let prev_free = idx > 0
            && disk_slots
                .get(idx - 1)
                .is_some_and(|p| p.is_free && p.in_extended == s.in_extended);
        Self::is_fs_or_slot_resizable(s) && prev_free
    }

    fn can_resize_right(disk_slots: &[DiskSlot], idx: usize) -> bool {
        let Some(s) = disk_slots.get(idx) else {
            return false;
        };
        let next_free = disk_slots
            .get(idx + 1)
            .is_some_and(|n| n.is_free && n.in_extended == s.in_extended);
        Self::is_fs_or_slot_resizable(s) && (s.size_mib > 128 || next_free)
    }

    pub(super) fn is_slot_resizable(disk_slots: &[DiskSlot], idx: usize) -> bool {
        Self::can_resize_left(disk_slots, idx) || Self::can_resize_right(disk_slots, idx)
    }

    fn hit_resize_edge(
        segs: &[RenderedSegment],
        mx: f64,
        sel: isize,
        selected_only: bool,
    ) -> Option<(RenderedSegment, ResizeEdge)> {
        let check_seg = |seg: &RenderedSegment| -> Option<ResizeEdge> {
            if seg.slot.is_free {
                return None;
            }
            let dl = if seg.can_resize_left {
                (mx - seg.x0).abs()
            } else {
                f64::INFINITY
            };
            let dr = if seg.can_resize_right {
                (mx - seg.x1).abs()
            } else {
                f64::INFINITY
            };
            if dl <= 10.0 && dl <= dr {
                Some(ResizeEdge::Left)
            } else if dr <= 10.0 {
                Some(ResizeEdge::Right)
            } else {
                None
            }
        };

        if let Some(seg) = segs.iter().find(|s| s.slot_idx as isize == sel) {
            if let Some(edge) = check_seg(seg) {
                return Some((seg.clone(), edge));
            }
        }
        if selected_only {
            return None;
        }
        for seg in segs {
            if let Some(edge) = check_seg(seg) {
                return Some((seg.clone(), edge));
            }
        }
        None
    }

    pub(super) fn setup_manual_bar(&self, state: &SharedState) {
        let obj_c = self.clone();
        self.imp()
            .manual_partition_bar
            .set_draw_func(move |_da, cr, w, h| {
                let wf = w as f64;
                let hf = h as f64;
                let imp = obj_c.imp();

                // Background trough
                draw_rounded_rect(cr, 0.0, 2.0, wf, hf - 4.0, 10.0);
                cr.set_source_rgba(0.45, 0.46, 0.50, 0.14);
                let _ = cr.fill();

                let Some(disk) = obj_c.active_manual_disk() else {
                    return;
                };
                let slots = imp
                    .disk_slots
                    .borrow()
                    .get(&disk.path)
                    .cloned()
                    .unwrap_or_default();
                if slots.is_empty() {
                    return;
                }

                struct DrawItem {
                    real_idx: Option<usize>,
                    slot: DiskSlot,
                    eff_size: u64,
                    can_l: bool,
                    can_r: bool,
                }

                let drag_ov = *imp.drag_preview.borrow();
                let mut items: Vec<DrawItem> = Vec::with_capacity(slots.len() + 1);
                for (i, s) in slots.iter().enumerate() {
                    let can_l = Self::can_resize_left(&slots, i);
                    let can_r = Self::can_resize_right(&slots, i);
                    if let Some(ov) = drag_ov {
                        if ov.edge == ResizeEdge::Left && i + 1 == ov.slot_idx && s.is_free {
                            let combined = s.size_mib + slots[ov.slot_idx].size_mib;
                            let rem_free = combined.saturating_sub(ov.size_mib);
                            if rem_free > 0 {
                                items.push(DrawItem {
                                    real_idx: Some(i),
                                    slot: s.clone(),
                                    eff_size: rem_free,
                                    can_l: false,
                                    can_r: false,
                                });
                            }
                            continue;
                        }
                        if ov.edge == ResizeEdge::Left
                            && i == ov.slot_idx
                            && (i == 0 || !slots[i - 1].is_free)
                            && ov.size_mib < s.size_mib
                        {
                            let virt = DiskSlot::free(
                                &disk.path,
                                s.start_mib,
                                s.size_mib - ov.size_mib,
                                s.in_extended,
                            );
                            items.push(DrawItem {
                                real_idx: None,
                                eff_size: virt.size_mib,
                                slot: virt,
                                can_l: false,
                                can_r: false,
                            });
                        }
                        if i == ov.slot_idx {
                            items.push(DrawItem {
                                real_idx: Some(i),
                                slot: s.clone(),
                                eff_size: ov.size_mib.max(1),
                                can_l,
                                can_r,
                            });
                            let has_next_free = slots.get(i + 1).is_some_and(|n| n.is_free);
                            if ov.edge == ResizeEdge::Right
                                && !has_next_free
                                && ov.size_mib < s.size_mib
                            {
                                let virt = DiskSlot::free(
                                    &disk.path,
                                    s.start_mib + ov.size_mib,
                                    s.size_mib - ov.size_mib,
                                    s.in_extended,
                                );
                                items.push(DrawItem {
                                    real_idx: None,
                                    eff_size: virt.size_mib,
                                    slot: virt,
                                    can_l: false,
                                    can_r: false,
                                });
                            }
                            continue;
                        }
                        if ov.edge == ResizeEdge::Right && i == ov.slot_idx + 1 && s.is_free {
                            let combined = slots[ov.slot_idx].size_mib + s.size_mib;
                            let rem_free = combined.saturating_sub(ov.size_mib);
                            if rem_free > 0 {
                                items.push(DrawItem {
                                    real_idx: Some(i),
                                    slot: s.clone(),
                                    eff_size: rem_free,
                                    can_l: false,
                                    can_r: false,
                                });
                            }
                            continue;
                        }
                    }
                    items.push(DrawItem {
                        real_idx: Some(i),
                        slot: s.clone(),
                        eff_size: s.size_mib,
                        can_l,
                        can_r,
                    });
                }

                let total_mib = items.iter().map(|it| it.eff_size).sum::<u64>().max(1);
                let pad_x = 4.0;
                let bar_w = (wf - 2.0 * pad_x).max(20.0);
                let gap = 3.0;
                let n = items.len();
                let avail_w = (bar_w - gap * (n.saturating_sub(1) as f64)).max(20.0);
                let min_seg = 18.0_f64.min(avail_w / n as f64);

                // Compute proportional pixel widths with small visual floor for tiny EFI slices
                let raw_ws: Vec<f64> = items
                    .iter()
                    .map(|it| avail_w * (it.eff_size as f64 / total_mib as f64))
                    .collect();
                let deficit: f64 = raw_ws.iter().map(|&r| (min_seg - r).max(0.0)).sum();
                let surplus: f64 = raw_ws.iter().map(|&r| (r - min_seg).max(0.0)).sum();

                let mut segs = Vec::with_capacity(slots.len());
                let mut x = pad_x;
                let right_edge_limit = wf - pad_x;
                let sel_idx = imp.selected_slot_idx.get();

                let draw_grip = |gx: f64, bar_y: f64, bar_h: f64| {
                    let pill_w = 3.6;
                    let pill_h = (bar_h - 14.0).max(10.0);
                    let pill_y = bar_y + (bar_h - pill_h) / 2.0;
                    draw_rounded_rect(cr, gx - 0.8, pill_y - 0.8, pill_w + 1.6, pill_h + 1.6, 2.4);
                    cr.set_source_rgba(0.04, 0.07, 0.12, 0.55);
                    let _ = cr.fill();
                    draw_rounded_rect(cr, gx, pill_y, pill_w, pill_h, 1.8);
                    cr.set_source_rgba(0.97, 0.98, 1.0, 0.98);
                    let _ = cr.fill();
                };

                for (pos, item) in items.iter().enumerate() {
                    let mut seg_w = if raw_ws[pos] <= min_seg {
                        min_seg
                    } else if surplus > 0.0 {
                        raw_ws[pos] - deficit * ((raw_ws[pos] - min_seg) / surplus)
                    } else {
                        raw_ws[pos]
                    };
                    if pos + 1 == n {
                        seg_w = (right_edge_limit - x).max(min_seg);
                    }

                    let bar_y = 4.0;
                    let bar_h = hf - 8.0;
                    let slot = &item.slot;
                    let (r, g, b, a) = fs_rgba(slot);
                    draw_rounded_rect(cr, x, bar_y, seg_w, bar_h, 7.0);
                    cr.set_source_rgba(r, g, b, a);
                    let _ = cr.fill_preserve();

                    let is_selected = item.real_idx.is_some_and(|idx| sel_idx == idx as isize);
                    if is_selected {
                        cr.set_source_rgba(0.42, 0.72, 1.0, 0.98);
                        cr.set_line_width(2.2);
                    } else if slot.part_type == "extended" {
                        cr.set_source_rgba(0.24, 0.78, 0.92, 0.75);
                        cr.set_dash(&[5.0, 3.0], 0.0);
                        cr.set_line_width(1.6);
                    } else if slot.is_free {
                        cr.set_source_rgba(0.60, 0.62, 0.66, 0.45);
                        cr.set_dash(&[4.0, 3.0], 0.0);
                        cr.set_line_width(1.2);
                    } else {
                        cr.set_source_rgba(r, g, b, 0.80);
                        cr.set_line_width(1.2);
                    }
                    let _ = cr.stroke();
                    cr.set_dash(&[], 0.0);

                    // Visual indicator bar for Logical / Free-in-Extended container slots
                    if slot.in_extended && seg_w >= 8.0 {
                        cr.set_source_rgba(0.24, 0.78, 0.92, 0.85);
                        cr.rectangle(x + 2.0, bar_y + bar_h - 3.5, (seg_w - 4.0).max(2.0), 2.5);
                        let _ = cr.fill();
                    }

                    // Draw drag grip handle(s) on selected resizable partition
                    if is_selected && seg_w >= 18.0 {
                        if item.can_l {
                            let gx = x + if seg_w >= 26.0 { 5.0 } else { 3.5 };
                            draw_grip(gx, bar_y, bar_h);
                        }
                        if item.can_r {
                            let gx = x + seg_w - if seg_w >= 26.0 { 8.6 } else { 7.1 };
                            draw_grip(gx, bar_y, bar_h);
                        }
                    }

                    // Label
                    let lbl = if slot.is_free {
                        if slot.in_extended {
                            format!("Free [Ext] ({})", format_mib(item.eff_size))
                        } else {
                            format!("Free ({})", format_mib(item.eff_size))
                        }
                    } else if slot.part_type == "extended" {
                        format!(
                            "Extended {} ({})",
                            slot.partition_path.rsplit('/').next().unwrap_or("Ext"),
                            format_mib(item.eff_size)
                        )
                    } else if !slot.mountpoint.is_empty() {
                        format!("{} ({})", slot.mountpoint, format_mib(item.eff_size))
                    } else {
                        format!(
                            "{} ({})",
                            slot.partition_path.rsplit('/').next().unwrap_or("Part"),
                            format_mib(item.eff_size)
                        )
                    };
                    cr.set_font_size(11.5);
                    cr.set_source_rgba(0.96, 0.97, 0.99, 0.95);
                    if let Ok(ext) = cr.text_extents(&lbl) {
                        let inset = if is_selected && (item.can_l || item.can_r) {
                            22.0
                        } else {
                            12.0
                        };
                        if ext.width() + inset < seg_w {
                            cr.move_to(x + (seg_w - ext.width()) / 2.0, bar_y + bar_h / 2.0 + 4.0);
                            let _ = cr.show_text(&lbl);
                        }
                    }

                    if let Some(real_idx) = item.real_idx {
                        segs.push(RenderedSegment {
                            slot_idx: real_idx,
                            x0: x,
                            x1: x + seg_w,
                            slot: slot.clone(),
                            can_resize_left: item.can_l,
                            can_resize_right: item.can_r,
                        });
                    }
                    x += seg_w + gap;
                }

                *imp.rendered_segments.borrow_mut() = segs;
            });

        // Motion cursor feedback (`ew-resize` near resizable border of selected partition)
        let motion = gtk4::EventControllerMotion::new();
        {
            let obj_c = self.clone();
            motion.connect_motion(move |_, mx, _| {
                let imp = obj_c.imp();
                let segs = imp.rendered_segments.borrow();
                let sel = imp.selected_slot_idx.get();
                let on_edge = Self::hit_resize_edge(&segs, mx, sel, true).is_some();
                imp.manual_partition_bar.set_cursor_from_name(if on_edge {
                    Some("ew-resize")
                } else {
                    Some("pointer")
                });
            });
        }
        self.imp().manual_partition_bar.add_controller(motion);

        // Click to select partition / free space
        let click = gtk4::GestureClick::new();
        {
            let obj_c = self.clone();
            let st_c = Rc::clone(state);
            click.connect_pressed(move |_, n_press, x, _| {
                let seg_idx = obj_c
                    .imp()
                    .rendered_segments
                    .borrow()
                    .iter()
                    .find(|s| x >= s.x0 && x <= s.x1)
                    .map(|s| s.slot_idx);
                if let Some(i) = seg_idx {
                    obj_c.imp().selected_slot_idx.set(i as isize);
                    if let Some(row) = obj_c.imp().partitions_list.row_at_index(i as i32) {
                        obj_c.imp().partitions_list.select_row(Some(&row));
                    }
                    obj_c.select_slot_visual_only(i as isize, &st_c);
                    if n_press == 2 {
                        if obj_c.selected_slot().is_some_and(|s| s.is_free) {
                            obj_c.prompt_create_partition(&st_c);
                        } else {
                            obj_c.prompt_edit_partition(&st_c);
                        }
                    }
                }
            });
        }
        self.imp().manual_partition_bar.add_controller(click);

        // Drag left or right border handle on Manual bar to resize visually with mouse!
        let drag = gtk4::GestureDrag::new();
        struct DragCtx {
            slot_idx: usize,
            edge: ResizeEdge,
            orig_start: u64,
            orig_size: u64,
            min_mib: u64,
            max_mib: u64,
            px_per_mib: f64,
            disk: DiskInfo,
        }
        let drag_ctx: Rc<RefCell<Option<DragCtx>>> = Rc::new(RefCell::new(None));
        {
            let obj_c = self.clone();
            let dc = Rc::clone(&drag_ctx);
            drag.connect_drag_begin(move |_, start_x, _| {
                *dc.borrow_mut() = None;
                let Some(disk) = obj_c.active_manual_disk() else {
                    return;
                };
                let imp = obj_c.imp();
                let segs = imp.rendered_segments.borrow();
                let sel = imp.selected_slot_idx.get();
                let hit = Self::hit_resize_edge(&segs, start_x, sel, false);
                drop(segs);
                let Some((seg, edge)) = hit else {
                    return;
                };
                let slots = imp
                    .disk_slots
                    .borrow()
                    .get(&disk.path)
                    .cloned()
                    .unwrap_or_default();
                let allowed = match edge {
                    ResizeEdge::Left => Self::can_resize_left(&slots, seg.slot_idx),
                    ResizeEdge::Right => Self::can_resize_right(&slots, seg.slot_idx),
                };
                if !allowed {
                    return;
                }
                let max_mib = match edge {
                    ResizeEdge::Right => obj_c.max_partition_size_mib(&disk.path, seg.slot_idx),
                    ResizeEdge::Left => {
                        let prev_free = if seg.slot_idx > 0
                            && slots.get(seg.slot_idx - 1).is_some_and(|p| p.is_free)
                        {
                            slots[seg.slot_idx - 1].size_mib
                        } else {
                            0
                        };
                        seg.slot.size_mib + prev_free
                    }
                };
                let part_meta = disk
                    .partitions
                    .iter()
                    .find(|p| p.path == seg.slot.partition_path)
                    .cloned();
                let probed_min_mib = if !seg.slot.is_new && !seg.slot.format_pending {
                    part_meta
                        .as_ref()
                        .and_then(|p| p.estimated_min_bytes)
                        .map(|b| b.div_ceil(1024 * 1024).max(128))
                } else {
                    None
                };
                let hib_locked = !seg.slot.is_new
                    && !seg.slot.format_pending
                    && part_meta.as_ref().is_some_and(|p| p.hibernated_ntfs);
                let mut min_mib =
                    seg.slot
                        .size_mib
                        .min(if seg.slot.size_mib > 256 { 128 } else { 32 });
                if let Some(p_min) = probed_min_mib {
                    min_mib = min_mib.max(p_min.min(seg.slot.size_mib));
                }
                if hib_locked {
                    min_mib = seg.slot.size_mib;
                }
                let total_mib = slots.iter().map(|s| s.size_mib).sum::<u64>().max(1);
                let px_per_mib =
                    ((imp.manual_partition_bar.width().max(200) - 8) as f64) / (total_mib as f64);

                imp.selected_slot_idx.set(seg.slot_idx as isize);
                if let Some(row) = imp.partitions_list.row_at_index(seg.slot_idx as i32) {
                    imp.partitions_list.select_row(Some(&row));
                }
                *dc.borrow_mut() = Some(DragCtx {
                    slot_idx: seg.slot_idx,
                    edge,
                    orig_start: seg.slot.start_mib,
                    orig_size: seg.slot.size_mib,
                    min_mib,
                    max_mib,
                    px_per_mib,
                    disk,
                });
            });
        }
        {
            let obj_c = self.clone();
            let dc = Rc::clone(&drag_ctx);
            drag.connect_drag_update(move |_, offset_x, _| {
                let guard = dc.borrow();
                let Some(ctx) = guard.as_ref() else {
                    return;
                };
                let delta_mib = (offset_x / ctx.px_per_mib).round() as i64;
                let (target_start, target_size) = match ctx.edge {
                    ResizeEdge::Right => {
                        let sz = ctx
                            .orig_size
                            .saturating_add_signed(delta_mib)
                            .clamp(ctx.min_mib, ctx.max_mib);
                        (ctx.orig_start, sz)
                    }
                    ResizeEdge::Left => {
                        let orig_end = ctx.orig_start + ctx.orig_size;
                        let sz = ctx
                            .orig_size
                            .saturating_add_signed(-delta_mib)
                            .clamp(ctx.min_mib, ctx.max_mib);
                        (orig_end.saturating_sub(sz).max(1), sz)
                    }
                };
                let imp = obj_c.imp();
                *imp.drag_preview.borrow_mut() = Some(DragPreview {
                    slot_idx: ctx.slot_idx,
                    edge: ctx.edge,
                    start_mib: target_start,
                    size_mib: target_size,
                });
                imp.manual_bar_hint.set_text(&format!(
                    "Resizing partition #{}: {} -> {} (release mouse to apply)",
                    ctx.slot_idx + 1,
                    format_mib(ctx.orig_size),
                    format_mib(target_size)
                ));
                imp.manual_partition_bar.queue_draw();
            });
        }
        {
            let obj_c = self.clone();
            let st_c = Rc::clone(state);
            let dc = Rc::clone(&drag_ctx);
            drag.connect_drag_end(move |_, _, _| {
                let taken = dc.borrow_mut().take();
                let preview = obj_c.imp().drag_preview.borrow_mut().take();
                obj_c
                    .imp()
                    .manual_bar_hint
                    .set_text(&crate::tr("part-manual-hint"));
                if let (Some(ctx), Some(ov)) = (taken, preview) {
                    obj_c.apply_manual_resize(
                        &st_c,
                        &ctx.disk,
                        ctx.slot_idx,
                        ov.start_mib,
                        ov.size_mib,
                    );
                } else {
                    obj_c.imp().manual_partition_bar.queue_draw();
                }
            });
        }
        self.imp().manual_partition_bar.add_controller(drag);
    }
}
