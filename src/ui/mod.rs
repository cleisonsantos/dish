//! The window: a title bar, the conversation, the composer, a details rail, and
//! the overlays that float above them.
//!
//! The vocabulary here is deliberately small: hairlines, one accent, micro
//! labels, and monospace for anything a machine produced.

use gpui::prelude::*;
use gpui::*;

use crate::editor::SendPrompt;
use crate::markdown::MarkdownStyle;
use crate::state::AppState;
use crate::theme;
use crate::ui::icons::{Icon, icon};
use crate::ui::test_probe::TestProbe;

pub mod composer;
pub mod context_menu;
pub mod motion;
pub mod icons;
pub mod inspector;
pub mod metadata_view;
pub mod test_probe;
pub mod overlays;
pub mod transcript;
pub mod selectable;
pub mod copy_button;
pub mod window_frame;
mod git_context_view;

actions!(
    dish_ui,
    [Dismiss, ModalSubmit, ToggleSidebar, NewSession, MenuUp, MenuDown, MenuAccept, PreviousFocus, CycleEffort, ToggleHelp, OpenModels, CloseWindow, ModelUp, ModelDown, ModelAccept, ModalUp, ModalDown, ToggleComposer, DuplicateLineDown, DuplicateLineUp, FindInComposer, NextComposerMatch, PreviousComposerMatch]
);

impl Render for AppState {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // O retorno do thread de ingestão pode chegar entre quadros, sem que a
        // tarefa de primeiro plano tenha sido escalonada ainda. O quadro é o
        // que o usuário vê, então ele também consome o resultado (#198).
        self.drain_ingest(cx);
        if self.visible && self.composer_focus_pending && self.modal.is_none() {
            self.composer_focus_pending = false;
            let focus = self.editor.read(cx).focus_handle.clone();
            focus.focus(window, cx);
        }
        if self.visible && self.model_menu && self.model_search_focus_pending {
            self.model_search_focus_pending = false;
            let focus = self.model_search.read(cx).focus_handle.clone();
            focus.focus(window, cx);
        }

        // Numa janela larga o inspetor abre sozinho; numa estreita fica fechado.
        // Depois disso a escolha é do usuário.
        let viewport = f32::from(window.bounds().size.width);
        if !self.inspector_initialized {
            self.inspector_initialized = true;
            // Editorial: a conversa começa sozinha; Detalhes abre sob demanda.
            self.sidebar = false;
        }
        let narrow = inspector::uses_overlay(viewport);

        let (slash, slash_index) = self.slash_state(cx);
        let expanded = self.composer_expanded;
        let mut main_column = div()
            .group("conversation-drop")
            .on_drop(cx.listener(|state, paths: &ExternalPaths, window, cx| {
                state.attach_paths(paths.paths().to_vec(), cx);
                let focus = state.editor.read(cx).focus_handle.clone();
                focus.focus(window, cx);
            }))
            .flex_1()
            .min_w(px(0.))
            .min_h(px(0.))
            .flex()
            .flex_col()
            .child(conversation_header(self, cx));
        if self.chat_mode && self.chat_history_open {
            main_column = main_column.child(chat_history_panel(self, cx));
        }
        // Sessão vazia: o composer sobe para o centro, entre a pergunta e as
        // sugestões. Com mensagens, a página de leitura assume.
        let welcome = !expanded && self.messages.is_empty() && !self.is_loading_session();
        if welcome {
            main_column = main_column
                .child(div().flex_1().min_h(px(theme::S5)))
                .child(reading_column(transcript::welcome_heading(self), false));
        } else if !expanded {
            main_column = main_column.child(transcript::transcript(self, cx));
        }

        // Com margem, a coluna e a margem centram juntas: o composer acompanha
        // a coluna, não o centro da janela.
        let margin = marginalia(self, window) && !welcome;
        if let Some(banner) = self.banner.clone() {
            main_column = main_column.child(reading_column(banner_element(self, &banner, cx), margin));
        }
        main_column = main_column
            .child(
                reading_column(composer::composer(self, &slash, slash_index, window, cx), margin)
                    .when(expanded, |el| el.flex_1().min_h(px(0.))),
            )
            .when(welcome, |el| {
                let weak = cx.entity().downgrade();
                el.child(reading_column(transcript::welcome_suggestions(&weak), false))
                    .child(div().flex_1().min_h(px(theme::S5)))
            });
        // O rodapé de git descreve um projeto; no modo chat não há um.
        if !self.chat_mode {
            main_column =
                main_column.child(reading_column(git_context_view::footer(&self.git_context), margin));
        }

