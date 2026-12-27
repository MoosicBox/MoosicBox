//! Simulator-specific macro implementations.
//!
//! This module provides the internal implementations for `select!`, `join!`, and `try_join!`
//! macros when the simulator feature is enabled. These implementations provide 100% compatibility
//! with their tokio counterparts while integrating with the simulator runtime.

use switchy_macro_toolkit::{
    Cursor, Delimiter, Error, Ident, Result, Span, TokenStream, TokenTree, render, separated,
    tokens,
};

use crate::Parse;
use crate::runtime::parse_path_prefix;

// ============================================================================
// select! macro implementation for simulator mode
// ============================================================================

/// Internal: Transforms select macro input into the select future.
///
/// This parses the input tokens as `SelectWithPathInput`, extracts the crate path and
/// branches, and expands them with [`expand_select`].
///
/// **Note:** This is an internal implementation detail of `switchy_async` and should not
/// be called directly. Use the `select!` macro from `switchy_async` instead.
///
/// # Errors
///
/// * When the input tokens do not match the expected `@path = ...;` prefixed `select!`
///   branch syntax.
pub fn select_internal(input: &TokenStream) -> Result<TokenStream> {
    let input = SelectWithPathInput::parse(input.trees())?;
    Ok(expand_select(&input.crate_path, input.select_input))
}

/// Removes `mut` and `ref` from a pattern's bindings, so it can test a reference to the value
/// (as `tokio::select!` does before it moves the value into the real pattern). Macro
/// invocations in the pattern are left as they are.
fn clean_pattern(pattern: &[TokenTree]) -> TokenStream {
    let mut out: Vec<TokenTree> = Vec::with_capacity(pattern.len());
    for tree in pattern {
        match tree {
            TokenTree::Ident(ident) if ident.name == "mut" || ident.name == "ref" => {}
            TokenTree::Group(group) => {
                let macro_call = matches!(
                    out.as_slice(),
                    [.., TokenTree::Ident(_), TokenTree::Punct(bang)] if bang.ch == '!'
                );
                let mut group = group.clone();
                if !macro_call {
                    group.stream = clean_pattern(group.stream.trees());
                }
                out.push(TokenTree::Group(group));
            }
            tree => out.push(tree.clone()),
        }
    }
    TokenStream::from(out)
}

