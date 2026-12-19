//! Servidor de controle local da instância viva do Dish (#176, fase 2a).
//!
//! A primeira janela é dona de um socket Unix [`socket_path`]; processos
//! `dish --mcp-serve` falam com ela por esse socket para pedir, por exemplo,
//! uma sessão nova na janela já aberta. O protocolo é uma conexão = uma
//! linha JSON de pedido e uma linha JSON de resposta:
//!
//! ```json
//! {"token":"<hex>","method":"session_new","params":{"cwd":"/abs/pasta","prompt":"opcional"}}
//! {"ok":true,"result":{...}}
//! {"ok":false,"error":"mensagem"}
//! ```
//!
//! O token (32 bytes de `/dev/urandom` em hex, arquivo irmão 0600 num
//! diretório 0700) autentica o cliente local; ele nunca aparece em schema,
//! saída ou log. Pedidos válidos cruzam para a thread da UI por um canal e
//! são executados no contexto do `Workspace` — a thread do socket nunca
//! toca estado de UI. Fora do Unix as funções compilam e devolvem o erro
//! claro "controle indisponível neste sistema".

use std::path::{Path, PathBuf};

/// Pedido já autenticado e validado, entregue à thread da UI.
pub enum ControlCommand {
    SessionNew {
        cwd: PathBuf,
        prompt: Option<String>,
        /// bounded(1): a UI responde sem bloquear, a thread do socket espera.
        reply: async_channel::Sender<Result<serde_json::Value, String>>,
    },
    SettingsOpen {
        section: String,
        /// bounded(1): a UI responde sem bloquear, a thread do socket espera.
        reply: async_channel::Sender<Result<serde_json::Value, String>>,
    },
    PreferencesSet {
        name: String,
        value: PreferenceValue,
        /// bounded(1): a UI responde sem bloquear, a thread do socket espera.
        reply: async_channel::Sender<Result<serde_json::Value, String>>,
    },
    SessionTrash {
        path: PathBuf,
        /// bounded(1): a UI responde quando o usuário decide na janela —
        /// o cliente fica esperando (timeout de leitura longo) até lá.
        reply: async_channel::Sender<Result<serde_json::Value, String>>,
    },
    SessionsCreate {
        sessions: Vec<SessionNewParams>,
        /// bounded(1): a UI responde com o resultado do lote só quando ele
        /// termina; até lá o cliente continua esperando no socket.
        reply: async_channel::Sender<Result<serde_json::Value, String>>,
    },
}

/// Valor de uma preferência de interface alterada por `preferences_set`:
/// booleano para as preferências liga/desliga, inteiro 0..=100 para o volume.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PreferenceValue {
    Bool(bool),
    Volume(u8),
}

/// Pedido de controle depois do parse (sem token).
#[cfg(any(unix, test))]
#[derive(Debug, PartialEq)]
pub enum ControlRequest {
    SessionNew(SessionNewParams),
    SessionTrash {
        path: String,
    },
    SettingsOpen {
        section: String,
    },
    PreferencesSet {
        name: String,
        value: PreferenceValue,
    },
    SessionsCreate(Vec<SessionNewParams>),
}

/// Lado receptor do canal de controle, guardado pelo `Workspace`.
pub type ControlReceiver = async_channel::Receiver<ControlCommand>;

/// Pedido `session_new`/`sessions_create` depois do parse (sem token nem método).
#[derive(Debug, PartialEq)]
pub struct SessionNewParams {
    pub cwd: String,
    pub prompt: Option<String>,
}

/// Erro do lado cliente (`request_session_new`), distinto o bastante para o
/// MCP poder oferecer o comando equivalente quando ninguém responde.
#[derive(Debug)]
pub enum SessionNewError {
    /// Socket ausente, token ilegível ou conexão recusada: ninguém ouviu.
    Connection(String),
    /// O Dish vivo respondeu com erro (ou resposta inválida).
    Server(String),
}

