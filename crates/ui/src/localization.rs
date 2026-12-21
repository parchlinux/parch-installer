use fluent::{FluentArgs, FluentBundle, FluentResource};
use std::cell::RefCell;
use std::sync::LazyLock;
use unic_langid::{langid, LanguageIdentifier};

include!(concat!(env!("OUT_DIR"), "/catalogs.rs"));

pub struct LanguageOption {
    pub code: &'static str,
    pub native_name: &'static str,
    pub is_rtl: bool,
}

fn language_options_from(catalogs: &[(&'static str, &'static str)]) -> Vec<LanguageOption> {
    catalogs
        .iter()
        .filter(|(code, _)| parse_locale(code).is_some())
        .map(|&(code, source)| {
            let metadata = parse_catalog_metadata(source);
            LanguageOption {
                code,
                native_name: metadata.name.unwrap_or(code),
                is_rtl: metadata.is_rtl,
            }
        })
        .collect()
}

/// Supported UI languages shown in the language selector menu.
pub static SUPPORTED_LANGUAGES: LazyLock<Vec<LanguageOption>> =
    LazyLock::new(|| language_options_from(CATALOGS));

/// Returns the discovered UI languages in stable catalog order.
pub fn supported_languages() -> &'static [LanguageOption] {
    SUPPORTED_LANGUAGES.as_slice()
}

thread_local! {
    static LOCALIZER: RefCell<Localizer> = RefCell::new(Localizer::new("en-US"));
}

struct CatalogMetadata<'a> {
    name: Option<&'a str>,
    is_rtl: bool,
}

fn parse_catalog_metadata(source: &str) -> CatalogMetadata<'_> {
    let mut metadata = CatalogMetadata {
        name: None,
        is_rtl: false,
    };
    for line in source.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !trimmed.starts_with('#') {
            break;
        }
        if let Some(value) = trimmed.strip_prefix("### language-name:") {
            let value = value.trim();
            if !value.is_empty() {
                metadata.name = Some(value);
            }
        } else if let Some(value) = trimmed.strip_prefix("### language-direction:") {
            metadata.is_rtl = value.trim().eq_ignore_ascii_case("rtl");
        }
    }
    metadata
}

fn parse_locale(input: &str) -> Option<LanguageIdentifier> {
    let base = input.trim().split(['.', '@']).next()?.replace('_', "-");
    if base.is_empty() {
        return None;
    }
    base.parse().ok()
}

fn find_english_catalog<'a>(catalogs: &[(&'a str, &'a str)]) -> Option<(&'a str, &'a str)> {
    let english = langid!("en-US");
    catalogs
        .iter()
        .copied()
        .find(|(code, _)| parse_locale(code).is_some_and(|id| id == english))
        .or_else(|| {
            catalogs
                .iter()
                .copied()
                .find(|(code, _)| parse_locale(code).is_some_and(|id| id.language.as_str() == "en"))
        })
}

fn select_catalog<'a>(
    catalogs: &[(&'a str, &'a str)],
    requested: &str,
) -> Option<(&'a str, &'a str)> {
    if let Some(requested) = parse_locale(requested) {
        if let Some(entry) = catalogs
            .iter()
            .copied()
            .find(|(code, _)| parse_locale(code).is_some_and(|id| id == requested))
        {
            return Some(entry);
        }
        if let Some(entry) = catalogs.iter().copied().find(|(code, _)| {
            parse_locale(code).is_some_and(|id| id.language == requested.language)
        }) {
            return Some(entry);
        }
    }
    find_english_catalog(catalogs)
}

struct Localizer {
    locale_code: &'static str,
    is_rtl: bool,
    bundle: FluentBundle<FluentResource>,
    english_bundle: Option<FluentBundle<FluentResource>>,
}

