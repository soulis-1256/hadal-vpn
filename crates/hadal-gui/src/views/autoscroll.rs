use gpui::{
    Context, CursorStyle, Div, InteractiveElement, IntoElement, MouseButton, ParentElement, Pixels,
    Point, Styled, div, prelude::FluentBuilder as _, px,
};
use gpui_component::{
    Root,
    scroll::{AutoScroll, ScrollbarHandle},
};

use super::{HadalAppView, hadal_icon};
use crate::{store::Route, theme::HadalTheme};

pub(super) struct MiddleScroll {
    handle: Box<dyn ScrollbarHandle>,
    origin: Point<Pixels>,
    route: Route,
    dragged: bool,
    timer: AutoScroll,
}

pub(super) fn enable(frame: Div, handle: &(impl ScrollbarHandle + Clone)) -> Div {
    let handle = handle.clone();
    frame.on_mouse_down(MouseButton::Middle, move |event, window, cx| {
        if handle.content_size().height <= handle.viewport_bounds().size.height {
            return;
        }
        let Some(Some(root)) = window.root::<Root>() else {
            return;
        };
        let Ok(view) = root.read(cx).view().clone().downcast::<HadalAppView>() else {
            return;
        };
        window.prevent_default();
        cx.stop_propagation();
        view.update(cx, |view, cx| {
            // Stop the wheel spring at its current position before taking over.
            handle.set_offset(handle.offset());
            view.focus_handle.focus(window, cx);
            view.middle_scroll = Some(MiddleScroll {
                handle: Box::new(handle.clone()),
                origin: event.position,
                route: view.store.read(cx).current_route(),
                dragged: false,
                timer: AutoScroll::default(),
            });
            cx.notify();
        });
    })
}

impl MiddleScroll {
    pub(super) fn valid(&self, route: Route) -> bool {
        self.route == route && self.max_offset() > px(0.)
    }

    fn max_offset(&self) -> Pixels {
        (self.handle.content_size().height - self.handle.viewport_bounds().size.height).max(px(0.))
    }

    fn step(delta: Pixels, view: &mut HadalAppView, cx: &mut Context<HadalAppView>) {
        let Some(scroll) = &mut view.middle_scroll else {
            return;
        };
        let max = scroll.max_offset();
        let mut offset = scroll.handle.offset();
        let y = (offset.y - delta).clamp(-max, px(0.));
        if y == offset.y {
            scroll.timer.stop();
            return;
        }
        offset.y = y;
        scroll.handle.set_offset(offset);
        cx.notify();
    }

    pub(super) fn overlay(
        &self,
        theme: &HadalTheme,
        cx: &Context<HadalAppView>,
    ) -> impl IntoElement + use<> {
        let position = -self.handle.offset().y;
        let max = self.max_offset();
        // Track clicks can leave a fractional pixel at either end.
        let tolerance = px(0.5).min(max / 2.);
        let at_top = position <= tolerance;
        let at_bottom = max - position <= tolerance;
        let cursor = match self.timer.delta() {
            _ if at_top => CursorStyle::ResizeDown,
            _ if at_bottom => CursorStyle::ResizeUp,
            Some(d) if d > px(0.) => CursorStyle::ResizeDown,
            Some(_) => CursorStyle::ResizeUp,
            None => CursorStyle::ResizeUpDown,
        };
        let arrow = |name, blocked| {
            let color = theme.on_accent;
            hadal_icon(name, 12., if blocked { color.opacity(0.35) } else { color })
        };
        let limit = || {
            div()
                .absolute()
                .left(px(10.))
                .w(px(8.))
                .h(px(1.5))
                .rounded(theme.radius(1.))
                .bg(theme.on_accent)
        };
        // Cover the whole window so the stopping click never activates an app or server.
        div()
            .absolute()
            .inset_0()
            .occlude()
            .cursor(cursor)
            .on_mouse_move(cx.listener(|view, event: &gpui::MouseMoveEvent, _, cx| {
                let Some(scroll) = &mut view.middle_scroll else {
                    return;
                };
                let distance = f32::from(event.position.y - scroll.origin.y);
                // Logical pixels per 16 ms tick. Allow a small neutral zone around the anchor.
                let speed = ((distance.abs() - 7.).max(0.) / 30.).powf(1.6).min(26.);
                scroll.dragged |= speed > 0. && event.pressed_button == Some(MouseButton::Middle);
                let delta = (speed > 0.).then(|| px(distance.signum() * speed));
                scroll.timer.set(delta, cx, Self::step);
                cx.notify();
            }))
            .on_mouse_up(
                MouseButton::Middle,
                cx.listener(|view, _, _, cx| {
                    if view.middle_scroll.as_ref().is_some_and(|s| s.dragged) {
                        view.stop_middle_scroll(cx);
                    }
                    cx.stop_propagation();
                }),
            )
            // A Wayland pointer grab can deliver release outside before mouse exit.
            .on_mouse_up_out(
                MouseButton::Middle,
                cx.listener(|view, _, _, cx| view.stop_middle_scroll(cx)),
            )
            .capture_any_mouse_down(cx.listener(|view, _, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
                view.stop_middle_scroll(cx);
            }))
            .on_mouse_exit(cx.listener(|view, _, _, cx| view.stop_middle_scroll(cx)))
            .on_scroll(cx.listener(|view, _, _, cx| view.stop_middle_scroll(cx)))
            .child(
                div()
                    .debug_selector(|| "middle-scroll-anchor".into())
                    .absolute()
                    .left(self.origin.x - px(14.))
                    .top(self.origin.y - px(14.))
                    .size(px(28.))
                    .rounded(theme.radius(14.))
                    .bg(theme.accent)
                    .shadow_md()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .child(arrow("up", at_top))
                    .child(div().size(px(3.)).rounded_full().bg(theme.on_accent))
                    .child(arrow("down", at_bottom))
                    .when(at_top, |el| {
                        el.child(
                            limit()
                                .top(px(2.))
                                .debug_selector(|| "middle-scroll-top".into()),
                        )
                    })
                    .when(at_bottom, |el| {
                        el.child(
                            limit()
                                .bottom(px(2.))
                                .debug_selector(|| "middle-scroll-bottom".into()),
                        )
                    }),
            )
    }
}

impl HadalAppView {
    pub(super) fn stop_middle_scroll(&mut self, cx: &mut Context<Self>) {
        if self.middle_scroll.take().is_some() {
            cx.notify();
        }
    }
}
