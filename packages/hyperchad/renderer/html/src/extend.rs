//! Extensions for custom HTML renderer behavior.
//!
//! This module provides traits and utilities for extending the HTML renderer
//! with custom event handling, server-sent events, WebSocket updates, or other
//! real-time features. It enables publishing and subscribing to renderer events.

use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};

use async_trait::async_trait;
use flume::{Receiver, Sender};
use hyperchad_renderer::{
    RendererEvent, View,
    canvas::{self},
};
use thiserror::Error;

/// Publisher for HTML renderer events.
///
/// Allows publishing renderer events to subscribers through a channel.
#[derive(Clone)]
pub struct HtmlRendererEventPub {
    state: Arc<Mutex<PubState>>,
}

/// The most actions a canvas keeps since it was last cleared to replay to
/// new subscribers. One that draws more without clearing isn't replayed.
const MAX_RETAINED_CANVAS_ACTIONS: usize = 100_000;

#[derive(Default)]
struct PubState {
    subscribers: Vec<Sender<RendererEvent>>,
    /// What each canvas shows: the actions drawn on it since it was last
    /// cleared, starting with that clear. A canvas's content is state, like
    /// a view's: a page that subscribes after it was drawn, such as one that
    /// asked for it while connecting, still gets it.
    canvases: BTreeMap<String, Vec<canvas::CanvasAction>>,
}

impl PubState {
    fn retain(&mut self, update: &canvas::CanvasUpdate) {
        let actions = self.canvases.entry(update.target.clone()).or_default();
        for action in &update.canvas_actions {
            if matches!(action, canvas::CanvasAction::Clear) {
                actions.clear();
            }
            actions.push(action.clone());
        }
        if actions.len() > MAX_RETAINED_CANVAS_ACTIONS {
            self.canvases.remove(&update.target);
        }
    }
}

/// Errors that can occur when publishing HTML renderer events.
#[derive(Debug, Error)]
pub enum HtmlRendererEventPubError {
    /// Error occurred when sending an event through the channel.
    #[error(transparent)]
    Sender(#[from] Box<flume::SendError<RendererEvent>>),
}

impl HtmlRendererEventPub {
    /// Creates a new event publisher and returns the publisher along with a receiver.
    #[must_use]
    pub fn new() -> (Self, Receiver<RendererEvent>) {
        let publisher = Self {
            state: Arc::default(),
        };
        let receiver = publisher.subscribe();
        (publisher, receiver)
    }

    /// Subscribe to every renderer event published after this call, after
    /// what each canvas shows now.
    #[must_use]
    pub fn subscribe(&self) -> Receiver<RendererEvent> {
        let (sender, receiver) = flume::unbounded();
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for (target, canvas_actions) in &state.canvases {
            // The receiver is alive and unbounded, so this can't fail
            let _ = sender.send(RendererEvent::CanvasUpdate(canvas::CanvasUpdate {
                target: target.clone(),
                canvas_actions: canvas_actions.clone(),
            }));
        }
        state.subscribers.push(sender);
        receiver
    }

    /// # Errors
    ///
    /// * If all current subscribers disconnected before receiving the event
    pub fn publish(&self, event: RendererEvent) -> Result<(), HtmlRendererEventPubError> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // Only canvases everyone sees; a scoped one isn't replayed to others
        if let RendererEvent::CanvasUpdate(update) = &event {
            state.retain(update);
        }
        let subscribers = &mut state.subscribers;
        let mut last_error = None;
        subscribers.retain(|subscriber| match subscriber.send(event.clone()) {
            Ok(()) => true,
            Err(error) => {
                last_error = Some(error);
                false
            }
        });
        drop(event);
        let subscribers_empty = subscribers.is_empty();
        drop(state);
        if subscribers_empty && let Some(error) = last_error {
            return Err(HtmlRendererEventPubError::Sender(Box::new(error)));
        }
        Ok(())
    }
}

