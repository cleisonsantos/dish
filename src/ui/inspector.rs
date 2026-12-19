//! The inspector: what the conversation does not need to say twice.
//!
//! Session, context and cost live here instead of being repeated in a header, a
//! footer and a rail. It also carries the two things that only make sense on
//! demand: the files the current turn touched, and the session's timeline.
//!
//! Closed by default on small windows, opened automatically on wide ones, and
//! always overlaid rather than squeezing the prose when there is no room.

use gpui::prelude::*;
use gpui::*;

use crate::state::{AppState, ToolStatus, TurnState};
use crate::theme;
use crate::ui::icons::{Icon, icon};
use crate::ui::meter;

/// Abaixo disto (janela minúscula) o inspetor abre como sobreposição.
pub const NARROW: f32 = theme::PANEL_MIN_WIDTH;
pub const WIDTH: f32 = 316.;

/// Dock details beside the conversation at any normal width; fall back to an
/// overlay only on tiny windows where the panel and conversation cannot both fit.
pub fn uses_overlay(viewport: f32) -> bool {
    viewport < NARROW
}

pub fn inspector(state: &AppState, cx: &Context<AppState>) -> Stateful<Div> {
    div()
        .id("inspector")
        // GPUI dispatches wheel events across overlapping hitboxes, not only
        // DOM-like ancestors. Keep this pane a scroll boundary, even at edges.
        .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
        .flex_none()
        .w(px(WIDTH))
        .h_full()
        .flex()
        .flex_col()
        .rounded_tr(theme::r_surface_inner())
        .rounded_br(theme::r_surface_inner())
        .bg(theme::surface())
        .border_l_1()
        .border_color(theme::line_soft())
        .child(header(state, cx))
        .child(
            div()
                .id("inspector-body")
                .flex_1()
                .min_h(px(0.))
                .overflow_y_scroll()
                .px(px(theme::S4))
                .pb(px(theme::S5))
                .flex()
                .flex_col()
                .gap(px(theme::S4 + 2.))
                .pt(px(theme::S3))
                .child(session_section(state))
                .children(git_section(state))
                .child(files_section(state))
                .child(context_section(state))
                .child(timeline_section(state))
                .child(actions_section(state, cx)),
        )
}

/// Sobreposição para janelas estreitas: a conversa mantém a largura.
pub fn overlay(state: &AppState, cx: &Context<AppState>) -> Stateful<Div> {
    div()
        .id("inspector-overlay")
        // Block background hit testing for the whole overlay (body, header,
        // and scrim). Overflow scrolling alone does not consume wheel events.
        .occlude()
        .absolute()
        .inset(px(0.))
        .flex()
        .flex_row()
        .justify_end()
        .rounded(theme::r_surface_inner())
        .bg(theme::scrim())
        .backdrop_blur(px(theme::SCRIM_BLUR))
        .on_mouse_down(MouseButton::Left, cx.listener(|state, _, _, cx| {
            state.sidebar = false;
            cx.notify();
        }))
        .child(
            div()
                .w(px(WIDTH))
                .h_full()
                .rounded_tr(theme::r_surface_inner())
                .rounded_br(theme::r_surface_inner())
                .bg(theme::surface())
                .border_l_1()
                .border_color(theme::line())
                .shadow(theme::shadow_overlay())
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .flex()
                .flex_col()
                .child(header(state, cx))
                .child(
                    div()
                        .id("inspector-body-narrow")
                        .flex_1()
                        .min_h(px(0.))
                        .overflow_y_scroll()
                        .px(px(theme::S4))
                        .pb(px(theme::S5))
                        .flex()
                        .flex_col()
                        .gap(px(theme::S4 + 2.))
                        .pt(px(theme::S3))
                        .child(session_section(state))
                        .children(git_section(state))
                        .child(files_section(state))
                        .child(context_section(state))
                        .child(timeline_section(state))
                        .child(actions_section(state, cx)),
                ),
        )
}

