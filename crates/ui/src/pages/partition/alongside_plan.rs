use libadwaita::prelude::*;
use libadwaita::subclass::prelude::*;

use super::plan_sync::table_type_or_gpt;
use super::PartitionPage;
use crate::{format_mib, InstallerState};
use parch_installer_core::disk::partition_path;
use parch_installer_core::model::{
    AlongsideConfig, FilesystemType, PartitionOpKind, PartitionOperation,
};

impl PartitionPage {
    pub(super) fn sync_alongside_plan(&self, st: &mut InstallerState, is_uefi: bool) {
        let imp = self.imp();
        let al_opts = imp.alongside_options.borrow();
        if let Some(opt) = al_opts.get(imp.alongside_target_row.selected() as usize) {
            let fs_al = if imp.alongside_fs_row.selected() == 1 {
                FilesystemType::Ext4
            } else {
                FilesystemType::Btrfs
            };
            let raw_new_mib = (imp.alongside_spin_row.value() * 1024.0).round() as u64;
            let mut ops = Vec::new();
            let (new_start, create_size, new_mib) = if let Some(ref p) = opt.part {
                let max_shrink_alloc = opt.orig_mib.saturating_sub(opt.min_existing_mib);
                let nmib = raw_new_mib.min(max_shrink_alloc).max(1024);
                let kept_mib = opt.orig_mib.saturating_sub(nmib);
                ops.push(PartitionOperation {
                    kind: PartitionOpKind::Resize,
                    disk_path: opt.disk.path.clone(),
                    partition_path: p.path.clone(),
                    partition_number: p.number,
                    start_mib: opt.shrink_start_mib,
                    new_start_mib: 0,
                    size_mib: opt.orig_mib,
                    new_size_mib: kept_mib,
                    filesystem: p.fs_type.clone(),
                    mountpoint: String::new(),
                    label: String::new(),
                    flags: Vec::new(),
                    table_type: table_type_or_gpt(&opt.disk),
                    part_type: String::new(),
                    summary: format!(
                        "Shrink {} ({} -> {})",
                        p.path,
                        format_mib(opt.orig_mib),
                        format_mib(kept_mib)
                    ),
                });
                // Leave a 1 MiB alignment buffer on each side so parted mkpart never collides with sector rounding
                (
                    opt.shrink_start_mib + kept_mib + 1,
                    nmib.saturating_sub(2).max(1024),
                    nmib,
                )
            } else {
                let nmib = raw_new_mib.min(opt.orig_mib).max(1024);
                (
                    opt.shrink_start_mib + 1,
                    nmib.saturating_sub(2).max(1024),
                    nmib,
                )
            };

            let new_part_path = partition_path(&opt.disk.path, opt.new_root_number);
            ops.push(PartitionOperation {
                kind: PartitionOpKind::Create,
                disk_path: opt.disk.path.clone(),
                partition_path: new_part_path.clone(),
                partition_number: opt.new_root_number,
                start_mib: new_start,
                new_start_mib: 0,
                size_mib: create_size,
                new_size_mib: 0,
                filesystem: fs_al.as_str().to_string(),
                mountpoint: "/".to_string(),
                label: "ParchLinux".to_string(),
                flags: Vec::new(),
                table_type: table_type_or_gpt(&opt.disk),
                part_type: opt.part_type.clone(),
                summary: format!(
                    "Create {} {} partition {new_part_path} for Parch Linux (/)",
                    format_mib(create_size),
                    fs_al.as_str()
                ),
            });

            st.request.storage.operations = ops;
            st.request.storage.target_disk = opt.disk.path.clone();
            st.request.storage.alongside = Some(AlongsideConfig {
                disk_path: opt.disk.path.clone(),
                shrink_partition: opt
                    .part
                    .as_ref()
                    .map(|p| p.path.clone())
                    .unwrap_or_default(),
                shrink_partition_fs: opt
                    .part
                    .as_ref()
                    .map(|p| p.fs_type.clone())
                    .unwrap_or_default(),
                shrink_partition_number: opt.part.as_ref().map(|p| p.number).unwrap_or(0),
                shrink_start_mib: opt.shrink_start_mib,
                shrink_original_mib: opt.orig_mib,
                shrink_new_mib: opt.orig_mib.saturating_sub(new_mib),
                new_root_start_mib: new_start,
                new_root_size_mib: create_size,
                new_root_number: opt.new_root_number,
                efi_partition: if is_uefi {
                    opt.efi_partition.clone()
                } else {
                    String::new()
                },
                filesystem: fs_al,
            });
            st.request.storage.filesystem = fs_al;
        } else {
            st.request.storage.target_disk.clear();
            st.request.storage.alongside = None;
            st.request.storage.operations.clear();
        }
    }
}
