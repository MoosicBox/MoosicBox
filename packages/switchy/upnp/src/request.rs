//! The requests to a device's services.
//!
//! `rupnp` reads an answer however long it is, so a broken device could fill the memory. The
//! requests made here stop at [`MAX_ANSWER`] bytes. `rupnp` doesn't tell a service's paths
//! either, so they're read from the device's description: when it's discovered, and again
//! when it has nothing at such a path any more.

use std::{
    collections::BTreeMap,
    sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError},
};

use bytes::Bytes;
use http::{Request, uri::PathAndQuery};
use http_body_util::{BodyExt as _, Full, LengthLimitError, Limited};
use hyper_util::{client::legacy::Client, rt::TokioExecutor};
use roxmltree::{Document, Node};
use rupnp::{Device, Service, http::Uri};

use crate::ActionError;

/// The longest answer that is read, in bytes.
const MAX_ANSWER: usize = 1024 * 1024;

/// Where a service of a device takes requests.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Endpoints {
    service_type: String,
    service_id: String,
    control: PathAndQuery,
    description: Option<PathAndQuery>,
}

/// The endpoints of the devices asked so far, by the URL of the device.
static ENDPOINTS: LazyLock<Mutex<BTreeMap<String, Arc<Vec<Endpoints>>>>> =
    LazyLock::new(|| Mutex::new(BTreeMap::new()));

fn known_endpoints() -> MutexGuard<'static, BTreeMap<String, Arc<Vec<Endpoints>>>> {
    ENDPOINTS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Has the endpoints of the device at `url` read again.
fn forget_endpoints(url: &Uri) {
    known_endpoints().remove(&url.to_string());
}

/// Sends `request`, and returns the text of the answer.
async fn send(request: Request<Full<Bytes>>) -> Result<String, rupnp::Error> {
    let response = Client::builder(TokioExecutor::new())
        .build_http()
        .request(request)
        .await
        .map_err(rupnp::Error::NetworkClientError)?;
    if response.status() != 200 {
        return Err(rupnp::Error::HttpErrorCode(response.status()));
    }
    let body = Limited::new(response.into_body(), MAX_ANSWER)
        .collect()
        .await
        .map_err(|error| {
            if error.is::<LengthLimitError>() {
                rupnp::Error::InvalidResponse(error)
            } else {
                // It hung up halfway
                rupnp::Error::IO(std::io::Error::other(error))
            }
        })?
        .to_bytes();
    let text = std::str::from_utf8(&body).map_err(rupnp::Error::InvalidUtf8)?;
    Ok(text.to_string())
}

fn get(url: Uri) -> Result<Request<Full<Bytes>>, rupnp::Error> {
    Request::get(url)
        .body(Full::default())
        .map_err(rupnp::Error::invalid_response)
}

/// Reads the device whose description is at `url`.
///
/// `rupnp` reads the description itself, without a limit, so it only gets to if it was
/// short enough just before.
#[allow(dead_code)] // The simulated scanner reads none
pub async fn read_device(url: Uri) -> Result<Device, rupnp::Error> {
    let description = send(get(url.clone())?).await?;
    // The device may have been started again since its paths were read
    if remember_endpoints(&url, &description).is_err() {
        forget_endpoints(&url);
    }
    Device::from_url(url).await
}

/// The URL of `path` on the device at `url`.
fn on_device(url: &Uri, path: &PathAndQuery) -> Result<Uri, ActionError> {
    let mut parts = url.clone().into_parts();
    parts.path_and_query = Some(path.clone());
    Ok(Uri::from_parts(parts).map_err(rupnp::Error::invalid_response)?)
}

fn is_named(node: &Node<'_, '_>, name: &str) -> bool {
    node.is_element() && node.tag_name().name().eq_ignore_ascii_case(name)
}

/// The text of the element `name` right within `node`.
fn child_text<'a>(node: Node<'a, '_>, name: &str) -> Option<&'a str> {
    node.children()
        .find(|child| is_named(child, name))?
        .text()
        .map(str::trim)
}

/// Reads the endpoints of the services of `device`, then of the devices within it: the order
/// of `rupnp::DeviceSpec::services_iter`.
fn read_endpoints(device: Node<'_, '_>, endpoints: &mut Vec<Endpoints>) {
    let within = |list: &'static str, name: &'static str| {
        device
            .children()
            .filter(move |child| is_named(child, list))
            .flat_map(|list| list.children())
            .filter(move |child| is_named(child, name))
    };
    endpoints.extend(within("serviceList", "service").filter_map(|service| {
        let path = |name| child_text(service, name)?.parse::<PathAndQuery>().ok();
        Some(Endpoints {
            service_type: child_text(service, "serviceType")?.to_string(),
            service_id: child_text(service, "serviceId")?.to_string(),
            control: path("controlURL")?,
            description: path("SCPDURL"),
        })
    }));
    for device in within("deviceList", "device") {
        read_endpoints(device, endpoints);
    }
}

