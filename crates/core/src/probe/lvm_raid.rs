use serde_json::Value as JsonValue;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use super::run_cmd_stdout;
use crate::model::{LvmLvInfo, LvmPvInfo, LvmVgInfo, RaidArrayInfo};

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

pub fn probe_raid_arrays() -> Vec<RaidArrayInfo> {
    let out = run_cmd_stdout(
        "lsblk",
        &[
            "-b",
            "-J",
            "-o",
            "NAME,PATH,TYPE,SIZE,FSTYPE,LABEL,MOUNTPOINT,UUID",
        ],
    );
    if out.is_empty() {
        return Vec::new();
    }
    let Ok(parsed) = serde_json::from_str::<JsonValue>(&out) else {
        return Vec::new();
    };
    let Some(devices) = parsed.get("blockdevices").and_then(JsonValue::as_array) else {
        return Vec::new();
    };

    let mut seen = BTreeSet::new();
    let mut arrays = Vec::new();
    let mut stack: Vec<&JsonValue> = devices.iter().collect();

    while let Some(dev) = stack.pop() {
        if let Some(children) = dev.get("children").and_then(JsonValue::as_array) {
            for ch in children {
                stack.push(ch);
            }
        }
        let dtype = dev.get("type").and_then(JsonValue::as_str).unwrap_or("");
        let name = dev.get("name").and_then(JsonValue::as_str).unwrap_or("");
        if dtype == "part" || (!dtype.starts_with("raid") && !name.starts_with("md")) {
            continue;
        }
        let path = dev
            .get("path")
            .and_then(JsonValue::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| format!("/dev/{name}"));
        if path.is_empty() || !seen.insert(path.clone()) {
            continue;
        }

        let mut info = RaidArrayInfo {
            path: path.clone(),
            name: name.to_string(),
            level: dtype.to_string(),
            size_bytes: parse_bytes_field(dev.get("size")),
            state: String::new(),
            uuid: dev
                .get("uuid")
                .and_then(JsonValue::as_str)
                .unwrap_or("")
                .to_string(),
            metadata_version: String::new(),
            members: Vec::new(),
            fs_type: dev
                .get("fstype")
                .and_then(JsonValue::as_str)
                .unwrap_or("")
                .to_string(),
            label: dev
                .get("label")
                .and_then(JsonValue::as_str)
                .unwrap_or("")
                .to_string(),
            mountpoint: dev
                .get("mountpoint")
                .and_then(JsonValue::as_str)
                .unwrap_or("")
                .to_string(),
        };

        let slaves_dir = Path::new("/sys/class/block").join(name).join("slaves");
        if let Ok(rd) = fs::read_dir(slaves_dir) {
            let mut members: Vec<String> = rd
                .flatten()
                .map(|e| format!("/dev/{}", e.file_name().to_string_lossy()))
                .collect();
            members.sort();
            info.members = members;
        }

        if nix::unistd::geteuid().is_root() {
            let detail = run_cmd_stdout("mdadm", &["--detail", "--export", &path]);
            for line in detail.lines() {
                if let Some((k, v)) = line.split_once('=') {
                    let val = v.trim();
                    match k.trim() {
                        "MD_LEVEL" if !val.is_empty() => info.level = val.to_string(),
                        "MD_UUID" if !val.is_empty() => info.uuid = val.to_string(),
                        "MD_METADATA" if !val.is_empty() => {
                            info.metadata_version = val.to_string();
                        }
                        "MD_NAME" if !val.is_empty() => info.name = val.to_string(),
                        _ => {}
                    }
                }
            }
            let state_path = Path::new("/sys/class/block")
                .join(name)
                .join("md/array_state");
            if let Ok(st) = fs::read_to_string(state_path) {
                info.state = st.trim().to_string();
            }
        }

        arrays.push(info);
    }

    arrays.sort_by(|a, b| a.path.cmp(&b.path));
    arrays
}

pub fn probe_lvm() -> (Vec<LvmPvInfo>, Vec<LvmVgInfo>, Vec<LvmLvInfo>) {
    let mut pvs = Vec::new();
    let mut vgs = Vec::new();
    let mut lvs = Vec::new();

    if !nix::unistd::geteuid().is_root() {
        return (pvs, vgs, lvs);
    }

    let pv_out = run_cmd_stdout(
        "pvs",
        &[
            "--reportformat",
            "json",
            "--units",
            "b",
            "--nosuffix",
            "-o",
            "pv_name,vg_name,pv_size,pv_free",
        ],
    );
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

    let vg_out = run_cmd_stdout(
        "vgs",
        &[
            "--reportformat",
            "json",
            "--units",
            "b",
            "--nosuffix",
            "-o",
            "vg_name,vg_size,vg_free",
        ],
    );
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

    let lv_out = run_cmd_stdout(
        "lvs",
        &[
            "--reportformat",
            "json",
            "--units",
            "b",
            "--nosuffix",
            "-o",
            "lv_path,vg_name,lv_name,lv_size",
        ],
    );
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
                        let fs_type =
                            run_cmd_stdout("blkid", &["-s", "TYPE", "-o", "value", &path]);
                        let label = run_cmd_stdout("blkid", &["-s", "LABEL", "-o", "value", &path]);
                        let uuid = run_cmd_stdout("blkid", &["-s", "UUID", "-o", "value", &path]);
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
