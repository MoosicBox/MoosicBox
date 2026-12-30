//! Checks of the texts that go into playlists.

use crate::error::Error;

/// `value` for a quoted attribute, which has no way to escape anything.
pub fn quoted<'a>(what: &'static str, value: &'a str) -> Result<&'a str, Error> {
    if value.is_empty() || value.contains(|x: char| x == '"' || x.is_control()) {
        return Err(Error::InvalidText {
            what,
            value: value.to_string(),
        });
    }
    Ok(value)
}

/// `value` for a line of its own, where a `#` would start a tag or comment.
pub fn uri_line<'a>(what: &'static str, value: &'a str) -> Result<&'a str, Error> {
    if value.trim() != value
        || value.is_empty()
        || value.starts_with('#')
        || value.contains(char::is_control)
    {
        return Err(Error::InvalidText {
            what,
            value: value.to_string(),
        });
    }
    Ok(value)
}
