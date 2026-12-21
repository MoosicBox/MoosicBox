//! Regular expressions with regex 1.x's syntax and match semantics, in linear time.
//!
//! A pattern written for the `regex` crate compiles here to the same matches: leftmost-first
//! (Perl-like) alternation and repetition, the same capture groups, the same flags (`i`, `m`,
//! `s`, `U`, `u`, `R`, `x`), Unicode classes (`\pL`, `\p{Greek}`, `\w` and friends, Unicode
//! 16.0 data) and Unicode case folding. Patterns that regex rejects are rejected with the same
//! error text, so what a user sees for a bad pattern does not change.
//!
//! Every search takes time linear in the haystack (times the pattern's size): there is no
//! backtracking, so no pattern can make a search take exponential time. A lazy DFA answers most
//! searches; the NFA simulation behind it places capture groups and takes over where the DFA
//! cannot (Unicode word boundaries next to non-ASCII text, or a cache that keeps overflowing).
//!
//! # Examples
//!
//! ```
//! use switchy_regex::Regex;
//!
//! let re = Regex::new(r"(?m)^(?<key>\w+)=(\d+)$").unwrap();
//! let text = "a=1\nbb=22\n";
//! let pairs: Vec<_> = re
//!     .captures_iter(text)
//!     .map(|c| (c.name("key").unwrap().as_str(), c.get(2).unwrap().as_str()))
//!     .collect();
//! assert_eq!(pairs, [("a", "1"), ("bb", "22")]);
//!
//! let error = Regex::new("(").unwrap_err();
//! assert_eq!(error.to_string(), "regex parse error:\n    (\n    ^\nerror: unclosed group");
//! ```

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

mod ast;
mod backtrack;
mod class;
mod dfa;
pub mod ecma;
mod error;
mod hir;
mod literal;
mod look;
mod nfa;
mod onepass;
mod parse;
mod pikevm;
mod pool;
mod program;
mod simd;
mod unicode;
mod unit;
// Generated data tables, kept as the generator writes them.
#[rustfmt::skip]
mod unicode_tables;

pub use error::Error;

