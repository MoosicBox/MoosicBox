//! Continuation paging mapped onto `moosicbox_paging`.
//!
//! `YouTube` pages lists with opaque continuation tokens; `MoosicBox` asks for
//! `offset`/`limit` windows. A [`Cursor`] keeps the items fetched so far for
//! one list (one endpoint and query) and the token of the next page, and
//! fetches pages until a window is covered. The [`PagingResponse`]'s fetch
//! function shares the cursor, so later windows reuse what is already
//! fetched.
//!
//! Each window is usually its own request to the server (infinite scroll
//! asks for the next window as the last one comes into view), so the
//! [`CursorCache`] keeps each list's cursor for a while ([`cached_paged`]):
//! the next window continues from the last token fetched instead of walking
//! the list again from its first page. A list the cache doesn't have (never
//! asked for, expired, or crowded out) is walked from the start.

use std::{
    any::Any,
    collections::BTreeMap,
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex as StdMutex, PoisonError},
    time::{Duration, SystemTime},
};

use moosicbox_paging::{Page, PagingResponse, PagingResult};
use moosicbox_youtube_models::innertube::ItemsPage;
use switchy_async::sync::Mutex;

use super::InnerTubeError;

/// A boxed future of a continuation page.
pub type NextPageFuture<T> =
    Pin<Box<dyn Future<Output = Result<ItemsPage<T>, InnerTubeError>> + Send>>;

/// Fetches the page a continuation token names.
pub type NextPage<T> = Arc<dyn Fn(String) -> NextPageFuture<T> + Send + Sync>;

/// How many empty pages in a row end a list. `YouTube` occasionally answers a
/// continuation with no items but another token; a run of them means the
/// list is over.
pub const MAX_EMPTY_PAGES: usize = 3;

/// The items of one list fetched so far, and the next page's token.
#[derive(Debug)]
pub struct Cursor<T> {
    items: Vec<T>,
    continuation: Option<String>,
}

impl<T> Cursor<T> {
    /// A cursor starting with the list's first page.
    #[must_use]
    pub fn new(first: ItemsPage<T>) -> Self {
        Self {
            items: first.items,
            continuation: first.continuation,
        }
    }

    /// The items fetched so far.
    #[must_use]
    pub fn items(&self) -> &[T] {
        &self.items
    }

    /// Whether more pages remain.
    #[must_use]
    pub const fn has_next(&self) -> bool {
        self.continuation.is_some()
    }

    /// Fetches pages until there are at least `count` items or the list
    /// ends. A failed fetch keeps the token, so a later call retries it.
    ///
    /// # Errors
    ///
    /// * If fetching a page fails
    pub async fn fill(&mut self, count: usize, next: &NextPage<T>) -> Result<(), InnerTubeError> {
        let mut empty_pages = 0;
        while self.items.len() < count {
            let Some(token) = self.continuation.clone() else {
                break;
            };
            let page = next(token.clone()).await?;
            if page.items.is_empty() {
                empty_pages += 1;
                if empty_pages >= MAX_EMPTY_PAGES || page.continuation.as_ref() == Some(&token) {
                    log::debug!("InnerTube list ended after {empty_pages} empty page(s)");
                    self.continuation = None;
                    break;
                }
            } else {
                empty_pages = 0;
            }
            self.items.extend(page.items);
            self.continuation = page.continuation;
        }
        Ok(())
    }
}

/// Which list a cached cursor walks: the endpoint, what it was asked for
/// (a query, or a browse id), and its `params` (a search filter, a channel
/// tab, a sort).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CursorKey {
    /// The endpoint (`search`, `browse`).
    pub endpoint: &'static str,
    /// The query or browse id.
    pub id: String,
    /// The request's `params`, when it has any.
    pub params: Option<String>,
}