#[cfg(any(unix, test))]
fn env_path(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

/// Caminho do socket a partir dos valores do ambiente já lidos (testável).
///
/// `DISH_CONTROL_SOCKET` manda; depois `$XDG_RUNTIME_DIR/dish/control.sock`;
/// sem runtime dir, o estado do usuário (`$XDG_STATE_HOME/dish`, senão
/// `$HOME/.local/share/dish` — a mesma família de `logging.rs`); sem nada
/// disso, o temporário do sistema.
#[cfg(any(unix, test))]
fn socket_path_from(
    control: Option<PathBuf>,
    runtime_dir: Option<PathBuf>,
    state_home: Option<PathBuf>,
    home: Option<PathBuf>,
) -> PathBuf {
    let usable = |path: Option<PathBuf>| path.filter(|path| !path.as_os_str().is_empty());
    if let Some(path) = usable(control) {
        return path;
    }
    if let Some(runtime_dir) = usable(runtime_dir) {
        return runtime_dir.join("dish").join("control.sock");
    }
    if let Some(state_home) = usable(state_home) {
        return state_home.join("dish").join("control.sock");
    }
    if let Some(home) = usable(home) {
        return home
            .join(".local")
            .join("share")
            .join("dish")
            .join("control.sock");
    }
    std::env::temp_dir().join("dish").join("control.sock")
}

/// Onde mora o socket de controle desta instância.
#[cfg(any(unix, test))]
pub fn socket_path() -> PathBuf {
    socket_path_from(
        env_path("DISH_CONTROL_SOCKET"),
        env_path("XDG_RUNTIME_DIR"),
        env_path("XDG_STATE_HOME"),
        env_path("HOME"),
    )
}

/// Arquivo do token: irmão do socket, com a extensão trocada para `.token`.
#[cfg(any(unix, test))]
pub fn token_path(socket: &Path) -> PathBuf {
    socket.with_extension("token")
}

#[cfg(any(unix, test))]
fn hex_token(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

#[cfg(unix)]
fn generate_token() -> std::io::Result<String> {
    use std::io::Read as _;
    let mut bytes = [0_u8; 32];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(hex_token(&bytes))
}

/// Comparação sem atalho por prefixo: quem erra o token não aprende onde.
#[cfg(any(unix, test))]
fn token_matches(expected: &str, provided: &str) -> bool {
    let (expected, provided) = (expected.as_bytes(), provided.as_bytes());
    if expected.len() != provided.len() {
        return false;
    }
    let mut difference = 0_u8;
    for (left, right) in expected.iter().zip(provided) {
        difference |= left ^ right;
    }
    difference == 0
}

/// Valida o `cwd` de um pedido de sessão nova e devolve o caminho canônico.
///
/// Pasta inexistente, arquivo comum ou pasta sem leitura viram erro claro —
/// nunca um fallback silencioso para outra pasta.
pub fn validated_cwd(cwd: &Path) -> Result<PathBuf, String> {
    match std::fs::metadata(cwd) {
        Ok(metadata) if metadata.is_dir() => {}
        Ok(_) => return Err(format!("Não é uma pasta: {}", cwd.display())),
        Err(error) => {
            return Err(format!(
                "Não foi possível acessar a pasta {}: {error}",
                cwd.display()
            ));
        }
    }
    std::fs::read_dir(cwd)
        .map_err(|error| format!("Não foi possível ler a pasta {}: {error}", cwd.display()))?;
    cwd.canonicalize().map_err(|error| {
        format!(
            "Não foi possível resolver a pasta {}: {error}",
            cwd.display()
        )
    })
}

/// Nomes booleanos aceitos por `preferences_set` (os mesmos campos de
/// `Preferences` que a ferramenta `dish_preferences` já expõe).
#[cfg(any(unix, test))]
const BOOL_PREFERENCES: &[&str] = &[
    "details_open",
    "navigation_open",
    "show_thinking",
    "generated_titles",
    "completion_sound",
    "completion_notification",
    "reduce_motion",
];

/// Parse e validação de um pedido de controle contra o token esperado.
///
/// Token errado e método desconhecido são erro sem executar nada. Cada
/// método aceita só os seus parâmetros: `session_new` com `cwd`
/// (obrigatório, string não vazia) e `prompt` (opcional, string ou `null`);
/// `session_trash` com `path` (obrigatório, string não vazia);
/// `settings_open` com `section` (um id de `crate::settings::Section`);
/// `preferences_set` com `name` e `value` da whitelist de interface.
#[cfg(any(unix, test))]
pub fn parse_request(line: &[u8], expected_token: &str) -> Result<ControlRequest, String> {
    let request: serde_json::Value =
        serde_json::from_slice(line).map_err(|_| "Pedido inválido.".to_string())?;
    let request = request
        .as_object()
        .ok_or_else(|| "Pedido inválido.".to_string())?;
    if request
        .keys()
        .any(|key| !["token", "method", "params"].contains(&key.as_str()))
    {
        return Err("Pedido inválido.".to_string());
    }
    request
        .get("token")
        .and_then(serde_json::Value::as_str)
        .filter(|token| token_matches(expected_token, token))
        .ok_or_else(|| "Token inválido.".to_string())?;
    let method = request.get("method").and_then(serde_json::Value::as_str);
    if !matches!(
        method,
        Some(
            "session_new"
                | "session_trash"
                | "settings_open"
                | "preferences_set"
                | "sessions_create"
        )
    ) {
        return Err("Método desconhecido.".to_string());
    }
    let params = request
        .get("params")
        .and_then(serde_json::Value::as_object)
        .ok_or_else(|| "Parâmetros inválidos.".to_string())?;
    match method {
        Some("session_trash") => {
            if params.keys().any(|key| key.as_str() != "path") {
                return Err("Parâmetro desconhecido.".to_string());
            }
            let path = params
                .get("path")
                .and_then(serde_json::Value::as_str)
                .filter(|path| !path.trim().is_empty())
                .ok_or_else(|| "Parâmetro path inválido.".to_string())?
                .to_string();
            Ok(ControlRequest::SessionTrash { path })
        }
        Some("settings_open") => {
            if params.keys().any(|key| key.as_str() != "section") {
                return Err("Parâmetro desconhecido.".to_string());
            }
            let section = params
                .get("section")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| "Parâmetro section inválido.".to_string())?;
            crate::settings::Section::from_id(section)
                .ok_or_else(|| "Seção desconhecida.".to_string())?;
            Ok(ControlRequest::SettingsOpen {
                section: section.to_string(),
            })
        }
        Some("preferences_set") => {
            if params
                .keys()
                .any(|key| !["name", "value"].contains(&key.as_str()))
            {
                return Err("Parâmetro desconhecido.".to_string());
            }
            let name = params
                .get("name")
                .and_then(serde_json::Value::as_str)
                .filter(|name| {
                    BOOL_PREFERENCES.contains(name) || *name == "completion_sound_volume"
                })
                .ok_or_else(|| "Preferência desconhecida.".to_string())?;
            let invalid = || format!("Valor inválido para {name}.");
            let value = params.get("value").ok_or_else(invalid)?;
            let value = if name == "completion_sound_volume" {
                let volume = match value {
                    serde_json::Value::Number(number) if !number.is_f64() => {
                        number.as_i64().filter(|n| (0..=100).contains(n))
                    }
                    _ => None,
                };
                let volume = volume.ok_or_else(invalid)?;
                PreferenceValue::Volume(u8::try_from(volume).map_err(|_| invalid())?)
            } else {
                PreferenceValue::Bool(value.as_bool().ok_or_else(invalid)?)
            };
            Ok(ControlRequest::PreferencesSet {
                name: name.to_string(),
                value,
            })
        }
        Some("sessions_create") => {
            if params.keys().any(|key| key.as_str() != "sessions") {
                return Err("Parâmetro desconhecido.".to_string());
            }
            let sessions = params
                .get("sessions")
                .and_then(serde_json::Value::as_array)
                .ok_or_else(|| "Parâmetro sessions inválido.".to_string())?;
            if sessions.is_empty() || sessions.len() > 4 {
                return Err("Envie de 1 a 4 sessões por pedido.".to_string());
            }
            let invalid = || "Parâmetro sessions inválido.".to_string();
            let mut parsed = Vec::with_capacity(sessions.len());
            for item in sessions {
                let item = item.as_object().ok_or_else(invalid)?;
                if item
                    .keys()
                    .any(|key| !["cwd", "prompt"].contains(&key.as_str()))
                {
                    return Err(invalid());
                }
                let cwd = item
                    .get("cwd")
                    .and_then(serde_json::Value::as_str)
                    .filter(|cwd| !cwd.trim().is_empty())
                    .ok_or_else(invalid)?
                    .to_string();
                let prompt = match item.get("prompt") {
                    None | Some(serde_json::Value::Null) => None,
                    Some(value) => Some(value.as_str().ok_or_else(invalid)?.to_string()),
                };
                parsed.push(SessionNewParams { cwd, prompt });
            }
            Ok(ControlRequest::SessionsCreate(parsed))
        }
        _ => {
            if params
                .keys()
                .any(|key| !["cwd", "prompt"].contains(&key.as_str()))
            {
                return Err("Parâmetro desconhecido.".to_string());
            }
            let cwd = params
                .get("cwd")
                .and_then(serde_json::Value::as_str)
                .filter(|cwd| !cwd.trim().is_empty())
                .ok_or_else(|| "Parâmetro cwd inválido.".to_string())?
                .to_string();
            let prompt = match params.get("prompt") {
                None | Some(serde_json::Value::Null) => None,
                Some(value) => Some(
                    value
                        .as_str()
                        .ok_or_else(|| "Parâmetro prompt inválido.".to_string())?
                        .to_string(),
                ),
            };
            Ok(ControlRequest::SessionNew(SessionNewParams { cwd, prompt }))
        }
    }
}

#[cfg(any(unix, test))]
fn ok_response(result: serde_json::Value) -> String {
    serde_json::json!({"ok": true, "result": result}).to_string()
}

#[cfg(any(unix, test))]
fn error_response(message: &str) -> String {
    serde_json::json!({"ok": false, "error": message}).to_string()
}

/// Interpreta a linha de resposta do servidor do ponto de vista do cliente.
#[cfg(any(unix, test))]
fn parse_reply(line: &[u8]) -> Result<serde_json::Value, SessionNewError> {
    let reply: serde_json::Value = serde_json::from_slice(line)
        .map_err(|_| SessionNewError::Server("Resposta inválida do Dish.".to_string()))?;
    match reply.get("ok").and_then(serde_json::Value::as_bool) {
        Some(true) => reply
            .get("result")
            .cloned()
            .ok_or_else(|| SessionNewError::Server("Resposta inválida do Dish.".to_string())),
        Some(false) => Err(SessionNewError::Server(
            reply
                .get("error")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("O Dish recusou o pedido.")
                .to_string(),
        )),
        None => Err(SessionNewError::Server(
            "Resposta inválida do Dish.".to_string(),
        )),
    }
}

/// Sobe o servidor de controle numa thread própria e devolve o canal que a
/// UI drena. Erro aqui nunca é fatal para a janela: quem chama só avisa.
#[cfg(unix)]
pub fn start() -> Result<ControlReceiver, String> {
    use std::os::unix::fs::PermissionsExt as _;
    use std::os::unix::net::UnixListener;

    let path = socket_path();
    let parent = path
        .parent()
        .ok_or_else(|| "Caminho do socket de controle sem pasta.".to_string())?;
    crate::fs_security::ensure_private_dir(parent)
        .map_err(|error| format!("Não foi possível preparar a pasta do controle: {error}"))?;
    remove_stale_socket(&path)?;
    // Bind antes do token: quem perde a corrida para outra instância falha
    // aqui sem sobrescrever o arquivo de token da dona do socket.
    let listener = UnixListener::bind(&path)
        .map_err(|error| format!("Não foi possível abrir o socket de controle: {error}"))?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
        .map_err(|error| format!("Não foi possível proteger o socket de controle: {error}"))?;
    let token = generate_token()
        .map_err(|error| format!("Não foi possível gerar o token de controle: {error}"))?;
    crate::fs_security::write_atomic(&token_path(&path), token.as_bytes())
        .map_err(|error| format!("Não foi possível gravar o token de controle: {error}"))?;
    let (sender, receiver) = async_channel::bounded(16);
    std::thread::spawn(move || {
        for connection in listener.incoming() {
            let Ok(stream) = connection else {
                continue;
            };
            let sender = sender.clone();
            let token = token.clone();
            std::thread::spawn(move || {
                handle_connection(stream, &token, sender);
            });
        }
    });
    Ok(receiver)
}

#[cfg(not(unix))]
pub fn start() -> Result<ControlReceiver, String> {
    Err("controle indisponível neste sistema".to_string())
}

#[cfg(unix)]
fn handle_connection(
    stream: std::os::unix::net::UnixStream,
    expected_token: &str,
    sender: async_channel::Sender<ControlCommand>,
) {
    use std::io::BufReader;

    let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(std::time::Duration::from_secs(5)));
    let mut reader = BufReader::new(stream);
    let line = match crate::limits::read_line_limited(
        &mut reader,
        crate::limits::MAX_LOGIN_FRAME_BYTES,
        false,
    ) {
        Ok(crate::limits::BoundedLine::Line(line)) => line,
        Ok(crate::limits::BoundedLine::TooLong { .. }) => {
            write_line(reader.get_mut(), &error_response("Pedido muito grande."));
            return;
        }
        // Sem pedido ou erro de leitura: não há o que responder.
        Ok(crate::limits::BoundedLine::Eof) => return,
        Err(_) => return,
    };
    let response = match parse_request(&line, expected_token) {
        Ok(request) => {
            let (reply, answer) = async_channel::bounded(1);
            let command = match request {
                ControlRequest::SessionNew(params) => ControlCommand::SessionNew {
                    cwd: PathBuf::from(params.cwd),
                    prompt: params.prompt,
                    reply,
                },
                ControlRequest::SessionTrash { path } => {
                    ControlCommand::SessionTrash {
                        path: PathBuf::from(path),
                        reply,
                    }
                }
                ControlRequest::SettingsOpen { section } => {
                    ControlCommand::SettingsOpen { section, reply }
                }
                ControlRequest::PreferencesSet { name, value } => {
                    ControlCommand::PreferencesSet { name, value, reply }
                }
                ControlRequest::SessionsCreate(sessions) => {
                    ControlCommand::SessionsCreate { sessions, reply }
                }
            };
            if sender.send_blocking(command).is_err() {
                error_response("A interface do Dish não está disponível.")
            } else {
                match answer.recv_blocking() {
                    Ok(Ok(result)) => ok_response(result),
                    Ok(Err(message)) => error_response(&message),
                    Err(_) => error_response("A interface do Dish não está disponível."),
                }
            }
        }
        Err(message) => error_response(&message),
    };
    write_line(reader.get_mut(), &response);
}

