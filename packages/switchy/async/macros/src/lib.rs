//! Procedural macros for async function transformation and yield injection.
//!
//! This crate provides macros that transform async functions to inject yield points after every
//! `.await`, enabling deterministic testing with the simulator runtime. It also provides
//! simulator-aware test attribute macros for setting up test runtimes.
//!
//! # Features
//!
//! * **Yield Injection**: Automatic yield point insertion via `#[inject_yields]` and `inject_yields_mod!`
//! * **Test Macros**: Simulator-aware test attributes (`#[test]`, `#[unsync_test]`, `#[tokio_test_wrapper]`)
//! * **Feature-Gated**: Transformation only occurs when the `simulator` feature is enabled
//! * **Zero Cost**: No runtime overhead when the simulator feature is disabled
//!
//! # Main Macros
//!
//! * [`inject_yields`] - Attribute macro for injecting yields into async functions
//! * [`inject_yields_mod`] - Procedural macro for transforming entire modules
//! * [`test`] - Test attribute for `switchy_async` tests
//! * [`unsync_test`] - Test attribute for `switchy::unsync` tests
//! * [`tokio_test_wrapper`] - Tokio-compatible test wrapper (always available)
//!
//! # Examples
//!
//! ```rust
//! # #[cfg(feature = "simulator")]
//! # {
//! use switchy_async_macros::inject_yields;
//!
//! #[inject_yields]
//! async fn my_async_function(x: i32) -> i32 {
//!     // With the simulator feature enabled, yield points are automatically
//!     // inserted after each .await for deterministic execution
//!     x + 1
//! }
//! # }
//! ```

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

extern crate proc_macro;

use std::path::PathBuf;

use proc_macro::TokenStream;
use switchy_macro_toolkit::{Result, TokenTree};

use crate::runtime::Facade;

mod runtime;
#[cfg(feature = "select")]
mod simulator;
mod yields;

/// Input the macros read from a token slice.
trait Parse: Sized {
    fn parse(input: &[TokenTree]) -> Result<Self>;
}

/// Run `f` over the macro input, reporting its error as `compile_error!`.
fn expand(
    input: TokenStream,
    f: impl FnOnce(&switchy_macro_toolkit::TokenStream) -> Result<switchy_macro_toolkit::TokenStream>,
) -> TokenStream {
    let input = switchy_macro_toolkit::TokenStream::from(input);
    f(&input)
        .unwrap_or_else(|error| error.to_compile_error())
        .into()
}

/// [`expand`] for an attribute macro's arguments and item.
fn expand_attribute(
    args: TokenStream,
    item: TokenStream,
    f: impl FnOnce(
        &switchy_macro_toolkit::TokenStream,
        &switchy_macro_toolkit::TokenStream,
    ) -> Result<switchy_macro_toolkit::TokenStream>,
) -> TokenStream {
    let args = switchy_macro_toolkit::TokenStream::from(args);
    expand(item, |item| f(&args, item))
}

/// Internal select! macro that accepts a crate path parameter.
///
/// This macro provides 100% `tokio::select!` compatibility while automatically
/// fusing futures/streams for the simulator runtime. It is used internally by the
/// `switchy_async` crate's `select!` macro implementation.
///
/// The macro accepts a special syntax with a crate path followed by the standard
/// `select!` branches:
///
/// ```ignore
/// select_internal! {
///     @path = crate_path;
///     pattern1 = future1 => handler1,
///     pattern2 = future2 => handler2,
/// }
/// ```
///
/// Most users should use the public `select!` macro from `switchy_async` rather than
/// calling this internal macro directly.
///
/// # Errors
///
/// * Expands to `compile_error!` when the input tokens are not valid
///   `@path = ...;` prefixed `select!` syntax.
#[cfg(feature = "select")]
#[proc_macro]
pub fn select_internal(input: TokenStream) -> TokenStream {
    expand(input, simulator::select_internal)
}

/// Internal join! macro that accepts a crate path parameter.
///
/// This macro provides 100% `tokio::join!` compatibility for the simulator runtime.
/// It is used internally by the `switchy_async` crate's `join!` macro implementation.
///
/// The macro accepts a special syntax with a crate path followed by the futures to join:
///
/// ```ignore
/// join_internal! {
///     @path = crate_path;
///     future1,
///     future2,
///     future3
/// }
/// ```
///
/// Most users should use the public `join!` macro from `switchy_async` rather than
/// calling this internal macro directly.
///
/// # Errors
///
/// * Expands to `compile_error!` when the input tokens are not valid
///   `@path = ...;` prefixed `join!` syntax.
#[cfg(feature = "select")]
#[proc_macro]
pub fn join_internal(input: TokenStream) -> TokenStream {
    expand(input, simulator::join_internal)
}

