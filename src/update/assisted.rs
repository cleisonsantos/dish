//! Instalação assistida do `.deb` de atualização (#230).
//!
//! O Dish baixa o pacote do canal assinado, confere o `sha256` do manifesto e
//! só então pede autorização ao sistema. A senha nunca passa pelo Dish: quem
//! pergunta é o polkit (`pkexec`), e o comando é montado com argumentos fixos,
//! sem shell e sem interpolação de texto.
//!
//! Este módulo concentra o que pode ser testado sem executar `pkexec`: os
//! estados do fluxo, a validação do pacote, o caminho temporário determinístico
//! e a montagem do comando. A orquestração (baixar → verificar → pedir polkit →
//! instalar → oferecer reinício) fica no workspace.

use anyhow::{bail, ensure, Context, Result};
use sha2::{Digest, Sha256};
use std::{
    ffi::OsStr,
    fs::{File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Command, ExitStatus},
    time::Duration,
};

use url::Url;

use super::{Asset, Manifest, Version};

/// Teto do `.deb` aceito pelo canal. O manifesto é assinado, mas o limite
/// também protege contra um download inesperado consumir memória sem fim.
pub const MAX_DEB_BYTES: u64 = 256 * 1024 * 1024;
/// A caixa do polkit pode ficar aberta enquanto a pessoa digita a senha.
const ELEVATION_TIMEOUT: Duration = Duration::from_secs(10 * 60);
const ELEVATION_OUTPUT_LIMIT: usize = 4 * 1024 * 1024;
const QUERY_TIMEOUT: Duration = Duration::from_secs(5);
const QUERY_OUTPUT_LIMIT: usize = 1024;

/// Dados do `.deb` que o manifesto assinado publicou. Só o que foi verificado
/// pelo canal chega aqui; o nome do arquivo nunca vira caminho.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DebRelease {
    pub version: String,
    pub name: String,
    pub url: String,
    pub sha256: String,
    pub size: u64,
}

impl DebRelease {
    pub fn new(
        version: &str,
        name: &str,
        url: &str,
        sha256: &str,
        size: u64,
    ) -> Result<Self> {
        // `Version::parse` também protege o nome determinístico do temporário:
        // nada de `/`, `..` ou outros caracteres de caminho.
        Version::parse(version)?;
        ensure!(
            name.ends_with(".deb")
                && !name.contains('/')
                && !name.contains('\\')
                && !name.contains(".."),
            "invalid package name"
        );
        ensure!(
            sha256.len() == 64
                && sha256
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
            "invalid sha256"
        );
        ensure!(
            size > 0 && size <= MAX_DEB_BYTES,
            "invalid package size"
        );
        Url::parse(url)?;
        Ok(Self {
            version: version.into(),
            name: name.into(),
            url: url.into(),
            sha256: sha256.into(),
            size,
        })
    }

    /// `Ok(None)` quando o manifesto é válido mas não publica o `.deb`; a
    /// notificação então mantém o link geral da release.
    pub(super) fn from_manifest(manifest: &Manifest) -> Result<Option<Self>> {
        let Some(asset) = manifest
            .assets
            .iter()
            .find(|asset| asset.kind == "debian-amd64")
        else {
            return Ok(None);
        };
        Self::from_asset(&manifest.version, asset).map(Some)
    }

    fn from_asset(version: &str, asset: &Asset) -> Result<Self> {
        Self::new(
            version,
            &asset.name,
            &asset.url,
            &asset.sha256,
            asset.size,
        )
    }

    /// Nome determinístico no diretório temporário. A versão já foi validada.
    pub fn file_name(&self) -> String {
        format!("dish-update-{}.deb", self.version)
    }
}

/// Estados explícitos do fluxo assistido. Cada um vira uma sonda `update-*`
/// no `DISH_TEST_UI_LOG`, sem depender de pintura.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FlowState {
    Downloading,
    Verifying,
    AwaitingPolkit,
    Installing,
    Ready { version: String, confirmed: bool },
    Cancelled,
    Failed { message: String },
}

