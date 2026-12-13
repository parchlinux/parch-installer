use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;
use libadwaita::subclass::prelude::*;
use std::cell::RefCell;
use std::rc::Rc;

use crate::{configure_combo_row, format_gib, SharedState};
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

fn password_strength(pw: &str) -> (f64, &'static str) {
    if pw.is_empty() {
        return (0.0, "Enter a password");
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
        0 | 1 => (1.0, "Weak"),
        2 => (2.0, "Fair"),
        3 => (3.0, "Good"),
        _ => (4.0, "Strong"),
    }
}

mod imp {
    use super::*;

    #[derive(Default, gtk4::CompositeTemplate)]
    #[template(resource = "/org/parchlinux/Installer/ui/users_page.ui")]
    pub struct UsersPage {
        #[template_child]
        pub title_label: TemplateChild<gtk4::Label>,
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
        imp.cand_row.set_model(Some(&gtk4::StringList::new(&[
            "Click 'Scan Now' to inspect disks",
        ])));

        let mut switches = Vec::new();
        for item in MigrationItem::ALL {
            let sw = adw::SwitchRow::builder()
                .title(item.label())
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

        // Auto-suggest username from full name if empty (keep hostname at its default)
        {
            let uname_row = imp.username_row.clone();
            let obj_c = obj.clone();
            let st_c = Rc::clone(&state);
            imp.full_name_row.connect_changed(move |r| {
                if uname_row.text().trim().is_empty() {
                    let suggested: String = r
                        .text()
                        .to_lowercase()
                        .chars()
                        .filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
                        .take(20)
                        .collect();
                    if !suggested.is_empty() {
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
        *imp.candidates.borrow_mut() = found.clone();
        if found.is_empty() {
            imp.cand_row.set_model(Some(&gtk4::StringList::new(&[
                "No existing OS user accounts found",
            ])));
            for (_, sw) in imp.item_switches.borrow().iter() {
                sw.set_visible(false);
            }
        } else {
            let mut labels = vec!["(Do not import user data)".to_string()];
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
        // Remove any existing level‑X class
        imp.pw_strength_bar.remove_css_class("pw-level-weak");
        imp.pw_strength_bar.remove_css_class("pw-level-fair");
        imp.pw_strength_bar.remove_css_class("pw-level-good");
        imp.pw_strength_bar.remove_css_class("pw-level-strong");
        // Add the new class based on the strength label
        match strength_lbl {
            "Weak"   => imp.pw_strength_bar.add_css_class("pw-level-weak"),
            "Fair"   => imp.pw_strength_bar.add_css_class("pw-level-fair"),
            "Good"   => imp.pw_strength_bar.add_css_class("pw-level-good"),
            "Strong" => imp.pw_strength_bar.add_css_class("pw-level-strong"),
            _ => {}
        }
        imp.pw_strength_label.set_text(&format!("Password strength: {strength_lbl}"));

        // Live field-level visual cues (.error)
        let uname = imp.username_row.text();
        let uname_trim = uname.trim();
        let mut inline_err: Option<String> = None;

        if !uname_trim.is_empty() {
            if let Err(msg) = validate_posix_username(uname_trim) {
                imp.username_row.add_css_class("error");
                inline_err = Some(msg.to_string());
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
                    inline_err = Some(msg.to_string());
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
                inline_err = Some("Passwords do not match.".to_string());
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

        validate_posix_username(&user.username).map_err(|e| e.to_string())?;
        validate_hostname(&user.hostname).map_err(|e| e.to_string())?;
        if user.password.len() < 4 {
            return Err("Password must be at least 4 characters long.".to_string());
        }
        if user.password != imp.pw_confirm_row.text() {
            return Err("Passwords do not match.".to_string());
        }

        if st.request.parch.enable_migration && !st.request.parch.migration_items.is_empty() {
            if let Some(ref cand) = st.request.parch.migration_candidate {
                let cand_disk = parent_disk_path(&cand.partition);
                let sp = &st.request.storage;
                let wiped = match sp.mode {
                    PartitionMode::Erase => sp.target_disk == cand_disk,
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
                        })
                    }
                    PartitionMode::Refresh => {
                        sp.refresh_root_partition == cand.partition
                            && sp.filesystem == parch_installer_core::model::FilesystemType::Ext4
                    }
                    PartitionMode::Alongside => false,
                };
                if wiped {
                    return Err(format!(
                        "Cannot migrate files from {} because the selected partitioning plan erases or formats it. Select '(Do not import user data)' or choose Dual-Boot/keep that partition.",
                        cand.partition
                    ));
                }
            }
        }
        Ok(())
    }
}
