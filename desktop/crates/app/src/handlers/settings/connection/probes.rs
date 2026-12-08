//! The individual connection probes: media server, video service, stream and artwork.

use super::checks::{CHECK_PARTIAL, Check};
use super::redact::redact_diagnostics;
use adult_hub_client::AdultHubClient;

/// How many resolver thumbnails the artwork sample tries before giving up.
const RESOLVER_IMAGE_SAMPLE_LIMIT: usize = 5;

/// Run a probe on its own thread and give up after `secs`, so a stalled socket
/// can never leave Settings hanging on "Checking…".
pub(super) fn timed<T: Send + 'static>(
    secs: u64,
    probe: impl FnOnce() -> T + Send + 'static,
) -> Result<T, String> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(probe());
    });
    rx.recv_timeout(std::time::Duration::from_secs(secs))
        .map_err(|_| format!("no response within {secs}s"))
}

pub(super) fn adult_hub_thumbnail_probe(
    client: &AdultHubClient,
    session: &adult_hub_storage::Session,
) -> Check {
    let page = match client.get_catalog_videos(&adult_hub_client::CatalogVideosQuery {
        offset: Some(0),
        limit: Some(8),
        sort: Some("latest"),
        ..Default::default()
    }) {
        Ok(page) => page,
        Err(_) => return Check::error("Adult Hub image sample: failed to fetch videos"),
    };
    let items = page
        .items
        .into_iter()
        .map(adult_hub_client::TvItem::from)
        .collect::<Vec<_>>();
    let cards = items
        .iter()
        .take(5)
        .map(|item| crate::catalog::tv_item_to_card_for_server(item, &session.server_url))
        .collect::<Vec<_>>();
    if cards.is_empty() {
        return Check::skipped("Adult Hub image sample: no videos in response");
    }

    let mut loaded = 0;
    let mut without_url = 0;
    let mut failures: Vec<String> = Vec::new();
    for card in &cards {
        let candidates = [
            card.thumbnail_url.to_string(),
            card.fallback_thumbnail_url.to_string(),
            card.alternate_thumbnail_url.to_string(),
        ];
        let candidates = candidates
            .into_iter()
            .filter(|url| !url.is_empty())
            .collect::<Vec<_>>();
        if candidates.is_empty() {
            without_url += 1;
            continue;
        }
        match fetch_any_fresh_image(&candidates, &session.access_token) {
            Ok(()) => loaded += 1,
            Err(failure) => failures.push(format!(
                "{label} ({stage})",
                label = failure.label(),
                stage = failure.stage()
            )),
        }
    }

    let failure_note = if failures.is_empty() {
        String::new()
    } else {
        let mut unique = failures
            .into_iter()
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        let shown = unique
            .drain(..2.min(unique.len()))
            .collect::<Vec<_>>()
            .join("; ");
        let more = if !unique.is_empty() {
            format!("; +{} more", unique.len())
        } else {
            String::new()
        };
        format!(" — failures: {shown}{more}")
    };

    if loaded == cards.len() {
        Check::connected(format!(
            "Adult Hub image sample: loaded {loaded}/{} posters",
            cards.len()
        ))
    } else if loaded > 0 {
        Check {
            state: CHECK_PARTIAL,
            detail: format!(
                "Adult Hub image sample: partial failure, loaded {loaded}/{} posters; {without_url} without URL{failure_note}",
                cards.len()
            ),
        }
    } else {
        Check::error(format!(
            "Adult Hub image sample: failed for 0/{} posters; {without_url} without URL{failure_note}",
            cards.len()
        ))
    }
}

pub(super) fn fetch_any_fresh_image(
    urls: &[String],
    token: &str,
) -> Result<(), crate::thumbnails::ThumbnailFailure> {
    let mut last = crate::thumbnails::ThumbnailFailure::Request;
    for url in urls {
        match fetch_fresh_image(url, token) {
            Ok(()) => return Ok(()),
            Err(failure) => last = failure,
        }
    }
    Err(last)
}

pub(super) fn fetch_fresh_image(
    url: &str,
    token: &str,
) -> Result<(), crate::thumbnails::ThumbnailFailure> {
    match crate::thumbnails::probe_image(url, Some(token)) {
        Ok(()) => Ok(()),
        Err(failure) => {
            // An item whose image tag no longer matches the stored artwork fails
            // with 404 on the tagged URL but succeeds untagged; retry that
            // variant before reporting the tagged failure.
            let Ok(mut untagged) = url::Url::parse(url) else {
                return Err(failure);
            };
            let had_tag = untagged.query_pairs().any(|(key, _)| key == "tag");
            if !had_tag {
                return Err(failure);
            }
            let params = untagged
                .query_pairs()
                .filter(|(key, _)| key != "tag")
                .map(|(key, value)| (key.into_owned(), value.into_owned()))
                .collect::<Vec<_>>();
            untagged.set_query(None);
            if !params.is_empty() {
                untagged.query_pairs_mut().extend_pairs(params);
            }
            match crate::thumbnails::probe_image(untagged.as_str(), Some(token)) {
                Ok(()) => Ok(()),
                Err(_) => Err(failure),
            }
        }
    }
}