        let mut root = div()
            .id("dish-root")
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .rounded(theme::r_surface_inner())
            .bg(theme::bg())
            .text_color(theme::text())
            .font_family(theme::font_ui())
            .text_size(px(theme::ui_text()))
            .line_height(theme::body_line_height());
        root = root
            .on_action(cx.listener(|state, _: &SendPrompt, _window, cx| state.submit(cx)))
            .on_action(cx.listener(|state, _: &ToggleHelp, _, cx| {
                if state.modal.is_some() { return; }
                state.help_open = !state.help_open;
                if state.help_open {
                    state.help_focus_pending = true;
                } else {
                    state.help_search.update(cx, |editor, cx| editor.clear(cx));
                }
                cx.notify();
            }))
            .on_action(cx.listener(|state, _: &OpenModels, window, cx| {
                if state.modal.is_some() { return; }
                if state.model_menu {
                    state.model_menu = false;
                    let focus = state.editor.read(cx).focus_handle.clone();
                    focus.focus(window, cx);
                } else {
                    state.open_model_menu(cx);
                }
                cx.notify();
            }))
            .on_action(cx.listener(|state, _: &CycleEffort, _window, cx| {
                state.cycle_effort(cx);
            }))
            .on_action(cx.listener(|state, _: &NewSession, _window, cx| {
                state.new_session();
                cx.notify();
            }))
            .on_action(cx.listener(|state, _: &ToggleSidebar, _window, cx| {
                state.sidebar = !state.sidebar;
                cx.notify();
            }))
            .on_action(cx.listener(|state, _: &ModalSubmit, _window, cx| {
                overlays::submit_modal(state, cx);
            }))
            // Nos diálogos de seleção as setas andam pelo destaque; nos demais,
            // continuam movendo o caret do editor.
            .on_action(cx.listener(|state, _: &ModalUp, window, cx| {
                if state.modal_select_open() {
                    state.modal_move(-1, cx);
                } else {
                    state
                        .modal_editor
                        .update(cx, |editor, cx| editor.up(&crate::editor::Up, window, cx));
                }
            }))
            .on_action(cx.listener(|state, _: &ModalDown, window, cx| {
                if state.modal_select_open() {
                    state.modal_move(1, cx);
                } else {
                    state
                        .modal_editor
                        .update(cx, |editor, cx| editor.down(&crate::editor::Down, window, cx));
                }
            }))
            .on_action(
                cx.listener(|state, _: &MenuUp, window, cx| state.menu_move(-1, window, cx)),
            )
            .on_action(
                cx.listener(|state, _: &MenuDown, window, cx| state.menu_move(1, window, cx)),
            )
            .on_action(cx.listener(|state, _: &MenuAccept, window, cx| {
                // Com o menu `/` aberto, Tab completa; sem ele, anda com o foco.
                if !state.slash_state(cx).0.is_empty() {
                    state.menu_accept(false, cx);
                } else if state.focus_can_move() {
                    window.focus_next(cx);
                }
            }))
            .on_action(cx.listener(|state, _: &PreviousFocus, window, cx| {
                if state.focus_can_move() {
                    window.focus_prev(cx);
                }
            }))
            // O seletor de modelos responde às mesmas teclas, com estado próprio.
            .on_action(cx.listener(|state, _: &ModelUp, _, cx| state.model_move(-1, cx)))
            .on_action(cx.listener(|state, _: &ModelDown, _, cx| state.model_move(1, cx)))
            .on_action(cx.listener(|state, _: &ModelAccept, window, cx| {
                state.model_accept(window, cx)
            }))
            .on_action(cx.listener(|state, _: &crate::editor::Paste, window, cx| {
                state.paste(window, cx)
            }))
            .on_action(
                cx.listener(|state, _: &crate::editor::CopySelection, window, cx| {
                    state.copy_selection(window, cx)
                }),
            )
            .on_action(
                cx.listener(|state, _: &crate::editor::CutSelection, window, cx| {
                    state.cut_selection(window, cx)
                }),
            )
            .on_action(cx.listener(|state, _: &ToggleComposer, window, cx| {
                if state.modal.is_some() {
                    return;
                }
                state.composer_expanded = !state.composer_expanded;
                let focus = state.editor.read(cx).focus_handle.clone();
                focus.focus(window, cx);
                cx.notify();
            }))
            .on_action(cx.listener(|state, _: &Dismiss, window, cx| {
                if state.context_menu.is_some() {
                    state.dismiss_context_menu(window, cx);
                    cx.stop_propagation();
                    return;
                }
                if state.modal.is_some() {
                    state.respond_modal(crate::state::ModalAnswer::Cancelled, cx);
                } else if state.help_open {
                    state.help_open = false;
                    state.help_search.update(cx, |editor, cx| editor.clear(cx));
                    let focus = state.editor.read(cx).focus_handle.clone();
                    focus.focus(window, cx);
                    cx.notify();
                } else if state.effort_menu {
                    state.effort_menu = false;
                    let focus = state.editor.read(cx).focus_handle.clone();
                    focus.focus(window, cx);
                    cx.notify();
                } else if state.model_menu {
                    state.model_menu = false;
                    let focus = state.editor.read(cx).focus_handle.clone();
                    focus.focus(window, cx);
                    cx.notify();
                } else if !state.slash_state(cx).0.is_empty() {
                    state.dismiss_slash(cx);
                } else if state.composer_expanded {
                    // Sair do expandido não descarta texto nem envia nada.
                    state.composer_expanded = false;
                    cx.notify();
                } else if state.streaming {
                    state.abort(cx);
                } else if state.banner.is_some() {
                    // Aviso sem ação pendente: Esc dispensa, como o botão ×.
                    state.banner = None;
                    cx.notify();
                }
                // Modal, help e menus têm prioridade; depois deles o Esc global
                // também encerra a busca de conteúdo, onde quer que esteja o foco.
                window.dispatch_action(Box::new(crate::workspace::ExitSearch), cx);
            }))
            .on_scroll_wheel(cx.listener(|state, _, window, cx| {
                state.dismiss_context_menu(window, cx);
            }))
            // Clicar fora fecha o seletor de modelo; o painel e o próprio botão
            // seguram o evento para não fechar por engano.
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|state, _: &MouseDownEvent, window, cx| {
                    if state.model_menu {
                        state.model_menu = false;
                        let focus = state.editor.read(cx).focus_handle.clone();
                        focus.focus(window, cx);
                        cx.notify();
                    }
                }),
            )
            .child(main_column);

        if self.sidebar {
            // No modo chat não há inspetor: nada a mostrar ao lado da conversa.
            if !self.chat_mode {
                root = if narrow {
                    root.child(inspector::overlay(self, cx))
                } else {
                    root.flex()
                        .flex_row()
                        .child(inspector::inspector(self, cx))
                };
            }
        }

        if self.context_menu.is_some() {
            if !self.visible
                || self.workspace_overlay_open
                || self.modal.is_some()
                || self.help_open
                || self.model_menu
                || self.effort_menu
            {
                self.dismiss_context_menu(window, cx);
            } else {
                if !self.context_menu_focus.is_focused(window) {
                    self.context_menu_focus.focus(window, cx);
                }
                if let Some(menu) = conversation_context_menu(self, window, cx) {
                    root = root.child(menu);
                }
            }
        }

        root.children(overlays::toasts(self, cx))
            .children(overlays::modal(self, window, cx))
    }
}

