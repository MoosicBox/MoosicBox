//! Which web pages may use the server from a browser.
//!
//! Browsers say which site a page is from in the `Origin` header. A page from
//! somewhere on the internet must not be able to use the server through the
//! browser of someone on its network, so only these may:
//!
//! * pages from the server's own host, whatever the port
//! * the apps, which run on `localhost` in their own window
//! * pages from this machine or its network: private addresses, names without
//!   a dot, and names ending in `.local`, `.lan`, `.internal` or `.home.arpa`
//! * the web app at [`WEB_APP`]
//! * the origins in `ALLOWED_ORIGINS`, separated by commas (`*` for any)
//!
//! Programs that aren't browsers don't send the header and aren't affected.

use std::{
    collections::BTreeSet,
    net::{Ipv4Addr, Ipv6Addr},
};

use actix_cors::Cors;
use actix_web::{
    dev::RequestHead,
    http::{
        self,
        header::{HOST, HeaderValue},
    },
};
use url::{Host, Url};

/// The hosted web app.
const WEB_APP: &str = "https://app.moosicbox.com";

/// The middleware that refuses requests from any other page and answers the
/// browser's questions about the rest.
pub fn middleware(allowed_origins: AllowedOrigins) -> Cors {
    Cors::default()
        .allowed_origin_fn(move |origin, head| allowed_origins.allows(origin, head))
        .block_on_origin_mismatch(true)
        .allowed_methods(vec!["GET", "POST", "OPTIONS", "DELETE", "PUT", "PATCH"])
        .allowed_headers(vec![
            http::header::AUTHORIZATION,
            http::header::ACCEPT,
            http::header::CONTENT_TYPE,
            http::header::HeaderName::from_static("moosicbox-profile"),
            http::header::HeaderName::from_static("hx-boosted"),
            http::header::HeaderName::from_static("hx-current-url"),
            http::header::HeaderName::from_static("hx-history-restore-request"),
            http::header::HeaderName::from_static("hx-prompt"),
            http::header::HeaderName::from_static("hx-request"),
            http::header::HeaderName::from_static("hx-target"),
            http::header::HeaderName::from_static("hx-trigger-name"),
            http::header::HeaderName::from_static("hx-trigger"),
        ])
        .expose_headers(vec![
            http::header::HeaderName::from_static("hx-location"),
            http::header::HeaderName::from_static("hx-push-url"),
            http::header::HeaderName::from_static("hx-redirect"),
            http::header::HeaderName::from_static("hx-refresh"),
            http::header::HeaderName::from_static("hx-replace-url"),
            http::header::HeaderName::from_static("hx-reswap"),
            http::header::HeaderName::from_static("hx-retarget"),
            http::header::HeaderName::from_static("hx-reselect"),
            http::header::HeaderName::from_static("hx-trigger"),
            http::header::HeaderName::from_static("hx-trigger-after-settle"),
            http::header::HeaderName::from_static("hx-trigger-after-swap"),
        ])
        .supports_credentials()
        .max_age(3600)
}

/// The origins allowed through the settings.
#[derive(Debug, Clone, Default)]
pub struct AllowedOrigins {
    any: bool,
    origins: BTreeSet<String>,
}

impl AllowedOrigins {
    /// The origins in `ALLOWED_ORIGINS`.
    pub fn from_env() -> Self {
        switchy_env::var("ALLOWED_ORIGINS")
            .map_or_else(|_| Self::default(), |value| Self::parse(&value))
    }

    fn parse(value: &str) -> Self {
        let origins = value
            .split(',')
            .map(|origin| origin.trim().trim_end_matches('/').to_ascii_lowercase())
            .filter(|origin| !origin.is_empty())
            .collect::<BTreeSet<_>>();
        Self {
            any: origins.contains("*"),
            origins,
        }
    }

    /// Whether the page `origin` may make the request with `head`.
    pub fn allows(&self, origin: &HeaderValue, head: &RequestHead) -> bool {
        let Ok(origin) = origin.to_str() else {
            return false;
        };
        let hosts = [HOST.as_str(), "x-forwarded-host"]
            .into_iter()
            .filter_map(|name| head.headers().get(name)?.to_str().ok());

        let allowed = self.allows_origin(origin, hosts);
        if !allowed {
            log::warn!(
                "Refused a request from a page at '{origin}'. Add it to ALLOWED_ORIGINS if it \
                 should be able to use this server"
            );
        }
        allowed
    }