/// Internal `try_join!` macro that accepts a crate path parameter.
///
/// This macro provides 100% `tokio::try_join!` compatibility for the simulator runtime.
/// It is used internally by the `switchy_async` crate's `try_join!` macro implementation.
///
/// The macro accepts a special syntax with a crate path followed by the futures to join:
///
/// ```ignore
/// try_join_internal! {
///     @path = crate_path;
///     future1,
///     future2,
///     future3
/// }
/// ```
///
/// Like `tokio::try_join!`, this macro requires all futures to return `Result` types and
/// will short-circuit on the first error encountered.
///
/// Most users should use the public `try_join!` macro from `switchy_async` rather than
/// calling this internal macro directly.
///
/// # Errors
///
/// * Expands to `compile_error!` when the input tokens are not valid
///   `@path = ...;` prefixed `try_join!` syntax.
#[cfg(feature = "select")]
#[proc_macro]
pub fn try_join_internal(input: TokenStream) -> TokenStream {
    expand(input, simulator::try_join_internal)
}

/// Injects a seeded yield point after every `.await` in the item, when the `simulator` feature
/// is enabled.
///
/// Every `x.await` the item contains becomes `<switchy_async>::task::yield_after(x).await`: it
/// awaits `x`, then lets other tasks run with the simulation run's yield probability (see
/// `switchy_async::simulator::yield_probability`). That covers `async fn` bodies, `async`
/// blocks and closures in any function (sync ones too), impl blocks (trait impls included),
/// traits and inline modules. Awaits inside macro invocations are opaque and stay as they are.
/// An item inside carrying its own `#[inject_yields]` is left to it.
///
/// When the `simulator` feature is disabled, this macro has no effect and returns the input unchanged.
///
/// # Examples
///
/// ```rust,ignore
/// use switchy_async_macros::inject_yields;
///
/// #[inject_yields]
/// async fn fetch_data(url: &str) -> Result<String, std::io::Error> {
///     // Yield points are automatically inserted after each .await
///     let response = async { Ok("data".to_string()) }.await;
///     response
/// }
/// ```
///
/// # Errors
///
/// * Expands to `compile_error!` when the annotated item is not valid Rust syntax.
#[allow(clippy::missing_const_for_fn)]
#[proc_macro_attribute]
pub fn inject_yields(_attr: TokenStream, item: TokenStream) -> TokenStream {
    #[cfg(not(feature = "simulator"))]
    {
        return item;
    }

    #[allow(unreachable_code)]
    expand(item, |item| {
        let injector = yields::YieldInjector {
            yield_path: Facade::Async.path(),
        };
        Ok(injector.inject_item(item))
    })
}

/// Internal test attribute macro that accepts a crate path parameter.
///
/// This macro provides test runtime setup for the simulator runtime. It is used internally
/// by the public test macros (`test`, `unsync_test`, `internal_test`) to generate the
/// appropriate test wrapper with the correct crate path.
///
/// The macro accepts a special syntax with configuration parameters:
///
/// ```ignore
/// test_internal! {
///     @path = crate_path;
///     [real_time;]
///     [real_fs;]
///     [no_simulator;]
///     async fn test_function() {
///         // test body
///     }
/// }
/// ```
///
/// Most users should use the public test attribute macros (`#[test]`, `#[unsync_test]`, etc.)
/// rather than calling this internal macro directly.
///
/// # Errors
///
/// * Expands to `compile_error!` when macro configuration or the annotated function syntax
///   cannot be parsed.
/// * Expands to `compile_error!` when unknown test flags are provided.
///
/// # Panics
///
/// * Generated test wrappers call `Builder::build().unwrap()` and panic if runtime
///   construction fails.
#[allow(clippy::too_many_lines)]
#[proc_macro]
pub fn test_internal(input: TokenStream) -> TokenStream {
    expand(input, runtime::test_internal)
}

/// Internal test attribute macro for `switchy_async` - uses crate path for internal usage.
///
/// This macro is used within the `switchy_async` crate itself for internal testing. It sets up
/// a simulator runtime and runs the test function within it, using `crate` as the path.
///
/// Supports optional parameters:
/// * `real_time` - Use real time instead of simulated time
/// * `real_fs` - Use real filesystem instead of simulated filesystem
/// * `no_simulator` - Skip test when simulator feature is enabled, run normally otherwise
///
/// # Examples
///
/// ```rust,ignore
/// use switchy_async_macros::internal_test;
///
/// #[internal_test]
/// async fn my_internal_test() {
///     // Test code here
/// }
///
/// #[internal_test(real_time)]
/// async fn test_with_real_time() {
///     // Uses real time
/// }
/// ```
///
/// # Errors
///
/// * Expands to `compile_error!` when attribute arguments contain unsupported flags
///   or the annotated function cannot be parsed.
///
/// # Panics
///
/// * Generated test wrappers call `Builder::build().unwrap()` and panic if runtime
///   construction fails.
#[proc_macro_attribute]
pub fn internal_test(args: TokenStream, item: TokenStream) -> TokenStream {
    expand_attribute(args, item, |args, item| {
        runtime::test(Facade::Internal, args, item)
    })
}