fn header(_state: &AppState, cx: &Context<AppState>) -> Div {
    div()
        .flex_none()
        .h(px(theme::HEADER_HEIGHT))
        .pl(px(theme::S4))
        .pr(px(theme::S2))
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .border_b_1()
        .border_color(theme::line_soft())
        .child(
            div()
                .text_size(px(theme::ui_text()))
                .font_weight(FontWeight::MEDIUM)
                .child("Detalhes"),
        )
        .child(
            div()
                .id("inspector-close")
                .size(px(28.))
                .rounded(theme::r_control())
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .hover(|style| style.bg(theme::hover()))
                .on_click(cx.listener(|state, _: &ClickEvent, _window, cx| {
                    state.sidebar = false;
                    cx.notify();
                }))
                .child(icon(Icon::Close, 13., theme::faint())),
        )
}

fn heading(label: &str) -> Div {
    div()
        .text_size(px(theme::ui_text()))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme::dim())
        .child(SharedString::from(label.to_string()))
}

/// Mantém o fim de um caminho, que é a parte que identifica: `…/pasta/projeto`.
/// Corta num separador quando possível, para não deixar um nome pela metade.
fn shorten_start(value: &str, max: usize) -> String {
    let count = value.chars().count();
    if count <= max {
        return value.to_string();
    }
    let tail: String = value.chars().skip(count - (max - 1)).collect();
    match tail.find('/') {
        Some(slash) if slash + 1 < tail.len() => format!("…{}", &tail[slash..]),
        _ => format!("…{tail}"),
    }
}

/// Valores técnicos longos ganham a linha inteira: rótulo acima, valor abaixo,
/// fim do caminho preservado e o texto completo no tooltip.
const STACK_FROM: usize = 26;
const STACK_MAX: usize = 38;

fn pair(label: &str, value: String, mono: bool) -> AnyElement {
    if mono && value.chars().count() > STACK_FROM {
        let full = value.clone();
        return div()
            .flex()
            .flex_col()
            .gap(px(2.))
            .child(
                div()
                    .text_size(px(theme::text_xs()))
                    .text_color(theme::faint())
                    .child(SharedString::from(label.to_string())),
            )
            .child(
                div()
                    .id(SharedString::from(format!("inspector-pair-{label}")))
                    .min_w(px(0.))
                    .truncate()
                    .font_family(theme::font_mono())
                    .text_size(px(theme::text_sm()))
                    .text_color(theme::dim())
                    .tooltip(move |_, cx| {
                        cx.new(|_| crate::ui::copy_button::TextTooltip(full.clone())).into()
                    })
                    .child(SharedString::from(shorten_start(&value, STACK_MAX))),
            )
            .into_any_element();
    }
    div()
        .flex()
        .flex_row()
        .items_baseline()
        .gap(px(theme::S3))
        .child(
            div()
                .flex_none()
                .w(px(74.))
                .text_size(px(theme::text_xs()))
                .text_color(theme::faint())
                .child(SharedString::from(label.to_string())),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .text_size(px(theme::text_sm()))
                .text_color(theme::dim())
                .when(mono, |el| el.font_family(theme::font_mono()))
                .child(SharedString::from(value)),
        )
        .into_any_element()
}

// ------------------------------------------------------------------- sessão

fn git_section(state: &AppState) -> Option<Div> {
    let crate::git_context::GitContext::Repository(repo) = &state.git_context else { return None; };
    Some(div().flex().flex_col().gap(px(theme::S1 + 2.))
        .child(heading("Git"))
        .child(pair("Branch", repo.branch.clone(), true))
        .child(pair("Raiz", repo.root.to_string_lossy().into_owned(), true))
        .child(pair("Checkout", repo.worktree.clone().map(|name| format!("worktree {name}")).unwrap_or_else(|| "principal".into()), true))
        .child(pair("Estado", state.git_context.summary(), true))
        .when_some(repo.diff_error.as_ref(), |el, error| el.child(pair("Diff", error.clone(), false))))
}

