//! The app's motion, named by what it does. Views pick a purpose and the values stay here.
//!
//! - An entrance carries the travel or the scale. An exit only fades, and sooner.
//! - One thing that replaces another in place moves the same way in both directions.
//! - Only an entrance may overshoot.
//! - An entrance moves a small control by a few points at most. On the web, Rune can report
//!   accessible bounds from mid-entrance for most of a second.
//! - Rune drops travel, scale and blur under Reduce Motion and keeps the fades.

use std::f32::consts::PI;
use std::time::Duration;

use rune::tok::motion::SNAP;
use rune::{Effect, El, Spring, SpringPair, Transition, Tx, Vec2};

/// Seconds of work before an indicator shows, so that quick work shows none.
pub(crate) const INDICATOR_DELAY: f32 = 0.3;
/// Seconds that what opens between others waits for them to make room.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) const ROOM_DELAY: f32 = 0.08;

const QUICK: Spring = Spring::new(0.15, 0.0);
const QUICK_EXIT: Spring = Spring::new(0.1, 0.0);

/// Asks for a poll on the display's next frame, for motion that a poll steps.
pub(crate) fn next_frame(tx: &mut Tx) {
    tx.wake_after(Duration::ZERO);
}

fn enter(insertion: Transition, enter: Spring, exit: Spring) -> Transition {
    Transition::asymmetric(
        insertion.combined(Transition::opacity()),
        Transition::opacity(),
    )
    .springs(SpringPair::new(enter, exit))
}

/// For what must never overlap its replacement, such as two owners of one compositor slot.
fn instant_exit(transition: Transition) -> Transition {
    Transition {
        removal: Effect::IDENTITY,
        springs: SpringPair::new(transition.springs.enter, Spring::NONE),
        ..transition
    }
}

/// Hints and covers over the preview, which stay where they are.
pub(crate) fn fade() -> Transition {
    enter(Transition::identity(), QUICK, QUICK_EXIT)
}

/// The caption over the preview.
pub(crate) fn caption() -> Transition {
    instant_exit(fade())
}

/// A whole page of the window.
pub(crate) fn page() -> Transition {
    instant_exit(enter(Transition::identity(), Spring::new(0.2, 0.0), QUICK))
}

/// The content that a choice beside it swaps, such as a section of the preferences.
pub(crate) fn content() -> Transition {
    instant_exit(enter(Transition::offset(0.0, 8.0), SNAP, QUICK))
}

/// Copy and controls that arrive one after another on an empty page.
pub(crate) fn reveal() -> Transition {
    enter(Transition::offset(0.0, 8.0), Spring::new(0.5, 0.0), QUICK)
}

/// A surface that drops from the control above it.
pub(crate) fn surface() -> Transition {
    enter(Transition::offset(0.0, -4.0), SNAP, QUICK)
}

/// A notice that grows out of the window's bottom right corner.
pub(crate) fn toast() -> Transition {
    enter(
        Transition::scale_anchor(0.96, Vec2::new(1.0, 1.0)),
        Spring::new(0.35, 0.0),
        Spring::new(0.25, 0.0),
    )
}

/// A status, label or icon that replaces another in the same place.
pub(crate) fn swap() -> Transition {
    Transition::blur_replace().springs(SpringPair::new(QUICK, QUICK))
}

/// A small mark that confirms something, such as a checkmark.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn mark() -> Transition {
    let pop = rune::tok::motion::POP;
    enter(Transition::scale(0.5).allow_small_scale(), pop, QUICK_EXIT)
}

/// A stand-in that gives way to the content it stood for. It leaves slowly, as the content
/// resolves through it.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn dissolve() -> Transition {
    enter(Transition::identity(), QUICK, Spring::new(0.4, 0.0))
}

/// A row that joins or leaves a list. The gap closes as it fades.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn row() -> Transition {
    surface().hold_layout()
}

/// A screen of a nested set, which comes from the side it lies on.
pub(crate) fn screen(deeper: bool) -> Transition {
    let x = if deeper { 8.0 } else { -8.0 };
    instant_exit(enter(Transition::offset(x, 0.0), SNAP, QUICK))
}

/// Turns an icon to `radians`, even where the changes around it land at once.
pub(crate) fn turn(icon: El, radians: f32) -> El {
    icon.rotate(radians).rotate_motion(SNAP).animated_changes()
}

/// Turns a chevron that points down to point up.
pub(crate) fn flip(chevron: El, up: bool) -> El {
    turn(chevron, if up { PI } else { 0.0 })
}