/// Defines a regex type over one kind of haystack, with its match, captures and iterators.
macro_rules! regex_api {
    (haystack = $hay:ty, utf8 = $utf8:expr, slice = $slice:ident, what = $what:literal) => {
        use std::ops::Range;
        use std::sync::Arc;

        use crate::Error;
        use crate::pikevm::NONE;
        use crate::program::{Config, Program};

        #[doc = concat!("A compiled regular expression that searches ", $what, ".")]
        #[derive(Clone)]
        pub struct Regex {
            program: Arc<Program>,
        }

        impl std::fmt::Debug for Regex {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.debug_tuple("Regex").field(&self.as_str()).finish()
            }
        }

        impl std::fmt::Display for Regex {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(self.as_str())
            }
        }

        impl std::str::FromStr for Regex {
            type Err = Error;

            fn from_str(pattern: &str) -> Result<Self, Error> {
                Self::new(pattern)
            }
        }

        impl Regex {
            /// Compiles `pattern` with the default options.
            ///
            /// # Errors
            ///
            /// The pattern is not valid regex syntax, or compiles to more than the default size
            /// limit (10 MiB).
            pub fn new(pattern: &str) -> Result<Self, Error> {
                RegexBuilder::new(pattern).build()
            }

            /// The pattern this was compiled from.
            #[must_use]
            pub fn as_str(&self) -> &str {
                &self.program.pattern
            }

            /// Whether `haystack` contains a match.
            #[must_use]
            pub fn is_match(&self, haystack: &$hay) -> bool {
                self.program.is_match(haystack.as_ref(), 0)
            }

            /// The leftmost-first match in `haystack`.
            #[must_use]
            pub fn find<'h>(&self, haystack: &'h $hay) -> Option<Match<'h>> {
                self.program
                    .find(haystack.as_ref(), 0)
                    .map(|(start, end)| Match {
                        haystack,
                        start,
                        end,
                    })
            }

            /// Every non-overlapping match in `haystack`, left to right.
            pub const fn find_iter<'r, 'h>(&'r self, haystack: &'h $hay) -> Matches<'r, 'h> {
                Matches {
                    program: &self.program,
                    haystack,
                    at: 0,
                    last_end: None,
                }
            }

            /// The leftmost-first match in `haystack` with its capture groups.
            #[must_use]
            pub fn captures<'h>(&self, haystack: &'h $hay) -> Option<Captures<'h>> {
                self.program
                    .captures(haystack.as_ref(), 0)
                    .map(|slots| Captures::new(haystack, slots, &self.program))
            }

            /// Every non-overlapping match in `haystack` with its capture groups.
            pub const fn captures_iter<'r, 'h>(
                &'r self,
                haystack: &'h $hay,
            ) -> CaptureMatches<'r, 'h> {
                CaptureMatches {
                    program: &self.program,
                    haystack,
                    at: 0,
                    last_end: None,
                }
            }

            /// Each group's name, group 0 (the whole match) first; unnamed groups are `None`.
            pub fn capture_names(&self) -> CaptureNames<'_> {
                CaptureNames(self.program.names.iter())
            }

            /// How many groups the pattern has, group 0 included.
            #[must_use]
            pub fn captures_len(&self) -> usize {
                self.program.names.len()
            }

            /// Whether the pattern asserts a Unicode word boundary: `\b`, `\B`, `\<`, `\>` or
            /// a `\b{...}` with the `u` flag on. Engines that are DFAs alone cannot run these
            /// (`regex-automata`'s DFAs refuse to build them), so callers matching what such an
            /// engine accepts reject them too.
            ///
            /// ```
            /// use switchy_regex::Regex;
            ///
            /// assert!(Regex::new(r"\bword").unwrap().has_unicode_word_boundary());
            /// assert!(!Regex::new(r"(?-u:\b)word").unwrap().has_unicode_word_boundary());
            /// assert!(!Regex::new(r"word").unwrap().has_unicode_word_boundary());
            /// ```
            #[must_use]
            pub fn has_unicode_word_boundary(&self) -> bool {
                self.program.has_unicode_word_boundary()
            }
        }

        /// Options for compiling a [`Regex`].
        #[derive(Clone, Debug)]
        pub struct RegexBuilder {
            pattern: String,
            config: Config,
        }

        impl RegexBuilder {
            /// Options for `pattern`, all defaults.
            #[must_use]
            pub fn new(pattern: &str) -> Self {
                Self {
                    pattern: pattern.to_string(),
                    config: Config::default(),
                }
            }

            /// Compiles the pattern.
            ///
            /// # Errors
            ///
            /// The pattern is not valid regex syntax, or compiles to more than the size limit.
            pub fn build(&self) -> Result<Regex, Error> {
                Ok(Regex {
                    program: Program::new(&self.pattern, &self.config, $utf8)?,
                })
            }

            /// Starts the pattern with the `i` flag on: letters match either case.
            pub const fn case_insensitive(&mut self, yes: bool) -> &mut Self {
                self.config.case_insensitive = yes;
                self
            }

            /// Starts the pattern with the `u` flag on (the default) or off. Off, classes and
            /// case folding cover ASCII only.
            pub const fn unicode(&mut self, yes: bool) -> &mut Self {
                self.config.unicode = yes;
                self
            }

            /// The most memory, in bytes, the compiled pattern may take (default 10 MiB).
            pub const fn size_limit(&mut self, bytes: usize) -> &mut Self {
                self.config.size_limit = bytes;
                self
            }
        }

        /// One match: where it is in the haystack, and its text.
        #[derive(Clone, Copy, PartialEq, Eq)]
        pub struct Match<'h> {
            haystack: &'h $hay,
            start: usize,
            end: usize,
        }

        impl std::fmt::Debug for Match<'_> {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.debug_struct("Match")
                    .field("start", &self.start)
                    .field("end", &self.end)
                    .field($what, &self.$slice())
                    .finish()
            }
        }

        impl<'h> Match<'h> {
            /// Where the match starts (a byte offset).
            #[must_use]
            pub const fn start(&self) -> usize {
                self.start
            }

            /// Where the match ends (a byte offset, exclusive).
            #[must_use]
            pub const fn end(&self) -> usize {
                self.end
            }

            /// `start..end`.
            #[must_use]
            pub const fn range(&self) -> Range<usize> {
                self.start..self.end
            }

            /// The match's length in bytes.
            #[must_use]
            pub const fn len(&self) -> usize {
                self.end - self.start
            }

            /// Whether the match is empty.
            #[must_use]
            pub const fn is_empty(&self) -> bool {
                self.start == self.end
            }

            /// The matched text.
            #[must_use]
            pub fn $slice(&self) -> &'h $hay {
                &self.haystack[self.start..self.end]
            }
        }

        /// A match's capture groups.
        pub struct Captures<'h> {
            haystack: &'h $hay,
            slots: Vec<usize>,
            program: Arc<Program>,
        }

        impl std::fmt::Debug for Captures<'_> {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.debug_list().entries(self.iter()).finish()
            }
        }

        impl<'h> Captures<'h> {
            fn new(haystack: &'h $hay, slots: Vec<usize>, program: &Arc<Program>) -> Self {
                Self {
                    haystack,
                    slots,
                    program: Arc::clone(program),
                }
            }

            /// Group `index` (0 is the whole match), if it took part in the match.
            #[must_use]
            pub fn get(&self, index: usize) -> Option<Match<'h>> {
                let start = *self.slots.get(2 * index)?;
                let end = *self.slots.get(2 * index + 1)?;
                (start != NONE && end != NONE).then_some(Match {
                    haystack: self.haystack,
                    start,
                    end,
                })
            }

            /// The group named `name`, if it took part in the match.
            #[must_use]
            pub fn name(&self, name: &str) -> Option<Match<'h>> {
                let index = self
                    .program
                    .names
                    .iter()
                    .position(|n| n.as_deref() == Some(name))?;
                self.get(index)
            }

            /// How many groups the pattern has, group 0 included.
            #[must_use]
            pub const fn len(&self) -> usize {
                self.slots.len() / 2
            }

            /// Whether there are no groups (never: group 0 always exists).
            #[must_use]
            pub const fn is_empty(&self) -> bool {
                self.slots.is_empty()
            }

            /// Every group in order, `None` for groups that did not take part.
            pub fn iter(&self) -> impl Iterator<Item = Option<Match<'h>>> + '_ {
                (0..self.len()).map(|i| self.get(i))
            }
        }

        /// The names of a [`Regex`]'s groups.
        #[derive(Clone, Debug)]
        pub struct CaptureNames<'r>(std::slice::Iter<'r, Option<Box<str>>>);

        impl<'r> Iterator for CaptureNames<'r> {
            type Item = Option<&'r str>;

            fn next(&mut self) -> Option<Self::Item> {
                self.0.next().map(Option::as_deref)
            }
        }

        /// The matches of [`Regex::find_iter`].
        pub struct Matches<'r, 'h> {
            program: &'r Arc<Program>,
            haystack: &'h $hay,
            at: usize,
            last_end: Option<usize>,
        }

        impl<'h> Iterator for Matches<'_, 'h> {
            type Item = Match<'h>;

            fn next(&mut self) -> Option<Match<'h>> {
                let (program, haystack) = (self.program, self.haystack);
                let bytes: &[u8] = haystack.as_ref();
                let (start, end) =
                    crate::advance(&mut self.at, &mut self.last_end, bytes.len(), |at| {
                        program.find(bytes, at)
                    })?;
                Some(Match {
                    haystack,
                    start,
                    end,
                })
            }
        }

        /// The matches of [`Regex::captures_iter`].
        pub struct CaptureMatches<'r, 'h> {
            program: &'r Arc<Program>,
            haystack: &'h $hay,
            at: usize,
            last_end: Option<usize>,
        }

        impl<'h> Iterator for CaptureMatches<'_, 'h> {
            type Item = Captures<'h>;

            fn next(&mut self) -> Option<Captures<'h>> {
                let (program, haystack) = (self.program, self.haystack);
                let bytes: &[u8] = haystack.as_ref();
                let mut found = None;
                crate::advance(&mut self.at, &mut self.last_end, bytes.len(), |at| {
                    let slots = program.captures(bytes, at)?;
                    let bounds = (slots[0], slots[1]);
                    found = Some(slots);
                    Some(bounds)
                })?;
                found.map(|slots| Captures::new(haystack, slots, program))
            }
        }
    };
}

/// Moves an iterator of matches forward: the next match at or after `at`, but never an empty
/// match where the previous match ended (then it searches again one byte on).
fn advance(
    at: &mut usize,
    last_end: &mut Option<usize>,
    len: usize,
    mut find: impl FnMut(usize) -> Option<(usize, usize)>,
) -> Option<(usize, usize)> {
    if *at > len {
        return None;
    }
    let mut found = find(*at)?;
    if found.0 == found.1 && Some(found.1) == *last_end {
        *at += 1;
        if *at > len {
            return None;
        }
        found = find(*at)?;
    }
    *at = found.1;
    *last_end = Some(found.1);
    Some(found)
}

mod string {
    regex_api!(haystack = str, utf8 = true, slice = as_str, what = "text");
}

pub use string::{CaptureMatches, CaptureNames, Captures, Match, Matches, Regex, RegexBuilder};

/// Regular expressions over bytes that need not be UTF-8.
///
/// Patterns may match any byte here (`(?-u:\xFF)`, `(?-u).`), and empty matches may fall inside
/// a UTF-8 sequence.
pub mod bytes {
    regex_api!(
        haystack = [u8],
        utf8 = false,
        slice = as_bytes,
        what = "bytes"
    );
}
