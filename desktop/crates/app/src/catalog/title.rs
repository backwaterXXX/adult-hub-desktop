//! Title derivation: explicit titles, metadata, source context and the neutral
//! fallback used when nothing else is available.
use adult_hub_client::TvItem;

fn titlecase(s: &str) -> String {
    let mut result = String::with_capacity(s.len());
    let mut capitalize_next = true;
    for c in s.chars() {
        if c.is_whitespace() {
            capitalize_next = true;
            result.push(c);
        } else if capitalize_next {
            result.extend(c.to_uppercase());
            capitalize_next = false;
        } else {
            result.extend(c.to_lowercase());
        }
    }
    result
}

pub fn is_decorative_emoji(c: char) -> bool {
    let u = c as u32;
    matches!(
        u,
        0x1F300..=0x1FAFF
            | 0x2600..=0x27BF
            | 0xFE00..=0xFE0F
    )
}

pub fn extract_title_tags_and_clean_title(raw_title: &str) -> (String, Vec<String>) {
    let mut extracted_tags = Vec::new();
    let mut cleaned_words = Vec::new();

    for word in raw_title.split_whitespace() {
        let trimmed_word = word.trim_matches(|c: char| is_decorative_emoji(c));
        if trimmed_word.starts_with('#') && trimmed_word.len() > 1 {
            let tag_candidate = trimmed_word
                .trim_start_matches('#')
                .trim_matches(|c: char| !c.is_alphanumeric() && c != '_');
            if (tag_candidate.chars().any(|c| c.is_alphabetic())
                || tag_candidate.eq_ignore_ascii_case("4k")
                || tag_candidate.eq_ignore_ascii_case("8k")
                || tag_candidate.eq_ignore_ascii_case("vr"))
                && !tag_candidate.is_empty()
            {
                let tag_lower = tag_candidate.to_lowercase();
                if !extracted_tags.contains(&tag_lower) {
                    extracted_tags.push(tag_lower);
                }
                continue;
            }
        }
        if !word.is_empty() && word.chars().all(is_decorative_emoji) {
            continue;
        }
        let cleaned = word.trim_matches(is_decorative_emoji);
        if !cleaned.is_empty() {
            cleaned_words.push(cleaned);
        }
    }

    let mut clean_title = cleaned_words.join(" ");
    clean_title = clean_title
        .trim_matches(|c: char| is_decorative_emoji(c) || c == '-' || c == '|' || c == ':')
        .trim()
        .to_string();

    if clean_title.is_empty() {
        clean_title = raw_title.trim().to_string();
    }

    (clean_title, extracted_tags)
}

/// Title built from metadata: performers, then studio, then year.
fn title_from_metadata(item: &TvItem) -> Option<String> {
    if !item.people.is_empty() {
        let performers: Vec<String> = item
            .people
            .iter()
            .filter(|p| {
                p.person_type
                    .as_deref()
                    .is_none_or(|k| k.eq_ignore_ascii_case("actor"))
            })
            .take(2)
            .map(|p| p.name.clone())
            .collect();
        if !performers.is_empty() {
            let perf_str = performers.join(" & ");
            if let Some(studio) = item.studios.first().filter(|s| !s.trim().is_empty()) {
                return Some(format!("{perf_str} - {studio}"));
            }
            if let Some(year) = item.year {
                return Some(format!("{perf_str} ({year})"));
            }
            return Some(perf_str);
        }
    }
    if let Some(studio) = item.studios.first().filter(|s| !s.trim().is_empty()) {
        if let Some(year) = item.year {
            return Some(format!("{studio} ({year})"));
        }
        return Some(format!("{studio} Video"));
    }

    None
}

