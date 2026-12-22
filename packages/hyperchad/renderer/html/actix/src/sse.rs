//! Server-Sent Events (SSE) support for real-time `HyperChad` updates.
//!
//! This module implements SSE streaming endpoints that push renderer events to connected clients
//! in real-time. Events include view updates, canvas updates, and custom application events.
//!
//! SSE connections are established via GET requests to the `/$sse` endpoint and remain open
//! for continuous streaming of updates. The module supports optional content encoding (gzip,
//! deflate, zstd) for efficient transmission.
//!
//! This module is only available when the `sse` feature is enabled.

use std::{io::Write as _, sync::Arc};

use actix_web::{
    HttpRequest, HttpResponse, Responder,
    error::ErrorInternalServerError,
    http::header::{CacheControl, CacheDirective, ContentEncoding},
    web,
};
use bytes::{BufMut as _, Bytes, BytesMut};
use flate2::{
    Compression,
    write::{DeflateEncoder, GzEncoder, ZlibEncoder},
};
use futures_util::{
    FutureExt as _, StreamExt as _, TryStreamExt,
    future::{Either, select},
    pin_mut,
};
use hyperchad_renderer::{Content, RendererEvent};

use crate::{ActixApp, ActixResponseProcessor};

fn renderer_event_for_scope(
    event: RendererEvent,
    subscriber_scope: Option<&str>,
) -> Option<RendererEvent> {
    match event {
        RendererEvent::Scoped { scope, event } if subscriber_scope == Some(scope.as_str()) => {
            renderer_event_for_scope(*event, subscriber_scope)
        }
        RendererEvent::Scoped { .. } => None,
        event => Some(event),
    }
}

/// Server-sent event data message with optional event type and ID fields.
///
/// This structure represents a single SSE message that will be sent to connected clients.
/// It can include an event type name, an ID for tracking, and the actual data payload.
#[must_use]
#[derive(Debug, Clone)]
pub struct EventData {
    /// Optional event type name (maps to SSE `event:` field).
    event: Option<String>,
    /// Optional event ID for tracking (maps to SSE `id:` field).
    id: Option<String>,
    /// The data payload (maps to SSE `data:` field).
    data: String,
}

impl EventData {
    /// Creates a new event data message with the specified data payload.
    ///
    /// The event type and ID are initially unset and can be added using
    /// the [`event`](Self::event) and [`id`](Self::id) methods.
    pub fn new(data: impl Into<String>) -> Self {
        Self {
            event: None,
            id: None,
            data: data.into(),
        }
    }

    /// Sets the event ID field and returns the modified message.
    pub fn id(mut self, id: impl Into<String>) -> Self {
        self.id = Some(id.into());
        self
    }

    /// Sets the event type field and returns the modified message.
    pub fn event(mut self, event: impl Into<String>) -> Self {
        self.event = Some(event.into());
        self
    }
}

impl From<EventData> for Event {
    fn from(data: EventData) -> Self {
        Self::Data(data)
    }
}

/// Server-sent events message containing one or more fields.
#[must_use]
#[derive(Debug, Clone)]
pub enum Event {
    /// A data event containing event data with optional event type and ID.
    Data(EventData),
}

impl Event {
    /// Splits data into lines and prepend each line with `prefix`.
    fn line_split_with_prefix(buf: &mut BytesMut, prefix: &'static str, data: &str) {
        // initial buffer size guess is len(data) + 10 lines of prefix + EOLs + EOF
        buf.reserve(data.len() + (10 * (prefix.len() + 1)) + 1);

        // append prefix + space + line to buffer
        for line in data.split('\n') {
            buf.put_slice(prefix.as_bytes());
            buf.put_slice(line.as_bytes());
            buf.put_u8(b'\n');
        }
    }

    /// Serializes message into event-stream format.
    pub(crate) fn into_bytes(self) -> Bytes {
        let mut buf = BytesMut::new();

        match self {
            Self::Data(EventData { id, event, data }) => {
                if let Some(text) = id {
                    buf.put_slice(b"id: ");
                    buf.put_slice(text.as_bytes());
                    buf.put_u8(b'\n');
                }
                if let Some(text) = event {
                    buf.put_slice(b"event: ");
                    buf.put_slice(text.as_bytes());
                    buf.put_u8(b'\n');
                }

                Self::line_split_with_prefix(&mut buf, "data: ", &data);
            }
        }

        // final newline to mark end of message
        buf.put_u8(b'\n');

        buf.freeze()
    }
}

