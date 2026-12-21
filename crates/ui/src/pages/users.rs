use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;
use libadwaita::subclass::prelude::*;
use std::cell::RefCell;
use std::rc::Rc;

use crate::{configure_combo_row, format_gib, tr, tr_args, SharedState};
use parch_installer_core::disk::parent_disk_path;
use parch_installer_core::model::{
    MigrationCandidate, MigrationItem, PartitionMode, PartitionOpKind,
};

const RESERVED_USERS: &[&str] = &[
    "root",
    "bin",
    "daemon",
    "adm",
    "lp",
    "sync",
    "shutdown",
    "halt",
    "mail",
    "operator",
    "nobody",
    "systemd-network",
    "dbus",
    "polkitd",
    "liveuser",
];

pub fn validate_posix_username(name: &str) -> Result<(), &'static str> {
    if name.is_empty() {
        return Err("Username cannot be empty.");
    }
    if RESERVED_USERS.contains(&name) {
        return Err("That username is reserved by the system.");
    }
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return Err("Username cannot be empty.");
    };
    if !(first.is_ascii_lowercase() || first == '_') {
        return Err("Username must start with a lowercase letter or '_'.");
    }
    if name.len() > 32
        || !chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
    {
        return Err("Username may only contain lowercase letters, digits, '-' or '_'.");
    }
    Ok(())
}

pub fn validate_hostname(host: &str) -> Result<(), &'static str> {
    if host.is_empty() || host.len() > 63 {
        return Err("Hostname must be between 1 and 63 characters.");
    }
    if !host.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        || host.starts_with('-')
        || host.ends_with('-')
    {
        return Err("Hostname must start and end with alphanumeric characters and only use '-'.");
    }
    Ok(())
}

fn password_strength(pw: &str) -> (f64, String) {
    if pw.is_empty() {
        return (0.0, tr("users-pw-empty"));
    }
    let mut score = 0;
    if pw.len() >= 8 {
        score += 1;
    }
    if pw.len() >= 12 {
        score += 1;
    }
    if pw.chars().any(|c| c.is_ascii_uppercase()) && pw.chars().any(|c| c.is_ascii_lowercase()) {
        score += 1;
    }
    if pw
        .chars()
        .any(|c| c.is_ascii_digit() || !c.is_ascii_alphanumeric())
    {
        score += 1;
    }
    match score {
        0 | 1 => (1.0, tr("users-pw-weak")),
        2 => (2.0, tr("users-pw-fair")),
        3 => (3.0, tr("users-pw-good")),
        _ => (4.0, tr("users-pw-strong")),
    }
}

fn translate_validation_msg(msg: &str) -> String {
    match msg {
        "Username cannot be empty." => tr("err-user-empty"),
        "That username is reserved by the system." => tr("err-user-reserved"),
        "Username must start with a lowercase letter or '_'." => tr("err-user-start"),
        "Username may only contain lowercase letters, digits, '-' or '_'." => tr("err-user-chars"),
        "Hostname must be between 1 and 63 characters." => tr("err-host-len"),
        "Hostname must start and end with alphanumeric characters and only use '-'." => {
            tr("err-host-chars")
        }
        other => other.to_string(),
    }
}

fn migration_item_label(item: MigrationItem) -> String {
    let key = match item {
        MigrationItem::Documents => "mig-item-documents",
        MigrationItem::Downloads => "mig-item-downloads",
        MigrationItem::Pictures => "mig-item-pictures",
        MigrationItem::Music => "mig-item-music",
        MigrationItem::Videos => "mig-item-videos",
        MigrationItem::Desktop => "mig-item-desktop",
        MigrationItem::Bookmarks => "mig-item-bookmarks",
    };
    tr(key)
}

mod imp {
    use super::*;

