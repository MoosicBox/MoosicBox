//! Runtime setup for tests and `main` functions: parsing the attribute arguments and the
//! `@path = ...;` input of the internal macros, and the expansions.

use switchy_macro_toolkit::item::{Attribute, ItemFn, attribute_tokens};
use switchy_macro_toolkit::{Cursor, Error, Result, TokenStream, TokenTree, render, tokens};

use crate::Parse;

/// Whether the expansion is for the simulator, fixed when this crate is compiled.
const SIMULATOR_ENABLED: bool = cfg!(feature = "simulator");

/// Read `@path = <path>;`, returning the path's tokens.
pub fn parse_path_prefix(cursor: &mut Cursor<'_>) -> Result<TokenStream> {
    cursor.expect_op("@")?;
    cursor.expect_ident()?; // `path`
    cursor.expect_op("=")?;
    let mut path = TokenStream::new();
    while !cursor.peek_op(";") {
        path.push(cursor.expect_tree()?.clone());
    }
    cursor.expect_op(";")?;
    Ok(path)
}

/// Represents the parsed input to a test macro with crate path.
///
/// This struct captures the complete configuration for a simulator test,
/// including the runtime path and optional flags for real-time, real-fs,
/// and simulator disabling.
pub struct TestWithPathInput {
    pub crate_path: TokenStream,
    pub use_real_time: bool,
    pub use_real_fs: bool,
    pub no_simulator: bool,
    /// The function's tokens (parsed with [`ItemFn::parse`]).
    pub function: TokenStream,
}

impl Parse for TestWithPathInput {
    fn parse(input: &[TokenTree]) -> Result<Self> {
        // Parse: (@path ::some::path [; real_time] [; real_fs]) function_definition
        let mut cursor = Cursor::new(input);
        let crate_path = parse_path_prefix(&mut cursor)?;

        // Check for optional real_time, real_fs, and no_simulator parameters
        let mut use_real_time = false;
        let mut use_real_fs = false;
        let mut no_simulator = false;

        while let Some(ident) = cursor.peek_ident() {
            cursor.skip(1);
            match ident.name.as_str() {
                "real_time" => use_real_time = true,
                "real_fs" => use_real_fs = true,
                "no_simulator" => no_simulator = true,
                _ => {
                    return Err(Error::new(
                        ident.span,
                        "Expected 'real_time', 'real_fs', or 'no_simulator'",
                    ));
                }
            }
            cursor.expect_op(";")?;
        }

        let function = TokenStream::from(cursor.take_rest());
        ItemFn::parse(function.trees())?;

        Ok(Self {
            crate_path,
            use_real_time,
            use_real_fs,
            no_simulator,
            function,
        })
    }
}

/// Represents the parsed arguments for test attributes.
///
/// These arguments control the runtime behavior of simulator tests,
/// allowing tests to opt into real resources or disable simulation.
#[derive(Default)]
pub struct TestArgs {
    pub real_time: bool,
    pub real_fs: bool,
    pub no_simulator: bool,
}

impl Parse for TestArgs {
    fn parse(input: &[TokenTree]) -> Result<Self> {
        let mut args = Self::default();
        let mut cursor = Cursor::new(input);

        // Parse comma-separated identifiers
        while !cursor.is_empty() {
            let ident = cursor.expect_ident()?;
            match ident.name.as_str() {
                "real_time" => args.real_time = true,
                "real_fs" => args.real_fs = true,
                "no_simulator" => args.no_simulator = true,
                // tokio's runtime options: the simulator has one deterministic executor.
                "flavor" | "worker_threads" => {
                    cursor.expect_op("=")?;
                    let boolean = cursor.eat_keyword("true").is_some()
                        || cursor.eat_keyword("false").is_some();
                    if !boolean {
                        cursor.expect_literal()?;
                    }
                }
                _ => {
                    return Err(Error::new(
                        ident.span,
                        format!(
                            "Unknown test attribute: '{ident}'. Valid attributes are: 'real_time', 'real_fs', 'no_simulator'"
                        ),
                    ));
                }
            }

            // Check for comma (optional for last argument)
            if !cursor.is_empty() {
                cursor.expect_op(",")?;
            }
        }

        Ok(args)
    }
}

/// tokio's runtime options for a test (`flavor = "multi_thread"`, `worker_threads = 2`), and
/// the simulator's options, which a native test ignores.
#[derive(Default)]
pub struct RuntimeOptions {
    pub multi_thread: bool,
    pub worker_threads: Option<usize>,
    pub start_paused: bool,
}

