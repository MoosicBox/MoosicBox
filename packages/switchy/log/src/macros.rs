//! The event and span macros.
//!
//! Fields come first, the message (a format string and its arguments) last:
//!
//! * `name = value`: recorded as the value's kind (`Value`): strings, numbers, booleans.
//! * `name = %value` / `name = ?value`: recorded through `Display` / `Debug`.
//! * `name`, `%name`, `?name`: shorthand for `name = name` (and the same with sigils).
//! * names may be dotted (`a.b = 1`) or raw identifiers (`r#type = "t"`).
//! * `target: "..."` before everything replaces the default target, the module path.

/// Records an event at a level given as an expression.
///
/// ```
/// switchy_log::event!(switchy_log::Level::INFO, count = 3, "loaded {} items", 3);
/// switchy_log::event!(target: "app.io", switchy_log::Level::WARN, path = %"a.txt", "slow read");
/// ```
#[macro_export]
macro_rules! event {
    (target: $target:expr, $level:expr, $($rest:tt)+) => {
        $crate::__fields!(@event ($target, $level) () $($rest)+)
    };
    ($level:expr, $($rest:tt)+) => {
        $crate::__fields!(@event (::core::module_path!(), $level) () $($rest)+)
    };
}

/// Creates a span at a level given as an expression.
///
/// ```
/// let span = switchy_log::span!(switchy_log::Level::INFO, "request", id = 7);
/// let _entered = span.enter();
/// ```
#[macro_export]
macro_rules! span {
    (target: $target:expr, $level:expr, $name:expr $(, $($fields:tt)*)?) => {
        $crate::__fields!(@span ($target, $level, $name) () $($($fields)*)?)
    };
    ($level:expr, $name:expr $(, $($fields:tt)*)?) => {
        $crate::__fields!(@span (::core::module_path!(), $level, $name) () $($($fields)*)?)
    };
}

/// Whether an event at this level (and target) would be recorded now.
///
/// ```
/// if switchy_log::enabled!(switchy_log::Level::TRACE) {
///     // Work only worth doing for a trace record.
/// }
/// ```
#[macro_export]
macro_rules! enabled {
    (target: $target:expr, $level:expr) => {{
        static __META: $crate::Metadata<'static> = $crate::Metadata::new(
            ::core::concat!("enabled ", ::core::file!(), ":", ::core::line!()),
            $target,
            $level,
            ::core::option::Option::Some(::core::module_path!()),
            ::core::option::Option::Some(::core::file!()),
            ::core::option::Option::Some(::core::line!()),
            &[],
            $crate::Kind::Event,
        );
        static __CALLSITE: $crate::Callsite = $crate::Callsite::new(&__META);
        $crate::level_enabled($level) && __CALLSITE.is_enabled()
    }};
    ($level:expr) => {
        $crate::enabled!(target: ::core::module_path!(), $level)
    };
}

macro_rules! level_macros {
    ($d:tt $($event:ident $span:ident $level:ident),+ $(,)?) => {$(
        #[doc = ::core::concat!("Records an event at [`Level::", stringify!($level), "`](crate::Level::", stringify!($level), ").")]
        ///
        /// See [`event!`](crate::event) for the field syntax.
        #[macro_export]
        macro_rules! $event {
            (target: $d target:expr, $d($d rest:tt)+) => {
                $crate::event!(target: $d target, $crate::Level::$level, $d($d rest)+)
            };
            ($d($d rest:tt)+) => {
                $crate::event!($crate::Level::$level, $d($d rest)+)
            };
        }

        #[doc = ::core::concat!("Creates a span at [`Level::", stringify!($level), "`](crate::Level::", stringify!($level), ").")]
        ///
        /// See [`span!`](crate::span) for the field syntax.
        #[macro_export]
        macro_rules! $span {
            (target: $d target:expr, $d name:expr $d(, $d($d fields:tt)*)?) => {
                $crate::span!(target: $d target, $crate::Level::$level, $d name $d(, $d($d fields)*)?)
            };
            ($d name:expr $d(, $d($d fields:tt)*)?) => {
                $crate::span!($crate::Level::$level, $d name $d(, $d($d fields)*)?)
            };
        }
    )+};
}

level_macros!($
    trace trace_span TRACE,
    debug debug_span DEBUG,
    info info_span INFO,
    warn warn_span WARN,
    error error_span ERROR,
);

