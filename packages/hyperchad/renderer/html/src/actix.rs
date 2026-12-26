//! Actix Web framework integration for HTML rendering.
//!
//! This module provides integration with the Actix Web framework, enabling HTML
//! rendering within Actix web applications. It converts `HyperChad` routers to
//! Actix-compatible handlers that process HTTP requests and generate HTML responses.
//!
//! # Features
//!
//! * Request processing with user agent detection
//! * HTML response generation with Actix Web integration
//! * Support for static assets and CSS
//! * Server-sent events support (with `sse` feature)

use std::{
    collections::BTreeMap,
    str::FromStr as _,
    sync::{Arc, LazyLock},
};

use actix_web::HttpResponse;
use async_trait::async_trait;
use bytes::Bytes;
use flume::Receiver;
use hyperchad_renderer::{Color, Content, HtmlTagRenderer, RendererEvent};
use hyperchad_renderer_html_actix::actix_web::{
    error::{ErrorInternalServerError, ErrorNotFound},
    http::header::USER_AGENT,
};
use hyperchad_router::{ClientInfo, ClientOs, NavigateError, RequestInfo, RouteRequest, Router};
use hyperchad_transformer::ResponsiveTrigger;
use switchy::http::models::Method;
use uaparser::{Parser as _, UserAgentParser};

use crate::{
    HtmlApp, HtmlRenderer,
    html::{container_element_to_html, container_to_html},
};

pub use hyperchad_renderer_html_actix::*;

/// Converts a hyperchad router to an Actix-compatible HTML renderer.
///
/// Creates an HTML renderer configured for Actix Web with the provided tag renderer
/// and router configuration.
#[must_use]
pub fn router_to_actix<T: HtmlTagRenderer + Clone + Send + Sync + 'static>(
    tag_renderer: T,
    value: hyperchad_router::Router,
) -> HtmlRenderer<
    hyperchad_renderer_html_actix::ActixApp<PreparedRequest, HtmlActixResponseProcessor<T>>,
> {
    let (publisher, event_rx) = crate::extend::HtmlRendererEventPub::new();
    let subscription_publisher = publisher.clone();

    HtmlRenderer::new(
        hyperchad_renderer_html_actix::ActixApp::new(
            HtmlActixResponseProcessor::new(tag_renderer, value),
            event_rx,
        )
        .with_renderer_event_rx_factory(move || subscription_publisher.subscribe()),
    )
    .with_html_renderer_event_pub(publisher)
}

/// Actix response processor for HTML rendering.
///
/// Processes Actix Web requests and generates HTML responses using the
/// configured router and tag renderer.
#[derive(Clone)]
pub struct HtmlActixResponseProcessor<T: HtmlTagRenderer + Clone> {
    /// The hyperchad router for handling navigation.
    pub router: Router,
    /// The HTML tag renderer.
    pub tag_renderer: T,
    /// Background color for the page.
    pub background: Option<Color>,
    /// Page title.
    pub title: Option<String>,
    /// Page description.
    pub description: Option<String>,
    /// Viewport meta tag content.
    pub viewport: Option<String>,
    /// CSS URLs from CDN.
    pub css_urls: Vec<String>,
    /// CSS paths for static assets.
    pub css_paths: Vec<String>,
    /// Inline CSS content.
    pub inline_css: Vec<String>,
    /// CSRF token exposed in renderer-owned full-page HTML metadata.
    pub csrf_token: Option<String>,
    /// Browser cookie synchronized with the rendered CSRF token on full-page responses.
    pub csrf_cookie_name: Option<String>,
    /// Whether the synchronized CSRF cookie requires HTTPS.
    pub csrf_cookie_secure: bool,
}

impl<T: HtmlTagRenderer + Clone> HtmlActixResponseProcessor<T> {
    /// Creates a new Actix response processor.
    #[must_use]
    pub const fn new(tag_renderer: T, router: Router) -> Self {
        Self {
            router,
            tag_renderer,
            background: None,
            title: None,
            description: None,
            viewport: None,
            css_urls: vec![],
            css_paths: vec![],
            inline_css: vec![],
            csrf_token: None,
            csrf_cookie_name: None,
            csrf_cookie_secure: true,
        }
    }

    /// Sets the CSRF token rendered into full-page HTML metadata.
    pub fn set_csrf_token(&mut self, csrf_token: impl Into<String>) {
        self.csrf_token = Some(csrf_token.into());
    }

