# Configuring `parch-installer`

`parch-installer` is configured through layered **TOML** files. Do not edit the packaged baseline (`/usr/share/parch-installer/defaults.toml`) during ISO builds; place your overrides in `/etc/parch-installer/config.toml` or drop-in snippets under `/etc/parch-installer/conf.d/*.toml`.

For adding custom wizard pages (`choice:<id>` or `plugin:<id>`), see [PLUGINS.md](PLUGINS.md).

---

## Configuration Layering & Priority

Files are loaded and deep-merged in order from **lowest** to **highest** priority:

1. **Packaged baseline:** `/usr/share/parch-installer/defaults.toml` (installed from `crates/core/data/defaults.toml`; if absent on disk, the embedded copy compiled into the binary is used).
2. **Main override file:** `<config_dir>/config.toml`
3. **Drop-in snippets:** `<config_dir>/conf.d/*.toml` (regular files only, sorted lexicographically by path; e.g. `10-branding.toml`, `20-bootloader.toml`, `50-plugins.toml`).

### Resolving `<config_dir>`

The override directory is selected in this order:

1. `--config-dir DIR` CLI flag (on `parch-installer` or `parch-worker`)
2. `PARCH_INSTALLER_CONFIG_DIR` environment variable (if set and non-empty)
3. Default system path: `/etc/parch-installer`

### Other Runtime Environment Variables

| Variable | Description |
| :--- | :--- |
| `PARCH_INSTALLER_CONFIG_DIR` | Overrides `/etc/parch-installer` when `--config-dir` is not passed. |
| `PARCH_INSTALLER_LANG` | Overrides the UI language catalog (for example `fa-IR`, `de-DE`, `zh-CN`, `ja-JP`, `es-ES`, `fr-FR`). |

---

## Deep-Merge Rules & Array Modifiers

When overriding tables in `config.toml` or `conf.d/*.toml`:

- **Tables** are merged recursively, so you only need to specify the keys you want to change.
- **Scalars and plain arrays** replace the lower-priority value.
- **Appending to an existing array:** append `_extra` or `_append` to the key name. Duplicate values are skipped.
  - Special rule for `workflow.steps`: items added via `steps_extra` or `steps_append` are inserted **before** the first of `"summary"`, `"install"`, or `"finished"` (or at the end if none are present).
- **Removing from an existing array:** append `_remove` to the key name. Matching values are removed from the list.

Example:

```toml
[workflow]
steps_extra = ["choice:desktop_profile"]

[packages]
remove_extra = ["my-live-only-tool"]
remove_remove = ["arch-install-scripts"]
```

> Array modifier suffixes (`_extra`, `_append`, `_remove`) only take effect when the target base key already exists as an array in the lower-priority layer.

---

## Section Reference

All defaults below match [`crates/core/data/defaults.toml`](crates/core/data/defaults.toml).

### `[distro]` — Branding & Text Templates

Controls installer branding, titles, links, and the live username removed from the target system.

| Key | Type | Default | Description |
| :--- | :--- | :--- | :--- |
| `name` | string | `"Parch Linux"` | Distribution name (trimmed). |
| `edition` | string | `""` | Optional edition suffix (e.g. `"GNOME"`, `"Hyprland"`). |
| `version` | string | `"rolling"` | Version string exposed to templates. |
| `logo_icon` | string | `"com.parchlinux.installer"` | Icon theme name used when `logo_path` is empty. |
| `logo_path` | string | `""` | Optional path to a custom logo image file. |
| `window_title` | string | `"{distro_label} Installer"` | Main window title template. |
| `welcome_title` | string | `"Welcome to {distro_label} installation"` | Welcome page heading template. |
| `welcome_subtitle` | string | `"Follow the guided steps to install {distro_label} on your system."` | Welcome page subtitle template. |
| `finished_title` | string | `"{distro_label} installation complete!"` | Finished page heading template. |
| `finished_subtitle` | string | `"You can now restart your computer and boot into {distro_label}."` | Finished page subtitle template. |
| `support_url` | string | `"https://forum.parchlinux.com/"` | URL opened by the support links (suppressed in `--dry-run`). |
| `live_user` | string | `"liveuser"` | Live session username removed from the installed system during user setup. |

