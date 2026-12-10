//! The oracle is the classifier's spec, written over a whole touch script
//! rather than step by step:
//! - until a long press fires, the output is that of the plain tap/scroll
//!   machine (`before_long_press`), where a cancel is a lift without a tap;
//! - a long press fires at the first input at or after `LONG_PRESS` while the
//!   finger is still within the slop and no second finger landed; it is one
//!   right click at the landing point, and nothing follows it.

use std::time::Duration;

use gpui::Modifiers;
use gpui::MouseButton;
use gpui::PlatformInput;
use proptest::prelude::*;
use proptest::strategy::ValueTree;
use proptest::test_runner::Config;
use proptest::test_runner::TestRunner;

use super::*;

const PRIMARY: u64 = 7;
const SECOND: u64 = 9;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Step {
    Frame,
    /// The primary finger, at this offset from where it landed.
    Move {
        dx: f32,
        dy: f32,
    },
    /// A second finger.
    Other(TouchAction),
}

#[derive(Clone, Debug)]
struct Script {
    x0: f32,
    y0: f32,
    down_at: Duration,
    steps: Vec<(Duration, Step)>,
    end_at: Duration,
    /// `Up` or `Cancel` of the primary finger.
    end: TouchAction,
}

enum Input {
    Touch(Touch),
    Frame(Duration),
}

impl Script {
    fn inputs(&self) -> Vec<Input> {
        let primary = |action, x, y, at| {
            Input::Touch(Touch {
                pointer: PRIMARY,
                action,
                x,
                y,
                at,
            })
        };
        let mut inputs = vec![primary(TouchAction::Down, self.x0, self.y0, self.down_at)];
        let (mut x, mut y) = (self.x0, self.y0);
        for &(at, step) in &self.steps {
            inputs.push(match step {
                Step::Frame => Input::Frame(at),
                Step::Move { dx, dy } => {
                    (x, y) = (self.x0 + dx, self.y0 + dy);
                    primary(TouchAction::Move, x, y, at)
                }
                Step::Other(action) => Input::Touch(Touch {
                    pointer: SECOND,
                    action,
                    x: self.x0 + 100.0,
                    y: self.y0 + 50.0,
                    at,
                }),
            });
        }
        // The lift goes through the Android action mapping, so a cancel that
        // Android reports must still reach the classifier as a cancel.
        let end = android_touch_action(android_code(self.end), 0, 0)
            .unwrap_or_else(|| panic!("{:?} maps to no touch action", self.end));
        inputs.push(primary(end, x, y, self.end_at));
        inputs
    }

    fn time_of(&self, i: usize) -> Duration {
        match i {
            0 => self.down_at,
            i if i <= self.steps.len() => self.steps[i - 1].0,
            _ => self.end_at,
        }
    }

    /// Index into `inputs()` of the input that fires the long press.
    fn long_press_at(&self) -> Option<usize> {
        let due = self.down_at + LONG_PRESS;
        let mut disarmed = false;
        for i in 1..=self.steps.len() + 1 {
            if self.time_of(i) >= due {
                return Some(i);
            }
            match self.steps.get(i - 1).map(|s| s.1) {
                Some(Step::Move { dx, dy }) if (dx * dx + dy * dy).sqrt() > SCROLL_SLOP => {
                    return None;
                }
                Some(Step::Other(TouchAction::Down)) => disarmed = true,
                _ => {}
            }
            if disarmed {
                return None;
            }
        }
        None
    }
}

