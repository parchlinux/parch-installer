use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;
use serde_json::json;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

use crate::{configure_combo_row, set_a11y_label, SharedState};
use parch_installer_core::plugins::{
    resolve_asset_path, run_plugin_validate, ChoicePluginSpec, LoadedScriptPlugin,
};

fn make_scrolled_page(inner: gtk4::Box) -> gtk4::ScrolledWindow {
    let clamp = adw::Clamp::builder()
        .maximum_size(780)
        .tightening_threshold(560)
        .child(&inner)
        .build();
    let outer = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .margin_top(24)
        .margin_bottom(24)
        .margin_start(24)
        .margin_end(24)
        .build();
    outer.append(&clamp);
    gtk4::ScrolledWindow::builder()
        .vexpand(true)
        .hexpand(true)
        .hscrollbar_policy(gtk4::PolicyType::Never)
        .child(&outer)
        .build()
}

fn load_picture_widget(
    path_raw: &str,
    base_dir: Option<&std::path::Path>,
    alt: &str,
) -> Option<gtk4::Picture> {
    let path = resolve_asset_path(path_raw, base_dir)?;
    let pic = gtk4::Picture::for_file(&gio::File::for_path(path));
    pic.set_content_fit(gtk4::ContentFit::Cover);
    pic.set_size_request(-1, 180);
    pic.add_css_class("plugin-preview-img");
    if !alt.is_empty() {
        set_a11y_label(&pic, alt, None);
    }
    Some(pic)
}

pub fn build_choice_plugin_page(
    spec: &ChoicePluginSpec,
    state: SharedState,
) -> (gtk4::Widget, gtk4::Widget, Rc<dyn Fn()>) {
    let root = gtk4::Box::new(gtk4::Orientation::Vertical, 16);

    let title_lbl = gtk4::Label::builder()
        .label(&spec.headline)
        .xalign(0.0)
        .wrap(true)
        .focusable(true)
        .build();
    title_lbl.add_css_class("page-title");

    let sub_text = if spec.subtitle.is_empty() {
        format!("Select an option for {}.", spec.step_title)
    } else {
        spec.subtitle.clone()
    };
    let sub_lbl = gtk4::Label::builder()
        .label(&sub_text)
        .xalign(0.0)
        .wrap(true)
        .build();
    sub_lbl.add_css_class("page-subtitle");

    root.append(&title_lbl);
    root.append(&sub_lbl);

    if let Some(banner) = load_picture_widget(&spec.banner_image, None, &spec.banner_alt) {
        root.append(&banner);
    }

    let preview_box = gtk4::Box::new(gtk4::Orientation::Vertical, 6);
    preview_box.set_visible(false);
    root.append(&preview_box);

    let group = adw::PreferencesGroup::new();
    let plugin_id = spec.plugin_id.clone();

    let current = {
        let mut st = state.borrow_mut();
        let entry = st
            .request
            .plugin_answers
            .entry(plugin_id.clone())
            .or_insert_with(|| {
                let mut m = BTreeMap::new();
                m.insert("selected".into(), json!(spec.default_option));
                m
            });
        entry
            .get("selected")
            .and_then(|v| v.as_str())
            .unwrap_or(&spec.default_option)
            .to_string()
    };

    let update_preview = {
        let pbox = preview_box.clone();
        move |img_raw: &str, alt: &str| {
            while let Some(ch) = pbox.first_child() {
                pbox.remove(&ch);
            }
            if let Some(pic) = load_picture_widget(img_raw, None, alt) {
                pic.set_size_request(-1, 210);
                pbox.append(&pic);
                pbox.set_visible(true);
            } else {
                pbox.set_visible(false);
            }
        }
    };

    type PluginOptionRow = (bool, gtk4::CheckButton, adw::ActionRow, gtk4::Label);
    let mut first_btn: Option<gtk4::CheckButton> = None;
    let option_rows: Rc<RefCell<Vec<PluginOptionRow>>> = Rc::new(RefCell::new(Vec::new()));

    for opt in &spec.options {
        let row = adw::ActionRow::builder()
            .title(&opt.title)
            .subtitle(&opt.description)
            .activatable(true)
            .build();
        let btn = gtk4::CheckButton::new();
        if let Some(ref group_head) = first_btn {
            btn.set_group(Some(group_head));
        } else {
            first_btn = Some(btn.clone());
        }
        if opt.id == current {
            btn.set_active(true);
            update_preview(&opt.image, &opt.image_alt);
        }

        let badge = gtk4::Label::builder()
            .label(crate::tr("plugin-requires-online"))
            .valign(gtk4::Align::Center)
            .visible(false)
            .build();
        badge.add_css_class("status-pill");
        badge.add_css_class("status-warn");
        row.add_suffix(&badge);

        let st_c = Rc::clone(&state);
        let pid_c = plugin_id.clone();
        let oid_c = opt.id.clone();
        let img_c = opt.image.clone();
        let alt_c = opt.image_alt.clone();
        let up_c = update_preview.clone();
        btn.connect_toggled(move |b| {
            if b.is_active() {
                st_c.borrow_mut()
                    .request
                    .plugin_answers
                    .entry(pid_c.clone())
                    .or_default()
                    .insert("selected".into(), json!(oid_c));
                up_c(&img_c, &alt_c);
            }
        });

        row.add_prefix(&btn);
        row.set_activatable_widget(Some(&btn));
        set_a11y_label(&row, &opt.title, Some(&opt.description));
        group.add(&row);
        option_rows
            .borrow_mut()
            .push((opt.requires_online, btn, row, badge));
    }

    root.append(&group);

    let sync_online_fn: Rc<dyn Fn()> = {
        let st_c = Rc::clone(&state);
        let rows_c = Rc::clone(&option_rows);
        Rc::new(move || {
            let online = {
                let st = st_c.borrow();
                st.request.parch.online_mode && st.probe.internet_connected
            };
            let rows = rows_c.borrow();
            let mut active_requires_online = false;
            for (req_online, btn, r, b) in rows.iter() {
                if *req_online {
                    r.set_sensitive(online);
                    b.set_label(&crate::tr("plugin-requires-online"));
                    b.set_visible(!online);
                    if btn.is_active() {
                        active_requires_online = true;
                    }
                }
            }
            if !online && active_requires_online {
                if let Some((_, fallback_btn, _, _)) = rows.iter().find(|(req, _, _, _)| !*req) {
                    fallback_btn.set_active(true);
                }
            }
        })
    };
    sync_online_fn();

    (
        make_scrolled_page(root).upcast(),
        title_lbl.upcast(),
        sync_online_fn,
    )
}

