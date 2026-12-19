//! Search UI and orchestration. Only the background executor reads session files.
use super::*;
use crate::content_search::{Document, Hit, Index, Results, RESULT_LIMIT};
use crate::state::Block;
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc, Mutex,
};
use std::time::{Duration, Instant, SystemTime};

#[derive(Default)]
pub(super) struct SearchState {
    editor: Option<Entity<Editor>>,
    project: bool,
    open: bool,
    /// Painel ampliado (#179). Preferência de sessão do app: não vai para
    /// state.json e sobrevive a consulta nova, troca de escopo e reabertura.
    expanded: bool,
    loading: bool,
    last_query: Option<String>,
    /// Limite efetivo da consulta atual; None volta a RESULT_LIMIT. "Carregar
    /// mais" aumenta o limite e relança a mesma consulta (#179).
    limit: Option<usize>,
    /// Grupos de sessão recolhidos, chaveados por session_key. O recolhimento
    /// só esconde linhas: os índices planos de results.hits continuam válidos.
    collapsed: std::collections::HashSet<String>,
    scope: Option<(Option<PathBuf>, Option<EntityId>)>,
    results: Results,
    selected: Option<usize>,
    /// Hit copiado pelo controle da linha (ou Alt+C) e o instante da cópia:
    /// o rótulo "Copiado" só dura ~2 s e só some se ainda for a mesma cópia.
    copied: Option<usize>,
    copied_at: Option<Instant>,
    scroll: ScrollHandle,
    anchors: Vec<ScrollAnchor>,
    generation: Arc<AtomicU64>,
    index: Arc<Mutex<Index>>,
    pending_jump: Option<(PathBuf, String)>,
    /// Live text snapshots keyed by conversation entity and revision.
    live_snapshots: std::collections::HashMap<EntityId, (u64, Arc<Vec<String>>)>,
    /// Um único interceptor de Escape por janela, registrado na primeira abertura.
    escape_interceptor_registered: bool,
    escape_window: Option<WindowId>,
}

impl SearchState {
    /// Results are a snapshot of the query, not a live projection of streaming
    /// messages. Only switching scope, editing or reopening search refreshes it.
    fn set_scope(&mut self, scope: (Option<PathBuf>, Option<EntityId>)) -> bool {
        if self.scope.as_ref() == Some(&scope) {
            return false;
        }
        self.scope = Some(scope);
        self.last_query = None;
        self.clear_results();
        true
    }

    fn clear_results(&mut self) {
        self.results = Results::default();
        self.selected = None;
        self.copied = None;
        self.copied_at = None;
        self.anchors.clear();
        // Escopo/consulta vazia recomeçam do limite padrão, sem grupos recolhidos.
        self.limit = None;
        self.collapsed.clear();
    }

    /// Limite efetivo em vigor para a consulta corrente.
    fn limit(&self) -> usize {
        self.limit.unwrap_or(RESULT_LIMIT)
    }

    /// "Carregar mais": amplia o limite da consulta corrente; o novo ticket
    /// vem de begin_expansion para não reiniciar a consulta.
    fn raise_limit(&mut self) {
        self.limit = Some(self.limit() + RESULT_LIMIT);
    }

    /// Há mais resultados contados pelo índice do que os exibidos?
    fn can_expand(&self) -> bool {
        self.results.limited && self.results.total > self.results.hits.len()
    }

    /// Alterna o tamanho do painel sem mexer em consulta, resultados ou
    /// seleção. Preferência de sessão: nada é persistido em state.json.
    fn toggle_expanded(&mut self) {
        self.expanded = !self.expanded;
    }

    fn begin_query(&mut self, query: &str) -> Option<u64> {
        if self.last_query.as_deref() == Some(query) {
            return None;
        }
        self.last_query = Some(query.to_owned());
        // Consulta nova recomeça no limite padrão; a expansão usa o próprio
        // caminho (begin_expansion) para preservar o limite ampliado.
        self.limit = None;
        self.copied = None;
        self.copied_at = None;
        self.loading = !query.trim().is_empty();
        // Keep the last complete list while debouncing/reading the next query.
        // Empty queries and scope changes intentionally clear it.
        if !self.loading {
            self.clear_results();
        }
        Some(self.generation.fetch_add(1, Ordering::Relaxed) + 1)
    }

    /// Ticket para "carregar mais": mantém a lista e a consulta atuais.
    fn begin_expansion(&mut self) -> u64 {
        self.loading = true;
        self.generation.fetch_add(1, Ordering::Relaxed) + 1
    }

    fn replace_results(&mut self, result: Results) {
        self.selected = self
            .selected
            .and_then(|index| self.results.hits.get(index))
            .and_then(|selected| {
                result.hits.iter().position(|hit| {
                    hit.path == selected.path
                        && hit.live == selected.live
                        && hit.message == selected.message
                })
            });
        self.results = result;
        self.loading = false;
        self.copied = None;
        self.copied_at = None;
        // A seleção remapeada por identidade ainda pode estar num grupo
        // recolhido: nesse caso a linha não está pintada e a seleção cai.
        let painted = self.painted_hits();
        if self.selected.is_some_and(|index| !painted.contains(&index)) {
            self.selected = None;
        }
    }

    /// Índices planos na ordem em que a lista pinta: grupos por sessão, na
    /// ordem de primeira aparição, e só os grupos abertos. Navegação, Enter e
    /// seleção passam por aqui para nunca alcançar uma linha escondida.
    fn painted_hits(&self) -> Vec<usize> {
        result_groups(&self.results.hits)
            .into_iter()
            .filter(|group| !self.collapsed.contains(&group.key))
            .flat_map(|group| group.hits)
            .collect()
    }

    /// Recolhe/expande um grupo. A seleção só é limpa quando a própria linha
    /// selecionada deixa de ser pintada; colapsar outro grupo não a toca.
    fn toggle_group(&mut self, key: &str) {
        if !self.collapsed.remove(key) {
            self.collapsed.insert(key.to_owned());
        }
        let painted = self.painted_hits();
        if self.selected.is_some_and(|index| !painted.contains(&index)) {
            self.selected = None;
        }
    }
}