fn conversation_context_menu(
    state: &AppState,
    window: &mut Window,
    cx: &mut Context<AppState>,
) -> Option<AnyElement> {
    let menu = state.context_menu.as_ref()?;
    let anchor = menu.anchor;
    let selected = menu.selected;
    let kind_name = match &menu.kind {
        crate::state::ContextMenuKind::Composer => "composer",
        crate::state::ContextMenuKind::Response { .. } => "response",
    };
    let items = state.context_menu_items(&menu.kind, cx);
    let probe_actions: Vec<&'static str> = items.iter().map(|item| item.id).collect();
    let probe_enabled: Vec<bool> = items.iter().map(|item| item.enabled).collect();
    let mut card = context_menu::menu_card(
        "context-menu",
        move || {
            serde_json::json!({
                "kind": kind_name,
                "selected": selected,
                "actions": probe_actions,
                "enabled": probe_enabled,
                "anchor": [f32::from(anchor.x), f32::from(anchor.y)],
            })
        },
        &state.context_menu_focus,
        context_menu::CONTEXT_MENU_WIDTH,
        window,
    )
    .on_mouse_down_out(cx.listener(|state, event: &MouseDownEvent, window, cx| {
        state.dismiss_context_menu(window, cx);
        if event.button == MouseButton::Right {
            cx.stop_propagation();
        }
    }))
    .on_action(cx.listener(|state, _: &Dismiss, window, cx| {
        state.dismiss_context_menu(window, cx);
        cx.stop_propagation();
    }))
    .on_key_down(cx.listener(|state, event: &KeyDownEvent, window, cx| {
        match event.keystroke.key.as_str() {
            "up" => state.move_context_menu(-1, cx),
            "down" => state.move_context_menu(1, cx),
            "tab" => state.move_context_menu(
                if event.keystroke.modifiers.shift { -1 } else { 1 },
                cx,
            ),
            "enter" | "space" => {
                if let Some(index) = state.context_menu.as_ref().map(|menu| menu.selected) {
                    state.execute_context_menu(index, window, cx);
                }
            }
            "escape" => state.dismiss_context_menu(window, cx),
            _ => {}
        }
        cx.stop_propagation();
    }));
    for (index, item) in items.iter().enumerate() {
        card = card.child(context_menu::menu_row(
            "context-menu-item",
            item,
            selected == index,
            cx.listener(move |state, _: &ClickEvent, window, cx| {
                state.execute_context_menu(index, window, cx);
            }),
        ));
    }
    Some(context_menu::anchored_layer(
        anchor,
        Anchor::TopLeft,
        window,
        card,
    ))
}

// -------------------------------------------------------- cabeçalho da conversa

/// Toggle "Desenvolver | Chat": dois segmentos no estilo de um seletor
/// segmentado. O estado vem de `chat_mode`, ligado pelo workspace a cada
/// quadro; o clique só publica o pedido e volta.
fn mode_switch(state: &AppState, cx: &Context<AppState>) -> gpui::Stateful<Div> {
    let segment = |id: &'static str,
                   label: &'static str,
                   active: bool,
                   mode: crate::preferences::WorkspaceMode| {
        div()
            .id(id)
            .flex_none()
            .px(px(theme::S2))
            .py(px(2.))
            .rounded(theme::r_small())
            .border_1()
            .border_color(if active {
                theme::line()
            } else {
                gpui::transparent_black()
            })
            .text_size(px(theme::text_xs()))
            .truncate()
            .test_probe(move || id.into(), move || serde_json::json!({"active": active}))
            .when(active, |el| {
                el.bg(theme::surface_2())
                    .text_color(theme::text())
                    .font_weight(FontWeight::MEDIUM)
            })
            .when(!active, |el| {
                el.cursor_pointer()
                    .text_color(theme::faint())
                    .hover(|style| style.bg(theme::hover()).text_color(theme::text()))
            })
            .on_click(cx.listener(move |state, _: &ClickEvent, _window, cx| {
                state.mode_request = Some(mode);
                cx.notify();
            }))
            .child(SharedString::from(label.to_owned()))
    };

    div()
        .id("mode-switch")
        .flex()
        .flex_row()
        .items_center()
        .flex_none()
        .gap(px(2.))
        .p(px(2.))
        .rounded(theme::r_control())
        .bg(theme::inset())
        .test_probe(
            || "mode-switch".into(),
            move || {
                serde_json::json!({
                    "mode": if state.chat_mode { "chat" } else { "develop" }
                })
            },
        )
        .child(segment(
            "mode-develop",
            "Desenvolver",
            !state.chat_mode,
            crate::preferences::WorkspaceMode::Develop,
        ))
        .child(segment(
            "mode-chat",
            "Chat",
            state.chat_mode,
            crate::preferences::WorkspaceMode::Chat,
        ))
}

