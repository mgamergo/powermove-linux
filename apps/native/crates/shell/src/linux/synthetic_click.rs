//! Toolbar automation is restricted to visible, enabled actions recorded at paint.
use gpui::*;

#[derive(Debug, PartialEq)]
pub enum Clicked {
    Control {
        kind: &'static str,
        name: String,
        segment: Option<isize>,
    },
    Nothing,
    Menu(String),
}

pub fn click(window: &mut Window, cx: &mut App, x: f64, y: f64) -> Clicked {
    let position = point(px(x as f32), px(y as f32));
    let Some(hit) = window
        .root::<crate::view::Editor>()
        .flatten()
        .and_then(|editor| {
            editor
                .read(cx)
                .host
                .as_ref()?
                .borrow()
                .toolbar_hit(position)
        })
    else {
        return Clicked::Nothing;
    };
    if let Clicked::Menu(_) = hit {
        return hit;
    }
    let button = MouseButton::Left;
    let modifiers = Modifiers::none();
    window.dispatch_event(
        PlatformInput::MouseMove(MouseMoveEvent {
            position,
            pressed_button: None,
            modifiers,
        }),
        cx,
    );
    window.dispatch_event(
        PlatformInput::MouseDown(MouseDownEvent {
            button,
            position,
            modifiers,
            click_count: 1,
            first_mouse: false,
        }),
        cx,
    );
    window.draw(cx).clear(cx);
    window.dispatch_event(
        PlatformInput::MouseUp(MouseUpEvent {
            button,
            position,
            modifiers,
            click_count: 1,
        }),
        cx,
    );
    hit
}
