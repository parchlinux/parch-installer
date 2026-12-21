use eyre::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use toml::Value;

use crate::config::{get_str_list, resolve_config_dir};

pub const SYSTEM_PLUGIN_DIR: &str = "/usr/share/parch-installer/plugins";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChoiceOption {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub image: String,
    #[serde(default)]
    pub image_alt: String,
    #[serde(default)]
    pub requires_online: bool,
    #[serde(default)]
    pub packages_install: Vec<String>,
    #[serde(default)]
    pub packages_remove: Vec<String>,
    #[serde(default)]
    pub remove_files: Vec<String>,
    #[serde(default)]
    pub move_files: Vec<[String; 2]>,
    #[serde(default)]
    pub enable_services: Vec<String>,
    #[serde(default)]
    pub disable_services: Vec<String>,
    #[serde(default)]
    pub post_commands: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct ChoicePluginSpec {
    pub plugin_id: String,
    pub step_title: String,
    pub headline: String,
    pub subtitle: String,
    pub banner_image: String,
    pub banner_alt: String,
    pub default_option: String,
    pub options: Vec<ChoiceOption>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ScriptFieldOption {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub image: String,
    #[serde(default)]
    pub requires_online: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ScriptFieldSpec {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String, // radio | dropdown | switch | entry
    pub title: String,
    #[serde(default)]
    pub subtitle: String,
    #[serde(default)]
    pub placeholder: String,
    #[serde(default)]
    pub show_preview: bool,
    #[serde(default)]
    pub default: Option<Value>,
    #[serde(default)]
    pub options: Vec<ScriptFieldOption>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ScriptPluginManifest {
    pub id: String,
    pub step_title: String,
    pub headline: String,
    #[serde(default)]
    pub subtitle: String,
    #[serde(default)]
    pub banner_image: String,
    #[serde(default)]
    pub banner_alt: String,
    #[serde(default)]
    pub supports_dry_run: bool,
    #[serde(default)]
    pub fields: Vec<ScriptFieldSpec>,
}

#[derive(Debug, Clone)]
pub struct LoadedScriptPlugin {
    pub manifest: ScriptPluginManifest,
    pub plugin_dir: PathBuf,
    pub validate_script: Option<PathBuf>,
    pub apply_script: Option<PathBuf>,
}

pub fn is_valid_plugin_id(plugin_id: &str) -> bool {
    !plugin_id.is_empty()
        && !plugin_id.starts_with('-')
        && plugin_id != "."
        && plugin_id != ".."
        && plugin_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

pub fn resolve_asset_path(raw: &str, base_dir: Option<&Path>) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let p = Path::new(trimmed);
    if p.is_absolute() {
        return p.is_file().then(|| p.to_path_buf());
    }
    if let Some(dir) = base_dir {
        let joined = dir.join(p);
        if joined.is_file() {
            let can_dir = fs::canonicalize(dir).ok()?;
            let can_joined = fs::canonicalize(&joined).ok()?;
            if can_joined.starts_with(&can_dir) {
                return Some(can_joined);
            }
        }
    }
    None
}

pub fn load_choice_plugin(plugin_id: &str, cfg: &Value) -> Option<ChoicePluginSpec> {
    let raw = cfg.get("plugins")?.get(plugin_id)?.as_table()?;
    let mut options = Vec::new();
    if let Some(opts) = raw.get("options").and_then(Value::as_array) {
        for item in opts {
            if let Ok(opt) = item.clone().try_into::<ChoiceOption>() {
                if !opt.id.is_empty() {
                    options.push(opt);
                }
            }
        }
    }
    let default_option = raw
        .get("default")
        .and_then(Value::as_str)
        .map(str::to_string)
        .filter(|s| !s.is_empty())
        .or_else(|| options.first().map(|o| o.id.clone()))
        .unwrap_or_default();

    let title_fallback = plugin_id.replace('_', " ");
    let step_title = raw
        .get("step_title")
        .and_then(Value::as_str)
        .unwrap_or(&title_fallback)
        .to_string();
    let headline = raw
        .get("headline")
        .and_then(Value::as_str)
        .unwrap_or(&step_title)
        .to_string();

    Some(ChoicePluginSpec {
        plugin_id: plugin_id.to_string(),
        step_title,
        headline,
        subtitle: raw
            .get("subtitle")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        banner_image: raw
            .get("banner_image")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        banner_alt: raw
            .get("banner_alt")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        default_option,
        options,
    })
}

pub fn discover_plugin_search_dirs(config_dir: Option<&Path>) -> Vec<PathBuf> {
    let ext = resolve_config_dir(config_dir).join("plugins");
    let sys = PathBuf::from(SYSTEM_PLUGIN_DIR);
    [ext, sys].into_iter().filter(|d| d.is_dir()).collect()
}

pub fn load_script_plugin(
    plugin_id: &str,
    config_dir: Option<&Path>,
) -> Result<Option<LoadedScriptPlugin>> {
    if !is_valid_plugin_id(plugin_id) {
        bail!("Invalid plugin ID '{plugin_id}': must be a single safe identifier without path separators.");
    }
    for root in discover_plugin_search_dirs(config_dir) {
        let plugin_dir = root.join(plugin_id);
        let manifest_path = plugin_dir.join("plugin.toml");
        if !manifest_path.is_file() {
            continue;
        }
        let can_root = fs::canonicalize(&root)
            .with_context(|| format!("Failed to resolve plugin root {}", root.display()))?;
        let can_dir = fs::canonicalize(&plugin_dir)
            .with_context(|| format!("Failed to resolve plugin dir {}", plugin_dir.display()))?;
        if !can_dir.starts_with(&can_root) {
            bail!(
                "Plugin '{plugin_id}' escapes plugin directory {}",
                root.display()
            );
        }
        let text = fs::read_to_string(&manifest_path)
            .with_context(|| format!("Failed to read {}", manifest_path.display()))?;
        let manifest: ScriptPluginManifest = toml::from_str(&text)
            .with_context(|| format!("Invalid plugin manifest {}", manifest_path.display()))?;
        if manifest.id != plugin_id {
            bail!(
                "Plugin manifest id '{}' in {} does not match workflow id '{plugin_id}'.",
                manifest.id,
                manifest_path.display()
            );
        }
        let val_p = can_dir.join("validate.sh");
        let app_p = can_dir.join("apply.sh");
        return Ok(Some(LoadedScriptPlugin {
            manifest,
            validate_script: val_p.is_file().then_some(val_p),
            apply_script: app_p.is_file().then_some(app_p),
            plugin_dir: can_dir,
        }));
    }
    Ok(None)
}

pub fn resolve_workflow_plugins(
    cfg: &Value,
    config_dir: Option<&Path>,
) -> Result<(
    BTreeMap<String, ChoicePluginSpec>,
    BTreeMap<String, LoadedScriptPlugin>,
)> {
    let mut choices = BTreeMap::new();
    let mut scripts = BTreeMap::new();

    for step in get_str_list(cfg, "workflow", "steps") {
        if let Some(pid) = step.strip_prefix("choice:") {
            if let Some(spec) = load_choice_plugin(pid, cfg) {
                choices.insert(pid.to_string(), spec);
            }
        } else if let Some(pid) = step.strip_prefix("plugin:") {
            if let Some(loaded) = load_script_plugin(pid, config_dir)? {
                scripts.insert(pid.to_string(), loaded);
            }
        }
    }
    Ok((choices, scripts))
}

pub fn run_plugin_validate(
    plugin: &LoadedScriptPlugin,
    answer: &BTreeMap<String, JsonValue>,
    online_mode: bool,
    dry_run: bool,
) -> Result<()> {
    let Some(script) = &plugin.validate_script else {
        return Ok(());
    };
    if dry_run {
        // Script plugin hooks are arbitrary user code; never execute them in dry-run,
        // even when the manifest still carries the legacy `supports_dry_run = true` flag.
        tracing::info!(
            plugin = %plugin.manifest.id,
            script = %script.display(),
            "skipping script plugin validation hook in dry-run mode"
        );
        return Ok(());
    }
    let mut child = Command::new("bash")
        .arg(script)
        .env("PARCH_PLUGIN_DIR", &plugin.plugin_dir)
        .env("PARCH_ONLINE_MODE", if online_mode { "1" } else { "0" })
        .env("PARCH_DRY_RUN", if dry_run { "1" } else { "0" })
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("Failed to spawn {}", script.display()))?;

    if let Some(mut stdin) = child.stdin.take() {
        let payload = serde_json::to_string(answer)?;
        if let Err(e) = stdin.write_all(payload.as_bytes()) {
            if e.kind() != std::io::ErrorKind::BrokenPipe {
                return Err(e.into());
            }
        }
    }
    let output = child.wait_with_output()?;
    if output.status.success() {
        return Ok(());
    }
    let err_msg = String::from_utf8_lossy(&output.stderr).trim().to_string();
    let out_msg = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let first_line = if !err_msg.is_empty() {
        err_msg
            .lines()
            .next()
            .unwrap_or("Validation failed")
            .to_string()
    } else if !out_msg.is_empty() {
        out_msg
            .lines()
            .next()
            .unwrap_or("Validation failed")
            .to_string()
    } else {
        format!(
            "Plugin '{}' validation rejected input.",
            plugin.manifest.step_title
        )
    };
    bail!("{first_line}");
}