impl FlowState {
    pub fn key(&self) -> &'static str {
        match self {
            Self::Downloading => "downloading",
            Self::Verifying => "verifying",
            Self::AwaitingPolkit => "awaiting-polkit",
            Self::Installing => "installing",
            Self::Ready { .. } => "ready",
            Self::Cancelled => "cancelled",
            Self::Failed { .. } => "failed",
        }
    }

    pub fn terminal(&self) -> bool {
        matches!(self, Self::Ready { .. } | Self::Cancelled | Self::Failed { .. })
    }

    /// Texto curto para a notificação/toast. Falhas já trazem a explicação.
    pub fn message(&self) -> String {
        match self {
            Self::Downloading => "Baixando o pacote de atualização…".into(),
            Self::Verifying => "Conferindo o checksum do pacote baixado…".into(),
            Self::AwaitingPolkit => "Aguardando a autorização do sistema…".into(),
            Self::Installing => "Instalando o pacote…".into(),
            Self::Ready { version, .. } => format!(
                "Dish {version} instalado. Reinicie o Dish para usar a versão nova."
            ),
            Self::Cancelled => "Instalação cancelada. Nada foi instalado.".into(),
            Self::Failed { message } => message.clone(),
        }
    }
}

/// `.deb` já gravado no temporário. O `Drop` garante a limpeza em qualquer
/// caminho — falha de rede, checksum, cancelamento do polkit ou janela fechada.
pub struct StagedDeb {
    path: PathBuf,
}

impl StagedDeb {
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Confere tamanho e `sha256` do arquivo em disco. Recusa link simbólico:
    /// o arquivo foi criado por nós com `create_new`, então não deve ser um.
    pub fn verify(&self, release: &DebRelease) -> Result<()> {
        let metadata = std::fs::symlink_metadata(&self.path)
            .with_context(|| "não foi possível ler o pacote baixado")?;
        ensure!(
            metadata.file_type().is_file(),
            "o pacote baixado não é um arquivo regular"
        );
        ensure!(
            metadata.len() == release.size,
            "o tamanho do pacote baixado não confere"
        );
        ensure!(hash_file(&self.path)? == release.sha256, "checksum não confere");
        Ok(())
    }
}

