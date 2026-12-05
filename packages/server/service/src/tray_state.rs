//! What the tray icon shows and does, kept apart from the platform tray code so it can be
//! tested.
//!
//! The platform code feeds [`TrayInput`]s into [`TrayState::update`] and carries out the
//! [`TrayEffect`]s it returns.

/// The server's state as shown in the tray menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerStatus {
    /// The server is starting up.
    Starting,
    /// The server is accepting connections.
    Running,
    /// The server is shutting down.
    Stopping,
}

impl ServerStatus {
    /// The status line shown in the tray menu.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Starting => "Server starting",
            Self::Running => "Server running",
            Self::Stopping => "Server stopping",
        }
    }
}

/// A tray menu entry the user can choose.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuAction {
    /// Open the server's pages in a browser.
    OpenInBrowser,
    /// Turn starting at login on or off.
    ToggleStartAtLogin,
    /// Stop the server and quit.
    Quit,
}

impl MenuAction {
    /// The menu item id for this action.
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::OpenInBrowser => "open-in-browser",
            Self::ToggleStartAtLogin => "start-at-login",
            Self::Quit => "quit",
        }
    }

    /// The action for a menu item id.
    #[must_use]
    pub fn from_id(id: &str) -> Option<Self> {
        [Self::OpenInBrowser, Self::ToggleStartAtLogin, Self::Quit]
            .into_iter()
            .find(|x| x.id() == id)
    }
}

/// Something that happened, fed into [`TrayState::update`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrayInput {
    /// The user chose a menu entry.
    Menu(MenuAction),
    /// The server's status changed.
    Status(ServerStatus),
    /// The server stopped, with the error it stopped with, if any.
    ServerExited {
        /// Why the server stopped, if it failed.
        error: Option<String>,
    },
}

/// Something the platform tray code should do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrayEffect {
    /// Show this status line and tooltip.
    ShowStatus(ServerStatus),
    /// Open this URL in the default browser.
    OpenUrl(String),
    /// Register or unregister starting at login.
    SetStartAtLogin(bool),
    /// Ask the server to stop.
    StopServer,
    /// Leave the event loop and exit with this code.
    Exit(i32),
}

/// The tray's state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrayState {
    status: ServerStatus,
    browser_url: Option<String>,
    start_at_login: Option<bool>,
}

impl TrayState {
    /// Creates the state for a server that is starting.
    ///
    /// `browser_url` is what "Open in browser" opens; without one the entry is hidden.
    /// `start_at_login` is whether the server is registered to start at login, or `None` to
    /// hide that entry.
    #[must_use]
    pub const fn new(browser_url: Option<String>, start_at_login: Option<bool>) -> Self {
        Self {
            status: ServerStatus::Starting,
            browser_url,
            start_at_login,
        }
    }

    /// The server's current status.
    #[must_use]
    pub const fn status(&self) -> ServerStatus {
        self.status
    }

    /// The URL "Open in browser" opens, if there is one.
    #[must_use]
    pub fn browser_url(&self) -> Option<&str> {
        self.browser_url.as_deref()
    }

    /// Whether the server is registered to start at login, if that entry is shown.
    #[must_use]
    pub const fn start_at_login(&self) -> Option<bool> {
        self.start_at_login
    }

    /// The tray icon's tooltip.
    #[must_use]
    pub fn tooltip(&self) -> String {
        format!("MoosicBox: {}", self.status.label().to_ascii_lowercase())
    }

    /// Records whether starting at login is now registered, after a
    /// [`TrayEffect::SetStartAtLogin`] was carried out or failed.
    pub const fn set_start_at_login(&mut self, enabled: bool) {
        if self.start_at_login.is_some() {
            self.start_at_login = Some(enabled);
        }
    }