#[cfg(unix)]
fn write_line(stream: &mut std::os::unix::net::UnixStream, line: &str) {
    use std::io::Write as _;
    let _ = stream.write_all(line.as_bytes());
    let _ = stream.write_all(b"\n");
    let _ = stream.flush();
}

/// Antes do bind: remove o arquivo do socket somente quando ele é um socket
/// Unix sem dono vivo (conexão recusada = stale de um processo morto).
/// Arquivo regular alheio nunca é apagado; socket de outra instância viva
/// também não — quem chama recebe erro e a janela abre normal.
#[cfg(unix)]
fn remove_stale_socket(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::FileTypeExt as _;
    use std::os::unix::net::UnixStream;

    match std::fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!(
            "Não foi possível inspecionar o caminho do controle: {error}"
        )),
        Ok(metadata) if metadata.file_type().is_socket() => {
            if UnixStream::connect(path).is_ok() {
                return Err("Outra instância do Dish já é dona do socket de controle.".to_string());
            }
            std::fs::remove_file(path)
                .map_err(|error| format!("Não foi possível remover o socket antigo: {error}"))
        }
        Ok(_) => Err(format!(
            "O caminho do controle já existe e não é um socket: {}",
            path.display()
        )),
    }
}

/// Cliente do socket de controle, usado pelo MCP stdio (`dish_session_new`).
///
/// Lê o token do arquivo irmão, envia uma linha e espera uma linha de
/// resposta (timeout curto de leitura/escrita). O token nunca é devolvido
/// nem registrado em erro ou log.
#[cfg(unix)]
pub fn request_session_new(
    cwd: &str,
    prompt: Option<&str>,
) -> Result<serde_json::Value, SessionNewError> {
    let mut params = serde_json::json!({"cwd": cwd});
    if let Some(prompt) = prompt {
        params["prompt"] = serde_json::json!(prompt);
    }
    request_control("session_new", params, None)
}

