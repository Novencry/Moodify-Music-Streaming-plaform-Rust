//! Interface translations for the six shipped locales
//! (`fil`, `ceb`, `es`, `id`, `ja`, `ko`) plus English sources.
//!
//! The C++ app ships Qt Linguist `.ts` files under `translations/`
//! and installs them with `QTranslator` keyed by the
//! `moodify/language` setting (empty = system locale). This module
//! embeds the same `.ts` files, parses their `<message>` entries at
//! first use, and looks translations up by English source string
//! (context-insensitive, first occurrence wins — the same source
//! string translates consistently across the C++ contexts we use).

use std::collections::HashMap;
use std::sync::OnceLock;

pub const UI_LANGUAGES: [&str; 8] = ["", "en", "fil", "ceb", "es", "id", "ja", "ko"];
pub const LANGUAGE_LABELS: [&str; 8] = [
    "System default",
    "English",
    "Filipino",
    "Bisaya",
    "Español",
    "Bahasa Indonesia",
    "\u{65e5}\u{672c}\u{8a9e}",
    "\u{D55C}\u{AD6D}\u{C5B4}",
];

const KNOWN: [&str; 7] = ["en", "fil", "ceb", "es", "id", "ja", "ko"];

/// Resolves a settings language code (or empty for system) to a
/// concrete locale code, falling back to English.
pub fn resolve_locale(setting: &str) -> String {
    let trimmed = setting.trim();
    let code = if trimmed.is_empty() {
        system_language()
    } else {
        trimmed.to_string()
    };
    let primary = code.split(['_', '-']).next().unwrap_or("en").to_lowercase();
    if KNOWN.contains(&primary.as_str()) {
        primary
    } else {
        "en".to_string()
    }
}

fn system_language() -> String {
    for var in ["LANGUAGE", "LC_ALL", "LANG"] {
        if let Ok(value) = std::env::var(var) {
            if !value.trim().is_empty() {
                return value;
            }
        }
    }
    String::new()
}

pub fn translate(locale_code: &str, source: &str) -> String {
    if locale_code == "en" || !KNOWN.contains(&locale_code) {
        return source.to_string();
    }
    match table_for(locale_code).get(source) {
        Some(translated) if !translated.is_empty() => translated.clone(),
        _ => source.to_string(),
    }
}

fn table_for(code: &str) -> &'static HashMap<String, String> {
    static TABLES: OnceLock<std::sync::Mutex<HashMap<String, &'static HashMap<String, String>>>> =
        OnceLock::new();
    let tables = TABLES.get_or_init(|| std::sync::Mutex::new(HashMap::new()));
    let mut guard = tables.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(table) = guard.get(code) {
        return table;
    }
    let table: &'static HashMap<String, String> = Box::leak(Box::new(match code {
        "fil" => parse_ts(include_str!("../../../../translations/moodify_fil.ts")),
        "ceb" => parse_ts(include_str!("../../../../translations/moodify_ceb.ts")),
        "es" => parse_ts(include_str!("../../../../translations/moodify_es.ts")),
        "id" => parse_ts(include_str!("../../../../translations/moodify_id.ts")),
        "ja" => parse_ts(include_str!("../../../../translations/moodify_ja.ts")),
        "ko" => parse_ts(include_str!("../../../../translations/moodify_ko.ts")),
        _ => HashMap::new(),
    }));
    guard.insert(code.to_string(), table);
    table
}

/// Parses a Qt `.ts` document into source → translation entries.
pub fn parse_ts(xml: &str) -> HashMap<String, String> {
    let mut out: HashMap<String, String> = HashMap::new();
    let mut rest = xml;
    while let Some(message_start) = rest.find("<message") {
        let after = &rest[message_start..];
        let Some(message_end) = after.find("</message>") else {
            break;
        };
        let block = &after[..message_end];
        if let (Some(source), Some(translation)) = (
            extract_tag(block, "source"),
            extract_tag(block, "translation"),
        ) {
            let source = xml_unescape(&source);
            let translation = xml_unescape(&translation);
            if !source.is_empty() && !translation.is_empty() {
                out.entry(source).or_insert(translation);
            }
        }
        rest = &after[message_end + "</message>".len()..];
    }
    out
}

fn extract_tag(block: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}");
    let start = block.find(&open)?;
    let content_start = block[start..].find('>')? + start + 1;
    let close = format!("</{tag}>");
    let end = block[content_start..].find(&close)? + content_start;
    Some(block[content_start..end].to_string())
}

pub fn xml_unescape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '&' {
            out.push(ch);
            continue;
        }
        let mut entity = String::new();
        let mut terminated = false;
        for next in chars.by_ref() {
            if next == ';' {
                terminated = true;
                break;
            }
            entity.push(next);
            if entity.len() > 12 {
                break;
            }
        }
        if !terminated {
            out.push('&');
            out.push_str(&entity);
            continue;
        }
        match entity.as_str() {
            "amp" => out.push('&'),
            "lt" => out.push('<'),
            "gt" => out.push('>'),
            "quot" => out.push('"'),
            "apos" => out.push('\''),
            _ => {
                if let Some(hex) = entity
                    .strip_prefix("#x")
                    .or_else(|| entity.strip_prefix("#X"))
                {
                    if let Ok(value) = u32::from_str_radix(hex, 16) {
                        out.push(char::from_u32(value).unwrap_or('\u{fffd}'));
                        continue;
                    }
                } else if let Some(dec) = entity.strip_prefix('#') {
                    if let Ok(value) = dec.parse::<u32>() {
                        out.push(char::from_u32(value).unwrap_or('\u{fffd}'));
                        continue;
                    }
                }
                out.push('&');
                out.push_str(&entity);
                out.push(';');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_known_and_system_codes() {
        assert_eq!(resolve_locale("es"), "es");
        assert_eq!(resolve_locale("es_ES"), "es");
        assert_eq!(resolve_locale("fil-PH"), "fil");
        assert_eq!(resolve_locale("xx"), "en");
        assert_eq!(resolve_locale("en"), "en");
    }

    #[test]
    fn parses_ts_entities_and_entries() {
        let xml = r#"<TS><context><name>SettingsPage</name>
        <message><source>Settings</source><translation>Configuraci&#243;n</translation></message>
        <message><source>Fish &amp; Chips</source><translation>Pescado &amp; papas</translation></message>
        <message><source>Empty</source><translation></translation></message>
        </context></TS>"#;
        let table = parse_ts(xml);
        assert_eq!(
            table.get("Settings").map(|s| s.as_str()),
            Some("Configuración")
        );
        assert_eq!(
            table.get("Fish & Chips").map(|s| s.as_str()),
            Some("Pescado & papas")
        );
        assert!(!table.contains_key("Empty"));
    }

    #[test]
    fn bundled_spanish_table_translates_known_strings() {
        let translated = translate("es", "Settings");
        assert_ne!(translated, "Settings", "es table should translate Settings");
        assert_eq!(translate("en", "Settings"), "Settings");
        // Unknown strings fall back to the source.
        assert_eq!(
            translate("es", "zzz-not-a-real-string-zzz"),
            "zzz-not-a-real-string-zzz"
        );
    }
}
