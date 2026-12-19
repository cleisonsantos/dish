//! Application state: the conversation model, the Pi session, and every
//! interaction the UI can trigger.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::io::Read;
use std::time::Duration;

use base64::Engine as _;
use gpui::*;
use serde_json::{json, Value};

use crate::editor::Editor;
use crate::logging;
use crate::metadata::{TimeOrigin, Timing};
use crate::rpc::{PiClient, RpcResponse, RpcSendError, SendResult};
use crate::theme;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Role {
    User,
    Assistant,
    Bash,
    System,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ToolStatus {
    Pending,
    Running,
    Ok,
    Failed,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tone {
    Info,
    Success,
    Warning,
    Error,
}

/// Aggregate payload budget for images waiting in the composer. Each image is
/// capped separately by `clipboard_image`; this prevents many valid images
/// from becoming an unbounded RPC command and memory spike.
const MAX_ATTACHMENT_BYTES: usize = 32 * 1024 * 1024;

const MAX_FILE_BYTES: u64 = 10 * 1024 * 1024;
const MAX_FILES_TOTAL_BYTES: u64 = 32 * 1024 * 1024;
const MAX_FILES: usize = 20;
const BINARY_SNIFF_BYTES: usize = 8 * 1024;

/// Arquivo anexado: só o caminho citado é enviado ao Pi.
#[derive(Clone, Debug, PartialEq)]
pub struct FileAttachment {
    pub id: u64,
    pub path: PathBuf,
    pub name: String,
    pub bytes: u64,
    pub missing: bool,
}

struct PendingAttachments {
    text: String,
    images: Vec<(String, Value)>,
    files: Vec<FileAttachment>,
}

#[derive(Default)]
struct Ingested {
    images: Vec<(String, Value)>,
    files: Vec<FileAttachment>,
    folders: Vec<String>,
    errors: Vec<String>,
}

fn looks_binary(sample: &[u8]) -> bool {
    sample.contains(&0) || std::str::from_utf8(sample).is_err_and(|error| {
        error.valid_up_to() < sample.len().saturating_sub(3) && error.error_len().is_some()
    })
}

fn inspect_file(path: &Path) -> Result<FileAttachment, String> {
    let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let unreadable = || format!("{name}: arquivo não encontrado ou sem permissão de leitura.");
    let meta = std::fs::metadata(path).map_err(|_| unreadable())?;
    if !meta.is_file() { return Err(format!("{name}: não é um arquivo comum.")); }
    let bytes = meta.len();
    if bytes == 0 { return Err(format!("{name}: arquivo vazio.")); }
    if bytes > MAX_FILE_BYTES {
        return Err(format!("{name} tem {}; o limite por arquivo é 10 MB.", crate::settings::format_size(bytes)));
    }
    let mut sample = Vec::new();
    std::fs::File::open(path).and_then(|file| file.take(BINARY_SNIFF_BYTES as u64).read_to_end(&mut sample)).map_err(|_| unreadable())?;
    if looks_binary(&sample) {
        return Err(format!("{name} parece binário; o Pi só lê texto. Se quiser só citar o caminho, escreva-o na mensagem."));
    }
    let path = std::fs::canonicalize(path).map_err(|_| unreadable())?;
    Ok(FileAttachment { id: 0, path, name, bytes, missing: false })
}

/// Classifica caminhos no executor de fundo, sem acessar o estado da interface.
fn ingest_paths(paths: Vec<PathBuf>) -> Ingested {
    let mut result = Ingested::default();
    for path in paths {
        let extension = path.extension().and_then(|v| v.to_str()).unwrap_or("").to_ascii_lowercase();
        let format = match extension.as_str() {
            "png" => Some(ImageFormat::Png),
            "jpg" | "jpeg" => Some(ImageFormat::Jpeg),
            "gif" => Some(ImageFormat::Gif),
            "webp" => Some(ImageFormat::Webp),
            _ => None,
        };
        if let Some(format) = format {
            let bytes = std::fs::File::open(&path).and_then(|file| {
                let mut bytes = Vec::new();
                file.take(10 * 1024 * 1024 + 1).read_to_end(&mut bytes)?;
                Ok(bytes)
            });
            match bytes.map_err(|e| e.to_string()).and_then(|bytes| clipboard_image(format, &bytes)) {
                Ok(value) => result.images.push((path.file_name().unwrap_or_default().to_string_lossy().into_owned(), value)),
                Err(error) => result.errors.push(format!("{}: {error}", path.display())),
            }
        } else if path.is_dir() {
            result.folders.push(format!("{:?}", path.to_string_lossy()));
        } else {
            match inspect_file(&path) {
                Ok(file) => result.files.push(file),
                Err(error) => result.errors.push(error),
            }
        }
    }
    result
}

/// Relógio do rastro de ingestão, em milissegundos desde a primeira linha.
///
/// O rastro sai sem horário no stderr do CI: quando o retorno do canal demora
/// a chegar à UI, a distância entre as linhas é a única medida. A âncora é a
/// primeira linha escrita, então as diferenças não dependem de quando o
/// processo começou.
fn ingest_clock_ms() -> u128 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed().as_millis()
}

/// Linha do rastro de ingestão (`DISH_DEBUG=ingest`), com o instante relativo.
fn ingest_trace(message: impl FnOnce() -> String) {
    logging::debug_with("ingest", || format!("[{} ms] {}", ingest_clock_ms(), message()));
}

/// Consome, sem esperar, o resultado da ingestão pendente.
///
/// * `None` — ainda não chegou (canal vazio e aberto): o composer continua em
///   `paste_loading` e o quadro seguinte tenta de novo;
/// * `Some(Ok(result))` — chegou; o canal é esvaziado uma única vez;
/// * `Some(Err(()))` — o thread fechou o canal sem entregar nada.
///
/// Não há `recv().await` no caminho do quadro: o retorno sempre chega "de
/// fora", de outro thread, e esperar por ele dentro do quadro travaria a UI.
fn take_ingest(
    pending: &mut Option<async_channel::Receiver<Ingested>>,
) -> Option<Result<Ingested, ()>> {
    let receiver = pending.as_ref()?;
    let delivered = match receiver.try_recv() {
        Ok(result) => Some(Ok(result)),
        Err(async_channel::TryRecvError::Empty) => None,
        Err(async_channel::TryRecvError::Closed) => Some(Err(())),
    };
    if delivered.is_some() {
        *pending = None;
    }
    delivered
}

/// O que uma ingestão concluída deixa para a UI aplicar.
#[derive(Default)]
struct AdoptedIngest {
    /// Avisos de admissão (limite de arquivos, duplicados).
    messages: Vec<String>,
    /// Erros de leitura de cada caminho.
    errors: Vec<String>,
    /// Caminhos de pasta, que viram texto no editor.
    folders: Vec<String>,
    /// Imagens recusadas pelo orçamento total.
    dropped_images: usize,
}

/// Aplica o resultado da ingestão ao que o composer pinta, sem tocar na UI.
///
/// Separado de `apply_ingested` para o teste cobrir `paste_loading` e os anexos
/// (o estado que a sonda lê) sem precisar de um `PiClient` real.
fn adopt_ingested(
    loading: &mut bool,
    images: &mut Vec<(String, Value)>,
    files: &mut Vec<FileAttachment>,
    next_id: &mut u64,
    result: Ingested,
) -> AdoptedIngest {
    *loading = false;
    AdoptedIngest {
        folders: result.folders,
        errors: result.errors,
        dropped_images: admit_images(images, result.images),
        messages: attach_files(files, next_id, result.files),
    }
}

/// Anexa os arquivos que cabem no composer e devolve os avisos ao usuário.
///
/// Produção (`append_files`) e ingestão compartilham a mesma admissão, para o
/// teste cobrir o estado que o composer pinta.
fn attach_files(
    files: &mut Vec<FileAttachment>,
    next_id: &mut u64,
    incoming: Vec<FileAttachment>,
) -> Vec<String> {
    let (accepted, messages) = admit_files(files, incoming);
    for mut file in accepted {
        file.id = *next_id;
        *next_id += 1;
        files.push(file);
    }
    messages
}

/// Ingere caminhos num thread próprio e entrega o resultado pelo canal.
///
/// `std::fs` bloqueia e o pool de fundo do GPUI tem `max(2, cpus)` threads,
/// divididas com git, xclip e rede dentro de tarefas assíncronas; num runner
/// de 2 vCPU a ingestão podia ficar atrás delas. Um thread por anexo — no
/// máximo um por vez, porque `paste_loading` recusa o segundo — não compete
/// com ninguém e deixa o retorno num despacho explícito para a UI (#198).
///
/// O canal fechado sem valor (thread que não subiu ou morreu) chega à UI como
/// `Err`, para a ingestão falhar com aviso em vez de deixar `paste_loading`
/// ligado para sempre.
fn ingest_on_worker(paths: Vec<PathBuf>, sender: async_channel::Sender<Ingested>) {
    let spawned = std::thread::Builder::new()
        .name("dish-ingest".into())
        .spawn(move || {
            ingest_trace(|| format!(
                "ingestão: iniciada no thread próprio ({} caminho(s))", paths.len()
            ));
            let result = ingest_paths(paths);
            ingest_trace(|| "ingestão: concluída no thread próprio".into());
            // Nunca bloqueia: a UI já pode ter desistido do resultado.
            let _ = sender.try_send(result);
        });
    if let Err(error) = spawned {
        logging::warn(format_args!(
            "dish: não foi possível iniciar a ingestão do anexo: {error}"
        ));
    }
}

/// Aviso para imagens recusadas pelo orçamento total de anexos.
fn dropped_images_message() -> String {
    format!(
        "Imagens acima do limite total de {} MiB foram ignoradas.",
        MAX_ATTACHMENT_BYTES / (1024 * 1024)
    )
}

/// Separa as imagens que cabem no orçamento total das que não cabem.
///
/// Devolve quantas imagens foram recusadas; a UI decide o aviso.
fn admit_images(
    existing: &mut Vec<(String, Value)>,
    incoming: Vec<(String, Value)>,
) -> usize {
    let mut used: usize = existing.iter().map(|(_, value)| attachment_bytes(value)).sum();
    let mut dropped = 0;
    for (name, value) in incoming {
        let bytes = attachment_bytes(&value);
        if fits_attachment_budget(used, bytes) {
            used = used.saturating_add(bytes);
            existing.push((name, value));
        } else {
            dropped += 1;
        }
    }
    dropped
}

fn admit_files(existing: &[FileAttachment], incoming: Vec<FileAttachment>) -> (Vec<FileAttachment>, Vec<String>) {
    let mut accepted: Vec<FileAttachment> = Vec::new();
    let mut messages = Vec::new();
    let mut used: u64 = existing.iter().map(|file| file.bytes).sum();
    let mut excess = 0;
    let mut over_budget = false;
    for file in incoming {
        if existing.iter().chain(&accepted).any(|old| old.path == file.path) {
            messages.push(format!("{} já está anexado.", file.name));
        } else if existing.len() + accepted.len() >= MAX_FILES {
            excess += 1;
        } else if used.saturating_add(file.bytes) > MAX_FILES_TOTAL_BYTES {
            over_budget = true;
        } else {
            used += file.bytes;
            accepted.push(file);
        }
    }
    if excess > 0 { messages.push(format!("Limite de 20 arquivos por mensagem; {excess} ficaram de fora.")); }
    if over_budget { messages.push("Arquivos acima do limite total de 32 MB foram ignorados.".into()); }
    (accepted, messages)
}

/// Cita os caminhos com escape de Rust; preserva o texto quando não há arquivos.
fn compose_message(text: &str, files: &[FileAttachment]) -> String {
    if files.is_empty() { return text.to_owned(); }
    let mut message = if text.trim().is_empty() { String::new() } else { format!("{}\n\n", text.trim_end()) };
    message.push_str("Arquivos anexados:");
    for file in files { message.push_str(&format!("\n- {:?}", file.path.to_string_lossy())); }
    message
}

/// Gancho exclusivo do smoke: evita abrir um seletor nativo no teste.
///
/// O valor é um arquivo com um caminho por linha, relido a cada clique, para o
/// teste escolher anexos diferentes sem reiniciar o app. Um valor que não é
/// arquivo continua sendo lido como lista separada por `:`.
fn test_pick_paths() -> Option<Vec<PathBuf>> {
    let value = std::env::var_os("DISH_TEST_PICK_PATHS")?;
    let text = std::fs::read_to_string(&value).ok();
    Some(match text {
        Some(text) => text.lines().map(str::trim).filter(|line| !line.is_empty()).map(PathBuf::from).collect(),
        None if value.is_empty() => Vec::new(),
        None => std::env::split_paths(&value).collect(),
    })
}

fn attachment_bytes(value: &Value) -> usize {
    value
        .get("data")
        .and_then(Value::as_str)
        .map(|data| data.len().saturating_mul(3) / 4)
        .unwrap_or(0)
}

fn fits_attachment_budget(used: usize, new: usize) -> bool {
    used.saturating_add(new) <= MAX_ATTACHMENT_BYTES
}

#[derive(Clone)]
pub struct ToolCard {
    pub id: String,
    pub name: String,
    pub args: Value,
    pub args_text: String,
    pub output: String,
    pub status: ToolStatus,
    pub expanded: bool,
    pub details: Option<Value>,
    pub started_at: Option<i64>,
    pub elapsed_ms: Option<u64>,
    pub timing: Timing,
}

impl ToolCard {
    pub(crate) fn new(id: String, name: String) -> Self {
        Self {
            id,
            name,
            args: Value::Null,
            args_text: String::new(),
            output: String::new(),
            status: ToolStatus::Pending,
            expanded: false,
            details: None,
            started_at: None,
            elapsed_ms: None,
            timing: Timing::default(),
        }
    }

    fn record_result(&mut self, message: &Value) {
        if let Some(output) = tool_result_text(message) {
            self.output = output;
        }
        self.status = if message
            .get("isError")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            ToolStatus::Failed
        } else {
            ToolStatus::Ok
        };
        self.details = message.get("details").cloned();
        self.timing.record(
            message
                .get("timestamp")
                .and_then(Value::as_i64)
                .unwrap_or(0),
        );
    }


    /// The most useful single-line summary of the call's arguments.
    pub fn summary(&self) -> String {
        let args = &self.args;
        let candidate = |keys: &[&str]| -> Option<String> {
            for key in keys {
                if let Some(value) = args.get(*key).and_then(Value::as_str) {
                    return Some(value.to_string());
                }
            }
            None
        };
        let text = match self.name.as_str() {
            "bash" | "shell" | "exec" => candidate(&["command", "cmd"]),
            "read" | "write" | "edit" | "view" | "create" => candidate(&["file_path", "path", "file"]),
            "grep" | "search" => candidate(&["pattern", "query"]),
            "glob" | "find" | "ls" | "list" => candidate(&["pattern", "path", "dir"]),
            _ => None,
        };
        if let Some(text) = text {
            return text;
        }
        if !self.args_text.is_empty() {
            return truncate(&self.args_text.replace('\n', " "), 160);
        }
        match &self.args {
            Value::Null => String::new(),
            other => truncate(&other.to_string(), 160),
        }
    }

}

#[derive(Clone)]
pub struct BashCard {
    pub command: String,
    pub output: String,
    pub exit_code: Option<i64>,
    pub cancelled: bool,
    pub truncated: bool,
    pub status: ToolStatus,
    pub timing: Timing,
}

pub enum Block {
    Text(String),
    Thinking {
        text: String,
        done: bool,
        expanded: bool,
    },
    Tool(Box<ToolCard>),
    Bash(Box<BashCard>),
    Note {
        label: String,
        text: String,
        tone: Tone,
    },
}

pub struct Message {
    pub role: Role,
    pub blocks: Vec<Block>,
    pub streaming: bool,
    /// Quando o Pi criou a mensagem.
    pub timestamp: i64,
    pub timestamp_origin: TimeOrigin,
    pub timing: Timing,
    /// Quando o Dish viu esta mensagem terminar, em ms locais. `0` quando a
    /// mensagem veio de uma sessão restaurada e o dado não existe.
    pub finished_at: i64,
    pub usage: Option<Value>,
    pub stop_reason: Option<String>,
    pub error: Option<String>,
    pub local: bool,
    pub model: Option<String>,
}

impl Message {
    fn new(role: Role) -> Self {
        Self {
            role,
            blocks: Vec::new(),
            streaming: false,
            timestamp: 0,
            timestamp_origin: TimeOrigin::Pi,
            timing: Timing::default(),
            finished_at: 0,
            usage: None,
            stop_reason: None,
            error: None,
            local: false,
            model: None,
        }
    }

    fn record_timestamp(&mut self, timestamp: i64) {
        if let Some(timestamp) = crate::metadata::valid_timestamp(timestamp) {
            self.timestamp = timestamp;
            self.timestamp_origin = TimeOrigin::Pi;
        }
    }

    pub fn text(&self) -> String {
        let mut out = String::new();
        for block in &self.blocks {
            if let Block::Text(text) = block {
                if !out.is_empty() {
                    out.push('\n');
                }
                out.push_str(text);
            }
        }
        out
    }

}

/// A última demanda do usuário que vale a pena mostrar como título.
///
/// Caminha de trás para frente: um follow-up curto ("sim", "continue") é
/// pulado para o título continuar descrevendo a tarefa, mas se todas as
/// mensagens forem curtas a mais recente ainda é usada. Sem mensagem do
/// usuário não há título.
pub fn demand_title(messages: &[Message], max_chars: usize) -> Option<String> {
    let mut fallback = None;
    for message in messages.iter().rev().filter(|m| m.role == Role::User) {
        let text = message.text();
        let Some(title) = crate::demand::clip(&text, max_chars) else {
            continue;
        };
        if crate::demand::is_substantive(&text) {
            return Some(title);
        }
        if fallback.is_none() {
            fallback = Some(title);
        }
    }
    fallback
}

#[derive(Clone, Default)]
pub struct ModelInfo {
    pub id: String,
    pub provider: String,
    #[allow(dead_code)]
    pub reasoning: bool,
    pub context_window: u64,
}

impl ModelInfo {
    fn from_value(value: &Value) -> Option<Self> {
        Some(Self {
            id: value.get("id")?.as_str()?.to_string(),
            provider: value
                .get("provider")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            reasoning: value.get("reasoning").and_then(Value::as_bool).unwrap_or(false),
            context_window: value
                .get("contextWindow")
                .and_then(Value::as_u64)
                .unwrap_or(0),
        })
    }

}

/// Modelos que este processo do Pi não deveria (ou deveria) ter.
///
/// `missing` é um provedor recém-conectado que o snapshot de startup ainda não
/// conhece. `extra` é o contrário: a conversa ainda lista um provedor cuja
/// credencial o adaptador já não reporta. Ambos tornam o snapshot desatualizado.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct CatalogMismatch {
    missing: Vec<String>,
    extra: Vec<String>,
}

fn catalog_mismatch(
    catalog: &crate::providers::ProviderCatalog,
    models: &[ModelInfo],
) -> CatalogMismatch {
    let available: BTreeSet<&str> = models.iter()
        .map(|model| model.provider.as_str())
        .filter(|provider| !provider.is_empty())
        .collect();
    let missing = catalog.configured.iter()
        .filter(|provider| !available.contains(provider.as_str()))
        .cloned()
        .collect();
    // Só compara provedores que o adaptador conhece. Um modelo sintético ou de
    // uma extensão fora do catálogo não é prova de snapshot velho.
    let extra = available.iter()
        .filter(|provider| catalog.known.contains(**provider)
            && !catalog.configured.contains(**provider))
        .map(|provider| (*provider).to_string())
        .collect();
    CatalogMismatch { missing, extra }
}

fn catalog_warning(mismatch: &CatalogMismatch) -> Option<String> {
    let missing = mismatch.missing.join(", ");
    let extra = mismatch.extra.join(", ");
    match (missing.is_empty(), extra.is_empty()) {
        (true, true) => None,
        (false, true) => Some(format!(
            "Catálogo desta conversa desatualizado: o Pi deste processo ainda não reconhece os modelos de {missing}. Reabra esta conversa para ele recalcular o catálogo."
        )),
        (true, false) => Some(format!(
            "Catálogo desta conversa desatualizado: ainda lista modelos de {extra}, mas a credencial não está configurada. Reabra esta conversa para o Pi recalcular o catálogo."
        )),
        (false, false) => Some(format!(
            "Catálogo desta conversa desatualizado: o Pi ainda não reconhece os modelos de {missing}; e a conversa ainda lista {extra}, cuja credencial não está configurada. Reabra esta conversa para o Pi recalcular o catálogo."
        )),
    }
}

#[derive(Clone)]
pub struct CommandInfo {
    pub name: String,
    pub description: String,
    /// Where Pi found the command: `prompt`, `skill`, or `extension`.
    #[allow(dead_code)]
    pub source: String,
}