fn build_bundle(
    source: &str,
    locale: LanguageIdentifier,
    is_rtl: bool,
) -> FluentBundle<FluentResource> {
    let mut bundle = FluentBundle::new(vec![locale]);
    // Only RTL languages need Fluent BiDi isolation marks around substituted variables.
    bundle.set_use_isolating(is_rtl);
    let resource = match FluentResource::try_new(source.to_owned()) {
        Ok(resource) => resource,
        Err((resource, errors)) => {
            tracing::error!(?errors, "failed to parse Fluent messages");
            resource
        }
    };
    if let Err(errors) = bundle.add_resource(resource) {
        tracing::error!(?errors, "failed to add Fluent messages");
    }
    bundle
}

fn format_message(
    bundle: &FluentBundle<FluentResource>,
    id: &str,
    values: &[(&str, &str)],
) -> Option<String> {
    let message = bundle.get_message(id)?;
    let pattern = message.value()?;

    let mut args = FluentArgs::new();
    for (key, value) in values {
        args.set(*key, *value);
    }
    let mut errors = Vec::new();
    let formatted =
        bundle.format_pattern(pattern, (!values.is_empty()).then_some(&args), &mut errors);
    Some(formatted.into_owned())
}

impl Localizer {
    fn new(requested: &str) -> Self {
        Self::from_catalogs(requested, CATALOGS)
    }

    fn from_catalogs(requested: &str, catalogs: &[(&'static str, &'static str)]) -> Self {
        let selected = select_catalog(catalogs, requested);
        let (locale_code, source) = selected.unwrap_or(("en-US", ""));
        let metadata = parse_catalog_metadata(source);
        let locale = parse_locale(locale_code).unwrap_or_else(|| langid!("en-US"));

        let (english_code, english_source) =
            find_english_catalog(catalogs).unwrap_or(("en-US", ""));
        let english_locale = parse_locale(english_code).unwrap_or_else(|| langid!("en-US"));

        if gtk4::is_initialized() {
            gtk4::Widget::set_default_direction(if metadata.is_rtl {
                gtk4::TextDirection::Rtl
            } else {
                gtk4::TextDirection::Ltr
            });
        }

        let bundle = build_bundle(source, locale, metadata.is_rtl);
        let english_bundle = (locale_code != english_code || metadata.is_rtl)
            .then(|| build_bundle(english_source, english_locale, false));
        Self {
            locale_code,
            is_rtl: metadata.is_rtl,
            bundle,
            english_bundle,
        }
    }

