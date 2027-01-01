//! Randomness the server owns: the `Random` tab and every small "pick something
//! for me" draw, from one contract.
//!
//! 0.8.0 shuffles on the server: the first page of a sequence asks for
//! `sort=random` with `refresh=true`, the response echoes the seed it used, and
//! every later page sends that seed back without `refresh`. The result is a
//! stable, non-repeating walk through the whole library — a local shuffle of a
//! random offset could (and did) show the same titles twice.
//!
//! That answer is a permutation of *everything* the active filters leave in the
//! catalog, so the rows of one page are a uniform sample: no title earns its
//! place by being newest. Home's Random Picks, the browse "Surprise me" button
//! and the player's `Shuffle` all go through [`draw_random_titles`] for exactly
//! that reason — each of them used to ask for `offset = 0` of the newest-first
//! list, which left every older title with a chance of zero.
//!
//! A 0.7.x server ignores the seeding parameters and an even older one rejects
//! the `random` sort value. Both are detected from the answer, never assumed, and
//! the draw degrades to a window whose start is uniform over the whole catalog
//! and wrapped at its end, so that path treats every position the same too.

use super::items::CatalogPage;
use super::{CATALOG_PAGE_SIZE, CatalogError, CatalogFilters};
use crate::catalog::CatalogFilterSet;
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

/// Follow-up slices a small draw may pay for when a local facet empties it.
/// One slice is 50 rows, so a draw of a few titles costs one request unless the
/// facets really did throw nearly everything away.
pub(crate) const RANDOM_DRAW_SLICES: usize = 3;

/// A `total_count` probe needs no rows, and asking for none would be a 400.
const PROBE_LIMIT: u64 = 1;

/// One decision of a random fill loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RandomFillStep {
    /// The page is full, the server has no further rows, or the budget is spent.
    Done,
    /// Ask for the slice at index `slice` after the one just read.
    Fetch { slice: usize },
}

/// Decide whether a locally filtered random result needs another slice. Pure, so
/// the budget arithmetic (forward only, bounded) is testable without a server.
///
/// `kept_len` counts the rows that survive *every* facet the caller applies, so
/// a page the local exclusions cut to six cards keeps refilling instead of
/// stopping at "at least something arrived".
pub(super) fn plan_random_fill(
    kept_len: usize,
    target: usize,
    server_has_more: bool,
    last_slice: usize,
    attempts: usize,
    budget: usize,
) -> RandomFillStep {
    if kept_len >= target || !server_has_more || attempts >= budget {
        RandomFillStep::Done
    } else {
        RandomFillStep::Fetch {
            slice: last_slice + 1,
        }
    }
}

/// What one walk reads: the sequence it continues, the facets that decide which
/// rows count, and the slice width it pages by.
struct SequenceWalk<'a> {
    client: &'a AdultHubClient,
    filters: &'a CatalogFilters,
    /// The browse grid's exclusion snapshot. Passing it is what lets a draw
    /// refill itself instead of arriving empty for the caller to filter later.
    local: Option<&'a CatalogFilterSet>,
    seed: &'a str,
    window: u64,
    budget: usize,
}

/// Rows one walk has accumulated, and how far through the sequence it got.
struct WalkProgress {
    kept: Vec<TvItem>,
    seen: HashSet<String>,
    has_more: bool,
    start_slice: usize,
    last_slice: usize,
}

impl WalkProgress {
    fn new(has_more: bool, start_slice: usize) -> Self {
        Self {
            kept: Vec::new(),
            seen: HashSet::new(),
            has_more,
            start_slice,
            last_slice: start_slice,
        }
    }

    /// Slices already spent since the walk began.
    fn attempts(&self) -> usize {
        self.last_slice.saturating_sub(self.start_slice)
    }

    /// The slice the *next* page of this sequence starts on. The slice that
    /// crossed the target can overshoot it, and those rows are still read.
    fn next_start(&self) -> usize {
        self.last_slice + 1
    }

    fn keep<T: Into<TvItem>>(
        &mut self,
        filters: &CatalogFilters,
        local: Option<&CatalogFilterSet>,
        incoming: impl IntoIterator<Item = T>,
    ) {
        keep_new(&mut self.kept, &mut self.seen, filters, local, incoming);
    }
}

impl SequenceWalk<'_> {
    /// Reads slices of the same sequence until `target` rows survive the facets,
    /// the sequence runs out, or the budget is spent.
    ///
    /// `stale` is consulted before every follow-up slice, so an abandoned draw
    /// costs no further requests; the rows that did arrive are still delivered.
    /// A failed follow-up ends the draw as an error rather than silently shortening
    /// it, because the caller cannot tell a thin page from a broken one.
    fn fill(
        &self,
        progress: &mut WalkProgress,
        target: usize,
        stale: &dyn Fn() -> bool,
    ) -> std::result::Result<(), CatalogError> {
        while let RandomFillStep::Fetch { slice } = plan_random_fill(
            progress.kept.len(),
            target,
            progress.has_more,
            progress.last_slice,
            progress.attempts(),
            self.budget,
        ) {
            if stale() {
                break;
            }
            progress.last_slice = slice;
            let more = self
                .client
                .get_videos(&random_query(
                    self.filters,
                    slice as u64 * self.window,
                    "random",
                    None,
                    Some(self.seed),
                    false,
                    self.window,
                ))
                .map_err(map_error)?;
            progress.has_more = more.has_more && !more.items.is_empty();
            progress.keep(self.filters, self.local, more.items);
        }
        Ok(())
    }
}

/// Appends the rows a slice contributed that the facets accept and this draw has
/// not delivered yet.
fn keep_new<T: Into<TvItem>>(
    kept: &mut Vec<TvItem>,
    seen: &mut HashSet<String>,
    filters: &CatalogFilters,
    local: Option<&CatalogFilterSet>,
    incoming: impl IntoIterator<Item = T>,
) {
    kept.extend(
        incoming
            .into_iter()
            .map(Into::into)
            .filter(|item: &TvItem| {
                row_survives(filters, local, item) && seen.insert(item.id.clone())
            }),
    );
}

/// True when a row survives the tab's facets *and* the local exclusion snapshot,
/// which is the set of rows the browse grid can actually show.
fn row_survives(filters: &CatalogFilters, local: Option<&CatalogFilterSet>, item: &TvItem) -> bool {
    filters.accepts(item) && local.is_none_or(|set| set.accepts(item))
}

/// One catalog call for the Random paths, with every facet the server understands
/// already attached. A function and not a closure: the returned query borrows
/// both `filters` and the caller's seed.
fn random_query<'a>(
    filters: &'a CatalogFilters,
    offset: u64,
    sort: &'a str,
    direction: Option<&'a str>,
    seed: Option<&'a str>,
    refresh: bool,
    limit: u64,
) -> CatalogVideosQuery<'a> {
    CatalogVideosQuery {
        offset: Some(offset),
        limit: Some(limit),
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

/// The same call against the server's fixed default order, the only thing a
/// seed-less server can page through reproducibly.
fn window_query<'a>(
    filters: &'a CatalogFilters,
    offset: u64,
    limit: u64,
) -> CatalogVideosQuery<'a> {
    random_query(filters, offset, "latest", Some("desc"), None, false, limit)
}

