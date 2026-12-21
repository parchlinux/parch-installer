pub mod pages;
pub mod window;

mod localization;

pub use localization::{
    current_language, is_english, is_persian, is_rtl, set_language, set_language_from_environment,
    supported_languages, toggle_language, tr, tr_args, LanguageOption, SUPPORTED_LANGUAGES,
};
pub use parch_installer_utils::{format_gib, format_mib};

use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;
use parch_installer_core::config::DistroBranding;
use parch_installer_core::model::{InstallRequest, SystemProbe};
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use toml::Value;

pub const APP_ID: &str = "com.parchlinux.installer";
pub const GRESOURCE_BYTES: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/resources.gresource"));

pub fn register_resources() -> Result<(), glib::Error> {
    let bytes = glib::Bytes::from_static(GRESOURCE_BYTES);
    let resource = gio::Resource::from_data(&bytes)?;
    gio::resources_register(&resource);
    Ok(())
}

pub struct InstallerState {
    pub cfg: Value,
    pub branding: DistroBranding,
    pub probe: SystemProbe,
    pub request: InstallRequest,
    pub config_dir: Option<PathBuf>,
    pub dry_run: bool,
}

pub type SharedState = Rc<RefCell<InstallerState>>;

pub fn set_a11y_label<W: IsA<gtk4::Accessible>>(
    widget: &W,
    label: &str,
    description: Option<&str>,
) {
    widget.update_property(&[gtk4::accessible::Property::Label(label)]);
    if let Some(desc) = description {
        widget.update_property(&[gtk4::accessible::Property::Description(desc)]);
    }
}

pub fn announce_text<W: IsA<gtk4::Widget>>(widget: &W, message: &str, assertive: bool) {
    let prio = if assertive {
        gtk4::AccessibleAnnouncementPriority::High
    } else {
        gtk4::AccessibleAnnouncementPriority::Medium
    };
    widget.upcast_ref::<gtk4::Widget>().announce(message, prio);
}

/// Configures an `Adw.ComboRow` so neither the selected display nor popup menu items clip with `...`.
pub fn configure_combo_row(row: &adw::ComboRow, use_subtitle: bool) {
    if use_subtitle {
        row.set_use_subtitle(true);
    } else {
        let sel_factory = gtk4::SignalListItemFactory::new();
        sel_factory.connect_setup(|_, obj| {
            if let Some(item) = obj.downcast_ref::<gtk4::ListItem>() {
                let lbl = gtk4::Label::builder()
                    .xalign(1.0)
                    .ellipsize(gtk4::pango::EllipsizeMode::None)
                    .build();
                item.set_child(Some(&lbl));
            }
        });
        sel_factory.connect_bind(|_, obj| {
            if let Some(item) = obj.downcast_ref::<gtk4::ListItem>() {
                if let (Some(lbl), Some(str_obj)) = (
                    item.child().and_downcast::<gtk4::Label>(),
                    item.item().and_downcast::<gtk4::StringObject>(),
                ) {
                    lbl.set_text(&str_obj.string());
                }
            }
        });
        row.set_factory(Some(&sel_factory));
    }

    let list_factory = gtk4::SignalListItemFactory::new();
    list_factory.connect_setup(|_, obj| {
        if let Some(item) = obj.downcast_ref::<gtk4::ListItem>() {
            let lbl = gtk4::Label::builder()
                .xalign(0.0)
                .wrap(true)
                .wrap_mode(gtk4::pango::WrapMode::WordChar)
                .ellipsize(gtk4::pango::EllipsizeMode::None)
                .max_width_chars(54)
                .margin_top(4)
                .margin_bottom(4)
                .margin_start(4)
                .margin_end(4)
                .build();
            item.set_child(Some(&lbl));
        }
    });
    list_factory.connect_bind(|_, obj| {
        if let Some(item) = obj.downcast_ref::<gtk4::ListItem>() {
            if let (Some(lbl), Some(str_obj)) = (
                item.child().and_downcast::<gtk4::Label>(),
                item.item().and_downcast::<gtk4::StringObject>(),
            ) {
                lbl.set_text(&str_obj.string());
            }
        }
    });
    row.set_list_factory(Some(&list_factory));
}