/// Lista própria das conversas de chat salvas, sob o cabeçalho. O workspace
/// alimenta `chat_history` a cada quadro; o clique só publica o pedido de
/// abertura, como o toggle de modo.
fn chat_history_panel(state: &AppState, cx: &Context<AppState>) -> gpui::Stateful<Div> {
    let mut rows = Vec::new();
    for (index, entry) in state.chat_history.iter().enumerate() {
        let path = entry.path.clone();
        let probe_path = entry.path.clone();
        let probe_cwd = entry.cwd.clone();
        let probe_title = entry.title.clone();
        let active = entry.active;
        rows.push(
            div()
                .id(SharedString::from(format!("chat-history-item-{index}")))
                .flex_none()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(theme::S2))
                .px(px(theme::S4))
                .py(px(theme::S1 + 2.))
                .cursor_pointer()
                .hover(|style| style.bg(theme::hover()))
                .when(active, |el| el.bg(theme::surface_2()))
                .test_probe(
                    move || format!("chat-history-item-{index}"),
                    move || {
                        serde_json::json!({
                            "title": probe_title,
                            "path": probe_path,
                            "cwd": probe_cwd,
                            "active": active,
                        })
                    },
                )
                .on_click(cx.listener(move |state, _: &ClickEvent, _window, cx| {
                    state.chat_request = Some(crate::state::ChatRequest::Open(path.clone()));
                    state.chat_history_open = false;
                    cx.notify();
                }))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .truncate()
                        .text_size(px(theme::text_sm()))
                        .text_color(theme::dim())
                        .child(SharedString::from(entry.title.clone())),
                )
                .child(
                    div()
                        .flex_none()
                        .text_size(px(theme::text_xs()))
                        .text_color(theme::faint())
                        .child(SharedString::from(if active {
                            "atual".to_string()
                        } else {
                            crate::rpc::folder_label(&entry.cwd)
                        })),
                ),
        );
    }
    let titles: Vec<String> = state.chat_history.iter().map(|e| e.title.clone()).collect();
    let paths: Vec<std::path::PathBuf> =
        state.chat_history.iter().map(|e| e.path.clone()).collect();
    let cwds: Vec<std::path::PathBuf> = state.chat_history.iter().map(|e| e.cwd.clone()).collect();
    div()
        .id("chat-history-panel")
        .w_full()
        .flex_none()
        .border_b_1()
        .border_color(theme::line_soft())
        .bg(theme::surface())
        .test_probe(
            || "chat-history".into(),
            move || serde_json::json!({"titles": titles, "paths": paths, "cwds": cwds}),
        )
        .child(
            div()
                .px(px(theme::S4))
                .pt(px(theme::S2))
                .pb(px(theme::S1))
                .text_size(px(theme::text_xs()))
                .text_color(theme::faint())
                .child(SharedString::from("CONVERSAS DE CHAT".to_string())),
        )
        .child(
            div()
                .id("chat-history-scroll")
                .flex()
                .flex_col()
                .max_h(px(240.))
                .overflow_y_scroll()
                .track_scroll(&state.chat_history_scroll)
                .pb(px(theme::S2))
                .when(state.chat_history.is_empty(), |el| {
                    el.child(
                        div()
                            .px(px(theme::S4))
                            .py(px(theme::S2))
                            .text_size(px(theme::text_sm()))
                            .text_color(theme::faint())
                            .child(SharedString::from(
                                "Nenhuma conversa de chat salva ainda.".to_string(),
                            )),
                    )
                })
                .children(rows),
        )
}

