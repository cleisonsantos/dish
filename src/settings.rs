use crate::mcp_status;
use crate::providers::local;
use crate::ui::test_probe::TestProbe;
use crate::{
    editor::{self, Editor},
    theme::{self, AppearanceMode, TextScale},
};
use gpui::{prelude::*, *};
use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, BTreeSet};
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Section {
    App,
    Appearance,
    Navigation,
    Providers,
    Models,
    Mcp,
    Sessions,
    Keys,
    About,
}

impl Section {
    pub const ALL: [Section; 9] = [
        Section::App,
        Section::Appearance,
        Section::Navigation,
        Section::Providers,
        Section::Models,
        Section::Mcp,
        Section::Sessions,
        Section::Keys,
        Section::About,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Section::App => "app",
            Section::Appearance => "appearance",
            Section::Navigation => "navigation",
            Section::Providers => "providers",
            Section::Models => "models",
            Section::Mcp => "mcp",
            Section::Sessions => "sessions",
            Section::Keys => "keys",
            Section::About => "about",
        }
    }

    pub fn from_id(id: &str) -> Option<Section> {
        Section::ALL.into_iter().find(|section| section.id() == id)
    }
}

fn section_id(section: Section) -> &'static str {
    section.id()
}

pub enum SettingsEvent {
    Closed,
    Preference(&'static str, bool),
    CompletionSoundVolume(u8),
    /// O usuário escolheu escuro, claro ou seguir o desktop.
    Appearance(AppearanceMode),
    /// O usuário escolheu um degrau de tamanho do texto.
    TextScale(TextScale),
    /// Ordem e agrupamento da lista de sessões.
    Navigation(crate::preferences::NavigationChoice),
    /// O usuário escolheu um tema do catálogo, por id.
    Theme(String),
    /// Abrir a pasta de temas do usuário no gerenciador de arquivos.
    OpenThemes,
    /// Um modelo passou a visível (`true`) ou oculto (`false`) no seletor.
    ModelVisibility(String, bool),
    /// Vários modelos de uma vez (toggle de provedor, ocultar todos).
    ModelsVisibility(Vec<String>, bool),
    /// Limpar todos os modelos ocultos.
    ShowAllModels,
    /// Trocar o executável do Pi escolhido.
    ChoosePi,
    /// Reabrir o assistente de primeiro uso (Configurações → Sobre / Pi).
    OpenPiSetup,
    /// Consultar o registro npm do Pi agora (ação manual, ignora a cadência).
    RequestPiCheck,
    /// Abrir o instalador oficial do Pi (ação manual).
    RequestPiUpdate,
    /// Pede ao Workspace a exclusão em lote das sessões desta pasta.
    /// Settings não toca em arquivo.
    DeleteFolderSessions(PathBuf),
    /// Desfazer o último lote excluído.
    UndoFolderDelete,
    /// Uma credencial de provedor foi adicionada ou removida no Pi.
    ///
    /// `catalog` é o estado lido do adaptador depois da mudança. As conversas
    /// abertas releem `get_available_models` e comparam essa lista com os
    /// provedores configurados; o processo do Pi não recalcula o snapshot
    /// sozinho. `None` quando o estado não pôde ser verificado.
    ProvidersChanged {
        catalog: Option<crate::providers::ProviderCatalog>,
    },
}
impl EventEmitter<SettingsEvent> for Settings {}

/// Uma pasta de projeto com sessões salvas pelo Pi.
#[derive(Clone, Debug, PartialEq)]
pub struct SessionFolder {
    pub cwd: PathBuf,
    pub count: usize,
    pub bytes: u64,
    pub last: std::time::SystemTime,
    pub open: bool,
    pub running: bool,
}

/// O que a seção Sessões mostra; quem calcula é o Workspace.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SessionsView {
    pub folders: Vec<SessionFolder>,
    /// Pasta em exclusão.
    pub deleting: Option<PathBuf>,
    /// Sessões do último lote ainda desfazíveis e se a restauração está em andamento.
    pub undo: Option<(usize, bool)>,
    pub notice: Option<String>,
}

/// Confirmação pendente de "Excluir todas as sessões desta pasta".
#[derive(Clone, Debug, PartialEq)]
struct FolderConfirm {
    cwd: PathBuf,
    /// Caixa "Entendi que os arquivos vão para a lixeira".
    checked: bool,
    /// O botão destrutivo tem o foco do teclado.
    confirm_selected: bool,
}

/// Estado da consulta ao Pi sobre provedores.
///
/// A leitura é somente leitura e roda fora da thread da interface: enquanto
/// responde, a tela diz que está consultando em vez de mostrar uma lista vazia
/// que pareceria "nenhum provedor" (issue #69).
#[derive(Clone)]
enum ProvidersView {
    /// Ainda não consultado nesta sessão.
    Idle,
    Loading,
    Ready(crate::providers::Snapshot),
    /// Sem Node, sem pacote do Pi ou consulta falhou.
    Unavailable(String),
}

/// Estado da leitura de `pi mcp list --json`; somente leitura.
#[derive(Clone)]
enum McpView {
    /// Ainda não consultado nesta sessão.
    Idle,
    /// Consultando; a leitura anterior continua visível (cache), se houver.
    Loading(Option<crate::mcp_status::McpStatus>),
    Ready(crate::mcp_status::McpStatus),
    /// O comando em si falhou (Pi ausente, timeout, JSON inválido).
    Failed(String),
}

/// Resultado da descoberta de um serviço local, na ordem de `LocalService::ALL`.
#[derive(Clone)]
enum LocalProbe {
    Idle,
    Searching,
    Done(local::Detection),
}

/// Onde está a validação do endpoint compatível com OpenAI.
#[derive(Clone)]
enum EndpointStep {
    Editing,
    Validating,
    Valid(Vec<String>),
    Invalid(String),
    Saving,
}

/// Estado do formulário de endpoint compatível.
struct EndpointForm {
    api: local::Api,
    step: EndpointStep,
    /// Impressão digital dos campos validados; a chave em si não é guardada.
    validated: Option<u64>,
}

/// Onde o login está. Um passo por vez, com a lista sempre a um clique atrás.
#[derive(Clone)]
enum LoginStep {
    /// Escolher como entrar nesse provedor.
    ChoosingMethod {
        provider: String,
    },
    /// Login em andamento: uma pergunta pendente ou os avisos já recebidos.
    Running {
        provider: String,
        ask: Option<crate::provider_login::Ask>,
        notices: Vec<crate::provider_login::Notice>,
    },
    Done {
        provider: String,
    },
    Failed {
        message: String,
        provider: String,
    },
}

pub struct Settings {
    pub open: bool,
    section: Section,
    focus: FocusHandle,
    previous_focus: Option<FocusHandle>,
    search: Entity<Editor>,
    details: bool,
    navigation: bool,
    thinking: bool,
    titles: bool,
    sound: bool,
    notification: bool,
    sound_volume: u8,
    appearance: AppearanceMode,
    /// Degrau do tamanho do texto em vigor.
    text_scale: TextScale,
    /// Ordem e agrupamento da lista de sessões.
    navigation_choice: crate::preferences::NavigationChoice,
    /// Id do tema fixado, ou `None` para o padrão da aparência.
    theme: Option<String>,
    /// `(provider, id)` de cada modelo que o Pi reportou.
    models: Vec<(String, String)>,
    hidden: BTreeSet<String>,
    providers: ProvidersView,
    /// Aviso da última ação na seção Provedores (ex.: nenhum terminal).
    provider_notice: Option<String>,
    /// Fluxo de login em andamento, se houver.
    login: Option<LoginStep>,
    /// O processo do adaptador enquanto um login corre; matá-lo é o cancelamento.
    session: Option<crate::provider_login::LoginSession>,
    /// Campo da resposta atual — nunca guardado depois de enviado.
    answer: Entity<Editor>,
    /// Pedido de foco para o campo, aplicado no próximo quadro (o foco precisa
    /// de uma janela, e quem recebe a pergunta não tem uma).
    answer_focus: bool,
    /// Provedor esperando confirmação de remoção.
    confirming_logout: Option<String>,
    /// A próxima consulta terminou? Então ela é consequência de uma credencial
    /// que mudou e precisa avisar as conversas abertas.
    provider_change_pending: bool,
    /// Servidores MCP reportados pelo Pi; leitura apenas.
    mcp: McpView,
    /// Instante da última resposta de `pi mcp list --json`.
    mcp_checked_at: Option<std::time::SystemTime>,
    /// Descoberta dos serviços locais, uma entrada por `LocalService::ALL`.
    local: Vec<LocalProbe>,
    local_cancel: Option<Arc<AtomicBool>>,
    /// Muda a cada descoberta; resultado de geração antiga é descartado.
    local_generation: u64,
    /// Formulário de endpoint compatível, quando aberto.
    endpoint: Option<EndpointForm>,
    endpoint_cancel: Option<Arc<AtomicBool>>,
    endpoint_id: Entity<Editor>,
    endpoint_url: Entity<Editor>,
    endpoint_key: Entity<Editor>,
    endpoint_models: Entity<Editor>,
    /// Versão do Pi e opções de atualização mostradas em Sobre / Pi.
    pi: PiStatus,
    /// Consulta de versão em andamento (não é a checagem de rede).
    pi_version_loading: bool,
    diagnostic_state: Option<WeakEntity<crate::state::AppState>>,
    diagnostic_log_lines: Vec<String>,
    /// Pastas com sessões, recebidas do Workspace.
    sessions: SessionsView,
    /// Confirmação de exclusão em lote aberta, se houver.
    confirm_folder: Option<FolderConfirm>,
    confirm_focus: FocusHandle,
}

/// O que a tela de configurações precisa mostrar quando abre.
pub struct SettingsView {
    /// `[detalhes, navegação, raciocínio, títulos, som, notificação]`.
    pub options: [bool; 6],
    pub completion_sound_volume: u8,
    pub appearance: AppearanceMode,
    /// Degrau do tamanho do texto em vigor.
    pub text_scale: TextScale,
    /// Ordem e agrupamento escolhidos para a navegação de sessões.
    pub navigation_choice: crate::preferences::NavigationChoice,
    /// Tema fixado pelo usuário, se houver.
    pub theme: Option<String>,
    /// `(provider, id)` de cada modelo que o Pi reportou.
    pub models: Vec<(String, String)>,
    pub hidden: BTreeSet<String>,
    pub pi: PiStatus,
    pub diagnostic_state: WeakEntity<crate::state::AppState>,
    pub sessions: SessionsView,
}

/// Estado apresentado na seção Sobre / Pi. A versão instalada é consultada com
/// o próprio executável; quando falha, a interface diz "desconhecida".
#[derive(Clone, Default)]
pub struct PiStatus {
    pub installed: Option<String>,
    pub latest: Option<String>,
    pub last_check: Option<i64>,
    pub checking: bool,
    pub notice: Option<String>,
    pub auto_check: bool,
    pub auto_install: bool,
}

