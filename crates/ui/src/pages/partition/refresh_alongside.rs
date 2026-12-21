use gtk4::prelude::*;
use libadwaita::prelude::*;
use libadwaita::subclass::prelude::*;
use std::rc::Rc;

use super::{AlongsideOption, PartitionPage, RefreshHomeTargetOption};
use crate::{format_gib, SharedState};
use parch_installer_core::config::get_u64;
use parch_installer_core::disk::{effective_swap_mib, partition_path};
use parch_installer_core::model::{is_mbr_table, RefreshHomeProbe, SwapMode};
use parch_installer_core::probe::{
    probe_refresh_home, recommended_home_partition_bytes, MIN_SPLIT_REFRESH_ROOT_MIB,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RefreshHomeProbeMode {
    DryRunSynthetic,
    RootDirect,
    PrivilegedWorker,
}

fn refresh_home_probe_mode(dry_run: bool, is_root: bool) -> RefreshHomeProbeMode {
    if dry_run {
        RefreshHomeProbeMode::DryRunSynthetic
    } else if is_root {
        RefreshHomeProbeMode::RootDirect
    } else {
        RefreshHomeProbeMode::PrivilegedWorker
    }
}

impl PartitionPage {
    fn resolve_worker_bin(config_dir: Option<&std::path::Path>) -> Vec<String> {
        let on_path = std::env::var("PATH")
            .ok()
            .and_then(|paths| {
                paths
                    .split(':')
                    .map(|dir| std::path::Path::new(dir).join("parch-worker"))
                    .find(|p| p.is_file())
            })
            .is_some();
        let exe = if on_path {
            "parch-worker".to_string()
        } else if let Ok(cur) = std::env::current_exe() {
            let mut found = None;
            for anc in cur.ancestors().skip(1).take(6) {
                for cand in [anc.join("parch-worker"), anc.join("debug/parch-worker")] {
                    if cand.is_file() {
                        found = Some(cand.to_string_lossy().to_string());
                        break;
                    }
                }
                if found.is_some() {
                    break;
                }
            }
            found.unwrap_or_else(|| "parch-worker".to_string())
        } else {
            "parch-worker".to_string()
        };
        let mut cmd = vec![exe];
        if let Some(cdir) = config_dir {
            cmd.push("--config-dir".into());
            cmd.push(cdir.to_string_lossy().to_string());
        }
        cmd
    }

    pub(super) fn set_refresh_home_status(
        &self,
        pill_label: &str,
        css_class: &str,
        subtitle: &str,
        feasible: bool,
        reason: &str,
    ) {
        let imp = self.imp();
        imp.refresh_home_check_row.set_subtitle(subtitle);
        imp.refresh_home_feasible.set(feasible);
        *imp.refresh_home_status_reason.borrow_mut() = reason.to_string();
        if let Some(ref pill) = *imp.refresh_home_status_pill.borrow() {
            pill.set_text(pill_label);
            for cls in ["status-pass", "status-warn", "status-fail", "status-info"] {
                pill.remove_css_class(cls);
            }
            pill.add_css_class(css_class);
        }
    }

    pub(super) fn compute_target_max_avail_mib(
        &self,
        opt: &RefreshHomeTargetOption,
        root_part: &str,
        cached_probe: Option<&RefreshHomeProbe>,
    ) -> (u64, u64) {
        let Some(ref p) = opt.part else {
            return (0, opt.orig_mib);
        };
        let mib = 1024 * 1024;
        let is_btrfs = p.fs_type.eq_ignore_ascii_case("btrfs");
        let fs_floor_mib = if p.path == root_part {
            let probe_used = cached_probe
                .filter(|pr| pr.root_used_bytes > 0)
                .map(|pr| pr.root_used_bytes);
            let headroom = if is_btrfs { 1536 * mib } else { 512 * mib };
            let raw_min = probe_used
                .map(|u| u.saturating_add(headroom))
                .or(p.estimated_min_bytes)
                .unwrap_or_else(|| (p.size_bytes / 2).max(MIN_SPLIT_REFRESH_ROOT_MIB * mib));
            (raw_min.div_ceil(mib)).max(MIN_SPLIT_REFRESH_ROOT_MIB)
        } else {
            let raw_min = p
                .estimated_min_bytes
                .unwrap_or_else(|| (p.size_bytes / 2).max(4096 * mib));
            (raw_min.div_ceil(mib)).max(4096)
        };
        let avail = opt.orig_mib.saturating_sub(fs_floor_mib);
        (fs_floor_mib, avail)
    }

    pub(super) fn rebuild_refresh_home_targets(&self, state: &SharedState) {
        let imp = self.imp();
        let root_part = self.chosen_refresh_part(&imp.refresh_root_row);
        let eligible = imp.eligible_disks.borrow();

        let mut free_opts = Vec::new();
        let mut root_opts = Vec::new();
        let mut other_part_opts = Vec::new();

        for d in eligible.iter() {
            if !d.partitions.is_empty() {
                for slot in self.build_initial_slots(d) {
                    if slot.is_free && slot.size_mib >= 2048 {
                        let (new_home_number, part_type, mbr_slots_full) =
                            Self::next_partition_alloc(d, slot.in_extended);
                        free_opts.push(RefreshHomeTargetOption {
                            disk: d.clone(),
                            part: None,
                            start_mib: slot.start_mib,
                            orig_mib: slot.size_mib,
                            new_home_number,
                            part_type,
                            mbr_slots_full,
                            hibernated: false,
                        });
                    }
                }
            }

            for p in &d.partitions {
                let p_in_ext = is_mbr_table(&d.partition_table) && p.number >= 5;
                let (new_home_number, part_type, mbr_slots_full) =
                    Self::next_partition_alloc(d, p_in_ext);
                let p_mib = p.size_bytes / (1024 * 1024);
                let shrinkable = matches!(
                    p.fs_type.to_lowercase().as_str(),
                    "btrfs" | "ext4" | "ntfs" | "ntfs3"
                );
                if shrinkable && p_mib >= 6144 {
                    let opt = RefreshHomeTargetOption {
                        disk: d.clone(),
                        part: Some(p.clone()),
                        start_mib: (p.start_bytes / (1024 * 1024)).max(1),
                        orig_mib: p_mib,
                        new_home_number,
                        part_type,
                        mbr_slots_full,
                        hibernated: p.hibernated_ntfs,
                    };
                    if p.path == root_part {
                        root_opts.push(opt);
                    } else {
                        other_part_opts.push(opt);
                    }
                }
            }
        }

        drop(eligible);

        let mut all = Vec::new();
        all.extend(free_opts);
        all.extend(root_opts);
        all.extend(other_part_opts);

        let probes = imp.refresh_home_probes.borrow();
        let cached_probe = probes.get(&root_part);
        let labels: Vec<String> = if all.is_empty() {
            vec!["No free space or shrinkable partition detected".to_string()]
        } else {
            all.iter()
                .map(|o| {
                    let (_, avail_mib) =
                        self.compute_target_max_avail_mib(o, &root_part, cached_probe);
                    if let Some(ref p) = o.part {
                        let role = if p.path == root_part {
                            "current Root"
                        } else if p.os_hint.is_empty() {
                            &p.fs_type
                        } else {
                            &p.os_hint
                        };
                        format!(
                            "Shrink {} ({role}, {} total, up to {:.1} GiB free for /home)",
                            p.path,
                            format_gib(p.size_bytes),
                            avail_mib as f64 / 1024.0
                        )
                    } else {
                        format!(
                            "Use Unallocated Free Space on {} ({:.1} GiB free)",
                            o.disk.path,
                            avail_mib as f64 / 1024.0
                        )
                    }
                })
                .collect()
        };
        drop(probes);

        let prev_key = {
            let cur = imp.refresh_home_targets.borrow();
            cur.get(imp.refresh_home_target_row.selected() as usize)
                .map(|o| {
                    o.part
                        .as_ref()
                        .map(|p| format!("part:{}", p.path))
                        .unwrap_or_else(|| format!("free:{}:{}", o.disk.path, o.start_mib))
                })
        };

        let restore_idx = prev_key.as_ref().and_then(|key| {
            all.iter().position(|o| {
                let k = o
                    .part
                    .as_ref()
                    .map(|p| format!("part:{}", p.path))
                    .unwrap_or_else(|| format!("free:{}:{}", o.disk.path, o.start_mib));
                &k == key
            })
        });

        *imp.refresh_home_targets.borrow_mut() = all;
        let refs: Vec<&str> = labels.iter().map(String::as_str).collect();
        imp.refresh_home_target_row
            .set_model(Some(&gtk4::StringList::new(&refs)));
        if let Some(idx) = restore_idx {
            imp.refresh_home_target_row.set_selected(idx as u32);
        }
        self.configure_refresh_home_slider(state);
    }

    pub(super) fn trigger_refresh_home_probe(&self, state: &SharedState) {
        let imp = self.imp();
        let root_part = self.chosen_refresh_part(&imp.refresh_root_row);
        if root_part.is_empty() {
            return;
        }
        if imp.refresh_home_probes.borrow().contains_key(&root_part) {
            return;
        }
        if imp.refresh_home_probing.borrow().as_deref() == Some(root_part.as_str()) {
            return;
        }

        let st = state.borrow();
        let dry = st.dry_run;
        let part_meta = st
            .probe
            .disks
            .iter()
            .flat_map(|d| d.partitions.iter())
            .find(|p| p.path == root_part)
            .cloned();
        let worker_cmd = Self::resolve_worker_bin(st.config_dir.as_deref());
        drop(st);

        *imp.refresh_home_probing.borrow_mut() = Some(root_part.clone());
        let (tx, rx) = std::sync::mpsc::channel::<RefreshHomeProbe>();
        let root_c = root_part.clone();

        std::thread::spawn(move || {
            let res = match refresh_home_probe_mode(dry, nix::unistd::geteuid().is_root()) {
                RefreshHomeProbeMode::DryRunSynthetic => {
                    let total = part_meta
                        .as_ref()
                        .map(|p| p.size_bytes)
                        .unwrap_or(40 * 1024 * 1024 * 1024);
                    let used_home = 2 * 1024 * 1024 * 1024;
                    let root_used = part_meta
                        .as_ref()
                        .and_then(|p| p.estimated_min_bytes)
                        .unwrap_or(10 * 1024 * 1024 * 1024);
                    RefreshHomeProbe {
                        root_partition: root_c.clone(),
                        root_fs: part_meta
                            .as_ref()
                            .map(|p| p.fs_type.to_lowercase())
                            .unwrap_or_else(|| "btrfs".into()),
                        root_total_bytes: total,
                        has_home_dir: true,
                        home_source_subpath: "@home".into(),
                        home_used_bytes: used_home,
                        min_recommended_home_bytes: recommended_home_partition_bytes(used_home),
                        root_used_bytes: root_used,
                        error: String::new(),
                    }
                }
                RefreshHomeProbeMode::RootDirect => probe_refresh_home(&root_c),
                RefreshHomeProbeMode::PrivilegedWorker => {
                    let has_pkexec = std::env::var("PATH")
                        .ok()
                        .and_then(|paths| {
                            paths
                                .split(':')
                                .map(|dir| std::path::Path::new(dir).join("pkexec"))
                                .find(|p| p.is_file())
                        })
                        .is_some();
                    let mut cmd = if has_pkexec {
                        let mut c = std::process::Command::new("pkexec");
                        c.args(&worker_cmd);
                        c
                    } else {
                        let mut c = std::process::Command::new(&worker_cmd[0]);
                        c.args(&worker_cmd[1..]);
                        c
                    };
                    cmd.args(["--probe-refresh-home", &root_c]);
                    match cmd.output() {
                        Ok(o) if o.status.success() => serde_json::from_slice::<RefreshHomeProbe>(
                            &o.stdout,
                        )
                        .unwrap_or_else(|e| RefreshHomeProbe {
                            root_partition: root_c.clone(),
                            error: format!("Failed to parse /home inspection output: {e}"),
                            ..Default::default()
                        }),
                        Ok(o) => {
                            let err_s = String::from_utf8_lossy(&o.stderr).trim().to_string();
                            RefreshHomeProbe {
                                root_partition: root_c.clone(),
                                error: if err_s.is_empty() {
                                    "Authorization cancelled or failed while inspecting /home partition.".into()
                                } else {
                                    format!("Could not inspect {root_c}: {err_s}")
                                },
                                ..Default::default()
                            }
                        }
                        Err(e) => RefreshHomeProbe {
                            root_partition: root_c.clone(),
                            error: format!("Failed to launch disk inspector: {e}"),
                            ..Default::default()
                        },
                    }
                }
            };
            let _ = tx.send(res);
        });

        let obj_c = self.clone();
        let st_c = Rc::clone(state);
        let req_root = root_part;
        glib::timeout_add_local(std::time::Duration::from_millis(60), move || {
            match rx.try_recv() {
                Ok(pr) => {
                    let imp = obj_c.imp();
                    let inspected = pr.root_partition.clone();
                    imp.refresh_home_probes
                        .borrow_mut()
                        .insert(inspected.clone(), pr);
                    if imp.refresh_home_probing.borrow().as_deref() == Some(inspected.as_str()) {
                        *imp.refresh_home_probing.borrow_mut() = None;
                    }
                    obj_c.rebuild_refresh_home_targets(&st_c);
                    obj_c.update_refresh_home_ui(&st_c);
                    obj_c.sync_targets(&st_c);
                    glib::ControlFlow::Break
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    let imp = obj_c.imp();
                    if imp.refresh_home_probing.borrow().as_deref() == Some(req_root.as_str()) {
                        *imp.refresh_home_probing.borrow_mut() = None;
                    }
                    glib::ControlFlow::Break
                }
            }
        });
    }

    pub(super) fn configure_refresh_home_slider(&self, _state: &SharedState) {
        let imp = self.imp();
        let root_part = self.chosen_refresh_part(&imp.refresh_root_row);
        let targets = imp.refresh_home_targets.borrow();
        let Some(opt) = targets.get(imp.refresh_home_target_row.selected() as usize) else {
            imp.refresh_home_size_row.set_sensitive(false);
            return;
        };
        let probes = imp.refresh_home_probes.borrow();
        let cached_probe = probes.get(&root_part);
        let (_, avail_mib) = self.compute_target_max_avail_mib(opt, &root_part, cached_probe);
        let min_needed_mib = cached_probe
            .map(|pr| (pr.min_recommended_home_bytes.div_ceil(1024 * 1024)).max(2048))
            .unwrap_or(2048);

        let min_gib = (((min_needed_mib as f64) / 1024.0) * 10.0).ceil() / 10.0;
        let max_gib = (((avail_mib as f64) / 1024.0) * 10.0).floor() / 10.0;

        if avail_mib >= min_needed_mib && max_gib >= min_gib {
            let def_gib = if opt.part.is_none() {
                max_gib
            } else {
                ((min_gib * 1.25).max(min_gib)).min(max_gib)
            };
            let def_gib = (def_gib * 10.0).round() / 10.0;
            imp.syncing_refresh_home.set(true);
            let adj = gtk4::Adjustment::new(def_gib, min_gib, max_gib, 0.5, 2.0, 0.0);
            imp.refresh_home_size_row.set_digits(1);
            imp.refresh_home_size_row.set_adjustment(Some(&adj));
            imp.refresh_home_size_row.set_sensitive(true);
            imp.syncing_refresh_home.set(false);
        } else {
            imp.syncing_refresh_home.set(true);
            let adj = gtk4::Adjustment::new(max_gib.max(0.0), 0.0, max_gib.max(0.1), 0.5, 2.0, 0.0);
            imp.refresh_home_size_row.set_digits(1);
            imp.refresh_home_size_row.set_adjustment(Some(&adj));
            imp.refresh_home_size_row.set_sensitive(false);
            imp.syncing_refresh_home.set(false);
        }
    }

    pub(super) fn update_refresh_home_ui(&self, _state: &SharedState) {
        let imp = self.imp();
        let root_part = self.chosen_refresh_part(&imp.refresh_root_row);
        let existing_home = self.chosen_refresh_part(&imp.refresh_home_row);

        let has_existing_home = !existing_home.is_empty();
        if has_existing_home && imp.refresh_migrate_home_row.is_active() {
            imp.refresh_migrate_home_row.set_active(false);
        }
        imp.refresh_migrate_home_row
            .set_sensitive(!has_existing_home && !root_part.is_empty());
        if has_existing_home {
            imp.refresh_migrate_home_row.set_subtitle(
                "Using selected existing /home partition directly (no migration needed).",
            );
        } else {
            imp.refresh_migrate_home_row.set_subtitle(
                "Create a dedicated /home partition and safely copy existing /home data before refreshing Root.",
            );
        }

        let show_opts = !has_existing_home && imp.refresh_migrate_home_row.is_active();
        imp.refresh_home_check_row.set_visible(show_opts);
        imp.refresh_home_target_row.set_visible(show_opts);
        imp.refresh_home_size_row.set_visible(show_opts);

        if !show_opts {
            imp.refresh_home_feasible.set(false);
            imp.refresh_home_status_reason.borrow_mut().clear();
            return;
        }

        if root_part.is_empty() {
            self.set_refresh_home_status(
                "Select Root",
                "status-warn",
                "Select an existing Root partition first.",
                false,
                "Please select the existing Root partition to refresh.",
            );
            return;
        }

        if imp.refresh_home_probing.borrow().as_deref() == Some(root_part.as_str()) {
            self.set_refresh_home_status(
                "Checking...",
                "status-info",
                &format!("Scanning /home size and filesystem usage inside {root_part}..."),
                false,
                "Still inspecting /home usage and free disk space.",
            );
            return;
        }

        let probes = imp.refresh_home_probes.borrow();
        let Some(probe_res) = probes.get(&root_part) else {
            self.set_refresh_home_status(
                "Pending",
                "status-info",
                &format!("Waiting to inspect /home inside {root_part}..."),
                false,
                "Waiting to inspect /home usage.",
            );
            return;
        };

        if !probe_res.error.is_empty() || !probe_res.has_home_dir {
            let msg = if !probe_res.error.is_empty() {
                probe_res.error.clone()
            } else {
                format!("No /home directory found inside {root_part} to move.")
            };
            self.set_refresh_home_status("Not Possible", "status-fail", &msg, false, &msg);
            return;
        }

        let targets = imp.refresh_home_targets.borrow();
        let Some(opt) = targets.get(imp.refresh_home_target_row.selected() as usize) else {
            let msg = "No free disk space or shrinkable partition is available to create a new /home partition.";
            self.set_refresh_home_status("Not Possible", "status-fail", msg, false, msg);
            return;
        };

        if opt.hibernated {
            let msg = "Selected Windows NTFS partition is hibernated or uses Fast Startup. Shut down Windows fully before shrinking it.";
            self.set_refresh_home_status("Hibernated", "status-fail", msg, false, msg);
            return;
        }

        let (min_kept_mib, avail_mib) =
            self.compute_target_max_avail_mib(opt, &root_part, Some(probe_res));
        let min_needed_mib = (probe_res.min_recommended_home_bytes.div_ceil(1024 * 1024)).max(2048);
        let used_gib = probe_res.home_used_bytes as f64 / (1024.0 * 1024.0 * 1024.0);
        let min_needed_gib = min_needed_mib as f64 / 1024.0;
        let avail_gib = avail_mib as f64 / 1024.0;

        if avail_mib < min_needed_mib {
            let kept_note = if opt.part.as_ref().is_some_and(|p| p.path == root_part) {
                format!(
                    " (Root keeps at least {:.1} GiB)",
                    min_kept_mib as f64 / 1024.0
                )
            } else {
                String::new()
            };
            let msg = format!(
                "Insufficient space: existing /home uses {used_gib:.1} GiB and needs at least {min_needed_gib:.1} GiB with headroom, but only {avail_gib:.1} GiB is safely free{kept_note}."
            );
            self.set_refresh_home_status("Too Small", "status-fail", &msg, false, &msg);
            return;
        }

        let alloc_gib = imp.refresh_home_size_row.value();
        let new_home_dev = partition_path(&opt.disk.path, opt.new_home_number);
        let ok_msg = format!(
            "Existing /home: {used_gib:.1} GiB (min needed: {min_needed_gib:.1} GiB, max free: {avail_gib:.1} GiB) -> will create {new_home_dev} ({alloc_gib:.1} GiB ext4) and copy /home before refreshing."
        );
        self.set_refresh_home_status("Feasible", "status-pass", &ok_msg, true, "");
    }

    pub(super) fn configure_erase_home_slider(&self, state: &SharedState) {
        let imp = self.imp();
        let st = state.borrow();
        let is_uefi = st.request.parch.effective_target_uefi(&st.probe);
        let efi_mib = if is_uefi {
            get_u64(&st.cfg, "partition", "efi_size_mib", 512)
        } else {
            0
        };
        let swap_mode = match imp.swap_row.selected() {
            1 => SwapMode::FileHibernate,
            2 => SwapMode::Partition,
            3 => SwapMode::PartitionHibernate,
            4 => SwapMode::None,
            _ => SwapMode::File,
        };
        let phys_swap_mib = if swap_mode.is_partition() {
            effective_swap_mib(
                swap_mode,
                st.request.storage.swap_size_mib,
                st.probe.total_ram_bytes,
            )
        } else {
            0
        };
        let disk_mib = imp
            .eligible_disks
            .borrow()
            .get(imp.disk_row.selected() as usize)
            .map(|d| d.size_bytes / (1024 * 1024))
            .unwrap_or(0);
        drop(st);

        let usable_mib = disk_mib.saturating_sub(efi_mib + phys_swap_mib);
        let max_root_mib = usable_mib.saturating_sub(4096);
        let max_root_gib = (((max_root_mib as f64) / 1024.0) * 10.0).floor() / 10.0;
        let min_root_gib = 12.0;

        let prev_val = imp.erase_root_size_row.value();
        imp.syncing_erase_home.set(true);
        if max_root_gib >= min_root_gib {
            let def_gib =
                (((usable_mib as f64 / 1024.0) * 0.35).clamp(min_root_gib, 50.0)).min(max_root_gib);
            let def_gib = (def_gib * 2.0).round() / 2.0;
            let chosen_gib = if prev_val >= min_root_gib && prev_val <= max_root_gib {
                prev_val
            } else {
                def_gib
            };
            let adj = gtk4::Adjustment::new(chosen_gib, min_root_gib, max_root_gib, 1.0, 4.0, 0.0);
            imp.erase_root_size_row.set_digits(1);
            imp.erase_root_size_row.set_adjustment(Some(&adj));
            imp.erase_root_size_row.set_sensitive(true);
        } else {
            let adj = gtk4::Adjustment::new(
                max_root_gib.max(0.0),
                0.0,
                max_root_gib.max(0.1),
                1.0,
                4.0,
                0.0,
            );
            imp.erase_root_size_row.set_digits(1);
            imp.erase_root_size_row.set_adjustment(Some(&adj));
            imp.erase_root_size_row.set_sensitive(false);
        }
        imp.syncing_erase_home.set(false);
    }

    pub(super) fn configure_alongside_slider(&self, state: &SharedState) {
        let imp = self.imp();
        let is_uefi_sys = {
            let st = state.borrow();
            st.request.parch.effective_target_uefi(&st.probe)
        };
        let opts = imp.alongside_options.borrow();
        let idx = imp.alongside_target_row.selected() as usize;
        let Some(opt) = opts.get(idx) else {
            imp.alongside_hibernation_row.set_visible(false);
            imp.alongside_scale.set_sensitive(false);
            imp.alongside_spin_row.set_sensitive(false);
            imp.alongside_left_label
                .set_text("No shrinkable partition >= 20 GiB");
            imp.alongside_right_label
                .set_text("Need >= 10 GiB free space");
            imp.alongside_esp_row.set_subtitle(if is_uefi_sys {
                "UEFI mode: Dual-Boot requires >= 20 GiB OS partition to shrink or >= 10 GiB free space."
            } else {
                "Legacy BIOS mode: Dual-Boot requires >= 20 GiB OS partition to shrink or >= 10 GiB free space."
            });
            imp.alongside_split_bar.queue_draw();
            return;
        };
        imp.alongside_scale.set_sensitive(true);
        imp.alongside_spin_row.set_sensitive(true);

        imp.alongside_hibernation_row.set_visible(opt.hibernated);
        if !is_uefi_sys {
            imp.alongside_esp_row
                .set_subtitle("Legacy BIOS mode (GRUB i386-pc, no /boot/efi partition required).");
        } else if opt.efi_partition.is_empty() {
            imp.alongside_esp_row.set_subtitle(
                "UEFI mode: no existing EFI System Partition found (create a FAT32 /boot/efi partition in Manual mode).",
            );
        } else if opt.efi_from_other_disk {
            imp.alongside_esp_row.set_subtitle(&format!(
                "UEFI mode: no ESP on {}, reusing existing system EFI partition {} at /boot/efi (WITHOUT formatting).",
                opt.disk.path, opt.efi_partition
            ));
        } else {
            imp.alongside_esp_row.set_subtitle(&format!(
                "UEFI mode: existing EFI partition {} will be mounted at /boot/efi WITHOUT formatting.",
                opt.efi_partition
            ));
        }

        let avail_mib = if opt.part.is_some() {
            opt.orig_mib.saturating_sub(opt.min_existing_mib)
        } else {
            opt.orig_mib
        };
        let max_new_gib = (((avail_mib as f64) / 1024.0) * 10.0).floor() / 10.0;
        let max_new_gib = max_new_gib.max(10.0);
        let min_new_gib = 10.0_f64.min(max_new_gib);
        let default_new_gib = if opt.part.is_some() {
            ((max_new_gib * 0.5).max(min_new_gib))
                .min(max_new_gib)
                .round()
        } else {
            max_new_gib
        };

        let prev_gib = imp.alongside_spin_row.value();
        let chosen_gib = if prev_gib >= min_new_gib
            && prev_gib <= max_new_gib
            && state
                .borrow()
                .request
                .storage
                .alongside
                .as_ref()
                .is_some_and(|a| a.disk_path == opt.disk.path)
        {
            prev_gib
        } else {
            default_new_gib
        };

        imp.syncing_alongside.set(true);
        let adj = gtk4::Adjustment::new(chosen_gib, min_new_gib, max_new_gib, 0.5, 2.0, 0.0);
        imp.alongside_scale.set_adjustment(&adj);
        imp.alongside_spin_row.set_digits(1);
        imp.alongside_spin_row.set_adjustment(Some(&adj));
        imp.syncing_alongside.set(false);
        self.update_alongside_split_labels_internal(opt, chosen_gib);
        imp.alongside_split_bar.queue_draw();
    }

    pub(super) fn update_alongside_split_labels(&self, _state: &SharedState) {
        let imp = self.imp();
        let opts = imp.alongside_options.borrow();
        let idx = imp.alongside_target_row.selected() as usize;
        if let Some(opt) = opts.get(idx) {
            self.update_alongside_split_labels_internal(opt, imp.alongside_spin_row.value());
        }
        imp.alongside_split_bar.queue_draw();
    }

    pub(super) fn update_alongside_split_labels_internal(
        &self,
        opt: &AlongsideOption,
        new_gib: f64,
    ) {
        let imp = self.imp();
        if let Some(ref p) = opt.part {
            let kept_gib = (opt.orig_mib as f64 / 1024.0 - new_gib).max(1.0);
            imp.alongside_left_label.set_text(&format!(
                "{} kept: {kept_gib:.1} GiB",
                if p.os_hint.is_empty() {
                    "Existing"
                } else {
                    &p.os_hint
                }
            ));
        } else {
            let rem_gib = (opt.orig_mib as f64 / 1024.0 - new_gib).max(0.0);
            imp.alongside_left_label
                .set_text(&format!("Remaining free: {rem_gib:.1} GiB"));
        }
        imp.alongside_right_label
            .set_text(&format!("Parch Linux: {new_gib:.1} GiB"));
    }
}

#[cfg(test)]
mod tests {
    use super::{refresh_home_probe_mode, RefreshHomeProbeMode};

    #[test]
    fn dry_run_refresh_probe_prefers_safe_mode_even_as_root() {
        assert_eq!(
            refresh_home_probe_mode(true, true),
            RefreshHomeProbeMode::DryRunSynthetic
        );
        assert_eq!(
            refresh_home_probe_mode(true, false),
            RefreshHomeProbeMode::DryRunSynthetic
        );
        assert_eq!(
            refresh_home_probe_mode(false, true),
            RefreshHomeProbeMode::RootDirect
        );
        assert_eq!(
            refresh_home_probe_mode(false, false),
            RefreshHomeProbeMode::PrivilegedWorker
        );
    }
}
