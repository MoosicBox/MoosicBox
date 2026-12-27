//! Runs the scripts that the renderer writes for actions in a JS engine, with
//! a `ctx` and page that record what is done to them.

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

use hyperchad_actions::{
    ActionType, ElementTarget, Key, LogLevel, StyleAction, Target,
    dsl::{BinaryOp, Block, Expression, Literal, MatchArm, Pattern, Statement, UnaryOp},
    logic::{Arithmetic, CalcValue, Value, eq, get_event_value, get_width_px_self},
};
use hyperchad_renderer::HtmlTagRenderer as _;
use hyperchad_renderer_vanilla_js::VanillaJsTagRenderer;
use hyperchad_template::{IntoActionEffect, container};
use hyperchad_template_actions_dsl::actions_dsl;
use hyperchad_transformer_models::Visibility;
use pretty_assertions::assert_eq;
use rquickjs::{CatchResultExt as _, Context, Runtime};

/// What `ctx` and the page have for an action, and a record of its calls.
const PAGE: &str = r"
var calls = [];
var ids = (elements) => elements.filter((x) => x).map((x) => x.id);
var visibility = {};
var element = (id) => ({
    id,
    children: [],
    clientWidth: 200,
    dataset: { trackId: 'v' },
    style: { get visibility() { return visibility[id] ?? 'visible'; } },
});
var document = {
    getElementById: element,
    querySelector: (selector) => element(selector),
    querySelectorAll: (selector) => [element(selector)],
};
var console = { log: (x) => calls.push(['log', x]) };
var navigate = (url) => calls.push(['navigate', url]);
var triggerAction = (x) => calls.push(['action', x.action, x.value]);
var branches = [];
var ctx = {
    element: { ...element('me'), querySelectorAll: document.querySelectorAll },
    event: { clientX: 7, clientY: 9 },
    value: 'v',
    ss: (x, name, value) => calls.push(['ss', ids(x), name, value]),
    rs: (x, name) => calls.push(['rs', ids(x), name]),
    cf: (x, name) => calls.push(['cf', ids(x), name]),
    us: (key, value) => calls.push(['us', key, value]),
    ust: (key, a, b) => calls.push(['ust', key, a, b]),
    gus: (key) => `state of ${key}`,
    throttle: (f, ms) => { calls.push(['throttle', ms]); f(); },
    delay: (f, ms) => { calls.push(['delay', ms]); f(); },
    range: (start, end, inclusive) => Array.from(
        { length: Math.max(0, end - start + (inclusive ? 1 : 0)) },
        (_, i) => start + i,
    ),
    ar: (reset) => branches.push(reset),
    gr: (reset) => reset + branches.join(''),
};
function run(script) {
    'use strict';
    calls = [];
    branches = [];
    const undo = eval(script);
    return [JSON.stringify(calls), typeof undo === 'string' ? undo : ''];
}
";

/// Renders `effect` as an attribute, and returns the script a browser reads.
fn script(effect: impl IntoActionEffect) -> String {
    let mut containers = container! { div fx-click=(effect.into_action_effect()) {} };
    let mut html = vec![];
    VanillaJsTagRenderer::default()
        .element_attrs_to_html(&mut html, &containers.remove(0), false)
        .unwrap();
    let html = String::from_utf8(html).unwrap();
    let (_, attr) = html.split_once(" v-onclick=\"").unwrap();
    let (attr, _) = attr.split_once('"').unwrap();
    html_escape::decode_html_entities(attr).into_owned()
}

/// Runs an action, and then what undoes it, after `setup`. Returns the calls of
/// both as JSON.
fn run_with(setup: &str, effect: impl IntoActionEffect) -> (String, String) {
    let script = script(effect);
    let context = Context::full(&Runtime::new().unwrap()).unwrap();
    context.with(|ctx| {
        ctx.eval::<(), _>(PAGE).catch(&ctx).unwrap();
        ctx.eval::<(), _>(setup).catch(&ctx).unwrap();
        let run: rquickjs::Function = ctx.globals().get("run").unwrap();
        let call = |script: &str| -> Vec<String> {
            run.call((script,))
                .catch(&ctx)
                .unwrap_or_else(|e| panic!("{script}: {e}"))
        };

        let mut done = call(&script);
        let undone = call(&done.remove(1)).remove(0);
        (done.remove(0), undone)
    })
}

fn run(effect: impl IntoActionEffect) -> String {
    run_with("", effect).0
}

