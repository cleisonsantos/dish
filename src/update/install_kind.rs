//! Como o Dish foi instalado, para decidir se ele pode se atualizar.
//!
//! A classificação é pura: `classify` só olha para os caminhos recebidos e não
//! lê variáveis de ambiente. Quem monta `Detect` a partir do processo atual é
//! `current` — usado pelo deep-link da notificação de atualização (#229);
//! trocar o binário pelo próprio Dish segue sendo a etapa posterior do
//! auto-update (#138).

use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Os {
    Linux,
    Windows,
    Other,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Detect {
    pub os: Os,
    /// Valor de `$APPIMAGE`, quando existir. A AppImage é o próprio executável.
    pub appimage: Option<PathBuf>,
    pub exe: PathBuf,
    pub home: PathBuf,
    pub local_app_data: Option<PathBuf>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstallKind {
    /// Executada a partir de uma AppImage; o arquivo pode ser substituído.
    AppImage,
    /// Instalação solta do usuário (`~/.local/bin` ou uma pasta qualquer no Windows).
    Portable,
    /// Instalada pelo gerenciador de pacotes; atualizada por ele, não pelo Dish.
    SystemPackage,
    /// Instalador NSIS por usuário em `%LOCALAPPDATA%\Programs\Dish`.
    WindowsSetup,
    Unknown,
}

/// Formato do pacote que instalou o Dish, quando a instalação veio de um
/// gerenciador do sistema (`InstallKind::SystemPackage`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PackageFormat {
    /// `.deb` (dpkg/apt). É a instalação dominante e o padrão quando a posse
    /// do executável fica ambígua (#229).
    #[default]
    Deb,
    /// `.rpm` (rpm/dnf/zypper).
    Rpm,
}

fn non_empty(path: Option<&Path>) -> bool {
    path.is_some_and(|path| !path.as_os_str().is_empty())
}

fn under(path: &Path, root: &Path) -> bool {
    path.starts_with(root)
}

/// Compara caminhos do Windows no teste mesmo quando o host é Linux: ali a
/// `Path` não trata `\\` como separador nem ignora maiúsculas.
fn under_windows(path: &Path, root: &Path) -> bool {
    fn normalize(path: &Path) -> String {
        path.to_string_lossy()
            .replace('\\', "/")
            .to_ascii_lowercase()
    }
    let path = normalize(path);
    let root = normalize(root);
    let root = root.trim_end_matches('/');
    path.as_str() == root
        || path
            .strip_prefix(root)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// Classifica a instalação na ordem documentada pela issue #138.
pub fn classify(d: &Detect) -> InstallKind {
    if non_empty(d.appimage.as_deref()) {
        return InstallKind::AppImage;
    }

    match d.os {
        Os::Windows => match &d.local_app_data {
            Some(root) if under_windows(&d.exe, &root.join("Programs").join("Dish")) => {
                InstallKind::WindowsSetup
            }
            _ => InstallKind::Portable,
        },
        Os::Linux => {
            if under(&d.exe, &d.home.join(".local").join("bin")) {
                InstallKind::Portable
            } else if [
                Path::new("/usr/bin"),
                Path::new("/usr/local/bin"),
                Path::new("/opt"),
            ]
            .iter()
            .any(|root| under(&d.exe, root))
            {
                InstallKind::SystemPackage
            } else {
                InstallKind::Unknown
            }
        }
        Os::Other => InstallKind::Unknown,
    }
}

/// Só instalações que o próprio Dish controla podem trocar o binário.
pub fn can_self_update(kind: InstallKind) -> bool {
    matches!(
        kind,
        InstallKind::AppImage | InstallKind::Portable | InstallKind::WindowsSetup
    )
}

/// Dono do executável segundo as consultas de posse: quem é dono decide; sem
/// dono claro não há formato e o deep-link assume `.deb` (#229).
fn package_format_from_ownership(dpkg: bool, rpm: bool) -> Option<PackageFormat> {
    match (dpkg, rpm) {
        (true, _) => Some(PackageFormat::Deb),
        (false, true) => Some(PackageFormat::Rpm),
        (false, false) => None,
    }
}

/// Pergunta ao gerenciador se ele é dono do executável. `dpkg -S` e `rpm -qf`
/// são consultas de banco local, sem travas; o prazo vem de `crate::process`.
fn manager_owns(manager: &str, flag: &str, exe: &Path) -> bool {
    let mut command = std::process::Command::new(manager);
    command.arg(flag).arg(exe);
    crate::process::run(command, Duration::from_secs(5), 1024, None, None)
        .is_ok_and(|output| output.status.success())
}

/// Detecta a instalação a partir do processo atual: classifica os caminhos e,
/// para pacote de sistema no Linux, pergunta a `dpkg`/`rpm` quem é dono do
/// executável. As consultas executam processos com prazo: rode fora da thread
/// de UI (o check de atualização já roda em segundo plano).
pub fn current() -> (InstallKind, PackageFormat) {
    let os = if cfg!(target_os = "linux") {
        Os::Linux
    } else if cfg!(target_os = "windows") {
        Os::Windows
    } else {
        Os::Other
    };
    // Sem caminho de executável a classificação degrada para `Unknown` e a
    // notificação fica no link geral da release.
    let exe = std::env::current_exe().unwrap_or_default();
    let kind = classify(&Detect {
        os,
        appimage: std::env::var_os("APPIMAGE")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from),
        exe: exe.clone(),
        home: std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from)
            .unwrap_or_default(),
        local_app_data: std::env::var_os("LOCALAPPDATA").map(PathBuf::from),
    });
    let format = if kind == InstallKind::SystemPackage && os == Os::Linux {
        package_format_from_ownership(
            manager_owns("dpkg", "-S", &exe),
            manager_owns("rpm", "-qf", &exe),
        )
        .unwrap_or_default()
    } else {
        PackageFormat::default()
    };
    (kind, format)
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOME: &str = "/home/dish";
    const LOCAL_APP_DATA: &str = "C:/Users/dish/AppData/Local";

    fn detect(os: Os, exe: &str) -> Detect {
        Detect {
            os,
            appimage: None,
            exe: PathBuf::from(exe),
            home: PathBuf::from(HOME),
            local_app_data: Some(PathBuf::from(LOCAL_APP_DATA)),
        }
    }

    #[test]
    fn classify_covers_the_five_install_kinds() {
        let mut appimage = detect(Os::Linux, "/usr/bin/dish-pi");
        appimage.appimage = Some(PathBuf::from("/tmp/Dish.AppImage"));

        let mut empty_appimage = detect(Os::Linux, "/home/dish/.local/bin/dish");
        empty_appimage.appimage = Some(PathBuf::new());

        let cases = [
            (
                "AppImage vence o executável do sistema",
                appimage,
                InstallKind::AppImage,
            ),
            (
                "AppImage vence o instalador do Windows",
                {
                    let mut detection = detect(
                        Os::Windows,
                        "C:/Users/dish/AppData/Local/Programs/Dish/dish.exe",
                    );
                    detection.appimage = Some(PathBuf::from("D:/Dish.AppImage"));
                    detection
                },
                InstallKind::AppImage,
            ),
            (
                "APPIMAGE vazio não vence",
                empty_appimage,
                InstallKind::Portable,
            ),
            (
                "Linux solto em ~/.local/bin",
                detect(Os::Linux, "/home/dish/.local/bin/dish"),
                InstallKind::Portable,
            ),
            (
                "deb/rpm em /usr/bin",
                detect(Os::Linux, "/usr/bin/dish-pi"),
                InstallKind::SystemPackage,
            ),
            (
                "instalação local em /usr/local/bin",
                detect(Os::Linux, "/usr/local/bin/dish"),
                InstallKind::SystemPackage,
            ),
            (
                "instalação em /opt",
                detect(Os::Linux, "/opt/dish/dish"),
                InstallKind::SystemPackage,
            ),
            (
                "instalador por usuário no Windows",
                detect(
                    Os::Windows,
                    "C:/Users/dish/AppData/Local/Programs/Dish/dish.exe",
                ),
                InstallKind::WindowsSetup,
            ),
            (
                "instalador no Windows com separador \\",
                detect(
                    Os::Windows,
                    r"C:\Users\dish\AppData\Local\Programs\Dish\dish.exe",
                ),
                InstallKind::WindowsSetup,
            ),
            (
                "Windows fora de Programs/Dish",
                detect(Os::Windows, "C:/Users/dish/Downloads/dish.exe"),
                InstallKind::Portable,
            ),
            (
                "Linux em caminho desconhecido",
                detect(Os::Linux, "/tmp/dish"),
                InstallKind::Unknown,
            ),
            (
                "outro sistema",
                detect(Os::Other, "/usr/bin/dish-pi"),
                InstallKind::Unknown,
            ),
        ];

        for (case, detection, expected) in cases {
            assert_eq!(classify(&detection), expected, "{case}");
        }
    }

    #[test]
    fn only_owned_installs_can_self_update() {
        for (kind, expected) in [
            (InstallKind::AppImage, true),
            (InstallKind::Portable, true),
            (InstallKind::WindowsSetup, true),
            (InstallKind::SystemPackage, false),
            (InstallKind::Unknown, false),
        ] {
            assert_eq!(can_self_update(kind), expected, "{kind:?}");
        }
    }

    #[test]
    fn package_format_ownership_decides_and_ties_default_to_deb() {
        assert_eq!(PackageFormat::default(), PackageFormat::Deb);
        for (dpkg, rpm, expected) in [
            (true, false, Some(PackageFormat::Deb)),
            (false, true, Some(PackageFormat::Rpm)),
            (true, true, Some(PackageFormat::Deb)),
            (false, false, None),
        ] {
            assert_eq!(
                package_format_from_ownership(dpkg, rpm),
                expected,
                "dpkg={dpkg} rpm={rpm}"
            );
        }
    }
}
