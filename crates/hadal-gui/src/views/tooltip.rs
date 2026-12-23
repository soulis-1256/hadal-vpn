use crate::theme::HadalTheme;
use gpui::{
    AnyView, App, AppContext, Context, InteractiveElement, IntoElement, ParentElement, Render,
    SharedString, Styled, Window, div, px,
};

struct Hint {
    text: SharedString,
    theme: HadalTheme,
}

// Leave room for GPUI to flip the tooltip at either edge of the popover.
fn max_width(viewport: f32) -> f32 {
    (viewport - 20.0).clamp(0.0, 280.0)
}

impl Render for Hint {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let theme = &self.theme;
        // Intrinsic sizing uses the actual glyph advances in the skin's font.
        div().flex().items_start().p(px(9.0)).child(
            div()
                .debug_selector(|| "hadal-tooltip".to_owned())
                .max_w(px(max_width(window.viewport_size().width.into())))
                .px(px(11.0))
                .py(px(7.0))
                .rounded(theme.radius(9.0))
                .bg(theme.ink)
                .text_color(theme.surface)
                .font_family(theme.font())
                .text_size(px(if theme.is_slipstream() { 15.0 } else { 13.0 }))
                .line_height(px(18.0))
                .whitespace_normal()
                .child(self.text.clone()),
        )
    }
}

pub(super) fn hint<T: Into<SharedString>>(
    theme: &HadalTheme,
    text: T,
) -> impl Fn(&mut Window, &mut App) -> AnyView + use<T> {
    let theme = *theme;
    let text = text.into();
    move |_, cx| {
        cx.new(|_| Hint {
            text: text.clone(),
            theme,
        })
        .into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn long_hints_wrap_with_edge_gutters() {
        assert_eq!(max_width(396.0), 280.0);
        assert_eq!(max_width(220.0), 200.0);
    }

    #[cfg(debug_assertions)]
    #[gpui::test]
    fn short_hints_fit_the_shaped_text_in_both_skins(cx: &mut gpui::TestAppContext) {
        use gpui::{TextStyle, VisualTestContext, size};
        for theme in [HadalTheme::dark(), HadalTheme::slipstream()] {
            let text = SharedString::from("Gaming Boost");
            let window = cx.open_window(size(px(396.), px(560.)), |_, _| Hint {
                text: text.clone(),
                theme,
            });
            let mut view = VisualTestContext::from_window(window.into(), cx);
            view.run_until_parked();
            let width = view.debug_bounds("hadal-tooltip").unwrap().size.width;
            let shaped = view.update(|window, _| {
                let style = TextStyle {
                    font_family: theme.font().into(),
                    ..Default::default()
                };
                let run = style.to_run(text.len());
                let size = px(if theme.is_slipstream() { 15. } else { 13. });
                window
                    .text_system()
                    .shape_line(text, size, &[run], None)
                    .width
            });
            assert!(
                (width - shaped - px(22.)).abs() <= px(1.),
                "{width:?}, {shaped:?}"
            );
        }
    }
}
