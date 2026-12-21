use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;
use libadwaita::subclass::prelude::*;
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use crate::pages::finished::FinishedPage;
use crate::pages::install::InstallPage;
use crate::pages::keyboard::KeyboardPage;
use crate::pages::locale::LocalePage;
use crate::pages::parch_settings::ParchSettingsPage;
use crate::pages::partition::PartitionPage;
use crate::pages::plugins_page::{build_choice_plugin_page, build_script_plugin_page};
use crate::pages::summary::SummaryPage;
use crate::pages::users::UsersPage;
use crate::pages::welcome::WelcomePage;
use crate::{announce_text, set_a11y_label, SharedState};
use parch_installer_core::model::{CheckStatus, MigrationCandidate, WorkerCommand, WorkerEvent};
use parch_installer_core::plugins::{
    resolve_workflow_plugins, ChoicePluginSpec, LoadedScriptPlugin,
};
use parch_installer_core::probe::{
    probe_system, probe_system_read_only, scan_migration_candidates,
};

type RestartHandler = Rc<dyn Fn()>;
type SupportHandler = Rc<dyn Fn(&str)>;

pub(crate) struct StepEntry {
    key: String,
    title: String,
    widget: gtk4::Widget,
    focus_target: gtk4::Widget,
    validate: Option<Rc<dyn Fn() -> Result<(), String>>>,
    on_enter: Option<Rc<dyn Fn()>>,
}

mod imp {
    use super::*;

    #[derive(Default, gtk4::CompositeTemplate)]
    #[template(resource = "/com/parchlinux/installer/ui/window.ui")]
    pub struct InstallerWindow {
        #[template_child]
        pub toast_overlay: TemplateChild<adw::ToastOverlay>,
        #[template_child]
        pub sidebar_toggle: TemplateChild<gtk4::ToggleButton>,
        #[template_child]
        pub split_view: TemplateChild<adw::OverlaySplitView>,
        #[template_child]
        pub sidebar_logo: TemplateChild<gtk4::Image>,
        #[template_child]
        pub sidebar_brand_label: TemplateChild<gtk4::Label>,
        #[template_child]
        pub sidebar_sub_label: TemplateChild<gtk4::Label>,
        #[template_child]
        pub sidebar_steps_heading: TemplateChild<gtk4::Label>,
        #[template_child]
        pub steps_list: TemplateChild<gtk4::ListBox>,
        #[template_child]
        pub dry_run_badge: TemplateChild<gtk4::Label>,
        #[template_child]
        pub main_stack: TemplateChild<gtk4::Stack>,
        #[template_child]
        pub action_bar: TemplateChild<gtk4::ActionBar>,
        #[template_child]
        pub cancel_btn: TemplateChild<gtk4::Button>,
        #[template_child]
        pub back_btn: TemplateChild<gtk4::Button>,
        #[template_child]
        pub next_btn: TemplateChild<gtk4::Button>,

        pub state: RefCell<Option<SharedState>>,
        pub(crate) steps: RefCell<Vec<StepEntry>>,
        pub step_rows: RefCell<Vec<gtk4::ListBoxRow>>,
        pub step_icons: RefCell<Vec<gtk4::Image>>,
        pub step_labels: RefCell<Vec<gtk4::Label>>,
        pub current_idx: Cell<usize>,
        pub installing: Cell<bool>,
        pub restart_handler: Rc<RefCell<Option<RestartHandler>>>,
        pub support_handler: Rc<RefCell<Option<SupportHandler>>>,
        pub log_history: RefCell<Vec<String>>,
        pub plugin_sync_callbacks: RefCell<Vec<Rc<dyn Fn()>>>,

        pub welcome_page: RefCell<Option<WelcomePage>>,
        pub locale_page: RefCell<Option<LocalePage>>,
        pub keyboard_page: RefCell<Option<KeyboardPage>>,
        pub parch_page: RefCell<Option<ParchSettingsPage>>,
        pub partition_page: RefCell<Option<PartitionPage>>,
        pub users_page: RefCell<Option<UsersPage>>,
        pub summary_page: RefCell<Option<SummaryPage>>,
        pub install_page: RefCell<Option<InstallPage>>,
        pub finished_page: RefCell<Option<FinishedPage>>,

        pub choice_plugins: RefCell<BTreeMap<String, ChoicePluginSpec>>,
        pub script_plugins: RefCell<BTreeMap<String, LoadedScriptPlugin>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for InstallerWindow {
        const NAME: &'static str = "ParchInstallerWindow";
        type Type = super::InstallerWindow;
        type ParentType = adw::ApplicationWindow;

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();
        }
        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }
    impl ObjectImpl for InstallerWindow {}
    impl WidgetImpl for InstallerWindow {}
    impl WindowImpl for InstallerWindow {}
    impl ApplicationWindowImpl for InstallerWindow {}
    impl AdwApplicationWindowImpl for InstallerWindow {}
}

glib::wrapper! {
    pub struct InstallerWindow(ObjectSubclass<imp::InstallerWindow>)
        @extends adw::ApplicationWindow, gtk4::ApplicationWindow, gtk4::Window, gtk4::Widget,
        @implements gio::ActionGroup, gio::ActionMap, gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget, gtk4::Native, gtk4::Root, gtk4::ShortcutManager;
}

fn core_step_title(key: &str) -> String {
    let message_id = match key {
        "welcome" => "step-welcome",
        "locale" => "step-locale",
        "keyboard" => "step-keyboard",
        "parch_settings" => "step-parch-settings",
        "partition" => "step-partition",
        "users" => "step-users",
        "summary" => "step-summary",
        "install" => "step-install",
        "finished" => "step-finished",
        other => return other.to_owned(),
    };
    crate::tr(message_id)
}