Template placeholders supported in title/subtitle keys:
- `{name}` — value of `distro.name`
- `{edition}` — value of `distro.edition`
- `{version}` — value of `distro.version`
- `{distro_label}` — `"{name} {edition}"` if `edition` is non-empty, otherwise `name` (falling back to `"Parch Linux"` if both are empty)

Rendered template strings collapse repeated whitespace so an empty `edition` never leaves double spaces.

---

### `[branding]` — Install Slideshow

Slides displayed on the installation progress page. Defined as a TOML array of tables (`[[branding.slides]]`).

| Key | Type | Default | Description |
| :--- | :--- | :--- | :--- |
| `title` | string | `""` | Slide heading. |
| `body` | string | `""` | Optional descriptive paragraph (hidden when empty). |
| `icon_name` | string | `"system-run-symbolic"` | Freedesktop/GTK icon name rendered on the slide. |
| `badge` | string | `""` | Optional short uppercase pill badge (hidden when empty). |

Setting `slides = []` hides the slideshow and navigation controls on the install page. Because `slides` is a TOML array, defining `[[branding.slides]]` in an override replaces the default slide deck (or use `slides_extra` / `slides_append` to add slides).

---

### `[workflow]` — Wizard Step Order

Controls which pages appear and in what order.

| Key | Type | Default | Description |
| :--- | :--- | :--- | :--- |
| `steps` | list[string] | `["welcome", "locale", "keyboard", "parch_settings", "partition", "users", "summary", "install", "finished"]` | Ordered list of page IDs. Cannot be empty. |

Valid entries:
- Core page IDs: `welcome`, `locale`, `keyboard`, `parch_settings`, `partition`, `users`, `summary`, `install`, `finished`
- Declarative choice plugins: `choice:<id>` (requires `[plugins.<id>]`)
- Script plugins: `plugin:<id>` (requires `<config_dir>/plugins/<id>/plugin.toml`)

See [PLUGINS.md](PLUGINS.md) for plugin configuration details.

---

### `[requirements]` — Welcome Page Checks

Controls hardware and environment readiness checks shown on the Welcome screen.

| Key | Type | Default | Description |
| :--- | :--- | :--- | :--- |
| `min_storage_gib` | float | `15.0` | Minimum required disk size in GiB. |
| `min_ram_gib` | float | `2.0` | Minimum required system RAM in GiB. |
| `require_internet` | bool | `false` | Require an active internet connection before proceeding. |
| `warn_on_battery` | bool | `true` | Warn when running on battery power instead of AC. |
| `warn_secure_boot` | bool | `true` | Warn when UEFI Secure Boot is enabled. |

---

### `[locale]` — Regional & Keyboard Defaults

Initial selections on the Locale and Keyboard pages.

| Key | Type | Default | Description |
| :--- | :--- | :--- | :--- |
| `default_timezone` | string | `"UTC"` | Initial IANA timezone (e.g. `"Asia/Tehran"`, `"Europe/Berlin"`). |
| `default_locale` | string | `"en_US.UTF-8"` | Initial system locale (must match a locale entry). |
| `default_keyboard_layout` | string | `"us"` | Initial XKB keyboard layout code. |
| `default_keyboard_variant` | string | `""` | Optional XKB layout variant. |

---

### `[parch]` — System Features, Updates & Tuning

Controls defaults on the Parch Settings page and target-system tuning hooks.

