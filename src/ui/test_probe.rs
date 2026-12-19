//! Read-only UI observations for synthetic desktop tests. Inert unless
//! DISH_TEST_UI_LOG is explicitly set before startup; never handles commands.
//! Geometry comes from paint (not speculative layout), including scroll clips.
use gpui::{prelude::*, *};
use serde_json::{Value, json};
use std::io::Write;
use std::sync::{OnceLock, mpsc};

static SINK: OnceLock<Option<mpsc::Sender<Value>>> = OnceLock::new();
static TRACE_NAV_HOVER: OnceLock<bool> = OnceLock::new();

/// Called before GPUI starts: file creation and all writes stay off the UI loop.
/// A fresh, private file prevents accidentally overwriting an existing log.
/// Smokes relançam o processo no MESMO caminho de log: se o arquivo já existe,
/// o modo append mantém as sondas vivas nas sessões seguintes — `create_new`
/// as matava a partir do segundo launch (traces lidos ficavam velhos).
pub fn init() {
    SINK.get_or_init(|| {
        let path = std::env::var_os("DISH_TEST_UI_LOG")?;
        let mut options = std::fs::OpenOptions::new();
        options.write(true).append(true).create(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = match options.open(path) {
            Ok(file) => file,
            Err(error) => {
                crate::logging::warn(format_args!("dish: DISH_TEST_UI_LOG: {error}"));
                return None;
            }
        };
        let (sender, receiver) = mpsc::channel::<Value>();
        match std::thread::Builder::new().name("dish-test-ui".into()).spawn(move || {
            let mut file = file;
            for observation in receiver {
                let result = serde_json::to_writer(&mut file, &observation)
                    .map_err(std::io::Error::other)
                    .and_then(|()| file.write_all(b"\n"));
                if let Err(error) = result {
                    crate::logging::warn(format_args!("dish: DISH_TEST_UI_LOG write: {error}"));
                    break;
                }
            }
        }) {
            Ok(_) => Some(sender),
            Err(error) => {
                crate::logging::warn(format_args!("dish: DISH_TEST_UI_LOG thread: {error}"));
                None
            }
        }
    });
}

/// Verdadeiro apenas quando `DISH_TEST_UI_LOG` está ativo na sessão atual.
pub fn active() -> bool {
    SINK.get().and_then(Option::as_ref).is_some()
}

/// Registra um evento de fluxo (estado, resultado), não uma medição de pintura.
/// A sonda continua inerte sem `DISH_TEST_UI_LOG`; sem UI, nenhum id ou JSON é
/// alocado. O formato imita uma observação normal para reutilizar o leitor.
pub fn record(id: impl Into<String>, data: Value) {
    let Some(sender) = SINK.get().and_then(Option::as_ref) else {
        return;
    };
    let _ = sender.send(json!({
        "id": id.into(),
        "bounds": [0.0, 0.0, 0.0, 0.0],
        "visible": [0.0, 0.0, 0.0, 0.0],
        "data": data,
    }));
}

/// Attach an invisible, non-interactive measurement to an existing element.
/// Closures are lazy: normal sessions allocate no ids, JSON, or extra elements.
pub trait TestProbe: ParentElement + Styled + Sized {
    fn test_probe(self, id: impl FnOnce() -> String, data: impl FnOnce() -> Value) -> Self {
        let Some(sender) = SINK.get().and_then(Option::as_ref) else { return self; };
        let sender = sender.clone();
        let id = id();
        let data = data();
        self.child(
            canvas(|_, _, _| {}, move |bounds, _, window, _| {
                let clip = bounds.intersect(&window.content_mask().bounds);
                // send queues bytes for the writer thread; no filesystem I/O here.
                if let Err(error) = sender.send(json!({
                    "id": id, "bounds": rect(bounds), "visible": rect(clip), "data": data,
                })) {
                    crate::logging::warn(format_args!("dish: DISH_TEST_UI_LOG disconnected: {error}"));
                }
            }).absolute().size_full(),
        )
    }
}
impl<T: ParentElement + Styled> TestProbe for T {}

fn rect(bounds: Bounds<Pixels>) -> [f32; 4] {
    [
        f32::from(bounds.origin.x),
        f32::from(bounds.origin.y),
        f32::from(bounds.size.width),
        f32::from(bounds.size.height),
    ]
}

/// Observe a div's own GPUI hitbox without inserting another hit target.
pub struct HitboxProbe {
    sender: mpsc::Sender<Value>,
    id: String,
    data: Value,
}

impl HitboxProbe {
    pub fn new(id: impl FnOnce() -> String, data: impl FnOnce() -> Value) -> Option<Self> {
        let sender = SINK.get().and_then(Option::as_ref)?.clone();
        Some(Self {
            sender,
            id: id(),
            data: data(),
        })
    }

    pub fn attach(probe: Option<Self>, element: Stateful<Div>) -> AnyElement {
        match probe {
            Some(probe) => HitboxProbeElement { probe, element }.into_any_element(),
            None => element.into_any_element(),
        }
    }
}

struct HitboxProbeElement {
    probe: HitboxProbe,
    element: Stateful<Div>,
}

impl IntoElement for HitboxProbeElement {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl Element for HitboxProbeElement {
    type RequestLayoutState = <Stateful<Div> as Element>::RequestLayoutState;
    type PrepaintState = Option<Hitbox>;

    fn id(&self) -> Option<ElementId> {
        Element::id(&self.element)
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        self.element.source_location()
    }

    fn request_layout(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        self.element.request_layout(id, inspector, window, cx)
    }

    fn prepaint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        self.element
            .prepaint(id, inspector, bounds, layout, window, cx)
    }

    fn paint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        layout: &mut Self::RequestLayoutState,
        hitbox: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.element
            .paint(id, inspector, bounds, layout, hitbox, window, cx);
        let Some(hitbox) = hitbox else {
            return;
        };
        let bounds = rect(hitbox.bounds);
        let visible = rect(hitbox.bounds.intersect(&hitbox.content_mask.bounds));
        let mut data = self.probe.data.clone();
        data["hovered"] = json!(hitbox.is_hovered(window));
        let _ = self.probe.sender.send(json!({
            "id": self.probe.id,
            "bounds": bounds,
            "visible": visible,
            "data": data,
        }));
        let trace_moves =
            TRACE_NAV_HOVER.get_or_init(|| std::env::var_os("DISH_TEST_NAV_HOVER").is_some());
        if !trace_moves {
            return;
        }
        let sender = self.probe.sender.clone();
        let id = self.probe.id.clone();
        let hitbox = hitbox.clone();
        // Moves within one row need not repaint. Report the same hitbox used
        // by the row's hover style even when GPUI keeps the current frame.
        window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, _| {
            if phase == DispatchPhase::Capture {
                let _ = sender.send(json!({
                    "id": "nav-hover",
                    "bounds": bounds,
                    "visible": visible,
                    "data": {
                        "row": id,
                        "hovered": hitbox.is_hovered(window),
                        "pointer": [f32::from(event.position.x), f32::from(event.position.y)],
                    },
                }));
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::TestProbe;
    use std::cell::Cell;

    #[test]
    fn normal_sessions_do_not_evaluate_probe_payloads() {
        // main/init never runs in unit tests, so no test log is configured.
        let called = Cell::new(false);
        let _ = gpui::div().test_probe(
            || { called.set(true); "probe".into() },
            || { called.set(true); serde_json::json!({}) },
        );
        assert!(!called.get(), "probe payloads must stay lazy without a log");
    }
}
