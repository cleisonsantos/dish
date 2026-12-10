//! Conversa sem projeto: o modo chat do Dish mora em um diretório próprio.
//!
//! Pi continua sendo o cérebro; o diretório só define o "projeto" (vazio) da
//! sessão. As sessões de chat são filtradas da navegação de projetos.

use std::path::{Path, PathBuf};

/// `$XDG_DATA_HOME/dish/chat` (via `crate::installation::data_dir()`).
pub fn root() -> Option<PathBuf> {
    crate::installation::data_dir().map(|dir| dir.join("chat"))
}

/// `root()/main`: o cwd do processo Pi no modo chat.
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

#[cfg(test)]
mod tests {
    use super::*;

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
}