/// Takes the endpoints of the device at `url` from its description.
fn remember_endpoints(
    url: &Uri,
    description: &str,
) -> Result<Arc<Vec<Endpoints>>, roxmltree::Error> {
    let document = Document::parse(description)?;
    let mut endpoints = vec![];
    if let Some(device) = document.descendants().find(|node| is_named(node, "device")) {
        read_endpoints(device, &mut endpoints);
    }
    let endpoints = Arc::new(endpoints);
    known_endpoints().insert(url.to_string(), endpoints.clone());
    Ok(endpoints)
}

/// The endpoints of `service` of the device at `url`: the first of its type and id.
async fn endpoints(service: &Service, url: &Uri) -> Result<Endpoints, ActionError> {
    let known = known_endpoints().get(&url.to_string()).cloned();
    let endpoints = if let Some(endpoints) = known {
        endpoints
    } else {
        remember_endpoints(url, &send(get(url.clone())?).await?)?
    };

    let service_type = service.service_type().to_string();
    let found = endpoints.iter().find(|endpoints| {
        endpoints.service_id == service.service_id() && endpoints.service_type == service_type
    });
    if found.is_none() {
        // It may be another device's address by now
        forget_endpoints(url);
    }
    found
        .cloned()
        .ok_or_else(|| ActionError::MissingProperty(service.service_id().to_string()))
}

/// Sends `request` to the `path` of `service` of the device at `url`.
///
/// If there's nothing at that path, the device may have been started again with other ones:
/// then they're read again, and the request goes to the new one.
async fn send_to(
    service: &Service,
    url: &Uri,
    path: fn(Endpoints) -> Result<PathAndQuery, ActionError>,
    request: impl Fn(Uri) -> Result<Request<Full<Bytes>>, rupnp::Error> + Send + Sync,
) -> Result<String, ActionError> {
    let before = path(endpoints(service, url).await?)?;
    let error = match send(request(on_device(url, &before)?)?).await {
        Err(rupnp::Error::HttpErrorCode(status)) if status.is_client_error() => {
            rupnp::Error::HttpErrorCode(status)
        }
        answer => return Ok(answer?),
    };
    forget_endpoints(url);
    match endpoints(service, url).await.and_then(path) {
        Ok(now) if now != before => Ok(send(request(on_device(url, &now)?)?).await?),
        _ => Err(error.into()),
    }
}

/// Has `service` of the device at `url` do `action` with the arguments `payload`. Returns
/// the values it answers.
pub async fn act(
    service: &Service,
    url: &Uri,
    action: &str,
    payload: &str,
) -> Result<BTreeMap<String, String>, ActionError> {
    let service_type = service.service_type();
    let body = format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
        <s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/"
            s:encodingStyle="http://schemas.xmlsoap.org/soap/encoding/">
            <s:Body>
                <u:{action} xmlns:u="{service_type}">{payload}</u:{action}>
            </s:Body>
        </s:Envelope>"#
    );
    let body = Bytes::from(body);
    let request = |url| {
        Request::post(url)
            .header("Content-Type", "text/xml; charset=\"utf-8\"")
            .header("SOAPAction", format!("\"{service_type}#{action}\""))
            .body(body.clone().into())
            .map_err(rupnp::Error::invalid_response)
    };
    let answer = send_to(service, url, |endpoints| Ok(endpoints.control), request).await?;

    let document = Document::parse(&answer)?;
    let response = document
        .descendants()
        .find(|node| is_named(node, "Body"))
        .and_then(|body| body.first_element_child())
        .ok_or_else(|| ActionError::MissingProperty(format!("{action}Response")))?;
    if is_named(&response, "Fault") {
        let code = response
            .descendants()
            .find(|node| is_named(node, "errorCode"))
            .and_then(|code| code.text())
            .unwrap_or_default();
        return Err(ActionError::Fault(code.trim().to_string()));
    }
    Ok(response
        .children()
        .filter(Node::is_element)
        .filter_map(|node| Some((node.tag_name().name().to_string(), node.text()?.to_string())))
        .collect())
}

/// The values a service describes a state variable of it to take.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AllowedRange {
    pub minimum: String,
    pub maximum: String,
    pub step: Option<String>,
}

/// Reads the range of the state variable `name` from the description of `service` of the
/// device at `url`. Returns `None` if it doesn't give one.
pub async fn allowed_range(
    service: &Service,
    url: &Uri,
    name: &str,
) -> Result<Option<AllowedRange>, ActionError> {
    let path = |endpoints: Endpoints| {
        endpoints
            .description
            .ok_or_else(|| ActionError::MissingProperty("SCPDURL".to_string()))
    };
    let description = send_to(service, url, path, get).await?;
    let document = Document::parse(&description)?;
    // Else it's something else, such as a page that says that there's nothing
    if !document
        .descendants()
        .any(|node| is_named(&node, "serviceStateTable"))
    {
        return Err(ActionError::MissingProperty(
            "serviceStateTable".to_string(),
        ));
    }
    Ok(document
        .descendants()
        .filter(|node| is_named(node, "stateVariable"))
        .find(|variable| child_text(*variable, "name") == Some(name))
        .and_then(|variable| {
            variable
                .children()
                .find(|child| is_named(child, "allowedValueRange"))
        })
        .map(|range| {
            let text = |name| child_text(range, name).map(ToString::to_string);
            AllowedRange {
                minimum: text("minimum").unwrap_or_default(),
                maximum: text("maximum").unwrap_or_default(),
                step: text("step"),
            }
        }))
}

