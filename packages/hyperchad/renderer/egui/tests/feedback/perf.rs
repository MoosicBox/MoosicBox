//! Frame-time measurement on a large album grid through the production frame.
//!
//! Run with `cargo test -p hyperchad_renderer_egui --features feedback --test
//! feedback perf -- --ignored --nocapture`; it prints per-phase frame times.

use std::time::{Duration, Instant};

use eframe::egui;
use hyperchad_actions::{ActionEffect, ActionTrigger, ActionType, ElementTarget, StyleAction};
use hyperchad_renderer_egui::feedback::FeedbackApp;
use hyperchad_transformer::Container;

use crate::driver::FixtureCalc;

const WIDTH: f32 = 1280.0;
const HEIGHT: f32 = 800.0;
/// Cards in the grid; `HYPERCHAD_PERF_CARDS` overrides it.
const CARDS: usize = 2000;
/// Frames per measured phase; `HYPERCHAD_PERF_FRAMES` overrides it.
const FRAMES: usize = 30;

fn setting(name: &str, default: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

/// An album page: a scrolling column holding a wrapping grid of cards, each
/// with a cover, two text lines and a hover background.
fn album_grid(cards: usize) -> Container {
    use std::fmt::Write as _;
    let mut html = String::from(
        r##"<div id="albums" sx-dir="col" sx-width="1280" sx-height="800" sx-overflow-y="auto" sx-background="#181a1b" sx-color="#ffffff"><div id="grid" sx-dir="row" sx-overflow-x="wrap" sx-gap="16" sx-padding="16">"##,
    );
    for index in 0..cards {
        write!(
            html,
            r##"<div id="album-{index}" class="album" sx-dir="col" sx-width="160" sx-gap="4"><div sx-width="160" sx-height="160" sx-background="#333333" sx-border-radius="4"></div><div>Album title {index}</div><div sx-color="#aaaaaa">Artist {index}</div></div>"##
        )
        .expect("String formatting");
    }
    html.push_str("</div></div>");
    let mut root = crate::fixture::parse(&html);
    fn hover(node: &mut Container) {
        if node.classes.iter().any(|class| class == "album") {
            node.actions.push(hyperchad_actions::Action {
                trigger: ActionTrigger::Hover,
                effect: ActionEffect::from(ActionType::Style {
                    target: ElementTarget::SelfTarget,
                    action: StyleAction::SetBackground(Some("#2a2d2e".to_owned())),
                }),
            });
            return;
        }
        for child in &mut node.children {
            hover(child);
        }
    }
    hover(&mut root);
    root
}

struct Bench {
    app: FeedbackApp<FixtureCalc>,
    ctx: egui::Context,
    frame: u32,
}

impl Bench {
    fn new(cards: usize) -> Self {
        Self {
            app: FeedbackApp::new(album_grid(cards), FixtureCalc::default()),
            ctx: egui::Context::default(),
            frame: 0,
        }
    }

    fn step(&mut self, events: Vec<egui::Event>) -> Duration {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(WIDTH, HEIGHT),
            )),
            time: Some(f64::from(self.frame) / 60.0),
            predicted_dt: 1.0 / 60.0,
            events,
            focused: true,
            ..Default::default()
        };
        self.frame += 1;
        let start = Instant::now();
        let mut output = self.ctx.run_ui(input, |ui| self.app.frame_ui(ui));
        let elapsed = start.elapsed();
        output.textures_delta.clear();
        elapsed
    }
}

fn mean(samples: &[Duration]) -> Duration {
    samples.iter().sum::<Duration>() / u32::try_from(samples.len()).expect("sample count")
}

fn report(name: &str, samples: &[Duration]) {
    let mut sorted = samples.to_vec();
    sorted.sort();
    println!(
        "perf {name:<10} mean={:>9.3}ms median={:>9.3}ms max={:>9.3}ms n={}",
        mean(samples).as_secs_f64() * 1000.0,
        sorted[sorted.len() / 2].as_secs_f64() * 1000.0,
        sorted[sorted.len() - 1].as_secs_f64() * 1000.0,
        samples.len()
    );
}

#[test]
#[ignore = "timing benchmark; run explicitly with --ignored --nocapture"]
fn album_grid_frame_times() {
    let cards = setting("HYPERCHAD_PERF_CARDS", CARDS);
    let frames = setting("HYPERCHAD_PERF_FRAMES", FRAMES);
    println!("perf cards={cards} frames={frames}");
    let mut bench = Bench::new(cards);
    let first = (0..3).map(|_| bench.step(vec![])).collect::<Vec<_>>();
    report("first", &first);
    for _ in 0..12 {
        bench.step(vec![]);
    }
    let geometry = bench.app.geometry();
    assert!(
        geometry.contains_key("album-0"),
        "grid never laid out: {:?}",
        bench.app.take_diagnostics()
    );

    let idle = (0..frames).map(|_| bench.step(vec![])).collect::<Vec<_>>();
    report("idle", &idle);

    let pointer = egui::pos2(WIDTH / 2.0, HEIGHT / 2.0);
    bench.step(vec![egui::Event::PointerMoved(pointer)]);
    let wheel = (0..frames)
        .map(|_| {
            bench.step(vec![egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: egui::vec2(0.0, -40.0),
                modifiers: egui::Modifiers::NONE,
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Unknown,
            }])
        })
        .collect::<Vec<_>>();
    report("wheel", &wheel);

    // Alternate between two visible cards so each move starts and ends a hover.
    let geometry = bench.app.geometry();
    let mut cards = geometry
        .iter()
        .filter(|(id, rect)| {
            id.starts_with("album-") && rect.width() > 100.0 && rect.height() > 8.0
        })
        .map(|(_, rect)| rect.center());
    let first_card = cards.next().expect("a visible card");
    let second_card = cards.next().expect("two visible cards");
    let hover = (0..frames)
        .map(|index| {
            let position = if index % 2 == 0 {
                first_card
            } else {
                second_card
            };
            let time = bench.step(vec![egui::Event::PointerMoved(position)]);
            // The hover style lands on the next frame.
            time + bench.step(vec![])
        })
        .collect::<Vec<_>>();
    report("hover", &hover);
}