impl Settings {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| Editor::new("", "Buscar atalhos…", window, cx));
        cx.observe(&search, |_, _, cx| cx.notify()).detach();
        let answer = cx.new(|cx| Editor::new("", "", window, cx));
        cx.observe(&answer, |_, _, cx| cx.notify()).detach();
        let endpoint_id = cx.new(|cx| Editor::new("", "meu-endpoint", window, cx));
        cx.observe(&endpoint_id, |_, _, cx| cx.notify()).detach();
        let endpoint_url = cx.new(|cx| Editor::new("", "http://127.0.0.1:8000/v1", window, cx));
        cx.observe(&endpoint_url, |_, _, cx| cx.notify()).detach();
        let endpoint_key = cx.new(|cx| Editor::new("", "opcional", window, cx));
        cx.observe(&endpoint_key, |_, _, cx| cx.notify()).detach();
        endpoint_key.update(cx, |editor, cx| editor.set_masked(true, cx));
        let endpoint_models = cx.new(|cx| {
            Editor::new(
                "",
                "deixe vazio para usar todos os modelos listados",
                window,
                cx,
            )
        });
        cx.observe(&endpoint_models, |_, _, cx| cx.notify())
            .detach();
        Self {
            open: false,
            section: Section::App,
            focus: cx.focus_handle(),
            previous_focus: None,
            search,
            details: true,
            navigation: true,
            thinking: true,
            titles: false,
            sound: false,
            notification: true,
            sound_volume: crate::preferences::Preferences::default().completion_sound_volume,
            appearance: AppearanceMode::System,
            text_scale: TextScale::Standard,
            navigation_choice: Default::default(),
            theme: None,
            models: Vec::new(),
            hidden: BTreeSet::new(),
            providers: ProvidersView::Idle,
            provider_notice: None,
            login: None,
            session: None,
            answer,
            answer_focus: false,
            confirming_logout: None,
            provider_change_pending: false,
            mcp: McpView::Idle,
            mcp_checked_at: None,
            local: local_idle(),
            local_cancel: None,
            local_generation: 0,
            endpoint: None,
            endpoint_cancel: None,
            endpoint_id,
            endpoint_url,
            endpoint_key,
            endpoint_models,
            pi: PiStatus::default(),
            pi_version_loading: false,
            diagnostic_state: None,
            diagnostic_log_lines: Vec::new(),
            sessions: SessionsView::default(),
            confirm_folder: None,
            confirm_focus: cx.focus_handle(),
        }
    }

    pub fn show(
        &mut self,
        section: Section,
        view: SettingsView,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.open {
            self.previous_focus = window.focused(cx);
        }
        self.open = true;
        self.section = section;
        [
            self.details,
            self.navigation,
            self.thinking,
            self.titles,
            self.sound,
            self.notification,
        ] = view.options;
        self.sound_volume = view.completion_sound_volume.min(100);
        self.appearance = view.appearance;
        self.text_scale = view.text_scale;
        self.navigation_choice = view.navigation_choice;
        self.theme = view.theme;
        self.models = view.models;
        self.hidden = view.hidden;
        self.pi = view.pi;
        self.diagnostic_state = Some(view.diagnostic_state);
        self.sessions = view.sessions;
        self.confirm_folder = None;
        self.focus.focus(window, cx);
        if section == Section::Keys {
            self.search.read(cx).focus_handle.clone().focus(window, cx);
        } else {
            self.focus.focus(window, cx);
        }
        self.provider_notice = None;
        if section == Section::Providers {
            self.refresh_providers(cx);
            self.start_local_detection(cx);
        }
        if section == Section::About {
            self.diagnostic_log_lines = crate::logging::recent_lines(50);
            self.refresh_pi_version(cx);
        }
        if section == Section::Mcp {
            self.refresh_mcp(cx);
        }
        cx.notify();
    }

    pub fn current_section(&self) -> Section {
        self.section
    }

    /// Reflete uma preferência booleana alterada por fora (socket de
    /// controle, #176): só o espelho na tela muda — quem persiste é o
    /// Workspace, como nos toggles da própria tela.
    pub fn apply_bool_preference(&mut self, name: &str, value: bool, cx: &mut Context<Self>) {
        match name {
            "details_open" => self.details = value,
            "navigation_open" => self.navigation = value,
            "show_thinking" => self.thinking = value,
            "generated_titles" => self.titles = value,
            "completion_sound" => self.sound = value,
            "completion_notification" => self.notification = value,
            _ => {}
        }
        cx.notify();
    }

    /// Reflete o volume do som de conclusão alterado por fora (socket de
    /// controle, #176); quem persiste é o Workspace.
    pub fn apply_sound_volume(&mut self, volume: u8, cx: &mut Context<Self>) {
        self.sound_volume = volume.min(100);
        cx.notify();
    }

    /// Atualiza os dados de Pi vindos de quem executa a checagem de rede.
    pub fn set_pi_status(&mut self, status: PiStatus, cx: &mut Context<Self>) {
        self.pi = status;
        cx.notify();
    }

    /// Atualiza a lista de pastas com sessões enquanto a tela está aberta.
    pub fn set_sessions(&mut self, view: SessionsView, cx: &mut Context<Self>) {
        if self.sessions == view {
            return;
        }
        if let Some(confirm) = &self.confirm_folder {
            if !view.folders.iter().any(|folder| folder.cwd == confirm.cwd) {
                self.confirm_folder = None;
            }
        }
        self.sessions = view;
        cx.notify();
    }

    /// Pergunta a versão ao executável do Pi, fora da thread da interface.
    pub fn refresh_pi_version(&mut self, cx: &mut Context<Self>) {
        if self.pi_version_loading {
            return;
        }
        self.pi_version_loading = true;
        let program = crate::installation::program();
        cx.spawn(async move |this, cx| {
            let version = cx
                .background_executor()
                .spawn(async move { crate::pi_update::installed_version(&program) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.pi.installed = version;
                this.pi_version_loading = false;
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Consulta o catálogo e o estado dos provedores no Pi.
    ///
    /// Uma consulta por vez: a tela pode ser reaberta enquanto a anterior
    /// responde, e duas leituras concorrentes só gastariam processos.
    pub fn refresh_providers(&mut self, cx: &mut Context<Self>) {
        if matches!(self.providers, ProvidersView::Loading) {
            return;
        }
        self.providers = ProvidersView::Loading;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let probed = cx
                .background_executor()
                .spawn(async { crate::providers::probe() })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.providers = match probed {
                    crate::providers::Probed::Ready(snapshot) => ProvidersView::Ready(snapshot),
                    crate::providers::Probed::Unavailable(reason) => {
                        ProvidersView::Unavailable(reason)
                    }
                };
                if std::mem::take(&mut this.provider_change_pending) {
                    let catalog = match &this.providers {
                        ProvidersView::Ready(snapshot) => Some(snapshot.catalog_state()),
                        _ => None,
                    };
                    cx.emit(SettingsEvent::ProvidersChanged { catalog });
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Lê `pi mcp list --json` fora da thread da interface.
    ///
    /// Uma leitura por vez: a seção reaberta enquanto a anterior responde não
    /// precisa de outro processo. O código de saída não decide o sucesso — o
    /// stdout é a resposta, mesmo quando um servidor quebrado faz o Pi sair 1.
    fn refresh_mcp(&mut self, cx: &mut Context<Self>) {
        if matches!(self.mcp, McpView::Loading(_)) {
            return;
        }
        // A leitura anterior fica na tela enquanto a nova corre: trocar para
        // um "Checando…" a cada Atualizar apagaria o estado que se quer rever.
        let previous = match &self.mcp {
            McpView::Ready(status) => Some(status.clone()),
            _ => None,
        };
        self.mcp = McpView::Loading(previous);
        cx.notify();
        let program = crate::installation::program();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { query_mcp(&program) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.mcp = match result {
                    Ok(status) => McpView::Ready(status),
                    Err(message) => McpView::Failed(message),
                };
                this.mcp_checked_at = Some(std::time::SystemTime::now());
                cx.notify();
            });
        })
        .detach();
    }

    /// Procura os serviços locais em paralelo, sem bloquear a interface.
    ///
    /// Uma geração por consulta: se a tela fechar ou outra busca começar, o
    /// token é marcado e o resultado antigo é descartado ao chegar.
    fn start_local_detection(&mut self, cx: &mut Context<Self>) {
        if let Some(token) = self.local_cancel.take() {
            token.store(true, Ordering::SeqCst);
        }
        let token = Arc::new(AtomicBool::new(false));
        self.local_cancel = Some(Arc::clone(&token));
        self.local_generation = self.local_generation.wrapping_add(1);
        let generation = self.local_generation;
        self.local = local::LocalService::ALL
            .iter()
            .map(|_| LocalProbe::Searching)
            .collect();
        cx.notify();
        for service in local::LocalService::ALL {
            let token = Arc::clone(&token);
            cx.spawn(async move |this, cx| {
                let cancel = Arc::clone(&token);
                let detected = cx
                    .background_executor()
                    .spawn(async move {
                        local::detect(
                            service,
                            service.default_root(),
                            local::DETECT_TIMEOUT,
                            &cancel,
                        )
                    })
                    .await;
                let _ = this.update(cx, |this, cx| {
                    if this.local_generation != generation || token.load(Ordering::SeqCst) {
                        return;
                    }
                    let index = local::LocalService::ALL
                        .iter()
                        .position(|candidate| *candidate == service);
                    if let Some(slot) = index.and_then(|index| this.local.get_mut(index)) {
                        *slot = LocalProbe::Done(detected);
                    }
                    cx.notify();
                });
            })
            .detach();
        }
    }

    /// Cancela a descoberta e o formulário, limpando a chave do editor.
    fn reset_local_and_endpoint(&mut self, cx: &mut Context<Self>) {
        if let Some(token) = self.local_cancel.take() {
            token.store(true, Ordering::SeqCst);
        }
        self.local_generation = self.local_generation.wrapping_add(1);
        self.local = local_idle();
        if let Some(token) = self.endpoint_cancel.take() {
            token.store(true, Ordering::SeqCst);
        }
        self.endpoint = None;
        self.endpoint_key.update(cx, |editor, cx| {
            editor.set_masked(true, cx);
            editor.clear(cx);
        });
    }

    /// Grava um endpoint em `models.json` e reconsulta o catálogo pelo caminho
    /// do #69, para as conversas abertas oferecerem "Reabrir esta conversa".
    fn save_endpoint(&mut self, endpoint: local::Endpoint, cx: &mut Context<Self>) {
        let provider = endpoint.provider.clone();
        self.provider_notice = Some("Gravando models.json…".to_string());
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let Some(path) = local::models_path() else {
                        return Err(
                            "Não foi possível localizar a pasta do agente do Pi.".to_string()
                        );
                    };
                    local::save(&path, &endpoint).map_err(|error| format!("{error:#}"))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(outcome) => {
                        this.provider_notice = Some(if outcome.created {
                            format!(
                                "{provider} salvo em models.json ({} modelo(s) novo(s)). O arquivo models.json foi criado.",
                                outcome.added_models
                            )
                        } else {
                            format!(
                                "{provider} salvo em models.json ({} modelo(s) novo(s)). O original ficou em models.json.dish-backup.",
                                outcome.added_models
                            )
                        });
                        this.provider_change_pending = true;
                        this.refresh_providers(cx);
                    }
                    Err(message) => {
                        this.provider_notice = Some(message);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open = false;
        self.reset_local_and_endpoint(cx);
        self.search.update(cx, |editor, cx| editor.clear(cx));
        if let Some(focus) = self.previous_focus.take() {
            focus.focus(window, cx);
        }
        cx.emit(SettingsEvent::Closed);
        cx.notify();
    }

    /// Mantém a lista de modelos atualizada enquanto a tela está aberta.
    pub fn set_models(&mut self, models: Vec<(String, String)>, cx: &mut Context<Self>) {
        if self.models == models {
            return;
        }
        self.models = models;
        cx.notify();
    }

    /// Cópia da lista em exibição, usada para evitar atualizações repetidas.
    pub fn visible_models(&self) -> Vec<(String, String)> {
        self.models.clone()
    }

    fn cancel_folder_confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.confirm_folder = None;
        self.focus.focus(window, cx);
        cx.notify();
    }

    /// Só emite se a caixa foi marcada e a pasta continua livre agora: o
    /// estado pode ter mudado enquanto a confirmação estava aberta.
    fn confirm_folder_delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(confirm) = self.confirm_folder.take() else {
            return;
        };
        let free = self.sessions.deleting.is_none()
            && self
                .sessions
                .folders
                .iter()
                .any(|folder| folder.cwd == confirm.cwd && !folder.open && !folder.running);
        if confirm.checked && free {
            cx.emit(SettingsEvent::DeleteFolderSessions(confirm.cwd));
        }
        self.focus.focus(window, cx);
        cx.notify();
    }

    /// Confirmação da exclusão em lote, sobre o cartão de configurações.
    fn folder_confirmation_element(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let confirm = self.confirm_folder.as_ref()?;
        let folder = self
            .sessions
            .folders
            .iter()
            .find(|folder| folder.cwd == confirm.cwd)?;
        let checked = confirm.checked;
        let selected = confirm.confirm_selected;
        let mut controls = div().flex().justify_end().flex_wrap().gap(px(theme::S2));
        for (is_confirm, label) in [(false, "Cancelar"), (true, "Excluir sessões")] {
            let enabled = !is_confirm || checked;
            controls = controls.child(
                div()
                    .id(if is_confirm {
                        "confirm-folder-delete"
                    } else {
                        "cancel-folder-delete"
                    })
                    .px(px(theme::S3))
                    .py(px(theme::S2))
                    .rounded(theme::r_control())
                    .border_1()
                    .border_color(theme::line_strong())
                    .text_size(px(theme::text_sm()))
                    .text_color(if is_confirm {
                        theme::danger()
                    } else {
                        theme::text()
                    })
                    .when(selected == is_confirm, |el| el.shadow(theme::focus_ring()))
                    .when(!enabled, |el| el.opacity(0.5))
                    .when(enabled, |el| {
                        el.cursor_pointer()
                            .hover(|style| style.bg(theme::hover()))
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                cx.stop_propagation();
                                if is_confirm {
                                    this.confirm_folder_delete(window, cx);
                                } else {
                                    this.cancel_folder_confirm(window, cx);
                                }
                            }))
                    })
                    .child(label),
            );
        }
        let checkbox = div()
            .id("folder-delete-ack")
            .flex()
            .flex_row()
            .items_center()
            .gap(px(theme::S2))
            .cursor_pointer()
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                cx.stop_propagation();
                if let Some(confirm) = this.confirm_folder.as_mut() {
                    confirm.checked = !confirm.checked;
                }
                cx.notify();
            }))
            .child(
                div()
                    .flex_none()
                    .size(px(14.))
                    .rounded(theme::r_small())
                    .border_1()
                    .border_color(theme::line_strong())
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(theme::text_xs()))
                    .text_color(theme::text())
                    .when(checked, |el| el.child("✓")),
            )
            .child(
                div()
                    .text_size(px(theme::text_sm()))
                    .text_color(theme::text())
                    .child("Entendi que os arquivos vão para a lixeira"),
            );
        Some(div().id("folder-delete-scrim").occlude().absolute().inset(px(0.))
            .p(px(theme::S4)).flex().items_center().justify_center()
            .bg(theme::scrim()).track_focus(&self.confirm_focus)
            .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, window, cx| {
                cx.stop_propagation();
                this.cancel_folder_confirm(window, cx);
            }))
            .on_action(cx.listener(|this, _: &crate::ui::Dismiss, window, cx| {
                cx.stop_propagation();
                this.cancel_folder_confirm(window, cx);
            }))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                match event.keystroke.key.as_str() {
                    "escape" => this.cancel_folder_confirm(window, cx),
                    "space" => {
                        if let Some(confirm) = this.confirm_folder.as_mut() { confirm.checked = !confirm.checked; }
                        cx.notify();
                    }
                    "tab" | "left" | "right" => {
                        if let Some(confirm) = this.confirm_folder.as_mut() { confirm.confirm_selected = !confirm.confirm_selected; }
                        cx.notify();
                    }
                    "enter" => {
                        if this.confirm_folder.as_ref().is_some_and(|confirm| confirm.checked && confirm.confirm_selected) {
                            this.confirm_folder_delete(window, cx);
                        } else {
                            this.cancel_folder_confirm(window, cx);
                        }
                    }
                    _ => {}
                }
                cx.stop_propagation();
            }))
            .child(div().id("folder-delete-card").w(px(theme::NAV_WIDTH * 2.))
                .max_w(window.viewport_size().width - px(theme::S6))
                .p(px(theme::S5)).rounded(theme::r_surface()).bg(theme::surface())
                .border_1().border_color(theme::line_strong()).shadow(theme::shadow_overlay())
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .flex().flex_col().gap(px(theme::S4))
                .child(div().text_size(px(theme::ui_text())).font_weight(FontWeight::MEDIUM)
                    .text_color(theme::text()).child("Excluir todas as sessões desta pasta?"))
                .child(div().text_size(px(theme::text_sm())).text_color(theme::text())
                    .child(SharedString::from(format!("Excluir {} de", session_count_label(folder.count)))))
                .child(div().font_family(theme::font_mono()).text_size(px(theme::text_xs()))
                    .text_color(theme::dim()).overflow_hidden()
                    .child(SharedString::from(format!("{} — {}", folder.cwd.display(), format_size(folder.bytes)))))
                .child(div().text_size(px(theme::text_sm())).line_height(px(theme::text_sm_line())).text_color(theme::dim())
                    .child("Os arquivos vão para a lixeira do Dish. Desfazer fica disponível por 10 segundos e restaura todas as sessões do lote."))
                .child(checkbox)
                .child(controls))
            .into_any_element())
    }

    /// A seção Sessões: pastas com sessões salvas pelo Pi e a exclusão em lote.
    /// Nada aqui toca em arquivo; o Workspace executa e responde com `set_sessions`.
    fn sessions_page(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let view = &self.sessions;
        let mut page = column()
            .test_probe(|| "settings-sessions".into(), || serde_json::json!({
                "folders": view.folders.iter().map(|folder| serde_json::json!({
                    "cwd": folder.cwd.display().to_string(),
                    "count": folder.count,
                    "bytes": folder.bytes,
                    "open": folder.open,
                    "running": folder.running,
                })).collect::<Vec<_>>(),
                "confirming": self.confirm_folder.as_ref().map(|confirm| confirm.cwd.display().to_string()),
                "checked": self.confirm_folder.as_ref().is_some_and(|confirm| confirm.checked),
                "deleting": view.deleting.is_some(),
                "undo": view.undo.map(|(count, _)| count),
                "notice": view.notice.clone(),
            }))
            .child(page_title("Sessões"))
            .child(note(
                "Pastas com sessões salvas pelo Pi. Excluir move apenas os arquivos de sessão (.jsonl) para a lixeira do Dish; a pasta do projeto e a configuração do Pi não são tocadas.",
            ));
        if let Some(notice) = &view.notice {
            page = page.child(note(notice));
        }
        if let Some((count, restoring)) = view.undo {
            let label = if count == 1 {
                "1 sessão movida para a lixeira".to_string()
            } else {
                format!("{count} sessões movidas para a lixeira")
            };
            page = page.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(theme::S3))
                    .child(note(&label))
                    .child(control(
                        "sessions-undo",
                        if restoring {
                            "Restaurando…"
                        } else {
                            "Desfazer"
                        },
                        cx.listener(move |_, _, _, cx| {
                            if !restoring {
                                cx.emit(SettingsEvent::UndoFolderDelete);
                            }
                        }),
                    )),
            );
        }
        if view.folders.is_empty() {
            page = page.child(note("Nenhuma sessão salva pelo Pi."));
        }
        let now = std::time::SystemTime::now();
        for (index, folder) in view.folders.iter().enumerate() {
            let blocked = folder.open || folder.running;
            let badge = if folder.running {
                Some("Executando")
            } else if folder.open {
                Some("Aberta")
            } else {
                None
            };
            let reason = if blocked {
                Some("Feche as conversas desta pasta antes de excluir — o Pi pode estar usando os arquivos.")
            } else if view.deleting.is_some() {
                Some("Exclusão em andamento.")
            } else {
                None
            };
            let detail = format!(
                "{} · {} · {}",
                session_count_label(folder.count),
                format_size(folder.bytes),
                crate::session_activity::relative_time(folder.last, now),
            );
            let id = SharedString::from(format!("delete-folder-{index}"));
            let label = "Excluir todas as sessões desta pasta";
            let button = if reason.is_some() {
                disabled_control(id, label)
            } else {
                let cwd = folder.cwd.clone();
                control(
                    id,
                    label,
                    cx.listener(move |this, _, window, cx| {
                        this.confirm_folder = Some(FolderConfirm {
                            cwd: cwd.clone(),
                            checked: false,
                            confirm_selected: false,
                        });
                        this.confirm_focus.focus(window, cx);
                        cx.notify();
                    }),
                )
            };
            page = page.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(theme::S2))
                    .pt(px(theme::S3))
                    .border_t_1()
                    .border_color(theme::line_soft())
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(theme::S2))
                            .min_w(px(0.))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.))
                                    .truncate()
                                    .font_family(theme::font_mono())
                                    .text_size(px(theme::text_sm()))
                                    .text_color(theme::text())
                                    .child(SharedString::from(folder.cwd.display().to_string())),
                            )
                            .when_some(badge, |el, badge| {
                                el.child(
                                    div()
                                        .flex_none()
                                        .px(px(6.))
                                        .py(px(1.))
                                        .rounded(theme::r_small())
                                        .border_1()
                                        .border_color(theme::line())
                                        .text_size(px(theme::text_xs()))
                                        .text_color(theme::dim())
                                        .child(badge),
                                )
                            }),
                    )
                    .child(
                        div()
                            .text_size(px(theme::text_xs()))
                            .text_color(theme::dim())
                            .child(SharedString::from(detail)),
                    )
                    .child(div().flex().child(button))
                    .when_some(reason, |el, reason| el.child(note(reason))),
            );
        }
        page.into_any_element()
    }

    /// A seção MCP: o que o Pi responde a `pi mcp list --json`, sem ações.
    fn mcp_page(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let view = self.mcp.clone();
        let ready = match &view {
            McpView::Ready(status) | McpView::Loading(Some(status)) => Some(status.clone()),
            _ => None,
        };
        let cached = matches!(&view, McpView::Loading(Some(_)));
        let rows = ready.as_ref().map_or(0, |status| status.servers.len());
        let checking = matches!(&view, McpView::Idle | McpView::Loading(_));
        let checked = matches!(&view, McpView::Ready(_) | McpView::Failed(_));
        let failed = matches!(&view, McpView::Failed(_));
        let top_errors = ready.as_ref().map_or(0, |status| status.errors.len());
        let mut page = column()
            .test_probe(|| "settings-mcp-page".into(), move || {
                serde_json::json!({
                    "rows": rows,
                    "checking": checking,
                    "checked": checked,
                    "failed": failed,
                    "cached": cached,
                    "top_errors": top_errors,
                })
            })
            .child(page_title("MCP"))
            .child(note(
                "O estado é do Pi: a tela mostra o que `pi mcp list --json` responde, sem reconectar, habilitar ou alterar exposição. Para reconectar ou entrar, use `/mcp` na conversa.",
            ));
        let label = if checking {
            "Atualizando…"
        } else {
            "Atualizar"
        };
        let mut header = div()
            .flex()
            .flex_row()
            .items_center()
            .flex_wrap()
            .gap(px(theme::S3))
            .child(
                control(
                    "settings-mcp-refresh",
                    label,
                    cx.listener(|this, _, _, cx| this.refresh_mcp(cx)),
                )
                .test_probe(|| "settings-mcp-refresh".into(), || serde_json::json!({})),
            );
        if let Some(time) = self.mcp_checked_at {
            header = header.child(
                div()
                    .font_family(theme::font_mono())
                    .text_size(px(theme::text_xs()))
                    .text_color(theme::faint())
                    .child(SharedString::from(format!(
                        "Última checagem {}",
                        mcp_status::clock_label(time)
                    ))),
            );
        }
        page = page.child(header);
        if cached {
            page = page.child(note("Atualizando… a lista abaixo é a última leitura."));
        }
        match view {
            McpView::Idle | McpView::Loading(None) => {
                page = page.child(note("Checando os servidores MCP do Pi…"));
            }
            McpView::Failed(message) => {
                page = page.child(
                    mcp_message_block("Falha ao consultar o Pi", &message).test_probe(
                        || "settings-mcp-error".into(),
                        move || serde_json::json!({ "message": message }),
                    ),
                );
            }
            McpView::Ready(_) | McpView::Loading(Some(_)) => {
                let status = ready.expect("Ready ou Loading(Some) têm a leitura pronta");
                let mut warnings = status.errors.clone();
                if let Some(note_text) = &status.note {
                    warnings.push(note_text.clone());
                }
                if !warnings.is_empty() {
                    let message = warnings.join("\n\n");
                    page = page.child(mcp_message_block("Avisos do Pi", &message).test_probe(
                        || "settings-mcp-error".into(),
                        move || serde_json::json!({ "message": message }),
                    ));
                }
                if status.servers.is_empty() {
                    page = page.child(note("Nenhum servidor MCP configurado")).child(
                        div()
                            .font_family(theme::font_mono())
                            .text_size(px(theme::text_xs()))
                            .text_color(theme::faint())
                            .child("~/.pi/agent/mcp.json"),
                    );
                }
                for (index, server) in status.servers.iter().enumerate() {
                    page = page.child(mcp_server_row(index, server));
                }
            }
        }
        page.into_any_element()
    }

    /// A seção Provedores: a lista, ou o login em andamento.
    fn providers_page(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        // O foco precisa de uma janela, e quem recebe a pergunta não tem uma.
        if self.answer_focus {
            self.answer_focus = false;
            self.answer.read(cx).focus_handle.clone().focus(window, cx);
        }
        let mut page = column().child(page_title("Provedores")).child(note(
            "O estado vem do Pi. O Dish não guarda nem mostra o valor de nenhuma credencial: a resposta vai direto para o Pi e o campo é limpo em seguida.",
        ));
        if let Some(notice) = self.provider_notice.clone() {
            page = page.child(note(&notice));
        }
        match self.login.clone() {
            Some(LoginStep::ChoosingMethod { provider }) => {
                self.method_chooser(page, &provider, cx)
            }
            Some(LoginStep::Running {
                provider,
                ask,
                notices,
            }) => self.login_running(page, &provider, ask, &notices, cx),
            Some(LoginStep::Done { provider }) => page
                .child(note(&format!("Provedor {provider} conectado.")))
                .child(actions_row(vec![control(
                    "providers-back",
                    "Voltar à lista",
                    cx.listener(|this, _, window, cx| {
                        this.login = None;
                        this.focus.focus(window, cx);
                        cx.notify();
                    }),
                )]))
                .into_any_element(),
            Some(LoginStep::Failed { message, provider }) => page
                .child(note(&message))
                .child(actions_row(vec![
                    control(
                        "providers-retry-login",
                        "Tentar de novo",
                        cx.listener(move |this, _, window, cx| {
                            let provider = provider.clone();
                            this.login = Some(LoginStep::ChoosingMethod { provider });
                            this.focus.focus(window, cx);
                            cx.notify();
                        }),
                    ),
                    control(
                        "providers-back",
                        "Voltar à lista",
                        cx.listener(|this, _, window, cx| {
                            this.login = None;
                            this.focus.focus(window, cx);
                            cx.notify();
                        }),
                    ),
                ]))
                .into_any_element(),
            None => {
                if self.endpoint.is_some() {
                    self.endpoint_form(page, cx)
                } else {
                    self.provider_list(page, cx)
                }
            }
        }
    }

    /// Lista de provedores com estado, origem e a ação de cada linha.
    fn provider_list(&mut self, mut page: Div, cx: &mut Context<Self>) -> AnyElement {
        // Três controles numa linha só não cabem na largura da seção com a
        // sidebar aberta: sem quebra, os rótulos comprimem e ficam ilegíveis.
        let mut actions = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(8.));
        match self.providers.clone() {
            ProvidersView::Idle | ProvidersView::Loading => {
                page = page.child(note("Consultando o Pi…"));
            }
            ProvidersView::Unavailable(reason) => {
                page = page.child(note(&reason));
                // O caminho de saída quando o pacote não foi encontrado: a
                // pessoa aponta o executável sem precisar editar variável.
                actions = actions.child(
                    control(
                        "providers-choose-pi",
                        "Escolher executável do Pi",
                        cx.listener(|_, _, _, cx| cx.emit(SettingsEvent::ChoosePi)),
                    )
                    .flex_none(),
                );
                // Sem Node ou sem pacote, o terminal ainda resolve: o Dish
                // abre o Pi e a pessoa usa /login lá.
                actions = actions.child(
                    control(
                        "providers-terminal",
                        "Abrir o Pi num terminal",
                        cx.listener(|this, _, _, cx| {
                            this.provider_notice = crate::installation::launch_pi_login()
                                .err()
                                .map(|error| format!("{error:#}"));
                            cx.notify();
                        }),
                    )
                    .flex_none(),
                );
            }
            ProvidersView::Ready(snapshot) => {
                if snapshot.empty() {
                    // Primeiro uso sem credencial: o Pi instalado não basta, e o
                    // usuário precisa saber o que fazer agora.
                    page = page.child(note(
                        "Nenhum provedor conectado, então ainda não há modelo para conversar. Comece pela linha do provedor que você usa.",
                    ));
                }
                let mut providers = snapshot.providers.clone();
                providers.sort_by(|a, b| {
                    b.configured
                        .cmp(&a.configured)
                        .then_with(|| a.id.cmp(&b.id))
                });
                for provider in providers {
                    let status = if provider.configured {
                        provider
                            .source
                            .map(|source| source.label())
                            .unwrap_or("conectado")
                    } else {
                        "sem credencial"
                    };
                    let methods = provider.methods();
                    let mut row = div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(12.))
                        .px(px(12.))
                        .py(px(8.))
                        .rounded(theme::r_control())
                        .bg(theme::surface_2())
                        .border_1()
                        .border_color(theme::line_soft())
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .truncate()
                                .font_family(theme::font_mono())
                                .text_size(px(theme::text_sm()))
                                .text_color(if provider.configured {
                                    theme::text()
                                } else {
                                    theme::faint()
                                })
                                .child(SharedString::from(provider.id.clone())),
                        )
                        .child(
                            div()
                                .flex_none()
                                .text_size(px(theme::text_xs()))
                                .text_color(if provider.configured {
                                    theme::dim()
                                } else {
                                    theme::faint()
                                })
                                .child(SharedString::from(status)),
                        )
                        .child(
                            div()
                                .flex_none()
                                .font_family(theme::font_mono())
                                .text_size(px(theme::text_xs()))
                                .text_color(theme::faint())
                                .child(SharedString::from(model_count(provider.models))),
                        );
                    if provider.configured {
                        if self.confirming_logout.as_deref() == Some(provider.id.as_str()) {
                            let id = provider.id.clone();
                            row = row
                                .child(control(
                                    SharedString::from(format!(
                                        "providers-logout-confirm-{}",
                                        provider.id
                                    )),
                                    "Confirmar remoção",
                                    cx.listener(move |this, _, _, cx| {
                                        this.logout_provider(id.clone(), cx)
                                    }),
                                ))
                                .child(control(
                                    SharedString::from(format!(
                                        "providers-logout-cancel-{}",
                                        provider.id
                                    )),
                                    "Cancelar",
                                    cx.listener(|this, _, _, cx| {
                                        this.confirming_logout = None;
                                        cx.notify();
                                    }),
                                ));
                        } else {
                            let id = provider.id.clone();
                            row = row.child(control(
                                SharedString::from(format!("providers-logout-{}", provider.id)),
                                "Remover credencial",
                                cx.listener(move |this, _, _, cx| {
                                    this.confirming_logout = Some(id.clone());
                                    this.provider_notice = None;
                                    cx.notify();
                                }),
                            ));
                        }
                    } else if !methods.is_empty() {
                        let id = provider.id.clone();
                        row = row.child(control(
                            SharedString::from(format!("providers-connect-{}", provider.id)),
                            "Conectar",
                            cx.listener(move |this, _, _, cx| {
                                this.login = Some(LoginStep::ChoosingMethod {
                                    provider: id.clone(),
                                });
                                this.provider_notice = None;
                                cx.notify();
                            }),
                        ));
                    }
                    page = page.child(row);
                }
                let mut summary = match snapshot.pi_version.clone() {
                    Some(version) => format!("Catálogo do Pi {version}"),
                    None => "Catálogo do Pi".to_string(),
                };
                summary.push_str(&format!(
                    " · {} provedores · {} conectados",
                    snapshot.providers.len(),
                    snapshot.ready(),
                ));
                page = page.child(note(&summary));
            }
        }
        actions = actions.child(
            control(
                "providers-retry",
                "Verificar de novo",
                cx.listener(|this, _, _, cx| this.refresh_providers(cx)),
            )
            .flex_none(),
        );
        page.child(actions)
            .child(self.local_block(cx))
            .into_any_element()
    }

    /// Descoberta dos serviços locais e a porta de entrada do endpoint
    /// compatível. Roda depois da lista, sem esconder o estado do Pi.
    fn local_block(&mut self, cx: &mut Context<Self>) -> Div {
        let mut states = serde_json::Map::new();
        for (index, service) in local::LocalService::ALL.iter().enumerate() {
            let (state, models) = match self.local.get(index) {
                Some(LocalProbe::Searching) => ("searching", 0),
                Some(LocalProbe::Done(local::Detection::Found { models, .. })) => {
                    ("found", models.len())
                }
                Some(LocalProbe::Done(local::Detection::NotFound { .. })) => ("not_found", 0),
                Some(LocalProbe::Done(local::Detection::Failed { .. })) => ("failed", 0),
                _ => ("idle", 0),
            };
            states.insert(
                service.provider_id().to_string(),
                serde_json::json!({ "state": state, "models": models }),
            );
        }
        let states = serde_json::Value::Object(states);
        let names = local::LocalService::ALL
            .iter()
            .map(|service| service.name())
            .collect::<Vec<_>>()
            .join(" e ");
        let mut block = div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .test_probe(|| "providers-local".into(), move || states.clone())
            .child(
                div()
                    .text_size(px(theme::text_sm()))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme::text())
                    .child("Provedores locais"),
            )
            .child(note(&format!(
                "{names} são procurados no endereço padrão de cada serviço."
            )));
        for (index, service) in local::LocalService::ALL.into_iter().enumerate() {
            let probe = self.local.get(index).cloned().unwrap_or(LocalProbe::Idle);
            let mut row = div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(12.))
                .px(px(12.))
                .py(px(8.))
                .rounded(theme::r_control())
                .bg(theme::surface_2())
                .border_1()
                .border_color(theme::line_soft())
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .truncate()
                        .font_family(theme::font_mono())
                        .text_size(px(theme::text_sm()))
                        .text_color(theme::text())
                        .child(SharedString::from(service.provider_id())),
                );
            match probe {
                LocalProbe::Idle => {
                    row = row.child(local_status("aguardando", theme::faint()));
                }
                LocalProbe::Searching => {
                    row = row.child(local_status(
                        &format!("procurando em {}…", root_label(service.default_root())),
                        theme::dim(),
                    ));
                }
                LocalProbe::Done(local::Detection::Found { models, .. }) if models.is_empty() => {
                    row = row.child(local_status("nenhum modelo baixado", theme::faint()));
                }
                LocalProbe::Done(local::Detection::Found { models, .. }) => {
                    row = row
                        .child(local_status(&model_count(models.len()), theme::dim()))
                        .child(control(
                            SharedString::from(format!(
                                "providers-local-add-{}",
                                service.provider_id()
                            )),
                            "Adicionar ao Pi",
                            cx.listener(move |this, _, _, cx| {
                                let endpoint = local::Endpoint {
                                    provider: service.provider_id().to_string(),
                                    base_url: service.base_url(service.default_root()),
                                    api: local::Api::OpenAiCompletions,
                                    key: Some(service.dummy_key().to_string()),
                                    models: models.clone(),
                                };
                                this.save_endpoint(endpoint, cx);
                            }),
                        ));
                }
                LocalProbe::Done(local::Detection::NotFound { .. }) => {
                    row = row.child(local_status("não encontrado", theme::faint()));
                }
                LocalProbe::Done(local::Detection::Failed { message, .. }) => {
                    row = row.child(local_status(&message, theme::dim()));
                }
            }
            block = block.child(row);
        }
        block
            .child(actions_row(vec![
                control(
                    "providers-local-retry",
                    "Procurar de novo",
                    cx.listener(|this, _, _, cx| this.start_local_detection(cx)),
                ),
                control(
                    "providers-endpoint-open",
                    "Adicionar endpoint compatível",
                    cx.listener(|this, _, window, cx| {
                        this.endpoint = Some(EndpointForm {
                            api: local::Api::OpenAiCompletions,
                            step: EndpointStep::Editing,
                            validated: None,
                        });
                        this.provider_notice = None;
                        this.endpoint_id.read(cx).focus_handle.clone().focus(window, cx);
                        cx.notify();
                    }),
                ),
            ]))
            .child(note(
                "O Dish edita só o provedor que adiciona em models.json e guarda o original em models.json.dish-backup antes de gravar.",
            ))
    }

    /// Escolha de como entrar: chave de API ou conta do provedor.
    fn method_chooser(&self, mut page: Div, provider: &str, cx: &mut Context<Self>) -> AnyElement {
        let methods = match &self.providers {
            ProvidersView::Ready(snapshot) => snapshot
                .providers
                .iter()
                .find(|entry| entry.id == provider)
                .map(crate::providers::Provider::methods)
                .unwrap_or_default(),
            _ => Vec::new(),
        };
        page = page.child(note(&format!("Como entrar em {provider}?")));
        let provider_owned = provider.to_string();
        for (kind, label) in methods {
            let provider = provider_owned.clone();
            page = page.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(12.))
                    .px(px(12.))
                    .py(px(8.))
                    .rounded(theme::r_control())
                    .bg(theme::surface_2())
                    .border_1()
                    .border_color(theme::line_soft())
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .truncate()
                            .text_size(px(theme::text_sm()))
                            .text_color(theme::text())
                            .child(SharedString::from(label)),
                    )
                    .child(control(
                        SharedString::from(format!("providers-method-{}", kind.wire())),
                        "Usar",
                        cx.listener(move |this, _, _, cx| {
                            this.start_login(provider.clone(), kind, cx);
                        }),
                    )),
            );
        }
        page.child(actions_row(vec![control(
            "providers-back",
            "Voltar",
            cx.listener(|this, _, _, cx| {
                this.login = None;
                cx.notify();
            }),
        )]))
        .into_any_element()
    }

    /// O login em andamento: pergunta pendente, avisos e a saída de emergência.
    fn login_running(
        &self,
        mut page: Div,
        provider: &str,
        ask: Option<crate::provider_login::Ask>,
        notices: &[crate::provider_login::Notice],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        use crate::provider_login::{AskKind, Notice};
        page = page.child(note(&format!("Conectando {provider}…")));
        for notice in notices {
            match notice {
                Notice::Info { message, links } => {
                    if let Some(message) = message {
                        page = page.child(note(message));
                    }
                    for link in links {
                        let url = link.clone();
                        page = page.child(actions_row(vec![control(
                            "providers-open-link",
                            "Abrir ajuda no navegador",
                            cx.listener(move |_, _, _, _| crate::platform::open_url(&url)),
                        )]));
                    }
                }
                Notice::AuthUrl { url, instructions } => {
                    if let Some(instructions) = instructions {
                        page = page.child(note(instructions));
                    }
                    let open = url.clone();
                    page = page.child(note(url)).child(actions_row(vec![control(
                        "providers-open-url",
                        "Abrir no navegador",
                        cx.listener(move |_, _, _, _| crate::platform::open_url(&open)),
                    )]));
                }
                Notice::DeviceCode {
                    user_code,
                    verification_uri,
                    ..
                } => {
                    page = page.child(note(&format!("Código: {user_code}")));
                    if let Some(uri) = verification_uri {
                        let uri = uri.clone();
                        page = page
                            .child(note(&format!("Em {uri}")))
                            .child(actions_row(vec![control(
                                "providers-open-device",
                                "Abrir a página do código",
                                cx.listener(move |_, _, _, _| crate::platform::open_url(&uri)),
                            )]));
                    }
                }
                Notice::Progress { message } => {
                    page = page.child(note(message.as_deref().unwrap_or("Aguardando o provedor…")));
                }
            }
        }
        match ask {
            Some(ask) => {
                page = page.child(note(&ask.message));
                if ask.kind == AskKind::Select {
                    // Cada opção é uma resposta: o valor vai como o id do Pi.
                    for option in &ask.options {
                        let id = option.id.clone();
                        let mut row = div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(12.))
                            .px(px(12.))
                            .py(px(8.))
                            .rounded(theme::r_control())
                            .bg(theme::surface_2())
                            .border_1()
                            .border_color(theme::line_soft())
                            .child(
                                div().flex_1().min_w(px(0.)).child(
                                    div()
                                        .truncate()
                                        .text_size(px(theme::text_sm()))
                                        .text_color(theme::text())
                                        .child(SharedString::from(option.label.clone())),
                                ),
                            );
                        if let Some(description) = &option.description {
                            row = row.child(
                                div()
                                    .flex_none()
                                    .font_family(theme::font_mono())
                                    .text_size(px(theme::text_xs()))
                                    .text_color(theme::faint())
                                    .child(SharedString::from(description.clone())),
                            );
                        }
                        page = page.child(row.child(control(
                            SharedString::from(format!("providers-option-{}", option.id)),
                            "Escolher",
                            cx.listener(move |this, _, _, cx| {
                                this.submit_answer(Some(id.clone()), cx)
                            }),
                        )));
                    }
                } else {
                    let placeholder = ask.placeholder.clone().unwrap_or_default();
                    let hint = match ask.kind {
                        AskKind::Secret => {
                            "O valor não é guardado pelo Dish nem aparece em registro."
                        }
                        AskKind::ManualCode => "Cole o código devolvido pelo provedor.",
                        _ => "",
                    };
                    page = page.child(
                        div()
                            .id("providers-answer")
                            .test_probe(
                                || "providers-answer".into(),
                                || {
                                    serde_json::json!({
                                        "masked": self.answer.read(cx).masked,
                                        "length": self.answer.read(cx).text(cx).chars().count(),
                                    })
                                },
                            )
                            .p(px(8.))
                            .rounded(theme::r_technical())
                            .bg(theme::inset())
                            .border_1()
                            .border_color(theme::line_soft())
                            .child(self.answer.clone()),
                    );
                    if !placeholder.is_empty() {
                        page = page.child(note(&format!("Exemplo: {placeholder}")));
                    }
                    if !hint.is_empty() {
                        page = page.child(note(hint));
                    }
                    page = page.child(actions_row(vec![control(
                        "providers-send",
                        "Enviar",
                        cx.listener(|this, _, window, cx| {
                            this.focus.focus(window, cx);
                            this.submit_answer(None, cx);
                        }),
                    )]));
                }
            }
            None => {
                page = page.child(note("Aguardando o provedor…"));
            }
        }
        page.child(actions_row(vec![control(
            "providers-cancel",
            "Cancelar",
            cx.listener(|this, _, window, cx| {
                this.focus.focus(window, cx);
                this.cancel_login(cx);
            }),
        )]))
        .into_any_element()
    }

    /// Abre o processo do adaptador e começa o login de um provedor.
    fn start_login(
        &mut self,
        provider: String,
        kind: crate::provider_login::AuthKind,
        cx: &mut Context<Self>,
    ) {
        match crate::provider_login::LoginSession::start(&provider, kind) {
            Ok(session) => {
                let events = session.events();
                self.session = Some(session);
                self.login = Some(LoginStep::Running {
                    provider,
                    ask: None,
                    notices: Vec::new(),
                });
                self.reset_answer(false, cx);
                cx.notify();
                cx.spawn(async move |this, cx| {
                    while let Ok(message) = events.recv().await {
                        let finished = this
                            .update(cx, |this, cx| this.apply_login_message(message, cx))
                            .unwrap_or(true);
                        if finished {
                            break;
                        }
                    }
                })
                .detach();
            }
            Err(error) => {
                self.login = Some(LoginStep::Failed {
                    provider,
                    message: format!("{error:#}"),
                });
                cx.notify();
            }
        }
    }

    /// Aplica uma mensagem do adaptador. Devolve `true` quando o login terminou.
    fn apply_login_message(
        &mut self,
        message: crate::provider_login::Message,
        cx: &mut Context<Self>,
    ) -> bool {
        use crate::provider_login::Message;
        match message {
            Message::Ask(ask) => {
                let secret = ask.kind == crate::provider_login::AskKind::Secret;
                if let Some(LoginStep::Running { ask: slot, .. }) = self.login.as_mut() {
                    *slot = Some(ask);
                }
                self.reset_answer(secret, cx);
                self.answer_focus = true;
            }
            Message::Notice(notice) => {
                if let Some(LoginStep::Running { notices, .. }) = self.login.as_mut() {
                    notices.push(notice);
                }
            }
            Message::Done(outcome) => {
                self.session = None;
                self.login = Some(LoginStep::Done {
                    provider: outcome.provider,
                });
                // A consulta que está para voltar é a que leva às conversas
                // o estado novo; ver `SettingsEvent::ProvidersChanged`.
                self.provider_change_pending = true;
                self.refresh_providers(cx);
                return true;
            }
            Message::Failed(message) => {
                let provider = self.current_provider().unwrap_or_default();
                self.session = None;
                self.login = Some(LoginStep::Failed { message, provider });
                return true;
            }
            Message::Ignored => {}
        }
        cx.notify();
        false
    }

    fn current_provider(&self) -> Option<String> {
        match self.login.as_ref()? {
            LoginStep::Running { provider, .. }
            | LoginStep::Failed { provider, .. }
            | LoginStep::Done { provider } => Some(provider.clone()),
            LoginStep::ChoosingMethod { .. } => None,
        }
    }

    /// Limpa o campo de resposta e ajusta a máscara ao tipo da pergunta atual.
    /// O valor em si nunca é guardado aqui; só o modo de exibição.
    fn reset_answer(&mut self, masked: bool, cx: &mut Context<Self>) {
        self.answer.update(cx, |editor, cx| {
            editor.set_masked(masked, cx);
            editor.clear(cx);
        });
    }

    /// Envia a resposta de uma pergunta. `None` usa o que está no campo.
    ///
    /// O valor sai daqui direto para o Pi: não é copiado para o estado, para as
    /// preferências nem para registro, e o campo é limpo logo depois.
    fn submit_answer(&mut self, value: Option<String>, cx: &mut Context<Self>) {
        let Some(LoginStep::Running { ask: Some(ask), .. }) = self.login.as_ref() else {
            return;
        };
        let prompt = ask.prompt;
        let value = value.unwrap_or_else(|| self.answer.read(cx).text(cx));
        let Some(session) = self.session.as_mut() else {
            return;
        };
        if let Err(error) = session.reply(prompt, &value) {
            let provider = self.current_provider().unwrap_or_default();
            self.session = None;
            self.login = Some(LoginStep::Failed {
                provider,
                message: format!("{error:#}"),
            });
            cx.notify();
            return;
        }
        self.reset_answer(false, cx);
        if let Some(LoginStep::Running { ask, .. }) = self.login.as_mut() {
            *ask = None;
        }
        cx.notify();
    }

    /// Cancela o login e encerra o processo do adaptador.
    fn cancel_login(&mut self, cx: &mut Context<Self>) {
        if let Some(session) = self.session.as_mut() {
            let _ = session.cancel();
        }
        // Descartar a sessão mata o processo filho (ver `Drop`).
        self.session = None;
        self.reset_answer(false, cx);
        // Cancelar volta para a lista: a seção não fecha nem fica presa.
        self.login = None;
        cx.notify();
    }

    /// Remove a credencial guardada de um provedor, no Pi.
    fn logout_provider(&mut self, provider: String, cx: &mut Context<Self>) {
        self.confirming_logout = None;
        self.provider_notice = Some(format!("Removendo a credencial de {provider}…"));
        cx.notify();
        cx.spawn(async move |this, cx| {
            let target = provider.clone();
            let result = cx
                .background_executor()
                .spawn(async move { crate::provider_login::logout(&target) })
                .await;
            let _ = this.update(cx, |this, cx| {
                let removed = result.is_ok();
                this.provider_notice = Some(match result {
                    Ok(()) => format!(
                        "Credencial de {provider} removida do Pi. Remover aqui não revoga a chave no serviço."
                    ),
                    Err(error) => format!("{error:#}"),
                });
                this.provider_change_pending = removed;
                this.refresh_providers(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Valida o endpoint no serviço, fora da thread da interface. A chave só
    /// viaja no cabeçalho da requisição; o estado guarda só a impressão digital.
    fn validate_endpoint(&mut self, cx: &mut Context<Self>) {
        let Some(api) = self.endpoint.as_ref().map(|form| form.api) else {
            return;
        };
        let provider = self.endpoint_id.read(cx).text(cx).trim().to_string();
        let base_url = self.endpoint_url.read(cx).text(cx).trim().to_string();
        let key_text = self.endpoint_key.read(cx).text(cx);
        let models_text = self.endpoint_models.read(cx).text(cx);
        let fingerprint =
            endpoint_fingerprint(&provider, &base_url, api, key_text.trim(), &models_text);
        let key = endpoint_key(&key_text);
        let models = split_models(&models_text);
        if let Some(form) = self.endpoint.as_mut() {
            form.step = EndpointStep::Validating;
            form.validated = None;
        }
        if let Some(token) = self.endpoint_cancel.take() {
            token.store(true, Ordering::SeqCst);
        }
        let token = Arc::new(AtomicBool::new(false));
        self.endpoint_cancel = Some(Arc::clone(&token));
        self.provider_notice = None;
        cx.notify();
        let endpoint = local::Endpoint {
            provider,
            base_url,
            api,
            key,
            models,
        };
        cx.spawn(async move |this, cx| {
            let cancel = Arc::clone(&token);
            let result = cx
                .background_executor()
                .spawn(async move { local::validate(&endpoint, local::VALIDATE_TIMEOUT, &cancel) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if token.load(Ordering::SeqCst) {
                    return;
                }
                let Some(form) = this.endpoint.as_mut() else {
                    return;
                };
                match result {
                    Ok(models) => {
                        form.step = EndpointStep::Valid(models);
                        form.validated = Some(fingerprint);
                    }
                    Err(message) => {
                        form.step = EndpointStep::Invalid(message);
                        form.validated = None;
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Salva o endpoint validado. Se algo mudou desde a validação, pede para
    /// validar de novo em vez de gravar outra coisa.
    fn submit_endpoint(&mut self, cx: &mut Context<Self>) {
        let Some((api, step, validated)) = self
            .endpoint
            .as_ref()
            .map(|form| (form.api, form.step.clone(), form.validated))
        else {
            return;
        };
        let EndpointStep::Valid(listed) = step else {
            self.provider_notice = Some("Valide o endpoint antes de salvar.".to_string());
            cx.notify();
            return;
        };
        let provider = self.endpoint_id.read(cx).text(cx).trim().to_string();
        let base_url = self.endpoint_url.read(cx).text(cx).trim().to_string();
        let key_text = self.endpoint_key.read(cx).text(cx);
        let models_text = self.endpoint_models.read(cx).text(cx);
        let fingerprint =
            endpoint_fingerprint(&provider, &base_url, api, key_text.trim(), &models_text);
        if validated != Some(fingerprint) {
            self.provider_notice =
                Some("Valide de novo: os campos mudaram desde a última validação.".to_string());
            cx.notify();
            return;
        }
        let mut models = split_models(&models_text);
        if models.is_empty() {
            models = listed;
        }
        if models.is_empty() {
            self.provider_notice =
                Some("O endpoint não listou modelos; escreva pelo menos um.".to_string());
            cx.notify();
            return;
        }
        let key = endpoint_key(&key_text);
        if let Some(form) = self.endpoint.as_mut() {
            form.step = EndpointStep::Saving;
        }
        if let Some(token) = self.endpoint_cancel.take() {
            token.store(true, Ordering::SeqCst);
        }
        // A chave não fica no editor depois de sair daqui.
        self.endpoint_key.update(cx, |editor, cx| {
            editor.set_masked(true, cx);
            editor.clear(cx);
        });
        self.endpoint = None;
        self.provider_notice = None;
        cx.notify();
        let endpoint = local::Endpoint {
            provider,
            base_url,
            api,
            key,
            models,
        };
        self.save_endpoint(endpoint, cx);
    }

    fn cancel_endpoint(&mut self, cx: &mut Context<Self>) {
        if let Some(token) = self.endpoint_cancel.take() {
            token.store(true, Ordering::SeqCst);
        }
        self.endpoint = None;
        self.endpoint_key.update(cx, |editor, cx| {
            editor.set_masked(true, cx);
            editor.clear(cx);
        });
        self.provider_notice = None;
        cx.notify();
    }

    /// Formulário do endpoint compatível com OpenAI. A chave nunca é
    /// publicada no probe: só o modo de exibição e o tamanho.
    fn endpoint_form(&mut self, page: Div, cx: &mut Context<Self>) -> AnyElement {
        let Some((api, step, validated)) = self
            .endpoint
            .as_ref()
            .map(|form| (form.api, form.step.clone(), form.validated))
        else {
            return page.into_any_element();
        };
        let provider = self.endpoint_id.read(cx).text(cx).trim().to_string();
        let base_url = self.endpoint_url.read(cx).text(cx).trim().to_string();
        let key_text = self.endpoint_key.read(cx).text(cx);
        let key_masked = self.endpoint_key.read(cx).masked;
        let key_length = key_text.chars().count();
        let models_text = self.endpoint_models.read(cx).text(cx);
        let fingerprint =
            endpoint_fingerprint(&provider, &base_url, api, key_text.trim(), &models_text);
        let changed = matches!(step, EndpointStep::Valid(_)) && validated != Some(fingerprint);
        let probe = serde_json::json!({
            "step": endpoint_step_id(&step),
            "api": api.id(),
            "key_masked": key_masked,
            "key_length": key_length,
        });
        let mut form = div()
            .id("providers-endpoint-form")
            .flex()
            .flex_col()
            .gap(px(8.))
            .test_probe(|| "providers-endpoint".into(), move || probe.clone())
            .child(
                div()
                    .text_size(px(theme::text_sm()))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme::text())
                    .child("Endpoint compatível com OpenAI"),
            )
            .child(endpoint_field("Nome do provedor", self.endpoint_id.clone()))
            .child(endpoint_field("URL base", self.endpoint_url.clone()));
        let mut selector = div().flex().flex_row().items_center().gap(px(6.)).child(
            div()
                .text_size(px(theme::text_xs()))
                .text_color(theme::dim())
                .child("Tipo de API"),
        );
        for choice in [local::Api::OpenAiCompletions, local::Api::OpenAiResponses] {
            let active = choice == api;
            let id = match choice {
                local::Api::OpenAiCompletions => "providers-endpoint-api-completions",
                local::Api::OpenAiResponses => "providers-endpoint-api-responses",
            };
            selector = selector.child(
                control(
                    id,
                    choice.label(),
                    cx.listener(move |this, _, _, cx| {
                        if let Some(form) = this.endpoint.as_mut() {
                            form.api = choice;
                        }
                        cx.notify();
                    }),
                )
                .when(active, |el| {
                    el.bg(theme::surface_2())
                        .border_color(theme::line())
                        .text_color(theme::text())
                }),
            );
        }
        form = form
            .child(selector)
            .child(endpoint_field(
                "Chave de API (opcional)",
                self.endpoint_key.clone(),
            ))
            .child(note(
                "A chave é gravada em models.json, que o Pi lê; o Dish não a guarda em preferências nem em registro. Você também pode escrever $NOME_DA_VARIÁVEL.",
            ))
            .child(endpoint_field("Modelos", self.endpoint_models.clone()));
        match &step {
            EndpointStep::Editing => {}
            EndpointStep::Validating => {
                form = form.child(note("Validando…"));
            }
            EndpointStep::Valid(models) => {
                form = form.child(note(&format!(
                    "Endpoint respondeu com {}.",
                    model_count(models.len())
                )));
                if !models.is_empty() {
                    let mut list = div()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .font_family(theme::font_mono())
                        .text_size(px(theme::text_xs()))
                        .text_color(theme::dim());
                    for id in models.iter().take(12) {
                        list = list.child(div().truncate().child(SharedString::from(id.clone())));
                    }
                    form = form.child(list);
                }
            }
            EndpointStep::Invalid(message) => {
                form = form.child(note(message));
            }
            EndpointStep::Saving => {
                form = form.child(note("Salvando em models.json…"));
            }
        }
        if changed {
            form = form.child(note(
                "Valide de novo: os campos mudaram desde a última validação.",
            ));
        }
        form = form.child(actions_row(vec![
            control(
                "providers-endpoint-validate",
                "Validar",
                cx.listener(|this, _, _, cx| this.validate_endpoint(cx)),
            ),
            control(
                "providers-endpoint-save",
                "Salvar",
                cx.listener(|this, _, _, cx| this.submit_endpoint(cx)),
            ),
            control(
                "providers-endpoint-cancel",
                "Cancelar",
                cx.listener(|this, _, _, cx| this.cancel_endpoint(cx)),
            ),
        ]));
        page.child(form).into_any_element()
    }

    pub fn suspend(&mut self, cx: &mut Context<Self>) {
        self.open = false;
        self.previous_focus = None;
        self.search.update(cx, |editor, cx| editor.clear(cx));
        // Fechar a tela não pode deixar um login pendurado nem um processo vivo.
        self.session = None;
        self.login = None;
        self.confirming_logout = None;
        self.reset_answer(false, cx);
        self.reset_local_and_endpoint(cx);
        // Reabrir a tela relê o estado: a credencial pode ter mudado no Pi.
        self.providers = ProvidersView::Idle;
        cx.notify();
    }
}

/// Executa a leitura e traduz falhas do processo em uma mensagem visível.
fn query_mcp(program: &str) -> Result<crate::mcp_status::McpStatus, String> {
    let mut command = std::process::Command::new(program);
    command.args(["mcp", "list", "--json"]);
    let output = crate::process::run(
        command,
        std::time::Duration::from_secs(15),
        512 * 1024,
        None,
        None,
    )
    .map_err(|error| {
        if error.kind() == std::io::ErrorKind::TimedOut {
            "O Pi não respondeu em 15 segundos.".to_string()
        } else {
            format!("Não foi possível executar o Pi ({program}): {error}")
        }
    })?;
    crate::mcp_status::parse(&output.stdout).map_err(|error| match output.status.code() {
        Some(code) if code != 0 => format!("{error:#} (o Pi saiu com o código {code})"),
        _ => format!("{error:#}"),
    })
}

fn column() -> Div {
    div().flex().flex_col().gap(px(12.)).min_w(px(0.))
}

/// Agrupa os modelos por provedor, com os nomes em ordem alfabética dentro de
/// cada grupo. O `BTreeMap` mantém os provedores em ordem alfabética também.
fn grouped_models(models: &[(String, String)]) -> BTreeMap<&str, Vec<&str>> {
    let mut providers: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (provider, id) in models {
        providers
            .entry(provider.as_str())
            .or_default()
            .push(id.as_str());
    }
    for ids in providers.values_mut() {
        ids.sort_unstable();
    }
    providers
}

/// Estado de um grupo no seletor: tudo ligado, tudo desligado ou misto.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum SwitchState {
    Off,
    Mixed,
    On,
}

/// Estado do grupo a partir das chaves dos seus modelos.
fn group_state(keys: &[String], hidden: &BTreeSet<String>) -> SwitchState {
    let hidden_count = keys.iter().filter(|key| hidden.contains(*key)).count();
    if hidden_count == 0 {
        SwitchState::On
    } else if hidden_count == keys.len() {
        SwitchState::Off
    } else {
        SwitchState::Mixed
    }
}

/// Chave de liga/desliga: trilho com o botão, na linguagem da interface
/// (acento quando ligada, linha quando desligada, botão centrado quando misto).
fn switch(
    id: impl Into<ElementId>,
    state: SwitchState,
    click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let on = state == SwitchState::On;
    let id: ElementId = id.into();
    let knob_color = match state {
        SwitchState::On => theme::on_accent(),
        SwitchState::Mixed => theme::dim(),
        SwitchState::Off => theme::faint(),
    };
    div()
        .id(id.clone())
        .relative()
        .flex_none()
        .w(px(34.))
        .h(px(18.))
        .rounded(px(9.))
        .cursor_pointer()
        .bg(if on { theme::accent() } else { theme::inset() })
        .border_1()
        .border_color(if on {
            theme::accent()
        } else {
            theme::line_strong()
        })
        .child(match state {
            SwitchState::Mixed => crate::ui::switch_knob_mixed(knob_color).into_any_element(),
            _ => crate::ui::switch_knob(
                (id, if on { "knob-on" } else { "knob-off" }),
                on,
                knob_color,
            )
            .into_any_element(),
        })
        // O interruptor é o alvo próprio; em linhas toda-clicáveis ele não
        // pode repetir o mesmo giro duas vezes.
        .on_click(
            move |event: &ClickEvent, window: &mut Window, cx: &mut App| {
                cx.stop_propagation();
                click(event, window, cx);
            },
        )
}
fn local_idle() -> Vec<LocalProbe> {
    local::LocalService::ALL
        .iter()
        .map(|_| LocalProbe::Idle)
        .collect()
}

/// Estado de uma linha local, em texto curto e cor neutra por padrão.
fn local_status(value: &str, color: gpui::Hsla) -> Div {
    div()
        .flex_none()
        .text_size(px(theme::text_xs()))
        .text_color(color)
        .child(SharedString::from(value.to_owned()))
}

/// Rótulo e caixa de um campo do formulário, no mesmo poço escuro da resposta
/// secreta do login.
fn endpoint_field(label: &str, editor: Entity<Editor>) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(4.))
        .child(
            div()
                .text_size(px(theme::text_xs()))
                .text_color(theme::dim())
                .child(SharedString::from(label.to_owned())),
        )
        .child(
            div()
                .p(px(8.))
                .rounded(theme::r_technical())
                .bg(theme::inset())
                .border_1()
                .border_color(theme::line_soft())
                .child(editor),
        )
}

fn endpoint_step_id(step: &EndpointStep) -> &'static str {
    match step {
        EndpointStep::Editing => "editing",
        EndpointStep::Validating => "validating",
        EndpointStep::Valid(_) => "valid",
        EndpointStep::Invalid(_) => "invalid",
        EndpointStep::Saving => "saving",
    }
}

/// Lista de modelos digitada: vírgula, espaço ou quebra de linha separam um id
/// do outro; repetidos são descartados.
fn split_models(text: &str) -> Vec<String> {
    let mut models = Vec::new();
    for token in text.split(|character: char| character == ',' || character.is_whitespace()) {
        let token = token.trim();
        if token.is_empty()
            || models
                .iter()
                .any(|existing: &String| existing.as_str() == token)
        {
            continue;
        }
        models.push(token.to_string());
    }
    models
}

/// Chave do endpoint sem espaços acidentais de colagem; vazia vira ausência.
fn endpoint_key(text: &str) -> Option<String> {
    Some(text.trim().to_string()).filter(|key| !key.is_empty())
}

/// Identidade dos campos validados. A chave entra no hash, mas não é guardada
/// em lugar nenhum — nem no estado, nem em mensagem, nem em registro.
fn endpoint_fingerprint(
    provider: &str,
    base_url: &str,
    api: local::Api,
    key: &str,
    models_text: &str,
) -> u64 {
    let mut hasher = DefaultHasher::new();
    (provider, base_url, api.id(), key, models_text).hash(&mut hasher);
    hasher.finish()
}

/// Raiz sem esquema, como aparece na linha de status ("127.0.0.1:11434").
fn root_label(root: &str) -> &str {
    root.strip_prefix("http://")
        .or_else(|| root.strip_prefix("https://"))
        .unwrap_or(root)
        .trim_end_matches('/')
}

fn note(value: &str) -> Div {
    div()
        .text_size(px(theme::text_sm()))
        .text_color(theme::dim())
        .child(SharedString::from(value.to_owned()))
}
/// Fileira de ações: mesma medida em toda a seção.
fn actions_row(actions: Vec<Stateful<Div>>) -> Div {
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.))
        .children(actions)
}

fn control(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    // O padding desconta a borda: a caixa final fica com as mesmas medidas da
    // versão sem fio, e o conteúdo abaixo não desliza um pixel.
    div()
        .id(id)
        .px(px(11.))
        .py(px(7.))
        .rounded(theme::r_control())
        .bg(theme::surface_2())
        .border_1()
        .border_color(theme::line_soft())
        .text_color(theme::dim())
        .cursor_pointer()
        .hover(|s| s.bg(theme::hover()).text_color(theme::text()))
        .on_click(click)
        .child(label.into())
}
/// Uma linha de servidor MCP. Nome, caminhos e transporte são dados de
/// máquina: fonte monoespaçada, sem cartão — só a hairline entre servidores.
fn mcp_server_row(index: usize, server: &mcp_status::McpServer) -> AnyElement {
    let name = server.name.clone();
    let state = server.state.clone();
    let exposure = server.exposure.clone();
    let enabled = server.enabled;
    let tools = server.tools.len();
    let tool_names = server.tools.clone();
    let scope = server.scope.clone();
    let source = server.source.clone();
    let transport_value = server.transport.clone();
    let error_value = server.error.clone();
    let stderr_value = server.stderr.clone();
    let resources = server.resources;
    let override_source = server.override_source.clone();
    let auth_provider = server.auth_provider.clone();
    let display_name = server.name.clone();
    let display_state = mcp_status::display_state(server).to_string();
    let state_color = if !server.enabled {
        theme::faint()
    } else if server.state == "failed" || server.state == "needs-auth" || server.error.is_some() {
        theme::running()
    } else {
        theme::text()
    };
    let meta = match (server.scope.as_str(), server.source.as_deref()) {
        ("", Some(source)) => Some(source.to_string()),
        ("", None) => None,
        (scope, Some(source)) if !source.is_empty() => Some(format!("{scope} · {source}")),
        (scope, _) => Some(scope.to_string()),
    };
    let mut detail = if server.exposure.is_empty() {
        mcp_status::tool_count_label(server.tools.len())
    } else {
        format!(
            "exposição {} · {}",
            server.exposure,
            mcp_status::tool_count_label(server.tools.len())
        )
    };
    if server.resources {
        detail.push_str(" · recursos");
    }
    let tools_text = if server.tools.is_empty() {
        None
    } else {
        Some(format!("tools: {}", mcp_status::tools_label(server)))
    };
    let override_text = server
        .override_source
        .as_ref()
        .map(|source| format!("sobrepõe: {source}"));
    let sign_in_text = mcp_status::sign_in_hint(server).map(|hint| format!("entrar: {hint}"));
    let transport = server.transport.clone();
    let error = server.error.clone();
    let stderr = server
        .stderr
        .clone()
        .filter(|tail| error.as_deref() != Some(tail.as_str()));
    let mut row = div()
        .id(SharedString::from(format!("mcp-server-{index}")))
        .flex()
        .flex_col()
        .gap(px(theme::S2))
        .pt(px(theme::S3))
        .border_t_1()
        .border_color(theme::line_soft())
        .test_probe(
            move || format!("settings-mcp-row-{index}"),
            move || {
                serde_json::json!({
                    "name": name,
                    "state": state,
                    "enabled": enabled,
                    "exposure": exposure,
                    "tools": tools,
                    "tool_names": tool_names,
                    "scope": scope,
                    "source": source,
                    "transport": transport_value,
                    "error": error_value,
                    "stderr": stderr_value,
                    "resources": resources,
                    "override_source": override_source,
                    "auth_provider": auth_provider,
                })
            },
        )
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(theme::S2))
                .min_w(px(0.))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .truncate()
                        .font_family(theme::font_mono())
                        .text_size(px(theme::text_sm()))
                        .text_color(theme::text())
                        .child(SharedString::from(display_name)),
                )
                .child(
                    div()
                        .flex_none()
                        .font_family(theme::font_mono())
                        .text_size(px(theme::text_xs()))
                        .text_color(state_color)
                        .child(SharedString::from(display_state)),
                ),
        );
    if let Some(meta) = meta {
        row = row.child(
            div()
                .min_w(px(0.))
                .truncate()
                .font_family(theme::font_mono())
                .text_size(px(theme::text_xs()))
                .text_color(theme::dim())
                .child(SharedString::from(meta)),
        );
    }
    if !transport.is_empty() {
        row = row.child(
            div()
                .min_w(px(0.))
                .truncate()
                .font_family(theme::font_mono())
                .text_size(px(theme::text_xs()))
                .text_color(theme::faint())
                .child(SharedString::from(transport)),
        );
    }
    row = row.child(
        div()
            .min_w(px(0.))
            .font_family(theme::font_mono())
            .text_size(px(theme::text_xs()))
            .text_color(theme::dim())
            .child(SharedString::from(detail)),
    );
    if let Some(tools) = tools_text {
        // Os nomes quebram de linha sem resumo: são o que o servidor expõe.
        row = row.child(
            div()
                .min_w(px(0.))
                .font_family(theme::font_mono())
                .text_size(px(theme::text_xs()))
                .line_height(px(theme::text_xs_line()))
                .text_color(theme::faint())
                .child(SharedString::from(tools)),
        );
    }
    if let Some(override_text) = override_text {
        row = row.child(
            div()
                .min_w(px(0.))
                .truncate()
                .font_family(theme::font_mono())
                .text_size(px(theme::text_xs()))
                .text_color(theme::faint())
                .child(SharedString::from(override_text)),
        );
    }
    if let Some(sign_in) = sign_in_text {
        row = row.child(
            div()
                .min_w(px(0.))
                .truncate()
                .font_family(theme::font_mono())
                .text_size(px(theme::text_xs()))
                .text_color(theme::dim())
                .child(SharedString::from(sign_in)),
        );
    }
    if let Some(error) = error {
        row = row.child(
            div()
                .min_w(px(0.))
                .font_family(theme::font_mono())
                .text_size(px(theme::text_xs()))
                .line_height(px(theme::text_xs_line()))
                .text_color(theme::running())
                .child(SharedString::from(error)),
        );
    }
    if let Some(stderr) = stderr {
        row = row.child(
            div()
                .min_w(px(0.))
                .font_family(theme::font_mono())
                .text_size(px(theme::text_xs()))
                .line_height(px(theme::text_xs_line()))
                .text_color(theme::running())
                .child(SharedString::from(format!("stderr: {stderr}"))),
        );
    }
    row.into_any_element()
}

/// Falha do comando ou avisos de topo: mensagem inteira, sem resumo.
fn mcp_message_block(title: &str, message: &str) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(theme::S1))
        .p(px(theme::S3))
        .rounded(theme::r_control())
        .bg(theme::surface_2())
        .border_1()
        .border_color(theme::line_soft())
        .child(
            div()
                .text_size(px(theme::text_xs()))
                .text_color(theme::faint())
                .child(SharedString::from(title.to_owned())),
        )
        .child(
            div()
                .min_w(px(0.))
                .font_family(theme::font_mono())
                .text_size(px(theme::text_xs()))
                .line_height(px(theme::text_xs_line()))
                .text_color(theme::running())
                .child(SharedString::from(message.to_owned())),
        )
}

