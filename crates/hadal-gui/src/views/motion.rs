use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{
    Animation, AnimationExt, AnyElement, App, Div, Element, ElementId, InteractiveElement,
    IntoElement, ParentElement, Pixels, RenderOnce, ScrollHandle, SpringAnimation, SpringConfig,
    SpringPlayback, Stateful, StatefulInteractiveElement, Styled, Window, div,
    prelude::FluentBuilder as _, px,
};

use gpui_component::scroll::{Scrollbar, ScrollbarHandle, ScrollbarMode};

use crate::store::RetainedScroll;
use crate::theme::HadalTheme;

const WHEEL_SPRING: SpringConfig = SpringConfig::new(1600.0, 80.0, 1.0);
pub(super) const SHAPE_SPRING: SpringConfig = SpringConfig::new(1024.0, 64.0, 1.0);

/// A normalized timeline that can reverse smoothly in place while a surface is opening or closing
/// (lifted directly from LightNote).
#[derive(Default)]
pub(super) struct Transition {
    value: f32,
    last: Option<Instant>,
}

impl Transition {
    pub(super) fn advance(
        &mut self,
        open: bool,
        duration_ms: u64,
        window: &Window,
        cx: &App,
    ) -> f32 {
        let target = if open { 1.0 } else { 0.0 };
        let now = Instant::now();
        let delta = self.last.take().map_or(0.0, |last| {
            (now - last).div_duration_f32(Duration::from_millis(duration_ms))
        });
        self.value = if cx.reduce_motion() {
            target
        } else if open {
            (self.value + delta).min(1.0)
        } else {
            (self.value - delta).max(0.0)
        };
        if (self.value - target).abs() > f32::EPSILON {
            self.last = Some(now);
            window.request_animation_frame();
        }
        self.value
    }
}

pub(super) fn entrance(duration_ms: u64) -> Animation {
    Animation::new(Duration::from_millis(duration_ms)).with_easing(|t| 1.0 - (1.0 - t).powi(3))
}

pub(super) fn reveal(id: impl Into<ElementId>, content: AnyElement) -> impl IntoElement {
    div()
        .flex_1()
        .min_h_0()
        .min_w_0()
        .flex()
        .flex_col()
        .relative()
        .child(content)
        .with_animation(id, entrance(210), |el, t| {
            el.opacity(t).left(px(8.0 * (1.0 - t)))
        })
}

/// Material 3 Expressive spring-morphed card (ported directly from LightNote's `NoteCard`).
/// Keeps hit area fixed while corners spring-morph smoothly on hover & press with zero square clip edges.
#[derive(IntoElement)]
pub(super) struct ExpressiveCard {
    inner: Stateful<Div>,
    rest_radius: f32,
    hover_radius: f32,
    press_radius: f32,
}

impl ExpressiveCard {
    pub(super) fn with_radii(
        inner: Stateful<Div>,
        rest_radius: f32,
        hover_radius: f32,
        press_radius: f32,
    ) -> Self {
        Self {
            inner,
            rest_radius,
            hover_radius,
            press_radius,
        }
    }
}

impl RenderOnce for ExpressiveCard {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let id = Element::id(&self.inner).unwrap_or_else(|| ElementId::from("expressive-card"));
        let hover = window.use_keyed_state(id, cx, |_, _| false);
        let hovered = *hover.read(cx);
        let spring_id = ("m3-card-shape", hover.entity_id());
        let rest_r = self.rest_radius;
        let delta_r = self.rest_radius - self.hover_radius;
        let press_r = self.press_radius;
        self.inner
            .on_hover(move |over, _, cx| {
                hover.update(cx, |h, cx| {
                    if *h != *over {
                        *h = *over;
                        cx.notify();
                    }
                });
            })
            .when(hovered, Styled::shadow_sm)
            .active(move |style| style.rounded(px(press_r)))
            .with_spring(
                spring_id,
                SpringAnimation::new(SHAPE_SPRING).to(hovered),
                move |card, phase| card.rounded(px(rest_r - delta_r * phase.0)),
            )
    }
}

