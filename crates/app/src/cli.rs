use std::env;
use std::path::PathBuf;

use clap::Parser;

use parch_installer_core::config::ENV_CONFIG_DIR;

#[derive(Debug, Parser)]
#[command(
    name = "parch-installer",
    about = "Native GTK4/libadwaita system installer for Parch Linux.",
    args_override_self = true,
    no_binary_name = true
)]
pub(super) struct CliOptions {
    /// Installer configuration directory
    #[arg(long, value_name = "DIR")]
    pub(super) config_dir: Option<PathBuf>,

    /// Run without making changes
    #[arg(long)]
    pub(super) dry_run: bool,

    /// Validate configuration and exit
    #[arg(long)]
    pub(super) check_config: bool,

    #[arg(skip)]
    pub(super) gtk_args: Vec<String>,
}

struct RoutedArgs {
    installer: Vec<String>,
    gtk: Vec<String>,
}

fn route<I>(args: I) -> RoutedArgs
where
    I: IntoIterator<Item = String>,
{
    let mut iter = args.into_iter();
    let program = iter.next().unwrap_or_else(|| "parch-installer".to_string());
    let mut installer = Vec::new();
    let mut gtk = vec![program];

    while let Some(arg) = iter.next() {
        if arg == "--config-dir" || arg.starts_with("--config-dir=") {
            let needs_value = arg == "--config-dir";
            installer.push(arg);
            if needs_value {
                if let Some(value) = iter.next() {
                    installer.push(value);
                }
            }
        } else if matches!(
            arg.as_str(),
            "--dry-run" | "--check-config" | "-h" | "--help"
        ) {
            installer.push(arg);
        } else {
            gtk.push(arg);
        }
    }

    RoutedArgs { installer, gtk }
}

fn parse_routed(routed: RoutedArgs) -> Result<CliOptions, clap::Error> {
    let mut options = CliOptions::try_parse_from(routed.installer)?;
    options.gtk_args = routed.gtk;
    Ok(options)
}

pub(super) fn parse_from_env() -> CliOptions {
    let routed = route(env::args());
    parse_routed(routed).unwrap_or_else(|err| err.exit())
}

pub(super) fn resolve_config_dir(config_dir: Option<PathBuf>) -> Option<PathBuf> {
    if config_dir.is_some() {
        return config_dir;
    }
    if let Ok(env_dir) = env::var(ENV_CONFIG_DIR) {
        let trimmed = env_dir.trim();
        if !trimmed.is_empty() {
            return Some(PathBuf::from(trimmed));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(args: &[&str]) -> Vec<String> {
        args.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn routes_gtk_flags_before_and_after_installer_flags() {
        let routed = route(strings(&[
            "parch-installer",
            "--display",
            ":99",
            "--config-dir",
            "/tmp/cfg",
            "--dry-run",
            "--gtk-flag",
            "value",
        ]));
        let options = parse_routed(routed).expect("installer args should parse");
        assert_eq!(options.config_dir, Some(PathBuf::from("/tmp/cfg")));
        assert!(options.dry_run);
        assert_eq!(
            options.gtk_args,
            strings(&["parch-installer", "--display", ":99", "--gtk-flag", "value",])
        );
    }

    #[test]
    fn missing_config_dir_value_is_a_clap_error() {
        let routed = route(strings(&["parch-installer", "--config-dir", "--dry-run"]));
        let err = parse_routed(routed).expect_err("missing value should fail");
        assert_eq!(err.exit_code(), 2);
    }

    #[test]
    fn repeated_installer_options_use_last_value() {
        let routed = route(strings(&[
            "parch-installer",
            "--config-dir",
            "/tmp/first",
            "--config-dir=/tmp/second",
            "--dry-run",
            "--dry-run",
        ]));
        let options = parse_routed(routed).expect("repeated installer args should parse");
        assert_eq!(options.config_dir, Some(PathBuf::from("/tmp/second")));
        assert!(options.dry_run);
    }
}