    fn allows_origin<'a>(&self, origin: &str, hosts: impl IntoIterator<Item = &'a str>) -> bool {
        if self.any
            || self.origins.contains(&origin.to_ascii_lowercase())
            || origin.eq_ignore_ascii_case(WEB_APP)
        {
            return true;
        }
        let Ok(url) = Url::parse(origin) else {
            return false;
        };
        if !matches!(url.scheme(), "http" | "https") {
            // The apps' own windows, such as `tauri://localhost`
            return matches!(url.scheme(), "tauri" | "capacitor")
                && url.host_str() == Some("localhost");
        }

        url.host().is_some_and(|host| {
            is_nearby(&host)
                || hosts
                    .into_iter()
                    .filter_map(|host| Url::parse(&format!("http://{}", host.trim())).ok())
                    .any(|own| own.host() == Some(host.clone()))
        })
    }
}

/// Whether `host` is this machine or on its network.
fn is_nearby(host: &Host<&str>) -> bool {
    const fn nearby_v4(ip: Ipv4Addr) -> bool {
        ip.is_loopback() || ip.is_private() || ip.is_link_local()
    }

    fn nearby_v6(ip: Ipv6Addr) -> bool {
        ip.to_ipv4_mapped().map_or_else(
            || ip.is_loopback() || ip.is_unique_local() || ip.is_unicast_link_local(),
            nearby_v4,
        )
    }

    match host {
        Host::Ipv4(ip) => nearby_v4(*ip),
        Host::Ipv6(ip) => nearby_v6(*ip),
        Host::Domain(name) => {
            let name = name.trim_end_matches('.');
            name.rsplit_once('.').is_none_or(|(rest, last)| {
                matches!(last, "localhost" | "local" | "lan" | "internal")
                    || last == "arpa" && (rest.rsplit('.').next() == Some("home"))
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use actix_web::{App, HttpResponse, http::StatusCode, test as actix_test, web};

    use super::*;

    #[test]
    fn pages_from_the_server_its_network_and_the_apps_are_allowed() {
        let origins = AllowedOrigins::default();

        for origin in [
            "tauri://localhost",
            "http://tauri.localhost",
            "http://localhost:3000",
            "http://127.0.0.1:8016",
            "http://192.168.1.20:8016",
            "http://[::1]:8016",
            "http://[fe80::1]",
            "http://[fd00::1]:8016",
            "http://nas:8016",
            "http://nas.local",
            "https://music.home.arpa",
            "https://app.moosicbox.com",
            "https://music.example.com:8443",
        ] {
            assert!(
                origins.allows_origin(origin, ["music.example.com:8001"]),
                "{origin}"
            );
        }
        for origin in [
            "null",
            "",
            "https://example.com",
            "https://music.example.com.evil.example",
            "https://localhost.evil.example",
            "https://192.168.1.20.evil.example",
            "http://8.8.8.8",
            "http://[2001:db8::1]",
            "http://[::ffff:8.8.8.8]",
            "http://app.moosicbox.com",
            "http://evil.arpa",
            "chrome-extension://abcdef",
            "file://",
        ] {
            assert!(
                !origins.allows_origin(origin, ["music.example.com:8001"]),
                "{origin}"
            );
        }
    }

    #[test]
    fn more_origins_can_be_allowed() {
        let origins = AllowedOrigins::parse(" https://a.example/, https://B.example:444 ,");
        assert!(origins.allows_origin("https://a.example", []));
        assert!(origins.allows_origin("https://b.example:444", []));
        assert!(!origins.allows_origin("https://b.example", []));
        assert!(!AllowedOrigins::parse("").allows_origin("https://a.example", []));
        assert!(AllowedOrigins::parse("*").allows_origin("https://a.example", []));
    }

    #[actix_web::test]
    async fn a_page_from_elsewhere_reaches_nothing() {
        let app = actix_test::init_service(
            App::new()
                .wrap(middleware(AllowedOrigins::default()))
                .route("/tunnel", web::post().to(HttpResponse::Ok)),
        )
        .await;
        let status = async |origin: Option<&str>| {
            let request = actix_test::TestRequest::post()
                .uri("/tunnel")
                .insert_header(("host", "music.example.com"));
            let request = match origin {
                Some(origin) => request.insert_header(("origin", origin.to_string())),
                None => request,
            };
            actix_test::call_service(&app, request.to_request())
                .await
                .status()
        };

        assert_eq!(
            status(Some("https://evil.example")).await,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            status(Some("https://music.example.com")).await,
            StatusCode::OK
        );
        assert_eq!(status(Some("tauri://localhost")).await, StatusCode::OK);
        assert_eq!(status(None).await, StatusCode::OK);
    }
}
