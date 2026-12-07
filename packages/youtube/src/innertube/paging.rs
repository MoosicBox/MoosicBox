//! Continuation paging mapped onto `moosicbox_paging`.
//!
//! `YouTube` pages lists with opaque continuation tokens; `MoosicBox` asks for
//! `offset`/`limit` windows. A [`Cursor`] keeps the items fetched so far for
//! one list (one endpoint and query) and the token of the next page, and
//! fetches pages until a window is covered. The [`PagingResponse`]'s fetch
//! function shares the cursor, so later windows reuse what is already
//! fetched.

use std::{future::Future, pin::Pin, sync::Arc};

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
