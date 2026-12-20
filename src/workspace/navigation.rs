//! A navegação de sessões: busca, filtros e a lista agrupada por projeto.
//!
//! Vive num módulo próprio só para manter `workspace.rs` legível; o estado e o
//! comportamento continuam sendo do `Workspace`.

use super::*;

// Minimal PT-BR diacritic table: precomposed letters fold to their NFD base.
// Combining marks used by decomposed PT-BR input are discarded below.
const PT_BR_DIACRITICS: &[(&str, char)] = &[
    ("áàâãä", 'a'),
    ("éèêë", 'e'),
    ("íìîï", 'i'),
    ("óòôõö", 'o'),
    ("úùûü", 'u'),
    ("ç", 'c'),
];

/// Largura do trilho da barra de rolagem da lista de sessões (área de clique;
/// o polegar visível é uma linha fina dentro dela).
const NAV_SCROLL_TRACK: f32 = 10.;
/// Altura mínima do polegar: mesmo em listas muito longas ele continua
/// visível e agarrável.
const NAV_SCROLL_MIN_THUMB: f32 = 32.;

/// Frações observáveis da rolagem da lista de sessões, entre 0 e 1.
#[derive(Clone, Copy, Debug, PartialEq)]
struct NavScrollFractions {
    /// Posição na lista: 0 = topo, 1 = fim.
    pub progress: f32,
    /// Fração do conteúdo visível: altura do polegar sobre o trilho.
    pub visible: f32,
}

/// Estado da rolagem a partir dos limites que o `ScrollHandle` observou no
/// último paint. `None` quando o conteúdo cabe na área: nada de barra
/// desnecessária. Um transbordo de no máximo 1 px é ruído de arredondamento
/// do GPUI (ele arredonda o scroll máximo em 2 casas), não rolagem real.
fn nav_scroll_fractions(
    viewport: f32,
    overflow: f32,
    offset: f32,
) -> Option<NavScrollFractions> {
    if viewport <= 0. || overflow <= 1. {
        return None;
    }
    let visible = (viewport / (viewport + overflow)).clamp(0., 1.);
    // O offset do GPUI anda para cima em valores negativos conforme se rola
    // para baixo; a fração volta para o sentido humano.
    let progress = (-offset / overflow).clamp(0., 1.);
    Some(NavScrollFractions { progress, visible })
}

/// Posição do polegar dentro do trilho: `(topo, altura)` em px lógicos.
fn thumb_span(fractions: NavScrollFractions, track: f32, min_thumb: f32) -> (f32, f32) {
    let thumb = (track * fractions.visible).clamp(min_thumb, track);
    let free = (track - thumb).max(0.);
    (fractions.progress * free, thumb)
}

fn normalized(text: &str) -> String {
    text.chars()
        .flat_map(char::to_lowercase)
        .filter(|ch| !matches!(ch, '\u{0300}'..='\u{0303}' | '\u{0308}' | '\u{0327}'))
        .map(|ch| {
            if ch.is_ascii() {
                return ch;
            }
            PT_BR_DIACRITICS
                .iter()
                .find(|(letters, _)| letters.contains(ch))
                .map_or(ch, |(_, base)| *base)
        })
        .collect()
}

fn field_score(query: &str, text: &str) -> u32 {
    let at_word = |offset: usize| {
        text[..offset]
            .chars()
            .next_back()
            .is_none_or(|ch| !ch.is_alphanumeric())
    };
    if text.contains(query) {
        return 300 + u32::from(text.match_indices(query).any(|(offset, _)| at_word(offset))) * 20;
    }
    let mut tokens = query.split_whitespace().peekable();
    if tokens.peek().is_some() && tokens.clone().all(|token| text.contains(token)) {
        let starts =
            tokens.all(|token| text.match_indices(token).any(|(offset, _)| at_word(offset)));
        return 200 + u32::from(starts) * 20;
    }
    // A subsequence must start at a word boundary and may skip at most ONE
    // character in total between matched characters (no unlimited gap runs).
    for (offset, first) in text.char_indices() {
        if !at_word(offset) || !query.starts_with(first) {
            continue;
        }
        let mut wanted = query.chars().skip(1).peekable();
        let mut skipped = 0;
        for ch in text[offset + first.len_utf8()..].chars() {
            let Some(next) = wanted.peek() else {
                break;
            };
            if *next == ch {
                wanted.next();
            } else {
                skipped += 1;
            }
            if skipped > 1 {
                break;
            }
        }
        if wanted.peek().is_none() && skipped <= 1 {
            return 100;
        }
    }
    0
}

/// Pure, bounded scores: literal > unordered tokens > one-character-gap
/// subsequence; within each tier title > project and word start > middle.
/// Empty (or whitespace-only) queries match everything with the minimum score.
pub(super) fn match_score(query: &str, title: &str, project: &str) -> u32 {
    let query = normalized(query.trim());
    if query.is_empty() {
        return 1;
    }
    let title = field_score(&query, &normalized(title));
    let project = field_score(&query, &normalized(project));
    (if title > 0 { title + 40 } else { 0 }).max(project)
}

