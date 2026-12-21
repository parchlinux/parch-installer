use serde_json::Value as JsonValue;
use std::collections::BTreeMap;
use std::path::Path;

use super::run_cmd_stdout;
use crate::model::{LvmLvInfo, LvmPvInfo, LvmVgInfo};

const LVM_READONLY_CONFIG: &str = "global{metadata_read_only=1}";

fn push_lvm_readonly_args(args: &mut Vec<&str>, read_only: bool) {
    if read_only {
        args.extend(["--readonly", "--nolocking", "--config", LVM_READONLY_CONFIG]);
    }
}

fn blkid_tag_value(tag: &str, path: &str, read_only: bool) -> String {
    let mut args = vec!["-s", tag, "-o", "value"];
    if read_only {
        args.extend(["-c", "/dev/null"]);
    }
    args.push(path);
    run_cmd_stdout("blkid", &args)
}

fn parse_bytes_field(val: Option<&JsonValue>) -> u64 {
    match val {
        Some(JsonValue::Number(n)) => n.as_u64().unwrap_or(0),
        Some(JsonValue::String(s)) => s
            .trim()
            .trim_end_matches('B')
            .trim()
            .parse::<u64>()
            .unwrap_or(0),
        _ => 0,
    }
}

pub fn probe_lvm() -> (Vec<LvmPvInfo>, Vec<LvmVgInfo>, Vec<LvmLvInfo>) {
    probe_lvm_with_mode(false)
}

/// LVM metadata reporting probe. In read-only mode every reporter command is
/// invoked with lvm2's `--readonly`, `--nolocking`, and metadata read-only
/// config so it cannot update metadata, take locks, or activate volumes.
pub(crate) fn probe_lvm_with_mode(
    read_only: bool,
) -> (Vec<LvmPvInfo>, Vec<LvmVgInfo>, Vec<LvmLvInfo>) {
    let mut pvs = Vec::new();
    let mut vgs = Vec::new();
    let mut lvs = Vec::new();

    if !nix::unistd::geteuid().is_root() {
        return (pvs, vgs, lvs);
    }

    let mut pv_args = vec![
        "--reportformat",
        "json",
        "--units",
        "b",
        "--nosuffix",
        "-o",
        "pv_name,vg_name,pv_size,pv_free",
    ];
    push_lvm_readonly_args(&mut pv_args, read_only);
    let pv_out = run_cmd_stdout("pvs", &pv_args);
    let mut pvs_by_vg: BTreeMap<String, Vec<String>> = BTreeMap::new();
    if let Ok(parsed) = serde_json::from_str::<JsonValue>(&pv_out) {
        if let Some(reports) = parsed.get("report").and_then(JsonValue::as_array) {
            for rep in reports {
                if let Some(rows) = rep.get("pv").and_then(JsonValue::as_array) {
                    for row in rows {
                        let path = row
                            .get("pv_name")
                            .and_then(JsonValue::as_str)
                            .unwrap_or("")
                            .to_string();
                        if path.is_empty() {
                            continue;
                        }
                        let vg_name = row
                            .get("vg_name")
                            .and_then(JsonValue::as_str)
                            .unwrap_or("")
                            .to_string();
                        if !vg_name.is_empty() {
                            pvs_by_vg
                                .entry(vg_name.clone())
                                .or_default()
                                .push(path.clone());
                        }
                        pvs.push(LvmPvInfo {
                            path,
                            vg_name,
                            size_bytes: parse_bytes_field(row.get("pv_size")),
                            free_bytes: parse_bytes_field(row.get("pv_free")),
                        });
                    }
                }
            }
        }
    }

    let mut vg_args = vec![
        "--reportformat",
        "json",
        "--units",
        "b",
        "--nosuffix",
        "-o",
        "vg_name,vg_size,vg_free",
    ];
    push_lvm_readonly_args(&mut vg_args, read_only);
    let vg_out = run_cmd_stdout("vgs", &vg_args);
    if let Ok(parsed) = serde_json::from_str::<JsonValue>(&vg_out) {
        if let Some(reports) = parsed.get("report").and_then(JsonValue::as_array) {
            for rep in reports {
                if let Some(rows) = rep.get("vg").and_then(JsonValue::as_array) {
                    for row in rows {
                        let name = row
                            .get("vg_name")
                            .and_then(JsonValue::as_str)
                            .unwrap_or("")
                            .to_string();
                        if name.is_empty() {
                            continue;
                        }
                        let mut vg_pvs = pvs_by_vg.remove(&name).unwrap_or_default();
                        vg_pvs.sort();
                        vgs.push(LvmVgInfo {
                            name,
                            size_bytes: parse_bytes_field(row.get("vg_size")),
                            free_bytes: parse_bytes_field(row.get("vg_free")),
                            pvs: vg_pvs,
                        });
                    }
                }
            }
        }
    }

    let mut lv_args = vec![
        "--reportformat",
        "json",
        "--units",
        "b",
        "--nosuffix",
        "-o",
        "lv_path,vg_name,lv_name,lv_size",
    ];
    push_lvm_readonly_args(&mut lv_args, read_only);
    let lv_out = run_cmd_stdout("lvs", &lv_args);
    if let Ok(parsed) = serde_json::from_str::<JsonValue>(&lv_out) {
        if let Some(reports) = parsed.get("report").and_then(JsonValue::as_array) {
            for rep in reports {
                if let Some(rows) = rep.get("lv").and_then(JsonValue::as_array) {
                    for row in rows {
                        let vg_name = row
                            .get("vg_name")
                            .and_then(JsonValue::as_str)
                            .unwrap_or("")
                            .to_string();
                        let name = row
                            .get("lv_name")
                            .and_then(JsonValue::as_str)
                            .unwrap_or("")
                            .to_string();
                        let path = row
                            .get("lv_path")
                            .and_then(JsonValue::as_str)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string)
                            .unwrap_or_else(|| format!("/dev/{vg_name}/{name}"));
                        if vg_name.is_empty() || name.is_empty() {
                            continue;
                        }
                        if !Path::new(&path).exists() {
                            continue;
                        }
                        let fs_type = blkid_tag_value("TYPE", &path, read_only);
                        let label = blkid_tag_value("LABEL", &path, read_only);
                        let uuid = blkid_tag_value("UUID", &path, read_only);
                        let mountpoint = run_cmd_stdout(
                            "findmnt",
                            &["-n", "--first-only", "-o", "TARGET", &path],
                        );
                        lvs.push(LvmLvInfo {
                            path,
                            vg_name,
                            name,
                            size_bytes: parse_bytes_field(row.get("lv_size")),
                            fs_type,
                            label,
                            mountpoint,
                            uuid,
                        });
                    }
                }
            }
        }
    }

    pvs.sort_by(|a, b| a.path.cmp(&b.path));
    vgs.sort_by(|a, b| a.name.cmp(&b.name));
    lvs.sort_by(|a, b| a.path.cmp(&b.path));
    (pvs, vgs, lvs)
}