fn message_text(message: &crate::state::Message) -> String {
    message
        .blocks
        .iter()
        .map(|block| match block {
            Block::Text(text) | Block::Thinking { text, .. } | Block::Note { text, .. } => {
                text.clone()
            }
            Block::Tool(tool) => format!("{}\n{}\n{}", tool.args, tool.args_text, tool.output),
            Block::Bash(bash) => format!("{}\n{}", bash.command, bash.output),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn cached_snapshot<K: std::hash::Hash + Eq + Copy>(
    cache: &mut std::collections::HashMap<K, (u64, Arc<Vec<String>>)>,
    key: K,
    revision: u64,
    messages: &[crate::state::Message],
) -> Arc<Vec<String>> {
    match cache.get(&key) {
        Some((cached, snapshot)) if *cached == revision => snapshot.clone(),
        _ => {
            let snapshot = Arc::new(messages.iter().map(message_text).collect::<Vec<_>>());
            cache.insert(key, (revision, snapshot.clone()));
            snapshot
        }
    }
}

/// Grupo de resultados de uma mesma sessão. `hits` guarda índices planos em
/// `results.hits`: a seleção e o Enter continuam falando a língua da lista.
#[derive(Debug, PartialEq)]
struct HitGroup {
    key: String,
    title: String,
    hits: Vec<usize>,
}

/// Agrupa por sessão na ordem de primeira aparição da lista plana, sem
/// reordenar os hits (#179).
fn result_groups(hits: &[Hit]) -> Vec<HitGroup> {
    let mut groups: Vec<HitGroup> = Vec::new();
    let mut positions = std::collections::HashMap::<String, usize>::new();
    for (i, hit) in hits.iter().enumerate() {
        let key = crate::content_search::session_key(hit.path.as_deref(), hit.live);
        match positions.get(&key) {
            Some(&group) => groups[group].hits.push(i),
            None => {
                positions.insert(key.clone(), groups.len());
                groups.push(HitGroup {
                    key,
                    title: hit.title.clone(),
                    hits: vec![i],
                });
            }
        }
    }
    groups
}

/// Tecla de navegação/ação sobre os resultados. A decisão é pura para a
/// matriz de estados virar teste de tabela sem GPU.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MatchKey {
    Next,
    Previous,
    Open,
    Copy,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MatchOutcome {
    Next(usize),
    Previous(usize),
    Open(usize),
    Copy(usize),
    Ignore,
}

/// Um passo cíclico na lista pintada. Sem seleção (ou com seleção escondida),
/// "próximo" começa no primeiro e "anterior" no último.
fn painted_step(painted: &[usize], selected: Option<usize>, direction: isize) -> usize {
    match selected.and_then(|index| painted.iter().position(|&item| item == index)) {
        Some(position) => {
            painted[(position as isize + direction).rem_euclid(painted.len() as isize) as usize]
        }
        None if direction < 0 => painted[painted.len() - 1],
        None => painted[0],
    }
}

/// Matriz de estados × ações: loading e lista pintada vazia ignoram tudo;
/// Open cai no primeiro visível quando a seleção está escondida; Copy exige
/// uma seleção visível (copiar sem seleção é no-op, nunca o primeiro hit).
fn match_outcome(state: &SearchState, key: MatchKey) -> MatchOutcome {
    let painted = state.painted_hits();
    if state.loading || painted.is_empty() {
        return MatchOutcome::Ignore;
    }
    let selected = state.selected.filter(|index| painted.contains(index));
    match key {
        MatchKey::Next => MatchOutcome::Next(painted_step(&painted, selected, 1)),
        MatchKey::Previous => MatchOutcome::Previous(painted_step(&painted, selected, -1)),
        MatchKey::Open => MatchOutcome::Open(selected.unwrap_or(painted[0])),
        MatchKey::Copy => selected
            .map(MatchOutcome::Copy)
            .unwrap_or(MatchOutcome::Ignore),
    }
}

/// Linha de identidade do resultado: pasta (ou "sessão atual" na conversa
/// ativa), data relativa, ocorrências do trecho e posição 1-based da mensagem.
fn hit_meta(hit: &Hit, active: usize, now: SystemTime) -> String {
    let mut parts = Vec::new();
    if hit.live == Some(active) {
        parts.push("sessão atual".to_owned());
    } else if let Some(folder) = &hit.folder {
        parts.push(folder.to_string_lossy().into_owned());
    }
    if let Some(modified) = hit.modified {
        parts.push(relative_time(modified, now));
    }
    parts.push(format!(
        "{} {}",
        hit.occurrences,
        if hit.occurrences == 1 {
            "ocorrência"
        } else {
            "ocorrências"
        }
    ));
    parts.push(format!("msg {}", hit.message + 1));
    parts.join(" · ")
}

fn reveal_match(state: &mut AppState, index: usize, query: &str, cx: &mut Context<AppState>) {
    if index >= state.messages.len() {
        return;
    }
    let query = query.to_lowercase();
    let mut open_activity = false;
    if let Some(message) = state.messages.get_mut(index) {
        for block in &mut message.blocks {
            match block {
                Block::Thinking { text, expanded, .. } if text.to_lowercase().contains(&query) => {
                    *expanded = true
                }
                Block::Tool(tool)
                    if format!("{}\n{}\n{}", tool.args, tool.args_text, tool.output)
                        .to_lowercase()
                        .contains(&query) =>
                {
                    tool.expanded = true;
                    open_activity = true;
                }
                _ => {}
            }
        }
    }
    if open_activity {
        state.set_activity(index, true, cx);
    }
    state.search_message = Some(index);
    state.search_query = Some(query);
    state.list_state.remeasure_items(index..index + 1);
    state.list_state.set_follow_mode(FollowMode::Normal);
    state.list_state.scroll_to(ListOffset {
        item_ix: index,
        offset_in_item: px(0.),
    });
    cx.notify();
}

/// A abertura tem gate; o fechamento nunca tem. Manter as duas decisões numa
/// única função torna o teste simples e impede reintroduzir o gate no Esc.
fn search_permission(
    opening: bool,
    confirm_close: bool,
    settings_open: bool,
    modal_open: bool,
) -> bool {
    if !opening {
        return true;
    }
    !confirm_close && !settings_open && !modal_open
}

/// Só restaura o foco quando a conversa ainda existe: a lista pode estar vazia.
fn focus_state_after_search(
    conversations: &[Conversation],
    active: usize,
) -> Option<Entity<AppState>> {
    conversations.get(active).map(|item| item.state.clone())
}

impl Workspace {
    fn search_allowed(&self, cx: &App) -> bool {
        let modal_open = self
            .conversations
            .get(self.active)
            .is_some_and(|item| item.state.read(cx).modal.is_some());
        search_permission(
            true,
            self.confirm_close,
            self.settings.as_ref().is_some_and(|s| s.read(cx).open),
            modal_open,
        )
    }

    /// Esc é interceptado antes de qualquer binding, então fecha a busca mesmo
    /// quando o foco está fora do campo ou quando outro overlay está ativo.
    fn register_escape_interceptor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.content_search.escape_interceptor_registered {
            return;
        }
        self.content_search.escape_interceptor_registered = true;
        self.content_search.escape_window = Some(window.window_handle().window_id());
        let workspace = cx.entity().downgrade();
        cx.intercept_keystrokes(move |event, window, cx| {
            if event.keystroke.key != "escape" || event.keystroke.modifiers.number_of_modifiers() != 0 {
                return;
            }
            let Some(workspace) = workspace.upgrade() else {
                return;
            };
            let open_in_window = workspace.read(cx).content_search.open
                && workspace.read(cx).content_search.escape_window
                    == Some(window.window_handle().window_id());
            if !open_in_window {
                return;
            }
            // Esc consumido pela busca: não fecha também modal, help ou menu.
            cx.stop_propagation();
            workspace.update(cx, |workspace, cx| workspace.exit_search(window, cx));
        })
        .detach();
    }

    pub(super) fn open_content_search(
        &mut self,
        project: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.search_allowed(cx) {
            return;
        }
        self.register_escape_interceptor(window, cx);
        if self.content_search.editor.is_none() {
            let editor = cx.new(|cx| Editor::new("", "Buscar no conteúdo…", window, cx));
            cx.observe(&editor, |workspace, _, cx| {
                if workspace.content_search.open {
                    workspace.run_content_search(cx);
                }
            })
            .detach();
            self.content_search.editor = Some(editor);
        }
        self.content_search.last_query = None;
        self.content_search.project = project;
        self.content_search.open = true;
        let scope = self.current_search_scope(cx);
        self.content_search.set_scope(scope);
        if let Some(editor) = &self.content_search.editor {
            editor.update(cx, |editor, cx| {
                editor.select_all(&crate::editor::SelectAllText, window, cx)
            });
            editor.read(cx).focus_handle.clone().focus(window, cx);
        }
        self.run_content_search(cx);
    }

    pub(super) fn exit_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Diferente da abertura, fechar não depende de confirmação, settings ou
        // modal: o pedido de saída sempre vale, mesmo sem conversa ativa.
        let modal_open = self
            .conversations
            .get(self.active)
            .is_some_and(|item| item.state.read(cx).modal.is_some());
        let settings_open = self.settings.as_ref().is_some_and(|s| s.read(cx).open);
        if !search_permission(false, self.confirm_close, settings_open, modal_open) {
            return;
        }
        // Não rouba o foco de um overlay que continua aberto: o próximo Esc
        // ainda deve alcançar confirmação, configurações ou modal.
        let restore_focus = !self.confirm_close && !settings_open && !modal_open;
        self.content_search.open = false;
        for conversation in &self.conversations {
            conversation.state.update(cx, |state, cx| {
                state.search_message = None;
                state.search_query = None;
                cx.notify();
            });
        }
        self.content_search.pending_jump = None;
        self.content_search
            .generation
            .fetch_add(1, Ordering::Relaxed);
        if restore_focus {
            if let Some(state) = focus_state_after_search(&self.conversations, self.active) {
                state
                    .read(cx)
                    .editor
                    .read(cx)
                    .focus_handle
                    .clone()
                    .focus(window, cx);
            }
        }
        // The sidebar query stays intact; Esc only leaves its focus.
        cx.notify();
    }

    pub(super) fn refresh_content_search_scope(&mut self, cx: &mut Context<Self>) {
        if !self.content_search.open {
            return;
        }
        let scope = self.current_search_scope(cx);
        if self.content_search.set_scope(scope) {
            self.run_content_search(cx);
        }
    }

    fn current_search_scope(&self, cx: &App) -> (Option<PathBuf>, Option<EntityId>) {
        let conversation = &self.conversations[self.active];
        (
            conversation.state.read(cx).cwd.clone(),
            (!self.content_search.project).then_some(conversation.state.entity_id()),
        )
    }

    pub(super) fn invalidate_content_search(&mut self, cx: &mut Context<Self>) {
        self.content_search.last_query = None;
        // Explicit structural changes (closing a conversation) invalidate live
        // indices. Rendering, catalog polling and streaming never do this.
        self.content_search.clear_results();
        if self.content_search.open {
            self.run_content_search(cx);
        }
    }

    fn run_content_search(&mut self, cx: &mut Context<Self>) {
        let query = self
            .content_search
            .editor
            .as_ref()
            .map(|editor| editor.read(cx).text(cx))
            .unwrap_or_default();
        let Some(ticket) = self.content_search.begin_query(&query) else {
            return;
        };
        cx.notify();
        if query.trim().is_empty() {
            for conversation in &self.conversations {
                conversation.state.update(cx, |state, cx| {
                    state.search_query = None;
                    state.search_message = None;
                    cx.notify();
                });
            }
            return;
        }
        self.launch_content_search(query, ticket, cx);
    }

    /// "Carregar mais": amplia o limite e relança a mesma consulta pelo
    /// mecanismo existente. Idempotente: sem total maior que o exibido, o
    /// clique não faz nada; a seleção sobrevive pela remapa de replace_results.
    fn expand_content_search(&mut self, cx: &mut Context<Self>) {
        if !self.content_search.can_expand() {
            return;
        }
        self.content_search.raise_limit();
        let query = self
            .content_search
            .editor
            .as_ref()
            .map(|editor| editor.read(cx).text(cx))
            .unwrap_or_default();
        let ticket = self.content_search.begin_expansion();
        cx.notify();
        self.launch_content_search(query, ticket, cx);
    }

    /// Corpo comum de digitação e de "carregar mais": o ticket já foi emitido.
    fn launch_content_search(&mut self, query: String, ticket: u64, cx: &mut Context<Self>) {
        let generation = self.content_search.generation.clone();
        let index = self.content_search.index.clone();
        let limit = self.content_search.limit();
        cx.spawn(async move |this, cx| {
            // Debounce without keeping the UI busy, and discard superseded work.
            cx.background_executor()
                .timer(Duration::from_millis(150))
                .await;
            if generation.load(Ordering::Relaxed) != ticket {
                return;
            }
            let Ok(documents) = this.update(cx, |workspace, cx| workspace.search_documents(cx))
            else {
                return;
            };
            let result = cx
                .background_executor()
                .spawn(async move {
                    match index.lock() {
                        Ok(mut index) => {
                            index.search_with_limit(&documents, &query, &generation, ticket, limit)
                        }
                        Err(_) => Results {
                            errors: vec!["Não foi possível acessar o índice de busca.".into()],
                            ..Results::default()
                        },
                    }
                })
                .await;
            let _ = this.update(cx, |workspace, cx| {
                if workspace.content_search.generation.load(Ordering::Relaxed) == ticket {
                    workspace.content_search.anchors = (0..result.hits.len())
                        .map(|_| ScrollAnchor::for_handle(workspace.content_search.scroll.clone()))
                        .collect();
                    workspace.content_search.replace_results(result);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Snapshot live content only after debounce. The per-conversation cache
    /// is keyed by the transcript revision, so typing another query reuses the
    /// previous snapshot instead of rebuilding every message on the UI thread.
    fn search_documents(&mut self, cx: &mut Context<Self>) -> Vec<Document> {
        let cwd = self.conversations[self.active].state.read(cx).cwd.clone();
        let mut documents = Vec::new();
        let mut snapshots = std::mem::take(&mut self.content_search.live_snapshots);
        let live: std::collections::HashSet<_> = self
            .conversations
            .iter()
            .map(|conversation| conversation.state.entity_id())
            .collect();
        snapshots.retain(|entity, _| live.contains(entity));
        for (i, conversation) in self.conversations.iter().enumerate() {
            let entity = conversation.state.entity_id();
            let state = conversation.state.read(cx);
            if (self.content_search.project && cwd.is_some() && state.cwd == cwd)
                || (!self.content_search.project && i == self.active)
            {
                let snapshot = cached_snapshot(
                    &mut snapshots,
                    entity,
                    state.transcript_revision(),
                    &state.messages,
                );
                // Identidade da sessão: pasta sempre conhecida (cwd), data
                // relativa quando o catálogo já viu o arquivo da conversa.
                let modified = conversation
                    .path
                    .as_ref()
                    .and_then(|path| {
                        self.catalog
                            .iter()
                            .find(|info| &info.path == path)
                            .map(|info| info.modified)
                    });
                documents.push(Document {
                    path: conversation.path.clone(),
                    live: Some(i),
                    title: self.conversation_title(i, cx),
                    messages: Some(snapshot),
                    folder: state.cwd.clone(),
                    modified,
                });
            }
        }
        if self.content_search.project {
            for info in &self.catalog {
                if cwd.as_deref() == Some(info.cwd.as_path())
                    && !documents
                        .iter()
                        .any(|doc| doc.path.as_ref() == Some(&info.path))
                {
                    documents.push(Document {
                        path: Some(info.path.clone()),
                        live: None,
                        title: info.title.clone(),
                        messages: None,
                        folder: Some(info.cwd.clone()),
                        modified: Some(info.modified),
                    });
                }
            }
        }
        let query = self
            .content_search
            .last_query
            .as_deref()
            .unwrap_or_default()
            .trim();
        for (i, conversation) in self.conversations.iter().enumerate() {
            let matches_scope = documents.iter().any(|doc| doc.live == Some(i));
            conversation.state.update(cx, |state, cx| {
                state.search_query = (matches_scope && !query.is_empty()).then(|| query.to_owned());
                cx.notify();
            });
        }
        self.content_search.live_snapshots = snapshots;
        documents
    }

    pub(super) fn step_match(
        &mut self,
        direction: isize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.search_allowed(cx) {
            return;
        }
        let key = if direction < 0 {
            MatchKey::Previous
        } else {
            MatchKey::Next
        };
        let index = match match_outcome(&self.content_search, key) {
            MatchOutcome::Next(index) | MatchOutcome::Previous(index) => index,
            _ => return,
        };
        self.content_search.selected = Some(index);
        if let Some(anchor) = self.content_search.anchors.get(index) {
            anchor.scroll_to(window, cx);
        }
        cx.notify();
    }

    pub(super) fn accept_match(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.search_allowed(cx) {
            return;
        }
        let MatchOutcome::Open(index) = match_outcome(&self.content_search, MatchKey::Open) else {
            return;
        };
        self.accept_match_at(index, window, cx);
    }

    /// Abre um hit específico (Enter ou controle "Abrir" da linha) e devolve o
    /// foco ao composer; o caminho é único para os dois não divergirem.
    fn accept_match_at(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.choose_match(index, window, cx);
        self.content_search.open = false;
        self.content_search
            .generation
            .fetch_add(1, Ordering::Relaxed);
        if let Some(state) = focus_state_after_search(&self.conversations, self.active) {
            state
                .read(cx)
                .editor
                .read(cx)
                .focus_handle
                .clone()
                .focus(window, cx);
        }
        cx.notify();
    }

    /// Alt+C: copia a seleção visível; sem seleção (ou durante loading) é no-op.
    pub(super) fn copy_match(&mut self, cx: &mut Context<Self>) {
        let MatchOutcome::Copy(index) = match_outcome(&self.content_search, MatchKey::Copy) else {
            return;
        };
        self.copy_hit(index, cx);
    }

    /// Copia o snippet do hit sem abrir a sessão. O rótulo "Copiado" dura ~2 s
    /// e o timer só limpa o estado se ainda for esta mesma cópia.
    fn copy_hit(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(snippet) = self
            .content_search
            .results
            .hits
            .get(index)
            .map(|hit| hit.snippet.clone())
        else {
            return;
        };
        cx.write_to_clipboard(ClipboardItem::new_string(snippet));
        let copied_at = Instant::now();
        self.content_search.copied = Some(index);
        self.content_search.copied_at = Some(copied_at);
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_secs(2)).await;
            let _ = this.update(cx, |workspace, cx| {
                if workspace.content_search.copied == Some(index)
                    && workspace.content_search.copied_at == Some(copied_at)
                {
                    workspace.content_search.copied = None;
                    workspace.content_search.copied_at = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn choose_match(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(hit) = self.content_search.results.hits.get(index).cloned() else {
            return;
        };
        self.content_search.selected = Some(index);
        if let Some(live) = hit.live {
            if live >= self.conversations.len() {
                return;
            }
            self.select(live, window, cx);
            let state = self.conversations[live].state.clone();
            let query = self
                .content_search
                .last_query
                .as_deref()
                .unwrap_or_default();
            state.update(cx, |state, cx| reveal_match(state, hit.message, query, cx));
        } else if let Some(path) = &hit.path {
            if let Some(info) = self.catalog.iter().find(|info| &info.path == path).cloned() {
                self.content_search.pending_jump = Some((path.clone(), hit.snippet.clone()));
                self.open(info, window, cx);
            }
        }
        // Selection normally focuses the prompt; keep search keyboard navigation.
        if let Some(editor) = &self.content_search.editor {
            editor.read(cx).focus_handle.clone().focus(window, cx);
        }
        cx.notify();
    }

    pub(super) fn resolve_search_jump(&mut self, cx: &mut Context<Self>) {
        let Some((path, snippet)) = &self.content_search.pending_jump else {
            return;
        };
        let Some(conversation) = self
            .conversations
            .iter()
            .find(|conversation| conversation.path.as_ref() == Some(path))
        else {
            return;
        };
        let state = conversation.state.clone();
        if state.read(cx).loading {
            return;
        }
        let Some(index) = state
            .read(cx)
            .messages
            .iter()
            .position(|message| message_text(message).contains(snippet))
        else {
            self.content_search.pending_jump = None;
            self.content_search.results.errors.push("A sessão foi aberta, mas o trecho não está no histórico carregado pelo Pi. Ele pode pertencer a outro ramo ou ter sido alterado.".into());
            return;
        };
        let query = self
            .content_search
            .last_query
            .as_deref()
            .unwrap_or_default();
        state.update(cx, |state, cx| reveal_match(state, index, query, cx));
        self.content_search.pending_jump = None;
    }

    pub(super) fn content_search_panel(&self, cx: &Context<Self>) -> Option<Stateful<Div>> {
        if !self.content_search.open {
            return None;
        }
        let editor = self.content_search.editor.as_ref()?.clone();
        let focus = editor.read(cx).focus_handle.clone();
        let click_focus = focus.clone();
        let expanded = self.content_search.expanded;
        let count = self.content_search.results.hits.len();
        let occurrences: usize = self
            .content_search
            .results
            .hits
            .iter()
            .map(|hit| hit.occurrences)
            .sum();
        let status = if self.content_search.loading {
            "Buscando…".into()
        } else {
            let mut status = format!(
                "{count} {} · {occurrences} ocorrências · {} arquivos",
                if count == 1 {
                    "resultado"
                } else {
                    "resultados"
                },
                self.content_search.results.by_file.len(),
            );
            // Contagem honesta (#179): o índice conta matches além do limite.
            if self.content_search.can_expand() {
                status.push_str(&format!(
                    " · mostrando {count} de {} resultados",
                    self.content_search.results.total
                ));
            }
            status
        };
        let mut panel = div()
            .id("content-search-panel")
            // O painel é uma sobreposição: inclusive a roda do mouse deve
            // parar aqui, sem atingir o transcript/inspetor por trás.
            .occlude()
            .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
            .on_key_down(cx.listener(|workspace, event: &KeyDownEvent, window, cx| {
                // Segunda chance: se o binding local não alcançou o painel.
                if event.keystroke.key == "escape"
                    && event.keystroke.modifiers.number_of_modifiers() == 0
                {
                    workspace.exit_search(window, cx);
                    cx.stop_propagation();
                } else if event.keystroke.key == "x"
                    && event.keystroke.modifiers.alt
                    && event.keystroke.modifiers.number_of_modifiers() == 1
                {
                    workspace.content_search.toggle_expanded();
                    cx.notify();
                    cx.stop_propagation();
                } else if event.keystroke.key == "c"
                    && event.keystroke.modifiers.alt
                    && event.keystroke.modifiers.number_of_modifiers() == 1
                {
                    workspace.copy_match(cx);
                    cx.stop_propagation();
                }
            }))
            .absolute()
            .top(px(theme::S6))
            .right(px(theme::S5))
            // Compacto mantém a sobreposição discreta; ampliado dá largura e
            // altura para o snippet inteiro quebrar e rolar (#179).
            .w(px(if expanded { 880. } else { 520. }))
            .max_h(px(if expanded { 720. } else { 480. }))
            .flex()
            .flex_col()
            .items_stretch()
            .gap(px(theme::S2))
            .p(px(theme::S3))
            .bg(theme::surface_2())
            .border_1()
            .border_color(theme::line_strong())
            .shadow(theme::shadow_overlay())
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(theme::S2))
                    .child(if self.content_search.project {
                        "Buscar nas sessões da pasta"
                    } else {
                        "Buscar na sessão atual"
                    })
                    .child(
                        // Ampliar/Reduzir e fechar formam um grupo que não
                        // encolhe: o título não empurra "Fechar · Esc" fora.
                        div()
                            .flex()
                            .items_center()
                            .gap(px(theme::S2))
                            .flex_shrink_0()
                            .child(
                                div()
                                    .id("content-search-expand")
                                    .cursor_pointer()
                                    .hover(|el| el.bg(theme::hover()))
                                    .on_click(cx.listener(|workspace, _: &ClickEvent, _, cx| {
                                        workspace.content_search.toggle_expanded();
                                        cx.notify();
                                    }))
                                    .test_probe(
                                        || "content-search-expand".into(),
                                        || serde_json::json!({"expanded": expanded}),
                                    )
                                    .child(if expanded { "Reduzir" } else { "Ampliar" }),
                            )
                            .child(
                                div()
                                    .id("content-search-close")
                                    .cursor_pointer()
                                    .on_click(cx.listener(
                                        |workspace, _: &ClickEvent, window, cx| {
                                            workspace.exit_search(window, cx)
                                        },
                                    ))
                                    .child("Fechar · Esc"),
                            ),
                    ),
            )
            .child(
                div()
                    .id("content-search-input")
                    .key_context("DishContentSearch")
                    .track_focus(&focus)
                    .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                        click_focus.focus(window, cx)
                    })
                    .map(crate::editor::standard_actions(editor.clone()))
                    .p(px(theme::S2))
                    .bg(theme::inset())
                    .child(editor),
            )
            .child(
                div()
                    .text_size(px(theme::text_sm()))
                    .text_color(theme::faint())
                    .child(SharedString::from(status)),
            )
            .child(
                div()
                    .text_size(px(theme::text_sm()))
                    .text_color(theme::faint())
                    .child("Tab / ↓: próxima · Shift+Tab / ↑: anterior · Enter: abrir · Alt+C: copiar · Esc: sair"),
            );
        if !self.content_search.results.errors.is_empty() {
            panel = panel.child(div().text_color(theme::running()).child(SharedString::from(
                format!(
                    "{} problemas na busca: {}",
                    self.content_search.results.errors.len(),
                    self.content_search.results.errors[0]
                ),
            )));
        }
        let groups = result_groups(&self.content_search.results.hits);
        // Fato que o smoke lê: a ordem pintada, sem os grupos recolhidos.
        let visible = self.content_search.painted_hits();
        let now = SystemTime::now();
        let mut hits = div()
            .id("content-search-results")
            .track_scroll(&self.content_search.scroll)
            // A lista ocupa o espaço que sobra do teto do painel e rola dentro
            // dele; só min_h(0) deixaria o flex encolher até sumir (#179).
            .flex_1()
            .min_h(px(0.))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(theme::S1));
        for (group_ix, group) in groups.iter().enumerate() {
            let collapsed = self.content_search.collapsed.contains(&group.key);
            let group_key = group.key.clone();
            hits = hits.child(
                div()
                    .id(("content-search-group", group_ix))
                    .cursor_pointer()
                    .p(px(theme::S2))
                    .hover(|el| el.bg(theme::hover()))
                    .on_click(cx.listener(move |workspace, _: &ClickEvent, _, cx| {
                        // Recolher só esconde linhas; a seleção cai apenas se a
                        // própria linha selecionada deixar de ser pintada.
                        workspace.content_search.toggle_group(&group_key);
                        cx.notify();
                    }))
                    .test_probe(
                        || format!("content-search-group-{group_ix}"),
                        || {
                            serde_json::json!({
                                "count": group.hits.len(),
                                "collapsed": collapsed,
                            })
                        },
                    )
                    .child(
                        div()
                            .text_size(px(theme::text_sm()))
                            .text_color(theme::dim())
                            .child(SharedString::from(format!(
                                "{} {} ({})",
                                if collapsed { "▸" } else { "▾" },
                                group.title,
                                group.hits.len()
                            ))),
                    ),
            );
            if collapsed {
                continue;
            }
            for i in group.hits.iter().copied() {
                let hit = &self.content_search.results.hits[i];
                let selected = self.content_search.selected == Some(i);
                let copied = self.content_search.copied == Some(i);
                // Grupo do hover da linha: as ações da quarta linha aparecem
                // com a seleção ou com o mouse sobre qualquer parte do hit.
                let row_group = SharedString::from(format!("content-search-row-{i}"));
                let action_group = row_group.clone();
                hits = hits.child(
                    div()
                        .id(("content-search-hit", i))
                        .group(row_group)
                        .anchor_scroll(self.content_search.anchors.get(i).cloned())
                        .p(px(theme::S2))
                        .cursor_pointer()
                        .when(selected, |el| el.bg(theme::hover()))
                        .hover(|el| el.bg(theme::hover()))
                        .on_click(cx.listener(move |workspace, _: &ClickEvent, window, cx| {
                            workspace.content_search.selected = Some(i);
                            workspace.accept_match(window, cx)
                        }))
                        .child(
                            div()
                                .text_size(px(theme::text_sm()))
                                .child(SharedString::from(hit.title.clone())),
                        )
                        .child(
                            div()
                                .text_size(px(theme::text_sm()))
                                .text_color(theme::faint())
                                .child(SharedString::from(hit_meta(hit, self.active, now))),
                        )
                        .child(
                            div()
                                .font_family(theme::font_mono())
                                .text_size(px(theme::text_sm()))
                                .text_color(theme::dim())
                                // O snippet é a linha inteira do arquivo: quebra
                                // dentro da largura do painel em vez de cortar.
                                .whitespace_normal()
                                .child(
                                    StyledText::new(SharedString::from(hit.snippet.clone()))
                                        .with_highlights(
                                            crate::content_search::match_ranges(
                                                &hit.snippet,
                                                &self
                                                    .content_search
                                                    .last_query
                                                    .as_deref()
                                                    .unwrap_or_default()
                                                    .trim()
                                                    .to_lowercase(),
                                            )
                                            .into_iter()
                                            .map(|range| {
                                                (
                                                    range,
                                                    HighlightStyle {
                                                        background_color: Some(theme::wash(
                                                            theme::accent(),
                                                            0.22,
                                                        )),
                                                        ..HighlightStyle::default()
                                                    },
                                                )
                                            }),
                                        ),
                                ),
                        )
                        // Quarta linha: ações explícitas. Opacidade 0 continua
                        // pintando e ocupando espaço, então a lista não pula
                        // quando o hover/seleção revela os controles.
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(theme::S2))
                                .opacity(if selected { 1. } else { 0. })
                                .when(!selected, |el| {
                                    el.group_hover(action_group, |s| s.opacity(1.))
                                })
                                .child(
                                    div()
                                        .id(("content-search-open", i))
                                        .cursor_pointer()
                                        .px(px(theme::S2))
                                        .py(px(theme::S1))
                                        .rounded(theme::r_control())
                                        .text_size(px(theme::text_xs()))
                                        .text_color(theme::dim())
                                        .hover(|el| el.bg(theme::hover()))
                                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                            cx.stop_propagation()
                                        })
                                        .on_click(cx.listener(
                                            move |workspace, _: &ClickEvent, window, cx| {
                                                cx.stop_propagation();
                                                if workspace.content_search.loading {
                                                    return;
                                                }
                                                if !workspace.search_allowed(cx) {
                                                    return;
                                                }
                                                workspace.accept_match_at(i, window, cx);
                                            },
                                        ))
                                        .test_probe(
                                            || format!("content-search-open-{i}"),
                                            || serde_json::json!({"index": i}),
                                        )
                                        .child("Abrir"),
                                )
                                .child(
                                    div()
                                        .id(("content-search-copy", i))
                                        .cursor_pointer()
                                        .px(px(theme::S2))
                                        .py(px(theme::S1))
                                        .rounded(theme::r_control())
                                        .text_size(px(theme::text_xs()))
                                        .text_color(theme::dim())
                                        .hover(|el| el.bg(theme::hover()))
                                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                            cx.stop_propagation()
                                        })
                                        .on_click(cx.listener(
                                            move |workspace, _: &ClickEvent, _, cx| {
                                                cx.stop_propagation();
                                                if workspace.content_search.loading {
                                                    return;
                                                }
                                                workspace.copy_hit(i, cx);
                                            },
                                        ))
                                        .test_probe(
                                            || format!("content-search-copy-{i}"),
                                            || {
                                                serde_json::json!({
                                                    "index": i,
                                                    "copied": self.content_search.copied == Some(i),
                                                    "label": if self.content_search.copied == Some(i) {
                                                        "Copiado"
                                                    } else {
                                                        "Copiar"
                                                    },
                                                })
                                            },
                                        )
                                        .child(if copied { "Copiado" } else { "Copiar" }),
                                ),
                        ),
                );
            }
        }
        let empty = !self.content_search.loading
            && self
                .content_search
                .last_query
                .as_deref()
                .is_some_and(|query| !query.trim().is_empty())
            && self.content_search.results.hits.is_empty();
        if empty {
            let query = self
                .content_search
                .last_query
                .as_deref()
                .unwrap_or_default()
                .trim()
                .to_owned();
            let scope = if self.content_search.project {
                "nas sessões da pasta"
            } else {
                "na sessão atual"
            };
            hits = hits.child(
                div()
                    .id("content-search-empty")
                    .flex()
                    .flex_col()
                    .gap(px(theme::S1))
                    .p(px(theme::S3))
                    .test_probe(
                        || "content-search-empty".into(),
                        || serde_json::json!({"query": query}),
                    )
                    .child(
                        div()
                            .text_size(px(theme::text_sm()))
                            .text_color(theme::text())
                            .child("Nenhum resultado"),
                    )
                    .child(
                        div()
                            .text_size(px(theme::text_sm()))
                            .text_color(theme::faint())
                            .child(SharedString::from(format!(
                                "Nada corresponde a \"{query}\" {scope}."
                            ))),
                    )
                    .child(
                        div()
                            .text_size(px(theme::text_xs()))
                            .text_color(theme::faint())
                            .child("Tente outra palavra ou um termo mais curto."),
                    ),
            );
        }
        let mut panel = panel.child(hits);
        if self.content_search.can_expand() {
            panel = panel.child(
                div()
                    .id("content-search-load-more")
                    .cursor_pointer()
                    .p(px(theme::S2))
                    .text_size(px(theme::text_sm()))
                    .text_color(theme::dim())
                    .hover(|el| el.bg(theme::hover()))
                    .on_click(cx.listener(|workspace, _: &ClickEvent, _, cx| {
                        // Aumenta o limite e relança a consulta; sem mais
                        // resultados o clique é ignorado (idempotente).
                        workspace.expand_content_search(cx)
                    }))
                    .child("Carregar mais resultados"),
            );
        }
        Some(panel.test_probe(|| "content-search".into(), || serde_json::json!({
            "query": self.content_search.editor.as_ref().map(|editor| editor.read(cx).text(cx)),
            "loading": self.content_search.loading,
            "hits": self.content_search.results.hits.iter().map(|hit| serde_json::json!({
                "title": hit.title, "snippet": hit.snippet, "score": hit.score,
                "occurrences": hit.occurrences,
                "message": hit.message,
                "folder": hit.folder.as_ref().map(|folder| folder.to_string_lossy().into_owned()),
                "when": hit.modified.map(|modified| relative_time(modified, now)),
            })).collect::<Vec<_>>(),
            "groups": groups.iter().map(|group| serde_json::json!({
                "title": group.title, "count": group.hits.len(),
                "collapsed": self.content_search.collapsed.contains(&group.key),
            })).collect::<Vec<_>>(),
            "visible": visible,
            "total": self.content_search.results.total,
            "by_file": self.content_search.results.by_file,
            "selected": self.content_search.selected,
            "copied": self.content_search.copied,
            "expanded": self.content_search.expanded,
        })))
    }
}

