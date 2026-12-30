//! Connecting to the first of a host's addresses that answers ("happy eyeballs", RFC 8305), so
//! that one that goes nowhere does not hold requests up.

use std::{
    future::{Future, poll_fn},
    io,
    net::SocketAddr,
    pin::Pin,
    task::Poll,
};

/// How long an address has to answer before the next one is tried beside it (RFC 8305 section
/// 5).
const NEXT_ADDRESS: std::time::Duration = std::time::Duration::from_millis(250);

/// `addresses` in their order, but IPv6 and IPv4 by turns, so that a network where one of them
/// goes nowhere costs one wait only (RFC 8305 section 4).
pub fn by_turns(addresses: Vec<SocketAddr>) -> Vec<SocketAddr> {
    let is_v4 = addresses.first().is_some_and(SocketAddr::is_ipv4);
    let (first, second): (Vec<_>, Vec<_>) = addresses
        .into_iter()
        .partition(|address| address.is_ipv4() == is_v4);
    let (mut first, mut second) = (first.into_iter(), second.into_iter());
    let mut all = Vec::new();
    loop {
        let pair = [first.next(), second.next()];
        if pair == [None, None] {
            return all;
        }
        all.extend(pair.into_iter().flatten());
    }
}

/// What `connect` gives for the first of `addresses` that answers. The next one is tried when
/// one failed or took [`NEXT_ADDRESS`], and those before it may still answer.
pub async fn first_of<T: Send, F: Future<Output = io::Result<T>> + Send>(
    addresses: Vec<SocketAddr>,
    connect: impl Fn(SocketAddr) -> F + Send + Sync,
) -> io::Result<T> {
    let mut left = addresses.into_iter();
    let mut running: Vec<Pin<Box<F>>> = left
        .next()
        .map(&connect)
        .map(Box::pin)
        .into_iter()
        .collect();
    let mut next = Box::pin(super::rt::time::sleep(NEXT_ADDRESS));
    let mut error = io::Error::from(io::ErrorKind::AddrNotAvailable);
    poll_fn(|cx| {
        loop {
            let mut is_time = false;
            let mut at = 0;
            while let Some(attempt) = running.get_mut(at) {
                match attempt.as_mut().poll(cx) {
                    Poll::Ready(Ok(stream)) => return Poll::Ready(Ok(stream)),
                    Poll::Ready(Err(failed)) => {
                        drop(running.swap_remove(at));
                        error = failed;
                        is_time = true;
                    }
                    Poll::Pending => at += 1,
                }
            }
            if running.is_empty() && left.len() == 0 {
                let error = std::mem::replace(&mut error, io::ErrorKind::Other.into());
                return Poll::Ready(Err(error));
            }
            if left.len() == 0 || !is_time && next.as_mut().poll(cx).is_pending() {
                return Poll::Pending;
            }
            running.extend(left.next().map(&connect).map(Box::pin));
            next = Box::pin(super::rt::time::sleep(NEXT_ADDRESS));
        }
    })
    .await
}

#[cfg(test)]
mod tests {
    use std::{
        future::pending,
        io,
        net::SocketAddr,
        sync::{Arc, Mutex},
        time::Duration,
    };

    use super::{by_turns, first_of};

    fn at(texts: &[&str]) -> Vec<SocketAddr> {
        texts.iter().map(|text| text.parse().unwrap()).collect()
    }

    #[test]
    fn address_kinds_take_turns() {
        let found = at(&["[2001:db8::1]:1", "[2001:db8::2]:1", "192.0.2.1:1"]);
        let turns = at(&["[2001:db8::1]:1", "192.0.2.1:1", "[2001:db8::2]:1"]);
        assert_eq!(by_turns(found), turns);
        assert_eq!(by_turns(Vec::new()), []);
    }

    /// Of `ports` in turn, 1 never answers, 2 refuses, and the others answer: which did, and
    /// all that were asked.
    fn race(ports: &[u16]) -> (io::Result<u16>, Vec<u16>) {
        let addresses = ports.iter().map(|port| ([192, 0, 2, 1], *port).into());
        let asked: Arc<Mutex<Vec<u16>>> = Arc::default();
        let runtime = switchy_async::runtime::Builder::new().build().unwrap();
        let answer = runtime.block_on(async {
            first_of(addresses.collect(), |address: SocketAddr| {
                asked.lock().unwrap().push(address.port());
                async move {
                    match address.port() {
                        1 => pending().await,
                        2 => Err(io::ErrorKind::ConnectionRefused.into()),
                        3 => {
                            super::super::rt::time::sleep(Duration::from_millis(400)).await;
                            Ok(3)
                        }
                        port => Ok(port),
                    }
                }
            })
            .await
        });
        let asked = asked.lock().unwrap().clone();
        (answer, asked)
    }

    #[test]
    fn one_that_does_not_answer_holds_nothing_up() {
        let (answer, asked) = race(&[4, 5]);
        assert_eq!((answer.unwrap(), asked), (4, vec![4]));
        let (answer, asked) = race(&[1, 2, 5, 6]);
        assert_eq!((answer.unwrap(), asked), (5, vec![1, 2, 5]));
        // It is slow, but the others are no better.
        let (answer, asked) = race(&[3, 1, 1]);
        assert_eq!((answer.unwrap(), asked), (3, vec![3, 1]));
        let (answer, _) = race(&[2, 2]);
        assert_eq!(answer.unwrap_err().kind(), io::ErrorKind::ConnectionRefused);
        assert!(race(&[]).0.is_err());
    }
}
