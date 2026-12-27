//! The messages waiting to be sent, kept across connections.

use std::{
    collections::{BTreeSet, VecDeque},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use switchy_async::sync::Notify;

use crate::{WebsocketSendError, clock::Moment};

/// The largest message a server takes, whether in one frame or several.
pub const MAX_MESSAGE_SIZE: usize = 8 * 1024 * 1024;

/// How many connections may end on a message before it is given up. An older server hangs
/// up on one over 64 KiB, and would do so each time.
const MAX_FATAL: u8 = 2;

/// How long a message waits for a connection before it's out of date.
const MAX_AGE: Duration = Duration::from_secs(30);

/// A message to send.
#[derive(Debug, Clone)]
pub struct OutgoingMessage {
    text: String,
    sets: Option<(String, BTreeSet<String>)>,
    repeatable: bool,
    command: bool,
}

impl OutgoingMessage {
    /// A message that is sent as it is.
    #[must_use]
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            sets: None,
            repeatable: true,
            command: false,
        }
    }

    /// Says that all this does is to set `fields` of `subject`. While it waits, a
    /// later message that sets the same fields (or more) takes its place.
    #[must_use]
    pub fn setting(
        mut self,
        subject: impl Into<String>,
        fields: impl IntoIterator<Item = String>,
    ) -> Self {
        self.sets = Some((subject.into(), fields.into_iter().collect()));
        self
    }

    /// Says that the server must not get this twice, so it isn't sent again
    /// when a connection ends before the server confirmed it.
    #[must_use]
    pub const fn once(mut self) -> Self {
        self.repeatable = false;
        self
    }

    /// Says that a user asked for this, who wants to know if it isn't sent.
    #[must_use]
    pub const fn command(mut self) -> Self {
        self.command = true;
        self
    }

    /// Whether nothing of `earlier` is left once this has been handled.
    fn replaces(&self, earlier: &Self) -> bool {
        match (&self.sets, &earlier.sets) {
            (Some((subject, fields)), Some((earlier_subject, earlier_fields))) => {
                subject == earlier_subject && earlier_fields.is_subset(fields)
            }
            _ => false,
        }
    }
}

#[derive(Debug)]
struct Entry {
    message: OutgoingMessage,
    queued: Moment,
    /// Its number, once it was written to the current connection.
    sent: Option<u64>,
    /// How many connections ended while this was the first the server hadn't confirmed.
    fatal: u8,
}

#[derive(Debug, Default)]
struct State {
    /// In order, those sent but not confirmed first.
    entries: VecDeque<Entry>,
    last_sent: u64,
    ping_wanted: bool,
    last_ping: u64,
    last_answer: u64,
    /// Commands dropped since [`Outbox::drop_old`] last told.
    dropped_commands: usize,
    watched: bool,
}

impl State {
    fn drop_where(&mut self, unwanted: impl Fn(&Entry) -> bool) {
        let dropped = &mut self.dropped_commands;
        self.entries.retain(|entry| {
            let unwanted = unwanted(entry);
            if unwanted {
                log::warn!("Dropping a message that could not be sent in time");
                *dropped += usize::from(entry.message.command);
            }
            !unwanted
        });
    }

    fn drop_old(&mut self, max_age: Duration) {
        self.drop_where(|entry| entry.sent.is_none() && entry.queued.elapsed() > max_age);
    }
}

#[derive(Debug)]
struct Inner {
    state: Mutex<State>,
    changed: Notify,
    max_age: Duration,
}

/// What to write to the connection next.
#[derive(Debug, PartialEq, Eq)]
pub enum Outgoing {
    Text(String),
    /// A ping with this in it, which the pong repeats.
    Ping([u8; 16]),
}

/// The messages waiting to be sent, in order.
///
/// It outlives the connections: a message made while there is none is sent over the
/// next one, and so is one whose connection ended before the server confirmed that it
/// came. Messages that waited too long are dropped, and so are those that connections
/// ended on repeatedly.
#[derive(Debug, Clone)]
pub struct Outbox(Arc<Inner>);

impl Default for Outbox {
    fn default() -> Self {
        Self::with_max_age(MAX_AGE)
    }
}