impl Parse for RuntimeOptions {
    fn parse(input: &[TokenTree]) -> Result<Self> {
        let mut options = Self::default();
        let mut cursor = Cursor::new(input);
        while !cursor.is_empty() {
            let ident = cursor.expect_ident()?;
            match ident.name.as_str() {
                "flavor" => {
                    cursor.expect_op("=")?;
                    let (flavor, literal) = cursor.expect_lit_str()?;
                    options.multi_thread = match flavor.as_str() {
                        "multi_thread" => true,
                        "current_thread" => false,
                        other => {
                            return Err(Error::new(
                                literal.span,
                                format!(
                                    "unknown flavor '{other}': expected multi_thread or current_thread"
                                ),
                            ));
                        }
                    };
                }
                "worker_threads" => {
                    cursor.expect_op("=")?;
                    let threads = cursor.expect_literal()?;
                    options.worker_threads = Some(
                        threads
                            .int_value()
                            .ok_or_else(|| Error::new(threads.span, "expected integer literal"))?,
                    );
                }
                "start_paused" => {
                    cursor.expect_op("=")?;
                    options.start_paused = if cursor.eat_keyword("true").is_some() {
                        true
                    } else if cursor.eat_keyword("false").is_some() {
                        false
                    } else {
                        return Err(cursor.expected("boolean literal"));
                    };
                }
                "real_time" | "real_fs" | "no_simulator" => {}
                _ => {
                    return Err(Error::new(
                        ident.span,
                        format!(
                            "unknown test attribute '{ident}': expected flavor, worker_threads, start_paused, real_time, real_fs or no_simulator"
                        ),
                    ));
                }
            }
            if !cursor.is_empty() {
                cursor.expect_op(",")?;
            }
        }
        Ok(options)
    }
}

/// The crate a macro is exported for, which fixes the path its expansion names the runtime by.
///
/// Each macro is reached through one facade (`switchy_async::test`, `switchy::unsync::main`),
/// whose crate the caller depends on directly, so the path is a property of the macro, not of
/// the caller's manifest.
#[derive(Clone, Copy)]
pub enum Facade {
    /// `switchy_async`: `test`, `main`, `inject_yields`, `inject_yields_mod` and the Tokio
    /// wrappers.
    Async,
    /// The umbrella's `switchy::unsync`: `unsync_test` and `unsync_main`.
    Unsync,
    /// `crate`: the internal macros used inside `switchy_async` itself.
    Internal,
}

impl Facade {
    pub fn path(self) -> TokenStream {
        render(
            match self {
                Self::Async => "::switchy_async",
                Self::Unsync => "::switchy::unsync",
                Self::Internal => "crate",
            },
            &[],
        )
    }
}

/// Helper function to convert `TestArgs` to the internal token format.
///
/// Constructs the token stream that will be passed to `test_internal`,
/// combining the crate path, test arguments, and function tokens.
#[must_use]
pub fn build_test_tokens(
    crate_path: &TokenStream,
    args: &TestArgs,
    item_tokens: &TokenStream,
) -> TokenStream {
    let mut tokens = tokens!("@path = #crate_path;", crate_path);

    for (set, flag) in [
        (args.real_time, "real_time;"),
        (args.real_fs, "real_fs;"),
        (args.no_simulator, "no_simulator;"),
    ] {
        if set {
            tokens.extend(render(flag, &[]));
        }
    }

    tokens.extend(item_tokens.clone());
    tokens
}

/// The attributes to keep, as tokens.
fn kept<'a>(attrs: &'a [Attribute<'a>], keep: impl Fn(&Attribute<'_>) -> bool) -> TokenStream {
    attribute_tokens(attrs.iter().filter(|attr| keep(attr)))
}

