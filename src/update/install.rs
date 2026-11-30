//! Self-update dos arquivos que o Dish controla: portátil (#210) e AppImage
//! (#231).
//!
//! O manifesto assinado já foi verificado em [`super::Check`] antes de este
//! módulo receber [`super::PortableRelease`]. Aqui o trabalho é aplicar a
//! atualização com um único escritor e sem abrir o binário em uso para escrita.
//!
//! No caminho portátil, a instalação precisa ser exatamente
//! `~/.local/bin/dish`:
//!
//! 1. comparar versões e conferir as condições da instalação;
//! 2. pegar o lock de atualização;
//! 3. baixar para o cache com limite e `sha256` calculado no stream;
//! 4. extrair num diretório privado, recusando caminho perigoso e symlink;
//! 5. conferir `BUILD.json` (versão, alvo e glibc);
//! 6. executar o `install.sh --update` do arquivo já verificado, que faz
//!    temporário + `rename` e mantém `dish.old`.
//!
//! Na AppImage, o arquivo baixado é o payload inteiro: não há extração nem
//! `BUILD.json`; o temporário fica no mesmo diretório de `$APPIMAGE` e o
//! `rename` atômico troca o arquivo antigo só depois do `sha256` conferido.
//!
//! A assinatura do manifesto é verificada antes do JSON em
//! [`super::Manifest::verify_parse`]; aquele passo aparece em [`Step`] só para
//! a ordem ficar observável no progresso e nos testes.

use flate2::read::GzDecoder;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Component, Path, PathBuf},
    process::Command,
    time::Duration,
};

use super::{PortableRelease, Version};

/// Teto do arquivo portátil. O manifesto já limita o valor, mas o download
/// também precisa de um limite próprio.
pub const MAX_ARCHIVE_BYTES: u64 = 512 * 1024 * 1024;
/// Espaço extra exigido além do arquivo: binário temporário, extração e
/// `dish.old` no mesmo sistema de arquivos.
const SPACE_MARGIN: u64 = 32 * 1024 * 1024;
const MAX_EXTRACTED_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const MAX_ENTRIES: usize = 50_000;
const BUILD_INFO_LIMIT: u64 = 64 * 1024;
const INSTALL_TIMEOUT: Duration = Duration::from_secs(5 * 60);
const INSTALL_OUTPUT_LIMIT: usize = 64 * 1024;
const TARGET: &str = "x86_64-unknown-linux-gnu";
const TOP_SUFFIX: &str = "-linux-x86_64";

/// Passos na ordem da §3.2. A lista também guia o texto de progresso. O
/// caminho portátil mantém os dez passos documentados; a AppImage usa só os
/// passos que existem nela (sem extração, `BUILD.json` ou install.sh).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    VerifyManifest,
    CompareVersion,
    CheckDestination,
    AcquireLock,
    Download,
    VerifyDownload,
    Extract,
    ReadBuildInfo,
    RunInstaller,
    Replace,
    Cleanup,
}

#[cfg(test)]
pub const STEPS: [Step; 10] = [
    Step::VerifyManifest,
    Step::CompareVersion,
    Step::CheckDestination,
    Step::AcquireLock,
    Step::Download,
    Step::VerifyDownload,
    Step::Extract,
    Step::ReadBuildInfo,
    Step::RunInstaller,
    Step::Cleanup,
];

#[cfg(test)]
pub const APPIMAGE_STEPS: [Step; 6] = [
    Step::VerifyManifest,
    Step::CompareVersion,
    Step::CheckDestination,
    Step::AcquireLock,
    Step::Download,
    Step::Replace,
];

impl Step {
    #[cfg(test)]
    pub fn key(self) -> &'static str {
        match self {
            Self::VerifyManifest => "verify-manifest",
            Self::CompareVersion => "compare-version",
            Self::CheckDestination => "check-destination",
            Self::AcquireLock => "acquire-lock",
            Self::Download => "download",
            Self::VerifyDownload => "verify-download",
            Self::Extract => "extract",
            Self::ReadBuildInfo => "read-build-info",
            Self::RunInstaller => "run-installer",
            Self::Replace => "replace",
            Self::Cleanup => "cleanup",
        }
    }

    pub fn message(self) -> &'static str {
        match self {
            Self::VerifyManifest | Self::CompareVersion | Self::CheckDestination => {
                "Conferindo a atualização…"
            }
            Self::AcquireLock => "Preparando a atualização…",
            Self::Download => "Baixando a atualização…",
            Self::VerifyDownload => "Conferindo o checksum da atualização…",
            Self::Extract | Self::ReadBuildInfo => "Verificando o pacote baixado…",
            Self::RunInstaller | Self::Replace => "Instalando a atualização…",
            Self::Cleanup => "Finalizando a atualização…",
        }
    }
}

