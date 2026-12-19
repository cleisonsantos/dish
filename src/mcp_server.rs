//! Servidor MCP stdio independente da janela, com leituras de disco.
use serde_json::{json, Value};
use std::io::{self, Write};

// Confirmado em pi-mcp/dist/protocol/types.js, incluído no Pi 1.5.0.
const PROTOCOL: &str = "2024-11-05";
const PREFERENCE_FIELDS: &[&str] = &[
    "details_open",
    "navigation_open",
    "show_thinking",
    "generated_titles",
    "completion_sound",
    "hidden_models",
    "pinned_sessions",
    "session_order",
    "session_layout",
    "project_order",
    "appearance",
    "reduce_motion",
    "theme",
    "pi_auto_check",
    "pi_auto_install",
    "update_policy",
];
const TOOLS: &[(&str, &str)] = &[
    (
        "dish_status",
        "Estado do Dish a partir do disco, sem janela.",
    ),
    ("dish_preferences", "Preferências permitidas do Dish."),
    (
        "dish_sessions",
        "Sessões salvas, sem conteúdo das mensagens.",
    ),
    (
        "dish_providers",
        "Provedores disponíveis e seu estado de configuração.",
    ),
    (
        "dish_settings_sections",
        "Seções das configurações do Dish.",
    ),
    (
        "dish_session_new",
        "Abre uma nova sessão na janela do Dish já aberta, numa pasta, com prompt inicial opcional.",
    ),
    (
        "dish_sessions_create",
        "Cria até 4 sessões novas em série na janela do Dish já aberta, cada uma numa pasta com prompt inicial opcional. A resposta sai quando o lote termina.",
    ),
    (
        "dish_open_settings",
        "Abre uma seção das Configurações na janela do Dish já aberta.",
    ),
    (
        "dish_preferences_set",
        "Altera uma preferência de interface na janela do Dish já aberta.",
    ),
    (
        "dish_session_trash",
        "Move uma sessão salva para a lixeira do Dish, com confirmação na janela aberta e Desfazer por 10 segundos. A chamada espera a decisão do usuário na janela (até 2 minutos).",
    ),
];

/// Preferências booleanas aceitas por `dish_preferences_set` (as mesmas da
/// whitelist de `preferences_set` no socket de controle).
const BOOL_PREFERENCES: &[&str] = &[
    "details_open",
    "navigation_open",
    "show_thinking",
    "generated_titles",
    "completion_sound",
    "completion_notification",
    "reduce_motion",
];

fn tools() -> Value {
    json!({"tools": TOOLS.iter().map(|(name, description)| {
        let (properties, required) = if *name == "dish_sessions" {
            (json!({"cwd":{"type":"string"},"limit":{"type":"integer","minimum":1,"maximum":500,"default":50}}), json!([]))
        } else if *name == "dish_session_new" {
            (json!({"cwd":{"type":"string"},"prompt":{"type":"string"}}), json!(["cwd"]))
        } else if *name == "dish_sessions_create" {
            (json!({
                "sessions": {
                    "type": "array",
                    "minItems": 1,
                    "maxItems": 4,
                    "items": {
                        "type": "object",
                        "properties": {
                            "cwd": {"type": "string"},
                            "prompt": {"type": "string"}
                        },
                        "required": ["cwd"],
                        "additionalProperties": false
                    }
                }
            }), json!(["sessions"]))
        } else if *name == "dish_session_trash" {
            (json!({"path":{"type":"string"}}), json!(["path"]))
        } else if *name == "dish_open_settings" {
            let sections = crate::settings::Section::ALL.iter().map(|section| section.id()).collect::<Vec<_>>();
            (json!({"section":{"type":"string","enum":sections}}), json!(["section"]))
        } else if *name == "dish_preferences_set" {
            let names = BOOL_PREFERENCES.iter().copied().chain(["completion_sound_volume"]).collect::<Vec<_>>();
            (json!({"name":{"type":"string","enum":names},"value":{"type":["boolean","integer"],"description":"booleano; inteiro 0 a 100 para completion_sound_volume"}}), json!(["name","value"]))
        } else { (json!({}), json!([])) };
        let read_only = matches!(*name, "dish_status" | "dish_preferences" | "dish_sessions" | "dish_providers" | "dish_settings_sections");
        json!({"name":name,"description":description,
            "inputSchema":{"type":"object","properties":properties,"required":required,"additionalProperties":false},
            "annotations":{"readOnlyHint":read_only}})
    }).collect::<Vec<_>>()})
}