/// `test_internal!`: the test function for `@path = ...; [flags;] fn`.
pub fn test_internal(input: &TokenStream) -> Result<TokenStream> {
    let input = TestWithPathInput::parse(input.trees())?;
    let crate_path = input.crate_path;
    // Without the simulator, time and the file system are already real.
    let use_real_time = input.use_real_time && SIMULATOR_ENABLED;
    let use_real_fs = input.use_real_fs && SIMULATOR_ENABLED;
    let input_fn = ItemFn::parse(input.function.trees())?;

    let fn_name = input_fn.sig.ident;
    let fn_block = input_fn.block;
    let fn_vis = input_fn.vis.tokens();
    let fn_inputs = &input_fn.sig.inputs.stream;
    let fn_output = input_fn.sig.output;

    // Extract any existing attributes except #[test]
    let filtered_attrs = kept(&input_fn.attrs, |attr| !attr.path_is("test"));

    // If no_simulator is set and the macro was compiled with simulator enabled,
    // generate a function without the test attribute to skip it
    if input.no_simulator {
        if SIMULATOR_ENABLED {
            // Skip the test by generating a non-test function - preserve async if present.
            // Filter out test-related attributes like #[serial] and #[parallel] from serial_test
            // since this function won't be a test. Keeping them would cause issues like
            // `future_not_send` warnings because #[serial] generates synchronization code
            // that expects the future to be Send.
            let skip_attrs = kept(&input_fn.attrs, |attr| {
                !attr.path_is("test") && !attr.path_is("serial") && !attr.path_is("parallel")
            });
            let async_token = input_fn.sig.asyncness;
            return Ok(tokens!(
                "#skip_attrs
                #[allow(dead_code)]
                #fn_vis #async_token fn #fn_name(#fn_inputs) #fn_output #fn_block",
                skip_attrs,
                fn_vis,
                async_token,
                fn_name,
                fn_inputs,
                fn_output,
                fn_block,
            ));
        }

        // Generate a normal test function - handle async properly: an async input uses its
        // body directly in `block_on`; a sync one keeps its signature.
        let signature = if input_fn.sig.asyncness.is_some() {
            tokens!("#fn_vis fn #fn_name()", fn_vis, fn_name)
        } else {
            tokens!(
                "#fn_vis fn #fn_name(#fn_inputs) #fn_output",
                fn_vis,
                fn_name,
                fn_inputs,
                fn_output
            )
        };
        return Ok(tokens!(
            "#filtered_attrs
            #[::core::prelude::v1::test]
            #signature {
                let rt = #crate_path::Builder::new().build().unwrap();
                rt.block_on(async move #fn_block)
            }",
            filtered_attrs,
            signature,
            crate_path,
            fn_block,
        ));
    }

    // Determine the correct paths for fs and time modules based on crate_path
    let (fs_path, time_path) = match crate_path.compact_string().as_str() {
        // Direct invocation from switchy_async or internal tests: use the fs/time crates
        // directly, for packages that only depend on switchy_async.
        "switchy_async" | "::switchy_async" | "crate" => {
            (render("switchy_fs", &[]), render("switchy_time", &[]))
        }
        // The umbrella: switchy::fs, not switchy::unsync::fs.
        "switchy::unsync" | "::switchy::unsync" => {
            (render("switchy::fs", &[]), render("switchy::time", &[]))
        }
        // Some other crate that might have its own fs/time modules
        _ => (
            tokens!("#crate_path::fs", crate_path),
            tokens!("#crate_path::time", crate_path),
        ),
    };

    let mut body = tokens!(
        "let rt = #crate_path::Builder::new().build().unwrap();
        rt.block_on(async move #fn_block)",
        crate_path,
        fn_block,
    );
    if use_real_fs {
        body = tokens!(
            "#fs_path::simulator::with_real_fs(|| { #body })",
            fs_path,
            body
        );
    }
    if use_real_time {
        body = tokens!(
            "#time_path::simulator::with_real_time(|| { #body })",
            time_path,
            body
        );
    }

    Ok(tokens!(
        "#filtered_attrs
        #[::core::prelude::v1::test]
        #fn_vis fn #fn_name(#fn_inputs) #fn_output {
            #body
        }",
        filtered_attrs,
        fn_vis,
        fn_name,
        fn_inputs,
        fn_output,
        body,
    ))
}

/// A test attribute (`test`, `unsync_test`, `internal_test`): its arguments and function as
/// `test_internal!` input for `facade`.
pub fn test(facade: Facade, args: &TokenStream, item: &TokenStream) -> Result<TokenStream> {
    let test_args = if args.is_empty() {
        TestArgs::default()
    } else {
        TestArgs::parse(args.trees())?
    };
    test_internal(&build_test_tokens(&facade.path(), &test_args, item))
}