/// Test attribute macro for `switchy_async` runtime tests.
///
/// This macro builds a `switchy_async` runtime and runs the test function within it. Without
/// the `simulator` feature, `real_time` and `real_fs` change nothing (time and the file system
/// are already real).
///
/// Supports optional parameters:
/// * `real_time` - Use real time instead of simulated time
/// * `real_fs` - Use real filesystem instead of simulated filesystem
/// * `no_simulator` - Skip test when simulator feature is enabled, run normally otherwise
///
/// # Examples
///
/// ```rust,ignore
/// use switchy_async_macros::test;
///
/// #[test]
/// async fn my_async_test() {
///     // Test code using switchy_async runtime
///     assert_eq!(2 + 2, 4);
/// }
///
/// #[test(real_time, real_fs)]
/// async fn test_with_real_resources() {
///     // Uses real time and filesystem
/// }
/// ```
///
/// # Errors
///
/// * Expands to `compile_error!` when attribute arguments contain unsupported flags
///   or the annotated function cannot be parsed.
///
/// # Panics
///
/// * Generated test wrappers call `Builder::build().unwrap()` and panic if runtime
///   construction fails.
#[proc_macro_attribute]
pub fn test(args: TokenStream, item: TokenStream) -> TokenStream {
    expand_attribute(args, item, |args, item| {
        runtime::test(Facade::Async, args, item)
    })
}

/// Test attribute macro for `switchy::unsync` runtime tests.
///
/// This macro sets up a `switchy::unsync` runtime and runs the test function within it. It's
/// designed for testing code that uses the `switchy::unsync` runtime.
///
/// Supports optional parameters:
/// * `real_time` - Use real time instead of simulated time
/// * `real_fs` - Use real filesystem instead of simulated filesystem
/// * `no_simulator` - Skip test when simulator feature is enabled, run normally otherwise
///
/// # Examples
///
/// ```rust,ignore
/// use switchy_async_macros::unsync_test;
///
/// #[unsync_test]
/// async fn my_unsync_test() {
///     // Test code using switchy::unsync runtime
///     assert_eq!(2 + 2, 4);
/// }
///
/// #[unsync_test(real_time)]
/// async fn test_with_real_time() {
///     // Uses real time for this test
/// }
/// ```
///
/// # Errors
///
/// * Expands to `compile_error!` when attribute arguments contain unsupported flags
///   or the annotated function cannot be parsed.
///
/// # Panics
///
/// * Generated test wrappers call `Builder::build().unwrap()` and panic if runtime
///   construction fails.
#[proc_macro_attribute]
pub fn unsync_test(args: TokenStream, item: TokenStream) -> TokenStream {
    expand_attribute(args, item, |args, item| {
        runtime::test(Facade::Unsync, args, item)
    })
}

/// Tokio-compatible test attribute macro (always available).
///
/// This macro provides a Tokio-compatible test wrapper that simply delegates to `#[tokio::test]`.
/// Unlike the other test macros in this crate, this macro is always available regardless of
/// feature flags, making it suitable for tests that need to work with or without the simulator.
///
/// Any arguments passed to this macro are ignored - it's designed to be a drop-in replacement
/// for `#[tokio::test]` with a compatible signature.
///
/// # Examples
///
/// ```rust,ignore
/// use switchy_async_macros::tokio_test_wrapper;
///
/// #[tokio_test_wrapper]
/// async fn my_tokio_test() {
///     // Test code using tokio runtime
///     assert_eq!(2 + 2, 4);
/// }
///
/// // Parameters are accepted but ignored for compatibility
/// #[tokio_test_wrapper(real_time)]
/// async fn test_with_ignored_args() {
///     // Still runs as a standard tokio test
/// }
/// ```
///
/// # Errors
///
/// * Expands to `compile_error!` when the annotated function cannot be parsed.
///
/// # Panics
///
/// * Generated test wrappers call `Builder::build().expect(...)` and panic if runtime
///   construction fails.
#[proc_macro_attribute]
pub fn tokio_test_wrapper(args: TokenStream, item: TokenStream) -> TokenStream {
    expand_attribute(args, item, runtime::tokio_test_wrapper)
}

/// Internal main attribute macro that accepts a crate path parameter.
///
/// This macro provides runtime setup for async main functions. It is used internally
/// by the public main macros (`main`, `unsync_main`, `internal_main`) to generate the
/// appropriate runtime wrapper with the correct crate path.
///
/// The macro accepts a special syntax with configuration parameters:
///
/// ```ignore
/// main_internal! {
///     @path = crate_path;
///     async fn main() {
///         // main body
///     }
/// }
/// ```
///
/// Most users should use the public main attribute macros (`#[main]`, `#[unsync_main]`, etc.)
/// rather than calling this internal macro directly.
///
/// # Errors
///
/// * Expands to `compile_error!` when macro configuration or the annotated function syntax
///   cannot be parsed.
///
/// # Panics
///
/// * Generated runtime wrappers call `Builder::build().expect(...)` and panic if runtime
///   construction fails.
/// * Generated runtime wrappers call `rt.wait().expect(...)` and panic if waiting for
///   runtime shutdown fails.
#[proc_macro]
pub fn main_internal(input: TokenStream) -> TokenStream {
    expand(input, runtime::main_internal)
}