/// Linha do menu lateral: o mesmo vocabulário da navegação principal — texto
/// sobre o painel, sem caixa; o fundo só aparece no hover e na seção ativa.
fn menu_item(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    probe: Option<&'static str>,
    click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let item = div()
        .id(id)
        .px(px(theme::S3))
        .py(px(6.))
        .rounded(theme::r_control())
        .border_1()
        .border_color(gpui::transparent_black())
        .text_color(theme::dim())
        .cursor_pointer()
        .hover(|s| s.bg(theme::hover()).text_color(theme::text()))
        .on_click(click);
    // A sonda entra antes do rótulo: posicionada em absoluto com `top: auto`,
    // ela herda a posição estática do fluxo; depois do texto, ficaria deslocada
    // e um clique no centro cairia no item seguinte.
    let item = match probe {
        Some(probe) => item.test_probe(move || probe.to_string(), || serde_json::json!({})),
        None => item,
    };
    item.child(label.into())
}

/// Mesma caixa de `control`, sem clique: a ação existe mas está bloqueada.
fn disabled_control(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Stateful<Div> {
    div()
        .id(id)
        .px(px(11.))
        .py(px(7.))
        .rounded(theme::r_control())
        .bg(theme::surface_2())
        .border_1()
        .border_color(theme::line_soft())
        .text_color(theme::dim())
        .opacity(0.5)
        .child(label.into())
}

/// Uma linha do catálogo de temas: amostras, nome, aparência e a escolha.
fn theme_row(item: &theme::Theme, selected: bool, cx: &mut Context<Settings>) -> AnyElement {
    let mut swatches = div().flex().flex_row().gap(px(2.)).flex_none();
    for color in [item.bg, item.surface_2, item.text, item.brand] {
        swatches = swatches.child(
            div()
                .size(px(14.))
                .rounded(px(3.))
                .bg(color)
                .border_1()
                .border_color(item.line),
        );
    }
    let appearance = if item.dark { "Escuro" } else { "Claro" };
    let detail = if item.user {
        format!(
            "{appearance} · {}.json",
            item.id.trim_start_matches("user:")
        )
    } else {
        appearance.to_string()
    };
    let id = item.id.clone();
    div()
        .id(SharedString::from(format!("theme-{id}")))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(12.))
        .px(px(12.))
        .py(px(8.))
        .rounded(theme::r_control())
        .border_1()
        .cursor_pointer()
        .when(selected, |el| {
            el.bg(theme::surface_2()).border_color(theme::line())
        })
        .when(!selected, |el| {
            el.border_color(theme::line_soft())
                .hover(|style| style.bg(theme::surface_2()))
        })
        .on_click(cx.listener(move |this, _, _, cx| {
            this.theme = Some(id.clone());
            cx.emit(SettingsEvent::Theme(id.clone()));
            cx.notify();
        }))
        .child(swatches)
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(
                    div()
                        .text_size(px(theme::text_sm()))
                        .text_color(theme::text())
                        .truncate()
                        .child(SharedString::from(item.name.clone())),
                )
                .child(
                    div()
                        .text_size(px(theme::text_xs()))
                        .text_color(theme::faint())
                        .truncate()
                        .child(SharedString::from(detail)),
                ),
        )
        .when(selected, |el| {
            el.child(crate::ui::icons::icon(
                crate::ui::icons::Icon::Check,
                13.,
                theme::accent(),
            ))
        })
        .into_any_element()
}

