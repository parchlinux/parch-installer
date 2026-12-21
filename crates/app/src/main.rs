mod cli;
mod gui;

use eyre::Result;

use parch_installer_core::config::validate_config;

fn main() -> Result<()> {
    color_eyre::install()?;
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::new("info"))
        .with_writer(std::io::stderr)
        .init();
    tracing::info!("parch installer starting");

    let options = cli::parse_from_env();
    let config_dir = cli::resolve_config_dir(options.config_dir);

    if options.check_config {
        let notes = validate_config(config_dir.as_deref())?;
        for n in notes {
            println!("OK: {n}");
        }
        return Ok(());
    }

    gui::run(config_dir, options.dry_run, &options.gtk_args)
}
