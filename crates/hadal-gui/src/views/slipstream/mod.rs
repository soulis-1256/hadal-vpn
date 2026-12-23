//! Slipstream uses the normal store and route views, with a persistent side rail.
mod board;
mod latency;

use gpui::{
    Animation, AnimationExt, AnyElement, App, Bounds, ClickEvent, Div, ElementId, Entity,
    FontWeight, Hsla, InteractiveElement, IntoElement, MouseButton, ParentElement, PathBuilder,
    Pixels, SharedString, StatefulInteractiveElement, Styled, Window, canvas, div, point,
    prelude::FluentBuilder as _, px, relative, svg,
};
use std::time::Duration;

use super::{hadal_mark, icon_btn, resolve_header_ip};
use crate::store::{HadalStore, Route};
use crate::theme::HadalTheme;

pub(super) use board::home;

fn polygon(bounds: Bounds<Pixels>, vertices: &[(f32, f32)], color: Hsla, window: &mut Window) {
    let mut path = PathBuilder::fill();
    for (i, &(x, y)) in vertices.iter().enumerate() {
        let p = bounds.origin + point(px(x), px(y));
        if i == 0 {
            path.move_to(p);
        } else {
            path.line_to(p);
        }
    }
    path.close();
    if let Ok(path) = path.build() {
        window.paint_path(path, color);
    }
}

// The HTML polygon is relative to the whole popover, including the side rail.
const CUT_X: f32 = crate::windows::POPOVER_WIDTH * 0.06;
const CUT_Y: f32 = crate::windows::POPOVER_HEIGHT * 0.04;

/// Wayland input regions are unions of integer rectangles. Mirror the painted
/// diagonal at each pixel center, with one rectangle for the uncut middle.
pub(super) fn input_region(bounds: Bounds<Pixels>) -> Vec<Bounds<Pixels>> {
    let edge = (CUT_Y.round() as usize).min((f32::from(bounds.size.height) / 2.) as usize);
    let mut region = Vec::with_capacity(edge * 2 + 1);
    let width = bounds.size.width;
    for y in 0..edge {
        let inset = px((CUT_X * (1. - (y as f32 + 0.5) / CUT_Y)).round()).min(width);
        let y = px(y as f32);
        let size = gpui::size(width - inset, px(1.));
        region.push(Bounds::new(point(bounds.left(), bounds.top() + y), size));
        region.push(Bounds::new(
            point(bounds.left() + inset, bounds.bottom() - y - px(1.)),
            size,
        ));
    }
    let edge = px(edge as f32);
    region.push(Bounds::new(
        point(bounds.left(), bounds.top() + edge),
        gpui::size(width, bounds.size.height - edge * 2.),
    ));
    region
}

pub(super) fn window_backdrop(color: Hsla) -> impl IntoElement {
    backdrop(color, true, true)
}

fn backdrop(color: Hsla, top_right: bool, bottom_left: bool) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, (), window, _| {
            let w = f32::from(bounds.size.width);
            let h = f32::from(bounds.size.height);
            let (tx, ty) = if top_right { (CUT_X, CUT_Y) } else { (0., 0.) };
            let (bx, by) = if bottom_left {
                (CUT_X, CUT_Y)
            } else {
                (0., 0.)
            };
            polygon(
                bounds,
                &[
                    (0., 0.),
                    (w - tx, 0.),
                    (w, ty),
                    (w, h),
                    (bx, h),
                    (0., h - by),
                ],
                color,
                window,
            );
        },
    )
    .absolute()
    .inset_0()
    .size_full()
}

pub(super) fn angled(color: Hsla, stripe: Option<Hsla>, slope: f32) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, (), window, _| {
            let w = f32::from(bounds.size.width);
            let h = f32::from(bounds.size.height);
            let d = h * slope;
            polygon(
                bounds,
                &[(d, 0.), (w, 0.), (w - d, h), (0., h)],
                color,
                window,
            );
            if let Some(accent) = stripe {
                polygon(
                    bounds,
                    &[(d, 0.), (d + 5., 0.), (5., h), (0., h)],
                    accent,
                    window,
                );
            }
        },
    )
    .absolute()
    .inset_0()
    .size_full()
}