impl InstallerWindow {
    pub fn new(app: &adw::Application, shared: SharedState) -> Self {
        let obj: Self = glib::Object::builder().property("application", app).build();
        let imp = obj.imp();
        *imp.state.borrow_mut() = Some(Rc::clone(&shared));
        *imp.restart_handler.borrow_mut() = Some(Rc::new(spawn_system_reboot));
        *imp.support_handler.borrow_mut() = Some(Rc::new(|url: &str| {
            let _ = gio::AppInfo::launch_default_for_uri(url, None::<&gio::AppLaunchContext>);
        }));

        {
            let st = shared.borrow();
            obj.set_title(Some(&st.branding.window_title));
            imp.sidebar_brand_label.set_text(&st.branding.distro_label);
            imp.sidebar_sub_label
                .set_text(&crate::tr("system-installer"));
            imp.dry_run_badge.set_visible(st.dry_run);
        }
        imp.cancel_btn.set_label(&crate::tr("button-cancel"));
        imp.back_btn.set_label(&crate::tr("button-back"));

        if let Ok(bytes) = gio::resources_lookup_data(
            "/com/parchlinux/installer/assets/parch-logo.svg",
            gio::ResourceLookupFlags::NONE,
        ) {
            if let Ok(tex) = gtk4::gdk::Texture::from_bytes(&bytes) {
                imp.sidebar_logo.set_paintable(Some(&tex));
            }
        }

        obj.load_css();
        imp.sidebar_toggle
            .bind_property("active", &*imp.split_view, "show-sidebar")
            .bidirectional()
            .sync_create()
            .build();

        obj.build_steps(&shared);
        obj.refresh_all_probe_ui(&shared);
        obj.apply_translations(&shared);
        obj.wire_chrome(&shared);
        obj.register_shortcuts();
        obj.go_to_step(0, false);

        obj
    }

    fn load_css(&self) {
        let provider = gtk4::CssProvider::new();
        provider.load_from_resource("/com/parchlinux/installer/style.css");
        if let Some(display) = gtk4::gdk::Display::default() {
            gtk4::style_context_add_provider_for_display(
                &display,
                &provider,
                gtk4::STYLE_PROVIDER_PRIORITY_APPLICATION,
            );
        }
    }

    fn wire_chrome(&self, state: &SharedState) {
        let imp = self.imp();

        {
            let obj_c = self.clone();
            imp.cancel_btn
                .connect_clicked(move |_| obj_c.confirm_cancel());
        }
        {
            let obj_c = self.clone();
            imp.back_btn.connect_clicked(move |_| obj_c.on_back());
        }
        {
            let obj_c = self.clone();
            imp.next_btn.connect_clicked(move |_| obj_c.on_next());
        }
        {
            let obj_c = self.clone();
            self.connect_close_request(move |_| {
                if obj_c.imp().installing.get() {
                    glib::Propagation::Stop
                } else {
                    glib::Propagation::Proceed
                }
            });
        }
        let _ = state;
    }