/// Título, projeto e estado num único ponto. Modelo e esforço ficam no
/// compositor; as métricas ficam no inspetor.
fn conversation_header(state: &AppState, cx: &Context<AppState>) -> Div {
    let (glyph, color, label) = conversation_state(state);
    let loading = state.is_loading_session();
    let busy = state.streaming || state.is_busy();
    // No modo chat não existe projeto: o rótulo é o modo, não uma pasta.
    let folder = if state.chat_mode {
        "Chat".to_string()
    } else {
        state.title_override.clone().unwrap_or_else(|| state.folder_label())
    };
    // Chip de pasta (#322): sem pasta, é o convite para escolher; com pasta,
    // é a troca. No modo chat não há projeto a escolher.
    let folder_chip = !state.chat_mode;
    let folder_chip_label = folder.clone();
    let folder_chip_path = state.cwd.clone();

    div()
        .w_full()
        .min_w(px(0.))
        .flex_none()
        .h(px(theme::HEADER_HEIGHT))
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(theme::S3))
        .pl(px(theme::S5))
        .pr(px(theme::S4))
        // Hairline: o transcript rola por baixo e não aparece "fatiado".
        .border_b_1()
        .border_color(theme::line_soft())
        // Uma linha de contexto: pasta / título. O título grande vive na página.
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(theme::S2))
                .min_w(px(0.))
                .flex_1()
                .text_size(px(theme::ui_text()))
                .when(folder_chip, |el| {
                    let tooltip = match &folder_chip_path {
                        Some(path) => format!("Trocar a pasta desta sessão…\n{}", path.display()),
                        None => "Escolher a pasta desta sessão…".to_string(),
                    };
                    let probe_label = folder_chip_label.clone();
                    let probe_path = folder_chip_path.clone();
                    el.child(
                        div()
                            .id("session-folder-chip")
                            .test_probe(
                                || "session-folder-chip".into(),
                                move || {
                                    serde_json::json!({"folder": probe_path, "label": probe_label})
                                },
                            )
                            .flex_none()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(theme::S1))
                            .px(px(theme::S1))
                            .py(px(2.))
                            .rounded(theme::r_control())
                            .text_color(theme::faint())
                            .cursor_pointer()
                            .hover(|s| s.bg(theme::hover()).text_color(theme::dim()))
                            .tooltip(move |_, cx| {
                                cx.new(|_| crate::ui::copy_button::TextTooltip(tooltip.clone())).into()
                            })
                            .on_click(cx.listener(|state, event: &ClickEvent, _window, cx| {
                                let origin = match event {
                                    ClickEvent::Mouse(event) => event.up.position,
                                    ClickEvent::Touch(event) => event.position,
                                    ClickEvent::Keyboard(_) => Point::default(),
                                };
                                state.folder_menu_request = Some(Bounds {
                                    origin,
                                    size: gpui::size(px(0.), px(0.)),
                                });
                                cx.notify();
                            }))
                            .child(icon(Icon::Folder, 12., theme::faint()))
                            .child(SharedString::from(folder.clone())),
                    )
                })
                .when(!folder_chip, |el| {
                    el.child(div().flex_none().text_color(theme::faint()).child(SharedString::from(folder.clone())))
                })
                .child(div().flex_none().text_color(theme::faint()).child("/"))
                .child(
                    div()
                        .min_w(px(0.))
                        .truncate()
                        .text_color(theme::dim())
                        .child(SharedString::from(state.display_title())),
                ),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(theme::S2))
                .flex_none()
                .when(state.chat_mode, |el| {
                    let button = |id: &'static str, label: &'static str, active: bool| {
                        div()
                            .id(id)
                            .flex_none()
                            .px(px(theme::S2))
                            .py(px(3.))
                            .rounded(theme::r_small())
                            .border_1()
                            .border_color(theme::line_soft())
                            .text_size(px(theme::text_xs()))
                            .truncate()
                            .cursor_pointer()
                            .hover(|style| style.bg(theme::hover()).text_color(theme::text()))
                            .test_probe(
                                move || id.into(),
                                move || {
                                    if id == "chat-history-toggle" {
                                        serde_json::json!({"open": active})
                                    } else {
                                        serde_json::json!({})
                                    }
                                },
                            )
                            .when(active, |el| el.bg(theme::surface_2()).text_color(theme::text()))
                            .when(!active, |el| el.text_color(theme::faint()))
                            .on_click(cx.listener(move |state, _: &ClickEvent, _window, cx| {
                                if id == "chat-history-toggle" {
                                    state.chat_history_open = !state.chat_history_open;
                                } else {
                                    state.chat_request = Some(crate::state::ChatRequest::New);
                                    state.chat_history_open = false;
                                }
                                cx.notify();
                            }))
                            .child(SharedString::from(label.to_owned()))
                    };
                    el.child(button("chat-new-conversation", "Nova conversa", false))
                        .child(button("chat-history-toggle", "Histórico", state.chat_history_open))
                })
                .child(mode_switch(state, cx))
                .child(
                    // One status, sourced from Pi. Motion only while busy or loading.
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(theme::S1 + 2.))
                        .px(px(theme::S2))
                        .py(px(theme::S1))
                        .rounded(theme::r_control())
                        .border_1()
                        .border_color(gpui::transparent_black())
                        .when(loading, |el| {
                            el.bg(theme::wash(color, 0.12))
                                .border_color(theme::wash(color, 0.35))
                                .child(icons::spinner("header-loading", 13., color))
                        })
                        .when(!loading && busy, |el| {
                            el.bg(theme::wash(color, 0.12))
                                .border_color(theme::wash(color, 0.35))
                                .child(pulse("header-live", 6., color))
                        })
                        .when(!loading && !busy, |el| {
                            el.child(icon(glyph, 13., color))
                        })
                        .child(
                            div()
                                .max_w(px(124.))
                                .truncate()
                                .text_size(px(theme::text_sm()))
                                .text_color(if state.streaming || loading {
                                    color
                                } else {
                                    theme::dim()
                                })
                                .child(SharedString::from(label)),
                        ),
                )
                .when(!state.chat_mode, |el| {
                    el.child(
                        div()
                            .id("toggle-details")
                            .size(px(28.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(9.))
                            .border_1()
                            .border_color(if state.sidebar {
                                theme::line_strong()
                            } else {
                                theme::line()
                            })
                            .tooltip(|_, cx| {
                                cx.new(|_| crate::ui::copy_button::TextTooltip("Detalhes da sessão".into())).into()
                            })
                            .when(state.sidebar, |el| el.bg(theme::surface_2()))
                            .cursor_pointer()
                            .focusable()
                            .tab_index(0)
                            .hover(|style| style.bg(theme::hover()))
                            .active(|style| style.opacity(0.8))
                            .focus(|style| style.shadow(theme::focus_ring()))
                            .on_key_down(cx.listener(|state, event: &KeyDownEvent, window, cx| {
                                if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                                    state.sidebar = !state.sidebar;
                                    cx.notify();
                                    cx.stop_propagation();
                                } else if event.keystroke.key == "tab" {
                                    if event.keystroke.modifiers.shift { window.focus_prev(cx); } else { window.focus_next(cx); }
                                    cx.stop_propagation();
                                }
                            }))
                            .on_click(cx.listener(|state, _: &ClickEvent, _window, cx| {
                                state.sidebar = !state.sidebar;
                                cx.notify();
                            }))
                            .child(icon(Icon::Panel, 15., theme::dim())),
                    )
                }),
        )
}

