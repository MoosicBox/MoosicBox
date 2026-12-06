//! `container!` has to expand in crates without the `std` prelude, so every
//! name it uses must come from `hyperchad_template` itself.

// Make sure `std` is available but the prelude isn't
#![no_std]
extern crate std;

use hyperchad_template::{container, if_responsive, prelude::ContainerVecMethods as _};

#[test]
fn issue_170() {
    let number = 42;
    let _ = container! { (number) };
}

#[test]
fn elements_attributes_and_text_expand_without_the_std_prelude() {
    let label = "Play";
    let selected: Option<&str> = Some("yes");
    let containers = container! {
        div id="player" class="controls wide" width=100% padding=10 {
            button data-action="play" data-selected=[selected] { (label) }
            span { "Volume" }
            @if number_is_even(4) {
                span { "even" }
            }
            @for i in 0..2 {
                span { (i) }
            }
        }
    };

    let html = containers.display_to_string(false, false).unwrap();
    assert!(html.contains(r#"id="player""#), "{html}");
    assert!(html.contains(r#"data-action="play""#), "{html}");
    assert!(html.contains(r#"data-selected="yes""#), "{html}");
    assert!(html.contains("Play"), "{html}");
    assert!(html.contains("even"), "{html}");
}

#[test]
fn actions_expand_without_the_std_prelude() {
    let containers = container! {
        button fx-click=fx { show("modal") } { "Open" }
        div id="modal" hidden { "Modal" }
    };

    assert_eq!(containers.len(), 2);
}

#[test]
fn styles_and_logic_expand_without_the_std_prelude() {
    let gap = 8;
    let kind = Some(2);
    let containers = container! {
        div id="panel"
            width=calc(100% - gap)
            height=min(65%, dvw(50))
            color=rgb(255, 0, 0, 0.5)
            background=rgb(0, 255, 0)
            visibility=hidden
            cursor=pointer
            padding-x=(if_responsive("mobile").then::<i32>(10).or_else(20))
            fx-click=fx {
                let panel_id = "panel";
                if get_visibility(panel_id) == visible() {
                    hide(panel_id)
                } else {
                    show(panel_id)
                }
                element("#queue").show();
                show("queue").delay_off(1000);
                log("toggled");
            }
        {
            @match kind {
                Some(1) => { span { "one" } }
                Some(n) => { span { (n) } }
                None => { span { "none" } }
            }
        }
    };

    assert_eq!(containers.len(), 1);
    assert_eq!(containers[0].actions.len(), 1);
    assert!(!containers[0].overrides.is_empty());
}

const fn number_is_even(number: u32) -> bool {
    number.is_multiple_of(2)
}
