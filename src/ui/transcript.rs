//! The conversation.
//!
//! Each assistant message is presented as *activity* and *answer*: consecutive
//! tool calls collapse into one expandable group with a summary, reasoning folds
//! away to a single row, and the prose that remains is the biggest thing on the
//! screen. The message list stays virtualised, and nothing about the persisted
//! session changes — this is presentation only.

use gpui::prelude::*;
use gpui::*;
use std::rc::Rc;

use crate::markdown;
use crate::state::{AppState, Block, Message, Role, ToolCard, ToolStatus};
use crate::theme;
use crate::ui::icons::{Icon, icon};
use crate::ui::selectable::{SelectionAction, SelectionSink};
use crate::ui::{content_id, markdown_style, test_probe::TestProbe};

pub fn transcript(state: &AppState, cx: &Context<AppState>) -> Div {
    let weak = cx.entity().downgrade();
    let list_state = state.list_state.clone();
    let show_jump = !list_state.is_following_tail() && !state.messages.is_empty();

    let body = if state.is_loading_session() {
        loading_state(state.initial_title.as_deref())
    } else if state.messages.is_empty() {
        empty_state(&weak)
    } else {
        div()
            .flex_1()
            .min_h(px(0.))
            .w_full()
            .flex()
            .flex_col()
            .child(
                list(list_state, move |index, window, cx| {
                    let Some(entity) = weak.upgrade() else {
                        return div().into_any_element();
                    };
                    entity.update(cx, |state, cx| {
                        message_element(state, index, &weak, window, cx)
                    })
                })
                .flex_1()
                .min_h(px(0.))
                .w_full(),
            )
            .into_any_element()
    };

    let mut root = div()
        .tab_group()
        .relative()
        .flex_1()
        .min_h(px(0.))
        .w_full()
        .flex()
        .flex_col()
        .child(body);

    if show_jump {
        root = root.child(
            div()
                .id("transcript-jump-end")
                .absolute()
                .bottom(px(theme::S3))
                .right(px(theme::S3))
                .size(px(32.))
                .rounded(px(16.))
                .border_1()
                .border_color(theme::line_strong())
                .bg(theme::surface_2())
                .shadow(theme::shadow_overlay())
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .hover(|style| style.bg(theme::hover()))
                .on_click(cx.listener(|state, _: &ClickEvent, _window, cx| {
                    state.list_state.set_follow_mode(FollowMode::Tail);
                    cx.notify();
                }))
                .test_probe(|| "transcript-jump-end".into(), || serde_json::json!({}))
                .child(icon(Icon::ChevronDown, 16., theme::dim())),
        );
    }
    root.test_probe(|| "transcript".into(), || serde_json::json!({
        "following_tail": state.list_state.is_following_tail(),
    }))
}

// ------------------------------------------------------------- empty state

/// Estado de carregamento de uma sessão salva enquanto o processo ou o histórico
/// do Pi ainda não chegaram. Evita exibir a tela inicial vazia por engano.
pub fn loading_state(title: Option<&str>) -> AnyElement {
    let session_title = title.map(str::trim).filter(|text| !text.is_empty());
    div()
        .id("session-loading")
        .bg(theme::accent_wash())
        .flex_1()
        .min_h(px(0.))
        .w_full()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .px(px(theme::CHAT_INSET))
        .child(
            div()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(theme::S3))
                .max_w(px(420.))
                .px(px(theme::S5))
                .py(px(theme::S5))
                .rounded(theme::r_surface())
                .border_1()
                .border_color(theme::line_soft())
                .bg(theme::wash(theme::surface_2(), 0.65))
                .child(crate::ui::icons::spinner(
                    "transcript-loading-spinner",
                    26.,
                    theme::accent(),
                ))
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(px(theme::S1))
                        .child(
                            div()
                                .text_size(px(theme::prose()))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme::text())
                                .child("Carregando sessão…"),
                        )
                        .when_some(session_title, |el, session_title| {
                            el.child(
                                div()
                                    .max_w(px(360.))
                                    .truncate()
                                    .text_center()
                                    .text_size(px(theme::text_sm()))
                                    .text_color(theme::dim())
                                    .child(SharedString::from(session_title.to_string())),
                            )
                        })
                        .child(
                            div()
                                .text_center()
                                .text_size(px(theme::text_xs()))
                                .text_color(theme::faint())
                                .child("Restaurando o histórico da conversa"),
                        ),
                ),
        )
        .into_any_element()
}

fn empty_state(weak: &WeakEntity<AppState>) -> AnyElement {
    // Usado só quando a página inicial não assume o layout (composer expandido).
    div()
        .id("welcome-scroll")
        .flex_1()
        .min_h(px(0.))
        .w_full()
        .flex()
        .flex_col()
        .justify_end()
        .child(welcome_suggestions(weak))
        .into_any_element()
}

/// O começo de uma sessão: a pasta em uso e a pergunta, acima do composer.
pub fn welcome_heading(state: &AppState) -> AnyElement {
    let folder = state
        .title_override
        .clone()
        .unwrap_or_else(|| state.folder_label());
    div()
        .id("welcome-heading")
        .w_full()
        .px(px(theme::CHAT_INSET + 6.))
        .pb(px(theme::S5 + 4.))
        .flex()
        .flex_col()
        .gap(px(theme::S3))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(theme::S2))
                .text_size(px(theme::text_sm()))
                .text_color(theme::faint())
                .child(icon(Icon::Folder, 14., theme::faint()))
                .child(SharedString::from(folder)),
        )
        .child(
            div()
                .font_family(theme::FONT_PROSE)
                .text_size(px(theme::display()))
                .line_height(px(theme::display_line()))
                .text_color(theme::text())
                .child("Por onde começamos?"),
        )
        .into_any_element()
}

/// Sugestões como um índice: linhas de texto em serifa separadas por fios.
pub fn welcome_suggestions(weak: &WeakEntity<AppState>) -> AnyElement {
    let prompts: [&'static str; 3] = [
        "Explique a arquitetura deste projeto",
        "Investigue os testes que falham",
        "Revise as alterações recentes",
    ];
    div()
        .w_full()
        .px(px(theme::CHAT_INSET + 6.))
        .flex()
        .flex_col()
        .children(prompts.into_iter().enumerate().map(|(index, prompt)| prompt_row(index, prompt, weak)))
        .into_any_element()
}

fn prompt_row(index: usize, prompt: &'static str, weak: &WeakEntity<AppState>) -> AnyElement {
    let weak = weak.clone();
    let key_weak = weak.clone();
    let text = prompt.to_string();
    div()
        .id(SharedString::from(format!("suggestion-{index}")))
        .w_full()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(theme::S3))
        .py(px(theme::S3 + 1.))
        .border_b_1()
        .border_color(theme::line_soft())
        .cursor_pointer()
        .focusable()
        .tab_index(0)
        .hover(|style| style.border_color(theme::accent_edge()))
        .active(|style| style.opacity(0.85))
        .focus(|style| style.shadow(theme::focus_ring()))
        .on_key_down(move |event: &KeyDownEvent, window, cx| {
            if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                key_weak.update(cx, |state, cx| state.set_composer_text(prompt.to_string(), cx)).ok();
                cx.stop_propagation();
            } else if event.keystroke.key == "tab" {
                if event.keystroke.modifiers.shift { window.focus_prev(cx); } else { window.focus_next(cx); }
                cx.stop_propagation();
            }
        })
        .on_click(move |_event: &ClickEvent, _window: &mut Window, cx: &mut App| {
            weak.update(cx, |state, cx| state.set_composer_text(text.clone(), cx))
                .ok();
        })
        .child(
            div()
                .flex_1()
                .font_family(theme::FONT_PROSE)
                .text_size(px(theme::composer()))
                .text_color(theme::text())
                .child(prompt),
        )
        .child(div().text_color(theme::faint()).child("→"))
        .into_any_element()
}

