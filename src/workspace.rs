use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::time::Duration;

use gpui::prelude::*;
use gpui::*;

use crate::editor::Editor;
use crate::notifications::{Notification, NotificationQueue};
use crate::preferences::{ProjectOrder, SessionLayout, SessionOrder};
use crate::rpc::{PiClient, PiConfig};
use crate::sessions::{self, SessionInfo};
use crate::state::{AppState, AppStateEvent};
use crate::theme;

#[derive(serde::Deserialize)]
struct TestNotification {
    id: String,
    title: String,
    detail: String,
}

/// Entrada do smoke para exercitar o fluxo assistido sem uma notificação real.
/// Só é lida quando `DISH_TEST_DEB_UPDATE` aponta para o arquivo.
#[derive(serde::Deserialize)]
struct TestDebUpdate {
    version: String,
    name: String,
    url: String,
    sha256: String,
    size: u64,
}

/// Última atualização `.deb` assistida (#230): mantém o estado observável para
/// o smoke e impede dois fluxos simultâneos.
struct DebUpdate {
    release: crate::update::DebRelease,
    state: crate::update::FlowState,
}

/// Atualização portátil em andamento ou último resultado (#210).
struct PortableUpdate {
    release: crate::update::PortableRelease,
    status: crate::update::install::Status,
}

/// Evento enviado pela thread que instala para a UI, no mesmo padrão do `.deb`.
enum PortableEvent {
    Step(crate::update::install::Step),
    Done(
        std::result::Result<
            crate::update::install::Installed,
            crate::update::install::Failure,
        >,
    ),
}
use crate::session_activity::{
    epoch_millis, from_epoch_millis, relative_time, SessionFilter, SessionSignals,
};
use crate::ui::test_probe::TestProbe;

mod navigation;
mod search;

actions!(
    dish_workspace,
    [
        FindCurrent,
        FindProject,
        ExitSearch,
        NextMatch,
        PreviousMatch,
        AcceptMatch,
        CopyMatch,
        ToggleSessions,
        NextConversation,
        PreviousConversation,
        CloseConversation,
        SearchSessions,
        FocusPrompt,
        NavUp,
        NavDown,
        NavAccept,
        NavNewSession,
        NavCollapse,
        NavExpand,
        CycleSessionFilter
    ]
);

/// Eventos que precisam subir até a raiz do onboarding.
#[derive(Clone, Copy)]
pub enum WorkspaceEvent {
    ReopenSetup,
}

impl EventEmitter<WorkspaceEvent> for Workspace {}

#[derive(Clone)]
struct OpeningSession {
    cwd: PathBuf,
    path: Option<PathBuf>,
    title: Option<String>,
    /// Prompt inicial vindo do socket de controle (`dish_session_new`);
    /// os demais caminhos de abertura passam `None`.
    prompt: Option<String>,
    /// Sessão aberta pelo agente pelo socket de controle (#176).
    agent: bool,
    /// Arquivo de origem de uma bifurcação (`--fork`), quando a abertura
    /// nasce do menu de ações da sessão; `path` continua vazio até o Pi
    /// informar o arquivo novo em `get_state`.
    fork: Option<PathBuf>,
}

/// Um item do lote de `sessions_create` já com pasta canônica e prompt
/// normalizado (vazio vira `None`).
struct PreparedSession {
    cwd: PathBuf,
    prompt: Option<String>,
}

/// Lote de até 4 sessões do controle (#176), aberto em série: `spawn_conversation`
/// só aceita uma abertura por vez, então o próximo item só começa depois que o
/// `current` vira conversa viva no render (ou falha no Pi).
struct ControlBatch {
    queue: std::collections::VecDeque<PreparedSession>,
    current: Option<PreparedSession>,
    created: Vec<serde_json::Value>,
    failed: Vec<serde_json::Value>,
    reply: async_channel::Sender<Result<serde_json::Value, String>>,
}

struct Conversation {
    state: Entity<AppState>,
    path: Option<PathBuf>,
    /// Conversa do modo chat: mora no diretório próprio e não entra na
    /// navegação de projetos, nas contagens nem no trilho.
    chat: bool,
    /// Sessão criada pelo agente pelo socket de controle (#176).
    agent_created: bool,
    _subscription: Subscription,
    _events: Subscription,
    seen_completed_runs: u64,
    unread_completion: bool,
}

/// Keep a closed view's process fenced until its exact exit is acknowledged.
struct ClosingConversation {
    path: Option<PathBuf>,
    _client: PiClient,
}

/// One session file sitting in the trash.
#[derive(Clone)]
struct DeletedItem {
    info: SessionInfo,
    trashed: PathBuf,
    pinned: bool,
}

/// The last deleted batch (one session or a whole folder) while the undo
/// window is open.
struct DeletedSession {
    items: Vec<DeletedItem>,
    id: u64,
}

/// Mensagem quando a restauração não devolveu tudo. Uma sessão mantém o texto
/// de sempre; um lote diz quantas voltaram e quais ficaram na lixeira.
fn restore_failure_message(total: usize, failed: &[(DeletedItem, std::io::Error)]) -> String {
    let exists = |error: &std::io::Error| error.kind() == std::io::ErrorKind::AlreadyExists;
    if total == 1 {
        if let Some((_, error)) = failed.first() {
            return if exists(error) {
                "Não foi possível restaurar: já existe um arquivo no caminho original. A sessão continua na lixeira; mova o arquivo atual e tente novamente.".into()
            } else {
                format!("Não foi possível restaurar a sessão: {error}")
            };
        }
    }
    let names: Vec<String> = failed
        .iter()
        .map(|(item, error)| {
            let name = item
                .info
                .path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            if exists(error) {
                format!("{name} (já existe um arquivo no caminho original)")
            } else {
                format!("{name} ({error})")
            }
        })
        .collect();
    format!(
        "Restauradas {} de {total} sessões. Não voltaram: {}",
        total - failed.len(),
        names.join(", "),
    )
}

/// Identity must survive removal/reordering of other live conversations.
#[derive(Clone, PartialEq, Eq)]
enum SessionTarget {
    Live(EntityId),
    Saved(PathBuf),
}

impl SessionTarget {
    fn key(&self) -> String {
        match self {
            Self::Live(id) => format!("live-{id:?}"),
            Self::Saved(path) => format!("saved-{}", path.display()),
        }
    }
}

struct SessionMenu {
    target: SessionTarget,
    anchor: Point<Pixels>,
    corner: Anchor,
    trigger_bounds: Bounds<Pixels>,
    selected: usize,
    return_focus: FocusHandle,
}

/// Menu de contexto do cabeçalho de grupo/pasta na navegação.
struct FolderMenu {
    cwd: PathBuf,
    anchor: Point<Pixels>,
    selected: usize,
    return_focus: FocusHandle,
}

/// Menu do botão "Nova": escolhe a pasta onde a próxima sessão nasce, com as
/// pastas já listadas/recentes e a opção de abrir outra pelo sistema.
struct NewSessionMenu {
    anchor: Point<Pixels>,
    trigger_bounds: Bounds<Pixels>,
    selected: usize,
    return_focus: FocusHandle,
    /// Pasta atual de quem pediu o menu; `None` quando a sessão ainda não
    /// tem pasta (#322) — nesse caso o menu não tem linha "ativa".
    active: Option<PathBuf>,
    projects: Vec<PathBuf>,
    /// Some quando o menu é o seletor de pasta da própria sessão (chip do
    /// cabeçalho); None é o menu "Nova" da navegação, que cria sessão nova.
    for_conversation: Option<EntityId>,
}

struct PendingDelete {
    target: SessionTarget,
    info: SessionInfo,
    return_focus: FocusHandle,
    confirm_selected: bool,
    /// Resposta do pedido `session_trash` do socket de controle: Some só
    /// quando o modal foi aberto por ele, e o cliente fica bloqueado até
    /// uma decisão aqui. Nenhum caminho do fluxo pode deixá-lo sem resposta.
    control_reply: Option<async_channel::Sender<Result<serde_json::Value, String>>>,
}

fn resolve_session_target<'a>(
    target: &SessionTarget,
    mut conversations: impl Iterator<Item = (EntityId, Option<&'a std::path::Path>)>,
) -> Option<usize> {
    conversations.position(|(id, path)| match target {
        SessionTarget::Live(target) => id == *target,
        SessionTarget::Saved(target) => path == Some(target.as_path()),
    })
}

fn catalog_snapshot(
    catalog: Vec<SessionInfo>,
    started: u64,
    current: u64,
    deleting: &BTreeSet<PathBuf>,
) -> Option<Vec<SessionInfo>> {
    (started == current).then(|| {
        catalog
            .into_iter()
            .filter(|info| !deleting.contains(&info.path))
            .collect()
    })
}

/// Uma conversa aberta: arquivo da sessão (se já existe), pasta e se executa.
type LiveSession = (Option<PathBuf>, PathBuf, bool);

/// A conversa aberta usa esta pasta ou um dos arquivos dela?
fn live_matches(entry: &LiveSession, folder: &std::path::Path, folder_paths: &[PathBuf]) -> bool {
    let (path, cwd, _) = entry;
    cwd.as_path() == folder
        || path
            .as_ref()
            .is_some_and(|path| folder_paths.contains(path))
}

/// Agrupa o catálogo por pasta de projeto para a seção Sessões, da atividade
/// mais recente para a mais antiga.
fn session_folders(
    catalog: &[SessionInfo],
    live: &[LiveSession],
) -> Vec<crate::settings::SessionFolder> {
    let mut groups: BTreeMap<&std::path::Path, Vec<&SessionInfo>> = BTreeMap::new();
    for info in catalog {
        groups.entry(info.cwd.as_path()).or_default().push(info);
    }
    let mut folders: Vec<crate::settings::SessionFolder> = groups
        .into_iter()
        .map(|(cwd, infos)| {
            let paths: Vec<PathBuf> = infos.iter().map(|info| info.path.clone()).collect();
            let matching = || live.iter().filter(|entry| live_matches(entry, cwd, &paths));
            crate::settings::SessionFolder {
                cwd: cwd.to_path_buf(),
                count: infos.len(),
                bytes: infos.iter().map(|info| info.file_len()).sum(),
                last: infos
                    .iter()
                    .map(|info| info.modified)
                    .max()
                    .unwrap_or(std::time::UNIX_EPOCH),
                open: matching().next().is_some(),
                running: matching().any(|(_, _, busy)| *busy),
            }
        })
        .collect();
    folders.sort_by(|a, b| b.last.cmp(&a.last).then_with(|| a.cwd.cmp(&b.cwd)));
    folders
}

/// Por que a pasta não pode ser esvaziada agora, ou `None` se pode.
fn folder_delete_blocker(
    folder: &std::path::Path,
    folder_paths: &[PathBuf],
    live: &[LiveSession],
    closing: &[Option<PathBuf>],
    deleting: &BTreeSet<PathBuf>,
) -> Option<&'static str> {
    if live
        .iter()
        .any(|entry| live_matches(entry, folder, folder_paths))
    {
        return Some(
            "Feche as conversas desta pasta antes de excluir — o Pi pode estar usando os arquivos.",
        );
    }
    // Um encerramento sem arquivo conhecido pode ser de qualquer pasta.
    if closing
        .iter()
        .any(|path| path.as_ref().is_none_or(|path| folder_paths.contains(path)))
    {
        return Some("Pi ainda está encerrando. Aguarde antes de excluir.");
    }
    if folder_paths.iter().any(|path| deleting.contains(path)) {
        return Some("Exclusão em andamento.");
    }
    if folder_paths.is_empty() {
        return Some("Nenhuma sessão nesta pasta.");
    }
    None
}

fn lifecycle_label(live: bool, active: bool) -> &'static str {
    match (live, active) {
        (true, true) => "Atual",
        (true, false) => "Aberta",
        (false, _) => "Salva",
    }
}


/// Uma linha navegável da lista de sessões.
#[derive(Clone, PartialEq)]
enum NavEntry {
    Open(usize),
    Saved(PathBuf),
}

/// Pastas oferecidas pelo menu "Nova": a ativa primeiro, depois as recentes e
/// as pastas já listadas, sem repetir. A validação de existência fica com
/// `open_project`, que já transforma pasta inválida em aviso.
fn new_session_project_choices(
    active: Option<&std::path::Path>,
    recent: &[PathBuf],
    listed: &[PathBuf],
) -> Vec<PathBuf> {
    // Sem sessão ativa com pasta (#322), a lista começa nas recentes.
    let mut choices: Vec<PathBuf> = active.map(|path| path.to_path_buf()).into_iter().collect();
    for path in recent.iter().chain(listed) {
        if !choices.iter().any(|choice| choice == path) {
            choices.push(path.clone());
        }
    }
    choices
}

/// Pasta da sessão destacada na busca; é onde "Nova sessão aqui" vai criar.
fn nav_new_session_cwd(
    entry: &NavEntry,
    live: impl FnOnce(usize) -> Option<PathBuf>,
    saved: impl FnOnce(&std::path::Path) -> Option<PathBuf>,
) -> Option<PathBuf> {
    match entry {
        NavEntry::Open(index) => live(*index),
        NavEntry::Saved(path) => saved(path),
    }
}

impl SessionSignals {
    fn from_state(state: &AppState, unread: bool) -> Self {
        Self {
            running: state.is_executing(),
            needs_input: state.modal.is_some(),
            unread,
            queued: state.steering_queue.len() + state.follow_up_queue.len(),
            error: state.activity_error || state.disconnected,
            interrupted: state.activity_interrupted,
            completed: state.completed_content_runs > 0 && !state.is_executing(),
            saved: false,
        }
    }
}

type SessionRow = (
    String,
    Option<SessionInfo>,
    Option<usize>,
    std::time::SystemTime,
    std::time::SystemTime,
);

fn attention_summary(pending: usize, unread: usize) -> String {
    let mut labels = Vec::new();
    if pending > 0 {
        labels.push(format!("{pending} pend."));
    }
    if unread > 0 {
        labels.push(format!(
            "{unread} {}",
            if unread == 1 { "nova" } else { "novas" }
        ));
    }
    labels.join(" · ")
}

fn sort_session_rows(
    items: &mut [SessionRow],
    previous: &[String],
    interacting: bool,
    order: SessionOrder,
    pinned: impl Fn(&SessionRow) -> bool,
) {
    match order {
        SessionOrder::Activity => {
            items.sort_by(|a, b| b.3.cmp(&a.3).then_with(|| row_key(a).cmp(&row_key(b))));
        }
        SessionOrder::Completed => {
            items.sort_by(|a, b| {
                b.4.cmp(&a.4)
                    .then_with(|| b.3.cmp(&a.3))
                    .then_with(|| row_key(a).cmp(&row_key(b)))
            });
        }
        SessionOrder::Name => {
            items.sort_by(|a, b| {
                a.0.to_lowercase()
                    .cmp(&b.0.to_lowercase())
                    .then_with(|| row_key(a).cmp(&row_key(b)))
            });
        }
    }
    if interacting {
        items.sort_by_key(|item| {
            previous
                .iter()
                .position(|key| *key == row_key(item))
                .unwrap_or(usize::MAX)
        });
    }
    // Fixadas primeiro, preservando a ordem escolhida entre elas.
    items.sort_by_key(|item| !pinned(item));
}

/// Estado agregado de um grupo de projeto, para a ordem dos grupos.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ProjectRank {
    running: bool,
    needs_input: bool,
    latest: std::time::SystemTime,
}

fn compare_projects(
    a: (&std::path::Path, &ProjectRank),
    b: (&std::path::Path, &ProjectRank),
    order: ProjectOrder,
) -> std::cmp::Ordering {
    match order {
        ProjectOrder::Activity => {
            b.1.running
                .cmp(&a.1.running)
                .then_with(|| b.1.needs_input.cmp(&a.1.needs_input))
                .then_with(|| b.1.latest.cmp(&a.1.latest))
                .then_with(|| a.0.cmp(b.0))
        }
        ProjectOrder::Name => folder_of(a.0)
            .to_lowercase()
            .cmp(&folder_of(b.0).to_lowercase())
            .then_with(|| a.0.cmp(b.0)),
    }
}

/// Ordena os grupos; durante a interação, a ordem anterior é congelada para
/// que nada se mova sob o ponteiro ou o teclado.
fn sort_project_groups<T>(
    groups: &mut [(PathBuf, ProjectRank, T)],
    previous: &[PathBuf],
    interacting: bool,
    order: ProjectOrder,
) {
    groups.sort_by(|a, b| compare_projects((a.0.as_path(), &a.1), (b.0.as_path(), &b.1), order));
    if interacting {
        groups.sort_by_key(|group| {
            previous
                .iter()
                .position(|path| *path == group.0)
                .unwrap_or(usize::MAX)
        });
    }
}

/// Abrir uma sessão troca sua representação (salva -> processo vivo), não
/// sua posição. Migra a identidade usada pelo congelamento da navegação.
fn promote_session_row(
    previous: &mut [String],
    path: &std::path::Path,
    index: usize,
) -> (String, String) {
    let saved = entry_key(&NavEntry::Saved(path.to_owned()));
    let live = entry_key(&NavEntry::Open(index));
    for key in previous {
        if *key == saved {
            *key = live.clone();
        }
    }
    (saved, live)
}

fn entry_key(entry: &NavEntry) -> String {
    match entry {
        NavEntry::Open(index) => format!("live-{index}"),
        NavEntry::Saved(path) => format!("saved-{}", path.display()),
    }
}

/// Argumentos finais do processo: uma bifurcação usa `--fork` e nunca leva
/// `--session`; uma reabertura salva usa `--session`. Os demais flags do
/// workspace são preservados.
fn session_spawn_args(
    base: &[String],
    path: Option<&std::path::Path>,
    fork: Option<&std::path::Path>,
) -> Vec<String> {
    let mut flags = base.to_vec();
    if let Some(fork) = fork {
        flags.extend(["--fork".into(), fork.to_string_lossy().into_owned()]);
    } else if let Some(path) = path {
        flags.extend(["--session".into(), path.to_string_lossy().into_owned()]);
    }
    flags
}

fn row_key(row: &SessionRow) -> String {
    row.2
        .map(|index| format!("live-{index}"))
        .unwrap_or_else(|| {
            format!(
                "saved-{}",
                row.1
                    .as_ref()
                    .map(|info| info.path.to_string_lossy())
                    .unwrap_or_default()
            )
        })
}

/// Posição de uma entrada navegável na lista atual.
fn nav_position(entries: &[NavEntry], target: &NavEntry) -> Option<usize> {
    entries.iter().position(|entry| entry == target)
}

/// `[todas, precisa de você, novas, executando]`.
fn filter_counts(signals: &[SessionSignals]) -> [usize; 4] {
    let mut counts = [signals.len(), 0, 0, 0];
    for signal in signals {
        counts[1] += usize::from(signal.needs_input);
        counts[2] += usize::from(signal.unread);
        counts[3] += usize::from(signal.running);
    }
    counts
}

fn select_item<'a, T>(items: &'a mut [T], active: &mut usize, index: usize) -> Option<&'a mut T> {
    let item = items.get_mut(index)?;
    *active = index;
    Some(item)
}
pub struct Workspace {
    conversations: Vec<Conversation>,
    active: usize,
    /// Modo da janela, espelhando o toggle "Desenvolver | Chat".
    mode: crate::preferences::WorkspaceMode,
    /// Índice da última conversa de projeto ativa, para voltar a ela ao sair
    /// do modo chat.
    last_develop: usize,
    /// Índice da última conversa de chat ativa, para voltar a ela ao entrar
    /// no modo chat — mesmo com outras conversas de chat abertas depois dela.
    last_chat: usize,
    catalog: Vec<SessionInfo>,
    /// Sessões salvas de chat, descobertas junto do catálogo mas fora dele:
    /// nunca entram em navegação, contadores ou exclusão de projetos.
    chat_catalog: Vec<SessionInfo>,
    /// Espelho do painel de histórico aberto na conversa ativa, para notar a
    /// transição e redesconrir a lista no momento de abri-la.
    chat_history_open: bool,
    roots: Vec<PathBuf>,
    flags: Vec<String>,
    collapsed: BTreeSet<PathBuf>,
    visible: bool,
    /// Largura do painel de navegação, ajustável pela divisa.
    nav_width: f32,
    /// (x inicial, largura inicial) enquanto a divisa é arrastada.
    resizing_nav: Option<(f32, f32)>,
    /// Navegação por teclado na lista de sessões.
    nav_entries: Vec<NavEntry>,
    nav_index: usize,
    nav_query: String,
    nav_filter: SessionFilter,
    nav_last_project: Option<PathBuf>,
    nav_scroll: ScrollHandle,
    /// Arrasto do polegar da barra da lista de sessões: o deslocamento do
    /// ponteiro dentro do polegar, em px. `None` quando não há arrasto.
    nav_scroll_drag: Option<f32>,
    refreshing: bool,
    /// Reject discovery snapshots started before a trash/restore transaction.
    catalog_generation: u64,
    opening: Option<OpeningSession>,
    error: Option<String>,
    /// Nothing touches Pi or its file until this confirmation is accepted.
    pending_delete: Option<PendingDelete>,
    session_menu: Option<SessionMenu>,
    session_menu_focus: FocusHandle,
    folder_menu: Option<FolderMenu>,
    folder_menu_focus: FocusHandle,
    /// Menu de pasta do botão "Nova" e seus dois focos: o gatilho e a lista.
    new_session_menu: Option<NewSessionMenu>,
    new_session_button_focus: FocusHandle,
    new_session_menu_focus: FocusHandle,
    session_action_focus: BTreeMap<String, FocusHandle>,
    /// Measured once per target, not per render. GPUI may reuse a painted
    /// trigger without rerunning a freshly-created canvas callback; losing the
    /// measurement would place the next popup offscreen.
    session_action_bounds: BTreeMap<String, std::rc::Rc<std::cell::Cell<Bounds<Pixels>>>>,
    /// Troca de pasta aguardando confirmação (#322): conversa e pasta novas.
    pending_folder_switch: Option<(EntityId, PathBuf)>,
    closing: BTreeMap<EntityId, ClosingConversation>,
    undo_focus: FocusHandle,
    delete_focus_pending: Option<FocusHandle>,
    /// Exclusões em andamento, para não mover o mesmo arquivo duas vezes.
    deleting: BTreeSet<PathBuf>,
    /// Última sessão excluída, enquanto o "Desfazer" está disponível.
    undo_delete: Option<DeletedSession>,
    /// Restauração em andamento; mantém o "Desfazer" visível até o resultado.
    restoring: Option<u64>,
    undo_seq: u64,
    sessions_notice: Option<String>,
    deleting_folder: Option<PathBuf>,
    confirm_close: bool,
    close_target: Option<EntityId>,
    pending: Option<(OpeningSession, PiClient)>,
    /// Canal do servidor de controle local (#176), drenado em `start`;
    /// `None` quando outro processo já é dono do socket ou ele não existe
    /// neste sistema — a janela abre normal de qualquer forma.
    control_rx: Option<crate::control::ControlReceiver>,
    /// Pedido `settings_open` do controle esperando o render, que tem a janela.
    pending_control_settings: Option<(
        crate::settings::Section,
        async_channel::Sender<Result<serde_json::Value, String>>,
    )>,
    /// Lote de `sessions_create` do controle em andamento (#176): os itens
    /// abrem em série e a resposta sai quando o último termina.
    control_batch: Option<ControlBatch>,
    /// Conversas cujo processo do Pi está sendo reiniciado por "Reabrir esta
    /// conversa"; impede duas reinicializações para a mesma sessão.
    reopening: BTreeSet<EntityId>,
    confirm_focus: FocusHandle,
    /// Campo de busca da navegação.
    query: Entity<Editor>,
    /// A lupa do cabeçalho abre o campo no lugar dos botões; `Esc` fecha.
    nav_search_open: bool,
    filter: SessionFilter,
    nav_hovered: bool,
    row_order: Vec<String>,
    /// Última ordem desenhada dos grupos de projeto, para congelar a lista.
    project_order: Vec<PathBuf>,
    nav_anchors: BTreeMap<String, ScrollAnchor>,
    /// Se o usuário já decidiu mostrar/ocultar a navegação nesta janela.
    nav_user_choice: bool,
    /// O que está sob o mouse na faixa recolhida, para o chip de título.
    preferences: crate::preferences::Preferences,
    notifications: NotificationQueue,
    notification_focus: BTreeMap<String, (FocusHandle, FocusHandle)>,
    /// Last version reported by the selected Pi, if it answered `--version`.
    pi_installed: Option<String>,
    /// Last version published in the npm registry, if a check succeeded.
    pi_latest: Option<String>,
    pi_checking: bool,
    /// Manual result shown in Sobre / Pi; automatic failures stay in the log.
    pi_notice: Option<String>,
    /// Invalidates completion monitors from older installer launches.
    pi_install_generation: u64,
    /// Atualização `.deb` assistida em andamento ou último resultado (#230).
    deb_update: Option<DebUpdate>,
    /// Atualização portátil em andamento ou último resultado (#210).
    portable_update: Option<PortableUpdate>,
    /// Aviso da linha de comando (pasta inexistente), mostrado no rail.
    notice: Option<String>,
    settings: Option<Entity<crate::settings::Settings>>,
    /// Última lista de modelos enviada às configurações abertas.
    settings_models: Vec<(String, String)>,
    content_search: search::SearchState,
}

impl Workspace {
    /// App-wide producer entry point. The id is stable across launches.
    #[allow(dead_code)] // Concrete product producers are deliberately out of scope.
    pub fn enqueue_notification(&mut self, notification: Notification, cx: &mut Context<Self>) {
        if self
            .preferences
            .dismissed_notifications
            .contains(&notification.id)
        {
            return;
        }
        let id = notification.id.clone();
        if self
            .notifications
            .push(notification, &self.preferences.dismissed_notifications)
        {
            self.notification_focus.entry(id).or_insert_with(|| {
                (
                    cx.focus_handle().tab_stop(true),
                    cx.focus_handle().tab_stop(true),
                )
            });
            cx.notify();
        }
    }

    fn dismiss_notification(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.notifications.dismiss(id) {
            self.notification_focus.remove(id);
            self.preferences
                .dismissed_notifications
                .insert(id.to_string());
            crate::preferences::save(self.preferences.clone());
            cx.notify();
        }
    }

    fn poll_test_notifications(&mut self, path: &std::path::Path, cx: &mut Context<Self>) {
        let Ok(bytes) = std::fs::read(path) else {
            return;
        };
        let Ok(items) = serde_json::from_slice::<Vec<TestNotification>>(&bytes) else {
            return;
        };
        let ids = items
            .iter()
            .map(|item| item.id.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        for item in items {
            self.enqueue_notification(
                Notification {
                    id: item.id,
                    title: item.title,
                    detail: item.detail,
                    action_label: None,
                    action: None,
                    dismiss_label: None,
                },
                cx,
            );
        }
        let ack = path.with_extension("ack");
        if std::fs::read_to_string(&ack).ok().as_deref() != Some(ids.as_str()) {
            let _ = std::fs::write(ack, ids);
        }
    }

    fn pi_status(&self) -> crate::settings::PiStatus {
        crate::settings::PiStatus {
            installed: self.pi_installed.clone(),
            latest: self.pi_latest.clone(),
            last_check: self.preferences.last_pi_update_check,
            checking: self.pi_checking,
            notice: self.pi_notice.clone(),
            auto_check: self.preferences.pi_auto_check,
            auto_install: self.preferences.pi_auto_install,
        }
    }

    fn sync_pi_settings(&self, cx: &mut Context<Self>) {
        let Some(settings) = &self.settings else {
            return;
        };
        let status = self.pi_status();
        settings.update(cx, |settings, cx| settings.set_pi_status(status, cx));
    }

    fn enqueue_pi_available(
        &mut self,
        available: crate::pi_update::Available,
        cx: &mut Context<Self>,
    ) {
        self.enqueue_notification(
            Notification {
                id: available.id,
                title: available.title,
                detail: available.detail,
                action_label: Some("Atualizar o Pi".into()),
                action: Some(std::rc::Rc::new(|workspace, _, cx| {
                    workspace.request_pi_update(false, cx)
                })),
                dismiss_label: None,
            },
            cx,
        );
    }

    /// Reserve the daily attempt before going to the network. Failures also
    /// count, so an offline machine does not retry in a loop.
    fn maybe_check_pi_updates(&mut self, cx: &mut Context<Self>) {
        if !crate::pi_update::check_due(
            self.preferences.last_pi_update_check,
            crate::pi_update::now_unix(),
            self.preferences.pi_auto_check,
        ) {
            return;
        }
        self.check_pi_updates(true, cx);
    }

    /// Daily Dish release check: at most one attempt per day, notification
    /// only. Separately gated from the Pi update check above.
    fn maybe_check_dish_update(&mut self, cx: &mut Context<Self>) {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|time| time.as_secs() as i64)
            .unwrap_or_default();
        if let Some(check) = crate::update::Check::automatic(&mut self.preferences, now) {
            crate::preferences::save(self.preferences.clone());
            cx.spawn(async move |this, cx| {
                let outcome = cx
                    .background_executor()
                    .spawn(async move { check.run() })
                    .await;
                if let Some(outcome) = outcome {
                    let _ = this.update(cx, |workspace, cx| {
                        workspace.preferences.last_update_etag = outcome.etag;
                        crate::preferences::save(workspace.preferences.clone());
                        if let Some(available) = outcome.notification {
                            workspace.enqueue_notification(available.notification(), cx);
                        }
                    });
                }
            })
            .detach();
        }
    }