impl Workspace {
    /// A lupa do cabeçalho abre o campo de busca no lugar dos botões.
    pub(super) fn open_nav_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.nav_search_open = true;
        self.query.read(cx).focus_handle.clone().focus(window, cx);
        cx.notify();
    }

    /// `Esc` e a segunda lupa fecham o campo e devolvem o cabeçalho; o foco
    /// volta para a conversa, como no fim de uma busca.
    pub(super) fn close_nav_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.nav_search_open {
            return;
        }
        self.nav_search_open = false;
        self.conversations[self.active]
            .state
            .read(cx)
            .editor
            .read(cx)
            .focus_handle
            .clone()
            .focus(window, cx);
        cx.notify();
    }

    fn toggle_nav_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.nav_search_open {
            self.close_nav_search(window, cx);
        } else {
            self.open_nav_search(window, cx);
        }
    }

    /// Navegação: cabeçalho integrado, busca, filtros e a lista de projetos.
    /// A identidade, a busca e "nova sessão" ficam no mesmo lugar — não há mais
    /// uma barra "Sessions" separada gastando uma linha inteira.
    pub(super) fn navigation(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let query = self.query.read(cx).text(cx).to_lowercase();
        let probe_query = query.clone();
        let filter = self.filter;

        let mut groups: BTreeMap<PathBuf, Vec<SessionRow>> = BTreeMap::new();
        let interacting = self.nav_hovered || self.query.read(cx).focus_handle.is_focused(window);
        let flat = self.preferences.session_layout == SessionLayout::Flat;
        for (index, conversation) in self.conversations.iter().enumerate() {
            // Conversa de chat não é projeto: não entra na lista de sessões.
            if conversation.chat {
                continue;
            }
            let state = conversation.state.read(cx);
            let title = self.conversation_title(index, cx);
            // Recência observada nos limites de atividade, nunca nos deltas.
            // Sem atividade ao vivo: prompt, mtime salvo ou criação da conversa.
            let saved_modified = conversation.path.as_ref().and_then(|path| {
                self.catalog
                    .iter()
                    .find(|info| &info.path == path)
                    .map(|info| info.modified)
            });
            let last_run = state
                .last_activity
                .or(state.last_run)
                .or(saved_modified)
                .unwrap_or(state.created_at);
            // Base da ordem "por conclusão": o agent_end desta janela, senão
            // o mtime gravado pelo Pi, senão a criação da conversa.
            let completed = state
                .last_completed
                .or(saved_modified)
                .unwrap_or(state.created_at);
            groups.entry(folder_group_key(state.cwd.as_deref())).or_default().push((
                title,
                None,
                Some(index),
                last_run,
                completed,
            ));
        }
        for info in &self.catalog {
            if self
                .conversations
                .iter()
                .any(|c| c.path.as_ref() == Some(&info.path))
            {
                continue;
            }
            let modified = self
                .preferences
                .unread_sessions
                .get(&info.path)
                .copied()
                .map(from_epoch_millis)
                .unwrap_or(info.modified);
            groups.entry(info.cwd.clone()).or_default().push((
                info.title.clone(),
                Some(info.clone()),
                None,
                modified,
                modified,
            ));
        }

        // Filtros independentes de atenção, leitura e atividade.
        if !query.is_empty() || filter != SessionFilter::All {
            groups.retain(|cwd, items| {
                let project = cwd.file_name().unwrap_or_default().to_string_lossy();
                items.retain(|(title, info, live, _, _)| {
                    let signals = live
                        .map(|index| {
                            let conversation = &self.conversations[index];
                            SessionSignals::from_state(
                                conversation.state.read(cx),
                                conversation.unread_completion,
                            )
                        })
                        .unwrap_or(SessionSignals {
                            saved: true,
                            unread: info.as_ref().is_some_and(|info| {
                                self.preferences.unread_sessions.contains_key(&info.path)
                            }),
                            ..Default::default()
                        });
                    if !signals.matches(filter) {
                        return false;
                    }
                    match_score(&query, title, &project) > 0
                });
                !items.is_empty()
            });
        }

        // A mesma lógica de "fixada" alimenta a ordem e o probe de teste.
        let pinned_sessions = &self.preferences.pinned_sessions;
        let conversations = &self.conversations;
        let is_pinned = move |row: &SessionRow| {
            let path = match row.2 {
                Some(index) => conversations[index].path.clone(),
                None => row.1.as_ref().map(|info| info.path.clone()),
            };
            path.is_some_and(|path| pinned_sessions.contains(&path))
        };
        let mut ranked: Vec<(PathBuf, ProjectRank, Vec<SessionRow>)> = groups
            .into_iter()
            .map(|(cwd, mut items)| {
                let mut rank = ProjectRank {
                    running: false,
                    needs_input: false,
                    latest: std::time::UNIX_EPOCH,
                };
                for row in &items {
                    rank.latest = rank.latest.max(row.3);
                    if let Some(index) = row.2 {
                        let state = self.conversations[index].state.read(cx);
                        rank.running |= state.is_executing();
                        rank.needs_input |= state.modal.is_some();
                    }
                }
                sort_session_rows(
                    &mut items,
                    &self.row_order,
                    interacting,
                    self.preferences.session_order,
                    is_pinned,
                );
                let project = cwd.file_name().unwrap_or_default().to_string_lossy();
                items.sort_by_cached_key(|row| {
                    std::cmp::Reverse(match_score(&query, &row.0, &project))
                });
                (cwd, rank, items)
            })
            .collect();
        sort_project_groups(
            &mut ranked,
            &self.project_order,
            interacting,
            self.preferences.project_order,
        );
        let grouped_folders: Vec<PathBuf> = ranked.iter().map(|(cwd, _, _)| cwd.clone()).collect();
        let project_order: Vec<PathBuf> = ranked.iter().map(|(cwd, _, _)| cwd.clone()).collect();

        // Novos resultados de busca/filtro são revelados; recolher manualmente
        // continua funcionando e a seta direita pode reabrir o último projeto.
        if self.nav_query != query || self.nav_filter != filter {
            for (cwd, _, _) in &ranked {
                self.collapsed.remove(cwd);
            }
            self.nav_filter = filter;
        }

        let groups: Vec<(PathBuf, ProjectRank, Vec<SessionRow>)> = if flat {
            // Lista única: some o cabeçalho de pasta e as fixadas sobem para o
            // topo da lista inteira.
            let mut rows: Vec<SessionRow> = Vec::new();
            let mut scores = std::collections::HashMap::new();
            for (cwd, _, mut items) in ranked {
                let project = cwd.file_name().unwrap_or_default().to_string_lossy();
                for row in &items {
                    scores.insert(row_key(row), match_score(&query, &row.0, &project));
                }
                rows.append(&mut items);
            }
            if rows.is_empty() {
                Vec::new()
            } else {
                sort_session_rows(
                    &mut rows,
                    &self.row_order,
                    interacting,
                    self.preferences.session_order,
                    is_pinned,
                );
                rows.sort_by_cached_key(|row| std::cmp::Reverse(scores[&row_key(row)]));
                vec![(
                    PathBuf::new(),
                    ProjectRank {
                        running: false,
                        needs_input: false,
                        latest: std::time::UNIX_EPOCH,
                    },
                    rows,
                )]
            }
        } else {
            ranked
        };

        let mut entries: Vec<NavEntry> = Vec::new();
        let mut probe_titles: Vec<String> = Vec::new();
        let mut probe_pinned: Vec<bool> = Vec::new();
        // `agent` acompanha `titles` na mesma ordem e tamanho.
        let mut probe_agent: Vec<bool> = Vec::new();
        for (cwd, _, items) in &groups {
            if !flat && self.collapsed.contains(cwd) {
                continue;
            }
            for row in items {
                probe_titles.push(row.0.clone());
                probe_pinned.push(is_pinned(row));
                let agent = match row.2 {
                    Some(index) => {
                        let conversation = &self.conversations[index];
                        conversation.agent_created
                            || conversation
                                .path
                                .as_ref()
                                .is_some_and(|path| self.preferences.agent_sessions.contains(path))
                    }
                    None => row
                        .1
                        .as_ref()
                        .is_some_and(|info| self.preferences.agent_sessions.contains(&info.path)),
                };
                probe_agent.push(agent);
                if let Some(index) = row.2 {
                    entries.push(NavEntry::Open(index));
                } else if let Some(info) = &row.1 {
                    entries.push(NavEntry::Saved(info.path.clone()));
                }
            }
        }
        let probe_layout = if flat { "flat" } else { "projects" };
        let probe_projects: Vec<String> = project_order
            .iter()
            .map(|cwd| {
                if cwd.as_os_str().is_empty() {
                    "Sem pasta".to_string()
                } else {
                    cwd.display().to_string()
                }
            })
            .collect();
        let previous = self.nav_entries.get(self.nav_index);
        if self.nav_query != query {
            self.nav_query = query.clone();
            self.nav_index = 0;
        } else if let Some(index) =
            previous.and_then(|previous| entries.iter().position(|entry| entry == previous))
        {
            self.nav_index = index;
        }
        self.nav_entries = entries;
        self.nav_index = self.nav_index.min(self.nav_entries.len().saturating_sub(1));
        let probe_selected = probe_titles.get(self.nav_index).cloned();
        let highlighted = self.nav_entries.get(self.nav_index).cloned();

        let open_count = self
            .conversations
            .iter()
            .filter(|conversation| !conversation.chat)
            .count();
        let running_count = self
            .conversations
            .iter()
            .filter(|c| !c.chat)
            .filter(|c| c.state.read(cx).is_executing())
            .count();
        let counts = self.session_counts(cx);
        let focus = self.query.read(cx).focus_handle.clone();
        let query_editor = self.query.clone();
        let focus_for_click = focus.clone();

        let has_titlebar = crate::ui::window_frame::client_side(window);
        let search_open = self.nav_search_open;

        let folder_button = div()
            .id("nav-open-project")
            .test_probe(|| "nav-open-project".into(), || {
                serde_json::json!({"label": "Nova sessão em outra pasta…"})
            })
            .size(px(28.))
            .rounded(px(14.))
            .border_1()
            .border_color(theme::line_strong())
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .hover(|style| style.bg(theme::hover()))
            .tooltip(|_, cx| {
                cx.new(|_| {
                    crate::ui::copy_button::TextTooltip("Nova sessão em outra pasta…".into())
                })
                .into()
            })
            .on_click(cx.listener(|workspace, _: &ClickEvent, _, cx| {
                workspace.choose_project(cx)
            }))
            .child(crate::ui::icons::icon(
                crate::ui::icons::Icon::Folder,
                14.,
                theme::text(),
            ));

        let new_session_group = {
            let focus = self.new_session_button_focus.clone();
            let click_focus = focus.clone();
            let key_focus = focus.clone();
            let bounds = std::rc::Rc::new(std::cell::Cell::new(Bounds::default()));
            let measured = bounds.clone();
            let click_bounds = bounds.clone();
            let keyboard_bounds = bounds.clone();
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(4.))
                .child(
                    div()
                        .id("nav-new-session")
                        .test_probe(|| "nav-new-session".into(), || serde_json::json!({}))
                        .h(px(28.))
                        .px(px(theme::S3))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(5.))
                        .rounded(px(14.))
                        .border_1()
                        .border_color(theme::line_strong())
                        .text_color(theme::text())
                        .cursor_pointer()
                        .focusable()
                        .tab_index(0)
                        .hover(|style| style.bg(theme::hover()))
                        .focus(|style| style.shadow(theme::focus_ring()))
                        .tooltip(|_, cx| {
                            cx.new(|_| {
                                crate::ui::copy_button::TextTooltip("Nova sessão".into())
                            })
                            .into()
                        })
                        .on_key_down(cx.listener(
                            |workspace, event: &KeyDownEvent, window, cx| {
                                if matches!(
                                    event.keystroke.key.as_str(),
                                    "enter" | "space"
                                ) {
                                    // (#322) O "Nova" nasce sem pasta (thread); a
                                    // pasta ativa continua no menu-irmão (chevron).
                                    workspace.spawn_folderless_conversation(window, cx);
                                    cx.stop_propagation();
                                } else if event.keystroke.key == "tab" {
                                    if event.keystroke.modifiers.shift {
                                        window.focus_prev(cx);
                                    } else {
                                        window.focus_next(cx);
                                    }
                                    cx.stop_propagation();
                                }
                            },
                        ))
                        .on_click(cx.listener(|workspace, _: &ClickEvent, window, cx| {
                            workspace.spawn_folderless_conversation(window, cx);
                        }))
                        .child(crate::ui::icons::icon(
                            crate::ui::icons::Icon::Plus,
                            12.,
                            theme::text(),
                        ))
                        .child(div().text_size(px(theme::ui_text())).child("Nova")),
                )
                .child({
                    // Botão-irmão do "Nova": preserva o clique direto
                    // (pasta ativa) e oferece o menu de pastas sem
                    // transformar o botão principal num menu.
                    div()
                        .id("nav-new-session-menu")
                        .test_probe(
                            || "nav-new-session-menu".into(),
                            || serde_json::json!({"label": "Escolher pasta da nova sessão"}),
                        )
                        .relative()
                        .flex_none()
                        .w(px(26.))
                        .h(px(28.))
                        .rounded(px(13.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .track_focus(&focus)
                        .focus(|style| style.shadow(theme::focus_ring()))
                        .hover(|style| style.bg(theme::hover()))
                        .tooltip(|_, cx| {
                            cx.new(|_| {
                                crate::ui::copy_button::TextTooltip(
                                    "Escolher a pasta da nova sessão".into(),
                                )
                            })
                            .into()
                        })
                        .on_click(cx.listener(
                            move |workspace, event: &ClickEvent, window, cx| {
                                cx.stop_propagation();
                                let anchor = match event {
                                    ClickEvent::Mouse(event) => Bounds {
                                        origin: event.up.position,
                                        size: size(px(0.), px(0.)),
                                    },
                                    ClickEvent::Touch(event) => Bounds {
                                        origin: event.position,
                                        size: size(px(0.), px(0.)),
                                    },
                                    ClickEvent::Keyboard(_) => {
                                        let measured = click_bounds.get();
                                        if measured.size.width > px(0.) {
                                            measured
                                        } else {
                                            Bounds::default()
                                        }
                                    }
                                };
                                workspace.show_new_session_menu(
                                    anchor,
                                    click_focus.clone(),
                                    window,
                                    cx,
                                );
                            },
                        ))
                        .on_key_down(cx.listener(
                            move |workspace, event: &KeyDownEvent, window, cx| {
                                if matches!(
                                    event.keystroke.key.as_str(),
                                    "enter" | "space" | "down"
                                ) {
                                    workspace.show_new_session_menu(
                                        keyboard_bounds.get(),
                                        key_focus.clone(),
                                        window,
                                        cx,
                                    );
                                    cx.stop_propagation();
                                } else if event.keystroke.key == "tab" {
                                    if event.keystroke.modifiers.shift {
                                        window.focus_prev(cx);
                                    } else {
                                        window.focus_next(cx);
                                    }
                                    cx.stop_propagation();
                                }
                            },
                        ))
                        .child(
                            canvas(
                                move |bounds, _, _| measured.set(bounds),
                                |_, _, _, _| {},
                            )
                            .absolute()
                            .size_full(),
                        )
                        .child(crate::ui::icons::icon(
                            crate::ui::icons::Icon::ChevronDown,
                            12.,
                            theme::dim(),
                        ))
                })
        };

        let search_toggle = div()
            .id("nav-search-toggle")
            .test_probe(
                || "nav-search-toggle".into(),
                move || serde_json::json!({"open": search_open}),
            )
            .flex_none()
            .size(px(28.))
            .rounded(px(14.))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .when(search_open, |el| el.bg(theme::hover()))
            .hover(|style| style.bg(theme::hover()))
            .tooltip(|_, cx| {
                cx.new(|_| {
                    crate::ui::copy_button::TextTooltip("Buscar sessões (Ctrl+K)".into())
                })
                .into()
            })
            .on_click(cx.listener(|workspace, _: &ClickEvent, window, cx| {
                workspace.toggle_nav_search(window, cx);
            }))
            .child(crate::ui::icons::icon(
                crate::ui::icons::Icon::Search,
                14.,
                if search_open {
                    theme::text()
                } else {
                    theme::dim()
                },
            ));

        let search_field = div()
            .id("nav-search")
            .test_probe(|| "nav-search".into(), move || {
                serde_json::json!({"placeholder": "Filtrar sessões", "query": probe_query})
            })
            .key_context("DishNavSearch")
            .track_focus(&focus)
            .cursor_text()
            .on_mouse_down(MouseButton::Left, move |_event, window, cx| {
                focus_for_click.focus(window, cx);
            })
            .map(crate::editor::standard_actions(query_editor.clone()))
            .flex_1()
            .min_w(px(0.))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(theme::S2))
            .px(px(theme::S3))
            .py(px(theme::S1))
            .rounded(theme::r_control())
            .bg(theme::inset())
            .border_1()
            .border_color(theme::line_soft())
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .text_size(px(theme::text_sm()))
                    .child(query_editor.clone()),
            );

        let header = div()
            .test_probe(|| "nav-header".into(), || serde_json::json!({}))
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(theme::S1 + 2.))
            .pl(px(theme::S3))
            .pr(px(theme::S3))
            .py(px(theme::S1 + 2.))
            .when(!has_titlebar, |el| el.child(nav_plate("nav-plate", true, cx)));
        let header = if search_open {
            header.child(search_field).child(search_toggle)
        } else {
            header
                .child(folder_button)
                .child(new_session_group)
                .child(div().flex_1())
                .child(search_toggle)
        };

        let filters = div()
            .flex_none()
            .px(px(theme::S3))
            .pb(px(theme::S1 + 2.))
            .flex()
            .flex_col()
            .gap(px(theme::S1 + 2.))
            .child(
                div()
                    // Controle segmentado: um só poço com um cursor
                    // claro. Rótulos compactos de propósito: a métrica
                    // da fonte de fallback varia entre sistemas, e
                    // nenhum modo pode truncar; o nome completo fica
                    // no tooltip e as contagens ficam no rodapé.
                    .flex()
                    .flex_row()
                    .items_stretch()
                    .gap(px(theme::S2))
                    .border_b_1()
                    .border_color(theme::line_soft())
                    .child(nav_segment(
                        "nav-filter-all",
                        "Todas",
                        "todas as sessões abertas e salvas",
                        self.filter == SessionFilter::All,
                        cx,
                        |workspace, cx| {
                            workspace.filter = SessionFilter::All;
                            cx.notify();
                        },
                    ))
                    .child(nav_segment(
                        "nav-filter-input",
                        if self.nav_width >= 300. { "Pendentes" } else { "Pend." },
                        "sessões que precisam de você",
                        self.filter == SessionFilter::NeedsInput,
                        cx,
                        |workspace, cx| {
                            workspace.filter = SessionFilter::NeedsInput;
                            cx.notify();
                        },
                    ))
                    .child(nav_segment(
                        "nav-filter-unread",
                        "Novas",
                        "respostas ainda não lidas",
                        self.filter == SessionFilter::Unread,
                        cx,
                        |workspace, cx| {
                            workspace.filter = SessionFilter::Unread;
                            cx.notify();
                        },
                    ))
                    .child(nav_segment(
                        "nav-filter-running",
                        if self.nav_width >= 300. { "Rodando" } else { "Exec." },
                        "tarefas em execução agora",
                        self.filter == SessionFilter::Running,
                        cx,
                        |workspace, cx| {
                            workspace.filter = SessionFilter::Running;
                            cx.notify();
                        },
                    )),
            );

        let mut rail = div()
            .id("sessions-navigation")
            // Os smokes antigos perguntam ao probe "rail" se a gaveta está
            // aberta. Com a gaveta aberta o trilho compacto não é pintado, mas
            // o contrato do probe continua valendo aqui.
            .test_probe(|| "rail".into(), || serde_json::json!({"drawer": true}))
            .on_hover(cx.listener(|workspace, hovered: &bool, _, cx| {
                workspace.nav_hovered = *hovered;
                cx.notify();
            }))
            .w(px(self.nav_width))
            .h_full()
            .flex_none()
            .flex()
            .flex_col()
            .bg(theme::surface())
            .border_r_1()
            .border_color(theme::line_soft())
            .child(header)
            .child(filters);

        if let Some(error) = self.error.clone() {
            let _ = window;
            rail = rail.child(
                div()
                    .px(px(theme::S3))
                    .pb(px(theme::S2))
                    .text_size(px(theme::text_xs()))
                    .text_color(theme::failure())
                    .child(SharedString::from(error)),
            );
        }
        if let Some(notice) = self.notice.clone() {
            rail = rail.child(
                div()
                    .px(px(theme::S3))
                    .pb(px(theme::S2))
                    .text_size(px(theme::text_xs()))
                    .text_color(theme::warn())
                    .child(SharedString::from(notice)),
            );
        }

        // Estado da rolagem observado no paint anterior do `nav-list`: decide
        // a existência da barra e alimenta o probe. No primeiro quadro os
        // limites ainda são zerados — o canvas de convergência no fim da área
        // da lista pede outro quadro quando isso mudar.
        let scroll_viewport = f32::from(self.nav_scroll.bounds().size.height);
        let scroll_overflow = f32::from(self.nav_scroll.max_offset().y);
        let scroll_offset = f32::from(self.nav_scroll.offset().y);
        let scroll = nav_scroll_fractions(scroll_viewport, scroll_overflow, scroll_offset);
        let probe_scroll = scroll;

        let mut list = div()
            .id("nav-list")
            .flex_1()
            // O título pode ser mais largo que o painel. A lista precisa
            // encolher para que a máscara de rolagem também limite os cliques.
            .min_w(px(0.))
            .min_h(px(0.))
            .overflow_y_scroll()
            .track_scroll(&self.nav_scroll)
            .px(px(theme::S2))
            .pb(px(theme::S4))
            .flex()
            .flex_col()
            .gap(px(theme::S1));

        if groups.is_empty() {
            let label = if !query.is_empty() {
                format!("Nada corresponde a “{query}”")
            } else {
                match filter {
                    SessionFilter::All => "Nenhuma sessão ainda".to_string(),
                    SessionFilter::NeedsInput => "Nenhuma sessão precisa de você".to_string(),
                    SessionFilter::Unread => "Nenhuma resposta nova".to_string(),
                    SessionFilter::Running => "Nenhuma sessão em execução".to_string(),
                }
            };
            list = list.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(theme::S2))
                    .px(px(theme::S2))
                    .py(px(theme::S4))
                    .child(
                        div()
                            .text_size(px(theme::text_sm()))
                            .text_color(theme::dim())
                            .child(SharedString::from(label)),
                    )
                    .child(
                        div()
                            .id("nav-clear-filter")
                            .text_size(px(theme::text_sm()))
                            .text_color(theme::running())
                            .cursor_pointer()
                            .hover(|style| style.text_color(theme::text()))
                            .on_click(cx.listener(|workspace, _: &ClickEvent, _, cx| {
                                workspace.filter = SessionFilter::All;
                                workspace.query.update(cx, |editor, cx| editor.clear(cx));
                                cx.notify();
                            }))
                            .child("Limpar filtro"),
                    ),
            );
        }

        for (cwd, _, items) in groups {
            let collapsed = !flat && self.collapsed.contains(&cwd);
            let click_cwd = cwd.clone();
            let menu_cwd = cwd.clone();
            let probe_cwd = cwd.clone();
            let new_cwd = cwd.clone();
            let key_cwd = cwd.clone();
            let running = items
                .iter()
                .filter(|(_, _, live, _, _)| match live {
                    Some(index) => self.conversations[*index].state.read(cx).is_executing(),
                    None => false,
                })
                .count();
            let needs_input = items
                .iter()
                .filter(|(_, _, live, _, _)| {
                    live.is_some_and(|i| self.conversations[i].state.read(cx).modal.is_some())
                })
                .count();
            let unread_count = items
                .iter()
                .filter(|(_, info, live, _, _)| {
                    live.map(|i| self.conversations[i].unread_completion)
                        .unwrap_or_else(|| {
                            info.as_ref().is_some_and(|info| {
                                self.preferences.unread_sessions.contains_key(&info.path)
                            })
                        })
                })
                .count();
            let project_tooltip = {
                let path = if cwd.as_os_str().is_empty() {
                    "Sem pasta".to_string()
                } else {
                    cwd.display().to_string()
                };
                let attention = attention_summary(needs_input, unread_count);
                if attention.is_empty() {
                    path
                } else {
                    format!("{path}\n{attention}")
                }
            };
            if !collapsed {
                for item in &items {
                    self.nav_anchors
                        .entry(row_key(item))
                        .or_insert_with(|| ScrollAnchor::for_handle(self.nav_scroll.clone()));
                }
            }

            list = list.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .mb(px(theme::S1))
                    .when(!flat, |el| {
                        el.child(
                        div()
                            .id(SharedString::from(format!("project-{cwd:?}")))
                            .relative()
                            .test_probe(
                                {
                                    let probe_cwd = probe_cwd.clone();
                                    move || format!("nav-project-{}", probe_cwd.display())
                                },
                                {
                                    let probe_cwd = probe_cwd.clone();
                                    move || {
                                        serde_json::json!({
                                            "path": probe_cwd.display().to_string(),
                                            "collapsed": collapsed,
                                        })
                                    }
                                },
                            )
                            .tooltip(move |_, cx| {
                                cx.new(|_| crate::ui::copy_button::TextTooltip(project_tooltip.clone())).into()
                            })
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(theme::S1 + 2.))
                            .px(px(theme::S2))
                            .py(px(theme::S1))
                            .rounded(theme::r_control())
                            .cursor_pointer()
                            .hover(|style| style.bg(theme::hover()))
                            .on_mouse_down(
                                MouseButton::Right,
                                cx.listener(move |workspace, event: &MouseDownEvent, window, cx| {
                                    cx.stop_propagation();
                                    workspace.show_folder_menu(
                                        menu_cwd.clone(),
                                        event.position,
                                        window,
                                        cx,
                                    );
                                }),
                            )
                            .on_click(cx.listener(move |workspace, _: &ClickEvent, _, cx| {
                                if !workspace.collapsed.remove(&click_cwd) {
                                    workspace.collapsed.insert(click_cwd.clone());
                                }
                                cx.notify();
                            }))
                            .child(crate::ui::icons::icon(
                                if collapsed {
                                    crate::ui::icons::Icon::ChevronRight
                                } else {
                                    crate::ui::icons::Icon::ChevronDown
                                },
                                13.,
                                theme::faint(),
                            ))
                            .child(crate::ui::icons::icon(
                                crate::ui::icons::Icon::Folder,
                                14.,
                                theme::faint(),
                            ))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.))
                                    .truncate()
                                    .text_size(px(theme::text_sm()))
                                    .text_color(theme::dim())
                                    .child(SharedString::from(if cwd.as_os_str().is_empty() {
                                        "Sem pasta".to_string()
                                    } else {
                                        folder_of(&cwd)
                                    })),
                            )
                            .when(!cwd.as_os_str().is_empty(), |el| el.child(
                                div()
                                    .id(SharedString::from(format!("project-new-{cwd:?}")))
                                    .flex_none()
                                    .px(px(theme::S1))
                                    .rounded(theme::r_control())
                                    .cursor_pointer()
                                    .focusable()
                                    .tab_index(0)
                                    .text_size(px(theme::text_sm()))
                                    .text_color(theme::faint())
                                    .hover(|s| s.text_color(theme::text()))
                                    .focus(|s| s.bg(theme::hover()).border_1().border_color(theme::accent()))
                                    .tooltip(|_, cx| cx.new(|_| crate::ui::copy_button::TextTooltip("Nova sessão nesta pasta".to_string())).into())
                                    .on_click(cx.listener(move |workspace, _: &ClickEvent, _, cx| {
                                        cx.stop_propagation();
                                        workspace.open_project(new_cwd.clone(), cx);
                                    }))
                                    .on_key_down(cx.listener(move |workspace, event: &KeyDownEvent, _, cx| {
                                        if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                                            cx.stop_propagation();
                                            workspace.open_project(key_cwd.clone(), cx);
                                        }
                                    }))
                                    .child("+"),
                            ))
                            .when(needs_input > 0, |el| {
                                el.child(div().text_size(px(theme::text_sm())).text_color(theme::warn())
                                    .child(SharedString::from(format!("{needs_input} pend."))))
                            })
                            .when(unread_count > 0, |el| {
                                el.child(div().text_size(px(theme::text_sm())).text_color(theme::attention())
                                    .child(SharedString::from(format!("{unread_count} {}", if unread_count == 1 { "nova" } else { "novas" }))))
                            })
                            .when(running > 0, |el| {
                                el.child(crate::ui::icons::icon(
                                    crate::ui::icons::Icon::Activity,
                                    12.,
                                    theme::running(),
                                ))
                                .child(
                                    div()
                                        .text_size(px(theme::text_xs()))
                                        .text_color(theme::running())
                                        .child(SharedString::from(running.to_string())),
                                )
                            })
                            .child(
                                div()
                                    .text_size(px(theme::text_xs()))
                                    .text_color(theme::faint())
                                    .child(SharedString::from(items.len().to_string())),
                            ),
                        )
                    })
                    .when(flat || !collapsed, |el| {
                        el.children(items.into_iter().map(
                            |(title, info, live, activity_time, completed_time)| {
                                let key = row_key(&(title.clone(), info.clone(), live, activity_time, completed_time));
                                let highlighted_here = match &highlighted {
                                    Some(NavEntry::Open(index)) => live == Some(*index),
                                    Some(NavEntry::Saved(path)) => info.as_ref().is_some_and(|info| &info.path == path),
                                    None => false,
                                };
                                let keyboard_selected = highlighted_here && self.query.read(cx).focus_handle.is_focused(window);
                                let signals = live.map(|i| {
                                    let conversation = &self.conversations[i];
                                    SessionSignals::from_state(conversation.state.read(cx), conversation.unread_completion)
                                }).unwrap_or(SessionSignals { saved: true,
                                    unread: info.as_ref().is_some_and(|info| self.preferences.unread_sessions.contains_key(&info.path)),
                                    ..Default::default() });
                                let opening_saved = info.as_ref().is_some_and(|info| {
                                    self.opening
                                        .as_ref()
                                        .is_some_and(|opening| opening.path.as_ref() == Some(&info.path))
                                });
                                let loading_live = live.is_some_and(|i| {
                                    self.conversations[i].state.read(cx).is_loading_session()
                                });
                                let loading_session = opening_saved || loading_live;
                                let any_opening_saved = self
                                    .opening
                                    .as_ref()
                                    .is_some_and(|opening| opening.path.is_some());
                                let running = signals.running;
                                let active = opening_saved || (!any_opening_saved && live == Some(self.active));
                                let unread = signals.unread;
                                let needs_input = signals.needs_input;
                                let weak = cx.entity().downgrade();
                                let info = info.clone();
                                let live_index = live;
                                let agent = match live_index {
                                    Some(index) => {
                                        let conversation = &self.conversations[index];
                                        conversation.agent_created
                                            || conversation.path.as_ref().is_some_and(|path| {
                                                self.preferences.agent_sessions.contains(path)
                                            })
                                    }
                                    None => info.as_ref().is_some_and(|info| {
                                        self.preferences.agent_sessions.contains(&info.path)
                                    }),
                                };
                                // Na lista única não há cabeçalho de pasta: o
                                // projeto aparece em cada linha.
                                let folder = if flat {
                                    let cwd: Option<PathBuf> = match live {
                                        Some(index) => self.conversations[index].state.read(cx).cwd.clone(),
                                        None => info.as_ref().map(|info| info.cwd.clone()),
                                    };
                                    // (#322) Na lista única a linha sem pasta se nomeia.
                                    Some(match cwd {
                                        Some(path) => folder_of(&path),
                                        None => "Sem pasta".to_string(),
                                    })
                                } else {
                                    None
                                };
                                let activity = live.filter(|_| running)
                                    .and_then(|i| self.conversations[i].state.read(cx).activity.clone())
                                    .filter(|activity| !activity.is_empty());
                                let anchor = self.nav_anchors.get(&key).cloned();
                                let mut tooltip = format!(
                                    "{}\n{} · {}",
                                    title,
                                    signals.labels(),
                                    relative_time(activity_time, std::time::SystemTime::now())
                                );
                                if agent {
                                    tooltip.push_str("\ncriada pelo agente");
                                }
                                for detail in [&activity, &folder].into_iter().flatten() {
                                    tooltip.push('\n');
                                    tooltip.push_str(detail);
                                }
                                let pulse_id = format!("nav-pulse-{key}");
                                let spinner_id = format!("nav-spinner-{key}");
                                let session_path = match live {
                                    Some(index) => self.conversations[index].path.clone(),
                                    None => info.as_ref().map(|info| info.path.clone()),
                                };
                                let pinned = session_path.as_ref().is_some_and(|path| {
                                    self.preferences.pinned_sessions.contains(path)
                                });
                                let pin_button = {
                                    let id = SharedString::from(format!("pin-{key}"));
                                    let pin_weak = weak.clone();
                                    match session_path.clone() {
                                        Some(path) => {
                                            let pinned_now = pinned;
                                            let weak = pin_weak;
                                            Some(div()
                                                .id(id)
                                                .w(px(24.))
                                                .h(px(theme::S6))
                                                .rounded(theme::r_control())
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .when(!pinned_now, |el| el.opacity(0.0).hover(|s| s.opacity(1.0)))
                                                .when(pinned_now, |el| el.opacity(1.0))
                                                .cursor_pointer()
                                                .tooltip(move |_, cx| {
                                                    let label = if pinned_now { "Desafixar sessão" } else { "Fixar sessão" };
                                                    cx.new(|_| crate::ui::copy_button::TextTooltip(label.into())).into()
                                                })
                                                .on_click(move |_event: &ClickEvent, _, cx: &mut App| {
                                                    cx.stop_propagation();
                                                    weak.update(cx, |workspace, cx| {
                                                        workspace.toggle_pin(path.clone(), cx)
                                                    })
                                                    .ok();
                                                })
                                                .child(crate::ui::icons::icon(
                                                    crate::ui::icons::Icon::Pin,
                                                    12.,
                                                    if pinned_now { theme::accent() } else { theme::faint() },
                                                ))
                                                .into_any_element())
                                        }
                                        None => {
                                            let weak = pin_weak;
                                            Some(div()
                                                .id(id)
                                                .w(px(24.))
                                                .h(px(theme::S6))
                                                .rounded(theme::r_control())
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .opacity(0.0)
                                                .hover(|s| s.opacity(1.0))
                                                .cursor_pointer()
                                                .tooltip(move |_, cx| {
                                                    cx.new(|_| crate::ui::copy_button::TextTooltip(
                                                        "A sessão é salva pelo Pi no primeiro turno".into(),
                                                    )).into()
                                                })
                                                .on_click(move |_event: &ClickEvent, _, cx: &mut App| {
                                                    cx.stop_propagation();
                                                    weak.update(cx, |workspace, cx| {
                                                        workspace.explain_unpinned_session(cx)
                                                    })
                                                    .ok();
                                                })
                                                .child(crate::ui::icons::icon(
                                                    crate::ui::icons::Icon::Pin,
                                                    12.,
                                                    theme::faint(),
                                                ))
                                                .into_any_element())
                                        }
                                    }
                                };
                                let action_target = live.map(|index| SessionTarget::Live(self.conversations[index].state.entity_id()))
                                    .or_else(|| info.as_ref().map(|info| SessionTarget::Saved(info.path.clone())));
                                let context_target = action_target.clone();
                                let context_weak = weak.clone();
                                let action_id = action_target.as_ref().map(|target| format!("session-actions-{}", target.key()));
                                // O "…" é ruído repetido em todas as linhas: aparece
                                // na linha ativa, na selecionada pelo teclado, com o
                                // menu dela aberto ou sob o mouse.
                                let menu_open = action_target.as_ref().is_some_and(|target| {
                                    self.session_menu.as_ref().is_some_and(|menu| menu.target.key() == target.key())
                                });
                                let action_focused = action_target.as_ref().is_some_and(|target| {
                                    self.session_action_focus.get(&target.key()).is_some_and(|focus| focus.is_focused(window))
                                });
                                let reveal_actions = active || highlighted_here || menu_open || action_focused;
                                let row_group = SharedString::from(format!("nav-row-{key}"));
                                let action_group = row_group.clone();
                                let action_button = action_target.map(|target| self.session_actions_button(target, cx));
                                let probe = crate::ui::test_probe::HitboxProbe::new(
                                    || format!("nav-{key}"),
                                    || serde_json::json!({
                                        "title": title, "active": active, "actions": action_id,
                                        "unread": unread, "running": running,
                                    }),
                                );
                                let row = div()
                                    .id(SharedString::from(key))
                                    .group(row_group)
                                    .anchor_scroll(anchor)
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(theme::S1 + 2.))
                                    .pl(px(theme::S3))
                                    .pr(px(theme::S2))
                                    .py(px(theme::S1 + 2.))
                                    .rounded(px(8.))
                                    // Foco de teclado é um anel por fora, para não
                                    // competir com as cores de estado da linha. O
                                    // fundo opaco evita que a sombra vire um bloco.
                                    .when(keyboard_selected, |el| {
                                        el.bg(theme::hover()).shadow(theme::focus_ring())
                                    })
                                    // Sem faixa lateral: a linha ativa ganha o tom
                                    // elevado; os estados vivem no marcador e no
                                    // texto abaixo do título.
                                    .when(active, |el| el.bg(theme::hover()))
                                    .when(!active && !keyboard_selected, |el| el.hover(|s| s.bg(theme::hover())))
                                    .cursor_pointer()
                                    .tooltip(move |_, cx| {
                                        cx.new(|_| crate::ui::copy_button::TextTooltip(tooltip.clone())).into()
                                    })
                                    .on_mouse_down(
                                        MouseButton::Right,
                                        move |event: &MouseDownEvent, window, cx: &mut App| {
                                            if let Some(target) = context_target.clone() {
                                                cx.stop_propagation();
                                                context_weak
                                                    .update(cx, |workspace, cx| {
                                                        workspace.show_session_context_menu(
                                                            target,
                                                            event.position,
                                                            window,
                                                            cx,
                                                        );
                                                    })
                                                    .ok();
                                            }
                                        },
                                    )
                                    .on_click(move |_event: &ClickEvent, window, cx: &mut App| {
                                        weak.update(cx, |workspace, cx| {
                                            workspace.focus_nav(live_index, info.as_ref().map(|info| info.path.clone()));
                                            match live_index {
                                                Some(index) => {
                                                    workspace.select(index, window, cx)
                                                }
                                                None => {
                                                    if let Some(info) = info.clone() {
                                                        workspace.open(info, window, cx)
                                                    }
                                                }
                                            }
                                        })
                                        .ok();
                                    })
                                    // O marcador repete o estado: forma e cor,
                                    // nunca só cor.
                                    .child(if loading_session {
                                        crate::ui::icons::spinner(spinner_id, 14., theme::accent()).into_any_element()
                                    } else if needs_input {
                                        crate::ui::icons::icon(crate::ui::icons::Icon::Alert, 12., theme::warn()).into_any_element()
                                    } else if signals.error {
                                        crate::ui::icons::icon(crate::ui::icons::Icon::Alert, 12., theme::failure()).into_any_element()
                                    } else if running {
                                        crate::ui::pulse(pulse_id, 7., theme::running()).into_any_element()
                                    } else if unread {
                                        session_marker(theme::attention(), true).into_any_element()
                                    } else if active {
                                        session_marker(theme::accent(), true).into_any_element()
                                    } else if live.is_some() {
                                        session_marker(theme::dim(), true).into_any_element()
                                    } else {
                                        session_marker(theme::faint(), false).into_any_element()
                                    })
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
                                                    .text_color(if active || unread {
                                                        theme::text()
                                                    } else {
                                                        theme::dim()
                                                    })
                                                    .when(unread && !active, |el| {
                                                        el.font_weight(FontWeight::MEDIUM)
                                                    })
                                                    .child(SharedString::from(title)),
                                            )
                                            .child(
                                                div()
                                                    .flex()
                                                    .flex_row()
                                                    // Resposta nova pode aparecer sob um ponteiro parado.
                                                    // A faixa de estado ocupa uma linha para manter as
                                                    // próximas sessões no mesmo lugar.
                                                    .h(px(theme::text_sm_line()))
                                                    .line_height(px(theme::text_sm_line()))
                                                    .whitespace_nowrap()
                                                    .overflow_hidden()
                                                    .items_center()
                                                    .gap(px(theme::S1 + 1.))
                                                    .when(loading_session || (!running && !needs_input && !signals.error && !signals.interrupted && !unread), |el| {
                                                        el.child(div().text_size(px(theme::text_xs()))
                                                            .text_color(if active { theme::accent() } else { theme::dim() })
                                                            .child(if loading_session {
                                                                "carregando…"
                                                            } else {
                                                                lifecycle_label(live.is_some(), active)
                                                            }))
                                                    })
                                                    .when(pinned, |el| el.child(crate::ui::icons::icon(crate::ui::icons::Icon::Pin, 12., theme::accent())))
                                                    .when(agent, |el| {
                                                        el.child(
                                                            div()
                                                                .flex_none()
                                                                .text_size(px(theme::text_xs()))
                                                                .text_color(theme::dim())
                                                                .child("do agente"),
                                                        )
                                                    })
                                                    .when(running && !signals.needs_input, |el| {
                                                        el.child(crate::ui::icons::icon(
                                                            crate::ui::icons::Icon::Activity,
                                                            11.,
                                                            theme::running(),
                                                        ))
                                                        .child(
                                                            div()
                                                                .text_size(px(theme::text_sm()))
                                                                .text_color(theme::running())
                                                                .child("executando"),
                                                        )
                                                    })
                                                    .when(unread, |el| {
                                                        el.child(
                                                            div()
                                                                .flex_none()
                                                                .text_size(px(theme::text_sm()))
                                                                .text_color(theme::attention())
                                                                .child("resposta nova"),
                                                        )
                                                    })
                                                    .when(signals.needs_input, |el| {
                                                        el.child(crate::ui::icons::icon(crate::ui::icons::Icon::Alert, 11., theme::warn())).child(
                                                            div()
                                                                .text_size(px(theme::text_xs()))
                                                                .text_color(theme::warn())
                                                                .child("precisa de você"),
                                                        )
                                                    })
                                                    .when(signals.queued > 0, |el| {
                                                        el.child(
                                                            div()
                                                                .flex()
                                                                .flex_row()
                                                                .items_center()
                                                                .gap(px(5.))
                                                                .text_size(px(theme::text_sm()))
                                                                .text_color(theme::text())
                                                                .child(SharedString::from(format!("{}", signals.queued)))
                                                                .child("em")
                                                                .child("fila"),
                                                        )
                                                    })
                                                    .when(signals.error, |el| {
                                                        el.child(crate::ui::icons::icon(crate::ui::icons::Icon::Alert, 11., theme::failure())).child(div().text_size(px(theme::ui_text()))
                                                            .text_color(theme::failure()).child("erro"))
                                                    })
                                                    .when(signals.interrupted, |el| {
                                                        el.child(crate::ui::icons::icon(crate::ui::icons::Icon::Stop, 11., theme::dim())).child(div().text_size(px(theme::text_sm())).text_color(theme::dim()).child("interrompida"))
                                                    })
                                                    .when(!running && !needs_input && !signals.error && !signals.interrupted && !unread, |el| {
                                                        if signals.completed {
                                                            el.child(crate::ui::icons::icon(crate::ui::icons::Icon::Check, 11., theme::ok()))
                                                                .child(div().text_size(px(theme::text_xs())).text_color(theme::ok()).child("concluída"))
                                                        } else { el }
                                                    })
                                                    .when(!signals.needs_input && activity.is_none(), |el| {
                                                        el.child(div().min_w(px(0.)).truncate().text_size(px(theme::text_xs())).text_color(theme::faint())
                                                            .child(SharedString::from(relative_time(activity_time, std::time::SystemTime::now()))))
                                                    })
                                                    .when_some(activity, |el, activity| {
                                                        el.child(div().flex_1().min_w(px(0.)).truncate()
                                                            .text_size(px(theme::text_xs())).text_color(theme::dim())
                                                            .child(SharedString::from(activity)))
                                                    })
                                                    .when_some(folder, |el, folder| {
                                                        el.child(div().min_w(px(0.)).truncate().text_size(px(theme::text_xs())).text_color(theme::faint())
                                                            .child(SharedString::from(folder)))
                                                    }),
                                            )
                                    )
                                    .child(
                                        div()
                                            .flex_none()
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .gap(px(2.))
                                            .when_some(pin_button, |el, button| el.child(button))
                                            .when_some(action_button, |el, button| {
                                                el.child(
                                                    div()
                                                        .when(!reveal_actions, |el| {
                                                            el.opacity(0.0).group_hover(action_group, |s| s.opacity(1.0))
                                                        })
                                                        .child(button),
                                                )
                                            }),
                                    );
                                crate::ui::test_probe::HitboxProbe::attach(probe, row)
                            },
                        ))
                    }),
            );
        }

        // Projetos recentes que ainda não aparecem na lista de sessões: uma
        // conversa nova começa aqui sem reiniciar o Dish. A pasta em uso entra
        // na frente quando a conversa ativa muda.
        if query.is_empty() {
            let recents: Vec<PathBuf> = self
                .preferences
                .recent_projects
                .iter()
                .filter(|path| path.is_dir() && !grouped_folders.contains(path))
                .take(5)
                .cloned()
                .collect();
            if !recents.is_empty() {
                let mut section = div()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .pt(px(theme::S1 + 2.))
                    .child(
                        div()
                            .px(px(theme::S2))
                            .py(px(theme::S1))
                            .text_size(px(theme::text_xs()))
                            .text_color(theme::faint())
                            .child("Projetos recentes"),
                    );
                for path in recents {
                    let label = folder_of(&path);
                    let tooltip = path.display().to_string();
                    let target = path.clone();
                    section = section.child(
                        div()
                            .id(SharedString::from(format!("recent-{}", path.display())))
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(theme::S1 + 2.))
                            .px(px(theme::S2))
                            .py(px(theme::S1))
                            .rounded(theme::r_control())
                            .cursor_pointer()
                            .hover(|style| style.bg(theme::hover()))
                            .tooltip(move |_, cx| {
                                cx.new(|_| crate::ui::copy_button::TextTooltip(tooltip.clone()))
                                    .into()
                            })
                            .on_click(cx.listener(move |workspace, _: &ClickEvent, _, cx| {
                                workspace.open_project(target.clone(), cx);
                            }))
                            .child(crate::ui::icons::icon(
                                crate::ui::icons::Icon::Folder,
                                13.,
                                theme::faint(),
                            ))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.))
                                    .truncate()
                                    .text_size(px(theme::text_sm()))
                                    .text_color(theme::dim())
                                    .child(SharedString::from(label)),
                            ),
                    );
                }
                list = list.child(section);
            }
        }

        self.row_order = self.nav_entries.iter().map(entry_key).collect();
        self.project_order = project_order;
        self.nav_anchors
            .retain(|key, _| self.row_order.contains(key));
        // A lista rola com a roda e o teclado como antes; quando transborda,
        // um trilho fino à direita mostra a posição e permite arrastar. O
        // canvas de convergência fecha o loop do primeiro quadro: a lista só
        // aprende os próprios limites ao pintar, um passo depois da render.
        //
        // O probe vive no invólucro, nunca na lista: o conteúdo rolável é
        // medido pela união dos filhos — inclusive os absolutos — e o canvas
        // do probe (100% da altura) inventaria um transbordo próprio, eterno.
        let mut list_area = div()
            .test_probe(
                || "nav-list".into(),
                move || {
                    serde_json::json!({
                        "layout": probe_layout,
                        "projects": probe_projects,
                        "titles": probe_titles,
                        // Alinhado com `titles`: mesma ordem e mesmo tamanho.
                        "agent": probe_agent,
                        "selected": probe_selected,
                        "pinned": probe_pinned,
                        "scroll": probe_scroll.map(|fractions| serde_json::json!({
                            "overflow": true,
                            "progress": fractions.progress,
                            "visible": fractions.visible,
                        })).unwrap_or(serde_json::json!({"overflow": false})),
                    })
                },
            )
            .flex_1()
            .min_h(px(0.))
            .flex()
            .flex_row()
            .items_stretch()
            .child(list);
        if let Some(fractions) = scroll {
            list_area = list_area.child(self.nav_scrollbar(fractions, scroll_viewport, cx));
        }
        list_area = list_area.child(
            Self::nav_scroll_convergence(&self.nav_scroll, (scroll_viewport, scroll_overflow), cx),
        );
        rail = rail.child(list_area);
        if self.undo_delete.is_some() {
            rail = rail.child(self.undo_bar(cx));
        }
        rail.child(
            div()
                .flex_none()
                .px(px(theme::S3))
                .py(px(theme::S1 + 2.))
                .border_t_1()
                .border_color(theme::line_soft())
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(theme::S1 + 2.))
                .child(
                    div()
                        .text_size(px(theme::text_xs()))
                        .text_color(theme::faint())
                        .child(SharedString::from(format!(
                            "{open_count} {}",
                            if open_count == 1 {
                                "sessão aberta"
                            } else {
                                "sessões abertas"
                            }
                        ))),
                )
                .when(running_count > 0, |el| {
                    el.child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(theme::S1))
                            .child(crate::ui::icons::icon(
                                crate::ui::icons::Icon::Activity,
                                12.,
                                theme::running(),
                            ))
                            .child(
                                div()
                                    .text_size(px(theme::text_xs()))
                                    .text_color(theme::running())
                                    .child(SharedString::from(format!(
                                        "{running_count} executando"
                                    ))),
                            ),
                    )
                })
                .when(counts[2] > 0, |el| {
                    el.child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(theme::S1))
                            .child(crate::ui::icons::icon(
                                crate::ui::icons::Icon::File,
                                12.,
                                theme::attention(),
                            ))
                            .child(
                                div()
                                    .text_size(px(theme::text_xs()))
                                    .text_color(theme::attention())
                                    .child(SharedString::from(format!(
                                        "{} {}",
                                        counts[2],
                                        if counts[2] == 1 { "nova" } else { "novas" }
                                    ))),
                            ),
                    )
                })
                .when(counts[1] > 0, |el| {
                    el.child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(theme::S1))
                            .child(crate::ui::icons::icon(
                                crate::ui::icons::Icon::Alert,
                                12.,
                                theme::warn(),
                            ))
                            .child(
                                div()
                                    .text_size(px(theme::text_xs()))
                                    .text_color(theme::warn())
                                    .child(SharedString::from(format!(
                                        "{} {}",
                                        counts[1],
                                        if counts[1] == 1 {
                                            "pendente"
                                        } else {
                                            "pendentes"
                                        }
                                    ))),
                            ),
                    )
                })
                .child(div().flex_1())
                .child(
                    div()
                        .id("nav-settings")
                        .test_probe(|| "rail-settings".into(), || serde_json::json!({}))
                        .size(px(24.))
                        .rounded(theme::r_control())
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .hover(|style| style.bg(theme::hover()))
                        .tooltip(|_, cx| {
                            cx.new(|_| {
                                crate::ui::copy_button::TextTooltip("Configurações (F1)".into())
                            })
                            .into()
                        })
                        .on_click(cx.listener(|workspace, _: &ClickEvent, window, cx| {
                            workspace.open_settings(crate::settings::Section::App, window, cx);
                        }))
                        .child(crate::ui::icons::icon(
                            crate::ui::icons::Icon::Settings,
                            14.,
                            theme::dim(),
                        )),
                ),
        )
    }

    /// Pastas do menu "Nova": ativa, recentes e as que já aparecem na lista.
    /// A ordem mantém a pasta ativa no topo e não repete caminhos.
    fn new_session_menu_projects(&self, cx: &App) -> Vec<PathBuf> {
        let active: Option<PathBuf> = self.conversations[self.active]
            .state
            .read(cx)
            .cwd
            .clone();
        let mut listed = Vec::with_capacity(self.conversations.len() + self.catalog.len());
        for conversation in &self.conversations {
            if conversation.chat {
                continue;
            }
            if let Some(cwd) = conversation.state.read(cx).cwd.clone() {
                listed.push(cwd);
            }
        }
        for info in &self.catalog {
            listed.push(info.cwd.clone());
        }
        new_session_project_choices(active.as_deref(), &self.preferences.recent_projects, &listed)
            .into_iter()
            .filter(|path| path.is_dir())
            .take(8)
            .collect()
    }

    fn show_new_session_menu(
        &mut self,
        bounds: Bounds<Pixels>,
        focus: FocusHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_project_menu(bounds, focus, None, window, cx);
    }

    /// Chip de pasta do cabeçalho (#322): o mesmo menu, apontado para a
    /// conversa dona do chip em vez de criar uma sessão nova.
    pub(super) fn show_folder_menu_for(
        &mut self,
        bounds: Bounds<Pixels>,
        target: EntityId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let focus = self
            .conversations
            .iter()
            .find(|c| c.state.entity_id() == target)
            .map(|c| c.state.read(cx).editor.read(cx).focus_handle.clone())
            .unwrap_or_else(|| self.new_session_button_focus.clone());
        self.show_project_menu(bounds, focus, Some(target), window, cx);
    }

    fn show_project_menu(
        &mut self,
        bounds: Bounds<Pixels>,
        focus: FocusHandle,
        for_conversation: Option<EntityId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.blocking_confirmation() {
            return;
        }
        // Repetir o clique no mesmo gatilho fecha; o outro menu só é trocado.
        if self
            .new_session_menu
            .as_ref()
            .is_some_and(|menu| menu.for_conversation == for_conversation)
        {
            self.dismiss_new_session_menu(window, cx);
            return;
        }
        let active: Option<PathBuf> = match for_conversation {
            Some(target) => self
                .conversations
                .iter()
                .find(|c| c.state.entity_id() == target)
                .and_then(|c| c.state.read(cx).cwd.clone()),
            None => self.conversations[self.active]
                .state
                .read(cx)
                .cwd
                .clone(),
        };
        let projects = self.new_session_menu_projects(cx);
        self.session_menu = None;
        self.folder_menu = None;
        self.new_session_menu = Some(NewSessionMenu {
            anchor: bounds.bottom_right(),
            trigger_bounds: bounds,
            selected: 0,
            return_focus: focus,
            active,
            projects,
            for_conversation,
        });
        self.new_session_menu_focus.focus(window, cx);
        cx.notify();
    }

    pub(super) fn dismiss_new_session_menu(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(menu) = self.new_session_menu.take() {
            menu.return_focus.focus(window, cx);
            cx.notify();
        }
    }

    fn move_new_session_menu(&mut self, delta: isize, cx: &mut Context<Self>) {
        let Some(menu) = self.new_session_menu.as_mut() else {
            return;
        };
        let count = menu.projects.len() + 1;
        menu.selected = (menu.selected as isize + delta).rem_euclid(count as isize) as usize;
        cx.notify();
    }

    fn execute_new_session_menu(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(menu) = self.new_session_menu.as_ref() else {
            return;
        };
        let project = menu.projects.get(index).cloned();
        let other = index >= menu.projects.len();
        let target = menu.for_conversation;
        self.dismiss_new_session_menu(window, cx);
        // (#322) Com dono, o menu dá/troca a pasta daquela conversa; sem
        // dono, é o "Nova" de sempre, que nasce na pasta escolhida.
        let conversation_index = target.and_then(|id| {
            self.conversations
                .iter()
                .position(|c| c.state.entity_id() == id)
        });
        if let Some(index) = conversation_index {
            if let Some(path) = project {
                self.assign_folder_to_conversation(index, path, cx);
            } else if other {
                self.choose_folder_for_conversation(target.expect("dono do menu"), cx);
            }
        } else if let Some(path) = project {
            self.open_project(path, cx);
        } else if other {
            self.choose_project(cx);
        }
    }

    /// Popup do botão "Nova": mesmas convenções do menu de ações de sessão
    /// (foco próprio, ↑↓, Enter, Esc e clique fora).
    pub(super) fn new_session_menu_element(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let menu = self.new_session_menu.as_ref()?;
        let anchor = menu.anchor;
        let trigger_bounds = menu.trigger_bounds;
        let selected = menu.selected;
        let active = menu.active.clone();
        let for_conversation = menu.for_conversation.is_some();
        let projects = menu.projects.clone();
        let other_index = projects.len();
        let mut card = div()
            .id("nav-new-session-picker")
            .test_probe(
                || "nav-new-session-picker".into(),
                {
                    let projects = projects.clone();
                    let active = active.clone();
                    move || {
                        serde_json::json!({
                            "selected": selected,
                            "for_conversation": for_conversation,
                            "active": active.as_ref().map(|path| path.display().to_string()),
                            "projects": projects.iter()
                                .map(|path| path.display().to_string())
                                .collect::<Vec<_>>(),
                        })
                    }
                },
            )
            .occlude()
            .track_focus(&self.new_session_menu_focus)
            .w(px(theme::NAV_WIDTH))
            .max_w(window.viewport_size().width - px(theme::S4))
            .max_h(window.viewport_size().height - px(theme::S4))
            .overflow_y_scroll()
            .p(px(theme::S1))
            .rounded(theme::r_surface())
            .bg(theme::surface_2())
            .border_1()
            .border_color(theme::line_strong())
            .shadow(theme::shadow_overlay())
            .flex()
            .flex_col()
            .gap(px(2.))
            .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .on_mouse_down_out(
                cx.listener(move |workspace, event: &MouseDownEvent, window, cx| {
                    if !trigger_bounds.contains(&event.position) {
                        workspace.dismiss_new_session_menu(window, cx);
                        if event.button == MouseButton::Right {
                            cx.stop_propagation();
                        }
                    }
                }),
            )
            .on_action(
                cx.listener(|workspace, _: &crate::ui::Dismiss, window, cx| {
                    workspace.dismiss_new_session_menu(window, cx);
                    cx.stop_propagation();
                }),
            )
            .on_key_down(cx.listener(|workspace, event: &KeyDownEvent, window, cx| {
                match event.keystroke.key.as_str() {
                    "up" => workspace.move_new_session_menu(-1, cx),
                    "down" => workspace.move_new_session_menu(1, cx),
                    "tab" => workspace.move_new_session_menu(
                        if event.keystroke.modifiers.shift {
                            -1
                        } else {
                            1
                        },
                        cx,
                    ),
                    "enter" | "space" => {
                        if let Some(index) =
                            workspace.new_session_menu.as_ref().map(|menu| menu.selected)
                        {
                            workspace.execute_new_session_menu(index, window, cx);
                        }
                    }
                    "escape" => workspace.dismiss_new_session_menu(window, cx),
                    _ => {}
                }
                cx.stop_propagation();
            }))
            .child(
                div()
                    .flex_none()
                    .px(px(theme::S3))
                    .py(px(theme::S1 + 2.))
                    .flex()
                    .flex_col()
                    .gap(px(1.))
                    .child(
                        div()
                            .text_size(px(theme::TEXT_SM))
                            .text_color(theme::text())
                            .child(if for_conversation {
                                "Pasta desta sessão"
                            } else {
                                "Nova sessão em…"
                            }),
                    )
                    .child(
                        div()
                            .text_size(px(theme::TEXT_XS))
                            .text_color(theme::faint())
                            .child(if for_conversation {
                                "O Pi começa (ou recomeça) na pasta escolhida"
                            } else {
                                "A sessão nasce na pasta escolhida"
                            }),
                    ),
            );
        for (index, path) in projects.iter().enumerate() {
            let label = folder_of(path);
            let is_active = active.as_ref() == Some(path);
            let detail = if is_active {
                if for_conversation {
                    "Pasta atual".to_string()
                } else {
                    "Pasta ativa".to_string()
                }
            } else {
                path.display().to_string()
            };
            card = card.child(
                div()
                    .id(SharedString::from(format!(
                        "nav-new-session-choice-{index}"
                    )))
                    .test_probe(
                        move || format!("nav-new-session-choice-{index}"),
                        {
                            let path = path.clone();
                            move || {
                                serde_json::json!({
                                    "path": path.display().to_string(),
                                    "active": is_active,
                                })
                            }
                        },
                    )
                    .flex_none()
                    .px(px(theme::S3))
                    .py(px(theme::S1 + 1.))
                    .rounded(theme::r_control())
                    .flex()
                    .items_center()
                    .gap(px(theme::S2))
                    .cursor_pointer()
                    .hover(|style| style.bg(theme::hover()))
                    .when(selected == index, |el| {
                        el.bg(theme::hover()).shadow(theme::focus_ring())
                    })
                    .on_click(cx.listener(
                        move |workspace, _: &ClickEvent, window, cx| {
                            cx.stop_propagation();
                            workspace.execute_new_session_menu(index, window, cx);
                        },
                    ))
                    .child(crate::ui::icons::icon(
                        crate::ui::icons::Icon::Folder,
                        16.,
                        if is_active {
                            theme::accent()
                        } else {
                            theme::dim()
                        },
                    ))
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
                                    .text_size(px(theme::TEXT_SM))
                                    .text_color(theme::text())
                                    .child(SharedString::from(label)),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(theme::TEXT_XS))
                                    .text_color(theme::faint())
                                    .child(SharedString::from(detail)),
                            ),
                    ),
            );
        }
        card = card.child(
            div()
                .id(SharedString::from(format!(
                    "nav-new-session-choice-{other_index}"
                )))
                .test_probe(
                    move || format!("nav-new-session-choice-{other_index}"),
                    move || serde_json::json!({"path": null, "other": true}),
                )
                .flex_none()
                .px(px(theme::S3))
                .py(px(theme::S1 + 1.))
                .rounded(theme::r_control())
                .flex()
                .items_center()
                .gap(px(theme::S2))
                .cursor_pointer()
                .hover(|style| style.bg(theme::hover()))
                .when(selected == other_index, |el| {
                    el.bg(theme::hover()).shadow(theme::focus_ring())
                })
                .on_click(cx.listener(move |workspace, _: &ClickEvent, window, cx| {
                    cx.stop_propagation();
                    workspace.execute_new_session_menu(other_index, window, cx);
                }))
                .child(crate::ui::icons::icon(
                    crate::ui::icons::Icon::Folder,
                    16.,
                    theme::dim(),
                ))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .flex()
                        .flex_col()
                        .gap(px(1.))
                        .child(
                            div()
                                .text_size(px(theme::TEXT_SM))
                                .text_color(theme::text())
                                .child("Outra pasta…"),
                        )
                        .child(
                            div()
                                .text_size(px(theme::TEXT_XS))
                                .text_color(theme::faint())
                                .child("Escolher no sistema"),
                        ),
                ),
        );
        card = card.child(
            div()
                .flex_none()
                .px(px(theme::S3))
                .py(px(theme::S1 + 2.))
                .border_t_1()
                .border_color(theme::line_soft())
                .text_size(px(theme::TEXT_XS))
                .text_color(theme::dim())
                .child("↑↓ escolher · Enter confirmar · Esc fechar"),
        );
        Some(
            deferred(
                anchored()
                    .position(anchor)
                    .anchor(Anchor::TopRight)
                    .snap_to_window_with_margin(px(theme::S2))
                    .child(card),
            )
            .with_priority(2)
            .into_any_element(),
        )
    }

    fn folder_menu_items(
        &self,
        cwd: &std::path::Path,
    ) -> Vec<crate::ui::context_menu::ContextMenuItem> {
        use crate::ui::context_menu::ContextMenuItem;
        use crate::ui::icons::Icon;

        let collapsed = self.collapsed.contains(cwd);
        let mut items = vec![
            ContextMenuItem::new("new-here", "Nova sessão nesta pasta").icon(Icon::Plus),
            ContextMenuItem::new("new-other", "Nova sessão em outra pasta…").icon(Icon::Folder),
            ContextMenuItem::new(
                "toggle-collapse",
                if collapsed {
                    "Expandir grupo"
                } else {
                    "Recolher grupo"
                },
            )
            .icon(if collapsed {
                Icon::ChevronDown
            } else {
                Icon::ChevronRight
            }),
        ];
        if !cwd.as_os_str().is_empty() {
            items.push(ContextMenuItem::new("copy-path", "Copiar caminho da pasta").icon(Icon::Copy));
        }
        items
    }

    fn show_folder_menu(
        &mut self,
        cwd: PathBuf,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.any_overlay_open(cx) {
            return;
        }
        let return_focus = window
            .focused(cx)
            .unwrap_or_else(|| self.default_return_focus(cx));
        self.folder_menu = Some(FolderMenu {
            cwd,
            anchor: position,
            selected: 0,
            return_focus,
        });
        self.folder_menu_focus.focus(window, cx);
        cx.notify();
    }

    pub(super) fn dismiss_folder_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(menu) = self.folder_menu.take() {
            menu.return_focus.focus(window, cx);
            cx.notify();
        }
    }

    fn move_folder_menu(&mut self, delta: isize, cx: &mut Context<Self>) {
        let Some(cwd) = self.folder_menu.as_ref().map(|menu| menu.cwd.clone()) else {
            return;
        };
        let enabled: Vec<bool> = self
            .folder_menu_items(&cwd)
            .into_iter()
            .map(|item| item.enabled)
            .collect();
        if let Some(menu) = self.folder_menu.as_mut() {
            if let Some(next) =
                crate::ui::context_menu::step_enabled_index(menu.selected, delta, &enabled)
            {
                menu.selected = next;
                cx.notify();
            }
        }
    }

    fn execute_folder_menu(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(cwd) = self.folder_menu.as_ref().map(|menu| menu.cwd.clone()) else {
            return;
        };
        let items = self.folder_menu_items(&cwd);
        let Some(item) = items.get(index) else {
            return;
        };
        if !item.enabled {
            return;
        }
        let action = item.id;
        self.dismiss_folder_menu(window, cx);
        match action {
            "new-here" => self.open_project(cwd, cx),
            "new-other" => self.choose_project(cx),
            "toggle-collapse" => {
                if !self.collapsed.remove(&cwd) {
                    self.collapsed.insert(cwd);
                }
                cx.notify();
            }
            "copy-path" => {
                let path = cwd.display().to_string();
                crate::ui::copy_button::copy_to_clipboard(&path, cx);
            }
            _ => {}
        }
    }

    pub(super) fn folder_menu_element(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let menu = self.folder_menu.as_ref()?;
        let cwd = menu.cwd.clone();
        let anchor = menu.anchor;
        let selected = menu.selected;
        let items = self.folder_menu_items(&cwd);
        let probe_path = cwd.display().to_string();
        let probe_actions: Vec<&'static str> = items.iter().map(|item| item.id).collect();
        let mut card = crate::ui::context_menu::menu_card(
            "folder-context-menu",
            move || {
                serde_json::json!({
                    "path": probe_path,
                    "selected": selected,
                    "actions": probe_actions,
                    "anchor": [f32::from(anchor.x), f32::from(anchor.y)],
                })
            },
            &self.folder_menu_focus,
            crate::ui::context_menu::CONTEXT_MENU_WIDTH,
            window,
        )
        .on_mouse_down_out(cx.listener(|workspace, event: &MouseDownEvent, window, cx| {
            workspace.dismiss_folder_menu(window, cx);
            if event.button == MouseButton::Right {
                cx.stop_propagation();
            }
        }))
        .on_action(
            cx.listener(|workspace, _: &crate::ui::Dismiss, window, cx| {
                workspace.dismiss_folder_menu(window, cx);
                cx.stop_propagation();
            }),
        )
        .on_key_down(cx.listener(|workspace, event: &KeyDownEvent, window, cx| {
            match event.keystroke.key.as_str() {
                "up" => workspace.move_folder_menu(-1, cx),
                "down" => workspace.move_folder_menu(1, cx),
                "tab" => workspace.move_folder_menu(
                    if event.keystroke.modifiers.shift { -1 } else { 1 },
                    cx,
                ),
                "enter" | "space" => {
                    if let Some(index) = workspace.folder_menu.as_ref().map(|menu| menu.selected) {
                        workspace.execute_folder_menu(index, window, cx);
                    }
                }
                "escape" => workspace.dismiss_folder_menu(window, cx),
                _ => {}
            }
            cx.stop_propagation();
        }))
        .child(
            div()
                .flex_none()
                .px(px(theme::S3))
                .py(px(theme::S1 + 2.))
                .border_b_1()
                .border_color(theme::line_soft())
                .truncate()
                .text_size(px(theme::text_xs()))
                .text_color(theme::faint())
                .child(SharedString::from(folder_of(&cwd))),
        );
        for (index, item) in items.iter().enumerate() {
            card = card.child(crate::ui::context_menu::menu_row(
                "folder-context-item",
                item,
                selected == index,
                cx.listener(move |workspace, _: &ClickEvent, window, cx| {
                    workspace.execute_folder_menu(index, window, cx);
                }),
            ));
        }
        Some(crate::ui::context_menu::anchored_layer(
            anchor,
            Anchor::TopLeft,
            window,
            card,
        ))
    }

    /// Barra de rolagem da lista de sessões: um trilho fino à direita, com o
    /// polegar na posição atual. Só existe quando a lista transborda — com
    /// poucas sessões nada aparece.
    fn nav_scrollbar(
        &self,
        fractions: NavScrollFractions,
        track_h: f32,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let (thumb_top, thumb_h) = thumb_span(fractions, track_h, NAV_SCROLL_MIN_THUMB);
        let progress = fractions.progress;
        let dragging = self.nav_scroll_drag.is_some();
        div()
            .id("nav-scrollbar")
            .test_probe(|| "nav-scrollbar".into(), move || {
                serde_json::json!({
                    "progress": progress,
                    "thumb_top": thumb_top,
                    "thumb_height": thumb_h,
                })
            })
            .group("nav-scroll-track")
            .relative()
            .flex_none()
            .w(px(NAV_SCROLL_TRACK))
            .cursor_pointer()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|workspace, event: &MouseDownEvent, _, cx| {
                    workspace.grab_nav_scrollbar(event.position.y, cx);
                }),
            )
            .child(
                div()
                    .id("nav-scrollbar-thumb")
                    .absolute()
                    .right(px(3.))
                    .top(px(thumb_top))
                    .w(px(3.))
                    .h(px(thumb_h))
                    .rounded(px(1.5))
                    .bg(theme::line_strong())
                    // O polegar cresce sob o cursor — ou enquanto é arrastado,
                    // mesmo que o ponteiro escape do trilho.
                    .group_hover("nav-scroll-track", |style| {
                        style.w(px(5.)).bg(theme::dim())
                    })
                    .when(dragging, |el| el.w(px(5.)).bg(theme::dim())),
            )
    }

    /// Fecha o ciclo do primeiro quadro: o `ScrollHandle` só descobre os
    /// próprios limites quando a lista pinta — um passo depois da render que
    /// decidiu mostrar ou esconder a barra. Este canvas (invisível, pintado
    /// depois da lista, portanto com estado fresco) compara o que a render
    /// usou com o que o paint apurou e pede mais um quadro quando divergem.
    /// Estáveis, os valores param de divergir e o loop termina sozinho.
    fn nav_scroll_convergence(
        handle: &ScrollHandle,
        used: (f32, f32),
        cx: &Context<Self>,
    ) -> AnyElement {
        let handle = handle.clone();
        let workspace = cx.entity().downgrade();
        canvas(
            |_, _, _| {},
            move |_, _, _, cx| {
                let fresh =
                    (f32::from(handle.bounds().size.height), f32::from(handle.max_offset().y));
                if (fresh.0 - used.0).abs() > 0.5 || (fresh.1 - used.1).abs() > 0.5 {
                    workspace.update(cx, |_, cx| cx.notify()).ok();
                }
            },
        )
        // Pinta depois da lista (ordem dos irmãos), mas com tamanho zero:
        // dentro de um contêiner rolável até um filho absoluto que ocupe o
        // total entraria na medida do conteúdo e inventaria um transbordo
        // próprio, eterno. A comparação não depende de geometria própria.
        .absolute()
        .size(px(0.))
        .into_any_element()
    }

    /// Clique no trilho: agarra o polegar onde ele está; clicar fora dele
    /// salta para o ponto clicado (o polegar centra no cursor) e continua
    /// agarrado pelo meio, pronto para o arrasto.
    fn grab_nav_scrollbar(&mut self, pointer_y: Pixels, cx: &mut Context<Self>) {
        let bounds = self.nav_scroll.bounds();
        let viewport = f32::from(bounds.size.height);
        let overflow = f32::from(self.nav_scroll.max_offset().y);
        let Some(fractions) = nav_scroll_fractions(
            viewport,
            overflow,
            f32::from(self.nav_scroll.offset().y),
        ) else {
            return;
        };
        let local_y = f32::from(pointer_y) - f32::from(bounds.origin.y);
        let (thumb_top, thumb_h) = thumb_span(fractions, viewport, NAV_SCROLL_MIN_THUMB);
        self.nav_scroll_drag = Some(if local_y >= thumb_top && local_y <= thumb_top + thumb_h {
            local_y - thumb_top
        } else {
            thumb_h / 2.
        });
        self.drag_nav_scrollbar(pointer_y, cx);
    }

    /// Move a lista para que o polegar siga o ponteiro durante o arrasto. Os
    /// limites vêm do último paint, que não muda durante o arrasto — só o
    /// offset muda, e a render seguinte já lê o valor recém-definido.
    pub(super) fn drag_nav_scrollbar(&mut self, pointer_y: Pixels, cx: &mut Context<Self>) {
        let Some(grab) = self.nav_scroll_drag else {
            return;
        };
        let bounds = self.nav_scroll.bounds();
        let viewport = f32::from(bounds.size.height);
        let overflow = f32::from(self.nav_scroll.max_offset().y);
        let Some(fractions) = nav_scroll_fractions(
            viewport,
            overflow,
            f32::from(self.nav_scroll.offset().y),
        ) else {
            return;
        };
        let (_, thumb_h) = thumb_span(fractions, viewport, NAV_SCROLL_MIN_THUMB);
        let free = (viewport - thumb_h).max(0.);
        let progress = if free > 0. {
            ((f32::from(pointer_y) - f32::from(bounds.origin.y) - grab) / free).clamp(0., 1.)
        } else {
            0.
        };
        self.nav_scroll.set_offset(point(px(0.), px(-progress * overflow)));
        cx.notify();
    }
}

