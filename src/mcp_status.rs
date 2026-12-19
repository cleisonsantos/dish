//! Estado dos servidores MCP reportado por `pi mcp list --json`.
//!
//! Somente leitura: o Pi é dono da configuração e do estado de cada servidor.
//! O Dish não reconecta, não habilita e não altera exposição — apenas
//! interpreta a resposta para a seção MCP de Configurações.

use anyhow::{Context, Result};
use serde_json::Value;

/// Um servidor MCP como o Pi o descreve.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpServer {
    pub name: String,
    /// Escopo cru (`global`, `project`…): o protocolo pode ganhar valores.
    pub scope: String,
    /// Arquivo que definiu o servidor, quando informado.
    pub source: Option<String>,
    pub enabled: bool,
    /// Modo de exposição cru (`codemode`, `direct`…).
    pub exposure: String,
    /// Linha de comando ou endpoint cru.
    pub transport: String,
    /// Estado cru reportado pelo Pi (`connected`, `failed`…).
    pub state: String,
    /// Mensagem completa da falha do servidor, sem resumo. O Pi embute a
    /// cauda do stderr do servidor nesta mensagem nas versões atuais.
    pub error: Option<String>,
    /// Cauda do stderr quando o Pi a reporta em campo próprio.
    pub stderr: Option<String>,
    pub tools: Vec<String>,
    /// Exposições por ferramenta que diferem da do servidor, na ordem das
    /// ferramentas (`toolExposure` do Pi).
    pub tool_exposure: Vec<(String, String)>,
    /// O servidor oferece recursos MCP além de ferramentas.
    pub resources: bool,
    /// Definição sobreposta (ex.: o projeto sobrescreve o global), se houver.
    pub override_source: Option<String>,
    /// Provedor de login para servidores `needs-auth`, quando informado.
    pub auth_provider: Option<String>,
}

/// A resposta inteira de `pi mcp list --json`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct McpStatus {
    pub servers: Vec<McpServer>,
    /// Problemas de topo do próprio comando (na prática, vazio).
    pub errors: Vec<String>,
    /// Aviso de topo do Pi (ex.: projeto não confiável, `.pi/mcp.json` lido
    /// mesmo assim não), quando houver.
    pub note: Option<String>,
}

/// Interpreta o stdout de `pi mcp list --json`.
///
/// O código de saída não entra aqui de propósito: um servidor quebrado faz o
/// comando sair diferente de zero, mas o stdout continua sendo a resposta.
pub fn parse(stdout: &[u8]) -> Result<McpStatus> {
    let document: Value =
        serde_json::from_slice(stdout).context("Resposta do Pi não é JSON válido")?;
    let root = document
        .as_object()
        .context("Resposta do Pi não é um objeto JSON")?;
    let servers = root
        .get("servers")
        .and_then(Value::as_array)
        .context("Resposta do Pi não contém a lista \"servers\"")?;

    let mut status = McpStatus {
        note: root
            .get("note")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|note| !note.is_empty())
            .map(str::to_string),
        ..Default::default()
    };
    if let Some(errors) = root.get("errors") {
        match errors {
            Value::Array(items) => status.errors.extend(items.iter().filter_map(error_message)),
            Value::Null => {}
            other => status.errors.extend(error_message(other)),
        }
    }
    for (index, entry) in servers.iter().enumerate() {
        match server(entry) {
            Some(server) => status.servers.push(server),
            None => status.errors.push(format!(
                "Servidor MCP em formato desconhecido na posição {}.",
                index + 1
            )),
        }
    }
    Ok(status)
}

