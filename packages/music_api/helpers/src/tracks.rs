//! Tracks listed by ID, for services that answer only one track at a time.

use std::{future::Future, pin::Pin, sync::Arc, time::Duration};

use futures::{StreamExt as _, TryStreamExt as _, stream};
use moosicbox_music_api::Error;
use moosicbox_music_models::{Track, id::Id};
use moosicbox_paging::{Page, PagingResponse, PagingResult};
use switchy_async::sync::Mutex;

/// How many tracks are asked for at once.
const CONCURRENT_REQUESTS: usize = 10;

/// How long to wait before each new try, once the service answered that it's
/// asked too often. Tests don't wait that long.
const RETRY_DELAYS: [Duration; 3] = if cfg!(test) {
    [Duration::from_millis(1); 3]
} else {
    [
        Duration::from_secs(1),
        Duration::from_secs(2),
        Duration::from_secs(4),
    ]
};

/// The tracks a list was asked for, and how to fetch them.
struct Tracks<F> {
    ids: Vec<Id>,
    fetch: F,
    /// Held while a page is fetched, so that pages asked for together don't
    /// multiply how many requests run at once.
    turn: Mutex<()>,
}

/// Lists the tracks with `track_ids`, in that order, asking `fetch` for each
/// of them, a few at a time.
///
/// Without a `limit`, the page holds every track from `offset` on. The
/// page's total is how many tracks were asked for.
///
/// A track the service doesn't have any more is logged and left out, which
/// the caller sees by comparing the tracks' IDs with `track_ids`. The page's
/// offset, limit and total count it all the same, so the next page starts at
/// `offset + limit` however many tracks this one holds.
///
/// A track is asked for again, a few times, after the service answered that
/// it's asked too often (429).
///
/// # Errors
///
/// * If `fetch` fails for any reason other than the track being gone
/// * If the service still answers that it's asked too often after the last try
pub async fn tracks_by_ids<F, Fut>(
    track_ids: &[Id],
    offset: Option<u32>,
    limit: Option<u32>,
    fetch: F,
) -> PagingResult<Track, Error>
where
    F: Fn(Id) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<Track, Error>> + Send + 'static,
{
    let tracks = Arc::new(Tracks {
        ids: track_ids.to_vec(),
        fetch,
        turn: Mutex::new(()),
    });

    page(tracks, offset.unwrap_or(0), limit).await
}

fn page<F, Fut>(
    tracks: Arc<Tracks<F>>,
    offset: u32,
    limit: Option<u32>,
) -> Pin<Box<dyn Future<Output = PagingResult<Track, Error>> + Send>>
where
    F: Fn(Id) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<Track, Error>> + Send + 'static,
{
    Box::pin(async move {
        let total = u32::try_from(tracks.ids.len()).unwrap_or(u32::MAX);
        let limit = limit.unwrap_or(total);

        // Pages of nothing would never reach the end
        if limit == 0 {
            return Ok(PagingResponse::empty());
        }

        let ids = tracks
            .ids
            .iter()
            .skip(offset as usize)
            .take(limit as usize)
            .cloned()
            .collect::<Vec<_>>();

        let turn = tracks.turn.lock().await;
        let items = stream::iter(ids)
            .map(|id| {
                let tracks = tracks.clone();
                async move {
                    match fetch_track(&tracks.fetch, &id).await {
                        Ok(track) => Ok(Some(track)),
                        Err(e) if is_gone(&e) => {
                            log::warn!("Leaving out track {id}, which is gone: {e}");
                            Ok(None)
                        }
                        Err(e) => Err(e),
                    }
                }
            })
            .buffered(CONCURRENT_REQUESTS)
            .try_filter_map(|track| async move { Ok(track) })
            .try_collect()
            .await?;
        drop(turn);

        Ok(PagingResponse::new(
            Page::WithTotal {
                items,
                offset,
                limit,
                total,
            },
            move |offset, limit| page(tracks.clone(), offset, Some(limit)),
        ))
    })
}

/// Fetches the track `id`, again after each of [`RETRY_DELAYS`] while the
/// service answers that it's asked too often.
async fn fetch_track<F, Fut>(fetch: &F, id: &Id) -> Result<Track, Error>
where
    F: Fn(Id) -> Fut + Sync,
    Fut: Future<Output = Result<Track, Error>> + Send,
{
    for delay in RETRY_DELAYS {
        match fetch(id.clone()).await {
            Err(Error::HttpStatus { status: 429, .. }) => {
                log::warn!("Asked for tracks too often: asking for {id} again in {delay:?}");
                switchy_async::time::sleep(delay).await;
            }
            result => return result,
        }
    }

    fetch(id.clone()).await
}

