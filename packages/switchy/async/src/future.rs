//! Small future combinators, backend-neutral: what applications took from `futures`.

use std::{
    future::Future,
    pin::Pin,
    task::{Context, Poll, Waker},
};

pub use std::future::{pending, poll_fn, ready};

/// A future that runs `f` with the task's context when first polled (as `futures::future::lazy`).
pub const fn lazy<F, R>(f: F) -> Lazy<F>
where
    F: FnOnce(&mut Context<'_>) -> R,
{
    Lazy { f: Some(f) }
}

/// The future [`lazy`] returns.
#[derive(Debug)]
#[must_use = "futures do nothing unless awaited"]
pub struct Lazy<F> {
    f: Option<F>,
}

impl<F> Unpin for Lazy<F> {}

impl<F, R> Future for Lazy<F>
where
    F: FnOnce(&mut Context<'_>) -> R,
{
    type Output = R;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<R> {
        let f = self.f.take().expect("Lazy polled after completion");
        Poll::Ready(f(cx))
    }
}

/// Waits for every future, returning their outputs in order (as `futures::future::join_all`).
///
/// # Panics
///
/// * Never: each output is set before the join completes
pub async fn join_all<I>(futures: I) -> Vec<<I::Item as Future>::Output>
where
    I: IntoIterator,
    I::Item: Future,
{
    let mut futures: Vec<Pin<Box<I::Item>>> = futures.into_iter().map(Box::pin).collect();
    let mut outputs: Vec<Option<<I::Item as Future>::Output>> =
        futures.iter().map(|_| None).collect();
    poll_fn(|cx| {
        let mut pending = false;
        for (future, output) in futures.iter_mut().zip(outputs.iter_mut()) {
            if output.is_none() {
                match future.as_mut().poll(cx) {
                    Poll::Ready(value) => *output = Some(value),
                    Poll::Pending => pending = true,
                }
            }
        }
        if pending {
            Poll::Pending
        } else {
            Poll::Ready(())
        }
    })
    .await;
    outputs
        .into_iter()
        .map(|output| output.expect("every future completed"))
        .collect()
}

/// Helpers on every future.
pub trait FutureExt: Future {
    /// Polls once with a no-op waker: the output if ready now, else `None` (the future is
    /// dropped).
    fn now_or_never(self) -> Option<Self::Output>
    where
        Self: Sized,
    {
        let mut future = std::pin::pin!(self);
        let mut cx = Context::from_waker(Waker::noop());
        match future.as_mut().poll(&mut cx) {
            Poll::Ready(output) => Some(output),
            Poll::Pending => None,
        }
    }

    /// Boxes and pins the future.
    fn boxed<'a>(self) -> Pin<Box<dyn Future<Output = Self::Output> + Send + 'a>>
    where
        Self: Sized + Send + 'a,
    {
        Box::pin(self)
    }
}

impl<F: Future + ?Sized> FutureExt for F {}

/// Polls a future once from inside an `async` block, returning its `Poll` (as
/// `futures::poll!`).
#[macro_export]
macro_rules! poll {
    ($future:expr $(,)?) => {{
        let mut future = $future;
        ::core::future::poll_fn(|cx| {
            ::core::task::Poll::Ready(::core::future::Future::poll(
                ::core::pin::Pin::new(&mut future),
                cx,
            ))
        })
        .await
    }};
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn now_or_never_and_lazy() {
        assert_eq!(ready(3).now_or_never(), Some(3));
        assert_eq!(pending::<u8>().now_or_never(), None);
        assert_eq!(lazy(|_| 5).now_or_never(), Some(5));
    }

    #[test]
    fn join_all_keeps_order() {
        let joined = join_all((0..4).map(|i| async move { i * 2 })).now_or_never();
        assert_eq!(joined, Some(vec![0, 2, 4, 6]));
    }
}