/// Cada classe de falha tem uma mensagem própria e nenhuma delas remove o
/// executável atual: o escritor só troca o destino no `rename` final do script.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    /// A instalação não cumpre as condições da §3.2; vale a Fase 1.
    NotPortable,
    Env,
    Version,
    Locked,
    Network,
    DiskFull,
    ReadOnly,
    Checksum,
    /// A assinatura é conferida em `super::Manifest::verify_parse` antes de o
    /// instalar receber o release; a variante mantém a mensagem própria para
    /// qualquer chamada que ainda receba o manifesto cru.
    #[allow(dead_code)]
    Signature,
    Archive,
    BuildInfo,
    Glibc,
    Script,
    Io,
    Launch,
    SymlinkDestination,
}

impl Failure {
    pub fn key(self) -> &'static str {
        match self {
            Self::NotPortable => "not-portable",
            Self::Env => "environment",
            Self::Version => "version",
            Self::Locked => "locked",
            Self::Network => "network",
            Self::DiskFull => "disk-full",
            Self::ReadOnly => "read-only",
            Self::Checksum => "checksum",
            Self::Signature => "signature",
            Self::Archive => "archive",
            Self::BuildInfo => "build-info",
            Self::Glibc => "glibc",
            Self::Script => "script",
            Self::Io => "io",
            Self::Launch => "launch",
            Self::SymlinkDestination => "symlink",
        }
    }

    pub fn message(self) -> &'static str {
        match self {
            Self::NotPortable => {
                "Esta instalação do Dish não pode se atualizar sozinha. Baixe a versão nova na página da release."
            }
            Self::Env => {
                "Não foi possível determinar os diretórios do usuário (HOME/XDG). Nada foi alterado."
            }
            Self::Version => {
                "A versão disponível não é mais nova que a instalada. Nada foi alterado."
            }
            Self::Locked => {
                "Outra atualização do Dish já está em andamento. Nada foi alterado."
            }
            Self::Network => {
                "Não foi possível baixar a atualização. Verifique a conexão e tente de novo. Nada foi alterado."
            }
            Self::DiskFull => {
                "Não há espaço em disco para a atualização. Nada foi alterado."
            }
            Self::ReadOnly => {
                "O diretório de instalação não permite escrita. Nada foi alterado."
            }
            Self::Checksum => {
                "O arquivo baixado não confere com o checksum assinado. Nada foi alterado."
            }
            Self::Signature => {
                "A assinatura da atualização não confere. Nada foi alterado."
            }
            Self::Archive => {
                "O pacote de atualização está corrompido ou contém um caminho inválido. Nada foi alterado."
            }
            Self::BuildInfo => {
                "O pacote de atualização não corresponde à versão anunciada. Nada foi alterado."
            }
            Self::Glibc => {
                "Esta versão do Dish exige uma glibc mais nova que a do sistema. Nada foi alterado."
            }
            Self::Script => {
                "A troca do executável falhou. O Dish atual continua instalado."
            }
            Self::Io => "Falha de arquivo ao preparar a atualização. Nada foi alterado.",
            Self::Launch => {
                "A atualização foi instalada, mas não foi possível reiniciar o Dish. Feche e abra de novo."
            }
            Self::SymlinkDestination => {
                "O executável do Dish é um link simbólico; a atualização automática não é segura. Baixe a versão nova manualmente."
            }
        }
    }
}

/// Estado observável do fluxo portátil (só em memória, como o `.deb`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    Checking,
    Downloading,
    Verifying,
    Installing,
    Ready { version: String },
    Failed { message: String },
}

impl Status {
    pub fn key(&self) -> &'static str {
        match self {
            Self::Checking => "checking",
            Self::Downloading => "downloading",
            Self::Verifying => "verifying",
            Self::Installing => "installing",
            Self::Ready { .. } => "ready",
            Self::Failed { .. } => "failed",
        }
    }

    pub fn message(&self) -> String {
        match self {
            Self::Checking => Step::CheckDestination.message().into(),
            Self::Downloading => Step::Download.message().into(),
            Self::Verifying => Step::VerifyDownload.message().into(),
            Self::Installing => Step::RunInstaller.message().into(),
            Self::Ready { version } => {
                format!("Dish {version} está instalado e será usado no próximo lançamento.")
            }
            Self::Failed { message } => message.clone(),
        }
    }

    pub fn terminal(&self) -> bool {
        matches!(self, Self::Ready { .. } | Self::Failed { .. })
    }
}