/// Um cursor do controle segmentado da Aparência, na mesma linguagem dos
/// filtros da navegação: poço escuro com o item ativo em superfície clara.
fn appearance_segment(
    id: &'static str,
    label: &'static str,
    active: bool,
    cx: &mut Context<Settings>,
    run: impl Fn(&mut Settings, &mut Context<Settings>) + 'static,
) -> AnyElement {
    div()
        .id(id)
        .min_w(px(0.))
        .px(px(theme::S2))
        .py(px(3.))
        .rounded(theme::r_small())
        .when(active, |el| {
            el.bg(theme::surface_2())
                .border_1()
                .border_color(theme::line())
                .text_color(theme::text())
                .font_weight(FontWeight::MEDIUM)
        })
        .when(!active, |el| {
            el.cursor_pointer()
                .border_1()
                .border_color(transparent_black())
                .text_color(theme::faint())
                .hover(|s| s.bg(theme::hover()).text_color(theme::text()))
        })
        .text_size(px(theme::text_xs()))
        .truncate()
        .test_probe(
            move || format!("{id}-probe"),
            move || serde_json::json!({ "active": active }),
        )
        .on_click(cx.listener(move |this, _: &ClickEvent, _window, cx| {
            run(this, cx);
        }))
        .child(SharedString::from(label.to_owned()))
        .into_any_element()
}