/// `<prefix><i>` for each branch.
fn numbered(prefix: &str, count: usize) -> Vec<Ident> {
    (0..count)
        .map(|i| Ident::new(format!("{prefix}{i}"), Span::call_site()))
        .collect()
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
fn expand_select(crate_path: &TokenStream, select_input: SelectInput) -> TokenStream {
    let SelectInput {
        biased,
        branches,
        else_branch,
    } = select_input;
    let count = branches.len();
    let futs = numbered("__switchy_select_fut_", count);
    let enabled = numbered("__switchy_select_enabled_", count);
    let variants = numbered("_", count);
    let generics = numbered("T", count);
    let checks = numbered("__switchy_select_check_", count);
    let check_generics = numbered("C", count);

    // Creating branch `i`: its future, then its precondition.
    // As `tokio::select!`: every precondition first, then every branch future (a disabled
    // branch's future is still created, never polled).
    let guards: TokenStream = branches
        .iter()
        .zip(&enabled)
        .map(|(branch, en)| {
            let guard = branch.guard.clone().unwrap_or_else(|| render("true", &[]));
            tokens!("let #en: bool = #guard;", en, guard)
        })
        .collect();
    let futures: TokenStream = branches
        .iter()
        .zip(&futs)
        .map(|(branch, fut)| {
            let future = &branch.future;
            tokens!("let mut #fut = ::core::pin::pin!(#future);", fut, future)
        })
        .collect();
    let start = if biased || count <= 1 {
        render("0_usize", &[])
    } else {
        tokens!(
            "#crate_path::__private_select_start(#count)",
            crate_path,
            count
        )
    };

    // Whether branch `i`'s output matches its pattern. A closure (its own type parameter of
    // the select's future), not a fn pointer: a `for<'a> fn(&'a Output)` type would put the
    // output's type (perhaps holding async blocks) under a binder, which the compiler cannot
    // always prove `Send` for.
    let check_fns: TokenStream = branches
        .iter()
        .zip(checks.iter().zip(&futs))
        .map(|(branch, (check_field, fut))| {
            let check = clean_pattern(branch.pattern.trees());
            tokens!(
                "#[allow(unused_variables, clippy::redundant_pattern_matching)]
                let #check_field = #crate_path::__private_select_check(
                    &#fut,
                    |__switchy_out| ::core::matches!(__switchy_out, #check),
                );",
                check_field,
                crate_path,
                fut,
                check,
            )
        })
        .collect();

    // Polling branch `i` inside the select's future.
    let polls: TokenStream = (0..count)
        .map(|i| {
            let (fut, en, variant, check) = (&futs[i], &enabled[i], &variants[i], &checks[i]);
            tokens!(
                "#i => {
                    if !__switchy_this.#en {
                        continue;
                    }
                    match ::core::future::Future::poll(__switchy_this.#fut.as_mut(), __switchy_cx) {
                        ::core::task::Poll::Ready(__switchy_out) => {
                            __switchy_this.#en = false;
                            if !(__switchy_this.#check)(&__switchy_out) {
                                continue;
                            }
                            return ::core::task::Poll::Ready(__SwitchySelectOut::#variant(__switchy_out));
                        }
                        ::core::task::Poll::Pending => {
                            __switchy_pending = true;
                        }
                    }
                }",
                i,
                en,
                fut,
                check,
                variant,
            )
        })
        .collect();

    let arms: TokenStream = branches
        .iter()
        .zip(&variants)
        .map(|(branch, variant)| {
            let (pattern, handler) = (&branch.pattern, &branch.handler);
            tokens!(
                "__SwitchySelectOut::#variant(#pattern) => { #handler }",
                variant,
                pattern,
                handler
            )
        })
        .collect();
    let else_arm = else_branch.map_or_else(
        || {
            render(
                r#"__SwitchySelectOut::Disabled => {
                    ::core::panic!("all branches are disabled and there is no else branch")
                }"#,
                &[],
            )
        },
        |handler| tokens!("__SwitchySelectOut::Disabled => { #handler }", handler),
    );
    let poll_loop = if count == 0 {
        TokenStream::new()
    } else {
        tokens!(
            r#"for __switchy_i in 0..#count {
                #[allow(clippy::modulo_one)]
                let __switchy_branch = (__switchy_this.start + __switchy_i) % #count;
                match __switchy_branch {
                    #polls
                    _ => ::core::unreachable!("select branch index"),
                }
            }"#,
            count,
            polls,
        )
    };
    let output_ty = if generics.is_empty() {
        render("__SwitchySelectOut", &[])
    } else {
        let generics = separated(&generics, ',');
        tokens!("__SwitchySelectOut<#generics>", generics)
    };

    // The repetitions of the select future's declaration, one hole each.
    let variant_decls: TokenStream = variants
        .iter()
        .zip(&generics)
        .map(|(variant, generic)| tokens!("#variant(#generic),", variant, generic))
        .collect();
    let future_bounds: TokenStream = generics
        .iter()
        .map(|generic| tokens!("#generic: ::core::future::Future,", generic))
        .collect();
    let check_params = separated(&check_generics, ',');
    let fut_fields: TokenStream = futs
        .iter()
        .zip(&generics)
        .map(|(fut, generic)| {
            tokens!(
                "#fut: ::core::pin::Pin<&'__switchy mut #generic>,",
                fut,
                generic
            )
        })
        .collect();
    let enabled_fields: TokenStream = enabled.iter().map(|en| tokens!("#en: bool,", en)).collect();
    let check_fields: TokenStream = checks
        .iter()
        .zip(&check_generics)
        .map(|(check, generic)| tokens!("#check: #generic,", check, generic))
        .collect();
    let check_bounds = separated(
        check_generics.iter().zip(&generics).map(|(check, generic)| {
            tokens!(
                "#check: ::core::ops::FnMut(&<#generic as ::core::future::Future>::Output) -> bool + ::core::marker::Unpin",
                check,
                generic
            )
        }),
        ',',
    );
    let generic_args: TokenStream = generics
        .iter()
        .map(|generic| tokens!("#generic,", generic))
        .collect();
    let outputs = separated(
        generics
            .iter()
            .map(|generic| tokens!("<#generic as ::core::future::Future>::Output", generic)),
        ',',
    );
    let fut_inits: TokenStream = futs.iter().map(|fut| tokens!("#fut: #fut,", fut)).collect();
    let enabled_inits: TokenStream = enabled.iter().map(|en| tokens!("#en: #en,", en)).collect();
    let check_inits: TokenStream = checks
        .iter()
        .map(|check| tokens!("#check: #check,", check))
        .collect();

    // The branch futures live only in the `match` scrutinee's block: they are dropped before
    // the handler runs, so it may use what they borrowed. The output is matched directly (not
    // bound first), so no binding outlives the handler. The select future is a named type
    // (not a closure), so `Send` is checked on plain fields.
    //
    // Before it waits, other tasks get a chance (with the run's yield probability under the
    // simulator), as `#[inject_yields]` gives them at an `.await`. Not after: nothing suspends
    // between a branch completing and the code that follows, so a caller that drops the whole
    // there would lose what completed, as no real runtime can make it.
    tokens!(
        r#"{
            #[allow(dead_code, non_camel_case_types)]
            enum #output_ty {
                #variant_decls
                Disabled,
            }
            #[allow(
                unreachable_code,
                unreachable_patterns,
                unused_braces,
                clippy::match_single_binding,
                clippy::significant_drop_in_scrutinee
            )]
            let __switchy_select_output = match {
                #[allow(non_camel_case_types)]
                struct __SwitchySelect<'__switchy, #future_bounds #check_params> {
                    start: usize,
                    #fut_fields
                    #enabled_fields
                    #check_fields
                }
                impl<
                    '__switchy,
                    #future_bounds
                    #check_bounds
                > ::core::future::Future
                    for __SwitchySelect<'__switchy, #generic_args #check_params>
                {
                    type Output = __SwitchySelectOut<#outputs>;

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
                #guards
                #futures
                #check_fns
                let __switchy_select = __SwitchySelect {
                    start: __switchy_start,
                    #fut_inits
                    #enabled_inits
                    #check_inits
                };
                let () = #crate_path::task::maybe_yield().await;
                __switchy_select.await
            } {
                #arms
                #else_arm
                #[allow(unreachable_patterns)]
                _ => ::core::unreachable!("select! output did not match its branch pattern"),
            };
            #[allow(unreachable_code)]
            __switchy_select_output
        }"#,
        output_ty,
        variant_decls,
        future_bounds,
        check_params,
        fut_fields,
        enabled_fields,
        check_fields,
        check_bounds,
        generic_args,
        outputs,
        poll_loop,
        start,
        guards,
        futures,
        check_fns,
        fut_inits,
        enabled_inits,
        check_inits,
        arms,
        else_arm,
        crate_path,
    )
}

