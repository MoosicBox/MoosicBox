//! Streams of query result rows.
//!
//! [`Database::query_stream`](crate::Database::query_stream) hands back a
//! [`RowStream`] instead of a `Vec<Row>`, so a caller can walk a large result
//! set one row at a time. Backends with a cursor-capable driver (`SQLite` and
//! `PostgreSQL` through `sqlx`, and `PostgreSQL` through `tokio-postgres`) read
//! rows from the database as the stream is polled. The others run the query
//! up front and then hand its rows out one by one, so the API is the same
//! everywhere even where the memory savings aren't.
//!
//! [`generate`] is the building block backends use: it turns an async
//! function that pushes rows into a [`RowSink`] into a [`RowStream`], without
//! spawning a task. The function runs only while the stream is polled, so it
//! can borrow the connection and the query for as long as the stream lives.

use std::{
    future::Future,
    pin::Pin,
    task::{Context, Poll},
};

use futures::{Stream, StreamExt as _, channel::mpsc};

use crate::{DatabaseError, Row};

/// An async stream of rows from a query.
///
/// Each item is a row, or the error that ended the query. After an error the
/// stream ends.
pub type RowStream<'a> = Pin<Box<dyn Stream<Item = Result<Row, DatabaseError>> + Send + 'a>>;

/// Where a stream's producer pushes its rows.
///
/// Handed to the function given to [`generate`].
#[derive(Debug)]
pub struct RowSink {
    sender: mpsc::Sender<Result<Row, DatabaseError>>,
}

impl RowSink {
    /// Hands a row to the stream's consumer, waiting until the consumer takes
    /// the previous one.
    ///
    /// Returns `false` once the consumer has dropped the stream; the producer
    /// should stop reading rows then.
    pub async fn send(&mut self, row: Row) -> bool {
        futures::SinkExt::send(&mut self.sender, Ok(row))
            .await
            .is_ok()
    }
}

/// Builds a [`RowStream`] from an async function that pushes rows into a
/// [`RowSink`].
///
/// The function's future is driven by polling the stream, in the consumer's
/// task, and at most one row waits between the two. If the function returns an
/// error, that error is the stream's last item. Dropping the stream drops the
/// function's future, and with it whatever connection or lock it holds.
pub fn generate<'a, F, Fut>(produce: F) -> RowStream<'a>
where
    F: FnOnce(RowSink) -> Fut,
    Fut: Future<Output = Result<(), DatabaseError>> + Send + 'a,
{
    let (sender, receiver) = mpsc::channel(0);
    let mut errors = sender.clone();
    let producer = produce(RowSink { sender });
    let producer = async move {
        if let Err(error) = producer.await {
            let _ = futures::SinkExt::send(&mut errors, Err(error)).await;
        }
    };

    Box::pin(Generated {
        producer: Some(Box::pin(producer)),
        receiver,
    })
}

/// Streams the rows of an already-collected result.
pub fn from_rows<'a>(rows: Vec<Row>) -> RowStream<'a> {
    Box::pin(futures::stream::iter(rows.into_iter().map(Ok)))
}

/// Streams the rows a query future collects, running it on the first poll.
pub fn collected<'a>(
    rows: impl Future<Output = Result<Vec<Row>, DatabaseError>> + Send + 'a,
) -> RowStream<'a> {
    Box::pin(futures::stream::once(rows).flat_map(|rows| match rows {
        Ok(rows) => from_rows(rows),
        Err(error) => Box::pin(futures::stream::once(async { Err(error) })),
    }))
}

struct Generated<'a> {
    producer: Option<Pin<Box<dyn Future<Output = ()> + Send + 'a>>>,
    receiver: mpsc::Receiver<Result<Row, DatabaseError>>,
}

impl Stream for Generated<'_> {
    type Item = Result<Row, DatabaseError>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        loop {
            if let Poll::Ready(item) = self.receiver.poll_next_unpin(cx) {
                return Poll::Ready(item);
            }
            let Some(producer) = self.producer.as_mut() else {
                // The producer is done and has dropped its senders, so the
                // receiver ends as soon as it is drained.
                return Poll::Pending;
            };
            if producer.as_mut().poll(cx).is_ready() {
                // Drop the producer (and its senders) so the receiver ends
                // after the rows it left behind.
                self.producer = None;
                continue;
            }
            // The producer is waiting, either on the database or for the
            // consumer to take the row it just pushed.
            return self.receiver.poll_next_unpin(cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use futures::TryStreamExt as _;

    use super::*;
    use crate::DatabaseValue;

    fn row(id: i64) -> Row {
        Row {
            columns: vec![("id".into(), DatabaseValue::Int64(id))],
        }
    }

    #[tokio::test]
    async fn generate_yields_rows_in_order() {
        let rows = generate(|mut sink| async move {
            for id in 0..5 {
                if !sink.send(row(id)).await {
                    break;
                }
            }
            Ok(())
        })
        .try_collect::<Vec<_>>()
        .await
        .unwrap();
        assert_eq!(rows, (0..5).map(row).collect::<Vec<_>>());
    }

    #[tokio::test]
    async fn generate_ends_with_the_producers_error() {
        let mut stream = generate(|mut sink| async move {
            sink.send(row(1)).await;
            Err(DatabaseError::NoRow)
        });
        assert_eq!(stream.next().await.unwrap().unwrap(), row(1));
        assert!(matches!(
            stream.next().await,
            Some(Err(DatabaseError::NoRow))
        ));
        assert!(stream.next().await.is_none());
    }

    #[tokio::test]
    async fn generate_produces_lazily_and_stops_when_dropped() {
        let produced = std::sync::Arc::new(std::sync::atomic::AtomicI64::new(0));
        let counter = produced.clone();
        let mut stream = generate(move |mut sink| async move {
            for id in 0.. {
                counter.store(id + 1, std::sync::atomic::Ordering::SeqCst);
                if !sink.send(row(id)).await {
                    break;
                }
            }
            Ok(())
        });
        assert_eq!(produced.load(std::sync::atomic::Ordering::SeqCst), 0);
        stream.next().await.unwrap().unwrap();
        stream.next().await.unwrap().unwrap();
        // At most one row is produced ahead of the consumer.
        assert!(produced.load(std::sync::atomic::Ordering::SeqCst) <= 3);
        drop(stream);
    }

    #[tokio::test]
    async fn collected_streams_a_vec_or_its_error() {
        let rows = collected(async { Ok(vec![row(1), row(2)]) })
            .try_collect::<Vec<_>>()
            .await
            .unwrap();
        assert_eq!(rows, vec![row(1), row(2)]);
        let mut failed = collected(async { Err(DatabaseError::NoRow) });
        assert!(matches!(
            failed.next().await,
            Some(Err(DatabaseError::NoRow))
        ));
        assert!(failed.next().await.is_none());
    }
}
