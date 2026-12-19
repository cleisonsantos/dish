//! Selection on rendered text, with a shared range across Markdown blocks.
//! No editor/input handler: transcript text never becomes an editable field.
use crate::{
    editor::{CopySelection, SelectAllText},
    theme,
};
use super::test_probe::TestProbe;
use gpui::prelude::*;
use gpui::*;
use std::{cell::RefCell, ops::Range, rc::Rc};
use unicode_segmentation::UnicodeSegmentation;

type Handle = Rc<RefCell<Option<Entity<Selection>>>>;

/// Ações fixas oferecidas abaixo de um trecho selecionado no modo chat.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectionAction {
    Review,
    Summarize,
    Translate,
}

impl SelectionAction {
    pub const ALL: [Self; 3] = [Self::Review, Self::Summarize, Self::Translate];

    pub fn label(self) -> &'static str {
        match self {
            Self::Review => "Revisar",
            Self::Summarize => "Resumir",
            Self::Translate => "Traduzir",
        }
    }

    fn slug(self) -> &'static str {
        match self {
            Self::Review => "review",
            Self::Summarize => "summarize",
            Self::Translate => "translate",
        }
    }

    /// Instrução que vai ao composer; o trecho é aparado para não levar as
    /// quebras de linha que uma seleção de linha inteira inclui.
    pub fn prompt(self, snippet: &str) -> String {
        match self {
            Self::Review => format!("Revise este texto:\n\n{}", snippet.trim()),
            Self::Summarize => format!("Resuma este texto:\n\n{}", snippet.trim()),
            Self::Translate => format!("Traduza este texto:\n\n{}", snippet.trim()),
        }
    }
}

/// Chamado quando uma ação é clicada, com o trecho selecionado.
pub type SelectionSink = Rc<dyn Fn(SelectionAction, &str, &mut Window, &mut App)>;

/// Chamado no clique direito sobre o bloco selecionável, com a posição do
/// cursor e o trecho atualmente selecionado (se houver).
pub type ContextMenuSink = Rc<dyn Fn(Point<Pixels>, Option<String>, &mut Window, &mut App)>;

struct Selection {
    text: String,
    anchor: usize,
    head: usize,
    dragging: bool,
    focus: FocusHandle,
}

fn boundary(text: &str, offset: usize) -> usize {
    let mut offset = offset.min(text.len());
    while !text.is_char_boundary(offset) {
        offset -= 1;
    }
    offset
}

fn word(text: &str, offset: usize) -> Range<usize> {
    let offset = boundary(text, offset);
    text.split_word_bound_indices()
        .find(|(start, part)| *start <= offset && offset < start + part.len())
        .map(|(start, part)| start..start + part.len())
        .unwrap_or(offset..offset)
}

/// Logical line around `offset` (split on `\n`, not on visual wrapping).
/// The terminating `\n` is included when present, so a copy keeps the line
/// break as editors do. An offset exactly on a `\n` belongs to the line that
/// `\n` terminates (clicking past the end of a line lands on its `\n`).
fn line(text: &str, offset: usize) -> Range<usize> {
    let offset = boundary(text, offset);
    let start = text[..offset].rfind('\n').map_or(0, |index| index + 1);
    let end = text[offset..].find('\n').map_or(text.len(), |index| offset + index + 1);
    start..end
}

impl Selection {
    fn range(&self) -> Range<usize> {
        boundary(&self.text, self.anchor.min(self.head))
            ..boundary(&self.text, self.anchor.max(self.head))
    }
    fn update_text(&mut self, text: String) {
        // Appends during streaming preserve selection. Replaced content must not
        // silently change what an old selection would copy.
        if !text.starts_with(&self.text) {
            self.anchor = 0;
            self.head = 0;
            self.dragging = false;
        }
        self.text = text;
    }
}

pub fn plain(id: ElementId, text: &str) -> AnyElement {
    let mut builder = SelectionBuilder::default();
    let child = builder.text(text.to_string(), None);
    builder.finish(id, vec![child])
}

#[derive(Default)]
pub struct SelectionBuilder {
    text: String,
    handle: Handle,
    search: Option<String>,
    actions: Option<SelectionSink>,
    context_menu: Option<ContextMenuSink>,
}