// ---------------------------------------------------------------- messages

fn message_element(
    state: &AppState,
    index: usize,
    weak: &WeakEntity<AppState>,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let Some(message) = state.messages.get(index) else {
        return div().into_any_element();
    };
    let margin_mode = crate::ui::marginalia(state, window);
    let mut margin: Vec<AnyElement> = Vec::new();
    let element = match message.role {
        Role::User => request(state, message, index, weak, window, cx),
        Role::Assistant => {
            let (body, side) = assistant_turn(state, message, index, weak, margin_mode, window, cx);
            margin = side;
            body
        }
        Role::Bash => match message.blocks.first() {
            Some(Block::Bash(card)) => command_card(index, 0, card, weak),
            _ => div().into_any_element(),
        },
        Role::System => {
            let mut column = div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(theme::S3))
                .px(px(theme::CHAT_INSET))
                .py(px(theme::S2));
            for block in &message.blocks {
                if let Block::Note { label, text, tone } = block {
                    column = column.child(note(label, text, crate::ui::tone_color(*tone)));
                }
            }
            column.into_any_element()
        }
    };
    let column = div()
        .w_full()
        .max_w(px(theme::READING_WIDTH))
        .flex()
        .flex_col()
        .when(state.search_message == Some(index), |el| {
            el.border_l_2().border_color(theme::accent())
                .bg(theme::wash(theme::accent(), 0.08))
        })
        // A página abre com o título da conversa: ele rola junto com o texto.
        .when(index == 0, |el| el.child(page_title(state)))
        .child(element);
    let row = if margin_mode {
        // Coluna e margem centradas juntas; a margem segura a atividade do turno.
        div()
            .w_full()
            .flex()
            .flex_row()
            .justify_center()
            .child(column.flex_none().w(px(theme::READING_WIDTH)))
            .child(
                div()
                    .flex_none()
                    .w(px(theme::MARGIN_WIDTH))
                    .pl(px(theme::S4))
                    .pr(px(theme::S2))
                    .flex()
                    .flex_col()
                    .gap(px(theme::S4))
                    .children(margin),
            )
    } else {
        div().w_full().flex().justify_center().child(column)
    };
    // Só o turno que está chegando agora sobe para o lugar. Histórico rolado de
    // volta à vista não reanima, e o movimento termina com a resposta.
    if state.streaming && index + 1 == state.messages.len() {
        super::motion::rise(row, ElementId::NamedInteger("turn-rise".into(), index as u64))
            .into_any_element()
    } else {
        row.into_any_element()
    }
}

/// Cabeçalho da página: o título da conversa em serifa e uma linha de contexto.
fn page_title(state: &AppState) -> AnyElement {
    let folder = state
        .title_override
        .clone()
        .unwrap_or_else(|| state.folder_label());
    let model = state.model.as_ref().map(|model| model.id.clone());
    let count = state.messages.len();
    div()
        .w_full()
        .px(px(theme::CHAT_INSET))
        .pt(px(theme::S6 + theme::S2))
        .pb(px(theme::S1))
        .flex()
        .flex_col()
        .gap(px(theme::S2))
        .child(
            div()
                .font_family(theme::FONT_PROSE)
                .text_size(px(theme::page_title()))
                .line_height(px(theme::page_title_line()))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme::text())
                .child(SharedString::from(state.display_title())),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(theme::S2))
                .text_size(px(theme::ui_text()))
                .text_color(theme::faint())
                .child(SharedString::from(folder))
                .child("·")
                .child(SharedString::from(format!(
                    "{count} {}",
                    if count == 1 { "mensagem" } else { "mensagens" }
                )))
                .when_some(model, |el, model| {
                    el.child("·").child(
                        div()
                            .font_family(theme::font_mono())
                            .text_size(px(theme::text_sm()))
                            .child(SharedString::from(model)),
                    )
                }),
        )
        .into_any_element()
}

/// Hora local de um carimbo do Pi, para a assinatura do pedido.
fn clock(timestamp: i64) -> Option<String> {
    use chrono::TimeZone;
    (timestamp > 0)
        .then(|| chrono::Local.timestamp_millis_opt(timestamp).single())
        .flatten()
        .map(|time| time.format("%H:%M").to_string())
}

/// No modo chat, ações de seleção só preenchem o composer — nunca enviam.
fn selection_sink(weak: &WeakEntity<AppState>) -> SelectionSink {
    let weak = weak.clone();
    Rc::new(move |action: SelectionAction, snippet: &str, _window: &mut Window, cx: &mut App| {
        if let Some(entity) = weak.upgrade() {
            entity.update(cx, |state, cx| {
                state.append_composer_text(&action.prompt(snippet), cx)
            });
        }
    })
}

/// O pedido é uma citação: serifa itálica, assinada "— você". Sem balão.
fn request(
    state: &AppState,
    message: &Message,
    index: usize,
    weak: &WeakEntity<AppState>,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let text = message.text();
    let mut quote_font = font(theme::FONT_PROSE);
    quote_font.style = FontStyle::Italic;
    let style = crate::markdown::MarkdownStyle {
        font: quote_font,
        selection_sink: state.chat_mode.then(|| selection_sink(weak)),
        ..markdown_style()
    };
    let copied = text.clone();
    let signature = match clock(message.timestamp) {
        Some(time) => format!("— você, {time}"),
        None => "— você".to_string(),
    };

    div()
        .id(SharedString::from(format!("request-turn-{index}")))
        .group("request")
        .w_full()
        .flex()
        .flex_col()
        .px(px(theme::CHAT_INSET))
        .pt(px(theme::S6))
        .pb(px(theme::S1))
        .gap(px(theme::S1))
        .child(
            div()
                .id(SharedString::from(format!("user-{index}")))
                .w_full()
                .flex()
                .flex_col()
                .gap(px(theme::S2))
                .font_family(theme::FONT_PROSE)
                .italic()
                .text_size(px(theme::quote()))
                .line_height(px(theme::quote_line()))
                .text_color(theme::text())
                .children(markdown::blocks(&text, &style, state.cwd.as_deref().unwrap_or(std::path::Path::new("")), SharedString::from(format!("request-text-{index}")).into(), state.search_query.as_deref(), window, cx)),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(theme::S2))
                .h(px(24.))
                .child(
                    div()
                        .text_size(px(theme::text_sm()))
                        .text_color(theme::faint())
                        .child(SharedString::from(signature)),
                )
                .when_some(
                    crate::metadata::describe(
                        Some((message.timestamp, message.timestamp_origin)),
                        &message.timing,
                    ),
                    |el, metadata| {
                        el.child(super::metadata_view::MetadataView {
                            group: Some("request"),
                            id: SharedString::from(format!("request-metadata-{index}"))
                                .into(),
                            metadata,
                        })
                    },
                )
                .child(super::copy_button::CopyButton {
                    group: Some("request"),
                    id: SharedString::from(format!("copy-prompt-{index}")).into(),
                    text: copied,
                    label: "Copiar mensagem",
                }),
        )
        .into_any_element()
}