    fn build_steps(&self, state: &SharedState) {
        let imp = self.imp();
        let st_ref = state.borrow();
        let dry_run = st_ref.dry_run;
        let (choices, scripts) =
            resolve_workflow_plugins(&st_ref.cfg, st_ref.config_dir.as_deref()).unwrap_or_default();
        *imp.choice_plugins.borrow_mut() = choices.clone();
        *imp.script_plugins.borrow_mut() = scripts.clone();

        let branding = st_ref.branding.clone();
        let cfg_clone = st_ref.cfg.clone();
        let raw_steps = parch_installer_core::config::get_str_list(&cfg_clone, "workflow", "steps");
        drop(st_ref);

        let welcome_pg = WelcomePage::new_with_dry_run(&branding, dry_run);
        {
            let obj_c = self.clone();
            let st_c = Rc::clone(state);
            welcome_pg.connect_recheck(move || obj_c.recheck_hardware(&st_c));
        }
        {
            let obj_c = self.clone();
            let st_c = Rc::clone(state);
            welcome_pg.connect_language_selected(move |code| {
                crate::set_language(code);
                obj_c.apply_translations(&st_c);
            });
        }

        let locale_pg = {
            let st_c = Rc::clone(state);
            LocalePage::new(&cfg_clone, move |tz, loc| {
                let mut st = st_c.borrow_mut();
                st.request.timezone = tz.to_string();
                st.request.locale = loc.to_string();
            })
        };

        let kb_pg = {
            let st_c = Rc::clone(state);
            KeyboardPage::new_with_dry_run(
                &cfg_clone,
                move |layout, variant| {
                    let mut st = st_c.borrow_mut();
                    st.request.keyboard_layout = layout.to_string();
                    st.request.keyboard_variant = variant.to_string();
                },
                dry_run,
            )
        };

        let parch_pg = {
            let obj_c = self.clone();
            let st_c = Rc::clone(state);
            ParchSettingsPage::new(Rc::clone(state), move |_| {
                if let Some(ref wp) = *obj_c.imp().welcome_page.borrow() {
                    let st = st_c.borrow();
                    wp.update_probe(&st.probe, &st.cfg, st.request.parch.online_mode);
                }
                for cb in obj_c.imp().plugin_sync_callbacks.borrow().iter() {
                    cb();
                }
            })
        };

        let part_pg = {
            let obj_c = self.clone();
            let st_c = Rc::clone(state);
            PartitionPage::new(Rc::clone(state), move || obj_c.recheck_hardware(&st_c))
        };

        let users_pg = {
            let obj_c = self.clone();
            let st_c = Rc::clone(state);
            UsersPage::new(Rc::clone(state), move || obj_c.scan_migration_async(&st_c))
        };

        let sum_pg = SummaryPage::new(&branding);
        let inst_pg = InstallPage::new_with_dry_run(&cfg_clone, dry_run);
        let fin_pg = FinishedPage::new(&branding);
        fin_pg.set_dry_run(dry_run);

        {
            let obj_c = self.clone();
            fin_pg
                .close_button()
                .connect_clicked(move |_| obj_c.destroy());
        }
        {
            let fin_weak = fin_pg.downgrade();
            let handler = Rc::clone(&imp.restart_handler);
            fin_pg.reboot_button().connect_clicked(move |_| {
                let allowed =
                    !dry_run && fin_weak.upgrade().is_some_and(|page| page.reboot_allowed());
                invoke_restart_if_allowed(allowed, handler.borrow().as_ref());
            });
        }
        {
            let url = branding.support_url.clone();
            let support_dry_run = dry_run;
            let handler = Rc::clone(&imp.support_handler);
            fin_pg.support_button().connect_clicked(move |_| {
                invoke_support_if_allowed(support_dry_run, &url, handler.borrow().as_ref());
            });
        }

        *imp.welcome_page.borrow_mut() = Some(welcome_pg.clone());
        *imp.locale_page.borrow_mut() = Some(locale_pg.clone());
        *imp.keyboard_page.borrow_mut() = Some(kb_pg.clone());
        *imp.parch_page.borrow_mut() = Some(parch_pg.clone());
        *imp.partition_page.borrow_mut() = Some(part_pg.clone());
        *imp.users_page.borrow_mut() = Some(users_pg.clone());
        *imp.summary_page.borrow_mut() = Some(sum_pg.clone());
        *imp.install_page.borrow_mut() = Some(inst_pg.clone());
        *imp.finished_page.borrow_mut() = Some(fin_pg.clone());

        let register_step = |entry: StepEntry| {
            let idx = imp.steps.borrow().len() + 1;
            imp.main_stack.add_named(&entry.widget, Some(&entry.key));

            let row = gtk4::ListBoxRow::builder()
                .activatable(false)
                .selectable(false)
                .build();
            row.add_css_class("step-row");
            let bx = gtk4::Box::new(gtk4::Orientation::Horizontal, 10);
            let ico = gtk4::Image::from_icon_name("media-record-symbolic");
            let lbl = gtk4::Label::builder()
                .label(&entry.title)
                .xalign(0.0)
                .hexpand(true)
                .build();
            bx.append(&ico);
            bx.append(&lbl);
            row.set_child(Some(&bx));
            set_a11y_label(&row, &format!("Step {idx}: {}", entry.title), None);
            imp.steps_list.append(&row);

            imp.step_rows.borrow_mut().push(row);
            imp.step_icons.borrow_mut().push(ico);
            imp.step_labels.borrow_mut().push(lbl);
            imp.steps.borrow_mut().push(entry);
        };

        for step_id in raw_steps {
            match step_id.as_str() {
                "welcome" => {
                    let st_c = Rc::clone(state);
                    register_step(StepEntry {
                        key: "welcome".into(),
                        title: core_step_title("welcome"),
                        widget: welcome_pg.clone().upcast(),
                        focus_target: welcome_pg.focus_target(),
                        validate: Some(Rc::new(move || {
                            let st = st_c.borrow();
                            let failed: Vec<&str> = st
                                .probe
                                .checks
                                .iter()
                                .filter(|c| c.status == CheckStatus::Fail)
                                .map(|c| c.title.as_str())
                                .collect();
                            if failed.is_empty() {
                                Ok(())
                            } else {
                                Err(crate::tr_args(
                                    "err-welcome-requirements",
                                    &[("items", &failed.join(", "))],
                                ))
                            }
                        })),
                        on_enter: None,
                    });
                }
                "locale" => register_step(StepEntry {
                    key: "locale".into(),
                    title: core_step_title("locale"),
                    widget: locale_pg.clone().upcast(),
                    focus_target: locale_pg.focus_target(),
                    validate: None,
                    on_enter: None,
                }),
                "keyboard" => register_step(StepEntry {
                    key: "keyboard".into(),
                    title: core_step_title("keyboard"),
                    widget: kb_pg.clone().upcast(),
                    focus_target: kb_pg.focus_target(),
                    validate: None,
                    on_enter: None,
                }),
                "parch_settings" => register_step(StepEntry {
                    key: "parch_settings".into(),
                    title: core_step_title("parch_settings"),
                    widget: parch_pg.clone().upcast(),
                    focus_target: parch_pg.focus_target(),
                    validate: None,
                    on_enter: None,
                }),
                "partition" => {
                    let pg_c = part_pg.clone();
                    let st_c = Rc::clone(state);
                    let pg_enter = part_pg.clone();
                    let st_enter = Rc::clone(state);
                    register_step(StepEntry {
                        key: "partition".into(),
                        title: core_step_title("partition"),
                        widget: part_pg.clone().upcast(),
                        focus_target: part_pg.focus_target(),
                        validate: Some(Rc::new(move || pg_c.validate(&st_c))),
                        on_enter: Some(Rc::new(move || {
                            pg_enter.refresh_for_bootloader(&st_enter);
                        })),
                    });
                }
                "users" => {
                    let pg_c = users_pg.clone();
                    let st_c = Rc::clone(state);
                    let obj_c = self.clone();
                    let st_enter = Rc::clone(state);
                    let pg_enter = users_pg.clone();
                    register_step(StepEntry {
                        key: "users".into(),
                        title: core_step_title("users"),
                        widget: users_pg.clone().upcast(),
                        focus_target: users_pg.focus_target(),
                        validate: Some(Rc::new(move || pg_c.validate(&st_c))),
                        on_enter: Some(Rc::new(move || {
                            let enabled = st_enter.borrow().request.parch.enable_migration;
                            pg_enter.set_migration_visible(enabled);
                            if enabled && nix::unistd::geteuid().is_root() {
                                obj_c.scan_migration_async(&st_enter);
                            }
                        })),
                    });
                }
                "summary" => {
                    let sum_c = sum_pg.clone();
                    let st_c = Rc::clone(state);
                    let obj_c = self.clone();
                    register_step(StepEntry {
                        key: "summary".into(),
                        title: core_step_title("summary"),
                        widget: sum_pg.clone().upcast(),
                        focus_target: sum_pg.focus_target(),
                        validate: None,
                        on_enter: Some(Rc::new(move || {
                            let st = st_c.borrow();
                            sum_c.refresh(
                                &st,
                                &obj_c.imp().choice_plugins.borrow(),
                                &obj_c.imp().script_plugins.borrow(),
                            );
                        })),
                    });
                }
                "install" => {
                    let obj_c = self.clone();
                    register_step(StepEntry {
                        key: "install".into(),
                        title: core_step_title("install"),
                        widget: inst_pg.clone().upcast(),
                        focus_target: inst_pg.focus_target(),
                        validate: None,
                        on_enter: Some(Rc::new(move || obj_c.start_installation())),
                    });
                }
                "finished" => register_step(StepEntry {
                    key: "finished".into(),
                    title: core_step_title("finished"),
                    widget: fin_pg.clone().upcast(),
                    focus_target: fin_pg.close_button().upcast(),
                    validate: None,
                    on_enter: None,
                }),
                other if other.starts_with("choice:") => {
                    let pid = &other["choice:".len()..];
                    if let Some(spec) = choices.get(pid) {
                        let (w, focus_w, sync_cb) =
                            build_choice_plugin_page(spec, Rc::clone(state));
                        imp.plugin_sync_callbacks.borrow_mut().push(sync_cb);
                        register_step(StepEntry {
                            key: other.to_string(),
                            title: spec.step_title.clone(),
                            widget: w,
                            focus_target: focus_w,
                            validate: None,
                            on_enter: None,
                        });
                    }
                }
                other if other.starts_with("plugin:") => {
                    let pid = &other["plugin:".len()..];
                    if let Some(loaded) = scripts.get(pid) {
                        let (w, focus_w, val_fn, sync_cb) =
                            build_script_plugin_page(loaded, Rc::clone(state));
                        imp.plugin_sync_callbacks.borrow_mut().push(sync_cb);
                        register_step(StepEntry {
                            key: other.to_string(),
                            title: loaded.manifest.step_title.clone(),
                            widget: w,
                            focus_target: focus_w,
                            validate: Some(val_fn),
                            on_enter: None,
                        });
                    }
                }
                _ => {}
            }
        }
    }

