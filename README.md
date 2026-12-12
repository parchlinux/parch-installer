# parch-installer

Native **Rust + GTK4 + libadwaita + Blueprint** system installer for **Parch Linux**.

## Workspace

- `crates/app`: unprivileged graphical installer executable.
- `crates/ui`: GTK pages, Blueprint templates, resources, and Fluent localization catalogs.
- `crates/worker`: privileged worker executable used for partitioning, rootfs extraction, and system configuration.
- `crates/core`: shared configuration, probing, disk, plugin, and installation logic.
- `crates/utils`: small shared formatting helpers.

The GUI and privileged worker communicate over JSON Lines on standard input and output. The worker is launched through Polkit when elevated privileges are needed.

## Features

- **Online mode:** when enabled and internet is available, refreshes package databases and upgrades outdated packages while keeping current packages from the live root image. NVIDIA Turing and newer cards can use `nvidia-open`; older cards use the in-kernel `nouveau` driver.
- **Partitioning:** supports erase disk, install alongside another OS, refresh an existing system, and manual partition editing.
- **Bootloaders:** GRUB is the default for UEFI and BIOS; rEFInd can be enabled in `/etc/parch-installer/config.toml`.
- **Configuration and plugins:** layers `defaults.toml`, `config.toml`, and `conf.d/*.toml`, with configurable workflow steps and plugins under `/etc/parch-installer/`.

## Multilingual UI

The UI uses Fluent message catalogs in `crates/ui/locales`. English (`en-US`) and Persian (`fa-IR`) are included. The installer follows the system locale; set `PARCH_INSTALLER_LANG` to override it, for example:

```bash
PARCH_INSTALLER_LANG=fa-IR cargo run -p parch-installer
```

## Development

```bash
cargo run -p parch-installer-worker --bin parch-worker -- --probe
cargo run -p parch-installer-worker --bin parch-worker -- --check-config
cargo run -p parch-installer -- --dry-run
```

The UI build requires GTK4, libadwaita, Blueprint Compiler, and `glib-compile-resources`.