/// A resposta, e — com margem disponível — a atividade do turno ao lado.
// O contexto de render (estado, janela, app) mais o modo da margem passam do
// limite do clippy; agrupar só para isso esconderia de onde vem cada um.
#[allow(clippy::too_many_arguments)]
fn assistant_turn(
    state: &AppState,
    message: &Message,
    index: usize,
    weak: &WeakEntity<AppState>,
    margin_mode: bool,
    window: &mut Window,
    cx: &mut App,
) -> (AnyElement, Vec<AnyElement>) {
    let reply_text = message.text();
    let context_menu_sink = (!reply_text.is_empty()).then(|| {
        let reply_for_menu = reply_text.clone();
        let weak_menu = weak.clone();
        let sink: crate::ui::selectable::ContextMenuSink =
            std::rc::Rc::new(move |position, selected, window, cx| {
                let reply = reply_for_menu.clone();
                weak_menu
                    .update(cx, |state, cx| {
                        state.open_response_context_menu(position, reply, selected, window, cx);
                    })
                    .ok();
            });
        sink
    });
    let style = crate::markdown::MarkdownStyle {
        selection_sink: state.chat_mode.then(|| selection_sink(weak)),
        context_menu_sink,
        ..markdown_style()
    };
    let streaming = message.streaming;
    let duration = message.timing.elapsed_ms.map(crate::metadata::duration);
    let (response_status, response_error) = crate::metadata::assistant_status(
        streaming,
        message.stop_reason.as_deref(),
        message.error.is_some(),
    );

    let reply_for_turn = reply_text.clone();
    let weak_turn = weak.clone();
    let mut column = div()
        .id(SharedString::from(format!("assistant-turn-{index}")))
        .group("turn")
        .w_full()
        .flex()
        .flex_col()
        .gap(px(theme::S3))
        .px(px(theme::CHAT_INSET))
        .pt(px(theme::S4))
        .pb(px(theme::S2))
        .on_mouse_down(MouseButton::Right, move |event: &MouseDownEvent, window, cx| {
            if reply_for_turn.is_empty() {
                return;
            }
            cx.stop_propagation();
            let reply = reply_for_turn.clone();
            weak_turn
                .update(cx, |state, cx| {
                    state.open_response_context_menu(event.position, reply, None, window, cx);
                })
                .ok();
        })
        // Linha discreta: estado só quando importa; horário, duração e cópia
        // aparecem no hover do turno. O modelo já está no topo da página.
        .child(
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(theme::S2))
                .min_h(px(20.))
                .when(streaming || response_error || matches!(message.stop_reason.as_deref(),
                    Some("aborted" | "length" | "toolUse" | "deferred")), |el| {
                    el.child(div().text_size(px(theme::text_xs()))
                        .text_color(if response_error { theme::failure() } else { theme::faint() })
                        .child(response_status))
                })
                .when(streaming, |el| {
                    el.child(crate::ui::pulse("turn-pulse", 6.0, theme::running()))
                })
                .when_some(
                    crate::metadata::describe(
                        Some((message.timestamp, message.timestamp_origin)),
                        &message.timing,
                    ),
                    |el, metadata| {
                        el.child(super::metadata_view::MetadataView {
                            group: Some("turn"),
                            id: SharedString::from(format!("reply-metadata-{index}")).into(),
                            metadata,
                        })
                    },
                )
                .child(div().flex_1())
                .when_some(duration, |el, duration| {
                    el.child(
                        div()
                            .font_family(theme::font_mono())
                            .text_size(px(theme::text_xs()))
                            .text_color(theme::faint())
                            .child(SharedString::from(duration)),
                    )
                })
                .when(!streaming && !message.text().is_empty(), |el| {
                    el.child(super::copy_button::CopyButton {
                        group: Some("turn"),
                        id: SharedString::from(format!("copy-reply-{index}")).into(),
                        text: message.text(),
                        label: "Copiar resposta",
                    })
                }),
        );

    // Percorre os blocos preservando a ordem, mas agrupando ferramentas
    // consecutivas. Com margem, o grupo vira nota na margem; aberto (algum
    // detalhe expandido), também aparece completo na coluna.
    let mut pending: Vec<(usize, ToolRef<'_>)> = Vec::new();
    let mut blocks: Vec<AnyElement> = Vec::new();
    let mut margin: Vec<AnyElement> = Vec::new();

    let flush = |pending: &mut Vec<(usize, ToolRef<'_>)>,
                 blocks: &mut Vec<AnyElement>,
                 margin: &mut Vec<AnyElement>,
                 state: &AppState| {
        if pending.is_empty() {
            return;
        }
        let group: Vec<(usize, ToolRef<'_>)> = std::mem::take(pending);
        if margin_mode {
            margin.push(margin_activity(index, margin.len(), &group, weak));
            if group.iter().any(|(_, tool)| tool.expanded()) {
                blocks.push(activity_group(state, index, &group, weak));
            }
        } else {
            blocks.push(activity_group(state, index, &group, weak));
        }
    };

    for (block_index, block) in message.blocks.iter().enumerate() {
        match block {
            Block::Tool(card) => pending.push((block_index, ToolRef::Tool(card))),
            Block::Bash(card) => pending.push((block_index, ToolRef::Bash(card))),
            Block::Text(text) => {
                flush(&mut pending, &mut blocks, &mut margin, state);
                if text.trim().is_empty() {
                    continue;
                }
                blocks.push(
                    div()
                        .w_full()
                        .flex()
                        .flex_col()
                        .gap(px(theme::S3 + 2.))
                        // A resposta é o maior texto da tela: serifa de leitura.
                        .text_size(px(theme::prose()))
                        .line_height(px(theme::prose_line()))
                        .children(markdown::blocks(text, &style, state.cwd.as_deref().unwrap_or(std::path::Path::new("")), SharedString::from(format!("reply-text-{index}-{block_index}")).into(), state.search_query.as_deref(), window, cx))
                        .into_any_element(),
                );
            }
            Block::Thinking {
                text,
                done,
                expanded,
            } => {
                flush(&mut pending, &mut blocks, &mut margin, state);
                blocks.push(reasoning(index, block_index, text, *done, *expanded, weak));
            }
            Block::Note { label, text, tone } => {
                flush(&mut pending, &mut blocks, &mut margin, state);
                blocks.push(note(label, text, crate::ui::tone_color(*tone)));
            }
        }
    }
    flush(&mut pending, &mut blocks, &mut margin, state);

    if blocks.is_empty() && streaming {
        blocks.push(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(theme::S2))
                .text_size(px(theme::text_sm()))
                .text_color(theme::faint())
                .child(crate::ui::pulse("turn-idle", 6.0, theme::running()))
                .child("pensando")
                .into_any_element(),
        );
    }

    column = column.children(blocks);

    if let Some(error) = &message.error {
        column = column.child(note(
            if message.stop_reason.as_deref() == Some("aborted") {
                "interrupção"
            } else {
                "erro"
            },
            error,
            crate::ui::tone_color(if message.stop_reason.as_deref() == Some("aborted") {
                crate::state::Tone::Warning
            } else {
                crate::state::Tone::Error
            }),
        ));
    }

    (column.into_any_element(), margin)
}

/// A atividade de um grupo de ferramentas como nota de margem: uma linha por
/// chamada, em fonte de máquina. Clicar abre os detalhes na coluna.
fn margin_activity(
    message_index: usize,
    group_index: usize,
    group: &[(usize, ToolRef<'_>)],
    weak: &WeakEntity<AppState>,
) -> AnyElement {
    let elapsed: u64 = group
        .iter()
        .map(|(_, tool)| match tool {
            ToolRef::Tool(card) => card.elapsed_ms.unwrap_or(0),
            ToolRef::Bash(_) => 0,
        })
        .sum();
    let count = group.len();
    let mut heading = format!("{count} {}", if count == 1 { "AÇÃO" } else { "AÇÕES" });
    if elapsed > 0 {
        heading.push_str(&format!(" · {:.1} S", elapsed as f64 / 1000.));
    }
    let mut column = div()
        .id(SharedString::from(format!("margin-activity-{message_index}-{group_index}")))
        .pt(px(theme::S5))
        .flex()
        .flex_col()
        .gap(px(6.))
        .child(
            div()
                .text_size(px(theme::TEXT_MICRO))
                .letter_spacing(px(0.9))
                .text_color(theme::faint())
                .child(SharedString::from(heading)),
        );
    for (block_index, tool) in group {
        let block_index = *block_index;
        let (glyph, color, _) = crate::ui::status_word(tool.status());
        let failed = tool.status() == ToolStatus::Failed;
        match tool {
            ToolRef::Tool(card) => {
                let weak = weak.clone();
                let label = tool_margin_label(card);
                let row = div()
                    .id(SharedString::from(format!("margin-tool-{message_index}-{block_index}")))
                    .flex()
                    .flex_row()
                    .items_start()
                    .gap(px(theme::S2))
                    .rounded(theme::r_small())
                    .cursor_pointer()
                    .hover(|style| style.bg(theme::hover()))
                    .on_click(move |_event: &ClickEvent, _window: &mut Window, cx: &mut App| {
                        weak.update(cx, |state, cx| {
                            state.toggle_tool(message_index, block_index, cx)
                        })
                        .ok();
                    })
                    .child(div().pt(px(3.)).child(icon(glyph, 11., color)))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .font_family(theme::font_mono())
                            .text_size(px(theme::text_xs()))
                            .line_height(px(theme::text_xs_line()))
                            .text_color(if failed { theme::failure() } else { theme::faint() })
                            .child(SharedString::from(label.clone())),
                    )
                    // Sonda de medida: o rótulo colapsado tem uma fração dos
                    // caracteres do comando; inerte sem DISH_TEST_UI_LOG.
                    .test_probe(
                        || format!("margin-tool-{message_index}-{block_index}"),
                        || serde_json::json!({ "chars": label.chars().count() }),
                    );
                column = column.child(row);
            }
            ToolRef::Bash(card) => {
                column = column.child(MarginCommand::new(message_index, block_index, card, glyph, color));
            }
        }
    }
    column.into_any_element()
}

/// Prévia de uma linha para a nota de margem (#239): a primeira linha do
/// comando e quantas linhas ficam no bloco expansível. Comando de uma linha
/// curto volta intacto, para a nota continuar igual à de hoje.
fn command_preview(command: &str) -> (String, usize) {
    let total_lines = command.lines().count();
    let first = command.lines().next().unwrap_or("").trim();
    let capped = first.chars().count() > MARGIN_COMMAND_PREVIEW;
    let mut preview: String = first.chars().take(MARGIN_COMMAND_PREVIEW).collect();
    if capped || total_lines > 1 {
        preview.push_str(" …");
    }
    (preview, total_lines.saturating_sub(1))
}

/// Rótulo de margem para uma chamada de ferramenta: `summary()` devolve o
/// comando inteiro de um bash — na nota ele fica numa linha (#239); o card
/// completo abre na coluna.
fn tool_margin_label(card: &ToolCard) -> String {
    let label = format!("{} {}", card.name, card.summary());
    let mut lines = label.lines();
    match (lines.next(), lines.next()) {
        (Some(first), Some(_)) => format!("{} …", first.trim_end()),
        _ => label,
    }
}

/// Comando na nota de margem: a prévia corta em caracteres e uma linha única
/// tão comprida quanto isso também colapsa. O bloco aberto tem altura
/// limitada — nada despeja a nota de 260px (`theme::MARGIN_WIDTH`).
const MARGIN_COMMAND_PREVIEW: usize = 96;
const MARGIN_COMMAND_LONG_LINE: usize = 240;

/// Comando bash na nota de margem (#239): colapsado numa linha (a primeira,
/// com reticências e a contagem de linhas restantes), abre no lugar o comando
/// completo — com quebra de linha, altura limitada, cópia e seleção. O estado
/// de expansão é da nota (`use_keyed_state`, como no botão de copiar), não do
/// cartão: um `BashCard` não tem identidade própria no protocolo.
#[derive(IntoElement)]
struct MarginCommand {
    id: SharedString,
    command: String,
    /// Primeira linha do comando, cortada; reticências quando corta.
    preview: String,
    /// Linhas além da primeira; 0 num comando de uma linha.
    extra_lines: usize,
    glyph: Icon,
    color: Hsla,
    failed: bool,
}

impl MarginCommand {
    fn new(
        message_index: usize,
        block_index: usize,
        card: &crate::state::BashCard,
        glyph: Icon,
        color: Hsla,
    ) -> Self {
        let (preview, extra_lines) = command_preview(&card.command);
        Self {
            id: SharedString::from(format!("margin-command-{message_index}-{block_index}")),
            command: card.command.clone(),
            preview,
            extra_lines,
            glyph,
            color,
            failed: card.status == ToolStatus::Failed,
        }
    }
}

impl RenderOnce for MarginCommand {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let expandable = self.extra_lines > 0
            || self.command.chars().count() > MARGIN_COMMAND_LONG_LINE;
        let open_state = window.use_keyed_state(
            (self.id.clone().into(), "margin-command-open"),
            cx,
            |_, _| false,
        );
        let open = expandable && *open_state.read(cx);
        // Colapsado: uma linha, reticências quando corta. Sem expansão, o
        // comando inteiro — a nota nunca esconde conteúdo que não volta.
        let label_text = if expandable {
            self.preview.clone()
        } else {
            self.command.clone()
        };

        let mut label = div()
            .flex_1()
            .min_w(px(0.))
            .font_family(theme::font_mono())
            .text_size(px(theme::text_xs()))
            .line_height(px(theme::text_xs_line()))
            .text_color(if self.failed { theme::failure() } else { theme::faint() });
        if expandable {
            label = label.truncate();
        }
        let mut row = div()
            .id(self.id.clone())
            .flex()
            .flex_row()
            .items_start()
            .gap(px(theme::S2))
            .rounded(theme::r_small())
            .child(div().pt(px(3.)).child(icon(self.glyph, 11., self.color)))
            .child(label.child(SharedString::from(label_text)));

        if expandable {
            let hint_state = open_state.clone();
            let keyboard_state = open_state.clone();
            row = row
                .cursor_pointer()
                .hover(|style| style.bg(theme::hover()))
                .focusable()
                .tab_index(0)
                .focus(|style| style.shadow(theme::focus_ring()))
                .on_key_down(move |event: &KeyDownEvent, window: &mut Window, cx: &mut App| {
                    if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                        keyboard_state.update(cx, |open, cx| {
                            *open = !*open;
                            cx.notify();
                        });
                        cx.stop_propagation();
                    } else if event.keystroke.key == "tab" {
                        if event.keystroke.modifiers.shift { window.focus_prev(cx); } else { window.focus_next(cx); }
                        cx.stop_propagation();
                    }
                })
                .on_click(move |_event: &ClickEvent, _window: &mut Window, cx: &mut App| {
                    hint_state.update(cx, |open, cx| {
                        *open = !*open;
                        cx.notify();
                    });
                })
                .test_probe(
                    || self.id.to_string(),
                    || {
                        serde_json::json!({
                            "expanded": open,
                            "truncated": expandable,
                            "lines": self.extra_lines + 1,
                        })
                    },
                );
        }

        let hint = (self.extra_lines > 0 && !open).then(|| format!("+{} linhas", self.extra_lines));
        row = row.when_some(hint, |el, hint| {
            el.child(
                div()
                    .flex_none()
                    .pt(px(3.))
                    .text_size(px(theme::TEXT_MICRO))
                    .text_color(theme::faint())
                    .child(SharedString::from(hint)),
            )
        });

        let mut note = div().flex().flex_col().min_w(px(0.)).child(row);

        if open {
            // Corpo como o do raciocínio: quebra de linha correta, altura
            // limitada com rolagem, seleção e cópia — o conteúdo não se perde.
            note = note.child(super::motion::reveal(
                div()
                    .flex()
                    .flex_col()
                    .items_start()
                    .gap(px(theme::S1))
                    .mt(px(theme::S1))
                    .pl(px(theme::S2))
                    .border_l_1()
                    .border_color(theme::line())
                    .child(
                        div()
                            .id(SharedString::from(format!("{}-body", self.id)))
                            .max_h(px(260.))
                            .overflow_y_scroll()
                            .w_full()
                            .font_family(theme::font_mono())
                            .text_size(px(theme::text_xs()))
                            .line_height(px(theme::text_xs_line()))
                            .text_color(theme::dim())
                            .child(super::selectable::plain(
                                SharedString::from(format!("{}-text", self.id)).into(),
                                &self.command,
                            )),
                    )
                    .child(super::copy_button::CopyButton {
                        group: None,
                        id: SharedString::from(format!("copy-{}", self.id)).into(),
                        text: self.command.clone(),
                        label: "Copiar comando",
                    }),
                ElementId::from(SharedString::from(format!("{}-reveal", self.id))),
            ));
        }
        note
    }
}

