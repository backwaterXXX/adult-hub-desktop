//! The `key: value` metadata block in an item overview.

use adult_hub_client::TvItem;

#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct ParsedOverview {
    pub(super) clean_overview: String,
    pub(super) channel: String,
    pub(super) source_url: String,
    pub(super) telegram_id: String,
}

pub(super) fn parse_overview_metadata(
    raw_overview: &str,
    raw_title: &str,
    display_title: &str,
) -> ParsedOverview {
    let mut parsed = ParsedOverview::default();
    let mut clean_lines = Vec::new();
    for raw_line in raw_overview.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let lower = line.to_lowercase();
        if lower.starts_with("kanał:")
            || lower.starts_with("kanal:")
            || lower.starts_with("channel:")
        {
            if let Some((_, val)) = line.split_once(':') {
                let trimmed = val.trim();
                if !trimmed.is_empty() && parsed.channel.is_empty() {
                    parsed.channel = trimmed.to_string();
                }
            }
            continue;
        }
        if lower.starts_with("video page:")
            || lower.starts_with("video url:")
            || lower.starts_with("strona wideo:")
            || lower.starts_with("url:")
            || lower.starts_with("source:")
        {
            if let Some((_, val)) = line.split_once(':') {
                let trimmed = val.trim();
                if !trimmed.is_empty() && parsed.source_url.is_empty() {
                    parsed.source_url = trimmed.to_string();
                }
            }
            continue;
        }
        if lower.starts_with("telegram id:")
            || lower.starts_with("telegram_id:")
            || lower.starts_with("id telegram:")
            || lower.starts_with("tg id:")
            || lower.starts_with("tg_id:")
            || lower.starts_with("msg id:")
            || lower.starts_with("message id:")
        {
            if let Some((_, val)) = line.split_once(':') {
                let trimmed = val.trim();
                let clean_val = trimmed.strip_prefix("telegram:").unwrap_or(trimmed).trim();
                let clean_lower = clean_val.to_ascii_lowercase();
                if !clean_val.is_empty()
                    && !clean_lower.starts_with("http://")
                    && !clean_lower.starts_with("https://")
                    && parsed.telegram_id.is_empty()
                {
                    parsed.telegram_id = clean_val.to_string();
                }
            }
            continue;
        }
        if lower.starts_with("tytuł:") || lower.starts_with("title:") {
            continue;
        }
        if line.eq_ignore_ascii_case(raw_title) || line.eq_ignore_ascii_case(display_title) {
            continue;
        }
        clean_lines.push(raw_line.trim_end());
    }
    parsed.clean_overview = clean_lines.join("\n").trim().to_string();
    parsed
}

/// Extracts the Telegram ID from a `TvItem`.
/// Inspects `provider_video_id` (stripping any `telegram:` prefix),
/// then `item.id` if it starts with `telegram:`,
/// and lastly an optional extracted overview ID.
pub fn resolve_item_telegram_id(
    item: &TvItem,
    overview_telegram_id: Option<&str>,
) -> Option<String> {
    if let Some(ref pvid) = item.provider_video_id {
        let clean = pvid.trim();
        let stripped = clean.strip_prefix("telegram:").unwrap_or(clean).trim();
        if !stripped.is_empty() {
            return Some(stripped.to_string());
        }
    }
    if let Some(stripped) = item.id.strip_prefix("telegram:") {
        let clean = stripped.trim();
        if !clean.is_empty() {
            return Some(clean.to_string());
        }
    }
    if let Some(from_ov) = overview_telegram_id {
        let clean = from_ov.trim();
        let stripped = clean.strip_prefix("telegram:").unwrap_or(clean).trim();
        if !stripped.is_empty() {
            return Some(stripped.to_string());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_resolve_item_telegram_id_from_provider_video_id() {
        let mut item = TvItem::new("library-guid-1234", "Sample Video");
        item.provider_video_id = Some("-100123456789:456:789".into());
        assert_eq!(
            resolve_item_telegram_id(&item, None),
            Some("-100123456789:456:789".to_string())
        );

        // Strips redundant telegram: prefix
        item.provider_video_id = Some("telegram:chan:999".into());
        assert_eq!(
            resolve_item_telegram_id(&item, None),
            Some("chan:999".to_string())
        );
    }

    #[test]
    fn test_resolve_item_telegram_id_from_id_prefix() {
        let item = TvItem::new("telegram:-100987654321:111:222", "Channel Video");
        assert_eq!(
            resolve_item_telegram_id(&item, None),
            Some("-100987654321:111:222".to_string())
        );
    }

    #[test]
    fn test_resolve_item_telegram_id_from_overview() {
        let item = TvItem::new("regular-id-777", "Overview ID Video");
        assert_eq!(
            resolve_item_telegram_id(&item, Some("5551234")),
            Some("5551234".to_string())
        );
        // Strips redundant prefix
        assert_eq!(
            resolve_item_telegram_id(&item, Some("telegram:5551234")),
            Some("5551234".to_string())
        );
    }

    #[test]
    fn test_resolve_item_telegram_id_empty_for_regular_media() {
        let item = TvItem::new("regular-id-888", "Standard Movie");
        assert_eq!(resolve_item_telegram_id(&item, None), None);
    }

    #[test]
    fn test_parse_overview_metadata_extracts_fields_and_strips_titles() {
        let raw = "\
Kanał: @example_chan
Strona wideo: https://example.com/watch/42
ID Telegram: telegram:987654
Tytuł: Duplicate Title
Sample Title
Actual description line 1.
Actual description line 2.
";
        let parsed = parse_overview_metadata(raw, "Sample Title", "Sample Title");
        assert_eq!(parsed.channel, "@example_chan");
        assert_eq!(parsed.source_url, "https://example.com/watch/42");
        assert_eq!(parsed.telegram_id, "987654");
        assert_eq!(
            parsed.clean_overview,
            "Actual description line 1.\nActual description line 2."
        );
    }
}