/// The tap/scroll machine without long presses, over the primary finger's
/// inputs before index `upto` (`usize::MAX`: the whole touch, lift included).
fn before_long_press(script: &Script, upto: usize) -> Vec<Gesture> {
    let (x0, y0) = (script.x0, script.y0);
    let mut out = Vec::new();
    let mut scrolling_from: Option<(f32, f32)> = None;
    let (mut x, mut y) = (x0, y0);
    for &(_, step) in script.steps.iter().take(upto.saturating_sub(1)) {
        let Step::Move { dx, dy } = step else {
            continue;
        };
        (x, y) = (x0 + dx, y0 + dy);
        out.push(Gesture::Drag { x, y });
        match scrolling_from {
            None if (dx * dx + dy * dy).sqrt() > SCROLL_SLOP => {
                out.push(Gesture::ScrollStarted { x, y, dx, dy });
                scrolling_from = Some((x, y));
            }
            None => {}
            Some((px, py)) => {
                out.push(Gesture::ScrollMoved {
                    x,
                    y,
                    dx: x - px,
                    dy: y - py,
                });
                scrolling_from = Some((x, y));
            }
        }
    }
    if upto == usize::MAX {
        match (scrolling_from, script.end) {
            (Some((px, py)), _) => out.push(Gesture::ScrollEnded {
                x,
                y,
                dx: x - px,
                dy: y - py,
            }),
            (None, TouchAction::Up) => out.push(Gesture::Tap { x: x0, y: y0 }),
            (None, _) => {}
        }
    }
    out
}

fn run(script: &Script) -> Vec<Gesture> {
    let mut classifier = TouchClassifier::default();
    let mut out = Vec::new();
    for input in script.inputs() {
        match input {
            Input::Touch(t) => out.extend(classifier.touch(t)),
            Input::Frame(now) => out.extend(classifier.frame(now)),
        }
    }
    out
}

fn mouse_downs(gestures: &[Gesture], button: MouseButton) -> usize {
    gestures
        .iter()
        .flat_map(|g| g.platform_inputs(Modifiers::default(), 1))
        .filter(|i| matches!(i, PlatformInput::MouseDown(e) if e.button == button))
        .count()
}

fn check(script: &Script) -> Result<(), TestCaseError> {
    let got = run(script);
    let fires = script.long_press_at();
    let rights = mouse_downs(&got, MouseButton::Right);
    match fires {
        Some(_) => {
            prop_assert_eq!(
                rights,
                1,
                "a finger held {:?} within the slop must send exactly one right click: {:?}",
                LONG_PRESS,
                got
            );
            prop_assert_eq!(
                mouse_downs(&got, MouseButton::Left),
                0,
                "a long press must send no left click: {:?}",
                got
            );
        }
        None => prop_assert_eq!(
            rights,
            0,
            "no long press is due (released early, moved past the slop or a second finger \
             landed), yet a right click went out: {:?}",
            got
        ),
    }
    let want = match fires {
        Some(k) => {
            let mut w = before_long_press(script, k);
            w.push(Gesture::LongPress {
                x: script.x0,
                y: script.y0,
            });
            w
        }
        None => before_long_press(script, usize::MAX),
    };
    prop_assert_eq!(got, want);
    Ok(())
}

/// Android's `AMOTION_EVENT_ACTION_*` codes, from the NDK's `input.h`.
fn android_code(action: TouchAction) -> u32 {
    match action {
        TouchAction::Down => 0,
        TouchAction::Up => 1,
        TouchAction::Move => 2,
        TouchAction::Cancel => 3,
    }
}

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

/// One input's time: a free step, or a jump to just below, exactly at or just
/// above the long-press threshold (no jump back in time).
#[derive(Clone, Copy, Debug)]
enum Tick {
    Advance(u64),
    Threshold(i64),
}

fn tick() -> impl Strategy<Value = Tick> {
    prop_oneof![
        3 => (0u64..=250).prop_map(Tick::Advance),
        1 => prop_oneof![Just(-1i64), Just(0), Just(1)].prop_map(Tick::Threshold),
    ]
}

