# Writing Plugins for `parch-installer`

`parch-installer` supports two types of workflow plugins that can be inserted anywhere in `[workflow].steps` (in `/etc/parch-installer/config.toml` or `/etc/parch-installer/conf.d/*.toml`):

1. **Choice plugins (`choice:<id>`)**: Declarative single-choice pages defined entirely in TOML. No scripts required.
2. **Script plugins (`plugin:<id>`)**: Full custom form pages backed by a directory containing `plugin.toml` plus optional `validate.sh` and `apply.sh` Bash hooks.

Both plugin types execute during **Phase 2** of the installation pipeline (`Synchronizing repositories, updates, and applying plugins`), right after `run_online_updates` and before locale/account/network/NVIDIA configuration.

---

## Registering a Plugin in the Workflow

Core page IDs are:

```toml
[workflow]
steps = [
  "welcome",
  "locale",
  "keyboard",
  "parch_settings",
  "partition",
  "users",
  "summary",
  "install",
  "finished",
]
```

Insert your plugin step wherever you want it to appear in the wizard (typically before `summary`):

```toml
[workflow]
steps = [
  "welcome",
  "locale",
  "keyboard",
  "parch_settings",
  "choice:desktop_profile",
  "plugin:post_extras",
  "partition",
  "users",
  "summary",
  "install",
  "finished",
]
```

---

## 1. Choice Plugins (`choice:<id>`)

Choice plugins are defined directly under `[plugins.<id>]` in `/etc/parch-installer/config.toml` or `/etc/parch-installer/conf.d/*.toml`.

### TOML Schema