    #[derive(Default, gtk4::CompositeTemplate)]
    #[template(resource = "/com/parchlinux/installer/ui/users_page.ui")]
    pub struct UsersPage {
        #[template_child]
        pub title_label: TemplateChild<gtk4::Label>,
        #[template_child]
        pub subtitle_label: TemplateChild<gtk4::Label>,
        #[template_child]
        pub account_group: TemplateChild<adw::PreferencesGroup>,
        #[template_child]
        pub full_name_row: TemplateChild<adw::EntryRow>,
        #[template_child]
        pub username_row: TemplateChild<adw::EntryRow>,
        #[template_child]
        pub hostname_row: TemplateChild<adw::EntryRow>,
        #[template_child]
        pub pw_row: TemplateChild<adw::PasswordEntryRow>,
        #[template_child]
        pub pw_confirm_row: TemplateChild<adw::PasswordEntryRow>,
        #[template_child]
        pub autologin_row: TemplateChild<adw::SwitchRow>,
        #[template_child]
        pub pw_strength_label: TemplateChild<gtk4::Label>,
        #[template_child]
        pub caps_warning_label: TemplateChild<gtk4::Label>,
        #[template_child]
        pub pw_strength_bar: TemplateChild<gtk4::LevelBar>,
        #[template_child]
        pub user_validation_label: TemplateChild<gtk4::Label>,
        #[template_child]
        pub mig_group: TemplateChild<adw::PreferencesGroup>,
        #[template_child]
        pub scan_row: TemplateChild<adw::ActionRow>,
        #[template_child]
        pub scan_btn: TemplateChild<gtk4::Button>,
        #[template_child]
        pub cand_row: TemplateChild<adw::ComboRow>,

        pub candidates: RefCell<Vec<MigrationCandidate>>,
        pub item_switches: RefCell<Vec<(MigrationItem, adw::SwitchRow)>>,
        pub has_scanned: std::cell::Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for UsersPage {
        const NAME: &'static str = "ParchUsersPage";
        type Type = super::UsersPage;
        type ParentType = adw::Bin;

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();
        }
        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }
    impl ObjectImpl for UsersPage {}
    impl WidgetImpl for UsersPage {}
    impl BinImpl for UsersPage {}
}

glib::wrapper! {
    pub struct UsersPage(ObjectSubclass<imp::UsersPage>)
        @extends adw::Bin, gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget;
}

impl UsersPage {
    pub fn new<F: Fn() + 'static>(state: SharedState, on_scan_migration: F) -> Self {
        let obj: Self = glib::Object::new();
        let imp = obj.imp();

        imp.hostname_row
            .set_text(&state.borrow().request.user.hostname);
        configure_combo_row(&imp.cand_row, true);
        imp.cand_row
            .set_model(Some(&gtk4::StringList::new(&[&tr("users-scan-initial")])));

        let mut switches = Vec::new();
        for item in MigrationItem::ALL {
            let sw = adw::SwitchRow::builder()
                .title(migration_item_label(item))
                .active(true)
                .visible(false)
                .build();
            let obj_c = obj.clone();
            let st_c = Rc::clone(&state);
            sw.connect_active_notify(move |_| obj_c.sync_to_state(&st_c));
            imp.mig_group.add(&sw);
            switches.push((item, sw));
        }
        *imp.item_switches.borrow_mut() = switches;

        imp.scan_btn.connect_clicked(move |_| on_scan_migration());