impl From<Step> for Status {
    fn from(step: Step) -> Self {
        match step {
            Step::VerifyManifest | Step::CompareVersion | Step::CheckDestination => Self::Checking,
            Step::AcquireLock => Self::Checking,
            Step::Download => Self::Downloading,
            Step::VerifyDownload | Step::Extract | Step::ReadBuildInfo => Self::Verifying,
            Step::RunInstaller | Step::Replace | Step::Cleanup => Self::Installing,
        }
    }
}

/// Caminhos e fatos do host já resolvidos. Os testes constroem um `Host` com
/// diretórios temporários; a produção usa [`Host::current`].
#[derive(Clone, Debug)]
pub struct Host {
    pub exe: PathBuf,
    /// `$APPIMAGE` quando o processo roda de uma AppImage. O destino do
    /// auto-update é esse arquivo, não o executável montado do runtime.
    pub appimage: Option<PathBuf>,
    pub home: PathBuf,
    pub xdg_data_home: PathBuf,
    pub xdg_cache_home: PathBuf,
    pub is_root: bool,
    pub glibc: Option<String>,
}

impl Host {
    pub fn current() -> std::result::Result<Self, Failure> {
        let home = std::env::var_os("HOME")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .ok_or(Failure::Env)?;
        ensure_absolute(&home)?;
        let exe = std::env::current_exe().map_err(|_| Failure::Env)?;
        let appimage = std::env::var_os("APPIMAGE")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from);
        let xdg_data_home = match std::env::var_os("XDG_DATA_HOME") {
            Some(value) if !value.is_empty() => {
                let path = PathBuf::from(value);
                ensure_absolute(&path)?;
                path
            }
            _ => home.join(".local/share"),
        };
        let xdg_cache_home = match std::env::var_os("XDG_CACHE_HOME") {
            Some(value) if !value.is_empty() => {
                let path = PathBuf::from(value);
                ensure_absolute(&path)?;
                path
            }
            _ => home.join(".cache"),
        };
        Ok(Self {
            exe,
            appimage,
            home,
            xdg_data_home,
            xdg_cache_home,
            is_root: effective_user_is_root(),
            glibc: host_glibc(),
        })
    }

    pub fn destination(&self) -> PathBuf {
        self.home.join(".local/bin/dish")
    }

    pub fn data_dir(&self) -> PathBuf {
        self.xdg_data_home.join("dish")
    }

    pub fn lock_path(&self) -> PathBuf {
        self.data_dir().join("update.lock")
    }

    pub fn cache_dir(&self, version: &str) -> PathBuf {
        self.xdg_cache_home.join("dish/updates").join(version)
    }
}