/// Tamanho em base 1024, uma casa decimal, com vírgula decimal.
pub(crate) fn format_size(bytes: u64) -> String {
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64;
    let mut unit = "B";
    for next in ["KB", "MB", "GB", "TB"] {
        if value < 1024.0 {
            break;
        }
        value /= 1024.0;
        unit = next;
    }
    format!("{value:.1} {unit}").replace('.', ",")
}

/// "1 sessão" / "N sessões".
fn session_count_label(count: usize) -> String {
    if count == 1 {
        "1 sessão".to_string()
    } else {
        format!("{count} sessões")
    }
}

/// "1 modelo" não é "1 modelos": a contagem aparece em toda linha.
fn model_count(models: usize) -> String {
    if models == 1 {
        "1 modelo".to_string()
    } else {
        format!("{models} modelos")
    }
}

/// Título de página: uma linha, sem rótulo de seção novo — é a mesma palavra
/// do menu à esquerda.
fn page_title(label: &str) -> Div {
    div()
        .mb(px(theme::S2))
        .font_family(theme::FONT_PROSE)
        .text_size(px(theme::settings_title()))
        .line_height(px(theme::settings_title_line()))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme::text())
        .child(SharedString::from(label.to_owned()))
}

impl Render for Settings {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.open {
            return div().into_any_element();
        }
        // Configurações é uma página ao lado do trilho, não um modal.
        let width = f32::from(window.bounds().size.width) - theme::RAIL_WIDTH;
        let compact = width < 760.;
        let mut menu = div().flex().flex_col().gap(px(2.)).w(px(184.)).flex_none().when(compact, |el| {
            el.w_full().flex_row().flex_wrap().gap(px(theme::S1))
        });
        for (section, label, id) in [
            (Section::App, "Aplicativo", "settings-app"),
            (Section::Appearance, "Aparência", "settings-appearance"),
            (Section::Navigation, "Navegação", "settings-navigation"),
            (Section::Providers, "Provedores", "settings-providers"),
            (Section::Models, "Modelos", "settings-models"),
            (Section::Mcp, "MCP", "settings-mcp"),
            (Section::Sessions, "Sessões", "settings-sessions"),
            (Section::Keys, "Atalhos de teclado", "settings-keys"),
            (Section::About, "Sobre / Pi", "settings-about"),
        ] {
            let item = menu_item(
                id,
                label,
                (section == Section::Mcp).then_some("settings-mcp"),
                cx.listener(move |this, _, window, cx| {
                    let changed = this.section != section;
                    this.section = section;
                    if section == Section::Keys {
                        this.search.read(cx).focus_handle.clone().focus(window, cx);
                    } else {
                        this.focus.focus(window, cx);
                    }
                    if section == Section::Providers {
                        this.refresh_providers(cx);
                        this.start_local_detection(cx);
                    }
                    if section == Section::About {
                        this.diagnostic_log_lines = crate::logging::recent_lines(50);
                        this.refresh_pi_version(cx);
                    }
                    if section == Section::Mcp && changed {
                        this.refresh_mcp(cx);
                    }
                    cx.notify();
                }),
            )
            .when(self.section == section, |el| {
                el
                    // A escolha na esquerda é neutra: o accent é do raciocínio,
                    // e não muda de cor porque uma tela de configurações abriu.
                    .bg(theme::surface_2())
                    .border_color(theme::line_soft())
                    .text_color(theme::text())
                    .font_weight(FontWeight::MEDIUM)
            });
            // O item do menu leva o id que abre a seção; a página aberta tem
            // sonda própria ("settings-mcp-page"), sem colisão de ids.
            menu = menu.child(item);
        }
        let content = match self.section {
            Section::App => {
                let mut page = column().child(page_title("Aplicativo"));
                for (id, label, current) in [
                    ("details", "Painel de detalhes", self.details),
                    ("navigation", "Navegação de sessões", self.navigation),
                    ("thinking", "Raciocínio expandido", self.thinking),
                    (
                        "generated_titles",
                        "Títulos gerados por modelo",
                        self.titles,
                    ),
                    (
                        "completion_sound",
                        "Som ao concluir em segundo plano",
                        self.sound,
                    ),
                    (
                        "completion_notification",
                        "Notificação ao concluir em segundo plano",
                        self.notification,
                    ),
                ] {
                    // Linha inteira clicável — o interruptor é o estado, não
                    // o único alvo.
                    page = page.child(
                        div()
                            .id(id)
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(12.))
                            .px(px(12.))
                            .py(px(8.))
                            .rounded(theme::r_control())
                            .bg(theme::surface_2())
                            .border_1()
                            .border_color(theme::line_soft())
                            .cursor_pointer()
                            .hover(|s| s.bg(theme::hover()).border_color(theme::line()))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                match id {
                                    "details" => this.details = !current,
                                    "navigation" => this.navigation = !current,
                                    "thinking" => this.thinking = !current,
                                    "generated_titles" => this.titles = !current,
                                    "completion_sound" => this.sound = !current,
                                    _ => this.notification = !current,
                                }
                                cx.emit(SettingsEvent::Preference(id, !current));
                                cx.notify();
                            }))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.))
                                    .text_size(px(theme::text_sm()))
                                    .text_color(theme::dim())
                                    .child(SharedString::from(label.to_owned())),
                            )
                            .child(switch(
                                SharedString::from(format!("{id}-switch")),
                                if current {
                                    SwitchState::On
                                } else {
                                    SwitchState::Off
                                },
                                cx.listener(move |this, _, _, cx| {
                                    match id {
                                        "details" => this.details = !current,
                                        "navigation" => this.navigation = !current,
                                        "thinking" => this.thinking = !current,
                                        "generated_titles" => this.titles = !current,
                                        "completion_sound" => this.sound = !current,
                                        _ => this.notification = !current,
                                    }
                                    cx.emit(SettingsEvent::Preference(id, !current));
                                    cx.notify();
                                }),
                            )),
                    );
                    if id == "completion_sound" && self.sound {
                        page = page.child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(12.))
                                .px(px(12.))
                                .py(px(8.))
                                .child(
                                    div()
                                        .flex_1()
                                        .text_size(px(theme::text_sm()))
                                        .text_color(theme::dim())
                                        .child("Volume do som"),
                                )
                                .child(control(
                                    "completion-volume-down",
                                    "−",
                                    cx.listener(|this, _, _, cx| {
                                        this.sound_volume = this.sound_volume.saturating_sub(5);
                                        cx.emit(SettingsEvent::CompletionSoundVolume(
                                            this.sound_volume,
                                        ));
                                        cx.notify();
                                    }),
                                ))
                                .child(
                                    div()
                                        .text_size(px(theme::text_sm()))
                                        .text_color(theme::text())
                                        .child(format!("{}%", self.sound_volume)),
                                )
                                .child(control(
                                    "completion-volume-up",
                                    "+",
                                    cx.listener(|this, _, _, cx| {
                                        this.sound_volume =
                                            this.sound_volume.saturating_add(5).min(100);
                                        cx.emit(SettingsEvent::CompletionSoundVolume(
                                            this.sound_volume,
                                        ));
                                        cx.notify();
                                    }),
                                )),
                        );
                    }
                }
                page = page.child(note("Gera um nome curto para o primeiro pedido relevante com o modelo da sessão (gasta tokens) e salva no Pi ao terminar a rodada. Nomes já definidos são preservados. Se falhar, mantém o texto do pedido e avisa; desative e reative para tentar novamente."));
                page.into_any_element()
            }
            Section::Appearance => {
                let mut page = column().child(page_title("Aparência")).child(note(
                    "Vale para todas as janelas e é salva entre execuções. O modo Sistema acompanha o tema do desktop; sem preferência do sistema, o Dish fica claro.",
                ));
                let mut segments = div()
                    .flex()
                    .flex_row()
                    .items_stretch()
                    .p(px(2.))
                    .gap(px(1.))
                    .rounded(theme::r_control())
                    .bg(theme::inset())
                    .border_1()
                    .border_color(theme::line_soft());
                for (mode, label, id) in [
                    (AppearanceMode::System, "Sistema", "appearance-system"),
                    (AppearanceMode::Dark, "Escuro", "appearance-dark"),
                    (AppearanceMode::Light, "Claro", "appearance-light"),
                ] {
                    // O segmento mostra a aparência em vigor; a lista mostra
                    // o tema fixado (ou o padrão dela, quando não há fixado).
                    let active = self.appearance == mode;
                    segments = segments.child(appearance_segment(
                        id,
                        label,
                        active,
                        cx,
                        move |this, cx| {
                            this.appearance = mode;
                            this.theme = None;
                            cx.emit(SettingsEvent::Appearance(mode));
                            cx.notify();
                        },
                    ));
                }
                page = page.child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(12.))
                        .px(px(12.))
                        .py(px(8.))
                        .rounded(theme::r_control())
                        .bg(theme::surface_2())
                        .border_1()
                        .border_color(theme::line_soft())
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .text_size(px(theme::text_sm()))
                                .text_color(theme::dim())
                                .child("Tema padrão"),
                        )
                        .child(segments),
                );
                // Tamanho do texto: os três degraus conferidos na largura de
                // leitura. Cada segmento leva um probe inerte para o smoke
                // medir a escolha sem tocar no estado interno.
                let mut scale_segments = div()
                    .flex()
                    .flex_row()
                    .items_stretch()
                    .p(px(2.))
                    .gap(px(1.))
                    .rounded(theme::r_control())
                    .bg(theme::inset())
                    .border_1()
                    .border_color(theme::line_soft());
                for scale in TextScale::ALL {
                    let id = scale.id();
                    let active = self.text_scale == scale;
                    scale_segments = scale_segments.child(appearance_segment(
                        id,
                        scale.label(),
                        active,
                        cx,
                        move |this, cx| {
                            this.text_scale = scale;
                            cx.emit(SettingsEvent::TextScale(scale));
                            cx.notify();
                        },
                    ));
                }
                page = page.child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(12.))
                        .px(px(12.))
                        .py(px(8.))
                        .rounded(theme::r_control())
                        .bg(theme::surface_2())
                        .border_1()
                        .border_color(theme::line_soft())
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .text_size(px(theme::text_sm()))
                                .text_color(theme::dim())
                                .child("Tamanho do texto"),
                        )
                        .child(scale_segments),
                );
                page = page.child(note(
                    "Compacto reduz a leitura e a interface para 85%; Grande amplia para 115%. A entrelinha acompanha e a largura da coluna não muda.",
                ));
                let reduced = cx.reduce_motion();
                page = page.child(
                    div().id("reduce-motion").flex().items_center().gap(px(theme::S4))
                        .py(px(theme::S3)).border_b_1().border_color(theme::line_soft())
                        .cursor_pointer().focusable().tab_index(0)
                        .hover(|style| style.bg(theme::hover()))
                        .focus(|style| style.shadow(theme::focus_ring()))
                        .on_click(cx.listener(move |_, _, _, cx| {
                            cx.set_reduce_motion(!reduced);
                            cx.emit(SettingsEvent::Preference("reduce_motion", !reduced));
                            cx.notify();
                        }))
                        .on_key_down(cx.listener(move |_, event: &KeyDownEvent, window, cx| {
                            if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                                cx.set_reduce_motion(!reduced);
                                cx.emit(SettingsEvent::Preference("reduce_motion", !reduced));
                                cx.notify();
                                cx.stop_propagation();
                            } else if event.keystroke.key == "tab" {
                                if event.keystroke.modifiers.shift { window.focus_prev(cx); } else { window.focus_next(cx); }
                                cx.stop_propagation();
                            }
                        }))
                        .child(div().flex_1().min_w(px(0.)).flex().flex_col().gap(px(theme::S1))
                            .child(div().text_color(theme::text()).child("Reduzir movimento"))
                            .child(note("Desativa transições e mantém indicadores de atividade estáticos.")))
                        .child(switch("reduce-motion-switch",
                            if reduced { SwitchState::On } else { SwitchState::Off },
                            cx.listener(move |_, _, _, cx| {
                                cx.set_reduce_motion(!reduced);
                                cx.emit(SettingsEvent::Preference("reduce_motion", !reduced));
                                cx.notify();
                            }))),
                );
                let mut themes = div().flex().flex_col().gap(px(6.));
                for (label, dark) in [("Escuros", true), ("Claros", false)] {
                    let mut group = div().flex().flex_col().gap(px(6.)).child(
                        div()
                            .text_size(px(theme::text_sm()))
                            .text_color(theme::dim())
                            .child(label),
                    );
                    for item in theme::themes().iter().filter(|item| item.dark == dark) {
                        // Sem tema fixado, o marcado é o que está em uso agora —
                        // inclusive quando `Sistema` escolheu pelo desktop.
                        let selected = self
                            .theme
                            .as_deref()
                            .map_or(theme::active().id == item.id, |id| id == item.id);
                        group = group.child(theme_row(item, selected, cx));
                    }
                    themes = themes.child(group);
                }
                page = page.child(themes).child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(12.))
                        .flex_wrap()
                        .child(control(
                            "themes-open",
                            "Abrir pasta de temas",
                            cx.listener(|_, _, _, cx| cx.emit(SettingsEvent::OpenThemes)),
                        ))
                        .child(note(
                            "Um arquivo .json por tema, lido quando o Dish abre (docs/themes.md).",
                        )),
                );
                page.into_any_element()
            }
            Section::Navigation => self.navigation_page(cx),
            Section::Providers => self.providers_page(window, cx),
            Section::Models => {
                let mut page = column().child("Modelos").child(note(
                    "Oculta modelos apenas no seletor do Dish. O Pi continua com a lista completa; nada é alterado na configuração dele.",
                ));
                if self.models.is_empty() {
                    page = page.child(note(
                        "Nenhum modelo disponível ainda: abra uma conversa para o Pi informar a lista.",
                    ));
                }
                let hidden_count = self
                    .models
                    .iter()
                    .filter(|(provider, id)| self.hidden.contains(&format!("{provider}/{id}")))
                    .count();
                let mut actions = div().flex().flex_row().gap(px(8.));
                if hidden_count > 0 {
                    actions = actions.child(control(
                        "models-show-all",
                        "Mostrar todos",
                        cx.listener(|this, _, _, cx| {
                            this.hidden.clear();
                            cx.emit(SettingsEvent::ShowAllModels);
                            cx.notify();
                        }),
                    ));
                }
                if hidden_count < self.models.len() {
                    let all: Vec<String> = self
                        .models
                        .iter()
                        .map(|(provider, id)| format!("{provider}/{id}"))
                        .collect();
                    actions = actions.child(control(
                        "models-hide-all",
                        "Ocultar todos",
                        cx.listener(move |this, _, _, cx| {
                            for key in &all {
                                this.hidden.insert(key.clone());
                            }
                            cx.emit(SettingsEvent::ModelsVisibility(all.clone(), false));
                            cx.notify();
                        }),
                    ));
                }
                if hidden_count > 0 || hidden_count < self.models.len() {
                    page = page.child(actions);
                }
                // Agrupado por provedor, em ordem alfabética dentro do grupo.
                for (provider, ids) in grouped_models(&self.models) {
                    let keys: Vec<String> =
                        ids.iter().map(|id| format!("{provider}/{id}")).collect();
                    let state = group_state(&keys, &self.hidden);
                    let group_keys = keys.clone();
                    let mut group = column().gap(px(2.)).child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(12.))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.))
                                    .truncate()
                                    .font_family(theme::font_mono())
                                    .text_size(px(theme::TEXT_MICRO))
                                    .text_color(theme::faint())
                                    .child(SharedString::from(provider.to_string())),
                            )
                            .child({
                                let probe_name = format!("provider-switch-{provider}");
                                switch(
                                SharedString::from(format!("provider-visibility-{provider}")),
                                state,
                                cx.listener(move |this, _, _, cx| {
                                    // Ligado esconde o grupo inteiro; qualquer outro
                                    // estado devolve todos os modelos do provedor.
                                    let hide = state == SwitchState::On;
                                    for key in &group_keys {
                                        if hide {
                                            this.hidden.insert(key.clone());
                                        } else {
                                            this.hidden.remove(key);
                                        }
                                    }
                                    cx.emit(SettingsEvent::ModelsVisibility(
                                        group_keys.clone(),
                                        !hide,
                                    ));
                                    cx.notify();
                                }),
                            )
                            .test_probe(move || probe_name.clone(), || serde_json::json!({}))
                            }),
                    );
                    for id in ids {
                        let key = format!("{provider}/{id}");
                        let row_id = SharedString::from(format!("model-visibility-{key}"));
                        let probe_name = format!("model-switch-{key}");
                        let visible = !self.hidden.contains(&key);
                        let toggled = key.clone();
                        group = group.child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(12.))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.))
                                        .truncate()
                                        .font_family(theme::font_mono())
                                        .text_size(px(theme::text_sm()))
                                        .text_color(if visible {
                                            theme::text()
                                        } else {
                                            theme::faint()
                                        })
                                        .child(SharedString::from(id.to_string())),
                                )
                                .child(switch(
                                    row_id,
                                    if visible {
                                        SwitchState::On
                                    } else {
                                        SwitchState::Off
                                    },
                                    cx.listener(move |this, _, _, cx| {
                                        let visible = !this.hidden.contains(&toggled);
                                        if visible {
                                            this.hidden.insert(toggled.clone());
                                        } else {
                                            this.hidden.remove(&toggled);
                                        }
                                        cx.emit(SettingsEvent::ModelVisibility(
                                            toggled.clone(),
                                            !visible,
                                        ));
                                        cx.notify();
                                    }),
                                )
                                .test_probe(move || probe_name.clone(), || serde_json::json!({}))),
                        );
                    }
                    page = page.child(group);
                }
                page.into_any_element()
            }
            Section::Mcp => self.mcp_page(cx),
            Section::Sessions => self.sessions_page(cx),
            Section::Keys => {
                let focus = self.search.read(cx).focus_handle.clone();
                let click_focus = focus.clone();
                let query = self.search.read(cx).text(cx).trim().to_lowercase();
                let mut page = column().child(page_title("Atalhos de teclado")).child(
                    div()
                        .id("settings-key-search")
                        .key_context("DishHelpSearch")
                        .track_focus(&focus)
                        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                            click_focus.focus(window, cx)
                        })
                        .map(editor::standard_actions(self.search.clone()))
                        .p(px(8.))
                        .rounded(theme::r_technical())
                        .bg(theme::inset())
                        .border_1()
                        .border_color(theme::line_soft())
                        .child(self.search.clone()),
                );
                let mut count = 0;
                for (key, description) in crate::ui::overlays::keyboard_shortcuts() {
                    if !query.is_empty()
                        && !format!("{key} {description}")
                            .to_lowercase()
                            .contains(&query)
                    {
                        continue;
                    }
                    count += 1;
                    page = page.child(
                        div()
                            .flex()
                            .gap(px(12.))
                            .child(crate::ui::keycap_all(key))
                            .child(note(description)),
                    );
                }
                if count == 0 {
                    page = page.child(note("Nenhum atalho encontrado."));
                }
                page.into_any_element()
            }
            Section::About => {
                let diagnostic_toasts = self.diagnostic_state.as_ref()
                    .and_then(|state| state.upgrade())
                    .map(|state| state.read(cx).toasts.iter()
                        .map(|toast| toast.text.clone()).collect::<Vec<_>>())
                    .unwrap_or_default();
                let installed = if self.pi_version_loading && self.pi.installed.is_none() {
                    "consultando…".to_string()
                } else {
                    crate::pi_update::display_version(self.pi.installed.as_deref())
                };
                let last_check = crate::pi_update::format_last_check(self.pi.last_check);
                let mut status = self.pi.notice.clone().unwrap_or_default();
                if status.is_empty() {
                    status = if self.pi.checking {
                        "Verificando atualizações do Pi…".to_string()
                    } else {
                        match (self.pi.installed.as_deref(), self.pi.latest.as_deref()) {
                            (Some(installed), Some(latest))
                                if crate::pi_update::is_newer(installed, latest) =>
                            {
                                format!("Pi {latest} disponível (instalado: {installed}).")
                            }
                            (Some(installed), Some(latest)) if installed == latest => {
                                format!("Você está na versão mais recente do Pi ({installed}).")
                            }
                            (None, Some(latest)) => format!(
                                "Última versão publicada do Pi: {latest}. Versão instalada desconhecida."
                            ),
                            (_, Some(latest)) => format!("Última versão publicada do Pi: {latest}."),
                            _ => String::new(),
                        }
                    };
                }
                let auto_check = self.pi.auto_check;
                let auto_install = self.pi.auto_install;
                // A página Sobre precisa caber sem rolagem na janela padrão:
                // cada explicação fica em uma linha e cada comando secundário
                // mantém a sua própria linha.
                let mut page = column()
                    .child(page_title("Dish"))
                    .child(note(&format!("Versão do Dish: {}", crate::version::display_version())))
                    .child(div().flex().items_center().gap(px(theme::S2))
                        .child(note("Copiar diagnóstico"))
                        .child(crate::ui::copy_button::CopyButton {
                            id: "settings-copy-diagnostic".into(),
                            text: crate::logging::diagnostic_text(
                                &crate::version::display_version(),
                                &format!("{}/{}", std::env::consts::OS, std::env::consts::ARCH),
                                self.pi.installed.as_deref(),
                                crate::logging::log_file_path().as_deref(),
                                &diagnostic_toasts,
                                &self.diagnostic_log_lines,
                            ),
                            label: "Copiar diagnóstico",
                            group: None,
                        }))
                    // Os pares de valor分离tens: rótulo em uma linha, path na
                    // seguinte — caminhos longos não roubam a leitura do rótulo.
                    .child(about_pair("Pi selecionado", &crate::installation::program()))
                    .child(div().flex().flex_row().flex_wrap().gap(px(theme::S5))
                        .child(about_pair("Versão do Pi", &installed))
                        .child(about_pair("Última verificação do Pi", &last_check)))
                    .child(note("Pi mantém as sessões e as credenciais; o Dish não altera os arquivos do Pi."));
                page = page
                    .child(div().flex().flex_col().gap(px(theme::S1))
                        .child(div().id("settings-pi-auto-check-row").flex().flex_col().gap(px(theme::S1))
                            .px(px(12.)).py(px(8.)).rounded(theme::r_control())
                            .bg(theme::surface_2()).border_1().border_color(theme::line_soft())
                            .cursor_pointer()
                            .hover(|style| style.bg(theme::hover()).border_color(theme::line()))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.pi.auto_check = !auto_check;
                                cx.emit(SettingsEvent::Preference("pi_auto_check", !auto_check));
                                cx.notify();
                            }))
                            .child(div().text_size(px(theme::text_sm()))
                                .text_color(theme::text()).child("Verificar automaticamente"))
                            .child(div().flex().flex_row().items_center().gap(px(12.))
                                .child(div().flex_1().min_w(px(0.)).text_size(px(theme::text_xs()))
                                    .text_color(theme::dim())
                                    .child("Desligado por padrão; consulta o npm do Pi uma vez por dia e falhas ficam no log."))
                                .child(switch("settings-pi-auto-check",
                                    if auto_check { SwitchState::On } else { SwitchState::Off },
                                    cx.listener(move |this, _, _, cx| {
                                        this.pi.auto_check = !auto_check;
                                        cx.emit(SettingsEvent::Preference("pi_auto_check", !auto_check));
                                        cx.notify();
                                    }))))))
                    .child(div().flex().flex_col().gap(px(theme::S1))
                        .child(div().id("settings-pi-auto-install-row").flex().flex_col().gap(px(theme::S1))
                            .px(px(12.)).py(px(8.)).rounded(theme::r_control())
                            .bg(theme::surface_2()).border_1().border_color(theme::line_soft())
                            .cursor_pointer()
                            .hover(|style| style.bg(theme::hover()).border_color(theme::line()))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.pi.auto_install = !auto_install;
                                cx.emit(SettingsEvent::Preference("pi_auto_install", !auto_install));
                                cx.notify();
                            }))
                            .child(div().text_size(px(theme::text_sm()))
                                .text_color(theme::text()).child("Instalar automaticamente"))
                            .child(div().flex().flex_row().items_center().gap(px(12.))
                                .child(div().flex_1().min_w(px(0.)).text_size(px(theme::text_xs()))
                                    .text_color(theme::dim())
                                    .child("Nunca instala em silêncio: o instalador oficial abre num terminal e avisa ao terminar."))
                                .child(switch("settings-pi-auto-install",
                                    if auto_install { SwitchState::On } else { SwitchState::Off },
                                    cx.listener(move |this, _, _, cx| {
                                        this.pi.auto_install = !auto_install;
                                        cx.emit(SettingsEvent::Preference("pi_auto_install", !auto_install));
                                        cx.notify();
                                    }))))))
                    .child(actions_row(vec![
                        control("settings-pi-update", "Atualizar o Pi", cx.listener(
                            |_, _, _, cx| cx.emit(SettingsEvent::RequestPiUpdate),
                        )),
                        control("settings-pi-check", "Verificar agora", cx.listener(
                            |_, _, _, cx| cx.emit(SettingsEvent::RequestPiCheck),
                        )),
                    ]));
                if !status.is_empty() {
                    page = page.child(note(&status));
                }
                if !crate::pi_update::installer_supported() {
                    page = page.child(note("Neste sistema, o Dish não abre o instalador oficial do Pi. Atualize pelo instalador do Pi em https://pi.dev."));
                }
                page.child(control(
                    "settings-pi-choose",
                    "Escolher executável do Pi",
                    cx.listener(|_, _, _, cx| cx.emit(SettingsEvent::ChoosePi)),
                ))
                .child(control(
                    "settings-pi-setup",
                    "Reabrir o assistente do Pi",
                    cx.listener(|_, _, _, cx| cx.emit(SettingsEvent::OpenPiSetup)),
                ))
                .child(control(
                    "settings-docs",
                    "Documentação oficial do Pi",
                    |_, _, cx| cx.open_url("https://github.com/earendil-works/pi"),
                ))
                .into_any_element()
            }
        };
        let card = div()
            .id("settings-card")
            .absolute()
            .top(px(0.))
            .bottom(px(0.))
            .right(px(0.))
            .left(px(theme::RAIL_WIDTH))
            .bg(theme::bg())
            // Sem tamanho explícito o GPUI cai nos 16px padrão, maiores que o
            // resto do app; a página herda a escala da interface.
            .text_size(px(theme::ui_text()))
            .line_height(theme::body_line_height())
            .text_color(theme::text())
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .size_full()
                    .flex()
                    .when(!compact, |el| {
                        el.flex_row().justify_center().gap(px(64.)).pt(px(56.)).px(px(48.))
                    })
                    .when(compact, |el| el.flex_col().gap(px(theme::S4)).pt(px(theme::S5)).px(px(theme::S5)))
                    .child(
                        div()
                            .flex_none()
                            .when(!compact, |el| el.w(px(200.)))
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(
                                div()
                                    .ml(px(theme::S3))
                                    .mb(px(theme::S4 + 2.))
                                    .font_family(theme::FONT_PROSE)
                                    .text_size(px(theme::settings_nav_title()))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child("Configurações"),
                            )
                            .child(menu)
                            .child(
                                div().mt(px(theme::S4)).flex().child(
                                    menu_item(
                                        "settings-close",
                                        "Fechar · Esc",
                                        None,
                                        cx.listener(|this, _, window, cx| this.close(window, cx)),
                                    )
                                    .text_color(theme::faint()),
                                ),
                            ),
                    )
                    .child(
                        div()
                            .id("settings-content")
                            .flex_1()
                            .max_w(px(640.))
                            .min_w(px(0.))
                            .min_h(px(0.))
                            .h_full()
                            .pb(px(theme::S6))
                            .overflow_y_scroll()
                            .child(crate::ui::motion::reveal(
                                div().child(content),
                                ElementId::NamedInteger(
                                    "settings-page-enter".into(),
                                    self.section as u64,
                                ),
                            )),
                    ),
            );
        let confirmation = self.folder_confirmation_element(window, cx);
        // The selected section's content has been built above.
        let section = self.section;
        let options = [
            self.details,
            self.navigation,
            self.thinking,
            self.titles,
            self.sound,
            self.notification,
        ];
        let sound_volume = self.sound_volume;

        div()
            .id("settings-scrim")
            .occlude()
            // Overlays are input boundaries: the page behind must not scroll.
            .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
            .absolute()
            .inset(px(0.))
            .flex()
            .items_center()
            .justify_center()
            .track_focus(&self.focus)
            .key_context("DishSettings")
            .test_probe(|| "settings-page".into(), move || serde_json::json!({
                "section": section_id(section),
                "about_ready": section == Section::About,
                "options": options,
                "sound_volume": sound_volume,
            }))
            // A página cobre a conversa; o que sobra visível é o trilho, e
            // clicar nele volta para a conversa.
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    cx.stop_propagation();
                    this.close(window, cx);
                }),
            )
            .on_action(cx.listener(|this, _: &crate::ui::Dismiss, window, cx| {
                cx.stop_propagation();
                this.close(window, cx);
            }))
            .on_action(cx.listener(|this, _: &editor::Paste, window, cx| {
                cx.stop_propagation();
                let target = if this.search.read(cx).focus_handle.is_focused(window) {
                    Some(this.search.clone())
                } else {
                    None
                };
                if let (Some(target), Some(text)) = (
                    target,
                    cx.read_from_clipboard().and_then(|item| item.text()),
                ) {
                    target.update(cx, |editor, cx| editor.insert_text(&text, cx));
                }
            }))
            .on_action(cx.listener(|this, _: &editor::CopySelection, window, cx| {
                cx.stop_propagation();
                if !this.search.read(cx).focus_handle.is_focused(window) {
                    return;
                }
                let target = &this.search;
                if let Some(text) = target.read(cx).selected_text(cx) {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                }
            }))
            .on_action(cx.listener(|this, _: &editor::CutSelection, window, cx| {
                cx.stop_propagation();
                if !this.search.read(cx).focus_handle.is_focused(window) {
                    return;
                }
                let target = &this.search;
                if let Some(text) = target.read(cx).selected_text(cx) {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                    target.update(cx, |editor, cx| editor.delete_selection(cx));
                }
            }))
            // Capture actions from global shortcuts, without blocking field editing.
            .on_key_down(|event, _, cx| {
                if (event.keystroke.modifiers.control || event.keystroke.modifiers.platform)
                    && ["n", "w", "k", "l", "b", "tab", "m", "e"]
                        .contains(&event.keystroke.key.as_str())
                {
                    cx.stop_propagation();
                }
            })
            .child(crate::ui::motion::reveal(card, "settings-enter"))
            .children(confirmation)
            // X de fechar no canto superior direito da página: affordance
            // visível, fora do fluxo do menu (não encolhe nem desloca nada).
            .child(
                div()
                    .id("settings-page-close")
                    .absolute()
                    .top(px(theme::S4))
                    .right(px(theme::S4))
                    .size(px(28.))
                    .rounded(theme::r_control())
                    .bg(theme::surface_2())
                    .border_1()
                    .border_color(theme::line_soft())
                    .text_color(theme::text())
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .hover(|s| {
                        s.bg(theme::hover())
                            .border_color(theme::line())
                            .text_color(theme::text())
                    })
                    .on_click(cx.listener(|this, _, window, cx| this.close(window, cx)))
                    .child(crate::ui::icons::icon(
                        crate::ui::icons::Icon::Close,
                        13.,
                        theme::text(),
                    )),
            )
            .into_any_element()
    }
}