#[cfg(test)]
mod tests {
    use super::{
        cached_snapshot, focus_state_after_search, hit_meta, match_outcome, result_groups,
        search_permission, Hit, MatchKey, MatchOutcome, Results, SearchState,
    };
    use crate::content_search::RESULT_LIMIT;
    use crate::state::{Block, Message, Role};
    use std::{
        path::PathBuf,
        sync::{atomic::Ordering, Arc},
        time::{Duration, SystemTime},
    };

    fn hit(message: usize) -> Hit {
        Hit {
            path: None,
            live: Some(0),
            title: "synthetic session".into(),
            snippet: "needle".into(),
            message,
            occurrences: 1,
            score: 2,
            folder: None,
            modified: None,
        }
    }

    fn settled() -> SearchState {
        let mut state = SearchState::default();
        state.set_scope((Some(PathBuf::from("/synthetic/project")), None));
        state.begin_query("needle");
        state.replace_results(Results {
            hits: vec![hit(0), hit(1)],
            ..Results::default()
        });
        state.selected = Some(1);
        state
    }

    fn hit_in(live: usize, message: usize) -> Hit {
        let mut hit = hit(message);
        hit.live = Some(live);
        hit.title = format!("synthetic session {live}");
        hit
    }

    fn state_with_hits(hits: Vec<Hit>) -> SearchState {
        let mut state = SearchState::default();
        state.set_scope((Some(PathBuf::from("/synthetic/project")), None));
        state.begin_query("needle");
        state.replace_results(Results {
            hits,
            ..Results::default()
        });
        state
    }

