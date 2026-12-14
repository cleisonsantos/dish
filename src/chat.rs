//! Conversa sem projeto: o modo chat do Dish mora em um diretório próprio.
//!
//! Pi continua sendo o cérebro; o diretório só define o "projeto" (vazio) da
//! sessão. Cada conversa nova ganha o seu diretório sob a raiz de chat —
//! exceto a primeira, que mantém o legado `chat/main` para não quebrar quem
//! já tem sessões lá. As sessões de chat são filtradas da navegação de
//! projetos e vivem numa lista própria, a do histórico do chat.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::sessions::SessionInfo;

/// `$XDG_DATA_HOME/dish/chat` (via `crate::installation::data_dir()`).
pub fn root() -> Option<PathBuf> {
    crate::installation::data_dir().map(|dir| dir.join("chat"))
}

/// `root()/main`: cwd legado do modo chat. Continua sendo uma conversa
/// válida e abrível; só não é mais o destino de todas as conversas novas.
pub fn session_dir() -> Option<PathBuf> {
    root().map(|root| root.join("main"))
}

/// `root()` canônico — os cwds das conversas são canonicalizados na abertura,
/// então a comparação precisa da mesma forma.
pub fn canonical_root() -> Option<PathBuf> {
    root().and_then(|root| root.canonicalize().ok())
}

pub fn is_chat_cwd(cwd: &Path) -> bool {
    canonical_root().is_some_and(|root| is_chat_cwd_in(&root, cwd))
}

/// `Path::starts_with` compara componentes, nunca prefixos de texto: `chatty`
/// não é filho de `chat`.
fn is_chat_cwd_in(root: &Path, cwd: &Path) -> bool {
    cwd.starts_with(root)
}

/// Um nome de diretório de conversa é um único componente seguro: sem
/// separadores, sem `.`/`..` e sem vazio.
pub fn is_valid_child_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains('\0')
}

/// Nome único de uma conversa nova: instante + processo + sequência local.
/// Determinístico o bastante para testes da forma; único o bastante para
/// duas conversas seguidas nunca dividirem o diretório.
pub fn new_dir_name(now_millis: u128, pid: u32, seq: u64) -> String {
    format!("{now_millis:x}-{pid}-{seq}")
}

/// Precedência do diretório de uma conversa nova, como função pura:
///
/// - sem forçar unicidade e sem nenhum sinal da raiz (não há `main` nem
///   filho algum), a primeira conversa fica no legado `main`;
/// - nos demais casos vale o nome único gerado — inclusive quando já há um
///   `main`, para que uma conversa nova nunca divida o diretório dele.
pub fn plan_new_dir(
    root: &Path,
    main_exists: bool,
    has_children: bool,
    force_unique: bool,
    unique_name: &str,
) -> PathBuf {
    if !force_unique && !main_exists && !has_children {
        return root.join("main");
    }
    if is_valid_child_name(unique_name) {
        return root.join(unique_name);
    }
    // Nome gerado por nós é sempre válido; este é só o cinturão: nada de
    // separador vazando para fora da raiz.
    let safe: String = unique_name
        .chars()
        .map(|c| {
            if c == '/' || c == '\\' || c == '\0' {
                '-'
            } else {
                c
            }
        })
        .collect();
    let safe = if safe.is_empty() || safe == "." || safe == ".." {
        "nova".to_string()
    } else {
        safe
    };
    root.join(safe)
}

static SEQ: AtomicU64 = AtomicU64::new(0);

fn fresh_dir(force_unique: bool) -> Option<PathBuf> {
    let root = root()?;
    let main_exists = root.join("main").exists();
    let has_children = std::fs::read_dir(&root).is_ok_and(|mut entries| entries.next().is_some());
    let now_millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis())
        .unwrap_or(0);
    // Compara com o que já existe para nunca reusar um diretório ocupado,
    // mesmo se o relógio andar para trás entre duas conversas.
    for _ in 0..8 {
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let name = new_dir_name(now_millis, std::process::id(), seq);
        let dir = plan_new_dir(&root, main_exists, has_children, force_unique, &name);
        if !dir.exists() {
            return Some(dir);
        }
    }
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let name = new_dir_name(now_millis, std::process::id(), seq);
    Some(plan_new_dir(&root, true, true, true, &name))
}