#[derive(Clone)]
pub struct Toast {
    pub id: u64,
    pub text: String,
    pub tone: Tone,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BannerAction {
    ReopenConversation,
}

#[derive(Clone)]
pub struct Banner {
    pub text: String,
    /// Structured metadata from a Pi turn error, never transport diagnostics.
    pub detail: Option<String>,
    pub tone: Tone,
    pub action: Option<BannerAction>,
}

impl Banner {
    fn from_pi_error(message: &Value) -> Option<Self> {
        let (text, aborted) = turn_end_error(message)?;
        // Only metadata on Pi's failing assistant message. Do not serialize the
        // whole message: content, usage and arbitrary fields are not diagnostics.
        let mut detail = serde_json::Map::new();
        for key in ["stopReason", "api", "provider", "model"] {
            if let Some(value) = message.get(key).filter(|value| !value.is_null()) {
                detail.insert(key.to_owned(), value.clone());
            }
        }
        Some(Self {
            text,
            detail: if detail.is_empty() {
                None
            } else {
                serde_json::to_string_pretty(&detail).ok()
            },
            tone: if aborted { Tone::Warning } else { Tone::Error },
            action: None,
        })
    }
}

/// Assemble clipboard text solely from the banner and metadata already in memory.
pub fn banner_copy_text(
    banner: &Banner,
    pi_version: Option<&str>,
    pi_program: Option<&str>,
    session: Option<&str>,
) -> String {
    let mut text = format!(
        "Dish {} — {}/{}\nPi {}",
        crate::version::release_version(),
        std::env::consts::OS,
        std::env::consts::ARCH,
        pi_version.filter(|s| !s.trim().is_empty()).unwrap_or("desconhecido"),
    );
    if let Some(program) = pi_program.filter(|s| !s.trim().is_empty()) {
        text.push_str(&format!(" — {program}"));
    }
    if let Some(session) = session.filter(|s| !s.trim().is_empty()) {
        text.push_str(&format!("\nSessão: {session}"));
    }
    text.push_str("\nErro do Pi: ");
    text.push_str(&banner.text);
    if let Some(detail) = banner.detail.as_deref().filter(|s| !s.trim().is_empty()) {
        text.push_str("\n\n");
        text.push_str(detail);
    }
    text
}

/// Pedidos que a conversa não consegue executar sozinha, porque dependem de
/// reiniciar o processo do Pi no workspace.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum AppStateEvent {
    ReopenConversation,
}

/// Uma leitura de catálogo pedida depois de uma mudança de credencial.
///
/// O id amarra a resposta à pergunta certa: uma lista que já estava a caminho
/// não pode ser confundida com a comparação nova.
struct CatalogCheck {
    request_id: String,
    catalog: crate::providers::ProviderCatalog,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ModalKind {
    Select,
    Confirm,
    Input,
    Editor,
}

pub struct Modal {
    pub id: String,
    pub kind: ModalKind,
    pub title: String,
    pub message: Option<String>,
    pub options: Vec<String>,
    /// Shown as the editor's placeholder text.
    #[allow(dead_code)]
    pub placeholder: Option<String>,
    /// True for `Input` and `Editor` dialogs, which collect free text.
    pub wants_input: bool,
}

/// Session status as reported by `get_state`.
#[derive(Default, Clone)]
pub struct SessionState {
    pub id: Option<String>,
    pub file: Option<String>,
    pub name: Option<String>,
    pub message_count: usize,
    pub is_compacting: bool,
    pub auto_compaction: bool,
    pub steering_mode: String,
    pub follow_up_mode: String,
}

/// Pedido do cabeçalho no modo chat, consumido pelo workspace.
#[derive(Clone, Debug, PartialEq)]
pub enum ChatRequest {
    New,
    Open(std::path::PathBuf),
}

/// Alvo de um menu de contexto aberto dentro da conversa (composer ou resposta).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ContextMenuKind {
    Composer,
    Response {
        reply_text: String,
        selected_text: Option<String>,
    },
}

/// Estado do menu de contexto aberto no `AppState`.
pub struct ContextMenuState {
    pub kind: ContextMenuKind,
    pub anchor: Point<Pixels>,
    pub selected: usize,
    pub return_focus: FocusHandle,
}

pub struct AppState {
    pub visible: bool,
    /// Composer ocupando a área do transcript, para editar texto longo.
    pub composer_expanded: bool,
    pub disconnected: bool,
    pub new_session_requested: bool,
    pub loading: bool,
    /// Se esta conversa foi aberta a partir de uma sessão salva e aguarda o histórico inicial.
    pub restoring_session: bool,
    /// Título conhecido pelo catálogo enquanto o histórico e o estado do Pi ainda não chegaram.
    pub initial_title: Option<String>,
    /// Quando esta conversa foi aberta nesta janela.
    pub created_at: std::time::SystemTime,
    /// Última execução: o prompt mais recente enviado. `None` até o primeiro.
    pub last_run: Option<std::time::SystemTime>,
    pub client: PiClient,
    /// Pasta onde o Pi executa; `None` é a sessão-thread ainda sem pasta
    /// (#322): cliente dormente, nenhum processo iniciado.
    pub cwd: Option<PathBuf>,
    pub git_context: crate::git_context::GitContext,
    git_refreshing: bool,
    git_refresh_again: bool,
    pub editor: Entity<Editor>,
    /// A second editor used by extension dialogs.
    pub modal_editor: Entity<Editor>,
    pub model_search: Entity<Editor>,
    pub model_search_focus_pending: bool,
    /// Linha destacada no seletor de modelos e a busca da qual ela veio.
    model_index: usize,
    model_query: String,
    pub model_scroll: ScrollHandle,
    /// Busca dentro da janela de atalhos.
    pub help_search: Entity<Editor>,
    /// Foco pendente para a busca de atalhos, consumido no próximo frame.
    pub help_focus_pending: bool,
    pub composer_scroll: ScrollHandle,
    pub pasted_images: Vec<(String, Value)>,
    pub paste_loading: bool,
    pending_attachment_prompts: HashMap<String, PendingAttachments>,
    pub attached_files: Vec<FileAttachment>,
    attachment_seq: u64,
    /// Ingestão de anexos ainda não aplicada (#198).
    ///
    /// O resultado chega de um thread próprio. Dois caminhos o consomem, o que
    /// chegar primeiro: a tarefa de primeiro plano (que desperta a janela) e o
    /// próprio quadro, em `render`. Num runner de 2 vCPU o despertar da tarefa
    /// pode ficar muito atrás do quadro, e o quadro é o que o usuário vê.
    ingest_pending: Option<async_channel::Receiver<Ingested>>,

    pub messages: Vec<Message>,
    /// Mensagem apontada pela busca; apenas apresentação, nunca persistida.
    pub search_message: Option<usize>,
    pub search_query: Option<String>,
    pub list_state: ListState,
    list_count: usize,
    /// Bumped whenever the transcript changes; content search caches snapshots.
    transcript_revision: u64,
    /// toolCallId -> (message index, block index)
    tool_slots: HashMap<String, (usize, usize)>,
    /// content index -> block index, for the message currently streaming
    content_slots: HashMap<usize, usize>,
    streaming_message: Option<usize>,
    /// Command id -> local bash message index
    local_bash: HashMap<String, usize>,
    /// Index of an optimistically-rendered user message awaiting its echo.
    pending_local_user: Option<usize>,

    pub streaming: bool,
    agent_active: bool,
    /// Monotonic counter of completed agent runs (not individual tool turns).
    pub completed_runs: u64,
    /// Completed runs with live assistant text, not merely an agent_end event.
    pub completed_content_runs: u64,
    response_tracker: crate::session_activity::ResponseTracker,
    /// O erro da execução atual já apareceu em `message_end`.
    run_error_in_transcript: bool,
    pub last_activity: Option<std::time::SystemTime>,
    /// Quando a última execução terminou (agent_end) nesta janela. Base da ordem "por conclusão".
    pub last_completed: Option<std::time::SystemTime>,
    pub activity_error: bool,
    pub activity_interrupted: bool,
    pub activity: Option<String>,

    pub session: SessionState,
    pub model: Option<ModelInfo>,
    pub models: Vec<ModelInfo>,
    /// Modelos ocultos apenas no seletor do Dish (`provider/id`).
    pub hidden_models: BTreeSet<String>,
    pub thinking_level: Option<String>,
    pub thinking_levels: Vec<String>,
    pub model_sync: crate::model_sync::ModelSync,
    pub stats: Option<Value>,
    pub commands: Vec<CommandInfo>,

    pub steering_queue: Vec<String>,
    pub follow_up_queue: Vec<String>,

    pub sidebar: bool,
    /// Modo chat ligado pelo workspace a cada quadro (esconde inspetor/git).
    pub chat_mode: bool,
    /// Pedido de troca de modo feito pelo toggle do cabeçalho. O workspace
    /// consome no próximo render e zera.
    pub mode_request: Option<crate::preferences::WorkspaceMode>,
    /// Linhas do histórico de conversas de chat, ligadas pelo workspace a
    /// cada quadro (descoberta e filtro moram lá, não aqui).
    pub chat_history: Vec<crate::chat::ChatSessionEntry>,
    /// Lista de histórico aberta; o workspace observa a transição para
    /// redesconrir as sessões de chat.
    pub chat_history_open: bool,
    pub chat_history_scroll: ScrollHandle,
    /// Pedido do cabeçalho do chat (nova conversa / abrir uma do histórico).
    /// O workspace consome no próximo render e zera, como o `mode_request`.
    pub chat_request: Option<ChatRequest>,
    /// Prompt aceito sem pasta (#322): envio adiado até o Pi nascer na pasta
    /// escolhida; o workspace o passa como `initial_prompt`.
    pub pending_folder_prompt: Option<String>,
    /// Pedido do chip de pasta do cabeçalho: limites do clique, consumido pelo
    /// workspace para abrir o seletor de pasta ancorado nele.
    pub folder_menu_request: Option<Bounds<Pixels>>,
    /// Largura ocupada à esquerda da conversa (trilho e gaveta encaixada),
    /// informada pelo workspace a cada quadro.
    pub left_chrome: f32,
    pub model_menu: bool,
    /// Se a abertura automática do inspetor já foi decidida nesta janela.
    pub inspector_initialized: bool,
    /// Menu de esforço, ancorado no compositor.
    pub effort_menu: bool,
    /// Fila de mensagens pendentes aberta.
    pub queue_open: bool,
    /// Highlighted row in the slash menu, and the query it was chosen for.
    slash_index: usize,
    slash_query: String,
    slash_dismissed: bool,
    pub thinking_menu: bool,
    pub help_open: bool,
    /// Menu de contexto (botão direito) aberto no composer ou numa resposta.
    pub context_menu: Option<ContextMenuState>,
    pub context_menu_focus: FocusHandle,
    /// Espelha overlays abertos no `Workspace` (menus, configurações, modais)
    /// para impedir a abertura simultânea de um segundo menu.
    pub workspace_overlay_open: bool,

    pub toasts: Vec<Toast>,
    pub banner: Option<Banner>,
    /// Leitura de catálogo pendente cuja resposta será comparada com o estado
    /// de provedores reportado pelo adaptador.
    catalog_check: Option<CatalogCheck>,
    /// Um reinício desta conversa está em andamento.
    pub reopening: bool,
    pub modal: Option<Modal>,
    /// Linha destacada nos diálogos de seleção de extensões.
    modal_index: usize,
    /// Keeps the highlighted option visible in long extension dialogs.
    pub modal_scroll: ScrollHandle,
    pub composer_focus_pending: bool,
    pub ext_status: Vec<(String, String)>,
    pub ext_widget: Vec<String>,
    pub title_override: Option<String>,
    pub show_thinking: bool,
    /// Títulos de sessão gerados pelo modelo da sessão. Opt-in: gasta tokens.
    pub generated_titles: bool,
    /// RPC id, candidate name and revision awaiting Pi confirmation.
    pending_title_name: Option<(String, String, u64)>,
    /// Invalidates in-flight results on manual rename, reset or preference change.
    title_revision: u64,
    /// Demanda de uma geração em andamento, para não repetir a chamada.
    title_generation: Option<String>,
    /// Demanda já tentada (inclusive falha de geração/persistência). Sem retry
    /// em loop a cada rodada.
    title_failure: Option<String>,

    /// Escolha explícita do usuário sobre abrir o grupo de atividade de um turno.
    activity_override: HashMap<usize, bool>,
    toast_seq: u64,
    /// A prompt supplied on the command line, sent once the session is up.
    initial_prompt: Option<String>,
}

impl EventEmitter<AppStateEvent> for AppState {}

pub struct AppEditors {
    pub composer: Entity<Editor>,
    pub modal: Entity<Editor>,
    pub model_search: Entity<Editor>,
    pub help_search: Entity<Editor>,
}

impl AppState {
    pub fn new(
        cwd: Option<PathBuf>,
        client: PiClient,
        editors: AppEditors,
        initial_prompt: Option<String>,
        cx: &mut Context<Self>,
    ) -> Self {
        let AppEditors { composer: editor, modal: modal_editor, model_search, help_search } = editors;
        let list_state = ListState::new(0, ListAlignment::Top, px(600.));
        list_state.set_follow_mode(FollowMode::Tail);
        // O botão "ir para o fim" precisa saber quando o usuário rolou para cima.
        let weak = cx.entity().downgrade();
        list_state.set_scroll_handler(move |_event, _window, cx| {
            weak.update(cx, |_state, cx| cx.notify()).ok();
        });
        cx.observe(&editor, |_, _, cx| cx.notify()).detach();
        cx.observe(&model_search, |_, _, cx| cx.notify()).detach();
        cx.observe(&help_search, |_, _, cx| cx.notify()).detach();

        Self {
            visible: false,
            composer_expanded: false,
            disconnected: false,
            new_session_requested: false,
            loading: true,
            restoring_session: false,
            initial_title: None,
            created_at: std::time::SystemTime::now(),
            last_run: None,
            client,
            cwd,
            git_context: crate::git_context::GitContext::Loading,
            git_refreshing: false,
            git_refresh_again: false,
            editor,
            modal_editor,
            model_search,
            model_search_focus_pending: false,
            model_index: 0,
            model_query: String::new(),
            model_scroll: ScrollHandle::new(),
            help_search,
            help_focus_pending: false,
            composer_scroll: ScrollHandle::new(),
            pasted_images: Vec::new(),
            paste_loading: false,
            pending_attachment_prompts: HashMap::new(),
            attached_files: Vec::new(),
            attachment_seq: 1,
            ingest_pending: None,
            messages: Vec::new(),
            search_message: None,
            search_query: None,
            list_state,
            list_count: 0,
            transcript_revision: 0,
            tool_slots: HashMap::new(),
            content_slots: HashMap::new(),
            streaming_message: None,
            local_bash: HashMap::new(),
            pending_local_user: None,
            streaming: false,
            agent_active: false,
            completed_runs: 0,
            completed_content_runs: 0,
            response_tracker: crate::session_activity::ResponseTracker::default(),
            run_error_in_transcript: false,
            last_activity: None,
            last_completed: None,
            activity_error: false,
            activity_interrupted: false,
            activity: None,
            session: SessionState {
                auto_compaction: true,
                ..Default::default()
            },
            model: None,
            models: Vec::new(),
            hidden_models: BTreeSet::new(),
            thinking_level: None,
            thinking_levels: Vec::new(),
            model_sync: crate::model_sync::ModelSync::default(),
            stats: None,
            commands: Vec::new(),
            steering_queue: Vec::new(),
            follow_up_queue: Vec::new(),
            sidebar: true,
            chat_mode: false,
            mode_request: None,
            chat_history: Vec::new(),
            chat_history_open: false,
            chat_history_scroll: ScrollHandle::new(),
            chat_request: None,
            pending_folder_prompt: None,
            folder_menu_request: None,
            left_chrome: crate::theme::RAIL_WIDTH,
            model_menu: false,
            inspector_initialized: false,
            effort_menu: false,
            queue_open: false,
            slash_index: 0,
            slash_query: String::new(),
            slash_dismissed: false,
            thinking_menu: false,
            help_open: false,
            context_menu: None,
            context_menu_focus: cx.focus_handle(),
            workspace_overlay_open: false,
            toasts: Vec::new(),
            banner: None,
            catalog_check: None,
            reopening: false,
            modal: None,
            modal_index: 0,
            modal_scroll: ScrollHandle::new(),
            composer_focus_pending: false,
            ext_status: Vec::new(),
            ext_widget: Vec::new(),
            title_override: None,
            show_thinking: true,
            generated_titles: false,
            pending_title_name: None,
            title_revision: 0,
            title_generation: None,
            title_failure: None,
            activity_override: HashMap::new(),
            toast_seq: 1,
            initial_prompt,
        }
    }

    /// Consultas concorrentes são agrupadas. Se houver mudança durante uma
    /// leitura, uma única consulta extra captura o estado mais recente.
    pub fn refresh_git(&mut self, cx: &mut Context<Self>) {
        if self.cwd.is_none() {
            // Sem pasta não há repositório para descrever (#322).
            self.git_context = crate::git_context::GitContext::NotRepository;
            return;
        }
        if self.git_refreshing {
            self.git_refresh_again = true;
            return;
        }
        self.git_refreshing = true;
        let Some(cwd) = self.cwd.clone() else {
            return;
        };
        cx.spawn(async move |this, cx| {
            // Agrupa abertura/seleção e rajadas de eventos, sem polling contínuo.
            cx.background_executor().timer(std::time::Duration::from_millis(150)).await;
            let result = cx.background_executor().spawn({
                let cwd = cwd.clone();
                async move { crate::git_context::discover(&cwd) }
            }).await;
            let _ = this.update(cx, |state, cx| {
                if state.cwd.as_deref() == Some(cwd.as_path()) { state.git_context = result; }
                state.git_refreshing = false;
                let again = std::mem::take(&mut state.git_refresh_again) || state.cwd.as_deref() != Some(cwd.as_path());
                if again { state.refresh_git(cx); }
                cx.notify();
            });
        }).detach();
    }

    /// Accepts a command id or reports a transport error.  The caller only
    /// updates optimistic UI state when this returns `Some`.
    fn send_rpc(&mut self, result: SendResult<String>, cx: &mut Context<Self>) -> Option<String> {
        match result {
            Ok(id) => Some(id),
            Err(error) => {
                self.report_rpc_error(error, cx);
                None
            }
        }
    }

    fn mark_disconnected(&mut self, message: String, cx: &mut Context<Self>) {
        self.model_sync.transport_failed();
        self.thinking_levels.clear();
        self.effort_menu = false;
        self.thinking_menu = false;
        if self.disconnected {
            return;
        }
        self.activity = None;
        self.streaming = false;
        self.agent_active = false;
        self.disconnected = true;
        self.activity_error = true;
        self.last_activity = Some(std::time::SystemTime::now());
        self.loading = false;
        self.push_toast(message, Tone::Error, cx);
    }

    fn report_rpc_error(&mut self, error: RpcSendError, cx: &mut Context<Self>) {
        if error == RpcSendError::Closed && self.disconnected {
            return;
        }
        let tone = match error {
            RpcSendError::QueueFull | RpcSendError::TooLarge => Tone::Warning,
            RpcSendError::Closed => {
                self.disconnected = true;
                self.streaming = false;
                self.agent_active = false;
                self.loading = false;
                self.activity = None;
                self.activity_error = true;
                Tone::Error
            }
        };
        self.push_toast(format!("Não foi possível enviar ao Pi: {error}"), tone, cx);
    }

    /// Subscribe to the Pi process and pull the initial session state.
    pub fn start(&mut self, cx: &mut Context<Self>) {
        if self.cwd.is_none() {
            // Sessão sem pasta (#322): o Pi só nasce quando o usuário escolhe
            // a pasta no chip do cabeçalho. Nada de RPC, leitura ou git aqui.
            self.loading = false;
            self.git_context = crate::git_context::GitContext::NotRepository;
            return;
        }
        self.refresh_git(cx);
        let records = self.client.records.clone();
        cx.spawn(async move |this, cx| {
            while let Ok(record) = records.recv().await {
                let alive = this.update(cx, |state, cx| state.handle_record(record, cx));
                if alive.is_err() {
                    break;
                }
            }
            let _ = this.update(cx, |state, cx| {
                state.mark_disconnected(
                    "O Pi encerrou. Reinicie o Dish para reconectar.".to_string(),
                    cx,
                );
            });
        })
        .detach();

        let logs = self.client.logs.clone();
        cx.spawn(async move |this, cx| {
            let mut reported_error = false;
            while let Ok(diagnostic) = logs.recv().await {
                crate::logging::warn(format_args!("{}", diagnostic.log_message()));
                if diagnostic.is_error && !reported_error {
                    reported_error = true;
                    let alive = this.update(cx, |state, cx| {
                        state.push_toast(
                            diagnostic.toast_message().to_string(),
                            Tone::Warning,
                            cx,
                        );
                    });
                    if alive.is_err() {
                        break;
                    }
                }
            }
        })
        .detach();

        let failures = self.client.failures.clone();
        cx.spawn(async move |this, cx| {
            while let Ok(message) = failures.recv().await {
                let _ = this.update(cx, |state, cx| {
                    state.mark_disconnected(message, cx);
                });
            }
        })
        .detach();

        // Prime the UI with everything it needs to render a full frame.
        self.request_model_sync(crate::model_sync::Request::State, cx);
        for command in [
            "get_available_models",
            "get_session_stats",
            "get_commands",
            "get_messages",
        ] {
            let result = self.client.call(command, Value::Null);
            self.send_rpc(result, cx);
        }

        if let Some(prompt) = self.initial_prompt.take() {
            self.submit_text(prompt, cx);
        }
    }


    // ----------------------------------------------------------------- records

    fn handle_record(&mut self, record: Value, cx: &mut Context<Self>) {
        self.transcript_revision = self.transcript_revision.wrapping_add(1);
        let kind = record
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let dirty = self.apply_record(&kind, &record, cx);
        self.sync_list();
        if let Some(index) = dirty {
            if index < self.list_count {
                self.list_state.remeasure_items(index..index + 1);
            }
        }
        cx.notify();
    }

