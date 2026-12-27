//! Which names a profile can have.

use switchy_unicode_normalization::to_nfkc_casefold;

/// The longest name a profile can have, in bytes.
///
/// It leaves room below the 255 bytes most file systems allow a folder's name.
pub const MAX_PROFILE_NAME_BYTES: usize = 128;

/// Why a profile can't have a name.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProfileNameError {
    /// The name is empty, or nothing in it can be seen.
    #[error("A profile needs a name")]
    Empty,
    /// The name is longer than [`MAX_PROFILE_NAME_BYTES`].
    #[error("A profile's name can't be longer than {MAX_PROFILE_NAME_BYTES} bytes")]
    TooLong,
    /// The name starts or ends with a space or a dot, which some systems drop.
    #[error("A profile's name can't start or end with a space or a dot")]
    Edge,
    /// The name has a path separator, a control character or another character
    /// that some systems don't allow in a folder's name.
    #[error("A profile's name can't contain {0:?}")]
    Character(char),
    /// Windows keeps the name for a device.
    #[error("The name '{0}' is reserved")]
    Reserved(String),
    /// Another profile has the name already, or one that differs only in case
    /// or in how its characters are encoded.
    #[error("There is a profile named '{0}' already")]
    Taken(String),
}

/// Checks that a new profile can be named `name` next to the `existing` ones.
///
/// A profile's name is also its folder's, so it has to be one that every
/// system allows, and one that no file system takes for an existing profile's.
///
/// # Errors
///
/// * Each [`ProfileNameError`] says which rule the name breaks
pub fn check_profile_name<'a>(
    name: &str,
    existing: impl IntoIterator<Item = &'a str>,
) -> Result<(), ProfileNameError> {
    let folded = to_nfkc_casefold(name);
    if folded.trim().is_empty() {
        return Err(ProfileNameError::Empty);
    }
    if name.len() > MAX_PROFILE_NAME_BYTES {
        return Err(ProfileNameError::TooLong);
    }
    if let Some(character) = name.chars().find(|x| {
        x.is_control() || matches!(x, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
    }) {
        return Err(ProfileNameError::Character(character));
    }
    let edge = |x: char| x == '.' || x.is_whitespace();
    if name.starts_with(edge) || name.ends_with(edge) {
        return Err(ProfileNameError::Edge);
    }
    if is_reserved(&folded) {
        return Err(ProfileNameError::Reserved(name.to_string()));
    }
    if let Some(taken) = existing.into_iter().find(|x| to_nfkc_casefold(x) == folded) {
        return Err(ProfileNameError::Taken(taken.to_string()));
    }
    Ok(())
}

/// Whether Windows takes the case-folded name `folded` for a device, which it
/// does with any extension too.
fn is_reserved(folded: &str) -> bool {
    let stem = folded.split('.').next().unwrap_or_default().trim_end();
    matches!(stem, "con" | "prn" | "aux" | "nul" | "conin$" | "conout$")
        || stem
            .strip_prefix("com")
            .or_else(|| stem.strip_prefix("lpt"))
            .is_some_and(|x| matches!(x.as_bytes(), [b'0'..=b'9']))
}

#[cfg(test)]
mod tests {
    use super::{
        ProfileNameError::{Character, Edge, Empty, Reserved, TooLong},
        *,
    };

    #[test_log::test]
    fn ordinary_names_are_fine() {
        for name in [
            "master",
            "Living Room",
            "v1.2",
            "Zoë",
            "日本語",
            "console",
            "com10",
            "it's (mine)",
            &"a".repeat(MAX_PROFILE_NAME_BYTES),
        ] {
            assert_eq!(check_profile_name(name, ["other"]), Ok(()), "{name:?}");
        }
    }

    #[test_log::test]
    fn names_that_are_no_folder_everywhere_are_refused() {
        let long = "é".repeat(MAX_PROFILE_NAME_BYTES / 2 + 1);
        for (name, error) in [
            ("", Empty),
            ("  ", Empty),
            ("\u{200b}", Empty),
            (long.as_str(), TooLong),
            (".", Edge),
            ("..", Edge),
            (".hidden", Edge),
            ("master.", Edge),
            (" master", Edge),
            ("master ", Edge),
            ("./master", Character('/')),
            ("../server", Character('/')),
            ("/etc", Character('/')),
            ("a\\b", Character('\\')),
            ("C:", Character(':')),
            ("a\0", Character('\0')),
            ("a\nb", Character('\n')),
            ("what?", Character('?')),
            ("NUL", Reserved("NUL".to_string())),
            ("con.txt", Reserved("con.txt".to_string())),
            ("Com1", Reserved("Com1".to_string())),
            ("LPT¹", Reserved("LPT¹".to_string())),
        ] {
            assert_eq!(check_profile_name(name, []), Err(error), "{name:?}");
        }
    }

    #[test_log::test]
    fn names_a_file_system_may_take_for_an_existing_one_are_taken() {
        for (existing, name) in [
            ("master", "master"),
            ("master", "Master"),
            ("Zoë", "ZOE\u{308}"),
            ("straße", "STRASSE"),
        ] {
            assert_eq!(
                check_profile_name(name, ["other", existing]),
                Err(ProfileNameError::Taken(existing.to_string())),
                "{name:?}"
            );
        }
    }
}