fn server(value: &Value) -> Option<McpServer> {
    let object = value.as_object()?;
    let name = object.get("name").and_then(Value::as_str)?.trim();
    if name.is_empty() {
        return None;
    }
    let text = |key: &str| {
        object
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    let tools: Vec<String> = object
        .get("tools")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    // `toolExposure` só traz as ferramentas cuja exposição difere da do
    // servidor; guardamos na ordem em que as ferramentas aparecem.
    let tool_exposure = object
        .get("toolExposure")
        .and_then(Value::as_object)
        .map(|overrides| {
            tools
                .iter()
                .filter_map(|tool| {
                    overrides
                        .get(tool)
                        .and_then(Value::as_str)
                        .filter(|exposure| !exposure.trim().is_empty())
                        .map(|exposure| (tool.clone(), exposure.to_string()))
                })
                .collect()
        })
        .unwrap_or_default();
    let optional_text = |key: &str| {
        object
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    };
    Some(McpServer {
        name: name.to_string(),
        scope: text("scope"),
        source: optional_text("source"),
        enabled: object
            .get("enabled")
            .and_then(Value::as_bool)
            .unwrap_or(true),
        exposure: text("exposure"),
        transport: text("transport"),
        state: text("state"),
        error: object.get("error").and_then(error_message),
        stderr: optional_text("stderr"),
        tools,
        tool_exposure,
        resources: object
            .get("resources")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        override_source: optional_text("override"),
        auth_provider: optional_text("authProvider"),
    })
}

/// Texto de um erro de topo, seja string ou objeto.
fn error_message(value: &Value) -> Option<String> {
    match value {
        Value::Null => None,
        Value::String(text) if text.trim().is_empty() => None,
        Value::String(text) => Some(text.clone()),
        Value::Object(object) => {
            for key in ["message", "error", "detail", "reason", "stderr"] {
                if let Some(Value::String(text)) = object.get(key) {
                    if !text.trim().is_empty() {
                        return Some(text.clone());
                    }
                }
            }
            Some(value.to_string())
        }
        other => Some(other.to_string()),
    }
}

/// Rótulo legível do estado cru; valores novos aparecem como vieram.
pub fn state_label(state: &str) -> &str {
    match state {
        "connected" => "conectado",
        "failed" => "falhou",
        "disabled" => "desabilitado",
        "needs-auth" => "precisa de login",
        "" => "desconhecido",
        other => other,
    }
}

/// O estado mostrado na linha: um servidor desligado aparece como
/// "desabilitado" mesmo que o Pi tenha guardado outro estado.
pub fn display_state(server: &McpServer) -> &str {
    if server.enabled {
        state_label(&server.state)
    } else {
        "desabilitado"
    }
}

/// Nomes das ferramentas como o Pi os imprime na CLI: separados por vírgula,
/// com `[exposição]` quando a ferramenta difere da exposição do servidor.
pub fn tools_label(server: &McpServer) -> String {
    server
        .tools
        .iter()
        .map(
            |tool| match server.tool_exposure.iter().find(|(name, _)| name == tool) {
                Some((_, exposure)) => format!("{tool} [{exposure}]"),
                None => tool.clone(),
            },
        )
        .collect::<Vec<_>>()
        .join(", ")
}

/// Comando que o Pi sugere para entrar num servidor `needs-auth`: o login do
/// provedor, quando o servidor o informa, ou o `pi mcp login <nome>`.
pub fn sign_in_hint(server: &McpServer) -> Option<String> {
    if !server.enabled || server.state != "needs-auth" {
        return None;
    }
    Some(match &server.auth_provider {
        Some(provider) => format!("/login {provider}"),
        None => format!("pi mcp login {}", server.name),
    })
}

/// "1 ferramenta" / "N ferramentas".
pub fn tool_count_label(count: usize) -> String {
    if count == 1 {
        "1 ferramenta".to_string()
    } else {
        format!("{count} ferramentas")
    }
}

/// Instante local no formato HH:MM:SS.
pub fn clock_label(time: std::time::SystemTime) -> String {
    chrono::DateTime::<chrono::Local>::from(time)
        .format("%H:%M:%S")
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn status(value: Value) -> McpStatus {
        parse(value.to_string().as_bytes()).expect("resposta sintética válida")
    }

    #[test]
    fn parses_connected_server_with_tools_and_raw_metadata() {
        let status = status(json!({
            "servers": [{
                "name": "rea",
                "scope": "global",
                "source": "/home/user/.pi/agent/mcp.json",
                "enabled": true,
                "exposure": "codemode",
                "transport": "/home/user/.local/bin/rea mcp",
                "state": "connected",
                "tools": ["a", "b"]
            }],
            "errors": []
        }));

        assert_eq!(status.servers.len(), 1);
        let server = &status.servers[0];
        assert_eq!(server.name, "rea");
        assert_eq!(server.scope, "global");
        assert_eq!(
            server.source.as_deref(),
            Some("/home/user/.pi/agent/mcp.json")
        );
        assert!(server.enabled);
        assert_eq!(server.exposure, "codemode");
        assert_eq!(server.transport, "/home/user/.local/bin/rea mcp");
        assert_eq!(server.state, "connected");
        assert_eq!(server.tools, ["a", "b"]);
        assert_eq!(tool_count_label(server.tools.len()), "2 ferramentas");
        assert!(status.errors.is_empty());
    }

    #[test]
    fn keeps_disabled_servers_listed() {
        let status = status(json!({
            "servers": [{
                "name": "offline",
                "scope": "global",
                "enabled": false,
                "exposure": "direct",
                "transport": "offline-mcp",
                "state": "disabled",
                "tools": []
            }],
            "errors": []
        }));

        assert_eq!(status.servers.len(), 1);
        assert!(!status.servers[0].enabled);
        assert_eq!(display_state(&status.servers[0]), "desabilitado");
    }

    #[test]
    fn failed_server_keeps_the_full_error_even_with_a_failing_exit_code() {
        let error = "write EPIPE\n  ao conectar em /tmp/agent/mcp.json\núltima linha";
        let stdout = json!({
            "servers": [{
                "name": "broken",
                "scope": "project",
                "source": "/tmp/project/.pi/mcp.json",
                "enabled": true,
                "exposure": "direct",
                "transport": "broken-mcp",
                "state": "failed",
                "error": error,
                "tools": []
            }],
            "errors": []
        })
        .to_string();
        // O comando real sai 1 quando um servidor falha; a função recebe só o
        // stdout e precisa devolver a resposta mesmo assim.
        let status = parse(stdout.as_bytes()).expect("stdout continua sendo JSON válido");

        let server = &status.servers[0];
        assert_eq!(server.error.as_deref(), Some(error));
        assert!(server.tools.is_empty());
        assert_eq!(display_state(server), "falhou");
    }

    #[test]
    fn empty_listing_has_no_rows_and_no_errors() {
        let status = status(json!({"servers": [], "errors": []}));
        assert!(status.servers.is_empty());
        assert!(status.errors.is_empty());
    }

    #[test]
    fn invalid_json_is_an_error_and_never_a_panic() {
        for stdout in [&b""[..], b"not json", b"{}", b"{\"servers\": 1}"] {
            assert!(parse(stdout).is_err(), "expected an error for {stdout:?}");
        }
    }

    #[test]
    fn top_level_errors_accept_strings_and_objects() {
        let status = status(json!({
            "servers": [],
            "errors": [
                "falha de rede",
                {"source": "mcp.json", "message": "entrada inválida"},
                {"code": 7}
            ]
        }));

        assert_eq!(status.errors.len(), 3);
        assert_eq!(status.errors[0], "falha de rede");
        assert_eq!(status.errors[1], "entrada inválida");
        assert_eq!(status.errors[2], "{\"code\":7}");
    }

    #[test]
    fn unknown_state_keeps_the_raw_value() {
        assert_eq!(state_label("connected"), "conectado");
        assert_eq!(state_label("failed"), "falhou");
        assert_eq!(state_label("disabled"), "desabilitado");
        assert_eq!(state_label("needs-auth"), "precisa de login");
        assert_eq!(state_label("warming-up"), "warming-up");
    }

    #[test]
    fn parses_tool_exposure_resources_override_and_top_level_note() {
        let status = status(json!({
            "servers": [{
                "name": "mixed",
                "scope": "project",
                "source": "/tmp/project/.pi/mcp.json",
                "override": "/tmp/project/.pi/mcp.json",
                "enabled": true,
                "exposure": "codemode",
                "transport": "mixed-mcp",
                "state": "connected",
                "tools": ["alpha", "beta", "gamma"],
                "toolExposure": {"gamma": "direct", "alpha": "hidden"},
                "resources": true
            }],
            "errors": [],
            "note": "Projeto não confiável: .pi/mcp.json ignorado."
        }));

        let server = &status.servers[0];
        assert_eq!(
            server.override_source.as_deref(),
            Some("/tmp/project/.pi/mcp.json")
        );
        assert!(server.resources);
        // Na ordem das ferramentas, não na ordem do objeto JSON.
        assert_eq!(
            server.tool_exposure,
            [
                ("alpha".to_string(), "hidden".to_string()),
                ("gamma".to_string(), "direct".to_string())
            ]
        );
        assert_eq!(tools_label(server), "alpha [hidden], beta, gamma [direct]");
        assert_eq!(
            status.note.as_deref(),
            Some("Projeto não confiável: .pi/mcp.json ignorado.")
        );
    }

    #[test]
    fn needs_auth_keeps_the_sign_in_hint_from_pi() {
        let with_provider = status(json!({
            "servers": [{
                "name": "remote",
                "scope": "global",
                "enabled": true,
                "exposure": "direct",
                "transport": "https://example.invalid/mcp",
                "authProvider": "acme",
                "state": "needs-auth",
                "tools": []
            }],
            "errors": []
        }));
        let server = &with_provider.servers[0];
        assert_eq!(display_state(server), "precisa de login");
        assert_eq!(sign_in_hint(server).as_deref(), Some("/login acme"));

        let without_provider = status(json!({
            "servers": [{
                "name": "remote",
                "enabled": true,
                "state": "needs-auth",
                "tools": []
            }],
            "errors": []
        }));
        assert_eq!(
            sign_in_hint(&without_provider.servers[0]).as_deref(),
            Some("pi mcp login remote")
        );
    }

    #[test]
    fn stderr_reported_in_its_own_field_is_kept_separate_from_the_error() {
        let status = status(json!({
            "servers": [{
                "name": "noisy",
                "enabled": true,
                "state": "failed",
                "error": "MCP connection closed",
                "stderr": "boom stderr line\nsecond stderr",
                "tools": []
            }],
            "errors": []
        }));

        let server = &status.servers[0];
        assert_eq!(server.error.as_deref(), Some("MCP connection closed"));
        assert_eq!(
            server.stderr.as_deref(),
            Some("boom stderr line\nsecond stderr")
        );
    }
}