/// The value of an expression as JSON.
fn value_of(expr: Expression) -> String {
    let calls = run(ActionType::Multi(vec![
        ActionType::Let {
            name: "x".to_string(),
            value: expr,
        },
        ActionType::Custom {
            action: "[x]".to_string(),
        },
    ]));
    calls
        .strip_prefix("[[\"action\",[")
        .and_then(|x| x.strip_suffix("],null]]"))
        .unwrap_or_else(|| panic!("{calls}"))
        .to_string()
}

const fn int(x: i64) -> Expression {
    Expression::Literal(Literal::Integer(x))
}

fn string(x: &str) -> Expression {
    Expression::Literal(Literal::string(x))
}

fn var(x: &str) -> Expression {
    Expression::Variable(x.to_string())
}

fn log(message: &str) -> ActionType {
    ActionType::Log {
        message: message.to_string(),
        level: LogLevel::Info,
    }
}

fn boxed(x: Expression) -> Box<Expression> {
    Box::new(x)
}

fn binary(left: Expression, op: BinaryOp, right: Expression) -> Expression {
    Expression::Binary {
        left: boxed(left),
        op,
        right: boxed(right),
    }
}

const fn arm(pattern: Pattern, body: Expression) -> MatchArm {
    MatchArm { pattern, body }
}

fn bind(name: &str, value: Expression) -> Statement {
    Statement::Let {
        name: name.to_string(),
        value,
    }
}

const fn block(statements: Vec<Statement>) -> Expression {
    Expression::Block(Block { statements })
}

const TITLES: [&str; 6] = [
    "50% off",
    "%41 %zz %",
    "\"double\" 'single' `back` ${no} $& \\",
    "&#39;+alert(1)+&#39; &amp; &quot; <b></script>",
    "one\ntwo\r\n\tthree\u{2028}\0",
    "🎵 é 日本",
];