pub type ScriptPluginPage = (
    gtk4::Widget,
    gtk4::Widget,
    Rc<dyn Fn() -> Result<(), String>>,
    Rc<dyn Fn()>,
);

pub fn build_script_plugin_page(
    loaded: &LoadedScriptPlugin,
    state: SharedState,
) -> ScriptPluginPage {
    let manifest = &loaded.manifest;
    let root = gtk4::Box::new(gtk4::Orientation::Vertical, 16);

    let title_lbl = gtk4::Label::builder()
        .label(&manifest.headline)
        .xalign(0.0)
        .wrap(true)
        .focusable(true)
        .build();
    title_lbl.add_css_class("page-title");

    let sub_lbl = gtk4::Label::builder()
        .label(&manifest.subtitle)
        .xalign(0.0)
        .wrap(true)
        .visible(!manifest.subtitle.is_empty())
        .build();
    sub_lbl.add_css_class("page-subtitle");

    root.append(&title_lbl);
    root.append(&sub_lbl);

    if let Some(banner) = load_picture_widget(
        &manifest.banner_image,
        Some(&loaded.plugin_dir),
        &manifest.banner_alt,
    ) {
        root.append(&banner);
    }

    let pid = manifest.id.clone();
    let online_rows: Rc<RefCell<Vec<(bool, adw::ActionRow, gtk4::Label)>>> =
        Rc::new(RefCell::new(Vec::new()));

    for field in &manifest.fields {
        let group = adw::PreferencesGroup::builder().title(&field.title).build();
        let stored_val = {
            let mut st = state.borrow_mut();
            let ans = st.request.plugin_answers.entry(pid.clone()).or_default();
            ans.entry(field.id.clone())
                .or_insert_with(|| {
                    let default_json = field
                        .default
                        .as_ref()
                        .and_then(|v| serde_json::to_value(v).ok())
                        .unwrap_or(json!(""));
                    if !field.options.is_empty() && default_json.as_str().unwrap_or("").is_empty() {
                        json!(field.options[0].id)
                    } else {
                        default_json
                    }
                })
                .clone()
        };

        match field.kind.as_str() {
            "radio" => {
                let preview = gtk4::Box::new(gtk4::Orientation::Vertical, 6);
                preview.set_visible(false);
                if field.show_preview {
                    root.append(&preview);
                }

                let cur_id = stored_val.as_str().unwrap_or("").to_string();

                let mut head: Option<gtk4::CheckButton> = None;
                for opt in &field.options {
                    let row = adw::ActionRow::builder()
                        .title(&opt.title)
                        .subtitle(&opt.description)
                        .activatable(true)
                        .build();
                    let btn = gtk4::CheckButton::new();
                    if let Some(ref h) = head {
                        btn.set_group(Some(h));
                    } else {
                        head = Some(btn.clone());
                    }
                    if opt.id == cur_id {
                        btn.set_active(true);
                        if field.show_preview {
                            if let Some(pic) = load_picture_widget(
                                &opt.image,
                                Some(&loaded.plugin_dir),
                                &opt.title,
                            ) {
                                preview.append(&pic);
                                preview.set_visible(true);
                            }
                        }
                    }

                    let badge = gtk4::Label::builder()
                        .label("Requires Online Mode")
                        .valign(gtk4::Align::Center)
                        .visible(false)
                        .build();
                    badge.add_css_class("status-pill");
                    badge.add_css_class("status-warn");
                    row.add_suffix(&badge);

                    let st_c = Rc::clone(&state);
                    let pid_c = pid.clone();
                    let fid_c = field.id.clone();
                    let oid_c = opt.id.clone();
                    let pdir = loaded.plugin_dir.clone();
                    let img_c = opt.image.clone();
                    let title_c = opt.title.clone();
                    let show_prev = field.show_preview;
                    let prev_c = preview.clone();
                    btn.connect_toggled(move |b| {
                        if b.is_active() {
                            st_c.borrow_mut()
                                .request
                                .plugin_answers
                                .entry(pid_c.clone())
                                .or_default()
                                .insert(fid_c.clone(), json!(oid_c));
                            if show_prev {
                                while let Some(ch) = prev_c.first_child() {
                                    prev_c.remove(&ch);
                                }
                                if let Some(pic) =
                                    load_picture_widget(&img_c, Some(&pdir), &title_c)
                                {
                                    prev_c.append(&pic);
                                    prev_c.set_visible(true);
                                } else {
                                    prev_c.set_visible(false);
                                }
                            }
                        }
                    });
                    row.add_prefix(&btn);
                    row.set_activatable_widget(Some(&btn));
                    group.add(&row);
                    online_rows
                        .borrow_mut()
                        .push((opt.requires_online, row, badge));
                }
            }
            "dropdown" => {
                let labels: Vec<&str> = field.options.iter().map(|o| o.title.as_str()).collect();
                let ids: Vec<String> = field.options.iter().map(|o| o.id.clone()).collect();
                let combo = adw::ComboRow::builder()
                    .title(&field.title)
                    .model(&gtk4::StringList::new(&labels))
                    .build();
                configure_combo_row(&combo, false);
                let cur_id = stored_val.as_str().unwrap_or("");
                if let Some(pos) = ids.iter().position(|id| id == cur_id) {
                    combo.set_selected(pos as u32);
                }
                let st_c = Rc::clone(&state);
                let pid_c = pid.clone();
                let fid_c = field.id.clone();
                combo.connect_selected_notify(move |r| {
                    if let Some(oid) = ids.get(r.selected() as usize) {
                        st_c.borrow_mut()
                            .request
                            .plugin_answers
                            .entry(pid_c.clone())
                            .or_default()
                            .insert(fid_c.clone(), json!(oid));
                    }
                });
                group.add(&combo);
            }
            "switch" => {
                let active_def = stored_val.as_bool().unwrap_or(false);
                let sw = adw::SwitchRow::builder()
                    .title(&field.title)
                    .subtitle(&field.subtitle)
                    .active(active_def)
                    .build();
                let st_c = Rc::clone(&state);
                let pid_c = pid.clone();
                let fid_c = field.id.clone();
                sw.connect_active_notify(move |r| {
                    st_c.borrow_mut()
                        .request
                        .plugin_answers
                        .entry(pid_c.clone())
                        .or_default()
                        .insert(fid_c.clone(), json!(r.is_active()));
                });
                group.add(&sw);
            }
            _ => {
                let entry = adw::EntryRow::builder().title(&field.title).build();
                entry.set_text(stored_val.as_str().unwrap_or(""));
                let st_c = Rc::clone(&state);
                let pid_c = pid.clone();
                let fid_c = field.id.clone();
                entry.connect_changed(move |r| {
                    st_c.borrow_mut()
                        .request
                        .plugin_answers
                        .entry(pid_c.clone())
                        .or_default()
                        .insert(fid_c.clone(), json!(r.text().to_string()));
                });
                group.add(&entry);
            }
        }
        root.append(&group);
    }

    let sync_online_fn: Rc<dyn Fn()> = {
        let st_c = Rc::clone(&state);
        let rows_c = Rc::clone(&online_rows);
        Rc::new(move || {
            let st = st_c.borrow();
            let online = st.request.parch.online_mode && st.probe.internet_connected;
            for (req_online, r, b) in rows_c.borrow().iter() {
                if *req_online {
                    r.set_sensitive(online);
                    b.set_visible(!online);
                }
            }
        })
    };
    sync_online_fn();

    let validate_fn: Rc<dyn Fn() -> Result<(), String>> = {
        let loaded_c = loaded.clone();
        let st_c = Rc::clone(&state);
        Rc::new(move || {
            let st = st_c.borrow();
            let ans = st
                .request
                .plugin_answers
                .get(&loaded_c.manifest.id)
                .cloned()
                .unwrap_or_default();
            run_plugin_validate(
                &loaded_c,
                &ans,
                st.request.parch.online_mode && st.probe.internet_connected,
                st.dry_run,
            )
            .map_err(|e| e.to_string())
        })
    };

    (
        make_scrolled_page(root).upcast(),
        title_lbl.upcast(),
        validate_fn,
        sync_online_fn,
    )
}
