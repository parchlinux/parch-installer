use std::collections::BTreeSet;

use super::{DiskSlot, ExtendedContainer, PartitionPage};
use parch_installer_core::model::{is_extended_part_type, is_mbr_table, DiskInfo, PartitionInfo};

impl PartitionPage {
    pub(super) fn build_initial_slots(&self, disk: &DiskInfo) -> Vec<DiskSlot> {
        self.build_initial_slots_with_ext(disk).0
    }

    pub(super) fn slot_from_part(
        disk: &DiskInfo,
        p: &PartitionInfo,
        part_type: &str,
        in_extended: bool,
    ) -> DiskSlot {
        let p_start = (p.start_bytes / (1024 * 1024)).max(1);
        let p_size = (p.size_bytes / (1024 * 1024)).max(1);
        DiskSlot {
            disk_path: disk.path.clone(),
            start_mib: p_start,
            size_mib: p_size,
            is_free: false,
            partition_path: p.path.clone(),
            number: p.number,
            filesystem: if part_type == "extended" {
                "extended".into()
            } else if p.fs_type.is_empty() {
                "unformatted".into()
            } else {
                p.fs_type.clone()
            },
            label: p.label.clone(),
            mountpoint: String::new(),
            format_pending: false,
            is_new: false,
            flags: p.flags.clone(),
            part_type: part_type.to_string(),
            in_extended,
        }
    }

    pub(super) fn build_initial_slots_with_ext(
        &self,
        disk: &DiskInfo,
    ) -> (Vec<DiskSlot>, Option<ExtendedContainer>) {
        let total_mib = (disk.size_bytes / (1024 * 1024)).saturating_sub(1).max(2);
        let is_mbr = is_mbr_table(&disk.partition_table);
        let mut slots = Vec::new();
        let mut cursor = 1u64;
        let mut parts: Vec<&PartitionInfo> = disk.partitions.iter().collect();
        parts.sort_by_key(|p| p.start_bytes);

        let ext_part = if is_mbr {
            parts
                .iter()
                .copied()
                .find(|p| is_extended_part_type(&p.part_type))
                .cloned()
        } else {
            None
        };

        let ext_container = ext_part.as_ref().map(|ep| {
            let s = (ep.start_bytes / (1024 * 1024)).max(1);
            let sz = (ep.size_bytes / (1024 * 1024)).max(1);
            ExtendedContainer {
                number: ep.number,
                path: ep.path.clone(),
                start_mib: s,
                end_mib: s + sz,
                is_new: false,
            }
        });

        let mut inner_parts: Vec<PartitionInfo> = Vec::new();
        let mut outer_items: Vec<(u64, bool, PartitionInfo)> = Vec::new();
        if let Some(ref ext) = ext_part {
            let ext_s = (ext.start_bytes / (1024 * 1024)).max(1);
            let ext_e = ext_s + (ext.size_bytes / (1024 * 1024)).max(1);
            outer_items.push((ext_s, true, ext.clone()));
            for p in parts.iter().copied() {
                if p.path == ext.path || is_extended_part_type(&p.part_type) {
                    continue;
                }
                let ps = (p.start_bytes / (1024 * 1024)).max(1);
                if p.number >= 5 || (ps >= ext_s && ps < ext_e) {
                    inner_parts.push(p.clone());
                } else {
                    outer_items.push((ps, false, p.clone()));
                }
            }
            outer_items.sort_by_key(|(s, _, _)| *s);
        } else {
            for p in parts.iter().copied() {
                let ps = (p.start_bytes / (1024 * 1024)).max(1);
                outer_items.push((ps, false, p.clone()));
            }
        }

        for (p_start, is_ext, p) in outer_items {
            let p_size = (p.size_bytes / (1024 * 1024)).max(1);
            if p_start > cursor && (p_start - cursor) >= 16 {
                slots.push(DiskSlot::free(&disk.path, cursor, p_start - cursor, false));
            }
            if is_ext {
                let ext_end = p_start + p_size;
                if inner_parts.is_empty() {
                    slots.push(Self::slot_from_part(disk, &p, "extended", false));
                } else {
                    let mut inner_cur = (p_start + 1).min(ext_end);
                    let mut max_inner_end = p_start + p_size;
                    for lp in &inner_parts {
                        let ls = (lp.start_bytes / (1024 * 1024)).max(1);
                        let lsz = (lp.size_bytes / (1024 * 1024)).max(1);
                        if ls > inner_cur && (ls - inner_cur) >= 16 {
                            slots.push(DiskSlot::free(&disk.path, inner_cur, ls - inner_cur, true));
                        }
                        slots.push(Self::slot_from_part(disk, lp, "logical", true));
                        inner_cur = inner_cur.max(ls + lsz + 1);
                        max_inner_end = max_inner_end.max(ls + lsz);
                    }
                    if ext_end > inner_cur && (ext_end - inner_cur) >= 16 {
                        slots.push(DiskSlot::free(
                            &disk.path,
                            inner_cur,
                            ext_end - inner_cur,
                            true,
                        ));
                    }
                    cursor = cursor.max(max_inner_end);
                }
                cursor = cursor.max(ext_end);
            } else {
                let pt = if is_mbr { "primary" } else { "" };
                slots.push(Self::slot_from_part(disk, &p, pt, false));
                cursor = cursor.max(p_start + p_size);
            }
        }

        if total_mib > cursor && (total_mib - cursor) >= 16 {
            slots.push(DiskSlot::free(
                &disk.path,
                cursor,
                total_mib - cursor,
                false,
            ));
        }

        if slots.is_empty() && total_mib > 2 {
            slots.push(DiskSlot::free(&disk.path, 1, total_mib - 1, false));
        }
        (slots, ext_container)
    }

    pub(super) fn coalesce_free(&self, slots: Vec<DiskSlot>) -> Vec<DiskSlot> {
        let mut merged: Vec<DiskSlot> = Vec::new();
        for s in slots {
            if let Some(last) = merged.last_mut() {
                if last.is_free && s.is_free && last.in_extended == s.in_extended {
                    last.size_mib += s.size_mib;
                    continue;
                }
            }
            if !s.is_free || s.size_mib >= 1 {
                merged.push(s);
            }
        }
        merged
    }

    pub(super) fn next_partition_alloc(disk: &DiskInfo, in_extended: bool) -> (u32, String, bool) {
        let used_nums: BTreeSet<u32> = disk
            .partitions
            .iter()
            .filter(|p| p.number > 0)
            .map(|p| p.number)
            .collect();
        if is_mbr_table(&disk.partition_table) {
            if in_extended {
                let mut n = 5u32;
                while used_nums.contains(&n) {
                    n += 1;
                }
                return (n, "logical".to_string(), false);
            }
            let used_prim_cnt = disk
                .partitions
                .iter()
                .filter(|p| (1..=4).contains(&p.number))
                .count();
            if used_prim_cnt >= 4 {
                return (0, "primary".to_string(), true);
            }
            let mut n = 1u32;
            while n <= 4 && used_nums.contains(&n) {
                n += 1;
            }
            return (n, "primary".to_string(), false);
        }
        let mut n = 1u32;
        while used_nums.contains(&n) {
            n += 1;
        }
        (n, String::new(), false)
    }
}
