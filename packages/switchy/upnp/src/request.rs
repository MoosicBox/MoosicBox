//! The requests to a device's services.
//!
//! `rupnp` reads an answer however long it is, so a broken device could fill the memory. The
//! requests made here stop at [`MAX_ANSWER`] bytes. `rupnp` doesn't tell a service's paths
//! either, so they're read from the device's description, once for each device.

use std::{
    collections::BTreeMap,
    sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError},
};

use bytes::Bytes;
use http::{Request, uri::PathAndQuery};
use http_body_util::{BodyExt as _, Full, LengthLimitError, Limited};
use hyper_util::{client::legacy::Client, rt::TokioExecutor};
use roxmltree::{Document, Node};
use rupnp::{Service, http::Uri};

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
pub fn forget_endpoints(url: &Uri) {
    known_endpoints().remove(&url.to_string());
}

/// Sends `request`, and returns the text of the answer.
async fn send(request: Request<Full<Bytes>>) -> Result<String, ActionError> {
    let response = Client::builder(TokioExecutor::new())
        .build_http()
        .request(request)
        .await
        .map_err(rupnp::Error::NetworkClientError)?;
    if response.status() != 200 {
        return Err(rupnp::Error::HttpErrorCode(response.status()).into());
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

async fn get(url: Uri) -> Result<String, ActionError> {
    let request = Request::get(url)
        .body(Full::default())
        .map_err(rupnp::Error::invalid_response)?;
    send(request).await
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

/// The endpoints of `service` of the device at `url`: the first of its type and id.
async fn endpoints(service: &Service, url: &Uri) -> Result<Endpoints, ActionError> {
    let key = url.to_string();
    let known = known_endpoints().get(&key).cloned();
    let endpoints = if let Some(endpoints) = known {
        endpoints
    } else {
        let description = get(url.clone()).await?;
        let document = Document::parse(&description)?;
        let mut endpoints = vec![];
        if let Some(device) = document.descendants().find(|node| is_named(node, "device")) {
            read_endpoints(device, &mut endpoints);
        }
        let endpoints = Arc::new(endpoints);
        known_endpoints().insert(key, endpoints.clone());
        endpoints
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
    let control = endpoints(service, url).await?.control;
    let request = Request::post(on_device(url, &control)?)
        .header("Content-Type", "text/xml; charset=\"utf-8\"")
        .header("SOAPAction", format!("\"{service_type}#{action}\""))
        .body(body.into())
        .map_err(rupnp::Error::invalid_response)?;
    let answer = send(request).await?;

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
    let path = endpoints(service, url)
        .await?
        .description
        .ok_or_else(|| ActionError::MissingProperty("SCPDURL".to_string()))?;
    let description = get(on_device(url, &path)?).await?;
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
    use super::*;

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