/// `dish_session_new` (#176): fala com a janela viva pelo socket de
/// controle. Argumento inválido morre antes de tocar no socket; falha de
/// conexão vira erro com o comando equivalente para abrir à mão.
fn session_new_call(arguments: &serde_json::Map<String, Value>) -> Value {
    let Some(cwd) = arguments.get("cwd").and_then(Value::as_str) else {
        return tool_error("Parâmetro cwd é obrigatório.");
    };
    if cwd.trim().is_empty() {
        return tool_error("Parâmetro cwd é obrigatório.");
    }
    let prompt = arguments.get("prompt").and_then(Value::as_str);
    match crate::control::request_session_new(cwd, prompt) {
        Ok(result) => gui_ok(result),
        Err(crate::control::SessionNewError::Connection(detail)) => tool_error(&format!(
            "Não foi possível falar com o Dish em execução: {detail}. Comando equivalente: {}",
            equivalent_command(cwd, prompt)
        )),
        Err(crate::control::SessionNewError::Server(message)) => tool_error(&message),
    }
}

/// `dish_sessions_create`: valida a lista inteira antes de tocar no socket;
/// o lote abre em série na janela e a resposta sai quando ele termina.
fn sessions_create_call(arguments: &serde_json::Map<String, Value>) -> Value {
    let Some(sessions) = arguments.get("sessions").and_then(Value::as_array) else {
        return tool_error("Parâmetro sessions inválido.");
    };
    if sessions.is_empty() || sessions.len() > 4 {
        return tool_error("Envie de 1 a 4 sessões por pedido.");
    }
    let invalid = || tool_error("Parâmetro sessions inválido.");
    let mut items: Vec<(String, Option<String>)> = Vec::with_capacity(sessions.len());
    for item in sessions {
        let Some(item) = item.as_object() else {
            return invalid();
        };
        if item
            .keys()
            .any(|key| !["cwd", "prompt"].contains(&key.as_str()))
        {
            return invalid();
        }
        let Some(cwd) = item
            .get("cwd")
            .and_then(Value::as_str)
            .filter(|cwd| !cwd.trim().is_empty())
        else {
            return invalid();
        };
        let prompt = match item.get("prompt") {
            None | Some(Value::Null) => None,
            Some(Value::String(prompt)) => Some(prompt.clone()),
            Some(_) => return invalid(),
        };
        items.push((cwd.to_string(), prompt));
    }
    match crate::control::request_sessions_create(&items) {
        Ok(result) => gui_ok(result),
        Err(crate::control::SessionNewError::Connection(detail)) => {
            let commands = items
                .iter()
                .map(|(cwd, prompt)| equivalent_command(cwd, prompt.as_deref()))
                .collect::<Vec<_>>()
                .join("; ");
            tool_error(&format!(
                "Não foi possível falar com o Dish em execução: {detail}. Comandos equivalentes: {commands}"
            ))
        }
        Err(crate::control::SessionNewError::Server(message)) => tool_error(&message),
    }
}

/// `dish_session_trash`: valida o caminho antes de tocar no socket. A
/// resposta só sai depois de o usuário decidir na janela (ou cancelar).
fn session_trash_call(arguments: &serde_json::Map<String, Value>) -> Value {
    let invalid = || tool_error("Parâmetro path inválido.");
    let Some(path) = arguments.get("path").and_then(Value::as_str) else {
        return invalid();
    };
    if path.trim().is_empty() {
        return invalid();
    }
    match crate::control::request_session_trash(path) {
        Ok(result) => gui_ok(result),
        Err(error) => gui_error(error),
    }
}

/// Envelope das ferramentas que falaram com a janela viva (`source: gui`).
fn gui_ok(result: Value) -> Value {
    let mut fields = match result {
        Value::Object(object) => object,
        other => serde_json::Map::from_iter([("data".to_string(), other)]),
    };
    fields.insert("source".to_string(), json!("gui"));
    fields.insert("gui".to_string(), json!(true));
    json!({"isError":false,"content":[{"type":"text","text":Value::Object(fields).to_string()}]})
}