impl Drop for StagedDeb {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

fn hash_file(path: &Path) -> Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        hasher.update(&buffer[..count]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

fn create_private(path: &Path) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

/// Grava os bytes já baixados no nome determinístico. Um arquivo antigo com o
/// mesmo nome é removido antes; `create_new` impede sobrescrever um link
/// simbólico criado por outro processo entre a remoção e a abertura.
pub fn write_staged(dir: &Path, bytes: &[u8], release: &DebRelease) -> Result<StagedDeb> {
    let path = dir.join(release.file_name());
    for attempt in 0..2 {
        match create_private(&path) {
            Ok(mut file) => {
                let staged = StagedDeb { path: path.clone() };
                if let Err(error) = file.write_all(bytes).and_then(|()| file.sync_all()) {
                    drop(staged);
                    return Err(error).context("não foi possível gravar o pacote baixado");
                }
                return Ok(staged);
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists && attempt == 0 => {
                // Nome determinístico: o resto de uma tentativa anterior não
                // pode impedir a nova. Só removemos um arquivo/symlink; uma
                // pasta com esse nome falha aqui e o fluxo para.
                if let Err(error) = std::fs::remove_file(&path) {
                    if error.kind() != std::io::ErrorKind::NotFound {
                        return Err(error).context("não foi possível limpar o pacote anterior");
                    }
                }
            }
            Err(error) => {
                let _ = std::fs::remove_file(&path);
                return Err(error).context("não foi possível criar o pacote temporário");
            }
        }
    }
    bail!("não foi possível preparar o pacote temporário")
}

/// Baixa o `.deb` do manifesto assinado e grava no temporário. O download usa
/// o mesmo validador de URL/redirect do canal de update. O checksum é conferido
/// depois, no estado `Verifying`, para que a falha apareça no fluxo.
pub fn download(release: &DebRelease) -> Result<StagedDeb> {
    #[cfg(not(target_os = "linux"))]
    {
        let _ = release;
        bail!("atualização assistida do .deb só existe no Linux");
    }
    #[cfg(target_os = "linux")]
    {
        // Mesmo override do canal, para os smokes locais; em produção fica
        // vazio e o `Http` só aceita os hosts HTTPS da release.
        let source = std::env::var("DISH_UPDATE_URL").ok();
        let http = super::Http::for_download(source.as_deref())?;
        download_from(&http, release, &std::env::temp_dir())
    }
}

/// Parte testável do download: usa o `Http` já validado e grava no diretório
/// indicado. O limite de leitura aceita exatamente `size` bytes e recusa um
/// byte a mais antes de alocar/gravar o pacote.
#[cfg(target_os = "linux")]
pub(super) fn download_from(
    http: &super::Http,
    release: &DebRelease,
    dir: &Path,
) -> Result<StagedDeb> {
    let response = http.get(&release.url, release.size.saturating_add(1), None)?;
    ensure!(
        response.bytes.len() as u64 == release.size,
        "tamanho do download não confere"
    );
    write_staged(dir, &response.bytes, release)
}

/// `pkexec` e `apt-get` resolvidos em caminhos absolutos. Não há shell no meio.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Elevation {
    pub pkexec: PathBuf,
    pub apt_get: PathBuf,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ElevationError {
    Headless,
    Pkexec,
    Apt,
}

impl ElevationError {
    pub fn message(self) -> &'static str {
        match self {
            Self::Headless => {
                "Sessão sem interface gráfica: a caixa de autorização do polkit não está disponível. Baixe o .deb manualmente."
            }
            Self::Pkexec => {
                "O pkexec/polkit não está disponível, então não é possível pedir autorização. Baixe o .deb manualmente."
            }
            Self::Apt => "O apt-get não foi encontrado; instale o .deb manualmente.",
        }
    }
}

/// Uma sessão sem `DISPLAY`/`WAYLAND_DISPLAY` não tem onde mostrar a caixa do
/// polkit. Falhar aqui mantém o comportamento de hoje: link manual, nada é
/// executado nem instalado.
pub fn graphical_session(display: Option<&OsStr>, wayland: Option<&OsStr>) -> bool {
    [display, wayland]
        .into_iter()
        .flatten()
        .any(|value| !value.is_empty())
}

/// Versão pura de `elevation`, testável sem tocar no `PATH` do processo.
pub fn elevation_from(
    pkexec: Option<PathBuf>,
    apt_get: Option<PathBuf>,
    graphical: bool,
) -> std::result::Result<Elevation, ElevationError> {
    if !graphical {
        return Err(ElevationError::Headless);
    }
    let Some(pkexec) = pkexec else {
        return Err(ElevationError::Pkexec);
    };
    let Some(apt_get) = apt_get else {
        return Err(ElevationError::Apt);
    };
    Ok(Elevation { pkexec, apt_get })
}

pub fn elevation() -> std::result::Result<Elevation, ElevationError> {
    elevation_from(
        pkexec_program(),
        apt_program(),
        graphical_session(
            std::env::var_os("DISPLAY").as_deref(),
            std::env::var_os("WAYLAND_DISPLAY").as_deref(),
        ),
    )
}

/// Programas elevados nunca são resolvidos pelo `PATH`: um diretório do
/// usuário não pode decidir qual binário o polkit vai executar como root.
fn trusted(candidates: &[&str]) -> Option<PathBuf> {
    candidates
        .iter()
        .map(Path::new)
        .find(|path| executable(path))
        .map(Path::to_path_buf)
}

/// Override só para os smokes: exige `DISH_TEST_UI_LOG`, que já marca uma
/// execução sintética. Uma sessão normal ignora estas variáveis.
fn test_program(name: &str) -> Option<PathBuf> {
    std::env::var_os("DISH_TEST_UI_LOG")?;
    let path = PathBuf::from(std::env::var_os(name)?);
    executable(&path).then_some(path)
}

fn pkexec_program() -> Option<PathBuf> {
    test_program("DISH_TEST_PKEXEC")
        .or_else(|| trusted(&["/usr/bin/pkexec", "/bin/pkexec"]))
}

fn apt_program() -> Option<PathBuf> {
    test_program("DISH_TEST_APT_GET").or_else(|| {
        trusted(&["/usr/bin/apt-get", "/bin/apt-get", "/usr/bin/apt"])
    })
}

fn dpkg_query_program() -> Option<PathBuf> {
    test_program("DISH_TEST_DPKG_QUERY")
        .or_else(|| trusted(&["/usr/bin/dpkg-query", "/bin/dpkg-query"]))
}

fn executable(path: &Path) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Comando de instalação: `pkexec <apt-get> install -y -q <caminho absoluto>`.
/// Cada valor é um argumento separado; nunca há `sh -c` nem concatenação.
pub fn install_command(elevation: &Elevation, deb: &Path) -> Command {
    let mut command = Command::new(&elevation.pkexec);
    command
        .arg(&elevation.apt_get)
        .arg("install")
        .arg("-y")
        .arg("-q")
        .arg(deb);
    crate::platform::hide_console(&mut command);
    command
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstallOutcome {
    Installed,
    Cancelled,
    /// `pkexec` não conseguiu abrir a autorização (sem agente, por exemplo).
    AuthorizationUnavailable,
    Failed,
}

/// Códigos documentados do `pkexec`/polkit: 126 = diálogo dispensado ou
/// autorização não obtida; 127 = não autorizado/erro de autenticação.
pub fn classify_status(status: ExitStatus) -> InstallOutcome {
    if status.success() {
        InstallOutcome::Installed
    } else {
        match status.code() {
            Some(126) => InstallOutcome::Cancelled,
            Some(127) => InstallOutcome::AuthorizationUnavailable,
            _ => InstallOutcome::Failed,
        }
    }
}

pub fn run_install(elevation: &Elevation, staged: &StagedDeb) -> InstallOutcome {
    let command = install_command(elevation, staged.path());
    match crate::process::run(
        command,
        ELEVATION_TIMEOUT,
        ELEVATION_OUTPUT_LIMIT,
        None,
        None,
    ) {
        Ok(output) => classify_status(output.status),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            InstallOutcome::AuthorizationUnavailable
        }
        Err(_) => InstallOutcome::Failed,
    }
}

/// Versão instalada segundo o dpkg. Serve só para confirmar o resultado do
/// fluxo; sem `dpkg-query` a instalação ainda é considerada concluída, mas não
/// confirmada.
pub fn installed_version() -> Option<String> {
    let program = dpkg_query_program()?;
    let mut command = Command::new(program);
    command.args(["-W", "-f=${Version}", "dish-pi"]);
    let output = crate::process::run(
        command,
        QUERY_TIMEOUT,
        QUERY_OUTPUT_LIMIT,
        None,
        None,
    )
    .ok()?;
    if !output.status.success() {
        return None;
    }
    let version = String::from_utf8(output.stdout).ok()?.trim().to_owned();
    (!version.is_empty()).then_some(version)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release() -> DebRelease {
        DebRelease::new(
            "0.1.0-alpha.6",
            "dish-pi_0.1.0-alpha.6_amd64.deb",
            "https://github.com/cleisonsantos/dish/releases/download/v0.1.0-alpha.6/dish-pi_0.1.0-alpha.6_amd64.deb",
            &"a".repeat(64),
            123,
        )
        .unwrap()
    }

    fn root(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "dish-assisted-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn release_rejects_path_traversal_bad_hash_and_oversize() {
        for (version, name, url, hash, size) in [
            (
                "../../etc/passwd",
                "dish-pi_0.1.0_amd64.deb",
                "https://github.com/a.deb",
                "a".repeat(64),
                123,
            ),
            (
                "0.1.0",
                "../dish.deb",
                "https://github.com/a.deb",
                "a".repeat(64),
                123,
            ),
            (
                "0.1.0",
                "dish.deb",
                "not a url",
                "a".repeat(64),
                123,
            ),
            (
                "0.1.0",
                "dish.deb",
                "https://github.com/a.deb",
                "A".repeat(64),
                123,
            ),
            (
                "0.1.0",
                "dish.deb",
                "https://github.com/a.deb",
                "a".repeat(63),
                123,
            ),
            (
                "0.1.0",
                "dish.deb",
                "https://github.com/a.deb",
                "a".repeat(64),
                0,
            ),
            (
                "0.1.0",
                "dish.deb",
                "https://github.com/a.deb",
                "a".repeat(64),
                MAX_DEB_BYTES + 1,
            ),
        ] {
            assert!(
                DebRelease::new(version, name, url, &hash, size).is_err(),
                "version={version} name={name} size={size}"
            );
        }
        assert_eq!(release().file_name(), "dish-update-0.1.0-alpha.6.deb");
    }

    #[test]
    fn staged_file_is_deterministic_private_and_removed_on_drop() {
        let dir = root("stage");
        let bytes = b"fake deb";
        let release = DebRelease::new(
            "0.1.0-alpha.6",
            "dish-pi_0.1.0-alpha.6_amd64.deb",
            "https://github.com/a.deb",
            &format!("{:x}", Sha256::digest(bytes)),
            bytes.len() as u64,
        )
        .unwrap();
        let path = dir.join(release.file_name());
        {
            let staged = write_staged(&dir, bytes, &release).unwrap();
            assert_eq!(staged.path(), path.as_path());
            assert_eq!(std::fs::read(&path).unwrap(), bytes);
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                assert_eq!(
                    std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                    0o600
                );
            }
            assert!(staged.verify(&release).is_ok());
        }
        assert!(!path.exists(), "temporary deb must be removed on drop");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn checksum_and_size_verification_fail_closed() {
        let dir = root("verify");
        let bytes = b"payload";
        let release = DebRelease::new(
            "0.1.0",
            "dish-pi_0.1.0_amd64.deb",
            "https://github.com/a.deb",
            &format!("{:x}", Sha256::digest(bytes)),
            bytes.len() as u64,
        )
        .unwrap();
        let staged = write_staged(&dir, bytes, &release).unwrap();
        staged.verify(&release).unwrap();

        let mut wrong = release.clone();
        wrong.sha256 = "b".repeat(64);
        assert!(staged.verify(&wrong).is_err(), "tampered hash");

        let mut short = release.clone();
        short.size += 1;
        assert!(staged.verify(&short).is_err(), "tampered size");

        drop(staged);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn stale_temp_file_does_not_block_a_new_download() {
        let dir = root("stale");
        let release = release();
        let path = dir.join(release.file_name());
        std::fs::write(&path, b"old").unwrap();
        let staged = write_staged(&dir, b"new", &release).unwrap();
        assert_eq!(std::fs::read(staged.path()).unwrap(), b"new");
        drop(staged);
        assert!(!path.exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn install_command_is_argument_only_and_absolute() {
        let elevation = Elevation {
            pkexec: PathBuf::from("/usr/bin/pkexec"),
            apt_get: PathBuf::from("/usr/bin/apt-get"),
        };
        let deb = Path::new("/tmp/dish-update-0.1.0-alpha.6.deb");
        let command = install_command(&elevation, deb);
        assert_eq!(command.get_program(), OsStr::new("/usr/bin/pkexec"));
        let args: Vec<_> = command.get_args().collect();
        assert_eq!(
            args,
            [
                OsStr::new("/usr/bin/apt-get"),
                OsStr::new("install"),
                OsStr::new("-y"),
                OsStr::new("-q"),
                deb.as_os_str(),
            ]
        );
        // Nenhum argumento pede shell nem contém o caminho concatenado.
        assert!(!args.iter().any(|arg| *arg == OsStr::new("sh")));
        assert!(!args.iter().any(|arg| *arg == OsStr::new("-c")));
        assert!(!args
            .iter()
            .any(|arg| arg.to_string_lossy().contains("install -y")));
    }

    #[test]
    fn polkit_exit_codes_and_missing_programs_fail_closed() {
        #[cfg(unix)]
        {
            use std::os::unix::process::ExitStatusExt;
            for (status, expected) in [
                (ExitStatus::from_raw(0), InstallOutcome::Installed),
                (ExitStatus::from_raw(126 << 8), InstallOutcome::Cancelled),
                (
                    ExitStatus::from_raw(127 << 8),
                    InstallOutcome::AuthorizationUnavailable,
                ),
                (ExitStatus::from_raw(1 << 8), InstallOutcome::Failed),
                (ExitStatus::from_raw(9), InstallOutcome::Failed),
            ] {
                assert_eq!(classify_status(status), expected);
            }
        }
        assert_eq!(
            elevation_from(None, Some(PathBuf::from("/usr/bin/apt-get")), true),
            Err(ElevationError::Pkexec)
        );
        assert_eq!(
            elevation_from(
                Some(PathBuf::from("/usr/bin/pkexec")),
                Some(PathBuf::from("/usr/bin/apt-get")),
                false
            ),
            Err(ElevationError::Headless)
        );
        assert_eq!(
            elevation_from(Some(PathBuf::from("/usr/bin/pkexec")), None, true),
            Err(ElevationError::Apt)
        );
        assert!(!graphical_session(None, Some(OsStr::new(""))));
        assert!(graphical_session(Some(OsStr::new(":0")), None));
        assert!(graphical_session(None, Some(OsStr::new("wayland-0"))));
    }

    #[test]
    fn flow_states_are_terminal_only_at_the_end_and_keep_probe_ids() {
        let flow = [
            FlowState::Downloading,
            FlowState::Verifying,
            FlowState::AwaitingPolkit,
            FlowState::Installing,
            FlowState::Ready {
                version: "0.1.0-alpha.6".into(),
                confirmed: true,
            },
            FlowState::Cancelled,
            FlowState::Failed {
                message: "falhou".into(),
            },
        ];
        let keys: Vec<_> = flow.iter().map(FlowState::key).collect();
        assert_eq!(
            keys,
            [
                "downloading",
                "verifying",
                "awaiting-polkit",
                "installing",
                "ready",
                "cancelled",
                "failed"
            ]
        );
        assert!(!flow[0].terminal() && !flow[1].terminal() && !flow[2].terminal());
        assert!(!flow[3].terminal());
        assert!(flow[4].terminal() && flow[5].terminal() && flow[6].terminal());
        assert!(flow[4]
            .message()
            .contains("Reinicie o Dish"));
        assert_eq!(flow[5].message(), "Instalação cancelada. Nada foi instalado.");
    }
}