    #[test]
    fn closing_is_never_blocked_by_the_opening_gate() {
        for confirm_close in [false, true] {
            for settings_open in [false, true] {
                for modal_open in [false, true] {
                    let blocked = confirm_close || settings_open || modal_open;
                    assert_eq!(
                        search_permission(true, confirm_close, settings_open, modal_open),
                        !blocked,
                        "abertura deve respeitar o gate"
                    );
                    assert!(
                        search_permission(false, confirm_close, settings_open, modal_open),
                        "fechar não pode depender do gate de abrir"
                    );
                }
            }
        }
    }

    #[test]
    fn exiting_search_without_an_active_conversation_has_no_focus_target() {
        assert!(focus_state_after_search(&[], 0).is_none());
        assert!(focus_state_after_search(&[], 7).is_none());
    }

    #[test]
    fn repeated_renders_and_editor_notifications_keep_snapshot_and_selection() {
        let mut state = settled();
        let ticket = state.generation.load(Ordering::Relaxed);
        for _ in 0..100 {
            assert!(!state.set_scope((Some(PathBuf::from("/synthetic/project")), None)));
            assert_eq!(state.begin_query("needle"), None);
            assert_eq!(state.selected, Some(1));
            assert_eq!(state.results.hits.len(), 2);
            assert!(!state.loading);
        }
        assert_eq!(state.generation.load(Ordering::Relaxed), ticket);
    }