/// Uma sessão no trilho recolhido: ponto de status, sem prato duplicado.
struct RailSession {
    key: String,
    title: String,
    color: Hsla,
    filled: bool,
    live: Option<usize>,
    saved: Option<SessionInfo>,
}

impl Workspace {
    /// Trilho recolhido da borda esquerda: pontos de status das sessões e as
    /// configurações no fim. O prato que abre a gaveta vive na barra de título;
    /// só aparece aqui quando a plataforma não desenha essa barra.
    pub(super) fn rail(&mut self, cx: &mut Context<Self>, fallback: bool) -> Stateful<Div> {
        let running = self
            .conversations
            .iter()
            .filter(|conversation| !conversation.chat)
            .any(|conversation| conversation.state.read(cx).is_executing());
        let pending = self
            .conversations
            .iter()
            .filter(|conversation| !conversation.chat)
            .filter(|conversation| conversation.state.read(cx).modal.is_some())
            .count();
        // Respostas novas continuam visíveis com a gaveta fechada: abertas
        // com conclusão não lida e salvas marcadas como não lidas.
        let unread = self
            .conversations
            .iter()
            .filter(|conversation| !conversation.chat)
            .filter(|conversation| conversation.unread_completion)
            .count()
            + self
                .catalog
                .iter()
                .filter(|info| {
                    !self.conversations.iter().any(|c| c.path.as_ref() == Some(&info.path))
                        && self.preferences.unread_sessions.contains_key(&info.path)
                })
                .count();

        // Um ponto por sessão visível: recolher um projeto remove os pontos
        // dele do trilho; os demais continuam no lugar.
        let flat = self.preferences.session_layout == SessionLayout::Flat;
        let mut sessions: Vec<RailSession> = Vec::new();
        for (index, conversation) in self.conversations.iter().enumerate() {
            // O trilho só existe no modo Desenvolver; um chat aberto também
            // não pode aparecer nele.
            if conversation.chat {
                continue;
            }
            let cwd = folder_group_key(conversation.state.read(cx).cwd.as_deref());
            if !flat && self.collapsed.contains(&cwd) {
                continue;
            }
            let title = self.conversation_title(index, cx);
            let state = conversation.state.read(cx);
            let signals = SessionSignals::from_state(state, conversation.unread_completion);
            let (color, filled) = if signals.needs_input {
                (theme::warn(), true)
            } else if signals.unread {
                (theme::attention(), true)
            } else if signals.running {
                (theme::running(), true)
            } else if index == self.active {
                (theme::accent(), true)
            } else {
                (theme::dim(), true)
            };
            sessions.push(RailSession {
                key: format!("rail-session-open-{index}"),
                title,
                color,
                filled,
                live: Some(index),
                saved: None,
            });
        }
        for info in &self.catalog {
            if self
                .conversations
                .iter()
                .any(|c| c.path.as_ref() == Some(&info.path))
            {
                continue;
            }
            if !flat && self.collapsed.contains(&info.cwd) {
                continue;
            }
            let unread = self.preferences.unread_sessions.contains_key(&info.path);
            sessions.push(RailSession {
                key: format!("rail-session-saved-{}", info.path.display()),
                title: info.title.clone(),
                color: if unread {
                    theme::attention()
                } else {
                    theme::faint()
                },
                filled: false,
                live: None,
                saved: Some(info.clone()),
            });
        }
        let dot_count = sessions.len();

        let mut dots = div()
            .id("rail-status")
            .flex_1()
            .min_h(px(0.))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(theme::S1 + 2.));
        for session in sessions {
            let RailSession {
                key,
                title,
                color,
                filled,
                live,
                saved,
            } = session;
            let mut dot = div()
                .id(SharedString::from(key))
                .size(px(24.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(6.))
                .cursor_pointer()
                .hover(|style| style.bg(theme::hover()))
                .tooltip(move |_, cx| {
                    cx.new(|_| crate::ui::copy_button::TextTooltip(title.clone()))
                        .into()
                })
                .child(session_marker(color, filled));
            if let Some(index) = live {
                dot = dot.on_click(cx.listener(
                    move |workspace, _: &ClickEvent, window, cx| {
                        workspace.select(index, window, cx);
                    },
                ));
            } else if let Some(info) = saved {
                dot = dot.on_click(cx.listener(
                    move |workspace, _: &ClickEvent, window, cx| {
                        workspace.open(info.clone(), window, cx);
                    },
                ));
            }
            dots = dots.child(dot);
        }

        div()
            .id("rail")
            .test_probe(
                || "rail".into(),
                move || {
                    serde_json::json!({
                        "drawer": false,
                        "unread": unread,
                        "pending": pending,
                        "dots": dot_count,
                    })
                },
            )
            .w(px(theme::RAIL_WIDTH))
            .h_full()
            .flex_none()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(6.))
            .py(px(theme::S3))
            .bg(theme::surface())
            .border_r_1()
            .border_color(theme::line_soft())
            // Sem barra de título, o trilho recolhido ainda oferece o atalho
            // para reabrir a gaveta; o prato não é duplicado.
            .when(fallback, |el| {
                el.child(rail_button(
                    "rail-sessions",
                    crate::ui::icons::Icon::List,
                    "Sessões (Ctrl+Shift+B)",
                    false,
                    cx,
                    |workspace, _window, cx| {
                        workspace.toggle_sessions_panel(cx);
                    },
                ))
            })
            .child(dots)
            .when(unread > 0, |el| {
                el.child(
                    div()
                        .id("rail-unread")
                        .mt(px(-2.))
                        .text_size(px(theme::TEXT_MICRO))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme::attention())
                        .tooltip(move |_, cx| {
                            cx.new(|_| crate::ui::copy_button::TextTooltip(format!(
                                "{unread} {} não {}",
                                if unread == 1 { "resposta" } else { "respostas" },
                                if unread == 1 { "lida" } else { "lidas" }
                            )))
                            .into()
                        })
                        .child(SharedString::from(format!(
                            "{unread} {}",
                            if unread == 1 { "nova" } else { "novas" }
                        ))),
                )
            })
            .when(pending > 0, |el| {
                el.child(
                    div()
                        .id("rail-pending")
                        .tooltip(move |_, cx| {
                            cx.new(|_| crate::ui::copy_button::TextTooltip(format!(
                                "{pending} {} de você",
                                if pending == 1 { "sessão precisa" } else { "sessões precisam" }
                            )))
                            .into()
                        })
                        .child(crate::ui::icons::icon(
                            crate::ui::icons::Icon::Alert,
                            13.,
                            theme::warn(),
                        )),
                )
            })
            .when(running, |el| {
                el.child(
                    div()
                        .id("rail-running")
                        .mb(px(theme::S1))
                        .tooltip(|_, cx| {
                            cx.new(|_| crate::ui::copy_button::TextTooltip(
                                "O agente está trabalhando".into(),
                            ))
                            .into()
                        })
                        .child(crate::ui::pulse("rail-running-pulse", 8., theme::running())),
                )
            })
            .child(rail_button(
                "rail-settings",
                crate::ui::icons::Icon::Settings,
                "Configurações (F1)",
                false,
                cx,
                |workspace, window, cx| {
                    workspace.open_settings(crate::settings::Section::App, window, cx);
                },
            ))
    }
}