// ------------------------------------------------------------------ atividade

/// O que foi chamado dentro de um grupo, sem copiar o card.
enum ToolRef<'a> {
    Tool(&'a ToolCard),
    Bash(&'a crate::state::BashCard),
}

impl<'a> ToolRef<'a> {
    fn status(&self) -> ToolStatus {
        match self {
            ToolRef::Tool(card) => card.status,
            ToolRef::Bash(card) => card.status,
        }
    }

    fn expanded(&self) -> bool {
        match self {
            ToolRef::Tool(card) => card.expanded,
            ToolRef::Bash(_) => false,
        }
    }

    fn name(&self) -> &str {
        match self {
            ToolRef::Tool(card) => &card.name,
            ToolRef::Bash(_) => "bash",
        }
    }
}

/// Verbos por ferramenta, para o resumo do grupo.
fn verb(name: &str) -> &'static str {
    match name {
        "read" | "view" | "open" => "leitura",
        "write" | "create" => "escrita",
        "edit" | "patch" => "edição",
        "bash" | "shell" | "exec" => "comando",
        "grep" | "search" | "glob" | "find" | "ls" | "list" => "busca",
        _ => "chamada",
    }
}

fn plural(verb: &str, count: usize) -> String {
    let word = if count == 1 {
        verb.to_string()
    } else {
        match verb {
            "leitura" => "leituras".into(),
            "escrita" => "escritas".into(),
            "edição" => "edições".into(),
            "comando" => "comandos".into(),
            "busca" => "buscas".into(),
            "chamada" => "chamadas".into(),
            other => other.to_string(),
        }
    };
    format!("{count} {word}")
}