    #[test]
    fn editing_query_keeps_complete_list_until_replacement_is_ready() {
        let mut state = settled();
        let old = state.generation.load(Ordering::Relaxed);
        let ticket = state.begin_query("needle extended").unwrap();
        assert!(ticket > old);
        assert!(state.loading);
        assert_eq!(state.results.hits.len(), 2);
        assert_eq!(state.selected, Some(1));
        state.replace_results(Results {
            hits: vec![hit(1), hit(0)],
            ..Results::default()
        });
        assert_eq!(state.selected, Some(0));
        assert!(!state.loading);
    }

    #[test]
    fn changed_scope_clears_old_results_even_when_query_is_identical() {
        let mut state = settled();
        assert!(state.set_scope((Some(PathBuf::from("/synthetic/other-project")), None)));
        assert!(state.results.hits.is_empty());
        assert_eq!(state.selected, None);
        assert!(state.begin_query("needle").is_some());
    }

    #[test]
    fn live_snapshots_are_reused_until_the_transcript_revision_changes() {
        let mut cache = std::collections::HashMap::new();
        let message = Message {
            role: Role::User,
            blocks: vec![Block::Text("snapshot text".into())],
            streaming: false,
            timestamp: 0,
            timestamp_origin: Default::default(),
            timing: Default::default(),
            finished_at: 0,
            usage: None,
            stop_reason: None,
            error: None,
            local: false,
            model: None,
        };

        let first = cached_snapshot(&mut cache, 7usize, 1, std::slice::from_ref(&message));
        let second = cached_snapshot(&mut cache, 7usize, 1, std::slice::from_ref(&message));
        assert!(Arc::ptr_eq(&first, &second));
        assert_eq!(first.as_slice(), ["snapshot text"]);

        let changed = cached_snapshot(&mut cache, 7usize, 2, std::slice::from_ref(&message));
        assert!(!Arc::ptr_eq(&first, &changed));
    }