#[cfg(test)]
mod tests {
    use std::{
        io::{BufRead as _, BufReader, Write as _},
        net::TcpListener,
    };

    use super::*;

    /// Answers each request, by its path, with what `answer` writes. Returns the address.
    fn serve(answer: impl Fn(&str, &mut dyn std::io::Write) + Send + 'static) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let lines = BufReader::new(&stream).lines().map(Result::unwrap);
                let head = lines
                    .take_while(|line| !line.is_empty())
                    .collect::<Vec<_>>();
                let path = head[0].split(' ').nth(1).unwrap().to_string();
                answer(&path, &mut stream);
                stream.flush().unwrap();
            }
        });
        address
    }

    /// Runs a test with a network, also on the simulated runtime.
    fn run<F: Future>(test: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(test)
    }

    #[test_log::test]
    fn an_endless_description_is_no_device() {
        run(async {
            let url = serve(|_, stream| {
                let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n<root>");
                // Until the other side has enough of it
                while stream.write_all(&[b' '; 8 * 1024]).is_ok() {}
            });
            let device = read_device(url.parse().unwrap()).await;
            assert!(
                matches!(device, Err(rupnp::Error::InvalidResponse(_))),
                "{device:?}"
            );
        });
    }

    #[test_log::test]
    fn a_device_that_was_started_again_is_asked_at_its_new_paths() {
        run(async {
            let start = Arc::new(Mutex::new(1));
            let url = serve({
                let start = start.clone();
                move |path, stream| {
                    let start = *start.lock().unwrap();
                    let (status, body) = if path == "/description.xml" {
                        let description = format!(
                            "<root xmlns=\"urn:schemas-upnp-org:device-1-0\"><device>\
                             <deviceType>urn:schemas-upnp-org:device:MediaRenderer:1</deviceType>\
                             <friendlyName>Name</friendlyName><manufacturer>M</manufacturer>\
                             <modelName>M</modelName><UDN>uuid:started-again</UDN><serviceList>\
                             <service><serviceType>urn:schemas-upnp-org:service:AVTransport:1\
                             </serviceType><serviceId>urn:upnp-org:serviceId:AVTransport</serviceId>\
                             <SCPDURL>/{start}/scpd</SCPDURL><controlURL>/{start}/control</controlURL>\
                             <eventSubURL>/{start}/event</eventSubURL></service>\
                             </serviceList></device></root>"
                        );
                        ("200 OK", description)
                    } else if path == format!("/{start}/control") {
                        let answer = format!(
                            "<Envelope><Body><Answer><Start>{start}</Start></Answer></Body></Envelope>"
                        );
                        ("200 OK", answer)
                    } else {
                        ("404 Not Found", String::new())
                    };
                    let _ = write!(
                        stream,
                        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                }
            });
            let url = format!("{url}/description.xml").parse::<Uri>().unwrap();
            let device = read_device(url.clone()).await.unwrap();
            let service = device.services_iter().next().unwrap();
            for expected in ["1", "2"] {
                let answer = act(service, &url, "Ask", "").await.unwrap();
                assert_eq!(answer.get("Start").map(String::as_str), Some(expected));
                *start.lock().unwrap() = 2;
            }
            // What isn't there either way is an error
            assert!(allowed_range(service, &url, "Volume").await.is_err());
        });
    }

    #[test_log::test]
    fn endpoints_are_those_of_the_first_device_that_has_the_service() {
        let service = |name: &str, path: &str| {
            format!(
                "<service><serviceType>urn:schemas-upnp-org:service:{name}:1</serviceType>\
                 <serviceId>urn:upnp-org:serviceId:{name}</serviceId>\
                 <SCPDURL>{path}/scpd.xml</SCPDURL><controlURL>{path}/control</controlURL>\
                 </service>"
            )
        };
        let description = format!(
            "<root><device><deviceList>\
             <device><serviceList>{}</serviceList></device>\
             <device><serviceList>{}{}</serviceList></device>\
             </deviceList><serviceList>{}</serviceList></device></root>",
            service("ConnectionManager", "/server/cm"),
            service("ConnectionManager", "/renderer/cm"),
            service("AVTransport", "/renderer/av"),
            service("Topology", "/top"),
        );
        let document = Document::parse(&description).unwrap();
        let device = document
            .descendants()
            .find(|node| is_named(node, "device"))
            .unwrap();
        let mut endpoints = vec![];
        read_endpoints(device, &mut endpoints);
        let controls = endpoints
            .iter()
            .map(|endpoints| endpoints.control.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            controls,
            [
                "/top/control",
                "/server/cm/control",
                "/renderer/cm/control",
                "/renderer/av/control"
            ]
        );
    }
}
