use eyre::{bail, Context, Result};
use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use toml::Value;

pub const DEFAULT_SYSTEM_CONFIG_DIR: &str = "/etc/parch-installer";
pub const ENV_CONFIG_DIR: &str = "PARCH_INSTALLER_CONFIG_DIR";
const EMBEDDED_DEFAULTS_TOML: &str = include_str!("../data/defaults.toml");

#[derive(Debug, Clone)]
pub struct DistroBranding {
    pub name: String,
    pub edition: String,
    pub version: String,
    pub distro_label: String,
    pub logo_icon: String,
    pub logo_path: String,
    pub window_title: String,
    pub welcome_title: String,
    pub welcome_subtitle: String,
    pub finished_title: String,
    pub finished_subtitle: String,
    pub support_url: String,
    pub live_user: String,
}

pub fn resolve_config_dir(override_dir: Option<&Path>) -> PathBuf {
    if let Some(p) = override_dir {
        return p.to_path_buf();
    }
    if let Ok(val) = env::var(ENV_CONFIG_DIR) {
        if !val.trim().is_empty() {
            return PathBuf::from(val);
        }
    }
    PathBuf::from(DEFAULT_SYSTEM_CONFIG_DIR)
}

pub fn parse_toml_file(path: &Path) -> Result<Value> {
    let content = fs::read_to_string(path)
        .with_context(|| format!("Failed to read TOML config {}", path.display()))?;
    let val: Value = content
        .parse()
        .with_context(|| format!("Invalid TOML syntax in {}", path.display()))?;
    if !val.is_table() {
        bail!("Expected TOML table at root of {}", path.display());
    }
    Ok(val)
}

pub fn deep_merge_config(base: Value, override_val: Value) -> Value {
    let (Some(mut base_tbl), Some(ov_tbl)) = (base.as_table().cloned(), override_val.as_table())
    else {
        return override_val;
    };

    for (key, val) in ov_tbl {
        if let Some(target_key) = key
            .strip_suffix("_extra")
            .or_else(|| key.strip_suffix("_append"))
        {
            if let (Some(existing_arr), Some(add_arr)) = (
                base_tbl.get_mut(target_key).and_then(Value::as_array_mut),
                val.as_array(),
            ) {
                for item in add_arr {
                    if !existing_arr.contains(item) {
                        if target_key == "steps" {
                            let insert_pos = existing_arr
                                .iter()
                                .position(|v| {
                                    matches!(v.as_str(), Some("summary" | "install" | "finished"))
                                })
                                .unwrap_or(existing_arr.len());
                            existing_arr.insert(insert_pos, item.clone());
                        } else {
                            existing_arr.push(item.clone());
                        }
                    }
                }
                continue;
            }
        }
        if let Some(target_key) = key.strip_suffix("_remove") {
            if let (Some(existing_arr), Some(rem_arr)) = (
                base_tbl.get_mut(target_key).and_then(Value::as_array_mut),
                val.as_array(),
            ) {
                existing_arr.retain(|item| !rem_arr.contains(item));
                continue;
            }
        }

        match (base_tbl.get(key).cloned(), val.is_table()) {
            (Some(existing), true) if existing.is_table() => {
                base_tbl.insert(key.clone(), deep_merge_config(existing, val.clone()));
            }
            _ => {
                base_tbl.insert(key.clone(), val.clone());
            }
        }
    }

    Value::Table(base_tbl)
}

pub fn load_config(config_dir: Option<&Path>) -> Result<Value> {
    let defaults_file = Path::new("/usr/share/parch-installer/defaults.toml");
    let base_raw = if defaults_file.is_file() {
        parse_toml_file(defaults_file)?
    } else {
        EMBEDDED_DEFAULTS_TOML
            .parse::<Value>()
            .context("Failed to parse embedded defaults.toml")?
    };

    let mut merged = base_raw;
    let ext_dir = resolve_config_dir(config_dir);

    let main_override = ext_dir.join("config.toml");
    if main_override.is_file() {
        merged = deep_merge_config(merged, parse_toml_file(&main_override)?);
    }

    let conf_d = ext_dir.join("conf.d");
    if conf_d.is_dir() {
        let mut drop_ins: Vec<PathBuf> = fs::read_dir(&conf_d)?
            .filter_map(|e| e.ok().map(|de| de.path()))
            .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("toml"))
            .collect();
        drop_ins.sort();
        for p in drop_ins {
            merged = deep_merge_config(merged, parse_toml_file(&p)?);
        }
    }

    Ok(merged)
}

