use crate::store::{CountryGroup, HadalStore, NodeFilter, is_static_cluster};
use crate::theme::HadalTheme;
use crate::views::{
    PopoverInputs, flag_badge,
    home::{connection_controls, country_toggle, search, short_host},
    menu_chevron, tooltip,
};
use gpui::{
    AnyElement, App, Entity, FontWeight, InteractiveElement, IntoElement, ParentElement,
    SharedString, StatefulInteractiveElement, Styled, UniformListScrollHandle, Window, div,
    prelude::FluentBuilder as _, px, uniform_list,
};
use hadal_core::{Cluster, DEFAULT_WG_PORT, TunnelState};
use std::{collections::HashMap, rc::Rc};

struct Board {
    groups: Vec<CountryGroup>,
    scores: HashMap<String, Score>,
    visible: Vec<Row>,
}

#[derive(Clone, Copy)]
enum Row {
    Country { rank: usize, open: bool },
    City { rank: usize, index: usize },
}

struct Score {
    rank: usize,
    ms: f64,
    estimated: bool,
    endpoint: String,
    mtu: u16,
}

// Use Boost's verified-first ordering, including packet loss and jitter.
// A city may have multiple relays. Select its highest ranked endpoint.
fn ranking(state: &HadalStore) -> Rc<Board> {
    let mut scores = HashMap::new();
    if state.has_fresh_gaming_report()
        && let Some(report) = &state.gaming_report
    {
        for (rank, c) in report.candidates.iter().enumerate() {
            scores.entry(c.cluster_id.clone()).or_insert_with(|| Score {
                rank,
                ms: c.verified_tunnel_ms.unwrap_or(c.estimated_total_ms),
                estimated: c.verified_tunnel_ms.is_none(),
                endpoint: format!("{}:{DEFAULT_WG_PORT}", c.endpoint_ip),
                mtu: report.recommended_mtu,
            });
        }
    }
    let mut groups = state.grouped_countries();
    let sort_key = |c: &Cluster| {
        (
            scores.get(&c.id).map_or(usize::MAX, |s| s.rank),
            c.load.unwrap_or(u32::MAX),
        )
    };
    for group in &mut groups {
        if state.location_filter == NodeFilter::LowLoad {
            group.items.retain(|c| c.load.is_some_and(|l| l < 20));
        }
        if !scores.is_empty() {
            group.items.sort_by_key(sort_key);
        }
    }
    groups.retain(|g| !g.items.is_empty());
    if !scores.is_empty() {
        groups.sort_by_key(|g| sort_key(&g.items[0]));
    }

    let mut visible = Vec::new();
    for (rank, group) in groups.iter().enumerate() {
        let open = state.country_is_open(&group.country);
        visible.push(Row::Country { rank, open });
        if open {
            visible.extend((0..group.items.len()).map(|index| Row::City { rank, index }));
        }
    }
    Rc::new(Board {
        groups,
        scores,
        visible,
    })
}

impl Board {
    fn connect(
        &self,
        cluster: &Cluster,
        state: &mut HadalStore,
        cx: &mut gpui::Context<HadalStore>,
    ) {
        // Home always makes a normal connection. Game-only routing belongs to Boost.
        let score = self.scores.get(&cluster.id);
        state.connect_cluster(
            cluster.id.clone(),
            score.map(|s| s.endpoint.clone()),
            score.map(|s| s.mtu),
            Vec::new(),
            false,
            cx,
        );
    }
}

impl Score {
    fn label(&self) -> String {
        format!("{}{:.1} ms", if self.estimated { "~" } else { "" }, self.ms)
    }
}

fn number(width: f32, text: impl Into<SharedString>) -> gpui::Div {
    div()
        .w(px(width))
        .flex_none()
        .text_right()
        .child(text.into())
}

fn table_row(theme: &HadalTheme) -> gpui::Div {
    div()
        .w_full()
        .flex_none()
        .flex()
        .items_center()
        .gap(px(7.))
        .px(px(7.))
        .border_b_1()
        .border_color(theme.line)
}

