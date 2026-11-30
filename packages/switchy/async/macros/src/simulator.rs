//! Simulator-specific macro implementations.
//!
//! This module provides the internal implementations for `select!`, `join!`, and `try_join!`
//! macros when the simulator feature is enabled. These implementations provide 100% compatibility
//! with their tokio counterparts while integrating with the simulator runtime.

use proc_macro::TokenStream;
use proc_macro2::TokenStream as TokenStream2;
use quote::{ToTokens, quote};
use syn::{
    Expr, Pat, Token,
    parse::{Parse, ParseStream, Result as ParseResult},
    parse_macro_input,
};

// ============================================================================
// select! macro implementation for simulator mode
// ============================================================================

/// Internal: Transforms select macro input into a fused futures select call.
///
/// This function parses the input tokens as `SelectWithPathInput`, extracts the crate path
/// and branches, wraps each future with `.fuse()` for safe polling, and generates either
/// a `select!` or `select_biased!` macro call depending on the input configuration.
///
/// This provides 100% `tokio::select!` compatibility while automatically fusing
/// futures/streams for the simulator runtime.
///
/// **Note:** This is an internal implementation detail of `switchy_async` and should not
/// be called directly. Use the `select!` macro from `switchy_async` instead.
///
/// # Errors
///
/// * Expands to `compile_error!` when the input tokens do not match the expected
///   `@path = ...;` prefixed `select!` branch syntax.
pub fn select_internal(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as SelectWithPathInput);
    expand_select(&input.crate_path, input.select_input).into()
}

/// Removes `mut` and `ref` from a pattern's bindings, so it can test a reference to the value
/// (as `tokio::select!` does before it moves the value into the real pattern).
struct CleanPattern;

impl syn::visit_mut::VisitMut for CleanPattern {
    fn visit_pat_ident_mut(&mut self, pat: &mut syn::PatIdent) {
        pat.mutability = None;
        pat.by_ref = None;
        syn::visit_mut::visit_pat_ident_mut(self, pat);
    }

    fn visit_pat_reference_mut(&mut self, pat: &mut syn::PatReference) {
        pat.mutability = None;
        syn::visit_mut::visit_pat_reference_mut(self, pat);
    }
}

