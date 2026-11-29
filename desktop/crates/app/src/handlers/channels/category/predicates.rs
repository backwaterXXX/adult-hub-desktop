//! Pure decisions the channel category path makes: the sidebar index and names,
//! which channel a saved name selects, page top-up and the error text.

use adult_hub_client::CategoryDto;
use std::collections::HashMap;

/// How many extra pages the worker fetches before it shows an empty grid.
pub(super) const MAX_CHANNEL_FILL_ATTEMPTS: usize = 3;

/// Title→id index for every category the Resolver returned, hidden or not.
pub(super) fn category_id_index(categories: &[CategoryDto]) -> HashMap<String, String> {
    categories
        .iter()
        .map(|category| (category.title.clone(), category.id.clone()))
        .collect()
}

/// Sidebar entries for the categories the user has not hidden, in server order.
pub(super) fn visible_category_titles(
    categories: &[CategoryDto],
    hidden: &[String],
) -> Vec<String> {
    categories
        .iter()
        .filter(|category| !hidden.iter().any(|id| id == &category.id))
        .map(|category| category.title.clone())
        .collect()
}

/// The Resolver id for a sidebar entry, matched case-insensitively like the
/// channel switch does.
pub(super) fn channel_category_id(categories: &[CategoryDto], title: &str) -> Option<String> {
    categories
        .iter()
        .find(|category| category.title.eq_ignore_ascii_case(title))
        .map(|category| category.id.clone())
}

/// Whether a saved channel name is still offered by the sidebar. "All Channels"
/// is a placeholder, not a channel, so it never counts as restored.
pub(super) fn saved_channel_is_available(names: &[String], saved: &str) -> bool {
    names
        .iter()
        .any(|name| name.eq_ignore_ascii_case(saved) && !name.eq_ignore_ascii_case("all channels"))
}

/// A filtered page can come back empty while the server still has rows, so the
/// worker keeps asking for the next page a bounded number of times.
pub(super) fn channel_fill_should_fetch(visible: usize, has_more: bool, attempts: usize) -> bool {
    visible == 0 && has_more && attempts < MAX_CHANNEL_FILL_ATTEMPTS
}

/// Text for a failed single-channel load: an access denial is explained,
/// everything else shows the Resolver detail.
pub(super) fn channel_load_error_message(kind: &str, details: &str) -> String {
    if kind == "access-denied" {
        "Access to this channel was denied. Check the Resolver connection and try again.".to_owned()
    } else {
        details.to_owned()
    }
}

/// Text for a failed first grid load.
pub(super) fn initial_channel_error_message(kind: &str) -> String {
    if kind == "access-denied" {
        "The Resolver denied access. Check the account and permissions configured for this channel."
            .to_owned()
    } else if !kind.is_empty() {
        "Channel data could not be loaded. Check the Resolver connection and retry.".to_owned()
    } else {
        String::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn category(id: &str, title: &str) -> CategoryDto {
        CategoryDto {
            id: id.into(),
            title: title.into(),
            slug: None,
            url: String::new(),
        }
    }

    #[test]
    fn category_index_keeps_every_category_including_hidden_ones() {
        let categories = vec![category("c1", "Vixen"), category("c2", "Deeper")];
        let index = category_id_index(&categories);
        assert_eq!(index.len(), 2);
        assert_eq!(index.get("Vixen").map(String::as_str), Some("c1"));
        assert_eq!(index.get("Deeper").map(String::as_str), Some("c2"));
        assert!(category_id_index(&[]).is_empty());
    }

    #[test]
    fn visible_titles_drop_hidden_categories_and_keep_server_order() {
        let categories = vec![
            category("c1", "Vixen"),
            category("c2", "Deeper"),
            category("c3", "Blacked"),
        ];
        assert_eq!(
            visible_category_titles(&categories, &[]),
            vec!["Vixen", "Deeper", "Blacked"]
        );
        assert_eq!(
            visible_category_titles(&categories, &["c2".to_string()]),
            vec!["Vixen", "Blacked"]
        );
        assert!(
            visible_category_titles(&categories, &["c1".into(), "c2".into(), "c3".into()])
                .is_empty()
        );
    }

    #[test]
    fn channel_category_id_matches_the_title_case_insensitively() {
        let categories = vec![category("c1", "Vixen"), category("c2", "Deeper")];
        assert_eq!(
            channel_category_id(&categories, "vixen").as_deref(),
            Some("c1")
        );
        assert_eq!(
            channel_category_id(&categories, "DEEPER").as_deref(),
            Some("c2")
        );
        assert_eq!(channel_category_id(&categories, "missing"), None);
        assert_eq!(channel_category_id(&[], "vixen"), None);
    }

    #[test]
    fn saved_channel_is_only_restored_when_the_sidebar_still_offers_it() {
        let names = vec![
            "All Channels".to_string(),
            "Vixen".to_string(),
            "Deeper".to_string(),
        ];
        assert!(saved_channel_is_available(&names, "vixen"));
        assert!(saved_channel_is_available(&names, "Deeper"));
        assert!(!saved_channel_is_available(&names, "Blacked"));
        // The placeholder is never a channel to restore.
        assert!(!saved_channel_is_available(&names, "All Channels"));
        assert!(!saved_channel_is_available(&names, ""));
        assert!(!saved_channel_is_available(&[], "Vixen"));
    }

    #[test]
    fn fill_requests_keep_going_only_for_empty_pages_with_rows_and_budget_left() {
        assert!(channel_fill_should_fetch(0, true, 0));
        assert!(channel_fill_should_fetch(
            0,
            true,
            MAX_CHANNEL_FILL_ATTEMPTS - 1
        ));
        // A page that survived the local filters needs no top-up.
        assert!(!channel_fill_should_fetch(1, true, 0));
        // Nothing left on the server.
        assert!(!channel_fill_should_fetch(0, false, 0));
        // The attempt budget is spent, so the grid may show empty instead of
        // walking the whole catalog.
        assert!(!channel_fill_should_fetch(
            0,
            true,
            MAX_CHANNEL_FILL_ATTEMPTS
        ));
        assert!(!channel_fill_should_fetch(
            0,
            true,
            MAX_CHANNEL_FILL_ATTEMPTS + 5
        ));
    }

    #[test]
    fn channel_load_errors_explain_denials_and_show_details_otherwise() {
        assert_eq!(
            channel_load_error_message("access-denied", "resolver said no"),
            "Access to this channel was denied. Check the Resolver connection and try again."
        );
        assert_eq!(
            channel_load_error_message("connection", "resolver said no"),
            "resolver said no"
        );
        assert_eq!(channel_load_error_message("", ""), "");
    }

    #[test]
    fn initial_load_errors_use_a_generic_message_for_any_failure() {
        assert_eq!(
            initial_channel_error_message("access-denied"),
            "The Resolver denied access. Check the account and permissions configured for this channel."
        );
        assert_eq!(
            initial_channel_error_message("connection"),
            "Channel data could not be loaded. Check the Resolver connection and retry."
        );
        assert_eq!(initial_channel_error_message(""), "");
    }
}