fn tool_icon(name: &str) -> Icon {
    match name {
        "read" | "view" | "open" | "write" | "create" | "edit" | "patch" => Icon::File,
        "bash" | "shell" | "exec" => Icon::Terminal,
        "grep" | "search" | "glob" | "find" => Icon::Search,
        "ls" | "list" => Icon::Folder,
        _ => Icon::Dots,
    }
}

fn group_status(
    failed: usize,
    running: usize,
    pending: usize,
    interrupted: usize,
) -> (Icon, Hsla, Option<String>) {
    if failed > 0 {
        (
            Icon::Alert,
            theme::failure(),
            Some(format!("{failed} falhou")),
        )
    } else if running > 0 {
        (Icon::Activity, theme::running(), Some("rodando".into()))
    } else if pending > 0 {
        (
            Icon::Clock,
            theme::faint(),
            Some(format!("{pending} não iniciada(s)")),
        )
    } else if interrupted > 0 {
        (
            Icon::Stop,
            theme::warn(),
            Some(format!("{interrupted} interrompida(s)")),
        )
    } else {
        (Icon::Check, theme::ok(), None)
    }
}

/// Grupo de atividade: um resumo que abre para as linhas de ferramenta.
fn activity_group(
    state: &AppState,
    message_index: usize,
    group: &[(usize, ToolRef<'_>)],
    weak: &WeakEntity<AppState>,
) -> AnyElement {
    let mut counts: Vec<(&'static str, usize)> = Vec::new();
    let mut elapsed: u64 = 0;
    let mut failed = 0usize;
    let mut running = 0usize;
    let mut pending = 0usize;
    let mut interrupted = 0usize;
    for (_, tool) in group {
        let entry = counts
            .iter_mut()
            .find(|(name, _)| *name == verb(tool.name()));
        match entry {
            Some((_, count)) => *count += 1,
            None => counts.push((verb(tool.name()), 1)),
        }
        match tool {
            ToolRef::Tool(card) => {
                elapsed += card.elapsed_ms.unwrap_or(0);
            }
            ToolRef::Bash(_) => {}
        }
        if matches!(tool, ToolRef::Bash(card) if card.cancelled) {
            interrupted += 1;
        } else {
            match tool.status() {
                ToolStatus::Failed => failed += 1,
                ToolStatus::Running => running += 1,
                ToolStatus::Pending => pending += 1,
                ToolStatus::Ok => {}
            }
        }
    }

    let summary = counts
        .iter()
        .map(|(name, count)| plural(name, *count))
        .collect::<Vec<_>>()
        .join(" · ");

    let any_expanded = group.iter().any(|(_, tool)| tool.expanded());
    let default_open = group
        .iter()
        .any(|(_, tool)| tool.status() == ToolStatus::Running);
    let open = state.activity_open(message_index).unwrap_or(default_open);
    let _ = any_expanded;

    let (glyph, color, extra) = group_status(failed, running, pending, interrupted);

    let mut column = div()
        .flex()
        .flex_col()
        .gap(px(theme::S2))
        .child(
            div()
                .id(SharedString::from(format!("activity-{message_index}")))
                .test_probe(|| format!("activity-{message_index}"), || serde_json::json!({
                    "expanded": open,
                    "tools": group.iter().filter_map(|(_, tool)| match tool {
                        ToolRef::Tool(card) => Some(card.id.as_str()),
                        ToolRef::Bash(_) => None,
                    }).collect::<Vec<_>>(),
                }))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(theme::S2))
                .px(px(theme::S2))
                .py(px(theme::S1))
                .rounded(theme::r_control())
                .cursor_pointer()
                .focusable()
                .tab_index(0)
                .hover(|style| style.bg(theme::hover()).text_color(theme::text()))
                .active(|style| style.opacity(0.8))
                .focus(|style| style.shadow(theme::focus_ring()))
                .on_key_down({
                    let weak = weak.clone();
                    move |event: &KeyDownEvent, window: &mut Window, cx: &mut App| {
                        if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                            weak.update(cx, |state, cx| {
                                state.set_activity(message_index, !open, cx)
                            })
                            .ok();
                            cx.stop_propagation();
                        } else if event.keystroke.key == "tab" {
                            if event.keystroke.modifiers.shift { window.focus_prev(cx); } else { window.focus_next(cx); }
                            cx.stop_propagation();
                        }
                    }
                })
                .on_click({
                    let weak = weak.clone();
                    move |_event: &ClickEvent, _window: &mut Window, cx: &mut App| {
                        weak.update(cx, |state, cx| {
                            state.set_activity(message_index, !open, cx)
                        })
                        .ok();
                    }
                })
                .child(icon(
                    if open {
                        Icon::ChevronDown
                    } else {
                        Icon::ChevronRight
                    },
                    13.,
                    theme::faint(),
                ))
                .child(icon(glyph, 13., color))
                .child(
                    div()
                        .text_size(px(theme::text_sm()))
                        .text_color(theme::dim())
                        .child(SharedString::from(summary)),
                )
                .when_some(extra, |el, extra| {
                    el.child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(theme::S1 + 1.))
                            .child(icon(glyph, 11., color))
                            .child(
                                div()
                                    .text_size(px(theme::text_xs()))
                                    .text_color(color)
                                    .child(SharedString::from(extra)),
                            ),
                    )
                })
                .when(elapsed > 0, |el| {
                    el.child(
                        div()
                            .font_family(theme::font_mono())
                            .text_size(px(theme::text_xs()))
                            .text_color(theme::faint())
                            .child(SharedString::from(format!("{:.1}s", elapsed as f64 / 1000.))),
                    )
                }),
        );

    if open {
        let mut rows = div()
            .flex()
            .flex_col()
            .gap(px(theme::S1))
            .ml(px(theme::S1 + 2.))
            .pl(px(theme::S3))
            .border_l_1()
            .border_color(theme::line());
        for (block_index, tool) in group {
            rows = rows.child(match tool {
                ToolRef::Tool(card) => tool_row(message_index, *block_index, card, weak),
                ToolRef::Bash(card) => command_row(message_index, *block_index, card),
            });
        }
        column = column.child(super::motion::reveal(
            rows,
            ElementId::NamedInteger("activity-rows".into(), message_index as u64),
        ));
    }

    column.into_any_element()
}