impl Outbox {
    /// An empty outbox that drops messages which waited for more than `max_age`.
    #[must_use]
    pub fn with_max_age(max_age: Duration) -> Self {
        Self(Arc::new(Inner {
            state: Mutex::default(),
            changed: Notify::new(),
            max_age,
        }))
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Queues `message`, in the place of those waiting that it replaces.
    ///
    /// # Errors
    ///
    /// * [`WebsocketSendError::TooLarge`] if no server would take the message
    pub fn push(&self, message: OutgoingMessage) -> Result<(), WebsocketSendError> {
        if message.text.len() > MAX_MESSAGE_SIZE {
            return Err(WebsocketSendError::TooLarge(message.text.len()));
        }
        let mut state = self.state();
        state
            .entries
            .retain(|entry| entry.sent.is_some() || !message.replaces(&entry.message));
        state.entries.push_back(Entry {
            message,
            queued: Moment::now(),
            sent: None,
            fatal: 0,
        });
        drop(state);
        self.0.changed.notify_one();
        Ok(())
    }

    /// Whether every message was sent and confirmed, or dropped.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.state().entries.is_empty()
    }

    /// Forgets every message, without counting it as dropped.
    pub fn clear(&self) {
        let mut state = self.state();
        state.entries.clear();
        state.dropped_commands = 0;
    }

    /// Whether the caller is the one who has to call [`Outbox::drop_old`] now and
    /// then, until that says that nothing waits anymore.
    #[must_use]
    pub fn start_watching(&self) -> bool {
        !std::mem::replace(&mut self.state().watched, true)
    }

    /// Drops the messages that waited too long.
    ///
    /// Returns how many commands were dropped since the last call, and whether
    /// anything still waits. If not, the caller's watch is over.
    #[must_use]
    pub fn drop_old(&self) -> (usize, bool) {
        let mut state = self.state();
        state.drop_old(self.0.max_age);
        state.watched = !state.entries.is_empty();
        (std::mem::take(&mut state.dropped_commands), state.watched)
    }

    /// Makes what the last connection left unconfirmed wait for the next one.
    pub(crate) fn connection_ended(&self) {
        let mut state = self.state();
        if let Some(first) = state.entries.front_mut().filter(|x| x.sent.is_some()) {
            first.fatal += 1;
        }
        state.drop_where(|entry| {
            entry.sent.is_some() && (!entry.message.repeatable || entry.fatal >= MAX_FATAL)
        });
        let mut waiting: VecDeque<Entry> = VecDeque::new();
        for mut entry in std::mem::take(&mut state.entries) {
            entry.sent = None;
            waiting.retain(|earlier| !entry.message.replaces(&earlier.message));
            waiting.push_back(entry);
        }
        state.entries = waiting;
        state.ping_wanted = false;
    }

    /// Has the connection pinged. Returns the number of the ping, for
    /// [`Outbox::is_answered`].
    pub(crate) fn ping(&self) -> u64 {
        let mut state = self.state();
        state.ping_wanted = true;
        let number = state.last_ping + 1;
        drop(state);
        self.0.changed.notify_one();
        number
    }

    /// Whether the server didn't confirm yet what was sent to it.
    pub(crate) fn is_unconfirmed(&self) -> bool {
        self.state()
            .entries
            .iter()
            .any(|entry| entry.sent.is_some())
    }

    pub(crate) fn is_answered(&self, ping: u64) -> bool {
        self.state().last_answer >= ping
    }

    /// Waits for the next thing to write. After messages comes a ping, whose answer
    /// tells that the server has them.
    pub(crate) async fn next(&self) -> Outgoing {
        loop {
            if let Some(outgoing) = self.take_next() {
                return outgoing;
            }
            self.0.changed.notified().await;
        }
    }

    fn take_next(&self) -> Option<Outgoing> {
        let mut guard = self.state();
        let state = &mut *guard;
        state.drop_old(self.0.max_age);
        if let Some(entry) = state.entries.iter_mut().find(|entry| entry.sent.is_none()) {
            state.last_sent += 1;
            entry.sent = Some(state.last_sent);
            state.ping_wanted = true;
            return Some(Outgoing::Text(entry.message.text.clone()));
        }
        if !std::mem::take(&mut state.ping_wanted) {
            return None;
        }
        state.last_ping += 1;
        let mut payload = [0; 16];
        payload[..8].copy_from_slice(&state.last_sent.to_be_bytes());
        payload[8..].copy_from_slice(&state.last_ping.to_be_bytes());
        drop(guard);
        Some(Outgoing::Ping(payload))
    }