    /// Applies `input` and returns what the platform code should do about it.
    pub fn update(&mut self, input: TrayInput) -> Vec<TrayEffect> {
        match input {
            TrayInput::Menu(MenuAction::OpenInBrowser) => self
                .browser_url
                .clone()
                .map(TrayEffect::OpenUrl)
                .into_iter()
                .collect(),
            TrayInput::Menu(MenuAction::ToggleStartAtLogin) => self
                .start_at_login
                .map(|enabled| TrayEffect::SetStartAtLogin(!enabled))
                .into_iter()
                .collect(),
            TrayInput::Menu(MenuAction::Quit) => {
                if self.status == ServerStatus::Stopping {
                    return vec![];
                }
                self.status = ServerStatus::Stopping;
                vec![
                    TrayEffect::ShowStatus(ServerStatus::Stopping),
                    TrayEffect::StopServer,
                ]
            }
            TrayInput::Status(status) => {
                if self.status == ServerStatus::Stopping || self.status == status {
                    return vec![];
                }
                self.status = status;
                vec![TrayEffect::ShowStatus(status)]
            }
            TrayInput::ServerExited { error } => {
                vec![TrayEffect::Exit(i32::from(error.is_some()))]
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    fn state() -> TrayState {
        TrayState::new(
            Some("http://localhost:8000/openapi/swagger-ui/".to_string()),
            Some(false),
        )
    }

    #[test]
    fn menu_ids_round_trip() {
        for action in [
            MenuAction::OpenInBrowser,
            MenuAction::ToggleStartAtLogin,
            MenuAction::Quit,
        ] {
            assert_eq!(MenuAction::from_id(action.id()), Some(action));
        }
        assert_eq!(MenuAction::from_id("nope"), None);
    }

    #[test]
    fn shows_the_server_running_once_it_starts() {
        let mut state = state();
        assert_eq!(state.tooltip(), "MoosicBox: server starting");
        assert_eq!(
            state.update(TrayInput::Status(ServerStatus::Running)),
            vec![TrayEffect::ShowStatus(ServerStatus::Running)]
        );
        assert_eq!(state.tooltip(), "MoosicBox: server running");
        assert_eq!(
            state.update(TrayInput::Status(ServerStatus::Running)),
            vec![]
        );
    }

    #[test]
    fn opens_the_browser_url() {
        assert_eq!(
            state().update(TrayInput::Menu(MenuAction::OpenInBrowser)),
            vec![TrayEffect::OpenUrl(
                "http://localhost:8000/openapi/swagger-ui/".to_string()
            )]
        );
        assert_eq!(
            TrayState::new(None, None).update(TrayInput::Menu(MenuAction::OpenInBrowser)),
            vec![]
        );
    }

    #[test]
    fn toggles_start_at_login() {
        let mut state = state();
        assert_eq!(
            state.update(TrayInput::Menu(MenuAction::ToggleStartAtLogin)),
            vec![TrayEffect::SetStartAtLogin(true)]
        );
        state.set_start_at_login(true);
        assert_eq!(state.start_at_login(), Some(true));
        assert_eq!(
            state.update(TrayInput::Menu(MenuAction::ToggleStartAtLogin)),
            vec![TrayEffect::SetStartAtLogin(false)]
        );
    }

    #[test]
    fn start_at_login_stays_hidden_when_unsupported() {
        let mut state = TrayState::new(None, None);
        assert_eq!(
            state.update(TrayInput::Menu(MenuAction::ToggleStartAtLogin)),
            vec![]
        );
        state.set_start_at_login(true);
        assert_eq!(state.start_at_login(), None);
    }

    #[test]
    fn quit_stops_the_server_once() {
        let mut state = state();
        state.update(TrayInput::Status(ServerStatus::Running));
        assert_eq!(
            state.update(TrayInput::Menu(MenuAction::Quit)),
            vec![
                TrayEffect::ShowStatus(ServerStatus::Stopping),
                TrayEffect::StopServer
            ]
        );
        assert_eq!(state.update(TrayInput::Menu(MenuAction::Quit)), vec![]);
        assert_eq!(
            state.update(TrayInput::Status(ServerStatus::Running)),
            vec![]
        );
        assert_eq!(state.status(), ServerStatus::Stopping);
    }

    #[test]
    fn exits_when_the_server_stops() {
        assert_eq!(
            state().update(TrayInput::ServerExited { error: None }),
            vec![TrayEffect::Exit(0)]
        );
        assert_eq!(
            state().update(TrayInput::ServerExited {
                error: Some("address in use".to_string())
            }),
            vec![TrayEffect::Exit(1)]
        );
    }
}