fn session_section(state: &AppState) -> Div {
    let name = state.display_title();
    let file = state
        .session
        .file
        .clone()
        .map(|file| file.rsplit('/').next().unwrap_or(&file).to_string())
        .unwrap_or_else(|| "em memória".to_string());
    let id = state
        .session
        .id
        .as_deref()
        .map(|id| id.chars().filter(|c| *c != '-').take(12).collect::<String>())
        .unwrap_or_else(|| "—".to_string());

    div()
        .flex()
        .flex_col()
        .gap(px(theme::S1 + 2.))
        .child(heading("Sessão"))
        .child(
            div()
                .text_size(px(theme::ui_text()))
                .text_color(theme::text())
                .truncate()
                .child(SharedString::from(name)),
        )
        .child(pair("Projeto", state.folder_label(), false))
        .child(pair(
            "Caminho",
            state
                .cwd
                .as_ref()
                .map(|path| path.to_string_lossy().into_owned())
                .unwrap_or_else(|| "—".to_string()),
            true,
        ))
        .child(pair("Arquivo", file, true))
        .child(pair("Id", id, true))
        .child(pair("Mensagens", state.messages.len().to_string(), false))
}

// -------------------------------------------------- arquivos tocados no turno

fn files_section(state: &AppState) -> Div {
    let files = state.current_files();
    let mut section = div()
        .flex()
        .flex_col()
        .gap(px(theme::S1 + 2.))
        .child(heading("Arquivos neste turno"));

    if files.is_empty() {
        return section.child(
            div()
                .text_size(px(theme::text_sm()))
                .text_color(theme::faint())
                .line_height(theme::body_line_height())
                .child("Os arquivos usados pelo agente aparecem aqui durante a execução."),
        );
    }

    for file in files {
        let (glyph, color) = match file.status {
            ToolStatus::Failed => (Icon::Alert, theme::failure()),
            ToolStatus::Running => (Icon::Activity, theme::running()),
            _ => (Icon::Check, theme::ok()),
        };
        section = section.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(theme::S2))
                .child(icon(Icon::File, 12., theme::faint()))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .truncate()
                        .font_family(theme::font_mono())
                        .text_size(px(theme::text_xs()))
                        .text_color(if file.edited {
                            theme::dim()
                        } else {
                            theme::faint()
                        })
                        .child(SharedString::from(file.path.clone())),
                )
                .when(file.edited, |el| {
                    el.child(
                        div()
                            .text_size(px(theme::text_xs()))
                            .text_color(theme::faint())
                            .child("editado"),
                    )
                })
                .child(icon(glyph, 11., color)),
        );
    }
    section
}

// ------------------------------------------------------------------ contexto

