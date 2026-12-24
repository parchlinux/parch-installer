# parch-installer

Native **Rust + GTK4 + libadwaita + Blueprint** system installer for **Parch Linux** (`com.parchlinux.installer`).

The installer uses a privilege-separated architecture: an unprivileged GTK4 UI (`parch-installer`) communicates with a root-privileged backend (`parch-worker`) over **JSON Lines on stdin/stdout**, launched via Polkit (`com.parchlinux.installer.worker`).

---

## Key Features

- **Online & Offline installation:** Copies the live rootfs image (`airootfs` / SquashFS / EROFS). When Online Mode is enabled and internet is available, initializes the target pacman keyring, refreshes package databases, and upgrades outdated packages.
- **Partitioning modes:**
  - **Erase disk:** Full wipe with optional separate `/home`, swap (`none`, `file`, `file-hibernate`, `partition`, `partition-hibernate`), LUKS2 encryption, **LVM2**, **mdadm Software RAID** (0/1/5/6/10), and native **Btrfs RAID1** (see scope below).
  - **Install alongside:** Shrinks an existing partition (Windows/Linux) for dual-boot.
  - **Refresh system:** Reinstalls the OS while keeping `/home` (on Btrfs, removes and recreates OS subvolumes; optionally migrates `/home` to a new partition).
  - **Manual:** Full partition editor plus dialogs to create **mdadm RAID arrays**, **LVM Volume Groups**, and **LVM Logical Volumes**.
- **Automatic Btrfs subvolumes:** When Btrfs is used, automatically creates and mounts configured subvolumes (`/@`, `/@home`, `/@cache`, `/@log`, and `/@swap` for swapfiles; parent directories for nested subvolumes are created automatically).
- **Bootloaders:** Supports **rEFInd** (default on UEFI when enabled) and **GRUB** (UEFI & Legacy BIOS, automatically locked to GRUB on Legacy BIOS). When rEFInd is combined with LUKS2, LVM, or `mdadm` 1.2 on UEFI, a plain 1 GiB `/boot` partition is reserved automatically. Secondary ESP and `/boot` partitions are populated during installation for RAID1 (install-time copy; automated degraded boot and update-time secondary boot synchronization are not claimed).
- **NVIDIA handling (`source = "auto"`):**
  - Turing+ (`device_id >= 0x1e00`): installs `nvidia-open` stack **only** when Online Mode is active; otherwise stays on in-kernel `nouveau`.
  - Pre-Turing legacy cards: stays on in-kernel `nouveau`.
- **System tuning & UX:** Plymouth theme configuration, ZRAM, HiDPI autoscale, battery charge limit, RTC mode (`auto`/`localtime`/`utc`), multi-DM autologin (SDDM, Plasma Login, LightDM, GDM), user data migration, and password strength indicator using libadwaita semantic colors.
- **Multilingual UI & RTL:** Built-in language selector menu supporting English (`en-US`), Persian (`fa-IR`, RTL), German (`de-DE`), Spanish (`es-ES`), French (`fr-FR`), Simplified Chinese (`zh-CN`), and Japanese (`ja-JP`) via auto-discovered Fluent catalogs.
- **Extensible workflow & plugins:** Insert declarative `choice:<id>` or script-backed `plugin:<id>` steps into `/etc/parch-installer/`. See [PLUGINS.md](PLUGINS.md) for the full guide.

---

## Workspace & Modular Structure

The project is organized as a Cargo workspace with strict safety lints (`unsafe_code = "forbid"`, `unwrap_used = "deny"`):

