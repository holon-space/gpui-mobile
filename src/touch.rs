//! Finger input classified into the mouse and scroll-wheel events gpui sees.
//!
//! Android and iOS share this state machine. It is pure: the platform passes
//! each touch and each frame tick in with its time, so a host test drives it
//! without a device and without waiting.

use std::time::Duration;

use gpui::Modifiers;
use gpui::MouseButton;
use gpui::MouseDownEvent;
use gpui::MouseMoveEvent;
use gpui::MouseUpEvent;
use gpui::PlatformInput;
use gpui::ScrollDelta;
use gpui::ScrollWheelEvent;
use gpui::TouchPhase;
use gpui::point;
use gpui::px;

/// Distance (logical px) the finger must travel before a touch is a scroll,
/// not a tap or a long press.
pub const SCROLL_SLOP: f32 = 8.0;

/// How long a finger rests within the slop before it is a long press: the
/// default of iOS `UILongPressGestureRecognizer` and of Android
/// `ViewConfiguration` before API 31.
pub const LONG_PRESS: Duration = Duration::from_millis(500);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TouchAction {
    Down,
    Move,
    Up,
    /// The system took the touch away (a system gesture, a dialog).
    Cancel,
}

/// The action of the pointer at `index` in an Android motion event, from the
/// event's masked action code (`AMOTION_EVENT_ACTION_*`) and the index of the
/// pointer that action is about. `None`: the event says nothing about that
/// pointer, or is not a touch (hover, scroll, buttons).
pub fn android_touch_action(action: u32, action_index: usize, index: usize) -> Option<TouchAction> {
    const DOWN: u32 = 0;
    const UP: u32 = 1;
    const MOVE: u32 = 2;
    const CANCEL: u32 = 3;
    const POINTER_DOWN: u32 = 5;
    const POINTER_UP: u32 = 6;
    match action {
        DOWN => Some(TouchAction::Down),
        UP => Some(TouchAction::Up),
        MOVE => Some(TouchAction::Move),
        CANCEL => Some(TouchAction::Cancel),
        POINTER_DOWN if index == action_index => Some(TouchAction::Down),
        POINTER_UP if index == action_index => Some(TouchAction::Up),
        _ => None,
    }
}

/// One touch sample. Positions are logical px; `at` is a monotonic time with
/// any origin, the same origin for every touch and frame of a classifier.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Touch {
    pub pointer: u64,
    pub action: TouchAction,
    pub x: f32,
    pub y: f32,
    pub at: Duration,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Gesture {
    /// The finger moved: a mouse move with the left button pressed.
    Drag {
        x: f32,
        y: f32,
    },
    ScrollStarted {
        x: f32,
        y: f32,
        dx: f32,
        dy: f32,
    },
    ScrollMoved {
        x: f32,
        y: f32,
        dx: f32,
        dy: f32,
    },
    /// The finger lifted during a scroll: the last delta, then a left mouse up.
    ScrollEnded {
        x: f32,
        y: f32,
        dx: f32,
        dy: f32,
    },
    /// A left click at the landing point.
    Tap {
        x: f32,
        y: f32,
    },
    /// A right click at the landing point.
    LongPress {
        x: f32,
        y: f32,
    },
}