/// Internal main attribute macro for `switchy_async` - uses crate path for internal usage.
///
/// This macro is used within the `switchy_async` crate itself for internal main functions.
/// It sets up a simulator runtime and runs the main function within it, using `crate` as the path.
///
/// # Examples
///
/// ```rust,ignore
/// use switchy_async_macros::internal_main;
///
/// #[internal_main]
/// async fn main() {
///     // Main code here
/// }
/// ```
///
/// # Errors
///
/// * Expands to `compile_error!` when the annotated function cannot be parsed.
///
/// # Panics
///
/// * Generated runtime wrappers call `Builder::build().expect(...)` and panic if runtime
///   construction fails.
/// * Generated runtime wrappers call `rt.wait().expect(...)` and panic if waiting for
///   runtime shutdown fails.
#[proc_macro_attribute]
pub fn internal_main(_args: TokenStream, item: TokenStream) -> TokenStream {
    expand(item, |item| runtime::main(Facade::Internal, item))
}

/// Main attribute macro for `switchy_async` runtime.
///
/// This macro builds a `switchy_async` runtime and runs the main function within it.
///
/// # Examples
///
/// ```rust,ignore
/// use switchy_async_macros::main;
///
/// #[main]
/// async fn main() {
///     // Async main code using switchy_async runtime
///     println!("Hello from async main!");
/// }
///
/// #[main]
/// async fn main() -> Result<(), Box<dyn std::error::Error>> {
///     // With Result return type
///     Ok(())
/// }
/// ```
///
/// # Errors
///
/// * Expands to `compile_error!` when the annotated function cannot be parsed.
///
/// # Panics
///
/// * Generated runtime wrappers call `Builder::build().expect(...)` and panic if runtime
///   construction fails.
/// * Generated runtime wrappers call `rt.wait().expect(...)` and panic if waiting for
///   runtime shutdown fails.
#[proc_macro_attribute]
pub fn main(_args: TokenStream, item: TokenStream) -> TokenStream {
    expand(item, |item| runtime::main(Facade::Async, item))
}

/// Main attribute macro for `switchy::unsync` runtime.
///
/// This macro sets up a `switchy::unsync` runtime and runs the main function within it. It's
/// designed for async main functions that use the `switchy::unsync` runtime.
///
/// # Examples
///
/// ```rust,ignore
/// use switchy_async_macros::unsync_main;
///
/// #[unsync_main]
/// async fn main() {
///     // Async main code using switchy::unsync runtime
///     println!("Hello from async main!");
/// }
///
/// #[unsync_main]
/// async fn main() -> Result<(), Box<dyn std::error::Error>> {
///     // With Result return type
///     Ok(())
/// }
/// ```
///
/// # Errors
///
/// * Expands to `compile_error!` when the annotated function cannot be parsed.
///
/// # Panics
///
/// * Generated runtime wrappers call `Builder::build().expect(...)` and panic if runtime
///   construction fails.
/// * Generated runtime wrappers call `rt.wait().expect(...)` and panic if waiting for
///   runtime shutdown fails.
#[proc_macro_attribute]
pub fn unsync_main(_args: TokenStream, item: TokenStream) -> TokenStream {
    expand(item, |item| runtime::main(Facade::Unsync, item))
}

/// Tokio-compatible main attribute macro (always available).
///
/// This macro provides a Tokio-compatible main wrapper that generates runtime setup code
/// using `switchy_async::Builder`. Unlike delegating to `#[tokio::main]`, this approach
/// doesn't require `tokio` as a direct dependency of the using crate.
///
/// # Examples
///
/// ```rust,ignore
/// use switchy_async_macros::tokio_main_wrapper;
///
/// #[tokio_main_wrapper]
/// async fn main() {
///     // Async main code using tokio runtime
///     println!("Hello from async main!");
/// }
///
/// #[tokio_main_wrapper]
/// async fn main() -> Result<(), Box<dyn std::error::Error>> {
///     // With Result return type
///     Ok(())
/// }
/// ```
///
/// # Errors
///
/// * Expands to `compile_error!` when the annotated function cannot be parsed.
///
/// # Panics
///
/// * Generated runtime wrappers call `Builder::build().expect(...)` and panic if runtime
///   construction fails.
/// * Generated runtime wrappers call `rt.wait().expect(...)` and panic if waiting for
///   runtime shutdown fails.
#[proc_macro_attribute]
pub fn tokio_main_wrapper(_args: TokenStream, item: TokenStream) -> TokenStream {
    expand(item, runtime::tokio_main_wrapper)
}