fn context_section(state: &AppState) -> Div {
    let usage = state.context_usage();
    let cost = state.total_cost();
    let tokens = state
        .stats
        .as_ref()
        .and_then(|stats| stats.get("tokens"))
        .cloned();

    let mut section = div()
        .flex()
        .flex_col()
        .gap(px(theme::S1 + 2.))
        .child(heading("Contexto"));

    match usage {
        Some((used, window, percent)) => {
            let ratio = (percent / 100.0).clamp(0.0, 1.0) as f32;
            let color = if ratio > 0.85 {
                theme::failure()
            } else if ratio > 0.6 {
                theme::warn()
            } else {
                theme::accent()
            };
            section = section
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_baseline()
                        .justify_between()
                        .child(
                            div()
                                .font_family(theme::font_mono())
                                .text_size(px(theme::title()))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(if ratio > 0.6 { color } else { theme::text() })
                                .child(SharedString::from(format!("{percent:.0}%"))),
                        )
                        .child(
                            div()
                                .font_family(theme::font_mono())
                                .text_size(px(theme::text_xs()))
                                .text_color(theme::dim())
                                .child(SharedString::from(format!(
                                    "{} de {}",
                                    crate::state::format_tokens(used),
                                    crate::state::format_tokens(window)
                                ))),
                        ),
                )
                .child(meter(ratio, color));
        }
        None => {
            section = section.child(
                div()
                    .text_size(px(theme::text_sm()))
                    .text_color(theme::faint())
                    .child("sem medição ainda"),
            );
        }
    }

    if let Some(tokens) = tokens {
        let read = |key: &str| tokens.get(key).and_then(serde_json::Value::as_f64).unwrap_or(0.);
        section = section
            .child(pair(
                "Entrada",
                crate::state::format_tokens(read("input")),
                true,
            ))
            .child(pair(
                "Saída",
                crate::state::format_tokens(read("output")),
                true,
            ))
            .child(pair(
                "Cache",
                crate::state::format_tokens(read("cacheRead")),
                true,
            ));
        if tokens
            .get("cacheWrite")
            .and_then(serde_json::Value::as_f64)
            .is_some_and(|value| value > 0.0)
        {
            section = section.child(pair(
                "Cache W",
                crate::state::format_tokens(read("cacheWrite")),
                true,
            ));
        }
    }
    if let Some(cost) = cost {
        section = section.child(pair("Custo", format!("${cost:.4}"), true));
    }
    section
}

// ------------------------------------------------------------------ timeline

fn timeline_section(state: &AppState) -> Div {
    let turns = state.timeline(12);
    let mut section = div()
        .flex()
        .flex_col()
        .gap(px(theme::S1 + 2.))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .child(heading("Turnos"))
                .child(
                    div()
                        .text_size(px(theme::text_xs()))
                        .text_color(theme::faint())
                        .child(SharedString::from(format!("{} recentes", turns.len()))),
                ),
        );

    if turns.is_empty() {
        return section.child(
            div()
                .text_size(px(theme::text_sm()))
                .text_color(theme::faint())
                .child("nada enviado ainda"),
        );
    }

    for turn in turns {
        let (glyph, color) = match turn.state {
            TurnState::Running => (Icon::Activity, theme::running()),
            TurnState::Failed => (Icon::Alert, theme::failure()),
            TurnState::Stopped => (Icon::Stop, theme::faint()),
            TurnState::Done => (Icon::Check, theme::ok()),
        };
        let running = turn.state == TurnState::Running;
        section = section.child(
            div()
                .flex()
                .flex_row()
                .items_start()
                .gap(px(theme::S2))
                .px(px(theme::S2))
                .py(px(theme::S1 + 1.))
                .rounded(theme::r_control())
                .when(running, |el| el.bg(theme::surface_2()))
                .child(
                    div()
                        .flex_none()
                        .w(px(22.))
                        .font_family(theme::font_mono())
                        .text_size(px(theme::text_xs()))
                        .text_color(theme::faint())
                        .child(SharedString::from(turn.number.to_string())),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .flex()
                        .flex_col()
                        .gap(px(1.))
                        .child(
                            div()
                                .truncate()
                                .text_size(px(theme::text_sm()))
                                .text_color(if running { theme::text() } else { theme::dim() })
                                .child(SharedString::from(turn.prompt)),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(theme::S1 + 1.))
                                .child(icon(glyph, 11., color))
                                .when_some(turn.duration, |el, duration| {
                                    el.child(
                                        div()
                                            .font_family(theme::font_mono())
                                            .text_size(px(theme::text_xs()))
                                            .text_color(theme::faint())
                                            .child(SharedString::from(duration)),
                                    )
                                }),
                        ),
                ),
        );
    }
    section
}

// --------------------------------------------------------------------- ações