    /// Sets the browser cookie synchronized with the rendered CSRF token.
    pub fn set_csrf_cookie(&mut self, csrf_cookie_name: impl Into<String>, secure: bool) {
        self.csrf_cookie_name = Some(csrf_cookie_name.into());
        self.csrf_cookie_secure = secure;
    }
}

/// Runtime controls specific to the HTML/Actix adapter.
pub trait HtmlActixRuntime {
    /// Sets the CSRF token rendered into full-page HTML metadata.
    fn set_html_csrf_token(&mut self, csrf_token: impl Into<String>);

    /// Sets the browser cookie synchronized with the rendered CSRF token.
    fn set_html_csrf_cookie(&mut self, csrf_cookie_name: impl Into<String>, secure: bool);
}

impl<T: HtmlTagRenderer + Clone + Send + Sync> HtmlActixRuntime
    for ActixApp<PreparedRequest, HtmlActixResponseProcessor<T>>
{
    fn set_html_csrf_token(&mut self, csrf_token: impl Into<String>) {
        self.processor.set_csrf_token(csrf_token);
    }

    fn set_html_csrf_cookie(&mut self, csrf_cookie_name: impl Into<String>, secure: bool) {
        self.processor.set_csrf_cookie(csrf_cookie_name, secure);
    }
}

impl<T: HtmlTagRenderer + Clone + Send + Sync> HtmlApp
    for ActixApp<PreparedRequest, HtmlActixResponseProcessor<T>>
{
    fn tag_renderer(&self) -> &dyn HtmlTagRenderer {
        &self.processor.tag_renderer
    }

    fn with_responsive_trigger(mut self, name: String, trigger: ResponsiveTrigger) -> Self {
        self.processor
            .tag_renderer
            .add_responsive_trigger(name, trigger);
        self
    }

    fn add_responsive_trigger(&mut self, name: String, trigger: ResponsiveTrigger) {
        self.processor
            .tag_renderer
            .add_responsive_trigger(name, trigger);
    }

    fn set_element_defaults(&mut self, defaults: hyperchad_renderer::ElementDefaults) {
        self.processor.tag_renderer.set_element_defaults(defaults);
    }

    fn set_initial_ui_state(&mut self, key: String, value: String) {
        self.processor.tag_renderer.set_initial_ui_state(key, value);
    }

    fn with_viewport(mut self, viewport: Option<String>) -> Self {
        self.processor.viewport = viewport;
        self
    }

    fn set_viewport(&mut self, viewport: Option<String>) {
        self.processor.viewport = viewport;
    }

    fn with_title(mut self, title: Option<String>) -> Self {
        self.processor.title = title;
        self
    }

    fn set_title(&mut self, title: Option<String>) {
        self.processor.title = title;
    }

    fn with_description(mut self, description: Option<String>) -> Self {
        self.processor.description = description;
        self
    }

    fn set_description(&mut self, description: Option<String>) {
        self.processor.description = description;
    }

    fn with_background(mut self, background: Option<Color>) -> Self {
        self.processor.background = background;
        self
    }

    fn set_background(&mut self, background: Option<Color>) {
        self.processor.background = background;
    }

    fn with_html_renderer_event_rx(mut self, rx: Receiver<RendererEvent>) -> Self {
        self.renderer_event_rx = Some(rx);
        self.renderer_event_rx_factory = None;
        self
    }

    fn set_html_renderer_event_rx(&mut self, rx: Receiver<RendererEvent>) {
        self.renderer_event_rx = Some(rx);
        self.renderer_event_rx_factory = None;
    }

    #[cfg(feature = "assets")]
    fn with_static_asset_routes(
        mut self,
        paths: impl Into<Vec<hyperchad_renderer::assets::StaticAssetRoute>>,
    ) -> Self {
        self.static_asset_routes = paths.into();
        self
    }

    #[cfg(feature = "assets")]
    fn static_asset_routes(
        &self,
    ) -> impl Iterator<Item = &hyperchad_renderer::assets::StaticAssetRoute> {
        self.static_asset_routes.iter()
    }

    #[cfg(feature = "assets")]
    fn with_asset_not_found_behavior(
        mut self,
        behavior: hyperchad_renderer::assets::AssetNotFoundBehavior,
    ) -> Self {
        self.asset_not_found_behavior = behavior;
        self
    }

    #[cfg(feature = "assets")]
    fn set_asset_not_found_behavior(
        &mut self,
        behavior: hyperchad_renderer::assets::AssetNotFoundBehavior,
    ) {
        self.asset_not_found_behavior = behavior;
    }

    fn with_css_url(mut self, url: impl Into<String>) -> Self {
        self.processor.css_urls.push(url.into());
        self
    }

    fn add_css_url(&mut self, url: impl Into<String>) {
        self.processor.css_urls.push(url.into());
    }

    fn with_css_path(mut self, path: impl Into<String>) -> Self {
        self.processor.css_paths.push(path.into());
        self
    }

    fn add_css_path(&mut self, path: impl Into<String>) {
        self.processor.css_paths.push(path.into());
    }

    fn with_inline_css(mut self, css: impl Into<String>) -> Self {
        self.processor.inline_css.push(css.into());
        self
    }

    fn add_inline_css(&mut self, css: impl Into<String>) {
        self.processor.inline_css.push(css.into());
    }

    fn css_urls(&self) -> &[String] {
        &self.processor.css_urls
    }

    fn css_paths(&self) -> &[String] {
        &self.processor.css_paths
    }

    fn inline_css_blocks(&self) -> &[String] {
        &self.processor.inline_css
    }
}

