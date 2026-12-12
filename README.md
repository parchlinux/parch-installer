# parch-installer

Native **Rust + GTK4 + libadwaita + Blueprint** system installer for **Parch Linux**.

## Architecture
- **Privilege Separation**:
  - `parch-installer` runs as an unprivileged GUI wizard built with `gtk4-rs`, `libadwaita-rs`, and Blueprint templates compiled and embedded at build time via `build.rs` + `GResource`.
  - `parch-worker` executes privileged partitioning, rootfs extraction, online package updates, chroot configuration, bootloader installation, and cleanup via `pkexec` + Polkit (`data/org.parchlinux.Installer.policy`), communicating over JSON-Lines on `stdin`/`stdout`.
- **Online Mode (`Online Mode` + `Get latest packages from repositories` + NVIDIA)**:
  - Disabled automatically when offline; when connected and enabled, updates keyring packages (`archlinux-keyring`), runs `pacman -Sy`, checks `pacman -Quq`, and upgrades only outdated packages via `pacman -Su` while keeping up-to-date packages from the live rootfs.
  - NVIDIA (`source = "auto"`): Turing+ (`device_id >= 0x1e00`) installs `nvidia-open` strictly when Online Mode is active (else safely uses in-kernel `nouveau`); pre-Turing legacy GPUs always stay on in-kernel `nouveau`.
- **Dual-Boot & Bootloaders**:
  - Four partitioning modes: **Erase Disk**, **Install Alongside (Dual-Boot)** with interactive space split & preserved EFI, **Refresh System**, and a Calamares-style **Manual Partition Editor** (`New Table`, `Create`, `Edit`, `Resize`, `Delete`).
  - Default bootloader: **GRUB** (UEFI + BIOS); **rEFInd** can be enabled experimentally via `/etc/parch-installer/config.toml`.
- **External Configuration & Plugins (`/etc/parch-installer/`)**:
  - Layered TOML merge (`defaults.toml` -> `config.toml` -> `conf.d/*.toml`) and extensible `choice:<id>` / `plugin:<id>` (`plugin.toml`, `validate.sh`, `apply.sh`) workflow steps.

## Development & Verification

```bash
cargo test
cargo run --bin parch-worker -- --probe
cargo run --bin parch-worker -- --check-config
cargo run --bin parch-installer -- --dry-run
```
