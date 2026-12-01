//! The derived `Display`, `source()` and `From` for every attribute form.

use std::error::Error as _;

use switchy_error_derive::Error;

#[derive(Debug, Error)]
#[error("leaf failure")]
pub struct Leaf;

#[derive(Debug, Error)]
#[error("route access {0:?} is invalid")]
pub struct ParseRouteAccess(pub String);

#[derive(Debug, Error)]
#[error("struct with source {name}")]
pub struct WithSource {
    name: &'static str,
    #[source]
    cause: Leaf,
}

#[derive(Debug, Error)]
#[error(transparent)]
pub struct Wrapper(#[from] Leaf);

#[derive(Debug, Error)]
pub enum Kind {
    #[error("unit")]
    Unit,
    #[error("named {plugin_id} and {path:?}")]
    Named { plugin_id: String, path: String },
    #[error("tuple {0} then {1:?} {{literal}} {suffix}", suffix = "extra")]
    Tuple(u8, String),
    #[error(
        "payload too large ({actual} bytes > {max} bytes)",
        actual = .actual,
        max = .max
    )]
    Shorthand { actual: usize, max: usize },
    #[error("positional shorthand {}", .0 + 1)]
    TupleShorthand(u8),
    #[error("Configuration file not found: {}", path.display())]
    Expression { path: std::path::PathBuf },
    #[error("{message}: {source}")]
    ImplicitSource { message: String, source: Leaf },
    #[error("explicit source")]
    ExplicitSource {
        #[source]
        cause: WithSource,
    },
    #[error("converted: {0}")]
    Converted(#[from] std::num::ParseIntError),
    #[error(transparent)]
    Transparent(#[from] WithSource),
    #[error(r"raw {0}")]
    Raw(char),
    #[error("named from {inner}")]
    NamedFrom {
        #[from]
        inner: std::fmt::Error,
    },
}

fn chain(error: &dyn std::error::Error) -> Vec<String> {
    let mut messages = vec![error.to_string()];
    let mut source = error.source();
    while let Some(error) = source {
        messages.push(error.to_string());
        source = error.source();
    }
    messages
}

#[test]
fn displays_the_declared_messages() {
    let cases: Vec<(Kind, &str)> = vec![
        (Kind::Unit, "unit"),
        (
            Kind::Named {
                plugin_id: "p".to_owned(),
                path: "a b".to_owned(),
            },
            "named p and \"a b\"",
        ),
        (
            Kind::Tuple(7, "x".to_owned()),
            "tuple 7 then \"x\" {literal} extra",
        ),
        (
            Kind::Shorthand { actual: 9, max: 4 },
            "payload too large (9 bytes > 4 bytes)",
        ),
        (Kind::TupleShorthand(1), "positional shorthand 2"),
        (
            Kind::Expression {
                path: "/etc/bmux.toml".into(),
            },
            "Configuration file not found: /etc/bmux.toml",
        ),
        (Kind::Raw('c'), "raw c"),
    ];
    for (error, expected) in cases {
        assert_eq!(error.to_string(), expected);
        assert!(error.source().is_none(), "{expected}");
    }
    assert_eq!(Leaf.to_string(), "leaf failure");
    assert_eq!(
        ParseRouteAccess("r".to_owned()).to_string(),
        "route access \"r\" is invalid"
    );
}

#[test]
fn chains_sources() {
    let implicit = Kind::ImplicitSource {
        message: "m".to_owned(),
        source: Leaf,
    };
    assert_eq!(chain(&implicit), ["m: leaf failure", "leaf failure"]);

    let with_source = || WithSource {
        name: "n",
        cause: Leaf,
    };
    let explicit = Kind::ExplicitSource {
        cause: with_source(),
    };
    assert_eq!(
        chain(&explicit),
        ["explicit source", "struct with source n", "leaf failure"]
    );

    // Transparent errors show and chain as the error they wrap.
    let transparent = Kind::Transparent(with_source());
    assert_eq!(
        chain(&transparent),
        ["struct with source n", "leaf failure"]
    );
    assert_eq!(chain(&Wrapper(Leaf)), ["leaf failure"]);
}

#[test]
fn converts_from_marked_fields() {
    let parse = "x".parse::<u8>().unwrap_err();
    let converted = Kind::from(parse.clone());
    assert_eq!(
        chain(&converted),
        [format!("converted: {parse}"), parse.to_string()]
    );
    assert!(matches!(Kind::from(with_leaf()), Kind::Transparent(_)));
    assert!(matches!(
        Kind::from(std::fmt::Error),
        Kind::NamedFrom { .. }
    ));
    assert_eq!(chain(&Wrapper::from(Leaf)), ["leaf failure"]);
}

fn with_leaf() -> WithSource {
    WithSource {
        name: "w",
        cause: Leaf,
    }
}

/// A generic error whose `Debug` is written by hand (no `T: Debug` needed).
#[derive(Error)]
pub enum Send<T> {
    #[error("disconnected")]
    Disconnected(T),
}

impl<T> std::fmt::Debug for Send<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Send")
    }
}

#[derive(Debug, Error)]
#[error("wrapped {inner}")]
pub struct Generic<T: std::fmt::Display + std::fmt::Debug + 'static, const N: usize = 1>
where
    T: Send2,
{
    inner: T,
}

pub trait Send2 {}
impl Send2 for u8 {}

#[derive(Debug, Error)]
pub enum Wrapping<E: std::error::Error + 'static> {
    #[error("inner failed")]
    Inner(#[from] E),
}

/// No `#[error]`: `Display` is written by hand.
#[derive(Debug, Clone, Default, Error)]
pub struct Handwritten;

impl std::fmt::Display for Handwritten {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("written by hand")
    }
}

#[test]
fn derives_for_generic_types_and_handwritten_displays() {
    struct NotDebug;
    assert_eq!(Send::Disconnected(NotDebug).to_string(), "disconnected");
    assert_eq!(Generic::<u8, 2> { inner: 3 }.to_string(), "wrapped 3");
    let wrapped: Wrapping<Leaf> = Leaf.into();
    assert_eq!(chain(&wrapped), ["inner failed", "leaf failure"]);
    assert_eq!(chain(&Handwritten), ["written by hand"]);
}