| Key | Type | Default | Description |
| :--- | :--- | :--- | :--- |
| `allow_migration` | bool | `true` | Show and allow user data migration from existing installations. |
| `default_online_mode` | bool | `true` | Enable Online Mode by default (automatically forced off when offline). |
| `default_get_latest_packages` | bool | `true` | Upgrade outdated packages during Online Mode (`pacman -Sy` + `-Su`). |
| `default_rtc_mode` | string | `"auto"` | Initial hardware clock mode: `"auto"`, `"localtime"`, or `"utc"`. |
| `default_windows_utc_registry` | bool | `false` | Default state for the experimental Windows `RealTimeIsUniversal` registry tweak when dual-booting (requires `chntpw`/`reged`). |
| `default_hidpi_autoscale` | bool | `true` | Enable HiDPI display auto-scaling by default. |
| `default_battery_guard` | bool | `false` | Enable battery charge-threshold udev rule by default. |
| `default_battery_limit` | integer | `80` | Default charge limit percentage (clamped to `50..100`). |
| `default_zram` | bool | `true` | Generate `/etc/systemd/zram-generator.conf` (`zstd` compression). |
| `zram_fraction` | float | `0.5` | Fraction of RAM for ZRAM: `min(ram * zram_fraction, 8192)` MiB. |
| `systuner_enabled` | bool | `true` | Enable `parch-systuner.service` if `/usr/bin/parch-systuner` exists in target. |
| `plymouth_enabled` | bool | `true` | Configure Plymouth splash screen and initramfs hook. |
| `plymouth_packages` | list[string] | `["plymouth", "parch-plymouth-waves"]` | Packages ensured when Plymouth or its theme is missing and Online Mode is active. The singular key `plymouth_package` is also accepted as an extra entry if non-empty. |
| `plymouth_theme` | string | `"parch-waves"` | Preferred theme directory under `/usr/share/plymouth/themes/`. Falls back to a name derived from `parch-plymouth-*` or `parch-waves`. |
| `keyring_packages` | list[string] | `["archlinux-keyring"]` | Keyring packages refreshed before `pacman -Su` during online updates. |
| `network_retries` | integer | `4` | Retry count for network `pacman` operations (clamped to `1..10`). |
| `pre_update_commands` | list[string] | `[]` | Shell commands run via `bash -lc` in chroot before `pacman -Sy` (best-effort). |

---

### `[partition]` — Storage, Filesystem & Btrfs Defaults

Controls defaults and limits on the Partition page and disk preparation backend.

| Key | Type | Default | Description |
| :--- | :--- | :--- | :--- |
| `default_mode` | string | `"erase"` | Initial mode: `"erase"`, `"alongside"`, `"refresh"`, or `"manual"`. |
| `default_filesystem` | string | `"btrfs"` | Initial root filesystem: `"btrfs"` or `"ext4"`. |
| `efi_size_mib` | integer | `512` | Size of newly created EFI System Partitions in MiB. |
| `default_swap_mode` | string | `"file"` | Initial swap mode: `"none"`, `"file"`, `"file-hibernate"`, `"partition"`, or `"partition-hibernate"`. |
| `default_use_lvm` | bool | `false` | Enable LVM2 by default in Erase Disk mode. |
| `default_vg_name` | string | `"vgparch"` | Default LVM Volume Group name. |
| `allow_software_raid` | bool | `true` | Allow both **mdadm** Software RAID and native **Btrfs RAID1** in Erase Disk mode. |
| `min_disk_gib` | float | `15.0` | Minimum allowed target disk capacity in GiB during validation. |
| `btrfs_subvolumes` | list[[mount, subvol]] | `[["/", "/@"], ["/home", "/@home"], ["/var/cache", "/@cache"], ["/var/log", "/@log"]]` | Subvolume mapping created and mounted on Btrfs root. `/@home` is skipped when a separate `/home` partition is chosen. |
| `btrfs_swap_subvolume` | [string, string] | `["/@swap", "/swap"]` | Swapfile subvolume added when swap mode is `file` or `file-hibernate`. Either `[subvol, mount]` (when the first starts with `/@`) or `[mount, subvol]` is accepted. |

---

### `[source]` — Live ISO Rootfs & Kernel Locations

Tells `parch-worker` where to find the live image and kernels to copy into the target system.