fn gui_error(error: crate::control::SessionNewError) -> Value {
    match error {
        crate::control::SessionNewError::Connection(detail) => tool_error(&format!(
            "Não foi possível falar com o Dish em execução: {detail}. Abra o Dish e tente de novo."
        )),
        crate::control::SessionNewError::Server(message) => tool_error(&message),
    }
}

/// `dish_open_settings`: valida a seção antes de tocar no socket.
fn open_settings_call(arguments: &serde_json::Map<String, Value>) -> Value {
    let Some(section) = arguments.get("section") else {
        return tool_error("Parâmetro section é obrigatório.");
    };
    let Some(section) = section
        .as_str()
        .filter(|section| crate::settings::Section::from_id(section).is_some())
    else {
        return tool_error("Parâmetro section inválido.");
    };
    match crate::control::request_settings_open(section) {
        Ok(result) => gui_ok(result),
        Err(error) => gui_error(error),
    }
}

/// `dish_preferences_set`: valida nome e valor antes de tocar no socket.
fn preferences_set_call(arguments: &serde_json::Map<String, Value>) -> Value {
    let Some(name) = arguments.get("name") else {
        return tool_error("Parâmetro name é obrigatório.");
    };
    let Some(name) = name
        .as_str()
        .filter(|name| BOOL_PREFERENCES.contains(name) || *name == "completion_sound_volume")
    else {
        return tool_error("Preferência desconhecida.");
    };
    let invalid = || tool_error(&format!("Valor inválido para {name}."));
    let Some(value) = arguments.get("value") else {
        return invalid();
    };
    let value = if name == "completion_sound_volume" {
        let volume = match value {
            Value::Number(number) if !number.is_f64() => {
                number.as_i64().filter(|n| (0..=100).contains(n))
            }
            _ => None,
        };
        let Some(volume) = volume else {
            return invalid();
        };
        let Ok(volume) = u8::try_from(volume) else {
            return invalid();
        };
        crate::control::PreferenceValue::Volume(volume)
    } else {
        let Some(value) = value.as_bool() else {
            return invalid();
        };
        crate::control::PreferenceValue::Bool(value)
    };
    match crate::control::request_preferences_set(name, value) {
        Ok(result) => gui_ok(result),
        Err(error) => gui_error(error),
    }
}

/// `dish <pasta>` ou `dish <pasta> "<prompt>"`, com as aspas do prompt
/// escapadas para o comando poder ser colado num shell.
fn equivalent_command(cwd: &str, prompt: Option<&str>) -> String {
    let mut command = format!("dish {}", shell_quote(cwd));
    if let Some(prompt) = prompt.filter(|prompt| !prompt.is_empty()) {
        command.push_str(" \"");
        for ch in prompt.chars() {
            if matches!(ch, '\\' | '"' | '$' | '`') {
                command.push('\\');
            }
            command.push(ch);
        }
        command.push('"');
    }
    command
}

fn shell_quote(value: &str) -> String {
    let bare = !value.is_empty()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_-.,:/@%+=~".contains(&byte));
    if bare {
        return value.to_string();
    }
    let mut quoted = String::from("'");
    for ch in value.chars() {
        if ch == '\'' {
            quoted.push_str("'\\''");
        } else {
            quoted.push(ch);
        }
    }
    quoted.push('\'');
    quoted
}

fn preferences(value: &Value) -> Value {
    Value::Object(
        PREFERENCE_FIELDS
            .iter()
            .filter_map(|name| {
                value
                    .get(*name)
                    .map(|value| ((*name).to_owned(), value.clone()))
            })
            .collect(),
    )
}

fn tool_error(message: &str) -> Value {
    json!({"isError":true,"content":[{"type":"text","text":message}]})
}