/// Superfície da conversa exibida imediatamente ao clicar numa sessão salva,
/// enquanto o processo do Pi está sendo iniciado em background.
pub fn opening_session_view(cwd: &std::path::Path, title: Option<&str>) -> Stateful<Div> {
    let header_title = title
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .unwrap_or("Carregando sessão…");
    let folder = crate::rpc::folder_label(cwd);
    let color = theme::accent();

    div()
        .id("dish-root-opening")
        .relative()
        .size_full()
        .flex()
        .flex_col()
        .overflow_hidden()
        .rounded(theme::r_surface_inner())
        .bg(theme::bg())
        .text_color(theme::text())
        .font_family(theme::font_ui())
        .text_size(px(theme::ui_text()))
        .line_height(theme::body_line_height())
        .child(
            div()
                .w_full()
                .min_w(px(0.))
                .flex_none()
                .min_h(px(theme::HEADER_HEIGHT))
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(theme::S3))
                .px(px(theme::CHAT_INSET))
                .py(px(theme::S3))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(theme::S1))
                        .min_w(px(0.))
                        .flex_1()
                        .child(
                            div()
                                .truncate()
                                .text_size(px(theme::title()))
                                .line_height(px(theme::title_line()))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme::text())
                                .child(SharedString::from(header_title.to_string())),
                        )
                        .child(
                            div()
                                .min_w(px(0.))
                                .truncate()
                                .font_family(theme::font_mono())
                                .text_size(px(theme::text_xs()))
                                .text_color(theme::faint())
                                .child(SharedString::from(folder)),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(theme::S1 + 2.))
                        .px(px(theme::S2))
                        .py(px(theme::S1 + 3.))
                        .rounded(theme::r_control())
                        .border_1()
                        .bg(theme::wash(color, 0.12))
                        .border_color(theme::wash(color, 0.35))
                        .child(icons::spinner("header-opening", 13., color))
                        .child(
                            div()
                                .text_size(px(theme::text_sm()))
                                .text_color(color)
                                .child("carregando…"),
                        ),
                ),
        )
        .child(transcript::loading_state(title))
}

/// Barra de título separada do conteúdo, apenas onde não há moldura nativa.
///
/// O prato fica à esquerda, fora da área de arrasto: o clique alterna a
/// navegação e nunca vira pedido de arrasto. No modo chat não há navegação, e
/// o prato some — a área de arrasto continua no lugar. Os controles de janela
/// seguem isolados à direita.
pub(crate) fn client_titlebar(
    window: &Window,
    navigator_open: bool,
    chat_mode: bool,
    on_toggle: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    on_key: impl Fn(&KeyDownEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let mut bar = div()
        .id("window-titlebar")
        .flex()
        .flex_none()
        .items_center()
        .gap(px(theme::S2))
        .px(px(theme::S3))
        .py(px(theme::S1))
        .border_b_1()
        .border_color(theme::line_soft());
    if !chat_mode {
        bar = bar.child(
            div()
                .id("titlebar-plate")
                .test_probe(
                    || "titlebar-plate".into(),
                    move || serde_json::json!({"open": navigator_open}),
                )
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .size(px(26.))
                .rounded(theme::r_control())
                .cursor_pointer()
                .focusable()
                .tab_index(0)
                .when(navigator_open, |el| el.bg(theme::hover()))
                .hover(|style| style.bg(theme::hover()))
                .focus(|style| style.shadow(theme::focus_ring()))
                .tooltip(|_, cx| {
                    cx.new(|_| {
                        crate::ui::copy_button::TextTooltip("Sessões (Ctrl+Shift+B)".into())
                    })
                    .into()
                })
                .on_click(on_toggle)
                .on_key_down(move |event: &KeyDownEvent, window, cx| {
                    if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                        on_key(event, window, cx);
                        cx.stop_propagation();
                    }
                })
                .child(icon(
                    Icon::Mark,
                    22.,
                    if navigator_open {
                        theme::accent()
                    } else {
                        theme::dim()
                    },
                )),
        );
    }
    bar.child(
        div()
            .id("window-titlebar-drag")
            .flex_1()
            .h(px(24.))
            .cursor(CursorStyle::Arrow)
            // O Windows trata esta área como HTCAPTION: arrastar,
            // duplo-clique para maximizar/restaurar e menu do sistema vêm
            // do SO. No Linux o compositor precisa do pedido explícito.
            .window_control_area(WindowControlArea::Drag)
            .when(!cfg!(target_os = "windows"), |el| {
                el.on_mouse_down(MouseButton::Left, |_event, window, _cx| {
                    window.start_window_move();
                })
            }),
    )
    .child(window_controls(window))
}

/// Minimizar, maximizar/restaurar e fechar, desenhados pelo próprio app quando
/// não há moldura nativa. O fechamento passa pela mesma ação do `ctrl-q`, para
/// respeitar a confirmação de conversa em execução.
fn window_controls(window: &Window) -> Div {
    let button = |id: &'static str, glyph: Icon, area: WindowControlArea| {
        div()
            .id(id)
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .size(px(24.))
            .rounded(theme::r_control())
            .cursor_pointer()
            .window_control_area(area)
            .hover(|style| style.bg(theme::hover()))
            .child(icon(glyph, 13., theme::dim()))
    };

    div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(theme::S1))
        .flex_none()
        .child(
            button("window-minimize", Icon::Minimize, WindowControlArea::Min).on_click(
                |_: &ClickEvent, window: &mut Window, _cx: &mut App| window.minimize_window(),
            ),
        )
        .child(
            button(
                "window-maximize",
                if window.is_maximized() {
                    Icon::Restore
                } else {
                    Icon::Maximize
                },
                WindowControlArea::Max,
            )
            .on_click(|_: &ClickEvent, window: &mut Window, _cx: &mut App| {
                window.zoom_window()
            }),
        )
        .child(
            button("window-close", Icon::Close, WindowControlArea::Close).on_click(
                |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                    window.dispatch_action(Box::new(CloseWindow), cx)
                },
            ),
        )
}

