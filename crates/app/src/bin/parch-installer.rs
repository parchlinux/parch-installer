#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used)]

use eyre::Result;
use gtk4::prelude::*;
use libadwaita as adw;
use std::cell::RefCell;
use std::env;
use std::path::PathBuf;
use std::rc::Rc;

use parch_installer_core::config::{
    get_str, load_config, resolve_distro_branding, validate_config,
};
use parch_installer_core::model::InstallRequest;
use parch_installer_core::probe::probe_system;
use parch_installer_ui::window::InstallerWindow;
use parch_installer_ui::{register_resources, InstallerState, APP_ID};

fn main() -> Result<()> {
    color_eyre::install()?;
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::new("info"))
        .with_writer(std::io::stderr)
        .init();
    tracing::info!("parch installer starting");

    let mut config_dir: Option<PathBuf> = None;
    let mut dry_run = false;
    let mut check_config = false;

    let mut args = env::args().skip(1);
    let mut gtk_args = vec![env::args()
        .next()
        .unwrap_or_else(|| "parch-installer".into())];
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--config-dir" => {
                if let Some(v) = args.next() {
                    config_dir = Some(PathBuf::from(v));
                }
            }
            "--dry-run" => dry_run = true,
            "--check-config" => check_config = true,
            "-h" | "--help" => {
                println!(
                    "Usage: parch-installer [--config-dir DIR] [--dry-run] [--check-config]\n\
                     Native GTK4/libadwaita system installer for Parch Linux."
                );
                return Ok(());
            }
            other => gtk_args.push(other.to_string()),
        }
    }

    if check_config {
        let notes = validate_config(config_dir.as_deref())?;
        for n in notes {
            println!("OK: {n}");
        }
        return Ok(());
    }

    register_resources()?;
    let app = adw::Application::builder().application_id(APP_ID).build();

    let cfg_dir_c = config_dir.clone();
    app.connect_activate(move |app| {
        parch_installer_ui::set_language_from_environment();
        if let Some(win) = app.active_window() {
            win.present();
            return;
        }
        let cfg = match load_config(cfg_dir_c.as_deref()) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("Failed to load installer configuration: {e:#}");
                std::process::exit(1);
            }
        };
        let branding = resolve_distro_branding(&cfg);
        let probe = probe_system(&cfg);
        let request = InstallRequest {
            timezone: get_str(&cfg, "locale", "default_timezone", "UTC").to_string(),
            locale: get_str(&cfg, "locale", "default_locale", "en_US.UTF-8").to_string(),
            keyboard_layout: get_str(&cfg, "locale", "default_keyboard_layout", "us").to_string(),
            keyboard_variant: get_str(&cfg, "locale", "default_keyboard_variant", "").to_string(),
            ..Default::default()
        };

        let shared = Rc::new(RefCell::new(InstallerState {
            cfg,
            branding,
            probe,
            request,
            config_dir: cfg_dir_c.clone(),
            dry_run,
        }));

        let window = InstallerWindow::new(app, shared);
        window.present();
    });

    let exit = app.run_with_args(&gtk_args);
    std::process::exit(exit.value());
}