fn call(params: &Value) -> Value {
    let Some(params) = params.as_object() else {
        return tool_error("Parâmetros inválidos.");
    };
    if params
        .keys()
        .any(|key| !["name", "arguments", "_meta"].contains(&key.as_str()))
    {
        return tool_error("Parâmetros inválidos.");
    }
    let Some(name) = params.get("name").and_then(Value::as_str) else {
        return tool_error("Nome de ferramenta inválido.");
    };
    if !TOOLS.iter().any(|(tool, _)| *tool == name) {
        return tool_error("Ferramenta desconhecida.");
    }
    let empty = json!({});
    let args = params.get("arguments").unwrap_or(&empty);
    let Some(arguments) = args.as_object() else {
        return tool_error("Argumentos inválidos.");
    };
    let allowed: &[&str] = match name {
        "dish_sessions" => &["cwd", "limit"],
        "dish_session_new" => &["cwd", "prompt"],
        "dish_sessions_create" => &["sessions"],
        "dish_session_trash" => &["path"],
        "dish_open_settings" => &["section"],
        "dish_preferences_set" => &["name", "value"],
        _ => &[],
    };
    if arguments.keys().any(|key| !allowed.contains(&key.as_str())) {
        return tool_error("Argumento desconhecido.");
    }
    if arguments
        .get("cwd")
        .is_some_and(|value| value.as_str().is_none())
        || arguments
            .get("prompt")
            .is_some_and(|value| value.as_str().is_none())
        || arguments
            .get("limit")
            .is_some_and(|value| value.as_u64().is_none_or(|n| !(1..=500).contains(&n)))
    {
        return tool_error("Filtro ou limite inválido.");
    }
    if name == "dish_session_new" {
        return session_new_call(arguments);
    }
    if name == "dish_sessions_create" {
        return sessions_create_call(arguments);
    }
    if name == "dish_session_trash" {
        return session_trash_call(arguments);
    }
    if name == "dish_open_settings" {
        return open_settings_call(arguments);
    }
    if name == "dish_preferences_set" {
        return preferences_set_call(arguments);
    }
    let prefs = crate::preferences::load();
    let data = match name {
        "dish_preferences" => match serde_json::to_value(&prefs) {
            Ok(value) => preferences(&value),
            Err(_) => return tool_error("Não foi possível ler as preferências."),
        },
        "dish_status" => {
            let pi_version = match crate::providers::probe() {
                crate::providers::Probed::Ready(snapshot) => snapshot.pi_version,
                crate::providers::Probed::Unavailable(_) => None,
            };
            json!({"version":crate::version::release_version(),"pi_version":pi_version,
                "control_protocol":null,"gui":false,"cwd":null,"session":null,
                "settings_section":null,"appearance":prefs.appearance,"theme":prefs.theme,"model":null})
        }
        "dish_sessions" => {
            let Ok(cwd) = std::env::current_dir() else {
                return tool_error("Não foi possível localizar a pasta atual.");
            };
            let filter = args.get("cwd").and_then(Value::as_str);
            let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(50) as usize;
            let sessions =
                crate::sessions::discover_cached(&crate::sessions::roots(&cwd, &[]), &[]);
            json!({"sessions":sessions.into_iter().filter(|session|
                filter.is_none_or(|filter| session.cwd == std::path::Path::new(filter))
            ).take(limit).map(|session| json!({
                "path":session.path,"cwd":session.cwd,"title":session.title,"named":session.named,
                "modified":session.modified.duration_since(std::time::UNIX_EPOCH).ok().map(|d| d.as_secs()),
                "open":false,"running":false,"pinned":prefs.pinned_sessions.contains(&session.path)
            })).collect::<Vec<_>>()})
        }
        "dish_providers" => match crate::providers::probe() {
            crate::providers::Probed::Ready(snapshot) => {
                json!({"providers": snapshot.providers.into_iter().map(|provider| json!({
                "id":provider.id,"models":provider.models,"configured":provider.configured,
                "source":provider.source.map(|source| match source {
                    crate::providers::Source::Stored => "stored",
                    crate::providers::Source::Runtime => "runtime",
                    crate::providers::Source::Environment => "environment",
                    crate::providers::Source::Fallback => "fallback",
                    crate::providers::Source::ModelsJsonKey | crate::providers::Source::ModelsJsonCommand => "models_json",
                    crate::providers::Source::Unknown => "unknown",
                })
            })).collect::<Vec<_>>()})
            }
            // Não encaminhar diagnóstico de subprocesso nem valores desconhecidos.
            crate::providers::Probed::Unavailable(_) => {
                return tool_error("Não foi possível consultar os provedores do Pi.")
            }
        },
        "dish_settings_sections" => json!({"sections": sections()}),
        _ => return tool_error("Ferramenta desconhecida."),
    };
    json!({"isError":false,"content":[{"type":"text","text":json!({"source":"disk","gui":false,"data":data}).to_string()}]})
}

