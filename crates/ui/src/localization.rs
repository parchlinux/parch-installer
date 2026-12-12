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
        let (locale, source) = if is_persian {
            (langid!("fa-IR"), FA_IR)
        } else {
            (langid!("en-US"), EN_US)
        };

        gtk4::Widget::set_default_direction(if is_persian {
            gtk4::TextDirection::Rtl
        } else {
            gtk4::TextDirection::Ltr
        });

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
        Self { bundle }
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

/// Formats a Fluent message, returning its identifier if no translation exists.
pub fn tr(id: &str) -> String {
    LOCALIZER.with(|localizer| localizer.borrow().text(id, &[]))
}

/// Formats a Fluent message with named string substitutions.
pub fn tr_args(id: &str, values: &[(&str, &str)]) -> String {
    LOCALIZER.with(|localizer| localizer.borrow().text(id, values))
}