fn heading(theme: &HadalTheme) -> gpui::Div {
    table_row(theme)
        .h(px(27.))
        .mt(px(3.))
        .text_size(px(13.))
        .font_weight(FontWeight::BOLD)
        .text_color(theme.muted)
        .child(div().flex_1().child("LOCATION"))
        .child(number(40., "CITIES"))
        .child(number(42., "LOAD"))
}

fn country_row(
    store: &Entity<HadalStore>,
    group: &CountryGroup,
    open: bool,
    active: Option<&str>,
    theme: HadalTheme,
) -> AnyElement {
    let selected = group.items.iter().any(|c| Some(c.id.as_str()) == active);
    let load = if group.best_load < 999 {
        format!("{}%", group.best_load)
    } else {
        "—".into()
    };
    let row = table_row(&theme).id(SharedString::from(format!("country-{}", group.country)));
    country_toggle(row, store, &group.country, open)
        .relative()
        .h(px(37.))
        .when(open, |el| el.bg(theme.panel))
        .when(selected, |el| {
            el.child(
                div()
                    .absolute()
                    .left_0()
                    .top_0()
                    .bottom_0()
                    .w(px(3.))
                    .bg(theme.accent),
            )
        })
        .hover(move |el| el.bg(theme.soft))
        .child(menu_chevron("country-chevron", open, theme.muted))
        .child(flag_badge(Some(&group.country_code), 21., 14., &theme))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(px(17.))
                .font_weight(FontWeight::BOLD)
                .when(selected, |el| el.text_color(theme.accent))
                .child(group.country.clone()),
        )
        .child(
            number(40., group.items.len().to_string())
                .text_size(px(15.))
                .text_color(theme.muted),
        )
        .child(
            number(42., load)
                .text_size(px(15.))
                .font_weight(FontWeight::BOLD),
        )
        .into_any_element()
}

fn directory(
    store: &Entity<HadalStore>,
    rows: Rc<Board>,
    theme: HadalTheme,
    cx: &App,
) -> AnyElement {
    let state = store.read(cx);
    if rows.visible.is_empty() {
        return div()
            .p(px(12.))
            .text_center()
            .text_color(theme.muted)
            .child(if state.clusters.is_empty() {
                "Waiting for servers…"
            } else {
                "No matching locations"
            })
            .into_any_element();
    }
    let status = &state.daemon.status;
    let active = status
        .cluster_id
        .clone()
        .filter(|_| state.daemon.reachable && status.state == TunnelState::Protected);
    let pending = state.connecting_cluster_id.clone();
    let enabled = !state.home_actions_disabled();
    let handle = UniformListScrollHandle::new();
    handle.0.borrow_mut().base_handle = state.scrolls.home.handle.clone();
    let store = store.clone();
    let list = uniform_list(
        "slipstream-servers",
        rows.visible.len(),
        move |range, _, _| {
            range
                .map(|index| {
                    let (rank, index) = match rows.visible[index] {
                        Row::Country { rank, open } => {
                            return country_row(
                                &store,
                                &rows.groups[rank],
                                open,
                                active.as_deref(),
                                theme,
                            );
                        }
                        Row::City { rank, index } => (rank, index),
                    };
                    let c = &rows.groups[rank].items[index];
                    let selected = active.as_ref() == Some(&c.id);
                    let host = short_host(c.connection_name.as_deref().unwrap_or(&c.id));
                    let mut info = host.to_owned();
                    if is_static_cluster(c) {
                        info.push_str(" · STATIC");
                    }
                    let mark = if pending.as_ref() == Some(&c.id) {
                        "Connecting…".into()
                    } else if selected {
                        "Connected".into()
                    } else if let Some(score) = rows.scores.get(&c.id) {
                        score.label()
                    } else {
                        c.load.map_or_else(|| "Connect".into(), |l| format!("{l}%"))
                    };
                    let targets = rows.clone();
                    let st = store.clone();
                    div()
                        .id(SharedString::from(format!("slipstream-server-{}", c.id)))
                        .debug_selector(|| format!("server-{}", c.id))
                        .h(px(37.))
                        .w_full()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .pl(px(28.))
                        .pr(px(7.))
                        .bg(if selected { theme.select } else { theme.frame })
                        .when_some(c.connection_name.clone(), |row, host| {
                            row.tooltip(tooltip::hint(&theme, host))
                        })
                        .when(enabled, |el| {
                            el.cursor_pointer()
                                .hover(move |s| s.bg(theme.soft))
                                .on_click(move |_, _, cx| {
                                    let cluster = &targets.groups[rank].items[index];
                                    st.update(cx, |s, cx| targets.connect(cluster, s, cx))
                                })
                        })
                        .when(selected, |el| el.text_color(theme.accent))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(
                                    div()
                                        .text_size(px(16.))
                                        .line_height(px(18.))
                                        .font_weight(FontWeight::BOLD)
                                        .truncate()
                                        .child(c.location.clone().unwrap_or_else(|| c.id.clone())),
                                )
                                .child(
                                    div()
                                        .text_size(px(13.))
                                        .line_height(px(15.))
                                        .text_color(theme.muted)
                                        .truncate()
                                        .child(info),
                                ),
                        )
                        .child(div().text_size(px(15.)).child(mark))
                        .into_any_element()
                })
                .collect()
        },
    )
    .flex_1()
    .min_h_0()
    .px(px(14.))
    .track_scroll(&handle);
    crate::views::motion::scroll_frame(list, &handle, "slipstream-scrollbar", &theme)
        .into_any_element()
}