    fn text(&self, id: &str, values: &[(&str, &str)]) -> String {
        format_message(&self.bundle, id, values)
            .or_else(|| {
                self.english_bundle
                    .as_ref()
                    .and_then(|bundle| format_message(bundle, id, values))
            })
            .unwrap_or_else(|| id.to_owned())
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
    fn parses_metadata_and_posix_locales() {
        let metadata = parse_catalog_metadata(
            "### language-name: 日本語\n### language-direction: rtl\n\nstep-welcome = ようこそ\n",
        );
        assert_eq!(metadata.name, Some("日本語"));
        assert!(metadata.is_rtl);

        let defaults = parse_catalog_metadata("### language-direction: sideways\n\nkey = value\n");
        assert_eq!(defaults.name, None);
        assert!(!defaults.is_rtl);

        assert_eq!(
            parse_locale("de_DE.UTF-8@euro").map(|id| id.to_string()),
            Some("de-DE".to_owned())
        );
        assert_eq!(
            parse_locale("fa_IR").map(|id| id.to_string()),
            Some("fa-IR".to_owned())
        );
        assert!(parse_locale("not a locale").is_none());
        assert!(parse_locale("").is_none());
    }

    #[test]
    fn selects_catalog_with_generic_fallback_and_partial_messages() {
        let catalogs: &[(&'static str, &'static str)] = &[
            (
                "de-DE",
                "### language-name: Deutsch\npartial = Nur Deutsch\n",
            ),
            (
                "en-US",
                "### language-name: English\nstep-welcome = Welcome\nfallback = English fallback\n",
            ),
            (
                "fa-IR",
                "### language-name: فارسی\n### language-direction: rtl\nstep-welcome = خوش\u{200c}آمدید\n",
            ),
        ];

        assert_eq!(
            select_catalog(catalogs, "fa_IR.UTF-8").map(|(code, _)| code),
            Some("fa-IR")
        );
        assert_eq!(
            select_catalog(catalogs, "de_AT").map(|(code, _)| code),
            Some("de-DE")
        );
        assert_eq!(
            select_catalog(catalogs, "xx-YY").map(|(code, _)| code),
            Some("en-US")
        );

        let partial = Localizer::from_catalogs("de-DE", catalogs);
        assert_eq!(partial.locale_code, "de-DE");
        assert!(!partial.is_rtl);
        assert!(partial.english_bundle.is_some());
        assert_eq!(partial.text("partial", &[]), "Nur Deutsch");
        assert_eq!(partial.text("fallback", &[]), "English fallback");
        assert_eq!(partial.text("missing-id", &[]), "missing-id");

        let english = Localizer::from_catalogs("en-US", catalogs);
        assert_eq!(english.locale_code, "en-US");
        assert!(english.english_bundle.is_none());
        assert_eq!(english.text("fallback", &[]), "English fallback");

        let rtl = Localizer::from_catalogs("fa-IR", catalogs);
        assert!(rtl.is_rtl);
        assert_eq!(rtl.text("step-welcome", &[]), "خوش\u{200c}آمدید");
        assert_eq!(rtl.text("fallback", &[]), "English fallback");
    }

    #[test]
    fn filters_invalid_locale_stems_from_menu() {
        let catalogs: &[(&'static str, &'static str)] = &[
            ("not a locale", "### language-name: Invalid\n"),
            ("de-AT", "### language-direction: rtl\n"),
            ("ja-JP", "### language-name: 日本語\n"),
        ];

        let options = language_options_from(catalogs);
        let codes: Vec<&str> = options.iter().map(|option| option.code).collect();
        assert_eq!(codes, ["de-AT", "ja-JP"]);
        assert_eq!(options[0].native_name, "de-AT");
        assert!(options[0].is_rtl);
        assert_eq!(options[1].native_name, "日本語");
        assert!(!options[1].is_rtl);
    }

    #[test]
    fn discovered_catalogs_and_language_behavior() {
        let codes: Vec<&str> = CATALOGS.iter().map(|(code, _)| *code).collect();
        assert!(!codes.is_empty());
        assert!(codes.windows(2).all(|pair| pair[0] <= pair[1]));
        for (code, source) in CATALOGS {
            assert!(
                FluentResource::try_new((*source).to_owned()).is_ok(),
                "{code}.ftl failed to parse"
            );
        }

        let languages = supported_languages();
        let valid_count = CATALOGS
            .iter()
            .filter(|(code, _)| parse_locale(code).is_some())
            .count();
        assert_eq!(languages.len(), valid_count);
        assert!(languages
            .iter()
            .any(|l| { l.code == "en-US" && l.native_name == "English" && !l.is_rtl }));
        assert!(languages
            .iter()
            .any(|l| l.code == "fa-IR" && l.native_name == "فارسی" && l.is_rtl));
        assert!(languages
            .iter()
            .any(|l| l.code == "ja-JP" && l.native_name == "日本語" && !l.is_rtl));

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

        set_language("de_DE.UTF-8");
        assert_eq!(current_language(), "de-DE");
        assert!(!is_english());
        assert!(!is_rtl());
        assert_eq!(tr("step-welcome"), "Willkommen");

        set_language("zh-CN");
        assert_eq!(current_language(), "zh-CN");
        assert!(!is_english());
        assert!(!is_rtl());
        assert_eq!(tr("step-welcome"), "欢迎");

        set_language("ja-JP");
        assert_eq!(current_language(), "ja-JP");
        assert!(!is_rtl());
        assert_eq!(tr("step-welcome"), "ようこそ");

        set_language("xx-YY");
        assert_eq!(current_language(), "en-US");
        assert!(is_english());
        assert!(!is_rtl());
        assert_eq!(tr("step-welcome"), "Welcome");

        set_language("en-US");
        assert!(is_english());
    }
}