pub(super) fn scan_progress(theme: &HadalTheme) -> AnyElement {
    let accent = theme.accent;
    div()
        .relative()
        .w_full()
        .h(px(6.))
        .bg(theme.frame)
        .overflow_hidden()
        .with_animation(
            "slipstream-scan",
            Animation::new(Duration::from_millis(1100)).repeat(),
            move |el, phase| {
                el.child(
                    div()
                        .absolute()
                        .left(relative(phase * 1.3 - 0.3))
                        .w(relative(0.3))
                        .h_full()
                        .child(angled(accent, None, 0.5)),
                )
            },
        )
        .into_any_element()
}

pub(super) fn display(size: f32) -> Div {
    div()
        .text_size(px(size))
        .line_height(px(size))
        .font_weight(FontWeight::EXTRA_BOLD)
        .italic()
}

#[allow(clippy::too_many_arguments)]
pub(super) fn button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    height: f32,
    bg: Hsla,
    fg: Hsla,
    hover: Hsla,
    disabled: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let size = (height * 0.48).clamp(15., 23.);
    display(size)
        .id(id)
        .relative()
        .h(px(height))
        .px(px(12.))
        .flex()
        .justify_center()
        .items_center()
        .text_color(fg)
        .group("angled-button")
        .child(angled(bg, None, 0.176))
        .when(!disabled, |el| {
            el.cursor_pointer()
                .child(
                    div()
                        .absolute()
                        .inset_0()
                        .opacity(0.)
                        .group_hover("angled-button", |s| s.opacity(1.))
                        .child(angled(hover, None, 0.176)),
                )
                .active(|s| s.left(px(3.)).top(px(3.)))
                .on_click(on_click)
        })
        .when(disabled, |el| el.opacity(0.55))
        .child(div().relative().truncate().child(label.into()))
        .into_any_element()
}