fn map_error(err: AdultHubError) -> CatalogError {
    if err.is_unauthorized() {
        CatalogError::Unauthorized
    } else {
        CatalogError::Api(err.to_string())
    }
}

/// True only when the server refused the `random` sort *value*, which is what a
/// resolver from before 0.8.0 answers. An authentication, transport or server
/// failure is never downgraded to "this server cannot shuffle", because that
/// would hide a real outage behind a silently ordered list.
///
/// Both shapes of a refusal count: `400` is the resolver's own answer, and
/// `422` is what a FastAPI query validation reports for a parameter the server
/// declares with a constrained type. The body has to name the parameter, so a
/// validation failure about another one never reaches the fallback.
pub(crate) fn sort_rejected(err: &AdultHubError) -> bool {
    matches!(
        err,
        AdultHubError::Api {
            status: 400 | 422,
            message,
            ..
        } if message.to_lowercase().contains("sort")
    )
}

/// What one draw ended up with, and how it got there.
pub(crate) struct RandomDraw {
    /// The drawn titles, in the order the server put them in.
    pub(crate) items: Vec<TvItem>,
    /// Whether the server honoured `sort=random` at all.
    pub(crate) shuffled: bool,
    /// Rows the filters leave in the catalog, as the server reported it.
    pub(crate) total_count: u64,
}

/// Draws `want` titles uniformly from everything the filters leave in the library.
///
/// Every entry point that "picks something at random" outside the `Random` tab
/// goes through this, so none of them can reintroduce the bug of picking from the
/// newest page. Each call starts a fresh, independent sequence: these are
/// deliberate user actions, and clicking again is meant to surprise again.
///
/// A draw that comes back thinner than `want` because of the local facets is
/// refilled from the same sequence, bounded by [`RANDOM_DRAW_SLICES`]; a catalog
/// smaller than `want` simply returns what exists.
pub(crate) fn draw_random_titles(
    client: &AdultHubClient,
    filters: &CatalogFilters,
    local: Option<&CatalogFilterSet>,
    want: usize,
    stale: &dyn Fn() -> bool,
) -> std::result::Result<RandomDraw, CatalogError> {
    let want = want.clamp(1, CATALOG_PAGE_SIZE);
    let opened = match client.get_videos(&random_query(
        filters,
        0,
        "random",
        None,
        None,
        true,
        CATALOG_PAGE_SIZE as u64,
    )) {
        Ok(response) => response,
        Err(err) if sort_rejected(&err) => {
            return legacy_draw(
                client,
                filters,
                local,
                want,
                None,
                RANDOM_DRAW_SLICES,
                stale,
            );
        }
        Err(err) => return Err(map_error(err)),
    };
    let Some(seed) = opened.sequence_seed().map(str::to_string) else {
        // The server answered but never said which shuffle it used, so its rows
        // are the newest window and cannot be reused. Only the total is.
        return legacy_draw(
            client,
            filters,
            local,
            want,
            Some(opened.total_count),
            RANDOM_DRAW_SLICES,
            stale,
        );
    };

    let mut progress = WalkProgress::new(opened.has_more && !opened.items.is_empty(), 0);
    progress.keep(filters, local, opened.items);
    let total_count = opened.total_count;
    let walk = SequenceWalk {
        client,
        filters,
        local,
        seed: &seed,
        window: CATALOG_PAGE_SIZE as u64,
        budget: RANDOM_DRAW_SLICES,
    };
    walk.fill(&mut progress, want, stale)?;

    // The server's order already *is* the shuffle, so the first `want` rows are a
    // uniform subset. Re-randomising them would only hide where they came from.
    let WalkProgress { kept, .. } = progress;
    Ok(RandomDraw {
        items: truncate(kept, want),
        shuffled: true,
        total_count,
    })
}

/// Reads fixed-order windows for a server that cannot shuffle.
struct WindowReader<'a> {
    client: &'a AdultHubClient,
    filters: &'a CatalogFilters,
    local: Option<&'a CatalogFilterSet>,
    total: u64,
    window: u64,
}

impl WindowReader<'_> {
    /// One window starting at `start`, wrapping into the head of the catalog when
    /// it would run past the end.
    fn read(
        &self,
        start: u64,
        kept: &mut Vec<TvItem>,
        seen: &mut HashSet<String>,
    ) -> std::result::Result<(), CatalogError> {
        for (offset, limit) in window_ranges(self.total, self.window, start) {
            let response = self
                .client
                .get_videos(&window_query(self.filters, offset, limit))
                .map_err(map_error)?;
            keep_new(kept, seen, self.filters, self.local, response.items);
        }
        Ok(())
    }
}

/// The candidate pool one autoplay or shuffle pick draws from: a whole page of
/// titles taken from the entire library, never the newest slice of it.
///
/// The caller's anti-repeat history is applied to these rows afterwards, so the
/// draw itself stays a plain uniform sample.
pub(crate) fn draw_shuffle_pool(
    client: &AdultHubClient,
    local: &CatalogFilterSet,
    stale: &dyn Fn() -> bool,
) -> std::result::Result<RandomDraw, CatalogError> {
    draw_random_titles(
        client,
        &CatalogFilters::default(),
        Some(local),
        CATALOG_PAGE_SIZE,
        stale,
    )
}

/// The pre-0.8.0 draw: a window whose *start* is uniform over the whole catalog
/// and which wraps at its end.
///
/// Sampling `0..=total - window` instead — what this used to do — puts the first
/// and last `window` rows of the order in fewer possible draws than the middle,
/// up to `window` times fewer. On a ring every position is covered by exactly
/// `window` of the `total` starts, so all of them are equally likely.
fn legacy_draw(
    client: &AdultHubClient,
    filters: &CatalogFilters,
    local: Option<&CatalogFilterSet>,
    want: usize,
    total_hint: Option<u64>,
    budget: usize,
    stale: &dyn Fn() -> bool,
) -> std::result::Result<RandomDraw, CatalogError> {
    let window = CATALOG_PAGE_SIZE as u64;
    let total_count = match total_hint {
        Some(total) => total,
        None => {
            client
                .get_videos(&window_query(filters, 0, PROBE_LIMIT))
                .map_err(map_error)?
                .total_count
        }
    };
    let reader = WindowReader {
        client,
        filters,
        local,
        total: total_count,
        window,
    };

    let mut kept = Vec::new();
    let mut seen = HashSet::new();
    // Independent starts, so a facet that emptied the first window does not bias
    // the next one towards the rows sitting right behind it.
    for _ in 0..=budget {
        if kept.len() >= want || stale() {
            break;
        }
        reader.read(random_window_start(total_count), &mut kept, &mut seen)?;
        // A catalog no wider than one window has just been read in full.
        if total_count <= window {
            break;
        }
    }
    // Unlike the seeded path this one reads a recency-ordered list, so the rows
    // have to be shuffled before a shorter result is cut from them.
    fastrand::shuffle(&mut kept);
    Ok(RandomDraw {
        items: truncate(kept, want),
        shuffled: false,
        total_count,
    })
}