| Key | Type | Default | Description |
| :--- | :--- | :--- | :--- |
| `rootfs_candidates` | list[string] | `["/run/archiso/airootfs", "/run/archiso/sfs/airootfs/airootfs.img", "/run/archiso/bootmnt/arch/x86_64/airootfs.sfs", "/run/archiso/bootmnt/arch/x86_64/airootfs.erofs"]` | Candidate directory or SquashFS/EROFS image paths checked in order. |
| `bootmnt_dir` | string | `"/run/archiso/bootmnt"` | Mount point of the live boot medium containing `kernel_rel_paths`. |
| `kernel_rel_paths` | list[string] | `["arch/boot/x86_64/vmlinuz-linux", "arch/boot/x86_64/vmlinuz-linux-zen", "arch/boot/x86_64/vmlinuz-linux-lts"]` | Kernel paths relative to `bootmnt_dir` copied to `/boot/`. |

---

### `[bootloader]` — rEFInd & GRUB Configuration

Controls bootloader defaults, UI selector visibility, timeouts, and rEFInd config/theme deployment.

| Key | Type | Default | Description |
| :--- | :--- | :--- | :--- |
| `backend` | string | `"refind"` | Default bootloader on UEFI: `"refind"` or `"grub"`. Automatically forced to `"grub"` on Legacy BIOS. |
| `grub_mode` | string | `"auto"` | Validated by `--check-config` as `"auto"`, `"uefi"`, or `"bios"`. At runtime the firmware target always follows the host (UEFI vs Legacy BIOS). |
| `experimental_enabled` | bool | `true` | Must be `true` (along with `allow_user_selection`) for the bootloader selector to appear on UEFI. |
| `allowed_backends` | list[string] | `["refind", "grub"]` | Backends offered in the UI selector on UEFI. Unknown entries are ignored. |
| `allow_user_selection` | bool | `true` | Show the bootloader selector on the Parch Settings page on UEFI. |
| `grub_id` | string | `"Parch"` | EFI bootloader ID directory name (used for GRUB `--bootloader-id` and secondary ESP sync). |
| `timeout_seconds` | integer | `5` | Boot menu timeout in seconds. |
| `refind_conf_candidates` | list[string] | `["/etc/parch-installer/refind.conf", "/etc/refind.d/refind.conf", "/etc/refind.conf"]` | Source `refind.conf` paths checked (in target first, then live host) when deploying to `/boot/efi/EFI/refind/refind.conf`. |
| `refind_theme_dirs` | list[string] | `["/usr/share/refind/themes", "/etc/refind.d/themes"]` | Directories searched for `themes/<name>` folders referenced by the deployed `refind.conf`. |

> **Locking an ISO to GRUB:** Set **both** `backend = "grub"` and `allow_user_selection = false` (or `allowed_backends = ["grub"]`). Setting only `experimental_enabled = false` hides the selector on UEFI while keeping `backend` at its configured value.

---

### `[nvidia]` — NVIDIA Driver Policy

Controls NVIDIA driver installation and kernel/initramfs setup.

| Key | Type | Default | Description |
| :--- | :--- | :--- | :--- |
| `source` | string | `"auto"` | Policy: `"auto"`, `"open"`, `"nouveau"`, or `"none"`. |
| `open_packages` | list[string] | `["nvidia-open", "nvidia-utils", "lib32-nvidia-utils", "egl-wayland"]` | Packages installed for supported Turing+ GPUs when Online Mode is active and internet is connected. |
| `prime_packages` | list[string] | `["nvidia-prime"]` | Extra packages appended on hybrid GPU systems. |
| `kernel_params` | list[string] | `["nvidia_drm.modeset=1", "nvidia_drm.fbdev=1"]` | Kernel command-line parameters added when `nvidia-open` is installed. |
| `mkinitcpio_modules` | list[string] | `["nvidia", "nvidia_modeset", "nvidia_uvm", "nvidia_drm"]` | Modules added to `mkinitcpio.conf` when `nvidia-open` is installed. |
| `enable_power_services` | bool | `true` | Enable NVIDIA power management systemd services when applicable. |