fn offset() -> impl Strategy<Value = (f32, f32)> {
    let within = (-5i32..=5, -5i32..=5).prop_map(|(a, b)| (a as f32, b as f32));
    let at_slop = prop_oneof![
        Just((SCROLL_SLOP, 0.0)),
        Just((-SCROLL_SLOP, 0.0)),
        Just((0.0, SCROLL_SLOP)),
        Just((0.0, -SCROLL_SLOP)),
    ];
    let beyond = (9i32..=60, -60i32..=60, any::<bool>()).prop_map(|(a, b, swap)| {
        if swap {
            (b as f32, a as f32)
        } else {
            (a as f32, b as f32)
        }
    });
    prop_oneof![within, at_slop, beyond]
}

fn step() -> impl Strategy<Value = Step> {
    prop_oneof![
        2 => Just(Step::Frame),
        3 => offset().prop_map(|(dx, dy)| Step::Move { dx, dy }),
        1 => prop_oneof![
            Just(TouchAction::Down),
            Just(TouchAction::Move),
            Just(TouchAction::Up),
            Just(TouchAction::Cancel),
        ]
        .prop_map(Step::Other),
    ]
}

fn script() -> impl Strategy<Value = Script> {
    (
        0i32..=1000,
        0i32..=2000,
        0u64..=10_000,
        prop::collection::vec((tick(), step()), 0..8),
        tick(),
        prop_oneof![3 => Just(TouchAction::Up), 1 => Just(TouchAction::Cancel)],
    )
        .prop_map(|(x0, y0, down, steps, end_tick, end)| {
            let down_at = ms(down);
            let due = down_at + LONG_PRESS;
            let mut now = down_at;
            let mut advance = |t: Tick| {
                now = match t {
                    Tick::Advance(n) => now + ms(n),
                    Tick::Threshold(d) => now.max(if d < 0 {
                        due - ms(1)
                    } else {
                        due + ms(d as u64)
                    }),
                };
                now
            };
            let steps = steps.into_iter().map(|(t, s)| (advance(t), s)).collect();
            let end_at = advance(end_tick);
            Script {
                x0: x0 as f32,
                y0: y0 as f32,
                down_at,
                steps,
                end_at,
                end,
            }
        })
}

fn fixed(steps: &[(u64, Step)], end_at: u64, end: TouchAction) -> Script {
    Script {
        x0: 200.0,
        y0: 300.0,
        down_at: ms(0),
        steps: steps.iter().map(|&(t, s)| (ms(t), s)).collect(),
        end_at: ms(end_at),
        end,
    }
}

fn mv(dx: f32, dy: f32) -> Step {
    Step::Move { dx, dy }
}

fn examples() -> Vec<Script> {
    use TouchAction::*;
    vec![
        fixed(&[(499, Step::Frame)], 499, Up),
        fixed(&[(500, Step::Frame)], 600, Up),
        fixed(&[], 500, Up),
        fixed(&[(100, mv(SCROLL_SLOP, 0.0)), (600, Step::Frame)], 700, Up),
        fixed(
            &[(100, mv(SCROLL_SLOP + 1.0, 0.0)), (600, Step::Frame)],
            700,
            Up,
        ),
        fixed(&[(100, Step::Other(Down)), (600, Step::Frame)], 700, Up),
        fixed(&[(500, Step::Other(Down))], 700, Up),
        fixed(&[(100, mv(2.0, 2.0))], 150, Cancel),
        fixed(&[(600, Step::Frame), (650, mv(40.0, 0.0))], 700, Cancel),
        fixed(&[(100, mv(20.0, 0.0)), (200, mv(30.0, 5.0))], 300, Up),
    ]
}

#[test]
fn touch_classifier_matches_its_spec() {
    for script in examples() {
        check(&script).unwrap_or_else(|e| panic!("{script:?}: {e}"));
    }
    let mut runner = TestRunner::new(Config::with_cases(2000));
    runner.run(&script(), |s| check(&s)).unwrap();
}