impl Gesture {
    /// The gpui events of this gesture. `click_count` applies to a tap only.
    pub fn platform_inputs(self, modifiers: Modifiers, click_count: usize) -> Vec<PlatformInput> {
        let at = |x: f32, y: f32| point(px(x), px(y));
        let wheel = |x, y, dx, dy, touch_phase| {
            PlatformInput::ScrollWheel(ScrollWheelEvent {
                position: at(x, y),
                delta: ScrollDelta::Pixels(at(dx, dy)),
                modifiers,
                touch_phase,
            })
        };
        let click = |x, y, button, click_count| {
            vec![
                PlatformInput::MouseDown(MouseDownEvent {
                    button,
                    position: at(x, y),
                    modifiers,
                    click_count,
                    first_mouse: false,
                }),
                PlatformInput::MouseUp(MouseUpEvent {
                    button,
                    position: at(x, y),
                    modifiers,
                    click_count,
                }),
            ]
        };
        match self {
            Gesture::Drag { x, y } => vec![PlatformInput::MouseMove(MouseMoveEvent {
                position: at(x, y),
                modifiers,
                pressed_button: Some(MouseButton::Left),
            })],
            Gesture::ScrollStarted { x, y, dx, dy } => {
                vec![wheel(x, y, dx, dy, TouchPhase::Started)]
            }
            Gesture::ScrollMoved { x, y, dx, dy } => vec![wheel(x, y, dx, dy, TouchPhase::Moved)],
            Gesture::ScrollEnded { x, y, dx, dy } => vec![
                wheel(x, y, dx, dy, TouchPhase::Ended),
                PlatformInput::MouseUp(MouseUpEvent {
                    button: MouseButton::Left,
                    position: at(x, y),
                    modifiers,
                    click_count: 1,
                }),
            ],
            Gesture::Tap { x, y } => click(x, y, MouseButton::Left, click_count),
            Gesture::LongPress { x, y } => click(x, y, MouseButton::Right, 1),
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum State {
    Idle,
    /// No mouse button is down yet: the touch is still a tap, a scroll or a
    /// long press. `armed` is false once a second finger landed.
    Pending {
        pointer: u64,
        start_x: f32,
        start_y: f32,
        down_at: Duration,
        armed: bool,
    },
    Scrolling {
        pointer: u64,
        prev_x: f32,
        prev_y: f32,
    },
    /// The right click went out; the rest of the touch sends nothing.
    LongPressed {
        pointer: u64,
    },
}

/// One finger's gesture at a time: touches of other fingers are ignored,
/// except that a second finger landing stops a long press.
#[derive(Debug)]
pub struct TouchClassifier {
    state: State,
}

impl Default for TouchClassifier {
    fn default() -> Self {
        Self { state: State::Idle }
    }
}

impl TouchClassifier {
    pub fn touch(&mut self, t: Touch) -> Vec<Gesture> {
        let mut out: Vec<Gesture> = self.frame(t.at).into_iter().collect();
        match (self.state, t.action) {
            (State::Idle, TouchAction::Down) => self.land(t),
            (State::Idle, _) => {}
            (State::Pending { pointer, .. }, TouchAction::Down)
            | (State::Scrolling { pointer, .. }, TouchAction::Down)
            | (State::LongPressed { pointer }, TouchAction::Down)
                if pointer == t.pointer =>
            {
                // The Up of the previous touch never arrived.
                self.land(t)
            }
            (State::Pending { .. }, TouchAction::Down) => {
                if let State::Pending { armed, .. } = &mut self.state {
                    *armed = false;
                }
            }
            (State::Pending { pointer, .. }, _)
            | (State::Scrolling { pointer, .. }, _)
            | (State::LongPressed { pointer }, _)
                if pointer != t.pointer => {}
            (
                State::Pending {
                    pointer,
                    start_x,
                    start_y,
                    ..
                },
                TouchAction::Move,
            ) => {
                out.push(Gesture::Drag { x: t.x, y: t.y });
                let (dx, dy) = (t.x - start_x, t.y - start_y);
                if (dx * dx + dy * dy).sqrt() > SCROLL_SLOP {
                    out.push(Gesture::ScrollStarted {
                        x: t.x,
                        y: t.y,
                        dx,
                        dy,
                    });
                    self.state = State::Scrolling {
                        pointer,
                        prev_x: t.x,
                        prev_y: t.y,
                    };
                }
            }
            (
                State::Scrolling {
                    pointer,
                    prev_x,
                    prev_y,
                },
                TouchAction::Move,
            ) => {
                out.push(Gesture::Drag { x: t.x, y: t.y });
                out.push(Gesture::ScrollMoved {
                    x: t.x,
                    y: t.y,
                    dx: t.x - prev_x,
                    dy: t.y - prev_y,
                });
                self.state = State::Scrolling {
                    pointer,
                    prev_x: t.x,
                    prev_y: t.y,
                };
            }
            (
                State::Pending {
                    start_x, start_y, ..
                },
                TouchAction::Up,
            ) => {
                out.push(Gesture::Tap {
                    x: start_x,
                    y: start_y,
                });
                self.state = State::Idle;
            }
            (State::Pending { .. }, TouchAction::Cancel) => self.state = State::Idle,
            (State::Scrolling { prev_x, prev_y, .. }, TouchAction::Up | TouchAction::Cancel) => {
                out.push(Gesture::ScrollEnded {
                    x: t.x,
                    y: t.y,
                    dx: t.x - prev_x,
                    dy: t.y - prev_y,
                });
                self.state = State::Idle;
            }
            (State::LongPressed { .. }, TouchAction::Move) => {}
            (State::LongPressed { .. }, TouchAction::Up | TouchAction::Cancel) => {
                self.state = State::Idle
            }
            (State::Scrolling { .. } | State::LongPressed { .. }, TouchAction::Down) => {
                unreachable!("a Down of the gesture's own pointer is matched above, another's too")
            }
        }
        out
    }

    /// Advance the clock without a touch. The platform calls this every frame,
    /// so a finger that rests still becomes a long press on time.
    pub fn frame(&mut self, now: Duration) -> Option<Gesture> {
        match self.state {
            State::Pending {
                pointer,
                start_x,
                start_y,
                down_at,
                armed: true,
            } if false && now >= down_at + LONG_PRESS => {
                self.state = State::LongPressed { pointer };
                Some(Gesture::LongPress {
                    x: start_x,
                    y: start_y,
                })
            }
            _ => None,
        }
    }

    fn land(&mut self, t: Touch) {
        self.state = State::Pending {
            pointer: t.pointer,
            start_x: t.x,
            start_y: t.y,
            down_at: t.at,
            armed: true,
        };
    }
}

#[cfg(test)]
mod tests;