        // Auto-suggest username from full name until manually edited by the user
        {
            let uname_row = imp.username_row.clone();
            let last_suggested = Rc::new(RefCell::new(String::new()));
            let obj_c = obj.clone();
            let st_c = Rc::clone(&state);
            imp.full_name_row.connect_changed(move |r| {
                let current_uname = uname_row.text().trim().to_string();
                let prev_suggested = last_suggested.borrow().clone();
                if current_uname.is_empty()
                    || (!prev_suggested.is_empty() && current_uname == prev_suggested)
                {
                    let filtered: String = r
                        .text()
                        .to_lowercase()
                        .chars()
                        .filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == '_')
                        .collect();
                    let suggested: String = filtered
                        .trim_start_matches(|c: char| !c.is_ascii_lowercase() && c != '_')
                        .chars()
                        .take(20)
                        .collect();
                    *last_suggested.borrow_mut() = suggested.clone();
                    if suggested != current_uname {
                        uname_row.set_text(&suggested);
                    }
                }
                obj_c.sync_and_live_validate(&st_c);
            });
        }

        for row in [
            imp.username_row.upcast_ref::<adw::EntryRow>(),
            imp.hostname_row.upcast_ref::<adw::EntryRow>(),
        ] {
            let obj_c = obj.clone();
            let st_c = Rc::clone(&state);
            row.connect_changed(move |_| obj_c.sync_and_live_validate(&st_c));
        }

        for pw_r in [&*imp.pw_row, &*imp.pw_confirm_row] {
            let obj_c = obj.clone();
            let st_c = Rc::clone(&state);
            pw_r.connect_changed(move |_| obj_c.sync_and_live_validate(&st_c));

            let caps_lbl = imp.caps_warning_label.clone();
            let key_ctrl = gtk4::EventControllerKey::new();
            key_ctrl.connect_key_released(move |_, _, _, _| {
                if let Some(display) = gtk4::gdk::Display::default() {
                    if let Some(seat) = display.default_seat() {
                        if let Some(kbd) = seat.keyboard() {
                            caps_lbl.set_visible(kbd.is_caps_locked());
                        }
                    }
                }
            });
            pw_r.add_controller(key_ctrl);
        }

        {
            let obj_c = obj.clone();
            let st_c = Rc::clone(&state);
            imp.autologin_row
                .connect_active_notify(move |_| obj_c.sync_and_live_validate(&st_c));
        }

        {
            let obj_c = obj.clone();
            let st_c = Rc::clone(&state);
            imp.cand_row
                .connect_selected_notify(move |_| obj_c.on_candidate_selected(&st_c));
        }

        obj
    }

    pub fn apply_translations(&self, state: &SharedState) {
        let imp = self.imp();
        imp.title_label.set_text(&tr("users-page-title"));
        imp.subtitle_label.set_text(&tr("users-page-subtitle"));
        imp.account_group.set_title(&tr("users-account-group"));
        imp.full_name_row.set_title(&tr("users-full-name"));
        imp.username_row.set_title(&tr("users-username"));
        imp.hostname_row.set_title(&tr("users-hostname"));
        imp.pw_row.set_title(&tr("users-password"));
        imp.pw_confirm_row.set_title(&tr("users-confirm-pw"));
        imp.autologin_row.set_title(&tr("users-autologin"));
        imp.caps_warning_label.set_text(&tr("users-caps-warn"));
        imp.mig_group.set_title(&tr("users-mig-group"));
        imp.mig_group.set_description(Some(&tr("users-mig-desc")));
        imp.scan_row.set_title(&tr("users-scan-title"));
        imp.scan_btn.set_label(&tr("users-scan-btn"));
        imp.cand_row.set_title(&tr("users-cand-row"));

        for (item, sw) in imp.item_switches.borrow().iter() {
            sw.set_title(&migration_item_label(*item));
        }

        if imp.has_scanned.get() {
            let cands = imp.candidates.borrow().clone();
            let prev_sel = imp.cand_row.selected();
            let status_msg = if cands.is_empty() {
                tr("users-none-found")
            } else {
                tr_args("users-found-count", &[("count", &cands.len().to_string())])
            };
            imp.scan_row.set_subtitle(&status_msg);
            self.set_candidates(cands, state);
            if !imp.candidates.borrow().is_empty()
                && (prev_sel as usize) <= imp.candidates.borrow().len()
            {
                imp.cand_row.set_selected(prev_sel);
                self.on_candidate_selected(state);
            }
        } else {
            imp.scan_row.set_subtitle(&tr("users-scan-sub"));
            imp.cand_row
                .set_model(Some(&gtk4::StringList::new(&[&tr("users-scan-initial")])));
        }

        self.sync_and_live_validate(state);
    }

    pub fn focus_target(&self) -> gtk4::Widget {
        self.imp().full_name_row.clone().upcast()
    }

    pub fn set_migration_visible(&self, visible: bool) {
        self.imp().mig_group.set_visible(visible);
    }

    pub fn set_scanning_busy(&self, scanning: bool, status_text: &str) {
        let imp = self.imp();
        imp.scan_btn.set_sensitive(!scanning);
        imp.scan_row.set_subtitle(status_text);
    }

    pub fn set_candidates(&self, found: Vec<MigrationCandidate>, state: &SharedState) {
        let imp = self.imp();
        imp.has_scanned.set(true);
        *imp.candidates.borrow_mut() = found.clone();
        if found.is_empty() {
            imp.cand_row
                .set_model(Some(&gtk4::StringList::new(&[&tr("users-none-found")])));
            for (_, sw) in imp.item_switches.borrow().iter() {
                sw.set_visible(false);
            }
        } else {
            let mut labels = vec![tr("users-do-not-import")];
            for c in &found {
                labels.push(format!(
                    "{}: {} ({}, {})",
                    c.os_name,
                    c.username,
                    c.partition,
                    format_gib(c.total_bytes)
                ));
            }
            let refs: Vec<&str> = labels.iter().map(String::as_str).collect();
            imp.cand_row.set_model(Some(&gtk4::StringList::new(&refs)));
            imp.cand_row.set_selected(1);
            self.on_candidate_selected(state);
        }
    }

    fn on_candidate_selected(&self, state: &SharedState) {
        let imp = self.imp();
        let idx = imp.cand_row.selected() as usize;
        let cand_opt = idx
            .checked_sub(1)
            .and_then(|ci| imp.candidates.borrow().get(ci).cloned());
        if let Some(cand) = cand_opt {
            for (item, sw) in imp.item_switches.borrow().iter() {
                sw.set_visible(cand.available_items.contains(item));
            }
        } else {
            for (_, sw) in imp.item_switches.borrow().iter() {
                sw.set_visible(false);
            }
        }
        self.sync_to_state(state);
    }

    fn sync_to_state(&self, state: &SharedState) {
        let imp = self.imp();
        let mut st = state.borrow_mut();
        st.request.user.full_name = imp.full_name_row.text().to_string();
        st.request.user.username = imp.username_row.text().trim().to_string();
        let host = imp.hostname_row.text().trim().to_string();
        st.request.user.hostname = if host.is_empty() {
            "parch".to_string()
        } else {
            host
        };
        st.request.user.password = imp.pw_row.text().to_string();
        st.request.user.auto_login = imp.autologin_row.is_active();

        let idx = imp.cand_row.selected() as usize;
        let cand_opt = idx
            .checked_sub(1)
            .and_then(|ci| imp.candidates.borrow().get(ci).cloned());
        if let Some(cand) = cand_opt {
            st.request.parch.migration_candidate = Some(cand);
            st.request.parch.migration_items = imp
                .item_switches
                .borrow()
                .iter()
                .filter_map(|(item, sw)| (sw.is_active() && sw.is_visible()).then_some(*item))
                .collect();
        } else {
            st.request.parch.migration_candidate = None;
            st.request.parch.migration_items.clear();
        }
    }

    fn sync_and_live_validate(&self, state: &SharedState) {
        self.sync_to_state(state);
        let imp = self.imp();

        let pw = imp.pw_row.text();
        let (level, strength_lbl) = password_strength(&pw);
        imp.pw_strength_bar.set_value(level);
        imp.pw_strength_bar.remove_css_class("pw-level-weak");
        imp.pw_strength_bar.remove_css_class("pw-level-fair");
        imp.pw_strength_bar.remove_css_class("pw-level-good");
        imp.pw_strength_bar.remove_css_class("pw-level-strong");
        match level.round() as i32 {
            1 => imp.pw_strength_bar.add_css_class("pw-level-weak"),
            2 => imp.pw_strength_bar.add_css_class("pw-level-fair"),
            3 => imp.pw_strength_bar.add_css_class("pw-level-good"),
            4 => imp.pw_strength_bar.add_css_class("pw-level-strong"),
            _ => {}
        }
        imp.pw_strength_label
            .set_text(&tr_args("users-pw-prefix", &[("level", &strength_lbl)]));

        // Live field-level visual cues (.error)
        let uname = imp.username_row.text();
        let uname_trim = uname.trim();
        let mut inline_err: Option<String> = None;

        if !uname_trim.is_empty() {
            if let Err(msg) = validate_posix_username(uname_trim) {
                imp.username_row.add_css_class("error");
                inline_err = Some(translate_validation_msg(msg));
            } else {
                imp.username_row.remove_css_class("error");
            }
        } else {
            imp.username_row.remove_css_class("error");
        }

        let host_trim = imp.hostname_row.text();
        if !host_trim.trim().is_empty() {
            if let Err(msg) = validate_hostname(host_trim.trim()) {
                imp.hostname_row.add_css_class("error");
                if inline_err.is_none() {
                    inline_err = Some(translate_validation_msg(msg));
                }
            } else {
                imp.hostname_row.remove_css_class("error");
            }
        } else {
            imp.hostname_row.remove_css_class("error");
        }

        let confirm = imp.pw_confirm_row.text();
        if !confirm.is_empty() && pw != confirm {
            imp.pw_confirm_row.add_css_class("error");
            if inline_err.is_none() {
                inline_err = Some(tr("err-pw-mismatch"));
            }
        } else {
            imp.pw_confirm_row.remove_css_class("error");
        }

        if let Some(err) = inline_err {
            imp.user_validation_label.set_text(&err);
            imp.user_validation_label.set_visible(true);
        } else {
            imp.user_validation_label.set_visible(false);
        }
    }

    pub fn validate(&self, state: &SharedState) -> Result<(), String> {
        self.sync_and_live_validate(state);
        let imp = self.imp();
        let st = state.borrow();
        let user = &st.request.user;

        validate_posix_username(&user.username).map_err(translate_validation_msg)?;
        validate_hostname(&user.hostname).map_err(translate_validation_msg)?;
        if user.password.chars().count() < 4 {
            return Err(tr("err-pw-short"));
        }
        if user.password != imp.pw_confirm_row.text() {
            return Err(tr("err-pw-mismatch"));
        }

        if st.request.parch.enable_migration && !st.request.parch.migration_items.is_empty() {
            if let Some(ref cand) = st.request.parch.migration_candidate {
                let cand_disk = parent_disk_path(&cand.partition);
                let sp = &st.request.storage;
                let wiped = match sp.mode {
                    PartitionMode::Erase => {
                        sp.target_disk == cand_disk
                            || (sp.raid_enabled
                                && sp
                                    .raid_disks
                                    .iter()
                                    .any(|d| d == &cand_disk || d == &cand.partition))
                    }
                    PartitionMode::Manual => {
                        sp.operations.iter().any(|op| {
                            (op.kind == PartitionOpKind::NewTable && op.disk_path == cand_disk)
                                || (matches!(
                                    op.kind,
                                    PartitionOpKind::Delete | PartitionOpKind::Format
                                ) && op.partition_path == cand.partition)
                        }) || sp.manual.as_ref().is_some_and(|m| {
                            (m.root_partition == cand.partition && m.format_root)
                                || (m.home_partition == cand.partition && m.format_home)
                        }) || sp.manual_raid_ops.iter().any(|op| match op {
                            parch_installer_core::model::ManualRaidOp::Create {
                                members, ..
                            } => members
                                .iter()
                                .any(|m| m == &cand.partition || m == &cand_disk),
                            _ => false,
                        }) || sp.manual_lvm_ops.iter().any(|op| match op {
                            parch_installer_core::model::ManualLvmOp::PvCreate { device } => {
                                device == &cand.partition || device == &cand_disk
                            }
                            parch_installer_core::model::ManualLvmOp::VgCreate { pvs, .. } => pvs
                                .iter()
                                .any(|pv| pv == &cand.partition || pv == &cand_disk),
                            parch_installer_core::model::ManualLvmOp::VgExtend { pv, .. } => {
                                pv == &cand.partition || pv == &cand_disk
                            }
                            _ => false,
                        })
                    }
                    PartitionMode::Refresh => {
                        sp.refresh_root_partition == cand.partition
                            && (sp.filesystem == parch_installer_core::model::FilesystemType::Ext4
                                || sp.refresh_home_migration.is_some())
                    }
                    PartitionMode::Alongside => false,
                };
                if wiped {
                    return Err(tr_args("err-mig-wiped", &[("part", &cand.partition)]));
                }
            }
        }
        Ok(())
    }
}
