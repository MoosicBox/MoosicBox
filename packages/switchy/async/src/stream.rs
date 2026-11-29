//! Asynchronous streams, backend-neutral: the `Stream` trait and the few combinators
//! applications took from `futures`.

use std::{
    future::Future,
    pin::Pin,
    task::{Context, Poll},
};

/// A sequence of values produced asynchronously (the shape of `futures::Stream`).
pub trait Stream {
    /// The values.
    type Item;

    /// The next value, `None` at the end, or `Pending` (waking the task when one comes).
    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>>;

    /// Bounds on the number of values left.
    fn size_hint(&self) -> (usize, Option<usize>) {
        (0, None)
    }
}

impl<S: Stream + Unpin + ?Sized> Stream for &mut S {
    type Item = S::Item;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<S::Item>> {
        Pin::new(&mut **self).poll_next(cx)
    }
}

impl<S: Stream + Unpin + ?Sized> Stream for Box<S> {
    type Item = S::Item;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<S::Item>> {
        Pin::new(&mut **self).poll_next(cx)
    }
}

impl<P> Stream for Pin<P>
where
    P: std::ops::DerefMut + Unpin,
    P::Target: Stream,
{
    type Item = <P::Target as Stream>::Item;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.get_mut().as_mut().poll_next(cx)
    }
}

/// Helpers on every stream.
pub trait StreamExt: Stream {
    /// The next value.
    fn next(&mut self) -> Next<'_, Self>
    where
        Self: Unpin,
    {
        Next { stream: self }
    }

    /// This stream's values, then `other`'s.
    fn chain<S: Stream<Item = Self::Item>>(self, other: S) -> Chain<Self, S>
    where
        Self: Sized,
    {
        Chain {
            first: Some(self),
            second: other,
        }
    }

    /// Polls for the next value of an `Unpin` stream.
    fn poll_next_unpin(&mut self, cx: &mut Context<'_>) -> Poll<Option<Self::Item>>
    where
        Self: Unpin,
    {
        Pin::new(self).poll_next(cx)
    }
}

impl<S: Stream + ?Sized> StreamExt for S {}

/// The future [`StreamExt::next`] returns.
#[derive(Debug)]
#[must_use = "futures do nothing unless awaited"]
pub struct Next<'a, S: ?Sized> {
    stream: &'a mut S,
}

impl<S: Stream + Unpin + ?Sized> Future for Next<'_, S> {
    type Output = Option<S::Item>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        Pin::new(&mut *self.get_mut().stream).poll_next(cx)
    }
}

/// The stream [`StreamExt::chain`] returns.
#[derive(Debug)]
#[must_use = "streams do nothing unless polled"]
pub struct Chain<A, B> {
    first: Option<A>,
    second: B,
}

impl<A: Unpin, B: Unpin> Unpin for Chain<A, B> {}

impl<A: Stream, B: Stream<Item = A::Item>> Stream for Chain<A, B> {
    type Item = A::Item;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<A::Item>> {
        // SAFETY: both streams are structurally pinned: never moved out (the first is only
        // dropped in place, by setting it to `None`).
        let this = unsafe { self.get_unchecked_mut() };
        if let Some(first) = this.first.as_mut() {
            // SAFETY: see above.
            match unsafe { Pin::new_unchecked(first) }.poll_next(cx) {
                Poll::Ready(Some(item)) => return Poll::Ready(Some(item)),
                Poll::Ready(None) => this.first = None,
                Poll::Pending => return Poll::Pending,
            }
        }
        // SAFETY: see above.
        unsafe { Pin::new_unchecked(&mut this.second) }.poll_next(cx)
    }
}

/// A stream of an iterator's values.
pub fn iter<I: IntoIterator>(values: I) -> Iter<I::IntoIter> {
    Iter {
        iter: values.into_iter(),
    }
}

/// The stream [`iter`] returns.
#[derive(Debug)]
#[must_use = "streams do nothing unless polled"]
pub struct Iter<I> {
    iter: I,
}