    fn register_shortcuts(&self) {
        let ctrl = gtk4::ShortcutController::new();
        ctrl.set_scope(gtk4::ShortcutScope::Managed);

        let obj_next = self.clone();
        ctrl.add_shortcut(gtk4::Shortcut::new(
            gtk4::ShortcutTrigger::parse_string("<Alt>Right"),
            Some(gtk4::CallbackAction::new(move |_, _| {
                obj_next.on_next();
                glib::Propagation::Stop
            })),
        ));
        let obj_back = self.clone();
        ctrl.add_shortcut(gtk4::Shortcut::new(
            gtk4::ShortcutTrigger::parse_string("<Alt>Left"),
            Some(gtk4::CallbackAction::new(move |_, _| {
                obj_back.on_back();
                glib::Propagation::Stop
            })),
        ));
        let obj_esc = self.clone();
        ctrl.add_shortcut(gtk4::Shortcut::new(
            gtk4::ShortcutTrigger::parse_string("Escape"),
            Some(gtk4::CallbackAction::new(move |_, _| {
                obj_esc.confirm_cancel();
                glib::Propagation::Stop
            })),
        ));
        self.add_controller(ctrl);
    }

    fn apply_translations(&self, state: &SharedState) {
        let imp = self.imp();
        let dir = if crate::is_rtl() {
            gtk4::TextDirection::Rtl
        } else {
            gtk4::TextDirection::Ltr
        };
        self.set_direction(dir);
        imp.split_view.set_direction(dir);
        imp.main_stack.set_direction(dir);

        let (branding, probe, cfg, online) = {
            let st = state.borrow();
            (
                st.branding.clone(),
                st.probe.clone(),
                st.cfg.clone(),
                st.request.parch.online_mode,
            )
        };

        let win_title = if !crate::is_english() {
            crate::tr_args("window-title-distro", &[("distro", &branding.distro_label)])
        } else {
            branding.window_title.clone()
        };
        self.set_title(Some(&win_title));
        imp.sidebar_sub_label
            .set_text(&crate::tr("system-installer"));
        imp.sidebar_steps_heading
            .set_text(&crate::tr("sidebar-steps-heading"));
        imp.dry_run_badge.set_text(&crate::tr("dry-run-badge"));
        imp.sidebar_toggle
            .set_tooltip_text(Some(&crate::tr("sidebar-toggle-tip")));
        imp.cancel_btn.set_label(&crate::tr("button-cancel"));
        imp.back_btn.set_label(&crate::tr("button-back"));

        {
            let mut steps = imp.steps.borrow_mut();
            let labels = imp.step_labels.borrow();
            for (i, step) in steps.iter_mut().enumerate() {
                if matches!(
                    step.key.as_str(),
                    "welcome"
                        | "locale"
                        | "keyboard"
                        | "parch_settings"
                        | "partition"
                        | "users"
                        | "summary"
                        | "install"
                        | "finished"
                ) {
                    step.title = core_step_title(&step.key);
                    if let Some(lbl) = labels.get(i) {
                        lbl.set_text(&step.title);
                    }
                }
            }
        }

        if self.current_step_key() == "summary" {
            imp.next_btn.set_label(&crate::tr("button-install-now"));
        } else {
            imp.next_btn.set_label(&crate::tr("button-next"));
        }

        if let Some(ref wp) = *imp.welcome_page.borrow() {
            wp.apply_translations(&branding);
            wp.update_probe(&probe, &cfg, online);
        }
        if let Some(ref lp) = *imp.locale_page.borrow() {
            lp.apply_translations();
        }
        if let Some(ref kp) = *imp.keyboard_page.borrow() {
            kp.apply_translations();
        }
        if let Some(ref psp) = *imp.parch_page.borrow() {
            psp.apply_translations(state);
        }
        if let Some(ref pp) = *imp.partition_page.borrow() {
            pp.apply_translations(state);
        }
        if let Some(ref up) = *imp.users_page.borrow() {
            up.apply_translations(state);
        }
        if let Some(ref sp) = *imp.summary_page.borrow() {
            sp.apply_translations(&branding);
            let st = state.borrow();
            sp.refresh(
                &st,
                &imp.choice_plugins.borrow(),
                &imp.script_plugins.borrow(),
            );
        }
        if let Some(ref ip) = *imp.install_page.borrow() {
            ip.apply_translations();
        }
        if let Some(ref fp) = *imp.finished_page.borrow() {
            fp.apply_translations(&branding);
        }
    }

    fn refresh_all_probe_ui(&self, state: &SharedState) {
        {
            let st = state.borrow();
            if let Some(ref wp) = *self.imp().welcome_page.borrow() {
                wp.update_probe(&st.probe, &st.cfg, st.request.parch.online_mode);
            }
        }
        if let Some(ref ps) = *self.imp().parch_page.borrow() {
            ps.refresh_from_shared(state);
        }

        if let Some(ref pp) = *self.imp().partition_page.borrow() {
            let probe_clone = state.borrow().probe.clone();
            pp.sync_from_probe(&probe_clone, state);
        }
        for cb in self.imp().plugin_sync_callbacks.borrow().iter() {
            cb();
        }
    }