/// Represents the parsed input to a `select!` macro with crate path.
///
/// This struct captures both the crate path for generating qualified paths
/// and the parsed select branches.
pub struct SelectWithPathInput {
    pub crate_path: TokenStream,
    pub select_input: SelectInput,
}

/// Represents the parsed input to a `select!` macro.
///
/// Contains the biased flag and all branches to be selected over.
pub struct SelectInput {
    pub biased: bool,
    pub branches: Vec<SelectBranch>,
    pub else_branch: Option<TokenStream>,
}

/// Represents a single branch in a `select!` macro.
///
/// Each branch consists of a pattern, future expression, handler code,
/// and an optional guard condition.
pub struct SelectBranch {
    pub pattern: TokenStream,
    pub future: TokenStream,
    pub handler: TokenStream,
    pub guard: Option<TokenStream>,
}

impl Parse for SelectWithPathInput {
    fn parse(input: &[TokenTree]) -> Result<Self> {
        // Parse: (@path ::some::path) (normal_select_syntax)
        let mut cursor = Cursor::new(input);
        let crate_path = parse_path_prefix(&mut cursor)?;
        let select_input = SelectInput::parse(cursor.rest())?;

        Ok(Self {
            crate_path,
            select_input,
        })
    }
}

/// A non-empty expression, up to where `stop` holds.
fn expression<'a>(
    cursor: &mut Cursor<'a>,
    stop: impl Fn(&Cursor<'a>) -> bool,
) -> Result<TokenStream> {
    let expr = cursor.take_expr(stop);
    if expr.is_empty() {
        return Err(cursor.expected("an expression"));
    }
    Ok(TokenStream::from(expr))
}