/// Prato sem barra de título: identidade e o mesmo toggle da navegação.
fn nav_plate(id: &'static str, active: bool, cx: &mut Context<Workspace>) -> AnyElement {
    div()
        .id(id)
        .test_probe(move || id.into(), move || serde_json::json!({"open": active}))
        .size(px(28.))
        .rounded(px(14.))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .when(active, |el| el.bg(theme::hover()))
        .hover(|style| style.bg(theme::hover()))
        .focusable()
        .tab_index(0)
        .focus(|style| style.shadow(theme::focus_ring()))
        .tooltip(|_, cx| {
            cx.new(|_| {
                crate::ui::copy_button::TextTooltip("Sessões (Ctrl+Shift+B)".into())
            })
            .into()
        })
        .on_click(cx.listener(|workspace, _: &ClickEvent, _, cx| {
            workspace.toggle_sessions_panel(cx);
        }))
        .on_key_down(cx.listener(|workspace, event: &KeyDownEvent, _, cx| {
            if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                workspace.toggle_sessions_panel(cx);
                cx.stop_propagation();
            }
        }))
        .child(crate::ui::icons::icon(
            crate::ui::icons::Icon::Mark,
            20.,
            if active {
                theme::accent()
            } else {
                theme::dim()
            },
        ))
        .into_any_element()
}

