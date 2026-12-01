# switchy_error_derive

`#[derive(Error)]` for error types: `Display` from a message declared on each variant (or on
the struct), `std::error::Error` with its `source()`, and `From` conversions.

```rust
use switchy_error_derive::Error;

#[derive(Debug, Error)]
pub enum LoadError {
    #[error("failed to read {path}: {source}")]
    Read {
        path: String,
        source: std::io::Error,
    },
    #[error("invalid value {0:?}")]
    Invalid(String),
    #[error("parse failed")]
    Parse(#[from] std::num::ParseIntError),
    #[error(transparent)]
    Other(#[from] std::fmt::Error),
}
```

- `#[error("...", args...)]`: the message, a format string over the fields (`{field}`,
  `{0}` for tuple fields) and extra arguments.
- `#[error(transparent)]`: display and source come from the single field.
- `#[source]`, or a field named `source`: the error's `source()`.
- `#[from]`: a `From` conversion for a single-field variant; the field is also the source.