```text
parch-installer/
├── crates/
│   ├── app/                          # Unprivileged GUI binary (`parch-installer`)
│   │   ├── src/main.rs               # CLI entry point and GTK startup
│   │   └── tests/core_tests.rs       # End-to-end dry-run & IPC tests
│   ├── worker/                       # Privileged backend binary (`parch-worker`)
│   │   └── src/main.rs               # CLI/IPC entry point and module wiring
│   ├── core/                         # Shared engine, storage, probing, config, plugins
│   │   ├── data/defaults.toml        # Packaged baseline configuration
│   │   └── src/
│   │       ├── config.rs             # Layered TOML loader & validator
│   │       ├── engine.rs             # 6-phase `execute_install` orchestrator
│   │       ├── model/
│   │       │   ├── mod.rs            # Public model facade and re-exports
│   │       │   ├── storage.rs        # RAID backends, filesystem/partition plans & operations
│   │       │   ├── probe.rs          # Hardware, disks, readiness, LVM/RAID reports
│   │       │   ├── migration.rs      # User migration candidates & refresh-home types
│   │       │   ├── request.rs        # Install request, user, boot & tuning settings
│   │       │   └── worker.rs         # JSON-lines worker commands & events
│   │       ├── plugins.rs            # Choice & script plugin discovery/validation
│   │       ├── rootfs.rs             # Rootfs extraction & kernel copy
│   │       ├── disk/
│   │       │   ├── mod.rs            # `MountContext`, `PreparedTarget`, teardown
│   │       │   ├── prepare.rs        # `prepare_storage` mode handlers
│   │       │   ├── operations.rs     # Partitioning, changes & GPT sync
│   │       │   ├── filesystem/
│   │       │   │   ├── mod.rs        # Filesystem format/root mount/resize dispatch
│   │       │   │   ├── btrfs.rs      # Btrfs subvolumes, root mount, native Btrfs RAID1, resize & swapfile internals
│   │       │   │   ├── ext4.rs       # ext4 format, root mount & resize (ext2/ext3 alias)
│   │       │   │   ├── fat32.rs      # FAT32/vfat format & resize
│   │       │   │   ├── xfs.rs        # XFS format & shrink safeguard
│   │       │   │   ├── ntfs.rs       # NTFS/ntfs3 resize
│   │       │   │   └── swap.rs       # Swapfile/swap partition setup
│   │       │   ├── luks2.rs          # LUKS2 cryptsetup format/open/close helpers
│   │       │   ├── lvm.rs            # LVM2 validation, layout setup & path inference
│   │       │   ├── manual_storage.rs # Manual RAID/LVM operation orchestration
│   │       │   ├── mdadm.rs          # mdadm array setup, validation, partition layout & mdadm.conf
│   │       │   ├── fstab.rs          # `configured_btrfs_subvolumes` & fstab writer
│   │       │   └── tests.rs          # Disk unit tests
│   │       ├── probe/
│   │       │   ├── mod.rs            # `probe_system`, welcome checks, tz/kb discovery
│   │       │   ├── disks.rs          # Disk, SMART, live-media, shrink/hibernation probes
│   │       │   ├── gpu.rs            # PCI/DRM GPU probe & NVIDIA classification
│   │       │   ├── lvm.rs            # Existing LVM PV/VG/LV probes (read-only aware)
│   │       │   ├── mdadm.rs          # Existing mdadm RAID array probing
│   │       │   ├── migration.rs      # User migration & refresh `/home` probes
│   │       │   └── tests.rs          # Probe unit tests
│   │       └── sysconfig/
│   │           ├── mod.rs            # Chroot runner, locale/kb, network, updates, plugins, cleanup
│   │           ├── users.rs          # User accounts, multi-DM autologin, migration
│   │           ├── nvidia.rs         # Kernel & NVIDIA package resolution/config
│   │           ├── bootloader/
│   │           │   ├── mod.rs        # Bootloader orchestration & dispatch
│   │           │   ├── plymouth.rs   # Plymouth package/theme configuration
│   │           │   ├── mkinitcpio.rs # Initramfs hooks, Btrfs RAID module & presets
│   │           │   ├── grub.rs       # GRUB config rendering, install & OS prober script
│   │           │   ├── refind.rs     # rEFInd config/themes deployment & install
│   │           │   ├── detect.rs     # Dual-boot/OS detection & timeout resolution
│   │           │   ├── shared.rs     # Bootloader package install/removal helpers
│   │           │   └── sync.rs       # Secondary ESP & /boot partition sync
│   │           └── tests.rs          # Sysconfig unit tests
│   ├── ui/                           # GTK4/libadwaita UI, Blueprint templates, Fluent i18n
│   │   ├── locales/                  # Auto-discovered `*.ftl` Fluent catalogs
│   │   ├── resources/                # `blp/`, `style.css`, `assets/`, `resources.gresource.xml`
│   │   └── src/
│   │       ├── lib.rs                # `APP_ID`, `InstallerState`, resource registration
│   │       ├── localization.rs       # Fluent catalog loader & RTL switching
│   │       ├── window.rs             # Wizard navigation, worker spawning, IPC loop
│   │       └── pages/
│   │           ├── welcome.rs
│   │           ├── locale.rs
│   │           ├── keyboard.rs
│   │           ├── locale_kb.rs        # Compatibility re-exports for LocalePage & KeyboardPage
│   │           ├── parch_settings.rs
│   │           ├── plugins_page.rs
│   │           ├── users.rs
│   │           ├── summary.rs           # Summary page review rows
│   │           ├── install.rs           # Installation progress, slideshow & log
│   │           ├── finished.rs          # Completion result & guarded actions
│   │           ├── summary_install_finished.rs # Compatibility re-exports for Summary/Install/FinishedPage
│   │           └── partition/
│   │               ├── mod.rs              # Partition page state, templates, mode visibility
│   │               ├── drawing.rs          # Partition/alongside bars, drag & resize events
│   │               ├── manual_editor.rs    # Manual partition list, selection & resize apply
│   │               ├── disk_topology.rs    # Disk slot layout, free-space coalescing & allocation
│   │               ├── plan_sync.rs        # Mode-specific storage plan synchronization
│   │               ├── validation.rs       # Per-mode partition plan validation
│   │               ├── manual_dialogs.rs   # New table, create/edit/resize/delete dialogs
│   │               ├── refresh_alongside.rs# Refresh `/home` & alongside slider logic
│   │               └── lvm_raid_dialogs.rs # Create RAID, Create VG, Create LV dialogs
│   └── utils/                        # Formatting helpers (`format_gib`, `format_mib`)
├── data/                             # Desktop entry, Polkit policy, SVG icon
├── PKGBUILD                          # Arch Linux package build script
├── PLUGINS.md                        # Plugin authoring guide
└── CONFIG.md                         # Configuration reference guide
```