/// Copy the actual command, or complete arguments; never the truncated summary.
fn tool_copy_text(args: &serde_json::Value, partial: &str) -> String {
    if let Some(command) = args.get("command").and_then(serde_json::Value::as_str) {
        command.to_owned()
    } else if args.is_null() {
        partial.to_owned()
    } else {
        serde_json::to_string_pretty(args).unwrap_or_else(|_| partial.to_owned())
    }
}

fn tool_row(
    message_index: usize,
    block_index: usize,
    card: &ToolCard,
    weak: &WeakEntity<AppState>,
) -> AnyElement {
    let (glyph, color, label) = crate::ui::status_word(card.status);
    let summary = card.summary();
    let expanded = card.expanded;
    let keyboard_weak = weak.clone();
    let weak = weak.clone();
    let command = card.args.get("command").and_then(serde_json::Value::as_str).map(str::to_owned);
    let complete = tool_copy_text(&card.args, &card.args_text);
    let tooltip = complete.clone();
    let prefix = format!("tool-section-{message_index}-{block_index}");
    let mut sections: Vec<AnyElement> = Vec::new();
    if let Some(command) = command.as_ref() {
        sections.push(section(&prefix, "comando", command));
    }
    if !card.args.is_null() {
        let args =
            serde_json::to_string_pretty(&card.args).unwrap_or_else(|_| card.args_text.clone());
        if !args.is_empty() && args != "{}" {
            sections.push(section(&prefix, "argumentos", &args));
        }
    }
    if !card.output.is_empty() {
        sections.push(section(&prefix, "saída", &card.output));
    }
    if let Some(details) = card
        .details
        .as_ref()
        .map(|details| serde_json::to_string_pretty(details).unwrap_or_default())
        .filter(|text| !text.is_empty() && text != "{}")
    {
        sections.push(section(&prefix, "detalhes", &details));
    }

    let row = div()
        .id(SharedString::from(format!(
            "tool-{message_index}-{block_index}"
        )))
        .test_probe(|| format!("tool-{}", card.id), || serde_json::json!({
            "expanded": expanded,
            "name": card.name,
        }))
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(theme::S2))
        .py(px(theme::S1))
        .pr(px(theme::S2))
        .rounded(theme::r_control())
        .cursor_pointer()
        .focusable().tab_index(0)
        .focus(|s| s.border_1().border_color(theme::accent()))
        .hoverable_tooltip(move |_, cx| {
            cx.new(|_| super::copy_button::TextTooltip(tooltip.clone())).into()
        })
        .on_key_down(move |event, window, cx| match event.keystroke.key.as_str() {
            "enter" | "space" => {
                let _ = keyboard_weak.update(cx, |state, cx| {
                    state.toggle_tool(message_index, block_index, cx)
                });
                cx.stop_propagation();
            }
            "tab" => {
                if event.keystroke.modifiers.shift {
                    window.focus_prev(cx);
                } else {
                    window.focus_next(cx);
                }
                cx.stop_propagation();
            }
            _ => {}
        })
        .hover(|style| style.bg(theme::hover()))
        .on_click(move |_event: &ClickEvent, _window: &mut Window, cx: &mut App| {
            weak.update(cx, |state, cx| {
                state.toggle_tool(message_index, block_index, cx)
            })
            .ok();
        })
        .child(icon(tool_icon(&card.name), 13., theme::faint()))
        .child(
            div()
                .flex_none()
                .font_family(theme::font_mono())
                .text_size(px(theme::mono()))
                .text_color(theme::dim())
                .child(SharedString::from(card.name.clone())),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .truncate()
                .font_family(theme::font_mono())
                .text_size(px(theme::mono()))
                .text_color(theme::faint())
                .child(SharedString::from(summary)),
        )
        .child(super::copy_button::CopyButton {
            group: None,
            id: SharedString::from(format!("copy-tool-{message_index}-{block_index}")).into(),
            text: complete,
            label: if command.is_some() { "Copiar comando" } else { "Copiar argumentos" },
        })
        .when_some(
            crate::metadata::describe(None, &card.timing),
            |el, metadata| {
                el.child(super::metadata_view::MetadataView {
                    group: None,
                    id: tool_metadata_key(card).into(),
                    metadata,
                })
            },
        )
        .when_some(card.elapsed_ms, |el, elapsed| {
            el.child(
                div()
                    .text_size(px(theme::text_xs()))
                    .text_color(theme::faint())
                    .child(crate::metadata::duration(elapsed)),
            )
        })
        .child(icon(glyph, 12., color))
        .child(
            div()
                .text_size(px(theme::text_xs()))
                .text_color(color)
                .child(label),
        );

    div()
        .w_full()
        .flex()
        .flex_col()
        .child(row)
        .when(expanded, |el| {
            el.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(theme::S3))
                    .pb(px(theme::S2))
                    .children(sections),
            )
        })
        .into_any_element()
}

fn command_row(
    message_index: usize,
    block_index: usize,
    card: &crate::state::BashCard,
) -> AnyElement {
    let (glyph, color, label) = if card.cancelled {
        (Icon::Stop, theme::warn(), "interrompido")
    } else if card.exit_code.is_none() && card.status == ToolStatus::Ok {
        (Icon::Clock, theme::faint(), "sem código de saída")
    } else {
        crate::ui::status_word(card.status)
    };
    let status_text = match card.exit_code {
        Some(code) if code != 0 => format!("{label} · saída {code}"),
        Some(_) => label.to_string(),
        None => label.to_string(),
    };

    let tooltip = card.command.clone();
    let prefix = format!("bash-section-{message_index}-{block_index}");
    let mut column = div()
        .group("command")
        .flex()
        .flex_col()
        .child(
            div()
                .id(SharedString::from(format!("bash-command-{message_index}-{block_index}")))
                .hoverable_tooltip(move |_, cx| {
                    cx.new(|_| super::copy_button::TextTooltip(tooltip.clone())).into()
                })
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(theme::S2))
                .py(px(theme::S1))
                .pr(px(theme::S2))
                .child(icon(Icon::Terminal, 13., theme::faint()))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .truncate()
                        .font_family(theme::font_mono())
                        .text_size(px(theme::mono()))
                        .text_color(theme::text())
                        .child(super::selectable::plain(SharedString::from(format!("bash-command-text-{message_index}-{block_index}")).into(), &card.command)),
                )
                .child(super::copy_button::CopyButton {
                    group: Some("command"),
                    id: SharedString::from(format!("copy-bash-command-{message_index}-{block_index}")).into(),
                    text: card.command.clone(),
                    label: "Copiar comando",
                })
                .when_some(
                    crate::metadata::describe(None, &card.timing),
                    |el, metadata| {
                        // A mensagem de bash ocupa um bloco próprio e não é
                        // reconstruída durante o turno; o índice da mensagem
                        // identifica o cartão.
                        el.child(super::metadata_view::MetadataView {
                            group: Some("command"),
                            id: SharedString::from(format!("bash-metadata-{message_index}")).into(),
                            metadata,
                        })
                    },
                )
                .when_some(card.timing.elapsed_ms, |el, elapsed| {
                    el.child(
                        div()
                            .text_size(px(theme::text_xs()))
                            .text_color(theme::faint())
                            .child(crate::metadata::duration(elapsed)),
                    )
                })
                .child(icon(glyph, 12., color))
                .child(
                    div()
                        .text_size(px(theme::text_xs()))
                        .text_color(color)
                        .child(SharedString::from(status_text)),
                ),
        );

    if !card.output.is_empty() {
        column = column.child(section(&prefix, "saída", &card.output));
    }
    column.into_any_element()
}