impl CursorKey {
    /// The list `endpoint` answers for `id` with `params`.
    #[must_use]
    pub fn new(endpoint: &'static str, id: impl Into<String>, params: Option<&str>) -> Self {
        Self {
            endpoint,
            id: id.into(),
            params: params.map(ToString::to_string),
        }
    }
}

/// A shared cursor and how its list's next pages are fetched (which can
/// depend on the client that answered the first).
type CachedList<T> = (Arc<Mutex<Cursor<T>>>, NextPage<T>);

/// A cached list (or value) and when it expires.
struct CachedCursor {
    /// A [`CachedList`] of the item type the entry's key names, or a value
    /// of that type ([`CursorCache::keep`]).
    value: Arc<dyn Any + Send + Sync>,
    expires_at: SystemTime,
}

/// What time it is, for the [`CursorCache`]'s expiry.
pub type Clock = Arc<dyn Fn() -> SystemTime + Send + Sync>;

/// How long a list's cursor is kept by default: long enough to scroll
/// through it, short enough that a list asked for again later is fresh.
pub const DEFAULT_CURSOR_TTL: Duration = Duration::from_mins(10);

/// How many lists' cursors are kept by default.
pub const DEFAULT_MAX_CURSORS: usize = 256;

/// Lists' cursors, kept for a while so a later window of a list continues
/// from where the last one stopped (see the [module docs](self)).
///
/// An entry expires a fixed time after its list's first page was fetched
/// (so a list is never older than that), and when more lists than the
/// cache holds are cached, the one expiring soonest is dropped.
pub struct CursorCache {
    entries: StdMutex<BTreeMap<(CursorKey, &'static str), CachedCursor>>,
    ttl: Duration,
    max_entries: usize,
    clock: Clock,
}

impl std::fmt::Debug for CursorCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CursorCache")
            .field("len", &self.len())
            .field("ttl", &self.ttl)
            .field("max_entries", &self.max_entries)
            .finish_non_exhaustive()
    }
}

impl Default for CursorCache {
    fn default() -> Self {
        Self::new(DEFAULT_CURSOR_TTL, DEFAULT_MAX_CURSORS)
    }
}

impl CursorCache {
    /// A cache keeping up to `max_entries` lists' cursors for `ttl` each,
    /// timed by `switchy_time`.
    #[must_use]
    pub fn new(ttl: Duration, max_entries: usize) -> Self {
        Self::with_clock(ttl, max_entries, Arc::new(switchy_time::now))
    }

    /// A cache like [`Self::new`], timed by `clock`.
    #[must_use]
    pub fn with_clock(ttl: Duration, max_entries: usize, clock: Clock) -> Self {
        Self {
            entries: StdMutex::new(BTreeMap::new()),
            ttl,
            max_entries,
            clock,
        }
    }