/// Handles GET requests to the `/$sse` endpoint for server-sent events streaming.
///
/// This function establishes a long-lived SSE connection that streams renderer events
/// (view updates, canvas updates, custom events) to the connected client in real-time.
/// The connection remains open until closed by the client or server.
///
/// Events are formatted according to the SSE specification with optional compression
/// (gzip, deflate, zstd) based on client capabilities.
///
/// # Errors
///
/// * Returns an error if request preparation fails via `prepare_request`
/// * Returns an error if content conversion fails via `to_body`
/// * Returns an error if UTF-8 conversion of body content fails
///
/// # Panics
///
/// * Panics if JSON serialization of canvas update fails
/// * Panics if compression encoding fails (gzip, deflate, or zstd)
///
/// # Examples
///
/// ```rust,ignore
/// use actix_web::web;
///
/// // Register the SSE endpoint in your Actix app configuration.
/// let _route = web::resource("/$sse").route(web::get().to(handle_sse::<(), _>));
/// ```
#[allow(clippy::future_not_send, clippy::too_many_lines, unused_variables)]
pub async fn handle_sse<
    T: Send + Sync + Clone + 'static,
    R: ActixResponseProcessor<T> + Send + Sync + Clone + 'static,
>(
    req: HttpRequest,
    app: web::Data<ActixApp<T, R>>,
    body: Option<web::Bytes>,
) -> impl Responder {
    log::debug!("handle_sse: initializing SSE connection");
    let data = app
        .processor
        .prepare_request(req, body.map(Arc::new))
        .map_err(ErrorInternalServerError)?;

    let encoding = ContentEncoding::Identity;

    let renderer_event_rx = app.renderer_event_rx_factory.as_ref().map_or_else(
        || {
            app.renderer_event_rx
                .as_ref()
                .expect("renderer event receiver is not configured")
                .clone()
        },
        |factory| factory(),
    );
    let event_scope = app.processor.event_scope(&data);
    let stream = renderer_event_rx
        .into_stream()
        .filter_map(move |event| {
            std::future::ready(renderer_event_for_scope(event, event_scope.as_deref()))
        })
        .then(move |event| {
            let app = app.clone();
            let data = data.clone();
            async move {
                log::debug!("handle_sse: received renderer_event_rx event");
                let events = match event {
                    RendererEvent::View(view) => {
                        moosicbox_logging::debug_or_trace!(
                            ("handle_sse: SSE sending view"),
                            ("handle_sse: SSE sending view={view:?}")
                        );

                        let view = *view;

                        if view.primary.is_none() && !view.fragments.is_empty() {
                            let mut partial_events = Vec::new();

                            for fragment in &view.fragments {
                                let target_id = fragment.container.str_id.clone().or_else(|| {
                                    match &fragment.selector {
                                        hyperchad_renderer::transformer::models::Selector::Id(
                                            id,
                                        ) => Some(id.clone()),
                                        _ => None,
                                    }
                                });

                                let Some(target_id) = target_id else {
                                    log::warn!(
                                        "handle_sse: skipping fragment without stable id selector={:?}",
                                        fragment.selector
                                    );
                                    continue;
                                };

                                let (body, _content_type) = app
                                    .processor
                                    .to_fragment_body(fragment, data.clone())
                                    .await?;

                                let body =
                                    str::from_utf8(&body).map_err(ErrorInternalServerError)?;

                                partial_events.push(
                                    crate::sse::EventData::new(body)
                                        .id(target_id)
                                        .event("partial_view"),
                                );
                            }

                            if partial_events.is_empty() {
                                let (body, _content_type) = app
                                    .processor
                                    .to_body(Content::View(Box::new(view)), data)
                                    .await?;

                                let body =
                                    str::from_utf8(&body).map_err(ErrorInternalServerError)?;

                                vec![crate::sse::EventData::new(body).event("view")]
                            } else {
                                partial_events
                            }
                        } else {
                            let (body, _content_type) = app
                                .processor
                                .to_body(Content::View(Box::new(view)), data)
                                .await?;

                            let body =
                                str::from_utf8(&body).map_err(ErrorInternalServerError)?;

                            vec![crate::sse::EventData::new(body).event("view")]
                        }
                    }
                    // Note: RendererEvent::Partial was removed
                    // Partial views are now just View with fragments
                    // SSE events should send View events instead
                    RendererEvent::CanvasUpdate(canvas_update) => {
                        moosicbox_logging::debug_or_trace!(
                            ("handle_sse: SSE sending canvas_update"),
                            ("handle_sse: SSE sending canvas_update={canvas_update:?}")
                        );
                        let id = canvas_update.target.clone();
                        vec![
                            crate::sse::EventData::new(
                                serde_json::to_string(&canvas_update).unwrap(),
                            )
                            .id(id)
                            .event("canvas_update"),
                        ]
                    }
                    RendererEvent::Scoped { .. } => {
                        return Err(ErrorInternalServerError(
                            "scoped renderer event was not unwrapped",
                        ));
                    }
                    RendererEvent::Event { name, value } => {
                        moosicbox_logging::debug_or_trace!(
                            ("handle_sse: SSE sending event name={name}"),
                            ("handle_sse: SSE sending event name={name} value={value:?}")
                        );
                        vec![
                            crate::sse::EventData::new(format!(
                                "{name}:{}",
                                value.unwrap_or_default()
                            ))
                            .event("event"),
                        ]
                    }
                };

                let mut bytes = BytesMut::new();
                for event in events {
                    let event_bytes = crate::sse::Event::Data(event).into_bytes();
                    bytes.extend_from_slice(&event_bytes);
                }

                Ok::<_, actix_web::Error>(bytes.freeze())
            }
        })
        .map(move |x| {
            x.inspect(|x| {
                assert!(x.len() > 2);
                assert!(x.ends_with(b"\n\n"));
            })
                .inspect(|x| {
                    assert!(x.ends_with(b"\n\n"));
                })
                .map(|x| match encoding {
                    ContentEncoding::Gzip => {
                        let mut encoder = GzEncoder::new(vec![], Compression::default());
                        encoder.write_all(&x).unwrap();
                        Bytes::from(encoder.finish().unwrap())
                    }
                    ContentEncoding::Zstd => {
                        let mut ecnoder = ZlibEncoder::new(vec![], Compression::default());
                        ecnoder.write_all(&x).unwrap();
                        Bytes::from(ecnoder.flush_finish().unwrap())
                    }
                    ContentEncoding::Deflate => {
                        let mut ecnoder = DeflateEncoder::new(vec![], Compression::default());
                        ecnoder.write_all(&x).unwrap();
                        Bytes::from(ecnoder.flush_finish().unwrap())
                    }
                    ContentEncoding::Identity | ContentEncoding::Brotli | _ => x,
                })
        })
        .inspect_ok(|_| log::debug!("handle_sse: sending data"))
        .inspect_err(|e| log::error!("handle_sse: error: {e:?}"));
    let stream = Box::pin(stream);
    let stream = futures_util::stream::unfold(stream, |mut stream| async move {
        let next = stream.next().fuse();
        let heartbeat = actix_web::rt::time::sleep(std::time::Duration::from_secs(20)).fuse();
        pin_mut!(next, heartbeat);
        match select(next, heartbeat).await {
            Either::Left((Some(item), _)) => Some((item, stream)),
            Either::Left((None, _)) => None,
            Either::Right(((), _)) => Some((
                Ok::<_, actix_web::Error>(Bytes::from_static(b": keepalive\n\n")),
                stream,
            )),
        }
    });

    Ok::<_, actix_web::Error>(
        HttpResponse::Ok()
            .content_type("text/event-stream")
            // A proxy that buffers responses (nginx) passes each event on at once.
            .insert_header(("x-accel-buffering", "no"))
            .insert_header(if encoding == ContentEncoding::Zstd {
                ContentEncoding::Deflate
            } else {
                encoding
            })
            .insert_header(CacheControl(vec![CacheDirective::NoCache]))
            .streaming(stream),
    )
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use actix_web::{HttpRequest, HttpResponse, body::to_bytes, test, web};
    use async_trait::async_trait;
    use bytes::Bytes;
    use hyperchad_renderer::{ReplaceContainer, View, transformer::Container};

    use super::*;
    use crate::{ActixApp, ActixResponseProcessor};

    #[derive(Clone)]
    struct ScopedFragmentProcessor;

    #[async_trait]
    impl ActixResponseProcessor<Option<String>> for ScopedFragmentProcessor {
        fn event_scope(&self, data: &Option<String>) -> Option<String> {
            data.clone()
        }

        fn prepare_request(
            &self,
            req: HttpRequest,
            _body: Option<Arc<Bytes>>,
        ) -> Result<Option<String>, actix_web::Error> {
            Ok(qstring::QString::from(req.query_string())
                .get("scope")
                .map(ToOwned::to_owned))
        }

        async fn to_response(
            &self,
            _data: Option<String>,
        ) -> Result<HttpResponse, actix_web::Error> {
            Ok(HttpResponse::Ok().finish())
        }

        async fn to_body(
            &self,
            _content: Content,
            _data: Option<String>,
        ) -> Result<(Bytes, String), actix_web::Error> {
            Ok((Bytes::from_static(b"full"), "text/html".to_string()))
        }

        async fn to_fragment_body(
            &self,
            fragment: &hyperchad_renderer::ReplaceContainer,
            _data: Option<String>,
        ) -> Result<(Bytes, String), actix_web::Error> {
            Ok((
                Bytes::from(format!(
                    "fragment:{}",
                    fragment.container.str_id.as_deref().unwrap_or_default()
                )),
                "text/html".to_string(),
            ))
        }
    }

    fn scoped_fragment(scope: &str, id: &str) -> RendererEvent {
        let fragment = ReplaceContainer::from(Container {
            str_id: Some(id.to_string()),
            ..Container::default()
        });
        RendererEvent::Scoped {
            scope: scope.to_string(),
            event: Box::new(RendererEvent::View(Box::new(
                View::builder().with_fragment(fragment).build(),
            ))),
        }
    }

    #[actix_web::test]
    async fn scoped_fragments_reach_only_the_matching_authenticated_scope() {
        let (tx, rx) = flume::unbounded();
        tx.send(scoped_fragment("bob", "bob-rack"))
            .expect("Bob fragment should enqueue");
        tx.send(scoped_fragment("alice", "alice-rack"))
            .expect("Alice fragment should enqueue");
        drop(tx);

        let app = ActixApp::new(ScopedFragmentProcessor, rx);
        let response = handle_sse(
            test::TestRequest::get()
                .uri("/$sse?scope=alice")
                .to_http_request(),
            web::Data::new(app),
            None,
        )
        .await
        .respond_to(&test::TestRequest::default().to_http_request());
        let body = to_bytes(response.into_body())
            .await
            .unwrap_or_else(|_| panic!("SSE body should be readable"));
        let body = std::str::from_utf8(&body).expect("SSE body should be UTF-8");

        assert!(body.contains("event: partial_view"));
        assert!(body.contains("id: alice-rack"));
        assert!(body.contains("fragment:alice-rack"));
        assert!(!body.contains("bob-rack"));
    }

    #[test_log::test]
    fn scoped_renderer_events_require_an_exact_subscriber_scope() {
        let event = RendererEvent::Scoped {
            scope: "session-1".to_owned(),
            event: Box::new(RendererEvent::Event {
                name: "updated".to_owned(),
                value: None,
            }),
        };
        assert!(renderer_event_for_scope(event.clone(), None).is_none());
        assert!(renderer_event_for_scope(event.clone(), Some("session-2")).is_none());
        assert!(matches!(
            renderer_event_for_scope(event, Some("session-1")),
            Some(RendererEvent::Event { .. })
        ));
    }

    #[test_log::test]
    fn unscoped_renderer_events_remain_broadcast() {
        let event = RendererEvent::Event {
            name: "broadcast".to_owned(),
            value: None,
        };
        assert!(matches!(
            renderer_event_for_scope(event, Some("session-1")),
            Some(RendererEvent::Event { .. })
        ));
    }

    #[test_log::test]
    fn test_event_data_new() {
        let data = EventData::new("test data");
        assert_eq!(data.data, "test data");
        assert_eq!(data.event, None);
        assert_eq!(data.id, None);
    }

    #[test_log::test]
    fn test_event_data_with_id() {
        let data = EventData::new("test data").id("event-123");
        assert_eq!(data.data, "test data");
        assert_eq!(data.id, Some("event-123".to_string()));
        assert_eq!(data.event, None);
    }

    #[test_log::test]
    fn test_event_data_with_event() {
        let data = EventData::new("test data").event("custom-event");
        assert_eq!(data.data, "test data");
        assert_eq!(data.event, Some("custom-event".to_string()));
        assert_eq!(data.id, None);
    }

    #[test_log::test]
    fn test_event_data_with_id_and_event() {
        let data = EventData::new("test data").id("event-456").event("update");
        assert_eq!(data.data, "test data");
        assert_eq!(data.id, Some("event-456".to_string()));
        assert_eq!(data.event, Some("update".to_string()));
    }

    #[test_log::test]
    fn test_event_into_bytes_simple_data() {
        let event = Event::Data(EventData::new("hello"));
        let bytes = event.into_bytes();
        assert_eq!(bytes.as_ref(), b"data: hello\n\n");
    }

    #[test_log::test]
    fn test_event_into_bytes_with_id() {
        let event = Event::Data(EventData::new("test message").id("123"));
        let bytes = event.into_bytes();
        assert_eq!(bytes.as_ref(), b"id: 123\ndata: test message\n\n");
    }

    #[test_log::test]
    fn test_event_into_bytes_with_event_type() {
        let event = Event::Data(EventData::new("payload").event("custom"));
        let bytes = event.into_bytes();
        assert_eq!(bytes.as_ref(), b"event: custom\ndata: payload\n\n");
    }

    #[test_log::test]
    fn test_event_into_bytes_with_all_fields() {
        let event = Event::Data(
            EventData::new("complete message")
                .id("999")
                .event("notification"),
        );
        let bytes = event.into_bytes();
        assert_eq!(
            bytes.as_ref(),
            b"id: 999\nevent: notification\ndata: complete message\n\n"
        );
    }

    #[test_log::test]
    fn test_event_into_bytes_multiline_data() {
        let event = Event::Data(EventData::new("line1\nline2\nline3"));
        let bytes = event.into_bytes();
        assert_eq!(bytes.as_ref(), b"data: line1\ndata: line2\ndata: line3\n\n");
    }

    #[test_log::test]
    fn test_event_into_bytes_multiline_with_id_and_event() {
        let event = Event::Data(
            EventData::new("first line\nsecond line")
                .id("multi-123")
                .event("multiline"),
        );
        let bytes = event.into_bytes();
        assert_eq!(
            bytes.as_ref(),
            b"id: multi-123\nevent: multiline\ndata: first line\ndata: second line\n\n"
        );
    }

    #[test_log::test]
    fn test_event_into_bytes_empty_data() {
        let event = Event::Data(EventData::new(""));
        let bytes = event.into_bytes();
        assert_eq!(bytes.as_ref(), b"data: \n\n");
    }

    #[test_log::test]
    fn test_line_split_with_prefix_single_line() {
        let mut buf = BytesMut::new();
        Event::line_split_with_prefix(&mut buf, "data: ", "single line");
        assert_eq!(buf.as_ref(), b"data: single line\n");
    }

    #[test_log::test]
    fn test_line_split_with_prefix_multiple_lines() {
        let mut buf = BytesMut::new();
        Event::line_split_with_prefix(&mut buf, "data: ", "line1\nline2\nline3");
        assert_eq!(buf.as_ref(), b"data: line1\ndata: line2\ndata: line3\n");
    }

    #[test_log::test]
    fn test_line_split_with_prefix_empty_string() {
        let mut buf = BytesMut::new();
        Event::line_split_with_prefix(&mut buf, "data: ", "");
        assert_eq!(buf.as_ref(), b"data: \n");
    }

    #[test_log::test]
    fn test_line_split_with_prefix_trailing_newline() {
        let mut buf = BytesMut::new();
        Event::line_split_with_prefix(&mut buf, "data: ", "line1\nline2\n");
        assert_eq!(buf.as_ref(), b"data: line1\ndata: line2\ndata: \n");
    }

    #[test_log::test]
    fn test_event_data_from_conversion() {
        let data = EventData::new("test");
        let event: Event = data.into();

        let Event::Data(event_data) = event;
        assert_eq!(event_data.data, "test");
    }

    #[test_log::test]
    fn test_line_split_with_prefix_consecutive_newlines() {
        let mut buf = BytesMut::new();
        Event::line_split_with_prefix(&mut buf, "data: ", "line1\n\n\nline4");
        // Each newline creates a new line, including empty lines between
        assert_eq!(buf.as_ref(), b"data: line1\ndata: \ndata: \ndata: line4\n");
    }

    #[test_log::test]
    fn test_line_split_with_prefix_only_newlines() {
        let mut buf = BytesMut::new();
        Event::line_split_with_prefix(&mut buf, "data: ", "\n\n");
        assert_eq!(buf.as_ref(), b"data: \ndata: \ndata: \n");
    }

    #[test_log::test]
    fn test_line_split_with_prefix_leading_newline() {
        let mut buf = BytesMut::new();
        Event::line_split_with_prefix(&mut buf, "data: ", "\nline2");
        assert_eq!(buf.as_ref(), b"data: \ndata: line2\n");
    }

    #[test_log::test]
    fn test_event_into_bytes_with_unicode_data() {
        let event = Event::Data(EventData::new("Hello 世界 🌍"));
        let bytes = event.into_bytes();
        assert_eq!(bytes.as_ref(), "data: Hello 世界 🌍\n\n".as_bytes());
    }

    #[test_log::test]
    fn test_event_into_bytes_with_unicode_in_id_and_event() {
        let event = Event::Data(EventData::new("message").id("id-世界-123").event("событие"));
        let bytes = event.into_bytes();
        assert_eq!(
            bytes.as_ref(),
            "id: id-世界-123\nevent: событие\ndata: message\n\n".as_bytes()
        );
    }

    #[test_log::test]
    fn test_event_into_bytes_data_with_colon() {
        // Colons in data should be preserved as-is (per SSE spec)
        let event = Event::Data(EventData::new("key: value: nested"));
        let bytes = event.into_bytes();
        assert_eq!(bytes.as_ref(), b"data: key: value: nested\n\n");
    }

    #[test_log::test]
    fn test_event_into_bytes_id_with_newline_behavior() {
        // Documents current behavior: newlines in ID field are NOT escaped
        // This could produce invalid SSE, but tests document the current behavior
        let event = Event::Data(EventData::new("data").id("id\nwith\nnewlines"));
        let bytes = event.into_bytes();
        // The newlines in the ID break the SSE format - each line is separate
        assert_eq!(bytes.as_ref(), b"id: id\nwith\nnewlines\ndata: data\n\n");
    }

    #[test_log::test]
    fn test_event_into_bytes_event_with_newline_behavior() {
        // Documents current behavior: newlines in event field are NOT escaped
        let event = Event::Data(EventData::new("payload").event("event\nname"));
        let bytes = event.into_bytes();
        assert_eq!(bytes.as_ref(), b"event: event\nname\ndata: payload\n\n");
    }

    #[test_log::test]
    fn test_line_split_preserves_carriage_returns() {
        // Carriage returns are preserved (not treated as line separators)
        let mut buf = BytesMut::new();
        Event::line_split_with_prefix(&mut buf, "data: ", "line1\r\nline2");
        // \r is preserved, \n triggers line split
        assert_eq!(buf.as_ref(), b"data: line1\r\ndata: line2\n");
    }

    #[test_log::test]
    fn test_event_data_chaining_order_independence() {
        // Test that id() and event() can be called in any order
        let data1 = EventData::new("test").id("123").event("evt");
        let data2 = EventData::new("test").event("evt").id("123");

        let bytes1 = Event::Data(data1).into_bytes();
        let bytes2 = Event::Data(data2).into_bytes();

        // Both should produce the same output
        assert_eq!(bytes1, bytes2);
    }

    #[test_log::test]
    fn test_event_into_bytes_with_empty_id() {
        let event = Event::Data(EventData::new("data").id(""));
        let bytes = event.into_bytes();
        assert_eq!(bytes.as_ref(), b"id: \ndata: data\n\n");
    }

    #[test_log::test]
    fn test_event_into_bytes_with_empty_event_type() {
        let event = Event::Data(EventData::new("data").event(""));
        let bytes = event.into_bytes();
        assert_eq!(bytes.as_ref(), b"event: \ndata: data\n\n");
    }

    #[test_log::test]
    fn test_event_into_bytes_large_data() {
        // Test with larger data to ensure buffer handling works correctly
        let large_data = "x".repeat(10000);
        let event = Event::Data(EventData::new(&large_data));
        let bytes = event.into_bytes();

        let expected = format!("data: {large_data}\n\n");
        assert_eq!(bytes.as_ref(), expected.as_bytes());
    }

    #[test_log::test]
    fn test_event_into_bytes_many_lines() {
        // Test with many lines to stress the line splitting logic
        let many_lines: String = (0..100)
            .map(|i| format!("line{i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let event = Event::Data(EventData::new(&many_lines));
        let bytes = event.into_bytes();

        // Verify structure: should have 100 "data: lineN\n" entries plus final "\n"
        let output = String::from_utf8(bytes.to_vec()).unwrap();
        assert!(output.starts_with("data: line0\n"));
        assert!(output.ends_with("data: line99\n\n"));
        assert_eq!(output.matches("data: ").count(), 100);
    }
}
