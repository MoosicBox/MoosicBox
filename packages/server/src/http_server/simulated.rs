//! Serves an actix [`App`] on the simulated network.
//!
//! Actix's own server accepts connections from the operating system on threads and Tokio runtimes
//! of its own, outside the simulation and its clock. Here the same `App` answers requests that
//! arrive on the simulation's sockets, in tasks of the simulation's runtime.
//!
//! Each connection carries one request, and upgrades (to a `WebSocket`) are not simulated.

// Like actix's services, which stay on the thread that made them
#![allow(clippy::future_not_send)]

use std::{io, net::SocketAddr, pin::Pin, rc::Rc, time::Duration};

use actix_web::{
    App, Error, HttpResponse,
    body::{BodySize, BoxBody, MessageBody},
    dev::{Service, ServiceFactory, ServiceRequest, ServiceResponse},
    http::{Method, StatusCode, Uri, header},
    test::{TestRequest, init_service},
};
use switchy_async::{
    io::{AsyncReadExt as _, AsyncWriteExt as _},
    task::{JoinHandle, JoinSet},
    util::{CancellationToken, DropGuard},
};
use switchy_tcp::{GenericTcpListener as _, SimulatorTcpListener, SimulatorTcpStream};

/// How long a graceful stop waits for requests, as actix's server does by default.
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(30);
/// The largest head of a request, as actix's server allows.
const MAX_HEAD_SIZE: usize = 131_072;
/// The most headers of a request, as actix's server allows.
const MAX_HEADERS: usize = 96;

/// Stops a [simulated server](start).
#[derive(Clone, Default)]
pub struct StopHandle {
    graceful: CancellationToken,
    now: CancellationToken,
    /// The server is gone, by a stop or because its host crashed.
    stopped: CancellationToken,
}

impl StopHandle {
    /// Stops the server at once; the future waits for it to have stopped.
    pub fn stop(&self, graceful: bool) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        if graceful {
            self.graceful.cancel();
        } else {
            self.now.cancel();
        }
        let stopped = self.stopped.clone();
        Box::pin(async move { stopped.cancelled().await })
    }
}

/// Serves `app` on `addr` of the simulated network, in a task of the current runtime. Also returns
/// the server's address there.
///
/// # Errors
///
/// * If `addr` is invalid, or in use on the simulated network
pub async fn start<T, B>(
    addr: String,
    app: impl FnOnce() -> App<T> + Send + 'static,
) -> io::Result<(StopHandle, JoinHandle<io::Result<()>>, SocketAddr)>
where
    T: ServiceFactory<
            ServiceRequest,
            Config = (),
            Response = ServiceResponse<B>,
            Error = Error,
            InitError = (),
        > + 'static,
    B: MessageBody + 'static,
{
    let listener = SimulatorTcpListener::bind(addr)
        .await
        .map_err(io::Error::other)?;
    let addr = listener.local_addr()?;
    let handle = StopHandle::default();
    // Made here, as the host may crash before the task runs at all
    let stopped = handle.stopped.clone().drop_guard();
    let server = switchy_async::runtime::Handle::current().spawn_local_with_name(
        "server: simulated http",
        serve(stopped, app, listener, handle.clone()),
    );
    Ok((handle, server, addr))
}

async fn serve<T, B>(
    stopped: DropGuard,
    app: impl FnOnce() -> App<T>,
    listener: SimulatorTcpListener,
    stop: StopHandle,
) -> io::Result<()>
where
    T: ServiceFactory<
            ServiceRequest,
            Config = (),
            Response = ServiceResponse<B>,
            Error = Error,
            InitError = (),
        > + 'static,
    B: MessageBody + 'static,
{
    // Dropped last
    let _stopped = stopped;
    let app = Rc::new(init_service(app()).await);
    let mut connections = JoinSet::new();

    loop {
        switchy_async::select! {
            () = stop.now.cancelled() => return Ok(()),
            () = stop.graceful.cancelled() => break,
            connection = listener.accept() => {
                let (stream, addr) = connection.map_err(io::Error::other)?;
                let app = app.clone();
                connections.spawn_local(async move {
                    if let Err(e) = answer(stream, addr, &*app).await {
                        log::debug!("simulated http: connection from {addr} failed: {e:?}");
                    }
                });
                while let Some(finished) = connections.try_join_next() {
                    log_failure(finished);
                }
            }
        }
    }

    drop(listener);

    switchy_async::select! {
        () = stop.now.cancelled() => {}
        () = switchy_async::time::sleep(SHUTDOWN_TIMEOUT) => {
            log::warn!("simulated http: gave up on {} requests", connections.len());
        }
        () = async {
            while let Some(finished) = connections.join_next().await {
                log_failure(finished);
            }
        } => {}
    }

    Ok(())
}

fn log_failure(finished: Result<(), switchy_async::task::JoinError>) {
    if let Err(e) = finished {
        log::error!("simulated http: a request's task failed: {e:?}");
    }
}

