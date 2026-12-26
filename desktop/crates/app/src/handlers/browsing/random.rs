//! The Random tab: one deterministic shuffle sequence instead of re-drawing.
//!
//! 0.8.0 shuffles on the server: the first page of a sequence asks for
//! `sort=random` with `refresh=true`, the response echoes the seed it used, and
//! every later page sends that seed back without `refresh`. The result is a
//! stable, non-repeating walk through the whole library — a local shuffle of a
//! random offset could (and did) show the same titles twice.
//!
//! A 0.7.x server ignores both parameters and answers without a seed. That is
//! detected from the response, never assumed, and the tab keeps working through
//! the previous offset-draw path.

use super::items::CatalogPage;
use super::{CATALOG_PAGE_SIZE, CatalogError, CatalogFilters};
use adult_hub_client::{AdultHubClient, AdultHubError, CatalogVideosQuery, TvItem};
use std::collections::HashSet;

/// Follow-up slices one Random page may request to replace the rows the local
/// facets dropped.
///
/// Random is allowed more than the ordered tabs: its slices come from the same
/// shuffle sequence, so a follow-up costs no extra server work and cannot
/// repeat a row, while a locally thin facet (the duration bucket, `unwatched`)
/// can empty several slices in a row.
pub(super) const RANDOM_FILL_ATTEMPTS: usize = 5;

/// One decision of the Random fill loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RandomFillStep {
    /// The page is full, the server has no further rows, or the budget is spent.
    Done,
    /// Ask for the slice at index `slice` after the one just read.
    Fetch { slice: usize },
}

/// Decide whether a locally filtered Random page needs another slice. Pure, so
/// the budget arithmetic (forward only, bounded) is testable without a server.
pub(super) fn plan_random_fill(
    kept_len: usize,
    page_size: usize,
    server_has_more: bool,
    last_slice: usize,
    attempts: usize,
) -> RandomFillStep {
    if kept_len >= page_size || !server_has_more || attempts >= RANDOM_FILL_ATTEMPTS {
        RandomFillStep::Done
    } else {
        RandomFillStep::Fetch {
            slice: last_slice + 1,
        }
    }
}

/// Appends the rows a slice contributed that the local facets accept and this
/// page has not delivered yet.
fn keep_new<T: Into<TvItem>>(
    kept: &mut Vec<TvItem>,
    seen: &mut HashSet<String>,
    filters: &CatalogFilters,
    incoming: impl IntoIterator<Item = T>,
) {
    kept.extend(
        incoming
            .into_iter()
            .map(Into::into)
            .filter(|item: &TvItem| filters.accepts(item) && seen.insert(item.id.clone())),
    );
}

/// One catalog call for the Random tab, with every facet the server understands
/// already attached. A function and not a closure: the returned query borrows
/// both `filters` and the caller's seed.
fn random_query<'a>(
    filters: &'a CatalogFilters,
    offset: u64,
    sort: &'a str,
    direction: Option<&'a str>,
    seed: Option<&'a str>,
    refresh: bool,
) -> CatalogVideosQuery<'a> {
    CatalogVideosQuery {
        offset: Some(offset),
        limit: Some(CATALOG_PAGE_SIZE as u64),
        sort: Some(sort),
        direction,
        channel_id: None,
        q: None,
        category: (!filters.genre.is_empty()).then_some(filters.genre.as_str()),
        tag: None,
        studio: (!filters.studio.is_empty()).then_some(filters.studio.as_str()),
        performer: (!filters.performer.is_empty()).then_some(filters.performer.as_str()),
        performer_id: None,
        min_duration: filters.min_duration,
        max_duration: filters.max_duration,
        is_favorite: filters.favorites_only.then_some(true),
        quality: filters.quality.query(),
        watched_only: filters.watched.then_some(true),
        unwatched_only: filters.unwatched.then_some(true),
        year: filters.year,
        min_height: filters.min_height,
        recent_days: filters.recent_days,
        seed,
        refresh,
    }
}

