//! Skills do agente embutidas: cópia conservadora para o Pi, sem
//! sobrescrever nem apagar nada que o Dish não tenha criado.

use anyhow::{bail, Context};
use std::{
    fs,
    path::{Path, PathBuf},
};

pub type Error = anyhow::Error;

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Changed,
    Unchanged,
}

/// Marcador de posse no frontmatter (`metadata.dish-managed`). É a
/// única coisa que distingue uma skill do Dish de uma skill alheia
/// de mesmo nome.
const MARKER: &str = "dish-managed: \"176\"";

const SKILLS: &[(&str, &str)] = &[
    (
        "dish-settings",
        include_str!("../assets/agent-skills/dish-settings/SKILL.md"),
    ),
    (
        "dish-sessions",
        include_str!("../assets/agent-skills/dish-sessions/SKILL.md"),
    ),
    (
        "dish-diagnose",
        include_str!("../assets/agent-skills/dish-diagnose/SKILL.md"),
    ),
];

fn skill_file(skills_root: &Path, name: &str) -> PathBuf {
    skills_root.join(name).join("SKILL.md")
}

/// Um arquivo é gerenciado pelo Dish se o conteúdo (UTF-8) contém a
/// linha marcadora do frontmatter, ignorando espaços nas bordas.
fn is_managed(bytes: &[u8]) -> bool {
    std::str::from_utf8(bytes)
        .map(|text| text.lines().any(|line| line.trim() == MARKER))
        .unwrap_or(false)
}

fn read_existing(path: &Path) -> Result<Option<Vec<u8>>, Error> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => bail!("Não foi possível ler {}.", path.display()),
    }
}

pub fn install(skills_root: &Path) -> Result<Outcome, Error> {
    if skills_root.exists() && !skills_root.is_dir() {
        bail!(
            "O caminho {} existe e não é um diretório.",
            skills_root.display()
        );
    }
    // Pré-validação de tudo antes de escrever qualquer coisa: uma
    // skill alheia (ou um diretório de skill que é arquivo) barra a
    // instalação inteira, sem tocar disco.
    let mut existing: Vec<Option<Vec<u8>>> = Vec::with_capacity(SKILLS.len());
    for (name, _) in SKILLS {
        let dir = skills_root.join(name);
        if let Ok(metadata) = fs::symlink_metadata(&dir) {
            if metadata.file_type().is_symlink() || !metadata.is_dir() {
                bail!(
                    "A skill {} já existe em {} e não foi instalada pelo Dish.",
                    name,
                    dir.display()
                );
            }
        }
        let path = skill_file(skills_root, name);
        let bytes = read_existing(&path)?;
        if let Some(bytes) = &bytes {
            if !is_managed(bytes) {
                bail!(
                    "A skill {} já existe em {} e não foi instalada pelo Dish.",
                    name,
                    path.display()
                );
            }
        }
        existing.push(bytes);
    }
    if SKILLS
        .iter()
        .zip(&existing)
        .all(|((_, embedded), current)| {
            current
                .as_deref()
                .map(|bytes| bytes == embedded.as_bytes())
                .unwrap_or(false)
        })
    {
        return Ok(Outcome::Unchanged);
    }
    for ((name, embedded), current) in SKILLS.iter().zip(&existing) {
        if current
            .as_deref()
            .map(|bytes| bytes == embedded.as_bytes())
            .unwrap_or(false)
        {
            continue;
        }
        let path = skill_file(skills_root, name);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("Não foi possível criar {}.", parent.display()))?;
        }
        crate::fs_security::write_atomic(&path, embedded.as_bytes())
            .with_context(|| format!("Não foi possível gravar {}.", path.display()))?;
    }
    Ok(Outcome::Changed)
}