/// Material 3 Expressive spring-morphed button wrapper: smoothly tightens pill/circle corners
/// on hover and press using LightNote's spring physics.
#[derive(IntoElement)]
pub(super) struct ExpressiveButton {
    inner: Stateful<Div>,
    rest_radius: f32,
    hover_radius: f32,
    press_radius: f32,
}

impl ExpressiveButton {
    pub(super) fn pill(inner: Stateful<Div>, height: f32) -> Self {
        Self {
            inner,
            rest_radius: height * 0.5,
            hover_radius: (height * 0.36).clamp(11.0, 15.0),
            press_radius: 10.0,
        }
    }

    pub(super) fn circle(inner: Stateful<Div>, size: f32) -> Self {
        Self {
            inner,
            rest_radius: size * 0.5,
            hover_radius: (size * 0.34).clamp(10.0, 13.0),
            press_radius: 9.0,
        }
    }
}

impl RenderOnce for ExpressiveButton {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let id = Element::id(&self.inner).unwrap_or_else(|| ElementId::from("expressive-btn"));
        let hover = window.use_keyed_state(id, cx, |_, _| false);
        let hovered = *hover.read(cx);
        let spring_id = ("m3-btn-shape", hover.entity_id());
        let rest_r = self.rest_radius;
        let delta_r = self.rest_radius - self.hover_radius;
        let press_r = self.press_radius;
        self.inner
            .on_hover(move |over, _, cx| {
                hover.update(cx, |h, cx| {
                    if *h != *over {
                        *h = *over;
                        cx.notify();
                    }
                });
            })
            .active(move |style| style.rounded(px(press_r)))
            .with_spring(
                spring_id,
                SpringAnimation::new(SHAPE_SPRING).to(hovered),
                move |btn, phase| btn.rounded(px(rest_r - delta_r * phase.0)),
            )
    }
}

// The thumb occupies the existing right gutter. GPUI omits it when the content fits.
fn scrollbar(
    handle: &(impl ScrollbarHandle + Clone),
    id: impl Into<ElementId>,
    theme: &HadalTheme,
) -> Scrollbar {
    Scrollbar::vertical(handle)
        .id(id)
        .mode(ScrollbarMode::Always)
        .styles(|s| {
            s.track(|t| {
                t.width(px(14.))
                    .bg(gpui::transparent_black())
                    .border_color(gpui::transparent_black())
            })
            .thumb(|t| {
                t.bg(theme.accent.opacity(0.65))
                    .width(px(4.))
                    .inset(px(5.))
                    .radius(theme.radius(4.))
                    .min_length(px(32.))
            })
            .thumb_hover(|t| t.bg(theme.accent).width(px(6.)))
            .thumb_active(|t| t.bg(theme.accent_hover).width(px(7.)))
        })
}

pub(super) fn scroll_frame(
    pane: impl IntoElement,
    handle: &(impl ScrollbarHandle + Clone),
    id: impl Into<ElementId>,
    theme: &HadalTheme,
) -> Div {
    let frame = div()
        .relative()
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .child(pane)
        .child(scrollbar(handle, id, theme));
    super::autoscroll::enable(frame, handle)
}

#[derive(IntoElement)]
pub(super) struct SmoothScroll {
    pane: Stateful<Div>,
    retained: Option<RetainedScroll>,
    theme: HadalTheme,
}

impl SmoothScroll {
    pub(super) fn retained(
        pane: Stateful<Div>,
        scroll: &RetainedScroll,
        theme: &HadalTheme,
    ) -> Self {
        Self {
            pane,
            retained: Some(scroll.clone()),
            theme: *theme,
        }
    }

    pub(super) fn compact(pane: Stateful<Div>, theme: &HadalTheme) -> Self {
        Self {
            pane,
            retained: None,
            theme: *theme,
        }
    }
}