    fn entries(
        &self,
    ) -> std::sync::MutexGuard<'_, BTreeMap<(CursorKey, &'static str), CachedCursor>> {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// How many lists' cursors it holds (expired ones included until they
    /// are next looked at).
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries().len()
    }

    /// Whether it holds no cursor.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Forgets every cursor (the session changed, so the lists may too).
    pub fn clear(&self) {
        self.entries().clear();
    }

    /// The unexpired entry `key` of type `V`.
    fn get_any<V: Send + Sync + 'static>(&self, key: &CursorKey) -> Option<Arc<V>> {
        let now = (self.clock)();
        let entry = {
            let mut entries = self.entries();
            entries.retain(|_, entry| entry.expires_at > now);
            Arc::clone(
                &entries
                    .get(&(key.clone(), std::any::type_name::<V>()))?
                    .value,
            )
        };
        entry.downcast::<V>().ok()
    }

    /// Keeps `value` as the entry `key` of type `V`.
    fn insert_any<V: Send + Sync + 'static>(&self, key: CursorKey, value: V) {
        if self.max_entries == 0 {
            return;
        }
        let expires_at = (self.clock)() + self.ttl;
        let mut entries = self.entries();
        let key = (key, std::any::type_name::<V>());
        while !entries.contains_key(&key) && entries.len() >= self.max_entries {
            let Some(soonest) = entries
                .iter()
                .min_by_key(|(_, entry)| entry.expires_at)
                .map(|(key, _)| key.clone())
            else {
                break;
            };
            entries.remove(&soonest);
        }
        entries.insert(
            key,
            CachedCursor {
                value: Arc::new(value),
                expires_at,
            },
        );
    }

    /// The unexpired list `key` of `T`s.
    fn get<T: Send + 'static>(&self, key: &CursorKey) -> Option<CachedList<T>> {
        let list = self.get_any::<CachedList<T>>(key)?;
        Some((list.0.clone(), list.1.clone()))
    }

    /// Keeps `list` as the list `key` of `T`s.
    fn insert<T: Send + 'static>(&self, key: CursorKey, list: CachedList<T>) {
        self.insert_any(key, list);
    }

    /// What was kept as `key` with [`Self::keep`], unless it expired: what
    /// a list's first page said besides its items (a channel's home page,
    /// a tab's sort chips), so asking again needs no request.
    #[must_use]
    pub fn value<V: Clone + Send + Sync + 'static>(&self, key: &CursorKey) -> Option<V> {
        self.get_any::<V>(key).map(|value| V::clone(&value))
    }

    /// Keeps `value` as `key` (one value per key and type), expiring and
    /// crowded out like a list's cursor.
    pub fn keep<V: Clone + Send + Sync + 'static>(&self, key: CursorKey, value: V) {
        self.insert_any(key, value);
    }
}

/// The `offset`/`limit` window of the list `key`, from its cached cursor.
///
/// Without one in `cache`, `first` fetches the list's first page and says
/// how its next pages are fetched, and that is cached.
///
/// # Errors
///
/// * If fetching the first page or a continuation page fails (a failed
///   first page caches nothing)
pub async fn cached_paged<T, F, Fut>(
    cache: &CursorCache,
    key: CursorKey,
    first: F,
    offset: u32,
    limit: u32,
) -> PagingResult<T, InnerTubeError>
where
    T: Clone + Send + Sync + 'static,
    F: FnOnce() -> Fut + Send,
    Fut: Future<Output = Result<(ItemsPage<T>, NextPage<T>), InnerTubeError>> + Send,
{
    let (cursor, next) = if let Some(list) = cache.get::<T>(&key) {
        log::debug!("InnerTube list {key:?} continues from its cached cursor");
        list
    } else {
        log::debug!("InnerTube list {key:?} isn't cached: fetching its first page");
        let (page, next) = first().await?;
        let list = (Arc::new(Mutex::new(Cursor::new(page))), next);
        cache.insert(key, (list.0.clone(), list.1.clone()));
        list
    };
    window(cursor, next, offset, limit).await
}

/// The `offset`/`limit` window of the list whose first page is `first`,
/// fetching continuation pages through `next` as needed.
///
/// # Errors
///
/// * If fetching a continuation page fails
pub async fn paged<T: Clone + Send + Sync + 'static>(
    first: ItemsPage<T>,
    next: NextPage<T>,
    offset: u32,
    limit: u32,
) -> PagingResult<T, InnerTubeError> {
    window(
        Arc::new(Mutex::new(Cursor::new(first))),
        next,
        offset,
        limit,
    )
    .await
}

type WindowFuture<T> = Pin<Box<dyn Future<Output = PagingResult<T, InnerTubeError>> + Send>>;

