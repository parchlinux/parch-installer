use libadwaita::prelude::*;
use libadwaita::subclass::prelude::*;

use super::plan_sync::table_type_or_gpt;
use super::PartitionPage;
use crate::{format_mib, InstallerState};
use parch_installer_core::disk::{parent_disk_path, partition_path};
use parch_installer_core::model::{
    DiskInfo, FilesystemType, PartitionOpKind, PartitionOperation, RefreshHomeMigration,
};

impl PartitionPage {
    pub(super) fn sync_refresh_plan(&self, st: &mut InstallerState, el_disks: &[DiskInfo]) {
        let imp = self.imp();
        st.request.storage.refresh_root_partition = self.chosen_refresh_part(&imp.refresh_root_row);
        st.request.storage.target_disk = if st.request.storage.refresh_root_partition.is_empty() {
            String::new()
        } else {
            parent_disk_path(&st.request.storage.refresh_root_partition)
        };
        st.request.storage.refresh_efi_partition = self.chosen_refresh_part(&imp.refresh_efi_row);
        st.request.storage.refresh_home_partition = self.chosen_refresh_part(&imp.refresh_home_row);

        let root_fs_str = el_disks
            .iter()
            .flat_map(|d| d.partitions.iter())
            .find(|p| p.path == st.request.storage.refresh_root_partition)
            .map(|p| p.fs_type.to_lowercase())
            .unwrap_or_default();
        if root_fs_str == "btrfs" {
            st.request.storage.filesystem = FilesystemType::Btrfs;
        } else if matches!(root_fs_str.as_str(), "ext4" | "ext3" | "ext2") {
            st.request.storage.filesystem = FilesystemType::Ext4;
        }

        st.request.storage.operations.clear();
        st.request.storage.refresh_home_migration = None;

        let migrate_active = st.request.storage.refresh_home_partition.is_empty()
            && imp.refresh_migrate_home_row.is_active()
            && imp.refresh_home_feasible.get();
        if migrate_active {
            self.sync_refresh_home_migration(st);
        }
    }

    fn sync_refresh_home_migration(&self, st: &mut InstallerState) {
        let imp = self.imp();
        let targets = imp.refresh_home_targets.borrow();
        if let Some(opt) = targets.get(imp.refresh_home_target_row.selected() as usize) {
            let root_part = st.request.storage.refresh_root_partition.clone();
            let probes = imp.refresh_home_probes.borrow();
            let cached_probe = probes.get(&root_part);
            let (min_kept_mib, avail_mib) =
                self.compute_target_max_avail_mib(opt, &root_part, cached_probe);
            let min_needed_mib = cached_probe
                .map(|pr| (pr.min_recommended_home_bytes.div_ceil(1024 * 1024)).max(2048))
                .unwrap_or(2048);

            if avail_mib >= min_needed_mib {
                let raw_mib = (imp.refresh_home_size_row.value() * 1024.0).round() as u64;
                let alloc_mib = raw_mib.clamp(min_needed_mib, avail_mib);
                let mut ops = Vec::new();
                let (
                    shrink_part,
                    shrink_fs,
                    shrink_num,
                    shrink_start_mib,
                    shrink_orig_mib,
                    shrink_new_mib,
                    new_start,
                    create_size,
                ) = if let Some(ref p) = opt.part {
                    let kept_mib = opt.orig_mib.saturating_sub(alloc_mib).max(min_kept_mib);
                    let actual_alloc = opt.orig_mib.saturating_sub(kept_mib);
                    let tbl = table_type_or_gpt(&opt.disk);
                    ops.push(PartitionOperation {
                        kind: PartitionOpKind::Resize,
                        disk_path: opt.disk.path.clone(),
                        partition_path: p.path.clone(),
                        partition_number: p.number,
                        start_mib: opt.start_mib,
                        new_start_mib: 0,
                        size_mib: opt.orig_mib,
                        new_size_mib: kept_mib,
                        filesystem: p.fs_type.clone(),
                        mountpoint: String::new(),
                        label: String::new(),
                        flags: Vec::new(),
                        table_type: tbl,
                        part_type: String::new(),
                        summary: format!(
                            "Shrink {} ({} -> {}) for new /home",
                            p.path,
                            format_mib(opt.orig_mib),
                            format_mib(kept_mib)
                        ),
                    });
                    (
                        p.path.clone(),
                        p.fs_type.clone(),
                        p.number,
                        opt.start_mib,
                        opt.orig_mib,
                        kept_mib,
                        opt.start_mib + kept_mib + 1,
                        actual_alloc.saturating_sub(2).max(1024),
                    )
                } else {
                    (
                        String::new(),
                        String::new(),
                        0,
                        0,
                        0,
                        0,
                        opt.start_mib + 1,
                        alloc_mib.saturating_sub(2).max(1024),
                    )
                };

                let new_home_path = partition_path(&opt.disk.path, opt.new_home_number);
                let tbl = table_type_or_gpt(&opt.disk);
                ops.push(PartitionOperation {
                    kind: PartitionOpKind::Create,
                    disk_path: opt.disk.path.clone(),
                    partition_path: new_home_path.clone(),
                    partition_number: opt.new_home_number,
                    start_mib: new_start,
                    new_start_mib: 0,
                    size_mib: create_size,
                    new_size_mib: 0,
                    filesystem: "ext4".to_string(),
                    mountpoint: "/home".to_string(),
                    label: "ParchHome".to_string(),
                    flags: Vec::new(),
                    table_type: tbl,
                    part_type: opt.part_type.clone(),
                    summary: format!(
                        "Create {} ({} ext4) for /home",
                        new_home_path,
                        format_mib(create_size)
                    ),
                });

                st.request.storage.operations = ops;
                st.request.storage.refresh_home_migration = Some(RefreshHomeMigration {
                    disk_path: opt.disk.path.clone(),
                    shrink_partition: shrink_part,
                    shrink_partition_fs: shrink_fs,
                    shrink_partition_number: shrink_num,
                    shrink_start_mib,
                    shrink_original_mib: shrink_orig_mib,
                    shrink_new_mib,
                    new_home_start_mib: new_start,
                    new_home_size_mib: create_size,
                    new_home_number: opt.new_home_number,
                    new_home_partition: new_home_path,
                    home_used_bytes: cached_probe.map(|p| p.home_used_bytes).unwrap_or(0),
                    min_required_bytes: cached_probe
                        .map(|p| p.min_recommended_home_bytes)
                        .unwrap_or(min_needed_mib * 1024 * 1024),
                });
            }
        }
    }
}