/// Pede (`settings_open`) que a janela viva abra as Configurações na seção.
#[cfg(unix)]
pub fn request_settings_open(section: &str) -> Result<serde_json::Value, SessionNewError> {
    request_control("settings_open", serde_json::json!({"section": section}), None)
}

/// Pede (`preferences_set`) que a janela viva altere uma preferência de
/// interface, com os mesmos efeitos do toggle nas Configurações.
#[cfg(unix)]
pub fn request_preferences_set(
    name: &str,
    value: PreferenceValue,
) -> Result<serde_json::Value, SessionNewError> {
    let value = match value {
        PreferenceValue::Bool(value) => serde_json::json!(value),
        PreferenceValue::Volume(volume) => serde_json::json!(volume),
    };
    request_control(
        "preferences_set",
        serde_json::json!({"name": name, "value": value}),
        None,
    )
}

/// Timeout de leitura dos pedidos comuns: a janela responde de imediato.
#[cfg(unix)]
const CONTROL_READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

/// Timeout de leitura do `session_trash`: a resposta sai quando o usuário
/// decide na janela, e ele pode demorar (o MCP anuncia até 2 minutos).
#[cfg(unix)]
const TRASH_READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);

/// Timeout de leitura do `sessions_create`: a resposta sai só quando o lote
/// inteiro (até 4 sessões) termina de abrir em série na janela.
#[cfg(unix)]
const SESSIONS_CREATE_READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);