pub fn uninstall(skills_root: &Path) -> Result<Outcome, Error> {
    let mut changed = false;
    for (name, _) in SKILLS {
        let path = skill_file(skills_root, name);
        let Some(bytes) = read_existing(&path)? else {
            continue;
        };
        if !is_managed(&bytes) {
            continue;
        }
        fs::remove_file(&path)
            .with_context(|| format!("Não foi possível remover {}.", path.display()))?;
        changed = true;
        // Só remove o diretório se ele ficou vazio — arquivo extra
        // dentro da skill fica intacto, e o skills_root nunca é
        // tocado. Qualquer erro aqui (vazio ou não) é aceitável:
        // o que importa é o SKILL.md gerenciado já ter saído.
        if let Some(dir) = path.parent() {
            let _ = fs::remove_dir(dir);
        }
    }
    Ok(if changed {
        Outcome::Changed
    } else {
        Outcome::Unchanged
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_root(name: &str) -> PathBuf {
        let root =
            std::env::temp_dir().join(format!("dish-agent-skills-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        root
    }

    fn stamp(path: &Path) -> (Vec<u8>, std::time::SystemTime) {
        (
            fs::read(path).unwrap(),
            fs::metadata(path).unwrap().modified().unwrap(),
        )
    }

    #[test]
    fn install_creates_three_skills_and_is_byte_idempotent() {
        let root = test_root("install");
        assert_eq!(install(&root).unwrap(), Outcome::Changed);
        let mut before = Vec::new();
        for (name, embedded) in SKILLS {
            let path = skill_file(&root, name);
            assert_eq!(fs::read(&path).unwrap(), embedded.as_bytes());
            assert!(!embedded.is_empty());
            before.push(stamp(&path));
        }
        assert_eq!(install(&root).unwrap(), Outcome::Unchanged);
        for ((name, _), expected) in SKILLS.iter().zip(&before) {
            assert_eq!(&stamp(&skill_file(&root, name)), expected);
        }
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn install_rewrites_managed_but_divergent_skill() {
        let root = test_root("divergent");
        assert_eq!(install(&root).unwrap(), Outcome::Changed);
        // Arquivo gerenciado (marcador presente) mas divergente do
        // embutido: install normaliza de volta ao conteúdo embutido.
        let (name, embedded) = SKILLS[1];
        let path = skill_file(&root, name);
        let mut edited = embedded.to_owned();
        edited.push_str("\ntexto editado à mão\n");
        fs::write(&path, &edited).unwrap();
        assert_eq!(install(&root).unwrap(), Outcome::Changed);
        assert_eq!(fs::read(&path).unwrap(), embedded.as_bytes());
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn foreign_skill_blocks_install_and_survives_uninstall() {
        let root = test_root("foreign");
        let foreign = b"---\nname: dish-sessions\ndescription: skill alheia\n---\nconteudo\n";
        let foreign_path = skill_file(&root, "dish-sessions");
        fs::create_dir_all(foreign_path.parent().unwrap()).unwrap();
        fs::write(&foreign_path, foreign).unwrap();

        let error = install(&root).unwrap_err();
        assert!(error.to_string().contains("dish-sessions"), "{error}");
        assert_eq!(fs::read(&foreign_path).unwrap(), foreign);
        for name in ["dish-settings", "dish-diagnose"] {
            assert!(
                !skill_file(&root, name).exists(),
                "{name} não devia existir"
            );
        }

        assert_eq!(uninstall(&root).unwrap(), Outcome::Unchanged);
        assert_eq!(fs::read(&foreign_path).unwrap(), foreign);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn uninstall_removes_only_managed_and_keeps_extras() {
        let root = test_root("uninstall");
        assert_eq!(install(&root).unwrap(), Outcome::Changed);
        // Arquivo extra dentro de skill gerenciada: o SKILL.md sai,
        // o diretório e o extra ficam.
        let extra = root.join("dish-settings").join("nota.txt");
        fs::write(&extra, b"nota\n").unwrap();
        // Skill alheia ao lado: intacta.
        let foreign_path = skill_file(&root, "outra-skill");
        fs::create_dir_all(foreign_path.parent().unwrap()).unwrap();
        fs::write(&foreign_path, b"sem marcador\n").unwrap();

        assert_eq!(uninstall(&root).unwrap(), Outcome::Changed);
        for (name, _) in SKILLS {
            assert!(!skill_file(&root, name).exists(), "{name} devia ter saído");
        }
        assert_eq!(fs::read(&extra).unwrap(), b"nota\n");
        assert_eq!(fs::read(&foreign_path).unwrap(), b"sem marcador\n");
        assert!(!root.join("dish-sessions").exists());
        assert_eq!(uninstall(&root).unwrap(), Outcome::Unchanged);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn install_rejects_skills_root_that_is_a_file() {
        let root = test_root("rootfile");
        let file = root.join("skills");
        fs::write(&file, b"x\n").unwrap();
        assert!(install(&file).is_err());
        fs::remove_dir_all(&root).unwrap();
    }

    fn valid_skill_name(name: &str) -> bool {
        !name.is_empty()
            && name.len() <= 64
            && !name.contains("--")
            && name.split('-').all(|part| {
                !part.is_empty()
                    && part
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
            })
    }

    #[test]
    fn embedded_skills_are_valid_and_document_their_tools() {
        let tools: &[(&str, &[&str])] = &[
            (
                "dish-settings",
                &[
                    "dish_settings_sections",
                    "dish_open_settings",
                    "dish_preferences",
                    "dish_preferences_set",
                ],
            ),
            (
                "dish-sessions",
                &[
                    "dish_sessions",
                    "dish_session_new",
                    "dish_sessions_create",
                    "dish_session_trash",
                ],
            ),
            (
                "dish-diagnose",
                &["dish_status", "dish_providers", "dish_preferences"],
            ),
        ];
        assert_eq!(SKILLS.len(), tools.len());
        for ((name, embedded), (expected_name, expected_tools)) in SKILLS.iter().zip(tools.iter()) {
            assert_eq!(name, expected_name);
            assert!(valid_skill_name(name), "{name}");
            assert!(embedded.starts_with("---\n"), "{name}");
            assert!(embedded.contains(MARKER), "{name}");
            let named = embedded
                .lines()
                .find_map(|line| line.trim().strip_prefix("name:"))
                .map(str::trim);
            assert_eq!(named, Some(*name), "{name}");
            let description = embedded
                .lines()
                .find_map(|line| line.trim().strip_prefix("description:"))
                .map(str::trim)
                .unwrap_or("");
            assert!(!description.is_empty(), "{name}");
            assert!(description.len() <= 1024, "{name}: {}", description.len());
            for tool in *expected_tools {
                assert!(embedded.contains(tool), "{name} não cita {tool}");
            }
        }
    }
}
