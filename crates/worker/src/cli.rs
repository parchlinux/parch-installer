use std::path::PathBuf;

use clap::Parser;

#[derive(Debug, Parser)]
#[command(
    name = "parch-worker",
    about = "Privileged backend for the Parch Linux installer.",
    args_override_self = true
)]
pub(super) struct CliOptions {
    /// Installer configuration directory
    #[arg(long, value_name = "DIR")]
    pub(super) config_dir: Option<PathBuf>,

    /// Execute an installation from a JSON plan file
    #[arg(long = "plan", value_name = "FILE")]
    pub(super) plan_file: Option<PathBuf>,

    /// Probe a root partition for Refresh /home data
    #[arg(long = "probe-refresh-home", value_name = "PART")]
    pub(super) probe_refresh_home_part: Option<String>,

    /// Print the full system probe JSON
    #[arg(long = "probe")]
    pub(super) do_probe: bool,

    /// Scan disks for user migration candidates
    #[arg(long = "scan-migration")]
    pub(super) do_scan_migration: bool,

    /// Validate merged configuration and workflow plugins
    #[arg(long = "check-config")]
    pub(super) do_check_config: bool,

    /// Run without making changes
    #[arg(long = "dry-run")]
    pub(super) dry_run: bool,
}

pub(super) fn parse_from_env() -> CliOptions {
    CliOptions::parse()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(args: &[&str]) -> Vec<String> {
        args.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn repeated_options_use_last_value() {
        let options = CliOptions::try_parse_from(strings(&[
            "parch-worker",
            "--config-dir",
            "/tmp/first",
            "--config-dir=/tmp/second",
            "--plan",
            "first.json",
            "--plan=second.json",
            "--probe-refresh-home",
            "/dev/sda1",
            "--probe-refresh-home=/dev/sdb1",
            "--probe",
            "--probe",
        ]))
        .expect("repeated worker options should parse");
        assert_eq!(options.config_dir, Some(PathBuf::from("/tmp/second")));
        assert_eq!(options.plan_file, Some(PathBuf::from("second.json")));
        assert_eq!(
            options.probe_refresh_home_part,
            Some("/dev/sdb1".to_string())
        );
        assert!(options.do_probe);
    }
}