/// Reads one request from `peer`, has `app` answer it, and closes the connection.
async fn answer<S, B>(mut stream: SimulatorTcpStream, peer: SocketAddr, app: &S) -> io::Result<()>
where
    S: Service<actix_http::Request, Response = ServiceResponse<B>, Error = Error>,
    B: MessageBody + 'static,
{
    let (request, head_only) = match read_request(&mut stream).await? {
        Ok(request) => request,
        Err(status) => return write_response(&mut stream, HttpResponse::new(status), false).await,
    };
    let response = match app.call(request.peer_addr(peer).to_request()).await {
        Ok(response) => response.into_parts().1.map_into_boxed_body(),
        Err(e) => e.error_response(),
    };
    write_response(&mut stream, response, head_only).await
}

/// The request and whether it is a `HEAD` request, or the status to refuse it with.
async fn read_request(
    stream: &mut SimulatorTcpStream,
) -> io::Result<Result<(TestRequest, bool), StatusCode>> {
    let mut received = vec![];
    let (request, body_start, body_len, head_only) = loop {
        if received.len() > MAX_HEAD_SIZE {
            return Ok(Err(StatusCode::REQUEST_HEADER_FIELDS_TOO_LARGE));
        }
        read_more(stream, &mut received).await?;

        let mut headers = [httparse::EMPTY_HEADER; MAX_HEADERS];
        let mut head = httparse::Request::new(&mut headers);
        match head.parse(&received) {
            Ok(httparse::Status::Partial) => {}
            Ok(httparse::Status::Complete(body_start)) => match convert_head(&head) {
                Ok((request, body_len, head_only)) => {
                    break (request, body_start, body_len, head_only);
                }
                Err(status) => return Ok(Err(status)),
            },
            Err(_) => return Ok(Err(StatusCode::BAD_REQUEST)),
        }
    };

    while received.len() - body_start < body_len {
        read_more(stream, &mut received).await?;
    }
    let body = received[body_start..body_start + body_len].to_vec();

    Ok(Ok((request.set_payload(body), head_only)))
}

