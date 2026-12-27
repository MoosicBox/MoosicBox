//! Showing only what this app's device may do on the server.
//!
//! Everything the app renders goes through here: what its routes answer
//! ([`limited`]), and what it sends to the page by itself ([`render`]).

use hyperchad::{
    renderer::{Content, Renderer, View},
    transformer::Container,
};
use moosicbox_app_native_ui::{APP_ID, rights as ui};
use moosicbox_auth_models::DeviceRights;

use crate::{RENDERER, ROUTER, navigation};

/// The URL of the setup page.
pub const SETUP_URL: &str = "/setup";

/// Takes what the device may not do out of `view`. Returns whether there's
/// anything left of it.
fn limit(view: &mut View) -> bool {
    let rights = ui::current();
    if rights == DeviceRights::Full {
        return true;
    }
    if let Some(primary) = &mut view.primary
        && !ui::limit(primary, rights)
    {
        // It's what replaces something on the page
        *primary = Container::default();
    }
    view.fragments
        .retain_mut(|fragment| ui::limit(&mut fragment.container, rights));
    view.primary.is_some() || !view.fragments.is_empty() || !view.delete_selectors.is_empty()
}

/// `content` without what the device may not do.
pub fn limited(mut content: Content) -> Content {
    if let Content::View(view) = &mut content {
        limit(view);
    }
    content
}

/// The page `view` at `url`, without what the device may not do.
pub fn page(url: &str, mut view: View) -> View {
    if let Some(title) = &view.title {
        navigation::record(url, title);
    }
    limit(&mut view);
    view
}

/// Shows `view`, without what the device may not do.
pub async fn render(
    renderer: &dyn Renderer,
    mut view: View,
) -> Result<(), Box<dyn std::error::Error + Send + 'static>> {
    if !limit(&mut view) {
        return Ok(());
    }
    renderer.render(view).await
}

/// Shows the current page again when what the device may do changed, or the
/// home page when it's no longer of use.
///
/// Setup stays as it is: signing in is a step of it.
pub async fn updated(rights: DeviceRights) {
    ui::set(rights);

    let (Some(router), Some(renderer)) = (ROUTER.get(), RENDERER.get()) else {
        return;
    };
    let Some(url) = navigation::current().filter(|url| url != SETUP_URL) else {
        return;
    };
    let url = if ui::may_open(&url) { &url } else { "/" };
    let page = match router.navigate(url).await {
        Ok(Some(Content::View(view))) => view.primary,
        Ok(_) => None,
        Err(e) => {
            log::error!("Failed to show {url} again: {e:?}");
            None
        }
    };
    // Browsers only take parts of a page that they didn't ask for
    let Some(root) = page.and_then(app_root) else {
        return;
    };
    let view = View::builder().with_fragment(root).build();
    if let Err(e) = renderer.render(view).await {
        log::error!("Failed to show {url} again: {e:?}");
    }
}

/// The root of the app in `page`.
fn app_root(page: Container) -> Option<Container> {
    if page.str_id.as_deref() == Some(APP_ID) {
        return Some(page);
    }
    page.children.into_iter().find_map(app_root)
}