/// Botão quadrado do trilho: ícone de 18px numa área de toque de 40px.
fn rail_button(
    id: &'static str,
    glyph: crate::ui::icons::Icon,
    label: &'static str,
    active: bool,
    cx: &mut Context<Workspace>,
    run: impl Fn(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static,
) -> AnyElement {
    div()
        .id(id)
        .test_probe(move || id.into(), move || serde_json::json!({"active": active}))
        .size(px(40.))
        .rounded(px(10.))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .when(active, |el| el.bg(theme::hover()))
        .hover(|style| style.bg(theme::hover()))
        .tooltip(move |_, cx| cx.new(|_| crate::ui::copy_button::TextTooltip(label.into())).into())
        .on_click(cx.listener(move |workspace, _: &ClickEvent, window, cx| {
            run(workspace, window, cx);
        }))
        .child(crate::ui::icons::icon(
            glyph,
            18.,
            if active { theme::text() } else { theme::dim() },
        ))
        .into_any_element()
}

/// Marcador de estado da linha: ponto cheio (aberta, ativa, nova) ou anel
/// (salva). Ocupa a mesma caixa dos ícones de alerta para alinhar os títulos.
fn session_marker(color: Hsla, filled: bool) -> Div {
    div().size(px(14.)).flex_none().flex().items_center().justify_center().child(
        div()
            .size(px(7.))
            .rounded(px(4.))
            .when(filled, |el| el.bg(color))
            .when(!filled, |el| el.border_1().border_color(color)),
    )
}

/// Um segmento do filtro de sessões: modo de leitura, ocupando a faixa toda.
/// O nome completo vive no tooltip; o número da contagem vive no rodapé.
fn nav_segment(
    id: &'static str,
    label: &'static str,
    hint: &'static str,
    active: bool,
    cx: &mut Context<Workspace>,
    run: impl Fn(&mut Workspace, &mut Context<Workspace>) + 'static,
) -> AnyElement {
    div()
        .id(id)
        .min_w(px(0.))
        .flex_1()
        .flex()
        .justify_center()
        .pt(px(theme::S1 + 2.))
        .pb(px(theme::S1))
        // Aba de texto: a escolha é a tinta e o sublinhado, não uma caixa.
        .border_b_2()
        .border_color(if active { theme::text() } else { gpui::transparent_black() })
        .when(!active, |el| el.cursor_pointer().hover(|s| s.text_color(theme::text())))
        .tooltip(move |_, cx| {
            cx.new(|_| crate::ui::copy_button::TextTooltip(hint.into()))
                .into()
        })
        .text_size(px(theme::ui_text()))
        .text_color(if active { theme::text() } else { theme::faint() })
        .when(active, |el| el.font_weight(FontWeight::MEDIUM))
        .truncate()
        .on_click(cx.listener(move |workspace, _: &ClickEvent, _window, cx| {
            run(workspace, cx);
        }))
        .child(SharedString::from(label.to_owned()))
        .into_any_element()
}

#[cfg(test)]
mod search_quality_tests {
    use super::match_score;

    #[test]
    fn matching_tiers_and_field_weights() {
        assert_eq!(match_score("", "", ""), 1);
        assert_eq!(match_score("  ", "title", "project"), 1);
        let literal = match_score("dish migra", "Dish migração", "");
        let tokens = match_score("dish migra", "Migração do Dish", "");
        let subsequence = match_score("dih", "Dish", "");
        assert!(literal > tokens && tokens > subsequence && subsequence > 0);
        assert_eq!(match_score("dgmr", "Migração do Dish", ""), 0);
        assert_eq!(match_score("dshh", "Dish history", ""), 0);
        assert!(
            match_score("dish", "Dish migration", "") > match_score("dish", "", "Dish migration")
        );
        assert!(match_score("dish", "Dish", "") > match_score("dish", "radish", ""));
        assert!(match_score("dish migra", "", "dish migracao") > tokens);
        assert_eq!(match_score("missing", "Dish", "project"), 0);
        assert!(literal < u32::MAX);
    }

    #[test]
    fn portuguese_accents_and_decomposed_input_match_both_directions() {
        for (accented, plain) in [
            ("Migração", "migracao"),
            ("AÇÃO", "acao"),
            ("à ê í ó ô ú ü", "a e i o o u u"),
            ("migrac\u{0327}a\u{0303}o", "migração"),
        ] {
            assert!(match_score(accented, plain, "") > 0);
            assert!(match_score(plain, accented, "") > 0);
        }
    }

    #[test]
    fn classifier_handles_one_hundred_thousand_sessions_under_one_second() {
        let started = std::time::Instant::now();
        let titles = [
            "Migração do Dish para o novo workspace",
            "Corrigir navegação e sessões fixadas",
            "Investigação do cache de conteúdo",
        ];
        for i in 0..100_000 {
            std::hint::black_box(match_score(
                std::hint::black_box("dish migra"),
                titles[i % titles.len()],
                "dish-search179",
            ));
        }
        let elapsed = started.elapsed();
        println!("100,000 match_score calls: {elapsed:?}");
        assert!(elapsed < std::time::Duration::from_secs(1), "{elapsed:?}");
    }
}

#[cfg(test)]
mod scroll_geometry_tests {
    use super::{nav_scroll_fractions, thumb_span, NavScrollFractions, NAV_SCROLL_MIN_THUMB};

    #[test]
    fn fitting_content_has_no_scrollbar() {
        assert_eq!(nav_scroll_fractions(600., 0., 0.), None);
        // Transbordo sub-pixel é ruído de arredondamento do GPUI, não rolagem.
        assert_eq!(nav_scroll_fractions(600., 0.03, 0.), None);
        // Primeiro quadro: limites ainda zerados.
        assert_eq!(nav_scroll_fractions(0., 400., 0.), None);
        assert_eq!(nav_scroll_fractions(-1., 400., 0.), None);
    }

    #[test]
    fn fractions_cover_both_ends() {
        let top = nav_scroll_fractions(600., 300., 0.).unwrap();
        assert_eq!(top.progress, 0.);
        assert!((top.visible - 600. / 900.).abs() < 1e-6);
        let bottom = nav_scroll_fractions(600., 300., -300.).unwrap();
        assert!((bottom.progress - 1.).abs() < 1e-6);
        let middle = nav_scroll_fractions(600., 300., -150.).unwrap();
        assert!((middle.progress - 0.5).abs() < 1e-6);
    }

    #[test]
    fn fractions_clamp_out_of_range_offsets() {
        let clamped = nav_scroll_fractions(600., 300., 12.).unwrap();
        assert_eq!(clamped.progress, 0.);
        let clamped = nav_scroll_fractions(600., 300., -400.).unwrap();
        assert!((clamped.progress - 1.).abs() < 1e-6);
    }

    #[test]
    fn thumb_fills_track_when_content_is_barely_longer() {
        let fractions = nav_scroll_fractions(599., 1.5, 0.).unwrap();
        let (top, height) = thumb_span(fractions, 599., NAV_SCROLL_MIN_THUMB);
        assert_eq!(top, 0.);
        // Quase tudo visível: o polegar ocupa o trilho quase inteiro.
        assert!(height > 599. * 0.99, "{height}");
    }

    #[test]
    fn thumb_keeps_a_grabbable_minimum_on_long_lists() {
        // Muitas sessões: a fração visível viraria um polegar pequeno demais.
        let fractions = nav_scroll_fractions(600., 20000., -10000.).unwrap();
        let (top, height) = thumb_span(fractions, 600., NAV_SCROLL_MIN_THUMB);
        assert_eq!(height, NAV_SCROLL_MIN_THUMB);
        let free = 600. - NAV_SCROLL_MIN_THUMB;
        assert!((top - fractions.progress * free).abs() < 1e-6);
    }

    #[test]
    fn thumb_progress_walks_the_whole_track() {
        let track = 480.;
        let mut last_top = -1.;
        for step in 0..=10 {
            let fractions = NavScrollFractions { progress: step as f32 / 10., visible: 0.25 };
            let (top, height) = thumb_span(fractions, track, 32.);
            assert_eq!(height, 120.);
            assert!(top >= last_top);
            assert!(top + height <= track + 1e-6);
            last_top = top;
        }
        assert!((last_top - (track - 120.)).abs() < 1e-6);
    }
}