fn ensure_absolute(path: &Path) -> std::result::Result<(), Failure> {
    if path.is_absolute() {
        Ok(())
    } else {
        Err(Failure::Env)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Installed {
    pub version: String,
    pub exe: PathBuf,
}

/// Ponto de entrada da produção: lê o ambiente no diretório em que o processo
/// já roda sem UI. Retorna o erro tipado para o workspace escolher a mensagem.
pub fn apply_current(
    release: &PortableRelease,
    current: &str,
    progress: &mut dyn FnMut(Step),
) -> std::result::Result<Installed, Failure> {
    let host = Host::current()?;
    apply(host, release, current, progress)
}

/// Pipeline completo, na ordem documentada em `STEPS`. `progress` é chamado no
/// início de cada passo, sempre na thread de fundo.
pub fn apply(
    host: Host,
    release: &PortableRelease,
    current: &str,
    progress: &mut dyn FnMut(Step),
) -> std::result::Result<Installed, Failure> {
    let source = std::env::var("DISH_UPDATE_URL").ok();
    let http = super::Http::for_download(source.as_deref()).map_err(|_| Failure::Network)?;
    apply_with_http(host, release, current, &http, progress)
}

fn apply_with_http(
    host: Host,
    release: &PortableRelease,
    current: &str,
    http: &super::Http,
    progress: &mut dyn FnMut(Step),
) -> std::result::Result<Installed, Failure> {
    if release.is_appimage() {
        apply_appimage_with_http(host, release, current, http, progress)
    } else {
        apply_portable_with_http(host, release, current, http, progress)
    }
}

fn apply_portable_with_http(
    host: Host,
    release: &PortableRelease,
    current: &str,
    http: &super::Http,
    progress: &mut dyn FnMut(Step),
) -> std::result::Result<Installed, Failure> {
    progress(Step::VerifyManifest);
    // O manifesto chegou por `Manifest::verify_parse`: assinatura conferida
    // antes de interpretar o JSON. Nada daqui confia no corpo do download.

    progress(Step::CompareVersion);
    ensure_update(current, release)?;

    progress(Step::CheckDestination);
    check_destination(&host, release)?;

    progress(Step::AcquireLock);
    let lock = Lock::acquire(&host)?;

    progress(Step::Download);
    let downloaded = download_from(&host, release, http)?;

    progress(Step::VerifyDownload);
    downloaded.verify(release)?;

    progress(Step::Extract);
    let extracted = extract(&host, release)?;

    progress(Step::ReadBuildInfo);
    read_build_info(&extracted.root, release, host.glibc.as_deref())?;

    progress(Step::RunInstaller);
    run_installer(&host, release, &extracted.root)?;

    progress(Step::Cleanup);
    drop(extracted);
    drop(downloaded);
    drop(lock);
    Ok(Installed {
        version: release.version.clone(),
        exe: host.destination(),
    })
}

/// AppImage é o próprio binário: depois do download verificado, o único passo
/// é a troca atômica do arquivo em `$APPIMAGE` e o reinício feito pela UI.
fn apply_appimage_with_http(
    host: Host,
    release: &PortableRelease,
    current: &str,
    http: &super::Http,
    progress: &mut dyn FnMut(Step),
) -> std::result::Result<Installed, Failure> {
    progress(Step::VerifyManifest);
    // Mesmo contrato do portátil: o manifesto assinado já foi conferido.

    progress(Step::CompareVersion);
    ensure_update(current, release)?;

    progress(Step::CheckDestination);
    check_destination(&host, release)?;

    progress(Step::AcquireLock);
    let lock = Lock::acquire(&host)?;

    progress(Step::Download);
    // O hash é calculado enquanto o corpo é gravado no temporário; só o que
    // bater com o manifesto chega ao passo de substituição.
    let staged = stage_appimage(&host, release, http)?;

    progress(Step::Replace);
    let destination = host.appimage.as_deref().ok_or(Failure::NotPortable)?;
    let exe = replace_appimage(destination, staged)?;

    drop(lock);
    Ok(Installed {
        version: release.version.clone(),
        exe,
    })
}

fn ensure_update(current: &str, release: &PortableRelease) -> std::result::Result<(), Failure> {
    let current = Version::parse(current).map_err(|_| Failure::Version)?;
    let candidate = Version::parse(&release.version).map_err(|_| Failure::Version)?;
    if candidate > current {
        Ok(())
    } else {
        Err(Failure::Version)
    }
}

/// Condições do formato detectado, todas verificadas antes de qualquer
/// download. A AppImage substitui o arquivo de `$APPIMAGE`; o portátil exige o
/// binário canônico em `~/.local/bin/dish` (#210, #231).
pub fn check_destination(host: &Host, release: &PortableRelease) -> std::result::Result<(), Failure> {
    if release.is_appimage() {
        check_appimage_destination(host, release)
    } else {
        check_portable_destination(host, release)
    }
}

fn check_portable_destination(
    host: &Host,
    release: &PortableRelease,
) -> std::result::Result<(), Failure> {
    if !cfg!(target_os = "linux") {
        return Err(Failure::NotPortable);
    }
    ensure_absolute(&host.home)?;
    if host.is_root {
        return Err(Failure::NotPortable);
    }
    let destination = host.destination();
    let bin_dir = destination.parent().ok_or(Failure::NotPortable)?;
    let destination_meta = fs::symlink_metadata(&destination).map_err(|_| Failure::NotPortable)?;
    if destination_meta.file_type().is_symlink() {
        return Err(Failure::SymlinkDestination);
    }
    if !destination_meta.is_file() {
        return Err(Failure::NotPortable);
    }
    let exe_meta = fs::symlink_metadata(&host.exe).map_err(|_| Failure::NotPortable)?;
    if exe_meta.file_type().is_symlink() || !exe_meta.is_file() {
        return Err(Failure::NotPortable);
    }
    let exe = fs::canonicalize(&host.exe).map_err(|_| Failure::NotPortable)?;
    let target = fs::canonicalize(&destination).map_err(|_| Failure::NotPortable)?;
    if exe != target {
        return Err(Failure::NotPortable);
    }
    let dir_meta = fs::symlink_metadata(bin_dir).map_err(|_| Failure::NotPortable)?;
    if dir_meta.file_type().is_symlink() || !dir_meta.is_dir() {
        return Err(Failure::NotPortable);
    }
    if !dir_writable(bin_dir) {
        return Err(Failure::ReadOnly);
    }
    let old = bin_dir.join("dish.old");
    if let Ok(meta) = fs::symlink_metadata(&old) {
        if !meta.is_file() || meta.file_type().is_symlink() {
            return Err(Failure::NotPortable);
        }
    }
    let needed = release
        .size
        .saturating_mul(4)
        .saturating_add(SPACE_MARGIN);
    if available_space(bin_dir).is_some_and(|bytes| bytes < needed) {
        return Err(Failure::DiskFull);
    }
    Ok(())
}

/// O destino da AppImage é o arquivo externo em `$APPIMAGE`. O runtime monta a
/// AppImage e executa o binário de dentro do squashfs, então `current_exe`
/// aponta para o ponto de montagem, não para o arquivo; a prova de que este
/// processo veio da AppImage é o próprio `$APPIMAGE`, que só o runtime define.
fn check_appimage_destination(
    host: &Host,
    release: &PortableRelease,
) -> std::result::Result<(), Failure> {
    if !cfg!(target_os = "linux") {
        return Err(Failure::NotPortable);
    }
    ensure_absolute(&host.home)?;
    let appimage = host.appimage.as_deref().ok_or(Failure::NotPortable)?;
    ensure_absolute(appimage)?;
    let appimage_meta = fs::symlink_metadata(appimage).map_err(|_| Failure::NotPortable)?;
    if appimage_meta.file_type().is_symlink() {
        return Err(Failure::SymlinkDestination);
    }
    if !appimage_meta.is_file() {
        return Err(Failure::NotPortable);
    }
    let exe_meta = fs::symlink_metadata(&host.exe).map_err(|_| Failure::NotPortable)?;
    if exe_meta.file_type().is_symlink() || !exe_meta.is_file() {
        return Err(Failure::NotPortable);
    }
    let dir = appimage.parent().ok_or(Failure::NotPortable)?;
    let dir_meta = fs::symlink_metadata(dir).map_err(|_| Failure::NotPortable)?;
    if dir_meta.file_type().is_symlink() || !dir_meta.is_dir() {
        return Err(Failure::NotPortable);
    }
    if !dir_writable(dir) {
        return Err(Failure::ReadOnly);
    }
    // O temporário fica no mesmo diretório do arquivo (rename atômico): só o
    // payload novo e a margem de folga são necessários.
    let needed = release.size.saturating_add(SPACE_MARGIN);
    if available_space(dir).is_some_and(|bytes| bytes < needed) {
        return Err(Failure::DiskFull);
    }
    Ok(())
}

/// Comparação de glibc em componentes numéricos (`2.39 >= 2.39`, `2.40`).
pub fn glibc_at_least(host: &str, required: &str) -> bool {
    fn parts(value: &str) -> Option<Vec<u64>> {
        let parts: Vec<_> = value
            .split('.')
            .map(|part| part.parse::<u64>().ok())
            .collect::<Option<_>>()?;
        (!parts.is_empty()).then_some(parts)
    }
    let (Some(host), Some(required)) = (parts(host), parts(required)) else {
        return false;
    };
    for index in 0..host.len().max(required.len()) {
        let host = host.get(index).copied().unwrap_or(0);
        let required = required.get(index).copied().unwrap_or(0);
        if host != required {
            return host > required;
        }
    }
    true
}

struct Lock {
    path: PathBuf,
}

impl Lock {
    fn acquire(host: &Host) -> std::result::Result<Self, Failure> {
        crate::fs_security::ensure_private_dir(&host.data_dir()).map_err(|error| io_failure(&error))?;
        let path = host.lock_path();
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        match options.open(&path) {
            Ok(mut file) => {
                let _ = writeln!(file, "{}", std::process::id());
                let _ = file.sync_all();
                Ok(Self { path })
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Err(Failure::Locked),
            Err(error) => Err(io_failure(&error)),
        }
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

struct Downloaded {
    path: PathBuf,
}

impl Downloaded {
    fn verify(&self, release: &PortableRelease) -> std::result::Result<(), Failure> {
        let meta = fs::symlink_metadata(&self.path).map_err(|error| io_failure(&error))?;
        if !meta.is_file() || meta.file_type().is_symlink() || meta.len() != release.size {
            return Err(Failure::Checksum);
        }
        let mut file = File::open(&self.path).map_err(|error| io_failure(&error))?;
        let mut hasher = Sha256::new();
        let mut buffer = [0u8; 64 * 1024];
        loop {
            let count = file.read(&mut buffer).map_err(|error| io_failure(&error))?;
            if count == 0 {
                break;
            }
            hasher.update(&buffer[..count]);
        }
        if format!("{:x}", hasher.finalize()) == release.sha256 {
            Ok(())
        } else {
            Err(Failure::Checksum)
        }
    }
}

impl Drop for Downloaded {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

struct HashingWriter {
    file: File,
    hasher: Sha256,
    written: u64,
}

impl Write for HashingWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let written = self.file.write(bytes)?;
        self.hasher.update(&bytes[..written]);
        self.written = self.written.saturating_add(written as u64);
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

fn download_from(
    host: &Host,
    release: &PortableRelease,
    http: &super::Http,
) -> std::result::Result<Downloaded, Failure> {
    let dir = host.cache_dir(&release.version);
    crate::fs_security::ensure_private_dir(&dir).map_err(|error| io_failure(&error))?;
    let path = dir.join(&release.name);
    if let Ok(meta) = fs::symlink_metadata(&path) {
        if meta.is_file() || meta.file_type().is_symlink() {
            let _ = fs::remove_file(&path);
        }
    }
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let file = options.open(&path).map_err(|error| io_failure(&error))?;
    let mut writer = HashingWriter {
        file,
        hasher: Sha256::new(),
        written: 0,
    };
    // Um byte além do manifesto permite detectar tamanho maior sem alocar o
    // arquivo inteiro: o stream é gravado e o hash acompanha cada bloco.
    let limit = release.size.saturating_add(1).min(MAX_ARCHIVE_BYTES + 1);
    match http.download_to(&release.url, limit, &mut writer) {
        Ok(_) => {}
        Err(error) => {
            drop(writer);
            let _ = fs::remove_file(&path);
            return Err(download_failure(&error));
        }
    }
    let written = writer.written;
    let digest = format!("{:x}", writer.hasher.clone().finalize());
    let synced = writer.file.sync_all();
    drop(writer);
    let result = if written != release.size || digest != release.sha256 {
        Err(Failure::Checksum)
    } else if let Err(error) = synced {
        Err(io_failure(&error))
    } else {
        Ok(Downloaded { path: path.clone() })
    };
    if result.is_err() {
        let _ = fs::remove_file(&path);
    }
    result
}

fn download_failure(error: &anyhow::Error) -> Failure {
    if let Some(io) = error.downcast_ref::<io::Error>() {
        // Falhas de gravação no cache têm mensagem própria; qualquer outra
        // leitura interrompida/maior que o manifesto é checksum inválido.
        if io.raw_os_error().is_some()
            || matches!(
                io.kind(),
                io::ErrorKind::PermissionDenied | io::ErrorKind::StorageFull
            )
        {
            return io_failure(io);
        }
        return Failure::Checksum;
    }
    Failure::Network
}

/// Temporário da AppImage no mesmo diretório do destino. O `Drop` apaga o
/// arquivo em qualquer saída que não chegue ao `rename` final; se o processo
/// morrer, o alvo antigo continua intacto e sobra no máximo este temporário.
struct Staged {
    path: PathBuf,
}

impl Drop for Staged {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn stage_appimage(
    host: &Host,
    release: &PortableRelease,
    http: &super::Http,
) -> std::result::Result<Staged, Failure> {
    let destination = host.appimage.as_deref().ok_or(Failure::NotPortable)?;
    let dir = destination.parent().ok_or(Failure::NotPortable)?;
    let file_name = destination.file_name().ok_or(Failure::NotPortable)?;
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|time| time.as_nanos())
        .unwrap_or_default();
    let mut name = std::ffi::OsString::from(".");
    name.push(file_name);
    name.push(format!(".dish-update.{}.{}", std::process::id(), nanos));
    let path = dir.join(name);

    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let file = options.open(&path).map_err(|error| io_failure(&error))?;
    let mut writer = HashingWriter {
        file,
        hasher: Sha256::new(),
        written: 0,
    };
    let limit = release.size.saturating_add(1).min(MAX_ARCHIVE_BYTES + 1);
    if let Err(error) = http.download_to(&release.url, limit, &mut writer) {
        drop(writer);
        let _ = fs::remove_file(&path);
        return Err(download_failure(&error));
    }
    let written = writer.written;
    let digest = format!("{:x}", writer.hasher.clone().finalize());
    let synced = writer.file.sync_all();
    drop(writer);
    let result = if written != release.size || digest != release.sha256 {
        Err(Failure::Checksum)
    } else if let Err(error) = synced {
        Err(io_failure(&error))
    } else {
        Ok(())
    };
    if let Err(failure) = result {
        let _ = fs::remove_file(&path);
        return Err(failure);
    }
    Ok(Staged { path })
}

/// Permissão de execução e `rename` atômico sobre o arquivo antigo. O binário
/// em uso nunca é aberto para escrita: se o `rename` falhar, o alvo continua
/// exatamente como estava.
fn replace_appimage(
    destination: &Path,
    staged: Staged,
) -> std::result::Result<PathBuf, Failure> {
    make_executable(&staged.path).map_err(|error| io_failure(&error))?;
    fs::rename(&staged.path, destination).map_err(|_| Failure::Script)?;
    Ok(destination.to_path_buf())
}

struct Extracted {
    dir: PathBuf,
    root: PathBuf,
}

impl Drop for Extracted {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn extract(host: &Host, release: &PortableRelease) -> std::result::Result<Extracted, Failure> {
    let parent = host.cache_dir(&release.version);
    crate::fs_security::ensure_private_dir(&parent).map_err(|error| io_failure(&error))?;
    let dir = parent.join(format!(
        ".extract.{}.{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|time| time.as_nanos())
            .unwrap_or_default()
    ));
    create_private_dir(&dir).map_err(|error| io_failure(&error))?;
    let extracted = Extracted {
        root: dir.join(top_dir(release)),
        dir: dir.clone(),
    };

    let archive = File::open(host.cache_dir(&release.version).join(&release.name))
        .map_err(|error| io_failure(&error))?;
    let mut archive = tar::Archive::new(GzDecoder::new(io::BufReader::new(archive)));
    let expected = top_dir(release);
    let mut entries = 0usize;
    let mut total = 0u64;
    for entry in archive.entries().map_err(|_| Failure::Archive)? {
        let mut entry = entry.map_err(|_| Failure::Archive)?;
        entries += 1;
        if entries > MAX_ENTRIES {
            return Err(Failure::Archive);
        }
        let path = entry.path().map_err(|_| Failure::Archive)?.into_owned();
        if !safe_entry(&path, &expected) {
            return Err(Failure::Archive);
        }
        let kind = entry.header().entry_type();
        if !matches!(kind, tar::EntryType::Regular | tar::EntryType::Directory) {
            // Symlink/hardlink/fifo: o pacote real só tem arquivos e pastas.
            return Err(Failure::Archive);
        }
        let size = entry.header().size().map_err(|_| Failure::Archive)?;
        total = total.saturating_add(size);
        if total > MAX_EXTRACTED_BYTES {
            return Err(Failure::Archive);
        }
        entry
            .unpack_in(&dir)
            .map_err(|error| archive_io(&error))?;
    }
    verify_tree(&extracted)?;
    Ok(extracted)
}

fn archive_io(error: &io::Error) -> Failure {
    let failure = io_failure(error);
    match failure {
        Failure::DiskFull | Failure::ReadOnly => failure,
        _ => Failure::Archive,
    }
}

fn top_dir(release: &PortableRelease) -> String {
    format!("dish-{}{TOP_SUFFIX}", release.version)
}

fn safe_entry(path: &Path, expected_top: &str) -> bool {
    if path.is_absolute() {
        return false;
    }
    let mut components = path.components();
    if components.next() != Some(Component::Normal(std::ffi::OsStr::new(expected_top))) {
        return false;
    }
    components.all(|component| matches!(component, Component::Normal(_)))
}

fn create_private_dir(path: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        builder.mode(0o700);
    }
    builder.create(path)
}

#[cfg(unix)]
fn make_executable(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    fs::set_permissions(path, fs::Permissions::from_mode(0o755))
}

#[cfg(not(unix))]
fn make_executable(_path: &Path) -> io::Result<()> {
    Ok(())
}

fn verify_tree(extracted: &Extracted) -> std::result::Result<(), Failure> {
    let entries: Vec<_> = fs::read_dir(&extracted.dir)
        .map_err(|error| io_failure(&error))?
        .collect::<std::result::Result<_, _>>()
        .map_err(|error| io_failure(&error))?;
    if entries.len() != 1 {
        return Err(Failure::Archive);
    }
    let root = fs::symlink_metadata(&extracted.root).map_err(|_| Failure::Archive)?;
    if root.file_type().is_symlink() || !root.is_dir() {
        return Err(Failure::Archive);
    }
    for required in ["bin/dish", "install.sh", "BUILD.json"] {
        let meta = fs::symlink_metadata(extracted.root.join(required)).map_err(|_| Failure::Archive)?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err(Failure::Archive);
        }
    }
    Ok(())
}

#[derive(Deserialize)]
struct BuildInfo {
    version: String,
    target: String,
    minimum_glibc: String,
}

fn read_build_info(
    root: &Path,
    release: &PortableRelease,
    host_glibc: Option<&str>,
) -> std::result::Result<(), Failure> {
    let mut bytes = Vec::new();
    File::open(root.join("BUILD.json"))
        .map_err(|error| io_failure(&error))?
        .take(BUILD_INFO_LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| io_failure(&error))?;
    if bytes.len() as u64 > BUILD_INFO_LIMIT {
        return Err(Failure::BuildInfo);
    }
    let info: BuildInfo = serde_json::from_slice(&bytes).map_err(|_| Failure::BuildInfo)?;
    if info.version != release.version
        || info.target != TARGET
        || info.target != release.target
        || info.minimum_glibc != release.minimum_glibc
    {
        return Err(Failure::BuildInfo);
    }
    let Some(host_glibc) = host_glibc else {
        return Err(Failure::Glibc);
    };
    if !glibc_at_least(host_glibc, &info.minimum_glibc) {
        return Err(Failure::Glibc);
    }
    Ok(())
}

fn installer_command(host: &Host, release: &PortableRelease, root: &Path) -> Command {
    let mut command = Command::new("/bin/bash");
    command
        .arg(root.join("install.sh"))
        .arg("--update")
        .arg(&release.version)
        .env("HOME", &host.home)
        .env("XDG_DATA_HOME", &host.xdg_data_home)
        .env("XDG_CACHE_HOME", &host.xdg_cache_home);
    crate::platform::hide_console(&mut command);
    command
}

fn run_installer(
    host: &Host,
    release: &PortableRelease,
    root: &Path,
) -> std::result::Result<(), Failure> {
    let script = root.join("install.sh");
    let meta = fs::symlink_metadata(&script).map_err(|_| Failure::Script)?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(Failure::Script);
    }
    let output = crate::process::run(
        installer_command(host, release, root),
        INSTALL_TIMEOUT,
        INSTALL_OUTPUT_LIMIT,
        Some(INSTALL_OUTPUT_LIMIT),
        None,
    )
    .map_err(|error| io_failure(&error))?;
    if !output.status.success() {
        return Err(Failure::Script);
    }
    let destination = host.destination();
    let meta = fs::symlink_metadata(&destination).map_err(|_| Failure::Script)?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(Failure::Script);
    }
    Ok(())
}

/// Lança o binário novo depois que o processo atual sair. O auxiliar usa
/// argumentos posicionais (sem interpolar caminho em shell) e `exec` sem
/// nenhum argumento; `main.rs` restaura projeto/sessão sozinho. A pausa de 2 s
/// depois do PID cobre o encerramento do Pi antigo: nunca há dois Dish/Pi.
#[cfg(unix)]
pub fn restart(exe: &Path) -> std::result::Result<(), Failure> {
    let meta = fs::symlink_metadata(exe).map_err(|_| Failure::Launch)?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(Failure::Launch);
    }
    let mut command = Command::new("/bin/sh");
    command
        .arg("-c")
        .arg("while kill -0 \"$1\" 2>/dev/null; do sleep 0.2; done; sleep 2; exec \"$2\"")
        .arg("dish-restart")
        .arg(std::process::id().to_string())
        .arg(exe)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    // SAFETY: `setsid` só toca o processo filho entre fork e exec.
    unsafe {
        use std::os::unix::process::CommandExt as _;
        command.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    command.spawn().map(|_| ()).map_err(|_| Failure::Launch)
}

#[cfg(not(unix))]
pub fn restart(_exe: &Path) -> std::result::Result<(), Failure> {
    // TODO(#231): WindowsSetup/AppImage têm o próprio caminho de reinício.
    Err(Failure::NotPortable)
}

#[cfg(unix)]
fn effective_user_is_root() -> bool {
    // SAFETY: consulta pura do id efetivo do processo.
    unsafe { libc::geteuid() == 0 }
}

#[cfg(not(unix))]
fn effective_user_is_root() -> bool {
    false
}

#[cfg(unix)]
fn dir_writable(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt as _;
    let Ok(path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: ponteiro válido e terminado em NUL.
    unsafe { libc::access(path.as_ptr(), libc::W_OK) == 0 }
}

#[cfg(not(unix))]
fn dir_writable(_path: &Path) -> bool {
    false
}

#[cfg(unix)]
fn available_space(path: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt as _;
    let path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    // SAFETY: `statvfs` só escreve na estrutura local.
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(path.as_ptr(), &mut stat) } != 0 {
        return None;
    }
    Some((stat.f_bavail as u64).saturating_mul(stat.f_frsize as u64))
}

#[cfg(not(unix))]
fn available_space(_path: &Path) -> Option<u64> {
    None
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn host_glibc() -> Option<String> {
    // SAFETY: a função devolve um ponteiro estático para a versão do processo.
    unsafe {
        let version = libc::gnu_get_libc_version();
        if version.is_null() {
            return None;
        }
        std::ffi::CStr::from_ptr(version)
            .to_str()
            .ok()
            .map(str::to_owned)
    }
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
fn host_glibc() -> Option<String> {
    None
}

fn io_failure(error: &io::Error) -> Failure {
    #[cfg(unix)]
    {
        match error.raw_os_error() {
            Some(libc::ENOSPC) | Some(libc::EDQUOT) => return Failure::DiskFull,
            Some(libc::EACCES) | Some(libc::EPERM) | Some(libc::EROFS) => {
                return Failure::ReadOnly
            }
            _ => {}
        }
    }
    match error.kind() {
        io::ErrorKind::PermissionDenied => Failure::ReadOnly,
        _ => Failure::Io,
    }
}

#[cfg(test)]
mod tests;
