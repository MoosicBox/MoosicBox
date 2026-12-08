//! Choosing a server profile when the server doesn't have the one the
//! connection uses.
//!
//! A profile is a separate music library on a server. A new standalone server
//! has none, so connecting to it asks to create one, or to use one of the
//! profiles it already has.

use hyperchad::template::{Containers, container};
use moosicbox_app_models::ConnectionStatus;

use crate::albums::encode_query_value;

/// DOM element ID for the profile prompt.
pub const PROFILE_PROMPT_ID: &str = "profile-prompt";

/// Renders a placeholder that replaces itself with the profile prompt for
/// the current connection, if one is needed.
///
/// Status changes also update the prompt wherever it's shown, so it appears
/// and goes away as the connection learns whether the profile exists.
#[must_use]
pub fn profile_prompt_loader() -> Containers {
    container! {
        div id=(PROFILE_PROMPT_ID) hx-get="/connection/profile" hx-trigger="load" {}
    }
}

/// Renders the profile prompt for the connection `status`.
///
/// When the server doesn't have the connection's profile, it offers to
/// create one, named after the missing profile by default, or to use one of
/// the profiles the server has. Otherwise it's empty.
#[must_use]
pub fn profile_prompt(status: &ConnectionStatus) -> Containers {
    let ConnectionStatus::ProfileMissing { profile, available } = status else {
        return container! { div id=(PROFILE_PROMPT_ID) {} };
    };

    container! {
        div
            id=(PROFILE_PROMPT_ID)
            gap=10
            padding=15
            margin-bottom=10
            border-radius=5
            background=#1a1a1a
            border="1, #c84"
        {
            h2 { "Choose a profile" }
            div color=#aaa {
                (format!(
                    "This server doesn't have a profile named \"{profile}\". A profile is a \
                     separate music library on the server."
                ))
            }
            @if !available.is_empty() {
                div color=#aaa { "Use one of its profiles:" }
                div direction=row gap=5 {
                    @for name in available {
                        button
                            type=button
                            hx-post={"/connection/profile?profile="(encode_query_value(name))}
                            border-radius=5
                            background=#26292b
                            border="1, #3a3d40"
                            padding-x=10
                            padding-y=5
                        {
                            (name)
                        }
                    }
                }
                div color=#aaa { "Or create a new one:" }
            }
            form hx-post="/connection/profile" direction=row gap=5 align-items=center {
                input type=text name="profile" value=(profile) placeholder="Profile name" flex=1;
                button
                    type=submit
                    border-radius=5
                    background=#fff
                    color=#000
                    padding-x=10
                    padding-y=5
                {
                    "Create profile"
                }
            }
            div direction=row {
                button type=button hx-post="/connection/reconnect" color=#8af {
                    "Check again"
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use hyperchad::transformer::Container;

    use super::*;

    fn render(status: &ConnectionStatus) -> Container {
        Container {
            children: profile_prompt(status),
            ..Container::default()
        }
    }

    #[test]
    fn prompt_is_empty_unless_the_profile_is_missing() {
        for status in [
            ConnectionStatus::Ready,
            ConnectionStatus::Connecting,
            ConnectionStatus::Unconfigured,
        ] {
            let root = render(&status);
            let prompt = root.find_element_by_str_id(PROFILE_PROMPT_ID).unwrap();
            assert_eq!(prompt.children.len(), 0);
        }
    }

    #[test]
    fn prompt_offers_to_create_the_missing_profile_and_use_existing_ones() {
        let root = render(&ConnectionStatus::ProfileMissing {
            profile: "master".to_string(),
            available: vec!["alice".to_string(), "bob jones".to_string()],
        });
        let prompt = root.find_element_by_str_id(PROFILE_PROMPT_ID).unwrap();
        let markup = format!("{prompt:?}");

        assert!(markup.contains("/connection/profile?profile=alice"));
        assert!(markup.contains(&format!(
            "/connection/profile?profile={}",
            encode_query_value("bob jones")
        )));
        assert!(markup.contains("Create profile"));
        assert!(markup.contains("master"));
    }
}