#[test]
fn gestures_reach_gpui_as_mouse_and_wheel_events() {
    let m = Modifiers::default();
    let down = |g: Gesture, c| match g.platform_inputs(m, c).first() {
        Some(PlatformInput::MouseDown(e)) => (e.button, e.click_count, f32::from(e.position.x)),
        other => panic!("{g:?} starts with {other:?}, not a mouse down"),
    };
    assert_eq!(
        down(Gesture::Tap { x: 3.0, y: 4.0 }, 2),
        (MouseButton::Left, 2, 3.0)
    );
    assert_eq!(
        down(Gesture::LongPress { x: 3.0, y: 4.0 }, 2),
        (MouseButton::Right, 1, 3.0)
    );
    let end = Gesture::ScrollEnded {
        x: 1.0,
        y: 2.0,
        dx: 3.0,
        dy: 4.0,
    }
    .platform_inputs(m, 1);
    assert!(
        matches!(
            end.as_slice(),
            [PlatformInput::ScrollWheel(w), PlatformInput::MouseUp(u)]
                if w.touch_phase == gpui::TouchPhase::Ended && u.button == MouseButton::Left
        ),
        "{end:?}"
    );
}

/// Each input class the brief names is drawn, so the spec property holds on
/// more than a convenient subset.
#[test]
fn the_generator_draws_every_input_class() {
    let mut runner = TestRunner::deterministic();
    let mut seen = std::collections::BTreeSet::new();
    for _ in 0..5000 {
        let s = script().new_tree(&mut runner).unwrap().current();
        let due = s.down_at + LONG_PRESS;
        let times = (0..=s.steps.len() + 1).map(|i| s.time_of(i));
        for t in times {
            seen.insert(match t.cmp(&due) {
                std::cmp::Ordering::Less => "time below",
                std::cmp::Ordering::Equal => "time at",
                std::cmp::Ordering::Greater => "time above",
            });
        }
        if s.end_at == due && s.steps.iter().all(|&(t, _)| t < due) {
            seen.insert("lift exactly at the threshold, no frame there");
        }
        for &(_, step) in &s.steps {
            match step {
                Step::Move { dx, dy } => {
                    let d = (dx * dx + dy * dy).sqrt();
                    seen.insert(if d < SCROLL_SLOP {
                        "distance below"
                    } else if d == SCROLL_SLOP {
                        "distance at"
                    } else {
                        "distance above"
                    });
                }
                Step::Other(TouchAction::Down) => {
                    seen.insert("second finger");
                }
                _ => {}
            }
        }
        if s.end == TouchAction::Cancel {
            seen.insert("cancel");
        }
        if s.long_press_at().is_some() {
            seen.insert("long press fires");
        }
    }
    let want = [
        "time below",
        "time at",
        "time above",
        "lift exactly at the threshold, no frame there",
        "distance below",
        "distance at",
        "distance above",
        "second finger",
        "cancel",
        "long press fires",
    ];
    let missing: Vec<_> = want.iter().filter(|c| !seen.contains(**c)).collect();
    assert!(missing.is_empty(), "never drawn: {missing:?}");
}

#[test]
fn android_actions_map_to_touch_actions() {
    const POINTER_DOWN: u32 = 5;
    const POINTER_UP: u32 = 6;
    let code = prop_oneof![0u32..=12, any::<u32>()];
    let mut runner = TestRunner::new(Config::with_cases(2000));
    runner
        .run(
            &(code, 0usize..4, 0usize..4),
            |(code, action_index, index)| {
                let want = match code {
                    0 => Some(TouchAction::Down),
                    1 => Some(TouchAction::Up),
                    2 => Some(TouchAction::Move),
                    3 => Some(TouchAction::Cancel),
                    POINTER_DOWN if index == action_index => Some(TouchAction::Down),
                    POINTER_UP if index == action_index => Some(TouchAction::Up),
                    _ => None,
                };
                prop_assert_eq!(
                    android_touch_action(code, action_index, index),
                    want,
                    "Android action {} for pointer {} (action pointer {})",
                    code,
                    index,
                    action_index
                );
                Ok(())
            },
        )
        .unwrap();
}