/// A handler: a block, or an expression up to the next top-level `,`.
fn handler(cursor: &mut Cursor<'_>) -> Result<TokenStream> {
    if let Some(block) = cursor
        .peek()
        .and_then(|tree| tree.as_group(Delimiter::Brace))
    {
        cursor.skip(1);
        return Ok(TokenStream::from(TokenTree::Group(block.clone())));
    }
    expression(cursor, |cursor| cursor.peek_op(","))
}

impl Parse for SelectInput {
    fn parse(input: &[TokenTree]) -> Result<Self> {
        let mut cursor = Cursor::new(input);
        let mut biased = false;
        let mut branches = Vec::new();

        // Check for biased keyword
        if cursor
            .peek_ident()
            .is_some_and(|ident| ident.name == "biased")
        {
            cursor.skip(1);
            cursor.expect_op(";")?;
            biased = true;
        }

        // Parse branches
        let mut else_branch = None;
        while !cursor.is_empty() {
            if cursor.eat_keyword("else").is_some() {
                cursor.expect_op("=>")?;
                else_branch = Some(handler(&mut cursor)?);
            } else {
                branches.push(SelectBranch::parse_at(&mut cursor)?);
            }

            // Handle optional trailing comma
            cursor.eat_op(",");
        }

        Ok(Self {
            biased,
            branches,
            else_branch,
        })
    }
}

impl SelectBranch {
    /// Read `pattern = future [, if guard] => handler` at the cursor.
    fn parse_at(cursor: &mut Cursor<'_>) -> Result<Self> {
        let pattern = cursor.take_expr(|cursor| cursor.peek_op("="));
        if pattern.is_empty() {
            return Err(cursor.expected("a pattern"));
        }
        let pattern = TokenStream::from(pattern);
        cursor.expect_op("=")?;
        let future = expression(cursor, |cursor| cursor.peek_op(",") || cursor.peek_op("=>"))?;

        // Check for optional guard condition
        let guard =
            if cursor.peek_op(",") && cursor.peek_nth(1).is_some_and(|tree| tree.is_ident("if")) {
                cursor.skip(2);
                Some(expression(cursor, |cursor| {
                    cursor.peek_op(",") || cursor.peek_op("=>")
                })?)
            } else {
                None
            };

        if !cursor.peek_op("=>") {
            // A block after a call (`fut() {}`) is where the `=>` belongs.
            let expression = guard.as_ref().unwrap_or(&future);
            if let [.., TokenTree::Group(call), TokenTree::Group(block)] = expression.trees()
                && block.delimiter == Delimiter::Brace
                && call.delimiter == Delimiter::Parenthesis
                && cursor.is_empty()
            {
                return Err(Error::new(block.span, "expected `=>`"));
            }
        }
        cursor.expect_op("=>")?;

        Ok(Self {
            pattern,
            future,
            handler: handler(cursor)?,
            guard,
        })
    }
}

impl Parse for SelectBranch {
    fn parse(input: &[TokenTree]) -> Result<Self> {
        let mut cursor = Cursor::new(input);
        let branch = Self::parse_at(&mut cursor)?;
        cursor.expect_end()?;
        Ok(branch)
    }
}

// ============================================================================
// join! and try_join! macro implementations for simulator mode
// ============================================================================