impl SelectionBuilder {
    pub fn with_search(search: Option<&str>) -> Self {
        Self { search: search.filter(|query| !query.is_empty()).map(str::to_lowercase), ..Self::default() }
    }

    /// Barra de ações abaixo da seleção; sem sink o grupo fica só de leitura.
    pub fn with_actions(mut self, actions: SelectionSink) -> Self {
        self.actions = Some(actions);
        self
    }

    /// Menu de contexto no clique direito sobre o texto selecionável.
    pub fn with_context_menu(mut self, context_menu: ContextMenuSink) -> Self {
        self.context_menu = Some(context_menu);
        self
    }

    pub fn text(&mut self, text: String, runs: Option<Vec<TextRun>>) -> AnyElement {
        if !self.text.is_empty() {
            self.text.push('\n');
        }
        let offset = self.text.len();
        self.text.push_str(&text);
        SelectedText {
            text: text.into(),
            runs,
            offset,
            handle: self.handle.clone(),
            styled: None,
            search: self.search.clone(),
        }
        .into_any_element()
    }
    pub fn finish(self, id: ElementId, children: Vec<AnyElement>) -> AnyElement {
        SelectionGroup {
            id,
            text: self.text,
            handle: self.handle,
            children,
            actions: self.actions,
            context_menu: self.context_menu,
        }
        .into_any_element()
    }
}

#[derive(IntoElement)]
struct SelectionGroup {
    id: ElementId,
    text: String,
    handle: Handle,
    children: Vec<AnyElement>,
    actions: Option<SelectionSink>,
    context_menu: Option<ContextMenuSink>,
}

impl RenderOnce for SelectionGroup {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let selection =
            window.use_keyed_state((self.id.clone(), "selection"), cx, |_, cx| Selection {
                text: String::new(),
                anchor: 0,
                head: 0,
                dragging: false,
                focus: cx.focus_handle(),
            });
        selection.update(cx, |state, _| state.update_text(self.text));
        *self.handle.borrow_mut() = Some(selection.clone());
        // Com `track_focus` explícito o `tab_index` do Div não vale: o handle
        // precisa carregar o tab stop.
        let focus = selection.read(cx).focus.clone().tab_stop(true).tab_index(0);
        let select_all = selection.clone();
        let dismiss = selection.clone();
        let context_selection = selection.clone();
        // A barra só existe com um trecho real e depois do mouse-up: durante
        // o arrasto ela mexeria no layout sob o cursor.
        let (show_actions, snippet) = {
            let state = selection.read(cx);
            let range = state.range();
            let show = self.actions.is_some()
                && !state.dragging
                && !range.is_empty()
                && !state.text[range.clone()].trim().is_empty();
            let snippet = if show {
                state.text[range].to_string()
            } else {
                String::new()
            };
            (show, snippet)
        };
        let actions = if show_actions {
            self.actions
                .map(|sink| selection_actions(self.id.clone(), sink, selection.clone(), snippet))
        } else {
            None
        };
        div()
            .test_probe(|| format!("selection-{}", self.id), || serde_json::json!({
                "text": selection.read(cx).text,
            }))
            .id(self.id)
            .w_full()
            .flex()
            .flex_col()
            .gap(px(theme::S2))
            .key_context("DishSelection")
            .track_focus(&focus)
            .tab_index(0)
            .focus(|s| s.bg(theme::wash(theme::accent(), 0.04)))
            .on_action(move |_: &CopySelection, _, cx| {
                let state = selection.read(cx);
                let range = state.range();
                if !range.is_empty() {
                    cx.write_to_clipboard(ClipboardItem::new_string(state.text[range].to_string()));
                }
            })
            .when_some(self.context_menu, move |el, sink| {
                el.on_mouse_down(MouseButton::Right, move |event: &MouseDownEvent, window, cx| {
                    let selected = {
                        let state = context_selection.read(cx);
                        let range = state.range();
                        (!range.is_empty()).then(|| state.text[range].to_string())
                    };
                    cx.stop_propagation();
                    sink(event.position, selected, window, cx);
                })
            })
            .on_action(move |_: &SelectAllText, _, cx| {
                select_all.update(cx, |state, cx| {
                    state.anchor = 0;
                    state.head = state.text.len();
                    cx.notify();
                });
            })
            .on_key_down(move |event, window, cx| {
                if event.keystroke.key == "tab" {
                    if event.keystroke.modifiers.shift {
                        window.focus_prev(cx);
                    } else {
                        window.focus_next(cx);
                    }
                    cx.stop_propagation();
                }
            })
            .on_action(move |_: &super::Dismiss, _, cx| {
                if dismiss.read(cx).range().is_empty() {
                    cx.propagate();
                } else {
                    dismiss.update(cx, |state, cx| {
                        state.anchor = 0;
                        state.head = 0;
                        state.dragging = false;
                        cx.notify();
                    });
                }
            })
            .on_key_down(|event, window, cx| {
                if event.keystroke.key == "tab" {
                    if event.keystroke.modifiers.shift {
                        window.focus_prev(cx);
                    } else {
                        window.focus_next(cx);
                    }
                    cx.stop_propagation();
                }
            })
            .children(self.children)
            .children(actions)
    }
}