---

## Runtime Architecture & IPC

1. **Startup (`parch-installer`):**
   - Loads layered configuration (`defaults.toml` → `config.toml` → `conf.d/*.toml`).
   - Resolves distro branding and runs an initial `probe_system`.
   - Builds the GTK4/libadwaita wizard according to `[workflow].steps`.
   - Supports `--config-dir DIR` (or `PARCH_INSTALLER_CONFIG_DIR`), `--dry-run`, and `--check-config`.

2. **Privileged worker (`parch-worker`):**
   - Invoked via Polkit when elevated privileges are required.
   - Prevents concurrent installs with a non-blocking exclusive lock at `/var/lock/parch-installer.lock`.
   - Writes session logs to `/tmp/parch-installer.log`.
   - Supports standalone CLI modes:
     - `--probe` — prints full system probe JSON
     - `--scan-migration` — scans disks for user migration candidates
     - `--probe-refresh-home PART` — probes a root partition for Refresh `/home` data
     - `--check-config` — validates merged config and workflow plugins
     - `--plan FILE [--dry-run]` — executes an installation from a JSON `InstallRequest`
   - Without a one-shot flag, runs in **stdio JSON-Lines IPC mode**:
     - Commands: `Probe`, `ScanMigration`, `Install { request, probe, dry_run }`, `Quit`
     - Events: `Phase`, `Log`, `Probe`, `Migration`, `Finished`, `Failed`, `Error`, `Bye`

### Dry-Run Mode (`--dry-run`)

`--dry-run` is a strict read-only preview of the installer:

- The UI shows the dry-run badge, runs read-only probes, skips privileged migration scans, and invokes the worker without Polkit escalation while passing `--dry-run` / `dry_run: true`.
- Installation phases execute as a plan/report without partitioning, formatting, mounting, LUKS/LVM/RAID changes, bootloader writes, user-data migration, or installer/system mutations.
- Host-facing UI side effects are suppressed: selecting a keyboard layout updates the proposed request and on-screen summary without calling `setxkbmap`; the Welcome support link is inert; the Install page log clipboard copy is disabled; and the Finished page hides and blocks reboot, error-log saving, and the support-forum action. The finished error log remains available for inspection in the UI.
- Running without `--dry-run` preserves the normal live installer behavior.

---

## Installation Pipeline (`execute_install`)

All installations (live and dry-run) execute six sequential phases in [`crates/core/src/engine.rs`](crates/core/src/engine.rs):

| Phase | Progress | Operations |
| :---: | :---: | :--- |
| **0** | `10%` | `prepare_storage`: live-media guards, partitioning (Erase/Alongside/Refresh/Manual), optional RAID/LUKS2/LVM2 setup, formatting, Btrfs subvolume creation & mounting, swap setup. |
| **1** | `28%` | `extract_rootfs`, `copy_kernel_images`, `write_fstab`, `mount_api_filesystems` (`/proc`, `/sys`, `/dev`, `/dev/pts`, `/run`, `efivars`). |
| **2** | `48%` | `run_online_updates` (keyring init + sync/upgrade if online) and `apply_plugins_to_target` (choice plugins, then script plugins). |
| **3** | `68%` | `configure_locale_and_keyboard`, `configure_users_and_hostname` (removes live user, configures DM autologin), `configure_network_carryover`, `migrate_user_data`, `configure_parch_tuning`, `configure_nvidia`. |
| **4** | `86%` | `write_mdadm_conf` (when RAID is active; scans only target arrays) and `configure_mkinitcpio_and_bootloader` (Plymouth, initramfs hook ordering, GRUB/rEFInd install, secondary ESP/`/boot` sync). |
| **5** | `96%` → `100%` | `run_post_install_cleanup` (removes live-only packages/files) and `ctx.cleanup()` (unmounts, deactivates LVM/LUKS/mdadm in reverse order). |

---

## Configuration Layering

Configuration is merged in order from lowest to highest priority:

1. Packaged baseline: `crates/core/data/defaults.toml` (installed to `/usr/share/parch-installer/defaults.toml`)
2. Override file: `/etc/parch-installer/config.toml`
3. Drop-in snippets (sorted): `/etc/parch-installer/conf.d/*.toml`

Override the config directory with `--config-dir DIR` or `PARCH_INSTALLER_CONFIG_DIR`.

Main TOML sections: `[distro]`, `[branding]`, `[workflow]`, `[requirements]`, `[locale]`, `[parch]`, `[partition]`, `[source]`, `[bootloader]`, `[nvidia]`, `[packages]`, `[cleanup]`, and `[plugins.<id>]`.

For the full schema, defaults, merge rules (`_extra`/`_append`/`_remove`), and ISO override examples, see **[CONFIG.md](CONFIG.md)**.

### Btrfs Subvolumes

Default layout in `defaults.toml`:

```toml
[partition]
default_filesystem = "btrfs"
btrfs_subvolumes = [
  ["/", "/@"],
  ["/home", "/@home"],
  ["/var/cache", "/@cache"],
  ["/var/log", "/@log"],
]
btrfs_swap_subvolume = ["/@swap", "/swap"]
```

- `/@home` is omitted on the root partition when a separate `/home` partition is selected.
- `/@swap` is added automatically when swap mode is `file` or `file-hibernate` (mounted with `nodatacow,noatime`).
- Other Btrfs subvolumes are mounted with `noatime,compress=zstd:3,space_cache=v2`.
- In **Refresh** mode on Btrfs, OS subvolumes from the configured list are deleted (recursively) and recreated, while `/@home` is preserved unless migrated.

### Native Btrfs RAID1

In addition to the existing **mdadm** Software RAID backend (still the default and unchanged for 0/1/5/6/10 and manual arrays), Erase Disk mode supports native multi-device **Btrfs RAID1** when `raid_enabled` is true and `raid_backend` is `btrfs`.

