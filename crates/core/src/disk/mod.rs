mod context;
mod device;
mod filesystem;
mod fstab;
mod luks2;
mod lvm;
mod manual_storage;
mod operations;
mod prepare;
mod raid;
mod teardown;
#[cfg(test)]
mod tests;

use context::ensure_clean_temp_mount;
pub use context::{CmdOutput, MountContext, PreparedTarget};
use device::{
    blkid_fstype, is_ssd, list_disk_partitions_live, parted_end_arg, probe_disk_size_mib,
    which_exists,
};
pub use device::{blkid_uuid, parent_disk_path, partition_path};
use filesystem::{delete_btrfs_subvolume_recursive, format_and_mount_root, setup_swapfile};
pub use filesystem::{filesystem_backend, FilesystemBackend, FilesystemCapabilities};
pub use fstab::{configured_btrfs_subvolumes, render_fstab, write_fstab};
pub use luks2::tpm2_available;
pub use lvm::validate_lvm_vg_name;
use lvm::{infer_lvm_vg_from_path, setup_lvm_layout};
pub use manual_storage::apply_manual_raid_and_lvm_ops;
use manual_storage::ensure_manual_device_not_live;
pub use operations::apply_partition_operations;
use operations::wipe_and_partition_disk;
pub use prepare::prepare_storage;
pub use raid::{
    raid_backend_ops, sanitize_md_name, validate_btrfs_raid_plan, validate_raid_plan,
    write_mdadm_conf, RaidBackendCapabilities, RaidBackendOps,
};
use teardown::{ensure_not_live_media, teardown_block_device, unmount_and_teardown_holders};

use crate::model::SwapMode;

pub fn effective_swap_mib(swap_mode: SwapMode, swap_size_mib: u64, total_ram_bytes: u64) -> u64 {
    match swap_mode {
        SwapMode::None => 0,
        SwapMode::File => swap_size_mib,
        SwapMode::Partition => swap_size_mib.max(512),
        SwapMode::FileHibernate | SwapMode::PartitionHibernate => {
            let ram_mib = (total_ram_bytes / (1024 * 1024)).max(2048);
            swap_size_mib.max(ram_mib)
        }
    }
}
