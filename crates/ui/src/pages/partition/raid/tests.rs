use super::super::PartitionPage;
use super::backend::NativeBlocker;
use crate::{InstallerState, SharedState};
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;
use libadwaita::subclass::prelude::*;
use parch_installer_core::config::{load_config, resolve_distro_branding};
use parch_installer_core::model::{
    DiskInfo, FilesystemType, InstallRequest, PartitionMode, RaidBackend, RaidLevel, SwapMode,
    SystemProbe,
};
use std::cell::RefCell;
use std::collections::BTreeSet;
use std::rc::Rc;

fn test_state() -> SharedState {
    let cfg = load_config(None).expect("load default config");
    let branding = resolve_distro_branding(&cfg);
    Rc::new(RefCell::new(InstallerState {
        cfg,
        branding,
        probe: SystemProbe::default(),
        request: InstallRequest::default(),
        config_dir: None,
        dry_run: true,
    }))
}

fn disk(path: &str) -> DiskInfo {
    DiskInfo {
        path: path.to_string(),
        ..Default::default()
    }
}

fn disks(paths: &[&str]) -> Vec<DiskInfo> {
    paths
        .iter()
        .map(|path| DiskInfo {
            path: (*path).to_string(),
            ..Default::default()
        })
        .collect()
}

#[test]
#[ignore = "requires a headless GTK display (run under xvfb-run)"]
fn rebuild_raid_checkboxes_starts_empty_for_both_backends_and_keeps_only_explicit_selection() {
    if std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none() {
        return;
    }
    let _ = crate::register_resources();
    let _ = gtk4::init();
    let _ = adw::init();

    for backend in [RaidBackend::Mdadm, RaidBackend::Btrfs] {
        let state = test_state();
        {
            let mut st = state.borrow_mut();
            st.request.storage.mode = PartitionMode::Erase;
            st.request.storage.raid_enabled = true;
            st.request.storage.raid_backend = backend;
        }
        let page = PartitionPage::new(Rc::clone(&state), || {});
        page.imp().eligible_disks.borrow_mut().extend([
            disk("/dev/sda"),
            disk("/dev/sdb"),
            disk("/dev/sdc"),
        ]);

        page.rebuild_raid_disk_checkboxes(&state);
        assert!(
            page.imp().raid_selected_disks.borrow().is_empty(),
            "{backend:?} must begin with no checked RAID members"
        );
        assert!(page
            .imp()
            .raid_disk_checkboxes
            .borrow()
            .iter()
            .all(|(_, cb)| !cb.is_active()));

        page.imp()
            .raid_selected_disks
            .borrow_mut()
            .insert("/dev/sdb".to_string());
        page.rebuild_raid_disk_checkboxes(&state);
        assert_eq!(
            *page.imp().raid_selected_disks.borrow(),
            BTreeSet::from(["/dev/sdb".to_string()])
        );

        page.imp()
            .raid_selected_disks
            .borrow_mut()
            .insert("/dev/sdc".to_string());
        page.imp()
            .eligible_disks
            .borrow_mut()
            .retain(|d| d.path != "/dev/sdb");
        page.rebuild_raid_disk_checkboxes(&state);
        assert_eq!(
            *page.imp().raid_selected_disks.borrow(),
            BTreeSet::from(["/dev/sdc".to_string()])
        );
    }
}