    /// Inicia o fluxo assistido do `.deb` (#230) a partir da notificação. Baixa,
    /// confere o checksum do canal e só então eleva via polkit; a senha é do
    /// sistema e nunca passa pelo Dish.
    pub fn start_deb_update(
        &mut self,
        release: crate::update::DebRelease,
        cx: &mut Context<Self>,
    ) {
        use crate::update::assisted::{self, FlowState};

        if !cfg!(target_os = "linux") {
            crate::logging::warn(format_args!(
                "Dish: assisted deb update is Linux-only"
            ));
            return;
        }
        if self
            .deb_update
            .as_ref()
            .is_some_and(|flow| !flow.state.terminal())
        {
            self.deb_toast("A atualização do Dish já está em andamento.", cx);
            return;
        }

        let version = release.version.clone();
        self.clear_deb_notifications(&version);
        self.deb_update = Some(DebUpdate {
            release: release.clone(),
            state: FlowState::Downloading,
        });
        self.set_deb_state(FlowState::Downloading, cx);
        crate::logging::warn(format_args!("Dish: assisted deb update started"));

        cx.spawn(async move |this, cx| {
            let download_release = release.clone();
            let staged = cx
                .background_executor()
                .spawn(async move { assisted::download(&download_release) })
                .await;
            let staged = match staged {
                Ok(staged) => staged,
                Err(_) => {
                    let _ = this.update(cx, |workspace, cx| {
                        workspace.finish_deb_failure(
                            &release,
                            FlowState::Failed {
                                message: "Não foi possível baixar a atualização. Nada foi instalado."
                                    .into(),
                            },
                            cx,
                        )
                    });
                    return;
                }
            };

            if this
                .update(cx, |workspace, cx| {
                    workspace.set_deb_state(FlowState::Verifying, cx)
                })
                .is_err()
            {
                return;
            }
            let verify_release = release.clone();
            let (staged, verified) = cx
                .background_executor()
                .spawn(async move {
                    let verified = staged.verify(&verify_release);
                    (staged, verified)
                })
                .await;
            if verified.is_err() {
                let _ = this.update(cx, |workspace, cx| {
                    workspace.finish_deb_failure(
                        &release,
                        FlowState::Failed {
                            message: "O pacote baixado não confere com o checksum assinado. Nada foi instalado."
                                .into(),
                        },
                        cx,
                    )
                });
                return;
            }

            let elevation = cx
                .background_executor()
                .spawn(async move { assisted::elevation() })
                .await;
            let elevation = match elevation {
                Ok(elevation) => elevation,
                Err(error) => {
                    let message = error.message().to_owned();
                    let _ = this.update(cx, |workspace, cx| {
                        workspace.finish_deb_failure(
                            &release,
                            FlowState::Failed { message },
                            cx,
                        )
                    });
                    return;
                }
            };

            if this
                .update(cx, |workspace, cx| {
                    workspace.set_deb_state(FlowState::AwaitingPolkit, cx)
                })
                .is_err()
            {
                return;
            }
            // O pkexec abre a caixa do polkit e só então executa o apt. Não há
            // sinal portátil de "autorizou": `Installing` começa quando o
            // pkexec é lançado; o cancelamento continua vindo do código 126.
            if this
                .update(cx, |workspace, cx| {
                    workspace.set_deb_state(FlowState::Installing, cx)
                })
                .is_err()
            {
                return;
            }
            let (staged, outcome) = cx
                .background_executor()
                .spawn(async move {
                    let outcome = assisted::run_install(&elevation, &staged);
                    (staged, outcome)
                })
                .await;

            match outcome {
                assisted::InstallOutcome::Installed => {
                    let confirmed = cx
                        .background_executor()
                        .spawn(async move { assisted::installed_version() })
                        .await;
                    let expected = release.version.clone();
                    if confirmed
                        .as_deref()
                        .is_some_and(|installed| installed != expected)
                    {
                        let found = confirmed.unwrap_or_default();
                        let _ = this.update(cx, |workspace, cx| {
                            workspace.finish_deb_failure(
                                &release,
                                FlowState::Failed {
                                    message: format!(
                                        "A instalação terminou, mas o sistema reporta a versão {found}. Verifique o pacote manualmente."
                                    ),
                                },
                                cx,
                            )
                        });
                    } else {
                        let confirmed = confirmed.is_some();
                        let _ = this.update(cx, |workspace, cx| {
                            workspace.finish_deb_ready(&release, confirmed, cx)
                        });
                    }
                }
                assisted::InstallOutcome::Cancelled => {
                    let _ = this.update(cx, |workspace, cx| {
                        workspace.finish_deb_failure(&release, FlowState::Cancelled, cx)
                    });
                }
                assisted::InstallOutcome::AuthorizationUnavailable => {
                    let _ = this.update(cx, |workspace, cx| {
                        workspace.finish_deb_failure(
                            &release,
                            FlowState::Failed {
                                message: "Não foi possível pedir autorização ao sistema (polkit indisponível ou recusada). Nada foi instalado."
                                    .into(),
                            },
                            cx,
                        )
                    });
                }
                assisted::InstallOutcome::Failed => {
                    let _ = this.update(cx, |workspace, cx| {
                        workspace.finish_deb_failure(
                            &release,
                            FlowState::Failed {
                                message: "A instalação do pacote não foi concluída. Verifique o sistema ou baixe o .deb manualmente."
                                    .into(),
                            },
                            cx,
                        )
                    });
                }
            }
            // Limpa o temporário em qualquer resultado (o Drop também cobre a
            // janela fechada no meio do fluxo).
            drop(staged);
        })
        .detach();
    }

    /// Instala a atualização portátil, de AppImage ou do instalador do
    /// Windows a partir da notificação (#210, #231). Todo o pipeline roda
    /// fora da thread da UI; o progresso volta por canal. Se as condições
    /// não valerem, nada é alterado e a notificação explica.
    pub fn start_portable_update(
        &mut self,
        release: crate::update::PortableRelease,
        cx: &mut Context<Self>,
    ) {
        use crate::update::install;

        if !install::update_supported_for(&release) {
            self.show_update_message(
                "A atualização automática deste formato não está disponível neste sistema.",
                cx,
            );
            return;
        }
        if self
            .portable_update
            .as_ref()
            .is_some_and(|flow| !flow.status.terminal())
        {
            self.show_update_message("A atualização do Dish já está em andamento.", cx);
            return;
        }

        let version = release.version.clone();
        self.clear_portable_notifications(&version);
        self.portable_update = Some(PortableUpdate {
            release: release.clone(),
            status: install::Status::Checking,
        });
        self.set_portable_status(install::Status::Checking, cx);
        crate::logging::warn(format_args!("Dish: portable update started"));

        let (sender, receiver) = async_channel::unbounded();
        let current = crate::version::release_version().to_owned();
        cx.background_executor()
            .spawn(async move {
                let progress_sender = sender.clone();
                let result = install::apply_current(&release, &current, &mut |step| {
                    let _ = progress_sender.send_blocking(PortableEvent::Step(step));
                });
                let _ = sender.send_blocking(PortableEvent::Done(result));
            })
            .detach();

        cx.spawn(async move |this, cx| {
            while let Ok(event) = receiver.recv().await {
                match event {
                    PortableEvent::Step(step) => {
                        let _ = this.update(cx, |workspace, cx| {
                            workspace.set_portable_status(step.into(), cx)
                        });
                    }
                    PortableEvent::Done(result) => {
                        let _ = this.update(cx, |workspace, cx| {
                            workspace.finish_portable_update(result, cx)
                        });
                        break;
                    }
                }
            }
        })
        .detach();
    }

    fn set_portable_status(
        &mut self,
        status: crate::update::install::Status,
        cx: &mut Context<Self>,
    ) {
        let Some(flow) = self.portable_update.as_mut() else {
            return;
        };
        flow.status = status.clone();
        let version = flow.release.version.clone();
        let key = status.key();
        let message = status.message();
        crate::ui::test_probe::record(
            format!("update-portable-{key}"),
            serde_json::json!({
                "state": key,
                "version": version,
                "message": message,
            }),
        );
        if !status.terminal() {
            self.dismiss_notification_id(&format!("update-portable-progress-{version}"));
            self.enqueue_notification(
                Notification {
                    id: format!("update-portable-progress-{version}"),
                    title: format!("Atualizando Dish para {version}"),
                    detail: message,
                    action_label: None,
                    action: None,
                    dismiss_label: None,
                },
                cx,
            );
        }
        cx.notify();
    }

    fn finish_portable_update(
        &mut self,
        result: std::result::Result<
            crate::update::install::Installed,
            crate::update::install::Failure,
        >,
        cx: &mut Context<Self>,
    ) {
        let Some(release) = self
            .portable_update
            .as_ref()
            .map(|flow| flow.release.clone())
        else {
            return;
        };
        self.dismiss_notification_id(&format!(
            "update-portable-progress-{}",
            release.version
        ));
        match result {
            Ok(installed) => {
                let version = installed.version.clone();
                self.set_portable_status(
                    crate::update::install::Status::Ready {
                        version: version.clone(),
                    },
                    cx,
                );
                self.dismiss_notification_id(&format!("update-{version}"));
                crate::logging::warn(format_args!(
                    "Dish: portable update ready ({version})"
                ));
                let exe = installed.exe.clone();
                self.enqueue_notification(
                    Notification {
                        id: format!("update-portable-ready-{version}"),
                        title: "Atualização pronta".into(),
                        detail: crate::update::install::ready_detail(&version),
                        action_label: Some("Reiniciar agora".into()),
                        action: Some(std::rc::Rc::new(move |workspace, _, cx| {
                            workspace.restart_after_update(exe.clone(), cx)
                        })),
                        dismiss_label: Some("Depois".into()),
                    },
                    cx,
                );
            }
            Err(failure) => {
                let message = failure.message().to_owned();
                self.set_portable_status(
                    crate::update::install::Status::Failed {
                        message: message.clone(),
                    },
                    cx,
                );
                crate::logging::warn(format_args!(
                    "Dish: portable update stopped ({})",
                    failure.key()
                ));
                let url = crate::update::release_url(&release.version);
                self.enqueue_notification(
                    Notification {
                        id: format!("update-portable-failed-{}", release.version),
                        title: "Não foi possível atualizar o Dish".into(),
                        detail: message,
                        action_label: Some("Ver release".into()),
                        action: Some(std::rc::Rc::new(move |_, _, _| {
                            crate::platform::open_url(&url)
                        })),
                        dismiss_label: None,
                    },
                    cx,
                );
            }
        }
    }

    /// Reinício pedido depois da troca. Só acontece sem execução, sem rascunho
    /// e com sessão salva; do contrário a troca fica para o fechamento comum
    /// do Dish e a explicação aparece no toast. No Windows o auxiliar detached
    /// já está esperando este processo sair (instalador NSIS, #231).
    pub fn restart_after_update(&mut self, exe: PathBuf, cx: &mut Context<Self>) {
        if self.blocking_confirmation() {
            self.show_update_message(
                "Conclua a confirmação aberta antes de reiniciar o Dish.",
                cx,
            );
            return;
        }
        if self.conversations.iter().any(|conversation| {
            let state = conversation.state.read(cx);
            state.is_busy()
                || !state.steering_queue.is_empty()
                || !state.follow_up_queue.is_empty()
        }) {
            self.show_update_message(
                "Aguarde a execução e a fila terminarem para reiniciar o Dish. A atualização já está aplicada.",
                cx,
            );
            return;
        }
        let active = &self.conversations[self.active];
        if active.path.is_none() {
            self.show_update_message(
                "Salve a sessão ativa antes de reiniciar o Dish. A atualização já está aplicada.",
                cx,
            );
            return;
        }
        if active.state.read(cx).has_unsent_draft(cx) {
            self.show_update_message(
                "Envie ou apague o rascunho antes de reiniciar o Dish. A atualização já está aplicada.",
                cx,
            );
            return;
        }
        if let Err(failure) = crate::update::install::restart(&exe) {
            self.show_update_message(failure.message(), cx);
            return;
        }
        // Só depois de o auxiliar existir: se ele não iniciar, o Dish e o Pi
        // continuam como estavam. O auxiliar espera o PID e uma pausa curta,
        // então o próximo processo não disputa a sessão com o Pi antigo.
        for conversation in &self.conversations {
            conversation.state.read(cx).client.request_shutdown();
        }
        crate::preferences::save(self.preferences.clone());
        cx.quit();
    }

    fn clear_portable_notifications(&mut self, version: &str) {
        for id in [
            format!("update-{version}"),
            format!("update-portable-progress-{version}"),
            format!("update-portable-ready-{version}"),
            format!("update-portable-failed-{version}"),
        ] {
            self.dismiss_notification_id(&id);
        }
    }

    fn dismiss_notification_id(&mut self, id: &str) {
        self.notifications.dismiss(id);
        self.notification_focus.remove(id);
    }

    fn show_update_message(&mut self, message: &str, cx: &mut Context<Self>) {
        if let Some(conversation) = self.conversations.get(self.active) {
            let state = conversation.state.clone();
            state.update(cx, |state, cx| {
                state.push_toast(message.into(), crate::state::Tone::Warning, cx)
            });
        }
    }

    fn set_deb_state(&mut self, state: crate::update::FlowState, cx: &mut Context<Self>) {
        let Some(flow) = self.deb_update.as_mut() else {
            return;
        };
        flow.state = state;
        let key = flow.state.key();
        let message = flow.state.message();
        let terminal = flow.state.terminal();
        let confirmed = match &flow.state {
            crate::update::FlowState::Ready { confirmed, .. } => Some(*confirmed),
            _ => None,
        };
        let version = flow.release.version.clone();
        crate::ui::test_probe::record(
            format!("update-{key}"),
            serde_json::json!({
                "state": key,
                "version": version,
                "message": message,
                "confirmed": confirmed,
            }),
        );
        if !terminal {
            // A notificação de progresso acompanha os estados sem abrir uma
            // segunda interface: o texto muda no mesmo cartão.
            self.dismiss_deb_progress(&version);
            self.enqueue_notification(
                Notification {
                    id: format!("update-deb-progress-{version}"),
                    title: format!("Atualizando Dish para {version}"),
                    detail: message,
                    action_label: None,
                    action: None,
                    dismiss_label: None,
                },
                cx,
            );
        }
        cx.notify();
    }

    fn clear_deb_notifications(&mut self, version: &str) {
        for id in [
            format!("update-{version}"),
            format!("update-deb-progress-{version}"),
            format!("update-deb-ready-{version}"),
            format!("update-deb-cancelled-{version}"),
            format!("update-deb-failed-{version}"),
        ] {
            self.notifications.dismiss(&id);
            self.notification_focus.remove(&id);
        }
    }

    fn dismiss_deb_progress(&mut self, version: &str) {
        let id = format!("update-deb-progress-{version}");
        self.notifications.dismiss(&id);
        self.notification_focus.remove(&id);
    }

    fn deb_toast(&mut self, message: &str, cx: &mut Context<Self>) {
        if let Some(conversation) = self.conversations.get(self.active) {
            let state = conversation.state.clone();
            state.update(cx, |state, cx| {
                state.push_toast(message.into(), crate::state::Tone::Warning, cx)
            });
        }
    }

    fn finish_deb_failure(
        &mut self,
        release: &crate::update::DebRelease,
        state: crate::update::FlowState,
        cx: &mut Context<Self>,
    ) {
        self.set_deb_state(state.clone(), cx);
        self.dismiss_deb_progress(&release.version);
        crate::logging::warn(format_args!(
            "Dish: assisted deb update stopped ({})",
            state.key()
        ));
        let cancelled = matches!(state, crate::update::FlowState::Cancelled);
        let (id, title) = if cancelled {
            (
                format!("update-deb-cancelled-{}", release.version),
                "Instalação cancelada".to_string(),
            )
        } else {
            (
                format!("update-deb-failed-{}", release.version),
                "Não foi possível atualizar o Dish".to_string(),
            )
        };
        let url = release.url.clone();
        let message = state.message();
        let detail = if message.contains("manualmente") {
            message
        } else {
            format!("{message} Você também pode baixar o .deb manualmente.")
        };
        self.enqueue_notification(
            Notification {
                id,
                title,
                detail,
                action_label: Some("Baixar .deb".into()),
                action: Some(std::rc::Rc::new(move |_, _, _| {
                    crate::platform::open_url(&url)
                })),
                dismiss_label: None,
            },
            cx,
        );
    }

    fn finish_deb_ready(
        &mut self,
        release: &crate::update::DebRelease,
        confirmed: bool,
        cx: &mut Context<Self>,
    ) {
        let version = release.version.clone();
        self.set_deb_state(
            crate::update::FlowState::Ready {
                version: version.clone(),
                confirmed,
            },
            cx,
        );
        self.dismiss_deb_progress(&version);
        crate::logging::warn(format_args!(
            "Dish: assisted deb update installed (confirmed={confirmed})"
        ));
        let detail = if confirmed {
            format!("Dish {version} instalado. Reinicie o Dish para usar a versão nova.")
        } else {
            format!(
                "A instalação de Dish {version} terminou, mas não foi possível confirmar a versão. Reinicie o Dish para usar a versão nova."
            )
        };
        self.enqueue_notification(
            Notification {
                id: format!("update-deb-ready-{version}"),
                title: format!("Dish {version} instalado"),
                detail,
                // O reinício em si pertence ao auto-update (#231); aqui só
                // oferecemos o passo seguinte.
                action_label: None,
                action: None,
                dismiss_label: None,
            },
            cx,
        );
    }

    /// Hook explícito do smoke: lê um `.deb` sintético e inicia o fluxo sem
    /// passar pela notificação. Inerte sem `DISH_TEST_DEB_UPDATE`.
    fn start_test_deb_update(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let Ok(bytes) = std::fs::read(&path) else {
            crate::logging::warn(format_args!("Dish: DISH_TEST_DEB_UPDATE unreadable"));
            return;
        };
        let Ok(update) = serde_json::from_slice::<TestDebUpdate>(&bytes) else {
            crate::logging::warn(format_args!("Dish: DISH_TEST_DEB_UPDATE invalid"));
            return;
        };
        match crate::update::DebRelease::new(
            &update.version,
            &update.name,
            &update.url,
            &update.sha256,
            update.size,
        ) {
            Ok(release) => self.start_deb_update(release, cx),
            Err(_) => crate::logging::warn(format_args!(
                "Dish: DISH_TEST_DEB_UPDATE rejected"
            )),
        }
    }

    fn check_pi_updates(&mut self, automatic: bool, cx: &mut Context<Self>) {
        if self.pi_checking {
            return;
        }
        self.pi_checking = true;
        self.pi_notice = None;
        self.preferences.last_pi_update_check = Some(crate::pi_update::now_unix());
        crate::preferences::save(self.preferences.clone());
        self.sync_pi_settings(cx);
        let program = crate::installation::program();
        cx.spawn(async move |this, cx| {
            let (installed, latest) = cx
                .background_executor()
                .spawn(async move {
                    let installed = crate::pi_update::installed_version(&program);
                    let latest = crate::pi_update::fetch_latest().ok();
                    (installed, latest)
                })
                .await;
            let _ = this.update(cx, |workspace, cx| {
                workspace.pi_checking = false;
                workspace.pi_installed = installed;
                match latest {
                    Some(latest) => {
                        workspace.pi_latest = Some(latest.clone());
                        if let Some(available) = crate::pi_update::available(
                            workspace.pi_installed.as_deref(),
                            &latest,
                        ) {
                            workspace.pi_notice = Some(format!(
                                "Pi {} disponível. A instalação abre o instalador oficial num terminal.",
                                available.version
                            ));
                            if automatic && workspace.preferences.pi_auto_install {
                                workspace.request_pi_update(true, cx);
                            } else {
                                workspace.enqueue_pi_available(available, cx);
                            }
                        } else {
                            workspace.pi_notice = Some(match workspace.pi_installed.as_deref() {
                                Some(installed) if installed == latest => format!(
                                    "Você está na versão mais recente do Pi ({installed})."
                                ),
                                Some(installed) => format!(
                                    "O Pi instalado ({installed}) não é anterior à versão publicada ({latest})."
                                ),
                                None => format!(
                                    "Última versão publicada do Pi: {latest}. Versão instalada desconhecida."
                                ),
                            });
                        }
                    }
                    None => {
                        crate::pi_update::log_check_failed(automatic);
                        if !automatic {
                            workspace.pi_notice = Some(
                                "Não foi possível verificar agora. Tente novamente.".into(),
                            );
                        }
                    }
                }
                workspace.sync_pi_settings(cx);
            });
        })
        .detach();
    }

    fn request_pi_update(&mut self, automatic: bool, cx: &mut Context<Self>) {
        let busy = self
            .conversations
            .iter()
            .any(|conversation| conversation.state.read(cx).is_executing());
        if busy {
            let message = "Aguarde a resposta terminar para atualizar o Pi.";
            crate::logging::warn(format_args!("Dish: Pi installer deferred while streaming"));
            self.pi_notice = Some(message.into());
            if automatic {
                if let Some(available) = crate::pi_update::available(
                    self.pi_installed.as_deref(),
                    self.pi_latest.as_deref().unwrap_or_default(),
                ) {
                    self.enqueue_pi_available(available, cx);
                }
            } else {
                let state = self.conversations[self.active].state.clone();
                state.update(cx, |state, cx| {
                    state.push_toast(message.into(), crate::state::Tone::Warning, cx);
                });
            }
            self.sync_pi_settings(cx);
            return;
        }
        let before = self.pi_installed.clone();
        crate::pi_update::log_install_start(before.as_deref(), automatic);
        match crate::pi_update::launch_installer() {
            Ok(()) => {
                self.pi_notice = Some(
                    "Instalador oficial do Pi aberto no terminal. O Dish avisa quando a versão mudar."
                        .into(),
                );
                if automatic {
                    if let Some(latest) = self.pi_latest.clone() {
                        self.enqueue_notification(Notification {
                            id: format!("pi-update-started-{latest}"),
                            title: format!("Instalando Pi {latest}"),
                            detail: "O instalador oficial foi aberto no terminal. A versão atual será confirmada ao terminar."
                                .into(),
                            action_label: None,
                            action: None,
                            dismiss_label: None,
                        }, cx);
                    }
                } else {
                    let state = self.conversations[self.active].state.clone();
                    state.update(cx, |state, cx| {
                        state.push_toast(
                            "Instalador do Pi aberto no terminal.".into(),
                            crate::state::Tone::Info,
                            cx,
                        );
                    });
                }
                self.sync_pi_settings(cx);
                self.monitor_pi_install(before, cx);
            }
            Err(error) => {
                let message = format!(
                    "Não foi possível abrir o instalador do Pi: {error:#}. Use o instalador oficial do Pi em um terminal."
                );
                crate::logging::warn(format_args!("Dish: Pi installer unavailable: {error:#}"));
                self.pi_notice = Some(message.clone());
                if automatic {
                    self.enqueue_notification(
                        Notification {
                            id: format!(
                                "pi-update-error-{}",
                                self.pi_latest.as_deref().unwrap_or("pi")
                            ),
                            title: "Não foi possível atualizar o Pi".into(),
                            detail: message,
                            action_label: None,
                            action: None,
                            dismiss_label: None,
                        },
                        cx,
                    );
                } else {
                    let state = self.conversations[self.active].state.clone();
                    state.update(cx, |state, cx| {
                        state.push_toast(message, crate::state::Tone::Error, cx);
                    });
                }
                self.sync_pi_settings(cx);
            }
        }
    }

    /// The official installer runs in a visible terminal, so its exit is not
    /// tied to an RPC process. Poll the selected executable and report the
    /// version change instead of claiming success when the terminal opens.
    fn monitor_pi_install(&mut self, before: Option<String>, cx: &mut Context<Self>) {
        self.pi_install_generation = self.pi_install_generation.wrapping_add(1);
        let generation = self.pi_install_generation;
        let program = crate::installation::program();
        cx.spawn(async move |this, cx| {
            let mut baseline = before;
            for _ in 0..60 {
                cx.background_executor()
                    .timer(Duration::from_secs(10))
                    .await;
                let program = program.clone();
                let found = cx
                    .background_executor()
                    .spawn(async move { crate::pi_update::installed_version(&program) })
                    .await;
                let Some(found) = found else {
                    continue;
                };
                if baseline.is_none() {
                    // The version may not have been loaded when the button was
                    // pressed. Keep the first answer as the baseline instead of
                    // reporting a false update after a cancelled installer.
                    baseline = Some(found);
                    continue;
                }
                if Some(found.as_str()) == baseline.as_deref() {
                    continue;
                }
                let previous = baseline.clone();
                let detected = found;
                let _ = this.update(cx, move |workspace, cx| {
                    if workspace.pi_install_generation != generation {
                        return;
                    }
                    crate::pi_update::log_install_result(previous.as_deref(), Some(&detected));
                    workspace.pi_installed = Some(detected.clone());
                    let message = format!(
                        "Pi atualizado: {} → {detected}.",
                        crate::pi_update::display_version(previous.as_deref())
                    );
                    workspace.pi_notice = Some(message.clone());
                    workspace.enqueue_notification(
                        Notification {
                            id: format!("pi-updated-{detected}"),
                            title: format!("Pi atualizado para {detected}"),
                            detail: format!(
                                "Versão anterior: {}. Novas conversas usarão o novo executável.",
                                crate::pi_update::display_version(previous.as_deref())
                            ),
                            action_label: None,
                            action: None,
                            dismiss_label: None,
                        },
                        cx,
                    );
                    workspace.sync_pi_settings(cx);
                });
                return;
            }
            let previous = baseline.clone();
            let _ = this.update(cx, move |workspace, _| {
                if workspace.pi_install_generation != generation {
                    return;
                }
                crate::pi_update::log_install_result(
                    previous.as_deref(),
                    workspace.pi_installed.as_deref(),
                );
            });
        })
        .detach();
    }