fn response_cookie(
    cookie: hyperchad_renderer::ResponseCookie,
) -> actix_web::cookie::Cookie<'static> {
    let same_site = match cookie.same_site {
        hyperchad_renderer::SameSite::Strict => actix_web::cookie::SameSite::Strict,
        hyperchad_renderer::SameSite::Lax => actix_web::cookie::SameSite::Lax,
        hyperchad_renderer::SameSite::None => actix_web::cookie::SameSite::None,
    };
    let mut builder = actix_web::cookie::Cookie::build(cookie.name, cookie.value)
        .path(cookie.path)
        .http_only(cookie.http_only)
        .secure(cookie.secure)
        .same_site(same_site);
    if let Some(max_age_seconds) = cookie.max_age_seconds {
        builder = builder.max_age(actix_web::cookie::time::Duration::seconds(max_age_seconds));
    }
    builder.finish()
}

/// Prepared request for Actix processing.
///
/// Contains the parsed route request and flags indicating the request type.
#[derive(Clone)]
pub struct PreparedRequest {
    full: bool,
    req: RouteRequest,
}

/// Asking for an unknown path again won't help, unlike for a route that failed,
/// which a client reads from the status
fn navigate_error(error: NavigateError) -> actix_web::Error {
    match error {
        NavigateError::InvalidPath => ErrorNotFound(error),
        NavigateError::Handler(_) | NavigateError::Sender => ErrorInternalServerError(error),
    }
}