    fn recheck_hardware(&self, state: &SharedState) {
        let (cfg, dry_run) = {
            let st = state.borrow();
            (st.cfg.clone(), st.dry_run)
        };
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let p = if dry_run {
                probe_system_read_only(&cfg)
            } else {
                probe_system(&cfg)
            };
            let _ = tx.send(p);
        });

        let obj_c = self.clone();
        let st_c = Rc::clone(state);
        glib::timeout_add_local(Duration::from_millis(60), move || match rx.try_recv() {
            Ok(new_probe) => {
                {
                    let mut st = st_c.borrow_mut();
                    let allow_def = parch_installer_core::config::get_bool(
                        &st.cfg,
                        "parch",
                        "default_online_mode",
                        true,
                    );
                    st.probe = new_probe;
                    if !st.probe.internet_connected {
                        st.request.parch.online_mode = false;
                    } else if allow_def {
                        st.request.parch.online_mode = true;
                    }
                }
                obj_c.refresh_all_probe_ui(&st_c);
                let toast = adw::Toast::new(&crate::tr("recheck-toast"));
                toast.set_timeout(3);
                obj_c.imp().toast_overlay.add_toast(toast);
                glib::ControlFlow::Break
            }
            Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
            Err(mpsc::TryRecvError::Disconnected) => glib::ControlFlow::Break,
        });
    }

    fn scan_migration_async(&self, state: &SharedState) {
        let Some(ref upg) = *self.imp().users_page.borrow() else {
            return;
        };
        upg.set_scanning_busy(true, &crate::tr("users-scanning"));

        let st = state.borrow();
        let disks = st.probe.disks.clone();
        let base_cmd = self.worker_base_cmd(false);
        let dry = st.dry_run;
        drop(st);

        let (tx, rx) = mpsc::channel::<Vec<MigrationCandidate>>();
        thread::spawn(move || {
            let cands = match migration_scan_mode(dry, nix::unistd::geteuid().is_root()) {
                MigrationScanMode::DryRunEmpty => Vec::new(),
                MigrationScanMode::RootDirect => scan_migration_candidates(&disks),
                MigrationScanMode::PrivilegedWorker => {
                    let mut cmd = if which_exists("pkexec") {
                        let mut c = Command::new("pkexec");
                        c.args(&base_cmd);
                        c
                    } else {
                        let mut c = Command::new(&base_cmd[0]);
                        c.args(&base_cmd[1..]);
                        c
                    };
                    cmd.arg("--scan-migration");
                    cmd.output()
                        .ok()
                        .filter(|o| o.status.success())
                        .and_then(|o| serde_json::from_slice(&o.stdout).ok())
                        .unwrap_or_default()
                }
            };
            let _ = tx.send(cands);
        });

        let upg_c = upg.clone();
        let st_c = Rc::clone(state);
        glib::timeout_add_local(Duration::from_millis(60), move || match rx.try_recv() {
            Ok(found) => {
                let msg = if found.is_empty() {
                    crate::tr("users-none-found")
                } else {
                    crate::tr_args("users-found-count", &[("count", &found.len().to_string())])
                };
                upg_c.set_scanning_busy(false, &msg);
                upg_c.set_candidates(found, &st_c);
                glib::ControlFlow::Break
            }
            Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
            Err(mpsc::TryRecvError::Disconnected) => {
                upg_c.set_scanning_busy(false, &crate::tr("users-none-found"));
                glib::ControlFlow::Break
            }
        });
    }

    fn show_error(&self, message: &str) {
        let toast = adw::Toast::new(message);
        toast.set_timeout(5);
        self.imp().toast_overlay.add_toast(toast);
        announce_text(
            &*self.imp().toast_overlay,
            &crate::tr_args("error-prefix", &[("msg", message)]),
            true,
        );
    }

    pub fn go_to_step(&self, idx: usize, announce: bool) {
        let imp = self.imp();
        let steps_len = imp.steps.borrow().len();
        if steps_len == 0 {
            return;
        }
        let target_idx = idx.min(steps_len - 1);
        imp.current_idx.set(target_idx);

        let (key, title, focus_w, on_enter_opt) = {
            let steps = imp.steps.borrow();
            let Some(s) = steps.get(target_idx) else {
                return;
            };
            (
                s.key.clone(),
                s.title.clone(),
                s.focus_target.clone(),
                s.on_enter.clone(),
            )
        };

        imp.main_stack.set_visible_child_name(&key);

        let rows = imp.step_rows.borrow();
        let icons = imp.step_icons.borrow();
        let steps = imp.steps.borrow();
        for (i, row) in rows.iter().enumerate() {
            row.remove_css_class("step-active");
            row.remove_css_class("step-done");
            let ico = &icons[i];
            let step_num = (i + 1).to_string();
            let step_title = steps.get(i).map(|s| s.title.as_str()).unwrap_or("");
            if i < target_idx {
                row.add_css_class("step-done");
                ico.set_icon_name(Some("object-select-symbolic"));
                set_a11y_label(
                    row,
                    &crate::tr_args(
                        "step-a11y-done",
                        &[("num", &step_num), ("title", step_title)],
                    ),
                    None,
                );
            } else if i == target_idx {
                row.add_css_class("step-active");
                ico.set_icon_name(Some("go-next-symbolic"));
                set_a11y_label(
                    row,
                    &crate::tr_args(
                        "step-a11y-current",
                        &[("num", &step_num), ("title", step_title)],
                    ),
                    None,
                );
            } else {
                ico.set_icon_name(Some("media-record-symbolic"));
                set_a11y_label(
                    row,
                    &crate::tr_args(
                        "step-a11y-upcoming",
                        &[("num", &step_num), ("title", step_title)],
                    ),
                    None,
                );
            }
        }
        drop(steps);

        let in_end = key == "install" || key == "finished";
        imp.action_bar.set_visible(key != "finished");
        imp.back_btn.set_visible(target_idx > 0 && !in_end);
        imp.next_btn.set_visible(!in_end);
        imp.cancel_btn.set_visible(!in_end);
        imp.cancel_btn.set_sensitive(key != "install");

        if key == "summary" {
            imp.next_btn.set_label(&crate::tr("button-install-now"));
            imp.next_btn.set_use_underline(true);
            imp.next_btn.remove_css_class("suggested-action");
            imp.next_btn.add_css_class("destructive-action");
        } else {
            imp.next_btn.set_label(&crate::tr("button-next"));
            imp.next_btn.set_use_underline(true);
            imp.next_btn.remove_css_class("destructive-action");
            imp.next_btn.add_css_class("suggested-action");
        }

        if let Some(cb) = on_enter_opt {
            cb();
        }

        glib::idle_add_local_once(move || {
            focus_w.grab_focus();
        });
        if announce {
            announce_text(
                &*imp.toast_overlay,
                &crate::tr_args(
                    "step-progress",
                    &[
                        ("current", &(target_idx + 1).to_string()),
                        ("total", &steps_len.to_string()),
                        ("title", &title),
                    ],
                ),
                false,
            );
        }
    }

    fn on_next(&self) {
        let imp = self.imp();
        let idx = imp.current_idx.get();
        let (key, val_opt, len) = {
            let steps = imp.steps.borrow();
            let Some(step) = steps.get(idx) else {
                return;
            };
            (step.key.clone(), step.validate.clone(), steps.len())
        };
        if key == "install" || key == "finished" {
            return;
        }
        if let Some(val_fn) = val_opt {
            if let Err(err) = val_fn() {
                self.show_error(&err);
                return;
            }
        }
        if idx + 1 < len {
            self.go_to_step(idx + 1, true);
        }
    }

    fn on_back(&self) {
        let imp = self.imp();
        let idx = imp.current_idx.get();
        if imp.installing.get() || idx == 0 {
            return;
        }
        let Some(key) = imp.steps.borrow().get(idx).map(|s| s.key.clone()) else {
            return;
        };
        if key == "install" || key == "finished" {
            return;
        }
        self.go_to_step(idx - 1, true);
    }

    fn worker_base_cmd(&self, include_dry_run: bool) -> Vec<String> {
        let exe = if which_exists("parch-worker") {
            "parch-worker".to_string()
        } else if let Ok(cur) = std::env::current_exe() {
            let mut found = None;
            for anc in cur.ancestors().skip(1).take(6) {
                for cand in [anc.join("parch-worker"), anc.join("debug/parch-worker")] {
                    if cand.is_file() {
                        found = Some(cand.to_string_lossy().to_string());
                        break;
                    }
                }
                if found.is_some() {
                    break;
                }
            }
            found.unwrap_or_else(|| "parch-worker".to_string())
        } else {
            "parch-worker".to_string()
        };

        let mut base = vec![exe];
        let binding = self.imp().state.borrow();
        let Some(st_rc) = binding.as_ref() else {
            return base;
        };
        let st = st_rc.borrow();
        if let Some(ref cdir) = st.config_dir {
            base.push("--config-dir".into());
            base.push(cdir.to_string_lossy().to_string());
        }
        if include_dry_run && st.dry_run {
            base.push("--dry-run".into());
        }
        base
    }

    pub fn start_installation(&self) {
        let imp = self.imp();
        if imp.installing.get() {
            return;
        }
        imp.installing.set(true);
        imp.log_history.borrow_mut().clear();

        if let Some(ref ipg) = *imp.install_page.borrow() {
            ipg.start_slideshow();
        }

        let base = self.worker_base_cmd(true);
        let binding = imp.state.borrow();
        let Some(st_rc) = binding.as_ref() else {
            imp.installing.set(false);
            return;
        };
        let st = st_rc.borrow();
        let dry_run = st.dry_run;
        let cmd_payload = WorkerCommand::Install {
            request: st.request.clone(),
            probe: Some(st.probe.clone()),
            dry_run,
        };
        drop(st);
        drop(binding);

        let (tx, rx) = mpsc::channel::<WorkerEvent>();

        thread::spawn(move || {
            let mut proc_cmd =
                if !nix::unistd::geteuid().is_root() && !dry_run && which_exists("pkexec") {
                    let mut c = Command::new("pkexec");
                    c.args(&base);
                    c
                } else {
                    let mut c = Command::new(&base[0]);
                    c.args(&base[1..]);
                    c
                };

            let Ok(mut child) = proc_cmd
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
            else {
                let _ = tx.send(WorkerEvent::Failed {
                    title: "Failed to launch installation worker".into(),
                    details: format!("Could not execute worker binary '{}'.", base[0]),
                });
                return;
            };

            if let Some(mut stdin) = child.stdin.take() {
                if let Ok(line1) = serde_json::to_string(&cmd_payload) {
                    let _ = writeln!(stdin, "{line1}");
                }
                if let Ok(line2) = serde_json::to_string(&WorkerCommand::Quit) {
                    let _ = writeln!(stdin, "{line2}");
                }
                let _ = stdin.flush();
            }

            let stderr_buf = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
            let stderr_handle = child.stderr.take().map(|stderr| {
                let buf_c = std::sync::Arc::clone(&stderr_buf);
                thread::spawn(move || {
                    let reader = BufReader::new(stderr);
                    for line in reader.lines().map_while(Result::ok) {
                        let trimmed = line.trim();
                        if !trimmed.is_empty() {
                            if let Ok(mut g) = buf_c.lock() {
                                g.push(trimmed.to_string());
                            }
                        }
                    }
                })
            });

            let mut saw_terminal_event = false;
            if let Some(stdout) = child.stdout.take() {
                let reader = BufReader::new(stdout);
                for line in reader.lines().map_while(Result::ok) {
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    match serde_json::from_str::<WorkerEvent>(trimmed) {
                        Ok(ev) => {
                            if matches!(
                                ev,
                                WorkerEvent::Finished { .. } | WorkerEvent::Failed { .. }
                            ) {
                                saw_terminal_event = true;
                            }
                            let _ = tx.send(ev);
                        }
                        Err(_) => {
                            let _ = tx.send(WorkerEvent::Log {
                                line: trimmed.to_string(),
                            });
                        }
                    }
                }
            }

            if let Some(h) = stderr_handle {
                let _ = h.join();
            }
            let err_lines = stderr_buf.lock().map(|g| g.join("\n")).unwrap_or_default();

            match child.wait() {
                Ok(status) => {
                    if !saw_terminal_event {
                        let details = if !err_lines.is_empty() {
                            err_lines
                        } else if !status.success() {
                            "The privileged installation helper terminated before completion."
                                .into()
                        } else {
                            "Installation worker closed unexpectedly without reporting completion."
                                .into()
                        };
                        let _ = tx.send(WorkerEvent::Failed {
                            title: format!("Worker exited unexpectedly ({:?})", status.code()),
                            details,
                        });
                    }
                }
                Err(e) => {
                    if !saw_terminal_event {
                        let _ = tx.send(WorkerEvent::Failed {
                            title: "Worker wait failed".into(),
                            details: e.to_string(),
                        });
                    }
                }
            }
        });

        let obj_c = self.clone();
        glib::timeout_add_local(Duration::from_millis(50), move || loop {
            match rx.try_recv() {
                Ok(ev) => {
                    if obj_c.handle_worker_event(ev) {
                        return glib::ControlFlow::Break;
                    }
                }
                Err(mpsc::TryRecvError::Empty) => return glib::ControlFlow::Continue,
                Err(mpsc::TryRecvError::Disconnected) => {
                    let msg = crate::tr("err-worker-disconnected");
                    let _ = obj_c.handle_worker_event(WorkerEvent::Failed {
                        title: crate::tr("finished-failed"),
                        details: msg,
                    });
                    return glib::ControlFlow::Break;
                }
            }
        });
    }

    fn handle_worker_event(&self, ev: WorkerEvent) -> bool {
        let imp = self.imp();
        match ev {
            WorkerEvent::Phase {
                step_index,
                title,
                progress,
            } => {
                if let Some(ref ipg) = *imp.install_page.borrow() {
                    ipg.set_phase(step_index, &title, progress);
                }
                false
            }
            WorkerEvent::Log { line } => {
                imp.log_history.borrow_mut().push(line.clone());
                if let Some(ref ipg) = *imp.install_page.borrow() {
                    ipg.append_log(&line);
                }
                false
            }
            WorkerEvent::Finished { ok } => {
                imp.installing.set(false);
                if let Some(ref ipg) = *imp.install_page.borrow() {
                    ipg.stop_slideshow();
                }
                let full_log = imp.log_history.borrow().join("\n");
                if let Some(ref fpg) = *imp.finished_page.borrow() {
                    fpg.show_result(ok, None, None, &full_log);
                }
                if let Some(fin_idx) = imp.steps.borrow().iter().position(|s| s.key == "finished") {
                    self.go_to_step(fin_idx, true);
                }
                true
            }
            WorkerEvent::Failed { title, details } => {
                imp.installing.set(false);
                if let Some(ref ipg) = *imp.install_page.borrow() {
                    ipg.stop_slideshow();
                }
                let full_log = imp.log_history.borrow().join("\n");
                if let Some(ref fpg) = *imp.finished_page.borrow() {
                    fpg.show_result(false, Some(&title), Some(&details), &full_log);
                }
                if let Some(fin_idx) = imp.steps.borrow().iter().position(|s| s.key == "finished") {
                    self.go_to_step(fin_idx, true);
                }
                true
            }
            WorkerEvent::Error { message } => {
                self.show_error(&message);
                false
            }
            _ => false,
        }
    }

    pub fn current_step_key(&self) -> String {
        let idx = self.imp().current_idx.get();
        self.imp()
            .steps
            .borrow()
            .get(idx)
            .map(|s| s.key.clone())
            .unwrap_or_default()
    }

    pub fn step_count(&self) -> usize {
        self.imp().steps.borrow().len()
    }

    pub fn finished_title_text(&self) -> Option<String> {
        self.imp()
            .finished_page
            .borrow()
            .as_ref()
            .map(|p| p.title_text())
    }

    pub fn action_bar_visible(&self) -> bool {
        self.imp().action_bar.is_visible()
    }

    pub fn toggle_online_mode_for_test(&self, active: bool) {
        if let Some(ref ps) = *self.imp().parch_page.borrow() {
            ps.set_online_mode_active(active);
        }
    }

    pub fn install_nav_geometry_for_test(&self) -> Option<(usize, i32, i32, i32, i32)> {
        self.imp()
            .install_page
            .borrow()
            .as_ref()
            .map(|p| p.nav_geometry_for_test())
    }

    fn confirm_cancel(&self) {
        if self.imp().installing.get() {
            return;
        }
        let distro_label = self
            .imp()
            .state
            .borrow()
            .as_ref()
            .map(|s| s.borrow().branding.distro_label.clone())
            .unwrap_or_else(|| "Parch Linux".into());

        let dialog = adw::AlertDialog::builder()
            .heading(crate::tr("cancel-heading"))
            .body(crate::tr_args("cancel-body", &[("distro", &distro_label)]))
            .build();
        dialog.add_response("continue", &crate::tr("button-continue"));
        dialog.add_response("quit", &crate::tr("button-exit-installer"));
        dialog.set_response_appearance("quit", adw::ResponseAppearance::Destructive);
        dialog.set_default_response(Some("continue"));
        dialog.set_close_response("continue");

        let obj_c = self.clone();
        dialog.choose(self, None::<&gio::Cancellable>, move |resp| {
            if resp == "quit" {
                obj_c.destroy();
            }
        });
    }
}

