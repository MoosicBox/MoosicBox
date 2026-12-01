# switchy_macro_toolkit

Token trees, parsing helpers and code templates for procedural macros, built on `proc_macro`
alone (no `syn`, `quote` or `proc-macro2`).

- `TokenStream`: owned token trees, converted from and to `proc_macro::TokenStream` once per
  expansion, and lexed from source text anywhere (templates, generated code, module files,
  tests).
- `Cursor` and `item`: reading the item shapes macros accept (attributes and meta lists,
  visibilities, structs and enums with fields and variants, functions, modules).
- `tokens!`: code emission from source templates with `#name` holes.
- `Error`: `compile_error!` at the offending input.
- `testing`: comparing expansions with expected-expansion fixture files.

```rust
use switchy_macro_toolkit::{Ident, Span, tokens};

let name = Ident::new("Config", Span::call_site());
let code = tokens!("impl #name {}", name);
assert_eq!(code.to_string(), "impl Config {}");
```
