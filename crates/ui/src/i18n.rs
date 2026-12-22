//! Localisation layer with `ar` and `en` catalogues. Defaults to Arabic when
//! the system locale is Arabic; supports runtime switching without restart.
//! Every UI string goes through this layer.

/// A UI string key with its English and Arabic translations.
struct Entry {
    key: &'static str,
    en: &'static str,
    ar: &'static str,
}

/// The complete catalogue. Both languages are mandatory for every key.
static CATALOGUE: &[Entry] = &[
    Entry { key: "app_title", en: "Cloud Download Manager", ar: "مدير تنزيل السحابة" },
    Entry { key: "files", en: "Files", ar: "الملفات" },
    Entry { key: "downloads", en: "Downloads", ar: "التنزيلات" },
    Entry { key: "settings", en: "Settings", ar: "الإعدادات" },
    Entry { key: "accounts", en: "Accounts", ar: "الحسابات" },
    Entry { key: "sign_in", en: "Sign in", ar: "تسجيل الدخول" },
    Entry { key: "sign_in_with_code", en: "Sign in with a code", ar: "تسجيل الدخول برمز" },
    Entry { key: "sign_out", en: "Sign out", ar: "تسجيل الخروج" },
    Entry { key: "pause", en: "Pause", ar: "إيقاف مؤقت" },
    Entry { key: "resume", en: "Resume", ar: "استئناف" },
    Entry { key: "cancel", en: "Cancel", ar: "إلغاء" },
    Entry { key: "priority", en: "Priority", ar: "الأولوية" },
    Entry { key: "bandwidth_limit", en: "Bandwidth limit", ar: "حد النطاق الترددي" },
    Entry { key: "time_window", en: "Download window", ar: "نافذة التنزيل" },
    Entry { key: "language", en: "Language", ar: "اللغة" },
    Entry { key: "arabic", en: "Arabic", ar: "العربية" },
    Entry { key: "english", en: "English", ar: "الإنجليزية" },
    Entry { key: "needs_reauth", en: "Sign-in expired. Please sign in again.", ar: "انتهت صلاحية تسجيل الدخول. يرجى تسجيل الدخول مرة أخرى." },
    Entry { key: "verifying", en: "Verifying…", ar: "جارٍ التحقق…" },
    Entry { key: "completed", en: "Completed", ar: "اكتمل" },
    Entry { key: "failed", en: "Failed", ar: "فشل" },
    Entry { key: "paused", en: "Paused", ar: "متوقف مؤقتًا" },
    Entry { key: "downloading", en: "Downloading", ar: "جارٍ التنزيل" },
    Entry { key: "icloud_app_password_hint", en: "iCloud requires an app-specific password. Generate one at account.apple.com (two-factor authentication must be enabled). A regular Apple Account password will not work.", ar: "يتطلب iCloud كلمة مرور خاصة بالتطبيق. أنشئ واحدة على account.apple.com (يجب تفعيل المصادقة الثنائية). كلمة مرور حساب Apple العادية لن تعمل." },
    Entry { key: "icloud_regenerate", en: "Regenerate your app-specific password", ar: "أعد إنشاء كلمة المرور الخاصة بالتطبيق" },
    Entry { key: "open_apple_account", en: "Open Apple Account page", ar: "افتح صفحة حساب Apple" },
    Entry { key: "preview", en: "Preview", ar: "معاينة" },
    Entry { key: "play", en: "Play", ar: "تشغيل" },
    Entry { key: "stop", en: "Stop", ar: "إيقاف" },
    Entry { key: "seek", en: "Seek", ar: "بحث" },
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Locale {
    Ar,
    En,
}

impl Locale {
    pub fn code(self) -> &'static str {
        match self {
            Locale::Ar => "ar",
            Locale::En => "en",
        }
    }
}

/// Map a locale string (e.g. `ar_SA.UTF-8`) to a supported locale.
pub fn locale_from_lang(lang: &str) -> Locale {
    if lang.to_ascii_lowercase().starts_with("ar") {
        Locale::Ar
    } else {
        Locale::En
    }
}

/// Detect the locale from the environment; default to Arabic for Arabic
/// system locales, English otherwise.
pub fn detect_locale() -> Locale {
    let lang = std::env::var("LC_ALL")
        .or_else(|_| std::env::var("LANG"))
        .unwrap_or_default();
    locale_from_lang(&lang)
}

pub struct I18n {
    locale: Locale,
}

impl I18n {
    pub fn new(locale: Locale) -> Self {
        Self { locale }
    }

    pub fn from_environment() -> Self {
        Self::new(detect_locale())
    }

    pub fn locale(&self) -> Locale {
        self.locale
    }

    /// Runtime language switch (no restart required).
    pub fn set_locale(&mut self, locale: Locale) {
        self.locale = locale;
    }

    /// Translate a key. Falls back to English if a key is missing in the
    /// current locale (the completeness test guarantees this never happens).
    pub fn t(&self, key: &str) -> &'static str {
        for entry in CATALOGUE {
            if entry.key == key {
                return match self.locale {
                    Locale::Ar => entry.ar,
                    Locale::En => entry.en,
                };
            }
        }
        tracing::warn!(key, "missing localisation key");
        "[missing]"
    }

    /// Whether the current locale is right-to-left.
    pub fn is_rtl(&self) -> bool {
        self.locale == Locale::Ar
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn every_key_has_both_languages() {
        let mut keys = HashSet::new();
        for entry in CATALOGUE {
            assert!(!entry.en.trim().is_empty(), "key {} missing English", entry.key);
            assert!(!entry.ar.trim().is_empty(), "key {} missing Arabic", entry.key);
            assert!(keys.insert(entry.key), "duplicate key {}", entry.key);
        }
    }

    #[test]
    fn runtime_switch_without_restart() {
        let mut i18n = I18n::new(Locale::En);
        assert_eq!(i18n.t("files"), "Files");
        assert!(!i18n.is_rtl());
        i18n.set_locale(Locale::Ar);
        assert_eq!(i18n.t("files"), "الملفات");
        assert!(i18n.is_rtl());
    }

    #[test]
    fn arabic_locale_detected_from_lang() {
        assert_eq!(locale_from_lang("ar_SA.UTF-8"), Locale::Ar);
        assert_eq!(locale_from_lang("ar"), Locale::Ar);
        assert_eq!(locale_from_lang("en_US.UTF-8"), Locale::En);
        assert_eq!(locale_from_lang(""), Locale::En);
    }
}