#[test]
#[ignore = "requires a headless GTK display (run under xvfb-run)"]
fn btrfs_selection_stays_selected_and_invalid_until_two_explicit_disks_are_checked() {
    if std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none() {
        return;
    }
    let _ = crate::register_resources();
    let _ = gtk4::init();
    let _ = adw::init();

    let disks = ["/dev/sda", "/dev/sdb", "/dev/sdc"]
        .into_iter()
        .map(|path| DiskInfo {
            path: path.to_string(),
            name: path.trim_start_matches("/dev/").to_string(),
            model: "TestDisk".to_string(),
            size_bytes: 64 * 1024 * 1024 * 1024,
            ..Default::default()
        })
        .collect::<Vec<_>>();
    let state = test_state();
    {
        let mut st = state.borrow_mut();
        st.request.storage.mode = PartitionMode::Erase;
        st.request.storage.raid_enabled = true;
        st.request.storage.raid_backend = RaidBackend::Mdadm;
        st.probe.is_uefi = true;
        st.probe.disks = disks.clone();
    }
    let page = PartitionPage::new(Rc::clone(&state), || {});
    page.imp().eligible_disks.borrow_mut().extend(disks);
    page.imp().erase_raid_row.set_active(true);
    assert!(
        page.imp().raid_selected_disks.borrow().is_empty(),
        "RAID must begin with no checked members"
    );

    // Leave non-native FS/swap settings to verify the notice reports both changes.
    page.imp().fs_row.set_selected(1);
    page.imp().erase_raid_backend_row.set_selected(1);

    {
        let st = state.borrow();
        assert_eq!(st.request.storage.raid_backend, RaidBackend::Btrfs);
        assert_eq!(page.imp().erase_raid_backend_row.selected(), 1);
        assert!(st.request.storage.raid_enabled);
        assert_eq!(st.request.storage.raid_level, RaidLevel::Raid1);
        assert!(st.request.storage.raid_disks.is_empty());
        assert_eq!(st.request.storage.filesystem, FilesystemType::Btrfs);
        assert_eq!(st.request.storage.swap_mode, SwapMode::None);
    }
    {
        let notice = page
            .imp()
            .raid_notice
            .borrow()
            .clone()
            .expect("blocked Btrfs selection must keep a visible notice");
        assert!(
            notice.blockers.contains(&NativeBlocker::WrongDiskCount),
            "unexpected notice: {notice:?}"
        );
        assert!(notice.filesystem_changed);
        assert!(notice.swap_changed);
        assert!(page.imp().erase_raid_native_notice_row.is_visible());
    }
    assert!(
        page.validate(&state).is_err(),
        "Btrfs selection with zero disks must reject continuation"
    );
    assert_eq!(
        state.borrow().request.storage.raid_backend,
        RaidBackend::Btrfs
    );

    let (sda_cb, sdb_cb) = {
        let checkboxes = page.imp().raid_disk_checkboxes.borrow();
        let find = |path: &str| {
            checkboxes
                .iter()
                .find(|(p, _)| p == path)
                .map(|(_, cb)| cb.clone())
                .expect("checkbox must exist")
        };
        (find("/dev/sda"), find("/dev/sdb"))
    };
    sda_cb.set_active(true);
    sdb_cb.set_active(true);

    let expected = BTreeSet::from(["/dev/sda".to_string(), "/dev/sdb".to_string()]);
    assert_eq!(*page.imp().raid_selected_disks.borrow(), expected);
    {
        let st = state.borrow();
        assert_eq!(st.request.storage.raid_backend, RaidBackend::Btrfs);
        assert_eq!(st.request.storage.raid_level, RaidLevel::Raid1);
        assert_eq!(
            st.request.storage.raid_disks,
            vec!["/dev/sda".to_string(), "/dev/sdb".to_string()]
        );
        assert_eq!(st.request.storage.filesystem, FilesystemType::Btrfs);
        assert_eq!(st.request.storage.swap_mode, SwapMode::None);
    }
    assert!(
        page.validate(&state).is_ok(),
        "explicit two-disk Btrfs RAID1 selection must become valid"
    );

    page.imp().erase_raid_backend_row.set_selected(0);
    {
        let st = state.borrow();
        assert_eq!(st.request.storage.raid_backend, RaidBackend::Mdadm);
        assert_eq!(
            st.request.storage.raid_disks,
            vec!["/dev/sda".to_string(), "/dev/sdb".to_string()]
        );
    }
    assert_eq!(*page.imp().raid_selected_disks.borrow(), expected);
    assert!(page
        .imp()
        .raid_disk_checkboxes
        .borrow()
        .iter()
        .filter(|(path, _)| path == "/dev/sda" || path == "/dev/sdb")
        .all(|(_, cb)| cb.is_active()));
}