/// Title built from the provider context (telegram channel id, provider name).
fn title_from_source_context(item: &TvItem) -> Option<String> {
    // 3. Kanał lub źródło wraz z datą albo innym dostępnym kontekstem
    let tg_source = if item.id.starts_with("telegram:") {
        Some(item.id.as_str())
    } else if let Some(ref pid) = item.provider_video_id {
        Some(pid.as_str())
    } else if item.is_telegram() {
        Some(item.id.as_str())
    } else {
        None
    };
    if let Some(source) = tg_source {
        let clean_source = source.strip_prefix("telegram:").unwrap_or(source);
        let parts: Vec<&str> = clean_source.split(':').collect();
        if parts.len() >= 2 {
            let channel_raw = parts[0].replace(['_', '-'], " ");
            let channel = titlecase(&channel_raw);
            let msg_id = parts[1];
            if !channel.is_empty() {
                if let Some(year) = item.year {
                    return Some(format!("{channel} ({year}) #{msg_id}"));
                }
                return Some(format!("{channel} #{msg_id}"));
            }
        }
    }
    if let Some(provider) = item.source_provider.as_deref() {
        if let Some(year) = item.year {
            return Some(format!("{provider} ({year})"));
        }
    }

    None
}

pub(crate) fn display_title(item: &TvItem) -> String {
    let title = item.title.trim();
    let is_hash = |s: &str| -> bool {
        let clean = s.trim();
        (clean.len() >= 24 && clean.chars().all(|c| c.is_ascii_hexdigit()))
            || (clean.len() == 36 && clean.chars().filter(|&c| c == '-').count() == 4)
    };

    // 1. Valid explicit title
    if !title.is_empty()
        && title != item.id
        && !is_hash(title)
        && !title.starts_with("telegram:")
        && !title.starts_with("direct:")
        && !title.eq_ignore_ascii_case("untitled")
        && !title.eq_ignore_ascii_case("untitled video")
        && !title.eq_ignore_ascii_case("telegram")
        && !title.eq_ignore_ascii_case("direct")
    {
        let (cleaned, _) = extract_title_tags_and_clean_title(title);
        if let Some(pos) = cleaned.rfind('.') {
            let ext = &cleaned[pos + 1..];
            if matches!(
                ext.to_ascii_lowercase().as_str(),
                "mp4" | "mkv" | "avi" | "mov" | "webm" | "ts" | "m4v" | "wmv"
            ) {
                let stem = &cleaned[..pos];
                if !stem.is_empty() && !is_hash(stem) {
                    return stem.replace(['_', '.'], " ").trim().to_string();
                }
            }
        }
        if !cleaned.is_empty() && !is_hash(&cleaned) {
            return cleaned;
        }
    }

    // 2. Readable title derived from metadata (performers, studio, year)
    if let Some(title) = title_from_metadata(item) {
        return title;
    }

    // 3. Sensowna nazwa pliku z item.id, provider_video_id lub ścieżki
    for source in [&item.id, item.provider_video_id.as_deref().unwrap_or("")] {
        let source_id = source.strip_prefix("direct:").unwrap_or(source);
        if let Some(pos) = source_id.rfind('.') {
            let ext = &source_id[pos + 1..];
            if matches!(
                ext.to_ascii_lowercase().as_str(),
                "mp4" | "mkv" | "avi" | "mov" | "webm" | "ts" | "m4v" | "wmv"
            ) {
                let filename = source_id[..pos]
                    .rsplit(['/', '\\'])
                    .next()
                    .unwrap_or(&source_id[..pos]);
                if !filename.is_empty() && !is_hash(filename) {
                    return filename.replace(['_', '.'], " ").trim().to_string();
                }
            }
        }
    }

    // 4. Kanał lub źródło wraz z datą albo innym dostępnym kontekstem
    if let Some(title) = title_from_source_context(item) {
        return title;
    }

    // 5. Neutralna nazwa z krótkim rozróżniającym oznaczeniem jako ostateczność
    let short_marker = if let Some(pos) = item.id.rfind(':') {
        &item.id[pos + 1..]
    } else if item.id.len() >= 6 {
        &item.id[..6]
    } else {
        &item.id
    };
    if !short_marker.is_empty() && short_marker != "sample" {
        format!("Video #{short_marker}")
    } else {
        "Video".to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::super::make_sample_person;
    use super::*;

    #[test]
    fn hashes_and_identifiers_use_a_neutral_card_title() {
        let item = TvItem {
            id: "telegram:channel:123".into(),
            title: "8b61a0c8267a2e346d96e68b07d94354".into(),
            ..Default::default()
        };
        assert_eq!(display_title(&item), "Channel #123");
        let hash_only = TvItem {
            id: "8b61a0c8267a2e346d96e68b07d94354".into(),
            title: "8b61a0c8267a2e346d96e68b07d94354".into(),
            ..Default::default()
        };
        assert_eq!(display_title(&hash_only), "Video #8b61a0");
        let filename_item = TvItem {
            id: "sample.mp4".into(),
            title: "my_summer_video.mp4".into(),
            ..Default::default()
        };
        assert_eq!(display_title(&filename_item), "my summer video");
        let named = TvItem {
            title: "A named film".into(),
            ..item
        };
        assert_eq!(display_title(&named), "A named film");
    }

    #[test]
    fn test_extract_title_tags_and_clean_decorative_emojis() {
        let raw = "🔥 Cyberpunk Odyssey: Midnight Run 🎬 #cyberpunk #neon #4k";
        let (clean, tags) = extract_title_tags_and_clean_title(raw);
        assert_eq!(clean, "Cyberpunk Odyssey: Midnight Run");
        assert_eq!(tags, vec!["cyberpunk", "neon", "4k"]);

        // Preserves series numbers like Scene #1
        let scene = "Night Drive Scene #1";
        let (clean_scene, tags_scene) = extract_title_tags_and_clean_title(scene);
        assert_eq!(clean_scene, "Night Drive Scene #1");
        assert!(tags_scene.is_empty());

        // Preserves legitimate punctuation and special chars
        let punct = "Rock & Roll: The Movie - Part 2 (Director's Cut)";
        let (clean_punct, tags_punct) = extract_title_tags_and_clean_title(punct);
        assert_eq!(
            clean_punct,
            "Rock & Roll: The Movie - Part 2 (Director's Cut)"
        );
        assert!(tags_punct.is_empty());
    }

    #[test]
    fn title_helpers_split_metadata_from_source_context() {
        let perf_item = TvItem {
            id: "uuid-123".into(),
            title: String::new(),
            people: vec![make_sample_person("Eva Green")],
            studios: vec!["Lust Cinema".into()],
            ..Default::default()
        };
        assert_eq!(
            title_from_metadata(&perf_item).as_deref(),
            Some("Eva Green - Lust Cinema")
        );
        assert_eq!(title_from_source_context(&perf_item), None);

        let ch_item = TvItem {
            id: "telegram:neon_pulse:456".into(),
            title: String::new(),
            year: Some(2026),
            ..Default::default()
        };
        assert_eq!(title_from_metadata(&ch_item), None);
        assert_eq!(
            title_from_source_context(&ch_item).as_deref(),
            Some("Neon Pulse (2026) #456")
        );
    }

    #[test]
    fn test_fallback_title_precedence() {
        // 1. Metadata: performers
        let perf_item = TvItem {
            id: "uuid-123".into(),
            title: "".into(),
            people: vec![make_sample_person("Eva Green")],
            studios: vec!["Lust Cinema".into()],
            ..Default::default()
        };
        assert_eq!(display_title(&perf_item), "Eva Green - Lust Cinema");

        // 2. Sensible filename
        let file_item = TvItem {
            id: "/media/videos/exclusive_special.mp4".into(),
            title: "".into(),
            ..Default::default()
        };
        assert_eq!(display_title(&file_item), "exclusive special");

        // 3. Channel with date
        let ch_item = TvItem {
            id: "telegram:neon_pulse:456".into(),
            title: "".into(),
            year: Some(2026),
            ..Default::default()
        };
        assert_eq!(display_title(&ch_item), "Neon Pulse (2026) #456");

        // 4. Fallback short marker
        let fallback = TvItem {
            id: "2f0a29deadbeef".into(),
            title: "".into(),
            ..Default::default()
        };
        assert_eq!(display_title(&fallback), "Video #2f0a29");

        // 5. Telegram title rejection and provider_video_id fallback
        let tg_raw = TvItem {
            id: "007644c9fd474ad0f074454f3b9e8645".into(),
            title: "telegram".into(),
            provider_video_id: Some("lpsgpremium:9354:4935958067910018798".into()),
            ..Default::default()
        };
        assert_eq!(display_title(&tg_raw), "Lpsgpremium #9354");

        let tg_no_provider = TvItem {
            id: "007644c9fd474ad0f074454f3b9e8645".into(),
            title: "telegram".into(),
            ..Default::default()
        };
        assert_eq!(display_title(&tg_no_provider), "Video #007644");
    }
}