/// Injects yield points into an entire module, its files included.
///
/// `inject_yields_mod!(mod name;)` loads the module's file as rustc would (`name.rs` or
/// `name/mod.rs` beside the declaring file, or its `#[path]`), and every out-of-line module
/// inside it, recursively. It expands to the module inline, with its declared visibility and
/// attributes, after rewriting every `.await` as [`macro@inject_yields`] does. Each loaded file
/// is `include_str!`ed, so editing one rebuilds the crate.
///
/// When the `simulator` feature is disabled, it returns the declaration unchanged.
///
/// # Errors
///
/// * Expands to `compile_error!` when the input is not a module declaration, the module's
///   file is missing, or a file cannot be parsed.
#[allow(clippy::missing_const_for_fn)]
#[proc_macro]
pub fn inject_yields_mod(input: TokenStream) -> TokenStream {
    #[cfg(not(feature = "simulator"))]
    {
        return input;
    }

    #[allow(unreachable_code)]
    expand(input, |input| {
        let invoking_file = proc_macro::Span::call_site()
            .local_file()
            .map(|file| {
                std::env::current_dir()
                    .map(|dir| dir.join(&file))
                    .unwrap_or(file)
            })
            .or_else(|| {
                std::env::var_os("CARGO_MANIFEST_DIR")
                    .map(|dir| PathBuf::from(dir).join("src").join("lib.rs"))
            });
        yields::inject_yields_mod(input, invoking_file, Facade::Async.path())
    })
}
#[cfg(test)]
mod tests {
    use switchy_macro_toolkit::item::ItemFn;
    use switchy_macro_toolkit::{TokenStream, lex};

    use super::runtime::*;
    use super::*;

    fn toks(text: &str) -> TokenStream {
        lex(text).unwrap()
    }

    // ============================================================================
    // TestArgs parsing tests
    // ============================================================================

    /// Tests parsing of empty `TestArgs` (no flags).
    #[::core::prelude::v1::test]
    fn test_args_empty() {
        let input = toks("");
        let args: TestArgs =
            TestArgs::parse(input.trees()).expect("Failed to parse empty TestArgs");

        assert!(!args.real_time, "real_time should be false");
        assert!(!args.real_fs, "real_fs should be false");
        assert!(!args.no_simulator, "no_simulator should be false");
    }

    /// Tests parsing of `TestArgs` with single `real_time` flag.
    #[::core::prelude::v1::test]
    fn test_args_real_time_only() {
        let input = toks("real_time");
        let args: TestArgs =
            TestArgs::parse(input.trees()).expect("Failed to parse TestArgs with real_time");

        assert!(args.real_time, "real_time should be true");
        assert!(!args.real_fs, "real_fs should be false");
        assert!(!args.no_simulator, "no_simulator should be false");
    }

    /// Tests parsing of `TestArgs` with single `real_fs` flag.
    #[::core::prelude::v1::test]
    fn test_args_real_fs_only() {
        let input = toks("real_fs");
        let args: TestArgs =
            TestArgs::parse(input.trees()).expect("Failed to parse TestArgs with real_fs");

        assert!(!args.real_time, "real_time should be false");
        assert!(args.real_fs, "real_fs should be true");
        assert!(!args.no_simulator, "no_simulator should be false");
    }

    /// Tests parsing of `TestArgs` with single `no_simulator` flag.
    #[::core::prelude::v1::test]
    fn test_args_no_simulator_only() {
        let input = toks("no_simulator");
        let args: TestArgs =
            TestArgs::parse(input.trees()).expect("Failed to parse TestArgs with no_simulator");

        assert!(!args.real_time, "real_time should be false");
        assert!(!args.real_fs, "real_fs should be false");
        assert!(args.no_simulator, "no_simulator should be true");
    }

    /// Tests parsing of `TestArgs` with multiple comma-separated flags.
    #[::core::prelude::v1::test]
    fn test_args_multiple_flags() {
        let input = toks("real_time, real_fs");
        let args: TestArgs =
            TestArgs::parse(input.trees()).expect("Failed to parse TestArgs with multiple flags");

        assert!(args.real_time, "real_time should be true");
        assert!(args.real_fs, "real_fs should be true");
        assert!(!args.no_simulator, "no_simulator should be false");
    }

    /// Tests parsing of `TestArgs` with all flags enabled.
    #[::core::prelude::v1::test]
    fn test_args_all_flags() {
        let input = toks("real_time, real_fs, no_simulator");
        let args: TestArgs =
            TestArgs::parse(input.trees()).expect("Failed to parse TestArgs with all flags");

        assert!(args.real_time, "real_time should be true");
        assert!(args.real_fs, "real_fs should be true");
        assert!(args.no_simulator, "no_simulator should be true");
    }

    /// Tests parsing of `TestArgs` with trailing comma.
    #[::core::prelude::v1::test]
    fn test_args_trailing_comma() {
        let input = toks("real_time,");
        let args: TestArgs =
            TestArgs::parse(input.trees()).expect("Failed to parse TestArgs with trailing comma");

        assert!(args.real_time, "real_time should be true");
    }

    /// Tests that unknown attributes produce an error.
    #[::core::prelude::v1::test]
    fn test_args_unknown_attribute() {
        let input = toks("unknown_flag");
        let result = TestArgs::parse(input.trees());

        assert!(result.is_err(), "Unknown attribute should produce an error");
        // Verify error message contains expected text
        let err = result.err().expect("Expected error");
        assert!(
            err.to_string().contains("Unknown test attribute"),
            "Error message should mention unknown attribute"
        );
    }

    // ============================================================================
    // TestWithPathInput parsing tests
    // ============================================================================