/// Pede (`sessions_create`) que a janela viva abra um lote de até 4 sessões
/// em série. A resposta sai quando o lote termina.
#[cfg(unix)]
pub fn request_sessions_create(
    sessions: &[(String, Option<String>)],
) -> Result<serde_json::Value, SessionNewError> {
    let items = sessions
        .iter()
        .map(|(cwd, prompt)| {
            let mut item = serde_json::json!({"cwd": cwd});
            if let Some(prompt) = prompt {
                item["prompt"] = serde_json::json!(prompt);
            }
            item
        })
        .collect::<Vec<_>>();
    request_control(
        "sessions_create",
        serde_json::json!({"sessions": items}),
        Some(SESSIONS_CREATE_READ_TIMEOUT),
    )
}

/// Pede (`session_trash`) que a janela viva abra a confirmação de exclusão
/// de uma sessão salva. A resposta só sai depois de o usuário confirmar ou
/// cancelar na janela; se ele não decidir a tempo, o erro deixa claro que
/// o modal continua aberto por lá.
#[cfg(unix)]
pub fn request_session_trash(path: &str) -> Result<serde_json::Value, SessionNewError> {
    request_control(
        "session_trash",
        serde_json::json!({"path": path}),
        Some(TRASH_READ_TIMEOUT),
    )
}

#[cfg(unix)]
fn request_control(
    method: &str,
    params: serde_json::Value,
    read_timeout: Option<std::time::Duration>,
) -> Result<serde_json::Value, SessionNewError> {
    use std::io::{BufReader, Write as _};
    use std::os::unix::net::UnixStream;

    let path = socket_path();
    let connection = |detail: String| SessionNewError::Connection(detail);
    let token = std::fs::read_to_string(token_path(&path))
        .map_err(|error| connection(format!("token de controle ilegível ({error})")))?;
    let token = token.trim();
    let request = serde_json::json!({"token": token, "method": method, "params": params});
    let mut stream = UnixStream::connect(&path)
        .map_err(|error| connection(format!("socket de controle indisponível ({error})")))?;
    let _ = stream.set_read_timeout(Some(read_timeout.unwrap_or(CONTROL_READ_TIMEOUT)));
    let _ = stream.set_write_timeout(Some(std::time::Duration::from_secs(2)));
    stream
        .write_all(request.to_string().as_bytes())
        .and_then(|()| stream.write_all(b"\n"))
        .and_then(|()| stream.flush())
        .map_err(|error| connection(format!("não foi possível enviar o pedido ({error})")))?;
    let mut reader = BufReader::new(stream);
    let line = match crate::limits::read_line_limited(
        &mut reader,
        crate::limits::MAX_LOGIN_FRAME_BYTES,
        false,
    ) {
        Ok(crate::limits::BoundedLine::Line(line)) => line,
        Ok(crate::limits::BoundedLine::TooLong { .. }) => {
            return Err(SessionNewError::Server(
                "Resposta do Dish muito grande.".to_string(),
            ));
        }
        Ok(crate::limits::BoundedLine::Eof) => {
            return Err(connection(
                "o Dish em execução encerrou sem responder".to_string(),
            ));
        }
        Err(error) => {
            // Timeout do pedido de lixeira: a decisão do usuário não chegou
            // a tempo, mas o modal continua aberto na janela.
            if method == "session_trash"
                && matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                )
            {
                return Err(SessionNewError::Server(
                    "A confirmação de exclusão não foi respondida a tempo; ela continua aberta na janela do Dish. Confirme ou cancele por lá."
                        .to_string(),
                ));
            }
            return Err(connection(format!(
                "sem resposta do Dish em execução ({error})"
            )));
        }
    };
    parse_reply(&line)
}

#[cfg(not(unix))]
pub fn request_session_new(
    _cwd: &str,
    _prompt: Option<&str>,
) -> Result<serde_json::Value, SessionNewError> {
    Err(SessionNewError::Connection(
        "controle indisponível neste sistema".to_string(),
    ))
}

#[cfg(not(unix))]
pub fn request_session_trash(
    _path: &str,
) -> Result<serde_json::Value, SessionNewError> {
    Err(SessionNewError::Connection(
        "controle indisponível neste sistema".to_string(),
    ))
}

#[cfg(not(unix))]
pub fn request_settings_open(_section: &str) -> Result<serde_json::Value, SessionNewError> {
    Err(SessionNewError::Connection(
        "controle indisponível neste sistema".to_string(),
    ))
}

#[cfg(not(unix))]
pub fn request_preferences_set(
    _name: &str,
    _value: PreferenceValue,
) -> Result<serde_json::Value, SessionNewError> {
    Err(SessionNewError::Connection(
        "controle indisponível neste sistema".to_string(),
    ))
}