/// Fetches one page of the random sequence.
///
/// `page_index` counts pages inside the sequence; `seed` is the seed of the
/// sequence this page belongs to, or `None` for the first page of a new one.
///
/// The server cannot filter the local-only facets, so a slice can arrive nearly
/// empty after [`CatalogFilters::accepts`]. Further slices of the same seed
/// refill it; [`plan_random_fill`] bounds how many that costs.
///
/// `stale` reports that a newer catalog request has taken the tab over. It is
/// consulted before every follow-up slice, so an abandoned page costs no further
/// requests; the first slice is always read, because without it there is no page.
pub(super) fn random_catalog_page(
    client: &AdultHubClient,
    filters: &CatalogFilters,
    page_index: usize,
    seed: Option<&str>,
    stale: &dyn Fn() -> bool,
) -> std::result::Result<CatalogPage, CatalogError> {
    let limit = CATALOG_PAGE_SIZE as u64;
    let map_error = map_error;
    let starts_sequence = page_index == 0 || seed.is_none();

    let response = client
        .get_videos(&random_query(
            filters,
            // A manual reshuffle always restarts at offset 0, even inside the
            // same hour, because `refresh=true` asks for a brand-new seed.
            if starts_sequence {
                0
            } else {
                page_index as u64 * limit
            },
            "random",
            None,
            (!starts_sequence).then_some(seed).flatten(),
            starts_sequence,
        ))
        .map_err(map_error)?;
    let Some(sequence_seed) = response.sequence_seed().map(str::to_string) else {
        // No seed in the reply: this server does not shuffle reproducibly, so
        // fall back once instead of pretending the page is part of a sequence.
        return legacy_random_catalog_page(client, filters, page_index, stale);
    };

    let total_count = response.total_count as usize;
    // A slice the server answered with no rows at all is the end of the
    // sequence, not a thin filter: walking further would only ask past it.
    let mut has_more = response.has_more && !response.items.is_empty();
    let mut kept = Vec::new();
    let mut seen = HashSet::new();
    keep_new(&mut kept, &mut seen, filters, response.items);

    // Walk forward inside the sequence: the seed makes the next slice a set of
    // rows this page has not seen, so the walk fills without repeating.
    let mut last_slice = page_index;
    let mut attempts = 0;
    loop {
        if stale() {
            break;
        }
        match plan_random_fill(
            kept.len(),
            CATALOG_PAGE_SIZE,
            has_more,
            last_slice,
            attempts,
        ) {
            RandomFillStep::Done => break,
            RandomFillStep::Fetch { slice } => {
                attempts += 1;
                last_slice = slice;
                let more = client
                    .get_videos(&random_query(
                        filters,
                        slice as u64 * limit,
                        "random",
                        None,
                        Some(sequence_seed.as_str()),
                        false,
                    ))
                    .map_err(map_error)?;
                has_more = more.has_more && !more.items.is_empty();
                keep_new(&mut kept, &mut seen, filters, more.items);
            }
        }
    }

    // The slice that crossed the page line can overshoot it; the grid asks for
    // one page, and `next_start` already counts the dropped rows as read.
    kept.truncate(CATALOG_PAGE_SIZE);

    Ok(CatalogPage {
        items: kept,
        // The next page of this sequence starts after the slices just consumed,
        // including the ones that only refilled this page.
        next_start: last_slice + 1,
        total_count,
        has_more,
        supplemental_total: 0,
        random_seed: Some(sequence_seed),
    })
}

fn map_error(err: AdultHubError) -> CatalogError {
    if err.is_unauthorized() {
        CatalogError::Unauthorized
    } else {
        CatalogError::Api(err.to_string())
    }
}