pub(super) fn shell(
    store: &Entity<HadalStore>,
    theme: &HadalTheme,
    route: Route,
    content: AnyElement,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let tab = match route {
        Route::AddApp => Route::SplitTunnel,
        Route::About => Route::Settings,
        other => other,
    };
    let mut rail = div()
        .w(px(58.))
        .h_full()
        .flex_none()
        .flex()
        .flex_col()
        .relative();
    for (dest, name, path) in [
        (Route::Home, "Home", "rail/home.svg"),
        (Route::Gaming, "Gaming Boost", "rail/boost.svg"),
        (Route::SplitTunnel, "Split Tunneling", "rail/split.svg"),
        (Route::Settings, "Settings", "rail/settings.svg"),
    ] {
        let st = store.clone();
        let selected = dest == tab;
        let hover = theme.panel;
        let bottom_left = dest == Route::Settings;
        rail = rail.child(
            div()
                .id(("rail", dest as usize))
                .relative()
                .flex_1()
                .w_full()
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .aria_label(name)
                .aria_selected(selected)
                .debug_selector(|| name.to_owned())
                .tooltip(super::tooltip::hint(theme, name))
                .child(backdrop(
                    if selected { theme.accent } else { theme.frame },
                    false,
                    bottom_left,
                ))
                .when(!selected, |el| {
                    el.group("rail-tab").child(
                        div()
                            .absolute()
                            .inset_0()
                            .opacity(0.)
                            .group_hover("rail-tab", |s| s.opacity(1.))
                            .child(backdrop(hover, false, bottom_left)),
                    )
                })
                .on_click(move |_, _, cx| {
                    st.update(cx, |s, cx| {
                        s.pop_to_home(cx);
                        if dest != Route::Home {
                            s.open_route(dest, cx);
                        }
                    })
                })
                .child(
                    svg()
                        .path(path)
                        .w(px(24.))
                        .h(px(84.))
                        .text_color(if selected {
                            theme.on_accent
                        } else {
                            theme.muted
                        }),
                ),
        );
    }
    let title = match route {
        Route::Home => "Hadal",
        Route::Gaming => "Gaming Boost",
        Route::SplitTunnel => "Split Tunneling",
        Route::Settings => "Settings",
        Route::AddApp => "Add Application",
        Route::About => "About & Licenses",
    };
    let details = if route == Route::Home {
        latency::header(store, theme, window, cx)
    } else {
        div().flex_1()
    };
    let st = store.clone();
    let header = div()
        .w_full()
        .h(px(48.))
        .flex_none()
        .pl(px(14.))
        .pr(px(19.))
        .flex()
        .items_center()
        .gap(px(8.))
        .on_mouse_down(MouseButton::Left, |_, w, _| w.start_window_move())
        .when(route != tab, |el| {
            el.child(icon_btn(
                theme,
                "top-back-btn",
                "left",
                28.,
                16.,
                theme.ink,
                None,
                theme.soft,
                move |_, _, cx| {
                    st.update(cx, |s, cx| {
                        s.pop_route(cx);
                    })
                },
            ))
        })
        .when(route == tab, |el| el.child(hadal_mark(27., theme.accent)))
        .child(display(if route == Route::Home { 24. } else { 30. }).child(title))
        .child(details)
        .child(icon_btn(
            theme,
            "top-minimize-btn",
            "minus",
            28.,
            16.,
            theme.muted,
            None,
            theme.soft,
            |_, window, cx| super::WindowController::close_current(window, cx),
        ));

    div()
        .size_full()
        .flex()
        .flex_row()
        .child(rail)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .relative()
                .flex()
                .flex_col()
                .overflow_hidden()
                .child(backdrop(theme.surface, true, false))
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .flex()
                        .flex_col()
                        .relative()
                        .child(header)
                        .child(content)
                        .with_animation(
                            ("slipstream-route", route as usize),
                            Animation::new(Duration::from_millis(300))
                                .with_easing(|t| 1. - (1. - t).powi(8)),
                            |el, t| el.left(px(80. * (1. - t))).opacity(t),
                        ),
                ),
        )
        .into_any_element()
}

pub(super) fn comparison(direct: Option<f64>, vpn: Option<f64>, theme: &HadalTheme) -> Div {
    let mut bars = div().flex().flex_col().gap(px(5.));
    let max = direct
        .unwrap_or_default()
        .max(vpn.unwrap_or_default())
        .max(0.1);
    for (i, (value, color)) in [(direct, theme.danger), (vpn, theme.accent)]
        .into_iter()
        .enumerate()
    {
        if let Some(value) = value {
            bars = bars.child(div().h(px(12.)).bg(color).with_animation(
                ("ping-bar", i),
                super::motion::entrance(900),
                move |el, t| el.w(relative(t * (value / max) as f32)),
            ));
        }
    }
    bars
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::windows::{POPOVER_HEIGHT, POPOVER_WIDTH};

    #[test]
    fn only_the_two_diagonal_cuts_pass_clicks_through() {
        let bounds = Bounds::new(
            point(px(8.), px(12.)),
            gpui::size(px(POPOVER_WIDTH), px(POPOVER_HEIGHT)),
        );
        let region = input_region(bounds);
        let hit = |x: f32, y: f32| {
            let pt = bounds.origin + point(px(x), px(y));
            region.iter().any(|r| r.contains(&pt))
        };
        let right = POPOVER_WIDTH - 0.5;
        let bottom = POPOVER_HEIGHT - 0.5;
        assert!(hit(0.5, 0.5) && hit(right, bottom));
        assert!(!hit(right, 0.5) && !hit(0.5, bottom));
        assert!(!hit(right - 6., 6.5) && !hit(6.5, bottom - 6.));
        assert!(hit(right - 14., 14.5) && hit(14.5, bottom - 14.));
        assert!(hit(0.5, 100.) && hit(right, 100.));
    }
}