/// Cartão de comando solto (o `!` do usuário), fora de um turno do assistente.
fn command_card(
    message_index: usize,
    block_index: usize,
    card: &crate::state::BashCard,
    _weak: &WeakEntity<AppState>,
) -> AnyElement {
    div()
        .w_full()
        .px(px(theme::CHAT_INSET))
        .py(px(theme::S3))
        .child(command_row(message_index, block_index, card))
        .into_any_element()
}

// -------------------------------------------------------------------- blocos

fn reasoning(
    message_index: usize,
    block_index: usize,
    text: &str,
    done: bool,
    expanded: bool,
    weak: &WeakEntity<AppState>,
) -> AnyElement {
    let weak = weak.clone();
    let label = if done { "Raciocínio" } else { "Raciocinando" };
    let preview = text
        .lines()
        .last()
        .unwrap_or_default()
        .trim()
        .chars()
        .take(80)
        .collect::<String>();

    let mut column = div().flex().flex_col().gap(px(theme::S2)).w_full().child(
        div()
            .id(SharedString::from(format!(
                "reasoning-{message_index}-{block_index}"
            )))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(theme::S2))
            .px(px(theme::S2))
            .py(px(theme::S1))
            .rounded(theme::r_control())
            .cursor_pointer()
            .focusable()
            .tab_index(0)
            .hover(|style| style.bg(theme::hover()).text_color(theme::text()))
            .active(|style| style.opacity(0.8))
            .focus(|style| style.shadow(theme::focus_ring()))
            .on_key_down({
                let weak = weak.clone();
                move |event: &KeyDownEvent, window: &mut Window, cx: &mut App| {
                    if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                        weak.update(cx, |state, cx| {
                            state.toggle_thinking(message_index, block_index, cx)
                        })
                        .ok();
                        cx.stop_propagation();
                    } else if event.keystroke.key == "tab" {
                        if event.keystroke.modifiers.shift { window.focus_prev(cx); } else { window.focus_next(cx); }
                        cx.stop_propagation();
                    }
                }
            })
            .on_click(move |_event: &ClickEvent, _window: &mut Window, cx: &mut App| {
                weak.update(cx, |state, cx| {
                    state.toggle_thinking(message_index, block_index, cx)
                })
                .ok();
            })
            .child(icon(
                if expanded {
                    Icon::ChevronDown
                } else {
                    Icon::ChevronRight
                },
                13.,
                theme::faint(),
            ))
            .child(
                div()
                    .text_size(px(theme::text_xs()))
                    .text_color(theme::faint())
                    .child(SharedString::from(format!(
                        "{label} · {} caracteres",
                        text.chars().count()
                    ))),
            )
            .child(div().flex_1().min_w(px(0.)))
            .when(!expanded && !preview.is_empty(), |el| {
                el.child(
                    div()
                        .max_w(px(340.))
                        .truncate()
                        .text_size(px(theme::text_xs()))
                        .text_color(theme::faint())
                        .child(SharedString::from(preview)),
                )
            }),
    );

    if expanded {
        column = column.child(super::motion::reveal(
            div()
                .id(SharedString::from(format!(
                    "reasoning-body-{message_index}-{block_index}"
                )))
                .max_h(px(260.))
                .overflow_y_scroll()
                .pl(px(theme::S3))
                .border_l_1()
                .border_color(theme::line())
                .text_size(px(theme::text_sm()))
                .line_height(px(theme::text_sm_line()))
                .text_color(theme::dim())
                .child(SharedString::from(text.to_string())),
            ElementId::NamedInteger(
                "reasoning-enter".into(),
                (message_index as u64) << 20 | block_index as u64,
            ),
        ));
    }
    column.into_any_element()
}

fn section(prefix: &str, label: &str, body: &str) -> AnyElement {
    div()
        .group("section")
        .flex()
        .flex_col()
        .gap(px(theme::S1))
        .pt(px(theme::S1))
        .child(
            div().flex().items_center().justify_between()
                .child(div().text_size(px(theme::text_xs())).text_color(theme::faint())
                    .child(SharedString::from(label.to_string())))
                .child(super::copy_button::CopyButton {
                    group: Some("section"),
                    id: SharedString::from(format!("{prefix}-copy-{label}")).into(),
                    text: body.to_owned(),
                    label: match label {
                        "comando" => "Copiar comando",
                        "argumentos" => "Copiar argumentos",
                        "saída" => "Copiar saída",
                        _ => "Copiar detalhes",
                    },
                }),
        )
        .child(
            div()
                .id(SharedString::from(format!("{prefix}-{label}")))
                .max_h(px(420.))
                .overflow_y_scroll()
                .px(px(theme::S3))
                .py(px(theme::S2))
                .rounded(theme::r_control())
                .bg(theme::inset())
                .border_1()
                .border_color(theme::line_soft())
                .font_family(theme::font_mono())
                .text_size(px(theme::mono()))
                .line_height(px(theme::mono_line()))
                .text_color(theme::dim())
                .child(super::selectable::plain(SharedString::from(format!("{prefix}-text-{label}")).into(), body)),
        )
        .into_any_element()
}

fn note(label: &str, text: &str, color: Hsla) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .gap(px(theme::S1))
        .pl(px(theme::S3))
        .border_l_2()
        .border_color(color)
        .child(
            div()
                .text_size(px(theme::text_xs()))
                .text_color(color)
                .child(SharedString::from(label.to_string())),
        )
        .child(
            div()
                .id(content_id("note", text))
                .max_h(px(300.))
                .overflow_y_scroll()
                .text_size(px(theme::text_sm()))
                .line_height(px(theme::text_sm_line()))
                .text_color(theme::dim())
                .child(SharedString::from(text.to_string())),
        )
        .into_any_element()
}

/// Element id of a tool card's metadata block.
///
/// The transcript rebuilds a streaming assistant message from the authoritative
/// `message_end` payload, and that rebuild drops empty text and redacted
/// reasoning blocks, so a tool card can move to a lower block index while the
/// turn is still arriving. Keying the expanded state by position lost it in the
/// middle of a gesture (#65): the card stayed open but its observed-duration
/// block never came back. The tool call id is stable for the life of the card,
/// so the key is derived from it and never from the position in the list.
fn tool_metadata_key(card: &ToolCard) -> SharedString {
    SharedString::from(format!("tool-metadata-{}", card.id))
}

#[cfg(test)]
mod margin_tests {
    use super::{MarginCommand, MARGIN_COMMAND_PREVIEW, command_preview, tool_margin_label};
    use crate::state::{BashCard, ToolCard, ToolStatus};
    use crate::theme;
    use crate::ui::icons::Icon;
    use gpui::{
        AnyWindowHandle, App, Bounds, Context, KeyDownEvent, Keystroke, Modifiers, MouseButton,
        MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, PlatformInput, Point, Render,
        Window, WindowBounds, WindowOptions, canvas, div, point, prelude::*, px, size,
    };
    use serde_json::json;
    use std::cell::RefCell;
    use std::rc::Rc;

    fn heredoc() -> String {
        "cat <<'EOF'\nprimeira linha do corpo\nsegunda linha do corpo\nEOF".into()
    }

    #[test]
    fn multiline_command_collapses_to_the_first_line_and_counts_the_rest() {
        let (preview, extra_lines) = command_preview(&heredoc());
        // Uma linha só, com a dica de reticências: nada de despejar o heredoc.
        assert_eq!(preview.lines().count(), 1);
        assert_eq!(preview, "cat <<'EOF' …");
        assert_eq!(extra_lines, 3);
    }

    #[test]
    fn short_single_line_command_keeps_its_shape() {
        let (preview, extra_lines) = command_preview("git status --short");
        assert_eq!(preview, "git status --short");
        assert_eq!(extra_lines, 0);
    }