/// Probe the video service: reachability, one channel listing and one artwork
/// download. Returns the service check and the artwork check separately.
pub(super) fn resolver_probe(
    resolver: &adult_hub_client::ResolverClient,
    base_url: &str,
) -> (Check, Check) {
    let categories = match resolver.get_categories(base_url) {
        Ok(categories) => categories,
        Err(error) => {
            return (
                Check::error(format!("Unavailable: {error}")),
                Check::skipped("Resolver image sample: skipped (no category listing)"),
            );
        }
    };
    let connection = Check::connected(format!("Connected (categories: {})", categories.len()));
    let Some(category) = categories.first() else {
        return (
            connection,
            Check::skipped("Resolver image sample: no categories available"),
        );
    };
    let videos = match resolver.get_category_videos(base_url, &category.id, 0, "latest", None) {
        Ok(videos) => videos,
        Err(error) => {
            return (
                connection,
                Check::error(format!("Resolver image sample: {error}")),
            );
        }
    };
    // The admin listing starts at the channel's newest raw messages, which
    // the catalog sync may not have ingested yet; such items legitimately
    // have no artwork. Sampling a handful keeps the check from flipping to
    // "partially working" whenever the single newest message is un-ingested.
    let image_urls = videos
        .iter()
        .filter_map(|video| video.thumbnail.as_deref())
        .filter_map(crate::thumbnails::resolve_resolver_thumbnail_url)
        .take(RESOLVER_IMAGE_SAMPLE_LIMIT)
        .collect::<Vec<_>>();
    if image_urls.is_empty() {
        return (
            connection,
            Check::skipped("Resolver image sample: no thumbnail in sample"),
        );
    }
    let mut loaded = 0usize;
    let mut last = None;
    for url in &image_urls {
        match crate::thumbnails::probe_image(url, None) {
            Ok(()) => loaded += 1,
            Err(failure) => last = Some(failure),
        }
    }
    if loaded > 0 {
        return (
            connection,
            Check::connected(format!(
                "Resolver image sample: loaded {loaded}/{}",
                image_urls.len()
            )),
        );
    }
    match last {
        None => (
            connection,
            Check::skipped("Resolver image sample: no thumbnail in sample"),
        ),
        Some(failure) => (
            connection,
            Check::error(format!(
                "Resolver image sample: {stage} failed — {detail}",
                stage = failure.stage(),
                detail = failure.label()
            )),
        ),
    }
}

/// Ask the service for one real stream and range-probe it without downloading
/// the media. Kept separate from the availability checks: a server can answer
/// API requests while the actual video bytes are unreachable.
pub(super) fn stream_access_probe(
    client: &AdultHubClient,
    session: Option<&adult_hub_storage::Session>,
) -> Check {
    let Some(_session) = session else {
        return Check::skipped("Stream probe skipped: not signed in");
    };
    let page = match client.get_catalog_videos(&adult_hub_client::CatalogVideosQuery {
        offset: Some(0),
        limit: Some(1),
        sort: Some("latest"),
        ..Default::default()
    }) {
        Ok(page) => page,
        Err(error) => return Check::error(format!("Stream probe skipped: {error}")),
    };
    let Some(video) = page.items.first() else {
        return Check::skipped("Stream probe skipped: no catalog item to probe");
    };
    let sampled = video.title.clone();
    let descriptor = match client.get_playback_descriptor(&video.id) {
        Ok(descriptor) => descriptor,
        Err(error) => return Check::error(format!("Stream probe skipped: {error}")),
    };
    let (url, _method, headers) =
        match crate::playback::resolve_adult_hub_stream_target(client, &descriptor, None) {
            Ok(target) => target,
            Err(error) => return Check::error(redact_diagnostics(&error)),
        };
    match super::super::super::details::probe_remote_media_size_detailed(&url, &headers) {
        Ok(bytes) => Check::connected(format!(
            "Stream reachable: {} ({})",
            adult_hub_client::format_media_size(bytes),
            sampled
        )),
        Err(error) => Check::error(format!("Stream probe failed for \"{sampled}\": {error}")),
    }
}