    fn apply_record(
        &mut self,
        kind: &str,
        record: &Value,
        cx: &mut Context<Self>,
    ) -> Option<usize> {
        self.response_tracker.observe(kind, record);
        self.completed_content_runs = self.response_tracker.completed;
        // Only boundaries affect navigator ordering; streaming deltas do not.
        if matches!(kind, "agent_start" | "agent_end" | "tool_execution_start" | "tool_execution_end" | "extension_ui_request" | "queue_update" | "compaction_start" | "compaction_end") {
            self.last_activity = Some(std::time::SystemTime::now());
        }
        if kind == "extension_error"
            || (kind == "compaction_end" && record["aborted"] != true && record.get("errorMessage").and_then(Value::as_str).is_some())
            || (kind == "auto_retry_end" && record.get("success").and_then(Value::as_bool) == Some(false)) {
            self.activity_error = true;
        }
        if kind == "compaction_end" && record.get("aborted").and_then(Value::as_bool) == Some(true) {
            self.activity_interrupted = true;
        }
        match kind {
            "response" => {
                if let Some(response) = RpcResponse::parse(record) {
                    return self.apply_response(response, cx);
                }
                None
            }
            "agent_start" => {
                self.refresh_git(cx);
                self.agent_active = true;
                self.activity_error = false;
                self.activity_interrupted = false;
                // Um aviso da execução anterior não vale mais; falhas ficam no
                // transcript (ou viram nota no turn_end).
                self.banner = None;
                self.run_error_in_transcript = false;
                self.streaming = true;
                self.activity = Some("Pensando…".into());
                None
            }
            "turn_start" => {
                self.streaming = true;
                self.activity = Some("Pensando…".into());
                None
            }
            "agent_end" => {
                self.refresh_git(cx);
                self.agent_active = false;
                self.completed_runs = self.completed_runs.saturating_add(1);
                self.streaming = false;
                self.activity = None;
                self.last_completed = Some(std::time::SystemTime::now());
                None
            }
            "agent_settled" => {
                self.agent_active = false;
                self.streaming = false;
                self.activity = None;
                self.refresh_after_settle(cx);
                self.maybe_generate_title(cx);
                None
            }
            "message_start" => self.apply_message_start(record),
            "message_update" => self.apply_message_update(record),
            "message_end" => self.apply_message_end(record),
            "turn_end" => {
                let mut pushed = None;
                if let Some(message) = record.get("message") {
                    let (failed, interrupted) = crate::session_activity::message_outcome(message);
                    self.activity_interrupted |= interrupted;
                    self.activity_error |= failed;
                    if let Some(banner) = Banner::from_pi_error(message) {
                        self.activity_error |= banner.tone == Tone::Error;
                        self.banner = Some(banner);
                        if let Some(note) = turn_end_note(message, self.run_error_in_transcript) {
                            pushed = Some(self.push_message(note));
                        }
                    }
                }
                self.streaming = false;
                self.activity = None;
                pushed
            }
            "tool_execution_start" => self.apply_tool_start(record),
            "tool_execution_update" => self.apply_tool_update(record),
            "tool_execution_end" => {
                self.activity_error |= record.get("isError").and_then(Value::as_bool).unwrap_or(false);
                self.apply_tool_end(record)
            }
            "bash_execution_update" => self.apply_bash_delta(record),
            "queue_update" => {
                self.steering_queue = string_array(record.get("steering"));
                self.follow_up_queue = string_array(record.get("followUp"));
                None
            }
            "thinking_level_changed" => {
                if !self.model_sync.ready {
                    // A state snapshot already in flight may predate this event.
                    // During set_model itself the following state query suffices.
                    if self.model_sync.querying() {
                        self.request_model_sync(crate::model_sync::Request::State, cx);
                    }
                    return None;
                }
                self.thinking_level = record
                    .get("level")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                self.sync_effort_accent();
                None
            }
            "session_info_changed" => {
                let name = record.get("name").and_then(Value::as_str).map(str::to_string);
                self.observe_session_name(name);
                None
            }
            "compaction_start" => {
                let reason = record
                    .get("reason")
                    .and_then(Value::as_str)
                    .unwrap_or("manual");
                self.banner = Some(Banner {
                    text: format!("Compactando o contexto ({reason})…"),
                    detail: None,
                    tone: Tone::Info,
                    action: None,
                });
                self.activity = Some("Compactando…".into());
                self.session.is_compacting = true;
                None
            }
            "compaction_end" => {
                self.session.is_compacting = false;
                if record.get("aborted").and_then(Value::as_bool).unwrap_or(false) {
                    self.banner = None;
                    self.push_toast("Compactação cancelada".into(), Tone::Warning, cx);
                } else if let Some(error) = record.get("errorMessage").and_then(Value::as_str) {
                    self.banner = None;
                    self.push_toast(format!("Falha na compactação: {error}"), Tone::Error, cx);
                } else if let Some(result) = record.get("result") {
                    let before = result.get("tokensBefore").and_then(Value::as_u64).unwrap_or(0);
                    let after = result
                        .get("estimatedTokensAfter")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    let summary = result
                        .get("summary")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    self.banner = None;
                    self.push_message(self.summary_message("Contexto compactado", &summary, before, after));
                    self.push_toast(
                        format!("Compactado {} → {} tokens", compact_number(before), compact_number(after)),
                        Tone::Success,
                        cx,
                    );
                } else {
                    self.banner = None;
                }
                self.refresh_after_settle(cx);
                None
            }
            "auto_retry_start" => {
                let attempt = record.get("attempt").and_then(Value::as_u64).unwrap_or(1);
                let max = record.get("maxAttempts").and_then(Value::as_u64).unwrap_or(3);
                let message = record
                    .get("errorMessage")
                    .and_then(Value::as_str)
                    .unwrap_or("transient error");
                self.banner = Some(Banner {
                    text: format!("Tentando novamente ({attempt}/{max}) — {message}"),
                    detail: None,
                    tone: Tone::Warning,
                    action: None,
                });
                None
            }
            "auto_retry_end" => {
                let success = record.get("success").and_then(Value::as_bool).unwrap_or(false);
                if success {
                    self.banner = None;
                } else {
                    let error = record
                        .get("finalError")
                        .and_then(Value::as_str)
                        .unwrap_or("request failed");
                    self.banner = Some(Banner {
                        text: format!("A solicitação falhou: {error}"),
                        detail: None,
                        tone: Tone::Error,
                        action: None,
                    });
                }
                None
            }
            "summarization_retry_scheduled" => {
                self.banner = Some(Banner {
                    text: "Tentando resumir novamente…".into(),
                    detail: None,
                    tone: Tone::Warning,
                    action: None,
                });
                None
            }
            "summarization_retry_finished" => {
                self.banner = None;
                None
            }
            "extension_error" => {
                let path = record
                    .get("extensionPath")
                    .and_then(Value::as_str)
                    .unwrap_or("extension");
                let error = record
                    .get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown error");
                self.push_toast(format!("{path}: {error}"), Tone::Error, cx);
                None
            }
            "extension_ui_request" => {
                self.apply_extension_ui(record, cx);
                None
            }
            _ => None,
        }
    }