fn spawn_system_reboot() {
    let _ = Command::new("systemctl").args(["-i", "reboot"]).spawn();
}

fn invoke_restart_if_allowed(allowed: bool, handler: Option<&RestartHandler>) -> bool {
    if !allowed {
        return false;
    }
    if let Some(callback) = handler {
        callback();
        true
    } else {
        false
    }
}

fn invoke_support_if_allowed(dry_run: bool, url: &str, handler: Option<&SupportHandler>) -> bool {
    if dry_run {
        return false;
    }
    if let Some(callback) = handler {
        callback(url);
        true
    } else {
        false
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MigrationScanMode {
    DryRunEmpty,
    RootDirect,
    PrivilegedWorker,
}

fn migration_scan_mode(dry_run: bool, is_root: bool) -> MigrationScanMode {
    if dry_run {
        MigrationScanMode::DryRunEmpty
    } else if is_root {
        MigrationScanMode::RootDirect
    } else {
        MigrationScanMode::PrivilegedWorker
    }
}

fn which_exists(bin: &str) -> bool {
    if let Ok(paths) = std::env::var("PATH") {
        for dir in paths.split(':') {
            if std::path::Path::new(dir).join(bin).is_file() {
                return true;
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::InstallerState;
    use parch_installer_core::config::{load_config, resolve_distro_branding};
    use parch_installer_core::model::{DiskInfo, InstallRequest, SystemProbe};

    #[test]
    fn dry_run_scan_prefers_empty_mode_even_as_root() {
        assert_eq!(
            migration_scan_mode(true, true),
            MigrationScanMode::DryRunEmpty
        );
        assert_eq!(
            migration_scan_mode(true, false),
            MigrationScanMode::DryRunEmpty
        );
        assert_eq!(
            migration_scan_mode(false, true),
            MigrationScanMode::RootDirect
        );
        assert_eq!(
            migration_scan_mode(false, false),
            MigrationScanMode::PrivilegedWorker
        );
    }

    #[test]
    fn dry_run_activation_never_invokes_fake_handlers() {
        let restart_calls = Rc::new(Cell::new(0u32));
        let rc = Rc::clone(&restart_calls);
        let restart_handler: Rc<dyn Fn()> = Rc::new(move || rc.set(rc.get() + 1));

        assert!(!invoke_restart_if_allowed(false, Some(&restart_handler)));
        assert_eq!(restart_calls.get(), 0);
        assert!(invoke_restart_if_allowed(true, Some(&restart_handler)));
        assert_eq!(restart_calls.get(), 1);

        let support_calls = Rc::new(Cell::new(0u32));
        let sc = Rc::clone(&support_calls);
        let support_handler: Rc<dyn Fn(&str)> = Rc::new(move |_| sc.set(sc.get() + 1));

        assert!(!invoke_support_if_allowed(
            true,
            "https://example.invalid/support",
            Some(&support_handler)
        ));
        assert_eq!(support_calls.get(), 0);
        assert!(invoke_support_if_allowed(
            false,
            "https://example.invalid/support",
            Some(&support_handler)
        ));
        assert_eq!(support_calls.get(), 1);
    }

    fn test_state(dry_run: bool) -> SharedState {
        let cfg = load_config(None).expect("load default config");
        let branding = resolve_distro_branding(&cfg);
        let probe = SystemProbe {
            is_uefi: true,
            internet_connected: true,
            total_ram_bytes: 8 * 1024 * 1024 * 1024,
            cpu_cores: 4,
            disks: vec![DiskInfo {
                path: "/dev/sda".into(),
                name: "sda".into(),
                model: "TestDisk".into(),
                size_bytes: 120 * 1024 * 1024 * 1024,
                is_rotational: false,
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut request = InstallRequest::default();
        request.storage.target_disk = "/dev/sda".into();
        request.user.username = "tester".into();
        request.user.password = "secret123".into();

        Rc::new(RefCell::new(InstallerState {
            cfg,
            branding,
            probe,
            request,
            config_dir: None,
            dry_run,
        }))
    }

    fn widget_visible(widget: &gtk4::Widget) -> bool {
        widget.property::<bool>("visible")
    }

    fn widget_sensitive(widget: &gtk4::Widget) -> bool {
        widget.property::<bool>("sensitive")
    }

    fn finished_page(win: &InstallerWindow) -> FinishedPage {
        win.imp()
            .finished_page
            .borrow()
            .as_ref()
            .expect("finished page")
            .clone()
    }

    #[test]
    #[ignore = "requires a headless GTK display (run under xvfb-run)"]
    fn dry_run_reboot_and_support_activations_cannot_call_handlers() {
        if std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none() {
            return;
        }
        let _ = crate::register_resources();
        let _ = gtk4::init();
        let _ = adw::init();

        let app = adw::Application::builder()
            .application_id("com.parchlinux.installerDryRunTest")
            .build();
        let completed = Rc::new(Cell::new(false));
        let completed_c = Rc::clone(&completed);
        app.connect_activate(move |app| {
            let dry_win = InstallerWindow::new(app, test_state(true));
            let restart_calls = Rc::new(Cell::new(0u32));
            let rc = Rc::clone(&restart_calls);
            *dry_win.imp().restart_handler.borrow_mut() =
                Some(Rc::new(move || rc.set(rc.get() + 1)));
            let support_calls = Rc::new(Cell::new(0u32));
            let sc = Rc::clone(&support_calls);
            *dry_win.imp().support_handler.borrow_mut() =
                Some(Rc::new(move |_| sc.set(sc.get() + 1)));

            dry_win.handle_worker_event(WorkerEvent::Finished { ok: true });
            let dry_page = finished_page(&dry_win);
            assert!(!dry_page.reboot_allowed());
            let dry_reboot = dry_page.reboot_button();
            assert!(!widget_visible(dry_reboot.upcast_ref()));
            assert!(!widget_sensitive(dry_reboot.upcast_ref()));
            dry_reboot.set_visible(true);
            dry_reboot.set_sensitive(true);
            dry_reboot.emit_clicked();
            assert_eq!(restart_calls.get(), 0);

            dry_win.handle_worker_event(WorkerEvent::Failed {
                title: "Dry Run Failed".into(),
                details: "details".into(),
            });
            let dry_support = dry_page.support_button();
            assert!(!widget_visible(dry_support.upcast_ref()));
            assert!(!widget_sensitive(dry_support.upcast_ref()));
            dry_support.set_visible(true);
            dry_support.set_sensitive(true);
            dry_support.emit_clicked();
            assert_eq!(support_calls.get(), 0);

            let live_win = InstallerWindow::new(app, test_state(false));
            let live_restart_calls = Rc::new(Cell::new(0u32));
            let lrc = Rc::clone(&live_restart_calls);
            *live_win.imp().restart_handler.borrow_mut() =
                Some(Rc::new(move || lrc.set(lrc.get() + 1)));
            let live_support_calls = Rc::new(Cell::new(0u32));
            let lsc = Rc::clone(&live_support_calls);
            *live_win.imp().support_handler.borrow_mut() =
                Some(Rc::new(move |_| lsc.set(lsc.get() + 1)));

            let live_page = finished_page(&live_win);
            let live_reboot = live_page.reboot_button();
            assert!(!live_page.reboot_allowed());
            assert!(!widget_visible(live_reboot.upcast_ref()));
            assert!(!widget_sensitive(live_reboot.upcast_ref()));
            live_reboot.set_visible(true);
            live_reboot.set_sensitive(true);
            live_reboot.emit_clicked();
            assert_eq!(live_restart_calls.get(), 0);

            live_win.handle_worker_event(WorkerEvent::Failed {
                title: "Install Failed".into(),
                details: "details".into(),
            });
            assert!(!live_page.reboot_allowed());
            live_reboot.emit_clicked();
            assert_eq!(live_restart_calls.get(), 0);

            live_win.handle_worker_event(WorkerEvent::Finished { ok: false });
            assert!(!live_page.reboot_allowed());
            live_reboot.emit_clicked();
            assert_eq!(live_restart_calls.get(), 0);

            live_win.handle_worker_event(WorkerEvent::Finished { ok: true });
            assert!(live_page.reboot_allowed());
            assert!(widget_visible(live_reboot.upcast_ref()));
            assert!(widget_sensitive(live_reboot.upcast_ref()));
            live_reboot.emit_clicked();
            assert_eq!(live_restart_calls.get(), 1);

            live_win.handle_worker_event(WorkerEvent::Failed {
                title: "Install Failed".into(),
                details: "details".into(),
            });
            let live_support = live_page.support_button();
            assert!(widget_visible(live_support.upcast_ref()));
            assert!(widget_sensitive(live_support.upcast_ref()));
            live_support.emit_clicked();
            assert_eq!(live_support_calls.get(), 1);

            completed_c.set(true);
            app.quit();
        });

        let timeout_app = app.clone();
        glib::timeout_add_local_once(Duration::from_secs(10), move || {
            timeout_app.quit();
        });
        app.run_with_args(&["parch-installer-dry-run-test"]);
        assert!(completed.get(), "headless window test did not complete");
    }
}