/// Estado em um único ponto: ícone + texto, nunca só cor.
fn conversation_state(state: &AppState) -> (Icon, Hsla, String) {
    if state.is_loading_session() {
        return (Icon::Activity, theme::accent(), "carregando…".to_string());
    }
    if state.streaming || state.is_busy() {
        return (
            Icon::Activity,
            theme::running(),
            state
                .activity
                .clone()
                .unwrap_or_else(|| "executando".to_string()),
        );
    }
    if let Some(banner) = &state.banner {
        if banner.tone == crate::state::Tone::Error {
            return (Icon::Alert, theme::failure(), "falhou".to_string());
        }
    }
    (Icon::Check, theme::ok(), "pronta".to_string())
}


// ----------------------------------------------------------------- the rail

fn banner_element(
    state: &AppState,
    banner: &crate::state::Banner,
    cx: &mut Context<AppState>,
) -> Div {
    let color = tone_color(banner.tone);
    let mut row = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(theme::S2))
        .mx(px(theme::CHAT_INSET))
        .mb(px(theme::S2))
        .rounded(theme::r_control())
        .pl(px(theme::S3))
        .pr(px(6.))
        .py(px(6.))
        .border_l_2()
        .border_color(color)
        .bg(theme::wash(color, 0.14))
        .text_size(px(theme::text_sm()))
        .text_color(theme::dim())
        .child(div().text_color(color).child("●"))
        .child(div().flex_1().min_w(px(0.)).child(SharedString::from(banner.text.clone())));
    let session = state.session.name.as_deref()
        .filter(|name| !name.trim().is_empty())
        .or(state.session.file.as_deref())
        .or(state.initial_title.as_deref());
    // Workspace owns the installed version; this render context has neither
    // that value nor the executable used by the running client.
    row = row.child(div().flex_none().child(crate::ui::copy_button::CopyButton {
        id: "banner-copy".into(),
        text: crate::state::banner_copy_text(banner, None, None, session),
        label: "Copiar erro do Pi",
        group: None,
    }));
    if matches!(banner.action, Some(crate::state::BannerAction::ReopenConversation)) {
        let reason = if state.reopening {
            Some("Reabrindo a conversa…")
        } else {
            state.reopen_block_reason()
        };
        let enabled = state.can_reopen_conversation();
        if let Some(reason) = reason {
            row = row.child(
                div()
                    .flex_none()
                    .max_w(px(220.))
                    .text_size(px(theme::text_xs()))
                    .text_color(theme::faint())
                    .child(SharedString::from(reason)),
            );
        }
        row = row.child(
            div()
                .id("banner-reopen")
                .flex_none()
                .px(px(theme::S2))
                .py(px(theme::S1 + 1.))
                .rounded(theme::r_control())
                .bg(theme::wash(color, if enabled { 0.22 } else { 0.10 }))
                .text_size(px(theme::text_sm()))
                .text_color(if enabled { color } else { theme::faint() })
                .focusable()
                .tab_index(0)
                .when(enabled, |el| {
                    el.cursor_pointer()
                        .hover(|style| style.bg(theme::wash(color, 0.30)))
                        .focus(|style| style.shadow(theme::focus_ring()))
                })
                .on_click(cx.listener(|state, _: &ClickEvent, _, cx| {
                    if state.can_reopen_conversation() {
                        state.request_reopen_conversation(cx);
                    }
                }))
                .on_key_down(cx.listener(|state, event: &KeyDownEvent, window, cx| {
                    if event.keystroke.key == "tab" {
                        if event.keystroke.modifiers.shift {
                            window.focus_prev(cx);
                        } else {
                            window.focus_next(cx);
                        }
                        cx.stop_propagation();
                    } else if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                        if state.can_reopen_conversation() {
                            state.request_reopen_conversation(cx);
                        }
                        cx.stop_propagation();
                    }
                }))
                .child("Reabrir esta conversa"),
        );
    }
    row.child(
        div()
            .id("banner-dismiss")
            .size(px(22.))
            .rounded(theme::r_control())
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .focusable()
            .tab_index(0)
            .hover(|style| style.bg(theme::hover()))
            .focus(|style| style.bg(theme::hover()))
            .tooltip(|_, cx| cx.new(|_| copy_button::TextTooltip("Dispensar aviso (Esc)".into())).into())
            .on_click(cx.listener(|state, _: &ClickEvent, _, cx| {
                state.banner = None;
                cx.notify();
            }))
            .on_key_down(cx.listener(|state, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "tab" {
                    if event.keystroke.modifiers.shift {
                        window.focus_prev(cx);
                    } else {
                        window.focus_next(cx);
                    }
                    cx.stop_propagation();
                } else if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                    state.banner = None;
                    cx.notify();
                }
            }))
            .child(icon(Icon::Close, 12., color)),
    )
}

// ------------------------------------------------------------- vocabulary

pub fn tone_color(tone: crate::state::Tone) -> Hsla {
    use crate::state::Tone;
    match tone {
        Tone::Info => theme::accent(),
        Tone::Success => theme::ok(),
        Tone::Warning => theme::warn(),
        Tone::Error => theme::danger(),
    }
}




/// Whether the conversation has room for marginalia: the column plus the
/// activity margin beside it, after the rail, the docked drawer and the inspector.
pub fn marginalia(state: &AppState, window: &Window) -> bool {
    let viewport = f32::from(window.bounds().size.width);
    let inspector = if state.sidebar && !inspector::uses_overlay(viewport) {
        inspector::WIDTH
    } else {
        0.
    };
    viewport - state.left_chrome - inspector
        >= theme::READING_WIDTH + theme::MARGIN_WIDTH + 2. * theme::S5
}