| Field | Type | Required | Description |
| :--- | :--- | :--- | :--- |
| `step_title` | string | No | Title shown in the step list (defaults to `<id>` with `_` replaced by spaces). |
| `headline` | string | No | Page headline (defaults to `step_title`). |
| `subtitle` | string | No | Optional explanatory text under the headline. |
| `banner_image` | string | No | Optional absolute path to a banner image file. |
| `banner_alt` | string | No | Alt text for the banner image. |
| `default` | string | No | Default option `id` (defaults to the first option's `id`). |
| `options` | array | Yes | List of `[[plugins.<id>.options]]` entries. |

Each option under `[[plugins.<id>.options]]` supports:

| Field | Type | Required | Description |
| :--- | :--- | :--- | :--- |
| `id` | string | Yes | Unique option identifier. Entries with an empty `id` are ignored. |
| `title` | string | Yes | Label shown to the user. |
| `description` | string | No | Short description under the option title. |
| `image` | string | No | Optional absolute path to a preview image. |
| `image_alt` | string | No | Alt text for the preview image. |
| `requires_online` | bool | No | Marks the option as requiring Online Mode. |
| `packages_install` | list[string] | No | Packages installed via `pacman -S --noconfirm --needed` when Online Mode is active **and** internet is connected. |
| `packages_remove` | list[string] | No | Packages removed via `pacman -Rns --noconfirm` inside the target chroot. |
| `remove_files` | list[string] | No | Target-relative paths to remove from the installed system. Supports `{username}`. |
| `move_files` | list[[src, dst]] | No | Pairs of target-relative paths to move inside the installed system. Supports `{username}`. |
| `enable_services` | list[string] | No | Systemd units enabled with `systemctl enable <unit>` in chroot. |
| `disable_services` | list[string] | No | Systemd units disabled with `systemctl disable <unit>` in chroot. |
| `post_commands` | list[string] | No | Shell commands executed via `bash -lc "<cmd>"` inside the target chroot. Supports `{username}`. |

### Example Choice Plugin

```toml
# /etc/parch-installer/conf.d/50-browser-choice.toml

[plugins.browser]
step_title = "Web Browser"
headline = "Choose your default browser"
subtitle = "Extra packages are installed only when Online Mode is enabled."
default = "firefox"

[[plugins.browser.options]]
id = "firefox"
title = "Firefox"
description = "Open-source browser from Mozilla."
requires_online = true
packages_install = ["firefox"]

[[plugins.browser.options]]
id = "none"
title = "Install none"
description = "Skip installing a browser."
packages_remove = ["firefox"]
post_commands = [
  "echo 'No browser selected by {username}' >> /etc/parch-browser-note"
]
```

### Choice Plugin Execution Order

When the installer applies a selected choice option, it runs steps in this exact order:

1. `packages_install` (only if `online_mode && internet_connected`; automatically ensures target pacman keyring is initialized and runs `pacman -Sy` if `get_latest_packages` is false).
2. `packages_remove` (best-effort; errors do not abort installation).
3. `remove_files` (with `{username}` expanded).
4. `move_files` (with `{username}` expanded).
5. `enable_services` (best-effort).
6. `disable_services` (best-effort).
7. `post_commands` (each run via `bash -lc` in chroot with `{username}` expanded; best-effort).

---

## 2. Script Plugins (`plugin:<id>`)

Script plugins are discovered from the following directories, in priority order:

1. `<config_dir>/plugins/<id>/` (by default `/etc/parch-installer/plugins/<id>/`, or overridden via `--config-dir` / `PARCH_INSTALLER_CONFIG_DIR`)
2. `/usr/share/parch-installer/plugins/<id>/`

The first directory containing `plugin.toml` wins.

### Directory Layout

```text
/etc/parch-installer/plugins/post_extras/
├── plugin.toml      # Required manifest and UI field definitions
├── validate.sh      # Optional validation hook (runs before advancing from the page)
├── apply.sh         # Optional install hook (runs during Phase 2)
└── assets/          # Optional images referenced by relative paths
    └── preview.png
```

Asset paths (`banner_image` and field option `image`) can be either absolute paths or paths relative to the plugin directory.

### `plugin.toml` Schema

```toml
id = "post_extras"
step_title = "Extras"
headline = "Optional Extras"
subtitle = "Select additional tools and settings for your new system."
banner_image = "assets/banner.png"
banner_alt = "Extras banner"
supports_dry_run = false

[[fields]]
id = "shell"
type = "radio"
title = "Default Shell"
subtitle = "Choose which shell to configure."
default = "zsh"
show_preview = true

[[fields.options]]
id = "zsh"
title = "Zsh"
description = "Interactive shell with completion."
image = "assets/zsh.png"
requires_online = false

[[fields.options]]
id = "fish"
title = "Fish"
description = "User-friendly shell."
requires_online = true

[[fields]]
id = "enable_ssh"
type = "switch"
title = "Enable SSH server"
subtitle = "Enables sshd on boot."
default = false

[[fields]]
id = "mirror_note"
type = "entry"
title = "Custom note"
placeholder = "Optional text written to /etc/parch-note"
default = ""
```

#### Manifest Fields

| Field | Type | Required | Description |
| :--- | :--- | :--- | :--- |
| `id` | string | Yes | Plugin identifier. |
| `step_title` | string | Yes | Title shown in the installer step list. |
| `headline` | string | Yes | Page headline. |
| `subtitle` | string | No | Optional subtitle text. |
| `banner_image` | string | No | Absolute or plugin-relative path to a banner image. |
| `banner_alt` | string | No | Alt text for the banner image. |
| `supports_dry_run` | bool | No | Accepted for backward compatibility, but ignored: in `--dry-run` mode **no** script plugin hooks (`validate.sh` or `apply.sh`) are executed, regardless of this value. |
| `fields` | array | No | List of `[[fields]]` UI controls. |

#### Supported Field Types (`fields[].type`)

- `radio`: Radio button group with `options`.
- `dropdown`: Drop-down selector with `options`.
- `switch`: Boolean toggle (`true` / `false`).
- `entry`: Single-line text input (supports `placeholder`).

Common field properties: `id`, `type`, `title`, `subtitle`, `placeholder`, `show_preview`, `default`, `options`.

---

## Hook Script Contracts

Both hooks are invoked with `bash <script>` and receive the user's answers as a JSON object on **stdin** (keyed by field `id`).

### `validate.sh`

Runs when the user tries to leave the plugin page in a real installation.

- **Dry-run:** `validate.sh` is never executed in `--dry-run` mode (even when `supports_dry_run = true`); validation is skipped and a skip message is logged.
- **Stdin:** JSON object of field answers, e.g. `{"shell":"zsh","enable_ssh":false,"mirror_note":""}`.
- **Environment variables:**
  - `PARCH_PLUGIN_DIR`: absolute path to the plugin directory.
  - `PARCH_ONLINE_MODE`: `"1"` if Online Mode is active, otherwise `"0"`.
  - `PARCH_DRY_RUN`: `"1"` if running with `--dry-run`, otherwise `"0"`.
- **Exit code:**
  - `0`: valid; installer proceeds.
  - Non-zero: rejected; the **first line** of `stderr` (or `stdout` if `stderr` is empty) is shown to the user as the validation error.

#### Example `validate.sh`

```bash
#!/usr/bin/env bash
set -euo pipefail

payload="$(cat)"
if [[ "${PARCH_ONLINE_MODE}" == "0" ]]; then
  if echo "${payload}" | grep -q '"shell":"fish"'; then
    echo "Fish requires Online Mode to be enabled." >&2
    exit 1
  fi
fi
```

### `apply.sh`

Runs during Phase 2 of installation after `run_online_updates`.

- **Stdin:** JSON object of field answers for this plugin.
- **Environment variables:**
  - `PARCH_TARGET_ROOT`: mount path of the target system (typically `/mnt/parch-install`).
  - `PARCH_PLUGIN_DIR`: absolute path to the plugin directory.
  - `PARCH_USERNAME`: username entered on the Users page.
  - `PARCH_HOSTNAME`: hostname entered on the Users page.
  - `PARCH_TIMEZONE`: selected timezone (e.g. `UTC`, `Asia/Tehran`).
  - `PARCH_ONLINE_MODE`: `"1"` if `online_mode && internet_connected`, otherwise `"0"`.
  - `PARCH_BIOS_MODE`: `"uefi"` or `"bios"`.
  - `PARCH_DRY_RUN`: `"1"` in dry-run mode, otherwise `"0"`.
- **Stdout / Stderr:** Every line is streamed into the installer log.
- **Exit code:** Non-zero aborts the installation with an error showing the plugin ID and exit code.
- **Dry-run:** In `--dry-run` mode `apply.sh` is never executed, even when `supports_dry_run = true` in `plugin.toml`. The installer only writes a dry-run skip message to the log; `PARCH_DRY_RUN=1` is provided for reference only because script hooks are not run in dry-run.

#### Example `apply.sh`

```bash
#!/usr/bin/env bash
set -euo pipefail

payload="$(cat)"
note="$(python3 -c 'import json,sys; print(json.load(sys.stdin).get("mirror_note",""))' <<< "${payload}")"
enable_ssh="$(python3 -c 'import json,sys; print("1" if json.load(sys.stdin).get("enable_ssh") else "0")' <<< "${payload}")"

if [[ "${PARCH_DRY_RUN}" == "1" ]]; then
  echo "[dry-run] Would configure extras for ${PARCH_USERNAME} (ssh=${enable_ssh})"
  exit 0
fi

if [[ -n "${note}" ]]; then
  printf '%s\n' "${note}" > "${PARCH_TARGET_ROOT}/etc/parch-note"
fi

if [[ "${enable_ssh}" == "1" ]]; then
  arch-chroot "${PARCH_TARGET_ROOT}" systemctl enable sshd
fi
```

---

## Testing Your Plugin

1. Validate configuration and plugin manifests:

   ```bash
   parch-installer --check-config
   # or with a custom config directory:
   parch-installer --config-dir /path/to/test-config --check-config
   ```

2. Run the full UI in safe dry-run mode (no disks are modified and plugin scripts are not executed; declarative choice-plugin actions are only simulated/logged):

   ```bash
   parch-installer --config-dir /path/to/test-config --dry-run
   ```

3. Run the worker directly against a saved JSON request:

   ```bash
   parch-worker --config-dir /path/to/test-config --plan request.json --dry-run
   ```