/// The pre-0.8.0 draw: read `total_count`, then sample one random offset.
///
/// Kept only for servers that ignore the seeding parameters. It draws a fresh
/// offset per page and shuffles locally, which is why it is a fallback and not
/// the default: two draws can repeat the same rows.
fn legacy_random_catalog_page(
    client: &AdultHubClient,
    filters: &CatalogFilters,
    page_index: usize,
    stale: &dyn Fn() -> bool,
) -> std::result::Result<CatalogPage, CatalogError> {
    let limit = CATALOG_PAGE_SIZE as u64;
    // Ordering is discarded; a deterministic server order is required only so
    // pagination has an offset to sample from.
    let build_query =
        |offset: u64| random_query(filters, offset, "latest", Some("desc"), None, false);

    let probe = client.get_videos(&build_query(0)).map_err(map_error)?;
    let total_count = probe.total_count as usize;
    let draw = random_page_offset(total_count, CATALOG_PAGE_SIZE);
    let response = if draw == 0 {
        probe
    } else {
        client.get_videos(&build_query(draw)).map_err(map_error)?
    };

    let mut has_more = response.has_more && !response.items.is_empty();
    let mut items = Vec::new();
    let mut seen = HashSet::new();
    keep_new(&mut items, &mut seen, filters, response.items);

    // A seed-less server has no sequence to resume, so the follow-up slices are
    // the rows sitting directly after the drawn window. Dedupe still matters:
    // a draw near the end overlaps the window it came from.
    let mut last_slice = 0;
    let mut attempts = 0;
    loop {
        if stale() {
            break;
        }
        match plan_random_fill(
            items.len(),
            CATALOG_PAGE_SIZE,
            has_more,
            last_slice,
            attempts,
        ) {
            RandomFillStep::Done => break,
            RandomFillStep::Fetch { slice } => {
                attempts += 1;
                last_slice = slice;
                let more = client
                    .get_videos(&build_query(draw + slice as u64 * limit))
                    .map_err(map_error)?;
                has_more = more.has_more && !more.items.is_empty();
                keep_new(&mut items, &mut seen, filters, more.items);
            }
        }
    }
    fastrand::shuffle(&mut items);
    // Shuffled first, so the rows a full page drops are a random subset.
    items.truncate(CATALOG_PAGE_SIZE);

    let next_page = page_index + 1;
    // An empty page after the caller's retries means the active filters found
    // nothing in three random slices; stop rather than offer endless retries.
    let has_more =
        !items.is_empty() && random_page_has_more(next_page, total_count, CATALOG_PAGE_SIZE);
    Ok(CatalogPage {
        items,
        next_start: next_page,
        total_count,
        has_more,
        supplemental_total: 0,
        // This draw is not part of a reproducible sequence.
        random_seed: None,
    })
}

/// Largest offset the server can satisfy with one full random page.
pub(super) fn random_page_offset(total_count: usize, limit: usize) -> u64 {
    let max_offset = total_count.saturating_sub(limit);
    if max_offset == 0 {
        0
    } else {
        fastrand::u64(0..=max_offset as u64)
    }
}