/// Which rows of a fixed order one draw covers: `window` consecutive positions
/// from `start`, wrapping at the end of a catalog wider than the window.
///
/// Pure so the uniformity claim is checkable without a server. On a catalog at
/// least `window` wide, every position lies in exactly `window` of the `total`
/// possible starts; a narrower one is read whole, so nothing is left out.
pub(super) fn window_ranges(total: u64, window: u64, start: u64) -> Vec<(u64, u64)> {
    if window == 0 || total == 0 {
        return Vec::new();
    }
    if total <= window {
        return vec![(0, total)];
    }
    let start = start % total;
    let head = window.min(total - start);
    let tail = window - head;
    if tail == 0 {
        vec![(start, head)]
    } else {
        vec![(start, head), (0, tail)]
    }
}

/// Start of one legacy window, uniform over every position of the catalog, so
/// the oldest row is as reachable as the newest. `0` for an empty catalog.
pub(super) fn random_window_start(total_count: u64) -> u64 {
    if total_count == 0 {
        0
    } else {
        fastrand::u64(0..total_count)
    }
}

/// Whether a legacy page can be followed by another one.
pub(super) fn random_page_has_more(next_page: usize, total_count: u64, limit: usize) -> bool {
    let pages = usize::try_from(total_count)
        .unwrap_or(usize::MAX)
        .div_ceil(limit.max(1))
        .max(1);
    next_page < pages
}

/// Fetches one page of the random sequence.
///
/// `page_index` counts pages inside the sequence; `seed` is the seed of the
/// sequence this page belongs to, or `None` for the first page of a new one.
///
/// The server cannot filter the local-only facets, so a slice can arrive nearly
/// empty after [`CatalogFilters::accepts`] and the browse grid's exclusions.
/// Further slices of the same seed refill it; [`plan_random_fill`] bounds how
/// many that costs.
///
/// `stale` reports that a newer catalog request has taken the tab over. It is
/// consulted before every follow-up slice, so an abandoned page costs no further
/// requests; the first slice is always read, because without it there is no page.
pub(super) fn random_catalog_page(
    client: &AdultHubClient,
    filters: &CatalogFilters,
    local: Option<&CatalogFilterSet>,
    page_index: usize,
    seed: Option<&str>,
    stale: &dyn Fn() -> bool,
) -> std::result::Result<CatalogPage, CatalogError> {
    let limit = CATALOG_PAGE_SIZE as u64;
    let starts_sequence = page_index == 0 || seed.is_none();
    let opened = match client.get_videos(&random_query(
        filters,
        // A manual reshuffle always restarts at offset 0, even inside the same
        // hour, because `refresh=true` asks for a brand-new seed.
        if starts_sequence {
            0
        } else {
            page_index as u64 * limit
        },
        "random",
        None,
        (!starts_sequence).then_some(seed).flatten(),
        starts_sequence,
        limit,
    )) {
        Ok(response) => response,
        // A resolver that rejects the value has no sequence to walk.
        Err(err) if sort_rejected(&err) => {
            return legacy_random_catalog_page(client, filters, local, page_index, None, stale);
        }
        Err(err) => return Err(map_error(err)),
    };
    let Some(sequence_seed) = opened.sequence_seed().map(str::to_string) else {
        // No seed in the reply: this server does not shuffle reproducibly, so
        // fall back once instead of pretending the page is part of a sequence.
        return legacy_random_catalog_page(
            client,
            filters,
            local,
            page_index,
            Some(opened.total_count),
            stale,
        );
    };

    // A slice the server answered with no rows at all is the end of the
    // sequence, not a thin filter: walking further would only ask past it.
    // The walk starts at the slice this page actually read: a sequence that
    // just started was read from its first slice, whatever page index the
    // caller asked for.
    let start_slice = if starts_sequence { 0 } else { page_index };
    let mut progress = WalkProgress::new(opened.has_more && !opened.items.is_empty(), start_slice);
    progress.keep(filters, local, opened.items);
    let total_count = opened.total_count;
    let walk = SequenceWalk {
        client,
        filters,
        local,
        seed: &sequence_seed,
        window: limit,
        budget: RANDOM_FILL_ATTEMPTS,
    };
    walk.fill(&mut progress, CATALOG_PAGE_SIZE, stale)?;

    let has_more = progress.has_more;
    // The next page of this sequence starts after the slices just consumed,
    // including the ones that only refilled this page.
    let next_start = progress.next_start();
    let total_count = total_count as usize;
    let WalkProgress { kept, .. } = progress;
    Ok(CatalogPage {
        // Every row the walk accepted is delivered. Cutting the page back to
        // the page size would drop the rows of the slice that crossed the
        // target, and `next_start` already points past that slice: those rows
        // would never be shown again.
        items: kept,
        next_start,
        total_count,
        has_more,
        supplemental_total: 0,
        random_seed: Some(sequence_seed),
    })
}

/// A whole page for a server that cannot shuffle: `budget + 1` cyclic windows,
/// each independent, so a scroll still cannot repeat a row inside one page.
fn legacy_random_catalog_page(
    client: &AdultHubClient,
    filters: &CatalogFilters,
    local: Option<&CatalogFilterSet>,
    page_index: usize,
    total_hint: Option<u64>,
    stale: &dyn Fn() -> bool,
) -> std::result::Result<CatalogPage, CatalogError> {
    let draw = legacy_draw(
        client,
        filters,
        local,
        CATALOG_PAGE_SIZE,
        total_hint,
        RANDOM_FILL_ATTEMPTS,
        stale,
    )?;
    let next_page = page_index + 1;
    // An empty page after the caller's retries means the active filters found
    // nothing in the whole budget; stop rather than offer endless retries.
    let has_more = !draw.items.is_empty()
        && random_page_has_more(next_page, draw.total_count, CATALOG_PAGE_SIZE);
    Ok(CatalogPage {
        items: draw.items,
        next_start: next_page,
        total_count: draw.total_count as usize,
        has_more,
        supplemental_total: 0,
        // This draw is not part of a reproducible sequence.
        random_seed: None,
    })
}