fn format_distro_template(template: &str, vars: &HashMap<&str, &str>) -> String {
    let mut rendered = template.to_string();
    for (k, v) in vars {
        rendered = rendered.replace(&format!("{{{k}}}"), v);
    }
    rendered.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn get_str<'a>(cfg: &'a Value, section: &str, key: &str, default: &'a str) -> &'a str {
    cfg.get(section)
        .and_then(|s| s.get(key))
        .and_then(Value::as_str)
        .unwrap_or(default)
}

pub fn get_bool(cfg: &Value, section: &str, key: &str, default: bool) -> bool {
    cfg.get(section)
        .and_then(|s| s.get(key))
        .and_then(Value::as_bool)
        .unwrap_or(default)
}

pub fn get_f64(cfg: &Value, section: &str, key: &str, default: f64) -> f64 {
    cfg.get(section)
        .and_then(|s| s.get(key))
        .and_then(|v| v.as_float().or_else(|| v.as_integer().map(|i| i as f64)))
        .unwrap_or(default)
}

pub fn get_u64(cfg: &Value, section: &str, key: &str, default: u64) -> u64 {
    cfg.get(section)
        .and_then(|s| s.get(key))
        .and_then(Value::as_integer)
        .map(|i| i.max(0) as u64)
        .unwrap_or(default)
}

pub fn get_str_list(cfg: &Value, section: &str, key: &str) -> Vec<String> {
    cfg.get(section)
        .and_then(|s| s.get(key))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default()
}

pub fn resolve_distro_branding(cfg: &Value) -> DistroBranding {
    let name = get_str(cfg, "distro", "name", "Parch Linux")
        .trim()
        .to_string();
    let edition = get_str(cfg, "distro", "edition", "").trim().to_string();
    let version = get_str(cfg, "distro", "version", "rolling")
        .trim()
        .to_string();
    let distro_label = if edition.is_empty() {
        if name.is_empty() {
            "Parch Linux".to_string()
        } else {
            name.clone()
        }
    } else {
        format!("{name} {edition}").trim().to_string()
    };

    let mut vars = HashMap::new();
    vars.insert("name", name.as_str());
    vars.insert("edition", edition.as_str());
    vars.insert("version", version.as_str());
    vars.insert("distro_label", distro_label.as_str());

    DistroBranding {
        name: name.clone(),
        edition: edition.clone(),
        version: version.clone(),
        distro_label: distro_label.clone(),
        logo_icon: get_str(cfg, "distro", "logo_icon", "org.parchlinux.Installer").to_string(),
        logo_path: get_str(cfg, "distro", "logo_path", "").to_string(),
        window_title: format_distro_template(
            get_str(cfg, "distro", "window_title", "{distro_label} Installer"),
            &vars,
        ),
        welcome_title: format_distro_template(
            get_str(
                cfg,
                "distro",
                "welcome_title",
                "Welcome to {distro_label} installation",
            ),
            &vars,
        ),
        welcome_subtitle: format_distro_template(
            get_str(
                cfg,
                "distro",
                "welcome_subtitle",
                "Follow the guided steps to install {distro_label} on your system.",
            ),
            &vars,
        ),
        finished_title: format_distro_template(
            get_str(
                cfg,
                "distro",
                "finished_title",
                "{distro_label} installation complete!",
            ),
            &vars,
        ),
        finished_subtitle: format_distro_template(
            get_str(
                cfg,
                "distro",
                "finished_subtitle",
                "You can now restart your computer and boot into {distro_label}.",
            ),
            &vars,
        ),
        support_url: get_str(
            cfg,
            "distro",
            "support_url",
            "https://forum.parchlinux.com/",
        )
        .to_string(),
        live_user: get_str(cfg, "distro", "live_user", "liveuser").to_string(),
    }
}

pub fn validate_config(config_dir: Option<&Path>) -> Result<Vec<String>> {
    let cfg = load_config(config_dir)?;
    let mut notes = Vec::new();
    let ext_dir = resolve_config_dir(config_dir);

    let steps = get_str_list(&cfg, "workflow", "steps");
    if steps.is_empty() {
        bail!("[workflow].steps cannot be empty");
    }
    let valid_core = [
        "welcome",
        "locale",
        "keyboard",
        "parch_settings",
        "partition",
        "users",
        "summary",
        "install",
        "finished",
    ];
    for step in &steps {
        if valid_core.contains(&step.as_str()) {
            continue;
        }
        if let Some(pid) = step.strip_prefix("choice:") {
            if cfg
                .get("plugins")
                .and_then(|p| p.get(pid))
                .and_then(Value::as_table)
                .is_none()
            {
                bail!("Workflow references 'choice:{pid}', but [plugins.{pid}] is missing");
            }
            notes.push(format!("Verified choice plugin: {pid}"));
        } else if let Some(pid) = step.strip_prefix("plugin:") {
            let p1 = ext_dir.join("plugins").join(pid).join("plugin.toml");
            let p2 = Path::new("/usr/share/parch-installer/plugins")
                .join(pid)
                .join("plugin.toml");
            let chosen = if p1.is_file() {
                p1
            } else if p2.is_file() {
                p2
            } else {
                bail!("Workflow references 'plugin:{pid}', but plugin.toml was not found");
            };
            parse_toml_file(&chosen)?;
            notes.push(format!(
                "Verified script plugin manifest: {}",
                chosen.display()
            ));
        } else {
            bail!("Unknown workflow step identifier: '{step}'");
        }
    }

    let backend = get_str(&cfg, "bootloader", "backend", "refind");
    if !matches!(backend, "grub" | "refind") {
        bail!("Unsupported [bootloader].backend '{backend}' (expected 'grub' or 'refind')");
    }
    let grub_mode = get_str(&cfg, "bootloader", "grub_mode", "auto");
    if !matches!(grub_mode, "auto" | "uefi" | "bios") {
        bail!(
            "Unsupported [bootloader].grub_mode '{grub_mode}' (expected 'auto', 'uefi', or 'bios')"
        );
    }
    notes.push(format!(
        "Config valid ({}): {} step(s), bootloader={backend}",
        resolve_distro_branding(&cfg).distro_label,
        steps.len()
    ));
    Ok(notes)
}