pub(super) fn random_page_has_more(next_page: usize, total_count: usize, limit: usize) -> bool {
    let pages = total_count.div_ceil(limit.max(1)).max(1);
    next_page < pages
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    #[test]
    fn a_full_page_can_be_followed_on_the_last_page_it_cannot() {
        assert!(random_page_has_more(1, 120, 50));
        assert!(random_page_has_more(2, 120, 50));
        assert!(!random_page_has_more(3, 120, 50));
        // An empty library never reports another page.
        assert!(!random_page_has_more(1, 0, 50));
    }

    #[test]
    fn the_legacy_draw_stays_inside_the_catalog() {
        for total in [0usize, 1, 49, 50, 51, 250] {
            let offset = random_page_offset(total, 50);
            assert!(offset <= total.saturating_sub(50) as u64, "total {total}");
        }
        assert_eq!(random_page_offset(0, 50), 0);
        assert_eq!(random_page_offset(50, 50), 0);
    }

    /// The `GET /api/v1/catalog/videos` call the Random tab made, reduced to the
    /// parameters the paging arithmetic reads back.
    #[derive(Debug, Clone, PartialEq, Eq)]
    struct CatalogRequest {
        offset: u64,
        seed: Option<String>,
        refresh: bool,
    }

    /// Catalog endpoint that answers every request from `responder` and records
    /// the calls, so one test can assert the page *and* its request budget.
    struct ScriptedCatalog {
        server_url: String,
        requests: Arc<Mutex<Vec<CatalogRequest>>>,
        stop: Arc<AtomicBool>,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    impl ScriptedCatalog {
        fn start<F>(responder: F) -> Self
        where
            F: Fn(&CatalogRequest) -> (u16, String) + Send + 'static,
        {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind catalog");
            let address = listener.local_addr().expect("catalog address");
            listener
                .set_nonblocking(true)
                .expect("non-blocking catalog");
            let requests = Arc::new(Mutex::new(Vec::new()));
            let stop = Arc::new(AtomicBool::new(false));
            let logged = requests.clone();
            let stopping = stop.clone();
            let thread = std::thread::spawn(move || {
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
                while !stopping.load(Ordering::SeqCst) && std::time::Instant::now() < deadline {
                    let Ok((mut stream, _)) = listener.accept() else {
                        std::thread::sleep(std::time::Duration::from_millis(2));
                        continue;
                    };
                    let Some(request) = read_request(&mut stream) else {
                        continue;
                    };
                    let (status, body) = responder(&request);
                    // Logged before the reply is written, so a test that counts
                    // requests never races the recording thread.
                    logged
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .push(request);
                    write_response(&mut stream, status, &body);
                }
            });
            Self {
                server_url: format!("http://{address}"),
                requests,
                stop,
                thread: Some(thread),
            }
        }

        fn client(&self) -> AdultHubClient {
            AdultHubClient::new(&self.server_url)
                .expect("test client")
                .with_token("token")
        }

        fn requests(&self) -> Vec<CatalogRequest> {
            self.requests
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone()
        }
    }

    impl Drop for ScriptedCatalog {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::SeqCst);
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }

    fn read_request(stream: &mut std::net::TcpStream) -> Option<CatalogRequest> {
        let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(5)));
        let mut raw = Vec::new();
        let mut buffer = [0_u8; 1024];
        while !raw.windows(4).any(|window| window == b"\r\n\r\n") {
            let Ok(read) = stream.read(&mut buffer) else {
                break;
            };
            if read == 0 {
                break;
            }
            raw.extend_from_slice(&buffer[..read]);
        }
        let text = String::from_utf8_lossy(&raw).to_string();
        let target = text
            .split_whitespace()
            .nth(1)
            .filter(|target| target.starts_with("/api/v1/catalog/videos"))?;
        let mut request = CatalogRequest {
            offset: 0,
            seed: None,
            refresh: false,
        };
        for pair in target
            .split_once('?')
            .map(|(_, query)| query)
            .unwrap_or("")
            .split('&')
        {
            match pair.split_once('=') {
                Some(("offset", value)) => request.offset = value.parse().unwrap_or_default(),
                Some(("seed", value)) => request.seed = Some(value.to_string()),
                Some(("refresh", value)) => request.refresh = value == "true",
                _ => {}
            }
        }
        Some(request)
    }

    fn write_response(stream: &mut std::net::TcpStream, status: u16, body: &str) {
        let reason = match status {
            200 => "OK",
            401 => "Unauthorized",
            _ => "Internal Server Error",
        };
        let message = format!(
            "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = std::io::Write::write_all(stream, message.as_bytes());
        let _ = std::io::Write::flush(stream);
    }

    /// The chip the report blames: the server has no parameter for it, so it
    /// throws most of a slice away after the response arrives.
    fn unwatched_filters() -> CatalogFilters {
        CatalogFilters {
            unwatched: true,
            ..Default::default()
        }
    }

    /// One slice: `rows` cards answered at `offset`, the first `fresh` of them
    /// kept by the local facets. `seed` is echoed only by a server that shuffles
    /// reproducibly.
    fn slice_json(
        offset: u64,
        total: u64,
        has_more: bool,
        seed: Option<&str>,
        rows: usize,
        fresh: usize,
    ) -> String {
        let items = (0..rows)
            .map(|index| {
                let kept = index < fresh;
                video(
                    &format!("{}-{offset}-{index}", if kept { "free" } else { "seen" }),
                    !kept,
                )
            })
            .collect::<Vec<_>>()
            .join(",");
        let seed = seed
            .map(|value| format!(r#","seed":"{value}""#))
            .unwrap_or_default();
        format!(
            r#"{{"items":[{items}],"total_count":{total},"offset":{offset},"limit":{CATALOG_PAGE_SIZE},"has_more":{has_more}{seed}}}"#,
        )
    }

    fn video(id: &str, is_played: bool) -> String {
        format!(
            r#"{{"id":"{id}","title":"{id}","duration_seconds":600,"user_state":{{"is_played":{is_played}}}}}"#
        )
    }

    /// The density the report measured behind the chip: six of fifty rows
    /// survive the local facet, on a server that shuffles reproducibly.
    fn thin_seeded(request: &CatalogRequest) -> (u16, String) {
        (
            200,
            slice_json(
                request.offset,
                5_000,
                true,
                Some("seq-1"),
                CATALOG_PAGE_SIZE,
                6,
            ),
        )
    }

    /// A request nobody has superseded: the fill loop keeps its full budget.
    const FRESH: fn() -> bool = || false;

    fn full_page(filters: &CatalogFilters, client: &AdultHubClient) -> CatalogPage {
        random_catalog_page(client, filters, 0, None, &FRESH).expect("random page")
    }

    #[track_caller]
    fn assert_no_repeats(items: &[TvItem]) {
        let unique = items
            .iter()
            .map(|item| item.id.clone())
            .collect::<HashSet<_>>();
        assert_eq!(unique.len(), items.len(), "the page offered a title twice");
    }

    #[test]
    fn the_fill_budget_walks_forward_and_then_stops() {
        assert_eq!(
            plan_random_fill(CATALOG_PAGE_SIZE, CATALOG_PAGE_SIZE, true, 0, 0),
            RandomFillStep::Done,
            "a full page never asks again"
        );
        assert_eq!(
            plan_random_fill(6, CATALOG_PAGE_SIZE, false, 2, 1),
            RandomFillStep::Done,
            "the sequence has no further rows"
        );
        assert_eq!(
            plan_random_fill(6, CATALOG_PAGE_SIZE, true, 2, RANDOM_FILL_ATTEMPTS),
            RandomFillStep::Done,
            "the request budget is spent"
        );
        assert_eq!(
            plan_random_fill(6, CATALOG_PAGE_SIZE, true, 2, 1),
            RandomFillStep::Fetch { slice: 3 },
            "a thin page walks to the next slice of the same seed"
        );
    }

    #[test]
    fn a_thin_first_page_walks_the_sequence_up_to_its_budget() {
        let catalog = ScriptedCatalog::start(thin_seeded);
        let page = full_page(&unwatched_filters(), &catalog.client());
        let requests = catalog.requests();

        // Six rows per slice over six slices: the short grid is gone, and the
        // walk is bounded by the budget instead of the luck of one draw.
        assert_eq!(page.items.len(), 6 * (RANDOM_FILL_ATTEMPTS + 1));
        assert_eq!(requests.len(), RANDOM_FILL_ATTEMPTS + 1);
        assert_eq!(
            requests
                .iter()
                .map(|request| request.offset)
                .collect::<Vec<_>>(),
            (0..=RANDOM_FILL_ATTEMPTS as u64)
                .map(|slice| slice * CATALOG_PAGE_SIZE as u64)
                .collect::<Vec<_>>()
        );
        assert!(
            requests[0].refresh && requests[0].seed.is_none(),
            "the first slice starts a new sequence"
        );
        assert!(
            requests[1..]
                .iter()
                .all(|request| !request.refresh && request.seed.as_deref() == Some("seq-1")),
            "a fill stays inside the sequence it started"
        );
        assert_no_repeats(&page.items);
        assert_eq!(page.next_start, RANDOM_FILL_ATTEMPTS + 1);
        assert_eq!(page.random_seed.as_deref(), Some("seq-1"));
        assert!(page.has_more);
        assert_eq!(page.total_count, 5_000);
    }

    #[test]
    fn a_dense_first_page_costs_exactly_one_request() {
        let catalog = ScriptedCatalog::start(|request| {
            (
                200,
                slice_json(
                    request.offset,
                    5_000,
                    true,
                    Some("seq-1"),
                    CATALOG_PAGE_SIZE,
                    CATALOG_PAGE_SIZE,
                ),
            )
        });
        let page = full_page(&unwatched_filters(), &catalog.client());

        assert_eq!(page.items.len(), CATALOG_PAGE_SIZE);
        assert_eq!(catalog.requests().len(), 1);
        assert_eq!(page.next_start, 1);
    }

    #[test]
    fn a_scroll_continues_after_the_slices_the_first_page_consumed() {
        let catalog = ScriptedCatalog::start(thin_seeded);
        let client = catalog.client();
        let filters = unwatched_filters();
        let first = full_page(&filters, &client);
        let second = random_catalog_page(
            &client,
            &filters,
            first.next_start,
            first.random_seed.as_deref(),
            &FRESH,
        )
        .expect("second page");
        let requests = catalog.requests();

        // The refill of page one left the sequence at `next_start`, so the
        // scroll resumes past it rather than re-reading the rows it dropped.
        assert_eq!(requests[first.next_start].offset, 300);
        assert!(
            requests[first.next_start].seed.as_deref() == Some("seq-1")
                && !requests[first.next_start].refresh,
            "the scroll continues the same shuffle"
        );
        assert_eq!(
            second.next_start,
            first.next_start + RANDOM_FILL_ATTEMPTS + 1
        );
        let both = first
            .items
            .iter()
            .chain(second.items.iter())
            .map(|item| item.id.clone())
            .collect::<HashSet<_>>();
        assert_eq!(
            both.len(),
            first.items.len() + second.items.len(),
            "the two pages overlap"
        );
    }

    #[test]
    fn a_server_that_repeats_its_slice_adds_no_duplicates() {
        // Every offset answers with the same six kept rows: the walk can spend
        // its budget, but it cannot show a title twice.
        let catalog = ScriptedCatalog::start(|_| {
            (
                200,
                slice_json(0, 5_000, true, Some("seq-1"), CATALOG_PAGE_SIZE, 6),
            )
        });
        let page = full_page(&unwatched_filters(), &catalog.client());

        assert_eq!(page.items.len(), 6, "the repeats brought nothing new");
        assert_no_repeats(&page.items);
        assert_eq!(catalog.requests().len(), RANDOM_FILL_ATTEMPTS + 1);
    }

    #[test]
    fn a_small_catalog_returns_what_exists_and_stops() {
        let catalog = ScriptedCatalog::start(|request| {
            (
                200,
                slice_json(request.offset, 12, false, Some("seq-1"), 12, 12),
            )
        });
        let page = full_page(&unwatched_filters(), &catalog.client());

        assert_eq!(page.items.len(), 12);
        assert_eq!(catalog.requests().len(), 1, "the last slice is not chased");
        assert!(!page.has_more);
        assert_eq!(page.total_count, 12);
    }

    #[test]
    fn a_small_filtered_catalog_stops_at_the_rows_the_facets_keep() {
        let catalog = ScriptedCatalog::start(|request| {
            (
                200,
                slice_json(request.offset, 12, false, Some("seq-1"), 12, 5),
            )
        });
        let page = full_page(&unwatched_filters(), &catalog.client());

        assert_eq!(page.items.len(), 5);
        assert_eq!(catalog.requests().len(), 1);
        assert!(!page.has_more, "the server said this was the end");
    }

    #[test]
    fn a_fill_request_that_fails_ends_the_page_instead_of_spending_the_budget() {
        let catalog = ScriptedCatalog::start(|request| {
            if request.offset >= 100 {
                (401, r#"{"detail":"gone"}"#.to_string())
            } else {
                thin_seeded(request)
            }
        });
        let failure = random_catalog_page(&catalog.client(), &unwatched_filters(), 0, None, &FRESH);

        assert!(
            matches!(failure, Err(CatalogError::Unauthorized)),
            "a failed fill must surface, not shorten the page"
        );
        // Slices 0 and 50 answered, the third failed, and the walk stopped.
        assert_eq!(catalog.requests().len(), 3);
    }

    #[test]
    fn a_seed_less_server_falls_back_and_still_refills_the_page() {
        // 0.7.x: no seed echoed, so the tab draws an offset and walks from there.
        let catalog = ScriptedCatalog::start(|request| {
            (
                200,
                slice_json(request.offset, 5_000, true, None, CATALOG_PAGE_SIZE, 6),
            )
        });
        let page = full_page(&unwatched_filters(), &catalog.client());
        let requests = catalog.requests();

        assert!(page.random_seed.is_none(), "the draw is not a sequence");
        assert!(
            page.items.len() > 6,
            "the fallback refills too: {}",
            page.items.len()
        );
        assert!(page.items.len() <= CATALOG_PAGE_SIZE);
        assert_no_repeats(&page.items);
        assert!(
            // The sequence probe, the fallback's own probe plus its draw, and the
            // bounded walk under it.
            requests.len() <= 2 + RANDOM_FILL_ATTEMPTS + 1,
            "the draw costs at most one request beyond the fill: {}",
            requests.len()
        );
        assert_eq!(page.next_start, 1);
        assert!(page.has_more);
    }

    #[test]
    fn the_fallback_does_not_chase_a_full_slice() {
        let catalog = ScriptedCatalog::start(|request| {
            (
                200,
                slice_json(
                    request.offset,
                    5_000,
                    true,
                    None,
                    CATALOG_PAGE_SIZE,
                    CATALOG_PAGE_SIZE,
                ),
            )
        });
        let page = full_page(&unwatched_filters(), &catalog.client());

        assert_eq!(page.items.len(), CATALOG_PAGE_SIZE);
        assert!(
            // The sequence probe, the fallback's probe and its draw: no fill.
            catalog.requests().len() <= 3,
            "a full slice needs no fill: {}",
            catalog.requests().len()
        );
    }

    #[test]
    fn a_superseded_request_stops_the_fill_at_the_next_slice() {
        let catalog = ScriptedCatalog::start(thin_seeded);
        let checks = Arc::new(AtomicUsize::new(0));
        // Two follow-up slices may still be paid for; the third check reports
        // that the tab moved on.
        let stale = {
            let checks = checks.clone();
            move || checks.fetch_add(1, Ordering::SeqCst) + 1 > 2
        };
        let page = random_catalog_page(&catalog.client(), &unwatched_filters(), 0, None, &stale)
            .expect("abandoned page");
        let requests = catalog.requests();

        assert_eq!(
            requests.len(),
            3,
            "the first slice plus the two allowed: {}",
            requests.len()
        );
        assert_eq!(page.items.len(), 6 * 3, "what arrived is still delivered");
        assert_no_repeats(&page.items);
        assert!(page.items.len() < CATALOG_PAGE_SIZE, "the budget was spent");
        assert_eq!(page.random_seed.as_deref(), Some("seq-1"));
        assert_eq!(page.next_start, 3, "the slices never read are not consumed");
    }

    #[test]
    fn a_stale_gate_ends_the_fallback_after_its_draw() {
        for seed in 1..=20_u64 {
            fastrand::seed(seed);
            let catalog = ScriptedCatalog::start(|request| {
                (
                    200,
                    slice_json(request.offset, 5_000, true, None, CATALOG_PAGE_SIZE, 6),
                )
            });
            let stale = || true;
            let page =
                random_catalog_page(&catalog.client(), &unwatched_filters(), 0, None, &stale)
                    .expect("abandoned fallback page");

            assert!(page.random_seed.is_none(), "seed {seed}: not a sequence");
            // An uncancelled fallback at this density walks its whole budget and
            // costs eight calls; only the probes and the draw are unavoidable.
            assert!(
                catalog.requests().len() <= 3,
                "seed {seed}: {} calls after the tab moved on",
                catalog.requests().len()
            );
            assert!(page.items.len() <= CATALOG_PAGE_SIZE);
        }
    }
}