/// Par rótulo/valor da tela "Sobre": o rótulo numa linha própria (curta,
/// legível) e o caminho qualquer abaixo, em fonte de máquina.
fn about_pair(label: &str, value: &str) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(2.))
        .min_w(px(0.))
        .child(
            div()
                .text_size(px(theme::text_sm()))
                .text_color(theme::text())
                .child(SharedString::from(label.to_owned())),
        )
        .child(
            div()
                .min_w(px(0.))
                .truncate()
                .font_family(theme::font_mono())
                .text_size(px(theme::text_xs()))
                .text_color(theme::dim())
                .child(SharedString::from(value.to_owned())),
        )
}

impl Settings {
    /// Seção Navegação: ordem das sessões, agrupamento e ordem das pastas.
    fn navigation_page(&mut self, cx: &mut Context<Self>) -> AnyElement {
        use crate::preferences::{ProjectOrder, SessionOrder};
        let choice = self.navigation_choice;

        fn segments() -> Div {
            div()
                .flex()
                .flex_row()
                .items_stretch()
                .p(px(2.))
                .gap(px(1.))
                .rounded(theme::r_control())
                .bg(theme::inset())
                .border_1()
                .border_color(theme::line_soft())
        }

        fn row(label: &str, control: Div) -> Div {
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(12.))
                .px(px(12.))
                .py(px(8.))
                .rounded(theme::r_control())
                .bg(theme::surface_2())
                .border_1()
                .border_color(theme::line_soft())
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .text_size(px(theme::text_sm()))
                        .text_color(theme::dim())
                        .child(SharedString::from(label.to_owned())),
                )
                .child(control)
        }

        let mut order = segments();
        for (value, label, id) in [
            (SessionOrder::Activity, "Atividade", "nav-order-activity"),
            (SessionOrder::Completed, "Conclusão", "nav-order-completed"),
            (SessionOrder::Name, "Nome", "nav-order-name"),
        ] {
            let active = choice.session_order == value;
            order = order.child(
                div()
                    .flex_1()
                    .flex()
                    .test_probe(
                        move || id.to_string(),
                        move || serde_json::json!({ "active": active }),
                    )
                    .child(appearance_segment(
                        id,
                        label,
                        active,
                        cx,
                        move |this, cx| {
                            this.navigation_choice.session_order = value;
                            cx.emit(SettingsEvent::Navigation(this.navigation_choice));
                            cx.notify();
                        },
                    )),
            );
        }

        let mut layout = segments();
        for (value, label, id) in [
            (
                crate::preferences::SessionLayout::Projects,
                "Por pasta",
                "nav-layout-projects",
            ),
            (
                crate::preferences::SessionLayout::Flat,
                "Lista única",
                "nav-layout-flat",
            ),
        ] {
            let active = choice.session_layout == value;
            layout = layout.child(
                div()
                    .flex_1()
                    .flex()
                    .test_probe(
                        move || id.to_string(),
                        move || serde_json::json!({ "active": active }),
                    )
                    .child(appearance_segment(
                        id,
                        label,
                        active,
                        cx,
                        move |this, cx| {
                            this.navigation_choice.session_layout = value;
                            cx.emit(SettingsEvent::Navigation(this.navigation_choice));
                            cx.notify();
                        },
                    )),
            );
        }

        let mut projects = segments();
        for (value, label, id) in [
            (ProjectOrder::Activity, "Atividade", "nav-projects-activity"),
            (ProjectOrder::Name, "Nome", "nav-projects-name"),
        ] {
            let active = choice.project_order == value;
            projects = projects.child(
                div()
                    .flex_1()
                    .flex()
                    .test_probe(
                        move || id.to_string(),
                        move || serde_json::json!({ "active": active }),
                    )
                    .child(appearance_segment(
                        id,
                        label,
                        active,
                        cx,
                        move |this, cx| {
                            this.navigation_choice.project_order = value;
                            cx.emit(SettingsEvent::Navigation(this.navigation_choice));
                            cx.notify();
                        },
                    )),
            );
        }

        column()
            .child(page_title("Navegação"))
            .child(note("Fixadas ficam sempre no topo. A ordem não muda enquanto o ponteiro ou o teclado estiverem na lista."))
            .child(row("Ordem das sessões", order))
            .child(row("Agrupamento", layout))
            .child(row("Ordem das pastas", projects))
            .into_any_element()
    }
}