/// Barra fixa abaixo do trecho. Os ids levam o id do grupo para dois grupos
/// com seleção não colidirem nas sondas de pintura.
fn selection_actions(
    id: ElementId,
    sink: SelectionSink,
    selection: Entity<Selection>,
    snippet: String,
) -> AnyElement {
    let probe_id = format!("selection-actions-{id}");
    let buttons = SelectionAction::ALL.into_iter().map(|action| {
        let selection = selection.clone();
        let sink = sink.clone();
        let button_id = SharedString::from(format!("selection-action-{}-{}", action.slug(), id));
        div()
            .id(button_id.clone())
            .px(px(theme::S2))
            .py(px(2.))
            .rounded(theme::r_small())
            .border_1()
            .border_color(theme::line_soft())
            .bg(theme::surface_2())
            .text_size(px(theme::TEXT_MICRO))
            .text_color(theme::dim())
            .cursor_pointer()
            .hover(|style| style.bg(theme::hover()).text_color(theme::text()))
            .on_click(move |_event: &ClickEvent, window: &mut Window, cx: &mut App| {
                let snippet = {
                    let state = selection.read(cx);
                    let range = state.range();
                    state.text[range].to_string()
                };
                sink(action, &snippet, window, cx);
                selection.update(cx, |state, cx| {
                    state.anchor = 0;
                    state.head = 0;
                    state.dragging = false;
                    cx.notify();
                });
            })
            .test_probe(move || button_id.to_string(), || serde_json::json!({}))
            .child(action.label())
    });
    div()
        .id(SharedString::from(probe_id.clone()))
        .flex()
        .flex_row()
        .gap(px(theme::S2))
        .pt(px(theme::S1))
        .test_probe(
            move || probe_id,
            move || {
                serde_json::json!({
                    "actions": ["review", "summarize", "translate"],
                    "text": snippet,
                })
            },
        )
        .children(buttons)
        .into_any_element()
}

struct SelectedText {
    text: SharedString,
    runs: Option<Vec<TextRun>>,
    offset: usize,
    handle: Handle,
    styled: Option<StyledText>,
    search: Option<String>,
}

impl IntoElement for SelectedText {
    type Element = Self;
    fn into_element(self) -> Self {
        self
    }
}

/// Split only at UTF-8 boundaries, retaining Markdown fonts and backgrounds
/// outside the selected span.
fn highlighted_runs(runs: Vec<TextRun>, range: Range<usize>, color: Hsla) -> Vec<TextRun> {
    let mut result = Vec::new();
    let mut offset = 0;
    for run in runs {
        let end = offset + run.len;
        let start_selected = range.start.max(offset).min(end);
        let end_selected = range.end.max(start_selected).min(end);
        for (from, to, selected) in [
            (offset, start_selected, false),
            (start_selected, end_selected, true),
            (end_selected, end, false),
        ] {
            if from < to {
                let mut part = run.clone();
                part.len = to - from;
                if selected {
                    part.background_color = Some(color);
                }
                result.push(part);
            }
        }
        offset = end;
    }
    result
}