/// `tokio_test_wrapper`: a test running its body on a `switchy_async` runtime built with the
/// Tokio runtime options.
pub fn tokio_test_wrapper(args: &TokenStream, item: &TokenStream) -> Result<TokenStream> {
    let runtime_options = RuntimeOptions::parse(args.trees())?;
    let input_fn = ItemFn::parse(item.trees())?;

    let fn_name = input_fn.sig.ident;
    let fn_block = input_fn.block;
    let fn_vis = input_fn.vis.tokens();
    let fn_output = input_fn.sig.output;

    // Extract any existing attributes except #[test]
    let filtered_attrs = kept(&input_fn.attrs, |attr| !attr.path_is("test"));

    let runtime_path = Facade::Async.path();
    let flavor = runtime_options.multi_thread.then(|| {
        tokens!(
            "builder.flavor(#runtime_path::RuntimeFlavor::MultiThread);",
            runtime_path
        )
    });
    let workers = runtime_options
        .worker_threads
        .map(|threads| tokens!("builder.worker_threads(#threads);", threads));
    let paused = runtime_options
        .start_paused
        .then(|| render("builder.start_paused(true);", &[]));

    Ok(tokens!(
        r#"#filtered_attrs
        #[::core::prelude::v1::test]
        #fn_vis fn #fn_name() #fn_output {
            let rt = {
                let mut builder = #runtime_path::Builder::new();
                #flavor
                #workers
                #paused
                builder.build()
            }
            .expect("Failed to build runtime");
            rt.block_on(async move #fn_block)
        }"#,
        filtered_attrs,
        fn_vis,
        fn_name,
        fn_output,
        runtime_path,
        flavor,
        workers,
        paused,
        fn_block,
    ))
}

/// Represents the parsed input to a main macro with crate path.
///
/// This struct captures the complete configuration for a runtime main function,
/// including the runtime path and optional configuration parameters.
pub struct MainWithPathInput {
    pub crate_path: TokenStream,
    /// The function's tokens (parsed with [`ItemFn::parse`]).
    pub function: TokenStream,
}

impl Parse for MainWithPathInput {
    fn parse(input: &[TokenTree]) -> Result<Self> {
        // Parse: @path = ::some::path; async fn main() { ... }
        let mut cursor = Cursor::new(input);
        let crate_path = parse_path_prefix(&mut cursor)?;
        let function = TokenStream::from(cursor.take_rest());
        ItemFn::parse(function.trees())?;
        Ok(Self {
            crate_path,
            function,
        })
    }
}

/// Helper function to build the internal token format of `main_internal!`, combining the
/// crate path and function tokens. (Main attributes take no arguments; any given are
/// ignored.)
#[must_use]
pub fn build_main_tokens(crate_path: &TokenStream, item_tokens: &TokenStream) -> TokenStream {
    tokens!("@path = #crate_path; #item_tokens", crate_path, item_tokens)
}

/// A `main` function running `body` on the runtime at `runtime_path`.
fn main_tokens(runtime_path: &TokenStream, input_fn: &ItemFn<'_>) -> TokenStream {
    let fn_name = input_fn.sig.ident;
    let fn_block = input_fn.block;
    let fn_vis = input_fn.vis.tokens();
    let fn_output = input_fn.sig.output;

    // Extract any existing attributes except #[main]
    let filtered_attrs = kept(&input_fn.attrs, |attr| !attr.path_is("main"));

    tokens!(
        r#"#filtered_attrs
        #fn_vis fn #fn_name() #fn_output {
            let rt = #runtime_path::Builder::new().build().expect("Failed to build runtime");
            let result = rt.block_on(async move #fn_block);
            rt.wait().expect("Runtime wait failed");
            result
        }"#,
        filtered_attrs,
        fn_vis,
        fn_name,
        fn_output,
        runtime_path,
        fn_block,
    )
}

/// `main_internal!`: the `main` function for `@path = ...; fn`.
pub fn main_internal(input: &TokenStream) -> Result<TokenStream> {
    let input = MainWithPathInput::parse(input.trees())?;
    let input_fn = ItemFn::parse(input.function.trees())?;
    Ok(main_tokens(&input.crate_path, &input_fn))
}

/// A main attribute (`main`, `unsync_main`, `internal_main`) for `facade`.
pub fn main(facade: Facade, item: &TokenStream) -> Result<TokenStream> {
    main_internal(&build_main_tokens(&facade.path(), item))
}

/// `tokio_main_wrapper`: a `main` running its body on a `switchy_async` runtime.
pub fn tokio_main_wrapper(item: &TokenStream) -> Result<TokenStream> {
    let input_fn = ItemFn::parse(item.trees())?;
    Ok(main_tokens(&Facade::Async.path(), &input_fn))
}