#[cfg(test)]
mod section_tests {
    use super::{Section, section_id};

    #[test]
    fn section_ids_cover_all_settings_pages() {
        for (section, expected) in [
            (Section::App, "app"),
            (Section::Appearance, "appearance"),
            (Section::Navigation, "navigation"),
            (Section::Providers, "providers"),
            (Section::Models, "models"),
            (Section::Mcp, "mcp"),
            (Section::Sessions, "sessions"),
            (Section::Keys, "keys"),
            (Section::About, "about"),
        ] {
            assert_eq!(section_id(section), expected);
            assert_eq!(section.id(), expected);
            assert_eq!(Section::from_id(expected), Some(section));
        }
        assert_eq!(Section::ALL.len(), 9);
        assert_eq!(Section::from_id("nope"), None);
    }
}

#[cfg(test)]
mod model_grouping_tests {
    use super::{
        endpoint_fingerprint, endpoint_key, group_state, grouped_models, root_label, split_models,
        SwitchState,
    };
    use crate::providers::local::Api;
    use std::collections::BTreeSet;

    fn models(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(provider, id)| (provider.to_string(), id.to_string()))
            .collect()
    }

    fn keys(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    #[test]
    fn group_state_reports_on_off_and_mixed() {
        let group = keys(&["a/1", "a/2"]);
        assert_eq!(group_state(&group, &BTreeSet::new()), SwitchState::On);
        assert_eq!(
            group_state(&group, &keys(&["a/1"]).into_iter().collect()),
            SwitchState::Mixed
        );
        assert_eq!(
            group_state(&group, &keys(&["a/1", "a/2"]).into_iter().collect()),
            SwitchState::Off
        );
        // Um grupo vazio aparece ligado, não misto.
        assert_eq!(group_state(&[], &BTreeSet::new()), SwitchState::On);
    }

    #[test]
    fn groups_by_provider_and_sorts_models_alphabetically() {
        let models = models(&[
            ("openai", "gpt-4"),
            ("anthropic", "sonnet"),
            ("openai", "gpt-3"),
            ("anthropic", "haiku"),
        ]);
        let grouped = grouped_models(&models);
        let providers: Vec<&str> = grouped.keys().copied().collect();
        assert_eq!(providers, ["anthropic", "openai"]);
        assert_eq!(grouped["anthropic"], ["haiku", "sonnet"]);
        assert_eq!(grouped["openai"], ["gpt-3", "gpt-4"]);
        assert!(grouped_models(&[]).is_empty());
    }

    #[test]
    fn split_models_accepts_commas_whitespace_and_newlines() {
        let text = " qwen2.5-coder:7b, llama3.2\n mistral\t,,";
        assert_eq!(
            split_models(text),
            ["qwen2.5-coder:7b", "llama3.2", "mistral"]
        );
        assert!(split_models(" \n\t ").is_empty());
        // Repetidos mantêm só a primeira ocorrência, na ordem digitada.
        assert_eq!(split_models("a b, a"), ["a", "b"]);
    }

    #[test]
    fn fingerprint_changes_when_any_endpoint_field_changes() {
        let base = endpoint_fingerprint(
            "meu-endpoint",
            "http://127.0.0.1:8000/v1",
            Api::OpenAiCompletions,
            "chave",
            "modelo-a\nmodelo-b",
        );
        assert_eq!(
            base,
            endpoint_fingerprint(
                "meu-endpoint",
                "http://127.0.0.1:8000/v1",
                Api::OpenAiCompletions,
                "chave",
                "modelo-a\nmodelo-b",
            )
        );
        assert_ne!(
            base,
            endpoint_fingerprint(
                "outro",
                "http://127.0.0.1:8000/v1",
                Api::OpenAiCompletions,
                "chave",
                "modelo-a\nmodelo-b",
            )
        );
        assert_ne!(
            base,
            endpoint_fingerprint(
                "meu-endpoint",
                "http://127.0.0.1:9000/v1",
                Api::OpenAiCompletions,
                "chave",
                "modelo-a\nmodelo-b",
            )
        );
        assert_ne!(
            base,
            endpoint_fingerprint(
                "meu-endpoint",
                "http://127.0.0.1:8000/v1",
                Api::OpenAiResponses,
                "chave",
                "modelo-a\nmodelo-b",
            )
        );
        assert_ne!(
            base,
            endpoint_fingerprint(
                "meu-endpoint",
                "http://127.0.0.1:8000/v1",
                Api::OpenAiCompletions,
                "outra-chave",
                "modelo-a\nmodelo-b",
            )
        );
        assert_ne!(
            base,
            endpoint_fingerprint(
                "meu-endpoint",
                "http://127.0.0.1:8000/v1",
                Api::OpenAiCompletions,
                "chave",
                "modelo-a",
            )
        );
    }

    #[test]
    fn endpoint_key_trims_pasted_whitespace() {
        assert_eq!(endpoint_key("  sk-x\n"), Some("sk-x".to_string()));
        assert_eq!(endpoint_key(" \n"), None);
    }

    #[test]
    fn root_label_hides_the_scheme() {
        assert_eq!(root_label("http://127.0.0.1:11434"), "127.0.0.1:11434");
        assert_eq!(root_label("https://exemplo.test/"), "exemplo.test");
        assert_eq!(root_label("127.0.0.1:1234"), "127.0.0.1:1234");
    }
}

#[cfg(test)]
mod sessions_page_tests {
    use super::{format_size, session_count_label};

    #[test]
    fn formats_sizes_in_base_1024_with_comma() {
        assert_eq!(format_size(0), "0 B");
        assert_eq!(format_size(512), "512 B");
        assert_eq!(format_size(1536), "1,5 KB");
        assert_eq!(format_size(1_468_006), "1,4 MB");
        assert_eq!(format_size(35_861_708), "34,2 MB");
        assert_eq!(format_size(3 * 1024 * 1024 * 1024), "3,0 GB");
    }

    #[test]
    fn counts_sessions_in_portuguese() {
        assert_eq!(session_count_label(1), "1 sessão");
        assert_eq!(session_count_label(0), "0 sessões");
        assert_eq!(session_count_label(12), "12 sessões");
    }
}