fn sections() -> Vec<Value> {
    use crate::settings::Section;
    Section::ALL
        .iter()
        .map(|section| {
            let description = match section {
                Section::App => "Comportamento e atualizações do aplicativo.",
                Section::Appearance => "Aparência, tema e movimento.",
                Section::Navigation => "Ordem e organização dos projetos e sessões.",
                Section::Providers => "Provedores disponíveis e configuração.",
                Section::Models => "Visibilidade dos modelos.",
                Section::Mcp => "Servidores MCP configurados no Pi.",
                Section::Sessions => "Sessões salvas por pasta.",
                Section::Keys => "Atalhos de teclado.",
                Section::About => "Versões do Dish e do Pi.",
            };
            json!({"id":section.id(),"description":description})
        })
        .collect()
}

fn rpc_error(id: Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
}

fn dispatch(request: Value) -> Option<Value> {
    let id = request.get("id").cloned();
    if !request.is_object()
        || request.get("jsonrpc") != Some(&json!("2.0"))
        || request.get("method").and_then(Value::as_str).is_none()
        || id
            .as_ref()
            .is_some_and(|id| !id.is_null() && !id.is_string() && !id.is_number())
        || request
            .get("params")
            .is_some_and(|params| !params.is_object() && !params.is_array())
    {
        return Some(rpc_error(Value::Null, -32600, "Requisição inválida."));
    }
    let id = id?; // Notificações não recebem resposta.
    let empty = json!({});
    let result = match request["method"].as_str().unwrap_or_default() {
        "initialize" => {
            json!({"protocolVersion":PROTOCOL,"capabilities":{"tools":{"listChanged":false}},
            "serverInfo":{"name":"dish","version":crate::version::release_version()}})
        }
        "tools/list" => tools(),
        "tools/call" => call(request.get("params").unwrap_or(&empty)),
        _ => return Some(rpc_error(id, -32601, "Método desconhecido.")),
    };
    Some(json!({"jsonrpc":"2.0","id":id,"result":result}))
}

