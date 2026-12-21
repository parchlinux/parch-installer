use eyre::Result;
use gtk4::prelude::*;
use libadwaita as adw;
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use parch_installer_core::config::{get_bool, get_str, load_config, resolve_distro_branding};
use parch_installer_core::model::InstallRequest;
use parch_installer_core::probe::probe_system;
use parch_installer_core::probe::probe_system_read_only;
use parch_installer_ui::window::InstallerWindow;
use parch_installer_ui::{register_resources, InstallerState, APP_ID};

pub(super) fn run(config_dir: Option<PathBuf>, dry_run: bool, gtk_args: &[String]) -> Result<()> {
    register_resources()?;
    let app = adw::Application::builder().application_id(APP_ID).build();

    app.connect_activate(move |app| {
        if let Some(win) = app.active_window() {
            win.present();
            return;
        }
        parch_installer_ui::set_language_from_environment();
        let cfg = match load_config(config_dir.as_deref()) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("Failed to load installer configuration: {e:#}");
                std::process::exit(1);
            }
        };
        let branding = resolve_distro_branding(&cfg);
        let probe = if dry_run {
            probe_system_read_only(&cfg)
        } else {
            probe_system(&cfg)
        };
        let mut request = InstallRequest {
            timezone: get_str(&cfg, "locale", "default_timezone", "UTC").to_string(),
            locale: get_str(&cfg, "locale", "default_locale", "en_US.UTF-8").to_string(),
            keyboard_layout: get_str(&cfg, "locale", "default_keyboard_layout", "us").to_string(),
            keyboard_variant: get_str(&cfg, "locale", "default_keyboard_variant", "").to_string(),
            ..Default::default()
        };
        request.parch.enable_migration = get_bool(&cfg, "parch", "allow_migration", true);

        let shared = Rc::new(RefCell::new(InstallerState {
            cfg,
            branding,
            probe,
            request,
            config_dir: config_dir.clone(),
            dry_run,
        }));

        let window = InstallerWindow::new(app, shared);
        window.present();
    });

    let exit = app.run_with_args(gtk_args);
    std::process::exit(exit.value());
}