#[async_trait]
impl<T: HtmlTagRenderer + Clone + Send + Sync>
    hyperchad_renderer_html_actix::ActixResponseProcessor<PreparedRequest>
    for HtmlActixResponseProcessor<T>
{
    fn event_scope(&self, data: &PreparedRequest) -> Option<String> {
        data.req.query.get("hyperchad-event-scope").cloned()
    }

    fn prepare_request(
        &self,
        req: actix_web::HttpRequest,
        body: Option<Arc<Bytes>>,
    ) -> Result<PreparedRequest, actix_web::Error> {
        static UA_PARSER: LazyLock<UserAgentParser> = LazyLock::new(|| {
            UserAgentParser::from_bytes(include_bytes!("../ua-regexes.yaml"))
                .expect("Parser creation failed")
        });

        let query = qstring::QString::from(req.query_string())
            .into_iter()
            .collect();

        let headers = req
            .headers()
            .iter()
            .map(|(name, value)| {
                (
                    name.to_string(),
                    value.to_str().unwrap_or_default().to_string(),
                )
            })
            .collect();

        let cookies = req
            .cookies()
            .inspect_err(|e| {
                log::error!("Failed to get cookies: {e:?}");
            })
            .map_or_default(|x| {
                x.iter()
                    .map(|cookie| (cookie.name().to_string(), cookie.value().to_string()))
                    .collect()
            });

        let path = req.path().to_string();

        let os_name =
            if let Some(Ok(user_agent)) = req.headers().get(USER_AGENT).map(|x| x.to_str()) {
                let os = UA_PARSER.parse_os(user_agent);

                os.family.to_string()
            } else {
                "unknown".to_string()
            };

        Ok(PreparedRequest {
            full: req.path() != "/$sse" && req.headers().get("hx-request").is_none(),
            req: RouteRequest {
                path,
                method: Method::from_str(req.method().as_str())
                    .map_err(ErrorInternalServerError)?,
                query,
                headers,
                cookies,
                body,
                info: RequestInfo {
                    client: Arc::new(ClientInfo {
                        os: ClientOs { name: os_name },
                    }),
                },
            },
        })
    }

    async fn to_response(&self, req: PreparedRequest) -> Result<HttpResponse, actix_web::Error> {
        let content = self
            .router
            .navigate(req.req.clone())
            .await
            .map_err(navigate_error)?;

        match content {
            Some(content) => {
                let response_metadata = match &content {
                    hyperchad_renderer::Content::View(view) => view.response.clone(),
                    hyperchad_renderer::Content::Raw { .. } => {
                        hyperchad_renderer::ResponseMetadata::default()
                    }
                    #[cfg(feature = "json")]
                    hyperchad_renderer::Content::Json(_) => {
                        hyperchad_renderer::ResponseMetadata::default()
                    }
                };
                let has_fragments = matches!(&content, hyperchad_renderer::Content::View(v) if !v.fragments.is_empty());
                let title = if let hyperchad_renderer::Content::View(view) = &content {
                    view.title.clone()
                } else {
                    None
                };
                let delete_selectors = if let hyperchad_renderer::Content::View(v) = &content {
                    if v.delete_selectors.is_empty() {
                        None
                    } else {
                        serde_json::to_string(
                            &v.delete_selectors
                                .iter()
                                .map(ToString::to_string)
                                .collect::<Vec<_>>(),
                        )
                        .ok()
                    }
                } else {
                    None
                };

                let full = req.full;
                // A native client can't read the page's CSRF meta tags, so it is
                // told which cookie to echo in its shared-state requests.
                #[cfg(feature = "native-views")]
                let native = hyperchad_renderer::accepts_native_view(&req.req.headers);
                #[cfg(feature = "native-views")]
                let native_csrf_cookie = native.then(|| self.csrf_cookie_name.clone()).flatten();
                // Breakpoints are the app's, not any one view's: a native client
                // gets them with every view so its layout matches the web's.
                #[cfg(feature = "native-views")]
                let native_triggers = native
                    .then(|| serde_json::to_string(&self.tag_renderer.responsive_triggers()).ok())
                    .flatten();
                let (body, content_type) = self.to_body(content, req).await?;

                let navigation = response_metadata.navigation.clone();
                let mut response = if full && navigation.is_some() {
                    HttpResponse::SeeOther()
                } else {
                    HttpResponse::Ok()
                };
                response.content_type(content_type.as_str());

                if full
                    && let (Some(csrf_cookie_name), Some(csrf_token)) =
                        (&self.csrf_cookie_name, &self.csrf_token)
                {
                    let mut cookie = hyperchad_renderer::ResponseCookie::secure(
                        csrf_cookie_name.clone(),
                        csrf_token.clone(),
                    );
                    cookie.http_only = false;
                    cookie.secure = self.csrf_cookie_secure;
                    response.cookie(response_cookie(cookie));
                }
                if has_fragments {
                    response.append_header(("X-HyperChad-Fragments", "true"));
                }
                #[cfg(feature = "native-views")]
                if let Some(name) = native_csrf_cookie {
                    response.append_header((hyperchad_renderer::NATIVE_CSRF_COOKIE_HEADER, name));
                }
                #[cfg(feature = "native-views")]
                if let Some(triggers) = native_triggers {
                    response.append_header((hyperchad_renderer::NATIVE_TRIGGERS_HEADER, triggers));
                }
                if let Some(title) = title {
                    response
                        .append_header((crate::TITLE_HEADER, crate::encode_title_header(&title)));
                }
                if let Some(selectors) = delete_selectors {
                    response.append_header(("X-HyperChad-Delete-Selectors", selectors));
                }
                for cookie in response_metadata.cookies {
                    response.cookie(response_cookie(cookie));
                }
                if let Some(navigation) = navigation {
                    if full {
                        response.append_header(("Location", navigation.location()));
                    } else {
                        response.append_header(("HX-Redirect", navigation.location()));
                    }
                }

                Ok(response.body(body))
            }
            None => Ok(HttpResponse::NoContent().finish()),
        }
    }

    async fn to_body(
        &self,
        content: Content,
        req: PreparedRequest,
    ) -> Result<(Bytes, String), actix_web::Error> {
        let mut headers = BTreeMap::new();
        if let Some(csrf_token) = self.csrf_token.as_ref() {
            headers.insert(
                "hyperchad-shared-state-csrf".to_string(),
                csrf_token.clone(),
            );
        }
        if let Some(csrf_cookie_name) = self.csrf_cookie_name.as_ref() {
            headers.insert(
                "hyperchad-shared-state-csrf-cookie".to_string(),
                csrf_cookie_name.clone(),
            );
        }

        Ok(match content {
            #[cfg(feature = "native-views")]
            hyperchad_renderer::Content::View(view)
                if hyperchad_renderer::accepts_native_view(&req.req.headers) =>
            {
                let body = serde_json::to_vec(&*view).map_err(ErrorInternalServerError)?;
                (
                    Bytes::from(body),
                    hyperchad_renderer::NATIVE_VIEW_MEDIA_TYPE.to_string(),
                )
            }
            hyperchad_renderer::Content::View(view) => {
                let mut parts = Vec::new();

                // Render primary content
                if let Some(primary) = &view.primary {
                    let html = container_element_to_html(primary, &self.tag_renderer)
                        .map_err(ErrorInternalServerError)?;

                    let html = if req.full {
                        self.tag_renderer.root_html(
                            &headers,
                            primary,
                            html,
                            self.viewport.as_deref(),
                            self.background,
                            view.title.as_deref().or(self.title.as_deref()),
                            self.description.as_deref(),
                            &self.css_urls,
                            &self.css_paths,
                            &self.inline_css,
                        )
                    } else {
                        self.tag_renderer.partial_html(
                            &headers,
                            primary,
                            html,
                            self.viewport.as_deref(),
                            self.background,
                        )
                    };

                    parts.push(html);
                }

                // Render fragments
                for fragment in &view.fragments {
                    parts.push(format!(
                        "\n<!--hyperchad-fragment-->\n{}\n",
                        fragment.selector
                    ));

                    let (body, _content_type) =
                        self.to_fragment_body(fragment, req.clone()).await?;
                    let html = std::str::from_utf8(&body).map_err(ErrorInternalServerError)?;

                    parts.push(html.to_owned());
                    parts.push("\n".to_string());
                }

                let body = parts.join("");
                let content_type = "text/html; charset=utf-8".to_string();

                (Bytes::from(body), content_type)
            }
            #[cfg(feature = "json")]
            hyperchad_renderer::Content::Json(x) => {
                let content = serde_json::to_string(&x)
                    .map_err(ErrorInternalServerError)?
                    .as_bytes()
                    .to_vec()
                    .into();

                let content_type = "application/json".to_string();

                (content, content_type)
            }
            hyperchad_renderer::Content::Raw { data, content_type } => (data, content_type),
        })
    }

    async fn to_fragment_body(
        &self,
        fragment: &hyperchad_renderer::ReplaceContainer,
        _req: PreparedRequest,
    ) -> Result<(Bytes, String), actix_web::Error> {
        static HEADERS: LazyLock<BTreeMap<String, String>> = LazyLock::new(BTreeMap::new);

        let html = container_to_html(&fragment.container, &self.tag_renderer)
            .map_err(ErrorInternalServerError)?;

        let html = self.tag_renderer.partial_html(
            &HEADERS,
            &fragment.container,
            html,
            self.viewport.as_deref(),
            self.background,
        );

        Ok((Bytes::from(html), "text/html; charset=utf-8".to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::DefaultHtmlTagRenderer;
    use hyperchad_renderer::View;
    use hyperchad_router::{RequestInfo, RouteRequest};
    use hyperchad_transformer::{Element, HeaderSize};

    #[test_log::test(switchy_async::test)]
    async fn full_page_response_synchronizes_csrf_cookie() {
        let router = Router::new().with_route("/", |_req| async { "CSRF test" });
        let mut processor =
            HtmlActixResponseProcessor::new(DefaultHtmlTagRenderer::default(), router);
        processor.set_csrf_token("new-token");
        processor.set_csrf_cookie("custom-csrf", true);

        let request = actix_web::test::TestRequest::get()
            .uri("/")
            .cookie(actix_web::cookie::Cookie::new("custom-csrf", "old-token"))
            .to_http_request();
        let prepared = hyperchad_renderer_html_actix::ActixResponseProcessor::prepare_request(
            &processor, request, None,
        )
        .expect("request should prepare");
        let response = hyperchad_renderer_html_actix::ActixResponseProcessor::to_response(
            &processor, prepared,
        )
        .await
        .expect("response should render");
        let set_cookie = response
            .headers()
            .get(actix_web::http::header::SET_COOKIE)
            .and_then(|value| value.to_str().ok())
            .expect("full page should synchronize the CSRF cookie");

        assert!(set_cookie.starts_with("custom-csrf=new-token;"));
        assert!(set_cookie.contains("Secure"));
        assert!(set_cookie.contains("SameSite=Strict"));
        assert!(!set_cookie.contains("HttpOnly"));
    }

    #[test_log::test(switchy_async::test)]
    async fn development_full_page_response_uses_non_secure_csrf_cookie() {
        let router = Router::new().with_route("/", |_req| async { "CSRF test" });
        let mut processor =
            HtmlActixResponseProcessor::new(DefaultHtmlTagRenderer::default(), router);
        processor.set_csrf_token("development-token");
        processor.set_csrf_cookie("custom-csrf", false);

        let request = actix_web::test::TestRequest::get()
            .uri("/")
            .to_http_request();
        let prepared = hyperchad_renderer_html_actix::ActixResponseProcessor::prepare_request(
            &processor, request, None,
        )
        .expect("request should prepare");
        let response = hyperchad_renderer_html_actix::ActixResponseProcessor::to_response(
            &processor, prepared,
        )
        .await
        .expect("response should render");
        let set_cookie = response
            .headers()
            .get(actix_web::http::header::SET_COOKIE)
            .and_then(|value| value.to_str().ok())
            .expect("full page should synchronize the CSRF cookie");

        assert!(set_cookie.starts_with("custom-csrf=development-token;"));
        assert!(!set_cookie.contains("Secure"));
    }

    #[allow(clippy::future_not_send)] // actix responses are not `Send`.
    async fn titled_response(
        title: Option<&'static str>,
        partial: bool,
    ) -> actix_web::HttpResponse {
        let router = Router::new().with_route("/", move |_req| async move {
            View {
                title: title.map(str::to_owned),
                ..View::from(hyperchad_transformer::Container::default())
            }
        });
        let mut processor =
            HtmlActixResponseProcessor::new(DefaultHtmlTagRenderer::default(), router);
        processor.title = Some("App".to_string());
        let mut request = actix_web::test::TestRequest::get().uri("/");
        if partial {
            request = request.insert_header(("hx-request", "true"));
        }
        let prepared = hyperchad_renderer_html_actix::ActixResponseProcessor::prepare_request(
            &processor,
            request.to_http_request(),
            None,
        )
        .expect("request should prepare");
        hyperchad_renderer_html_actix::ActixResponseProcessor::to_response(&processor, prepared)
            .await
            .expect("response should render")
    }

    #[allow(clippy::future_not_send)] // actix responses are not `Send`.
    async fn body(response: actix_web::HttpResponse) -> String {
        let bytes = actix_web::body::to_bytes(response.into_body())
            .await
            .expect("readable body");
        String::from_utf8(bytes.to_vec()).expect("UTF-8 body")
    }

    #[test_log::test(switchy_async::test)]
    async fn view_titles_name_full_pages_and_travel_with_partial_responses() {
        let full = titled_response(Some("Café – MoosicBox"), false).await;
        assert!(full.headers().get(crate::TITLE_HEADER).is_some());
        assert!(body(full).await.contains("<title>Café – MoosicBox</title>"));

        let partial = titled_response(Some("Café – MoosicBox"), true).await;
        assert_eq!(
            partial
                .headers()
                .get(crate::TITLE_HEADER)
                .and_then(|value| value.to_str().ok()),
            Some("Caf%C3%A9%20%E2%80%93%20MoosicBox")
        );

        // Without one, a full page keeps the app's title and a partial
        // response leaves the page's title alone.
        assert!(
            body(titled_response(None, false).await)
                .await
                .contains("<title>App</title>")
        );
        let untitled = titled_response(None, true).await;
        assert!(untitled.headers().get(crate::TITLE_HEADER).is_none());
    }

    #[test_log::test(switchy_async::test)]
    async fn an_unknown_path_is_not_found_and_a_failing_route_is_a_server_error() {
        let router = Router::new().with_route_result("/fails", |_req| async {
            Err::<Content, _>(
                Box::new(std::io::Error::other("failed")) as Box<dyn std::error::Error>
            )
        });
        let processor = HtmlActixResponseProcessor::new(DefaultHtmlTagRenderer::default(), router);

        for (path, status) in [("/unknown", 404), ("/fails", 500)] {
            let request = actix_web::test::TestRequest::get()
                .uri(path)
                .to_http_request();
            let prepared = hyperchad_renderer_html_actix::ActixResponseProcessor::prepare_request(
                &processor, request, None,
            )
            .expect("request should prepare");
            let error = hyperchad_renderer_html_actix::ActixResponseProcessor::to_response(
                &processor, prepared,
            )
            .await
            .expect_err("nothing answers the request");

            assert_eq!(
                error.as_response_error().status_code().as_u16(),
                status,
                "{path}"
            );
        }
    }

    #[test_log::test(switchy_async::test)]
    async fn partial_response_does_not_synchronize_csrf_cookie() {
        let router = Router::new().with_route("/", |_req| async { "CSRF test" });
        let mut processor =
            HtmlActixResponseProcessor::new(DefaultHtmlTagRenderer::default(), router);
        processor.set_csrf_token("new-token");
        processor.set_csrf_cookie("custom-csrf", true);

        let request = actix_web::test::TestRequest::get()
            .uri("/")
            .insert_header(("hx-request", "true"))
            .to_http_request();
        let prepared = hyperchad_renderer_html_actix::ActixResponseProcessor::prepare_request(
            &processor, request, None,
        )
        .expect("request should prepare");
        let response = hyperchad_renderer_html_actix::ActixResponseProcessor::to_response(
            &processor, prepared,
        )
        .await
        .expect("response should render");

        assert!(
            response
                .headers()
                .get(actix_web::http::header::SET_COOKIE)
                .is_none()
        );
    }

    #[test_log::test(switchy_async::test)]
    async fn test_to_fragment_body_renders_outer_element() {
        let processor =
            HtmlActixResponseProcessor::new(DefaultHtmlTagRenderer::default(), Router::new());
        let fragment = hyperchad_renderer::ReplaceContainer {
            selector: hyperchad_renderer::transformer::models::Selector::Id(
                "counter-value".to_string(),
            ),
            container: hyperchad_router::Container {
                element: Element::Heading {
                    size: HeaderSize::H2,
                },
                str_id: Some("counter-value".to_string()),
                children: vec![hyperchad_router::Container {
                    element: Element::Raw {
                        value: "2".to_string(),
                    },
                    ..Default::default()
                }],
                ..Default::default()
            },
        };

        let prepared = PreparedRequest {
            full: false,
            req: RouteRequest::from_path("/", RequestInfo::default()),
        };

        let (body, _content_type) =
            hyperchad_renderer_html_actix::ActixResponseProcessor::to_fragment_body(
                &processor, &fragment, prepared,
            )
            .await
            .expect("fragment body should render");
        let body = std::str::from_utf8(&body).expect("body should be utf8");

        assert!(body.contains("<h2"));
        assert!(body.contains("id=\"counter-value\""));
        assert!(body.contains(">2</h2>"));
    }

    #[test_log::test(switchy_async::test)]
    async fn test_to_body_fragments_include_outer_element() {
        let processor =
            HtmlActixResponseProcessor::new(DefaultHtmlTagRenderer::default(), Router::new());
        let view = View::builder()
            .with_fragment(hyperchad_router::Container {
                element: Element::Heading {
                    size: HeaderSize::H2,
                },
                str_id: Some("counter-value".to_string()),
                children: vec![hyperchad_router::Container {
                    element: Element::Raw {
                        value: "3".to_string(),
                    },
                    ..Default::default()
                }],
                ..Default::default()
            })
            .build();

        let prepared = PreparedRequest {
            full: false,
            req: RouteRequest::from_path("/", RequestInfo::default()),
        };

        let (body, _content_type) = hyperchad_renderer_html_actix::ActixResponseProcessor::to_body(
            &processor,
            Content::View(Box::new(view)),
            prepared,
        )
        .await
        .expect("body should render");
        let body = std::str::from_utf8(&body).expect("body should be utf8");

        assert!(body.contains("<!--hyperchad-fragment-->"));
        assert!(body.contains("#counter-value"));
        assert!(body.contains("<h2"));
        assert!(body.contains("id=\"counter-value\""));
        assert!(body.contains(">3</h2>"));
    }
}