/// The expansion of `select!`, with no dependency but `core` and the crate's
/// `__private_select_start` and `task::maybe_yield`.
///
/// A non-biased select first draws the branch it polls first from `__private_select_start`
/// (under the simulator, the run's seeded generator); a biased one starts at the first. Then
/// every precondition is evaluated, then every branch future created, in order. Each poll polls the enabled branches in that order and completes with the
/// first whose output matches its pattern; one that completes with an output its pattern
/// rejects is disabled, as is one whose precondition is false. With every branch disabled the
/// `else` branch runs (or the select panics without one).
#[allow(clippy::too_many_lines)]
fn expand_select(crate_path: &TokenStream2, select_input: SelectInput) -> TokenStream2 {
    use syn::visit_mut::VisitMut as _;

    let SelectInput {
        biased,
        branches,
        else_branch,
    } = select_input;
    let count = branches.len();
    let futs: Vec<syn::Ident> = (0..count)
        .map(|i| quote::format_ident!("__switchy_select_fut_{i}"))
        .collect();
    let enabled: Vec<syn::Ident> = (0..count)
        .map(|i| quote::format_ident!("__switchy_select_enabled_{i}"))
        .collect();
    let variants: Vec<syn::Ident> = (0..count).map(|i| quote::format_ident!("_{i}")).collect();
    let generics: Vec<syn::Ident> = (0..count).map(|i| quote::format_ident!("T{i}")).collect();

    // Creating branch `i`: its future, then its precondition.
    // As `tokio::select!`: every precondition first, then every branch future (a disabled
    // branch's future is still created, never polled).
    let guards = (0..count).map(|i| {
        let en = &enabled[i];
        let guard = branches[i]
            .guard
            .as_ref()
            .map_or_else(|| quote! { true }, |g| quote! { #g });
        quote! { let #en: bool = #guard; }
    });
    let futures = (0..count).map(|i| {
        let fut = &futs[i];
        let future = &branches[i].future;
        quote! { let mut #fut = ::core::pin::pin!(#future); }
    });
    let creates = quote! { #(#guards)* #(#futures)* };
    let start = if biased || count <= 1 {
        quote! { 0_usize }
    } else {
        quote! { #crate_path::__private_select_start(#count) }
    };

    let checks: Vec<syn::Ident> = (0..count)
        .map(|i| quote::format_ident!("__switchy_select_check_{i}"))
        .collect();
    let check_generics: Vec<syn::Ident> =
        (0..count).map(|i| quote::format_ident!("C{i}")).collect();
    // Whether branch `i`'s output matches its pattern. A closure (its own type parameter of
    // the select's future), not a fn pointer: a `for<'a> fn(&'a Output)` type would put the
    // output's type (perhaps holding async blocks) under a binder, which the compiler cannot
    // always prove `Send` for.
    let check_fns = (0..count).map(|i| {
        let check_field = &checks[i];
        let fut = &futs[i];
        let mut check = branches[i].pattern.clone();
        CleanPattern.visit_pat_mut(&mut check);
        quote! {
            #[allow(unused_variables, clippy::redundant_pattern_matching)]
            let #check_field = #crate_path::__private_select_check(
                &#fut,
                |__switchy_out| ::core::matches!(__switchy_out, #check),
            );
        }
    });

    // Polling branch `i` inside the select's future.
    let polls = (0..count).map(|i| {
        let fut = &futs[i];
        let en = &enabled[i];
        let variant = &variants[i];
        let checks = &checks[i];
        quote! {
            #i => {
                if !__switchy_this.#en {
                    continue;
                }
                match ::core::future::Future::poll(__switchy_this.#fut.as_mut(), __switchy_cx) {
                    ::core::task::Poll::Ready(__switchy_out) => {
                        __switchy_this.#en = false;
                        if !(__switchy_this.#checks)(&__switchy_out) {
                            continue;
                        }
                        return ::core::task::Poll::Ready(__SwitchySelectOut::#variant(__switchy_out));
                    }
                    ::core::task::Poll::Pending => {
                        __switchy_pending = true;
                    }
                }
            }
        }
    });

    let arms = branches.iter().zip(&variants).map(|(branch, variant)| {
        let pattern = &branch.pattern;
        let handler = &branch.handler;
        quote! { __SwitchySelectOut::#variant(#pattern) => { #handler } }
    });
    let else_arm = else_branch.map_or_else(
        || {
            quote! {
                __SwitchySelectOut::Disabled => {
                    ::core::panic!("all branches are disabled and there is no else branch")
                }
            }
        },
        |handler| quote! { __SwitchySelectOut::Disabled => { #handler } },
    );
    let poll_loop = if count == 0 {
        quote! {}
    } else {
        quote! {
            for __switchy_i in 0..#count {
                #[allow(clippy::modulo_one)]
                let __switchy_branch = (__switchy_this.start + __switchy_i) % #count;
                match __switchy_branch {
                    #(#polls)*
                    _ => ::core::unreachable!("select branch index"),
                }
            }
        }
    };
    let output_ty = if generics.is_empty() {
        quote! { __SwitchySelectOut }
    } else {
        quote! { __SwitchySelectOut<#(#generics),*> }
    };

    quote! {
        {
            #[allow(dead_code, non_camel_case_types)]
            enum #output_ty {
                #(#variants(#generics),)*
                Disabled,
            }
            // The branch futures live only in this block: they are dropped before the handler
            // runs, so it may use what they borrowed.
            // Matched directly (not bound first), so no binding outlives the handler.
            #[allow(
                unreachable_code,
                unreachable_patterns,
                unused_braces,
                clippy::match_single_binding,
                clippy::significant_drop_in_scrutinee
            )]
            let __switchy_select_output = match {
                // A named future (not a closure), so `Send` is checked on plain fields.
                #[allow(non_camel_case_types)]
                struct __SwitchySelect<'__switchy, #(#generics: ::core::future::Future,)* #(#check_generics),*> {
                    start: usize,
                    #(#futs: ::core::pin::Pin<&'__switchy mut #generics>,)*
                    #(#enabled: bool,)*
                    #(#checks: #check_generics,)*
                }
                impl<
                    '__switchy,
                    #(#generics: ::core::future::Future,)*
                    #(#check_generics: ::core::ops::FnMut(&<#generics as ::core::future::Future>::Output) -> bool + ::core::marker::Unpin),*
                > ::core::future::Future
                    for __SwitchySelect<'__switchy, #(#generics,)* #(#check_generics),*>
                {
                    type Output = __SwitchySelectOut<#(<#generics as ::core::future::Future>::Output),*>;

                    #[allow(clippy::too_many_lines, unused_mut)]
                    fn poll(
                        self: ::core::pin::Pin<&mut Self>,
                        __switchy_cx: &mut ::core::task::Context<'_>,
                    ) -> ::core::task::Poll<Self::Output> {
                        let __switchy_this = self.get_mut();
                        let mut __switchy_pending = false;
                        #poll_loop
                        if __switchy_pending {
                            ::core::task::Poll::Pending
                        } else {
                            ::core::task::Poll::Ready(__SwitchySelectOut::Disabled)
                        }
                    }
                }
                let __switchy_start: usize = #start;
                #creates
                #(#check_fns)*
                __SwitchySelect {
                    start: __switchy_start,
                    #(#futs: #futs,)*
                    #(#enabled: #enabled,)*
                    #(#checks: #checks,)*
                }
                .await
            } {
                #(#arms)*
                #else_arm
                #[allow(unreachable_patterns)]
                _ => ::core::unreachable!("select! output did not match its branch pattern"),
            };
            // Once a branch has completed and its handler has run, give other tasks a chance
            // (with the run's yield probability under the simulator), as `#[inject_yields]` does
            // after an `.await`. A handler that leaves (`return`, `break`, `?`) skips it.
            #[allow(unreachable_code)]
            let () = #crate_path::task::maybe_yield().await;
            #[allow(unreachable_code)]
            __switchy_select_output
        }
    }
}

/// Represents the parsed input to a `select!` macro with crate path.
///
/// This struct captures both the crate path for generating qualified paths
/// and the parsed select branches.
struct SelectWithPathInput {
    crate_path: TokenStream2,
    select_input: SelectInput,
}

/// Represents the parsed input to a `select!` macro.
///
/// Contains the biased flag and all branches to be selected over.
struct SelectInput {
    biased: bool,
    branches: Vec<SelectBranch>,
    else_branch: Option<TokenStream2>,
}

/// Represents a single branch in a `select!` macro.
///
/// Each branch consists of a pattern, future expression, handler code,
/// and an optional guard condition.
struct SelectBranch {
    pattern: Pat,
    future: Expr,
    handler: TokenStream2,
    guard: Option<Expr>,
}

fn parse_path_tokens(input: ParseStream) -> ParseResult<TokenStream2> {
    let mut tokens = TokenStream2::new();
    while !input.peek(Token![;]) {
        let token: proc_macro2::TokenTree = input.parse()?;
        tokens.extend([token]);
    }
    Ok(tokens)
}

impl Parse for SelectWithPathInput {
    fn parse(input: ParseStream) -> ParseResult<Self> {
        // Parse: (@path ::some::path) (normal_select_syntax)
        let _: Token![@] = input.parse()?;
        let _path_ident: syn::Ident = input.parse()?; // Should be "path"
        let _: Token![=] = input.parse()?;
        let crate_path = parse_path_tokens(input)?;
        let _: Token![;] = input.parse()?;
        let select_input: SelectInput = input.parse()?;

        Ok(Self {
            crate_path,
            select_input,
        })
    }
}

impl Parse for SelectInput {
    fn parse(input: ParseStream) -> ParseResult<Self> {
        let mut biased = false;
        let mut branches = Vec::new();

        // Check for biased keyword
        if input.peek(syn::Ident) {
            let ident: syn::Ident = input.fork().parse()?;
            if ident == "biased" {
                let _: syn::Ident = input.parse()?;
                let _: Token![;] = input.parse()?;
                biased = true;
            }
        }

        // Parse branches
        let mut else_branch = None;
        while !input.is_empty() {
            if input.peek(Token![else]) {
                let _: Token![else] = input.parse()?;
                let _: Token![=>] = input.parse()?;
                let handler = if input.peek(syn::token::Brace) {
                    input.parse::<syn::Block>()?.to_token_stream()
                } else {
                    input.parse::<Expr>()?.to_token_stream()
                };
                else_branch = Some(handler);
            } else {
                let branch = input.parse::<SelectBranch>()?;
                branches.push(branch);
            }

            // Handle optional trailing comma
            if input.peek(Token![,]) {
                let _: Token![,] = input.parse()?;
            }
        }

        Ok(Self {
            biased,
            branches,
            else_branch,
        })
    }
}

impl Parse for SelectBranch {
    fn parse(input: ParseStream) -> ParseResult<Self> {
        // Parse: pattern = future [, if guard] => handler
        let pattern = Pat::parse_single(input)?;
        let _: Token![=] = input.parse()?;
        let future: Expr = input.parse()?;

        // Check for optional guard condition
        let guard = if input.peek(Token![,]) && input.peek2(Token![if]) {
            let _: Token![,] = input.parse()?;
            let _: Token![if] = input.parse()?;
            Some(input.parse::<Expr>()?)
        } else {
            None
        };

        let _: Token![=>] = input.parse()?;

        // Parse the handler - this can be an expression or a block
        let handler = if input.peek(syn::token::Brace) {
            // Parse as a block
            let block: syn::Block = input.parse()?;
            block.to_token_stream()
        } else {
            // Parse as an expression
            let expr: Expr = input.parse()?;
            expr.to_token_stream()
        };

        Ok(Self {
            pattern,
            future,
            handler,
            guard,
        })
    }
}

// ============================================================================
// join! and try_join! macro implementations for simulator mode
// ============================================================================

/// Internal: Transforms join macro input into a futures join call.
///
/// This function parses the input tokens as `JoinWithPathInput`, extracts the crate path
/// and list of futures, and generates a `futures::join!` macro call with the provided futures.
///
/// This provides 100% `tokio::join!` compatibility for the simulator runtime.
///
/// **Note:** This is an internal implementation detail of `switchy_async` and should not
/// be called directly. Use the `join!` macro from `switchy_async` instead.
///
/// # Errors
///
/// * Expands to `compile_error!` when the input tokens do not match the expected
///   `@path = ...;` prefixed `join!` argument syntax.
pub fn join_internal(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as JoinWithPathInput);
    let crate_path = input.crate_path;
    let futures = input.futures;

    expand_join(&crate_path, &futures, false).into()
}

/// Internal: Transforms `try_join` macro input into a futures `try_join` call.
///
/// This function parses the input tokens as `JoinWithPathInput`, extracts the crate path
/// and list of futures, and generates a `futures::try_join!` macro call with the provided futures.
///
/// This provides 100% `tokio::try_join!` compatibility for the simulator runtime.
///
/// **Note:** This is an internal implementation detail of `switchy_async` and should not
/// be called directly. Use the `try_join!` macro from `switchy_async` instead.
///
/// # Errors
///
/// * Expands to `compile_error!` when the input tokens do not match the expected
///   `@path = ...;` prefixed `try_join!` argument syntax.
pub fn try_join_internal(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as JoinWithPathInput);
    let crate_path = input.crate_path;
    let futures = input.futures;

    expand_join(&crate_path, &futures, true).into()
}

/// The expansion of `join!` (or `try_join!`): every future polled, in order, on each poll of
/// the join, until all completed (or, for `try_join!`, one failed: its error is returned at
/// once and the others are dropped).
fn expand_join(crate_path: &TokenStream2, futures: &[Expr], try_join: bool) -> TokenStream2 {
    let _ = crate_path;
    let futs: Vec<syn::Ident> = (0..futures.len())
        .map(|i| quote::format_ident!("__switchy_join_fut_{i}"))
        .collect();
    let outs: Vec<syn::Ident> = (0..futures.len())
        .map(|i| quote::format_ident!("__switchy_join_out_{i}"))
        .collect();
    let polls = futs.iter().zip(&outs).map(|(fut, out)| {
        let store = if try_join {
            quote! {
                match __switchy_value {
                    ::core::result::Result::Ok(__switchy_ok) => {
                        #out = ::core::option::Option::Some(__switchy_ok);
                    }
                    ::core::result::Result::Err(__switchy_err) => {
                        return ::core::task::Poll::Ready(::core::result::Result::Err(__switchy_err));
                    }
                }
            }
        } else {
            quote! { #out = ::core::option::Option::Some(__switchy_value); }
        };
        quote! {
            if #out.is_none() {
                match ::core::future::Future::poll(#fut.as_mut(), __switchy_cx) {
                    ::core::task::Poll::Ready(__switchy_value) => { #store }
                    ::core::task::Poll::Pending => { __switchy_pending = true; }
                }
            }
        }
    });
    let takes = outs.iter().map(|out| {
        quote! { #out.take().expect("joined future completed") }
    });
    let done = if try_join {
        quote! { ::core::result::Result::Ok((#(#takes,)*)) }
    } else {
        quote! { (#(#takes,)*) }
    };
    quote! {
        {
            #(let mut #futs = ::core::pin::pin!(#futures);)*
            #(let mut #outs = ::core::option::Option::None;)*
            ::core::future::poll_fn(|__switchy_cx| {
                let mut __switchy_pending = false;
                #(#polls)*
                if __switchy_pending {
                    return ::core::task::Poll::Pending;
                }
                ::core::task::Poll::Ready(#done)
            })
            .await
        }
    }
}

/// Represents the parsed input to a `join!/try_join!` macro with crate path.
///
/// Contains the crate path for generating qualified paths and the list
/// of futures to join.
struct JoinWithPathInput {
    crate_path: TokenStream2,
    futures: Vec<Expr>,
}

impl Parse for JoinWithPathInput {
    fn parse(input: ParseStream) -> ParseResult<Self> {
        // Parse: (@path ::some::path) future1, future2, ...
        let _: Token![@] = input.parse()?;
        let _path_ident: syn::Ident = input.parse()?; // Should be "path"
        let _: Token![=] = input.parse()?;
        let crate_path = parse_path_tokens(input)?;
        let _: Token![;] = input.parse()?;

        let mut futures = Vec::new();
        while !input.is_empty() {
            futures.push(input.parse::<Expr>()?);
            if !input.is_empty() {
                let _: Token![,] = input.parse()?;
            }
        }

        Ok(Self {
            crate_path,
            futures,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use quote::quote;

    /// Tests parsing of `SelectInput` with a single branch.
    #[::core::prelude::v1::test]
    fn select_input_single_branch() {
        let input = quote! {
            result = async_operation() => {
                println!("Operation completed: {:?}", result);
            }
        };
        let select: SelectInput = syn::parse2(input).expect("Failed to parse SelectInput");

        assert!(!select.biased, "Should not be biased");
        assert_eq!(select.branches.len(), 1, "Should have one branch");
    }

    /// Tests parsing of `SelectInput` with multiple branches.
    #[::core::prelude::v1::test]
    fn select_input_multiple_branches() {
        let input = quote! {
            result1 = future1() => { handle1(); },
            result2 = future2() => { handle2(); },
            result3 = future3() => { handle3(); }
        };
        let select: SelectInput = syn::parse2(input).expect("Failed to parse SelectInput");

        assert!(!select.biased, "Should not be biased");
        assert_eq!(select.branches.len(), 3, "Should have three branches");
    }

    /// Tests parsing of `SelectInput` with biased selection.
    #[::core::prelude::v1::test]
    fn select_input_biased() {
        let input = quote! {
            biased;
            result1 = future1() => { handle1(); },
            result2 = future2() => { handle2(); }
        };
        let select: SelectInput = syn::parse2(input).expect("Failed to parse biased SelectInput");

        assert!(select.biased, "Should be biased");
        assert_eq!(select.branches.len(), 2, "Should have two branches");
    }

    /// Tests parsing of `SelectBranch` with a guard condition.
    #[::core::prelude::v1::test]
    fn select_branch_with_guard() {
        let input = quote! {
            result = future(), if result.is_ok() => { handle(); }
        };
        let branch: SelectBranch = syn::parse2(input).expect("Failed to parse SelectBranch");

        assert!(
            branch.guard.is_some(),
            "Branch should have a guard condition"
        );
    }

    /// Tests parsing of `SelectBranch` without a guard condition.
    #[::core::prelude::v1::test]
    fn select_branch_without_guard() {
        let input = quote! {
            value = some_future() => { process(value); }
        };
        let branch: SelectBranch =
            syn::parse2(input).expect("Failed to parse SelectBranch without guard");

        assert!(branch.guard.is_none(), "Branch should not have a guard");
    }

    /// Tests parsing of `SelectBranch` with a block handler.
    #[::core::prelude::v1::test]
    fn select_branch_block_handler() {
        let input = quote! {
            x = compute() => {
                println!("Got: {}", x);
                process(x);
            }
        };
        let branch: SelectBranch =
            syn::parse2(input).expect("Failed to parse SelectBranch with block");

        // The handler should contain the block tokens
        let handler_str = branch.handler.to_string();
        assert!(
            handler_str.contains("println"),
            "Handler should contain block code"
        );
    }

    /// Tests parsing of `SelectBranch` with an expression handler.
    #[::core::prelude::v1::test]
    fn select_branch_expression_handler() {
        let input = quote! {
            result = operation() => result.unwrap()
        };
        let branch: SelectBranch =
            syn::parse2(input).expect("Failed to parse SelectBranch with expression");

        let handler_str = branch.handler.to_string();
        assert!(
            handler_str.contains("unwrap"),
            "Handler should contain expression"
        );
    }

    /// Tests parsing of `SelectWithPathInput` with a basic path and branches.
    #[::core::prelude::v1::test]
    fn select_with_path_input_basic() {
        let input = quote! {
            @path = crate;
            value = future1() => { handle(); }
        };
        let parsed: SelectWithPathInput =
            syn::parse2(input).expect("Failed to parse SelectWithPathInput");

        assert_eq!(parsed.crate_path.to_string(), "crate");
        assert_eq!(parsed.select_input.branches.len(), 1);
    }

    /// Tests parsing of `SelectWithPathInput` with custom path and biased selection.
    #[::core::prelude::v1::test]
    fn select_with_path_input_biased() {
        let input = quote! {
            @path = switchy_async::futures;
            biased;
            a = fut_a() => {},
            b = fut_b() => {}
        };
        let parsed: SelectWithPathInput =
            syn::parse2(input).expect("Failed to parse SelectWithPathInput with biased");

        assert!(parsed.select_input.biased);
        assert_eq!(parsed.select_input.branches.len(), 2);
    }

    /// Tests parsing of `JoinWithPathInput` with a single future.
    #[::core::prelude::v1::test]
    fn join_with_path_input_single() {
        let input = quote! {
            @path = crate;
            future1()
        };
        let parsed: JoinWithPathInput =
            syn::parse2(input).expect("Failed to parse JoinWithPathInput with single future");

        assert_eq!(parsed.futures.len(), 1, "Should have one future");
    }

    /// Tests parsing of `JoinWithPathInput` with multiple futures.
    #[::core::prelude::v1::test]
    fn join_with_path_input_multiple() {
        let input = quote! {
            @path = switchy_async;
            async { 1 },
            async { 2 },
            async { 3 },
            async { 4 }
        };
        let parsed: JoinWithPathInput =
            syn::parse2(input).expect("Failed to parse JoinWithPathInput with multiple futures");

        assert_eq!(parsed.futures.len(), 4, "Should have four futures");
    }

    /// Tests parsing of `JoinWithPathInput` with complex future expressions.
    #[::core::prelude::v1::test]
    fn join_with_path_input_complex_futures() {
        let input = quote! {
            @path = crate;
            fetch_user(id),
            fetch_posts(user_id),
            calculate_stats()
        };
        let parsed: JoinWithPathInput =
            syn::parse2(input).expect("Failed to parse JoinWithPathInput with complex futures");

        assert_eq!(parsed.futures.len(), 3, "Should have three futures");
    }

    /// Tests parsing of `JoinWithPathInput` with trailing comma.
    #[::core::prelude::v1::test]
    fn join_with_path_input_trailing_comma() {
        let input = quote! {
            @path = my_crate::runtime;
            future1(),
            future2(),
        };
        let parsed: JoinWithPathInput =
            syn::parse2(input).expect("Failed to parse JoinWithPathInput with trailing comma");

        assert_eq!(parsed.futures.len(), 2, "Should have two futures");
    }

    /// Tests that `SelectWithPathInput` requires `@path` parameter.
    #[::core::prelude::v1::test]
    fn select_with_path_input_missing_path() {
        let input = quote! {
            result = future() => {}
        };
        let result = syn::parse2::<SelectWithPathInput>(input);

        assert!(
            result.is_err(),
            "Parsing should fail without @path parameter"
        );
    }

    /// Tests that `JoinWithPathInput` requires `@path` parameter.
    #[::core::prelude::v1::test]
    fn join_with_path_input_missing_path() {
        let input = quote! {
            future1(), future2()
        };
        let result = syn::parse2::<JoinWithPathInput>(input);

        assert!(
            result.is_err(),
            "Parsing should fail without @path parameter"
        );
    }

    /// Tests parsing of `SelectInput` with complex patterns.
    #[::core::prelude::v1::test]
    fn select_input_complex_patterns() {
        let input = quote! {
            Ok(value) = result_future() => { process(value); },
            Some(data) = option_future() => { handle(data); },
            _ = default_future() => { fallback(); }
        };
        let select: SelectInput =
            syn::parse2(input).expect("Failed to parse SelectInput with complex patterns");

        assert_eq!(select.branches.len(), 3, "Should have three branches");
    }

    /// Tests that empty `JoinWithPathInput` (no futures) is handled.
    #[::core::prelude::v1::test]
    fn join_with_path_input_empty() {
        let input = quote! {
            @path = crate;
        };
        let parsed: JoinWithPathInput =
            syn::parse2(input).expect("Failed to parse empty JoinWithPathInput");

        assert_eq!(
            parsed.futures.len(),
            0,
            "Should have zero futures (though unusual)"
        );
    }
}