#[test_log::test]
fn text_arrives_as_it_is() {
    // How JS writes it as JSON
    let json = |title: &str| {
        let mut json = String::from('"');
        for c in title.chars() {
            match c {
                '"' | '\\' => json.extend(['\\', c]),
                '\n' => json.push_str("\\n"),
                '\r' => json.push_str("\\r"),
                '\t' => json.push_str("\\t"),
                '\0' => json.push_str("\\u0000"),
                c => json.push(c),
            }
        }
        json + "\""
    };

    for title in TITLES {
        let text = json(title);
        let calls = run(actions_dsl! {
            log(title);
            navigate(title);
            set_ui_state(title, title);
            toggle_ui_state(title, title, title);
            set_background_self(title);
            invoke(title.to_string(), get_event_value());
        });
        assert_eq!(
            calls,
            format!(
                r#"[["log",{text}],["navigate",{text}],["us",{text},{text}],["ust",{text},{text},{text}],["ss",["me"],"background",{text}],["action",{text},{{"String":"v"}}]]"#
            )
        );

        let id = title.to_string();
        let (done, undone) = run_with("", ActionType::hide_by_id(id.as_str()));
        assert_eq!(done, format!(r#"[["ss",[{text}],"visibility","hidden"]]"#));
        assert_eq!(undone, format!(r#"[["rs",[{text}],"visibility"]]"#));

        assert_eq!(value_of(string(title)), text);
        assert_eq!(
            run(eq(get_event_value(), Value::String(id)).then(ActionType::NoOp)),
            "[]"
        );
    }
}

#[test_log::test]
fn literals_and_variables() {
    assert_eq!(value_of(int(-42)), "-42");
    assert_eq!(value_of(Expression::Literal(Literal::Float(1.5))), "1.5");
    assert_eq!(value_of(Expression::Literal(Literal::Bool(true))), "true");
    assert_eq!(value_of(Expression::Literal(Literal::Unit)), "null");
    assert_eq!(value_of(var("event_value")), "\"v\"");
    assert_eq!(value_of(var("Visibility::Hidden")), "\"hidden\"");
    assert_eq!(value_of(var("AppAction::Play")), "\"Play\"");
    let not_finite = Expression::Literal(Literal::Float(f64::NEG_INFINITY));
    assert_eq!(value_of(binary(not_finite, BinaryOp::Less, int(0))), "true");
}

#[test_log::test]
fn element_references() {
    let field = |object| Expression::Field {
        object: boxed(object),
        field: "id".to_string(),
    };
    let pick = |x: &str| binary(string("a"), BinaryOp::Add, string(x));

    for (reference, id) in [
        (Expression::ElementRef(boxed(string(".b"))), "\".b\""),
        (Expression::ElementRef(boxed(pick("b"))), "\"ab\""),
        (Expression::ElementByIdRef(boxed(pick("c"))), "\"ac\""),
        (var("self"), "\"me\""),
    ] {
        assert_eq!(value_of(field(reference)), id);
    }
}

#[test_log::test]
fn operators() {
    for (op, value) in [
        (BinaryOp::Add, "9"),
        (BinaryOp::Subtract, "5"),
        (BinaryOp::Multiply, "14"),
        (BinaryOp::Divide, "3.5"),
        (BinaryOp::Modulo, "1"),
        (BinaryOp::Equal, "false"),
        (BinaryOp::NotEqual, "true"),
        (BinaryOp::Less, "false"),
        (BinaryOp::LessEqual, "false"),
        (BinaryOp::Greater, "true"),
        (BinaryOp::GreaterEqual, "true"),
        (BinaryOp::And, "2"),
        (BinaryOp::Or, "7"),
        (BinaryOp::BitAnd, "2"),
        (BinaryOp::BitOr, "7"),
        (BinaryOp::BitXor, "5"),
    ] {
        assert_eq!(value_of(binary(int(7), op, int(2))), value);
    }

    for (op, value) in [
        (UnaryOp::Not, "false"),
        (UnaryOp::Minus, "3"),
        (UnaryOp::Plus, "-3"),
        (UnaryOp::Ref, "-3"),
    ] {
        let expr = boxed(int(-3));
        assert_eq!(value_of(Expression::Unary { op, expr }), value);
    }

    let sum = Expression::Grouping(boxed(binary(int(1), BinaryOp::Add, int(2))));
    assert_eq!(value_of(binary(sum, BinaryOp::Multiply, int(3))), "9");
}

#[test_log::test]
fn calls_and_collections() {
    let list = Expression::Array(vec![int(3), string("a"), Expression::Tuple(vec![int(1)])]);
    assert_eq!(value_of(list), "[3,\"a\",[1]]");
    assert_eq!(
        value_of(Expression::Call {
            function: "Math.max".to_string(),
            args: vec![int(1), int(5)],
        }),
        "5"
    );
    assert_eq!(
        value_of(Expression::MethodCall {
            receiver: boxed(int(5)),
            method: "toFixed".to_string(),
            args: vec![int(1)],
        }),
        "\"5.0\""
    );

    let range = |start, end, inclusive| Expression::Range {
        start,
        end,
        inclusive,
    };
    assert_eq!(value_of(range(None, Some(boxed(int(3))), false)), "[0,1,2]");
    let from_one = range(Some(boxed(int(1))), Some(boxed(int(3))), true);
    assert_eq!(value_of(from_one.clone()), "[1,2,3]");

    // A closure, given to a method
    assert_eq!(
        value_of(Expression::MethodCall {
            receiver: boxed(from_one),
            method: "map".to_string(),
            args: vec![Expression::Closure {
                params: vec!["x".to_string()],
                body: boxed(binary(var("x"), BinaryOp::Multiply, int(2))),
            }],
        }),
        "[2,4,6]"
    );
    assert_eq!(value_of(Expression::RawRust("1 + 1".to_string())), "2");
}

#[test_log::test]
fn conditions() {
    let choose = |x: bool, else_branch| {
        value_of(Expression::If {
            condition: boxed(Expression::Literal(Literal::Bool(x))),
            then_branch: boxed(string("then")),
            else_branch,
        })
    };
    assert_eq!(choose(true, None), "\"then\"");
    assert_eq!(choose(false, None), "null");
    assert_eq!(choose(false, Some(boxed(int(0)))), "0");
}

#[test_log::test]
fn matches() {
    let matched = |value: Expression| {
        value_of(Expression::Match {
            expr: boxed(value),
            arms: vec![
                arm(Pattern::Literal(Literal::Integer(1)), string("one")),
                arm(
                    Pattern::Variant {
                        enum_name: "Visibility".to_string(),
                        variant: "Hidden".to_string(),
                        fields: vec![],
                    },
                    string("gone"),
                ),
                arm(
                    Pattern::Variable("other".to_string()),
                    binary(var("other"), BinaryOp::Add, int(1)),
                ),
                arm(Pattern::Wildcard, string("unreachable")),
            ],
        })
    };
    assert_eq!(matched(int(1)), "\"one\"");
    assert_eq!(matched(int(5)), "6");
    assert_eq!(matched(var("Visibility::Hidden")), "\"gone\"");

    let expr = || boxed(int(2));
    let literal = arm(Pattern::Literal(Literal::Integer(1)), int(1));
    let wildcard = arm(Pattern::Wildcard, int(9));
    let arms = vec![literal.clone(), wildcard];
    assert_eq!(value_of(Expression::Match { expr: expr(), arms }), "9");
    let arms = vec![literal];
    assert_eq!(value_of(Expression::Match { expr: expr(), arms }), "null");
}

#[test_log::test]
fn blocks() {
    let add = |x: Expression| bind("n", binary(var("n"), BinaryOp::Add, x));
    let is = |x| binary(var("n"), BinaryOp::Equal, int(x));
    let body = |statements| Block { statements };

    assert_eq!(
        value_of(block(vec![
            bind("n", int(0)),
            Statement::For {
                pattern: "i".to_string(),
                iter: Expression::Array(vec![int(1), int(2)]),
                body: body(vec![add(var("i"))]),
            },
            Statement::While {
                condition: binary(var("n"), BinaryOp::Less, int(10)),
                body: body(vec![add(int(4))]),
            },
            Statement::If {
                condition: is(11),
                then_block: body(vec![add(int(100))]),
                else_block: Some(body(vec![add(int(1000))])),
            },
            Statement::Block(body(vec![add(int(1))])),
            Statement::Match {
                expr: var("n"),
                arms: vec![],
            },
            Statement::Expression(var("n")),
        ])),
        "112"
    );
    assert_eq!(value_of(block(vec![bind("n", int(1))])), "null");
    assert_eq!(value_of(block(vec![])), "null");
}

#[test_log::test]
fn arithmetic_keeps_its_order() {
    let real = |x| Value::Real(x);
    let result = |x: Arithmetic| {
        run(ActionType::Parameterized {
            action: Box::new(ActionType::Custom {
                action: "0".to_string(),
            }),
            value: Value::Arithmetic(Box::new(x)),
        })
    };
    let sum = |a, b| Value::Arithmetic(Box::new(Arithmetic::Plus(real(a), real(b))));

    assert_eq!(
        result(Arithmetic::Multiply(sum(1.0, 2.0), real(3.0))),
        r#"[["action",0,9]]"#
    );
    assert_eq!(
        result(Arithmetic::Minus(real(10.0), sum(1.0, 2.0))),
        r#"[["action",0,7]]"#
    );
    assert_eq!(
        result(Arithmetic::Minus(real(1.0), real(-2.0))),
        r#"[["action",0,3]]"#
    );
    assert_eq!(
        result(Arithmetic::Min(sum(1.0, 2.0), real(f32::INFINITY))),
        r#"[["action",0,3]]"#
    );
    assert_eq!(
        run(actions_dsl! {
            invoke(true, clamp(0.5, (get_width_px_self() + get_width_px_self()) / get_width_px_self(), 1.5))
        }),
        r#"[["action",{"Literal":{"Bool":true}},1.5]]"#
    );
    assert_eq!(
        run(eq(get_width_px_self().plus(1.0), 201.0).then(log("wide"))),
        r#"[["log","wide"]]"#
    );
}

#[test_log::test]
fn custom_actions() {
    assert_eq!(
        run(actions_dsl! {
            custom("Play");
            custom("{\"Seek\":{\"title\":\"50% off\"}}");
        }),
        r#"[["action","Play",null],["action",{"Seek":{"title":"50% off"}},null]]"#
    );
}

enum State {
    Open,
    Closed,
}

#[test_log::test]
fn matches_of_a_template() {
    let choose = |state: &State| {
        run(actions_dsl! {
            on_event("x", |value| {
                let panel = element_by_id("panel");
                match state {
                    State::Open => panel.show(),
                    State::Closed => panel.hide(),
                }
            })
        })
    };
    let calls = |value| format!(r#"[["ss",["panel"],"visibility","{value}"]]"#);
    assert_eq!(choose(&State::Open), calls("visible"));
    assert_eq!(choose(&State::Closed), calls("hidden"));
}

#[test_log::test]
fn keys_are_text() {
    let key = |key| CalcValue::Key { key };
    assert_eq!(
        run(eq(key(Key::Escape), Value::Key(Key::Escape)).then(log("same"))),
        r#"[["log","same"]]"#
    );
}

#[test_log::test]
fn variables_of_a_template() {
    // One name twice, and names that JS or the script itself needs
    let actions = actions_dsl! {
        let panel = element_by_id("first");
        panel.show();
        let panel = element_by_id("second");
        panel.hide();
        let document = element("#third");
        document.show();
        let delete = element_by_id(panel);
        delete.focus();
    };
    let (done, undone) = run_with("", actions);
    assert_eq!(
        done,
        r#"[["ss",["first"],"visibility","visible"],["ss",["second"],"visibility","hidden"],["ss",["third"],"visibility","visible"],["cf",["second"],"focus"]]"#
    );
    assert_eq!(
        undone,
        r#"[["rs",["first"],"visibility"],["rs",["second"],"visibility"],["rs",["third"],"visibility"]]"#
    );
}

#[test_log::test]
fn targets_by_reference() {
    let hide = |target| {
        run(ActionType::Multi(vec![
            ActionType::Let {
                name: "x".to_string(),
                value: string("row"),
            },
            ActionType::Style {
                target,
                action: StyleAction::SetVisibility(Visibility::Hidden),
            },
        ]))
    };
    let x = || Target::reference("x");
    for (target, id) in [
        (ElementTarget::ById(x()), "[\"row\"]"),
        (ElementTarget::Selector(x()), "[\"row\"]"),
        (ElementTarget::Class(x()), "[\".row\"]"),
        (ElementTarget::ChildClass(x()), "[\".row\"]"),
        (ElementTarget::SelfTarget, "[\"me\"]"),
        (ElementTarget::LastChild, "[]"),
        // HTML has no numeric IDs
        (ElementTarget::Id(3), "[]"),
    ] {
        assert_eq!(
            hide(target),
            format!(r#"[["ss",{id},"visibility","hidden"]]"#)
        );
    }
}

#[test_log::test]
fn only_what_was_done_is_undone() {
    let hover = || {
        actions_dsl! {
            let menu = element_by_id("menu");
            set_background_self("#333");
            if menu.visibility() == hidden() {
                menu.show();
                if get_event_value() == get_data_attr_value_self("track-id") {
                    show("nested");
                }
            } else {
                no_display_self();
            }
        }
    };

    let (done, undone) = run_with("visibility.menu = 'hidden'", hover());
    assert_eq!(
        done,
        r##"[["ss",["me"],"background","#333"],["ss",["menu"],"visibility","visible"],["ss",["nested"],"visibility","visible"]]"##
    );
    assert_eq!(
        undone,
        r#"[["rs",["me"],"background"],["rs",["menu"],"visibility"],["rs",["nested"],"visibility"]]"#
    );

    let (done, undone) = run_with("", hover());
    assert_eq!(
        done,
        r##"[["ss",["me"],"background","#333"],["ss",["me"],"display","none"]]"##
    );
    assert_eq!(
        undone,
        r#"[["rs",["me"],"background"],["rs",["me"],"display"]]"#
    );

    // Nothing in the other branch
    let (_, undone) = run_with(
        "",
        actions_dsl! { if get_event_value() == get_data_attr_value_self("other") { show("a") } },
    );
    assert_eq!(undone, "[]");
}

#[test_log::test]
fn effects_among_others_keep_their_timing() {
    let mut show = ActionType::show_by_id("a").into_action_effect();
    show.delay_off = Some(5);
    show.throttle = Some(3);
    let hide = ActionType::hide_by_id("b").into_action_effect();

    let mut both = ActionType::MultiEffect(vec![show.clone(), hide.clone()]).into_action_effect();
    let (done, undone) = run_with("", both.clone());
    let shown = r#"[["throttle",3],["ss",["a"],"visibility","visible"],["ss",["b"],"visibility","hidden"]]"#;
    assert_eq!(done, shown);
    assert_eq!(
        undone,
        r#"[["delay",5],["rs",["a"],"visibility"],["rs",["b"],"visibility"]]"#
    );

    // The delay around them is for those without one
    both.delay_off = Some(9);
    let (_, undone) = run_with("", both);
    let delayed =
        r#"[["delay",5],["rs",["a"],"visibility"],["delay",9],["rs",["b"],"visibility"]]"#;
    assert_eq!(undone, delayed);

    // Also in a branch
    let mut condition = eq(get_event_value(), Value::String("v".to_string())).then(show);
    condition.actions.push(hide);
    let mut condition = ActionType::Logic(condition).into_action_effect();
    condition.delay_off = Some(9);
    let (done, undone) = run_with("", condition);
    assert_eq!(done, shown);
    assert_eq!(undone, delayed);
}
