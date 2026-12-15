#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used)]

use fluent::{FluentArgs, FluentBundle, FluentResource};
use std::cell::RefCell;
use unic_langid::{langid, LanguageIdentifier};

const EN_US: &str = include_str!("../locales/en-US.ftl");
const FA_IR: &str = include_str!("../locales/fa-IR.ftl");

thread_local! {
    static LOCALIZER: RefCell<Localizer> = RefCell::new(Localizer::new("en-US"));
}

struct Localizer {
    locale_code: &'static str,
    bundle: FluentBundle<FluentResource>,
}

impl Localizer {
    fn new(requested: &str) -> Self {
        let normalized = requested
            .split(['.', '@'])
            .next()
            .unwrap_or("en-US")
            .replace('_', "-");
        let requested: LanguageIdentifier = normalized.parse().unwrap_or_else(|_| langid!("en-US"));
        let is_persian = requested.language.as_str() == "fa";
        let (locale_code, locale, source) = if is_persian {
            ("fa-IR", langid!("fa-IR"), FA_IR)
        } else {
            ("en-US", langid!("en-US"), EN_US)
        };

        if gtk4::is_initialized() {
            gtk4::Widget::set_default_direction(if is_persian {
                gtk4::TextDirection::Rtl
            } else {
                gtk4::TextDirection::Ltr
            });
        }

        let mut bundle = FluentBundle::new(vec![locale]);
        match FluentResource::try_new(source.to_owned()) {
            Ok(resource) => {
                if let Err(errors) = bundle.add_resource(resource) {
                    tracing::error!(?errors, "failed to add Fluent messages");
                }
            }
            Err((_resource, errors)) => {
                tracing::error!(?errors, "failed to parse Fluent messages");
            }
        }
        Self {
            locale_code,
            bundle,
        }
    }

    fn text(&self, id: &str, values: &[(&str, &str)]) -> String {
        let Some(message) = self.bundle.get_message(id) else {
            return id.to_owned();
        };
        let Some(pattern) = message.value() else {
            return id.to_owned();
        };

        let mut args = FluentArgs::new();
        for (key, value) in values {
            args.set(*key, *value);
        }
        let mut errors = Vec::new();
        self.bundle
            .format_pattern(pattern, (!values.is_empty()).then_some(&args), &mut errors)
            .into_owned()
    }
}

/// Selects English or Persian, using system locale variables by default.
pub fn set_language_from_environment() {
    let locale = std::env::var("PARCH_INSTALLER_LANG")
        .or_else(|_| std::env::var("LC_ALL"))
        .or_else(|_| std::env::var("LC_MESSAGES"))
        .or_else(|_| std::env::var("LANG"))
        .unwrap_or_else(|_| "en-US".to_owned());
    set_language(&locale);
}

/// Selects English or Persian from a language identifier such as `en-US` or `fa-IR`.
pub fn set_language(locale: &str) {
    LOCALIZER.with(|localizer| *localizer.borrow_mut() = Localizer::new(locale));
}

/// Returns `true` when Persian (`fa-IR`) is currently selected.
pub fn is_persian() -> bool {
    LOCALIZER.with(|localizer| localizer.borrow().locale_code == "fa-IR")
}

/// Toggles between English (`en-US`) and Persian (`fa-IR`) and returns `true` if Persian is active.
pub fn toggle_language() -> bool {
    let target = if is_persian() { "en-US" } else { "fa-IR" };
    set_language(target);
    is_persian()
}

/// Formats a Fluent message, returning its identifier if no translation exists.
pub fn tr(id: &str) -> String {
    LOCALIZER.with(|localizer| localizer.borrow().text(id, &[]))
}

/// Formats a Fluent message with named string substitutions.
pub fn tr_args(id: &str, values: &[(&str, &str)]) -> String {
    LOCALIZER.with(|localizer| localizer.borrow().text(id, values))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toggle_and_all_keys_present() {
        set_language("en-US");
        assert!(!is_persian());
        assert_eq!(tr("step-welcome"), "Welcome");
        assert_eq!(tr("lang-switch-label"), "فارسی");

        assert!(toggle_language());
        assert!(is_persian());
        assert_eq!(tr("step-welcome"), "خوش\u{200c}آمدید");
        assert_eq!(tr("lang-switch-label"), "English");
        assert_ne!(tr("settings-grub-mode"), "settings-grub-mode");
        assert_ne!(tr("mig-item-documents"), "mig-item-documents");
        assert_ne!(tr("install-phase-0"), "install-phase-0");
        assert!(
            tr_args("finished-title-distro", &[("distro", "Parch Linux")]).contains("Parch Linux")
        );

        // Verify both Fluent files parse cleanly and fa-IR covers every key in en-US
        let en_res = match FluentResource::try_new(EN_US.to_owned()) {
            Ok(r) => r,
            Err((_, errs)) => panic!("en-US.ftl parse failed: {errs:?}"),
        };
        let fa_res = match FluentResource::try_new(FA_IR.to_owned()) {
            Ok(r) => r,
            Err((_, errs)) => panic!("fa-IR.ftl parse failed: {errs:?}"),
        };

        let mut en_bundle = FluentBundle::new(vec![langid!("en-US")]);
        assert!(en_bundle.add_resource(en_res).is_ok());

        let mut fa_bundle = FluentBundle::new(vec![langid!("fa-IR")]);
        assert!(fa_bundle.add_resource(fa_res).is_ok());

        for line in EN_US.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            if let Some((key, _)) = trimmed.split_once('=') {
                let id = key.trim();
                assert!(
                    fa_bundle.get_message(id).is_some(),
                    "missing Persian translation key: {id}"
                );
            }
        }

        // Restore default English for any other tests on the same thread
        set_language("en-US");
        assert!(!is_persian());
    }
}