    /// Tests parsing of `TestWithPathInput` with minimal valid input.
    #[::core::prelude::v1::test]
    fn test_with_path_input_basic() {
        let input = toks(
            "@path = crate;
            async fn my_test() {}",
        );
        let parsed: TestWithPathInput = TestWithPathInput::parse(input.trees())
            .expect("Failed to parse basic TestWithPathInput");

        assert_eq!(parsed.crate_path.to_string(), "crate");
        assert!(!parsed.use_real_time, "real_time should be false");
        assert!(!parsed.use_real_fs, "real_fs should be false");
        assert!(!parsed.no_simulator, "no_simulator should be false");
        assert_eq!(
            ItemFn::parse(parsed.function.trees())
                .unwrap()
                .sig
                .ident
                .name,
            "my_test"
        );
    }

    /// Tests parsing of `TestWithPathInput` with `real_time` flag.
    #[::core::prelude::v1::test]
    fn test_with_path_input_real_time() {
        let input = toks(
            "@path = switchy_async;
            real_time;
            async fn test_with_real_time() {}",
        );
        let parsed: TestWithPathInput = TestWithPathInput::parse(input.trees())
            .expect("Failed to parse TestWithPathInput with real_time");

        assert!(parsed.use_real_time, "real_time should be true");
        assert!(!parsed.use_real_fs, "real_fs should be false");
        assert!(!parsed.no_simulator, "no_simulator should be false");
    }

    /// Tests parsing of `TestWithPathInput` with `real_fs` flag.
    #[::core::prelude::v1::test]
    fn test_with_path_input_real_fs() {
        let input = toks(
            "@path = switchy::unsync;
            real_fs;
            async fn test_with_real_fs() {}",
        );
        let parsed: TestWithPathInput = TestWithPathInput::parse(input.trees())
            .expect("Failed to parse TestWithPathInput with real_fs");

        assert!(!parsed.use_real_time, "real_time should be false");
        assert!(parsed.use_real_fs, "real_fs should be true");
        assert!(!parsed.no_simulator, "no_simulator should be false");
    }

    /// Tests parsing of `TestWithPathInput` with `no_simulator` flag.
    #[::core::prelude::v1::test]
    fn test_with_path_input_no_simulator() {
        let input = toks(
            "@path = my_crate;
            no_simulator;
            async fn test_no_sim() {}",
        );
        let parsed: TestWithPathInput = TestWithPathInput::parse(input.trees())
            .expect("Failed to parse TestWithPathInput with no_simulator");

        assert!(!parsed.use_real_time, "real_time should be false");
        assert!(!parsed.use_real_fs, "real_fs should be false");
        assert!(parsed.no_simulator, "no_simulator should be true");
    }

    /// Tests parsing of `TestWithPathInput` with multiple flags.
    #[::core::prelude::v1::test]
    fn test_with_path_input_multiple_flags() {
        let input = toks(
            "@path = switchy_async;
            real_time;
            real_fs;
            no_simulator;
            async fn test_all_flags() {}",
        );
        let parsed: TestWithPathInput = TestWithPathInput::parse(input.trees())
            .expect("Failed to parse TestWithPathInput with all flags");

        assert!(parsed.use_real_time, "real_time should be true");
        assert!(parsed.use_real_fs, "real_fs should be true");
        assert!(parsed.no_simulator, "no_simulator should be true");
    }

    /// Tests parsing of `TestWithPathInput` with qualified crate path.
    #[::core::prelude::v1::test]
    fn test_with_path_input_qualified_path() {
        let input = toks(
            "@path = switchy::unsync::runtime;
            async fn my_test() {}",
        );
        let parsed: TestWithPathInput = TestWithPathInput::parse(input.trees())
            .expect("Failed to parse TestWithPathInput with qualified path");

        assert_eq!(
            parsed.crate_path.to_string(),
            "switchy :: unsync :: runtime"
        );
    }

    /// Tests that invalid flag in `TestWithPathInput` produces error.
    #[::core::prelude::v1::test]
    fn test_with_path_input_invalid_flag() {
        let input = toks(
            "@path = crate;
            invalid_flag;
            async fn my_test() {}",
        );
        let result = TestWithPathInput::parse(input.trees());

        assert!(result.is_err(), "Invalid flag should produce an error");
    }

    /// Tests that `TestWithPathInput` correctly parses flags in reverse order.
    #[::core::prelude::v1::test]
    fn test_with_path_input_flags_reverse_order() {
        let input = toks(
            "@path = switchy_async;
            no_simulator;
            real_fs;
            real_time;
            async fn test_reverse_order() {}",
        );
        let parsed: TestWithPathInput = TestWithPathInput::parse(input.trees())
            .expect("Failed to parse TestWithPathInput with reverse flag order");

        assert!(parsed.use_real_time, "real_time should be true");
        assert!(parsed.use_real_fs, "real_fs should be true");
        assert!(parsed.no_simulator, "no_simulator should be true");
    }