fn truncate(mut items: Vec<TvItem>, want: usize) -> Vec<TvItem> {
    items.truncate(want);
    items
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::filter_catalog_items_with;
    use std::io::Read;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    /// The `GET /api/v1/catalog/videos` call the Random paths make, reduced to the
    /// parameters the shuffle contract is defined by.
    #[derive(Debug, Clone, PartialEq, Eq)]
    struct CatalogRequest {
        offset: u64,
        limit: u64,
        sort: Option<String>,
        seed: Option<String>,
        refresh: bool,
    }

    impl CatalogRequest {
        fn shuffled(&self) -> bool {
            self.sort.as_deref() == Some("random")
        }
    }

    /// Catalog endpoint that answers every request from `responder` and records
    /// the calls, so one test can assert the page *and* its request budget.
    ///
    /// This is a mock: the rows are scripted JSON, not a database. Anything that
    /// has to hold for the server's own ordering is checked on the client's
    /// arithmetic instead, and says MODEL in its comment.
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
            limit: 0,
            sort: None,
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
                Some(("limit", value)) => request.limit = value.parse().unwrap_or_default(),
                Some(("sort", value)) => request.sort = Some(value.to_string()),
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
            400 => "Bad Request",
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
        rows: u64,
        fresh: u64,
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
        body(&items, total, offset, has_more, seed)
    }

    fn body(items: &str, total: u64, offset: u64, has_more: bool, seed: Option<&str>) -> String {
        let seed = seed
            .map(|value| format!(r#","seed":"{value}""#))
            .unwrap_or_default();
        format!(
            r#"{{"items":[{items}],"total_count":{total},"offset":{offset},"limit":{CATALOG_PAGE_SIZE},"has_more":{has_more}{seed}}}"#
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
                CATALOG_PAGE_SIZE as u64,
                6,
            ),
        )
    }

    /// A 0.7.x resolver: it serves the list but never says which shuffle it used.
    fn seedless(request: &CatalogRequest) -> (u16, String) {
        (
            200,
            slice_json(
                request.offset,
                5_000,
                true,
                None,
                CATALOG_PAGE_SIZE as u64,
                6,
            ),
        )
    }

    /// The answer of a resolver from before the `random` sort value existed.
    const REJECTED_SORT: &str =
        r#"{"detail":"Invalid sort parameter. Use latest, title, or duration."}"#;

    /// A request nobody has superseded: the fill loop keeps its full budget.
    const FRESH: fn() -> bool = || false;

    fn page(filters: &CatalogFilters, client: &AdultHubClient) -> CatalogPage {
        page_with(filters, None, client)
    }

    fn page_with(
        filters: &CatalogFilters,
        local: Option<&CatalogFilterSet>,
        client: &AdultHubClient,
    ) -> CatalogPage {
        random_catalog_page(client, filters, local, 0, None, &FRESH).expect("random page")
    }

    fn draw(client: &AdultHubClient) -> RandomDraw {
        draw_in(&CatalogFilters::default(), None, client, 4)
    }

    fn draw_in(
        filters: &CatalogFilters,
        local: Option<&CatalogFilterSet>,
        client: &AdultHubClient,
        want: usize,
    ) -> RandomDraw {
        draw_random_titles(client, filters, local, want, &FRESH).expect("random draw")
    }

    #[track_caller]
    fn assert_no_repeats(items: &[TvItem]) {
        let unique = items
            .iter()
            .map(|item| item.id.clone())
            .collect::<HashSet<_>>();
        assert_eq!(unique.len(), items.len(), "the page offered a title twice");
    }

    /// Position a drawn id came from in an `ordered_json` catalog.
    #[track_caller]
    fn position(item: &TvItem) -> u64 {
        item.id
            .strip_prefix("video-")
            .and_then(|tail| tail.parse().ok())
            .expect("position id")
    }

    // --- pure arithmetic -----------------------------------------------------

    #[test]
    fn the_fill_budget_walks_forward_and_then_stops() {
        let budget = RANDOM_FILL_ATTEMPTS;
        assert_eq!(
            plan_random_fill(CATALOG_PAGE_SIZE, CATALOG_PAGE_SIZE, true, 0, 0, budget),
            RandomFillStep::Done,
            "a full page never asks again"
        );
        assert_eq!(
            plan_random_fill(6, CATALOG_PAGE_SIZE, false, 2, 1, budget),
            RandomFillStep::Done,
            "the sequence has no further rows"
        );
        assert_eq!(
            plan_random_fill(6, CATALOG_PAGE_SIZE, true, 2, budget, budget),
            RandomFillStep::Done,
            "the request budget is spent"
        );
        assert_eq!(
            plan_random_fill(6, CATALOG_PAGE_SIZE, true, 2, 1, budget),
            RandomFillStep::Fetch { slice: 3 },
            "a thin page walks to the next slice of the same seed"
        );
        // A draw of four titles is full long before the page size, and must stop.
        assert_eq!(
            plan_random_fill(4, 4, true, 0, 0, RANDOM_DRAW_SLICES),
            RandomFillStep::Done
        );
        assert_eq!(
            plan_random_fill(4, CATALOG_PAGE_SIZE, true, 0, 0, 1),
            RandomFillStep::Fetch { slice: 1 }
        );
        assert_eq!(
            plan_random_fill(4, CATALOG_PAGE_SIZE, true, 1, 1, 1),
            RandomFillStep::Done,
            "a small budget cannot be walked past"
        );
    }

    #[test]
    fn a_full_page_can_be_followed_on_the_last_page_it_cannot() {
        assert!(random_page_has_more(1, 120, 50));
        assert!(random_page_has_more(2, 120, 50));
        assert!(!random_page_has_more(3, 120, 50));
        // An empty library never reports another page.
        assert!(!random_page_has_more(1, 0, 50));
    }

    #[test]
    fn only_a_rejected_sort_value_downgrades_the_draw() {
        let rejected = AdultHubError::Api {
            status: 400,
            message: "Invalid sort parameter. Use latest, title, or duration.".into(),
            code: None,
        };
        assert!(sort_rejected(&rejected));
        // A query validation reports the same refusal as 422, and the body
        // names the parameter it rejected.
        let validated = AdultHubError::Api {
            status: 422,
            message: r#"{"detail":[{"type":"literal_error","loc":["query","sort"],"msg":"Input should be 'latest'"}]}"#.into(),
            code: None,
        };
        assert!(sort_rejected(&validated));
        // Another validation failure says nothing about shuffling support, and an
        // authentication or server failure must never hide behind a fallback.
        for err in [
            AdultHubError::Api {
                status: 400,
                message: "offset must be greater than or equal to 0".into(),
                code: None,
            },
            AdultHubError::Api {
                status: 422,
                message: r#"{"detail":[{"type":"less_than_equal","loc":["query","limit"],"msg":"Input should be less than or equal to 100"}]}"#.into(),
                code: None,
            },
            AdultHubError::Api {
                status: 500,
                message: "internal error".into(),
                code: None,
            },
            AdultHubError::Unauthorized {
                status: 401,
                message: "gone".into(),
            },
            AdultHubError::NotFound("no route".into()),
        ] {
            assert!(!sort_rejected(&err), "{err}");
        }
    }

    #[test]
    fn one_window_reads_the_rows_it_claims() {
        // Fully inside the catalog: one range, no wrap.
        assert_eq!(window_ranges(1_000, 50, 0), vec![(0, 50)]);
        assert_eq!(window_ranges(1_000, 50, 250), vec![(250, 50)]);
        // Straddling the end: the tail is taken from the head, so nothing is
        // skipped and nothing is read twice.
        assert_eq!(window_ranges(1_000, 50, 980), vec![(980, 20), (0, 30)]);
        assert_eq!(window_ranges(1_000, 50, 999), vec![(999, 1), (0, 49)]);
        // A catalog no wider than the window is read whole, from any start.
        assert_eq!(window_ranges(30, 50, 17), vec![(0, 30)]);
        assert_eq!(window_ranges(50, 50, 0), vec![(0, 50)]);
        // Nothing to sample, or nothing asked for.
        assert!(window_ranges(0, 50, 0).is_empty());
        assert!(window_ranges(1_000, 0, 10).is_empty());
    }

    #[test]
    fn every_position_of_the_catalog_is_equally_reachable() {
        // MODEL, not mock: the claim is about the client's own offset arithmetic,
        // so it is checked exhaustively instead of through a scripted server.
        //
        // On a ring, position `p` lies in the window started at each of exactly
        // `window` different starts. Any other coverage would mean some titles are
        // harder to reach than others.
        for (total, window) in [(1_000_u64, 50_u64), (60, 50), (101, 50), (37, 50)] {
            let mut covered = vec![0_u64; total as usize];
            for start in 0..total {
                let ranges = window_ranges(total, window, start);
                let rows = ranges
                    .iter()
                    .map(|(offset, limit)| {
                        assert!(*offset < total, "start {start} ran past the catalog");
                        assert!(*offset + *limit <= total.max(window), "start {start}");
                        assert!(*limit > 0, "start {start} asked for nothing");
                        *limit
                    })
                    .sum::<u64>();
                assert!(rows <= window, "start {start} read {rows} of {window}");
                let mut seen = HashSet::new();
                for (offset, limit) in ranges {
                    for row in offset..offset + limit {
                        assert!(seen.insert(row), "start {start} read {row} twice");
                        covered[row as usize] += 1;
                    }
                }
            }
            let reach = if total <= window { total } else { window };
            assert!(
                covered.iter().all(|count| *count == reach),
                "total {total}: unequal reach {covered:?}"
            );
        }
    }

    #[test]
    fn a_truncated_window_would_starve_both_edges() {
        // Why the fallback does not sample `0..=total - window` any more, and why
        // the window has to wrap: the newest-anchored rule that used to draw here
        // cannot reach the oldest rows as often as the newest ones.
        let total = 1_000_u64;
        let window = 50_u64;
        let mut biased = vec![0_u64; total as usize];
        for start in 0..=(total - window) {
            for row in start..start + window {
                biased[row as usize] += 1;
            }
        }
        // The newest row and the oldest row each had exactly one start that could
        // show them; a middle row had {window}. Up to fifty times less likely.
        assert_eq!(biased[0], 1);
        assert_eq!(
            biased[500], window,
            "the middle was reachable {window} times"
        );
        assert_eq!(biased[total as usize - 1], 1);
        assert!(
            biased[..(window - 1) as usize]
                .iter()
                .all(|count| *count < window)
                && biased[(total - window + 1) as usize..]
                    .iter()
                    .all(|count| *count < window),
            "both edges were short: {biased:?}"
        );
    }

    #[test]
    fn a_fallback_draw_spreads_over_the_whole_catalog() {
        // MODEL of `legacy_draw`: read one cyclic window, shuffle it, keep the
        // first title. Measured over the client's own randomness, so no server is
        // involved and the result is reproducible.
        const TOTAL: u64 = 1_000;
        const DRAWS: usize = 60_000;
        fastrand::seed(58);
        let mut deciles = [0_usize; 10];
        let mut beyond_first_page = 0_usize;
        for _ in 0..DRAWS {
            let ranges = window_ranges(TOTAL, CATALOG_PAGE_SIZE as u64, random_window_start(TOTAL));
            let rows = ranges
                .iter()
                .flat_map(|&(offset, limit)| offset..offset + limit)
                .collect::<Vec<_>>();
            let picked = rows[fastrand::usize(0..rows.len())];
            deciles[(picked / (TOTAL / 10)) as usize] += 1;
            if picked >= CATALOG_PAGE_SIZE as u64 {
                beyond_first_page += 1;
            }
        }
        let expected = DRAWS / 10;
        for (decile, count) in deciles.iter().enumerate() {
            assert!(
                count.abs_diff(expected) * 100 <= expected * 6,
                "decile {decile}: {count} draws against {expected} expected"
            );
        }
        // The page the old code could not lose: rows 50.. are 95 % of this
        // catalog, while a head-anchored draw would never leave it at all.
        assert!(beyond_first_page * 100 > DRAWS * 94);
    }

    #[test]
    fn a_fallback_start_never_leaves_the_catalog() {
        fastrand::seed(7);
        for total in [0_u64, 1, 49, 50, 51, 250, 10_000] {
            for _ in 0..200 {
                let start = random_window_start(total);
                assert!(start < total.max(1), "total {total} drew {start}");
            }
        }
        assert_eq!(random_window_start(0), 0, "nothing to sample");
    }

    // --- the seeded sequence -------------------------------------------------

    #[test]
    fn the_tab_asks_the_server_to_shuffle_and_then_follows_its_seed() {
        let catalog = ScriptedCatalog::start(thin_seeded);
        let page = page(&unwatched_filters(), &catalog.client());
        let requests = catalog.requests();

        assert_eq!(
            (
                requests[0].sort.as_deref(),
                requests[0].refresh,
                requests[0].seed.as_deref(),
                requests[0].offset,
                requests[0].limit,
            ),
            (Some("random"), true, None, 0, CATALOG_PAGE_SIZE as u64),
            "the first slice starts a new sequence and asks for a whole page"
        );
        assert!(
            requests[1..].iter().all(|request| request.shuffled()
                && !request.refresh
                && request.seed.as_deref() == Some("seq-1")),
            "a fill stays inside the sequence it started, without re-drawing"
        );
        assert_eq!(page.random_seed.as_deref(), Some("seq-1"));
    }

    #[test]
    fn a_thin_first_page_walks_the_sequence_up_to_its_budget() {
        let catalog = ScriptedCatalog::start(thin_seeded);
        let page = page(&unwatched_filters(), &catalog.client());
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
        assert_no_repeats(&page.items);
        assert_eq!(page.next_start, RANDOM_FILL_ATTEMPTS + 1);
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
                    CATALOG_PAGE_SIZE as u64,
                    CATALOG_PAGE_SIZE as u64,
                ),
            )
        });
        let page = page(&unwatched_filters(), &catalog.client());

        assert_eq!(page.items.len(), CATALOG_PAGE_SIZE);
        assert_eq!(catalog.requests().len(), 1);
        assert_eq!(page.next_start, 1);
    }

    #[test]
    fn a_scroll_continues_after_the_slices_the_first_page_consumed() {
        let catalog = ScriptedCatalog::start(thin_seeded);
        let client = catalog.client();
        let filters = unwatched_filters();
        let first = page(&filters, &client);
        let second = random_catalog_page(
            &client,
            &filters,
            None,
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
            "the scroll continues the same shuffle, so the same titles come back"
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
    fn a_reclick_of_the_tab_draws_a_fresh_sequence() {
        // A dense server, so one request is one page and the sequence positions
        // of the calls stay readable.
        let catalog = ScriptedCatalog::start(|request| {
            (
                200,
                slice_json(
                    request.offset,
                    5_000,
                    true,
                    Some("seq-1"),
                    CATALOG_PAGE_SIZE as u64,
                    CATALOG_PAGE_SIZE as u64,
                ),
            )
        });
        let client = catalog.client();
        let filters = unwatched_filters();
        let first = page(&filters, &client);
        random_catalog_page(
            &client,
            &filters,
            None,
            first.next_start + 2,
            first.random_seed.as_deref(),
            &FRESH,
        )
        .expect("third page");
        page(&filters, &client);
        let requests = catalog.requests();

        assert_eq!(requests.len(), 3);
        assert_eq!(requests[1].offset, 150, "a scroll sends its offset");
        assert_eq!(
            requests[2],
            CatalogRequest {
                offset: 0,
                limit: CATALOG_PAGE_SIZE as u64,
                sort: Some("random".into()),
                seed: None,
                refresh: true,
            },
            "a reshuffle restarts the sequence instead of paging on"
        );
    }

    #[test]
    fn a_server_that_repeats_its_slice_adds_no_duplicates() {
        // Every offset answers with the same six kept rows: the walk can spend
        // its budget, but it cannot show a title twice.
        let catalog = ScriptedCatalog::start(|_| {
            (
                200,
                slice_json(0, 5_000, true, Some("seq-1"), CATALOG_PAGE_SIZE as u64, 6),
            )
        });
        let page = page(&unwatched_filters(), &catalog.client());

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
        let page = page(&unwatched_filters(), &catalog.client());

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
        let page = page(&unwatched_filters(), &catalog.client());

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
        let client = catalog.client();
        let failure = random_catalog_page(&client, &unwatched_filters(), None, 0, None, &FRESH);

        assert!(
            matches!(failure, Err(CatalogError::Unauthorized)),
            "a failed fill must surface, not shorten the page"
        );
        // Slices 0 and 50 answered, the third failed, and the walk stopped.
        assert_eq!(catalog.requests().len(), 3);
    }

    // --- the local exclusion snapshot ---------------------------------------

    #[test]
    fn local_exclusions_count_against_the_fill_budget() {
        // The regression the field report measured as "five or six results": the
        // server's slice is full, but six of its fifty rows carry an excluded tag
        // and the browse grid drops them *after* the page was assembled. The walk
        // now sees the same predicate, so it keeps filling to a real page.
        let excluded = CatalogFilterSet::with_excluded_tags(&["taboo"]);
        let catalog =
            ScriptedCatalog::start(|request| (200, ordered_page(request, 5_000, Some("seq-1"), 6)));
        let client = catalog.client();
        let page = page_with(&CatalogFilters::default(), Some(&excluded), &client);

        assert!(
            page.items.len() >= CATALOG_PAGE_SIZE,
            "the page was cut below a full page: {}",
            page.items.len()
        );
        assert_eq!(
            filter_catalog_items_with(&excluded, page.items.clone()).len(),
            page.items.len(),
            "the grid would still shorten the page"
        );
        assert_no_repeats(&page.items);
        assert_eq!(
            catalog.requests().len(),
            2,
            "one slice is not enough once its blocked rows are dropped"
        );
    }

    #[test]
    fn a_page_that_overfills_keeps_every_row() {
        // The slice that crosses the page size brings more rows than the page
        // holds. Those rows belong to a slice the walk already read, and the next
        // page starts after that slice: cutting them off would lose them for
        // good, because nothing asks for them again.
        let catalog = ScriptedCatalog::start(|request| {
            let fresh = if request.offset == 0 { 44 } else { 40 };
            (
                200,
                slice_json(
                    request.offset,
                    5_000,
                    true,
                    Some("seq-1"),
                    CATALOG_PAGE_SIZE as u64,
                    fresh,
                ),
            )
        });
        let client = catalog.client();
        let filters = unwatched_filters();
        let page = page(&filters, &client);

        assert_eq!(
            page.items.len(),
            84,
            "the rows of the slice that crossed the page size were dropped"
        );
        assert!(
            page.items.iter().any(|item| item.id == "free-50-0"),
            "the second slice never reached the grid"
        );
        assert_no_repeats(&page.items);
        assert_eq!(
            catalog.requests().len(),
            2,
            "the walk stopped when the page was full"
        );
        assert_eq!(
            page.next_start, 2,
            "the next page starts after the slices read"
        );

        // The page after it continues the same sequence and repeats nothing.
        let second = random_catalog_page(
            &client,
            &filters,
            None,
            page.next_start,
            page.random_seed.as_deref(),
            &FRESH,
        )
        .expect("second page");
        let both = page
            .items
            .iter()
            .chain(second.items.iter())
            .map(|item| item.id.clone())
            .collect::<HashSet<_>>();
        assert_eq!(
            both.len(),
            page.items.len() + second.items.len(),
            "the two pages overlap"
        );
    }

    #[test]
    fn a_new_sequence_does_not_skip_a_slice() {
        // A page index without a seed starts a new sequence, and a new sequence
        // is read from its first slice. The walk then has to continue from there:
        // starting at the page index would leave the slices in between unread,
        // and the next page would jump over them as well.
        let catalog = ScriptedCatalog::start(thin_seeded);
        let client = catalog.client();
        let page = random_catalog_page(&client, &unwatched_filters(), None, 2, None, &FRESH)
            .expect("random page");
        let requests = catalog.requests();

        assert_eq!(
            requests[0].offset, 0,
            "a new sequence starts at its first slice"
        );
        assert!(
            requests[0].refresh,
            "a new sequence asks the server for a new seed"
        );
        assert_eq!(
            requests
                .iter()
                .map(|request| request.offset)
                .collect::<Vec<_>>(),
            (0..=RANDOM_FILL_ATTEMPTS as u64)
                .map(|slice| slice * CATALOG_PAGE_SIZE as u64)
                .collect::<Vec<_>>(),
            "the walk skipped the slices between the first one and the page index"
        );
        assert_eq!(page.next_start, RANDOM_FILL_ATTEMPTS + 1);
    }

    #[test]
    fn a_slice_the_exclusions_empty_shows_no_hidden_row() {
        let excluded = CatalogFilterSet::with_excluded_tags(&["taboo"]);
        let catalog = ScriptedCatalog::start(|request| {
            (
                200,
                ordered_page(request, 5_000, Some("seq-1"), CATALOG_PAGE_SIZE as u64),
            )
        });
        let page = page_with(
            &CatalogFilters::default(),
            Some(&excluded),
            &catalog.client(),
        );

        assert!(page.items.is_empty(), "an excluded title reached the grid");
        assert_eq!(catalog.requests().len(), RANDOM_FILL_ATTEMPTS + 1);
        assert!(
            page.has_more,
            "the catalog is not exhausted, only the facets"
        );
    }

    fn ordered_page(
        request: &CatalogRequest,
        total: u64,
        seed: Option<&str>,
        blocked: u64,
    ) -> String {
        let limit = request.limit.max(1);
        let rows = (0..limit)
            .map(|index| {
                let position = request.offset + index;
                let blocked_row = index < blocked;
                format!(
                    r#"{{"id":"video-{position}","title":"T{position}","duration_seconds":600{}}}"#,
                    if blocked_row {
                        r#","tags":["taboo"]"#
                    } else {
                        ""
                    }
                )
            })
            .collect::<Vec<_>>()
            .join(",");
        body(&rows, total, request.offset, true, seed)
    }

    // --- servers that cannot shuffle ----------------------------------------

    #[test]
    fn a_server_that_rejects_the_random_sort_still_gets_a_full_page() {
        let catalog = ScriptedCatalog::start(|request| {
            if request.shuffled() {
                return (400, REJECTED_SORT.to_string());
            }
            (
                200,
                slice_json(
                    request.offset,
                    5_000,
                    request.limit == CATALOG_PAGE_SIZE as u64,
                    None,
                    request.limit,
                    request.limit,
                ),
            )
        });
        let page = page(&CatalogFilters::default(), &catalog.client());
        let requests = catalog.requests();

        assert_eq!(page.items.len(), CATALOG_PAGE_SIZE);
        assert!(page.random_seed.is_none(), "no sequence exists");
        assert_eq!(
            requests.first().map(|request| request.offset),
            Some(0),
            "the tab still tries the server's shuffle first"
        );
        assert!(
            requests[1..].iter().all(|request| !request.shuffled()),
            "a rejected value is not asked for again inside one page"
        );
        // The two probes are the rejected sequence and the total, and everything
        // after them has to be the ranges of the one window that filled the page.
        // Compared against `window_ranges` rather than a count, because a start near
        // the end of the catalog legitimately wraps into a second range: counting
        // calls would blame the wrap for a fill that never happened.
        assert!(
            requests.len() >= 3,
            "the probes and the drawn window: {}",
            requests.len()
        );
        let drawn = &requests[2..];
        let start = drawn.first().expect("the fallback drew a window").offset;
        assert_eq!(
            drawn
                .iter()
                .map(|request| (request.offset, request.limit))
                .collect::<Vec<_>>(),
            window_ranges(5_000, CATALOG_PAGE_SIZE as u64, start),
            "a full window costs its own ranges and no fill: {drawn:?}"
        );
        assert_no_repeats(&page.items);
    }

    #[test]
    fn a_seed_less_server_falls_back_and_still_refills_the_page() {
        // 0.7.x: no seed echoed, so the tab draws a window and walks from there.
        let catalog = ScriptedCatalog::start(seedless);
        let page = page(&unwatched_filters(), &catalog.client());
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
            // The rejected sequence probe is skipped here (the server answers, it
            // just does not echo a seed), so: the total probe, the drawn window and
            // the bounded walk under it.
            requests.len() <= 1 + RANDOM_FILL_ATTEMPTS + 1,
            "the draw costs at most one request beyond the fill: {}",
            requests.len()
        );
        assert_eq!(page.next_start, 1);
        assert!(page.has_more);
    }

    #[test]
    fn a_fallback_page_reaches_past_the_newest_page_of_the_catalog() {
        // The measurable claim: across many draws, most titles come from below
        // the first page of the fixed order. A `0..=total - window` draw with the
        // old coin flip could not pass this.
        const DRAWS: usize = 60;
        fastrand::seed(58);
        let catalog = ScriptedCatalog::start(|request| {
            if request.shuffled() {
                return (400, REJECTED_SORT.to_string());
            }
            (200, ordered_page(request, 1_000, None, 0))
        });
        let client = catalog.client();
        let mut beyond = 0_usize;
        let mut drawn = 0_usize;
        for _ in 0..DRAWS {
            let draw = draw_in(&CatalogFilters::default(), None, &client, 1);
            for item in &draw.items {
                drawn += 1;
                if position(item) >= CATALOG_PAGE_SIZE as u64 {
                    beyond += 1;
                }
            }
        }
        assert_eq!(drawn, DRAWS);
        assert!(
            beyond * 100 > drawn * 80,
            "a window anchored on the newest rows could not clear this: only              {beyond} of {drawn} draws left the first page"
        );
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
                    request.limit.max(1),
                    request.limit.max(1),
                ),
            )
        });
        let page = page(&unwatched_filters(), &catalog.client());

        assert_eq!(page.items.len(), CATALOG_PAGE_SIZE);
        assert!(
            catalog.requests().len() <= 3,
            "a full slice needs no fill: {}",
            catalog.requests().len()
        );
    }

    #[test]
    fn a_small_catalog_is_never_sampled_partially() {
        let catalog = ScriptedCatalog::start(|request| {
            if request.shuffled() {
                return (400, REJECTED_SORT.to_string());
            }
            (200, ordered_page(request, 12, None, 0))
        });
        let draw = draw_in(&CatalogFilters::default(), None, &catalog.client(), 4);

        assert_eq!(draw.items.len(), 4, "twelve titles is enough for four");
        assert_eq!(draw.total_count, 12);
        assert!(
            catalog
                .requests()
                .iter()
                .filter(|request| !request.shuffled())
                .all(|request| request.offset + request.limit <= 12),
            "a window wider than the catalog must not ask for rows that do not exist"
        );
    }

    // --- cancellation --------------------------------------------------------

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
        let page = random_catalog_page(
            &catalog.client(),
            &unwatched_filters(),
            None,
            0,
            None,
            &stale,
        )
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
            let catalog = ScriptedCatalog::start(seedless);
            let stale = || true;
            let page = random_catalog_page(
                &catalog.client(),
                &unwatched_filters(),
                None,
                0,
                None,
                &stale,
            )
            .expect("abandoned fallback page");

            assert!(page.random_seed.is_none(), "seed {seed}: not a sequence");
            // An uncancelled fallback at this density walks its whole budget and
            // costs eight calls; only the probes and the draw are unavoidable.
            assert!(
                catalog.requests().len() <= 2,
                "seed {seed}: {} calls after the tab moved on",
                catalog.requests().len()
            );
            assert!(page.items.len() <= CATALOG_PAGE_SIZE);
        }
    }

    // --- the shared draw -----------------------------------------------------

    #[test]
    fn a_draw_never_asks_for_the_newest_page() {
        let catalog = ScriptedCatalog::start(|request| {
            (
                200,
                slice_json(
                    request.offset,
                    5_000,
                    true,
                    Some("seq-1"),
                    CATALOG_PAGE_SIZE as u64,
                    CATALOG_PAGE_SIZE as u64,
                ),
            )
        });
        let drawn = draw(&catalog.client());
        let requests = catalog.requests();

        assert!(
            requests.iter().all(|request| request.shuffled()),
            "an unshuffled request would put the newest titles first: {requests:?}"
        );
        assert_eq!(requests.len(), 1);
        assert!(requests[0].refresh && requests[0].seed.is_none());
        assert!(drawn.shuffled);
        assert_eq!(drawn.items.len(), 4);
    }

    #[test]
    fn a_draw_keeps_the_order_the_server_shuffled_in() {
        // Re-shuffling a seeded slice locally would hide which rows the sequence
        // actually started with, and the sequence is already uniform.
        let catalog =
            ScriptedCatalog::start(|request| (200, ordered_page(request, 5_000, Some("seq-1"), 0)));
        let drawn = draw_in(&CatalogFilters::default(), None, &catalog.client(), 4);

        assert_eq!(
            drawn
                .items
                .iter()
                .map(|item| item.id.clone())
                .collect::<Vec<_>>(),
            vec!["video-0", "video-1", "video-2", "video-3"],
            "the first rows of the server's permutation, in order"
        );
    }

    #[test]
    fn each_draw_starts_its_own_sequence() {
        // Two deliberate "surprise me" clicks are meant to surprise twice, so the
        // second must not resume the first page.
        let catalog = ScriptedCatalog::start(|request| {
            (
                200,
                slice_json(
                    request.offset,
                    5_000,
                    true,
                    Some("seq-1"),
                    CATALOG_PAGE_SIZE as u64,
                    CATALOG_PAGE_SIZE as u64,
                ),
            )
        });
        let client = catalog.client();
        draw(&client);
        draw(&client);
        let requests = catalog.requests();

        assert_eq!(requests.len(), 2);
        assert!(
            requests
                .iter()
                .all(|request| request.refresh && request.offset == 0),
            "every draw asks for a new seed: {requests:?}"
        );
    }

    #[test]
    fn a_thin_draw_refills_from_the_same_sequence() {
        let catalog = ScriptedCatalog::start(|request| {
            (
                200,
                slice_json(request.offset, 5_000, true, Some("seq-1"), 50, 1),
            )
        });
        let drawn = draw_in(&unwatched_filters(), None, &catalog.client(), 4);
        let requests = catalog.requests();

        assert_eq!(drawn.items.len(), 4, "one kept row per slice is not enough");
        assert_eq!(requests.len(), 4, "three follow-ups, then the draw is full");
        assert_eq!(
            requests
                .iter()
                .map(|request| request.offset)
                .collect::<Vec<_>>(),
            vec![0, 50, 100, 150]
        );
        assert!(
            requests[1..]
                .iter()
                .all(|request| !request.refresh && request.seed.as_deref() == Some("seq-1")),
            "a refill stays in the sequence, so it cannot repeat a title"
        );
        assert_no_repeats(&drawn.items);
    }

    #[test]
    fn a_draw_spends_its_own_smaller_budget() {
        // Four titles must not cost the six requests a page is allowed.
        let catalog = ScriptedCatalog::start(|request| {
            (
                200,
                slice_json(request.offset, 5_000, true, Some("seq-1"), 50, 0),
            )
        });
        let drawn = draw_in(&unwatched_filters(), None, &catalog.client(), 4);

        assert!(drawn.items.is_empty(), "nothing survived the facet");
        assert_eq!(catalog.requests().len(), RANDOM_DRAW_SLICES + 1);
    }

    #[test]
    fn a_draw_of_a_small_catalog_returns_what_exists() {
        let catalog = ScriptedCatalog::start(|request| {
            (
                200,
                slice_json(request.offset, 3, false, Some("seq-1"), 3, 3),
            )
        });
        let drawn = draw_in(&CatalogFilters::default(), None, &catalog.client(), 8);

        assert_eq!(drawn.items.len(), 3, "eight titles from a library of three");
        assert_eq!(catalog.requests().len(), 1);
        assert_eq!(drawn.total_count, 3);
    }

    #[test]
    fn a_cancelled_draw_costs_one_request() {
        let catalog = ScriptedCatalog::start(|request| {
            (
                200,
                slice_json(request.offset, 5_000, true, Some("seq-1"), 50, 1),
            )
        });
        let client = catalog.client();
        let gone = || true;
        let drawn =
            draw_random_titles(&client, &unwatched_filters(), None, 4, &gone).expect("draw");

        assert_eq!(
            catalog.requests().len(),
            1,
            "the abandoned follow-ups were never sent"
        );
        assert_eq!(drawn.items.len(), 1, "what arrived is still delivered");
    }

    #[test]
    fn a_draw_reports_a_server_failure_instead_of_drawing_from_nothing() {
        let catalog = ScriptedCatalog::start(|_| (500, r#"{"detail":"boom"}"#.to_string()));
        let failure = draw_random_titles(
            &catalog.client(),
            &CatalogFilters::default(),
            None,
            4,
            &FRESH,
        );

        assert!(
            matches!(failure, Err(CatalogError::Api(_))),
            "a broken server must not look like an empty library"
        );
        assert!(
            catalog.requests().iter().all(CatalogRequest::shuffled),
            "a failed shuffle must not resume on the newest page"
        );
    }

    #[test]
    fn a_draw_reports_the_session_loss_through_the_same_door() {
        let catalog = ScriptedCatalog::start(|_| (401, r#"{"detail":"gone"}"#.to_string()));
        let failure = draw_random_titles(
            &catalog.client(),
            &CatalogFilters::default(),
            None,
            4,
            &FRESH,
        );

        assert!(matches!(failure, Err(CatalogError::Unauthorized)));
    }

    #[test]
    fn a_draw_respects_the_local_exclusions() {
        let excluded = CatalogFilterSet::with_excluded_tags(&["taboo"]);
        let catalog = ScriptedCatalog::start(|request| {
            (200, ordered_page(request, 5_000, Some("seq-1"), 49))
        });
        let client = catalog.client();
        let drawn = draw_in(&CatalogFilters::default(), Some(&excluded), &client, 4);

        assert_eq!(drawn.items.len(), 4, "one clean row per slice");
        assert_eq!(
            filter_catalog_items_with(&excluded, drawn.items.clone()).len(),
            4,
            "a hidden title was drawn"
        );
        assert_eq!(catalog.requests().len(), RANDOM_DRAW_SLICES + 1);
    }
}
