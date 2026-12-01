//! Converts the regex crate's published test suite into switchy_regex's plain-text fixture.
//!
//! Each test becomes a block of lines (bytes outside printable ASCII, and `\`, as `\xNN`):
//!
//! ```text
//! test <file>/<name>
//! regex <pattern>            (one line per pattern)
//! haystack <bytes>
//! option <name> <value>      (only options that differ from the defaults)
//! match <start>..<end>[ <group>...]   (a group is `start..end` or `-`)
//! end
//! ```

use std::fmt::Write as _;
use std::path::Path;

use toml::Value;

pub fn run(testdata: &Path, out: &Path) {
    let mut files: Vec<_> = walk(testdata);
    files.sort();
    let mut text = String::from(
        "# The regex crate's test suite (regex 1.13.2 testdata/, MIT OR Apache-2.0), converted by\n\
         # switchy_regex's tools/regex-reference (`fixtures`). Do not edit.\n",
    );
    for path in files {
        let relative = path
            .strip_prefix(testdata)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        let doc: Value = toml::from_str(&std::fs::read_to_string(&path).unwrap())
            .unwrap_or_else(|e| panic!("{relative}: {e}"));
        let Some(tests) = doc.get("test").and_then(Value::as_array) else {
            continue;
        };
        for test in tests {
            convert(&relative, test, &mut text);
        }
    }
    std::fs::write(out, text).expect("write fixture");
}

fn walk(dir: &Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            out.extend(walk(&path));
        } else if path.extension().is_some_and(|e| e == "toml") {
            out.push(path);
        }
    }
    out
}

fn convert(file: &str, test: &Value, text: &mut String) {
    let name = test["name"].as_str().unwrap();
    writeln!(text, "test {file}/{name}").unwrap();
    match &test["regex"] {
        Value::String(pattern) => writeln!(text, "regex {}", escape(pattern.as_bytes())).unwrap(),
        Value::Array(patterns) => {
            for pattern in patterns {
                writeln!(
                    text,
                    "regex {}",
                    escape(pattern.as_str().unwrap().as_bytes())
                )
                .unwrap();
            }
            if patterns.is_empty() {
                text.push_str("option patterns 0\n");
            }
        }
        other => panic!("{name}: regex {other:?}"),
    }
    let haystack = test["haystack"].as_str().unwrap();
    let unescape = test
        .get("unescape")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let haystack = if unescape {
        unescape_bytes(haystack)
    } else {
        haystack.as_bytes().to_vec()
    };
    writeln!(text, "haystack {}", escape(&haystack)).unwrap();

    for key in [
        "anchored",
        "unicode",
        "utf8",
        "case-insensitive",
        "compiles",
    ] {
        if let Some(value) = test.get(key) {
            writeln!(text, "option {key} {}", value.as_bool().unwrap()).unwrap();
        }
    }
    for key in ["match-limit"] {
        if let Some(value) = test.get(key) {
            writeln!(text, "option {key} {}", value.as_integer().unwrap()).unwrap();
        }
    }
    for key in ["search-kind", "match-kind"] {
        if let Some(value) = test.get(key) {
            writeln!(text, "option {key} {}", value.as_str().unwrap()).unwrap();
        }
    }
    if let Some(value) = test.get("line-terminator") {
        let bytes = unescape_bytes(value.as_str().unwrap());
        writeln!(text, "option line-terminator {}", escape(&bytes)).unwrap();
    }
    if let Some(bounds) = test.get("bounds") {
        let (start, end) = match bounds {
            Value::Array(pair) => (pair[0].as_integer().unwrap(), pair[1].as_integer().unwrap()),
            Value::Table(t) => (
                t["start"].as_integer().unwrap(),
                t["end"].as_integer().unwrap(),
            ),
            other => panic!("{name}: bounds {other:?}"),
        };
        writeln!(text, "option bounds {start}..{end}").unwrap();
    }

    for m in test["matches"].as_array().unwrap() {
        text.push_str("match");
        match m {
            // [start, end]: the overall match only.
            Value::Array(items) if items.first().is_some_and(Value::is_integer) => {
                write!(text, " {}", span(m)).unwrap();
            }
            // [[start, end], [], ...]: every group.
            Value::Array(groups) => {
                for group in groups {
                    write!(text, " {}", span(group)).unwrap();
                }
            }
            // { id = N, span = [start, end] } or { id = N, spans = [...] }: the id, then the spans.
            Value::Table(t) => {
                write!(text, " id={}", t["id"].as_integer().unwrap()).unwrap();
                if let Some(groups) = t.get("spans").and_then(Value::as_array) {
                    for group in groups {
                        write!(text, " {}", span(group)).unwrap();
                    }
                } else {
                    write!(text, " {}", span(&t["span"])).unwrap();
                }
            }
            other => panic!("{name}: match {other:?}"),
        }
        text.push('\n');
    }
    text.push_str("end\n");
}

fn span(value: &Value) -> String {
    match value {
        Value::Array(pair) if pair.is_empty() => "-".to_string(),
        Value::Array(pair) => format!(
            "{}..{}",
            pair[0].as_integer().unwrap(),
            pair[1].as_integer().unwrap()
        ),
        Value::Table(t) => format!(
            "{}..{}",
            t["start"].as_integer().unwrap(),
            t["end"].as_integer().unwrap()
        ),
        other => panic!("span {other:?}"),
    }
}

fn escape(bytes: &[u8]) -> String {
    let mut out = String::new();
    for &b in bytes {
        if (0x20..0x7f).contains(&b) && b != b'\\' {
            out.push(char::from(b));
        } else {
            write!(out, "\\x{b:02X}").unwrap();
        }
    }
    out
}

/// The escapes regex's test harness (bstr's `unescape_bytes`) understands.
fn unescape_bytes(s: &str) -> Vec<u8> {
    let bytes = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'\\' || i + 1 == bytes.len() {
            out.push(bytes[i]);
            i += 1;
            continue;
        }
        let simple = match bytes[i + 1] {
            b'\\' => Some(b'\\'),
            b'0' => Some(0),
            b'n' => Some(b'\n'),
            b'r' => Some(b'\r'),
            b't' => Some(b'\t'),
            _ => None,
        };
        if let Some(b) = simple {
            out.push(b);
            i += 2;
        } else if bytes[i + 1] == b'x'
            && i + 4 <= bytes.len()
            && let Ok(b) = u8::from_str_radix(
                std::str::from_utf8(&bytes[i + 2..i + 4]).unwrap_or("zz"),
                16,
            )
        {
            out.push(b);
            i += 4;
        } else {
            out.push(b'\\');
            i += 1;
        }
    }
    out
}
