//! Menu de contexto flutuante compartilhado (botão direito).
//!
//! Centraliza a geometria de âncora no cursor (com clamp nas bordas da janela),
//! a navegação por teclado entre itens habilitados e a aparência das superfícies
//! flutuantes (pasta, composer e resposta da transcrição), mantendo a mesma
//! gramática visual do menu `Ações da sessão`.

use crate::theme;
use crate::ui::icons::{Icon, icon};
use crate::ui::test_probe::TestProbe;
use gpui::prelude::*;
use gpui::*;

/// Largura padrão dos menus de contexto compactos (pasta, composer, resposta).
pub const CONTEXT_MENU_WIDTH: f32 = 248.;

/// Margem mínima em relação às bordas da janela ao ancorar no cursor.
pub const CONTEXT_MENU_MARGIN: f32 = theme::S2;

/// Um item renderizável de menu de contexto.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContextMenuItem {
    pub id: &'static str,
    pub label: String,
    pub shortcut: Option<&'static str>,
    pub icon: Option<Icon>,
    pub enabled: bool,
    pub danger: bool,
}

impl ContextMenuItem {
    pub fn new(id: &'static str, label: impl Into<String>) -> Self {
        Self {
            id,
            label: label.into(),
            shortcut: None,
            icon: None,
            enabled: true,
            danger: false,
        }
    }

    pub fn shortcut(mut self, shortcut: &'static str) -> Self {
        self.shortcut = Some(shortcut);
        self
    }

    pub fn icon(mut self, icon: Icon) -> Self {
        self.icon = Some(icon);
        self
    }

    pub fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }
}

/// Garante que o ponto de âncora fique dentro da viewport com a margem mínima,
/// antes de o `anchored().snap_to_window_with_margin(...)` encaixar o painel
/// inteiro dentro das bordas direita e inferior.
pub fn clamp_anchor(
    position: Point<Pixels>,
    viewport: Size<Pixels>,
    margin: Pixels,
) -> Point<Pixels> {
    let max_x = (viewport.width - margin).max(margin);
    let max_y = (viewport.height - margin).max(margin);
    point(
        position.x.clamp(margin, max_x),
        position.y.clamp(margin, max_y),
    )
}

/// Primeiro item habilitado do menu, para iniciar o destaque do teclado.
pub fn first_enabled_index(enabled: &[bool]) -> Option<usize> {
    enabled.iter().position(|is_enabled| *is_enabled)
}

/// Avança ou recua a seleção entre itens habilitados, dando a volta na lista.
/// Quando nenhum item está habilitado, devolve `None`.
pub fn step_enabled_index(current: usize, delta: isize, enabled: &[bool]) -> Option<usize> {
    let len = enabled.len();
    if len == 0 {
        return None;
    }
    let mut next = current.min(len - 1);
    for _ in 0..len {
        next = (next as isize + delta).rem_euclid(len as isize) as usize;
        if enabled[next] {
            return Some(next);
        }
    }
    None
}

/// Constrói o cartão visual base de um menu de contexto, com foco, oclusão,
/// probe de geometria e bloqueio de eventos internos.
pub fn menu_card(
    id: &'static str,
    probe_data: impl FnOnce() -> serde_json::Value,
    focus: &FocusHandle,
    width: f32,
    window: &Window,
) -> Stateful<Div> {
    div()
        .id(id)
        .relative()
        .test_probe(move || id.to_string(), probe_data)
        .occlude()
        .track_focus(focus)
        .w(px(width))
        .max_w((window.viewport_size().width - px(theme::S4)).max(px(120.)))
        .max_h((window.viewport_size().height - px(theme::S4)).max(px(80.)))
        .overflow_y_scroll()
        .p(px(theme::S1))
        .rounded(theme::r_surface())
        .bg(theme::surface_2())
        .border_1()
        .border_color(theme::line_strong())
        .shadow(theme::shadow_overlay())
        .flex()
        .flex_col()
        .gap(px(theme::S1))
        .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
}