/// Collects fields one at a time into `{(name) (value)}` pairs, then emits the record.
#[doc(hidden)]
#[macro_export]
macro_rules! __fields {
    // name = ?value
    (@$kind:ident $head:tt ($($acc:tt)*) $($name:ident).+ = ?$value:expr $(, $($rest:tt)*)?) => {
        $crate::__fields!(@$kind $head ($($acc)* {(::core::stringify!($($name).+)) ($crate::field::debug(&$value))}) $($($rest)*)?)
    };
    // name = %value
    (@$kind:ident $head:tt ($($acc:tt)*) $($name:ident).+ = %$value:expr $(, $($rest:tt)*)?) => {
        $crate::__fields!(@$kind $head ($($acc)* {(::core::stringify!($($name).+)) ($crate::field::display(&$value))}) $($($rest)*)?)
    };
    // name = value
    (@$kind:ident $head:tt ($($acc:tt)*) $($name:ident).+ = $value:expr $(, $($rest:tt)*)?) => {
        $crate::__fields!(@$kind $head ($($acc)* {(::core::stringify!($($name).+)) ($value)}) $($($rest)*)?)
    };
    // ?name
    (@$kind:ident $head:tt ($($acc:tt)*) ?$($name:ident).+ $(, $($rest:tt)*)?) => {
        $crate::__fields!(@$kind $head ($($acc)* {(::core::stringify!($($name).+)) ($crate::field::debug(&$($name).+))}) $($($rest)*)?)
    };
    // %name
    (@$kind:ident $head:tt ($($acc:tt)*) %$($name:ident).+ $(, $($rest:tt)*)?) => {
        $crate::__fields!(@$kind $head ($($acc)* {(::core::stringify!($($name).+)) ($crate::field::display(&$($name).+))}) $($($rest)*)?)
    };
    // name
    (@$kind:ident $head:tt ($($acc:tt)*) $($name:ident).+ $(, $($rest:tt)*)?) => {
        $crate::__fields!(@$kind $head ($($acc)* {(::core::stringify!($($name).+)) ($($name).+)}) $($($rest)*)?)
    };
    // The fields are done and there is no message.
    (@event ($target:expr, $level:expr) ($($acc:tt)*)) => {
        $crate::__emit_event!(($target, $level) $($acc)*)
    };
    (@span $head:tt ($($acc:tt)*)) => {
        $crate::__emit_span!($head $($acc)*)
    };
    // The rest is the message: a format string and its arguments, first among the fields.
    (@event ($target:expr, $level:expr) ($($acc:tt)*) $($message:tt)+) => {
        $crate::__emit_event!(($target, $level) {("message") (::core::format_args!($($message)+))} $($acc)*)
    };
}

#[doc(hidden)]
#[macro_export]
macro_rules! __emit_event {
    (($target:expr, $level:expr) $({($name:expr) ($value:expr)})*) => {{
        static __META: $crate::Metadata<'static> = $crate::Metadata::new(
            ::core::concat!("event ", ::core::file!(), ":", ::core::line!()),
            $target,
            $level,
            ::core::option::Option::Some(::core::module_path!()),
            ::core::option::Option::Some(::core::file!()),
            ::core::option::Option::Some(::core::line!()),
            &[$($name),*],
            $crate::Kind::Event,
        );
        static __CALLSITE: $crate::Callsite = $crate::Callsite::new(&__META);
        if $crate::level_enabled($level) && __CALLSITE.is_enabled() {
            $crate::dispatch::event(
                &__META,
                &$crate::field::ValueSet::new(__META.fields(), &[$(&$value as &dyn $crate::field::Value),*]),
            );
        }
    }};
}

#[doc(hidden)]
#[macro_export]
macro_rules! __emit_span {
    (($target:expr, $level:expr, $span_name:expr) $({($name:expr) ($value:expr)})*) => {{
        static __META: $crate::Metadata<'static> = $crate::Metadata::new(
            $span_name,
            $target,
            $level,
            ::core::option::Option::Some(::core::module_path!()),
            ::core::option::Option::Some(::core::file!()),
            ::core::option::Option::Some(::core::line!()),
            &[$($name),*],
            $crate::Kind::Span,
        );
        static __CALLSITE: $crate::Callsite = $crate::Callsite::new(&__META);
        if $crate::level_enabled($level) && __CALLSITE.is_enabled() {
            $crate::Span::new(
                &__META,
                &$crate::field::ValueSet::new(__META.fields(), &[$(&$value as &dyn $crate::field::Value),*]),
                $crate::span::current_span(),
            )
        } else {
            $crate::Span::none()
        }
    }};
}