/// Centres `content` in the shared reading measure (`theme::READING_WIDTH`).
/// The column keeps full width below the measure, so narrow windows lose nothing.
pub fn reading_column(content: impl IntoElement, margin: bool) -> Div {
    div()
        .w_full()
        .min_w(px(0.))
        .flex()
        .flex_row()
        .justify_center()
        .child(
            div()
                .w_full()
                .min_w(px(0.))
                .max_w(px(theme::READING_WIDTH))
                .flex()
                .flex_col()
                .child(content),
        )
        .when(margin, |el| el.child(div().flex_none().w(px(theme::MARGIN_WIDTH))))
}

/// A square marker. Reads as a valve light rather than a bullet.
pub fn dot(color: Hsla, size: f32) -> Div {
    div()
        .flex_none()
        .size(px(size))
        .rounded(px((size / 4.0).max(1.0)))
        .bg(color)
}


/// A marker that breathes, for live work.
pub fn pulse(id: impl Into<ElementId>, size: f32, color: Hsla) -> impl IntoElement {
    let id = id.into();
    div()
        .flex_none()
        .size(px(size))
        .with_animation(
            id,
            Animation::new(std::time::Duration::from_millis(1400)).repeat(),
            move |_element, delta| {
                let wave = (delta * std::f32::consts::PI).sin().abs();
                div()
                    .size(px(size))
                    .rounded(px(size / 2.0))
                    .bg(color)
                    .opacity(0.65 + 0.35 * wave)
            },
        )
}

pub fn rule() -> Div {
    div().w_full().h(px(1.)).bg(theme::line_soft())
}





/// A progress rail. `ratio` is clamped to 0..1. The fill is a short gradient
/// so the head of the bar reads as "where we are now".
pub fn meter(ratio: f32, color: Hsla) -> Div {
    let ratio = ratio.clamp(0.0, 1.0);
    div()
        .w_full()
        .h(px(6.))
        .rounded(px(3.))
        .bg(theme::inset())
        .border_1()
        .border_color(theme::line_soft())
        .child(
            div()
                .h_full()
                .w(relative(ratio))
                .rounded(px(3.))
                .bg(linear_gradient(
                    90.,
                    linear_color_stop(theme::wash(color, 0.45), 0.0),
                    linear_color_stop(color, 1.0),
                )),
        )
}

/// The sliding knob of an on/off switch. `on` picks the travel direction and
/// the animation restarts only when the id (which carries the state) changes,
/// so a switch at rest costs nothing. Reduced motion is honoured by GPUI.
///
/// The track must be `relative()`, 34×18 with a 1px border.
pub fn switch_knob(id: impl Into<ElementId>, on: bool, color: Hsla) -> impl IntoElement {
    div()
        .absolute()
        .top(px(2.))
        .size(px(12.))
        .rounded(px(6.))
        .bg(color)
        .with_animation(
            id,
            Animation::new(std::time::Duration::from_millis(motion::ENTER_MS))
                .with_easing(motion::settle),
            move |knob, progress| {
                let place = if on { progress } else { 1. - progress };
                knob.left(px(2. + 16. * place))
            },
        )
}

/// Resting position of a mixed (indeterminate) knob: centred on the track.
pub fn switch_knob_mixed(color: Hsla) -> Div {
    div().absolute().top(px(2.)).left(px(10.)).size(px(12.)).rounded(px(6.)).bg(color)
}

/// A stable element id derived from content, for scroll containers that have no
/// natural identity (code blocks, tool output).
/// A 11px label, for the few places that still need one.
pub fn micro(label: impl Into<SharedString>) -> Div {
    div()
        .text_size(px(theme::text_xs()))
        .text_color(theme::faint())
        .child(label.into())
}

/// A key chip for the help sheet.
pub fn keycap_all(label: &str) -> Div {
    div()
        .flex_none()
        .px(px(7.))
        .py(px(3.))
        .rounded(px(4.))
        .bg(theme::inset())
        .border_1()
        .border_color(theme::line())
        .font_family(theme::font_mono())
        .text_size(px(theme::text_xs()))
        .text_color(theme::dim())
        .child(SharedString::from(label.to_string()))
}

pub fn content_id(prefix: &str, body: &str) -> ElementId {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in body.as_bytes() {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    ElementId::NamedInteger(SharedString::from(prefix.to_string()), hash)
}

/// The Markdown style used for assistant output.
pub fn markdown_style() -> MarkdownStyle {
    MarkdownStyle {
        font: font(theme::FONT_PROSE),
        color: theme::text(),
        accent: theme::accent(),
        dim: theme::dim(),
        code_color: theme::text(),
        code_bg: theme::code_wash(),
        code_palette: theme::code(),
        selection_sink: None,
        context_menu_sink: None,
    }
}

/// Estado de uma ferramenta: ícone + cor + palavra. Nunca só cor.
pub fn status_word(status: crate::state::ToolStatus) -> (icons::Icon, Hsla, &'static str) {
    use crate::state::ToolStatus;
    use icons::Icon;
    match status {
        ToolStatus::Pending => (Icon::Clock, theme::faint(), "não iniciada"),
        ToolStatus::Running => (Icon::Activity, theme::running(), "rodando"),
        ToolStatus::Ok => (Icon::Check, theme::ok(), "concluído"),
        ToolStatus::Failed => (Icon::Alert, theme::failure(), "falhou"),
    }
}