    /// Tests that `TestWithPathInput` handles only middle flags.
    #[::core::prelude::v1::test]
    fn test_with_path_input_real_fs_and_no_simulator() {
        let input = toks(
            "@path = crate;
            real_fs;
            no_simulator;
            async fn test_partial_flags() {}",
        );
        let parsed: TestWithPathInput = TestWithPathInput::parse(input.trees())
            .expect("Failed to parse TestWithPathInput with partial flags");

        assert!(!parsed.use_real_time, "real_time should be false");
        assert!(parsed.use_real_fs, "real_fs should be true");
        assert!(parsed.no_simulator, "no_simulator should be true");
    }

    // ============================================================================
    // build_test_tokens tests
    // ============================================================================

    /// Tests that `build_test_tokens` generates correct tokens for "crate" path.
    #[::core::prelude::v1::test]
    fn build_test_tokens_crate_path() {
        let args = TestArgs {
            real_time: false,
            real_fs: false,
            no_simulator: false,
        };
        let item_tokens = toks("async fn my_test() {}");

        let tokens = build_test_tokens(&toks("crate"), &args, &item_tokens);
        let output = tokens.to_string();

        assert!(
            output.contains("@ path = crate"),
            "Should contain crate path: {output}"
        );
    }

    /// Tests that `build_test_tokens` generates correct tokens for external crate path.
    #[::core::prelude::v1::test]
    fn build_test_tokens_external_path() {
        let args = TestArgs {
            real_time: false,
            real_fs: false,
            no_simulator: false,
        };
        let item_tokens = toks("async fn my_test() {}");

        let tokens = build_test_tokens(&toks("switchy_async"), &args, &item_tokens);
        let output = tokens.to_string();

        assert!(
            output.contains("switchy_async"),
            "Should contain switchy_async path: {output}"
        );
    }

    /// Tests that `build_test_tokens` includes `real_time` flag when set.
    #[::core::prelude::v1::test]
    fn build_test_tokens_with_real_time() {
        let args = TestArgs {
            real_time: true,
            real_fs: false,
            no_simulator: false,
        };
        let item_tokens = toks("async fn my_test() {}");

        let tokens = build_test_tokens(&toks("crate"), &args, &item_tokens);
        let output = tokens.to_string();

        assert!(
            output.contains("real_time"),
            "Should contain real_time: {output}"
        );
    }

    /// Tests that `build_test_tokens` includes `real_fs` flag when set.
    #[::core::prelude::v1::test]
    fn build_test_tokens_with_real_fs() {
        let args = TestArgs {
            real_time: false,
            real_fs: true,
            no_simulator: false,
        };
        let item_tokens = toks("async fn my_test() {}");

        let tokens = build_test_tokens(&toks("crate"), &args, &item_tokens);
        let output = tokens.to_string();

        assert!(
            output.contains("real_fs"),
            "Should contain real_fs: {output}"
        );
    }

    /// Tests that `build_test_tokens` includes `no_simulator` flag when set.
    #[::core::prelude::v1::test]
    fn build_test_tokens_with_no_simulator() {
        let args = TestArgs {
            real_time: false,
            real_fs: false,
            no_simulator: true,
        };
        let item_tokens = toks("async fn my_test() {}");

        let tokens = build_test_tokens(&toks("crate"), &args, &item_tokens);
        let output = tokens.to_string();

        assert!(
            output.contains("no_simulator"),
            "Should contain no_simulator: {output}"
        );
    }

    /// Tests that `build_test_tokens` includes all flags when all are set.
    #[::core::prelude::v1::test]
    fn build_test_tokens_all_flags() {
        let args = TestArgs {
            real_time: true,
            real_fs: true,
            no_simulator: true,
        };
        let item_tokens = toks("async fn my_test() {}");

        let tokens = build_test_tokens(&toks("switchy::unsync"), &args, &item_tokens);
        let output = tokens.to_string();

        assert!(
            output.contains("real_time"),
            "Should contain real_time: {output}"
        );
        assert!(
            output.contains("real_fs"),
            "Should contain real_fs: {output}"
        );
        assert!(
            output.contains("no_simulator"),
            "Should contain no_simulator: {output}"
        );
        assert!(output.contains("switchy"), "Should contain path: {output}");
    }

    // ============================================================================
    // MainWithPathInput parsing tests
    // ============================================================================

    /// Tests parsing of `MainWithPathInput` with minimal valid input.
    #[::core::prelude::v1::test]
    fn main_with_path_input_basic() {
        let input = toks(
            "@path = crate;
            async fn main() {}",
        );
        let parsed: MainWithPathInput = MainWithPathInput::parse(input.trees())
            .expect("Failed to parse basic MainWithPathInput");

        assert_eq!(parsed.crate_path.to_string(), "crate");
        assert_eq!(
            ItemFn::parse(parsed.function.trees())
                .unwrap()
                .sig
                .ident
                .name,
            "main"
        );
    }

    /// Tests parsing of `MainWithPathInput` with external crate path.
    #[::core::prelude::v1::test]
    fn main_with_path_input_external_path() {
        let input = toks(
            "@path = switchy_async;
            async fn main() {}",
        );
        let parsed: MainWithPathInput = MainWithPathInput::parse(input.trees())
            .expect("Failed to parse MainWithPathInput with external path");

        assert_eq!(parsed.crate_path.to_string(), "switchy_async");
    }

