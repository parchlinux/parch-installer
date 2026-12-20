#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used)]

use fluent::{FluentArgs, FluentBundle, FluentResource};
use std::cell::RefCell;
use unic_langid::{langid, LanguageIdentifier};

const EN_US: &str = include_str!("../locales/en-US.ftl");
const FA_IR: &str = include_str!("../locales/fa-IR.ftl");
const DE_DE: &str = include_str!("../locales/de-DE.ftl");
const ZH_CN: &str = include_str!("../locales/zh-CN.ftl");

pub struct LanguageOption {
    pub code: &'static str,
    pub native_name: &'static str,
    pub is_rtl: bool,
}

/// Supported UI languages shown in the language selector menu.
pub const SUPPORTED_LANGUAGES: &[LanguageOption] = &[
    LanguageOption {
        code: "en-US",
        native_name: "English",
        is_rtl: false,
    },
    LanguageOption {
        code: "fa-IR",
        native_name: "فارسی",
        is_rtl: true,
    },
    LanguageOption {
        code: "de-DE",
        native_name: "Deutsch",
        is_rtl: false,
    },
    LanguageOption {
        code: "zh-CN",
        native_name: "简体中文",
        is_rtl: false,
    },
];

thread_local! {
    static LOCALIZER: RefCell<Localizer> = RefCell::new(Localizer::new("en-US"));
}

struct Localizer {
    locale_code: &'static str,
    is_rtl: bool,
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
        let (locale_code, locale, source, is_rtl) = match requested.language.as_str() {
            "fa" => ("fa-IR", langid!("fa-IR"), FA_IR, true),
            "de" => ("de-DE", langid!("de-DE"), DE_DE, false),
            "zh" => ("zh-CN", langid!("zh-CN"), ZH_CN, false),
            _ => ("en-US", langid!("en-US"), EN_US, false),
        };

        if gtk4::is_initialized() {
            gtk4::Widget::set_default_direction(if is_rtl {
                gtk4::TextDirection::Rtl
            } else {
                gtk4::TextDirection::Ltr
            });
        }

        let mut bundle = FluentBundle::new(vec![locale]);
        // Only RTL languages need Fluent BiDi isolation marks around substituted variables.
        bundle.set_use_isolating(is_rtl);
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
            is_rtl,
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

/// Selects the UI language from environment variables (`PARCH_INSTALLER_LANG`, `LC_ALL`, `LC_MESSAGES`, `LANG`).
pub fn set_language_from_environment() {
    let locale = ["PARCH_INSTALLER_LANG", "LC_ALL", "LC_MESSAGES", "LANG"]
        .into_iter()
        .find_map(|key| {
            std::env::var(key)
                .ok()
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty())
        })
        .unwrap_or_else(|| "en-US".to_owned());
    set_language(&locale);
}

/// Selects a supported language from a locale identifier such as `en-US`, `fa-IR`, `de-DE`, or `zh-CN`.
pub fn set_language(locale: &str) {
    LOCALIZER.with(|localizer| *localizer.borrow_mut() = Localizer::new(locale));
}

/// Returns the active normalized locale code (for example, `"en-US"`).
pub fn current_language() -> &'static str {
    LOCALIZER.with(|localizer| localizer.borrow().locale_code)
}

/// Returns `true` when English (`en-US`) is currently selected.
pub fn is_english() -> bool {
    current_language() == "en-US"
}

/// Returns `true` when the active language uses right-to-left layout.
pub fn is_rtl() -> bool {
    LOCALIZER.with(|localizer| localizer.borrow().is_rtl)
}

/// Returns `true` when Persian (`fa-IR`) is currently selected.
pub fn is_persian() -> bool {
    current_language() == "fa-IR"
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
        assert!(is_english());
        assert!(!is_rtl());
        assert_eq!(tr("step-welcome"), "Welcome");

        assert!(toggle_language());
        assert!(is_persian());
        assert!(is_rtl());
        assert_eq!(tr("step-welcome"), "خوش\u{200c}آمدید");
        assert!(
            tr_args("finished-title-distro", &[("distro", "Parch Linux")]).contains("Parch Linux")
        );

        set_language("de-DE");
        assert_eq!(current_language(), "de-DE");
        assert!(!is_english());
        assert!(!is_rtl());
        assert_eq!(tr("step-welcome"), "Willkommen");

        set_language("zh-CN");
        assert_eq!(current_language(), "zh-CN");
        assert!(!is_english());
        assert!(!is_rtl());
        assert_eq!(tr("step-welcome"), "欢迎");

        // Verify all Fluent catalogs parse cleanly and cover every key in en-US
        let catalogs = [
            ("fa-IR", langid!("fa-IR"), FA_IR),
            ("de-DE", langid!("de-DE"), DE_DE),
            ("zh-CN", langid!("zh-CN"), ZH_CN),
        ];

        for (code, lang, src) in catalogs {
            let res = match FluentResource::try_new(src.to_owned()) {
                Ok(r) => r,
                Err((_, errs)) => panic!("{code}.ftl parse failed: {errs:?}"),
            };
            let mut bundle = FluentBundle::new(vec![lang]);
            assert!(bundle.add_resource(res).is_ok());

            for line in EN_US.lines() {
                let trimmed = line.trim();
                if trimmed.is_empty() || trimmed.starts_with('#') {
                    continue;
                }
                if let Some((key, _)) = trimmed.split_once('=') {
                    let id = key.trim();
                    assert!(
                        bundle.get_message(id).is_some(),
                        "missing {code} translation key: {id}"
                    );
                }
            }
        }

        // Restore default English for any other tests on the same thread
        set_language("en-US");
        assert!(is_english());
    }
}