impl<I> Unpin for Iter<I> {}

impl<I: Iterator> Stream for Iter<I> {
    type Item = I::Item;

    fn poll_next(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<I::Item>> {
        Poll::Ready(self.iter.next())
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.iter.size_hint()
    }
}

/// A stream of `f`'s values, forever.
pub const fn repeat_with<T, F: FnMut() -> T>(f: F) -> RepeatWith<F> {
    RepeatWith { f }
}

/// The stream [`repeat_with`] returns.
#[derive(Debug)]
#[must_use = "streams do nothing unless polled"]
pub struct RepeatWith<F> {
    f: F,
}

impl<F> Unpin for RepeatWith<F> {}

impl<T, F: FnMut() -> T> Stream for RepeatWith<F> {
    type Item = T;

    fn poll_next(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<T>> {
        Poll::Ready(Some((self.f)()))
    }
}

/// A stream that never yields.
pub const fn pending<T>() -> Pending<T> {
    Pending(std::marker::PhantomData)
}

/// The stream [`pending`] returns.
#[derive(Debug)]
#[must_use = "streams do nothing unless polled"]
pub struct Pending<T>(std::marker::PhantomData<fn() -> T>);

impl<T> Stream for Pending<T> {
    type Item = T;

    fn poll_next(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<T>> {
        Poll::Pending
    }
}

/// A set of futures yielding their outputs in the order they complete (the shape of
/// `futures::stream::FuturesUnordered`). Each poll polls every future still pending.
pub struct FuturesUnordered<F> {
    futures: Vec<Pin<Box<F>>>,
}

impl<F> std::fmt::Debug for FuturesUnordered<F> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FuturesUnordered")
            .field("len", &self.futures.len())
            .finish()
    }
}

impl<F> Default for FuturesUnordered<F> {
    fn default() -> Self {
        Self::new()
    }
}

impl<F> Unpin for FuturesUnordered<F> {}

impl<F> FuturesUnordered<F> {
    /// An empty set.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            futures: Vec::new(),
        }
    }

    /// Adds a future.
    pub fn push(&mut self, future: F) {
        self.futures.push(Box::pin(future));
    }

    /// How many futures are pending.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.futures.len()
    }

    /// Whether no future is pending.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.futures.is_empty()
    }
}

impl<F: Future> Stream for FuturesUnordered<F> {
    type Item = F::Output;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<F::Output>> {
        if self.futures.is_empty() {
            return Poll::Ready(None);
        }
        for i in 0..self.futures.len() {
            if let Poll::Ready(output) = self.futures[i].as_mut().poll(cx) {
                drop(self.futures.swap_remove(i));
                return Poll::Ready(Some(output));
            }
        }
        Poll::Pending
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.futures.len(), Some(self.futures.len()))
    }
}

impl<F> FromIterator<F> for FuturesUnordered<F> {
    fn from_iter<I: IntoIterator<Item = F>>(iter: I) -> Self {
        Self {
            futures: iter.into_iter().map(Box::pin).collect(),
        }
    }
}

impl<F> Extend<F> for FuturesUnordered<F> {
    fn extend<I: IntoIterator<Item = F>>(&mut self, iter: I) {
        self.futures.extend(iter.into_iter().map(Box::pin));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::future::FutureExt as _;

    #[test]
    fn iter_and_unordered_yield_everything() {
        let mut values = iter([1, 2]);
        assert_eq!(values.next().now_or_never(), Some(Some(1)));
        assert_eq!(values.next().now_or_never(), Some(Some(2)));
        assert_eq!(values.next().now_or_never(), Some(None));
        let mut set: FuturesUnordered<_> = (0..3).map(|i| async move { i }).collect();
        let mut seen = Vec::new();
        while let Some(Some(v)) = set.next().now_or_never() {
            seen.push(v);
        }
        seen.sort_unstable();
        assert_eq!(seen, [0, 1, 2]);
    }
}