#[derive(Clone)]
struct Wheel {
    handle: ScrollHandle,
    target: Rc<Cell<Option<Pixels>>>,
}

impl ScrollbarHandle for Wheel {
    fn viewport_bounds(&self) -> gpui::Bounds<Pixels> {
        self.handle.bounds()
    }

    fn content_size(&self) -> gpui::Size<Pixels> {
        self.handle.content_size()
    }

    fn offset(&self) -> gpui::Point<Pixels> {
        self.handle.offset()
    }

    fn set_offset(&self, offset: gpui::Point<Pixels>) {
        // A track click or drag supersedes any in-flight wheel animation.
        self.target.set(None);
        self.handle.set_offset(offset);
    }
}

impl RenderOnce for SmoothScroll {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let id = Element::id(&self.pane).unwrap_or_else(|| ElementId::from("scroll"));
        let bar_id = (id.clone(), "scrollbar");
        let Some(scroll) = self.retained else {
            let state = window.use_keyed_state((id, "offset"), cx, |_, _| ScrollHandle::new());
            let handle = state.read(cx);
            let frame = div()
                .relative()
                .child(self.pane.track_scroll(handle))
                .child(scrollbar(handle, bar_id, &self.theme));
            return super::autoscroll::enable(frame, handle);
        };
        let wheel_key = (id, format!("e{}", scroll.epoch));
        let wheel = window.use_keyed_state(wheel_key, cx, |_, _| Wheel {
            handle: scroll.handle,
            target: Rc::default(),
        });
        let direct = wheel.read(cx).clone();
        let handle = direct.handle.clone();
        let target = direct.target.get();
        let playback = if target.is_some() {
            SpringPlayback::Running
        } else {
            SpringPlayback::Completed
        };
        let max_y = handle.max_offset().y;
        let raw_y = target.unwrap_or(handle.offset().y);
        let y = if max_y > px(0.0) {
            raw_y.clamp(-max_y, px(0.0))
        } else {
            raw_y.min(px(0.0))
        };
        let pane = self.pane.track_scroll(&handle).with_spring(
            ("wheel", wheel.entity_id()),
            SpringAnimation::new(WHEEL_SPRING)
                .to(y)
                .with_epsilon(0.25)
                .playback(playback),
            move |pane, position| {
                let mut visible = handle.offset();
                visible.y = position;
                handle.set_offset(visible);
                pane.on_scroll(move |event, _, cx| {
                    let delta = handle.offset().y - visible.y;
                    wheel.update(cx, |wheel, cx| {
                        if event.delta.precise() || cx.reduce_motion() {
                            wheel.target.set(None);
                        } else {
                            let min = -handle.max_offset().y;
                            let from = wheel.target.get().unwrap_or(visible.y).clamp(min, px(0.0));
                            wheel.target.set(Some((from + delta).clamp(min, px(0.0))));
                            handle.set_offset(visible);
                        }
                        cx.notify();
                    });
                })
            },
        );
        scroll_frame(pane, &direct, bar_id, &self.theme)
    }
}

#[cfg(test)]
mod tests {
    use gpui::{Context, IntoElement, Render, TestAppContext, Window, div, rgb};

    use super::*;

    struct HoverCardHost;

    impl Render for HoverCardHost {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            let inner = div()
                .id("hover-card-test")
                .bg(rgb(0x0020_2338))
                .hover(|s| s.bg(rgb(0x002b_304b)));
            ExpressiveCard::with_radii(inner, 16.0, 11.5, 9.5)
        }
    }

    #[gpui::test]
    fn expressive_card_preserves_caller_hover_without_panicking(cx: &mut TestAppContext) {
        let window = cx.add_window(|_, _| HoverCardHost);
        cx.run_until_parked();
        window
            .update(cx, |_, window, cx| {
                window.refresh();
                cx.notify();
            })
            .expect("window renders cleanly");
        cx.run_until_parked();
    }
}