pub(in crate::views) fn home(
    store: &Entity<HadalStore>,
    theme: &HadalTheme,
    inputs: &PopoverInputs,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    // Animation frames need only the visible rows. Re-rank on store updates.
    let board = window.use_keyed_state("slipstream-ranking-cache", cx, |_, cx| {
        cx.observe(store, |rows, store, cx| {
            *rows = ranking(store.read(cx));
            cx.notify();
        })
        .detach();
        ranking(store.read(cx))
    });
    let rows = board.read(cx).clone();
    let s = store.read(cx);
    let mut chips = div()
        .flex()
        .items_center()
        .gap(px(6.))
        .flex_none()
        .mt(px(8.));
    for (filter, label) in [
        (NodeFilter::All, "All"),
        (NodeFilter::LowLoad, "Low Load"),
        (NodeFilter::StaticIp, "Static IP"),
    ] {
        let st = store.clone();
        let hover = theme.panel;
        chips = chips.child(
            div()
                .id(("loc-filter-chip", filter as usize))
                .debug_selector(|| label.to_owned())
                .aria_selected(filter == s.location_filter)
                .border_1()
                .border_color(theme.line)
                .px(px(12.))
                .h(px(32.))
                .flex()
                .items_center()
                .text_size(px(16.))
                .font_weight(FontWeight::BOLD)
                .cursor_pointer()
                .when(filter == s.location_filter, |el| {
                    el.bg(theme.ink)
                        .border_color(theme.ink)
                        .text_color(theme.surface)
                })
                .when(filter != s.location_filter, |el| {
                    el.hover(move |s| s.bg(hover))
                })
                .on_click(move |_, _, cx| st.update(cx, |s, cx| s.set_location_filter(filter, cx)))
                .child(if filter == NodeFilter::All {
                    format!("All ({})", s.clusters.len())
                } else {
                    label.to_owned()
                }),
        );
    }
    div()
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .child(
            div()
                .px(px(14.))
                .flex_none()
                .flex()
                .flex_col()
                .child(connection_controls(store, theme, cx))
                .child(
                    div()
                        .mt(px(8.))
                        .flex_none()
                        .child(search(store, theme, inputs, window, cx)),
                )
                .child(chips)
                .child(heading(theme)),
        )
        .child(directory(store, rows, *theme, cx))
        .into_any_element()
}