    /// Takes the payload of a pong: the server has what was sent before its ping.
    ///
    /// Through a tunnel that's the tunnel's server. Whether the one at home got it, this
    /// doesn't tell.
    pub(crate) fn confirm(&self, payload: &[u8]) {
        let (Some(Ok(sent)), Some(Ok(ping)), 16) = (
            payload.get(..8).map(<[u8; 8]>::try_from),
            payload.get(8..).map(<[u8; 8]>::try_from),
            payload.len(),
        ) else {
            return;
        };
        let sent = u64::from_be_bytes(sent);
        let mut state = self.state();
        state
            .entries
            .retain(|entry| entry.sent.is_none_or(|number| number > sent));
        state.last_answer = state.last_answer.max(u64::from_be_bytes(ping));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setting(text: &str, fields: &[&str]) -> OutgoingMessage {
        OutgoingMessage::new(text)
            .setting("session 1", fields.iter().map(ToString::to_string))
            .command()
    }

    /// What is written until there is nothing left, with the last ping's payload.
    fn write_all(outbox: &Outbox) -> (Vec<String>, Vec<u8>) {
        let mut texts = vec![];
        let mut ping = vec![];
        while let Some(outgoing) = outbox.take_next() {
            match outgoing {
                Outgoing::Text(text) => texts.push(text),
                Outgoing::Ping(payload) => ping = payload.to_vec(),
            }
        }
        (texts, ping)
    }

    #[test_log::test]
    fn a_waiting_message_is_replaced_by_one_that_sets_as_much() {
        let outbox = Outbox::default();
        for step in 0..10 {
            outbox
                .push(setting(&format!("volume {step}"), &["volume"]))
                .unwrap();
            outbox
                .push(setting(&format!("seek {step}"), &["seek", "position"]))
                .unwrap();
        }
        outbox.push(setting("position", &["position"])).unwrap();
        outbox
            .push(OutgoingMessage::new("other").setting("session 2", ["volume".to_string()]))
            .unwrap();

        assert_eq!(
            write_all(&outbox).0,
            ["volume 9", "seek 9", "position", "other"]
        );
        assert_eq!(outbox.drop_old(), (0, true), "replaced isn't dropped");
    }

    #[test_log::test]
    fn unconfirmed_messages_are_sent_again_and_only_those() {
        let outbox = Outbox::default();
        outbox.push(setting("play", &["playing"])).unwrap();
        let (_, ping) = write_all(&outbox);
        outbox.push(setting("seek", &["seek"])).unwrap();
        outbox
            .push(OutgoingMessage::new("create").once().command())
            .unwrap();
        outbox.push(setting("volume 1", &["volume"])).unwrap();
        assert_eq!(write_all(&outbox).0, ["seek", "create", "volume 1"]);

        outbox.confirm(&ping);
        outbox.push(setting("volume 2", &["volume"])).unwrap();
        outbox.connection_ended();

        assert_eq!(write_all(&outbox).0, ["seek", "volume 2"]);
        assert_eq!(outbox.drop_old(), (1, true), "the user learns of `create`");
    }

    #[test_log::test]
    fn a_message_that_ends_connections_is_given_up_and_not_those_behind_it() {
        let outbox = Outbox::default();
        outbox.push(setting("queue", &["playlist"])).unwrap();
        outbox.push(setting("pause", &["playing"])).unwrap();
        for _ in 0..2 {
            assert_eq!(write_all(&outbox).0, ["queue", "pause"]);
            outbox.connection_ended();
            // One that could not be made is none that ended
            outbox.connection_ended();
        }
        assert_eq!(write_all(&outbox).0, ["pause"]);
        assert_eq!(outbox.drop_old(), (1, true));
    }

    #[test_log::test]
    fn old_messages_are_dropped_and_commands_among_them_counted() {
        let outbox = Outbox::with_max_age(Duration::ZERO);
        assert!(outbox.start_watching());
        assert!(!outbox.start_watching());
        outbox.push(setting("seek", &["seek"])).unwrap();
        outbox.push(OutgoingMessage::new("report")).unwrap();
        std::thread::sleep(Duration::from_millis(5));

        assert_eq!(write_all(&outbox).0, [""; 0]);
        assert_eq!(outbox.drop_old(), (1, false));
        assert!(outbox.start_watching(), "the watch was over");
        assert_eq!(outbox.drop_old(), (0, false), "each is told of once");
    }

    #[test_log::test]
    fn a_message_no_server_takes_is_refused() {
        let outbox = Outbox::default();
        let fits = "x".repeat(MAX_MESSAGE_SIZE);
        outbox.push(OutgoingMessage::new(fits.clone())).unwrap();
        assert!(matches!(
            outbox.push(OutgoingMessage::new(fits + "x")),
            Err(WebsocketSendError::TooLarge(_))
        ));
    }

    #[test_log::test]
    fn pongs_to_other_pings_confirm_nothing() {
        let outbox = Outbox::default();
        outbox.push(OutgoingMessage::new("a")).unwrap();
        write_all(&outbox);
        for payload in [&b""[..], b"hello", &[0xff; 17]] {
            outbox.confirm(payload);
        }
        assert!(!outbox.is_empty());
    }
}