    fn notification_cards(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let streaming = self
            .conversations
            .iter()
            .any(|conversation| conversation.state.read(cx).is_executing());
        let visible: Vec<_> = self.notifications.visible(streaming).collect();
        if visible.is_empty() {
            return None;
        }
        let mut stack = div()
            .absolute()
            .top(px(52.))
            .right(px(theme::S4 + 2.))
            .w(px(360.))
            .flex()
            .flex_col()
            .gap(px(6.));
        for notification in visible {
            let id = notification.id.clone();
            let dismiss_label = notification
                .dismiss_label
                .clone()
                .unwrap_or_else(|| "Dispensar".into());
            let Some((action_focus, dismiss_focus)) = self.notification_focus.get(&id) else {
                continue;
            };
            let dismiss_id = id.clone();
            let dismiss_key_id = id.clone();
            let dismiss = div()
                .id(SharedString::from(format!("notification-dismiss-{id}")))
                .test_probe(
                    || format!("notification-dismiss-{id}"),
                    || serde_json::json!({}),
                )
                .track_focus(dismiss_focus)
                .cursor_pointer()
                .px(px(theme::S2))
                .py(px(theme::S1))
                .rounded(theme::r_control())
                .hover(|style| style.bg(theme::hover()))
                .text_size(px(theme::text_sm()))
                .text_color(theme::accent())
                .on_click(cx.listener(move |workspace, _, _, cx| {
                    workspace.dismiss_notification(&dismiss_id, cx)
                }))
                .on_key_down(cx.listener(move |workspace, event: &KeyDownEvent, _, cx| {
                    if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                        workspace.dismiss_notification(&dismiss_key_id, cx);
                        cx.stop_propagation();
                    }
                }))
                .child(SharedString::from(dismiss_label));
            let mut controls = div().flex().flex_row().items_center().gap(px(8.));
            if let Some(label) = notification
                .action_label
                .as_ref()
                .filter(|_| notification.action.is_some())
            {
                let action_id = id.clone();
                let action_key_id = id.clone();
                controls = controls.child(
                    div()
                        .id(SharedString::from(format!("notification-action-{id}")))
                        .test_probe(
                            || format!("notification-action-{id}"),
                            || serde_json::json!({}),
                        )
                        .track_focus(action_focus)
                        .cursor_pointer()
                        .px(px(theme::S2))
                        .py(px(theme::S1))
                        .rounded(theme::r_control())
                        .bg(theme::accent())
                        .text_color(theme::bg())
                        .text_size(px(theme::text_sm()))
                        .on_click(cx.listener(move |workspace, _, window, cx| {
                            if let Some(action) = workspace.notifications.action(&action_id) {
                                action(workspace, window, cx);
                            }
                        }))
                        .on_key_down(cx.listener(
                            move |workspace, event: &KeyDownEvent, window, cx| {
                                if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                                    if let Some(action) =
                                        workspace.notifications.action(&action_key_id)
                                    {
                                        action(workspace, window, cx);
                                    }
                                    cx.stop_propagation();
                                }
                            },
                        ))
                        .child(SharedString::from(label.clone())),
                );
            }
            controls = controls.child(dismiss);
            stack = stack.child(
                div()
                    .id(SharedString::from(format!("notification-{id}")))
                    .test_probe(|| format!("notification-{id}"), || serde_json::json!({}))
                    .p(px(theme::S3))
                    .rounded(theme::r_control())
                    .border_1()
                    .border_color(theme::line_strong())
                    .bg(theme::surface_2())
                    .shadow(theme::shadow_overlay())
                    .flex()
                    .flex_col()
                    .gap(px(theme::S1))
                    .child(
                        div()
                            .truncate()
                            .text_size(px(theme::ui_text()))
                            .text_color(theme::text())
                            .child(SharedString::from(notification.title.clone())),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(px(theme::text_sm()))
                            .text_color(theme::dim())
                            .child(SharedString::from(notification.detail.clone())),
                    )
                    .child(controls),
            );
        }
        Some(stack.into_any_element())
    }

    pub fn new(
        state: Entity<AppState>,
        flags: Vec<String>,
        query: Entity<Editor>,
        notice: Option<String>,
        cx: &mut Context<Self>,
    ) -> Self {
        let preferences = crate::preferences::load();
        if let Some(reduce_motion) = preferences.reduce_motion {
            cx.set_reduce_motion(reduce_motion);
        }
        if let Some(open) = preferences.details_open {
            state.update(cx, |state, _| {
                state.sidebar = open;
                state.inspector_initialized = true;
            });
        }
        if let Some(show) = preferences.show_thinking {
            state.update(cx, |state, _| state.show_thinking = show);
        }
        state.update(cx, |state, _| {
            state.generated_titles = preferences.generated_titles
        });
        state.update(cx, |state, _| {
            state.hidden_models = preferences.hidden_models.clone()
        });
        // Temas do usuário: um arquivo malformado vira aviso, nunca derruba o app.
        let theme_errors = crate::theme::preload();
        if !theme_errors.is_empty() {
            state.update(cx, |state, cx| {
                for error in theme_errors {
                    state.push_toast(error.clone(), crate::state::Tone::Error, cx);
                }
            });
        }
        cx.observe(&query, |_, _, cx| cx.notify()).detach();
        // A conversa inicial sempre nasce com pasta; o `unwrap_or_default`
        // só satisfaz o tipo nos `%` de flags abaixo.
        let cwd = state.read(cx).cwd.clone().unwrap_or_default();
        let mut roots = sessions::roots(&cwd, &flags);
        let initial_path = flags
            .windows(2)
            .find(|pair| pair[0] == "--session")
            .filter(|pair| pair[1].ends_with(".jsonl"))
            .map(|pair| sessions::expand_path(&pair[1], &cwd))
            .or_else(|| {
                flags
                    .iter()
                    .find_map(|flag| flag.strip_prefix("--session="))
                    .filter(|path| path.ends_with(".jsonl"))
                    .map(|path| sessions::expand_path(path, &cwd))
            });
        if let Some(parent) = initial_path.as_ref().and_then(|path| path.parent()) {
            roots.push(parent.to_owned());
        }
        if initial_path.is_some() {
            state.update(cx, |state, _| state.restoring_session = true);
        }
        // A sessão restaurada na abertura do app (a última usada) traz a
        // própria UI guardada, se houver entrada dela; sem entrada, vale o que
        // os globais já aplicaram acima.
        if let Some(path) = initial_path
            .as_ref()
            .map(|path| path.canonicalize().unwrap_or_else(|_| path.clone()))
        {
            let (details_open, show_thinking) = preferences.session_overrides(Some(path.as_path()));
            state.update(cx, |state, _| {
                if let Some(open) = details_open {
                    state.sidebar = open;
                    state.inspector_initialized = true;
                }
                if let Some(show) = show_thinking {
                    state.show_thinking = show;
                }
            });
        }
        let mut launch_flags = sessions::launch_flags(&flags);
        let path_flags = [
            "--session-dir",
            "--extension",
            "-e",
            "--skill",
            "--prompt-template",
            "--theme",
        ];
        for index in 0..launch_flags.len() {
            if path_flags.contains(&launch_flags[index].as_str()) && index + 1 < launch_flags.len()
            {
                let value = &launch_flags[index + 1];
                if value.starts_with('.') || value.starts_with('~') || cwd.join(value).exists() {
                    launch_flags[index + 1] = sessions::expand_path(value, &cwd)
                        .to_string_lossy()
                        .into_owned();
                }
            } else if let Some(value) = launch_flags[index].strip_prefix("--session-dir=") {
                launch_flags[index] = format!(
                    "--session-dir={}",
                    sessions::expand_path(value, &cwd).display()
                );
            }
        }
        let subscription = cx.observe(&state, |_, _, cx| cx.notify());
        let conversation_id = state.entity_id();
        let events = cx.subscribe(&state, move |workspace, _, event, cx| {
            workspace.handle_state_event(conversation_id, event, cx);
        });
        // Servidor de controle local (#176): a primeira janela é dona do
        // socket; se outro processo já for, isto só vira aviso no log.
        let control_rx = match crate::control::start() {
            Ok(receiver) => Some(receiver),
            Err(error) => {
                crate::logging::warn(format_args!(
                    "Dish: servidor de controle local indisponível: {error}"
                ));
                None
            }
        };
        // A conversa inicial decide o modo: um cwd dentro da pasta do chat só
        // acontece quando o app foi aberto nele.
        let initial_chat = crate::chat::is_chat_cwd(&cwd);
        Self {
            conversations: vec![Conversation {
                state,
                path: initial_path.map(|path| path.canonicalize().unwrap_or(path)),
                chat: initial_chat,
                agent_created: false,
                _subscription: subscription,
                _events: events,
                seen_completed_runs: 0,
                unread_completion: false,
            }],
            active: 0,
            mode: if initial_chat {
                crate::preferences::WorkspaceMode::Chat
            } else {
                crate::preferences::WorkspaceMode::Develop
            },
            last_develop: 0,
            last_chat: 0,
            catalog: Vec::new(),
            chat_catalog: Vec::new(),
            chat_history_open: false,
            roots,
            flags: launch_flags,
            collapsed: preferences.collapsed_projects.clone(),
            visible: preferences.navigation_open.unwrap_or(true),
            nav_width: preferences
                .navigation_width
                .unwrap_or(theme::NAV_WIDTH)
                .clamp(200., 420.),
            resizing_nav: None,
            nav_entries: Vec::new(),
            nav_index: 0,
            nav_query: String::new(),
            nav_filter: preferences.session_filter,
            nav_last_project: None,
            nav_scroll: ScrollHandle::new(),
            nav_scroll_drag: None,
            refreshing: false,
            catalog_generation: 0,
            opening: None,
            error: None,
            pending_delete: None,
            session_menu: None,
            session_menu_focus: cx.focus_handle(),
            folder_menu: None,
            folder_menu_focus: cx.focus_handle(),
            new_session_menu: None,
            new_session_button_focus: cx.focus_handle().tab_stop(true),
            new_session_menu_focus: cx.focus_handle(),
            session_action_focus: BTreeMap::new(),
            session_action_bounds: BTreeMap::new(),
            pending_folder_switch: None,
            closing: BTreeMap::new(),
            undo_focus: cx.focus_handle().tab_stop(true),
            delete_focus_pending: None,
            deleting: BTreeSet::new(),
            undo_delete: None,
            restoring: None,
            undo_seq: 0,
            sessions_notice: None,
            deleting_folder: None,
            confirm_close: false,
            close_target: None,
            pending: None,
            control_rx,
            pending_control_settings: None,
            control_batch: None,
            confirm_focus: cx.focus_handle(),
            reopening: BTreeSet::new(),
            query,
            nav_search_open: false,
            filter: preferences.session_filter,
            nav_hovered: false,
            row_order: Vec::new(),
            project_order: Vec::new(),
            nav_anchors: BTreeMap::new(),
            nav_user_choice: preferences.navigation_open.is_some(),
            preferences,
            notifications: NotificationQueue::default(),
            notification_focus: BTreeMap::new(),
            pi_installed: None,
            pi_latest: None,
            pi_checking: false,
            pi_notice: None,
            pi_install_generation: 0,
            deb_update: None,
            portable_update: None,
            notice,
            settings: None,
            settings_models: Vec::new(),
            content_search: search::SearchState::default(),
        }
    }

    pub fn start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Drena o canal do socket de controle já na thread da UI: pedido
        // válido de outra instância (ou do MCP) executa aqui dentro, como
        // qualquer abertura local.
        if let Some(receiver) = self.control_rx.take() {
            cx.spawn(async move |this, cx| {
                while let Ok(command) = receiver.recv().await {
                    if this
                        .update(cx, |workspace, cx| {
                            workspace.handle_control_command(command, cx)
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            })
            .detach();
        }
        let weak = cx.entity().downgrade();
        window.on_window_should_close(cx, move |_window, cx| {
            weak.update(cx, |workspace, cx| {
                if workspace.pending_delete.is_some() {
                    return false;
                }
                workspace.session_menu = None;
                workspace.folder_menu = None;
                workspace.new_session_menu = None;
                if workspace
                    .conversations
                    .iter()
                    .any(|c| c.state.read(cx).is_busy())
                {
                    workspace.confirm_close = true;
                    workspace.close_target = None;
                    cx.notify();
                    false
                } else {
                    true
                }
            })
            .unwrap_or(true)
        });
        self.refresh(cx);
        self.maybe_check_pi_updates(cx);
        if std::env::var_os("DISH_TEST_UI_LOG").is_some() {
            if let Some(path) = std::env::var_os("DISH_TEST_DEB_UPDATE") {
                self.start_test_deb_update(PathBuf::from(path), cx);
            }
        }
        cx.spawn(async move |this, cx| loop {
            cx.background_executor()
                .timer(Duration::from_secs(60 * 60))
                .await;
            if this
                .update(cx, |workspace, cx| workspace.maybe_check_pi_updates(cx))
                .is_err()
            {
                break;
            }
        })
        .detach();
        self.maybe_check_dish_update(cx);
        // Explicit test hook: a JSON array at DISH_TEST_NOTIFY is polled while
        // the app runs, so a smoke can enqueue during an active Pi stream.
        if let Some(path) = std::env::var_os("DISH_TEST_NOTIFY").map(PathBuf::from) {
            self.poll_test_notifications(&path, cx);
            cx.spawn(async move |this, cx| loop {
                cx.background_executor()
                    .timer(Duration::from_millis(100))
                    .await;
                if this
                    .update(cx, |workspace, cx| {
                        workspace.poll_test_notifications(&path, cx)
                    })
                    .is_err()
                {
                    break;
                }
            })
            .detach();
        }
        cx.spawn(async move |this, cx| loop {
            cx.background_executor()
                .timer(Duration::from_secs(15))
                .await;
            if this
                .update(cx, |workspace, cx| workspace.refresh(cx))
                .is_err()
            {
                break;
            }
        })
        .detach();
    }

    fn open_settings(
        &mut self,
        section: crate::settings::Section,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.blocking_confirmation()
            || self.conversations[self.active]
                .state
                .read(cx)
                .modal
                .is_some()
        {
            return;
        }
        self.session_menu = None;
        self.folder_menu = None;
        self.new_session_menu = None;
        if self.settings.is_none() {
            let settings = cx.new(|cx| crate::settings::Settings::new(window, cx));
            cx.observe(&settings, |_, _, cx| cx.notify()).detach();
            cx.subscribe(&settings, |this, _, event, cx| {
                use crate::settings::SettingsEvent;
                match event {
                    SettingsEvent::Preference(name, value) => {
                        if *name == "navigation" { this.visible = *value; this.nav_user_choice = true; }
                        if *name == "pi_auto_check" {
                            this.preferences.pi_auto_check = *value;
                            crate::preferences::save(this.preferences.clone());
                            if *value { this.maybe_check_pi_updates(cx); }
                        }
                        if *name == "pi_auto_install" {
                            this.preferences.pi_auto_install = *value;
                            crate::preferences::save(this.preferences.clone());
                        }
                        if *name == "completion_sound" {
                            this.preferences.completion_sound = *value;
                            crate::preferences::save(this.preferences.clone());
                        }
                        if *name == "completion_notification" {
                            this.preferences.completion_notification = *value;
                            crate::preferences::save(this.preferences.clone());
                        }
                        if matches!(*name, "pi_auto_check" | "pi_auto_install") {
                            this.sync_pi_settings(cx);
                        }
                        if *name == "reduce_motion" {
                            this.preferences.reduce_motion = Some(*value);
                            cx.set_reduce_motion(*value);
                            crate::preferences::save(this.preferences.clone());
                        }
                        for conversation in &this.conversations {
                            conversation.state.update(cx, |state, cx| {
                                match *name {
                                    "details" => { state.sidebar = *value; state.inspector_initialized = true; }
                                    "thinking" => state.show_thinking = *value,
                                    "generated_titles" => state.set_generated_titles(*value, cx),
                                    _ => {}
                                }
                                cx.notify();
                            });
                        }
                        if *name == "details" || *name == "thinking" {
                            // Configurações valem para todas as conversas: além
                            // do estado de cada uma, o padrão global e a entrada
                            // de cada sessão salva são atualizados. O que cada
                            // sessão já guardou do outro campo não é apagado.
                            if *name == "details" {
                                this.preferences.details_open = Some(*value);
                            } else {
                                this.preferences.show_thinking = Some(*value);
                            }
                            for conversation in &this.conversations {
                                if let Some(path) = &conversation.path {
                                    let key = session_ui_path(path);
                                    if *name == "details" {
                                        record_session_ui(
                                            &mut this.preferences,
                                            &key,
                                            Some(*value),
                                            None,
                                        );
                                    } else {
                                        record_session_ui(
                                            &mut this.preferences,
                                            &key,
                                            None,
                                            Some(*value),
                                        );
                                    }
                                }
                            }
                            crate::preferences::save(this.preferences.clone());
                        }
                    }
                    SettingsEvent::CompletionSoundVolume(volume) => {
                        this.preferences.completion_sound_volume = (*volume).min(100);
                        crate::preferences::save(this.preferences.clone());
                    }
                    SettingsEvent::Appearance(mode) => {
                        // Escolher o modo solta o tema fixado: cada aparência
                        // volta ao seu tema padrão.
                        this.preferences.appearance = *mode;
                        this.preferences.theme = None;
                        theme::set_mode(*mode);
                        theme::set_theme(None);
                        crate::preferences::save(this.preferences.clone());
                    }
                    SettingsEvent::TextScale(scale) => {
                        // O tema lê o degrau no próximo quadro: a troca é
                        // imediata em todas as conversas, sem reiniciar.
                        this.preferences.text_scale = *scale;
                        theme::set_text_scale(*scale);
                        crate::preferences::save(this.preferences.clone());
                        for conversation in &this.conversations {
                            conversation.state.update(cx, |_, cx| cx.notify());
                        }
                        cx.notify();
                    }
                    SettingsEvent::Theme(id) => {
                        this.preferences.theme = Some(id.clone());
                        if let Some(chosen) = theme::theme_by_id(id) {
                            // Fixar um tema também fixa a sua aparência, para o
                            // desktop não trocar por baixo.
                            let mode = if chosen.dark {
                                crate::theme::AppearanceMode::Dark
                            } else {
                                crate::theme::AppearanceMode::Light
                            };
                            this.preferences.appearance = mode;
                            theme::set_mode(mode);
                        }
                        theme::set_theme(Some(id.clone()));
                        crate::preferences::save(this.preferences.clone());
                    }
                    SettingsEvent::OpenThemes => {
                        if let Some(directory) = crate::preferences::themes_dir() {
                            if let Err(error) = std::fs::create_dir_all(&directory) {
                                crate::logging::warn(format_args!(
                                    "Dish: cannot create themes directory: {error}"
                                ));
                            }
                            crate::platform::open_directory(&directory);
                        }
                    }
                    SettingsEvent::ModelVisibility(key, visible) => {
                        if *visible {
                            this.preferences.hidden_models.remove(key);
                        } else {
                            this.preferences.hidden_models.insert(key.clone());
                        }
                        crate::preferences::save(this.preferences.clone());
                        let hidden = this.preferences.hidden_models.clone();
                        for conversation in &this.conversations {
                            conversation.state.update(cx, |state, cx| {
                                state.hidden_models = hidden.clone();
                                cx.notify();
                            });
                        }
                    }
                    SettingsEvent::ModelsVisibility(keys, visible) => {
                        for key in keys {
                            if *visible {
                                this.preferences.hidden_models.remove(key);
                            } else {
                                this.preferences.hidden_models.insert(key.clone());
                            }
                        }
                        crate::preferences::save(this.preferences.clone());
                        let hidden = this.preferences.hidden_models.clone();
                        for conversation in &this.conversations {
                            conversation.state.update(cx, |state, cx| {
                                state.hidden_models = hidden.clone();
                                cx.notify();
                            });
                        }
                    }
                    SettingsEvent::ShowAllModels => {
                        this.preferences.hidden_models.clear();
                        crate::preferences::save(this.preferences.clone());
                        for conversation in &this.conversations {
                            conversation.state.update(cx, |state, cx| {
                                state.hidden_models.clear();
                                cx.notify();
                            });
                        }
                    }
                    SettingsEvent::ProvidersChanged { catalog } => {
                        // A credencial mudou no Pi. Cada conversa tem o próprio
                        // processo e o próprio snapshot; reler não toca em
                        // rascunho nem em streaming. Com o catálogo conhecido,
                        // a conversa compara a lista real com o que o adaptador
                        // reporta e avisa se o snapshot do processo ficou velho.
                        for conversation in &this.conversations {
                            conversation.state.update(cx, |state, cx| match catalog {
                                Some(catalog) => state.refresh_catalog_after_provider_change(
                                    catalog.clone(),
                                    cx,
                                ),
                                None => state.refresh_catalog(cx),
                            });
                        }
                    }
                    SettingsEvent::ChoosePi => {
                        let picker = cx.prompt_for_paths(PathPromptOptions {
                            files: true,
                            directories: false,
                            multiple: false,
                            prompt: Some("Escolher executável do Pi".into()),
                        });
                        cx.spawn(async move |this, cx| {
                            let Ok(Ok(Some(paths))) = picker.await else { return; };
                            let Some(path) = paths.first() else { return; };
                            let program = path.to_string_lossy().into_owned();
                            let candidate = program.clone();
                            let result = cx
                                .background_executor()
                                .spawn(async move { crate::installation::validate(&candidate) })
                                .await;
                            let _ = this.update(cx, |workspace, cx| {
                                let (message, tone) = match result {
                                    Ok(version) => {
                                        crate::installation::remember(&program);
                                        // Se a pessoa escolheu o executável na tela de
                                        // provedores, relê o catálogo com o novo caminho.
                                        if let Some(settings) = workspace.settings.clone() {
                                            if settings.read(cx).open {
                                                settings.update(cx, |settings, cx| settings.refresh_providers(cx));
                                            }
                                        }
                                        (format!("Pi {version} salvo. Novas conversas usarão esse executável."), crate::state::Tone::Success)
                                    }
                                    Err(error) => (format!("Esse executável não respondeu como o Pi: {error:#}"), crate::state::Tone::Error),
                                };
                                let state = workspace.conversations[workspace.active].state.clone();
                                state.update(cx, |state, cx| state.push_toast(message, tone, cx));
                            });
                        })
                        .detach();
                    }
                    SettingsEvent::OpenPiSetup => {
                        // A tela de configurações não pode ficar por cima do
                        // assistente; o workspace continua vivo por trás dele.
                        if let Some(settings) = &this.settings {
                            settings.update(cx, |settings, cx| settings.suspend(cx));
                        }
                        cx.emit(WorkspaceEvent::ReopenSetup);
                    }
                    SettingsEvent::RequestPiCheck => this.check_pi_updates(false, cx),
                    SettingsEvent::RequestPiUpdate => this.request_pi_update(false, cx),
                    SettingsEvent::DeleteFolderSessions(cwd) => this.delete_folder_sessions(cwd.clone(), cx),
                    SettingsEvent::UndoFolderDelete => this.undo_delete(cx),
                    SettingsEvent::Navigation(choice) => {
                        this.preferences.session_order = choice.session_order;
                        this.preferences.session_layout = choice.session_layout;
                        this.preferences.project_order = choice.project_order;
                        crate::preferences::save(this.preferences.clone());
                        cx.notify();
                    }
                    SettingsEvent::Closed => this.refresh(cx),
                }
                cx.notify();
            }).detach();
            self.settings = Some(settings);
        }
        let state = self.conversations[self.active].state.read(cx);
        let pi = self.pi_status();
        let view = crate::settings::SettingsView {
            options: [
                state.sidebar,
                self.visible,
                state.show_thinking,
                state.generated_titles,
                self.preferences.completion_sound,
                self.preferences.completion_notification,
            ],
            completion_sound_volume: self.preferences.completion_sound_volume,
            appearance: self.preferences.appearance,
            text_scale: self.preferences.text_scale,
            navigation_choice: crate::preferences::NavigationChoice {
                session_order: self.preferences.session_order,
                session_layout: self.preferences.session_layout,
                project_order: self.preferences.project_order,
            },
            theme: self.preferences.theme.clone(),
            models: state
                .models
                .iter()
                .map(|model| (model.provider.clone(), model.id.clone()))
                .collect(),
            hidden: self.preferences.hidden_models.clone(),
            diagnostic_state: self.conversations[self.active].state.downgrade(),
            pi,
            sessions: Default::default(),
        };
        self.conversations[self.active]
            .state
            .update(cx, |state, _| {
                state.visible = false;
                state.model_menu = false;
                state.model_search_focus_pending = false;
                state.effort_menu = false;
            });
        self.settings
            .as_ref()
            .unwrap()
            .update(cx, |settings, cx| settings.show(section, view, window, cx));
        self.sync_settings_sessions(cx);
        self.settings_models = self
            .settings
            .as_ref()
            .map(|settings| settings.read(cx).visible_models())
            .unwrap_or_default();
        cx.notify();
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.refreshing {
            return;
        }
        self.refreshing = true;
        let roots = self.roots.clone();
        let mut previous = self.catalog.clone();
        previous.extend(self.chat_catalog.iter().cloned());
        let generation = self.catalog_generation;
        cx.spawn(async move |this, cx| {
            let catalog = cx
                .background_executor()
                .spawn(async move { sessions::discover_cached(&roots, &previous) })
                .await;
            let _ = this.update(cx, |workspace, cx| {
                workspace.refreshing = false;
                let Some(catalog) = catalog_snapshot(
                    catalog,
                    generation,
                    workspace.catalog_generation,
                    &workspace.deleting,
                ) else {
                    workspace.refresh(cx);
                    return;
                };
                // Sessões de chat não entram na lista de projetos, nem na
                // busca de pastas do menu "Nova": vão para o catálogo próprio
                // que alimenta o histórico do modo chat.
                let (catalog, chat_catalog) = match crate::chat::canonical_root() {
                    Some(root) => crate::chat::split_sessions(catalog, &root),
                    None => (catalog, Vec::new()),
                };
                workspace.catalog = catalog;
                workspace.chat_catalog = chat_catalog;
                workspace.sync_settings_sessions(cx);
                // Refresh navigation only. The open content search keeps its
                // query snapshot until edited, reopened or moved to a new scope.
                cx.notify();
            });
        })
        .detach();
    }

    fn select(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.session_menu = None;
        self.folder_menu = None;
        self.new_session_menu = None;
        let Some(conversation) = select_item(&mut self.conversations, &mut self.active, index)
        else {
            return;
        };
        if conversation.chat {
            self.last_chat = self.active;
        } else {
            self.last_develop = self.active;
        }
        conversation.unread_completion = false;
        conversation.seen_completed_runs = conversation.state.read(cx).completed_content_runs;
        if let Some(path) = &conversation.path {
            if self.preferences.unread_sessions.remove(path).is_some() {
                crate::preferences::save(self.preferences.clone());
            }
        }
        let state = conversation.state.clone();
        let focus = {
            let state = state.read(cx);
            if state.modal.as_ref().is_some_and(|modal| modal.wants_input) {
                state.modal_editor.read(cx).focus_handle.clone()
            } else if state.model_menu {
                state.model_search.read(cx).focus_handle.clone()
            } else {
                state.editor.read(cx).focus_handle.clone()
            }
        };
        state.update(cx, |state, cx| state.refresh_git(cx));
        focus.focus(window, cx);
        if let Some(position) = nav_position(&self.nav_entries, &NavEntry::Open(index)) {
            self.nav_index = position;
        }
        cx.notify();
    }

    /// Mantém o destaque de teclado na linha que o mouse acabou de abrir.
    fn focus_nav(&mut self, live: Option<usize>, path: Option<PathBuf>) {
        let entry = match (live, path) {
            (Some(index), _) => NavEntry::Open(index),
            (None, Some(path)) => NavEntry::Saved(path),
            (None, None) => return,
        };
        if let Some(position) = nav_position(&self.nav_entries, &entry) {
            self.nav_index = position;
        }
    }

    /// Contagens por filtro sobre todas as sessões (abertas e salvas), não só
    /// as visíveis no filtro atual.
    fn session_counts(&self, cx: &App) -> [usize; 4] {
        let mut signals = Vec::new();
        for conversation in self
            .conversations
            .iter()
            .filter(|conversation| !conversation.chat)
        {
            signals.push(SessionSignals::from_state(
                conversation.state.read(cx),
                conversation.unread_completion,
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
            signals.push(SessionSignals {
                saved: true,
                unread: self.preferences.unread_sessions.contains_key(&info.path),
                ..Default::default()
            });
        }
        filter_counts(&signals)
    }

    fn open(&mut self, info: SessionInfo, window: &mut Window, cx: &mut Context<Self>) {
        // A exclusão em background ainda não removeu o arquivo do catálogo.
        // Não inicie o Pi com uma sessão que está sendo movida para a lixeira.
        if self.deleting.contains(&info.path) {
            return;
        }
        if self.path_is_closing(&info.path) {
            self.error = Some(
                "Pi ainda está encerrando. Aguarde antes de reabrir ou excluir o arquivo.".into(),
            );
            cx.notify();
            return;
        }
        if let Some(index) = self
            .conversations
            .iter()
            .position(|c| c.path.as_ref() == Some(&info.path))
        {
            self.select(index, window, cx);
            return;
        }
        if self.conversations[0].state.read(cx).loading {
            self.error =
                Some("Aguarde a sessão inicial carregar antes de abrir uma sessão salva.".into());
            cx.notify();
            return;
        }
        if self.opening.is_some() || self.pending.is_some() {
            return;
        }
        if !info.cwd.is_dir() {
            self.error = Some(format!(
                "A pasta do projeto não existe mais: {}",
                info.cwd.display()
            ));
            cx.notify();
            return;
        }
        self.spawn_conversation(
            info.cwd,
            Some(info.path),
            Some(info.title),
            None,
            false,
            cx,
        );
    }

    /// Caminho único do prato (barra de título, fallback do painel e
    /// `ctrl+shift+b`): alterna a gaveta sem inventar estado local.
    fn toggle_sessions_panel(&mut self, cx: &mut Context<Self>) {
        // No modo chat não há projetos para navegar: a gaveta fica fora do
        // caminho em vez de abrir uma lista vazia.
        if self.mode == crate::preferences::WorkspaceMode::Chat {
            return;
        }
        if self.blocking_confirmation()
            || self
                .settings
                .as_ref()
                .is_some_and(|settings| settings.read(cx).open)
        {
            return;
        }
        self.session_menu = None;
        self.folder_menu = None;
        self.visible = !self.visible;
        if !self.visible {
            self.nav_search_open = false;
        }
        self.nav_user_choice = true;
        cx.notify();
    }

    /// Grava o modo escolhido. Persistir é o último passo: uma troca que
    /// falhou não vira escolha salva em `state.json`.
    fn commit_mode(&mut self, mode: crate::preferences::WorkspaceMode) {
        self.mode = mode;
        if self.preferences.workspace_mode == mode {
            return;
        }
        self.preferences.workspace_mode = mode;
        crate::preferences::save(self.preferences.clone());
    }

    /// Toggle "Desenvolver | Chat". Reusa a conversa de chat já aberta (a
    /// ativa por último); sem ela, reabre a última salva conhecida ou abre
    /// uma conversa nova no seu próprio diretório sob a raiz de chat.
    fn set_mode(
        &mut self,
        mode: crate::preferences::WorkspaceMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use crate::preferences::WorkspaceMode;
        if self.mode == mode || self.blocking_confirmation() {
            return;
        }
        if self.opening.is_some() || self.pending.is_some() {
            self.error = Some("Aguarde a sessão atual abrir antes de trocar de modo.".into());
            cx.notify();
            return;
        }
        if !self.conversations[self.active].chat {
            self.last_develop = self.active;
        }
        match mode {
            WorkspaceMode::Chat => {
                // Precedência: a conversa de chat ativa por último, depois a
                // mais recente aberta, depois a última salva conhecida.
                let flags: Vec<bool> = self.conversations.iter().map(|c| c.chat).collect();
                if let Some(index) = crate::chat::preferred_index(&flags, self.last_chat) {
                    self.commit_mode(mode);
                    self.select(index, window, cx);
                    self.refresh(cx);
                    cx.notify();
                    return;
                }
                if let Some(info) = self
                    .preferences
                    .last_chat_session
                    .as_ref()
                    .and_then(|path| {
                        self.chat_catalog.iter().find(|info| &info.path == path).cloned()
                    })
                    .filter(|info| info.cwd.is_dir())
                {
                    self.commit_mode(mode);
                    self.spawn_conversation(
                        info.cwd,
                        Some(info.path),
                        Some(info.title),
                        None,
                        false,
                        cx,
                    );
                    self.refresh(cx);
                    cx.notify();
                    return;
                }
                let Some(dir) = crate::chat::session_dir_for_new_chat() else {
                    self.error = Some("Não foi possível resolver a pasta do modo chat.".into());
                    cx.notify();
                    return;
                };
                if let Err(error) = std::fs::create_dir_all(&dir) {
                    self.error =
                        Some(format!("Não foi possível criar a pasta do modo chat: {error}"));
                    cx.notify();
                    return;
                }
                // Mesma forma canônica das pastas abertas pelo menu de
                // projetos: o cwd da conversa é como o chat se reconhece.
                let dir = dir.canonicalize().unwrap_or(dir);
                self.commit_mode(mode);
                self.spawn_conversation(dir, None, None, None, false, cx);
            }
            WorkspaceMode::Develop => {
                let remembered = self
                    .conversations
                    .get(self.last_develop)
                    .is_some_and(|conversation| !conversation.chat)
                    .then_some(self.last_develop)
                    .or_else(|| {
                        self.conversations
                            .iter()
                            .rposition(|conversation| !conversation.chat)
                    });
                self.commit_mode(mode);
                if let Some(index) = remembered {
                    self.select(index, window, cx);
                } else {
                    let cwd = self
                        .preferences
                        .last_project
                        .clone()
                        .filter(|path| path.is_dir())
                        .unwrap_or_else(|| {
                            std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
                        });
                    self.spawn_conversation(cwd, None, None, None, false, cx);
                }
            }
        }
        cx.notify();
    }

    /// "Nova conversa" do cabeçalho do chat: conversa nova em diretório novo
    /// sob a raiz de chat, sem encerrar app nem as conversas já abertas.
    fn new_chat_conversation(&mut self, cx: &mut Context<Self>) {
        if self.blocking_confirmation() {
            return;
        }
        if self.opening.is_some() || self.pending.is_some() {
            self.error = Some("Aguarde a sessão atual abrir antes de criar outra conversa.".into());
            cx.notify();
            return;
        }
        let Some(dir) = crate::chat::unique_session_dir() else {
            self.error = Some("Não foi possível resolver a pasta do modo chat.".into());
            cx.notify();
            return;
        };
        if let Err(error) = std::fs::create_dir_all(&dir) {
            self.error = Some(format!("Não foi possível criar a pasta do modo chat: {error}"));
            cx.notify();
            return;
        }
        // Mesma forma canônica das pastas abertas pelo menu de projetos: o
        // cwd da conversa é como o chat se reconhece.
        let dir = dir.canonicalize().unwrap_or(dir);
        self.commit_mode(crate::preferences::WorkspaceMode::Chat);
        self.spawn_conversation(dir, None, None, None, false, cx);
        self.refresh(cx);
        cx.notify();
    }

    /// Abre uma conversa do histórico de chat pelo arquivo salvo, reusando a
    /// abertura de sessão salva (`--session`); se ela já está aberta, só
    /// seleciona — dois Pi sobre o mesmo arquivo nunca são a resposta.
    fn open_chat_history(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if self.blocking_confirmation() || self.deleting.contains(&path) || self.path_is_closing(&path) {
            return;
        }
        if let Some(index) = self.conversations.iter().position(|c| c.path.as_ref() == Some(&path)) {
            self.commit_mode(crate::preferences::WorkspaceMode::Chat);
            self.select(index, window, cx);
            cx.notify();
            return;
        }
        let Some(info) = self
            .chat_catalog
            .iter()
            .find(|info| info.path == path)
            .cloned()
            .or_else(|| self.catalog.iter().find(|info| info.path == path).cloned())
        else {
            self.error = Some("Esta conversa de chat não está mais no histórico.".into());
            cx.notify();
            return;
        };
        if !info.cwd.is_dir() {
            self.error = Some(format!("A pasta do chat não existe mais: {}", info.cwd.display()));
            cx.notify();
            return;
        }
        if self.opening.is_some() || self.pending.is_some() {
            self.error = Some("Aguarde a sessão atual abrir antes de abrir outra conversa.".into());
            cx.notify();
            return;
        }
        self.commit_mode(crate::preferences::WorkspaceMode::Chat);
        self.spawn_conversation(
            info.cwd,
            Some(info.path),
            Some(info.title),
            None,
            false,
            cx,
        );
        cx.notify();
    }

    /// Move o destaque na lista de sessões (abertas e salvas).
    fn nav_move(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        if self.nav_entries.is_empty() {
            return;
        }
        let count = self.nav_entries.len();
        self.nav_index = (self.nav_index as isize + delta).rem_euclid(count as isize) as usize;
        if let Some(anchor) = self
            .nav_anchors
            .get(&entry_key(&self.nav_entries[self.nav_index]))
        {
            anchor.scroll_to(window, cx);
        }
        cx.notify();
    }

    /// Abre a sessão destacada na lista de sessões.
    fn nav_accept(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(entry) = self.nav_entries.get(self.nav_index).cloned() else {
            return;
        };
        match entry {
            NavEntry::Open(index) => self.select(index, window, cx),
            NavEntry::Saved(path) => {
                let Some(info) = self.catalog.iter().find(|info| info.path == path).cloned() else {
                    return;
                };
                self.open(info, window, cx);
            }
        }
    }

    /// Cria uma sessão na pasta da linha destacada pela busca. É o caminho de
    /// teclado para "nova sessão aqui" sem trocar a pasta ativa.
    fn nav_new_session(&mut self, cx: &mut Context<Self>) {
        if self.blocking_confirmation() {
            return;
        }
        let Some(entry) = self.nav_entries.get(self.nav_index).cloned() else {
            return;
        };
        let cwd = nav_new_session_cwd(
            &entry,
            |index| {
                self.conversations
                    .get(index)
                    .and_then(|conversation| conversation.state.read(cx).cwd.clone())
            },
            |path| {
                self.catalog
                    .iter()
                    .find(|info| info.path == path)
                    .map(|info| info.cwd.clone())
            },
        );
        let Some(cwd) = cwd else {
            return;
        };
        // A busca ainda está aberta; a sessão nasce e a lista reflete o novo
        // processo. O foco continua no campo para escolher outra pasta.
        self.open_project(cwd, cx);
    }

    /// Recolhe ou expande o projeto da sessão destacada.
    fn nav_toggle_project(&mut self, collapse: bool, cx: &mut Context<Self>) {
        // Em lista única não há pasta para recolher.
        if self.preferences.session_layout == SessionLayout::Flat {
            return;
        }
        if !collapse {
            if let Some(cwd) = &self.nav_last_project {
                if self.collapsed.remove(cwd) {
                    cx.notify();
                    return;
                }
            }
        }
        let cwd = match self.nav_entries.get(self.nav_index) {
            Some(NavEntry::Open(index)) => self
                .conversations
                .get(*index)
                .and_then(|conversation| conversation.state.read(cx).cwd.clone()),
            Some(NavEntry::Saved(path)) => self
                .catalog
                .iter()
                .find(|info| &info.path == path)
                .map(|info| info.cwd.clone()),
            None => self.nav_last_project.clone(),
        };
        let Some(cwd) = cwd else {
            return;
        };
        self.nav_last_project = Some(cwd.clone());
        if collapse {
            self.collapsed.insert(cwd);
        } else {
            self.collapsed.remove(&cwd);
        }
        cx.notify();
    }

    /// Pede uma pasta ao sistema e abre uma conversa nova nela.
    ///
    /// O diálogo é o do GPUI (`prompt_for_paths`), sem dependência nova e sem
    /// mexer no bundle de licenças. A pasta só é usada depois de validada.
    fn choose_project(&mut self, cx: &mut Context<Self>) {
        self.choose_project_with(|workspace, path, cx| workspace.open_project(path, cx), cx);
    }

    /// Diálogo do sistema para o chip de pasta (#322): a pasta escolhida vai
    /// para a conversa dona do chip, não para uma sessão nova.
    fn choose_folder_for_conversation(&mut self, target: EntityId, cx: &mut Context<Self>) {
        self.choose_project_with(
            move |workspace, path, cx| {
                if let Some(index) = workspace
                    .conversations
                    .iter()
                    .position(|c| c.state.entity_id() == target)
                {
                    workspace.assign_folder_to_conversation(index, path, cx);
                }
            },
            cx,
        );
    }

    fn choose_project_with<F>(&mut self, on_pick: F, cx: &mut Context<Self>)
    where
        F: FnOnce(&mut Self, PathBuf, &mut Context<Self>) + 'static,
    {
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Escolher pasta do projeto".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = picker.await else {
                return;
            };
            let Some(path) = paths.first().cloned() else {
                return;
            };
            let _ = this.update(cx, |workspace, cx| on_pick(workspace, path, cx));
        })
        .detach();
    }

    /// Executa um pedido do socket de controle, já na thread da UI.
    fn handle_control_command(
        &mut self,
        command: crate::control::ControlCommand,
        cx: &mut Context<Self>,
    ) {
        match command {
            crate::control::ControlCommand::SessionNew { cwd, prompt, reply } => {
                let result = self.session_new_from_control(cwd, prompt, cx);
                // bounded(1) e ainda vazio: try_send nunca bloqueia a UI.
                let _ = reply.try_send(result);
            }
            crate::control::ControlCommand::SessionsCreate { sessions, reply } => {
                if let Err(message) =
                    self.sessions_create_from_control(sessions, reply.clone(), cx)
                {
                    let _ = reply.try_send(Err(message));
                }
                // No caminho aceito o `reply` original é solto aqui; o lote
                // guarda a cópia dele e só responde quando termina.
            }
            crate::control::ControlCommand::PreferencesSet { name, value, reply } => {
                let result = self.preferences_set_from_control(&name, &value, cx);
                let _ = reply.try_send(result);
            }
            crate::control::ControlCommand::SettingsOpen { section, reply } => {
                let Some(parsed) = crate::settings::Section::from_id(&section) else {
                    let _ = reply.try_send(Err("Seção desconhecida.".to_string()));
                    return;
                };
                let modal_open = self
                    .conversations
                    .get(self.active)
                    .is_some_and(|conversation| conversation.state.read(cx).modal.is_some());
                if self.blocking_confirmation() || modal_open {
                    let _ = reply.try_send(Err(
                        "Não foi possível abrir as Configurações agora: há uma confirmação ou janela aberta."
                            .to_string(),
                    ));
                    return;
                }
                // Abrir exige a janela, que só o render tem: o pedido fica
                // pendente e a resposta sai quando a tela estiver aberta.
                if let Some((_, previous)) = self.pending_control_settings.take() {
                    let _ = previous.try_send(Err("Pedido substituído por outro.".to_string()));
                }
                self.pending_control_settings = Some((parsed, reply));
                cx.notify();
            }
            crate::control::ControlCommand::SessionTrash { path, reply } => {
                match self.session_trash_target(&path, cx) {
                    Ok((target, info)) => {
                        // Foco de volta ao editor da conversa ativa: é para
                        // onde o Esc devolve, e o mesmo mecanismo
                        // `delete_focus_pending` leva ao "Desfazer" quando
                        // o usuário confirma.
                        let Some(return_focus) = self
                            .conversations
                            .get(self.active)
                            .map(|conversation| {
                                conversation.state.read(cx).editor.read(cx).focus_handle.clone()
                            })
                        else {
                            let _ = reply
                                .try_send(Err("A sessão não pode ser excluída agora.".to_string()));
                            return;
                        };
                        crate::logging::warn(format_args!(
                            "Dish: controle session_trash pedido"
                        ));
                        self.pending_delete = Some(PendingDelete {
                            target,
                            info,
                            return_focus,
                            confirm_selected: false,
                            control_reply: Some(reply),
                        });
                        cx.notify();
                    }
                    Err(message) => {
                        let _ = reply.try_send(Err(message));
                    }
                }
            }
        }
    }

    /// Valida um pedido `session_trash` do socket de controle contra o
    /// mesmo estado que o menu de ações usa (mesmo modal, mesma cerca).
    /// Erro aqui responde o cliente e não abre modal nenhum; sessões de
    /// chat não fazem parte desta ferramenta.
    fn session_trash_target(
        &self,
        path: &std::path::Path,
        cx: &mut Context<Self>,
    ) -> Result<(SessionTarget, SessionInfo), String> {
        let modal_open = self
            .conversations
            .get(self.active)
            .is_some_and(|conversation| conversation.state.read(cx).modal.is_some());
        if self.blocking_confirmation() || modal_open {
            return Err(
                "Não foi possível pedir a exclusão agora: há uma confirmação ou janela aberta."
                    .to_string(),
            );
        }
        let target = self
            .conversations
            .iter()
            .find(|conversation| {
                !conversation.chat && conversation.path.as_deref() == Some(path)
            })
            .map(|conversation| SessionTarget::Live(conversation.state.entity_id()))
            .or_else(|| {
                self.catalog
                    .iter()
                    .find(|info| info.path == path)
                    .map(|_| SessionTarget::Saved(path.to_path_buf()))
            });
        let Some(target) = target else {
            return Err(format!(
                "Sessão não encontrada no catálogo do Dish: {}.",
                path.display()
            ));
        };
        if !self.session_action_enabled(&target, 2) {
            let target_path = self.target_path(&target);
            let in_deleting =
                target_path.as_ref().is_some_and(|path| self.deleting.contains(path));
            let closing = target_path
                .as_ref()
                .is_some_and(|path| self.path_is_closing(path));
            let opening = target_path.as_ref().is_some_and(|path| {
                self.opening.as_ref().is_some_and(|o| o.path.as_ref() == Some(path))
            }) || target_path.as_ref().is_some_and(|path| {
                self.pending.as_ref().is_some_and(|(o, _)| o.path.as_ref() == Some(path))
            });
            return Err(if in_deleting {
                "Exclusão em andamento. Aguarde.".to_string()
            } else if closing {
                "Pi está encerrando. Aguarde antes de reabrir ou excluir o arquivo.".to_string()
            } else if matches!(target, SessionTarget::Live(_)) && self.conversations.len() == 1 {
                "Mantenha uma sessão aberta. Crie outra antes de fechar ou excluir esta."
                    .to_string()
            } else if opening {
                "Aguarde a sessão terminar de abrir.".to_string()
            } else {
                "A sessão não pode ser excluída agora.".to_string()
            });
        }
        let Some(info) = self.target_info(&target, cx) else {
            return Err(format!(
                "Sessão não encontrada no catálogo do Dish: {}.",
                path.display()
            ));
        };
        Ok((target, info))
    }

    /// `preferences_set` do controle (#176): os mesmos efeitos e a mesma
    /// persistência dos toggles da tela de Configurações. Nome ou valor
    /// incompatível (o parse já barra os dois) não escreve nada em disco.
    fn preferences_set_from_control(
        &mut self,
        name: &str,
        value: &crate::control::PreferenceValue,
        cx: &mut Context<Self>,
    ) -> Result<serde_json::Value, String> {
        use crate::control::PreferenceValue;
        let bool_value = |name: &str, value: &PreferenceValue| -> Result<bool, String> {
            match value {
                PreferenceValue::Bool(value) => Ok(*value),
                PreferenceValue::Volume(_) => Err(format!("Valor inválido para {name}.")),
            }
        };
        // Caminhos de sessão para o `record_session_ui`, já resolvidos:
        // coletar antes evita emprestar `self` enquanto ele é alterado.
        let session_keys: Vec<std::path::PathBuf> = self
            .conversations
            .iter()
            .filter_map(|conversation| conversation.path.as_deref().map(session_ui_path))
            .collect();
        let applied_value: serde_json::Value = match name {
            "details_open" => {
                let value = bool_value(name, value)?;
                for conversation in &self.conversations {
                    conversation.state.update(cx, |state, cx| {
                        state.sidebar = value;
                        state.inspector_initialized = true;
                        cx.notify();
                    });
                }
                self.preferences.details_open = Some(value);
                for key in &session_keys {
                    record_session_ui(&mut self.preferences, key, Some(value), None);
                }
                crate::preferences::save(self.preferences.clone());
                serde_json::json!(value)
            }
            "navigation_open" => {
                let value = bool_value(name, value)?;
                self.visible = value;
                self.nav_user_choice = true;
                self.preferences.navigation_open = Some(value);
                crate::preferences::save(self.preferences.clone());
                serde_json::json!(value)
            }
            "show_thinking" => {
                let value = bool_value(name, value)?;
                for conversation in &self.conversations {
                    conversation.state.update(cx, |state, cx| {
                        state.show_thinking = value;
                        cx.notify();
                    });
                }
                self.preferences.show_thinking = Some(value);
                for key in &session_keys {
                    record_session_ui(&mut self.preferences, key, None, Some(value));
                }
                crate::preferences::save(self.preferences.clone());
                serde_json::json!(value)
            }
            "generated_titles" => {
                let value = bool_value(name, value)?;
                for conversation in &self.conversations {
                    conversation.state.update(cx, |state, cx| {
                        state.set_generated_titles(value, cx);
                        cx.notify();
                    });
                }
                self.preferences.generated_titles = value;
                crate::preferences::save(self.preferences.clone());
                serde_json::json!(value)
            }
            "completion_sound" => {
                let value = bool_value(name, value)?;
                self.preferences.completion_sound = value;
                crate::preferences::save(self.preferences.clone());
                serde_json::json!(value)
            }
            "completion_notification" => {
                let value = bool_value(name, value)?;
                self.preferences.completion_notification = value;
                crate::preferences::save(self.preferences.clone());
                serde_json::json!(value)
            }
            "completion_sound_volume" => {
                let PreferenceValue::Volume(volume) = value else {
                    return Err(format!("Valor inválido para {name}."));
                };
                let volume = (*volume).min(100);
                self.preferences.completion_sound_volume = volume;
                crate::preferences::save(self.preferences.clone());
                serde_json::json!(volume)
            }
            "reduce_motion" => {
                let value = bool_value(name, value)?;
                self.preferences.reduce_motion = Some(value);
                cx.set_reduce_motion(value);
                crate::preferences::save(self.preferences.clone());
                serde_json::json!(value)
            }
            _ => return Err("Preferência desconhecida.".to_string()),
        };
        if let Some(settings) = &self.settings {
            match value {
                PreferenceValue::Bool(value) => {
                    let value = *value;
                    settings.update(cx, |settings, cx| {
                        settings.apply_bool_preference(name, value, cx)
                    });
                }
                PreferenceValue::Volume(volume) => {
                    let volume = *volume;
                    settings.update(cx, |settings, cx| settings.apply_sound_volume(volume, cx));
                }
            }
        }
        cx.notify();
        Ok(serde_json::json!({"name": name, "value": applied_value, "applied": true}))
    }

    /// `session_new` do controle (#176): valida a pasta, recusa virar fila
    /// de abertura (o `spawn_conversation` atual só aceita uma por vez) e
    /// abre a sessão nova como qualquer abertura local — o prompt opcional
    /// viaja no `OpeningSession` até o `AppState::new` no render.
    fn session_new_from_control(
        &mut self,
        cwd: PathBuf,
        prompt: Option<String>,
        cx: &mut Context<Self>,
    ) -> Result<serde_json::Value, String> {
        let cwd = crate::control::validated_cwd(&cwd)?;
        if self.control_batch.is_some() {
            return Err(
                "Já existe um lote de sessões em andamento; aguarde ele terminar.".to_string(),
            );
        }
        if self.opening.is_some() || self.pending.is_some() {
            return Err(
                "Já existe uma sessão sendo aberta; aguarde ela abrir e tente novamente."
                    .to_string(),
            );
        }
        let prompt = prompt.filter(|prompt| !prompt.is_empty());
        let has_prompt = prompt.is_some();
        self.spawn_conversation(cwd.clone(), None, None, prompt, true, cx);
        Ok(serde_json::json!({"cwd": cwd, "accepted": true, "prompt": has_prompt}))
    }

    /// `sessions_create` do controle (#176): valida todas as pastas antes de
    /// abrir qualquer coisa, enfileira o lote e começa pelo primeiro item.
    /// `Ok(())` significa lote aceito — a resposta só sai em
    /// `advance_control_batch` quando o último item termina (ou falha).
    fn sessions_create_from_control(
        &mut self,
        sessions: Vec<crate::control::SessionNewParams>,
        reply: async_channel::Sender<Result<serde_json::Value, String>>,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let mut prepared = Vec::with_capacity(sessions.len());
        for session in sessions {
            let cwd = crate::control::validated_cwd(std::path::Path::new(&session.cwd))?;
            let prompt = session.prompt.filter(|prompt| !prompt.is_empty());
            prepared.push(PreparedSession { cwd, prompt });
        }
        if self.control_batch.is_some() {
            return Err(
                "Já existe um lote de sessões em andamento; aguarde ele terminar.".to_string(),
            );
        }
        if self.opening.is_some() || self.pending.is_some() {
            return Err(
                "Já existe uma sessão sendo aberta; aguarde ela abrir e tente novamente."
                    .to_string(),
            );
        }
        crate::logging::warn(format_args!("Dish: controle sessions_create pedido"));
        let mut queue: std::collections::VecDeque<PreparedSession> = prepared.into();
        let Some(first) = queue.pop_front() else {
            return Err("Envie de 1 a 4 sessões por pedido.".to_string());
        };
        let cwd = first.cwd.clone();
        let prompt = first.prompt.clone();
        self.control_batch = Some(ControlBatch {
            queue,
            current: Some(first),
            created: Vec::new(),
            failed: Vec::new(),
            reply,
        });
        self.spawn_conversation(cwd, None, None, prompt, true, cx);
        Ok(())
    }

    /// Avança o lote de `sessions_create`: registra o `current` recém-aberto
    /// como criado, inicia o próximo da fila ou, quando a fila acabou, responde
    /// o cliente com `{created, failed, count}` (ou o primeiro erro se nada abriu).
    fn advance_control_batch(&mut self, cx: &mut Context<Self>) {
        let Some(batch) = self.control_batch.as_mut() else {
            return;
        };
        if let Some(current) = batch.current.take() {
            batch.created.push(serde_json::json!({
                "cwd": current.cwd.to_string_lossy().into_owned(),
                "prompt": current.prompt.is_some(),
            }));
        }
        if let Some(next) = batch.queue.pop_front() {
            batch.current = Some(next);
        }
        let next = self
            .control_batch
            .as_ref()
            .and_then(|batch| batch.current.as_ref())
            .map(|current| (current.cwd.clone(), current.prompt.clone()));
        if let Some((cwd, prompt)) = next {
            self.spawn_conversation(cwd, None, None, prompt, true, cx);
            return;
        }
        let Some(batch) = self.control_batch.take() else {
            return;
        };
        let response = if batch.created.is_empty() && !batch.failed.is_empty() {
            Err(batch
                .failed
                .first()
                .and_then(|item| item.get("error"))
                .and_then(serde_json::Value::as_str)
                .unwrap_or("Não foi possível abrir a sessão.")
                .to_string())
        } else {
            Ok(serde_json::json!({
                "created": batch.created,
                "failed": batch.failed,
                "count": batch.created.len(),
            }))
        };
        let _ = batch.reply.try_send(response);
    }

    /// Abre uma conversa nova numa pasta escolhida, validando antes de gastar
    /// um processo do Pi. Pasta inválida vira toast; nunca cai na anterior em
    /// silêncio.
    fn open_project(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let Some(cwd) = self.validated_project(path, cx) else {
            return;
        };
        self.notice = None;
        self.spawn_conversation(cwd, None, None, None, false, cx);
    }

    /// Valida e resolve (canônica) uma pasta escolhida; inválida vira toast
    /// na conversa ativa e `None` para quem chamou.
    fn validated_project(
        &mut self,
        path: PathBuf,
        cx: &mut Context<Self>,
    ) -> Option<PathBuf> {
        if !path.is_dir() {
            self.project_error(&path, "não é uma pasta", cx);
            return None;
        }
        if let Err(error) = std::fs::read_dir(&path) {
            self.project_error(&path, &format!("não foi possível ler ({error})"), cx);
            return None;
        }
        Some(path.canonicalize().unwrap_or(path))
    }

    /// Dá (ou troca) a pasta de uma conversa pelo chip do cabeçalho (#322).
    ///
    /// Sem pasta, o Pi nasce agora, na hora, com o prompt pendente (se
    /// houver). Com pasta e conversa em curso, pede confirmação antes:
    /// trocar reinicia o Pi como sessão **nova** na pasta nova — o arquivo
    /// da conversa anterior fica intacto no catálogo (grupo da pasta velha)
    /// e o rascunho do composer é preservado.
    fn assign_folder_to_conversation(
        &mut self,
        index: usize,
        path: PathBuf,
        cx: &mut Context<Self>,
    ) {
        let Some(cwd) = self.validated_project(path, cx) else {
            return;
        };
        let Some(conversation) = self.conversations.get(index) else {
            return;
        };
        let state = conversation.state.read(cx);
        if state.cwd.as_deref() == Some(cwd.as_path()) {
            return;
        }
        let has_conversation = !state.messages.is_empty()
            || state.session.file.is_some()
            || state.completed_runs > 0
            || state.is_executing();
        let id = conversation.state.entity_id();
        let had_folder = state.cwd.is_some();
        if had_folder && has_conversation {
            self.pending_folder_switch = Some((id, cwd));
            cx.notify();
            return;
        }
        self.perform_folder_assignment(index, cwd, had_folder, cx);
    }

    /// Executa a troca já decidida (sem conversa ou após a confirmação).
    fn perform_folder_assignment(
        &mut self,
        index: usize,
        cwd: PathBuf,
        had_folder: bool,
        cx: &mut Context<Self>,
    ) {
        self.preferences.remember_project(&cwd);
        self.preferences.last_project = Some(cwd.clone());
        crate::preferences::save(self.preferences.clone());
        let state = self.conversations[index].state.clone();
        let pending_prompt = state
            .read(cx)
            .pending_folder_prompt
            .clone();
        let announce = if had_folder {
            format!(
                "Pi reiniciado em {} — sessão nova; a anterior continua salva no histórico.",
                folder_of(&cwd)
            )
        } else {
            format!("Sessão iniciada em {}", folder_of(&cwd))
        };
        self.restart_conversation_in_folder(index, cwd, pending_prompt, announce, cx);
    }

    /// Reinicia o processo do Pi da conversa `index` numa pasta nova, como
    /// sessão nova (sem `--session`), reaproveitando editores e gosto de
    /// exibição — o mesmo desenho de `reopen_conversation`, que mantém a
    /// conversa antiga intacta quando o Pi novo não nasce.
    fn restart_conversation_in_folder(
        &mut self,
        index: usize,
        cwd: PathBuf,
        initial_prompt: Option<String>,
        announce: String,
        cx: &mut Context<Self>,
    ) {
        let Some(conversation) = self.conversations.get(index) else {
            return;
        };
        let id = conversation.state.entity_id();
        if !self.reopening.insert(id) {
            return;
        }
        let old_state = conversation.state.clone();
        let (client, editors, hidden_models, sidebar, inspector_initialized, show_thinking, generated_titles) = {
            let state = old_state.read(cx);
            (
                state.client.clone(),
                crate::state::AppEditors {
                    composer: state.editor.clone(),
                    modal: state.modal_editor.clone(),
                    model_search: state.model_search.clone(),
                    help_search: state.help_search.clone(),
                },
                state.hidden_models.clone(),
                state.sidebar,
                state.inspector_initialized,
                state.show_thinking,
                state.generated_titles,
            )
        };
        let was_folderless = old_state.read(cx).is_folderless();
        if was_folderless {
            editors
                .composer
                .update(cx, |editor, _cx| editor.set_placeholder("Pergunte algo ao agente"));
        }
        let flags = self.flags.clone();
        let config = PiConfig::new(cwd.clone()).with_args(flags);
        client.request_shutdown();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    client.shutdown_and_wait().map_err(|error| {
                        format!("Não foi possível encerrar o Pi anterior: {error}")
                    })?;
                    PiClient::spawn(&config)
                        .map_err(|error| format!("Não foi possível iniciar o Pi: {error:#}"))
                })
                .await;
            let _ = this.update(cx, |workspace, cx| {
                workspace.reopening.remove(&id);
                let Some(index) = workspace
                    .conversations
                    .iter()
                    .position(|conversation| conversation.state.entity_id() == id)
                else {
                    return;
                };
                match result {
                    Err(error) => {
                        workspace.conversations[index].state.update(cx, |state, cx| {
                            state.reopening = false;
                            state.push_toast(error, crate::state::Tone::Error, cx);
                            cx.notify();
                        });
                    }
                    Ok(client) => {
                        let state = cx.new(|cx| {
                            AppState::new(Some(cwd), client, editors, initial_prompt, cx)
                        });
                        state.update(cx, |state, cx| {
                            state.hidden_models = hidden_models;
                            state.sidebar = sidebar;
                            state.inspector_initialized = inspector_initialized;
                            state.show_thinking = show_thinking;
                            state.generated_titles = generated_titles;
                            state.reopening = false;
                            state.composer_focus_pending = true;
                            state.start(cx);
                            state.push_toast(announce, crate::state::Tone::Success, cx);
                        });
                        let subscription = cx.observe(&state, |_, _, cx| cx.notify());
                        let conversation_id = state.entity_id();
                        let events = cx.subscribe(&state, move |workspace, _, event, cx| {
                            workspace.handle_state_event(conversation_id, event, cx);
                        });
                        let conversation = &mut workspace.conversations[index];
                        conversation.state = state;
                        conversation.path = None;
                        conversation.chat = false;
                        conversation._subscription = subscription;
                        conversation._events = events;
                        conversation.seen_completed_runs = 0;
                        conversation.unread_completion = false;
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Sessão-thread sem pasta (#322): composer pronto, Pi dormente. Nasce
    /// na hora (sem processo para esperar), por isso não passa pelo
    /// `spawn_conversation` nem pelo estado `opening`.
    fn spawn_folderless_conversation(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.blocking_confirmation() {
            return;
        }
        let editor = cx.new(|cx| Editor::new("", "Escolha uma pasta para começar…", window, cx));
        let modal_editor = cx.new(|cx| Editor::new("", "Escreva aqui…", window, cx));
        let search = cx.new(|cx| Editor::new("", "Buscar modelos ou provedores…", window, cx));
        let help = cx.new(|cx| Editor::new("", "Buscar atalhos…", window, cx));
        let state = cx.new(|cx| {
            AppState::new(
                None,
                PiClient::dormant(),
                crate::state::AppEditors {
                    composer: editor,
                    modal: modal_editor,
                    model_search: search,
                    help_search: help,
                },
                None,
                cx,
            )
        });
        state.update(cx, |state, cx| {
            state.generated_titles = self.preferences.generated_titles;
            state.hidden_models = self.preferences.hidden_models.clone();
            state.composer_focus_pending = true;
            state.start(cx);
        });
        let subscription = cx.observe(&state, |_, _, cx| cx.notify());
        let conversation_id = state.entity_id();
        let events = cx.subscribe(&state, move |workspace, _, event, cx| {
            workspace.handle_state_event(conversation_id, event, cx);
        });
        self.conversations.push(Conversation {
            state,
            path: None,
            chat: false,
            agent_created: false,
            _subscription: subscription,
            _events: events,
            seen_completed_runs: 0,
            unread_completion: false,
        });
        self.select(self.conversations.len() - 1, window, cx);
    }

    fn project_error(&mut self, path: &std::path::Path, reason: &str, cx: &mut Context<Self>) {
        let message = format!("Não foi possível abrir {}: {reason}.", path.display());
        let state = self.conversations[self.active].state.clone();
        state.update(cx, |state, cx| {
            state.push_toast(message, crate::state::Tone::Error, cx);
        });
    }

    /// Fixa ou desafixa uma sessão no topo do grupo. O pino é só apresentação
    /// do Dish; os arquivos de sessão do Pi não mudam.
    fn toggle_pin(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if !self.preferences.pinned_sessions.remove(&path) {
            self.preferences.pinned_sessions.insert(path);
        }
        crate::preferences::save(self.preferences.clone());
        cx.notify();
    }

    /// Uma conversa ainda sem arquivo salvo não tem identidade para fixar; o
    /// aviso explica quando o pino fica disponível.
    fn explain_unpinned_session(&mut self, cx: &mut Context<Self>) {
        let message =
            "A sessão é salva pelo Pi no primeiro turno; depois disso dá para fixá-la.".to_string();
        let state = self.conversations[self.active].state.clone();
        state.update(cx, |state, cx| {
            state.push_toast(message, crate::state::Tone::Info, cx);
        });
    }

    fn handle_state_event(&mut self, id: EntityId, event: &AppStateEvent, cx: &mut Context<Self>) {
        if matches!(event, AppStateEvent::ReopenConversation) {
            self.reopen_conversation(id, cx);
        }
    }

    /// Reinicia o processo do Pi desta conversa com a mesma sessão.
    ///
    /// O snapshot de modelos é calculado no startup do Pi; quando uma
    /// credencial muda depois disso, `get_available_models` continua velho.
    /// Até o Pi oferecer um comando RPC de reavaliação do catálogo, reabrir é o
    /// único conserto real. O editor (e portanto o rascunho) é reaproveitado:
    /// ele é do Dish, não do processo.
    fn reopen_conversation(&mut self, id: EntityId, cx: &mut Context<Self>) {
        if !self.reopening.insert(id) {
            return;
        }
        let Some(index) = self
            .conversations
            .iter()
            .position(|conversation| conversation.state.entity_id() == id)
        else {
            self.reopening.remove(&id);
            return;
        };
        let state = self.conversations[index].state.clone();
        if let Some(reason) = state.read(cx).reopen_block_reason() {
            self.reopening.remove(&id);
            state.update(cx, |state, cx| {
                state.reopening = false;
                state.push_toast(reason.to_string(), crate::state::Tone::Warning, cx);
                cx.notify();
            });
            return;
        }
        let path = self.conversations[index]
            .path
            .clone()
            .or_else(|| state.read(cx).session.file.as_ref().map(PathBuf::from));
        let Some(path) = path else {
            self.reopening.remove(&id);
            state.update(cx, |state, cx| {
                state.reopening = false;
                state.push_toast(
                    "Esta conversa ainda não tem uma sessão salva para reabrir.".into(),
                    crate::state::Tone::Warning,
                    cx,
                );
                cx.notify();
            });
            return;
        };
        let (
            client,
            cwd,
            editors,
            title,
            title_override,
            hidden_models,
            sidebar,
            inspector_initialized,
            show_thinking,
            generated_titles,
        ) = {
            let state = state.read(cx);
            (
                state.client.clone(),
                // `reopen_block_reason` já recusou a sessão sem pasta acima.
                state.cwd.clone().expect("reabrir exige pasta"),
                crate::state::AppEditors {
                    composer: state.editor.clone(),
                    modal: state.modal_editor.clone(),
                    model_search: state.model_search.clone(),
                    help_search: state.help_search.clone(),
                },
                Some(state.display_title()),
                state.title_override.clone(),
                state.hidden_models.clone(),
                state.sidebar,
                state.inspector_initialized,
                state.show_thinking,
                state.generated_titles,
            )
        };
        let mut flags = self.flags.clone();
        flags.extend(["--session".into(), path.to_string_lossy().into_owned()]);
        let config = PiConfig::new(cwd.clone()).with_args(flags);
        client.request_shutdown();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    client.shutdown_and_wait().map_err(|error| {
                        format!("Não foi possível encerrar o Pi antigo: {error}")
                    })?;
                    PiClient::spawn(&config)
                        .map_err(|error| format!("Não foi possível reabrir a sessão: {error:#}"))
                })
                .await;
            let _ = this.update(cx, |workspace, cx| {
                workspace.reopening.remove(&id);
                let Some(index) = workspace
                    .conversations
                    .iter()
                    .position(|conversation| conversation.state.entity_id() == id)
                else {
                    return;
                };
                match result {
                    Err(error) => {
                        workspace.conversations[index]
                            .state
                            .update(cx, |state, cx| {
                                state.reopening = false;
                                state.push_toast(error, crate::state::Tone::Error, cx);
                                cx.notify();
                            });
                    }
                    Ok(client) => {
                        let state = cx.new(|cx| AppState::new(Some(cwd), client, editors, None, cx));
                        state.update(cx, |state, cx| {
                            state.restoring_session = true;
                            state.initial_title = title;
                            state.title_override = title_override;
                            state.hidden_models = hidden_models;
                            state.sidebar = sidebar;
                            state.inspector_initialized = inspector_initialized;
                            state.show_thinking = show_thinking;
                            state.generated_titles = generated_titles;
                            state.reopening = false;
                            state.composer_focus_pending = true;
                            state.start(cx);
                        });
                        let subscription = cx.observe(&state, |_, _, cx| cx.notify());
                        let conversation_id = state.entity_id();
                        let events = cx.subscribe(&state, move |workspace, _, event, cx| {
                            workspace.handle_state_event(conversation_id, event, cx);
                        });
                        let conversation = &mut workspace.conversations[index];
                        conversation.path = conversation.path.clone().or(Some(path));
                        conversation.state = state;
                        conversation._subscription = subscription;
                        conversation._events = events;
                        conversation.seen_completed_runs = 0;
                        conversation.unread_completion = false;
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn spawn_conversation(
        &mut self,
        cwd: PathBuf,
        path: Option<PathBuf>,
        title: Option<String>,
        prompt: Option<String>,
        agent: bool,
        cx: &mut Context<Self>,
    ) {
        let opening = OpeningSession {
            cwd,
            path,
            title,
            prompt,
            agent,
            fork: None,
        };
        self.spawn_opening(opening, cx);
    }

    fn spawn_fork_conversation(
        &mut self,
        cwd: PathBuf,
        source: PathBuf,
        cx: &mut Context<Self>,
    ) {
        let opening = OpeningSession {
            cwd,
            path: None,
            title: None,
            prompt: None,
            agent: false,
            fork: Some(source),
        };
        self.spawn_opening(opening, cx);
    }

    fn spawn_opening(&mut self, opening: OpeningSession, cx: &mut Context<Self>) {
        if self.opening.is_some() || self.pending.is_some() {
            return;
        }
        let flags = session_spawn_args(
            &self.flags,
            opening.path.as_deref(),
            opening.fork.as_deref(),
        );
        let config = PiConfig::new(opening.cwd.clone()).with_args(flags);
        self.opening = Some(opening.clone());
        self.error = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { PiClient::spawn(&config) })
                .await;
            let _ = this.update(cx, |workspace, cx| {
                workspace.opening = None;
                let cwd = opening.cwd.clone();
                match result {
                    Ok(client) => {
                        // Entity construction needs the window and is deferred to render.
                        workspace.pending = Some((opening, client));
                    }
                    Err(error) => {
                        // Chat sem Pi não é modo chat: volta para Desenvolver
                        // em vez de ficar numa janela sem conversa possível.
                        if workspace.mode == crate::preferences::WorkspaceMode::Chat
                            && crate::chat::is_chat_cwd(&opening.cwd)
                        {
                            workspace.commit_mode(crate::preferences::WorkspaceMode::Develop);
                        }
                        let message = format!("Não foi possível abrir a sessão: {error}");
                        workspace.error = Some(message.clone());
                        if let Some(batch) = workspace.control_batch.as_mut() {
                            batch.failed.push(serde_json::json!({
                                "cwd": cwd.to_string_lossy().into_owned(),
                                "error": message,
                            }));
                            batch.current = None;
                        }
                        if workspace.control_batch.is_some() {
                            workspace.advance_control_batch(cx);
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn blocking_confirmation(&self) -> bool {
        self.confirm_close || self.pending_delete.is_some() || self.pending_folder_switch.is_some()
    }

    fn any_overlay_open(&self, cx: &App) -> bool {
        let settings_open = self
            .settings
            .as_ref()
            .is_some_and(|settings| settings.read(cx).open);
        let active_overlay = self
            .conversations
            .get(self.active)
            .is_some_and(|conversation| conversation.state.read(cx).has_open_menu_or_modal(cx));
        self.blocking_confirmation()
            || settings_open
            || self.session_menu.is_some()
            || self.new_session_menu.is_some()
            || self.folder_menu.is_some()
            || active_overlay
    }

    fn default_return_focus(&self, cx: &App) -> FocusHandle {
        self.conversations[self.active]
            .state
            .read(cx)
            .editor
            .read(cx)
            .focus_handle
            .clone()
    }

    fn target_index(&self, target: &SessionTarget) -> Option<usize> {
        resolve_session_target(
            target,
            self.conversations
                .iter()
                .map(|conversation| (conversation.state.entity_id(), conversation.path.as_deref())),
        )
    }

    fn target_path(&self, target: &SessionTarget) -> Option<PathBuf> {
        match target {
            SessionTarget::Live(_) => self
                .target_index(target)
                .and_then(|index| self.conversations[index].path.clone()),
            SessionTarget::Saved(path) => Some(path.clone()),
        }
    }

    fn target_info(&self, target: &SessionTarget, cx: &App) -> Option<SessionInfo> {
        let path = self.target_path(target)?;
        self.catalog
            .iter()
            .find(|info| info.path == path)
            .cloned()
            .or_else(|| {
                // Pi may have reported a file before the next catalog refresh.
                let index = self.target_index(target)?;
                let state = self.conversations[index].state.read(cx);
                Some(SessionInfo {
                    path,
                    cwd: state.cwd.clone().unwrap_or_default(),
                    title: self.conversation_title(index, cx),
                    named: state.session.name.is_some(),
                    modified: std::time::UNIX_EPOCH,
                    scan: Default::default(),
                })
            })
    }

    fn path_is_closing(&self, path: &std::path::Path) -> bool {
        // A just-created session can close before Pi reports its file. Fence
        // saved-file actions briefly rather than guess which file it owns.
        self.closing
            .values()
            .any(|closing| closing.path.as_deref().is_none_or(|p| p == path))
    }

    fn session_action_enabled(&self, target: &SessionTarget, action: usize) -> bool {
        let path = self.target_path(target);
        if path
            .as_ref()
            .is_some_and(|path| self.deleting.contains(path) || self.path_is_closing(path))
        {
            return false;
        }
        let live = self.target_index(target);
        if matches!(target, SessionTarget::Live(_)) && live.is_none() {
            return false;
        }
        match action {
            0 => true, // Pathless pin explains when Pi will save it.
            1 => live.is_some() && self.conversations.len() > 1,
            2 => path.as_ref().is_some_and(|path| {
                !(live.is_some() && self.conversations.len() == 1)
                    && !self
                        .opening
                        .as_ref()
                        .is_some_and(|o| o.path.as_ref() == Some(path))
                    && !self
                        .pending
                        .as_ref()
                        .is_some_and(|(o, _)| o.path.as_ref() == Some(path))
            }),
            3 => {
                path.as_ref().is_some_and(|path| path.is_file())
                    && self.opening.is_none()
                    && self.pending.is_none()
            }
            _ => false,
        }
    }

    fn dismiss_session_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(menu) = self.session_menu.take() {
            menu.return_focus.focus(window, cx);
            cx.notify();
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn open_session_menu(
        &mut self,
        target: SessionTarget,
        anchor: Point<Pixels>,
        corner: Anchor,
        trigger_bounds: Bounds<Pixels>,
        return_focus: FocusHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.new_session_menu = None;
        self.folder_menu = None;
        self.session_menu = Some(SessionMenu {
            target,
            anchor,
            corner,
            trigger_bounds,
            selected: 0,
            return_focus,
        });
        self.session_menu_focus.focus(window, cx);
        cx.notify();
    }

    fn show_session_menu(
        &mut self,
        target: SessionTarget,
        bounds: Bounds<Pixels>,
        focus: FocusHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.blocking_confirmation() {
            return;
        }
        if self
            .session_menu
            .as_ref()
            .is_some_and(|menu| menu.target == target)
        {
            self.dismiss_session_menu(window, cx);
            return;
        }
        self.open_session_menu(
            target,
            bounds.bottom_right(),
            Anchor::TopRight,
            bounds,
            focus,
            window,
            cx,
        );
    }

    /// Abre o mesmo menu `Ações da sessão` a partir do clique direito numa
    /// linha de sessão, ancorado no cursor.
    fn show_session_context_menu(
        &mut self,
        target: SessionTarget,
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
        self.open_session_menu(
            target,
            position,
            Anchor::TopLeft,
            Bounds::default(),
            return_focus,
            window,
            cx,
        );
    }

    fn session_actions_button(
        &mut self,
        target: SessionTarget,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let key = target.key();
        let focus = self
            .session_action_focus
            .entry(key.clone())
            .or_insert_with(|| cx.focus_handle().tab_stop(true))
            .clone();
        let bounds = self
            .session_action_bounds
            .entry(key.clone())
            .or_default()
            .clone();
        let measured = bounds.clone();
        let keyboard_bounds = bounds.clone();
        let key_target = target.clone();
        let click_focus = focus.clone();
        let key_focus = focus.clone();
        div()
            .id(SharedString::from(format!("session-actions-{key}")))
            .test_probe(
                || format!("session-actions-{key}"),
                || serde_json::json!({}),
            )
            .relative()
            .flex_none()
            .w(px(24.))
            .h(px(theme::S6))
            .rounded(theme::r_control())
            .track_focus(&focus)
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .hover(|style| style.bg(theme::hover()).text_color(theme::text()))
            .focus(|style| style.shadow(theme::focus_ring()))
            .tooltip(|_, cx| {
                cx.new(|_| crate::ui::copy_button::TextTooltip("Ações da sessão".into()))
                    .into()
            })
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(
                cx.listener(move |workspace, event: &ClickEvent, window, cx| {
                    cx.stop_propagation();
                    // Pointer menus follow the click, never a cached layout rect.
                    // Lists scroll and reorder while a run streams, so a stale
                    // measurement can anchor the popup outside the viewport.
                    let anchor = match event {
                        ClickEvent::Mouse(event) => Bounds {
                            origin: event.up.position,
                            size: size(px(0.), px(0.)),
                        },
                        ClickEvent::Touch(event) => Bounds {
                            origin: event.position,
                            size: size(px(0.), px(0.)),
                        },
                        ClickEvent::Keyboard(event) => {
                            let measured = bounds.get();
                            if measured.size.width > px(0.) {
                                measured
                            } else {
                                event.bounds
                            }
                        }
                    };
                    workspace.show_session_menu(
                        target.clone(),
                        anchor,
                        click_focus.clone(),
                        window,
                        cx,
                    );
                }),
            )
            .on_key_down(
                cx.listener(move |workspace, event: &KeyDownEvent, window, cx| {
                    if matches!(event.keystroke.key.as_str(), "enter" | "space" | "down") {
                        workspace.show_session_menu(
                            key_target.clone(),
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
                }),
            )
            .child(
                canvas(
                    move |bounds, _, _| {
                        measured.set(bounds);
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            )
            .child(crate::ui::icons::icon(
                crate::ui::icons::Icon::Dots,
                16.,
                theme::dim(),
            ))
            .into_any_element()
    }

    fn move_session_menu(&mut self, delta: isize, cx: &mut Context<Self>) {
        let Some(menu) = self.session_menu.as_ref() else {
            return;
        };
        let target = menu.target.clone();
        let mut next = menu.selected;
        for _ in 0..4 {
            next = (next as isize + delta).rem_euclid(4) as usize;
            if self.session_action_enabled(&target, next) {
                break;
            }
        }
        if let Some(menu) = self.session_menu.as_mut() {
            menu.selected = next;
        }
        cx.notify();
    }

    fn request_session_close(
        &mut self,
        target: &SessionTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self.target_index(target) else {
            return;
        };
        if self.conversations.len() == 1 {
            self.error =
                Some("Mantenha uma sessão aberta. Crie outra antes de fechar esta.".into());
            cx.notify();
            return;
        }
        if self.conversations[index].state.read(cx).is_busy() {
            self.confirm_close = true;
            self.close_target = Some(self.conversations[index].state.entity_id());
            cx.notify();
        } else {
            self.close_conversation(index, window, cx);
        }
    }

    fn execute_session_action(
        &mut self,
        action: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(menu) = self.session_menu.as_ref() else {
            return;
        };
        if !self.session_action_enabled(&menu.target, action) {
            return;
        }
        let Some(menu) = self.session_menu.take() else {
            return;
        };
        menu.return_focus.focus(window, cx);
        match action {
            0 => {
                if let Some(path) = self.target_path(&menu.target) {
                    self.toggle_pin(path, cx);
                } else {
                    self.explain_unpinned_session(cx);
                }
            }
            1 => self.request_session_close(&menu.target, window, cx),
            2 => {
                if let Some(info) = self.target_info(&menu.target, cx) {
                    self.pending_delete = Some(PendingDelete {
                        target: menu.target,
                        info,
                        return_focus: menu.return_focus,
                        confirm_selected: false,
                        control_reply: None,
                    });
                    self.confirm_focus.focus(window, cx);
                } else {
                    self.error = Some(
                        "A sessão não está mais no catálogo. Arquivo preservado; tente novamente."
                            .into(),
                    );
                }
            }
            3 => {
                let Some(path) = self.target_path(&menu.target) else {
                    self.error = Some(
                        "Não foi possível bifurcar a sessão: o arquivo da sessão não está disponível."
                            .into(),
                    );
                    cx.notify();
                    return;
                };
                let cwd = match &menu.target {
                    SessionTarget::Live(_) => self
                        .target_index(&menu.target)
                        .and_then(|index| self.conversations[index].state.read(cx).cwd.clone()),
                    SessionTarget::Saved(_) => {
                        self.target_info(&menu.target, cx).map(|info| info.cwd)
                    }
                }
                .filter(|cwd| !cwd.as_os_str().is_empty());
                let Some(cwd) = cwd else {
                    self.error = Some(
                        "Não foi possível bifurcar a sessão: a pasta de trabalho não está disponível."
                            .into(),
                    );
                    cx.notify();
                    return;
                };
                self.spawn_fork_conversation(cwd, path, cx);
            }
            _ => {}
        }
        cx.notify();
    }

    fn cancel_session_delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(pending) = self.pending_delete.take() {
            if let Some(reply) = pending.control_reply.as_ref() {
                let _ = reply.try_send(Err("Exclusão cancelada pelo usuário.".to_string()));
                crate::logging::warn(format_args!(
                    "Dish: controle session_trash cancelado na janela"
                ));
            }
            pending.return_focus.focus(window, cx);
            cx.notify();
        }
    }

    fn confirm_session_delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pending) = self.pending_delete.take() else {
            return;
        };
        pending.return_focus.focus(window, cx);
        if !self.session_action_enabled(&pending.target, 2)
            || self.target_path(&pending.target).as_ref() != Some(&pending.info.path)
        {
            if let Some(reply) = pending.control_reply.as_ref() {
                let _ = reply.try_send(Err(
                    "A sessão mudou ou ainda está abrindo. Arquivo preservado; tente novamente."
                        .to_string(),
                ));
            }
            self.error = Some(
                "A sessão mudou ou ainda está abrindo. Arquivo preservado; tente novamente.".into(),
            );
            cx.notify();
            return;
        }
        // Retain the exact client before removing the view: Drop alone is not
        // a process-exit barrier, and retained UI entities may still own clones.
        let client = self.target_index(&pending.target).map(|index| {
            let client = self.conversations[index].state.read(cx).client.clone();
            client.request_shutdown();
            self.remove_conversation(index, window, cx);
            client
        });
        self.delete_session(
            pending.info,
            client,
            pending.return_focus,
            pending.control_reply,
            cx,
        );
    }

    fn session_menu_element(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let menu = self.session_menu.as_ref()?;
        let target = menu.target.clone();
        let probe_target = target.key();
        let anchor = menu.anchor;
        let corner = menu.corner;
        let trigger_bounds = menu.trigger_bounds;
        let selected = menu.selected;
        let path = self.target_path(&target);
        let live = self.target_index(&target);
        let pinned = path
            .as_ref()
            .is_some_and(|path| self.preferences.pinned_sessions.contains(path));
        let title = self
            .target_info(&target, cx)
            .map(|info| info.title)
            .or_else(|| live.map(|index| self.conversation_title(index, cx)))
            .unwrap_or_else(|| "Sessão indisponível".into());
        let mut card = div()
            .id("session-actions-menu")
            .relative()
            .test_probe(
                || "session-actions-menu".into(),
                move || {
                    serde_json::json!({
                        "target": probe_target,
                        "selected": selected,
                        "pinned": pinned,
                        "anchor": [f32::from(anchor.x), f32::from(anchor.y)],
                    })
                },
            )
            .occlude()
            .track_focus(&self.session_menu_focus)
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
                        workspace.dismiss_session_menu(window, cx);
                        if event.button == MouseButton::Right {
                            cx.stop_propagation();
                        }
                    }
                }),
            )
            .on_action(
                cx.listener(|workspace, _: &crate::ui::Dismiss, window, cx| {
                    workspace.dismiss_session_menu(window, cx);
                    cx.stop_propagation();
                }),
            )
            .on_key_down(cx.listener(|workspace, event: &KeyDownEvent, window, cx| {
                match event.keystroke.key.as_str() {
                    "up" => workspace.move_session_menu(-1, cx),
                    "down" => workspace.move_session_menu(1, cx),
                    "tab" => workspace.move_session_menu(
                        if event.keystroke.modifiers.shift {
                            -1
                        } else {
                            1
                        },
                        cx,
                    ),
                    "enter" | "space" => {
                        if let Some(action) =
                            workspace.session_menu.as_ref().map(|menu| menu.selected)
                        {
                            workspace.execute_session_action(action, window, cx);
                        }
                    }
                    "escape" => workspace.dismiss_session_menu(window, cx),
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
                    .gap(px(2.))
                    .child(
                        div()
                            .truncate()
                            .text_size(px(theme::text_sm()))
                            .text_color(theme::text())
                            .child(SharedString::from(title)),
                    )
                    .child(
                        div()
                            .text_size(px(theme::text_xs()))
                            .text_color(theme::faint())
                            .child(lifecycle_label(live.is_some(), live == Some(self.active))),
                    ),
            );
        for (action, icon, label, detail) in [
            (
                0,
                crate::ui::icons::Icon::Pin,
                if pinned {
                    "Desafixar sessão"
                } else {
                    "Fixar sessão"
                },
                "Prioridade na lista",
            ),
            (
                1,
                crate::ui::icons::Icon::Close,
                "Fechar sessão",
                "Mantém o arquivo salvo",
            ),
            (
                2,
                crate::ui::icons::Icon::Trash,
                "Excluir arquivo…",
                "Lixeira · Desfazer por 10 s",
            ),
            (
                3,
                crate::ui::icons::Icon::Copy,
                "Bifurcar sessão",
                "Cópia independente do histórico",
            ),
        ] {
            let enabled = self.session_action_enabled(&target, action);
            let color = if !enabled {
                theme::faint()
            } else if action == 2 {
                theme::danger()
            } else {
                theme::text()
            };
            card = card.child(
                div()
                    .id(("session-action", action))
                    .relative()
                    .test_probe(
                        move || format!("session-action-{action}"),
                        move || {
                            serde_json::json!({
                                "action": action,
                                "label": label,
                                "enabled": enabled,
                                "selected": enabled && selected == action,
                            })
                        },
                    )
                    .flex_none()
                    .px(px(theme::S3))
                    .py(px(theme::S1 + 1.))
                    .rounded(theme::r_control())
                    .flex()
                    .items_center()
                    .gap(px(theme::S2))
                    .when(enabled, |el| {
                        el.cursor_pointer().hover(|style| style.bg(theme::hover()))
                    })
                    .when(enabled && selected == action, |el| {
                        el.bg(theme::hover()).shadow(theme::focus_ring())
                    })
                    .on_click(cx.listener(move |workspace, _: &ClickEvent, window, cx| {
                        cx.stop_propagation();
                        workspace.execute_session_action(action, window, cx);
                    }))
                    .child(crate::ui::icons::icon(icon, 16., color))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .flex()
                            .flex_col()
                            .gap(px(1.))
                            .child(
                                div()
                                    .text_size(px(theme::text_sm()))
                                    .text_color(color)
                                    .child(label),
                            )
                            .child(
                                div()
                                    .text_size(px(theme::text_xs()))
                                    .text_color(theme::faint())
                                    .child(detail),
                            ),
                    ),
            );
        }
        let explanation = if path.as_ref().is_some_and(|path| self.path_is_closing(path)) {
            "Pi está encerrando. Aguarde antes de reabrir ou excluir o arquivo."
        } else if path
            .as_ref()
            .is_some_and(|path| self.deleting.contains(path))
        {
            "Exclusão em andamento. Aguarde."
        } else if path.is_none() {
            "Pi salva no primeiro turno. Depois disso, dá para fixar e excluir o arquivo. Para fechar a última conversa, crie outra antes."
        } else if live.is_some() && self.conversations.len() == 1 {
            "Mantenha uma sessão aberta. Crie outra antes de fechar ou excluir esta."
        } else if !self.session_action_enabled(&target, 2) {
            "Aguarde a sessão terminar de abrir."
        } else {
            "↑↓ escolher · Enter confirmar · Esc fechar"
        };
        card = card.child(
            div()
                .flex_none()
                .px(px(theme::S3))
                .py(px(theme::S1 + 2.))
                .border_t_1()
                .border_color(theme::line_soft())
                .text_size(px(theme::text_xs()))
                .text_color(theme::dim())
                .child(explanation),
        );
        Some(crate::ui::context_menu::anchored_layer(
            anchor, corner, window, card,
        ))
    }

    fn delete_confirmation_element(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let pending = self.pending_delete.as_ref()?;
        let live = self.target_index(&pending.target);
        let running = live.is_some_and(|index| self.conversations[index].state.read(cx).is_busy());
        let selected = pending.confirm_selected;
        let action = if running {
            "Interromper e excluir arquivo"
        } else if live.is_some() {
            "Fechar e excluir arquivo"
        } else {
            "Excluir arquivo"
        };
        let body = if live.is_some() {
            "A conversa será fechada e qualquer execução será interrompida antes de mover o arquivo para a lixeira. Desfazer restaura apenas o arquivo salvo, não a execução."
        } else {
            "O arquivo será movido para a lixeira. Desfazer ficará disponível por 10 segundos e restaura apenas o arquivo salvo."
        };
        let mut controls = div().flex().justify_end().flex_wrap().gap(px(theme::S2));
        for (confirm, label) in [(false, "Cancelar"), (true, action)] {
            controls = controls.child(
                div()
                    .id(if confirm {
                        "confirm-session-delete"
                    } else {
                        "cancel-session-delete"
                    })
                    .px(px(theme::S3))
                    .py(px(theme::S2))
                    .rounded(theme::r_control())
                    .border_1()
                    .border_color(theme::line_strong())
                    .text_size(px(theme::text_sm()))
                    .text_color(if confirm {
                        theme::danger()
                    } else {
                        theme::text()
                    })
                    .when(selected == confirm, |el| el.shadow(theme::focus_ring()))
                    .cursor_pointer()
                    .hover(|style| style.bg(theme::hover()))
                    .on_click(cx.listener(move |workspace, _: &ClickEvent, window, cx| {
                        cx.stop_propagation();
                        if confirm {
                            workspace.confirm_session_delete(window, cx);
                        } else {
                            workspace.cancel_session_delete(window, cx);
                        }
                    }))
                    .child(label),
            );
        }
        Some(
            div()
                .id("session-delete-scrim")
                .occlude()
                .absolute()
                .inset(px(0.))
                .p(px(theme::S4))
                .flex()
                .items_center()
                .justify_center()
                .bg(theme::scrim())
                .backdrop_blur(px(theme::SCRIM_BLUR))
                .track_focus(&self.confirm_focus)
                .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|workspace, _, window, cx| {
                        workspace.cancel_session_delete(window, cx);
                        cx.stop_propagation();
                    }),
                )
                .on_action(
                    cx.listener(|workspace, _: &crate::ui::Dismiss, window, cx| {
                        workspace.cancel_session_delete(window, cx);
                        cx.stop_propagation();
                    }),
                )
                .on_key_down(cx.listener(|workspace, event: &KeyDownEvent, window, cx| {
                    match event.keystroke.key.as_str() {
                        "escape" => workspace.cancel_session_delete(window, cx),
                        "tab" | "left" | "right" => {
                            if let Some(pending) = workspace.pending_delete.as_mut() {
                                pending.confirm_selected = !pending.confirm_selected;
                            }
                            cx.notify();
                        }
                        "enter" | "space" => {
                            if workspace
                                .pending_delete
                                .as_ref()
                                .is_some_and(|pending| pending.confirm_selected)
                            {
                                workspace.confirm_session_delete(window, cx);
                            } else {
                                workspace.cancel_session_delete(window, cx);
                            }
                        }
                        _ => {}
                    }
                    cx.stop_propagation();
                }))
                .child(
                    div()
                        .id("session-delete-card")
                        .test_probe(
                            || "session-delete-confirm".into(),
                            {
                                let path = pending.info.path.clone();
                                let title = pending.info.title.clone();
                                let live = live.is_some();
                                move || {
                                    serde_json::json!({"path": path, "title": title, "live": live})
                                }
                            },
                        )
                        .w(px(theme::NAV_WIDTH * 2.))
                        .max_w(window.viewport_size().width - px(theme::S6))
                        .max_h(window.viewport_size().height - px(theme::S6))
                        .overflow_y_scroll()
                        .p(px(theme::S5))
                        .rounded(theme::r_surface())
                        .bg(theme::surface())
                        .border_1()
                        .border_color(theme::line_strong())
                        .shadow(theme::shadow_overlay())
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .flex()
                        .flex_col()
                        .gap(px(theme::S4))
                        .child(
                            div()
                                .text_size(px(theme::ui_text()))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme::text())
                                .child("Excluir arquivo da sessão?"),
                        )
                        .child(
                            div()
                                .text_size(px(theme::text_sm()))
                                .text_color(theme::text())
                                .child(SharedString::from(pending.info.title.clone())),
                        )
                        .child(
                            div()
                                .font_family(theme::font_mono())
                                .text_size(px(theme::text_xs()))
                                .text_color(theme::dim())
                                .overflow_hidden()
                                .child(SharedString::from(
                                    pending
                                        .info
                                        .path
                                        .file_name()
                                        .map(|name| name.to_string_lossy().into_owned())
                                        .unwrap_or_default(),
                                )),
                        )
                        .child(
                            div()
                                .text_size(px(theme::text_sm()))
                                .line_height(px(theme::text_sm_line()))
                                .text_color(theme::dim())
                                .child(body),
                        )
                        .child(controls),
                )
                .into_any_element(),
        )
    }

    fn close_conversation(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.conversations.get(index).is_none() || self.conversations.len() == 1 {
            self.remove_conversation(index, window, cx);
            return;
        }
        let conversation = &self.conversations[index];
        let id = conversation.state.entity_id();
        let state = conversation.state.read(cx);
        let path = conversation
            .path
            .clone()
            .or_else(|| state.session.file.as_ref().map(PathBuf::from));
        let client = state.client.clone();
        client.request_shutdown();
        self.closing.insert(
            id,
            ClosingConversation {
                path,
                _client: client.clone(),
            },
        );
        self.remove_conversation(index, window, cx);
        cx.spawn(async move |this, cx| {
            let result = cx.background_executor().spawn(async move { client.shutdown_and_wait() }).await;
            let _ = this.update(cx, |workspace, cx| {
                match result {
                    Ok(()) => { workspace.closing.remove(&id); }
                    Err(_) => {
                        // Keep the fence and client: an unconfirmed process exit
                        // must not turn into permission to move its file.
                        workspace.error = Some("Não foi possível confirmar o encerramento do Pi. Arquivo preservado; reinicie o Dish antes de reabrir ou excluir.".into());
                    }
                }
                cx.notify();
            });
        }).detach();
    }

    fn remove_conversation(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.conversations.get(index).is_none() {
            return;
        }
        if self.conversations.len() == 1 {
            self.error = Some(
                "Mantenha pelo menos uma sessão aberta. Crie outra antes de fechar esta.".into(),
            );
            cx.notify();
            return;
        }
        self.conversations.remove(index);
        if self.active > index {
            self.active -= 1;
        }
        self.active = self.active.min(self.conversations.len() - 1);
        self.select(self.active, window, cx);
        if self.mode == crate::preferences::WorkspaceMode::Chat
            && !self
                .conversations
                .iter()
                .any(|conversation| conversation.chat)
        {
            self.commit_mode(crate::preferences::WorkspaceMode::Develop);
        }
        self.invalidate_content_search(cx);
    }

    /// Move uma sessão salva para a lixeira e oferece "Desfazer" por 10s.
    ///
    /// O filesystem pode estar lento ou em outro mount, então a transação
    /// inteira roda no executor de background.  A UI só recebe o resultado.
    fn delete_session(
        &mut self,
        info: SessionInfo,
        client: Option<PiClient>,
        return_focus: FocusHandle,
        control_reply: Option<async_channel::Sender<Result<serde_json::Value, String>>>,
        cx: &mut Context<Self>,
    ) {
        let path = info.path.clone();
        if client.is_none()
            && (self.path_is_closing(&path)
                || self
                    .conversations
                    .iter()
                    .any(|conversation| conversation.path.as_ref() == Some(&path)))
        {
            if let Some(reply) = control_reply.as_ref() {
                let _ = reply.try_send(Err(
                    "Pi ainda usa este arquivo. Aguarde o encerramento antes de excluir."
                        .to_string(),
                ));
            }
            self.error =
                Some("Pi ainda usa este arquivo. Aguarde o encerramento antes de excluir.".into());
            cx.notify();
            return;
        }
        if !self.deleting.insert(path.clone()) {
            if let Some(reply) = control_reply.as_ref() {
                let _ = reply.try_send(Err("Exclusão em andamento. Aguarde.".to_string()));
            }
            return;
        }
        self.pending_delete = None;
        let closed_live = client.is_some();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn({
                    let info = info.clone();
                    async move {
                        if let Some(client) = client {
                            client.shutdown_and_wait()?;
                        }
                        sessions::trash(&info)
                    }
                })
                .await;
            let _ = this.update(cx, |workspace, cx| {
                workspace.deleting.remove(&path);
                match result {
                    Ok(trashed) => {
                        if let Some(reply) = control_reply.as_ref() {
                            // Responder antes de mover `info`/`trashed`:
                            // os campos vão clonados e o cliente deixa de
                            // esperar enquanto o resto da UI ainda termina.
                            let _ = reply.try_send(Ok(serde_json::json!({
                                "path": info.path.clone(),
                                "title": info.title.clone(),
                                "trashed": trashed.trashed.clone(),
                                "undo": true,
                                "undo_seconds": 10,
                            })));
                            crate::logging::warn(format_args!(
                                "Dish: controle session_trash confirmado na janela"
                            ));
                        }
                        workspace.catalog_generation += 1;
                        drop_from_catalog(&mut workspace.catalog, &info.path);
                        workspace.delete_focus_pending = Some(return_focus);
                        workspace.invalidate_content_search(cx);
                        let pinned = workspace.preferences.pinned_sessions.remove(&info.path);
                        crate::preferences::save(workspace.preferences.clone());
                        workspace.undo_seq += 1;
                        let id = workspace.undo_seq;
                        workspace.undo_delete = Some(DeletedSession {
                            items: vec![DeletedItem {
                                info,
                                trashed: trashed.trashed,
                                pinned,
                            }],
                            id,
                        });
                        workspace.sync_settings_sessions(cx);
                        cx.notify();
                        Self::schedule_undo_expiry(id, cx);
                    }
                    Err(error) => {
                        let message = if closed_live {
                            format!("Conversa fechada, mas arquivo não excluído: {error}")
                        } else {
                            format!("Não foi possível excluir a sessão: {error}")
                        };
                        if let Some(reply) = control_reply.as_ref() {
                            let _ = reply.try_send(Err(message.clone()));
                        }
                        workspace.error = Some(message);
                        workspace.refresh(cx);
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    /// Devolve o último lote excluído para o lugar de onde saiu.  A
    /// restauração é no-clobber: se o caminho original foi recriado, nada é
    /// sobrescrito e a sessão continua recuperável na lixeira.  O que não
    /// voltou continua desfazível.
    fn undo_delete(&mut self, cx: &mut Context<Self>) {
        let Some(undo) = self.undo_delete.as_ref() else {
            return;
        };
        if self.restoring == Some(undo.id) {
            return;
        }
        let id = undo.id;
        let items = undo.items.clone();
        let pairs: Vec<(PathBuf, PathBuf)> = items
            .iter()
            .map(|item| (item.trashed.clone(), item.info.path.clone()))
            .collect();
        self.restoring = Some(id);
        self.sync_settings_sessions(cx);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let results = cx
                .background_executor()
                .spawn(async move { sessions::restore_batch(&pairs) })
                .await;
            let _ = this.update(cx, |workspace, cx| {
                if workspace.restoring != Some(id) {
                    return;
                }
                workspace.restoring = None;
                let total = items.len();
                let mut pinned_changed = false;
                let mut failed: Vec<(DeletedItem, std::io::Error)> = Vec::new();
                for (item, (_, result)) in items.into_iter().zip(results) {
                    match result {
                        Ok(()) => {
                            if item.pinned {
                                workspace
                                    .preferences
                                    .pinned_sessions
                                    .insert(item.info.path.clone());
                                pinned_changed = true;
                            }
                            add_to_catalog(&mut workspace.catalog, item.info);
                        }
                        Err(error) => failed.push((item, error)),
                    }
                }
                if pinned_changed {
                    crate::preferences::save(workspace.preferences.clone());
                }
                workspace.sessions_notice = Some(if failed.is_empty() {
                    format!("{total} sessões restauradas; 0 falharam.")
                } else {
                    format!(
                        "{} sessões restauradas; {} falharam. {}",
                        total - failed.len(),
                        failed.len(),
                        restore_failure_message(total, &failed)
                    )
                });
                let current = workspace
                    .undo_delete
                    .as_ref()
                    .is_some_and(|undo| undo.id == id);
                if failed.is_empty() {
                    if current {
                        workspace.undo_delete = None;
                    }
                } else {
                    workspace.error = Some(restore_failure_message(total, &failed));
                    if current {
                        workspace.undo_delete = Some(DeletedSession {
                            items: failed.into_iter().map(|(item, _)| item).collect(),
                            id,
                        });
                        // O prazo original pode ter expirado enquanto a
                        // restauração estava em andamento.
                        Self::schedule_undo_expiry(id, cx);
                    }
                }
                workspace.catalog_generation += 1;
                workspace.invalidate_content_search(cx);
                workspace.refresh(cx);
                workspace.sync_settings_sessions(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Envia à tela de Configurações o estado da seção Sessões.
    fn live_sessions(&self, cx: &Context<Self>) -> Vec<LiveSession> {
        let mut live: Vec<_> = self
            .conversations
            .iter()
            .filter(|conversation| !conversation.chat)
            .map(|conversation| {
                let state = conversation.state.read(cx);
                (
                    conversation
                        .path
                        .clone()
                        .or_else(|| state.session.file.as_ref().map(PathBuf::from)),
                    // Sem pasta (#322) a chave vazia não casa com grupo nenhum.
                    state.cwd.clone().unwrap_or_default(),
                    state.is_busy(),
                )
            })
            .collect();
        for opening in self
            .opening
            .iter()
            .chain(self.pending.iter().map(|(opening, _)| opening))
        {
            live.push((opening.path.clone(), opening.cwd.clone(), true));
        }
        for closing in self.closing.values() {
            if let Some(info) = self
                .catalog
                .iter()
                .find(|info| closing.path.as_ref() == Some(&info.path))
            {
                live.push((closing.path.clone(), info.cwd.clone(), true));
            } else {
                // Unknown closing files fence every folder until shutdown is confirmed.
                for folder in self.catalog.iter().map(|info| &info.cwd) {
                    live.push((closing.path.clone(), folder.clone(), true));
                }
            }
        }
        live
    }

    fn sync_settings_sessions(&self, cx: &mut Context<Self>) {
        let Some(settings) = &self.settings else {
            return;
        };
        let live = self.live_sessions(cx);
        let view = crate::settings::SessionsView {
            folders: session_folders(&self.catalog, &live),
            deleting: self.deleting_folder.clone().or_else(|| {
                self.catalog
                    .iter()
                    .find(|info| self.deleting.contains(&info.path))
                    .map(|info| info.cwd.clone())
            }),
            undo: self
                .undo_delete
                .as_ref()
                .map(|undo| (undo.items.len(), self.restoring == Some(undo.id))),
            notice: self.sessions_notice.clone(),
        };
        settings.update(cx, |settings, cx| settings.set_sessions(view, cx));
    }

    fn delete_folder_sessions(&mut self, cwd: PathBuf, cx: &mut Context<Self>) {
        let infos: Vec<_> = self
            .catalog
            .iter()
            .filter(|info| info.cwd == cwd)
            .cloned()
            .collect();
        let paths: Vec<_> = infos.iter().map(|info| info.path.clone()).collect();
        let live = self.live_sessions(cx);
        let closing: Vec<_> = self
            .closing
            .values()
            .map(|entry| entry.path.clone())
            .collect();
        let blocker =
            folder_delete_blocker(&cwd, &paths, &live, &closing, &self.deleting).or_else(|| {
                self.deleting_folder
                    .as_ref()
                    .map(|_| "Exclusão em andamento.")
            });
        if let Some(reason) = blocker {
            self.sessions_notice = Some(reason.into());
            self.error = Some(reason.into());
            self.sync_settings_sessions(cx);
            cx.notify();
            return;
        }
        let in_use = live.into_iter().filter_map(|(path, _, _)| path).collect();
        let roots = self.roots.clone();
        self.deleting_folder = Some(cwd);
        self.deleting.extend(paths.iter().cloned());
        self.sessions_notice = None;
        self.sync_settings_sessions(cx);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let trash = sessions::trash_root().ok_or_else(|| {
                        std::io::Error::new(
                            std::io::ErrorKind::NotFound,
                            "Pasta de dados do Dish indisponível.",
                        )
                    })?;
                    sessions::trash_batch_into(&trash, &roots, &infos, &in_use)
                })
                .await;
            let _ = this.update(cx, |workspace, cx| {
                workspace.deleting_folder = None;
                for path in paths {
                    workspace.deleting.remove(&path);
                }
                match result {
                    Ok(batch) => {
                        let count = batch.moved.len();
                        if count > 0 {
                            let items = batch
                                .moved
                                .into_iter()
                                .map(|(info, trashed)| {
                                    drop_from_catalog(&mut workspace.catalog, &info.path);
                                    let pinned =
                                        workspace.preferences.pinned_sessions.remove(&info.path);
                                    DeletedItem {
                                        info,
                                        trashed: trashed.trashed,
                                        pinned,
                                    }
                                })
                                .collect();
                            workspace.catalog_generation += 1;
                            workspace.undo_seq += 1;
                            let id = workspace.undo_seq;
                            workspace.undo_delete = Some(DeletedSession { items, id });
                            crate::preferences::save(workspace.preferences.clone());
                            workspace.invalidate_content_search(cx);
                            Self::schedule_undo_expiry(id, cx);
                        }
                        workspace.sessions_notice = Some(match batch.failed {
                            Some((path, error)) => format!(
                                "{count} sessões movidas para a lixeira. Falha em {}: {error}",
                                path.display()
                            ),
                            None => format!("{count} sessões movidas para a lixeira."),
                        });
                    }
                    Err(error) => {
                        workspace.sessions_notice = Some(format!("Nenhuma sessão movida: {error}"))
                    }
                }
                workspace.sync_settings_sessions(cx);
                workspace.refresh(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn schedule_undo_expiry(id: u64, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_secs(10))
                .await;
            this.update(cx, |workspace, cx| {
                if workspace
                    .undo_delete
                    .as_ref()
                    .is_some_and(|undo| undo.id == id)
                    && workspace.restoring != Some(id)
                {
                    workspace.undo_delete = None;
                    workspace.sync_settings_sessions(cx);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Barra "Sessão excluída — Desfazer" acima do rodapé da navegação.
    fn undo_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(undo) = &self.undo_delete else {
            return div().into_any_element();
        };
        let label = match undo.items.as_slice() {
            [item] => format!("“{}” excluída", item.info.title),
            items => format!("{} sessões excluídas", items.len()),
        };
        let restoring = self.restoring == Some(undo.id);
        let weak = cx.entity().downgrade();
        div()
            .id("undo-session-delete")
            .flex_none()
            .mx(px(theme::S3))
            .mb(px(theme::S1 + 2.))
            .px(px(theme::S3))
            .py(px(theme::S1))
            .rounded(theme::r_control())
            .border_1()
            .border_color(theme::line())
            .bg(theme::surface_2())
            .flex()
            .flex_row()
            .items_center()
            .gap(px(theme::S2))
            .child(crate::ui::icons::icon(
                crate::ui::icons::Icon::Trash,
                12.,
                theme::faint(),
            ))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .truncate()
                    .text_size(px(theme::text_xs()))
                    .text_color(theme::dim())
                    .child(SharedString::from(label)),
            )
            .child(
                div()
                    .id("undo-session-delete-action")
                    .track_focus(&self.undo_focus)
                    .px(px(theme::S1))
                    .py(px(theme::S1))
                    .rounded(theme::r_control())
                    .focus(|style| style.shadow(theme::focus_ring()))
                    .on_key_down(cx.listener(|workspace, event: &KeyDownEvent, window, cx| {
                        match event.keystroke.key.as_str() {
                            "enter" | "space" => {
                                workspace.undo_delete(cx);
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
                        }
                    }))
                    .cursor_pointer()
                    .text_size(px(theme::text_xs()))
                    .text_color(theme::running())
                    .hover(|style| style.text_color(theme::text()))
                    .when(restoring, |el| el.opacity(0.6))
                    .when(!restoring, |el| {
                        el.on_click(move |_event: &ClickEvent, _, cx: &mut App| {
                            weak.update(cx, |workspace, cx| workspace.undo_delete(cx))
                                .ok();
                        })
                    })
                    .child(if restoring {
                        "Restaurando…"
                    } else {
                        "Desfazer"
                    }),
            )
            .into_any_element()
    }

    /// Título de uma conversa aberta: nome explícito da sessão, nome salvo no
    /// catálogo, título gerado/demanda ao vivo, ou o título salvo enquanto o
    /// histórico ainda não chegou.
    fn conversation_title(&self, index: usize, cx: &App) -> String {
        let Some(conversation) = self.conversations.get(index) else {
            return "Nova conversa".into();
        };
        let state = conversation.state.read(cx);
        let catalog = conversation
            .path
            .as_ref()
            .and_then(|path| self.catalog.iter().find(|info| &info.path == path));
        if state.generated_titles {
            return crate::demand::summary_title(
                state.title_or_none(80).as_deref(),
                catalog.map(|info| info.title.as_str()),
                None,
                80,
            )
            .unwrap_or_else(|| "Nova conversa".into());
        }
        state
            .session
            .name
            .clone()
            .filter(|name| !name.trim().is_empty())
            .or_else(|| {
                catalog
                    .filter(|info| info.named)
                    .map(|info| info.title.clone())
            })
            .or_else(|| state.title_or_none(80))
            .or_else(|| catalog.map(|info| info.title.clone()))
            .unwrap_or_else(|| "Nova conversa".into())
    }
}

/// Chave de `session_ui` para o caminho da sessão: canonicaliza quando dá
/// (resolvendo symlinks e formas equivalentes) e mantém o caminho original
/// quando não dá. Gravação e leitura passam pelo mesmo helper, então caminhos
/// diferentes na forma mas iguais no disco acham a mesma entrada.
fn session_ui_path(path: &std::path::Path) -> std::path::PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

/// Guarda na entrada da sessão só os valores informados: o que a sessão já
/// tem do outro campo não é apagado, as entradas de outras sessões ficam
/// intactas e o padrão global não é tocado.
fn record_session_ui(
    preferences: &mut crate::preferences::Preferences,
    path: &std::path::Path,
    details_open: Option<bool>,
    show_thinking: Option<bool>,
) {
    let entry = preferences
        .session_ui
        .entry(path.to_path_buf())
        .or_default();
    if details_open.is_some() {
        entry.details_open = details_open;
    }
    if show_thinking.is_some() {
        entry.show_thinking = show_thinking;
    }
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let state = self.conversations[self.active].state.clone();
        if self
            .delete_focus_pending
            .take()
            .is_some_and(|previous| previous.is_focused(window))
        {
            self.undo_focus.focus(window, cx);
        }
        // Undo can disappear after restoration or expiry. Never strand focus
        // on an element that just left the dispatch tree or steal newer focus.
        if self.undo_delete.is_none() && self.undo_focus.is_focused(window) {
            let focus = state.read(cx).editor.read(cx).focus_handle.clone();
            focus.focus(window, cx);
        }
        if state.read(cx).help_open {
            state.update(cx, |state, _| {
                state.help_open = false;
                state.help_focus_pending = false;
            });
            self.open_settings(crate::settings::Section::Keys, window, cx);
        }
        if let Some((section, reply)) = self.pending_control_settings.take() {
            self.open_settings(section, window, cx);
            let opened = self
                .settings
                .as_ref()
                .is_some_and(|s| s.read(cx).open && s.read(cx).current_section() == section);
            let _ = reply.try_send(if opened {
                Ok(serde_json::json!({"section": section.id(), "opened": true}))
            } else {
                Err(
                    "Não foi possível abrir as Configurações agora: há uma confirmação ou janela aberta."
                        .to_string(),
                )
            });
        }
        if self.blocking_confirmation() || state.read(cx).modal.is_some() {
            if let Some(settings) = &self.settings {
                if settings.read(cx).open {
                    settings.update(cx, |settings, cx| settings.suspend(cx));
                }
            }
        }
        self.sync_settings_sessions(cx);
        let active_viewed = window.is_window_active()
            && !self.blocking_confirmation()
            && !self
                .settings
                .as_ref()
                .is_some_and(|settings| settings.read(cx).open);
        for index in 0..self.conversations.len() {
            let conversation = &mut self.conversations[index];
            let completed = conversation.state.read(cx).completed_content_runs;
            let newly_completed = completed != conversation.seen_completed_runs;
            if newly_completed {
                conversation.unread_completion = index != self.active || !active_viewed;
                conversation.seen_completed_runs = completed;
                if crate::sound::should_play(
                    self.preferences.completion_sound,
                    newly_completed,
                    conversation.unread_completion,
                ) {
                    crate::sound::play(self.preferences.completion_sound_volume);
                }
                if crate::notifications::should_notify(
                    self.preferences.completion_notification,
                    newly_completed,
                    conversation.unread_completion,
                ) {
                    let tag = conversation
                        .path
                        .as_ref()
                        .map(|path| format!("dish-session-{}", path.display()))
                        .unwrap_or_else(|| {
                            format!("dish-session-live-{}", conversation.state.entity_id())
                        });
                    cx.show_system_notification(SystemNotification {
                        tag: tag.into(),
                        title: format!("Dish — {}", self.conversation_title(index, cx)).into(),
                        body: "Resposta concluída".into(),
                        actions: Vec::new(),
                    });
                }
            }
            let conversation = &mut self.conversations[index];
            if index == self.active && active_viewed {
                conversation.unread_completion = false;
            }
            if let Some(path) = &conversation.path {
                if index == self.active && active_viewed {
                    if self.preferences.unread_sessions.remove(path).is_some() {
                        crate::preferences::save(self.preferences.clone());
                    }
                } else if conversation.unread_completion {
                    let time = epoch_millis(
                        conversation
                            .state
                            .read(cx)
                            .last_activity
                            .unwrap_or_else(std::time::SystemTime::now),
                    );
                    if newly_completed || !self.preferences.unread_sessions.contains_key(path) {
                        self.preferences.unread_sessions.insert(path.clone(), time);
                        crate::preferences::save(self.preferences.clone());
                    }
                } else {
                    conversation.unread_completion =
                        self.preferences.unread_sessions.contains_key(path);
                }
            }
        }
        if let Some((opening, client)) = self.pending.take() {
            let OpeningSession {
                cwd,
                path,
                title,
                prompt,
                agent,
                fork: _fork,
            } = opening;
            // A pasta decide o modo da conversa antes de o cwd ser movido para
            // o AppState novo.
            let chat = crate::chat::is_chat_cwd(&cwd);
            let editor = cx.new(|cx| Editor::new("", "Pergunte algo ao agente", window, cx));
            let modal_editor = cx.new(|cx| Editor::new("", "Escreva aqui…", window, cx));
            let search = cx.new(|cx| Editor::new("", "Buscar modelos ou provedores…", window, cx));
            let help = cx.new(|cx| Editor::new("", "Buscar atalhos…", window, cx));
            let state = cx.new(|cx| {
                AppState::new(
                    Some(cwd),
                    client,
                    crate::state::AppEditors {
                        composer: editor,
                        modal: modal_editor,
                        model_search: search,
                        help_search: help,
                    },
                    prompt,
                    cx,
                )
            });
            state.update(cx, |state, cx| {
                state.restoring_session = path.is_some();
                state.initial_title = title;
                // Conversa aberta de uma sessão salva traz a própria UI
                // guardada; sem caminho (conversa nova) valem os padrões
                // globais.
                let session_key = path.as_deref().map(session_ui_path);
                let (details_open, show_thinking) =
                    self.preferences.session_overrides(session_key.as_deref());
                if let Some(open) = details_open {
                    state.sidebar = open;
                    state.inspector_initialized = true;
                }
                if let Some(show) = show_thinking {
                    state.show_thinking = show;
                }
                state.generated_titles = self.preferences.generated_titles;
                state.hidden_models = self.preferences.hidden_models.clone();
                state.start(cx);
            });
            let subscription = cx.observe(&state, |_, _, cx| cx.notify());
            let conversation_id = state.entity_id();
            let events = cx.subscribe(&state, move |workspace, _, event, cx| {
                workspace.handle_state_event(conversation_id, event, cx);
            });
            if let Some(path) = &path {
                let (saved, live) =
                    promote_session_row(&mut self.row_order, path, self.conversations.len());
                if let Some(anchor) = self.nav_anchors.remove(&saved) {
                    self.nav_anchors.insert(live, anchor);
                }
            }
            self.conversations.push(Conversation {
                state,
                path,
                chat,
                agent_created: agent,
                _subscription: subscription,
                _events: events,
                seen_completed_runs: 0,
                unread_completion: false,
            });
            self.select(self.conversations.len() - 1, window, cx);
            if self.control_batch.is_some() {
                self.advance_control_batch(cx);
            }
        }
        for conversation in &mut self.conversations {
            let session_file = conversation.state.read(cx).session.file.clone();
            if let Some(path) = session_file {
                let path = PathBuf::from(path);
                if conversation.path.as_ref() != Some(&path) {
                    conversation.path = Some(path.canonicalize().unwrap_or(path));
                }
                if let Some(info) = self
                    .catalog
                    .iter()
                    .find(|info| Some(&info.path) == conversation.path.as_ref())
                {
                    if conversation.state.read(cx).cwd.as_deref() != Some(info.cwd.as_path()) {
                        conversation.state.update(cx, |state, cx| {
                            state.cwd = Some(info.cwd.clone());
                            state.git_context = crate::git_context::GitContext::Loading;
                            state.refresh_git(cx);
                        });
                    }
                }
                if let Some(parent) = conversation.path.as_ref().and_then(|p| p.parent()) {
                    if !self.roots.iter().any(|root| root == parent) {
                        self.roots.push(parent.to_owned());
                    }
                }
            }
            if let Some(path) = &conversation.path {
                if conversation.agent_created && !self.preferences.agent_sessions.contains(path) {
                    self.preferences.agent_sessions.insert(path.clone());
                    crate::preferences::save(self.preferences.clone());
                }
            }
        }
        let mode_request = self.conversations[self.active].state.read(cx).mode_request;
        if let Some(mode) = mode_request {
            self.conversations[self.active]
                .state
                .update(cx, |state, _| state.mode_request = None);
            self.set_mode(mode, window, cx);
        }
        let chat_request = self.conversations[self.active].state.read(cx).chat_request.clone();
        if let Some(request) = chat_request {
            self.conversations[self.active]
                .state
                .update(cx, |state, _| {
                    state.chat_request = None;
                    state.chat_history_open = false;
                });
            self.chat_history_open = false;
            match request {
                crate::state::ChatRequest::New => self.new_chat_conversation(cx),
                crate::state::ChatRequest::Open(path) => {
                    self.open_chat_history(path, window, cx)
                }
            }
        }
        let chat_mode = self.mode == crate::preferences::WorkspaceMode::Chat;
        let state = self.conversations[self.active].state.clone();
        state.update(cx, |state, _| state.chat_mode = chat_mode);
        // O histórico é do workspace (descoberta + filtro); a conversa só o
        // desenha. Abrir a lista redesobre na hora, porque sessão nova só
        // vira arquivo ao primeiro prompt do Pi.
        let history_open = state.read(cx).chat_history_open;
        if history_open && !self.chat_history_open {
            self.refresh(cx);
        }
        self.chat_history_open = history_open && chat_mode;
        if chat_mode {
            let active_paths: Vec<PathBuf> = self
                .conversations
                .iter()
                .filter(|conversation| conversation.chat)
                .filter_map(|conversation| conversation.path.clone())
                .collect();
            let entries = crate::chat::canonical_root().map_or_else(Vec::new, |root| {
                crate::chat::history_entries(&self.chat_catalog, &root, &active_paths)
            });
            if state.read(cx).chat_history != entries {
                state.update(cx, |state, _| state.chat_history = entries);
            }
        } else if !state.read(cx).chat_history.is_empty() {
            state.update(cx, |state, _| state.chat_history = Vec::new());
        }
        if state.read(cx).new_session_requested {
            // Ctrl+N / `/new` / inspetor (#322): no modo Desenvolver a sessão
            // nova nasce sem pasta (thread) e o Pi só inicia quando o chip do
            // cabeçalho escolhe uma. No modo chat o caminho continua o de
            // sempre, com conversa nova na pasta do chat.
            let active_chat = self.conversations[self.active].chat;
            let cwd = state.read(cx).cwd.clone();
            state.update(cx, |state, _| state.new_session_requested = false);
            if active_chat {
                if let Some(cwd) = cwd {
                    self.spawn_conversation(cwd, None, None, None, false, cx);
                }
            } else {
                self.spawn_folderless_conversation(window, cx);
            }
        }
        if let Some(bounds) = state.read(cx).folder_menu_request {
            state.update(cx, |state, _| state.folder_menu_request = None);
            let target = state.entity_id();
            self.show_folder_menu_for(bounds, target, window, cx);
        }
        let settings_open = self
            .settings
            .as_ref()
            .is_some_and(|settings| settings.read(cx).open);
        let workspace_overlay_open = self.blocking_confirmation()
            || settings_open
            || self.session_menu.is_some()
            || self.new_session_menu.is_some()
            || self.folder_menu.is_some();
        for (index, conversation) in self.conversations.iter().enumerate() {
            conversation.state.update(cx, |state, _| {
                state.visible =
                    index == self.active && !self.blocking_confirmation() && !settings_open;
                state.workspace_overlay_open = workspace_overlay_open;
            });
        }
        let active = state.read(cx);
        theme::apply(window.appearance());
        theme::set_effort(active.thinking_level.as_deref(), &active.thinking_levels);
        let mut root = div()
            .id("workspace")
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme::surface())
            .text_color(theme::text())
            .font_family(theme::font_ui())
            .on_scroll_wheel(cx.listener(|workspace, _, window, cx| {
                workspace.dismiss_session_menu(window, cx);
                workspace.dismiss_folder_menu(window, cx);
            }))
            // Arrasto da divisa do painel de sessões — e do polegar da barra
            // de rolagem da lista, que segue o ponteiro mesmo fora do painel.
            .on_mouse_move(cx.listener(|workspace, event: &MouseMoveEvent, _, cx| {
                if workspace.nav_scroll_drag.is_some() {
                    workspace.drag_nav_scrollbar(event.position.y, cx);
                }
                let Some((start_x, start_width)) = workspace.resizing_nav else {
                    return;
                };
                if event.pressed_button != Some(MouseButton::Left) {
                    workspace.resizing_nav = None;
                } else {
                    let width =
                        (start_width + (f32::from(event.position.x) - start_x)).clamp(200., 420.);
                    if (width - workspace.nav_width).abs() > 0.5 {
                        workspace.nav_width = width;
                    }
                }
                cx.notify();
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|workspace, _: &MouseUpEvent, _, cx| {
                    let released_scroll = workspace.nav_scroll_drag.take().is_some();
                    if workspace.resizing_nav.take().is_some() || released_scroll {
                        cx.notify();
                    }
                }),
            )
            .on_action(
                cx.listener(|workspace, _: &crate::ui::ToggleHelp, window, cx| {
                    workspace.open_settings(crate::settings::Section::Keys, window, cx);
                }),
            )
            .on_action(cx.listener(|workspace, _: &NavUp, window, cx| {
                if !workspace.blocking_confirmation() {
                    workspace.nav_move(-1, window, cx);
                }
            }))
            .on_action(cx.listener(|workspace, _: &NavDown, window, cx| {
                if !workspace.blocking_confirmation() {
                    workspace.nav_move(1, window, cx);
                }
            }))
            .on_action(cx.listener(|workspace, _: &NavAccept, window, cx| {
                if !workspace.blocking_confirmation() {
                    workspace.nav_accept(window, cx);
                }
            }))
            .on_action(cx.listener(|workspace, _: &NavNewSession, _, cx| {
                workspace.nav_new_session(cx);
            }))
            .on_action(cx.listener(|workspace, _: &NavCollapse, _, cx| {
                if !workspace.blocking_confirmation() {
                    workspace.nav_toggle_project(true, cx);
                }
            }))
            .on_action(cx.listener(|workspace, _: &NavExpand, _, cx| {
                if !workspace.blocking_confirmation() {
                    workspace.nav_toggle_project(false, cx);
                }
            }))
            .on_action(cx.listener(|workspace, _: &NextConversation, window, cx| {
                if !workspace.blocking_confirmation()
                    && !workspace.settings.as_ref().is_some_and(|s| s.read(cx).open)
                {
                    workspace.select(
                        (workspace.active + 1) % workspace.conversations.len(),
                        window,
                        cx,
                    );
                }
            }))
            .on_action(
                cx.listener(|workspace, _: &PreviousConversation, window, cx| {
                    if !workspace.blocking_confirmation()
                        && !workspace.settings.as_ref().is_some_and(|s| s.read(cx).open)
                    {
                        let len = workspace.conversations.len();
                        workspace.select((workspace.active + len - 1) % len, window, cx);
                    }
                }),
            )
            .on_action(cx.listener(|workspace, _: &FocusPrompt, window, cx| {
                if !workspace.blocking_confirmation()
                    && !workspace.settings.as_ref().is_some_and(|s| s.read(cx).open)
                {
                    workspace.select(workspace.active, window, cx);
                }
            }))
            .on_action(cx.listener(|workspace, _: &FindCurrent, window, cx| {
                if !workspace.blocking_confirmation() {
                    workspace.session_menu = None;
                    workspace.folder_menu = None;
                    workspace.open_content_search(false, window, cx);
                }
            }))
            .on_action(cx.listener(|workspace, _: &FindProject, window, cx| {
                if !workspace.blocking_confirmation() {
                    workspace.session_menu = None;
                    workspace.folder_menu = None;
                    workspace.open_content_search(true, window, cx);
                }
            }))
            .on_action(cx.listener(|workspace, _: &ExitSearch, window, cx| {
                // Esc sai da busca em qualquer estado, inclusive com confirmação
                // de fechamento pendente, settings ou modal abertos.
                workspace.session_menu = None;
                workspace.folder_menu = None;
                if workspace.nav_search_open {
                    workspace.close_nav_search(window, cx);
                }
                workspace.exit_search(window, cx);
            }))
            .on_action(cx.listener(|workspace, _: &NextMatch, window, cx| {
                if !workspace.blocking_confirmation() {
                    workspace.session_menu = None;
                    workspace.folder_menu = None;
                    workspace.step_match(1, window, cx);
                }
            }))
            .on_action(cx.listener(|workspace, _: &PreviousMatch, window, cx| {
                if !workspace.blocking_confirmation() {
                    workspace.session_menu = None;
                    workspace.folder_menu = None;
                    workspace.step_match(-1, window, cx);
                }
            }))
            .on_action(cx.listener(|workspace, _: &AcceptMatch, window, cx| {
                if !workspace.blocking_confirmation() {
                    workspace.session_menu = None;
                    workspace.folder_menu = None;
                    workspace.accept_match(window, cx);
                }
            }))
            .on_action(cx.listener(|workspace, _: &CopyMatch, _, cx| {
                if !workspace.blocking_confirmation() {
                    workspace.session_menu = None;
                    workspace.folder_menu = None;
                    workspace.copy_match(cx);
                }
            }))
            .on_action(cx.listener(|workspace, _: &SearchSessions, window, cx| {
                if workspace.blocking_confirmation()
                    || workspace.settings.as_ref().is_some_and(|s| s.read(cx).open)
                {
                    return;
                }
                workspace.session_menu = None;
                workspace.folder_menu = None;
                workspace.visible = true;
                workspace.nav_user_choice = true;
                workspace.open_nav_search(window, cx);
            }))
            .on_action(cx.listener(|workspace, _: &CloseConversation, window, cx| {
                if workspace.blocking_confirmation()
                    || workspace.settings.as_ref().is_some_and(|s| s.read(cx).open)
                {
                    return;
                }
                let index = workspace.active;
                let target = SessionTarget::Live(workspace.conversations[index].state.entity_id());
                workspace.request_session_close(&target, window, cx);
            }))
            .on_action(cx.listener(|workspace, _: &ToggleSessions, _, cx| {
                workspace.toggle_sessions_panel(cx);
            }));
        // Em janela estreita a conversa tem prioridade: a navegação recolhe
        // sozinha até 1120px, e volta a abrir quando houver espaço — a menos
        // que o usuário já tenha escolhido. O modo chat não tem navegação.
        if !self.nav_user_choice && !chat_mode {
            self.visible = f32::from(window.bounds().size.width) >= 1120.;
            if !self.visible {
                self.nav_search_open = false;
            }
        }
        root = root.on_action(
            cx.listener(|workspace, _: &CycleSessionFilter, window, cx| {
                if workspace.blocking_confirmation()
                    || workspace
                        .settings
                        .as_ref()
                        .is_some_and(|settings| settings.read(cx).open)
                {
                    return;
                }
                workspace.session_menu = None;
                workspace.folder_menu = None;
                workspace.filter = match workspace.filter {
                    SessionFilter::All => SessionFilter::NeedsInput,
                    SessionFilter::NeedsInput => SessionFilter::Unread,
                    SessionFilter::Unread => SessionFilter::Running,
                    SessionFilter::Running => SessionFilter::All,
                };
                workspace.visible = true;
                workspace.nav_user_choice = true;
                workspace.open_nav_search(window, cx);
            }),
        );
        // A decoração pertence à janela inteira, nunca ao layout da conversa.
        // Assim o inspetor não altera a posição da barra nem dos controles.
        let has_titlebar = crate::ui::window_frame::client_side(window);
        if let Some(frame) = crate::ui::window_frame::layer(window) {
            root = root
                .child(frame)
                .pl(px(crate::ui::window_frame::BORDER))
                .pr(px(crate::ui::window_frame::BORDER))
                .pt(px(crate::ui::window_frame::BORDER))
                .pb(px(crate::ui::window_frame::BORDER))
                .child(crate::ui::client_titlebar(
                    window,
                    self.visible,
                    chat_mode,
                    cx.listener(|workspace, _: &ClickEvent, _, cx| {
                        workspace.toggle_sessions_panel(cx);
                    }),
                    cx.listener(|workspace, _: &KeyDownEvent, _, cx| {
                        workspace.toggle_sessions_panel(cx);
                    }),
                ));
        }
        let mut body = div().relative().flex_1().min_h(px(0.)).flex().flex_row();
        // A gaveta aberta é o único chrome à esquerda. Recolhida, sobra o
        // trilho compacto com os pontos de status e as configurações. No modo
        // chat não existe nenhum dos dois.
        if !self.visible && !chat_mode {
            body = body.child(self.rail(cx, !has_titlebar));
        }
        // A gaveta encaixa ao lado da conversa (a conversa reflui) sempre que
        // houver espaço mínimo para painel + conversa; só flutua por cima em
        // janelas minúsculas.
        let drawer_floats = f32::from(window.bounds().size.width) < theme::PANEL_MIN_WIDTH;
        let left_chrome = if chat_mode {
            0.
        } else if self.visible && !drawer_floats {
            self.nav_width
        } else if !self.visible {
            theme::RAIL_WIDTH
        } else {
            0.
        };
        self.conversations[self.active]
            .state
            .update(cx, |state, _| state.left_chrome = left_chrome);
        let mut floating_drawer = None;
        if self.visible && !chat_mode {
            let drawer = crate::ui::motion::panel(self.navigation(window, cx), "navigation-enter", false);
            if drawer_floats {
                floating_drawer = Some(drawer.into_any_element());
            } else {
                body = body.child(drawer);
            }
        }
        let active = self.conversations[self.active].state.read(cx);
        let active_chat = self.conversations[self.active].chat;
        let mut preferences = self.preferences.clone();
        // UI por conversa: o que varia por sessão é guardado pelo caminho do
        // arquivo da sessão; conversa sem arquivo (ainda não salva pelo Pi)
        // continua atualizando os padrões globais. Navegação é geometria da
        // janela, não da conversa, e segue global.
        let active_path = self.conversations[self.active]
            .path
            .as_deref()
            .map(session_ui_path)
            .or_else(|| {
                active
                    .session
                    .file
                    .as_ref()
                    .map(|file| session_ui_path(std::path::Path::new(file)))
            });
        if let Some(path) = active_path {
            record_session_ui(
                &mut preferences,
                &path,
                active.inspector_initialized.then_some(active.sidebar),
                Some(active.show_thinking),
            );
        } else if !active_chat {
            if active.inspector_initialized {
                preferences.details_open = Some(active.sidebar);
            }
            preferences.show_thinking = Some(active.show_thinking);
        }
        preferences.session_filter = self.filter;
        preferences.navigation_open = Some(self.visible);
        preferences.navigation_width = Some(self.nav_width);
        preferences.generated_titles = active.generated_titles;
        preferences.collapsed_projects = self.collapsed.clone();
        // A conversa de chat não é um projeto: não vira último projeto, último
        // arquivo nem entra nos recentes que o menu "Nova" oferece.
        if !active_chat {
            // Sessão sem pasta (#322) não apaga o último projeto/recentes:
            // só a sessão restaurável (arquivo) é dela.
            if let Some(cwd) = &active.cwd {
                preferences.last_project = Some(cwd.clone());
                preferences.remember_project(cwd);
            }
            preferences.last_session = active.session.file.as_ref().map(PathBuf::from);
        } else if let Some(file) = active.session.file.as_ref() {
            // Última conversa de chat vai para o campo próprio: `last_session`
            // e `recent_projects` continuam sendo só de projeto.
            preferences.last_chat_session = Some(PathBuf::from(file));
        }
        let bounds = window.bounds();
        preferences.window_size =
            Some([f32::from(bounds.size.width), f32::from(bounds.size.height)]);
        if preferences != self.preferences {
            crate::preferences::save(preferences.clone());
            self.preferences = preferences;
        }
        // A lista de modelos chega do Pi de forma assíncrona: se as configurações
        // já estiverem abertas, mantém a cópia delas atualizada.
        if let Some(settings) = self.settings.clone() {
            if settings.read(cx).open {
                let models: Vec<(String, String)> = active
                    .models
                    .iter()
                    .map(|model| (model.provider.clone(), model.id.clone()))
                    .collect();
                if models != self.settings_models {
                    self.settings_models = models.clone();
                    settings.update(cx, |settings, cx| settings.set_models(models, cx));
                }
            }
        }
        let opening_view = self
            .opening
            .as_ref()
            .filter(|opening| opening.path.is_some())
            .map(|opening| {
                crate::ui::opening_session_view(&opening.cwd, opening.title.as_deref())
                    .into_any_element()
            });
        let main_view = opening_view.unwrap_or_else(|| state.into_any_element());
        root = root.child(
            body.child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .h_full()
                    .child(crate::ui::motion::reveal(
                        div().size_full().overflow_hidden().child(main_view),
                        ElementId::NamedInteger("conversation-enter".into(), self.active as u64),
                    )),
            )
            .when_some(floating_drawer, |body, drawer| {
                body.child(
                    div()
                        .id("drawer-dismiss")
                        .absolute()
                        .top(px(0.))
                        .bottom(px(0.))
                        .left(px(0.))
                        .right(px(0.))
                        .bg(theme::wash(theme::bg(), 0.35))
                        .on_click(cx.listener(|workspace, _: &ClickEvent, _, cx| {
                            workspace.visible = false;
                            workspace.nav_user_choice = true;
                            cx.notify();
                        })),
                )
                .child(
                    div()
                        .absolute()
                        .top(px(0.))
                        .bottom(px(0.))
                        .left(px(0.))
                        .shadow(theme::shadow_overlay())
                        .child(drawer),
                )
            }),
        );
        self.refresh_content_search_scope(cx);
        self.resolve_search_jump(cx);
        if let Some(panel) = self.content_search_panel(cx) {
            root = root.child(panel);
        }
        // Divisória do painel de sessões: arrastar redimensiona (só encaixada).
        if self.visible && !drawer_floats && !chat_mode {
            root = root.child(
                div()
                    .id("nav-resize-handle")
                    .absolute()
                    .left(px(self.nav_width))
                    .top(px(0.))
                    .bottom(px(0.))
                    .w(px(6.))
                    .cursor(CursorStyle::ResizeLeftRight)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|workspace, event: &MouseDownEvent, _, cx| {
                            workspace.resizing_nav =
                                Some((f32::from(event.position.x), workspace.nav_width));
                            cx.notify();
                        }),
                    ),
            );
        }
        if let Some(cards) = self.notification_cards(cx) {
            root = root.child(cards);
        }
        if let Some(settings) = &self.settings {
            if settings.read(cx).open {
                root = root.child(settings.clone());
            }
        }
        if self.session_menu.is_some() {
            let missing = self.session_menu.as_ref().is_some_and(|menu| {
                matches!(menu.target, SessionTarget::Live(_))
                    && self.target_index(&menu.target).is_none()
            });
            if missing || !self.visible || chat_mode || self.blocking_confirmation() || settings_open {
                self.dismiss_session_menu(window, cx);
            } else {
                if !self.session_menu_focus.is_focused(window) {
                    self.session_menu_focus.focus(window, cx);
                }
                if let Some(menu) = self.session_menu_element(window, cx) {
                    root = root.child(menu);
                }
            }
        }
        if self.folder_menu.is_some() {
            let flat = self.preferences.session_layout == SessionLayout::Flat;
            if flat || !self.visible || chat_mode || self.blocking_confirmation() || settings_open {
                self.dismiss_folder_menu(window, cx);
            } else {
                if !self.folder_menu_focus.is_focused(window) {
                    self.folder_menu_focus.focus(window, cx);
                }
                if let Some(menu) = self.folder_menu_element(window, cx) {
                    root = root.child(menu);
                }
            }
        }
        if self.new_session_menu.is_some() {
            if !self.visible || chat_mode || self.blocking_confirmation() || settings_open {
                self.dismiss_new_session_menu(window, cx);
            } else {
                if !self.new_session_menu_focus.is_focused(window) {
                    self.new_session_menu_focus.focus(window, cx);
                }
                if let Some(menu) = self.new_session_menu_element(window, cx) {
                    root = root.child(menu);
                }
            }
        }
        if self.pending_delete.is_some() {
            if !self.confirm_focus.is_focused(window) {
                self.confirm_focus.focus(window, cx);
            }
            if let Some(confirmation) = self.delete_confirmation_element(window, cx) {
                root = root.child(confirmation);
            }
        }
        if self.confirm_close {
            if !self.confirm_focus.is_focused(window) {
                self.confirm_focus.focus(window, cx);
            }
            let target = self.close_target;
            root = root.child(
                div()
                    .occlude()
                    .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
                    .absolute()
                    .inset(px(0.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .track_focus(&self.confirm_focus)
                    .on_action(
                        cx.listener(|workspace, _: &crate::ui::Dismiss, window, cx| {
                            workspace.confirm_close = false;
                            workspace.select(workspace.active, window, cx);
                        }),
                    )
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .bg(theme::scrim()).backdrop_blur(px(theme::SCRIM_BLUR))
                    .child(
                        div()
                            .w(px(420.))
                            .p(px(theme::S5))
                            .rounded(theme::r_surface())
                            .border_1()
                            .border_color(theme::line_strong())
                            .bg(theme::surface())
                            .shadow(theme::shadow_overlay())
                            .flex()
                            .flex_col()
                            .gap(px(theme::S4))
                            .child(
                                div()
                                    .text_size(px(theme::modal_title()))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme::text())
                                    .child("Tarefas em execução"),
                            )
                            .child(
                                div()
                                    .text_size(px(theme::text_sm()))
                                    .line_height(px(theme::text_sm_line()))
                                    .text_color(theme::dim())
                                    .child(
                                        "Fechar agora interrompe os processos do Pi destas sessões.",
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .justify_end()
                                    .gap(px(theme::S2))
                                    .child(
                                        div()
                                            .id("cancel-workspace-close")
                                            .px(px(theme::S3))
                                            .py(px(theme::S1 + 3.))
                                            .rounded(theme::r_control())
                                            .border_1()
                                            .border_color(theme::line_strong())
                                            .text_size(px(theme::text_sm()))
                                            .text_color(theme::dim())
                                            .cursor_pointer()
                                            .hover(|s| {
                                                s.bg(theme::hover()).text_color(theme::text())
                                            })
                                            .child("Manter em execução")
                                            .on_click(cx.listener(
                                                |workspace, _: &ClickEvent, window, cx| {
                                                    workspace.confirm_close = false;
                                                    workspace.select(workspace.active, window, cx);
                                                },
                                            )),
                                    )
                                    .child(
                                        div()
                                            .id("confirm-workspace-close")
                                            .px(px(theme::S3))
                                            .py(px(theme::S1 + 3.))
                                            .rounded(theme::r_control())
                                            .border_1()
                                            .border_color(theme::line_strong())
                                            .text_size(px(theme::text_sm()))
                                            .text_color(theme::danger())
                                            .cursor_pointer()
                                            .hover(|s| {
                                                s.bg(theme::wash(theme::failure(), 0.12))
                                                    .border_color(theme::line_strong())
                                            })
                                            .child("Interromper e fechar")
                                            .on_click(cx.listener(
                                                move |workspace, _: &ClickEvent, window, cx| {
                                                    workspace.confirm_close = false;
                                                    if let Some(id) = target {
                                                        if let Some(index) = workspace.target_index(&SessionTarget::Live(id)) {
                                                            workspace.close_conversation(index, window, cx);
                                                        }
                                                    } else {
                                                        window.remove_window();
                                                    }
                                                },
                                            )),
                                    ),
                            ),
                    ),
            );
        }
        if let Some((target, new_cwd)) = self.pending_folder_switch.clone() {
            if !self.confirm_focus.is_focused(window) {
                self.confirm_focus.focus(window, cx);
            }
            let folder = folder_of(&new_cwd);
            root = root.child(
                div()
                    .occlude()
                    .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
                    .absolute()
                    .inset(px(0.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .track_focus(&self.confirm_focus)
                    .on_action(cx.listener(|workspace, _: &crate::ui::Dismiss, window, cx| {
                        workspace.pending_folder_switch = None;
                        workspace.select(workspace.active, window, cx);
                    }))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .bg(theme::scrim())
                    .backdrop_blur(px(theme::SCRIM_BLUR))
                    .child(
                        div()
                            .w(px(420.))
                            .p(px(theme::S5))
                            .rounded(theme::r_surface())
                            .border_1()
                            .border_color(theme::line_strong())
                            .bg(theme::surface())
                            .shadow(theme::shadow_overlay())
                            .flex()
                            .flex_col()
                            .gap(px(theme::S4))
                            .child(
                                div()
                                    .text_size(px(theme::modal_title()))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme::text())
                                    .child("Trocar a pasta desta sessão?"),
                            )
                            .child(
                                div()
                                    .text_size(px(theme::text_sm()))
                                    .line_height(px(theme::text_sm_line()))
                                    .text_color(theme::dim())
                                    .child(format!(
                                        "O Pi será reiniciado como uma sessão nova em {folder}. A conversa atual continua salva no histórico da pasta anterior e o rascunho do composer fica."
                                    )),
                            )
                            .child(
                                div()
                                    .flex()
                                    .justify_end()
                                    .gap(px(theme::S2))
                                    .child(
                                        div()
                                            .id("cancel-folder-switch")
                                            .test_probe(|| "cancel-folder-switch".into(), || serde_json::json!({}))
                                            .px(px(theme::S3))
                                            .py(px(theme::S1 + 3.))
                                            .rounded(theme::r_control())
                                            .border_1()
                                            .border_color(theme::line_strong())
                                            .text_size(px(theme::text_sm()))
                                            .text_color(theme::dim())
                                            .cursor_pointer()
                                            .hover(|s| s.bg(theme::hover()).text_color(theme::text()))
                                            .on_click(cx.listener(|workspace, _: &ClickEvent, window, cx| {
                                                workspace.pending_folder_switch = None;
                                                workspace.select(workspace.active, window, cx);
                                            }))
                                            .child("Manter esta pasta"),
                                    )
                                    .child(
                                        div()
                                            .id("confirm-folder-switch")
                                            .test_probe(|| "confirm-folder-switch".into(), || serde_json::json!({}))
                                            .px(px(theme::S3))
                                            .py(px(theme::S1 + 3.))
                                            .rounded(theme::r_control())
                                            .border_1()
                                            .border_color(theme::line_strong())
                                            .text_size(px(theme::text_sm()))
                                            .text_color(theme::accent())
                                            .cursor_pointer()
                                            .hover(|s| s.bg(theme::hover()).border_color(theme::line_strong()))
                                            .on_click(cx.listener(move |workspace, _: &ClickEvent, _, cx| {
                                                workspace.pending_folder_switch = None;
                                                if let Some(index) = workspace.conversations.iter().position(|c| c.state.entity_id() == target) {
                                                    workspace.perform_folder_assignment(index, new_cwd.clone(), true, cx);
                                                }
                                            }))
                                            .child("Trocar e reiniciar o Pi"),
                                    ),
                            ),
                    ),
            );
        }
        // Last painted child delimits a complete observation frame. Deferred
        // menus paint after regular children, so the frame marker is deferred
        // with maximum priority to capture every popup in the same frame.
        if crate::ui::test_probe::active() {
            let active = self.conversations[self.active].state.read(cx);
            let frame_data = serde_json::json!({
                "project": active.cwd,
                "folderless": active.cwd.is_none(),
                "folder_switch_confirming": self.pending_folder_switch.is_some(),
                "draft": active.editor.read(cx).text(cx),
                "executing": active.is_executing(),
                "nav_query": self.query.read(cx).text(cx),
                "confirming_close": self.confirm_close,
                "session_menu": self.session_menu.is_some(),
                "folder_menu": self.folder_menu.is_some(),
                "new_session_menu": self.new_session_menu.is_some(),
                "context_menu": active.context_menu.is_some(),
                "undo_sessions": self.undo_delete.as_ref().map(|undo| undo.items.len()),
            });
            root = root.child(
                deferred(
                    div()
                        .absolute()
                        .inset(px(0.))
                        .test_probe(|| "frame".into(), move || frame_data),
                )
                .with_priority(usize::MAX),
            );
        }
        root
    }
}

fn drop_from_catalog(catalog: &mut Vec<SessionInfo>, path: &std::path::Path) {
    catalog.retain(|info| info.path.as_path() != path);
}

fn add_to_catalog(catalog: &mut Vec<SessionInfo>, info: SessionInfo) {
    catalog.retain(|entry| entry.path != info.path);
    catalog.push(info);
    catalog.sort_by(|a, b| b.modified.cmp(&a.modified).then(a.path.cmp(&b.path)));
}

/// Chave do grupo de uma conversa na navegação (#322): sem pasta vira o
/// caminho vazio, que nenhum cwd real tem — o grupo "Sem pasta" mora aí
/// sem tocar o mapa de colapsados nem a ordem de projetos.
fn folder_group_key(cwd: Option<&std::path::Path>) -> PathBuf {
    cwd.map(|path| path.to_path_buf()).unwrap_or_default()
}

/// Nome curto de um projeto: o nome da pasta, ou o caminho inteiro.
fn folder_of(cwd: &std::path::Path) -> String {
    cwd.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| cwd.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::{
        add_to_catalog, attention_summary, drop_from_catalog, filter_counts, nav_new_session_cwd,
        nav_position, new_session_project_choices, record_session_ui, row_key, select_item,
        session_spawn_args, session_ui_path, sort_session_rows, NavEntry, SessionFilter,
        SessionSignals,
    };
    use super::{
        compare_projects, folder_group_key, sort_project_groups, ProjectOrder, ProjectRank,
        SessionOrder,
    };
    use super::{folder_delete_blocker, restore_failure_message, session_folders, DeletedItem};
    use crate::preferences::{Preferences, SessionUi};
    use crate::sessions::SessionInfo;
    use std::path::Path;
    use std::{collections::BTreeSet, path::PathBuf};

    #[test]
    fn folderless_conversations_group_under_the_empty_key() {
        // (#322) O grupo "Sem pasta" é o caminho vazio: não colide com
        // pasta real nenhuma e não entra em recentes/colapsados de projeto.
        assert_eq!(folder_group_key(None), PathBuf::new());
        assert_eq!(
            folder_group_key(Some(Path::new("/projects/alfa"))),
            PathBuf::from("/projects/alfa")
        );
    }

    #[test]
    fn spawn_args_fork_never_mix_with_session() {
        let base = vec!["--model".to_string(), "test".to_string()];
        let source = Path::new("/agent/sessions/Beta.jsonl");
        let target = Path::new("/agent/sessions/Alfa.jsonl");
        let fork = session_spawn_args(&base, None, Some(source));
        assert_eq!(
            fork,
            vec![
                "--model".to_string(),
                "test".to_string(),
                "--fork".to_string(),
                source.to_string_lossy().into_owned(),
            ]
        );
        assert!(!fork.iter().any(|flag| flag == "--session"));
        let saved = session_spawn_args(&base, Some(target), None);
        assert_eq!(
            saved,
            vec![
                "--model".to_string(),
                "test".to_string(),
                "--session".to_string(),
                target.to_string_lossy().into_owned(),
            ]
        );
        let both = session_spawn_args(&base, Some(target), Some(source));
        assert!(both.iter().any(|flag| flag == "--fork"));
        assert!(!both.iter().any(|flag| flag == "--session"));
        assert_eq!(session_spawn_args(&base, None, None), base);
    }

    fn info(path: &str, modified: u64) -> SessionInfo {
        SessionInfo {
            path: PathBuf::from(path),
            cwd: PathBuf::from("/project"),
            title: path.into(),
            named: false,
            modified: std::time::UNIX_EPOCH + std::time::Duration::from_secs(modified),
            scan: Default::default(),
        }
    }

    #[test]
    fn record_session_ui_writes_only_the_targeted_fields_and_sessions() {
        let mut preferences = Preferences {
            details_open: Some(false),
            ..Default::default()
        };
        preferences.session_ui.insert(
            PathBuf::from("/s/a.jsonl"),
            SessionUi {
                details_open: Some(true),
                show_thinking: Some(true),
            },
        );
        // Sessão sem entrada ganha uma; campo não informado não é escrito.
        record_session_ui(&mut preferences, Path::new("/s/b.jsonl"), None, Some(false));
        assert_eq!(
            preferences.session_ui.get(Path::new("/s/b.jsonl")),
            Some(&SessionUi {
                details_open: None,
                show_thinking: Some(false),
            })
        );
        // Informar só detalhes não apaga o raciocínio já guardado.
        record_session_ui(&mut preferences, Path::new("/s/b.jsonl"), Some(true), None);
        assert_eq!(
            preferences.session_ui.get(Path::new("/s/b.jsonl")),
            Some(&SessionUi {
                details_open: Some(true),
                show_thinking: Some(false),
            })
        );
        // As outras sessões e o padrão global ficam intactos.
        assert_eq!(
            preferences.session_ui.get(Path::new("/s/a.jsonl")),
            Some(&SessionUi {
                details_open: Some(true),
                show_thinking: Some(true),
            })
        );
        assert_eq!(preferences.details_open, Some(false));
    }

    #[test]
    fn session_ui_round_trips_through_state_json_and_restores_each_session() {
        let mut preferences = Preferences {
            details_open: Some(false),
            show_thinking: Some(false),
            ..Default::default()
        };
        record_session_ui(
            &mut preferences,
            Path::new("/s/a.jsonl"),
            Some(true),
            Some(true),
        );
        record_session_ui(&mut preferences, Path::new("/s/b.jsonl"), None, Some(false));
        let bytes = serde_json::to_vec(&preferences).unwrap();
        let restored: Preferences = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(restored, preferences);
        assert_eq!(
            restored.session_overrides(Some(Path::new("/s/a.jsonl"))),
            (Some(true), Some(true)),
            "cada sessão restaura os seus valores"
        );
        assert_eq!(
            restored.session_overrides(Some(Path::new("/s/b.jsonl"))),
            (Some(false), Some(false)),
            "campo ausente na sessão herda o global"
        );
        assert_eq!(
            restored.session_overrides(Some(Path::new("/s/nova.jsonl"))),
            (Some(false), Some(false)),
            "sessão sem entrada usa os globais"
        );
        assert_eq!(
            restored.session_overrides(None),
            (Some(false), Some(false)),
            "conversa sem caminho usa só os globais"
        );
    }

    #[cfg(unix)]
    #[test]
    fn session_ui_path_write_and_read_agree_for_symlinked_session_path() {
        // Diretório único: id do processo + nanos do relógio, sem dependências.
        let base = std::env::temp_dir().join(format!(
            "dish-session-ui-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|elapsed| elapsed.subsec_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir(&base).unwrap();
        let real = base.join("a.jsonl");
        std::fs::write(&real, b"{}\n").unwrap();
        let link = base.join("link.jsonl");
        std::os::unix::fs::symlink(&real, &link).unwrap();

        // A gravação usa o caminho do symlink e a leitura o caminho real: os
        // dois passam pelo mesmo helper, então a entrada é achada. Sem a
        // normalização na gravação, a chave crua do symlink não bateria.
        let mut preferences = Preferences::default();
        record_session_ui(&mut preferences, &session_ui_path(&link), Some(true), None);
        assert_eq!(
            preferences.session_overrides(Some(session_ui_path(&real).as_path())),
            (Some(true), None),
            "caminho gravado pelo helper é lido pelo helper, mesmo com symlink"
        );
        // A entrada ficou na sessão certa, não virou padrão global.
        assert_eq!(
            preferences.session_overrides(Some(Path::new("/outra/sessao.jsonl"))),
            (None, None),
            "sessão sem entrada usa os globais"
        );

        std::fs::remove_file(&link).unwrap();
        std::fs::remove_file(&real).unwrap();
        std::fs::remove_dir(&base).unwrap();
    }

    #[test]
    fn session_folders_group_catalog_by_project() {
        let mut other = info("/s/b.jsonl", 30);
        other.cwd = PathBuf::from("/other");
        let catalog = vec![info("/s/a.jsonl", 10), other, info("/s/c.jsonl", 20)];
        let folders = session_folders(&catalog, &[]);
        assert_eq!(folders.len(), 2);
        assert_eq!(folders[0].cwd, PathBuf::from("/other"));
        assert_eq!(folders[1].cwd, PathBuf::from("/project"));
        assert_eq!(folders[1].count, 2);
        assert_eq!(folders[1].bytes, 0);
        assert_eq!(
            folders[1].last,
            std::time::UNIX_EPOCH + std::time::Duration::from_secs(20)
        );
        assert!(!folders[1].open && !folders[1].running);
    }

    #[test]
    fn session_folders_detect_open_and_running_conversations() {
        let catalog = vec![info("/s/a.jsonl", 10)];
        let by_cwd = session_folders(&catalog, &[(None, PathBuf::from("/project"), false)]);
        assert!(by_cwd[0].open && !by_cwd[0].running);
        // A conversa pode estar em outra pasta; o arquivo ainda é desta.
        let by_path = session_folders(
            &catalog,
            &[(
                Some(PathBuf::from("/s/a.jsonl")),
                PathBuf::from("/elsewhere"),
                true,
            )],
        );
        assert!(by_path[0].open && by_path[0].running);
        let unrelated = session_folders(&catalog, &[(None, PathBuf::from("/elsewhere"), true)]);
        assert!(!unrelated[0].open && !unrelated[0].running);
    }

    #[test]
    fn folder_delete_blocker_refuses_open_closing_busy_or_empty_folders() {
        let folder = PathBuf::from("/project");
        let paths = vec![PathBuf::from("/s/a.jsonl")];
        let none = BTreeSet::new();
        assert_eq!(
            folder_delete_blocker(&folder, &paths, &[], &[], &none),
            None
        );
        assert!(folder_delete_blocker(
            &folder,
            &paths,
            &[(None, folder.clone(), false)],
            &[],
            &none
        )
        .is_some_and(|reason| reason.starts_with("Feche")));
        assert!(
            folder_delete_blocker(&folder, &paths, &[], &[Some(paths[0].clone())], &none)
                .is_some_and(|reason| reason.starts_with("Pi ainda"))
        );
        assert!(folder_delete_blocker(&folder, &paths, &[], &[None], &none)
            .is_some_and(|reason| reason.starts_with("Pi ainda")));
        let busy: BTreeSet<PathBuf> = paths.iter().cloned().collect();
        assert_eq!(
            folder_delete_blocker(&folder, &paths, &[], &[], &busy),
            Some("Exclusão em andamento.")
        );
        assert_eq!(
            folder_delete_blocker(&folder, &[], &[], &[], &none),
            Some("Nenhuma sessão nesta pasta.")
        );
        // Outra pasta encerrando não bloqueia esta.
        assert_eq!(
            folder_delete_blocker(
                &folder,
                &paths,
                &[],
                &[Some(PathBuf::from("/s/z.jsonl"))],
                &none
            ),
            None,
        );
    }

    #[test]
    fn restore_failure_message_names_files_left_in_trash() {
        let item = |path: &str| DeletedItem {
            info: info(path, 1),
            trashed: PathBuf::from("/trash/x"),
            pinned: false,
        };
        let exists = || std::io::Error::from(std::io::ErrorKind::AlreadyExists);
        assert_eq!(
            restore_failure_message(3, &[(item("/s/a.jsonl"), exists())]),
            "Restauradas 2 de 3 sessões. Não voltaram: a.jsonl (já existe um arquivo no caminho original)",
        );
        let denied = std::io::Error::new(std::io::ErrorKind::PermissionDenied, "acesso negado");
        assert!(restore_failure_message(2, &[(item("/s/b.jsonl"), denied)])
            .contains("b.jsonl (acesso negado)"));
        assert!(
            restore_failure_message(1, &[(item("/s/a.jsonl"), exists())])
                .starts_with("Não foi possível restaurar: já existe")
        );
    }

    #[test]
    fn lifecycle_distinguishes_current_open_and_saved_without_activity() {
        assert_eq!(super::lifecycle_label(true, true), "Atual");
        assert_eq!(super::lifecycle_label(true, false), "Aberta");
        assert_eq!(super::lifecycle_label(false, false), "Salva");
    }

    #[test]
    fn delayed_live_action_keeps_identity_when_an_earlier_session_closes() {
        let first = gpui::EntityId::from(0x1_0000_0001_u64);
        let second = gpui::EntityId::from(0x1_0000_0002_u64);
        let target = super::SessionTarget::Live(second);
        assert_eq!(
            super::resolve_session_target(&target, [(first, None), (second, None)].into_iter()),
            Some(1)
        );
        assert_eq!(
            super::resolve_session_target(&target, [(second, None)].into_iter()),
            Some(0)
        );
        assert_eq!(
            super::resolve_session_target(&target, [(first, None)].into_iter()),
            None
        );
    }

    #[test]
    fn saved_action_resolves_a_file_that_became_live_after_menu_opened() {
        let path = PathBuf::from("/beta.jsonl");
        let target = super::SessionTarget::Saved(path.clone());
        let id = gpui::EntityId::from(0x1_0000_0001_u64);
        assert_eq!(
            super::resolve_session_target(&target, [(id, Some(path.as_path()))].into_iter()),
            Some(0)
        );
        assert_eq!(
            super::resolve_session_target(&target, [(id, None)].into_iter()),
            None
        );
    }

    #[test]
    fn stale_catalog_snapshot_cannot_resurrect_a_trashed_session() {
        assert!(super::catalog_snapshot(
            vec![info("/deleted.jsonl", 1)],
            3,
            4,
            &Default::default()
        )
        .is_none());
    }

    #[test]
    fn catalog_snapshot_fences_paths_while_shutdown_and_trash_are_pending() {
        let deleting = [PathBuf::from("/pending.jsonl")].into_iter().collect();
        let snapshot = super::catalog_snapshot(
            vec![info("/pending.jsonl", 2), info("/other.jsonl", 1)],
            3,
            3,
            &deleting,
        )
        .unwrap();
        assert_eq!(snapshot.len(), 1);
        assert_eq!(snapshot[0].path, PathBuf::from("/other.jsonl"));
    }

    #[test]
    fn opening_saved_session_preserves_its_position_during_interaction() {
        let saved = info("/middle.jsonl", 2);
        let mut rows = vec![
            (
                "first".into(),
                None,
                Some(0),
                std::time::UNIX_EPOCH,
                std::time::UNIX_EPOCH,
            ),
            (
                saved.title.clone(),
                Some(saved.clone()),
                None,
                saved.modified,
                saved.modified,
            ),
            (
                "last".into(),
                None,
                Some(1),
                std::time::UNIX_EPOCH,
                std::time::UNIX_EPOCH,
            ),
        ];
        let mut previous = rows.iter().map(row_key).collect::<Vec<_>>();
        let (old, new) = super::promote_session_row(&mut previous, &saved.path, 2);
        assert_eq!(old, "saved-/middle.jsonl");
        assert_eq!(new, "live-2");
        rows[1].1 = None;
        rows[1].2 = Some(2);
        // Freeze applies while the mouse remains over the row just clicked.
        sort_session_rows(&mut rows, &previous, true, SessionOrder::Activity, |_| {
            false
        });
        assert_eq!(
            rows.iter().map(row_key).collect::<Vec<_>>(),
            ["live-0", "live-2", "live-1"]
        );
        // Once interaction ends, normal activity ordering still applies.
        sort_session_rows(&mut rows, &previous, false, SessionOrder::Activity, |_| {
            false
        });
        assert_eq!(row_key(&rows[0]), "live-2");
    }

    #[test]
    fn row_order_has_stable_ties_and_freezes_during_interaction() {
        use std::time::{Duration, UNIX_EPOCH};
        let old = UNIX_EPOCH + Duration::from_secs(1);
        let recent = UNIX_EPOCH + Duration::from_secs(2);
        let mut rows = vec![
            ("b".into(), None, Some(1), old, old),
            ("a".into(), None, Some(0), old, old),
        ];
        sort_session_rows(&mut rows, &[], false, SessionOrder::Activity, |_| false);
        assert_eq!(
            rows.iter().map(row_key).collect::<Vec<_>>(),
            ["live-0", "live-1"]
        );
        let previous = rows.iter().map(row_key).collect::<Vec<_>>();
        rows[1].3 = recent;
        rows.push(("c".into(), None, Some(2), recent, recent));
        sort_session_rows(&mut rows, &previous, true, SessionOrder::Activity, |_| {
            false
        });
        assert_eq!(
            rows.iter().map(row_key).collect::<Vec<_>>(),
            ["live-0", "live-1", "live-2"]
        );
        sort_session_rows(&mut rows, &previous, false, SessionOrder::Activity, |_| {
            false
        });
        assert_eq!(
            rows.iter().map(row_key).collect::<Vec<_>>(),
            ["live-1", "live-2", "live-0"]
        );
    }

    fn project_rank(running: bool, needs_input: bool, seconds: u64) -> ProjectRank {
        ProjectRank {
            running,
            needs_input,
            latest: std::time::UNIX_EPOCH + std::time::Duration::from_secs(seconds),
        }
    }

    fn project(path: &str) -> PathBuf {
        PathBuf::from(path)
    }

    fn group_names(groups: &[(PathBuf, ProjectRank, ())]) -> Vec<String> {
        groups
            .iter()
            .map(|(path, _, _)| super::folder_of(path))
            .collect()
    }

    #[test]
    fn project_groups_put_running_before_input_before_recent_activity() {
        let mut groups = vec![
            (project("/idle"), project_rank(false, false, 9), ()),
            (project("/input"), project_rank(false, true, 1), ()),
            (project("/running"), project_rank(true, false, 0), ()),
        ];
        sort_project_groups(&mut groups, &[], false, ProjectOrder::Activity);
        assert_eq!(group_names(&groups), ["running", "input", "idle"]);
    }

    #[test]
    fn project_group_ties_fall_back_to_the_path() {
        let rank = project_rank(false, false, 3);
        let mut groups = vec![(project("/b"), rank, ()), (project("/a"), rank, ())];
        sort_project_groups(&mut groups, &[], false, ProjectOrder::Activity);
        assert_eq!(group_names(&groups), ["a", "b"]);
    }

    #[test]
    fn project_order_by_name_uses_the_folder_not_the_path() {
        let rank = project_rank(false, false, 1);
        let mut groups = vec![
            (project("/z/alpha"), rank, ()),
            (project("/a/beta"), rank, ()),
        ];
        sort_project_groups(&mut groups, &[], false, ProjectOrder::Name);
        assert_eq!(group_names(&groups), ["alpha", "beta"]);
        let alpha = project("/z/alpha");
        let beta = project("/a/beta");
        assert_eq!(
            compare_projects(
                (alpha.as_path(), &rank),
                (beta.as_path(), &rank),
                ProjectOrder::Name
            ),
            std::cmp::Ordering::Less
        );
    }

    #[test]
    fn interacting_freezes_the_previous_project_order_even_when_the_rank_changes() {
        let mut groups = vec![
            (project("/a"), project_rank(false, false, 1), ()),
            (project("/b"), project_rank(false, false, 1), ()),
        ];
        let previous = vec![groups[1].0.clone(), groups[0].0.clone()];
        // `a` começa a executar, mas a lista não pode se mexer sob o ponteiro.
        groups[0].1 = project_rank(true, false, 0);
        sort_project_groups(&mut groups, &previous, true, ProjectOrder::Activity);
        assert_eq!(group_names(&groups), ["b", "a"]);
        sort_project_groups(&mut groups, &previous, false, ProjectOrder::Activity);
        assert_eq!(group_names(&groups), ["a", "b"]);
    }

    fn row(title: &str, live: usize, activity: u64, completed: u64) -> super::SessionRow {
        (
            title.into(),
            None,
            Some(live),
            std::time::UNIX_EPOCH + std::time::Duration::from_secs(activity),
            std::time::UNIX_EPOCH + std::time::Duration::from_secs(completed),
        )
    }

    fn row_keys(rows: &[super::SessionRow]) -> Vec<String> {
        rows.iter().map(row_key).collect()
    }

    #[test]
    fn pinned_rows_stay_first_in_every_order() {
        for order in [
            SessionOrder::Activity,
            SessionOrder::Completed,
            SessionOrder::Name,
        ] {
            let mut rows = vec![row("b", 1, 10, 1), row("a", 0, 20, 2), row("c", 2, 30, 3)];
            sort_session_rows(&mut rows, &[], false, order, |row| row.2 == Some(2));
            assert_eq!(row_key(&rows[0]), "live-2", "fixada primeiro em {order:?}");
        }
    }

    #[test]
    fn completed_order_uses_the_completion_time() {
        let mut rows = vec![row("a", 0, 1, 30), row("b", 1, 2, 20), row("c", 2, 3, 10)];
        sort_session_rows(&mut rows, &[], false, SessionOrder::Completed, |_| false);
        assert_eq!(row_keys(&rows), ["live-0", "live-1", "live-2"]);
        sort_session_rows(&mut rows, &[], false, SessionOrder::Activity, |_| false);
        assert_eq!(row_keys(&rows), ["live-2", "live-1", "live-0"]);
    }

    #[test]
    fn name_order_compares_titles_case_insensitively() {
        let mut rows = vec![
            row("Gama", 0, 3, 3),
            row("alfa", 1, 2, 2),
            row("beta", 2, 1, 1),
        ];
        sort_session_rows(&mut rows, &[], false, SessionOrder::Name, |_| false);
        assert_eq!(row_keys(&rows), ["live-1", "live-2", "live-0"]);
    }

    #[test]
    fn attention_counts_are_compact_and_do_not_hide_real_counts() {
        assert_eq!(attention_summary(0, 1), "1 nova");
        assert_eq!(attention_summary(2, 3), "2 pend. · 3 novas");
        assert_eq!(attention_summary(1, 0), "1 pend.");
    }

    #[test]
    fn running_filter_excludes_open_but_inactive_sessions() {
        assert!(!SessionSignals::default().matches(SessionFilter::Running));
        assert!(SessionSignals {
            running: true,
            ..Default::default()
        }
        .matches(SessionFilter::Running));
    }

    #[test]
    fn attention_signals_do_not_imply_running() {
        let signals = SessionSignals {
            needs_input: true,
            unread: true,
            queued: 2,
            ..Default::default()
        };
        assert!(!signals.matches(SessionFilter::Running));
        assert!(signals.needs_input && signals.unread);
        assert_eq!(signals.queued, 2);
    }

    #[test]
    fn nav_highlight_follows_the_selected_entry() {
        let entries = [
            NavEntry::Open(0),
            NavEntry::Saved(PathBuf::from("/a.jsonl")),
            NavEntry::Open(1),
        ];
        assert_eq!(nav_position(&entries, &NavEntry::Open(1)), Some(2));
        assert_eq!(
            nav_position(&entries, &NavEntry::Saved(PathBuf::from("/a.jsonl"))),
            Some(1)
        );
        assert_eq!(
            nav_position(&entries, &NavEntry::Saved(PathBuf::from("/b.jsonl"))),
            None
        );
    }

    #[test]
    fn new_session_from_search_uses_the_highlighted_sessions_folder() {
        let live = NavEntry::Open(2);
        assert_eq!(
            nav_new_session_cwd(
                &live,
                |index| (index == 2).then(|| PathBuf::from("/live/project")),
                |_| unreachable!("live row must not consult the catalog"),
            ),
            Some(PathBuf::from("/live/project"))
        );

        let saved = NavEntry::Saved(PathBuf::from("/sessions/beta.jsonl"));
        assert_eq!(
            nav_new_session_cwd(
                &saved,
                |_| unreachable!("saved row must not consult live conversations"),
                |path| {
                    (path == std::path::Path::new("/sessions/beta.jsonl"))
                        .then(|| PathBuf::from("/projects/beta"))
                },
            ),
            Some(PathBuf::from("/projects/beta"))
        );

        assert_eq!(
            nav_new_session_cwd(
                &saved,
                |_| None,
                |_| Some(PathBuf::from("/projects/beta")),
            ),
            Some(PathBuf::from("/projects/beta"))
        );
        assert_eq!(
            nav_new_session_cwd(
                &NavEntry::Saved(PathBuf::from("/sessions/gone.jsonl")),
                |_| None,
                |_| None,
            ),
            None
        );
    }

    #[test]
    fn new_session_menu_offers_active_recent_and_listed_folders_without_repeats() {
        let choices = new_session_project_choices(
            Some(std::path::Path::new("/projects/active")),
            &[
                PathBuf::from("/projects/recent"),
                PathBuf::from("/projects/active"),
                PathBuf::from("/projects/third"),
            ],
            &[
                PathBuf::from("/projects/listed"),
                PathBuf::from("/projects/recent"),
                PathBuf::from("/projects/active"),
            ],
        );
        assert_eq!(
            choices,
            vec![
                PathBuf::from("/projects/active"),
                PathBuf::from("/projects/recent"),
                PathBuf::from("/projects/third"),
                PathBuf::from("/projects/listed"),
            ]
        );
        // Sessão sem pasta (#322): nenhuma "ativa" inventada, ordem mantida.
        let folderless = new_session_project_choices(
            None,
            &[PathBuf::from("/projects/recent")],
            &[PathBuf::from("/projects/listed"), PathBuf::from("/projects/recent")],
        );
        assert_eq!(
            folderless,
            vec![PathBuf::from("/projects/recent"), PathBuf::from("/projects/listed")]
        );
    }

    #[test]
    fn filter_counts_include_attention_without_implying_running() {
        let signals = [
            SessionSignals {
                needs_input: true,
                ..Default::default()
            },
            SessionSignals {
                unread: true,
                ..Default::default()
            },
            SessionSignals {
                running: true,
                ..Default::default()
            },
            SessionSignals {
                saved: true,
                ..Default::default()
            },
        ];
        assert_eq!(filter_counts(&signals), [4, 1, 1, 1]);
    }

    #[test]
    fn selecting_removed_last_session_preserves_active_session() {
        let mut conversations = vec!["first", "second", "third"];
        let mut active = 2;
        conversations.remove(2);
        active = active.min(conversations.len() - 1);

        assert!(select_item(&mut conversations, &mut active, 2).is_none());
        assert_eq!(active, 1);
        assert_eq!(conversations[active], "second");
    }

    #[test]
    fn selecting_valid_session_updates_active_session() {
        let mut conversations = vec!["first", "second"];
        let mut active = 0;
        assert_eq!(
            select_item(&mut conversations, &mut active, 1),
            Some(&mut "second")
        );
        assert_eq!(active, 1);
    }

    #[test]
    fn selecting_empty_session_list_is_safe() {
        let mut conversations: Vec<()> = Vec::new();
        let mut active = 0;
        assert!(select_item(&mut conversations, &mut active, 0).is_none());
        assert_eq!(active, 0);
    }

    #[test]
    fn deleting_a_session_removes_it_from_the_catalog() {
        let mut catalog = vec![info("/a.jsonl", 1), info("/b.jsonl", 2)];
        drop_from_catalog(&mut catalog, std::path::Path::new("/a.jsonl"));
        assert_eq!(catalog.len(), 1);
        assert_eq!(catalog[0].path, PathBuf::from("/b.jsonl"));
    }

    #[test]
    fn undoing_a_delete_reinserts_the_session_in_order() {
        let mut catalog = vec![info("/a.jsonl", 1), info("/c.jsonl", 3)];
        add_to_catalog(&mut catalog, info("/b.jsonl", 2));
        assert_eq!(
            catalog
                .iter()
                .map(|info| info.path.clone())
                .collect::<Vec<_>>(),
            vec![
                PathBuf::from("/c.jsonl"),
                PathBuf::from("/b.jsonl"),
                PathBuf::from("/a.jsonl")
            ]
        );
    }
}