/// Trait for extending HTML renderer with custom behavior.
///
/// Implementations can hook into rendering events to add custom functionality
/// like server-sent events, WebSocket updates, or other real-time features.
#[async_trait]
pub trait ExtendHtmlRenderer {
    /// Emits a custom renderer event.
    ///
    /// # Errors
    ///
    /// * If the `ExtendHtmlRenderer` implementation fails to emit the event
    async fn emit_event(
        &self,
        _pub: HtmlRendererEventPub,
        _event_name: String,
        _event_value: Option<String>,
    ) -> Result<(), Box<dyn std::error::Error + Send + 'static>> {
        Ok(())
    }

    /// Renders a view update.
    ///
    /// # Errors
    ///
    /// * If the `ExtendHtmlRenderer` implementation fails to render the view
    async fn render(
        &self,
        _pub: HtmlRendererEventPub,
        _view: View,
    ) -> Result<(), Box<dyn std::error::Error + Send + 'static>> {
        Ok(())
    }

    /// Renders a scoped view update.
    ///
    /// # Errors
    ///
    /// * If the `ExtendHtmlRenderer` implementation fails to render the view
    async fn render_scoped(
        &self,
        publisher: HtmlRendererEventPub,
        _scope: String,
        view: View,
    ) -> Result<(), Box<dyn std::error::Error + Send + 'static>> {
        self.render(publisher, view).await
    }

    /// Renders a canvas update.
    ///
    /// # Errors
    ///
    /// * If the `ExtendHtmlRenderer` implementation fails to render the canvas update
    async fn render_canvas(
        &self,
        _pub: HtmlRendererEventPub,
        _update: canvas::CanvasUpdate,
    ) -> Result<(), Box<dyn std::error::Error + Send + 'static>> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hyperchad_renderer::canvas::{CanvasAction, CanvasUpdate, Pos};

    #[test_log::test]
    fn test_html_renderer_event_pub_new() {
        let (pub_handle, rx) = HtmlRendererEventPub::new();
        assert!(!rx.is_disconnected());
        drop(pub_handle);
        assert!(rx.is_disconnected());
    }

    #[test_log::test]
    fn test_html_renderer_event_pub_publish() {
        let (pub_handle, rx) = HtmlRendererEventPub::new();
        let event = RendererEvent::Event {
            name: "test".to_string(),
            value: None,
        };
        pub_handle.publish(event).unwrap();
        let received = rx.recv().unwrap();
        assert!(matches!(received, RendererEvent::Event { .. }));
    }

    #[test_log::test]
    fn test_html_renderer_event_pub_fans_out_to_each_subscriber() {
        let (publisher, first) = HtmlRendererEventPub::new();
        let second = publisher.subscribe();
        publisher
            .publish(RendererEvent::Event {
                name: "broadcast".to_owned(),
                value: None,
            })
            .unwrap();

        assert!(matches!(first.recv().unwrap(), RendererEvent::Event { .. }));
        assert!(matches!(
            second.recv().unwrap(),
            RendererEvent::Event { .. }
        ));
    }

    #[test_log::test]
    fn test_html_renderer_event_pub_publish_disconnected() {
        let (pub_handle, rx) = HtmlRendererEventPub::new();
        drop(rx);
        let event = RendererEvent::Event {
            name: "test".to_string(),
            value: None,
        };
        let result = pub_handle.publish(event);
        assert!(result.is_err());
    }

    #[test_log::test]
    fn test_html_renderer_event_pub_clone() {
        let (pub_handle, rx) = HtmlRendererEventPub::new();
        let pub_handle_clone = pub_handle.clone();

        let event1 = RendererEvent::Event {
            name: "event1".to_string(),
            value: Some("value1".to_string()),
        };
        let event2 = RendererEvent::Event {
            name: "event2".to_string(),
            value: Some("value2".to_string()),
        };

        pub_handle.publish(event1).unwrap();
        pub_handle_clone.publish(event2).unwrap();

        assert!(rx.recv().is_ok());
        assert!(rx.recv().is_ok());
    }

    #[test_log::test]
    fn new_subscribers_get_what_each_canvas_shows() {
        let (publisher, _rx) = HtmlRendererEventPub::new();
        let update = |canvas_actions| {
            RendererEvent::CanvasUpdate(CanvasUpdate {
                target: "viz".to_string(),
                canvas_actions,
            })
        };
        let line = CanvasAction::Line(Pos(0.0, 0.0), Pos(1.0, 1.0));
        publisher
            .publish(update(vec![CanvasAction::FillRect(
                Pos(0.0, 0.0),
                Pos(2.0, 2.0),
            )]))
            .unwrap();
        publisher
            .publish(update(vec![CanvasAction::Clear, line.clone()]))
            .unwrap();
        publisher.publish(update(vec![line.clone()])).unwrap();

        // Drawn before it subscribed: what's there since the last clear
        let rx = publisher.subscribe();
        let Ok(RendererEvent::CanvasUpdate(replayed)) = rx.try_recv() else {
            panic!("expected the canvas first");
        };
        assert_eq!(replayed.target, "viz");
        assert_eq!(
            format!("{:?}", replayed.canvas_actions),
            format!("{:?}", vec![CanvasAction::Clear, line.clone(), line])
        );
        assert!(rx.try_recv().is_err(), "nothing else");
    }
}