/// Constrói uma linha de item de menu de contexto, com estado desabilitado,
/// hover, foco de teclado, atalho opcional e probe de pintura.
pub fn menu_row(
    probe_prefix: &'static str,
    item: &ContextMenuItem,
    selected: bool,
    on_activate: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let enabled = item.enabled;
    let color = if !enabled {
        theme::faint()
    } else if item.danger {
        theme::danger()
    } else {
        theme::text()
    };
    let icon_color = if !enabled {
        theme::faint()
    } else if item.danger {
        theme::danger()
    } else {
        theme::dim()
    };
    let item_id = SharedString::from(format!("{probe_prefix}-{}", item.id));
    let probe_id = item_id.to_string();
    let probe_label = item.label.clone();
    let probe_key = item.id;
    let mut row = div()
        .id(item_id)
        .relative()
        .test_probe(
            move || probe_id,
            move || {
                serde_json::json!({
                    "action": probe_key,
                    "label": probe_label,
                    "enabled": enabled,
                    "selected": enabled && selected,
                })
            },
        )
        .flex_none()
        .px(px(theme::S3))
        .py(px(theme::S2))
        .rounded(theme::r_control())
        .flex()
        .flex_row()
        .items_center()
        .gap(px(theme::S2 + 2.))
        .when(enabled, |el| {
            el.cursor_pointer().hover(|style| style.bg(theme::hover()))
        })
        .when(enabled && selected, |el| {
            el.bg(theme::hover()).shadow(theme::focus_ring())
        })
        .on_click(move |event: &ClickEvent, window, cx| {
            cx.stop_propagation();
            if enabled {
                on_activate(event, window, cx);
            }
        });
    if let Some(kind) = item.icon {
        row = row.child(icon(kind, 14., icon_color));
    }
    row = row.child(
        div()
            .flex_1()
            .min_w(px(0.))
            .truncate()
            .text_size(px(theme::text_sm()))
            .text_color(color)
            .child(SharedString::from(item.label.clone())),
    );
    if let Some(shortcut) = item.shortcut {
        row = row.child(
            div()
                .flex_none()
                .font_family(theme::font_mono())
                .text_size(px(theme::text_xs()))
                .text_color(theme::faint())
                .child(shortcut),
        );
    }
    row
}

/// Ancora o menu flutuante na posição do cursor com clamp automático às bordas
/// da janela, sempre acima do conteúdo regular.
pub fn anchored_layer(
    anchor: Point<Pixels>,
    corner: Anchor,
    window: &Window,
    card: impl IntoElement,
) -> AnyElement {
    let clamped = clamp_anchor(anchor, window.viewport_size(), px(CONTEXT_MENU_MARGIN));
    deferred(
        anchored()
            .position(clamped)
            .anchor(corner)
            .snap_to_window_with_margin(px(CONTEXT_MENU_MARGIN))
            .child(card),
    )
    .with_priority(2)
    .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::{clamp_anchor, first_enabled_index, step_enabled_index};
    use gpui::{point, px, size};

    #[test]
    fn clamp_anchor_keeps_cursor_inside_window_margins() {
        let viewport = size(px(1200.), px(800.));
        assert_eq!(
            clamp_anchor(point(px(2.), px(3.)), viewport, px(8.)),
            point(px(8.), px(8.))
        );
        assert_eq!(
            clamp_anchor(point(px(1199.), px(799.)), viewport, px(8.)),
            point(px(1192.), px(792.))
        );
        assert_eq!(
            clamp_anchor(point(px(300.), px(250.)), viewport, px(8.)),
            point(px(300.), px(250.))
        );
    }

    #[test]
    fn clamp_anchor_handles_tiny_viewports_without_panic() {
        let tiny = size(px(4.), px(4.));
        assert_eq!(
            clamp_anchor(point(px(20.), px(20.)), tiny, px(8.)),
            point(px(8.), px(8.))
        );
    }

    #[test]
    fn first_and_step_enabled_skip_disabled_items_and_wrap() {
        let enabled = [false, false, true, true];
        assert_eq!(first_enabled_index(&enabled), Some(2));
        assert_eq!(step_enabled_index(2, 1, &enabled), Some(3));
        assert_eq!(step_enabled_index(3, 1, &enabled), Some(2));
        assert_eq!(step_enabled_index(2, -1, &enabled), Some(3));

        let single = [false, true, false];
        assert_eq!(first_enabled_index(&single), Some(1));
        assert_eq!(step_enabled_index(1, 1, &single), Some(1));
        assert_eq!(step_enabled_index(1, -1, &single), Some(1));

        let none = [false, false];
        assert_eq!(first_enabled_index(&none), None);
        assert_eq!(step_enabled_index(0, 1, &none), None);
        assert_eq!(step_enabled_index(0, 1, &[]), None);
    }
}
