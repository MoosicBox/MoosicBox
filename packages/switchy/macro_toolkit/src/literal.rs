//! Literal text: escaping a string literal, and reading string and integer literal values.

/// `value` as a string literal, escaped as `proc_macro::Literal::string` escapes it.
#[must_use]
pub fn escape_string(value: &str) -> String {
    let mut repr = String::with_capacity(value.len() + 2);
    repr.push('"');
    let mut chars = value.chars();
    while let Some(ch) = chars.next() {
        if ch == '\0' {
            // `\0` followed by an octal digit would read as a different escape elsewhere.
            repr.push_str(
                if chars.as_str().starts_with(|next: char| next.is_digit(8)) {
                    r"\x00"
                } else {
                    r"\0"
                },
            );
        } else if ch == '\'' {
            repr.push(ch);
        } else {
            repr.extend(ch.escape_debug());
        }
    }
    repr.push('"');
    repr
}

/// The value of a string literal's source text (cooked or raw, any suffix ignored); `None`
/// for any other literal or a malformed escape.
#[must_use]
pub fn string_value(repr: &str) -> Option<String> {
    if let Some(raw) = repr.strip_prefix('r') {
        let hashes = raw.len() - raw.trim_start_matches('#').len();
        let body = raw[hashes..].strip_prefix('"')?;
        let end = body.rfind(&format!("\"{}", "#".repeat(hashes)))?;
        return Some(body[..end].to_owned());
    }
    let body = repr.strip_prefix('"')?;
    let end = body.rfind('"')?;
    unescape(&body[..end])
}

/// The value of a cooked string literal's contents.
fn unescape(body: &str) -> Option<String> {
    let mut out = String::with_capacity(body.len());
    let mut chars = body.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            // A `\r\n` line ending reads as `\n`.
            if ch == '\r' && chars.peek() == Some(&'\n') {
                continue;
            }
            out.push(ch);
            continue;
        }
        match chars.next()? {
            'n' => out.push('\n'),
            'r' => out.push('\r'),
            't' => out.push('\t'),
            '\\' => out.push('\\'),
            '0' => out.push('\0'),
            '\'' => out.push('\''),
            '"' => out.push('"'),
            'x' => {
                let digits: String = [chars.next()?, chars.next()?].iter().collect();
                out.push(char::from(u8::from_str_radix(&digits, 16).ok()?));
            }
            'u' => {
                if chars.next()? != '{' {
                    return None;
                }
                let mut digits = String::new();
                loop {
                    match chars.next()? {
                        '}' => break,
                        '_' => {}
                        digit => digits.push(digit),
                    }
                }
                out.push(char::from_u32(u32::from_str_radix(&digits, 16).ok()?)?);
            }
            // A line continuation skips the newline and the next line's leading whitespace.
            '\n' | '\r' => {
                while chars.peek().is_some_and(|next| next.is_whitespace()) {
                    chars.next();
                }
            }
            _ => return None,
        }
    }
    Some(out)
}

/// The value of an integer literal's source text in any base, underscores and suffix ignored.
#[must_use]
pub fn int_value(repr: &str) -> Option<u128> {
    let (radix, digits) = match repr.get(..2) {
        Some("0x") => (16, &repr[2..]),
        Some("0o") => (8, &repr[2..]),
        Some("0b") => (2, &repr[2..]),
        _ => (10, repr),
    };
    let end = digits
        .find(|ch: char| !(ch.is_digit(radix) || ch == '_'))
        .unwrap_or(digits.len());
    let (number, suffix) = digits.split_at(end);
    // A fractional part or exponent makes it a float.
    let float = suffix.starts_with('.') || (radix == 10 && suffix.starts_with(['e', 'E']));
    let number: String = number.chars().filter(|ch| *ch != '_').collect();
    if float || number.is_empty() {
        return None;
    }
    u128::from_str_radix(&number, radix).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_like_the_compiler() {
        assert_eq!(escape_string("a\"b\\c\n'"), r#""a\"b\\c\n'""#);
        assert_eq!(escape_string("\0x\u{0}1"), r#""\0x\x001""#);
        assert_eq!(escape_string("é"), "\"é\"");
    }

    #[test]
    fn reads_string_values() {
        assert_eq!(
            string_value(r#""a\n\x41\u{1F600}\"""#).unwrap(),
            "a\nA\u{1F600}\""
        );
        assert_eq!(string_value(r##"r#"a"b"#"##).unwrap(), "a\"b");
        assert_eq!(string_value(r#"r"x""#).unwrap(), "x");
        assert_eq!(string_value("\"a\\\n   b\"").unwrap(), "ab");
        assert_eq!(string_value("\"x\"suffix").unwrap(), "x");
        assert!(string_value("5").is_none());
        assert!(string_value("'c'").is_none());
    }

    #[test]
    fn reads_integer_values() {
        assert_eq!(int_value("5usize"), Some(5));
        assert_eq!(int_value("1_000"), Some(1000));
        assert_eq!(int_value("0x1F"), Some(31));
        assert_eq!(int_value("0b101u8"), Some(5));
        assert_eq!(int_value("1.5"), None);
        assert_eq!(int_value("1e3"), None);
    }
}