Scope and requirements:

- **Erase Disk mode only**, **UEFI firmware**, **Btrfs** root, **RAID 1**, and **exactly two distinct whole disks** from the current probe (safe `/dev` paths, canonical uniqueness, known to the probe, not live media, not mounted, and large enough for the layout).
- No swap or hibernation, no LVM, no LUKS encryption, and no separate `/home` partition.
- Honours `[partition].allow_software_raid` (when false, native Btrfs RAID1 is rejected).
- Each disk gets a GPT layout with the configured EFI System Partition and a plain ext4 `/boot` partition of 1024 MiB; the root member partitions are formatted with `mkfs.btrfs -d raid1 -m raid1` over both members, and only those two member devices are scanned with `btrfs device scan` before the top-level and root subvolume mounts. Existing Btrfs subvolume setup/mount options are reused, and the filesystem UUID is read through the primary root member path.
- No mdadm array is created and no mdadm partition type is used. The first disk's ESP and `/boot` are used for the active UEFI boot path, while the second disk's ESP and `/boot` are recorded as secondary partitions for the existing install-time boot handling/copy. Automated boot from a degraded single member and update-time synchronization of the secondary ESP/`/boot` partitions are **not** claimed.
- Live runs require the necessary tooling (`sfdisk`, `wipefs`, `partprobe`, `mkfs.fat`, `mkfs.ext4`, `mkfs.btrfs`, `btrfs`, `blkid`, `mount`, `umount`) before any wipe; dry-run remains strictly read-only.

---

## Plugins

To add custom installer pages (either declarative TOML choice pages or full Bash-backed script pages), see **[PLUGINS.md](PLUGINS.md)**.

---

## Multilingual UI & Contributing Translations

Fluent translation catalogs live in `crates/ui/locales/`:

- `en-US.ftl` — English
- `fa-IR.ftl` — Persian (فارسی, RTL)
- `de-DE.ftl` — German (Deutsch)
- `zh-CN.ftl` — Simplified Chinese (简体中文)
- `ja-JP.ftl` — Japanese (日本語)
- `es-ES.ftl` — Spanish (Español)
- `fr-FR.ftl` — French (Français)

You can switch languages directly from the language menu on the Welcome screen, or override the system locale with `PARCH_INSTALLER_LANG`:

```bash
PARCH_INSTALLER_LANG=fa-IR cargo run -p parch-installer
PARCH_INSTALLER_LANG=de-DE cargo run -p parch-installer
PARCH_INSTALLER_LANG=zh-CN cargo run -p parch-installer
PARCH_INSTALLER_LANG=ja-JP cargo run -p parch-installer
PARCH_INSTALLER_LANG=es-ES cargo run -p parch-installer
PARCH_INSTALLER_LANG=fr-FR cargo run -p parch-installer
```

### Want to Add Your Language?

Community translations are very welcome! Catalogs in `crates/ui/locales/*.ftl` are discovered automatically at build time, so no source-code registration is needed:

1. Copy `crates/ui/locales/en-US.ftl` to `crates/ui/locales/<lang-REGION>.ftl` (for example, `fr-FR.ftl` or `es-ES.ftl`).
2. Translate message values while keeping message IDs and `{ $variable }` placeholders intact. Partial catalogs are supported; missing messages fall back to English.
3. Optionally add leading metadata comments such as `### language-name: Français` and `### language-direction: ltr` (or `rtl`) to control the language menu label and direction. Without them, the filename code and LTR are used.
4. Run `cargo test -p parch-installer-ui` to verify the catalog parses cleanly.

---

## Development, Testing & Packaging

Build dependencies: `rust`, `cargo`, `gtk4`, `libadwaita`, `blueprint-compiler`, `pkgconf`, `mold`, and `glib-compile-resources`.

```bash
# Run CLI checks and dry-run UI
cargo run -p parch-installer-worker --bin parch-worker -- --probe
cargo run -p parch-installer-worker --bin parch-worker -- --check-config
cargo run -p parch-installer -- --dry-run

# CI checks
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

# Build Arch Linux package
makepkg -f
```