fn window<T: Clone + Send + Sync + 'static>(
    cursor: Arc<Mutex<Cursor<T>>>,
    next: NextPage<T>,
    offset: u32,
    limit: u32,
) -> WindowFuture<T> {
    Box::pin(async move {
        let start = offset as usize;
        let end = start.saturating_add(limit as usize);
        let (items, has_more) = {
            let mut cursor = cursor.lock().await;
            cursor.fill(end, &next).await?;
            let items = cursor
                .items
                .iter()
                .skip(start)
                .take(limit as usize)
                .cloned()
                .collect::<Vec<_>>();
            (items, cursor.items.len() > end || cursor.has_next())
        };
        Ok(PagingResponse::new(
            Page::WithHasMore {
                items,
                offset,
                limit,
                has_more,
            },
            move |offset, limit| window(cursor.clone(), next.clone(), offset, limit),
        ))
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex as StdMutex;

    use pretty_assertions::assert_eq;

    use super::*;

    /// A list of `pages`, each `(items, next token)`, served by token
    /// (`"1"`, `"2"`, …), recording the tokens fetched.
    fn pages(
        pages: Vec<(Vec<u32>, Option<&'static str>)>,
        fail_on: Option<&'static str>,
    ) -> (NextPage<u32>, Arc<StdMutex<Vec<String>>>) {
        let fetched = Arc::new(StdMutex::new(vec![]));
        let log = fetched.clone();
        let next: NextPage<u32> = Arc::new(move |token: String| {
            log.lock().unwrap().push(token.clone());
            let index = token.parse::<usize>().unwrap();
            let page = pages[index].clone();
            let fail = fail_on == Some(token.as_str());
            Box::pin(async move {
                if fail {
                    return Err(InnerTubeError::RateLimited { retries: 3 });
                }
                Ok(ItemsPage::new(page.0, page.1.map(ToString::to_string)))
            })
        });
        (next, fetched)
    }

    fn page_items(response: &PagingResponse<u32, InnerTubeError>) -> Vec<u32> {
        response.items().to_vec()
    }

    #[test_log::test(switchy_async::test)]
    async fn windows_fetch_only_the_pages_they_need() {
        let (next, fetched) = pages(
            vec![
                (vec![], None),
                (vec![4, 5, 6], Some("2")),
                (vec![7, 8, 9], None),
            ],
            None,
        );
        let first = ItemsPage::new(vec![1, 2, 3], Some("1".into()));

        let response = paged(first, next, 0, 2).await.unwrap();
        assert_eq!(page_items(&response), [1, 2]);
        assert!(response.has_more());
        assert!(fetched.lock().unwrap().is_empty());

        let second = (response.fetch.lock().await)(2, 3).await.unwrap();
        assert_eq!(page_items(&second), [3, 4, 5]);
        assert_eq!(second.offset(), 2);
        assert!(second.has_more());
        assert_eq!(*fetched.lock().unwrap(), ["1"]);

        // Reading back an earlier window reuses what was fetched.
        let again = (second.fetch.lock().await)(0, 4).await.unwrap();
        assert_eq!(page_items(&again), [1, 2, 3, 4]);
        assert_eq!(*fetched.lock().unwrap(), ["1"]);

        let last = (again.fetch.lock().await)(6, 10).await.unwrap();
        assert_eq!(page_items(&last), [7, 8, 9]);
        assert!(!last.has_more());
        assert_eq!(*fetched.lock().unwrap(), ["1", "2"]);
    }

    #[test_log::test(switchy_async::test)]
    async fn rest_of_items_walks_every_page() {
        let (next, _) = pages(
            vec![(vec![], None), (vec![3], Some("2")), (vec![4], None)],
            None,
        );
        let response = paged(ItemsPage::new(vec![1, 2], Some("1".into())), next, 0, 2)
            .await
            .unwrap();
        assert_eq!(response.with_rest_of_items().await.unwrap(), [1, 2, 3, 4]);
    }

    #[test_log::test(switchy_async::test)]
    async fn a_window_past_the_end_is_empty() {
        let (next, _) = pages(vec![], None);
        let response = paged(ItemsPage::new(vec![1, 2], None), next, 5, 10)
            .await
            .unwrap();
        assert_eq!(page_items(&response), Vec::<u32>::new());
        assert!(!response.has_more());
    }

    #[test_log::test(switchy_async::test)]
    async fn a_failed_page_is_an_error_and_can_be_retried() {
        let (next, fetched) = pages(vec![(vec![], None), (vec![3], None)], Some("1"));
        let error = paged(
            ItemsPage::new(vec![1], Some("1".into())),
            next.clone(),
            0,
            2,
        )
        .await
        .unwrap_err();
        assert!(matches!(error, InnerTubeError::RateLimited { retries: 3 }));

        // The token survives the failure.
        let mut cursor = Cursor::new(ItemsPage::new(vec![1], Some("1".into())));
        assert!(cursor.fill(2, &next).await.is_err());
        assert!(cursor.has_next());
        assert_eq!(cursor.items(), [1]);
        assert_eq!(*fetched.lock().unwrap(), ["1", "1"]);
    }

    /// A clock tests move by hand.
    fn manual_clock() -> (Clock, Arc<StdMutex<SystemTime>>) {
        let now = Arc::new(StdMutex::new(
            SystemTime::UNIX_EPOCH + Duration::from_secs(1_000),
        ));
        let time = now.clone();
        (Arc::new(move || *time.lock().unwrap()), now)
    }

    type FirstFuture<T> =
        Pin<Box<dyn Future<Output = Result<(ItemsPage<T>, NextPage<T>), InnerTubeError>> + Send>>;

    /// A first page, followed by `next`'s, counting how often it's fetched.
    fn counted_first(
        count: &Arc<StdMutex<u32>>,
        page: ItemsPage<u32>,
        next: &NextPage<u32>,
    ) -> impl FnOnce() -> FirstFuture<u32> {
        let count = count.clone();
        let next = next.clone();
        move || {
            *count.lock().unwrap() += 1;
            Box::pin(async move { Ok((page, next)) })
        }
    }

    fn key(id: &str) -> CursorKey {
        CursorKey::new("browse", id, Some("params"))
    }

    #[test_log::test(switchy_async::test)]
    async fn a_cached_list_continues_from_its_last_token() {
        let (clock, _) = manual_clock();
        let cache = CursorCache::with_clock(Duration::from_secs(60), 10, clock);
        let (next, fetched) = pages(
            vec![
                (vec![], None),
                (vec![4, 5, 6], Some("2")),
                (vec![7, 8, 9], None),
            ],
            None,
        );
        let firsts = Arc::new(StdMutex::new(0));
        let first = || ItemsPage::new(vec![1, 2, 3], Some("1".into()));

        // A miss: the first page, then as many pages as the window needs.
        let page = cached_paged(
            &cache,
            key("a"),
            counted_first(&firsts, first(), &next),
            0,
            5,
        )
        .await
        .unwrap();
        assert_eq!(page_items(&page), [1, 2, 3, 4, 5]);
        assert_eq!(*firsts.lock().unwrap(), 1);
        assert_eq!(*fetched.lock().unwrap(), ["1"]);
        assert_eq!(cache.len(), 1);

        // A hit (a later request for the next window): no first page, and
        // the walk continues from token 2, not from the start.
        let page = cached_paged(
            &cache,
            key("a"),
            counted_first(&firsts, first(), &next),
            5,
            5,
        )
        .await
        .unwrap();
        assert_eq!(page_items(&page), [6, 7, 8, 9]);
        assert!(!page.has_more());
        assert_eq!(*firsts.lock().unwrap(), 1);
        assert_eq!(*fetched.lock().unwrap(), ["1", "2"]);

        // An earlier window is answered from what was fetched.
        let page = cached_paged(
            &cache,
            key("a"),
            counted_first(&firsts, first(), &next),
            1,
            2,
        )
        .await
        .unwrap();
        assert_eq!(page_items(&page), [2, 3]);
        assert_eq!(*firsts.lock().unwrap(), 1);
        assert_eq!(fetched.lock().unwrap().len(), 2);
    }

    #[test_log::test(switchy_async::test)]
    async fn an_expired_list_is_walked_again_from_its_first_page() {
        let (clock, now) = manual_clock();
        let cache = CursorCache::with_clock(Duration::from_secs(60), 10, clock);
        let (next, fetched) = pages(vec![(vec![], None), (vec![4], None)], None);
        let firsts = Arc::new(StdMutex::new(0));
        let first = || ItemsPage::new(vec![1, 2, 3], Some("1".into()));

        cached_paged(
            &cache,
            key("a"),
            counted_first(&firsts, first(), &next),
            0,
            4,
        )
        .await
        .unwrap();
        *now.lock().unwrap() += Duration::from_secs(59);
        cached_paged(
            &cache,
            key("a"),
            counted_first(&firsts, first(), &next),
            0,
            4,
        )
        .await
        .unwrap();
        assert_eq!(*firsts.lock().unwrap(), 1, "not expired yet");

        *now.lock().unwrap() += Duration::from_secs(1);
        let page = cached_paged(
            &cache,
            key("a"),
            counted_first(&firsts, first(), &next),
            2,
            2,
        )
        .await
        .unwrap();
        assert_eq!(page_items(&page), [3, 4]);
        assert_eq!(*firsts.lock().unwrap(), 2, "expired: fetched again");
        assert_eq!(*fetched.lock().unwrap(), ["1", "1"]);
        assert_eq!(cache.len(), 1);
    }

    #[test_log::test]
    fn kept_values_expire_and_are_apart_by_key_and_type_from_lists() {
        let (clock, now) = manual_clock();
        let cache = CursorCache::with_clock(Duration::from_secs(60), 3, clock);

        cache.keep(key("a"), "home".to_string());
        cache.keep(key("a"), vec![1_u8, 2]);
        cache.keep(key("b"), "other".to_string());
        assert_eq!(cache.value::<String>(&key("a")).as_deref(), Some("home"));
        assert_eq!(cache.value::<Vec<u8>>(&key("a")), Some(vec![1, 2]));
        assert_eq!(cache.value::<String>(&key("b")).as_deref(), Some("other"));
        assert_eq!(cache.value::<u32>(&key("a")), None, "another type");
        assert_eq!(cache.value::<String>(&key("c")), None, "another key");
        // A list of the same key and type is apart from the value
        assert!(cache.get::<String>(&key("a")).is_none());

        // Keeping it again replaces it
        cache.keep(key("a"), "again".to_string());
        assert_eq!(cache.value::<String>(&key("a")).as_deref(), Some("again"));
        assert_eq!(cache.len(), 3);

        // Crowded out by the next, like a list
        cache.keep(key("d"), "new".to_string());
        assert_eq!(cache.len(), 3);

        *now.lock().unwrap() += Duration::from_secs(60);
        assert_eq!(cache.value::<String>(&key("d")), None, "expired");
        assert!(cache.is_empty());

        cache.keep(key("a"), "fresh".to_string());
        cache.clear();
        assert_eq!(cache.value::<String>(&key("a")), None, "cleared");

        // A cache that keeps nothing keeps no value either
        let none = CursorCache::new(Duration::from_secs(60), 0);
        none.keep(key("a"), 1_u8);
        assert_eq!(none.value::<u8>(&key("a")), None);
    }

    #[test_log::test(switchy_async::test)]
    async fn lists_are_cached_apart_by_key_and_item_type() {
        let (clock, now) = manual_clock();
        let cache = CursorCache::with_clock(Duration::from_secs(60), 2, clock);
        let (next, _) = pages(vec![], None);
        let firsts = Arc::new(StdMutex::new(0));
        let first = |item| ItemsPage::new(vec![item], None);

        for (id, item) in [("a", 1), ("b", 2)] {
            let page = cached_paged(
                &cache,
                key(id),
                counted_first(&firsts, first(item), &next),
                0,
                5,
            )
            .await
            .unwrap();
            assert_eq!(page_items(&page), [item]);
            *now.lock().unwrap() += Duration::from_secs(1);
        }
        assert_eq!(*firsts.lock().unwrap(), 2);
        // Other params are another list.
        let other = CursorKey::new("browse", "a", Some("other"));
        cached_paged(&cache, other, counted_first(&firsts, first(3), &next), 0, 5)
            .await
            .unwrap();
        assert_eq!(*firsts.lock().unwrap(), 3);
        // The cache holds two: the one expiring soonest ("a") made room.
        assert_eq!(cache.len(), 2);
        let page = cached_paged(
            &cache,
            key("a"),
            counted_first(&firsts, first(1), &next),
            0,
            5,
        )
        .await
        .unwrap();
        assert_eq!(page_items(&page), [1]);
        assert_eq!(*firsts.lock().unwrap(), 4, "crowded out: fetched again");

        // The same list of another item type is another cursor.
        let strings: NextPage<String> = Arc::new(|_| Box::pin(async { Ok(ItemsPage::default()) }));
        let page = cached_paged(
            &cache,
            key("a"),
            || async move { Ok((ItemsPage::new(vec!["x".to_string()], None), strings)) },
            0,
            5,
        )
        .await
        .unwrap();
        assert_eq!(page.items(), ["x"]);

        cache.clear();
        assert!(cache.is_empty());
    }

    #[test_log::test(switchy_async::test)]
    async fn a_failed_first_page_caches_nothing() {
        let cache = CursorCache::default();
        let (next, _) = pages(vec![], None);
        let error = cached_paged::<u32, _, _>(
            &cache,
            key("a"),
            || async { Err(InnerTubeError::RateLimited { retries: 1 }) },
            0,
            5,
        )
        .await
        .unwrap_err();
        assert!(matches!(error, InnerTubeError::RateLimited { retries: 1 }));
        assert!(cache.is_empty());

        // A cache that keeps nothing always walks.
        let none = CursorCache::new(DEFAULT_CURSOR_TTL, 0);
        let firsts = Arc::new(StdMutex::new(0));
        for _ in 0..2 {
            cached_paged(
                &none,
                key("a"),
                counted_first(&firsts, ItemsPage::new(vec![1], None), &next),
                0,
                1,
            )
            .await
            .unwrap();
        }
        assert_eq!(*firsts.lock().unwrap(), 2);
        assert!(none.is_empty());
    }

    #[test_log::test(switchy_async::test)]
    async fn repeated_empty_pages_end_the_list() {
        // An empty page that hands back its own token would loop forever.
        let (next, fetched) = pages(vec![(vec![], None), (vec![], Some("1"))], None);
        let response = paged(ItemsPage::new(vec![1], Some("1".into())), next, 0, 5)
            .await
            .unwrap();
        assert_eq!(page_items(&response), [1]);
        assert!(!response.has_more());
        assert_eq!(*fetched.lock().unwrap(), ["1"]);

        // Distinct tokens of empty pages stop after MAX_EMPTY_PAGES.
        let (next, fetched) = pages(
            vec![
                (vec![], None),
                (vec![], Some("2")),
                (vec![], Some("3")),
                (vec![], Some("4")),
                (vec![9], None),
            ],
            None,
        );
        let mut cursor = Cursor::new(ItemsPage::new(vec![], Some("1".into())));
        cursor.fill(1, &next).await.unwrap();
        assert!(!cursor.has_next());
        assert_eq!(fetched.lock().unwrap().len(), MAX_EMPTY_PAGES);

        // An empty page between full ones doesn't end the list.
        let (next, _) = pages(
            vec![(vec![], None), (vec![], Some("2")), (vec![2], None)],
            None,
        );
        let mut cursor = Cursor::new(ItemsPage::new(vec![1], Some("1".into())));
        cursor.fill(2, &next).await.unwrap();
        assert_eq!(cursor.items(), [1, 2]);
    }
}