    #[test]
    fn long_first_line_is_capped_with_an_ellipsis() {
        let command = format!("echo {}", "x".repeat(300));
        let (preview, extra_lines) = command_preview(&command);
        assert!(preview.chars().count() <= MARGIN_COMMAND_PREVIEW + 2);
        assert!(preview.ends_with("…"));
        assert_eq!(extra_lines, 0);
    }

    #[test]
    fn tool_label_with_a_multiline_command_becomes_one_line() {
        let mut card = ToolCard::new("call-9".into(), "bash".into());
        card.args = json!({"command": heredoc()});
        let label = tool_margin_label(&card);
        assert_eq!(label.lines().count(), 1);
        assert!(label.starts_with("bash cat <<'EOF'"));
        assert!(label.ends_with("…"));
    }

    #[test]
    fn tool_label_with_a_single_line_command_is_unchanged() {
        let mut card = ToolCard::new("call-10".into(), "read".into());
        card.args = json!({"file_path": "/tmp/exemplo.rs"});
        assert_eq!(tool_margin_label(&card), "read /tmp/exemplo.rs");
    }

    /// Nota de comando na margem, renderizada de verdade: colapsada cabe numa
    /// linha, o clique expande com altura limitada e o Enter volta a colapsar.
    struct MarginHarness {
        command: String,
        measured: Rc<RefCell<Option<Bounds<Pixels>>>>,
    }

    impl Render for MarginHarness {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let card = BashCard {
                command: self.command.clone(),
                output: String::new(),
                exit_code: Some(0),
                cancelled: false,
                truncated: false,
                status: ToolStatus::Ok,
                timing: Default::default(),
            };
            let measured = self.measured.clone();
            div()
                .w(px(260.))
                .flex()
                .flex_col()
                // `relative` ancora o canvas absoluto na caixa da nota: a
                // medida é a altura real do bloco todo.
                .child(
                    div()
                        .w_full()
                        .relative()
                        .child(MarginCommand::new(0, 0, &card, Icon::Terminal, theme::faint()))
                        .child(
                            canvas(
                                move |_, _, _| {},
                                move |bounds, _, _, _| {
                                    *measured.borrow_mut() = Some(bounds);
                                },
                            )
                            .absolute()
                            .inset_0(),
                        ),
                )
                .child(div().h(px(480.)).flex_none())
        }
    }

    fn click(window: &mut Window, cx: &mut App, position: Point<Pixels>) {
        window.dispatch_event(
            PlatformInput::MouseMove(MouseMoveEvent {
                position,
                pressed_button: None,
                modifiers: Modifiers::default(),
            }),
            cx,
        );
        window.dispatch_event(
            PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Left,
                position,
                modifiers: Modifiers::default(),
                click_count: 1,
                first_mouse: true,
            }),
            cx,
        );
        window.dispatch_event(
            PlatformInput::MouseUp(MouseUpEvent {
                button: MouseButton::Left,
                position,
                modifiers: Modifiers::default(),
                click_count: 1,
            }),
            cx,
        );
    }

    #[test]
    fn margin_command_collapses_to_one_line_and_expands_within_bounds() {
        let verified = Rc::new(std::cell::Cell::new(false));
        let verified_flag = verified.clone();
        let line = "linha do heredoc com bastante conteudo para forcar a quebra na margem.\n";
        let command = format!("cat <<'EOF'\n{}EOF", line.repeat(60));
        let measured = Rc::new(RefCell::new(None));
        let harness_measured = measured.clone();

        gpui_platform::headless().run(move |cx| {
            let harness_command = command.clone();
            let window = cx
                .open_window(
                    WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                            point(px(0.), px(0.)),
                            size(px(400.), px(600.)),
                        ))),
                        ..Default::default()
                    },
                    move |_, cx| {
                        cx.new(|_| MarginHarness {
                            command: harness_command,
                            measured: harness_measured,
                        })
                    },
                )
                .unwrap();
            AnyWindowHandle::from(window)
                .update(cx, |_, window, cx| {
                    let _ = window.draw(cx);
                    let collapsed = measured.borrow().expect("margin note never painted");
                    // Colapsado: uma linha de texto, não o despejo do heredoc.
                    assert!(
                        collapsed.size.height <= px(24.),
                        "nota colapsada ocupou {:?} de altura",
                        collapsed.size.height
                    );

                    // O clique em qualquer ponto da linha expande.
                    click(
                        window,
                        cx,
                        point(collapsed.origin.x + px(100.), collapsed.origin.y + px(10.)),
                    );
                    let _ = window.draw(cx);
                    let expanded = measured.borrow().expect("margin note never painted");
                    assert!(
                        expanded.size.height > collapsed.size.height,
                        "o clique não expandiu a nota"
                    );
                    // Altura limitada mesmo com 60+ linhas de comando.
                    assert!(
                        expanded.size.height <= px(360.),
                        "nota expandida ocupou {:?} de altura",
                        expanded.size.height
                    );

                    // O clique deixa a linha focada; Enter volta a colapsar.
                    assert!(window.focused(cx).is_some(), "o clique não focou a linha");
                    window.dispatch_event(
                        PlatformInput::KeyDown(KeyDownEvent {
                            keystroke: Keystroke {
                                key: "enter".into(),
                                ..Default::default()
                            },
                            is_held: false,
                            prefer_character_input: false,
                        }),
                        cx,
                    );
                    let _ = window.draw(cx);
                    let recollapsed = measured.borrow().expect("margin note never painted");
                    assert!(
                        recollapsed.size.height <= px(24.),
                        "Enter não colapsou a nota: {:?}",
                        recollapsed.size.height
                    );
                    verified_flag.set(true);
                })
                .unwrap();
            cx.spawn(async move |cx| {
                cx.update(|cx| cx.quit());
            })
            .detach();
        });
        assert!(verified.get());
    }
}

#[cfg(test)]
mod copy_tests {
    use super::{group_status, tool_copy_text, tool_metadata_key};
    use crate::state::ToolCard;
    use crate::ui::icons::Icon;
    use serde_json::json;

    #[test]
    fn tool_metadata_key_is_stable_across_a_block_reindex() {
        let card = ToolCard::new("call-7".into(), "bash".into());
        assert_eq!(tool_metadata_key(&card).to_string(), "tool-metadata-call-7");
        // O mesmo cartão num índice diferente é o mesmo cartão: a chave não muda.
        let reindexed = card.clone();
        assert_eq!(tool_metadata_key(&card), tool_metadata_key(&reindexed));
        // Chamadas diferentes não compartilham estado expandido.
        let other = ToolCard::new("call-8".into(), "bash".into());
        assert_ne!(tool_metadata_key(&card), tool_metadata_key(&other));
    }

    #[test]
    fn unstarted_or_cancelled_tools_are_not_reported_as_success() {
        assert_eq!(group_status(0, 0, 1, 0).0, Icon::Clock);
        assert_eq!(group_status(0, 0, 0, 1).0, Icon::Stop);
        assert_eq!(group_status(1, 0, 0, 0).0, Icon::Alert);
        assert_eq!(group_status(0, 1, 0, 0).0, Icon::Activity);
        assert_eq!(group_status(0, 0, 0, 0).0, Icon::Check);
    }

    #[test]
    fn copies_exact_multiline_command_not_summary() {
        let command = format!("printf 'ação\\n'\n{}", "echo café\n".repeat(100));
        assert_eq!(tool_copy_text(&json!({"command": command}), "truncated"), command);
    }

    #[test]
    fn preserves_partial_arguments_and_serializes_complete_arguments() {
        let partial = "{\"path\":\"ação";
        assert_eq!(tool_copy_text(&serde_json::Value::Null, partial), partial);
        let args = json!({"path": "ação.rs", "limit": 5});
        let copied = tool_copy_text(&args, "");
        assert_eq!(serde_json::from_str::<serde_json::Value>(&copied).unwrap(), args);
    }
}