/// Diretório da próxima conversa de chat quando ainda não há nenhuma aberta:
/// `main` na primeira vez, um nome único depois disso.
pub fn session_dir_for_new_chat() -> Option<PathBuf> {
    fresh_dir(false)
}

/// Diretório de uma conversa nova explícita ("Nova conversa"): sempre único,
/// nunca o `main` de outra conversa.
pub fn unique_session_dir() -> Option<PathBuf> {
    fresh_dir(true)
}

/// Índice da conversa de chat a reusar ao entrar no modo: a última ativa
/// quando ela ainda é de chat, senão a mais recente aberta. `flags` diz, por
/// conversa aberta, se ela é de chat.
pub fn preferred_index(flags: &[bool], last_active: usize) -> Option<usize> {
    if flags.get(last_active).copied().unwrap_or(false) {
        return Some(last_active);
    }
    flags.iter().rposition(|chat| *chat)
}

/// Separa as sessões descobertas entre as de projeto e as de chat, pela
/// mesma comparação por componentes usada no filtro do catálogo. A ordem de
/// cada lista é a da descoberta (mais recente primeiro).
pub fn split_sessions(
    infos: Vec<SessionInfo>,
    chat_root: &Path,
) -> (Vec<SessionInfo>, Vec<SessionInfo>) {
    let mut projects = Vec::new();
    let mut chats = Vec::new();
    for info in infos {
        if is_chat_cwd_in(chat_root, &info.cwd) {
            chats.push(info);
        } else {
            projects.push(info);
        }
    }
    (projects, chats)
}

/// Uma linha do histórico de conversas de chat, já no formato que a UI usa.
#[derive(Clone, Debug, PartialEq)]
pub struct ChatSessionEntry {
    pub title: String,
    pub path: PathBuf,
    pub cwd: PathBuf,
    /// A conversa mostrada é esta (arquivo igual ao de uma conversa aberta
    /// de chat) — a UI marca a linha em vez de fingir que é outra.
    pub active: bool,
}