fn actions_section(state: &AppState, cx: &Context<AppState>) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(theme::S3))
        .child(heading("Ações"))
        .child(
            div()
                .flex()
                .flex_row()
                .gap(px(theme::S2))
                .child(action("action-compact", "Compactar", cx, |state, cx| {
                    state.compact(cx);
                    cx.notify();
                }))
                .child(action("action-export", "Exportar", cx, |state, cx| {
                    state.export_html(cx);
                    cx.notify();
                }))
                .child(action("action-new", "Nova sessão", cx, |state, cx| {
                    // Uma conversa nova e independente: o workspace é quem
                    // decide, para não substituir uma sessão em execução.
                    state.new_session_requested = true;
                    cx.notify();
                })),
        )
        .child(
            div()
                .id("action-auto-compact")
                .w_full()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(theme::S3))
                .px(px(theme::S3))
                .py(px(theme::S2))
                .rounded(theme::r_control())
                .border_1()
                .border_color(theme::line_soft())
                .cursor_pointer()
                .hover(|style| style.bg(theme::hover()))
                .on_click(cx.listener(|state, _: &ClickEvent, _window, cx| {
                    state.toggle_auto_compaction(cx);
                    cx.notify();
                }))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .text_size(px(theme::text_sm()))
                        .text_color(theme::dim())
                        .child("compactar sozinho quando encher"),
                )
                .child(mini_switch(state.session.auto_compaction)),
        )
}

/// Interruptor compacto: quando ligado usa o accent da janela, que é o tom do
/// nível de raciocínio — o único lugar onde essas duas coisas se encontram por
/// decisão de produto. O botão desliza com o mesmo movimento das demais chaves.
fn mini_switch(on: bool) -> impl IntoElement {
    div()
        .relative()
        .flex_none()
        .w(px(34.))
        .h(px(18.))
        .rounded(px(9.))
        .bg(if on { theme::accent() } else { theme::inset() })
        .border_1()
        .border_color(if on { theme::accent() } else { theme::line_strong() })
        .child(crate::ui::switch_knob(
            if on { "inspector-switch-on" } else { "inspector-switch-off" },
            on,
            if on { theme::on_accent() } else { theme::faint() },
        ))
}

fn action(
    id: &'static str,
    label: &'static str,
    cx: &Context<AppState>,
    run: impl Fn(&mut AppState, &mut Context<AppState>) + 'static,
) -> AnyElement {
    div()
        .id(id)
        .flex_1()
        .flex()
        .justify_center()
        .px(px(theme::S2))
        .py(px(theme::S1 + 3.))
        .rounded(theme::r_control())
        .bg(theme::surface_2())
        .border_1()
        .border_color(theme::line_soft())
        .cursor_pointer()
        .hover(|style| {
            style
                .bg(theme::hover())
                .border_color(theme::line())
                .text_color(theme::text())
        })
        .active(|style| style.opacity(0.8))
        .text_size(px(theme::text_sm()))
        .text_color(theme::dim())
        .on_click(cx.listener(move |state, _: &ClickEvent, _window, cx| run(state, cx)))
        .child(SharedString::from(label.to_string()))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::{shorten_start, uses_overlay};

    #[test]
    fn long_paths_keep_their_tail_and_cut_at_a_separator() {
        assert_eq!(shorten_start("/curto/caminho", 38), "/curto/caminho");
        let long = "/tmp/dish-review-rxl4lti5/projeto-sintetico/subpasta-bem-longa";
        let short = shorten_start(long, 38);
        assert!(short.starts_with("…/"), "{short}");
        assert!(short.ends_with("subpasta-bem-longa"), "{short}");
        assert!(short.chars().count() <= 38, "{short}");
    }

    #[test]
    fn details_keep_the_original_desktop_breakpoint() {
        assert!(uses_overlay(480.));
        assert!(uses_overlay(695.));
        assert!(!uses_overlay(696.));
        assert!(!uses_overlay(780.));
        assert!(!uses_overlay(960.));
        assert!(!uses_overlay(1119.));
        assert!(!uses_overlay(1120.));
        assert!(!uses_overlay(1240.));
        assert!(!uses_overlay(1600.));
    }
}