/// Apply sorted search spans in one pass rather than splitting every run once
/// per match (which is quadratic on long, repetitive tool output).
fn search_runs(runs: Vec<TextRun>, ranges: &[Range<usize>], color: Hsla) -> Vec<TextRun> {
    let mut result = Vec::new();
    let mut offset = 0;
    let mut index = 0;
    for run in runs {
        let end = offset + run.len;
        while offset < end {
            while ranges.get(index).is_some_and(|range| range.end <= offset) { index += 1; }
            let (next, highlighted) = match ranges.get(index) {
                Some(range) if range.start <= offset => (range.end.min(end), true),
                Some(range) => (range.start.min(end), false),
                None => (end, false),
            };
            let mut part = run.clone();
            part.len = next - offset;
            if highlighted { part.background_color = Some(color); }
            result.push(part);
            offset = next;
        }
    }
    result
}

impl Element for SelectedText {
    type RequestLayoutState = ();
    type PrepaintState = Hitbox;
    fn id(&self) -> Option<ElementId> {
        None
    }
    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }
    fn request_layout(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let range = self
            .handle
            .borrow()
            .as_ref()
            .map(|entity| entity.read(cx).range())
            .unwrap_or(0..0);
        let local = range.start.saturating_sub(self.offset).min(self.text.len())
            ..range.end.saturating_sub(self.offset).min(self.text.len());
        let runs = self
            .runs
            .take()
            .unwrap_or_else(|| vec![window.text_style().to_run(self.text.len())]);
        let mut runs = runs;
        if let Some(query) = &self.search {
            runs = search_runs(runs, &crate::content_search::match_ranges(&self.text, query), theme::wash(theme::accent(), 0.22));
        }
        let runs = highlighted_runs(runs, local, theme::wash(theme::accent(), 0.35));
        let mut styled = StyledText::new(self.text.clone()).with_runs(runs);
        let layout = styled.request_layout(id, inspector, window, cx);
        self.styled = Some(styled);
        layout
    }
    fn prepaint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        state: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Hitbox {
        if let Some(styled) = self.styled.as_mut() {
            styled.prepaint(id, inspector, bounds, state, window, cx);
        }
        window.insert_hitbox(bounds, HitboxBehavior::Normal)
    }
    fn paint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        state: &mut (),
        hitbox: &mut Hitbox,
        window: &mut Window,
        cx: &mut App,
    ) {
        let Some(styled) = self.styled.as_mut() else {
            return;
        };
        styled.paint(id, inspector, bounds, state, &mut (), window, cx);
        let layout = styled.layout().clone();
        let Some(selection) = self.handle.borrow().clone() else {
            return;
        };
        let offset = self.offset;
        let len = self.text.len();
        window.set_cursor_style(CursorStyle::IBeam, hitbox);
        window.on_mouse_event({
            let selection = selection.clone();
            let layout = layout.clone();
            let hitbox = hitbox.clone();
            move |event: &MouseDownEvent, phase, window, cx| {
                if phase != DispatchPhase::Bubble
                    || event.button != MouseButton::Left
                    || !hitbox.is_hovered(window)
                {
                    return;
                }
                let index = offset
                    + layout
                        .index_for_position(event.position)
                        .unwrap_or_else(|index| index)
                        .min(len);
                selection.update(cx, |state, cx| {
                    state.focus.focus(window, cx);
                    match event.click_count {
                        2 => {
                            let range = word(&state.text, index);
                            state.anchor = range.start;
                            state.head = range.end;
                        }
                        // 4+ clicks stay on the line instead of jumping back to a word.
                        3.. => {
                            let range = line(&state.text, index);
                            state.anchor = range.start;
                            state.head = range.end;
                        }
                        _ => {
                            if !event.modifiers.shift {
                                state.anchor = index;
                            }
                            state.head = index;
                        }
                    }
                    state.dragging = true;
                    cx.notify();
                });
                cx.stop_propagation();
            }
        });
        window.on_mouse_event({
            let selection = selection.clone();
            let hitbox = hitbox.clone();
            move |event: &MouseMoveEvent, phase, window, cx| {
                if phase != DispatchPhase::Bubble
                    || event.pressed_button != Some(MouseButton::Left)
                    || !hitbox.is_hovered(window)
                {
                    return;
                }
                let index = offset
                    + layout
                        .index_for_position(event.position)
                        .unwrap_or_else(|index| index)
                        .min(len);
                selection.update(cx, |state, cx| {
                    if state.dragging {
                        state.head = index;
                        cx.notify();
                    }
                });
            }
        });
        window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
            if phase == DispatchPhase::Bubble && event.button == MouseButton::Left {
                selection.update(cx, |state, cx| {
                    // O mouse-up encerra o arrasto; sem notificar, a barra
                    // dependeria de outro frame para aparecer.
                    if state.dragging {
                        state.dragging = false;
                        cx.notify();
                    }
                });
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::{boundary, highlighted_runs, line, word, SelectionAction, SelectionBuilder};
    use crate::theme;
    use gpui::{Font, TextRun};
    #[test]
    fn unicode_word_selection() {
        assert_eq!(word("ação e café", 2), 0..6);
        assert_eq!(word("ação e café", 10), 9..14);
        assert_eq!(boundary("😀á", 3), 0);
    }
    #[test]
    fn line_selection_follows_newlines() {
        assert_eq!(line("abc def", 4), 0..7);
        let text = "um\ndois\ntrês";
        assert_eq!(line(text, 1), 0..3);
        assert_eq!(line(text, 5), 3..8);
        assert_eq!(line(text, 9), 8..text.len());
    }
    #[test]
    fn line_selection_of_empty_text_is_empty() {
        assert_eq!(line("", 0), 0..0);
        assert_eq!(line("", 5), 0..0);
    }
    #[test]
    fn line_selection_snaps_to_char_boundaries() {
        // "ação" = 6 bytes, `\n` at 6, emoji 7..11, "á" 11..13.
        let text = "ação\n😀á";
        assert_eq!(line(text, 2), 0..7);
        assert_eq!(line(text, 9), 7..13);
    }
    #[test]
    fn offset_on_newline_belongs_to_previous_line() {
        assert_eq!(line("um\ndois", 2), 0..3);
    }
    #[test]
    fn selection_highlight_preserves_runs() {
        let font = Font {
            family: "test".into(),
            ..Default::default()
        };
        let runs = vec![TextRun {
            len: 6,
            font,
            color: theme::text(),
            ..Default::default()
        }];
        let result = highlighted_runs(runs, 1..5, theme::accent());
        assert_eq!(
            result.iter().map(|r| r.len).collect::<Vec<_>>(),
            vec![1, 4, 1]
        );
        assert_eq!(result[1].background_color, Some(theme::accent()));
        assert_eq!(result[0].background_color, None);
    }
    #[test]
    fn search_spans_preserve_markdown_runs_and_total_length() {
        let runs = vec![TextRun { len: 6, color: theme::text(), ..Default::default() },
            TextRun { len: 8, color: theme::dim(), ..Default::default() }];
        let result = super::search_runs(runs, &[1..3, 5..10, 12..14], theme::accent());
        assert_eq!(result.iter().map(|run| run.len).sum::<usize>(), 14);
        assert_eq!(result.iter().filter(|run| run.background_color.is_some()).map(|run| run.len).sum::<usize>(), 9);
        assert_eq!(result.last().unwrap().color, theme::dim());
    }

    #[test]
    fn selection_actions_build_trimmed_prompts() {
        let snippet = "  Primeiro parágrafo  \n";
        assert_eq!(
            SelectionAction::Review.prompt(snippet),
            "Revise este texto:\n\nPrimeiro parágrafo"
        );
        assert_eq!(
            SelectionAction::Summarize.prompt(snippet),
            "Resuma este texto:\n\nPrimeiro parágrafo"
        );
        assert_eq!(
            SelectionAction::Translate.prompt(snippet),
            "Traduza este texto:\n\nPrimeiro parágrafo"
        );
        assert_eq!(
            SelectionAction::ALL.map(SelectionAction::label),
            ["Revisar", "Resumir", "Traduzir"]
        );
        assert_eq!(
            SelectionAction::ALL.map(SelectionAction::slug),
            ["review", "summarize", "translate"]
        );
    }

    #[test]
    fn blocks_share_plain_text_offsets() {
        let mut builder = SelectionBuilder::default();
        builder.text("ação".into(), None);
        builder.text("código\nlinha".into(), None);
        assert_eq!(builder.text, "ação\ncódigo\nlinha");
        assert_eq!(&builder.text[0..6], "ação");
    }
}