/// As linhas do histórico: só sessões cujo cwd mora sob a raiz de chat.
/// Sessão de projeto com título igual não entra; `active_paths` são os
/// arquivos das conversas de chat atualmente abertas.
pub fn history_entries(
    infos: &[SessionInfo],
    chat_root: &Path,
    active_paths: &[PathBuf],
) -> Vec<ChatSessionEntry> {
    infos
        .iter()
        .filter(|info| is_chat_cwd_in(chat_root, &info.cwd))
        .map(|info| ChatSessionEntry {
            title: info.title.clone(),
            path: info.path.clone(),
            cwd: info.cwd.clone(),
            active: active_paths.iter().any(|path| path == &info.path),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(cwd: &str, title: &str) -> SessionInfo {
        SessionInfo {
            path: PathBuf::from(format!("{cwd}/session.jsonl")),
            cwd: PathBuf::from(cwd),
            title: title.into(),
            named: false,
            modified: std::time::UNIX_EPOCH,
            scan: Default::default(),
        }
    }

    #[test]
    fn chat_sessions_live_under_the_chat_root() {
        let root = Path::new("/home/dish/.local/share/dish/chat");
        assert!(is_chat_cwd_in(
            root,
            Path::new("/home/dish/.local/share/dish/chat/main")
        ));
        assert!(is_chat_cwd_in(
            root,
            Path::new("/home/dish/.local/share/dish/chat/main/sub")
        ));
        assert!(
            !is_chat_cwd_in(root, Path::new("/home/dish/.local/share/dish/chatty")),
            "a fronteira é de componente, não de texto"
        );
        assert!(!is_chat_cwd_in(root, Path::new("/tmp/x")));
    }

    #[test]
    fn child_names_must_be_single_safe_components() {
        assert!(is_valid_child_name("main"));
        assert!(is_valid_child_name("18f3a2-1234-2"));
        assert!(!is_valid_child_name(""));
        assert!(!is_valid_child_name("."));
        assert!(!is_valid_child_name(".."));
        assert!(!is_valid_child_name("a/b"));
        assert!(!is_valid_child_name("a\\b"));
        assert!(!is_valid_child_name("../fora"));
    }

    #[test]
    fn first_chat_keeps_legacy_main_and_later_ones_get_their_own_dir() {
        let root = Path::new("/dados/dish/chat");
        // Raiz intocada: a primeira conversa fica no legado.
        assert_eq!(
            plan_new_dir(root, false, false, false, "abc-1-0"),
            root.join("main")
        );
        // `main` já existe (legado ou primeira conversa): a próxima é única,
        // mesmo sem pedir unicidade explicitamente.
        assert_eq!(
            plan_new_dir(root, true, true, false, "abc-1-0"),
            root.join("abc-1-0")
        );
        // Só filhos únicos, sem main: continua único, nada de adotar o main.
        assert_eq!(
            plan_new_dir(root, false, true, false, "abc-1-0"),
            root.join("abc-1-0")
        );
        // "Nova conversa" é sempre única, até numa raiz vazia.
        assert_eq!(
            plan_new_dir(root, false, false, true, "abc-1-0"),
            root.join("abc-1-0")
        );
        // Nome inválido nunca vira caminho para fora da raiz.
        let escaped = plan_new_dir(root, true, true, true, "../fora");
        assert!(escaped.starts_with(root));
        assert_ne!(escaped, root.join("..").join("fora"));
    }

    #[test]
    fn generated_names_are_unique_per_sequence() {
        let names: Vec<String> = (0..4)
            .map(|seq| new_dir_name(1_700_000_000_000, 42, seq))
            .collect();
        let unique: std::collections::BTreeSet<_> = names.iter().collect();
        assert_eq!(unique.len(), names.len());
        assert!(names.iter().all(|name| is_valid_child_name(name)));
    }

    #[test]
    fn preferred_index_keeps_the_last_active_chat() {
        // [projeto, chat A, chat B]: o último ativo manda.
        assert_eq!(preferred_index(&[false, true, true], 1), Some(1));
        assert_eq!(preferred_index(&[false, true, true], 2), Some(2));
        // Último ativo não é chat (ou sumiu): vale o chat mais recente aberto.
        assert_eq!(preferred_index(&[false, true, true], 0), Some(2));
        assert_eq!(preferred_index(&[false, true], 9), Some(1));
        assert_eq!(preferred_index(&[false, false], 0), None);
        assert_eq!(preferred_index(&[], 0), None);
    }

    #[test]
    fn split_keeps_chat_sessions_out_of_the_project_catalog() {
        let root = Path::new("/dados/dish/chat");
        let (projects, chats) = split_sessions(
            vec![
                info("/dados/dish/chat/main", "legado"),
                info("/projeto", "Projeto"),
                info("/dados/dish/chat/abc-1-0", "nova"),
                info("/dados/dish/chatty", "quase chat"),
            ],
            root,
        );
        assert_eq!(
            projects
                .iter()
                .map(|i| i.title.as_str())
                .collect::<Vec<_>>(),
            ["Projeto", "quase chat"]
        );
        assert_eq!(
            chats.iter().map(|i| i.title.as_str()).collect::<Vec<_>>(),
            ["legado", "nova"]
        );
    }

    #[test]
    fn history_lists_only_sessions_under_the_chat_root_and_marks_the_open_one() {
        let root = Path::new("/dados/dish/chat");
        let infos = vec![
            info("/dados/dish/chat/main", "conversa de chat"),
            info("/projeto", "conversa de chat"),
            info("/dados/dish/chat/abc-1-0/sub", "outra de chat"),
            info("/dados/dish/chatty", "outra de chat"),
        ];
        let active = vec![PathBuf::from("/dados/dish/chat/main/session.jsonl")];
        let entries = history_entries(&infos, root, &active);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].title, "conversa de chat");
        assert!(entries[0].active, "a conversa aberta é marcada");
        assert!(!entries[1].active);
        assert_eq!(entries[1].cwd, Path::new("/dados/dish/chat/abc-1-0/sub"));
    }
}