Policy behavior:
- `"none"`: skips NVIDIA configuration entirely.
- `"nouveau"`: keeps the in-kernel `nouveau` driver.
- `"auto"` / `"open"`: on Turing+ GPUs (`device_id >= 0x1e00`), installs `open_packages` (plus `prime_packages` on hybrid setups) **only** when Online Mode is enabled and internet is connected; otherwise (or on pre-Turing legacy GPUs) stays safely on `nouveau`.

---

### `[packages]` — Post-Install Package Removal

Live-only packages uninstalled from the target system during Phase 5.

| Key | Type | Default | Description |
| :--- | :--- | :--- | :--- |
| `remove` | list[string] | `["parch-installer", "archinstall", "arch-install-scripts"]` | Removed via `pacman -Rns --noconfirm` inside the target chroot. |

Before removing these packages, the installer marks core storage, filesystem, bootloader, and system utilities as explicitly installed (`pacman -D --asexplicit`) so `-Rns` does not accidentally prune them as orphans. Note that the opposite (unselected) bootloader packages (`parch-grub`, `parch-grub-theme`, `grub` or `parch-refind`, `refind`) are removed separately during Phase 4 via `pacman -R --noconfirm` without `-ns`.

---

### `[cleanup]` — Post-Install File Cleanup & Hooks

Runs after package removal during Phase 5.

| Key | Type | Default | Description |
| :--- | :--- | :--- | :--- |
| `remove_files` | list[string] | Live archiso sudoers, autologin, `pacman-init`, `livecd-talk`, `etc-pacman.d-gnupg.mount`, `/root/.automated_script.sh`, `/root/.zlogin`, `archiso.conf`, `linux.preset.pacnew` | Target-relative paths deleted from the installed system. |
| `move_files` | list[[src, dst]] | `[]` | Pairs of target-relative paths moved inside the installed system. |
| `post_commands` | list[string] | `[]` | Shell commands run via `bash -lc "<cmd>"` inside the target chroot (best-effort). |

The session log (`/tmp/parch-installer.log`) is also copied to `/var/log/parch-installer.log` in the target system during live installs.

---

### `[plugins.<id>]` — Choice Plugins

Declarative single-choice pages referenced as `"choice:<id>"` in `[workflow].steps`. Full schema, execution order, and script plugin (`plugin:<id>`) instructions are documented in [PLUGINS.md](PLUGINS.md).

---

## Practical ISO Override Examples

### Rebrand an Edition & Lock to GRUB

```toml
# /etc/parch-installer/config.toml

[distro]
name = "Parch Linux"
edition = "Hyprland"
support_url = "https://forum.parchlinux.com/"

[bootloader]
backend = "grub"
allow_user_selection = false
timeout_seconds = 3

[locale]
default_timezone = "Asia/Tehran"
default_locale = "en_US.UTF-8"
```

### Add Extra Drop-In Rules Without Editing `config.toml`

```toml
# /etc/parch-installer/conf.d/30-storage-and-cleanup.toml

[partition]
default_filesystem = "btrfs"
efi_size_mib = 1024
default_swap_mode = "file-hibernate"

[packages]
remove_extra = ["archiso", "memtest86+"]

[cleanup]
remove_files_extra = ["/etc/motd.live"]
post_commands = ["echo 'Installed with custom ISO' > /etc/parch-edition"]
```

---

## Validating Configuration

Always validate your merged configuration and plugin manifests before building an ISO:

```bash
# Using the installed GUI or worker binary
parch-installer --check-config
parch-worker --check-config

# Testing an alternate directory before deploying to /etc/parch-installer
parch-worker --config-dir ./my-config --check-config

# Dry-run preview with the custom config
parch-installer --config-dir ./my-config --dry-run
```

`--check-config` verifies:
- Valid TOML syntax and table root for all loaded files.
- `[workflow].steps` is non-empty and contains only known core page IDs, defined `choice:<id>` tables, or valid `plugin:<id>` manifests (`plugin.toml`).
- `[bootloader].backend` is `"grub"` or `"refind"`.
- `[bootloader].grub_mode` is `"auto"`, `"uefi"`, or `"bios"`.