#[cfg(not(unix))]
pub fn request_sessions_create(
    _sessions: &[(String, Option<String>)],
) -> Result<serde_json::Value, SessionNewError> {
    Err(SessionNewError::Connection(
        "controle indisponível neste sistema".to_string(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "dish-control-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    #[test]
    fn token_is_32_bytes_in_hex() {
        let bytes: Vec<u8> = (0..32).collect();
        let token = hex_token(&bytes);
        assert_eq!(token.len(), 64);
        assert!(token.starts_with("00010203"));
        assert!(token.ends_with("1e1f"));
        assert!(token.bytes().all(|byte| byte.is_ascii_hexdigit()));
    }

    #[cfg(unix)]
    #[test]
    fn generated_token_is_64_hex_chars_and_varies() {
        let first = generate_token().unwrap();
        let second = generate_token().unwrap();
        assert_eq!(first.len(), 64);
        assert!(first.bytes().all(|byte| byte.is_ascii_hexdigit()));
        assert_ne!(first, second);
    }

    #[test]
    fn token_path_swaps_the_extension() {
        assert_eq!(
            token_path(Path::new("/run/dish/control.sock")),
            PathBuf::from("/run/dish/control.token")
        );
        assert_eq!(
            token_path(Path::new("/run/dish/control")),
            PathBuf::from("/run/dish/control.token")
        );
    }

    #[test]
    fn socket_path_precedence() {
        let none = None;
        assert_eq!(
            socket_path_from(
                Some(PathBuf::from("/tmp/mine.sock")),
                Some(PathBuf::from("/run/user/1000")),
                Some(PathBuf::from("/home/u/.local/state")),
                Some(PathBuf::from("/home/u")),
            ),
            PathBuf::from("/tmp/mine.sock")
        );
        assert_eq!(
            socket_path_from(
                none.clone(),
                Some(PathBuf::from("/run/user/1000")),
                Some(PathBuf::from("/home/u/.local/state")),
                Some(PathBuf::from("/home/u")),
            ),
            PathBuf::from("/run/user/1000/dish/control.sock")
        );
        assert_eq!(
            socket_path_from(
                none.clone(),
                None,
                Some(PathBuf::from("/home/u/.local/state")),
                Some(PathBuf::from("/home/u")),
            ),
            PathBuf::from("/home/u/.local/state/dish/control.sock")
        );
        assert_eq!(
            socket_path_from(
                none.clone(),
                None,
                none.clone(),
                Some(PathBuf::from("/home/u"))
            ),
            PathBuf::from("/home/u/.local/share/dish/control.sock")
        );
        // Vazio conta como ausente, como nos demais diretórios XDG do app.
        assert_eq!(
            socket_path_from(
                Some(PathBuf::from("")),
                Some(PathBuf::from("/run/user/1000")),
                none.clone(),
                none,
            ),
            PathBuf::from("/run/user/1000/dish/control.sock")
        );
    }

    #[test]
    fn token_matching_is_exact() {
        assert!(token_matches("ab12", "ab12"));
        assert!(!token_matches("ab12", "ab13"));
        assert!(!token_matches("ab12", "ab1"));
        assert!(!token_matches("ab12", "ab12 "));
    }

    fn request_json(token: &str, method: &str, params: serde_json::Value) -> Vec<u8> {
        serde_json::json!({"token": token, "method": method, "params": params})
            .to_string()
            .into_bytes()
    }

    #[test]
    fn parse_accepts_session_new_with_and_without_prompt() {
        let parsed = parse_request(
            &request_json("segredo", "session_new", serde_json::json!({"cwd": "/tmp"})),
            "segredo",
        )
        .unwrap();
        assert_eq!(
            parsed,
            ControlRequest::SessionNew(SessionNewParams {
                cwd: "/tmp".to_string(),
                prompt: None,
            })
        );
        let parsed = parse_request(
            &request_json(
                "segredo",
                "session_new",
                serde_json::json!({"cwd": "/tmp", "prompt": "olá"}),
            ),
            "segredo",
        )
        .unwrap();
        assert_eq!(
            parsed,
            ControlRequest::SessionNew(SessionNewParams {
                cwd: "/tmp".to_string(),
                prompt: Some("olá".to_string()),
            })
        );
        let parsed = parse_request(
            &request_json(
                "segredo",
                "session_new",
                serde_json::json!({"cwd": "/tmp", "prompt": null}),
            ),
            "segredo",
        )
        .unwrap();
        assert_eq!(
            parsed,
            ControlRequest::SessionNew(SessionNewParams {
                cwd: "/tmp".to_string(),
                prompt: None,
            })
        );
    }

    #[test]
    fn parse_accepts_settings_open_and_preferences_set() {
        assert_eq!(
            parse_request(
                &request_json(
                    "segredo",
                    "settings_open",
                    serde_json::json!({"section": "about"})
                ),
                "segredo",
            )
            .unwrap(),
            ControlRequest::SettingsOpen {
                section: "about".to_string()
            }
        );
        assert_eq!(
            parse_request(
                &request_json(
                    "segredo",
                    "preferences_set",
                    serde_json::json!({"name": "show_thinking", "value": false}),
                ),
                "segredo",
            )
            .unwrap(),
            ControlRequest::PreferencesSet {
                name: "show_thinking".to_string(),
                value: PreferenceValue::Bool(false),
            }
        );
        assert_eq!(
            parse_request(
                &request_json(
                    "segredo",
                    "preferences_set",
                    serde_json::json!({"name": "completion_sound_volume", "value": 35}),
                ),
                "segredo",
            )
            .unwrap(),
            ControlRequest::PreferencesSet {
                name: "completion_sound_volume".to_string(),
                value: PreferenceValue::Volume(35),
            }
        );
    }

    #[test]
    fn parse_accepts_session_trash_with_a_path() {
        assert_eq!(
            parse_request(
                &request_json(
                    "segredo",
                    "session_trash",
                    serde_json::json!({"path": "/tmp/a.jsonl"}),
                ),
                "segredo",
            )
            .unwrap(),
            ControlRequest::SessionTrash {
                path: "/tmp/a.jsonl".to_string(),
            }
        );
    }

    #[test]
    fn parse_accepts_sessions_create_with_one_to_four_items() {
        let parsed = parse_request(
            &request_json(
                "segredo",
                "sessions_create",
                serde_json::json!({"sessions": [{"cwd": "/tmp"}]}),
            ),
            "segredo",
        )
        .unwrap();
        assert_eq!(
            parsed,
            ControlRequest::SessionsCreate(vec![SessionNewParams {
                cwd: "/tmp".to_string(),
                prompt: None,
            }])
        );
        let parsed = parse_request(
            &request_json(
                "segredo",
                "sessions_create",
                serde_json::json!({"sessions": [
                    {"cwd": "/a", "prompt": "olá"},
                    {"cwd": "/b", "prompt": null},
                    {"cwd": "/c", "prompt": ""},
                    {"cwd": "/d"},
                ]}),
            ),
            "segredo",
        )
        .unwrap();
        assert_eq!(
            parsed,
            ControlRequest::SessionsCreate(vec![
                SessionNewParams {
                    cwd: "/a".to_string(),
                    prompt: Some("olá".to_string()),
                },
                SessionNewParams {
                    cwd: "/b".to_string(),
                    prompt: None,
                },
                SessionNewParams {
                    cwd: "/c".to_string(),
                    prompt: Some(String::new()),
                },
                SessionNewParams {
                    cwd: "/d".to_string(),
                    prompt: None,
                },
            ])
        );
    }

    #[test]
    fn parse_rejects_bad_sessions_create() {
        let cases = [
            (
                request_json("segredo", "sessions_create", serde_json::json!({})),
                "Parâmetro sessions inválido.",
            ),
            (
                request_json(
                    "segredo",
                    "sessions_create",
                    serde_json::json!({"sessions": "nope"}),
                ),
                "Parâmetro sessions inválido.",
            ),
            (
                request_json(
                    "segredo",
                    "sessions_create",
                    serde_json::json!({"sessions": []}),
                ),
                "Envie de 1 a 4 sessões por pedido.",
            ),
            (
                request_json(
                    "segredo",
                    "sessions_create",
                    serde_json::json!({"sessions": [
                        {"cwd": "/1"},
                        {"cwd": "/2"},
                        {"cwd": "/3"},
                        {"cwd": "/4"},
                        {"cwd": "/5"},
                    ]}),
                ),
                "Envie de 1 a 4 sessões por pedido.",
            ),
            (
                request_json(
                    "segredo",
                    "sessions_create",
                    serde_json::json!({"sessions": [{"prompt": "oi"}]}),
                ),
                "Parâmetro sessions inválido.",
            ),
            (
                request_json(
                    "segredo",
                    "sessions_create",
                    serde_json::json!({"sessions": [{"cwd": ""}]}),
                ),
                "Parâmetro sessions inválido.",
            ),
            (
                request_json(
                    "segredo",
                    "sessions_create",
                    serde_json::json!({"sessions": [{"cwd": "/x", "prompt": 42}]}),
                ),
                "Parâmetro sessions inválido.",
            ),
            (
                request_json(
                    "segredo",
                    "sessions_create",
                    serde_json::json!({"sessions": [{"cwd": "/x", "extra": 1}]}),
                ),
                "Parâmetro sessions inválido.",
            ),
            (
                request_json(
                    "segredo",
                    "sessions_create",
                    serde_json::json!({"sessions": [{"cwd": "/x"}], "extra": 1}),
                ),
                "Parâmetro desconhecido.",
            ),
            (
                request_json(
                    "errado",
                    "sessions_create",
                    serde_json::json!({"sessions": [{"cwd": "/x"}]}),
                ),
                "Token inválido.",
            ),
        ];
        for (line, message) in cases {
            assert_eq!(parse_request(&line, "segredo").unwrap_err(), message);
        }
        assert_eq!(
            parse_request(
                &request_json(
                    "segredo",
                    "sessions_create",
                    serde_json::json!({"sessions": ["/x"]}),
                ),
                "segredo",
            )
            .unwrap_err(),
            "Parâmetro sessions inválido."
        );
    }

    #[test]
    fn parse_rejects_bad_session_trash() {
        let cases = [
            (
                request_json("segredo", "session_trash", serde_json::json!({})),
                "Parâmetro path inválido.",
            ),
            (
                request_json("segredo", "session_trash", serde_json::json!({"path": ""})),
                "Parâmetro path inválido.",
            ),
            (
                request_json("segredo", "session_trash", serde_json::json!({"path": "  "})),
                "Parâmetro path inválido.",
            ),
            (
                request_json("segredo", "session_trash", serde_json::json!({"path": 42})),
                "Parâmetro path inválido.",
            ),
            (
                request_json(
                    "segredo",
                    "session_trash",
                    serde_json::json!({"path": "/x", "extra": 1}),
                ),
                "Parâmetro desconhecido.",
            ),
            (
                request_json("errado", "session_trash", serde_json::json!({"path": "/x"})),
                "Token inválido.",
            ),
            (
                request_json(
                    "segredo",
                    "session_trash_open",
                    serde_json::json!({"path": "/x"}),
                ),
                "Método desconhecido.",
            ),
        ];
        for (line, message) in cases {
            assert_eq!(parse_request(&line, "segredo").unwrap_err(), message);
        }
    }

    #[test]
    fn parse_rejects_bad_settings_open_and_preferences_set() {
        let cases = [
            (
                request_json(
                    "segredo",
                    "settings_open",
                    serde_json::json!({"section": "nope"}),
                ),
                "Seção desconhecida.",
            ),
            (
                request_json("segredo", "settings_open", serde_json::json!({})),
                "Parâmetro section inválido.",
            ),
            (
                request_json(
                    "segredo",
                    "settings_open",
                    serde_json::json!({"section": 42}),
                ),
                "Parâmetro section inválido.",
            ),
            (
                request_json(
                    "segredo",
                    "settings_open",
                    serde_json::json!({"section": "about", "extra": 1}),
                ),
                "Parâmetro desconhecido.",
            ),
            (
                request_json(
                    "segredo",
                    "preferences_set",
                    serde_json::json!({"name": "nope", "value": true}),
                ),
                "Preferência desconhecida.",
            ),
            (
                request_json(
                    "segredo",
                    "preferences_set",
                    serde_json::json!({"name": "show_thinking", "value": "sim"}),
                ),
                "Valor inválido para show_thinking.",
            ),
            (
                request_json(
                    "segredo",
                    "preferences_set",
                    serde_json::json!({"name": "show_thinking"}),
                ),
                "Valor inválido para show_thinking.",
            ),
            (
                request_json(
                    "segredo",
                    "preferences_set",
                    serde_json::json!({"name": "completion_sound_volume", "value": 101}),
                ),
                "Valor inválido para completion_sound_volume.",
            ),
            (
                request_json(
                    "segredo",
                    "preferences_set",
                    serde_json::json!({"name": "completion_sound_volume", "value": -1}),
                ),
                "Valor inválido para completion_sound_volume.",
            ),
            (
                request_json(
                    "segredo",
                    "preferences_set",
                    serde_json::json!({"name": "completion_sound_volume", "value": 35.5}),
                ),
                "Valor inválido para completion_sound_volume.",
            ),
            (
                request_json(
                    "segredo",
                    "preferences_set",
                    serde_json::json!({"name": "completion_sound_volume", "value": true}),
                ),
                "Valor inválido para completion_sound_volume.",
            ),
            (
                request_json(
                    "segredo",
                    "preferences_set",
                    serde_json::json!({"name": "show_thinking", "value": true, "extra": 1}),
                ),
                "Parâmetro desconhecido.",
            ),
            (
                request_json(
                    "errado",
                    "settings_open",
                    serde_json::json!({"section": "about"}),
                ),
                "Token inválido.",
            ),
            (
                request_json(
                    "segredo",
                    "preferences_open",
                    serde_json::json!({"name": "show_thinking", "value": true}),
                ),
                "Método desconhecido.",
            ),
        ];
        for (line, message) in cases {
            assert_eq!(parse_request(&line, "segredo").unwrap_err(), message);
        }
    }

    #[test]
    fn parse_rejects_wrong_token_unknown_method_and_bad_params() {
        let cases = [
            // (linha, token esperado, mensagem esperada)
            (
                request_json("errado", "session_new", serde_json::json!({"cwd": "/tmp"})),
                "segredo",
                "Token inválido.",
            ),
            (
                request_json("segredo", "shell", serde_json::json!({"cwd": "/tmp"})),
                "segredo",
                "Método desconhecido.",
            ),
            (
                request_json("segredo", "session_new", serde_json::json!({})),
                "segredo",
                "Parâmetro cwd inválido.",
            ),
            (
                request_json(
                    "segredo",
                    "session_new",
                    serde_json::json!({"cwd": "/tmp", "extra": 1}),
                ),
                "segredo",
                "Parâmetro desconhecido.",
            ),
            (
                request_json(
                    "segredo",
                    "session_new",
                    serde_json::json!({"cwd": "/tmp", "prompt": 42}),
                ),
                "segredo",
                "Parâmetro prompt inválido.",
            ),
        ];
        for (line, expected, message) in cases {
            assert_eq!(parse_request(&line, expected).unwrap_err(), message);
        }
        assert_eq!(
            parse_request(b"not json", "segredo").unwrap_err(),
            "Pedido inválido."
        );
        assert_eq!(
            parse_request(b"[1,2]", "segredo").unwrap_err(),
            "Pedido inválido."
        );
    }

    #[test]
    fn responses_round_trip_through_the_client_parser() {
        let ok = ok_response(serde_json::json!({"cwd": "/tmp", "accepted": true}));
        assert_eq!(
            parse_reply(ok.as_bytes()).unwrap(),
            serde_json::json!({"cwd": "/tmp", "accepted": true})
        );
        let error = error_response("pasta ocupada");
        match parse_reply(error.as_bytes()) {
            Err(SessionNewError::Server(message)) => assert_eq!(message, "pasta ocupada"),
            other => panic!("esperava erro do servidor, veio {other:?}"),
        }
        assert!(matches!(
            parse_reply(b"garbage"),
            Err(SessionNewError::Server(_))
        ));
    }

    #[test]
    fn validated_cwd_accepts_a_real_directory_and_rejects_the_rest() {
        let root = root("cwd");
        let canonical = validated_cwd(&root).unwrap();
        assert_eq!(canonical, root.canonicalize().unwrap());
        assert!(validated_cwd(&root.join("missing")).is_err());
        let file = root.join("file.txt");
        std::fs::write(&file, b"x").unwrap();
        assert!(validated_cwd(&file).is_err());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn stale_socket_cleanup_removes_only_dead_sockets() {
        use std::os::unix::net::UnixListener;

        let root = root("stale");

        // Socket órfão (listener encerrado, arquivo ficou): removido.
        let dead = root.join("dead.sock");
        drop(UnixListener::bind(&dead).unwrap());
        assert!(dead.exists());
        remove_stale_socket(&dead).unwrap();
        assert!(!dead.exists());

        // Arquivo regular alheio: recusado e intacto.
        let regular = root.join("regular.sock");
        std::fs::write(&regular, b"do not erase").unwrap();
        assert!(remove_stale_socket(&regular).is_err());
        assert_eq!(std::fs::read(&regular).unwrap(), b"do not erase");

        // Socket com dono vivo: recusado e intacto.
        let live_path = root.join("live.sock");
        let listener = UnixListener::bind(&live_path).unwrap();
        assert!(remove_stale_socket(&live_path).is_err());
        assert!(live_path.exists());
        drop(listener);

        // Caminho inexistente: nada a limpar.
        remove_stale_socket(&root.join("absent.sock")).unwrap();

        std::fs::remove_dir_all(&root).unwrap();
    }
}