/// Internal: Transforms join macro input into the join future.
///
/// This provides 100% `tokio::join!` compatibility for the simulator runtime.
///
/// **Note:** This is an internal implementation detail of `switchy_async` and should not
/// be called directly. Use the `join!` macro from `switchy_async` instead.
///
/// # Errors
///
/// * When the input tokens do not match the expected `@path = ...;` prefixed `join!`
///   argument syntax.
pub fn join_internal(input: &TokenStream) -> Result<TokenStream> {
    let input = JoinWithPathInput::parse(input.trees())?;
    Ok(expand_join(&input.futures, false))
}

/// Internal: Transforms `try_join` macro input into the join future, failing fast.
///
/// This provides 100% `tokio::try_join!` compatibility for the simulator runtime.
///
/// **Note:** This is an internal implementation detail of `switchy_async` and should not
/// be called directly. Use the `try_join!` macro from `switchy_async` instead.
///
/// # Errors
///
/// * When the input tokens do not match the expected `@path = ...;` prefixed `try_join!`
///   argument syntax.
pub fn try_join_internal(input: &TokenStream) -> Result<TokenStream> {
    let input = JoinWithPathInput::parse(input.trees())?;
    Ok(expand_join(&input.futures, true))
}

/// The expansion of `join!` (or `try_join!`): every future polled, in order, on each poll of
/// the join, until all completed (or, for `try_join!`, one failed: its error is returned at
/// once and the others are dropped).
fn expand_join(futures: &[TokenStream], try_join: bool) -> TokenStream {
    let futs = numbered("__switchy_join_fut_", futures.len());
    let outs = numbered("__switchy_join_out_", futures.len());
    let polls: TokenStream = futs
        .iter()
        .zip(&outs)
        .map(|(fut, out)| {
            let store = if try_join {
                tokens!(
                    "match __switchy_value {
                        ::core::result::Result::Ok(__switchy_ok) => {
                            #out = ::core::option::Option::Some(__switchy_ok);
                        }
                        ::core::result::Result::Err(__switchy_err) => {
                            return ::core::task::Poll::Ready(::core::result::Result::Err(__switchy_err));
                        }
                    }",
                    out
                )
            } else {
                tokens!("#out = ::core::option::Option::Some(__switchy_value);", out)
            };
            tokens!(
                "if #out.is_none() {
                    match ::core::future::Future::poll(#fut.as_mut(), __switchy_cx) {
                        ::core::task::Poll::Ready(__switchy_value) => { #store }
                        ::core::task::Poll::Pending => { __switchy_pending = true; }
                    }
                }",
                out,
                fut,
                store,
            )
        })
        .collect();
    let takes: TokenStream = outs
        .iter()
        .map(|out| tokens!(r#"#out.take().expect("joined future completed"),"#, out))
        .collect();
    let done = if try_join {
        tokens!("::core::result::Result::Ok((#takes))", takes)
    } else {
        tokens!("(#takes)", takes)
    };
    let pins: TokenStream = futs
        .iter()
        .zip(futures)
        .map(|(fut, future)| tokens!("let mut #fut = ::core::pin::pin!(#future);", fut, future))
        .collect();
    let outputs: TokenStream = outs
        .iter()
        .map(|out| tokens!("let mut #out = ::core::option::Option::None;", out))
        .collect();
    tokens!(
        "{
            #pins
            #outputs
            ::core::future::poll_fn(|__switchy_cx| {
                let mut __switchy_pending = false;
                #polls
                if __switchy_pending {
                    return ::core::task::Poll::Pending;
                }
                ::core::task::Poll::Ready(#done)
            })
            .await
        }",
        pins,
        outputs,
        polls,
        done,
    )
}

/// Represents the parsed input to a `join!/try_join!` macro with crate path: the futures to
/// join (the expansion needs nothing but `core`, so the path is read and not used).
pub struct JoinWithPathInput {
    pub futures: Vec<TokenStream>,
}

impl Parse for JoinWithPathInput {
    fn parse(input: &[TokenTree]) -> Result<Self> {
        // Parse: (@path ::some::path) future1, future2, ...
        let mut cursor = Cursor::new(input);
        parse_path_prefix(&mut cursor)?;

        let mut futures = Vec::new();
        while !cursor.is_empty() {
            futures.push(expression(&mut cursor, |cursor| cursor.peek_op(","))?);
            if !cursor.is_empty() {
                cursor.expect_op(",")?;
            }
        }

        Ok(Self { futures })
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    fn toks(text: &str) -> TokenStream {
        switchy_macro_toolkit::lex(text).unwrap()
    }

    /// Tests parsing of `SelectInput` with a single branch.
    #[::core::prelude::v1::test]
    // The text is macro input holding a format string.
    #[allow(clippy::literal_string_with_formatting_args)]
    fn select_input_single_branch() {
        let input = toks(
            r#"result = async_operation() => {
                println!("Operation completed: {:?}", result);
            }"#,
        );
        let select: SelectInput =
            SelectInput::parse(input.trees()).expect("Failed to parse SelectInput");

        assert!(!select.biased, "Should not be biased");
        assert_eq!(select.branches.len(), 1, "Should have one branch");
    }

    /// Tests parsing of `SelectInput` with multiple branches.
    #[::core::prelude::v1::test]
    fn select_input_multiple_branches() {
        let input = toks(
            "result1 = future1() => { handle1(); },
            result2 = future2() => { handle2(); },
            result3 = future3() => { handle3(); }",
        );
        let select: SelectInput =
            SelectInput::parse(input.trees()).expect("Failed to parse SelectInput");

        assert!(!select.biased, "Should not be biased");
        assert_eq!(select.branches.len(), 3, "Should have three branches");
    }

    /// Tests parsing of `SelectInput` with biased selection.
    #[::core::prelude::v1::test]
    fn select_input_biased() {
        let input = toks(
            "biased;
            result1 = future1() => { handle1(); },
            result2 = future2() => { handle2(); }",
        );
        let select: SelectInput =
            SelectInput::parse(input.trees()).expect("Failed to parse biased SelectInput");

        assert!(select.biased, "Should be biased");
        assert_eq!(select.branches.len(), 2, "Should have two branches");
    }

    /// Tests parsing of `SelectBranch` with a guard condition.
    #[::core::prelude::v1::test]
    fn select_branch_with_guard() {
        let input = toks("result = future(), if result.is_ok() => { handle(); }");
        let branch: SelectBranch =
            SelectBranch::parse(input.trees()).expect("Failed to parse SelectBranch");

        assert!(
            branch.guard.is_some(),
            "Branch should have a guard condition"
        );
    }

    /// Tests parsing of `SelectBranch` without a guard condition.
    #[::core::prelude::v1::test]
    fn select_branch_without_guard() {
        let input = toks("value = some_future() => { process(value); }");
        let branch: SelectBranch =
            SelectBranch::parse(input.trees()).expect("Failed to parse SelectBranch without guard");

        assert!(branch.guard.is_none(), "Branch should not have a guard");
    }

    /// Tests parsing of `SelectBranch` with a block handler.
    #[::core::prelude::v1::test]
    fn select_branch_block_handler() {
        let input = toks(
            r#"x = compute() => {
                println!("Got: {}", x);
                process(x);
            }"#,
        );
        let branch: SelectBranch =
            SelectBranch::parse(input.trees()).expect("Failed to parse SelectBranch with block");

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
        let input = toks("result = operation() => result.unwrap()");
        let branch: SelectBranch = SelectBranch::parse(input.trees())
            .expect("Failed to parse SelectBranch with expression");

        let handler_str = branch.handler.to_string();
        assert!(
            handler_str.contains("unwrap"),
            "Handler should contain expression"
        );
    }

    /// Tests parsing of `SelectWithPathInput` with a basic path and branches.
    #[::core::prelude::v1::test]
    fn select_with_path_input_basic() {
        let input = toks(
            "@path = crate;
            value = future1() => { handle(); }",
        );
        let parsed: SelectWithPathInput =
            SelectWithPathInput::parse(input.trees()).expect("Failed to parse SelectWithPathInput");

        assert_eq!(parsed.crate_path.to_string(), "crate");
        assert_eq!(parsed.select_input.branches.len(), 1);
    }

    /// Tests parsing of `SelectWithPathInput` with custom path and biased selection.
    #[::core::prelude::v1::test]
    fn select_with_path_input_biased() {
        let input = toks(
            "@path = switchy_async::futures;
            biased;
            a = fut_a() => {},
            b = fut_b() => {}",
        );
        let parsed: SelectWithPathInput = SelectWithPathInput::parse(input.trees())
            .expect("Failed to parse SelectWithPathInput with biased");

        assert!(parsed.select_input.biased);
        assert_eq!(parsed.select_input.branches.len(), 2);
    }

    /// Tests parsing of `JoinWithPathInput` with a single future.
    #[::core::prelude::v1::test]
    fn join_with_path_input_single() {
        let input = toks(
            "@path = crate;
            future1()",
        );
        let parsed: JoinWithPathInput = JoinWithPathInput::parse(input.trees())
            .expect("Failed to parse JoinWithPathInput with single future");

        assert_eq!(parsed.futures.len(), 1, "Should have one future");
    }

    /// Tests parsing of `JoinWithPathInput` with multiple futures.
    #[::core::prelude::v1::test]
    fn join_with_path_input_multiple() {
        let input = toks(
            "@path = switchy_async;
            async { 1 },
            async { 2 },
            async { 3 },
            async { 4 }",
        );
        let parsed: JoinWithPathInput = JoinWithPathInput::parse(input.trees())
            .expect("Failed to parse JoinWithPathInput with multiple futures");

        assert_eq!(parsed.futures.len(), 4, "Should have four futures");
    }

    /// Tests parsing of `JoinWithPathInput` with complex future expressions.
    #[::core::prelude::v1::test]
    fn join_with_path_input_complex_futures() {
        let input = toks(
            "@path = crate;
            fetch_user(id),
            fetch_posts(user_id),
            calculate_stats()",
        );
        let parsed: JoinWithPathInput = JoinWithPathInput::parse(input.trees())
            .expect("Failed to parse JoinWithPathInput with complex futures");

        assert_eq!(parsed.futures.len(), 3, "Should have three futures");
    }

    /// Tests parsing of `JoinWithPathInput` with trailing comma.
    #[::core::prelude::v1::test]
    fn join_with_path_input_trailing_comma() {
        let input = toks(
            "@path = my_crate::runtime;
            future1(),
            future2(),",
        );
        let parsed: JoinWithPathInput = JoinWithPathInput::parse(input.trees())
            .expect("Failed to parse JoinWithPathInput with trailing comma");

        assert_eq!(parsed.futures.len(), 2, "Should have two futures");
    }

    /// Tests that `SelectWithPathInput` requires `@path` parameter.
    #[::core::prelude::v1::test]
    fn select_with_path_input_missing_path() {
        let input = toks("result = future() => {}");
        let result = SelectWithPathInput::parse(input.trees());

        assert!(
            result.is_err(),
            "Parsing should fail without @path parameter"
        );
    }

    /// Tests that `JoinWithPathInput` requires `@path` parameter.
    #[::core::prelude::v1::test]
    fn join_with_path_input_missing_path() {
        let input = toks("future1(), future2()");
        let result = JoinWithPathInput::parse(input.trees());

        assert!(
            result.is_err(),
            "Parsing should fail without @path parameter"
        );
    }

    /// Tests parsing of `SelectInput` with complex patterns.
    #[::core::prelude::v1::test]
    fn select_input_complex_patterns() {
        let input = toks(
            "Ok(value) = result_future() => { process(value); },
            Some(data) = option_future() => { handle(data); },
            _ = default_future() => { fallback(); }",
        );
        let select: SelectInput = SelectInput::parse(input.trees())
            .expect("Failed to parse SelectInput with complex patterns");

        assert_eq!(select.branches.len(), 3, "Should have three branches");
    }

    /// Tests that empty `JoinWithPathInput` (no futures) is handled.
    #[::core::prelude::v1::test]
    fn join_with_path_input_empty() {
        let input = toks("@path = crate;");
        let parsed: JoinWithPathInput = JoinWithPathInput::parse(input.trees())
            .expect("Failed to parse empty JoinWithPathInput");

        assert_eq!(
            parsed.futures.len(),
            0,
            "Should have zero futures (though unusual)"
        );
    }
}