    #[test]
    fn empty_query_clears_list_and_disappearing_selection_is_not_retargeted() {
        let mut state = settled();
        state.replace_results(Results {
            hits: vec![hit(0)],
            ..Results::default()
        });
        assert_eq!(state.selected, None);
        assert!(state.begin_query(" ").is_some());
        assert!(state.results.hits.is_empty());
        assert!(!state.loading);
    }

    #[test]
    fn results_group_by_session_preserving_flat_indices() {
        // Interleave: live:0, arquivo arquivado, live:0 de novo.
        let mut archived = hit(1);
        archived.live = None;
        archived.path = Some(PathBuf::from("/synthetic/alpha/session.jsonl"));
        archived.title = "arquivada".into();
        let hits = vec![hit(0), archived, hit(2)];
        let groups = result_groups(&hits);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].key, "live:0");
        assert_eq!(groups[0].title, "synthetic session");
        assert_eq!(groups[0].hits, vec![0, 2]);
        assert_eq!(groups[1].key, "/synthetic/alpha/session.jsonl");
        assert_eq!(groups[1].title, "arquivada");
        assert_eq!(groups[1].hits, vec![1]);
        // Os índices agrupados são uma permutação da lista plana: nada se
        // perdeu e nada foi reordenado em results.hits.
        let mut flat = groups
            .iter()
            .flat_map(|group| group.hits.iter().copied())
            .collect::<Vec<_>>();
        flat.sort_unstable();
        assert_eq!(flat, vec![0, 1, 2]);
    }

    #[test]
    fn loading_more_keeps_the_selection_on_the_same_hit() {
        let mut state = settled();
        assert_eq!(state.selected, Some(1));
        // "Carregar mais" entrega os hits anteriores e os seguintes, na mesma
        // ordem: a seleção aponta para o mesmo hit identidade (live, message).
        let mut extended = state.results.hits.clone();
        extended.push(hit(2));
        extended.push(hit(3));
        state.replace_results(Results {
            hits: extended,
            ..Results::default()
        });
        assert_eq!(state.selected, Some(1));
        assert_eq!(state.results.hits[state.selected.unwrap()].message, 1);
        // A identidade sobrevive mesmo quando o lote novo muda de comprimento.
        let shrunk = vec![hit(0), hit(1)];
        state.replace_results(Results {
            hits: shrunk,
            ..Results::default()
        });
        assert_eq!(state.selected, Some(1));
    }

    #[test]
    fn load_more_raises_limit_is_idempotent_and_a_new_query_resets_it() {
        let mut state = settled();
        assert_eq!(state.limit(), RESULT_LIMIT);
        // Sem total maior que o exibido, "carregar mais" não oferece nada.
        assert!(!state.can_expand());
        state.results.limited = true;
        state.results.total = 5;
        assert!(state.can_expand());
        state.raise_limit();
        assert_eq!(state.limit(), RESULT_LIMIT * 2);
        let before = state.generation.load(Ordering::Relaxed);
        let ticket = state.begin_expansion();
        assert!(ticket > before);
        assert!(state.loading);
        // O ticket da expansão não reinicia a consulta nem o limite ampliado.
        assert_eq!(state.limit(), RESULT_LIMIT * 2);
        assert_eq!(state.results.hits.len(), 2);
        // Consulta nova volta ao limite padrão.
        assert!(state.begin_query("outra agulha").is_some());
        assert_eq!(state.limit(), RESULT_LIMIT);
    }

    #[test]
    fn expand_control_toggles_between_compact_and_wide() {
        let mut state = SearchState::default();
        assert!(!state.expanded, "o painel abre compacto");
        state.toggle_expanded();
        assert!(state.expanded);
        state.toggle_expanded();
        assert!(!state.expanded);
    }

    #[test]
    fn expanded_preference_survives_queries_clearing_and_reopening() {
        let mut state = settled();
        state.toggle_expanded();
        assert!(state.expanded);
        // Consulta nova e "carregar mais" não voltam ao compacto.
        assert!(state.begin_query("outra agulha").is_some());
        assert!(state.expanded);
        state.raise_limit();
        assert!(state.expanded);
        // Limpar resultados (troca de escopo, fechamento) preserva a escolha.
        state.clear_results();
        assert!(state.expanded);
        // open_content_search apenas alterna `open`: reabrir mantém o tamanho.
        state.open = false;
        state.open = true;
        assert!(state.expanded);
    }

    #[test]
    fn hit_meta_shows_folder_relative_time_occurrences_and_one_based_message() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(90);
        let mut result = hit(0);
        result.folder = Some(PathBuf::from("/synthetic/alpha"));
        result.modified = Some(SystemTime::UNIX_EPOCH);
        result.occurrences = 2;
        // Conversa ativa: pasta vira "sessão atual"; mensagem é 1-based.
        assert_eq!(
            hit_meta(&result, 0, now),
            "sessão atual · há 1 min · 2 ocorrências · msg 1"
        );
        result.live = None;
        assert_eq!(
            hit_meta(&result, 0, now),
            "/synthetic/alpha · há 1 min · 2 ocorrências · msg 1"
        );
        // Ocorrência única fica no singular e sem pasta não há prefixo.
        result.occurrences = 1;
        result.folder = None;
        result.modified = None;
        assert_eq!(hit_meta(&result, 1, now), "1 ocorrência · msg 1");
    }

    #[test]
    fn painted_order_follows_groups_not_flat_indices() {
        // A0, B1, A2 na lista plana; a pintura mostra o grupo A inteiro antes.
        let mut state = state_with_hits(vec![hit_in(0, 0), hit_in(1, 0), hit_in(0, 1)]);
        assert_eq!(state.painted_hits(), vec![0, 2, 1]);
        let mut sequence = Vec::new();
        for _ in 0..4 {
            let MatchOutcome::Next(index) = match_outcome(&state, MatchKey::Next) else {
                panic!("Next deve avançar na lista pintada");
            };
            sequence.push(index);
            state.selected = Some(index);
        }
        assert_eq!(sequence, vec![0, 2, 1, 0]);
    }

    #[test]
    fn collapsed_group_is_skipped_by_navigation_everywhere() {
        let mut state = state_with_hits(vec![hit_in(0, 0), hit_in(1, 0), hit_in(0, 1)]);
        state.collapsed.insert("live:0".into());
        assert_eq!(state.painted_hits(), vec![1]);
        assert_eq!(match_outcome(&state, MatchKey::Next), MatchOutcome::Next(1));
        assert_eq!(
            match_outcome(&state, MatchKey::Previous),
            MatchOutcome::Previous(1)
        );
        assert_eq!(match_outcome(&state, MatchKey::Open), MatchOutcome::Open(1));
        // Seleção que ficou escondida no recolhimento também cai no visível.
        state.selected = Some(0);
        assert_eq!(match_outcome(&state, MatchKey::Next), MatchOutcome::Next(1));
        assert_eq!(
            match_outcome(&state, MatchKey::Previous),
            MatchOutcome::Previous(1)
        );
        assert_eq!(match_outcome(&state, MatchKey::Open), MatchOutcome::Open(1));
        // Todos os grupos recolhidos: não há alvo pintado para nenhuma tecla.
        state.collapsed.insert("live:1".into());
        assert!(state.painted_hits().is_empty());
        for key in [
            MatchKey::Next,
            MatchKey::Previous,
            MatchKey::Open,
            MatchKey::Copy,
        ] {
            assert_eq!(match_outcome(&state, key), MatchOutcome::Ignore);
        }
    }

    #[test]
    fn collapsing_the_selected_group_clears_the_selection() {
        let mut state = state_with_hits(vec![hit_in(0, 0), hit_in(1, 0), hit_in(0, 1)]);
        state.selected = Some(0);
        state.toggle_group("live:0");
        assert!(state.collapsed.contains("live:0"));
        assert_eq!(
            state.selected, None,
            "a linha selecionada deixou de ser pintada"
        );

        // Expandir de novo devolve as linhas, sem ressuscitar a seleção limpa.
        state.toggle_group("live:0");
        assert!(!state.collapsed.contains("live:0"));
        assert_eq!(state.painted_hits(), vec![0, 2, 1]);
        assert_eq!(state.selected, None);

        // Colapsar outro grupo preserva a seleção visível.
        let mut state = state_with_hits(vec![hit_in(0, 0), hit_in(1, 0), hit_in(0, 1)]);
        state.selected = Some(1);
        state.toggle_group("live:0");
        assert!(state.collapsed.contains("live:0"));
        assert_eq!(state.selected, Some(1));
    }

    #[test]
    fn empty_and_loading_ignore_every_key() {
        let mut empty = SearchState::default();
        empty.set_scope((Some(PathBuf::from("/synthetic/project")), None));
        empty.begin_query("needle");
        empty.replace_results(Results::default());
        for key in [
            MatchKey::Next,
            MatchKey::Previous,
            MatchKey::Open,
            MatchKey::Copy,
        ] {
            assert_eq!(match_outcome(&empty, key), MatchOutcome::Ignore);
        }

        let mut loading = state_with_hits(vec![hit_in(0, 0), hit_in(1, 0)]);
        loading.selected = Some(0);
        loading.loading = true;
        for key in [
            MatchKey::Next,
            MatchKey::Previous,
            MatchKey::Open,
            MatchKey::Copy,
        ] {
            assert_eq!(match_outcome(&loading, key), MatchOutcome::Ignore);
        }
    }

    #[test]
    fn copy_requires_a_visible_selection() {
        let mut state = state_with_hits(vec![hit_in(0, 0), hit_in(1, 0)]);
        assert_eq!(state.selected, None);
        assert_eq!(match_outcome(&state, MatchKey::Copy), MatchOutcome::Ignore);
        // Seleção num hit escondido não copia; Open cai no primeiro visível.
        state.selected = Some(1);
        state.collapsed.insert("live:1".into());
        assert_eq!(match_outcome(&state, MatchKey::Copy), MatchOutcome::Ignore);
        assert_eq!(match_outcome(&state, MatchKey::Open), MatchOutcome::Open(0));
        state.collapsed.clear();
        assert_eq!(match_outcome(&state, MatchKey::Copy), MatchOutcome::Copy(1));
    }

    #[test]
    fn replace_results_drops_a_selection_outside_the_painted_list() {
        // O hit selecionado desapareceu do resultado novo.
        let mut state = state_with_hits(vec![hit_in(0, 0), hit_in(1, 0)]);
        state.selected = Some(1);
        state.replace_results(Results {
            hits: vec![hit_in(0, 0)],
            ..Results::default()
        });
        assert_eq!(state.selected, None);

        // O hit continua, mas está num grupo recolhido: não é pintado.
        let mut state = state_with_hits(vec![hit_in(0, 0), hit_in(1, 0)]);
        state.selected = Some(1);
        state.collapsed.insert("live:1".into());
        state.replace_results(Results {
            hits: vec![hit_in(0, 0), hit_in(1, 0)],
            ..Results::default()
        });
        assert_eq!(state.selected, None);
    }
}