    /// Tests parsing of `MainWithPathInput` with qualified crate path.
    #[::core::prelude::v1::test]
    fn main_with_path_input_qualified_path() {
        let input = toks(
            "@path = switchy::unsync;
            async fn main() {}",
        );
        let parsed: MainWithPathInput = MainWithPathInput::parse(input.trees())
            .expect("Failed to parse MainWithPathInput with qualified path");

        assert_eq!(parsed.crate_path.to_string(), "switchy :: unsync");
    }

    /// Tests parsing of `MainWithPathInput` with return type.
    #[::core::prelude::v1::test]
    fn main_with_path_input_with_return_type() {
        let input = toks(
            "@path = crate;
            async fn main() -> Result<(), Box<dyn std::error::Error>> {}",
        );
        let parsed: MainWithPathInput = MainWithPathInput::parse(input.trees())
            .expect("Failed to parse MainWithPathInput with return type");

        assert!(
            !ItemFn::parse(parsed.function.trees())
                .unwrap()
                .sig
                .output
                .is_empty(),
            "Should have a return type"
        );
    }

    // ============================================================================
    // build_main_tokens tests
    // ============================================================================

    /// Tests that `build_main_tokens` generates correct tokens for "crate" path.
    #[::core::prelude::v1::test]
    fn build_main_tokens_crate_path() {
        let item_tokens = toks("async fn main() {}");

        let tokens = build_main_tokens(&toks("crate"), &item_tokens);
        let output = tokens.to_string();

        assert!(
            output.contains("@ path = crate"),
            "Should contain crate path: {output}"
        );
    }

    /// Tests that `build_main_tokens` generates correct tokens for external crate path.
    #[::core::prelude::v1::test]
    fn build_main_tokens_external_path() {
        let item_tokens = toks("async fn main() {}");

        let tokens = build_main_tokens(&toks("switchy_async"), &item_tokens);
        let output = tokens.to_string();

        assert!(
            output.contains("switchy_async"),
            "Should contain switchy_async path: {output}"
        );
    }

    /// Tests that `build_main_tokens` generates correct tokens for qualified path.
    #[::core::prelude::v1::test]
    fn build_main_tokens_qualified_path() {
        let item_tokens = toks("async fn main() {}");

        let tokens = build_main_tokens(&toks("switchy::unsync"), &item_tokens);
        let output = tokens.to_string();

        assert!(
            output.contains("switchy"),
            "Should contain switchy: {output}"
        );
        assert!(output.contains("unsync"), "Should contain unsync: {output}");
    }
}

/// Every expansion form in `tests/expansions` must expand to the same tokens: they were
/// recorded from the `syn`-based implementation this crate had before, over the invocations
/// in this repository and in bmux, and over hand-written edge cases.
#[cfg(test)]
mod expansions {
    use std::path::{Path, PathBuf};

    use switchy_macro_toolkit::TokenStream;
    use switchy_macro_toolkit::testing::{Case, check_cases};

    use crate::runtime::{self, Facade};

    fn dir(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/expansions")
            .join(name)
    }

    fn expand(case: &Case) -> TokenStream {
        let (args, input) = (case.args_tokens(), case.input_tokens());
        let kind = case.name.split('-').next().unwrap();
        let result = match kind {
            "test" => runtime::test(Facade::Async, &args, &input),
            "unsync_test" => runtime::test(Facade::Unsync, &args, &input),
            "internal_test" => runtime::test(Facade::Internal, &args, &input),
            "tokio_test_wrapper" => runtime::tokio_test_wrapper(&args, &input),
            "test_internal" => runtime::test_internal(&input),
            "main" => runtime::main(Facade::Async, &input),
            "unsync_main" => runtime::main(Facade::Unsync, &input),
            "internal_main" => runtime::main(Facade::Internal, &input),
            "tokio_main_wrapper" => runtime::tokio_main_wrapper(&input),
            "main_internal" => runtime::main_internal(&input),
            #[cfg(feature = "select")]
            "select_internal" => crate::simulator::select_internal(&input),
            #[cfg(feature = "select")]
            "join_internal" => crate::simulator::join_internal(&input),
            #[cfg(feature = "select")]
            "try_join_internal" => crate::simulator::try_join_internal(&input),
            "inject_yields" => Ok(crate::yields::YieldInjector {
                yield_path: Facade::Async.path(),
            }
            .inject_item(&input)),
            other => panic!("{}: unknown macro {other}", case.name),
        };
        result.unwrap_or_else(|error| error.to_compile_error())
    }

    fn check(name: &str) {
        check_cases(&dir(name), str::to_owned, str::to_owned, expand);
    }

    #[cfg(feature = "select")]
    #[::core::prelude::v1::test]
    fn select_join_and_yield_injection() {
        check("common");
    }

    #[cfg(feature = "simulator")]
    #[::core::prelude::v1::test]
    fn test_and_main_attributes_for_the_simulator() {
        check("simulator");
    }

    #[cfg(not(feature = "simulator"))]
    #[::core::prelude::v1::test]
    fn test_and_main_attributes_without_the_simulator() {
        check("native");
    }
}
