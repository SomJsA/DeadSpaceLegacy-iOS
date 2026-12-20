/* This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. */
//! Language IDs are persistent. Never reorder the launcher choices or their banks.

// Matches Android HdTextLanguage. The Japanese bank contains placeholders.
const LANGUAGES: [(&str, &str); 8] = [
    ("CHS_CN", "zh-Hans,zh"),
    ("ENG_US", "en-US,en"),
    ("FRE_FR", "fr-FR,fr"),
    ("GER_DE", "de-DE,de"),
    ("ITA_IT", "it-IT,it"),
    ("KOR_KR", "ko-KR,ko"),
    ("SPA_ES", "es-ES,es"),
    ("ENG_US", "en-US,en"),
];

const ENGLISH: usize = 1;

pub(crate) fn language(index: u32) -> (&'static str, &'static str) {
    LANGUAGES.get(index as usize).copied().unwrap_or(LANGUAGES[ENGLISH])
}

fn resolve(tag: &str, preference: i32) -> u32 {
    if (0..LANGUAGES.len() as i32).contains(&preference) {
        return preference as u32;
    }
    let primary = tag.split(['-', '_']).next().unwrap_or_default();
    ["zh", "en", "fr", "de", "it", "ko", "es", "ja"]
        .iter()
        .position(|code| primary.eq_ignore_ascii_case(code))
        .unwrap_or(ENGLISH) as u32
}

// UIKit supplies a borrowed UTF-8 locale tag or null for this call only.
#[cfg(target_os = "ios")]
#[no_mangle]
pub unsafe extern "C" fn touchhle_ios_resolve_language(
    tag: *const std::ffi::c_char,
    preference: i32,
) -> u32 {
    let tag = if tag.is_null() {
        ""
    } else {
        unsafe { std::ffi::CStr::from_ptr(tag) }.to_str().unwrap_or_default()
    };
    resolve(tag, preference)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn automatic_uses_device_or_launcher_language_with_english_fallback() {
        for (tag, index, bank, locale) in [
            ("en-GB", 1, "ENG_US", "en-US,en"),
            ("zh-Hant-HK", 0, "CHS_CN", "zh-Hans,zh"),
            ("FR_CA", 2, "FRE_FR", "fr-FR,fr"),
            ("de", 3, "GER_DE", "de-DE,de"),
            ("it-IT", 4, "ITA_IT", "it-IT,it"),
            ("ko-KR", 5, "KOR_KR", "ko-KR,ko"),
            ("es-419", 6, "SPA_ES", "es-ES,es"),
            ("ja-JP", 7, "ENG_US", "en-US,en"),
            ("pt-BR", 1, "ENG_US", "en-US,en"),
            ("", 1, "ENG_US", "en-US,en"),
        ] {
            assert_eq!(resolve(tag, -1), index);
            assert_eq!(language(index), (bank, locale));
        }
    }

    #[test]
    fn explicit_choice_wins_even_for_zero_and_bad_preference_follows_device() {
        for index in 0..8 {
            assert_eq!(resolve("de-DE", index), index as u32);
        }
        assert_eq!(resolve("zh", 8), 0);
        assert_eq!(resolve("en", -2), 1);
        assert_eq!(language(u32::MAX), language(1));
    }
}