    fn apply_response(&mut self, response: RpcResponse, cx: &mut Context<Self>) -> Option<usize> {
        let sync_owned = self.model_sync.owns(response.id.as_deref());
        if matches!(response.command.as_str(), "set_model" | "get_state" | "get_available_thinking_levels") && !sync_owned {
            return None;
        }
        let outcome = self.model_sync.respond(response.id.as_deref(), response.success);
        if let Some(next) = outcome.next {
            self.send_model_sync(next, cx);
        }
        if outcome.failed {
            if response.command == "set_model" {
                // A superseded intermediate choice may now be active in Pi.
                self.model = None;
                self.thinking_level = None;
            }
            self.push_toast("Não foi possível atualizar o modelo e seus níveis de esforço. Tente selecionar o modelo novamente.".into(), Tone::Warning, cx);
            return None;
        }
        if sync_owned && outcome.accepted.is_none() {
            // This transaction was superseded. Do not apply its failure or data.
            return None;
        }
        let accept_model_state = matches!(outcome.accepted, Some(crate::model_sync::Request::State));
        let accept_levels = matches!(outcome.accepted, Some(crate::model_sync::Request::Levels));
        if self.pending_title_name.as_ref().is_some_and(|(id, _, _)| response.id.as_ref() == Some(id)) {
            if let Some((_, title, revision)) = self.pending_title_name.take() {
                if revision == self.title_revision {
                    if response.success {
                        self.session.name = Some(title);
                    } else {
                        self.push_toast("Não foi possível salvar o título da sessão no Pi.".into(), Tone::Warning, cx);
                    }
                }
            }
            return None;
        }
        if let Some(PendingAttachments { text, images, files }) = response.id.as_ref().and_then(|id| self.pending_attachment_prompts.remove(id)) {
            if !response.success {
                self.append_images(images, cx);
                self.append_files(files, cx);
                if self.editor.read(cx).is_empty(cx) {
                    self.editor.update(cx, |editor, cx| editor.set_text(text, cx));
                }
                self.streaming = false;
                self.activity = None;
            }
        }
        if !response.success {
            if response.command == "set_thinking_level" {
                self.request_model_sync(crate::model_sync::Request::State, cx);
            }
            self.activity_error = true;
            if response.command == "get_messages" {
                self.loading = false;
            }
            if let Some(error) = &response.error {
                self.banner = Some(Banner {
                    text: format!("{}: {error}", response.command),
                    detail: None,
                    tone: Tone::Error,
                    action: None,
                });
            }
            if response.command == "bash" {
                if let Some(index) = response
                    .id
                    .as_ref()
                    .and_then(|id| self.local_bash.remove(id))
                {
                    if let Some(Block::Bash(card)) = self
                        .messages
                        .get_mut(index)
                        .and_then(|entry| entry.blocks.first_mut())
                    {
                        card.status = ToolStatus::Failed;
                        card.output = response
                            .error
                            .clone()
                            .unwrap_or_else(|| "Comando rejeitado pelo Pi".into());
                        card.timing.finish();
                    }
                    return Some(index);
                }
            }
            // A rejected prompt should not leave a phantom message behind.
            if response.command == "prompt" {
                if let Some(index) = self.pending_local_user.take() {
                    if index < self.messages.len() {
                        self.messages.remove(index);
                        self.list_state.reset(self.messages.len());
                        self.list_count = self.messages.len();
                    }
                }
            }
            return None;
        }
        match response.command.as_str() {
            "set_model" => {
                // This is Pi's confirmed model, not the user's optimistic choice.
                self.model = ModelInfo::from_value(&response.data);
                self.thinking_level = None;
                None
            }
            "get_state" => {
                let data = &response.data;
                if accept_model_state {
                    self.model = data.get("model").and_then(ModelInfo::from_value);
                    self.thinking_level = data.get("thinkingLevel")
                        .and_then(Value::as_str).map(str::to_string);
                    // Reconcile only after the corresponding ladder arrives.
                    self.sync_effort_accent();
                }
                self.session.id = data
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                self.session.file = data
                    .get("sessionFile")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let name = data.get("sessionName").and_then(Value::as_str).map(str::to_string);
                self.observe_session_name(name);
                self.session.message_count = data
                    .get("messageCount")
                    .and_then(Value::as_u64)
                    .unwrap_or(0) as usize;
                self.session.is_compacting = data
                    .get("isCompacting")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                self.session.auto_compaction = data
                    .get("autoCompactionEnabled")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                self.streaming = data
                    .get("isStreaming")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                self.agent_active = self.streaming;
                self.session.steering_mode = data
                    .get("steeringMode")
                    .and_then(Value::as_str)
                    .unwrap_or("one-at-a-time")
                    .to_string();
                self.session.follow_up_mode = data
                    .get("followUpMode")
                    .and_then(Value::as_str)
                    .unwrap_or("one-at-a-time")
                    .to_string();
                None
            }
            "get_available_models" => {
                self.models = response
                    .data
                    .get("models")
                    .and_then(Value::as_array)
                    .map(|models| models.iter().filter_map(ModelInfo::from_value).collect())
                    .unwrap_or_default();
                let check = self.catalog_check.as_ref()
                    .filter(|check| Some(check.request_id.as_str()) == response.id.as_deref())
                    .map(|check| check.catalog.clone());
                if check.is_some() {
                    self.catalog_check = None;
                }
                if let Some(catalog) = check {
                    let mismatch = catalog_mismatch(&catalog, &self.models);
                    if let Some(text) = catalog_warning(&mismatch) {
                        self.banner = Some(Banner {
                            text,
                            detail: None,
                            tone: Tone::Warning,
                            action: Some(BannerAction::ReopenConversation),
                        });
                    }
                }
                None
            }
            "get_available_thinking_levels" => {
                if !accept_levels {
                    return None;
                }
                if !response.data.get("levels").and_then(Value::as_array)
                    .is_some_and(|levels| levels.iter().all(Value::is_string)) {
                    self.model_sync.transport_failed();
                    self.push_toast("O Pi retornou uma lista de esforços inválida. Selecione o modelo novamente para atualizar.".into(), Tone::Warning, cx);
                    return None;
                }
                self.thinking_levels = string_array(response.data.get("levels"));
                self.reconcile_effort(cx);
                self.sync_effort_accent();
                None
            }
            "get_session_stats" => {
                self.stats = Some(response.data);
                None
            }
            "get_commands" => {
                self.commands = response
                    .data
                    .get("commands")
                    .and_then(Value::as_array)
                    .map(|commands| {
                        commands
                            .iter()
                            .filter_map(|command| {
                                Some(CommandInfo {
                                    name: command.get("name")?.as_str()?.to_string(),
                                    description: command
                                        .get("description")
                                        .and_then(Value::as_str)
                                        .unwrap_or_default()
                                        .to_string(),
                                    source: command
                                        .get("source")
                                        .and_then(Value::as_str)
                                        .unwrap_or_default()
                                        .to_string(),
                                })
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                None
            }
            "get_messages" => {
                self.loading = false;
                // Rebuild the transcript from scratch; this only runs on start.
                let messages = response
                    .data
                    .get("messages")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                if self.messages.is_empty() {
                    for message in &messages {
                        self.apply_message_end_value(message);
                    }
                }
                None
            }
            "bash" => {
                let id = response.id.clone().unwrap_or_default();
                if let Some(index) = self.local_bash.remove(&id) {
                    if let Some(message) = self.messages.get_mut(index) {
                        if let Some(Block::Bash(card)) = message.blocks.first_mut() {
                            card.output = response
                                .data
                                .get("output")
                                .and_then(Value::as_str)
                                .unwrap_or(&card.output)
                                .to_string();
                            card.exit_code = response.data.get("exitCode").and_then(Value::as_i64);
                            card.cancelled = response
                                .data
                                .get("cancelled")
                                .and_then(Value::as_bool)
                                .unwrap_or(false);
                            card.truncated = response
                                .data
                                .get("truncated")
                                .and_then(Value::as_bool)
                                .unwrap_or(false);
                            card.status = if card.cancelled {
                                ToolStatus::Failed
                            } else if card.exit_code.unwrap_or(0) == 0 {
                                ToolStatus::Ok
                            } else {
                                ToolStatus::Failed
                            };
                            card.timing.finish();
                        }
                    }
                    return Some(index);
                }
                None
            }
            "new_session" => {
                let cancelled = response
                    .data
                    .get("cancelled")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                if !cancelled {
                    self.reset_transcript();
                    self.push_toast("Nova sessão iniciada".into(), Tone::Success, cx);
                }
                None
            }
            "compact" => None,
            "export_html" => {
                if let Some(path) = response.data.get("path").and_then(Value::as_str) {
                    self.push_toast(
                        format!("Sessão exportada para {path}"),
                        Tone::Success,
                        cx,
                    );
                }
                None
            }
            _ => None,
        }
    }

    // ---------------------------------------------------------------- messages

    fn apply_message_start(&mut self, record: &Value) -> Option<usize> {
        let message = record.get("message")?;
        let role = message.get("role").and_then(Value::as_str).unwrap_or_default();
        let timestamp = message.get("timestamp").and_then(Value::as_i64).unwrap_or(0);
        match role {
            "user" => {
                let text = message_text(message);
                if let Some(index) = self.pending_local_user.take() {
                    if let Some(existing) = self.messages.get_mut(index) {
                        if existing.text().trim() == text.trim() {
                            existing.local = false;
                            existing.record_timestamp(timestamp);
                            return Some(index);
                        }
                    }
                    self.push_local_user(&text);
                    return self.messages.len().checked_sub(1);
                }
                let mut entry = Message::new(Role::User);
                entry.blocks.push(Block::Text(text));
                entry.timestamp = timestamp;
                Some(self.push_message(entry))
            }
            "assistant" => {
                let mut entry = Message::new(Role::Assistant);
                entry.streaming = true;
                entry.timing.start();
                entry.timestamp = timestamp;
                entry.model = message.get("model").and_then(Value::as_str).map(str::to_string);
                self.content_slots.clear();
                let index = self.push_message(entry);
                self.streaming_message = Some(index);
                self.activity = Some("Pensando…".into());
                Some(index)
            }
            "bashExecution" => {
                let card = BashCard {
                    command: message
                        .get("command")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    output: message
                        .get("output")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    exit_code: message.get("exitCode").and_then(Value::as_i64),
                    cancelled: message
                        .get("cancelled")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                    truncated: message
                        .get("truncated")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                    status: ToolStatus::Ok,
                    timing: Timing::default(),
                };
                let mut card = card;
                card.timing.record(timestamp);
                card.status = if card.cancelled || card.exit_code.is_some_and(|code| code != 0) {
                    ToolStatus::Failed
                } else {
                    ToolStatus::Ok
                };
                let mut entry = Message::new(Role::Bash);
                entry.blocks.push(Block::Bash(Box::new(card)));
                entry.timestamp = timestamp;
                Some(self.push_message(entry))
            }
            "compactionSummary" => {
                let summary = message
                    .get("summary")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let before = message
                    .get("tokensBefore")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                Some(self.push_message(self.summary_message("Contexto compactado", summary, before, 0)))
            }
            "branchSummary" => {
                let summary = message
                    .get("summary")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                Some(self.push_message(self.summary_message("Resumo do branch", summary, 0, 0)))
            }
            "custom" => {
                if message.get("display").and_then(Value::as_bool).unwrap_or(true) {
                    let text = message_text(message);
                    let mut entry = Message::new(Role::System);
                    entry.blocks.push(Block::Note {
                        label: message
                            .get("customType")
                            .and_then(Value::as_str)
                            .unwrap_or("extension")
                            .to_string(),
                        text,
                        tone: Tone::Info,
                    });
                    Some(self.push_message(entry))
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    fn apply_message_update(&mut self, record: &Value) -> Option<usize> {
        let update = record.get("assistantMessageEvent")?;
        let kind = update.get("type").and_then(Value::as_str).unwrap_or_default();
        let content_index = update
            .get("contentIndex")
            .and_then(Value::as_u64)
            .unwrap_or(0) as usize;

        let index = match self.streaming_message {
            Some(index) => index,
            None => {
                let mut entry = Message::new(Role::Assistant);
                entry.streaming = true;
                self.content_slots.clear();
                self.push_message(entry)
            }
        };

        // Usage arrives alongside every delta.
        if let Some(usage) = record.get("usage") {
            if !usage.is_null() {
                if let Some(message) = self.messages.get_mut(index) {
                    message.usage = Some(usage.clone());
                }
            }
        }

        let message = self.messages.get_mut(index)?;
        match kind {
            "text_start" => {
                message.blocks.push(Block::Text(String::new()));
                self.content_slots.insert(content_index, message.blocks.len() - 1);
            }
            "text_delta" => {
                let delta = update.get("delta").and_then(Value::as_str).unwrap_or_default();
                if let Some(slot) = self.content_slots.get(&content_index).copied() {
                    if let Some(Block::Text(text)) = message.blocks.get_mut(slot) {
                        text.push_str(delta);
                    }
                }
            }
            "text_end" => {
                let content = update.get("content").and_then(Value::as_str).unwrap_or_default();
                if let Some(slot) = self.content_slots.get(&content_index).copied() {
                    if let Some(Block::Text(text)) = message.blocks.get_mut(slot) {
                        *text = content.to_string();
                    }
                }
            }
            "thinking_start" => {
                message.blocks.push(Block::Thinking {
                    text: String::new(),
                    done: false,
                    // O padrão é escolha do usuário (`/thinking-view`):
                    // acompanhar o raciocínio ou mantê-lo recolhido.
                    expanded: self.show_thinking,
                });
                self.content_slots.insert(content_index, message.blocks.len() - 1);
            }
            "thinking_delta" => {
                let delta = update.get("delta").and_then(Value::as_str).unwrap_or_default();
                if let Some(slot) = self.content_slots.get(&content_index).copied() {
                    if let Some(Block::Thinking { text, .. }) = message.blocks.get_mut(slot) {
                        text.push_str(delta);
                    }
                }
            }
            "thinking_end" => {
                let content = update.get("content").and_then(Value::as_str).unwrap_or_default();
                if let Some(slot) = self.content_slots.get(&content_index).copied() {
                    if let Some(Block::Thinking { text, done, .. }) = message.blocks.get_mut(slot) {
                        *text = content.to_string();
                        *done = true;
                    }
                }
            }
            "toolcall_start" => {
                let id = update
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or("pending-tool")
                    .to_string();
                let name = update
                    .get("toolName")
                    .and_then(Value::as_str)
                    .unwrap_or("tool")
                    .to_string();
                let card = ToolCard::new(id.clone(), name);
                message.blocks.push(Block::Tool(Box::new(card)));
                let block_index = message.blocks.len() - 1;
                self.content_slots.insert(content_index, block_index);
                // `message` borrow ends here; record the slot for later events.
                self.tool_slots.insert(id, (index, block_index));
            }
            "toolcall_delta" => {
                let delta = update.get("delta").and_then(Value::as_str).unwrap_or_default();
                if let Some(slot) = self.content_slots.get(&content_index).copied() {
                    if let Some(Block::Tool(card)) = message.blocks.get_mut(slot) {
                        card.args_text.push_str(delta);
                    }
                }
            }
            "toolcall_end" => {
                let tool_call = update.get("toolCall").cloned().unwrap_or(Value::Null);
                if let Some(slot) = self.content_slots.get(&content_index).copied() {
                    if let Some(Block::Tool(card)) = message.blocks.get_mut(slot) {
                        if let Some(id) = tool_call.get("id").and_then(Value::as_str) {
                            card.id = id.to_string();
                        }
                        if let Some(name) = tool_call.get("name").and_then(Value::as_str) {
                            card.name = name.to_string();
                        }
                        if let Some(arguments) = tool_call.get("arguments") {
                            card.args = arguments.clone();
                            card.args_text = arguments.to_string();
                        }
                        let id = card.id.clone();
                        let slot = (index, slot);
                        self.tool_slots.insert(id, slot);
                    }
                }
            }
            _ => {}
        }
        Some(index)
    }

    fn apply_message_end(&mut self, record: &Value) -> Option<usize> {
        let message = record.get("message")?;
        let role = message.get("role").and_then(Value::as_str).unwrap_or_default();
        if role == "assistant" {
            let (failed, interrupted) = crate::session_activity::message_outcome(message);
            self.activity_interrupted |= interrupted;
            self.activity_error |= failed;
            if message.get("errorMessage").and_then(Value::as_str).is_some() {
                self.run_error_in_transcript = true;
            }
        }
        match role {
            "assistant" => {
                let index = self.streaming_message.take().or_else(|| {
                    self.messages
                        .iter()
                        .rposition(|entry| entry.role == Role::Assistant && entry.streaming)
                });
                let Some(index) = index else {
                    let index = self.apply_message_end_value(message)?;
                    if let Some(entry) = self.messages.get_mut(index) {
                        entry.timing.finish();
                        entry.finished_at = entry.timing.observed_end.unwrap_or(0);
                    }
                    return Some(index);
                };
                self.rebuild_from_value(index, message);
                if let Some(entry) = self.messages.get_mut(index) {
                    entry.timing.finish();
                    entry.finished_at = entry.timing.observed_end.unwrap_or(0);
                }
                Some(index)
            }
            "bashExecution" => {
                // Update the matching bash message if we have one, else add it.
                let command = message
                    .get("command")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let index = self.messages.iter().rposition(|entry| {
                    entry.role == Role::Bash
                        && entry
                            .blocks
                            .iter()
                            .any(|block| matches!(block, Block::Bash(card) if card.command == command))
                });
                if let Some(index) = index {
                    if let Some(Block::Bash(card)) = self.messages[index].blocks.first_mut() {
                        card.output = message
                            .get("output")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string();
                        card.exit_code = message.get("exitCode").and_then(Value::as_i64);
                        card.cancelled = message
                            .get("cancelled")
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                        card.truncated = message
                            .get("truncated")
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                        card.status = if card.cancelled {
                            ToolStatus::Failed
                        } else if card.exit_code.unwrap_or(0) == 0 {
                            ToolStatus::Ok
                        } else {
                            ToolStatus::Failed
                        };
                        card.timing.record(
                            message
                                .get("timestamp")
                                .and_then(Value::as_i64)
                                .unwrap_or(0),
                        );
                        if card.timing.observed_start.is_some() {
                            card.timing.finish();
                        }
                    }
                    return Some(index);
                }
                self.apply_message_start(&json!({ "message": message }))
            }
            "toolResult" => self.apply_message_end_value(message),
            "user" | "system" => None,
            "custom" => self.apply_message_start(&json!({ "message": message })),
            _ => None,
        }
    }

    /// Append a message from a `get_messages` payload.
    fn apply_message_end_value(&mut self, message: &Value) -> Option<usize> {
        let role = message.get("role").and_then(Value::as_str).unwrap_or_default();
        match role {
            "assistant" => {
                let mut entry = Message::new(Role::Assistant);
                entry.timestamp = message.get("timestamp").and_then(Value::as_i64).unwrap_or(0);
                entry.model = message.get("model").and_then(Value::as_str).map(str::to_string);
                entry.usage = message.get("usage").cloned();
                entry.stop_reason = message
                    .get("stopReason")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                entry.error = message
                    .get("errorMessage")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let index = self.push_message(entry);
                self.rebuild_from_value(index, message);
                Some(index)
            }
            "user" => {
                let mut entry = Message::new(Role::User);
                entry.timestamp = message.get("timestamp").and_then(Value::as_i64).unwrap_or(0);
                entry.blocks.push(Block::Text(message_text(message)));
                Some(self.push_message(entry))
            }
            "bashExecution" => self.apply_message_start(&json!({ "message": message })),
            "toolResult" => {
                // Restoring a session: attach the recorded result to the tool
                // card created for the matching call.
                let id = message.get("toolCallId").and_then(Value::as_str)?;
                let (message_index, block_index) = *self.tool_slots.get(id)?;

                if let Some(Block::Tool(card)) = self
                    .messages
                    .get_mut(message_index)
                    .and_then(|entry| entry.blocks.get_mut(block_index))
                {
                    card.record_result(message);
                }
                Some(message_index)
            }
            "compactionSummary" => {
                let summary = message
                    .get("summary")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let before = message.get("tokensBefore").and_then(Value::as_u64).unwrap_or(0);
                Some(self.push_message(self.summary_message("Contexto compactado", summary, before, 0)))
            }
            "branchSummary" => {
                let summary = message
                    .get("summary")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                Some(self.push_message(self.summary_message("Resumo do branch", summary, 0, 0)))
            }
            _ => None,
        }
    }

    /// Replace a streaming message's blocks with the authoritative content,
    /// preserving live tool state.
    fn rebuild_from_value(&mut self, index: usize, message: &Value) {
        let previous = std::mem::take(&mut self.messages[index].blocks);
        let content = message.get("content").cloned().unwrap_or(Value::Null);
        let mut blocks: Vec<Block> = Vec::new();
        let mut thinking_seen = 0usize;

        let items: Vec<Value> = match content {
            Value::Array(items) => items,
            Value::String(text) => vec![json!({ "type": "text", "text": text })],
            _ => Vec::new(),
        };

        for item in items {
            match item.get("type").and_then(Value::as_str).unwrap_or_default() {
                "text" => {
                    let text = item.get("text").and_then(Value::as_str).unwrap_or_default();
                    if !text.is_empty() {
                        blocks.push(Block::Text(text.to_string()));
                    }
                }
                "thinking" => {
                    let text = item
                        .get("thinking")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    let expanded = previous
                        .iter()
                        .filter_map(|block| match block {
                            Block::Thinking { expanded, .. } => Some(*expanded),
                            _ => None,
                        })
                        .nth(thinking_seen)
                        .unwrap_or(false);
                    thinking_seen += 1;
                    if !text.is_empty() && !item.get("redacted").and_then(Value::as_bool).unwrap_or(false) {
                        blocks.push(Block::Thinking {
                            text,
                            done: true,
                            expanded,
                        });
                    }
                }
                "toolCall" => {
                    let id = item
                        .get("id")
                        .and_then(Value::as_str)
                        .unwrap_or("tool")
                        .to_string();
                    let existing = previous.iter().find_map(|block| match block {
                        Block::Tool(card) if card.id == id => Some((**card).clone()),
                        _ => None,
                    });
                    let mut card = existing.unwrap_or_else(|| {
                        ToolCard::new(
                            id.clone(),
                            item.get("name")
                                .and_then(Value::as_str)
                                .unwrap_or("tool")
                                .to_string(),
                        )
                    });
                    if let Some(name) = item.get("name").and_then(Value::as_str) {
                        card.name = name.to_string();
                    }
                    if let Some(arguments) = item.get("arguments") {
                        card.args = arguments.clone();
                        if card.args_text.is_empty() {
                            card.args_text = arguments.to_string();
                        }
                    }
                    let block_index = blocks.len();
                    blocks.push(Block::Tool(Box::new(card)));
                    self.tool_slots.insert(id, (index, block_index));
                }
                _ => {}
            }
        }

        let entry = &mut self.messages[index];
        let existing_error = entry.error.clone();
        entry.blocks = blocks;
        entry.streaming = false;
        entry.record_timestamp(
            message
                .get("timestamp")
                .and_then(Value::as_i64)
                .unwrap_or(0),
        );
        if let Some(usage) = message.get("usage") {
            if !usage.is_null() {
                entry.usage = Some(usage.clone());
            }
        }
        if let Some(reason) = message.get("stopReason").and_then(Value::as_str) {
            entry.stop_reason = Some(reason.to_string());
        }
        if let Some(error) = message.get("errorMessage").and_then(Value::as_str) {
            entry.error = Some(error.to_string());
        } else {
            entry.error = existing_error;
        }
        if let Some(model) = message.get("model").and_then(Value::as_str) {
            entry.model = Some(model.to_string());
        }
    }

    // ------------------------------------------------------------------- tools

    fn apply_tool_start(&mut self, record: &Value) -> Option<usize> {
        let id = record.get("toolCallId").and_then(Value::as_str)?.to_string();
        let name = record
            .get("toolName")
            .and_then(Value::as_str)
            .unwrap_or("tool")
            .to_string();
        let args = record.get("args").cloned().unwrap_or(Value::Null);
        let (message_index, block_index) = *self.tool_slots.get(&id)?;
        if let Some(message) = self.messages.get_mut(message_index) {
            if let Some(Block::Tool(card)) = message.blocks.get_mut(block_index) {
                card.status = ToolStatus::Running;
                card.name = name.clone();
                card.args = args.clone();
                card.args_text = args.to_string();
                card.timing.start();
                card.started_at = card.timing.observed_start;
            }
        }
        self.activity = Some(format!("Executando {name}…"));
        Some(message_index)
    }

    fn apply_tool_update(&mut self, record: &Value) -> Option<usize> {
        let id = record.get("toolCallId").and_then(Value::as_str)?.to_string();
        let (message_index, block_index) = *self.tool_slots.get(&id)?;
        let partial = record.get("partialResult").cloned().unwrap_or(Value::Null);
        if let Some(message) = self.messages.get_mut(message_index) {
            if let Some(Block::Tool(card)) = message.blocks.get_mut(block_index) {
                if let Some(text) = tool_result_text(&partial) {
                    card.output = text;
                }
                if card.status == ToolStatus::Pending {
                    card.status = ToolStatus::Running;
                }
            }
        }
        Some(message_index)
    }

    fn apply_tool_end(&mut self, record: &Value) -> Option<usize> {
        let id = record.get("toolCallId").and_then(Value::as_str)?.to_string();
        let (message_index, block_index) = *self.tool_slots.get(&id)?;
        let result = record.get("result").cloned().unwrap_or(Value::Null);
        let is_error = record.get("isError").and_then(Value::as_bool).unwrap_or(false);
        if let Some(message) = self.messages.get_mut(message_index) {
            if let Some(Block::Tool(card)) = message.blocks.get_mut(block_index) {
                if let Some(text) = tool_result_text(&result) {
                    card.output = text;
                }
                card.details = result.get("details").cloned();
                card.status = if is_error { ToolStatus::Failed } else { ToolStatus::Ok };
                card.timing.finish();
                card.elapsed_ms = card.timing.elapsed_ms;
            }
        }
        self.activity = Some("Pensando…".into());
        Some(message_index)
    }

    fn apply_bash_delta(&mut self, record: &Value) -> Option<usize> {
        let id = record.get("id").and_then(Value::as_str)?;
        let delta = record.get("delta").and_then(Value::as_str).unwrap_or_default();
        let index = *self.local_bash.get(id)?;
        if let Some(message) = self.messages.get_mut(index) {
            if let Some(Block::Bash(card)) = message.blocks.first_mut() {
                card.output.push_str(delta);
            }
        }
        Some(index)
    }

    // -------------------------------------------------------------- extensions

    fn apply_extension_ui(&mut self, record: &Value, cx: &mut Context<Self>) {
        let id = record.get("id").and_then(Value::as_str).unwrap_or_default().to_string();
        let method = record.get("method").and_then(Value::as_str).unwrap_or_default();
        match method {
            "notify" => {
                let message = record
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let tone = match record.get("notifyType").and_then(Value::as_str) {
                    Some("warning") => Tone::Warning,
                    Some("error") => Tone::Error,
                    _ => Tone::Info,
                };
                self.push_toast(message, tone, cx);
            }
            "setStatus" => {
                let key = record
                    .get("statusKey")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                match record.get("statusText").and_then(Value::as_str) {
                    Some(text) if !text.is_empty() => {
                        if let Some(slot) = self.ext_status.iter_mut().find(|(k, _)| *k == key) {
                            slot.1 = text.to_string();
                        } else {
                            self.ext_status.push((key, text.to_string()));
                        }
                    }
                    _ => self.ext_status.retain(|(k, _)| *k != key),
                }
            }
            "setTitle" => {
                self.title_override = record
                    .get("title")
                    .and_then(Value::as_str)
                    .map(str::to_string);
            }
            "setWidget" => {
                self.ext_widget = string_array(record.get("widgetLines"));
            }
            "set_editor_text" => {
                let text = record
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                self.editor.update(cx, |editor, cx| editor.set_text(text, cx));
            }
            "select" | "confirm" | "input" | "editor" => {
                let kind = match method {
                    "select" => ModalKind::Select,
                    "confirm" => ModalKind::Confirm,
                    "input" => ModalKind::Input,
                    _ => ModalKind::Editor,
                };
                if matches!(kind, ModalKind::Input | ModalKind::Editor) {
                    let prefill = record
                        .get("prefill")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    let placeholder = record
                        .get("placeholder")
                        .and_then(Value::as_str)
                        .filter(|text| !text.is_empty())
                        .unwrap_or("Escreva aqui…")
                        .to_string();
                    let editor = self.modal_editor.clone();
                    editor.update(cx, |editor, cx| {
                        editor.set_placeholder(placeholder);
                        editor.set_text(prefill, cx);
                    });
                }
                self.modal = Some(Modal {
                    id,
                    kind,
                    title: record
                        .get("title")
                        .and_then(Value::as_str)
                        .unwrap_or("Pi needs your input")
                        .to_string(),
                    message: record
                        .get("message")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    options: string_array(record.get("options")),
                    placeholder: record
                        .get("placeholder")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    wants_input: matches!(kind, ModalKind::Input | ModalKind::Editor),
                });
                self.modal_index = 0;
                self.modal_scroll = ScrollHandle::new();
            }
            _ => {}
        }
    }

    /// Um diálogo de seleção está aberto?
    pub fn modal_select_open(&self) -> bool {
        self.modal
            .as_ref()
            .is_some_and(|modal| modal.kind == ModalKind::Select)
    }

    /// Move o destaque no diálogo de seleção.
    pub fn modal_move(&mut self, delta: isize, cx: &mut Context<Self>) {
        let Some(count) = self.modal.as_ref().map(|modal| modal.options.len()) else {
            return;
        };
        if count == 0 {
            return;
        }
        self.modal_index =
            (self.modal_index as isize + delta).rem_euclid(count as isize) as usize;
        // Mudar apenas o índice deixava a escolha fora da área visível.
        self.modal_scroll.scroll_to_item(self.modal_index);
        cx.notify();
    }

    /// Responde o diálogo de seleção com a opção destacada.
    pub fn submit_modal_select(&mut self, cx: &mut Context<Self>) {
        let Some(option) = self
            .modal
            .as_ref()
            .filter(|modal| modal.kind == ModalKind::Select)
            .and_then(|modal| modal.options.get(self.modal_index).cloned())
        else {
            return;
        };
        self.respond_modal(ModalAnswer::Value(json!(option)), cx);
    }

    /// Linha destacada no diálogo de seleção atual.
    pub fn modal_highlight(&self) -> usize {
        self.modal_index
    }

    /// Respond to a dialog request from an extension.
    pub fn respond_modal(&mut self, value: ModalAnswer, cx: &mut Context<Self>) {
        let Some(modal) = self.modal.as_ref() else {
            return;
        };
        let id = modal.id.clone();
        let payload = match value {
            ModalAnswer::Cancelled => json!({
                "type": "extension_ui_response",
                "id": id,
                "cancelled": true,
            }),
            ModalAnswer::Value(value) => json!({
                "type": "extension_ui_response",
                "id": id,
                "value": value,
            }),
            ModalAnswer::Confirmed(confirmed) => json!({
                "type": "extension_ui_response",
                "id": id,
                "confirmed": confirmed,
            }),
        };
        let result = self.client.send(payload);
        if self.send_rpc(result, cx).is_none() {
            return;
        }
        self.modal = None;
        self.composer_focus_pending = true;
        cx.notify();
    }

    // ------------------------------------------------------------ transcript

    fn summary_message(&self, label: &str, summary: &str, before: u64, after: u64) -> Message {
        let text = if after > 0 {
            format!(
                "{} → {} tokens\n\n{}",
                compact_number(before),
                compact_number(after),
                summary
            )
        } else if before > 0 {
            format!("{}\n\n{}", compact_number(before), summary)
        } else {
            summary.to_string()
        };
        let mut message = Message::new(Role::System);
        message.blocks.push(Block::Note {
            label: label.to_string(),
            text,
            tone: Tone::Info,
        });
        message
    }

    fn push_message(&mut self, message: Message) -> usize {
        self.messages.push(message);
        self.messages.len() - 1
    }

    fn push_local_user(&mut self, text: &str) {
        // Enviar de novo é um pedido explícito para ver a conversa: retoma o
        // acompanhamento do fim mesmo depois de abrir um bloco antigo (que
        // fixa o scroll para o cabeçalho copiado não fugir da tela).
        self.list_state.set_follow_mode(FollowMode::Tail);
        self.transcript_revision = self.transcript_revision.wrapping_add(1);
        let mut message = Message::new(Role::User);
        message.local = true;
        message.timestamp = now_ms().unwrap_or(0);
        message.timestamp_origin = TimeOrigin::Dish;
        message.blocks.push(Block::Text(text.to_string()));
        self.messages.push(message);
        self.pending_local_user = Some(self.messages.len() - 1);
    }

    fn reset_transcript(&mut self) {
        self.transcript_revision = self.transcript_revision.wrapping_add(1);
        self.title_revision = self.title_revision.wrapping_add(1);
        self.title_generation = None;
        self.title_failure = None;
        self.pending_title_name = None;
        self.restoring_session = false;
        self.initial_title = None;
        self.messages.clear();
        self.tool_slots.clear();
        self.content_slots.clear();
        self.local_bash.clear();
        self.streaming_message = None;
        self.pending_local_user = None;
        self.list_state.reset(0);
        self.list_count = 0;
        self.banner = None;
        self.run_error_in_transcript = false;
        self.steering_queue.clear();
        self.follow_up_queue.clear();
    }


    fn sync_list(&mut self) {
        let count = self.messages.len();
        if count > self.list_count {
            self.list_state
                .splice(self.list_count..self.list_count, count - self.list_count);
        } else if count < self.list_count {
            self.list_state.splice(count..self.list_count, 0);
        }
        self.list_count = count;
    }

    /// Re-point the interface accent at the current reasoning level.
    fn sync_effort_accent(&self) {
        if self.visible {
            theme::set_effort(self.thinking_level.as_deref(), &self.thinking_levels);
        }
    }

    fn refresh_after_settle(&mut self, cx: &mut Context<Self>) {
        let stats = self.client.call("get_session_stats", Value::Null);
        self.send_rpc(stats, cx);
        self.request_model_sync(crate::model_sync::Request::State, cx);
    }

    // --------------------------------------------------------------- actions

    pub fn push_toast(&mut self, text: String, tone: Tone, cx: &mut Context<Self>) {
        let id = self.toast_seq;
        self.toast_seq += 1;
        self.toasts.push(Toast { id, text, tone });
        if self.toasts.len() > 4 {
            self.toasts.remove(0);
        }
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(5200))
                .await;
            this.update(cx, |state, cx| {
                state.toasts.retain(|toast| toast.id != id);
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn append_images(&mut self, images: Vec<(String, Value)>, cx: &mut Context<Self>) {
        let dropped = admit_images(&mut self.pasted_images, images);
        if dropped > 0 {
            self.push_toast(dropped_images_message(), Tone::Warning, cx);
        }
    }

    pub fn remove_file(&mut self, id: u64) {
        self.attached_files.retain(|file| file.id != id);
    }

    fn append_files(&mut self, files: Vec<FileAttachment>, cx: &mut Context<Self>) {
        let messages = attach_files(&mut self.attached_files, &mut self.attachment_seq, files);
        for message in messages {
            let tone = if message.ends_with("já está anexado.") { Tone::Info } else { Tone::Warning };
            self.push_toast(message, tone, cx);
        }
        cx.notify();
    }

    fn apply_ingested(&mut self, result: Ingested, cx: &mut Context<Self>) {
        ingest_trace(|| format!(
            "apply_ingested: {} imagem(ns), {} arquivo(s), {} pasta(s), {} erro(s)",
            result.images.len(), result.files.len(), result.folders.len(), result.errors.len()
        ));
        let adopted = adopt_ingested(
            &mut self.paste_loading,
            &mut self.pasted_images,
            &mut self.attached_files,
            &mut self.attachment_seq,
            result,
        );
        if adopted.dropped_images > 0 {
            self.push_toast(dropped_images_message(), Tone::Warning, cx);
        }
        if !adopted.folders.is_empty() {
            self.editor.update(cx, |editor, cx| editor.insert_text(&adopted.folders.join("\n"), cx));
        }
        for message in adopted.messages {
            let tone = if message.ends_with("já está anexado.") { Tone::Info } else { Tone::Warning };
            self.push_toast(message, tone, cx);
        }
        for error in adopted.errors { self.push_toast(error, Tone::Warning, cx); }
        cx.notify();
    }

    /// Aplica (ou descarta) uma entrega da ingestão pendente.
    ///
    /// Só a primeira chamada depois da entrega age: a segunda encontra
    /// `ingest_pending` vazio e não reaplica nem acusa abandono.
    fn deliver_ingest(&mut self, delivered: Result<Ingested, ()>, cx: &mut Context<Self>) {
        match delivered {
            Ok(result) => self.apply_ingested(result, cx),
            Err(()) => self.abandon_ingested(cx),
        }
    }

    /// Consome a ingestão no caminho do quadro, sem esperar por ela.
    ///
    /// O retorno vem de outro thread e pode chegar enquanto a tarefa de
    /// primeiro plano ainda espera o escalonamento. O quadro é o que o usuário
    /// vê: consumir aqui garante que `loading=false` e os anexos apareçam no
    /// próximo quadro em vez de ficarem parados atrás daquela tarefa (#198).
    pub(crate) fn drain_ingest(&mut self, cx: &mut Context<Self>) {
        let Some(delivered) = take_ingest(&mut self.ingest_pending) else { return; };
        ingest_trace(|| "quadro: retorno da ingestão aplicado antes da tarefa".into());
        self.deliver_ingest(delivered, cx);
    }

    /// Encerra uma ingestão que não chegou a entregar resultado.
    ///
    /// Sem isto, um thread que não subiu (ou morreu) deixaria `paste_loading`
    /// ligado e o composer recusaria anexos e envios para sempre.
    fn abandon_ingested(&mut self, cx: &mut Context<Self>) {
        logging::warn(format_args!(
            "dish: a ingestão do anexo terminou sem resultado; destravando o composer"
        ));
        self.paste_loading = false;
        self.push_toast(
            "Não foi possível ler o anexo; tente de novo.".into(),
            Tone::Error,
            cx,
        );
        cx.notify();
    }

    /// Entrada compartilhada por colagem, drop e seletor.
    pub fn attach_paths(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        ingest_trace(|| format!("attach_paths: {} caminho(s)", paths.len()));
        if self.paste_loading {
            ingest_trace(|| "attach_paths: ignorado, ingestão anterior pendente".into());
            return;
        }
        self.paste_loading = true;
        cx.notify();
        // Duas etapas com um despertar explícito: o thread de ingestão devolve
        // o resultado pelo canal e a tarefa de primeiro plano só toca o estado
        // depois de recebê-lo. A entrega fica também em `ingest_pending`, que o
        // quadro consome — o primeiro dos dois que chegar aplica (#198). O log
        // marca cada etapa para uma trava de `paste_loading` dizer onde o fluxo
        // parou.
        let (sender, receiver) = async_channel::bounded(1);
        ingest_on_worker(paths, sender);
        self.ingest_pending = Some(receiver.clone());
        cx.spawn(async move |this, cx| {
            ingest_trace(|| "tarefa: aguardando o retorno da ingestão".into());
            let result = receiver.recv().await;
            ingest_trace(|| "tarefa: retorno recebido; aplicando na UI".into());
            let updated = this.update(cx, |state, cx| {
                if state.ingest_pending.take().is_none() {
                    ingest_trace(|| "tarefa: o quadro já aplicou; nada a fazer".into());
                    return;
                }
                state.deliver_ingest(result.map_err(|_| ()), cx);
            });
            if updated.is_err() {
                logging::warn(format_args!(
                    "dish: ingestão de anexo descartada: o estado da interface já não existe"
                ));
            }
        }).detach();
        // Diagnóstico de #198, inerte sem `DISH_DEBUG`: se este vigia não
        // escrever depois de 15 s, o despertar que falta é o da UI inteira;
        // se ele escrever e a tarefa acima continuar sem retorno, o problema
        // está no retorno daquela tarefa.
        if logging::debug_enabled("ingest") {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_secs(15)).await;
                let _ = this.update(cx, |state, _| {
                    if state.paste_loading {
                        logging::warn(format_args!(
                            "dish[ingest] vigia: 15 s depois de um clique em Anexar o composer ainda está em paste_loading"
                        ));
                    }
                });
            }).detach();
        }
    }

    pub fn pick_attachments(&mut self, cx: &mut Context<Self>) {
        ingest_trace(|| "pick_attachments: clique recebido".into());
        if self.paste_loading { return; }
        if let Some(paths) = test_pick_paths() {
            ingest_trace(|| format!("pick_attachments: gancho de teste com {} caminho(s)", paths.len()));
            self.attach_paths(paths, cx);
            return;
        }
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files: true, directories: false, multiple: true,
            prompt: Some("Anexar arquivos".into()),
        });
        cx.spawn(async move |this, cx| {
            match picker.await {
                Ok(Ok(Some(paths))) => { this.update(cx, |state, cx| state.attach_paths(paths, cx)).ok(); }
                Ok(Err(error)) => {
                    this.update(cx, |state, cx| state.push_toast(format!("Não foi possível abrir o seletor de arquivos: {error}"), Tone::Error, cx)).ok();
                }
                Ok(Ok(None)) | Err(_) => {}
            }
        }).detach();
    }

    pub fn submit(&mut self, cx: &mut Context<Self>) {
        if self.is_folderless()
            && (!self.pasted_images.is_empty() || !self.attached_files.is_empty())
        {
            // Anexo não tem como ficar pendente junto do texto (#322): o
            // rascunho fica no composer e nada é consumido.
            self.push_toast(
                "Escolha uma pasta para começar antes de enviar anexos.".into(),
                Tone::Warning,
                cx,
            );
            return;
        }
        if self.paste_loading || self.disconnected {
            self.push_toast("Aguarde a colagem terminar e verifique a conexão com o Pi.".into(), Tone::Warning, cx);
            return;
        }
        if !self.pasted_images.is_empty() || !self.attached_files.is_empty() {
            let text = self.editor.read(cx).text(cx);
            if text.trim_start().starts_with(['/', '!']) {
                self.push_toast("Envie anexos com uma mensagem normal, sem comando / ou !.".into(), Tone::Warning, cx);
                return;
            }
            let mut missing = Vec::new();
            for file in &mut self.attached_files {
                file.missing = !std::fs::metadata(&file.path).map(|meta| meta.is_file()).unwrap_or(false);
                if file.missing { missing.push(file.name.clone()); }
            }
            if !missing.is_empty() {
                for name in missing.into_iter().take(4) {
                    self.push_toast(format!("{name} não existe mais no disco. Remova o anexo para enviar."), Tone::Error, cx);
                }
                cx.notify();
                return;
            }
            let message = compose_message(&text, &self.attached_files);
            let images: Vec<Value> = self
                .pasted_images
                .iter()
                .map(|(_, value)| value.clone())
                .collect();
            let behavior = self.streaming.then_some("steer");
            let result = self.client.prompt_with_images(&message, behavior, &images);
            let Some(id) = self.send_rpc(result, cx) else {
                return;
            };
            self.editor.update(cx, |editor, _| editor.push_history(&text));
            let images = std::mem::take(&mut self.pasted_images);
            let files = std::mem::take(&mut self.attached_files);
            let mut display = message;
            for _ in &images { display.push_str("\n[image]"); }
            self.push_local_user(&display);
            self.pending_attachment_prompts.insert(id, PendingAttachments { text, images, files });
            if behavior.is_some() {
                self.steering_queue.push(display);
            } else {
                self.streaming = true;
                self.activity = Some("Pensando…".into());
            }
            self.editor.update(cx, |editor, cx| editor.clear(cx));
            self.last_run = Some(std::time::SystemTime::now());
            self.composer_expanded = false;
            self.sync_list();
            cx.notify();
            return;
        }
        if self.is_folderless() {
            // Antes de limpar o editor (#322): `/` e `!` são do Pi e o
            // rascunho precisa sobreviver ao aviso.
            let text = self.editor.read(cx).text(cx);
            let trimmed = text.trim_start();
            if trimmed.starts_with('/') || trimmed.starts_with('!') {
                self.push_toast(
                    "Escolha uma pasta para começar: comandos rodam no Pi, que ainda não iniciou.".into(),
                    Tone::Warning,
                    cx,
                );
                return;
            }
        }
        // Enter with the slash menu open takes the highlighted command.
        let (matches, _) = self.slash_state(cx);
        if !matches.is_empty() {
            self.menu_accept(true, cx);
            return;
        }

        let text = self.editor.read(cx).text(cx);
        if text.trim().is_empty() {
            return;
        }
        self.editor.update(cx, |editor, cx| editor.clear(cx));
        self.dispatch(text, cx);
    }

    /// Send a prompt programmatically (command line, suggestion chips).
    pub fn submit_text(&mut self, text: String, cx: &mut Context<Self>) {
        self.dispatch(text, cx);
    }

    /// Route one line of input: shell escape, slash command, or model prompt.
    fn dispatch(&mut self, text: String, cx: &mut Context<Self>) {
        let text = text.trim().to_string();
        if text.is_empty() {
            return;
        }
        if self.disconnected {
            self.push_toast("O processo do Pi desta sessão encerrou. Feche-a e reabra-a.".into(), Tone::Error, cx);
            return;
        }
        if self.is_folderless() {
            // (#322) Sem Pi não há prompt, comando ou shell: o texto fica
            // pendente e sai quando a pasta for escolhida; `/` e `!` são
            // do Pi, então só avisam e o rascunho permanece.
            if text.starts_with('/') || text.starts_with('!') {
                self.push_toast(
                    "Escolha uma pasta para começar: comandos rodam no Pi, que ainda não iniciou.".into(),
                    Tone::Warning,
                    cx,
                );
                return;
            }
            self.pending_folder_prompt = Some(text);
            self.push_toast(
                "Prompt guardado: ele será enviado assim que você escolher a pasta.".into(),
                Tone::Info,
                cx,
            );
            cx.notify();
            return;
        }
        self.last_run = Some(std::time::SystemTime::now());
        // O composer vazio não precisa ficar enorme: enviar volta ao normal.
        self.composer_expanded = false;
        self.editor.update(cx, |editor, _| editor.push_history(&text));

        if let Some(command) = text.strip_prefix('!') {
            let command = command.trim().to_string();
            if !command.is_empty() {
                self.run_bash(command, cx);
            }
            return;
        }
        if text.starts_with('/') && self.run_slash_command(&text, cx) {
            return;
        }

        // While a turn is running, Pi needs to know what to do with the message.
        let behavior = self.streaming.then_some("steer");
        let result = self.client.prompt(&text, behavior);
        if self.send_rpc(result, cx).is_none() {
            return;
        }
        self.push_local_user(&text);
        if behavior.is_some() {
            self.steering_queue.push(text);
        } else {
            self.streaming = true;
            self.activity = Some("Pensando…".into());
        }
        cx.notify();
    }

    /// Returns true when the input was handled locally.
    fn run_slash_command(&mut self, text: &str, cx: &mut Context<Self>) -> bool {
        let mut parts = text.splitn(2, char::is_whitespace);
        let name = parts.next().unwrap_or_default();
        let argument = parts.next().unwrap_or_default().trim().to_string();
        match name {
            "/new" => {
                self.new_session();
                cx.notify();
                true
            }
            "/compact" => {
                let mut command = json!({ "type": "compact" });
                if !argument.is_empty() {
                    command["customInstructions"] = json!(argument);
                }
                let result = self.client.send(command);
                if self.send_rpc(result, cx).is_none() {
                    return true;
                }
                self.banner = Some(Banner {
                    text: "Compactando o contexto…".into(),
                    detail: None,
                    tone: Tone::Info,
                    action: None,
                });
                true
            }
            "/model" => {
                if argument.is_empty() {
                    self.open_model_menu(cx);
                } else {
                    let mut fields = argument.split_whitespace();
                    let provider = fields.next().unwrap_or_default();
                    let id = fields.next();
                    match id {
                        Some(id) => {
                            self.request_model_sync(crate::model_sync::Request::Switch {
                                provider: provider.to_string(), model: id.to_string(),
                            }, cx);
                        }
                        None => {
                            // Match by model id alone.
                            if let Some(model) = self
                                .models
                                .iter()
                                .find(|model| model.id == *provider)
                                .cloned()
                            {
                                self.set_model(&model, cx);
                            } else {
                                self.push_toast(
                                    format!("Unknown model: {provider}"),
                                    Tone::Warning,
                                    cx,
                                );
                            }
                        }
                    }
                }
                true
            }
            "/thinking" => {
                if argument.is_empty() {
                    self.thinking_menu = true;
                } else {
                    self.set_thinking_level(&argument, cx);
                }
                true
            }
            "/export" => {
                let mut command = json!({ "type": "export_html" });
                if !argument.is_empty() {
                    command["outputPath"] = json!(argument);
                }
                let result = self.client.send(command);
                self.send_rpc(result, cx);
                true
            }
            "/name" => {
                if argument.is_empty() {
                    self.push_toast("Uso: /name <nome da sessão>".into(), Tone::Info, cx);
                } else {
                    let result = self
                        .client
                        .call("set_session_name", json!({ "name": argument }));
                    if self.send_rpc(result, cx).is_none() {
                        return true;
                    }
                    self.title_revision = self.title_revision.wrapping_add(1);
                    self.title_generation = None;
                    self.session.name = Some(argument);
                }
                true
            }
            "/sidebar" => {
                self.sidebar = !self.sidebar;
                true
            }
            "/thinking-view" => {
                self.show_thinking = !self.show_thinking;
                true
            }
            "/auto-compact" => {
                if self.toggle_auto_compaction(cx) {
                    let enabled = if self.session.auto_compaction { "ligada" } else { "desligada" };
                    self.push_toast(format!("Compactação automática {enabled}"), Tone::Info, cx);
                }
                true
            }
            "/clear" => {
                self.reset_transcript();
                true
            }
            "/help" => {
                self.help_open = true;
                self.help_focus_pending = true;
                true
            }
            _ => {
                // Extension commands, skills and prompt templates are expanded
                // by Pi itself, but only if Pi knows the command.
                let known = self
                    .commands
                    .iter()
                    .any(|command| format!("/{}", command.name) == name);
                if known {
                    let behavior = self.streaming.then_some("steer");
                    let result = self.client.prompt(text, behavior);
                    if self.send_rpc(result, cx).is_none() {
                        return true;
                    }
                    self.push_local_user(text);
                    if behavior.is_some() {
                        self.steering_queue.push(text.to_string());
                    }
                    true
                } else {
                    self.push_toast(
                        format!("Unknown command {name} — try /help"),
                        Tone::Warning,
                        cx,
                    );
                    true
                }
            }
        }
    }

    pub fn run_bash(&mut self, command: String, cx: &mut Context<Self>) {
        let result = self.client.bash(&command);
        let Some(id) = self.send_rpc(result, cx) else {
            return;
        };
        // Um comando local também é atividade nova: volte ao fim da conversa.
        self.list_state.set_follow_mode(FollowMode::Tail);
        let mut message = Message::new(Role::Bash);
        message.timestamp = now_ms().unwrap_or(0);
        message.timestamp_origin = TimeOrigin::Dish;
        let mut timing = Timing::default();
        timing.start_command();
        message.blocks.push(Block::Bash(Box::new(BashCard {
            command,
            output: String::new(),
            exit_code: None,
            cancelled: false,
            truncated: false,
            status: ToolStatus::Running,
            timing,
        })));
        let index = self.push_message(message);
        self.local_bash.insert(id, index);
    }

    /// Replace the composer text, moving focus to the end of it.
    pub fn set_composer_text(&mut self, text: String, cx: &mut Context<Self>) {
        self.editor.update(cx, |editor, cx| editor.set_text(text, cx));
        self.composer_focus_pending = true;
        cx.notify();
    }

    /// Anexa ao rascunho atual, separando por uma linha em branco (ações de
    /// seleção não descartam o que o usuário já escreveu).
    pub fn append_composer_text(&mut self, text: &str, cx: &mut Context<Self>) {
        let current = self.editor.read(cx).text(cx);
        let combined = if current.trim().is_empty() {
            text.to_string()
        } else {
            format!("{}\n\n{}", current.trim_end(), text)
        };
        self.set_composer_text(combined, cx);
    }

    /// Verdadeiro enquanto uma sessão salva recém-aberta ainda aguarda `get_messages`.
    pub fn is_loading_session(&self) -> bool {
        self.loading && self.restoring_session && self.messages.is_empty()
    }

    /// O nome confirmado pelo Pi tem prioridade, inclusive após reabrir a sessão.
    pub fn display_title(&self) -> String {
        self.title(72)
    }

    /// Como [`Self::display_title`], mas `None` quando ainda não há nada a
    /// mostrar — a navegação usa isso para cair no título do catálogo.
    pub fn title_or_none(&self, max_chars: usize) -> Option<String> {
        let original = self.session.name.as_deref().filter(|name| !name.trim().is_empty());
        let fallback_initial = || {
            self.initial_title
                .as_deref()
                .and_then(|title| crate::demand::clip(title, max_chars))
        };
        if self.generated_titles {
            let first = self.messages.iter().find(|message| message.role == Role::User)
                .and_then(|message| crate::demand::clip(&message.text(), max_chars));
            return crate::demand::summary_title(
                None,
                original,
                first.as_deref(),
                max_chars,
            )
            .or_else(fallback_initial);
        }
        original
            .map(str::to_owned)
            .or_else(|| self.demand_title(max_chars))
            .or_else(fallback_initial)
    }

    /// Título pronto para exibir, nunca vazio.
    pub fn title(&self, max_chars: usize) -> String {
        self.title_or_none(max_chars)
            .unwrap_or_else(|| "Nova conversa".to_string())
    }

    /// O primeiro pedido relevante define a identidade estável da sessão.
    fn initial_substantive_demand(&self) -> Option<String> {
        self.messages
            .iter()
            .filter(|message| message.role == Role::User)
            .find_map(|message| {
                let text = message.text();
                crate::demand::is_substantive(&text).then(|| crate::demand::normalize(&text))
            })
    }

    /// A última demanda do usuário que vale a pena mostrar como título. Ver
    /// [`demand_title`].
    pub fn demand_title(&self, max_chars: usize) -> Option<String> {
        demand_title(&self.messages, max_chars)
    }

    fn observe_session_name(&mut self, name: Option<String>) {
        // An external/manual rename invalidates a generated result in flight.
        // The event for our own pending rename is not a manual change.
        if name != self.session.name
            && !self.pending_title_name.as_ref().is_some_and(|(_, pending, _)| name.as_ref() == Some(pending)) {
            self.title_revision = self.title_revision.wrapping_add(1);
            self.title_generation = None;
        }
        self.session.name = name;
    }

    /// Liga/desliga títulos por modelo. Descartar o cache garante que, ao
    /// religar, a demanda atual seja regerada em vez de reusar um título antigo.
    pub fn set_generated_titles(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.generated_titles = enabled;
        self.title_revision = self.title_revision.wrapping_add(1);
        self.title_generation = None;
        self.title_failure = None;
        if enabled && !self.streaming {
            self.maybe_generate_title(cx);
        }
    }

    /// Fim de rodada: gera o nome uma vez para sessões sem nome, em background.
    /// A persistência usa o escritor RPC existente e aguarda confirmação do Pi.
    fn maybe_generate_title(&mut self, cx: &mut Context<Self>) {
        if !self.generated_titles || self.disconnected || self.streaming
            || self.is_folderless()
            || self.loading || self.pending_title_name.is_some()
            || self.session.name.as_ref().is_some_and(|name| !name.trim().is_empty()) {
            return;
        }
        let Some(demand) = self.initial_substantive_demand() else {
            return;
        };
        if self.title_generation.as_deref() == Some(demand.as_str()) {
            return;
        }
        if self.title_failure.as_deref() == Some(demand.as_str()) {
            return;
        }
        let Some(model) = self.model.clone() else {
            return;
        };
        let program = crate::installation::program();
        let Some(cwd) = self.cwd.clone() else {
            return;
        };
        self.title_generation = Some(demand.clone());
        let revision = self.title_revision;
        let session = (self.session.id.clone(), self.session.file.clone());
        cx.spawn(async move |this, cx| {
            let request = demand.clone();
            let generated = cx
                .background_executor()
                .spawn(async move {
                    crate::demand::generate_title(&program, &cwd, &model, &request, 60)
                })
                .await;
            let _ = this.update(cx, |state, cx| {
                if revision != state.title_revision || session != (state.session.id.clone(), state.session.file.clone()) {
                    return;
                }
                state.title_generation = None;
                if !state.generated_titles || state.disconnected || state.streaming
                    || state.session.name.as_ref().is_some_and(|name| !name.trim().is_empty())
                    || state.initial_substantive_demand().as_deref() != Some(demand.as_str()) {
                    return;
                }
                // One attempt per demand; toggling the preference explicitly retries.
                state.title_failure = Some(demand);
                match generated {
                    Ok(title) => {
                        let result = state.client.call("set_session_name", json!({ "name": title }));
                        if let Some(id) = state.send_rpc(result, cx) {
                            state.pending_title_name = Some((id, title, revision));
                        }
                    }
                    Err(error) => state.push_toast(
                        format!("Não foi possível gerar o título: {error}. Mantido o texto do pedido; desative e reative os títulos para tentar novamente."),
                        Tone::Warning, cx),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Arquivos que o turno em curso tocou: leituras e edições, sem repetir,
    /// com o estado mais forte que apareceu para cada caminho.
    pub fn current_files(&self) -> Vec<TouchedFile> {
        let start = self
            .messages
            .iter()
            .rposition(|message| message.role == Role::User)
            .unwrap_or(0);
        let mut files: Vec<TouchedFile> = Vec::new();
        for message in self.messages.iter().skip(start) {
            if message.role != Role::Assistant {
                continue;
            }
            for block in &message.blocks {
                let Block::Tool(card) = block else {
                    continue;
                };
                let edited = matches!(card.name.as_str(), "write" | "create" | "edit" | "patch");
                if !edited && !matches!(card.name.as_str(), "read" | "view" | "open") {
                    continue;
                }
                let path = card.summary();
                if path.is_empty() || path.starts_with('{') {
                    continue;
                }
                match files.iter_mut().find(|file| file.path == path) {
                    Some(file) => {
                        file.edited |= edited;
                        file.status = match (file.status, card.status) {
                            (ToolStatus::Failed, _) | (_, ToolStatus::Failed) => ToolStatus::Failed,
                            (ToolStatus::Running, _) | (_, ToolStatus::Running) => {
                                ToolStatus::Running
                            }
                            _ => ToolStatus::Ok,
                        };
                    }
                    None => files.push(TouchedFile {
                        path,
                        edited,
                        status: card.status,
                    }),
                }
            }
        }
        // Edições primeiro: é o que interessa saber.
        files.sort_by_key(|file| !file.edited);
        files
    }

    /// Linha do tempo da sessão: cada pedido do usuário com a resposta que veio.
    /// Dado real — o `limit` corta pela cauda, mais recente primeiro.
    pub fn timeline(&self, limit: usize) -> Vec<TurnSummary> {
        let mut turns: Vec<TurnSummary> = Vec::new();
        for (index, message) in self.messages.iter().enumerate() {
            if message.role != Role::User {
                continue;
            }
            let prompt = message
                .text()
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            let answer = self.messages[index + 1..]
                .iter()
                .take_while(|entry| entry.role != Role::User)
                .filter(|entry| entry.role == Role::Assistant)
                .last();
            let is_last = !self.messages[index + 1..]
                .iter()
                .any(|entry| entry.role == Role::User);
            let (duration, state) = match answer {
                Some(answer) => {
                    // O Pi datou a mensagem quando ela começou; `finished_at`
                    // é o instante local em que ela terminou.
                    let duration = if answer.finished_at > message.timestamp
                        && message.timestamp > 0
                    {
                        let seconds = (answer.finished_at - message.timestamp) as f64 / 1000.;
                        Some(if seconds < 10. {
                            format!("{seconds:.1}s")
                        } else {
                            format!("{seconds:.0}s")
                        })
                    } else {
                        None
                    };
                    let state = if answer.streaming || (is_last && self.streaming) {
                        TurnState::Running
                    } else if answer.error.is_some()
                        || answer.stop_reason.as_deref() == Some("error")
                    {
                        TurnState::Failed
                    } else if answer.stop_reason.as_deref() == Some("aborted") {
                        TurnState::Stopped
                    } else {
                        TurnState::Done
                    };
                    (duration, state)
                }
                None => (
                    None,
                    if message.local {
                        TurnState::Running
                    } else {
                        TurnState::Done
                    },
                ),
            };
            turns.push(TurnSummary {
                number: turns.len() + 1,
                prompt: prompt.chars().take(80).collect(),
                duration,
                state,
            });
        }
        if turns.len() > limit {
            turns = turns.split_off(turns.len() - limit);
        }
        turns.reverse();
        turns
    }

    /// Se o grupo de atividade do turno está aberto; `None` = usar o padrão
    /// (aberto enquanto o turno está em execução).
    pub fn activity_open(&self, message_index: usize) -> Option<bool> {
        self.activity_override.get(&message_index).copied()
    }

    pub fn set_activity(&mut self, message_index: usize, open: bool, cx: &mut Context<Self>) {
        self.activity_override.insert(message_index, open);
        if !self.streaming {
            self.list_state.set_follow_mode(FollowMode::Normal);
        }
        if message_index < self.list_count {
            self.list_state
                .remeasure_items(message_index..message_index + 1);
        }
        cx.notify();
    }

    pub fn toggle_tool(&mut self, message_index: usize, block_index: usize, cx: &mut Context<Self>) {
        if let Some(message) = self.messages.get_mut(message_index) {
            if let Some(Block::Tool(card)) = message.blocks.get_mut(block_index) {
                card.expanded = !card.expanded;
            }
        }
        if !self.streaming {
            self.list_state.set_follow_mode(FollowMode::Normal);
        }
        if message_index < self.list_count {
            self.list_state
                .remeasure_items(message_index..message_index + 1);
        }
        cx.notify();
    }

    pub fn toggle_thinking(
        &mut self,
        message_index: usize,
        block_index: usize,
        cx: &mut Context<Self>,
    ) {
        if let Some(message) = self.messages.get_mut(message_index) {
            if let Some(Block::Thinking { expanded, .. }) = message.blocks.get_mut(block_index) {
                *expanded = !*expanded;
            }
        }
        if !self.streaming {
            self.list_state.set_follow_mode(FollowMode::Normal);
        }
        if message_index < self.list_count {
            self.list_state
                .remeasure_items(message_index..message_index + 1);
        }
        cx.notify();
    }

    pub fn abort(&mut self, cx: &mut Context<Self>) {
        let result = self.client.call("abort", Value::Null);
        if self.send_rpc(result, cx).is_none() {
            return;
        }
        self.streaming = false;
        self.activity = None;
        self.banner = None;
        cx.notify();
    }

    pub fn clear_queue(&mut self, cx: &mut Context<Self>) {
        let result = self.client.call("clear_queue", Value::Null);
        if self.send_rpc(result, cx).is_some() {
            self.steering_queue.clear();
            self.follow_up_queue.clear();
        }
    }

    pub fn new_session(&mut self) {
        self.new_session_requested = true;
    }

    /// Revision of the transcript used by the content-search snapshot cache.
    pub fn transcript_revision(&self) -> u64 {
        self.transcript_revision
    }

    /// Sessão-thread ainda sem pasta (#322): composer pronto, Pi não iniciado.
    pub fn is_folderless(&self) -> bool {
        self.cwd.is_none()
    }

    /// Nome da pasta para o cabeçalho/bem-vindo; sem pasta, o estado se diz.
    pub fn folder_label(&self) -> String {
        self.cwd
            .as_deref()
            .map(crate::rpc::folder_label)
            .unwrap_or_else(|| "Sem pasta".to_string())
    }

    pub fn is_executing(&self) -> bool {
        !self.disconnected && (self.agent_active || self.streaming || self.session.is_compacting || !self.local_bash.is_empty())
    }

    pub fn is_busy(&self) -> bool {
        self.is_executing() || (!self.disconnected && self.modal.is_some())
    }

    /// Há texto, imagem ou anexo no compositor que ainda não foi enviado.
    /// Reiniciar o Dish descartaria esse trabalho, então o reinício espera.
    pub fn has_unsent_draft(&self, cx: &App) -> bool {
        !self.editor.read(cx).text(cx).trim().is_empty()
            || !self.attached_files.is_empty()
            || !self.pasted_images.is_empty()
    }

    /// Por que a conversa não pode ser reaberta agora, ou `None` quando pode.
    ///
    /// Reabrir reinicia o processo do Pi desta conversa. Se houver execução,
    /// fila ou diálogo pendente, interromper seria pior do que esperar; a ação
    /// fica desabilitada e a interface mostra este motivo.
    pub fn reopen_block_reason(&self) -> Option<&'static str> {
        if self.is_folderless() {
            Some("Escolha uma pasta para iniciar esta sessão.")
        } else if self.is_executing() {
            Some("Aguarde a execução terminar para reabrir.")
        } else if !self.steering_queue.is_empty() || !self.follow_up_queue.is_empty() {
            Some("Aguarde a fila de mensagens esvaziar para reabrir.")
        } else if self.modal.is_some() {
            Some("Conclua o diálogo aberto para reabrir.")
        } else {
            None
        }
    }

    pub fn can_reopen_conversation(&self) -> bool {
        !self.reopening && self.reopen_block_reason().is_none()
    }

    /// Pede ao workspace para reiniciar o processo do Pi com a mesma sessão.
    ///
    /// O rascunho pertence ao Dish (o editor é reaproveitado), então ele não
    /// atravessa o processo do Pi e não é tocado aqui.
    pub fn request_reopen_conversation(&mut self, cx: &mut Context<Self>) {
        if self.reopening {
            return;
        }
        if let Some(reason) = self.reopen_block_reason() {
            self.push_toast(reason.to_string(), Tone::Warning, cx);
            return;
        }
        self.reopening = true;
        cx.emit(AppStateEvent::ReopenConversation);
        cx.notify();
    }

    pub fn compact(&mut self, cx: &mut Context<Self>) {
        let result = self.client.call("compact", Value::Null);
        if self.send_rpc(result, cx).is_none() {
            return;
        }
        self.banner = Some(Banner {
            text: "Compactando o contexto…".into(),
            detail: None,
            tone: Tone::Info,
            action: None,
        });
    }

    /// Relê os modelos e os níveis de esforço deste processo do Pi.
    ///
    /// Uma credencial de provedor pode mudar nas Configurações enquanto esta
    /// conversa está aberta. Só as listas são trocadas: rascunho, histórico e
    /// streaming não são tocados.
    ///
    /// Isto **não** conserta um snapshot velho: o processo do Pi calcula a
    /// lista no startup e `get_available_models` devolve sempre esse snapshot
    /// (medido no Pi 1.4.0, ver `docs/provider-auth.md`). O conserto definitivo
    /// é do Pi — um comando RPC de reavaliação do catálogo. Enquanto ele não
    /// existe, a única correção real é reabrir a conversa.
    pub fn refresh_catalog(&mut self, cx: &mut Context<Self>) {
        self.read_catalog(None, cx);
    }

    /// Relê o catálogo e, quando a resposta chegar, compara-o com as
    /// credenciais que o adaptador reporta para avisar sobre um snapshot velho.
    pub fn refresh_catalog_after_provider_change(
        &mut self,
        catalog: crate::providers::ProviderCatalog,
        cx: &mut Context<Self>,
    ) {
        self.read_catalog(Some(catalog), cx);
    }

    fn read_catalog(
        &mut self,
        expected: Option<crate::providers::ProviderCatalog>,
        cx: &mut Context<Self>,
    ) {
        let models = self.client.call("get_available_models", Value::Null);
        if let Some(catalog) = expected {
            self.catalog_check = self.send_rpc(models, cx).map(|request_id| CatalogCheck {
                request_id,
                catalog,
            });
        } else {
            self.send_rpc(models, cx);
        }
        self.request_model_sync(crate::model_sync::Request::State, cx);
        cx.notify();
    }

    pub fn open_model_menu(&mut self, cx: &mut Context<Self>) {
        if self.is_folderless() {
            self.push_toast(
                "Escolha uma pasta para começar: o modelo vem do Pi, que ainda não iniciou.".into(),
                Tone::Warning,
                cx,
            );
            return;
        }
        self.model_search.update(cx, |editor, cx| editor.clear(cx));
        self.model_menu = true;
        self.model_index = 0;
        self.model_query.clear();
        self.model_search_focus_pending = true;
        cx.notify();
    }


    pub fn set_model(&mut self, model: &ModelInfo, cx: &mut Context<Self>) {
        self.model_menu = false;
        self.request_model_sync(crate::model_sync::Request::Switch {
            provider: model.provider.clone(), model: model.id.clone(),
        }, cx);
    }

    fn request_model_sync(&mut self, request: crate::model_sync::Request, cx: &mut Context<Self>) {
        self.thinking_levels.clear();
        self.effort_menu = false;
        self.thinking_menu = false;
        if let Some(request) = self.model_sync.enqueue(request) {
            self.send_model_sync(request, cx);
        }
        cx.notify();
    }

    fn send_model_sync(&mut self, request: crate::model_sync::Request, cx: &mut Context<Self>) {
        use crate::model_sync::Request;
        let result = match &request {
            Request::Switch { provider, model } => self.client.call("set_model",
                json!({ "provider": provider, "modelId": model })),
            Request::State => self.client.call("get_state", Value::Null),
            Request::Levels => self.client.call("get_available_thinking_levels", Value::Null),
        };
        if let Some(id) = self.send_rpc(result, cx) {
            self.model_sync.track(id, request);
        } else {
            self.model_sync.transport_failed();
        }
    }

    /// Modelos visíveis para a busca atual, na ordem exibida (o atual primeiro).
    pub fn filtered_models(&self, query: &str) -> Vec<usize> {
        visible_model_indices(&self.models, &self.hidden_models, query, self.model.as_ref())
    }

    /// Verdadeiro quando todos os modelos estão ocultos: o filtro é ignorado
    /// para o seletor nunca ficar vazio (a interface avisa o usuário).
    pub fn hidden_models_fallback(&self) -> bool {
        !self.models.is_empty()
            && self
                .models
                .iter()
                .all(|model| self.hidden_models.contains(&model_key(model)))
    }

    /// A posição destacada no seletor para a busca informada.
    pub fn model_highlight(&self, query: &str) -> Option<usize> {
        let count = self.filtered_models(query).len();
        if count == 0 {
            return None;
        }
        if self.model_query == query {
            Some(self.model_index.min(count - 1))
        } else {
            Some(0)
        }
    }

    /// A lista filtrada e o destaque atual; reinicia o destaque quando a busca muda.
    fn model_state(&mut self, cx: &App) -> (Vec<usize>, usize) {
        let query = self.model_search.read(cx).text(cx);
        if query != self.model_query {
            self.model_query = query.clone();
            self.model_index = 0;
        }
        let order = self.filtered_models(&query);
        let index = self.model_index.min(order.len().saturating_sub(1));
        (order, index)
    }

    pub fn model_move(&mut self, delta: isize, cx: &mut Context<Self>) {
        let (order, index) = self.model_state(cx);
        if order.is_empty() {
            return;
        }
        let next = (index as isize + delta).rem_euclid(order.len() as isize) as usize;
        self.model_index = next;
        self.model_scroll.scroll_to_item(next);
        cx.notify();
    }

    pub fn model_accept(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (order, index) = self.model_state(cx);
        let Some(model_index) = order.get(index).copied() else {
            return;
        };
        let model = self.models[model_index].clone();
        self.set_model(&model, cx);
        let focus = self.editor.read(cx).focus_handle.clone();
        focus.focus(window, cx);
        cx.notify();
    }

    pub fn cycle_effort(&mut self, cx: &mut Context<Self>) {
        if self.is_folderless() {
            self.push_toast(
                "Escolha uma pasta para começar: o esforço vem do Pi, que ainda não iniciou.".into(),
                Tone::Warning,
                cx,
            );
            return;
        }
        if !self.model_sync.ready {
            self.push_toast("Aguarde a atualização dos níveis de esforço do modelo.".into(), Tone::Info, cx);
            return;
        }
        if !supports_reasoning(&self.thinking_levels) {
            self.push_toast("Este modelo não controla o nível de esforço".into(), Tone::Info, cx);
            return;
        }
        let Some(level) = next_effort_level(&self.thinking_levels, self.thinking_level.as_deref())
            .map(str::to_string)
        else {
            self.push_toast("Este modelo não controla o nível de esforço".into(), Tone::Info, cx);
            return;
        };
        if self.set_thinking_level(&level, cx) {
            self.push_toast(format!("Esforço: {}", effort_label(&level)), Tone::Info, cx);
        }
    }

    pub fn set_thinking_level(&mut self, level: &str, cx: &mut Context<Self>) -> bool {
        if !self.model_sync.ready {
            self.push_toast("Aguarde a atualização dos níveis de esforço do modelo.".into(), Tone::Info, cx);
            return false;
        }
        if !self.thinking_levels.iter().any(|supported| supported == level) {
            self.push_toast("Este nível de esforço não está disponível para o modelo atual.".into(), Tone::Warning, cx);
            return false;
        }
        let result = self
            .client
            .call("set_thinking_level", json!({ "level": level }));
        if self.send_rpc(result, cx).is_none() {
            return false;
        }
        self.thinking_level = Some(level.to_string());
        self.thinking_menu = false;
        self.sync_effort_accent();
        true
    }

    /// Alinha o nível atual com a escada do modelo: um nível que a nova lista
    /// não suporta vira `off` (ou o primeiro disponível) em vez de ficar pendurado.
    fn reconcile_effort(&mut self, cx: &mut Context<Self>) {
        if !self.model_sync.ready {
            return;
        }
        let Some(level) =
            reconcile_effort_level(&self.thinking_levels, self.thinking_level.as_deref())
                .map(str::to_string)
        else {
            return;
        };
        if self.thinking_level.as_deref() != Some(level.as_str()) {
            self.set_thinking_level(&level, cx);
        }
    }

    pub fn toggle_auto_compaction(&mut self, cx: &mut Context<Self>) -> bool {
        let enabled = !self.session.auto_compaction;
        let result = self.client.call(
            "set_auto_compaction",
            json!({ "enabled": enabled }),
        );
        if self.send_rpc(result, cx).is_none() {
            return false;
        }
        self.session.auto_compaction = enabled;
        true
    }

    pub fn export_html(&mut self, cx: &mut Context<Self>) {
        let result = self.client.call("export_html", Value::Null);
        self.send_rpc(result, cx);
    }

    // ------------------------------------------------------------------ reads

    pub fn context_usage(&self) -> Option<(f64, f64, f64)> {
        let stats = self.stats.as_ref()?;
        let usage = stats.get("contextUsage")?;
        let tokens = usage.get("tokens").and_then(Value::as_f64);
        let window = usage.get("contextWindow").and_then(Value::as_f64);
        let percent = usage.get("percent").and_then(Value::as_f64);
        match (tokens, window, percent) {
            (Some(tokens), Some(window), Some(percent)) => Some((tokens, window, percent)),
            (Some(tokens), Some(window), None) => {
                Some((tokens, window, (tokens / window.max(1.0)) * 100.0))
            }
            _ => None,
        }
    }

    pub fn total_cost(&self) -> Option<f64> {
        self.stats
            .as_ref()
            .and_then(|stats| stats.get("cost"))
            .and_then(Value::as_f64)
    }

    /// The slash menu: the filtered commands and the highlighted row.
    ///
    /// The menu is derived from the composer text, so it is recomputed here and
    /// the highlight is reset whenever the query itself changes.
    pub fn slash_state(&mut self, cx: &App) -> (Vec<(String, String)>, usize) {
        let query = self.slash_query(cx);
        match &query {
            Some(query) if *query != self.slash_query => {
                self.slash_query = query.clone();
                self.slash_index = 0;
                self.slash_dismissed = false;
            }
            None => {
                self.slash_query.clear();
                self.slash_index = 0;
                self.slash_dismissed = false;
                return (Vec::new(), 0);
            }
            _ => {}
        }
        if self.slash_dismissed {
            return (Vec::new(), 0);
        }

        let needle = query.unwrap_or_default();
        let mut matches: Vec<(String, String)> = Vec::new();
        for (name, description) in BUILTIN_COMMANDS {
            if name[1..].starts_with(&needle) {
                matches.push(((*name).to_string(), (*description).to_string()));
            }
        }
        for command in &self.commands {
            if command.name.to_lowercase().starts_with(&needle) {
                matches.push((
                    format!("/{}", command.name),
                    if command.description.is_empty() {
                        command.source.clone()
                    } else {
                        command.description.clone()
                    },
                ));
            }
        }
        matches.truncate(9);
        let index = self.slash_index.min(matches.len().saturating_sub(1));
        (matches, index)
    }

    /// The text being typed after a leading slash, while it is still one word.
    fn slash_query(&self, cx: &App) -> Option<String> {
        let text = self.editor.read(cx).text(cx);
        let rest = text.strip_prefix('/')?;
        if rest.contains(char::is_whitespace) {
            return None;
        }
        Some(rest.to_lowercase())
    }

    fn slash_menu_open(&self, cx: &App) -> bool {
        let Some(needle) = self.slash_query(cx) else {
            return false;
        };
        if self.slash_dismissed && needle == self.slash_query {
            return false;
        }
        BUILTIN_COMMANDS
            .iter()
            .any(|(name, _)| name[1..].starts_with(&needle))
            || self
                .commands
                .iter()
                .any(|command| command.name.to_lowercase().starts_with(&needle))
    }

    /// Hide the slash menu until the query changes again.
    pub fn dismiss_slash(&mut self, cx: &mut Context<Self>) {
        self.slash_dismissed = true;
        cx.notify();
    }

    /// Move the slash-menu highlight, or move the caret when no menu is open.
    pub fn menu_move(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        let (matches, index) = self.slash_state(cx);
        if matches.is_empty() {
            let editor = self.editor.clone();
            editor.update(cx, |editor, cx| {
                if delta < 0 {
                    editor.up(&crate::editor::Up, window, cx);
                } else {
                    editor.down(&crate::editor::Down, window, cx);
                }
            });
            return;
        }
        let count = matches.len() as isize;
        self.slash_index = (index as isize + delta).rem_euclid(count) as usize;
        cx.notify();
    }

    /// Take a specific menu row (used by clicks, so it behaves exactly like
    /// pressing Enter on it would).
    pub fn select_slash(&mut self, index: usize, cx: &mut Context<Self>) {
        self.slash_index = index;
        self.menu_accept(false, cx);
    }

    /// Take the highlighted command. `run` sends it, otherwise it is only
    /// written into the composer for editing.
    pub fn menu_accept(&mut self, run: bool, cx: &mut Context<Self>) {
        let (matches, index) = self.slash_state(cx);
        let Some((name, _)) = matches.get(index).cloned() else {
            return;
        };
        self.slash_dismissed = true;

        if takes_argument(&name) {
            // Leave the caret after the command so arguments can be typed.
            self.editor
                .update(cx, |editor, cx| editor.set_text(format!("{name} "), cx));
        } else if run {
            self.editor.update(cx, |editor, cx| editor.clear(cx));
            self.dispatch(name, cx);
        } else {
            self.editor
                .update(cx, |editor, cx| editor.set_text(name, cx));
        }
        cx.notify();
    }

    /// Com um overlay aberto o foco não deve escapar; sem overlay, Tab e
    /// Shift+Tab podem circular pela janela.
    pub fn focus_can_move(&self) -> bool {
        self.modal.is_none()
            && !self.model_menu
            && !self.help_open
            && !self.effort_menu
            && self.context_menu.is_none()
    }

    /// Qualquer menu ou modal aberto na conversa ou no workspace bloqueia a
    /// abertura de um novo menu de contexto.
    pub fn has_open_menu_or_modal(&self, cx: &App) -> bool {
        self.workspace_overlay_open
            || self.modal.is_some()
            || self.help_open
            || self.model_menu
            || self.effort_menu
            || self.context_menu.is_some()
            || self.slash_menu_open(cx)
    }

    /// Itens atuais do menu de contexto da conversa.
    pub fn context_menu_items(
        &self,
        kind: &ContextMenuKind,
        cx: &App,
    ) -> Vec<crate::ui::context_menu::ContextMenuItem> {
        use crate::ui::context_menu::ContextMenuItem;
        use crate::ui::icons::Icon;

        match kind {
            ContextMenuKind::Composer => {
                let editor = self.editor.read(cx);
                let has_selection = editor.selected_text(cx).is_some();
                let has_text = !editor.is_empty(cx);
                vec![
                    ContextMenuItem::new("cut", "Cortar")
                        .shortcut("Ctrl+X")
                        .enabled(has_selection),
                    ContextMenuItem::new("copy", "Copiar")
                        .shortcut("Ctrl+C")
                        .enabled(has_selection),
                    ContextMenuItem::new("paste", "Colar")
                        .shortcut("Ctrl+V")
                        .enabled(true),
                    ContextMenuItem::new("select-all", "Selecionar tudo")
                        .shortcut("Ctrl+A")
                        .enabled(has_text),
                ]
            }
            ContextMenuKind::Response {
                reply_text,
                selected_text,
            } => {
                let mut items = Vec::new();
                if selected_text.as_deref().is_some_and(|text| !text.is_empty()) {
                    items.push(
                        ContextMenuItem::new("copy-selection", "Copiar trecho")
                            .icon(Icon::Copy)
                            .shortcut("Ctrl+C"),
                    );
                }
                items.push(
                    ContextMenuItem::new("copy-reply", "Copiar resposta")
                        .icon(Icon::Copy)
                        .enabled(!reply_text.is_empty()),
                );
                items
            }
        }
    }

    pub fn open_composer_context_menu(
        &mut self,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.visible || self.has_open_menu_or_modal(cx) {
            return;
        }
        let kind = ContextMenuKind::Composer;
        let enabled: Vec<bool> = self
            .context_menu_items(&kind, cx)
            .into_iter()
            .map(|item| item.enabled)
            .collect();
        let Some(selected) = crate::ui::context_menu::first_enabled_index(&enabled) else {
            return;
        };
        let return_focus = self.editor.read(cx).focus_handle.clone();
        self.context_menu = Some(ContextMenuState {
            kind,
            anchor: position,
            selected,
            return_focus,
        });
        self.context_menu_focus.focus(window, cx);
        cx.notify();
    }

    pub fn open_response_context_menu(
        &mut self,
        position: Point<Pixels>,
        reply_text: String,
        selected_text: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.visible || self.has_open_menu_or_modal(cx) {
            return;
        }
        let selected_text = selected_text.filter(|text| !text.is_empty());
        if reply_text.is_empty() && selected_text.is_none() {
            return;
        }
        let kind = ContextMenuKind::Response {
            reply_text,
            selected_text,
        };
        let enabled: Vec<bool> = self
            .context_menu_items(&kind, cx)
            .into_iter()
            .map(|item| item.enabled)
            .collect();
        let Some(selected) = crate::ui::context_menu::first_enabled_index(&enabled) else {
            return;
        };
        let return_focus = window
            .focused(cx)
            .unwrap_or_else(|| self.editor.read(cx).focus_handle.clone());
        self.context_menu = Some(ContextMenuState {
            kind,
            anchor: position,
            selected,
            return_focus,
        });
        self.context_menu_focus.focus(window, cx);
        cx.notify();
    }

    pub fn dismiss_context_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(menu) = self.context_menu.take() {
            menu.return_focus.focus(window, cx);
            cx.notify();
        }
    }

    pub fn move_context_menu(&mut self, delta: isize, cx: &mut Context<Self>) {
        let Some(kind) = self.context_menu.as_ref().map(|menu| menu.kind.clone()) else {
            return;
        };
        let enabled: Vec<bool> = self
            .context_menu_items(&kind, cx)
            .into_iter()
            .map(|item| item.enabled)
            .collect();
        if let Some(menu) = self.context_menu.as_mut() {
            if let Some(next) =
                crate::ui::context_menu::step_enabled_index(menu.selected, delta, &enabled)
            {
                menu.selected = next;
                cx.notify();
            }
        }
    }

    pub fn execute_context_menu(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(kind) = self.context_menu.as_ref().map(|menu| menu.kind.clone()) else {
            return;
        };
        let items = self.context_menu_items(&kind, cx);
        let Some(item) = items.get(index) else {
            return;
        };
        if !item.enabled {
            return;
        }
        let action = item.id;
        let Some(menu) = self.context_menu.take() else {
            return;
        };
        menu.return_focus.focus(window, cx);
        match (action, &menu.kind) {
            ("cut", ContextMenuKind::Composer) => self.cut_selection(window, cx),
            ("copy", ContextMenuKind::Composer) => self.copy_selection(window, cx),
            ("paste", ContextMenuKind::Composer) => self.paste(window, cx),
            ("select-all", ContextMenuKind::Composer) => {
                self.editor.update(cx, |editor, cx| {
                    editor.select_all(&crate::editor::SelectAllText, window, cx)
                });
            }
            (
                "copy-selection",
                ContextMenuKind::Response {
                    selected_text: Some(snippet),
                    ..
                },
            ) => crate::ui::copy_button::copy_to_clipboard(snippet, cx),
            ("copy-reply", ContextMenuKind::Response { reply_text, .. }) => {
                crate::ui::copy_button::copy_to_clipboard(reply_text, cx)
            }
            _ => {}
        }
        cx.notify();
    }

    /// The editor that editing actions should act on.
    fn focused_editor(&self, window: &Window, cx: &App) -> Entity<Editor> {
        let modal_wants_input = self
            .modal
            .as_ref()
            .map(|modal| modal.wants_input)
            .unwrap_or(false);
        if modal_wants_input && self.modal_editor.read(cx).focus_handle.is_focused(window) {
            self.modal_editor.clone()
        } else if self.model_menu && self.model_search.read(cx).focus_handle.is_focused(window) {
            self.model_search.clone()
        } else {
            self.editor.clone()
        }
    }

    /// Paste the clipboard over the selection in the focused editor.
    pub fn paste(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut item = cx.read_from_clipboard().unwrap_or(ClipboardItem { entries: Vec::new() });
        let target = self.focused_editor(window, cx);
        if target == self.editor {
            if let Some(paths) = item.text().as_deref().and_then(clipboard_paths) {
                item = ClipboardItem { entries: vec![ClipboardEntry::ExternalPaths(ExternalPaths(paths.into()))] };
            }
        }
        if target == self.editor && self.paste_loading {
            return;
        }
        // Um clipboard vazio pode ainda ter `text/uri-list` servido pelo
        // utilitário: o backend do GPUI devolve uma string vazia em vez de
        // nada, então "sem texto" também precisa cair no fallback. Imagem já
        // entregue pelo GPUI não paga essa chamada.
        let has_attachment = item
            .entries()
            .iter()
            .any(|entry| matches!(entry, ClipboardEntry::Image(_) | ClipboardEntry::ExternalPaths(_)));
        let needs_paths = !has_attachment
            && (item.entries().is_empty() || item.text().is_none_or(|text| text.trim().is_empty()));
        if target == self.editor && !self.paste_loading
            && (has_attachment || needs_paths)
        {
            self.paste_loading = true;
            cx.notify();
            cx.spawn(async move |this, cx| {
                let result = cx.background_executor().spawn(async move {
                    // GPUI's Linux clipboard backend does not request URI-list
                    // MIME types. Optional desktop utilities fill that gap.
                    if needs_paths {
                        let output = if std::env::var_os("WAYLAND_DISPLAY").is_some() {
                            std::process::Command::new("wl-paste").args(["--no-newline", "--type", "text/uri-list"]).output()
                        } else {
                            std::process::Command::new("xclip").args(["-selection", "clipboard", "-out", "-target", "text/uri-list"]).output()
                        };
                        if let Ok(output) = output {
                            if output.status.success() {
                                if let Ok(text) = String::from_utf8(output.stdout) {
                                    if let Some(paths) = clipboard_paths(&text) {
                                        item.entries.push(ClipboardEntry::ExternalPaths(ExternalPaths(paths.into())));
                                    }
                                }
                            }
                        }
                    }
                    let mut result = Ingested::default();
                    for entry in item.into_entries() {
                        match entry {
                            ClipboardEntry::Image(image) => {
                                match clipboard_image(image.format(), image.bytes()) {
                                    Ok(value) => result.images.push(("imagem colada".into(), value)),
                                    Err(error) => result.errors.push(error),
                                }
                            }
                            ClipboardEntry::ExternalPaths(files) => {
                                let found = ingest_paths(files.paths().to_vec());
                                result.images.extend(found.images);
                                result.files.extend(found.files);
                                result.folders.extend(found.folders);
                                result.errors.extend(found.errors);
                            }
                            ClipboardEntry::String(_) => {}
                        }
                    }
                    result
                }).await;
                let _ = this.update(cx, |state, cx| {
                    state.apply_ingested(result, cx);
                });
            }).detach();
            return;
        }
        let Some(text) = item.text() else { return; };
        if text.is_empty() {
            return;
        }
        target.update(cx, |editor, cx| editor.insert_text(&text, cx));
        self.slash_dismissed = false;
        cx.notify();
    }

    /// Copy the selection, or the whole prompt when nothing is selected.
    pub fn copy_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let editor = self.focused_editor(window, cx);
        let text = editor
            .read(cx)
            .selected_text(cx)
            .unwrap_or_else(|| editor.read(cx).text(cx));
        if !text.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    /// Copy and remove the selection.
    pub fn cut_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let editor = self.focused_editor(window, cx);
        let Some(text) = editor.read(cx).selected_text(cx) else {
            return;
        };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        editor.update(cx, |editor, cx| editor.delete_selection(cx));
        cx.notify();
    }
}

fn clipboard_paths(text: &str) -> Option<Vec<PathBuf>> {
    let mut paths = Vec::new();
    for line in text.lines().map(str::trim).filter(|line| !line.is_empty() && !line.starts_with('#')) {
        if matches!(line, "copy" | "cut") && paths.is_empty() {
            continue;
        }
        let uri = url::Url::parse(line).ok()?;
        paths.push(uri.to_file_path().ok()?);
    }
    (!paths.is_empty()).then_some(paths)
}

fn clipboard_image(format: ImageFormat, bytes: &[u8]) -> Result<Value, String> {
    if bytes.is_empty() || bytes.len() > 10 * 1024 * 1024 {
        return Err("A imagem deve ter conteúdo e no máximo 10 MiB.".into());
    }
    let mime = match format {
        ImageFormat::Png => "image/png",
        ImageFormat::Jpeg => "image/jpeg",
        ImageFormat::Gif => "image/gif",
        ImageFormat::Webp => "image/webp",
        _ => return Err("Cole uma imagem PNG, JPEG, GIF ou WebP.".into()),
    };
    Ok(json!({"type": "image", "mimeType": mime, "data": base64::engine::general_purpose::STANDARD.encode(bytes)}))
}

/// Advance through the levels reported by Pi, wrapping after the last.
/// Nível de esforço a usar quando a escada de um modelo chega: mantém o atual
/// se ainda for válido; senão cai para `off` (ou o primeiro disponível).
pub fn reconcile_effort_level<'a>(
    levels: &'a [String],
    current: Option<&str>,
) -> Option<&'a str> {
    if levels.is_empty() {
        return None;
    }
    if let Some(current) = current {
        if let Some(level) = levels.iter().find(|level| level.as_str() == current) {
            return Some(level.as_str());
        }
    }
    levels
        .iter()
        .find(|level| level.as_str() == "off")
        .or_else(|| levels.first())
        .map(String::as_str)
}

/// Se o Pi reporta uma escada de raciocínio. O Pi representa modelo sem
/// suporte a reasoning como `["off"]`; lista vazia também é sem escada.
pub fn supports_reasoning(levels: &[String]) -> bool {
    levels.iter().any(|level| level != "off")
}

fn next_effort_level<'a>(levels: &'a [String], current: Option<&str>) -> Option<&'a str> {
    if levels.is_empty() {
        return None;
    }
    let next = current
        .and_then(|current| levels.iter().position(|level| level == current))
        .map(|index| (index + 1) % levels.len())
        .unwrap_or(0);
    Some(levels[next].as_str())
}

#[cfg(test)]
mod effort_tests {
    use super::next_effort_level;

    #[test]
    fn reconcile_effort_keeps_valid_and_falls_back_deterministically() {
        let levels = vec!["off".to_string(), "low".to_string(), "high".to_string()];
        assert_eq!(super::reconcile_effort_level(&levels, Some("low")), Some("low"));
        assert_eq!(super::reconcile_effort_level(&levels, Some("max")), Some("off"));
        assert_eq!(super::reconcile_effort_level(&levels, None), Some("off"));
        assert_eq!(super::reconcile_effort_level(&[], Some("low")), None);
        let without_off = vec!["low".to_string(), "high".to_string()];
        assert_eq!(
            super::reconcile_effort_level(&without_off, Some("max")),
            Some("low")
        );
    }

    #[test]
    fn attachment_budget_counts_decoded_payload_size() {
        let value = serde_json::json!({
            "type": "image",
            "mimeType": "image/png",
            "data": "A".repeat(400)
        });
        assert_eq!(super::attachment_bytes(&value), 300);
        assert!(super::fits_attachment_budget(0, 300));
        assert!(!super::fits_attachment_budget(
            super::MAX_ATTACHMENT_BYTES,
            1
        ));
    }

    #[test]
    fn image_clipboard_uses_pi_image_content_contract() {
        let payload = super::clipboard_image(gpui::ImageFormat::Png, &[1, 2, 3]).unwrap();
        assert_eq!(payload["type"], "image");
        assert_eq!(payload["mimeType"], "image/png");
        assert_eq!(payload["data"], "AQID");
        assert!(super::clipboard_image(gpui::ImageFormat::Png, &[]).is_err());
        assert!(super::clipboard_image(gpui::ImageFormat::Svg, b"<svg/>").is_err());
        assert!(super::clipboard_image(gpui::ImageFormat::Png, &vec![0; 10 * 1024 * 1024 + 1]).is_err());
    }

    #[test]
    fn file_uris_are_decoded_without_reinterpreting_normal_text() {
        let paths = super::clipboard_paths("copy\nfile:///tmp/a%20b.png\r\nfile:///tmp/file.txt").unwrap();
        assert_eq!(paths, vec![std::path::PathBuf::from("/tmp/a b.png"), std::path::PathBuf::from("/tmp/file.txt")]);
        assert!(super::clipboard_paths("some normal text").is_none());
        assert!(super::clipboard_paths("https://example.com/image.png").is_none());
        assert!(super::clipboard_paths("file://remote/tmp/a").is_none());
    }

    #[test]
    fn scrolling_up_disengages_tail_even_with_unmeasured_messages() {
        let list = gpui::ListState::new(20, gpui::ListAlignment::Top, gpui::px(600.));
        list.set_follow_mode(gpui::FollowMode::Tail);
        assert!(list.is_following_tail());
        assert_eq!(list.is_scrolled_to_end(), None);
        list.scroll_to(gpui::ListOffset { item_ix: 2, offset_in_item: gpui::px(10.) });
        list.splice(20..20, 1);
        list.remeasure_items(20..21);
        assert!(!list.is_following_tail());
        assert_eq!(list.logical_scroll_top().item_ix, 2);
        assert_eq!(list.logical_scroll_top().offset_in_item, gpui::px(10.));
    }

    #[test]
    fn cycles_only_supported_levels_and_wraps() {
        let levels = vec!["low".into(), "high".into(), "max".into()];
        assert_eq!(next_effort_level(&levels, Some("low")), Some("high"));
        assert_eq!(next_effort_level(&levels, Some("high")), Some("max"));
        assert_eq!(next_effort_level(&levels, Some("max")), Some("low"));
        assert_eq!(next_effort_level(&levels, None), Some("low"));
        assert_eq!(next_effort_level(&levels, Some("off")), Some("low"));
    }

    #[test]
    fn handles_empty_and_single_level_lists() {
        assert_eq!(next_effort_level(&[], Some("high")), None);
        assert_eq!(next_effort_level(&["off".into()], Some("off")), Some("off"));
    }

    #[test]
    fn pi_off_only_ladder_means_no_reasoning() {
        assert!(!super::supports_reasoning(&[]));
        assert!(!super::supports_reasoning(&["off".into()]));
        assert!(super::supports_reasoning(&["off".into(), "low".into()]));
        assert!(super::supports_reasoning(&["low".into()]));
    }
}

/// Um turno, para a linha do tempo do inspetor.
pub struct TurnSummary {
    /// Número sequencial do turno (1 é o primeiro pedido).
    pub number: usize,
    pub prompt: String,
    pub duration: Option<String>,
    pub state: TurnState,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum TurnState {
    Running,
    Done,
    Failed,
    /// Interrompido pelo usuário (`esc`).
    Stopped,
}

/// Um arquivo tocado no turno em curso.
pub struct TouchedFile {
    pub path: String,
    pub edited: bool,
    pub status: ToolStatus,
}

/// Nível de esforço em português, para os controles.
pub fn effort_label(level: &str) -> &'static str {
    match level {
        "off" => "desligado",
        "minimal" => "mínimo",
        "low" => "baixo",
        "medium" => "médio",
        "high" => "alto",
        "xhigh" => "muito alto",
        "max" => "máximo",
        _ => "—",
    }
}

/// Commands that expect an argument, so accepting them leaves the composer
/// ready for one instead of firing immediately.
fn takes_argument(name: &str) -> bool {
    matches!(name, "/model" | "/name" | "/thinking")
}

/// Commands Dish handles itself.
pub const BUILTIN_COMMANDS: &[(&str, &str)] = &[
    // Ordered safest first: typing `/` and pressing Enter takes the top row, so
    // the commands that destroy the view come last.
    ("/help", "Keyboard shortcuts and commands"),
    ("/compact", "Summarise and shrink the context window"),
    ("/model", "Switch model"),
    ("/thinking", "Set the reasoning level"),
    ("/thinking-view", "Show or hide reasoning by default"),
    ("/auto-compact", "Toggle automatic compaction"),
    ("/export", "Write the session to an HTML file"),
    ("/name", "Name this session"),
    ("/sidebar", "Toggle the details rail"),
    ("/clear", "Clear the transcript view"),
    ("/new", "Start a fresh session"),
];

#[derive(Clone)]
pub enum ModalAnswer {
    Cancelled,
    Confirmed(bool),
    Value(Value),
}

// -------------------------------------------------------------------- helpers

fn now_ms() -> Option<i64> {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|duration| duration.as_millis() as i64)
}

fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn compact_number(value: u64) -> String {
    if value >= 1_000_000 {
        format!("{:.1}M", value as f64 / 1_000_000.0)
    } else if value >= 1_000 {
        format!("{:.1}k", value as f64 / 1_000.0)
    } else {
        value.to_string()
    }
}

fn string_array(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// Flatten a message's `content` into text.
pub fn message_text(message: &Value) -> String {
    match message.get("content") {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(items)) => {
            let mut out = String::new();
            for item in items {
                match item.get("type").and_then(Value::as_str).unwrap_or_default() {
                    "text" => {
                        if let Some(text) = item.get("text").and_then(Value::as_str) {
                            if !out.is_empty() {
                                out.push('\n');
                            }
                            out.push_str(text);
                        }
                    }
                    "image" => {
                        if !out.is_empty() {
                            out.push('\n');
                        }
                        out.push_str("[image]");
                    }
                    _ => {}
                }
            }
            out
        }
        _ => String::new(),
    }
}

/// Flatten a tool result's `content` into text.
fn tool_result_text(result: &Value) -> Option<String> {
    match result.get("content") {
        Some(Value::String(text)) => Some(text.clone()),
        Some(Value::Array(items)) => {
            let mut out = String::new();
            for item in items {
                match item.get("type").and_then(Value::as_str).unwrap_or_default() {
                    "text" => {
                        if let Some(text) = item.get("text").and_then(Value::as_str) {
                            if !out.is_empty() {
                                out.push('\n');
                            }
                            out.push_str(text);
                        }
                    }
                    "image" => {
                        if !out.is_empty() {
                            out.push('\n');
                        }
                        out.push_str("[image]");
                    }
                    _ => {}
                }
            }
            Some(out)
        }
        Some(other) => Some(other.to_string()),
        None => None,
    }
}

/// A busca do seletor de modelos: id e provedor, sem diferenciar maiúsculas.
pub fn model_matches(model: &ModelInfo, query: &str) -> bool {
    let searchable = format!("{} {}", model.id, model.provider).to_lowercase();
    query
        .split_whitespace()
        .all(|term| searchable.contains(&term.to_lowercase()))
}

/// Chave estável de um modelo nas preferências: `provider/id`.
pub fn model_key(model: &ModelInfo) -> String {
    format!("{}/{}", model.provider, model.id)
}

/// Índices visíveis no seletor: aplica a busca, esconde os modelos ocultos e
/// mantém o modelo atual sempre visível. Se todos estiverem ocultos, devolve
/// todos os que casam com a busca, para o seletor não ficar inutilizável.
pub fn visible_model_indices(
    models: &[ModelInfo],
    hidden: &BTreeSet<String>,
    query: &str,
    current: Option<&ModelInfo>,
) -> Vec<usize> {
    let fallback = !models.is_empty() && models.iter().all(|model| hidden.contains(&model_key(model)));
    let is_current = |model: &ModelInfo| {
        current.is_some_and(|current| current.id == model.id && current.provider == model.provider)
    };
    let mut indices: Vec<usize> = models
        .iter()
        .enumerate()
        .filter(|(_, model)| model_matches(model, query))
        .filter(|(_, model)| fallback || !hidden.contains(&model_key(model)) || is_current(model))
        .map(|(index, _)| index)
        .collect();
    if current.is_some() {
        indices.sort_by_key(|index| !is_current(&models[*index]));
    }
    indices
}

#[cfg(test)]
mod metadata_tests {
    use super::{Message, Role, ToolCard, ToolStatus};
    use crate::metadata::TimeOrigin;
    use serde_json::json;

    #[test]
    fn restored_tool_result_keeps_pi_time_without_fake_execution_times() {
        let mut card = ToolCard::new("synthetic-call".into(), "bash".into());
        card.record_result(&json!({"role":"toolResult", "timestamp":1733234400000_i64,
            "isError":true, "content":[{"type":"text", "text":"ação falhou"}]}));
        assert_eq!(card.timing.recorded, Some(1733234400000));
        assert_eq!(card.timing.observed_start, None);
        assert_eq!(card.timing.observed_end, None);
        assert_eq!(card.elapsed_ms, None);
        assert_eq!(card.status, ToolStatus::Failed);
        assert_eq!(card.output, "ação falhou");
        card.record_result(&json!({"isError":false, "content":[]}));
        assert_eq!(card.timing.recorded, Some(1733234400000));
    }

    #[test]
    fn absent_pi_timestamp_does_not_relabel_a_local_echo() {
        let mut message = Message::new(Role::User);
        message.timestamp = 1733234400000;
        message.timestamp_origin = TimeOrigin::Dish;
        message.record_timestamp(0);
        assert_eq!(message.timestamp, 1733234400000);
        assert_eq!(message.timestamp_origin, TimeOrigin::Dish);
        message.record_timestamp(1733234401000);
        assert_eq!(message.timestamp_origin, TimeOrigin::Pi);
        assert_eq!(message.timestamp, 1733234401000);
        assert_eq!(message.finished_at, 0);
        assert_eq!(message.timing.elapsed_ms, None);
    }
}

/// Format a token count for the status bar.
pub fn format_tokens(value: f64) -> String {
    compact_number(value.max(0.0) as u64)
}

/// Erro reportado em `turn_end`, com a marca de interrupção que o Pi envia.
fn turn_end_error(message: &Value) -> Option<(String, bool)> {
    let error = message.get("errorMessage").and_then(Value::as_str)?;
    Some((error.to_owned(), message["stopReason"] == "aborted"))
}

/// Nota no transcript para um erro que só veio em `turn_end`. Sem ela,
/// dispensar o banner (ou iniciar outra execução) perderia o registro.
fn turn_end_note(message: &Value, already_in_transcript: bool) -> Option<Message> {
    if already_in_transcript {
        return None;
    }
    let (text, aborted) = turn_end_error(message)?;
    let mut note = Message::new(Role::System);
    note.blocks.push(Block::Note {
        label: if aborted { "interrupção" } else { "erro" }.into(),
        text,
        tone: if aborted { Tone::Warning } else { Tone::Error },
    });
    Some(note)
}

#[cfg(test)]
mod banner_tests {
    use super::{banner_copy_text, Banner, Tone};
    use serde_json::json;

    #[test]
    fn banner_copy_preserves_the_entire_long_pi_error() {
        let error = format!("{}\nfinal do erro", "falha çã 🔥 ".repeat(10_000));
        let banner = Banner::from_pi_error(&json!({"errorMessage": error})).unwrap();
        let copied = banner_copy_text(&banner, None, None, None);
        assert_eq!(banner.text, error);
        assert_eq!(copied.split_once("Erro do Pi: ").unwrap().1, error);
        assert!(copied.contains("\nPi desconhecido\nErro do Pi: "));
        assert!(banner.detail.is_none());
        assert!(!copied.contains("\n\n"));
        assert!(!copied.contains("Sessão:"));
        assert!(!copied.contains("stderr"));
    }

    #[test]
    fn banner_copy_formats_available_metadata_and_separates_detail() {
        let banner = Banner::from_pi_error(&json!({
            "errorMessage": "falhou",
            "stopReason": "error",
            "provider": "example",
            "model": "model-id",
            "api": "example-api",
            "content": [{"text": "private conversation"}],
            "stderr": "transport secret",
            "unrelated": "not an error field"
        })).unwrap();
        assert!(matches!(banner.tone, Tone::Error));
        let detail: serde_json::Value = serde_json::from_str(banner.detail.as_deref().unwrap()).unwrap();
        assert_eq!(detail, json!({
            "stopReason": "error", "provider": "example",
            "model": "model-id", "api": "example-api"
        }));
        let copied = banner_copy_text(&banner, Some("1.2.3"), Some("/opt/pi"), Some("Minha sessão"));
        assert_eq!(copied, format!(
            "Dish {} — {}/{}\nPi 1.2.3 — /opt/pi\nSessão: Minha sessão\nErro do Pi: falhou\n\n{}",
            crate::version::release_version(), std::env::consts::OS, std::env::consts::ARCH,
            banner.detail.as_deref().unwrap(),
        ));
        for excluded in ["stderr", "transport secret", "private conversation", "unrelated"] {
            assert!(!copied.contains(excluded));
        }
    }

    #[test]
    fn banner_detail_requires_an_explicit_pi_error_and_ignores_absent_metadata() {
        assert!(Banner::from_pi_error(&json!({"stopReason": "error"})).is_none());
        let banner = Banner::from_pi_error(&json!({
            "errorMessage": "cancelado", "stopReason": "aborted"
        })).unwrap();
        assert!(matches!(banner.tone, Tone::Warning));
        let mut banner = Banner::from_pi_error(&json!({
            "errorMessage": "falhou", "model": null, "stderr": "transport secret"
        })).unwrap();
        assert!(banner.detail.is_none());
        // Empty optional values must not create empty lines or a detail block.
        banner.detail = Some("  ".into());
        let copied = banner_copy_text(&banner, Some(""), Some(" "), Some(""));
        assert!(copied.ends_with("\nPi desconhecido\nErro do Pi: falhou"));
        assert!(!copied.contains("\n\n"));
        assert!(!copied.contains("stderr"));
    }
}

#[cfg(test)]
mod turn_end_tests {
    use super::{turn_end_error, turn_end_note, Block, Tone};
    use serde_json::json;

    #[test]
    fn only_an_explicit_error_message_produces_a_banner_or_note() {
        assert_eq!(turn_end_error(&json!({})), None);
        assert_eq!(turn_end_error(&json!({"stopReason":"error"})), None);
        assert!(turn_end_note(&json!({}), false).is_none());
    }

    #[test]
    fn interruption_keeps_the_warning_classification() {
        let failure = json!({"stopReason":"error", "errorMessage":"falhou"});
        assert_eq!(turn_end_error(&failure), Some(("falhou".into(), false)));
        let note = turn_end_note(&failure, false).expect("nota do erro");
        assert!(matches!(&note.blocks[0], Block::Note { label, tone: Tone::Error, .. } if label == "erro"));

        let aborted = json!({"stopReason":"aborted", "errorMessage":"cancelado"});
        assert_eq!(turn_end_error(&aborted), Some(("cancelado".into(), true)));
        let note = turn_end_note(&aborted, false).expect("nota da interrupção");
        assert!(matches!(&note.blocks[0], Block::Note { label, tone: Tone::Warning, .. } if label == "interrupção"));
    }

    #[test]
    fn an_error_already_rendered_in_the_transcript_is_not_duplicated() {
        let message = json!({"stopReason":"error", "errorMessage":"falhou"});
        assert!(turn_end_note(&message, true).is_none());
        assert!(turn_end_note(&message, false).is_some());
    }
}

#[cfg(test)]
mod provider_catalog_tests {
    use super::{catalog_mismatch, catalog_warning, ModelInfo};
    use crate::providers::ProviderCatalog;
    use std::collections::BTreeSet;

    fn catalog(configured: &[&str], known: &[&str]) -> ProviderCatalog {
        ProviderCatalog {
            configured: configured.iter().map(|id| (*id).to_string()).collect::<BTreeSet<_>>(),
            known: known.iter().map(|id| (*id).to_string()).collect::<BTreeSet<_>>(),
        }
    }

    fn model(provider: &str) -> ModelInfo {
        ModelInfo {
            provider: provider.to_string(),
            ..Default::default()
        }
    }

    #[test]
    fn a_newly_connected_provider_is_reported_as_missing() {
        // O caso medido: o processo do Pi já estava de pé quando anthropic foi
        // conectado; a lista continua só com deepseek.
        let mismatch = catalog_mismatch(
            &catalog(&["anthropic", "deepseek"], &["anthropic", "deepseek"]),
            &[model("deepseek")],
        );
        assert_eq!(mismatch.missing, vec!["anthropic".to_string()]);
        assert!(mismatch.extra.is_empty());
        let warning = catalog_warning(&mismatch).expect("aviso honesto");
        assert!(warning.contains("anthropic"), "{warning}");
        assert!(warning.contains("Reabra esta conversa"), "{warning}");
    }

    #[test]
    fn a_removed_credential_is_reported_as_extra() {
        let mismatch = catalog_mismatch(
            &catalog(&[], &["deepseek"]),
            &[model("deepseek")],
        );
        assert!(mismatch.missing.is_empty());
        assert_eq!(mismatch.extra, vec!["deepseek".to_string()]);
        assert!(catalog_warning(&mismatch).expect("aviso").contains("deepseek"));
    }

    #[test]
    fn an_unknown_model_provider_does_not_invent_a_stale_catalog() {
        // O Pi sintético expõe `test`, que o adaptador não conhece. Isso não
        // prova que o snapshot está velho, então não pode virar aviso.
        let mismatch = catalog_mismatch(
            &catalog(&["anthropic"], &["anthropic", "openai"]),
            &[model("test"), model("anthropic")],
        );
        assert!(mismatch.missing.is_empty(), "{mismatch:?}");
        assert!(mismatch.extra.is_empty(), "{mismatch:?}");
        assert_eq!(catalog_warning(&mismatch), None);
    }

    #[test]
    fn a_matching_catalog_has_no_warning() {
        let mismatch = catalog_mismatch(
            &catalog(&["deepseek"], &["deepseek", "anthropic"]),
            &[model("deepseek")],
        );
        assert_eq!(catalog_warning(&mismatch), None);
    }
}

#[cfg(test)]
mod title_tests {
    use super::{demand_title, Block, Message, Role};

    fn user(text: &str) -> Message {
        let mut message = Message::new(Role::User);
        message.blocks.push(Block::Text(text.to_string()));
        message
    }

    #[test]
    fn latest_substantive_demand_wins_over_the_first() {
        let messages = vec![
            user("arruma o bug do login"),
            user("ok"),
            user("agora exporta o relatório em PDF"),
        ];
        assert_eq!(
            demand_title(&messages, 80).as_deref(),
            Some("agora exporta o relatório em PDF")
        );
    }

    #[test]
    fn a_short_follow_up_keeps_the_previous_demand() {
        let messages = vec![user("refatorar o parser de markdown"), user("continue")];
        assert_eq!(
            demand_title(&messages, 80).as_deref(),
            Some("refatorar o parser de markdown")
        );
    }

    #[test]
    fn only_short_messages_fall_back_to_the_latest() {
        let messages = vec![user("sim"), user("ok")];
        assert_eq!(demand_title(&messages, 80).as_deref(), Some("ok"));
    }

    #[test]
    fn an_empty_transcript_has_no_title() {
        assert_eq!(demand_title(&[], 80), None);
    }
}

#[cfg(test)]
mod attachment_tests {
    use super::{admit_files, adopt_ingested, compose_message, ingest_on_worker, ingest_paths, inspect_file, looks_binary, take_ingest, FileAttachment, Ingested, MAX_FILE_BYTES, MAX_FILES_TOTAL_BYTES};
    use std::path::PathBuf;

    fn file(name: &str, bytes: u64) -> FileAttachment {
        FileAttachment { id: 0, path: PathBuf::from(name), name: name.into(), bytes, missing: false }
    }

    /// Espera o resultado da ingestão com prazo: se o thread não entregar,
    /// o teste falha em vez de travar o runner.
    fn delivered(receiver: &async_channel::Receiver<Ingested>) -> Ingested {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            match receiver.try_recv() {
                Ok(result) => return result,
                Err(async_channel::TryRecvError::Empty) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                Err(error) => panic!("a ingestão não entregou o resultado: {error:?}"),
            }
        }
    }

    /// Consome a entrega pendente como o quadro faz: sem `recv().await`, com
    /// prazo para o teste não travar.
    fn next_frame_takes(
        pending: &mut Option<async_channel::Receiver<Ingested>>,
    ) -> Option<Result<Ingested, ()>> {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            if let Some(delivered) = take_ingest(pending) {
                return Some(delivered);
            }
            assert!(
                std::time::Instant::now() < deadline,
                "o quadro não encontrou o resultado da ingestão"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    /// O caminho real de `attach_paths`: um thread próprio classifica os
    /// caminhos e entrega o resultado pelo canal que acorda a UI (#198).
    #[test]
    fn worker_ingest_delivers_files_folders_and_errors() {
        let root = std::env::temp_dir().join(format!(
            "dish-ingest-worker-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        let notes = root.join("notes.txt");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(&notes, "ação").unwrap();

        let (sender, receiver) = async_channel::bounded(1);
        ingest_on_worker(vec![notes, root.clone(), root.join("missing.txt")], sender);

        let result = delivered(&receiver);
        assert_eq!(result.files.len(), 1);
        assert_eq!(result.files[0].name, "notes.txt");
        assert_eq!(result.files[0].bytes, "ação".len() as u64);
        assert_eq!(result.folders, [format!("{:?}", root.to_string_lossy())]);
        assert_eq!(result.errors.len(), 1);
        assert!(result.errors[0].contains("não encontrado"), "{:?}", result.errors);
        std::fs::remove_dir_all(root).unwrap();
    }

    /// O caso que o CI mostrou (#198): o clique liga `paste_loading`, o thread
    /// de ingestão entrega o resultado "de fora" e a tarefa de primeiro plano
    /// pode não ser escalonada por dezenas de segundos. O quadro seguinte é
    /// quem consome a entrega — e o estado que ele pinta precisa já ter o
    /// anexo e `paste_loading` desligado.
    #[test]
    fn the_next_paint_takes_the_ingested_result_without_the_foreground_task() {
        let mut loading = true;
        let mut images: Vec<(String, serde_json::Value)> = Vec::new();
        let mut files: Vec<FileAttachment> = Vec::new();
        let mut next_id = 1;
        let (sender, receiver) = async_channel::bounded(1);
        // `attach_paths` guarda o receptor para o quadro e entrega um clone à
        // tarefa; aqui só o do quadro existe, como se a tarefa nunca rodasse.
        let mut pending = Some(receiver);

        let worker = std::thread::spawn(move || {
            let mut result = Ingested::default();
            result.files.push(FileAttachment {
                id: 0,
                path: PathBuf::from("/tmp/notes.txt"),
                name: "notes.txt".into(),
                bytes: 1536,
                missing: false,
            });
            let _ = sender.try_send(result);
        });

        let delivered = next_frame_takes(&mut pending)
            .expect("o resultado da ingestão devia estar na entrega")
            .expect("o thread entregou o resultado");
        worker.join().expect("o thread de ingestão terminou");

        let adopted =
            adopt_ingested(&mut loading, &mut images, &mut files, &mut next_id, delivered);

        assert!(!loading, "o quadro não pode continuar pintando `Preparando colagem…`");
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].name, "notes.txt");
        assert_eq!(files[0].id, 1);
        assert!(!files[0].missing);
        assert_eq!(next_id, 2);
        assert!(images.is_empty());
        assert!(adopted.errors.is_empty() && adopted.folders.is_empty());
        assert_eq!(adopted.dropped_images, 0);
        // A tarefa que chegar depois não reaplica a entrega nem a abandona.
        assert!(pending.is_none(), "a entrega é consumida uma vez só");
        assert!(take_ingest(&mut pending).is_none());
    }

    /// Enquanto o thread não entrega, o quadro não pode consumir nem travar:
    /// o composer continua em `paste_loading` e tenta de novo no próximo
    /// quadro.
    #[test]
    fn a_running_worker_leaves_the_delivery_pending() {
        let (sender, receiver) = async_channel::bounded::<Ingested>(1);
        let mut pending = Some(receiver);
        assert!(take_ingest(&mut pending).is_none());
        assert!(pending.is_some(), "nada chegou: a entrega continua pendente");
        drop(sender);
    }

    /// Thread que morre sem entregar: o quadro destrava o composer com aviso
    /// em vez de deixar `paste_loading` ligado para sempre.
    #[test]
    fn a_silent_worker_is_abandoned_once() {
        let (sender, receiver) = async_channel::bounded::<Ingested>(1);
        let mut pending = Some(receiver);
        drop(sender);
        assert!(matches!(take_ingest(&mut pending), Some(Err(()))));
        assert!(pending.is_none());
        assert!(take_ingest(&mut pending).is_none());
    }

    #[test]
    fn binary_samples() {
        assert!(!looks_binary(b"hello\n"));
        assert!(looks_binary(b"a\0b"));
        assert!(!looks_binary("ação".as_bytes()));
        assert!(!looks_binary(b"texto\xc3"));
        assert!(looks_binary(b"\xff\xfeabcdef"));
    }

    #[test]
    fn message_paths() {
        assert_eq!(compose_message(" original \n", &[]), " original \n");
        let files = [file("/a.rs", 1), file("/com \"aspas\".txt", 2)];
        let block = "Arquivos anexados:\n- \"/a.rs\"\n- \"/com \\\"aspas\\\".txt\"";
        assert_eq!(compose_message("leia \n", &files), format!("leia\n\n{block}"));
        assert_eq!(compose_message("  \n", &files), block);
    }

    #[test]
    fn admission_limits_and_duplicates() {
        let (accepted, messages) = admit_files(&[file("a", 1)], vec![file("a", 1), file("b", 1), file("b", 1)]);
        assert_eq!(accepted.len(), 1);
        assert_eq!(messages, ["a já está anexado.", "b já está anexado."]);
        let batch = (0..21).map(|i| file(&i.to_string(), 1)).collect();
        let (accepted, messages) = admit_files(&[], batch);
        assert_eq!(accepted.len(), 20);
        assert_eq!(messages, ["Limite de 20 arquivos por mensagem; 1 ficaram de fora."]);
        let existing = [file("a", MAX_FILES_TOTAL_BYTES - 1)];
        let (accepted, messages) = admit_files(&existing, vec![file("b", 2), file("c", 1)]);
        assert_eq!(accepted, [file("c", 1)]);
        assert_eq!(messages, ["Arquivos acima do limite total de 32 MB foram ignorados."]);
    }

    #[test]
    fn inspect_and_ingest() {
        let root = std::env::temp_dir().join(format!("dish-files-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        std::fs::create_dir_all(&root).unwrap();
        let text = root.join("notes.txt");
        let empty = root.join("empty.txt");
        let binary = root.join("blob.bin");
        let big = root.join("big.txt");
        let png = root.join("fake.png");
        std::fs::write(&text, "ação").unwrap();
        std::fs::write(&empty, "").unwrap();
        std::fs::write(&binary, b"a\0b").unwrap();
        // O pipeline existente de imagem recusa conteúdo vazio, sem inspecionar a assinatura.
        std::fs::write(&png, b"").unwrap();
        std::fs::File::create(&big).unwrap().set_len(MAX_FILE_BYTES + 1).unwrap();
        assert!(inspect_file(&root.join("missing")).unwrap_err().contains("não encontrado"));
        assert!(inspect_file(&empty).unwrap_err().contains("vazio"));
        assert!(inspect_file(&binary).unwrap_err().contains("binário"));
        assert!(inspect_file(&big).unwrap_err().contains("10 MB"));
        assert!(inspect_file(&root).unwrap_err().contains("não é um arquivo comum"));
        let inspected = inspect_file(&text).unwrap();
        assert_eq!(inspected.bytes, "ação".len() as u64);
        assert_eq!(inspected.path, std::fs::canonicalize(&text).unwrap());
        let result = ingest_paths(vec![png, root.clone(), text]);
        assert!(result.images.is_empty());
        assert_eq!(result.errors.len(), 1);
        assert_eq!(result.files.len(), 1);
        assert_eq!(result.folders, [format!("{:?}", root.to_string_lossy())]);
        std::fs::remove_dir_all(root).unwrap();
    }
}