/// Whether the service answered that it doesn't have the item, rather than
/// failing to answer.
const fn is_gone(error: &Error) -> bool {
    matches!(
        error,
        Error::Unavailable(_)
            | Error::HttpStatus {
                status: 404 | 410 | 451,
                ..
            }
    )
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    fn ids(ids: impl IntoIterator<Item = u64>) -> Vec<Id> {
        ids.into_iter().map(Id::Number).collect()
    }

    fn found(tracks: &[Track]) -> Vec<Id> {
        tracks.iter().map(|x| x.id.clone()).collect()
    }

    fn status(status: u16) -> Error {
        Error::HttpStatus {
            status,
            source: "fake answer".into(),
        }
    }

    /// Answers every track, but those that `fails` has an error for.
    async fn list(
        track_ids: &[Id],
        offset: Option<u32>,
        limit: Option<u32>,
        fails: fn(&Id) -> Option<Error>,
    ) -> PagingResult<Track, Error> {
        tracks_by_ids(track_ids, offset, limit, move |id| async move {
            fails(&id).map_or_else(
                || {
                    Ok(Track {
                        id,
                        ..Default::default()
                    })
                },
                Err,
            )
        })
        .await
    }

    #[test_log::test(switchy_async::test)]
    async fn every_track_comes_back_in_the_order_asked_for() {
        let asked = ids((1..=95).rev().chain([7]));

        let page = list(&asked, None, None, |_| None).await.unwrap();

        assert_eq!(found(&page), asked);
        assert_eq!(page.total(), Some(96));
        assert!(!page.has_more());
        assert_eq!(
            found(&page.with_rest_of_items_in_batches().await.unwrap()),
            asked
        );
    }

    #[test_log::test(switchy_async::test)]
    async fn pages_start_where_asked_and_lead_to_the_rest() {
        let asked = ids(1..=95);

        let page = list(&asked, Some(40), Some(20), |_| None).await.unwrap();
        assert_eq!(found(&page), asked[40..60]);
        assert_eq!((page.offset(), page.limit()), (40, 20));
        assert_eq!(page.total(), Some(95));
        assert!(page.has_more());
        assert_eq!(
            found(&page.with_rest_of_items().await.unwrap()),
            asked[40..]
        );

        let page = list(&asked, None, Some(20), |_| None).await.unwrap();
        assert_eq!(
            found(&page.with_rest_of_items_in_batches().await.unwrap()),
            asked
        );
    }

    #[test_log::test(switchy_async::test)]
    async fn pages_past_the_end_or_of_nothing_are_empty() {
        let asked = ids(1..=5);

        for (offset, limit) in [(5, Some(2)), (90, Some(20)), (90, None), (0, Some(0))] {
            let page = list(&asked, Some(offset), limit, |_| None).await.unwrap();
            assert!(!page.has_more());
            assert_eq!(page.with_rest_of_items_in_batches().await.unwrap(), []);
        }

        let page = list(&[], None, None, |_| None).await.unwrap();
        assert_eq!(page.with_rest_of_items().await.unwrap(), []);
    }

    #[test_log::test(switchy_async::test)]
    async fn only_tracks_that_are_gone_are_left_out() {
        let asked = ids(1..=45);
        let gone = |id: &Id| match id {
            Id::Number(3) => Some(status(404)),
            Id::Number(44) => Some(Error::Unavailable("private".into())),
            _ => None,
        };
        let rest = ids((1..=45).filter(|id| ![3, 44].contains(id)));

        let page = list(&asked, None, None, gone).await.unwrap();
        assert_eq!(found(&page), rest);
        assert_eq!(page.total(), Some(45));

        // The pages after one with a track missing neither repeat nor skip any
        let page = list(&asked, None, Some(20), gone).await.unwrap();
        assert_eq!(page.len(), 19);
        assert_eq!(found(&page.with_rest_of_items().await.unwrap()), rest);
    }

    #[test_log::test(switchy_async::test)]
    async fn a_service_that_fails_fails_the_list() {
        let error = list(&ids(1..=5), None, None, |id| {
            (*id == Id::Number(3)).then(|| status(503))
        })
        .await
        .unwrap_err();

        assert!(matches!(error, Error::HttpStatus { status: 503, .. }));
    }

    /// Lists five tracks, the third of which answers 429 the first `refusals`
    /// times. Returns how often that one was asked for, too.
    async fn list_with_refusals(refusals: usize) -> (PagingResult<Track, Error>, usize) {
        let asked = Arc::new(AtomicUsize::new(0));
        let page = tracks_by_ids(&ids(1..=5), None, None, {
            let asked = asked.clone();
            move |id| {
                let refused =
                    id == Id::Number(3) && asked.fetch_add(1, Ordering::SeqCst) < refusals;
                async move {
                    if refused {
                        return Err(status(429));
                    }
                    Ok(Track {
                        id,
                        ..Default::default()
                    })
                }
            }
        })
        .await;
        (page, asked.load(Ordering::SeqCst))
    }

    #[test_log::test(switchy_async::test)]
    async fn a_track_is_asked_for_again_when_the_service_is_asked_too_often() {
        let (page, asked) = list_with_refusals(RETRY_DELAYS.len()).await;
        assert_eq!(found(&page.unwrap()), ids(1..=5));
        assert_eq!(asked, RETRY_DELAYS.len() + 1);

        let (page, asked) = list_with_refusals(usize::MAX).await;
        assert!(matches!(
            page.unwrap_err(),
            Error::HttpStatus { status: 429, .. }
        ));
        assert_eq!(asked, RETRY_DELAYS.len() + 1);
    }

    #[test_log::test(switchy_async::test)]
    async fn a_few_requests_run_at_once_however_many_pages_are_asked_for() {
        let running = Arc::new(AtomicUsize::new(0));
        let most = Arc::new(AtomicUsize::new(0));
        let asked = ids(1..=95);

        let page = tracks_by_ids(&asked, None, Some(20), {
            let most = most.clone();
            move |id| {
                let running = running.clone();
                let most = most.clone();
                async move {
                    most.fetch_max(running.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
                    switchy_async::task::yield_now().await;
                    running.fetch_sub(1, Ordering::SeqCst);
                    Ok(Track {
                        id,
                        ..Default::default()
                    })
                }
            }
        })
        .await
        .unwrap();

        let tracks = page.with_rest_of_items_in_batches().await.unwrap();
        assert_eq!(found(&tracks), asked);
        assert_eq!(most.load(Ordering::SeqCst), CONCURRENT_REQUESTS);
    }
}