pub fn serve() -> io::Result<()> {
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    loop {
        let response = match crate::limits::read_line_limited(
            &mut input,
            crate::limits::MAX_RPC_FRAME_BYTES,
            true,
        )? {
            crate::limits::BoundedLine::Eof => break,
            crate::limits::BoundedLine::TooLong { .. } => {
                Some(rpc_error(Value::Null, -32600, "Requisição muito grande."))
            }
            crate::limits::BoundedLine::Line(line) => match serde_json::from_slice(&line) {
                Ok(request) => dispatch(request),
                Err(_) => Some(rpc_error(Value::Null, -32700, "JSON inválido.")),
            },
        };
        if let Some(response) = response {
            serde_json::to_writer(&mut output, &response)?;
            output.write_all(b"\n")?;
            output.flush()?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whitelist_excludes_unlisted_and_future_fields() {
        let mut input = serde_json::to_value(crate::preferences::Preferences::default()).unwrap();
        input["future_field"] = json!("never export");
        input["last_update_etag"] = json!("never export");
        let filtered = preferences(&input);
        assert_eq!(filtered.as_object().unwrap().len(), PREFERENCE_FIELDS.len());
        for field in filtered.as_object().unwrap().keys() {
            assert!(PREFERENCE_FIELDS.contains(&field.as_str()));
        }
        assert!(!filtered.to_string().contains("never export"));
    }

    #[test]
    fn protocol_and_tool_contract() {
        let response = dispatch(json!({"jsonrpc":"2.0","id":1,"method":"initialize"})).unwrap();
        assert_eq!(response["result"]["protocolVersion"], PROTOCOL);
        assert!(dispatch(json!({"jsonrpc":"2.0","method":"notifications/initialized"})).is_none());
        let listing = tools();
        assert_eq!(listing["tools"].as_array().unwrap().len(), 10);
        for tool in listing["tools"].as_array().unwrap() {
            let read_only = matches!(
                tool["name"].as_str().unwrap_or_default(),
                "dish_status"
                    | "dish_preferences"
                    | "dish_sessions"
                    | "dish_providers"
                    | "dish_settings_sections"
            );
            assert_eq!(tool["annotations"]["readOnlyHint"], read_only);
            // O id da seção de atalhos é literalmente "keys": a guarda é
            // contra campo de credencial, não contra esse valor do enum.
            let schema = tool["inputSchema"]
                .to_string()
                .to_lowercase()
                .replace("\"keys\"", "");
            for term in ["key", "token", "secret", "password", "auth"] {
                assert!(!schema.contains(term));
            }
        }
        for args in [
            json!({"limit":0}),
            json!({"limit":501}),
            json!({"limit":1.5}),
            json!({"cwd":false}),
            json!({"extra":true}),
            json!(null),
        ] {
            assert_eq!(
                call(&json!({"name":"dish_sessions","arguments":args}))["isError"],
                true
            );
        }
        assert_eq!(
            call(&json!({"name":"dish_preferences","arguments":{"extra":1}}))["isError"],
            true
        );
        // Argumentos inválidos da sessão nova morrem na validação, sem
        // tocar no socket de controle.
        for args in [
            json!({}),
            json!({"cwd":""}),
            json!({"cwd":"/tmp","prompt":42}),
            json!({"cwd":"/tmp","extra":true}),
            json!({"prompt":"oi"}),
        ] {
            assert_eq!(
                call(&json!({"name":"dish_session_new","arguments":args}))["isError"],
                true
            );
        }
        // Argumentos inválidos do lote de sessões morrem na validação, sem
        // tocar no socket de controle.
        for args in [
            json!({}),
            json!({"sessions": "nope"}),
            json!({"sessions": []}),
            json!({"sessions": [{"cwd": "/a"}, {"cwd": "/b"}, {"cwd": "/c"}, {"cwd": "/d"}, {"cwd": "/e"}]}),
            json!({"sessions": [{"prompt": "oi"}]}),
            json!({"sessions": [{"cwd": ""}]}),
            json!({"sessions": [{"cwd": "/a", "prompt": 42}]}),
            json!({"sessions": [{"cwd": "/a", "extra": true}]}),
            json!({"sessions": [{"cwd": "/a"}], "extra": true}),
        ] {
            assert_eq!(
                call(&json!({"name":"dish_sessions_create","arguments":args}))["isError"],
                true
            );
        }
        // Argumentos inválidos das ações novas morrem na validação, sem
        // tocar no socket de controle.
        for args in [
            json!({}),
            json!({"path": ""}),
            json!({"path": 42}),
            json!({"path": "/x", "extra": true}),
        ] {
            assert_eq!(
                call(&json!({"name":"dish_session_trash","arguments":args}))["isError"],
                true
            );
        }
        for args in [
            json!({}),
            json!({"section": 42}),
            json!({"section": "nope"}),
            json!({"section": "app", "extra": true}),
        ] {
            assert_eq!(
                call(&json!({"name":"dish_open_settings","arguments":args}))["isError"],
                true
            );
        }
        for args in [
            json!({}),
            json!({"name": "show_thinking"}),
            json!({"name": "nope", "value": true}),
            json!({"name": "show_thinking", "value": "sim"}),
            json!({"name": "show_thinking", "value": 1}),
            json!({"name": "completion_sound_volume", "value": 101}),
            json!({"name": "completion_sound_volume", "value": -1}),
            json!({"name": "completion_sound_volume", "value": 35.5}),
            json!({"name": "completion_sound_volume", "value": true}),
            json!({"name": "show_thinking", "value": true, "extra": 1}),
        ] {
            assert_eq!(
                call(&json!({"name":"dish_preferences_set","arguments":args}))["isError"],
                true
            );
        }
        assert_eq!(call(&json!({"name":"dish_write"}))["isError"], true);
        assert!(
            dispatch(json!({"jsonrpc":"1.0","id":1,"method":"initialize"}))
                .unwrap()
                .get("error")
                .is_some()
        );
    }
}