#[test]
fn empty_selection_stays_empty_and_never_adds_default_disks() {
    let eligible = disks(&["/dev/sda", "/dev/sdb", "/dev/sdc"]);
    let mut selected = BTreeSet::new();
    assert!(!super::backend::retain_eligible_raid_disks(
        &mut selected,
        &eligible
    ));
    assert!(selected.is_empty());
}

#[test]
fn rescan_only_drops_disappeared_or_ineligible_disks() {
    let mut selected = BTreeSet::from([
        "/dev/sda".to_string(),
        "/dev/sdb".to_string(),
        "/dev/sdc".to_string(),
    ]);
    let eligible = disks(&["/dev/sda", "/dev/sdc", "/dev/sdd"]);
    assert!(super::backend::retain_eligible_raid_disks(
        &mut selected,
        &eligible
    ));
    assert_eq!(
        selected,
        BTreeSet::from(["/dev/sda".to_string(), "/dev/sdc".to_string()])
    );
    assert!(!super::backend::retain_eligible_raid_disks(
        &mut selected,
        &eligible
    ));
    assert_eq!(selected.len(), 2);
}

#[test]
fn explicit_selection_over_two_is_not_trimmed_or_swapped() {
    let mut selected = BTreeSet::new();
    assert!(super::backend::set_raid_disk_selected(
        &mut selected,
        "/dev/sda",
        true
    ));
    assert!(super::backend::set_raid_disk_selected(
        &mut selected,
        "/dev/sdb",
        true
    ));
    assert!(super::backend::set_raid_disk_selected(
        &mut selected,
        "/dev/sdc",
        true
    ));
    let eligible = disks(&["/dev/sda", "/dev/sdb", "/dev/sdc"]);
    assert!(!super::backend::retain_eligible_raid_disks(
        &mut selected,
        &eligible
    ));
    assert_eq!(
        selected,
        BTreeSet::from([
            "/dev/sda".to_string(),
            "/dev/sdb".to_string(),
            "/dev/sdc".to_string(),
        ])
    );
}

#[test]
fn backend_switch_keeps_only_explicit_eligible_checks_without_defaults() {
    let eligible = disks(&["/dev/sda", "/dev/sdb", "/dev/sdc"]);
    let mut selected = BTreeSet::new();
    assert!(!super::backend::retain_eligible_raid_disks(
        &mut selected,
        &eligible
    ));
    assert!(selected.is_empty());

    assert!(super::backend::set_raid_disk_selected(
        &mut selected,
        "/dev/sdb",
        true
    ));
    assert!(!super::backend::retain_eligible_raid_disks(
        &mut selected,
        &eligible
    ));
    assert_eq!(selected, BTreeSet::from(["/dev/sdb".to_string()]));
}

#[test]
fn checkbox_toggle_only_adds_or_removes_the_requested_disk() {
    let mut selected = BTreeSet::new();
    assert!(super::backend::set_raid_disk_selected(
        &mut selected,
        "/dev/sdb",
        true
    ));
    assert_eq!(selected, BTreeSet::from(["/dev/sdb".to_string()]));

    assert!(super::backend::set_raid_disk_selected(
        &mut selected,
        "/dev/sda",
        true
    ));
    assert_eq!(
        selected,
        BTreeSet::from(["/dev/sda".to_string(), "/dev/sdb".to_string()])
    );

    assert!(super::backend::set_raid_disk_selected(
        &mut selected,
        "/dev/sdb",
        false
    ));
    assert_eq!(selected, BTreeSet::from(["/dev/sda".to_string()]));

    assert!(!super::backend::set_raid_disk_selected(
        &mut selected,
        "/dev/sdb",
        false
    ));
    assert_eq!(selected, BTreeSet::from(["/dev/sda".to_string()]));

    assert!(super::backend::set_raid_disk_selected(
        &mut selected,
        "/dev/sda",
        false
    ));
    assert!(selected.is_empty());
}
