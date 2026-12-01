//! Yield injection: rewriting every `.await` an item contains, and loading the files of a
//! module for `inject_yields_mod!`.

use std::path::{Path, PathBuf};

use switchy_macro_toolkit::item::{Attribute, ItemMod, Meta, attribute_tokens, outer_attributes};
use switchy_macro_toolkit::{
    Cursor, Delimiter, Error, Group, Literal, Result, Spacing, Span, TokenStream, TokenTree,
    is_keyword, lex_file, tokens, tokens_spanned,
};

/// Whether `attrs` hold `#[inject_yields]` (by any path ending in `inject_yields`).
pub fn has_inject_yields(attrs: &[Attribute<'_>]) -> bool {
    attrs
        .iter()
        .any(|attr| attr.path_ends_with("inject_yields"))
}

/// Rewrites every `.await` it visits to `<path>::task::yield_after(base).await`, which awaits
/// `base` and then yields with the simulation run's probability.
///
/// It reaches every `.await` in the item's code: in `async fn` bodies, `async` blocks and
/// closures (in any function, sync or async), impl and trait items, and nested modules.
/// Awaits inside macro invocations and attributes are opaque tokens and stay as they are.
/// Items (functions, impls, traits, modules, constants and statics) carrying their own
/// `#[inject_yields]` are left to that attribute, so nothing yields twice.
///
/// The rewrite is a plain call expression, so it fits wherever the `.await` did (`?`,
/// method chains, `match` scrutinees, `let ... else`, `while let` heads) and keeps the
/// original's temporaries and drop order. Its tokens take the `await` keyword's span.
pub struct YieldInjector {
    pub yield_path: TokenStream,
}

impl YieldInjector {
    /// Rewrite every `.await` in `item` (whose own `#[inject_yields]` is already consumed).
    pub fn inject_item(&self, item: &TokenStream) -> TokenStream {
        TokenStream::from(self.inject_trees(item.trees()))
    }

    fn inject_trees(&self, trees: &[TokenTree]) -> Vec<TokenTree> {
        let mut out: Vec<TokenTree> = Vec::with_capacity(trees.len());
        let mut index = 0;
        while index < trees.len() {
            // Attributes stay as they are; so does an item with its own `#[inject_yields]`.
            let attrs = attributes_len(&trees[index..]);
            if attrs > 0 {
                let end = own_injection_end(trees, index, attrs).unwrap_or(index + attrs);
                out.extend(trees[index..end].iter().cloned());
                index = end;
                continue;
            }
            // Macro invocations are opaque: `name!(...)`, `macro_rules! name { ... }`.
            if let Some(len) = macro_invocation_len(&out, &trees[index..]) {
                out.extend(trees[index..index + len].iter().cloned());
                index += len;
                continue;
            }
            if is_field_dot(trees, index)
                && trees
                    .get(index + 1)
                    .is_some_and(|tree| tree.is_ident("await"))
            {
                let start = operand_start(&out, out.len());
                let base: TokenStream = out.drain(start..).collect();
                let path = &self.yield_path;
                out.extend(tokens_spanned!(
                    trees[index + 1].span() => "#path::task::yield_after(#base).await",
                    path,
                    base,
                ));
                index += 2;
                continue;
            }
            match &trees[index] {
                TokenTree::Group(group) => {
                    let mut group = group.clone();
                    group.stream = TokenStream::from(self.inject_trees(group.stream.trees()));
                    out.push(TokenTree::Group(group));
                }
                tree => out.push(tree.clone()),
            }
            index += 1;
        }
        out
    }
}

/// The length of the run of attributes (`#[...]`, `#![...]`) at the start of `trees`.
fn attributes_len(trees: &[TokenTree]) -> usize {
    let mut len = 0;
    loop {
        let rest = &trees[len..];
        let bang = usize::from(rest.get(1).is_some_and(|tree| tree.is_punct('!')));
        let is_attr = rest.first().is_some_and(|tree| tree.is_punct('#'))
            && rest
                .get(1 + bang)
                .and_then(|tree| tree.as_group(Delimiter::Bracket))
                .is_some();
        if !is_attr {
            return len;
        }
        len += 2 + bang;
    }
}

/// If the outer attributes at `trees[start..start + len]` include `#[inject_yields]` and
/// precede a function, impl, trait, module, constant or static, the end of that item.
fn own_injection_end(trees: &[TokenTree], start: usize, len: usize) -> Option<usize> {
    let attrs = outer_attributes(&mut Cursor::new(&trees[start..start + len]));
    if !has_inject_yields(&attrs) {
        return None;
    }
    let mut index = start + len;
    if trees.get(index).is_some_and(|tree| tree.is_ident("pub")) {
        index += 1;
        if trees
            .get(index)
            .and_then(|tree| tree.as_group(Delimiter::Parenthesis))
            .is_some()
        {
            index += 1;
        }
    }
    let mut constant = false;
    loop {
        match trees.get(index)? {
            TokenTree::Ident(ident)
                if matches!(
                    ident.name.as_str(),
                    "default" | "async" | "unsafe" | "extern" | "safe" | "auto"
                ) => {}
            TokenTree::Ident(ident) if ident.name == "const" => constant = true,
            TokenTree::Literal(_) => {}
            TokenTree::Ident(ident) => {
                let block = match ident.name.as_str() {
                    "fn" | "impl" | "trait" | "mod" => true,
                    "static" => false,
                    _ if constant => false,
                    _ => return None,
                };
                return Some(item_end(trees, index, block));
            }
            _ => return None,
        }
        index += 1;
    }
}

/// The end of an item whose keyword is at `start`: after its body (the first top-level brace
/// group) or its `;`, for an item with a block; after its `;` otherwise.
fn item_end(trees: &[TokenTree], start: usize, block: bool) -> usize {
    let mut depth = switchy_macro_toolkit::AngleDepth::default();
    for index in start..trees.len() {
        let tree = &trees[index];
        if depth.is_top()
            && (tree.is_punct(';') || (block && tree.as_group(Delimiter::Brace).is_some()))
        {
            return index + 1;
        }
        if block {
            depth.step(trees, index);
        }
    }
    trees.len()
}

/// The length of a macro invocation at the start of `rest` (its `!`, a `macro_rules!` name, and
/// its delimited arguments), given the trees before it.
fn macro_invocation_len(before: &[TokenTree], rest: &[TokenTree]) -> Option<usize> {
    if !rest.first()?.is_punct('!') {
        return None;
    }
    let named = matches!(before.last(), Some(TokenTree::Ident(name)) if !is_keyword(&name.name));
    if !named {
        return None;
    }
    match rest.get(1)? {
        TokenTree::Group(_) => Some(2),
        TokenTree::Ident(_) if matches!(rest.get(2), Some(TokenTree::Group(_))) => Some(3),
        _ => None,
    }
}

/// Whether `trees[index]` is a `.` of field access or a method call (not part of `..`).
fn is_field_dot(trees: &[TokenTree], index: usize) -> bool {
    let joined_before = index > 0
        && matches!(&trees[index - 1], TokenTree::Punct(prev) if prev.ch == '.' && prev.spacing == Spacing::Joint);
    matches!(&trees[index], TokenTree::Punct(dot) if dot.ch == '.' && dot.spacing == Spacing::Alone)
        && !joined_before
}

/// Whether `trees[index]` is the second `:` of a `::`.
fn is_path_sep(trees: &[TokenTree], index: usize) -> bool {
    index >= 1
        && trees[index].is_punct(':')
        && matches!(&trees[index - 1], TokenTree::Punct(colon) if colon.ch == ':' && colon.spacing == Spacing::Joint)
}

/// Identifiers that can be (part of) an operand although they are keywords.
fn operand_keyword(name: &str) -> bool {
    matches!(name, "self" | "Self" | "super" | "crate" | "true" | "false")
}

fn is_operand_ident(tree: &TokenTree) -> bool {
    matches!(tree, TokenTree::Ident(ident) if !is_keyword(&ident.name) || operand_keyword(&ident.name))
}

/// The index of the `<` matching the `>` at `close`, if it closes generic arguments.
fn matching_angle(trees: &[TokenTree], close: usize) -> Option<usize> {
    let mut depth = 0_usize;
    for index in (0..=close).rev() {
        match &trees[index] {
            TokenTree::Punct(punct) if punct.ch == '>' => {
                let arrow = index > 0
                    && matches!(&trees[index - 1], TokenTree::Punct(minus) if minus.ch == '-' && minus.spacing == Spacing::Joint);
                if !arrow {
                    depth += 1;
                }
            }
            TokenTree::Punct(punct) if punct.ch == '<' => {
                depth -= 1;
                if depth == 0 {
                    return Some(index);
                }
            }
            TokenTree::Punct(punct) if punct.ch == ';' => return None,
            _ => {}
        }
    }
    None
}

/// Whether the `>` at `close` ends a turbofish (`::<...>`).
fn ends_turbofish(trees: &[TokenTree], close: usize) -> bool {
    matching_angle(trees, close).is_some_and(|open| open >= 1 && is_path_sep(trees, open - 1))
}

/// The start of the path whose last segment (an identifier, or the `>` of turbofish
/// arguments) is at `last`: back over `::` separators and segments, to a leading `::` or a
/// qualified path's `<...>`.
fn path_start(trees: &[TokenTree], last: usize) -> usize {
    let mut segment = last;
    loop {
        if trees[segment].is_punct('>') {
            let Some(open) = matching_angle(trees, segment) else {
                return segment;
            };
            if open >= 1 && is_path_sep(trees, open - 1) {
                // A turbofish belongs to the segment before its `::`.
                let separator = open - 2;
                if separator >= 1 && is_operand_ident(&trees[separator - 1]) {
                    segment = separator - 1;
                    continue;
                }
                return separator;
            }
            // A qualified path `<T as Trait>` starts here.
            return open;
        }
        if segment >= 2 && is_path_sep(trees, segment - 1) {
            let separator = segment - 2;
            if separator >= 1
                && (is_operand_ident(&trees[separator - 1]) || trees[separator - 1].is_punct('>'))
            {
                segment = separator - 1;
                continue;
            }
            return separator;
        }
        return segment;
    }
}

/// Whether `trees[..end]` ends with an operand that a call's `(...)` or an index's `[...]` at
/// `end` applies to.
fn ends_operand(trees: &[TokenTree], end: usize) -> bool {
    let Some(last) = end.checked_sub(1).map(|index| &trees[index]) else {
        return false;
    };
    match last {
        TokenTree::Ident(_) => is_operand_ident(last),
        TokenTree::Punct(punct) if punct.ch == '?' => true,
        TokenTree::Punct(punct) if punct.ch == '>' => ends_turbofish(trees, end - 1),
        TokenTree::Group(group) => match group.delimiter {
            Delimiter::Parenthesis | Delimiter::None => true,
            Delimiter::Bracket => !is_attribute_body(trees, end - 1),
            Delimiter::Brace => false,
        },
        _ => false,
    }
}

/// Whether the bracket group at `index` is an attribute's body.
const fn is_attribute_body(trees: &[TokenTree], index: usize) -> bool {
    index >= 1
        && (trees[index - 1].is_punct('#')
            || (index >= 2 && trees[index - 1].is_punct('!') && trees[index - 2].is_punct('#')))
}

/// The start of the `if` expression whose `else` is at `else_index` (back through `else if`
/// chains).
fn if_start(trees: &[TokenTree], else_index: usize) -> usize {
    let mut else_index = else_index;
    loop {
        let Some(keyword) = control_keyword(trees, else_index, &["if"]) else {
            return else_index;
        };
        if keyword >= 1 && trees[keyword - 1].is_ident("else") {
            else_index = keyword - 1;
        } else {
            return keyword;
        }
    }
}

/// The keyword (one of `keywords`) that the block ending just before `end` belongs to: back
/// over the block and the condition or scrutinee before it, stopping at statement or list
/// boundaries.
fn control_keyword(trees: &[TokenTree], end: usize, keywords: &[&str]) -> Option<usize> {
    let block = end.checked_sub(1)?;
    trees[block].as_group(Delimiter::Brace)?;
    for index in (0..block).rev() {
        match &trees[index] {
            TokenTree::Ident(ident) if keywords.contains(&ident.name.as_str()) => {
                return Some(index);
            }
            TokenTree::Punct(punct) if punct.ch == ';' || punct.ch == ',' => return None,
            TokenTree::Group(group) if group.delimiter == Delimiter::Brace => return None,
            TokenTree::Punct(punct)
                if punct.ch == '>' && index >= 1 && trees[index - 1].is_punct('=') =>
            {
                return None;
            }
            _ => {}
        }
    }
    None
}

/// The start of the postfix expression (a primary expression followed by calls, indexing,
/// field and method accesses, `?` and `.await`s) that ends at `end`: the base an `.await` at
/// `end` applies to. Prefix operators, casts and binary operators bind looser, so they stop
/// it.
fn operand_start(trees: &[TokenTree], end: usize) -> usize {
    let mut end = end;
    loop {
        let Some(last) = end.checked_sub(1) else {
            return 0;
        };
        // Accesses after a `.`: field, method name, tuple index, a previous `.await`.
        let after_dot = last >= 1 && is_field_dot(trees, last - 1);
        match &trees[last] {
            TokenTree::Punct(punct) if punct.ch == '?' => end = last,
            TokenTree::Ident(_) | TokenTree::Literal(_) if after_dot => end = last - 1,
            TokenTree::Literal(_) => return last,
            TokenTree::Ident(_) | TokenTree::Punct(_)
                if is_operand_ident(&trees[last]) || trees[last].is_punct('>') =>
            {
                if trees[last].is_punct('>')
                    && !ends_turbofish(trees, last)
                    && matching_angle(trees, last).is_none()
                {
                    return end;
                }
                let start = path_start(trees, last);
                // A method name with turbofish arguments continues the chain before its `.`.
                if start >= 1 && is_field_dot(trees, start - 1) {
                    end = start - 1;
                } else {
                    return start;
                }
            }
            TokenTree::Group(group) => {
                // A macro invocation: `path!(...)`.
                if last >= 2
                    && trees[last - 1].is_punct('!')
                    && matches!(&trees[last - 2], TokenTree::Ident(name) if !is_keyword(&name.name))
                {
                    return path_start(trees, last - 2);
                }
                match group.delimiter {
                    Delimiter::Parenthesis | Delimiter::Bracket | Delimiter::None => {
                        if group.delimiter == Delimiter::Bracket && is_attribute_body(trees, last) {
                            return end;
                        }
                        if ends_operand(trees, last) {
                            end = last;
                        } else {
                            return last;
                        }
                    }
                    Delimiter::Brace => return block_start(trees, last),
                }
            }
            _ => return end,
        }
    }
}

/// The start of a block-like expression whose braces are at `block`: `async [move] { }`,
/// `unsafe { }`, `loop { }`, `const { }`, `if ... else { }`, `match x { }`, a struct literal
/// `Path { }`, or a plain block.
fn block_start(trees: &[TokenTree], block: usize) -> usize {
    let before = |offset: usize| block.checked_sub(offset).map(|index| &trees[index]);
    if before(1).is_some_and(|tree| tree.is_ident("move"))
        && before(2).is_some_and(|tree| tree.is_ident("async"))
    {
        return block - 2;
    }
    if before(1).is_some_and(|tree| {
        ["async", "unsafe", "loop", "const", "try"]
            .iter()
            .any(|keyword| tree.is_ident(keyword))
    }) {
        return block - 1;
    }
    if before(1).is_some_and(|tree| tree.is_ident("else")) {
        return if_start(trees, block - 1);
    }
    if let Some(keyword) = control_keyword(trees, block + 1, &["match", "if"]) {
        return keyword;
    }
    if before(1).is_some_and(|tree| is_operand_ident(tree) || tree.is_punct('>')) {
        return path_start(trees, block - 1);
    }
    block
}

/// Where a module's out-of-line children live.
#[derive(Clone)]
struct Dirs {
    /// `mod child;` loads `<children>/child.rs` or `<children>/child/mod.rs`.
    children: PathBuf,
    /// `#[path = "p"] mod child;` loads `<path_base>/p`.
    path_base: PathBuf,
}

impl Dirs {
    /// The directories of the module whose file is `file`.
    fn of_file(file: &Path, mod_rs: bool) -> Self {
        let parent = file.parent().map_or_else(PathBuf::new, Path::to_path_buf);
        let children = if mod_rs {
            parent.clone()
        } else {
            parent.join(file.file_stem().unwrap_or_default())
        };
        Self {
            children,
            path_base: parent,
        }
    }

    /// The directories of an inline module `name` declared in this one, whose `#[path]` (if
    /// any) names its directory, relative to this module's `path_base`.
    fn inline(&self, name: &str, path: Option<&str>) -> Self {
        let dir = path.map_or_else(
            || self.children.join(name),
            |path| self.path_base.join(path),
        );
        Self {
            children: dir.clone(),
            path_base: dir,
        }
    }
}

/// Whether `file` is a "mod-rs" file: a crate root or a `mod.rs`, whose child modules sit
/// beside it.
fn is_mod_rs(file: &Path) -> bool {
    matches!(
        file.file_name().and_then(|name| name.to_str()),
        Some("lib.rs" | "main.rs" | "mod.rs")
    )
}

/// The `#[path = "..."]` attribute's value.
fn path_attr(attrs: &[Attribute<'_>]) -> Option<String> {
    attrs
        .iter()
        .filter(|attr| attr.path_is("path") && matches!(attr.meta(), Meta::NameValue(_)))
        .find_map(Attribute::str_value)
}

/// Loads the files of out-of-line modules into the module tree, as rustc would find them.
pub struct ModuleLoader {
    /// Every file loaded, for the expansion to `include_str!` so that editing one rebuilds.
    pub files: Vec<PathBuf>,
}

impl ModuleLoader {
    pub const fn new() -> Self {
        Self { files: Vec::new() }
    }

    /// Load `module` (a module item's tokens), declared in `file`, and every out-of-line
    /// module inside it, returning the module with its content. A module inside whose file
    /// does not exist stays a declaration (rustc reports it if it is not configured out).
    ///
    /// # Errors
    ///
    /// * If `module` is a declaration whose file is missing, or a file cannot be read or lexed
    pub fn load_declared_in(
        &mut self,
        module: &TokenStream,
        file: &Path,
    ) -> Result<TokenStream, String> {
        // A crate root not named `lib.rs` or `main.rs` (an integration test, an example, a
        // binary in `src/bin`) is a mod-rs file too, which its name cannot tell.
        let mod_rs = is_mod_rs(file);
        let mut layouts = vec![Dirs::of_file(file, mod_rs)];
        if !mod_rs {
            layouts.push(Dirs::of_file(file, true));
        }
        let parsed = ItemMod::parse(module.trees()).map_err(|error| error.to_string())?;
        for dirs in &layouts {
            if let Some(loaded) = self.load_module(&parsed, dirs)? {
                return Ok(loaded);
            }
        }
        Err(format!(
            "inject_yields_mod!: no file for module `{}` declared in {}",
            parsed.ident,
            file.display()
        ))
    }

    /// Load an out-of-line `module` (declared in a module with `dirs`) or recurse into an
    /// inline one. Returns the module with its content, or `None` if its file is missing.
    fn load_module(
        &mut self,
        module: &ItemMod<'_>,
        dirs: &Dirs,
    ) -> Result<Option<TokenStream>, String> {
        let name = module.ident.unraw().to_owned();
        let path = path_attr(&module.attrs);
        if let Some(content) = module.content {
            let items =
                self.load_items(content.stream.trees(), &dirs.inline(&name, path.as_deref()))?;
            let mut content = content.clone();
            content.stream = TokenStream::from(items);
            return Ok(Some(rebuild(
                module,
                &module.attrs.iter().collect::<Vec<_>>(),
                &content,
            )));
        }
        let candidates = path.map_or_else(
            || {
                vec![
                    (dirs.children.join(format!("{name}.rs")), false),
                    (dirs.children.join(&name).join("mod.rs"), true),
                ]
            },
            |path| vec![(dirs.path_base.join(path), true)],
        );
        let Some((file, mod_rs)) = candidates.into_iter().find(|(file, _)| file.is_file()) else {
            return Ok(None);
        };
        let code = std::fs::read_to_string(&file)
            .map_err(|e| format!("inject_yields_mod!: reading {}: {e}", file.display()))?;
        let parsed = lex_file(&code)
            .map_err(|e| format!("inject_yields_mod!: parsing {}: {e}", file.display()))?;
        let rebased = rebase_includes(
            parsed.trees(),
            file.parent().unwrap_or_else(|| Path::new("")),
        );
        // A module file named by `#[path]` places its children as a mod-rs file does.
        let items = self.load_items(&rebased, &Dirs::of_file(&file, mod_rs))?;
        self.files
            .push(std::fs::canonicalize(&file).unwrap_or_else(|_| file.clone()));

        let attrs: Vec<&Attribute<'_>> = module
            .attrs
            .iter()
            .filter(|attr| !attr.path_is("path"))
            .collect();
        let mut content = Group::new(Delimiter::Brace, TokenStream::from(items));
        content.span = module.ident.span;
        Ok(Some(rebuild(module, &attrs, &content)))
    }

    /// `trees` (a module's items) with every module item in them loaded.
    fn load_items(&mut self, trees: &[TokenTree], dirs: &Dirs) -> Result<Vec<TokenTree>, String> {
        let mut out: Vec<TokenTree> = Vec::with_capacity(trees.len());
        let mut index = 0;
        while index < trees.len() {
            let Some(end) = module_item_end(trees, index) else {
                out.push(trees[index].clone());
                index += 1;
                continue;
            };
            let start = module_item_start(&out);
            let item: Vec<TokenTree> = out
                .drain(start..)
                .chain(trees[index..end].iter().cloned())
                .collect();
            let module = ItemMod::parse(&item).map_err(|error| error.to_string())?;
            match self.load_module(&module, dirs)? {
                Some(loaded) => out.extend(loaded),
                None => out.extend(item.iter().cloned()),
            }
            index = end;
        }
        Ok(out)
    }
}

/// If `trees[index]` is the `mod` of a module item (`mod name;` or `mod name { ... }`), the
/// end of the item.
fn module_item_end(trees: &[TokenTree], index: usize) -> Option<usize> {
    if !trees[index].is_ident("mod") || !matches!(trees.get(index + 1), Some(TokenTree::Ident(_))) {
        return None;
    }
    match trees.get(index + 2)? {
        TokenTree::Punct(semi) if semi.ch == ';' => Some(index + 3),
        TokenTree::Group(group) if group.delimiter == Delimiter::Brace => Some(index + 3),
        _ => None,
    }
}

/// The start of the module item whose `mod` follows `before`: back over `unsafe`, its
/// visibility and its outer attributes.
fn module_item_start(before: &[TokenTree]) -> usize {
    let mut start = before.len();
    let at = |index: usize| before.get(index);
    if start >= 1 && at(start - 1).is_some_and(|tree| tree.is_ident("unsafe")) {
        start -= 1;
    }
    if start >= 2
        && at(start - 1)
            .and_then(|tree| tree.as_group(Delimiter::Parenthesis))
            .is_some()
        && at(start - 2).is_some_and(|tree| tree.is_ident("pub"))
    {
        start -= 2;
    } else if start >= 1 && at(start - 1).is_some_and(|tree| tree.is_ident("pub")) {
        start -= 1;
    }
    while start >= 2
        && at(start - 1)
            .and_then(|tree| tree.as_group(Delimiter::Bracket))
            .is_some()
        && at(start - 2).is_some_and(|tree| tree.is_punct('#'))
    {
        start -= 2;
    }
    start
}

/// `attrs vis [unsafe] mod name { content }`.
fn rebuild(module: &ItemMod<'_>, attrs: &[&Attribute<'_>], content: &Group) -> TokenStream {
    let attrs = attribute_tokens(attrs.iter().copied());
    let vis = module.vis.tokens();
    let unsafety = module.unsafety;
    let ident = module.ident;
    tokens!(
        "#attrs #vis #unsafety mod #ident #content",
        attrs,
        vis,
        unsafety,
        ident,
        content
    )
}

/// The macros that read a file named relative to the file invoking them.
const INCLUDES: [&str; 3] = ["include", "include_bytes", "include_str"];

/// `trees` with the relative path of every `include!`, `include_str!` and `include_bytes!`
/// (at any depth, in macro arguments and attributes too) made absolute under `dir`. rustc
/// resolves such a path against the file its invocation's span points at, which for
/// re-emitted tokens is the file invoking `inject_yields_mod!`.
fn rebase_includes(trees: &[TokenTree], dir: &Path) -> Vec<TokenTree> {
    let mut rebased: Vec<TokenTree> = Vec::with_capacity(trees.len());
    for tree in trees {
        let tree = match tree {
            TokenTree::Group(group) => {
                let mut stream = rebase_includes(group.stream.trees(), dir);
                if let [.., TokenTree::Ident(name), TokenTree::Punct(bang)] = rebased.as_slice()
                    && bang.ch == '!'
                    && INCLUDES.iter().any(|include| name.name == *include)
                    && let Some(TokenTree::Literal(path)) = stream.first_mut()
                    && let Some(value) = path.str_value()
                    && Path::new(&value).is_relative()
                {
                    let mut absolute = Literal::string(&dir.join(value).to_string_lossy());
                    absolute.span = path.span;
                    *path = absolute;
                }
                let mut rebuilt = group.clone();
                rebuilt.stream = TokenStream::from(stream);
                TokenTree::Group(rebuilt)
            }
            tree => tree.clone(),
        };
        rebased.push(tree);
    }
    rebased
}

/// `const _: &str = include_str!("<file>");` for each file, so that editing a loaded module
/// file rebuilds the crate (rustc itself never opens it).
pub fn include_files(files: &[PathBuf]) -> TokenStream {
    files
        .iter()
        .map(|file| {
            let file = file.display().to_string();
            tokens!("const _: &str = ::core::include_str!(#file);", file)
        })
        .collect()
}

/// `inject_yields_mod!`: the module, loaded from its files, with yields injected.
pub fn inject_yields_mod(
    input: &TokenStream,
    invoking_file: Option<PathBuf>,
    yield_path: TokenStream,
) -> Result<TokenStream> {
    let module = ItemMod::parse(input.trees())?;
    let span: Span = module.ident.span;
    let Some(invoking_file) = invoking_file else {
        return Err(Error::new(
            span,
            "inject_yields_mod!: cannot tell which file declares the module",
        ));
    };
    let mut loader = ModuleLoader::new();
    let module_tokens = loader
        .load_declared_in(input, &invoking_file)
        .map_err(|message| Error::new(span, message))?;
    let mut injected = YieldInjector { yield_path }.inject_item(&module_tokens);
    if let Some(TokenTree::Group(content)) = injected.0.last_mut() {
        content.stream.extend(include_files(&loader.files));
    }
    Ok(injected)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn toks(text: &str) -> TokenStream {
        switchy_macro_toolkit::lex(text).unwrap()
    }

    fn inject(item: &TokenStream) -> String {
        let injector = YieldInjector {
            yield_path: toks("::switchy_async"),
        };
        injector.inject_item(item).to_string()
    }

    fn yields(output: &str) -> usize {
        output.matches("yield_after").count()
    }

    #[::core::prelude::v1::test]
    fn rewrites_an_await_to_a_call() {
        let item = toks("async fn f() { some_future().await; }");
        let output = inject(&item);
        assert!(
            output.contains(":: switchy_async :: task :: yield_after (some_future ()) . await"),
            "{output}"
        );
    }

    #[::core::prelude::v1::test]
    fn reaches_awaits_in_sync_fns_async_blocks_and_closures() {
        let item = toks(
            "fn f() {
                spawn(async move { a.await });
                let c = async |x| x.await;
                let d = || async { b.await };
            }",
        );
        assert_eq!(yields(&inject(&item)), 3);
    }

    #[::core::prelude::v1::test]
    fn reaches_nested_awaits_and_chains() {
        let item = toks(
            "async fn f() -> Result<(), E> {
                g(h().await).await;
                a.await.b().await?.c();
                let Some(x) = i().await else { return Ok(()) };
                match j().await { _ => {} }
                while let Some(y) = k().await {}
                loop { if l().await { break } }
                Ok(())
            }",
        );
        let output = inject(&item);
        assert_eq!(yields(&output), 8, "{output}");
        // `let ... else` takes a plain call expression, which no `}` ends.
        assert!(
            output.contains(
                "let Some (x) = :: switchy_async :: task :: yield_after (i ()) . await else"
            ),
            "{output}"
        );
    }

    #[::core::prelude::v1::test]
    fn reaches_impls_traits_and_inline_modules() {
        let item = toks(
            "mod m {
                impl Trait for S {
                    async fn a(&self) { x.await }
                    fn b(&self) -> impl Future { async { y.await } }
                }
                trait T {
                    async fn c(&self) { z.await }
                }
                mod inner {
                    async fn d() { w.await }
                }
            }",
        );
        assert_eq!(yields(&inject(&item)), 4);
    }

    #[::core::prelude::v1::test]
    fn leaves_items_with_their_own_attribute() {
        let item = toks(
            "mod m {
                #[inject_yields]
                async fn a() { x.await }
                #[switchy_async::inject_yields]
                impl S {
                    async fn b(&self) { y.await }
                }
                impl S {
                    #[inject_yields]
                    async fn c(&self) { z.await }
                    async fn d(&self) { w.await }
                }
            }",
        );
        assert_eq!(yields(&inject(&item)), 1);
    }

    #[::core::prelude::v1::test]
    fn leaves_awaits_inside_macro_invocations() {
        let item = toks(r#"async fn f() { println!("{}", x.await); }"#);
        assert_eq!(yields(&inject(&item)), 0);
    }

    #[::core::prelude::v1::test]
    fn leaves_code_without_awaits() {
        let item = toks("impl S { fn f(&self) -> i32 { 1 + g() } }");
        let original = item.to_string();
        assert_eq!(inject(&item), original);
    }

    /// A directory of its own under the system's temporary directory.
    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "switchy_async_macros_{name}_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write(path: &Path, code: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, code).unwrap();
    }

    #[::core::prelude::v1::test]
    fn loads_module_files_as_rustc_does() {
        let dir = scratch("loads");
        let src = dir.join("src");
        write(&src.join("lib.rs"), "");
        write(
            &src.join("runtime.rs"),
            "//! Runtime.\n#![allow(dead_code)]\nmod a;\nmod b;\n#[path = \"other.rs\"] mod c;\nmod inline { mod d; }\n#[cfg(any())] mod missing;\n",
        );
        write(&src.join("runtime/a.rs"), "async fn a() { x.await }");
        write(&src.join("runtime/b/mod.rs"), "mod e;");
        write(&src.join("runtime/b/e.rs"), "async fn e() { x.await }");
        write(&src.join("other.rs"), "async fn c() { x.await }");
        write(&src.join("runtime/inline/d.rs"), "async fn d() { x.await }");

        let module = toks("pub(crate) mod runtime;");
        let mut loader = ModuleLoader::new();
        let module = loader
            .load_declared_in(&module, &src.join("lib.rs"))
            .unwrap();
        assert_eq!(loader.files.len(), 6, "{:?}", loader.files);

        let output = inject(&module);
        assert_eq!(yields(&output), 4, "{output}");
        // The file's inner attributes stay inside the module.
        assert!(
            output.starts_with(
                "pub (crate) mod runtime { # ! [doc = \" Runtime.\"] #! [allow (dead_code)]"
            ),
            "{output}"
        );
        assert!(!output.contains("path ="), "{output}");
        assert!(output.contains("mod missing ;"), "{output}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[::core::prelude::v1::test]
    fn loads_from_a_crate_root_with_another_name() {
        let dir = scratch("roots");
        write(&dir.join("tests/it.rs"), "");
        write(&dir.join("tests/helpers/mod.rs"), "mod inner;");
        write(
            &dir.join("tests/helpers/inner.rs"),
            "async fn f() { x.await }",
        );

        let module = toks("mod helpers;");
        let mut loader = ModuleLoader::new();
        let module = loader
            .load_declared_in(&module, &dir.join("tests/it.rs"))
            .unwrap();
        assert_eq!(yields(&inject(&module)), 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Loads `mod runtime;` declared in `src/lib.rs` under `dir`, rendered after injection.
    fn load_runtime(dir: &Path) -> String {
        let module = toks("mod runtime;");
        let module = ModuleLoader::new()
            .load_declared_in(&module, &dir.join("src/lib.rs"))
            .unwrap();
        inject(&module)
    }

    /// `path` as the string literal a rebased include names.
    fn literal(path: &Path) -> String {
        Literal::string(&path.to_string_lossy()).repr
    }

    #[::core::prelude::v1::test]
    fn rebases_includes_onto_the_loaded_files_directory() {
        let dir = scratch("includes");
        let src = dir.join("src");
        write(&src.join("lib.rs"), "");
        write(
            &src.join("runtime.rs"),
            concat!(
                "#![doc = include_str!(\"runtime.md\")]\n",
                "mod capture;\n",
                "#[cfg(test)]\n",
                "include!(\"runtime_tests.rs\");\n",
                "mod inline { const A: &[u8] = ::core::include_bytes!(\"data/a.bin\"); }\n",
                "#[cfg_attr(doc, doc = include_str!(\"attr.md\"))]\n",
                "fn f() { let _ = concat!(include_str!(\"nested.txt\")); }\n",
                "const G: &str = include_str!(\"/absolute/g.txt\");\n",
                "include!(concat!(env!(\"OUT_DIR\"), \"/generated.rs\"));\n",
                "fn h() { println!(\"include_str!(\\\"text.rs\\\")\"); }\n",
            ),
        );
        write(
            &src.join("runtime/capture.rs"),
            "#[cfg(test)]\ninclude!(\"capture_tests.rs\");\n",
        );

        let output = load_runtime(&dir);
        for path in [
            src.join("runtime.md"),
            src.join("runtime_tests.rs"),
            src.join("data/a.bin"),
            src.join("attr.md"),
            src.join("nested.txt"),
            src.join("runtime/capture_tests.rs"),
        ] {
            assert!(output.contains(&literal(&path)), "{path:?} in {output}");
        }
        // Absolute and computed paths, and strings that only mention a macro, stay.
        assert!(output.contains("\"/absolute/g.txt\""), "{output}");
        assert!(output.contains("\"/generated.rs\""), "{output}");
        assert!(output.contains("include_str!(\\\"text.rs\\\")"), "{output}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[::core::prelude::v1::test]
    fn resolves_path_attributes_as_rustc_does() {
        let dir = scratch("paths");
        let src = dir.join("src");
        write(&src.join("lib.rs"), "");
        // `runtime.rs` is not a mod-rs file: its children sit in `runtime/`, but its `#[path]`s
        // are relative to `src/`, and an inline module's `#[path]` names a directory there.
        write(
            &src.join("runtime.rs"),
            concat!(
                "mod plain;\n",
                "#[path = \"beside.rs\"] mod beside;\n",
                "mod inline { mod child; #[path = \"named.rs\"] mod named; }\n",
                "#[path = \"elsewhere\"] mod moved { mod child; }\n",
                "#[path = \"deep/loaded.rs\"] mod loaded;\n",
            ),
        );
        write(
            &src.join("runtime/plain.rs"),
            "async fn plain() { x.await }",
        );
        write(&src.join("beside.rs"), "async fn beside() { x.await }");
        write(
            &src.join("runtime/inline/child.rs"),
            "async fn a() { x.await }",
        );
        write(
            &src.join("runtime/inline/named.rs"),
            "async fn b() { x.await }",
        );
        write(&src.join("elsewhere/child.rs"), "async fn c() { x.await }");
        // A file `#[path]` loads places its children as a mod-rs file does.
        write(
            &src.join("deep/loaded.rs"),
            "mod sibling;\nmod inline { #[path = \"p.rs\"] mod p; }\ninclude!(\"inc.rs\");\n",
        );
        write(&src.join("deep/sibling.rs"), "async fn d() { x.await }");
        write(&src.join("deep/inline/p.rs"), "async fn e() { x.await }");

        let output = load_runtime(&dir);
        assert_eq!(yields(&output), 7, "{output}");
        assert!(
            output.contains(&literal(&src.join("deep/inc.rs"))),
            "{output}"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[::core::prelude::v1::test]
    fn reports_a_missing_module_file() {
        let dir = scratch("missing");
        let module = toks("mod absent;");
        let error = ModuleLoader::new()
            .load_declared_in(&module, &dir.join("src/lib.rs"))
            .unwrap_err();
        assert!(error.contains("absent"), "{error}");
        let _ = std::fs::remove_dir_all(dir);
    }
}