async fn read_more(stream: &mut SimulatorTcpStream, received: &mut Vec<u8>) -> io::Result<()> {
    let mut buf = [0_u8; 1024];
    let count = stream.read(&mut buf).await?;
    if count == 0 {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    received.extend_from_slice(&buf[..count]);
    Ok(())
}

/// The request without its body, the body's length, and whether it is a `HEAD` request.
fn convert_head(
    head: &httparse::Request<'_, '_>,
) -> Result<(TestRequest, usize, bool), StatusCode> {
    let method = head
        .method
        .and_then(|x| Method::from_bytes(x.as_bytes()).ok())
        .ok_or(StatusCode::BAD_REQUEST)?;
    // `TestRequest` panics on an invalid one
    let uri = head
        .path
        .filter(|x| x.parse::<Uri>().is_ok())
        .ok_or(StatusCode::BAD_REQUEST)?;
    let head_only = method == Method::HEAD;
    let mut request = TestRequest::with_uri(uri).method(method);
    let mut body_len = 0;

    for header in head.headers.iter() {
        let name = header::HeaderName::from_bytes(header.name.as_bytes())
            .map_err(|_| StatusCode::BAD_REQUEST)?;
        let value =
            header::HeaderValue::from_bytes(header.value).map_err(|_| StatusCode::BAD_REQUEST)?;
        if name == header::UPGRADE || name == header::TRANSFER_ENCODING {
            return Err(StatusCode::NOT_IMPLEMENTED);
        }
        if name == header::CONTENT_LENGTH {
            body_len = value
                .to_str()
                .ok()
                .and_then(|x| x.parse().ok())
                .ok_or(StatusCode::BAD_REQUEST)?;
        }
        request = request.append_header((name, value));
    }

    Ok((request, body_len, head_only))
}

async fn write_response(
    stream: &mut SimulatorTcpStream,
    response: HttpResponse<BoxBody>,
    head_only: bool,
) -> io::Result<()> {
    let status = response.status();
    let mut head = format!(
        "HTTP/1.1 {} {}\r\nconnection: close\r\n",
        status.as_u16(),
        status.canonical_reason().unwrap_or("Unknown"),
    )
    .into_bytes();
    // Without a length, the body ends with the connection
    if let BodySize::Sized(len) = response.body().size() {
        head.extend_from_slice(format!("content-length: {len}\r\n").as_bytes());
    }
    for (name, value) in response.headers() {
        if name == header::CONNECTION || name == header::CONTENT_LENGTH {
            continue;
        }
        head.extend_from_slice(name.as_str().as_bytes());
        head.extend_from_slice(b": ");
        head.extend_from_slice(value.as_bytes());
        head.extend_from_slice(b"\r\n");
    }
    head.extend_from_slice(b"\r\n");
    stream.write_all(&head).await?;

    if !head_only {
        let mut body = std::pin::pin!(response.into_body());
        while let Some(chunk) = std::future::poll_fn(|cx| body.as_mut().poll_next(cx)).await {
            let chunk = chunk.map_err(|e| io::Error::other(e.to_string()))?;
            stream.write_all(&chunk).await?;
        }
    }

    stream.flush().await?;
    stream.shutdown().await
}

#[cfg(test)]
mod tests {
    use actix_web::{App, HttpResponse, web};
    use switchy_async::{
        io::{AsyncReadExt as _, AsyncWriteExt as _},
        time::{sleep, timeout},
    };
    use switchy_tcp::SimulatorTcpStream;

    use super::{CancellationToken, Duration, JoinHandle, StopHandle, io};

    struct Server {
        handle: StopHandle,
        task: JoinHandle<io::Result<()>>,
        addr: String,
        /// `/slow` was asked.
        entered: CancellationToken,
        /// `/slow` may answer.
        release: CancellationToken,
    }

    async fn start() -> Server {
        let entered = CancellationToken::new();
        let release = CancellationToken::new();
        let slow = {
            let (entered, release) = (entered.clone(), release.clone());
            move || {
                let (entered, release) = (entered.clone(), release.clone());
                async move {
                    entered.cancel();
                    release.cancelled().await;
                    HttpResponse::NoContent().finish()
                }
            }
        };
        let (handle, task, addr) = super::start("127.0.0.1:0".to_string(), || {
            App::new()
                .route("/echo", web::post().to(|body: web::Bytes| async { body }))
                .route("/head", web::head().to(|| async { "not sent" }))
                .route("/slow", web::get().to(slow))
        })
        .await
        .unwrap();
        Server {
            handle,
            task,
            addr: addr.to_string(),
            entered,
            release,
        }
    }

    async fn send(addr: &str, parts: &[&str]) -> io::Result<String> {
        let mut stream = SimulatorTcpStream::connect(addr).await?;
        for part in parts {
            stream.write_all(part.as_bytes()).await?;
            stream.flush().await?;
            sleep(Duration::from_millis(1)).await;
        }
        let mut response = String::new();
        stream.read_to_string(&mut response).await?;
        Ok(response)
    }

    #[switchy_async::test(real_time)]
    async fn answers_requests_that_arrive_in_parts() {
        let Server { handle, addr, .. } = start().await;

        let response = send(
            &addr,
            &[
                "POST /echo HTTP/1.1\r\nContent-Le",
                "ngth: 10\r\n\r\nhello",
                "world",
            ],
        )
        .await
        .unwrap();

        assert!(response.starts_with("HTTP/1.1 200 OK\r\n"), "{response}");
        assert!(response.contains("\r\ncontent-length: 10\r\n"));
        assert!(response.ends_with("\r\n\r\nhelloworld"), "{response}");
        handle.stop(true).await;
    }

    #[switchy_async::test(real_time)]
    async fn answers_head_requests_without_a_body() {
        let Server { handle, addr, .. } = start().await;

        let response = send(&addr, &["HEAD /head HTTP/1.1\r\n\r\n"]).await.unwrap();

        assert!(response.contains("\r\ncontent-length: 8\r\n"), "{response}");
        assert!(response.ends_with("\r\n\r\n"), "{response}");
        handle.stop(true).await;
    }

    #[switchy_async::test(real_time)]
    async fn refuses_what_it_cannot_answer() {
        let Server { handle, addr, .. } = start().await;

        for (request, status) in [
            ("nonsense\r\n\r\n", "400"),
            ("POST /echo HTTP/1.1\r\nContent-Length: many\r\n\r\n", "400"),
            ("GET /slow HTTP/1.1\r\nUpgrade: websocket\r\n\r\n", "501"),
        ] {
            let response = send(&addr, &[request]).await.unwrap();
            assert!(
                response.starts_with(&format!("HTTP/1.1 {status} ")),
                "{request}: {response}"
            );
        }
        handle.stop(true).await;
    }

    #[switchy_async::test(real_time)]
    async fn only_a_graceful_stop_finishes_requests() {
        for graceful in [true, false] {
            let server = start().await;
            let request = switchy_async::task::spawn({
                let addr = server.addr.clone();
                async move { send(&addr, &["GET /slow HTTP/1.1\r\n\r\n"]).await }
            });
            server.entered.cancelled().await;

            let mut stopped = server.handle.stop(graceful);
            if graceful {
                // It waits for the request, however long that takes
                assert!(
                    timeout(Duration::from_millis(10), &mut stopped)
                        .await
                        .is_err()
                );
                server.release.cancel();
            }
            stopped.await;

            server.task.await.unwrap().unwrap();
            let answered = request
                .await
                .unwrap()
                .is_ok_and(|response| response.starts_with("HTTP/1.1 204 "));
            assert_eq!(answered, graceful);
            assert!(
                SimulatorTcpStream::connect(server.addr.as_str())
                    .await
                    .is_err()
            );
        }
    }

    #[switchy_async::test(real_time)]
    async fn a_server_that_never_ran_counts_as_stopped() {
        let server = start().await;
        server.task.abort();
        assert!(server.task.await.is_err());

        timeout(Duration::from_secs(5), server.handle.stop(true))
            .await
            .unwrap();
    }
}
