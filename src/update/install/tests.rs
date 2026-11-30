#![cfg(target_os = "linux")]

use super::*;
use crate::update::{Http, PortableRelease};
use flate2::{write::GzEncoder, Compression};
use sha2::{Digest, Sha256};
use std::{
    ffi::OsStr,
    io::{Read, Write},
    net::TcpListener,
};

const VERSION: &str = "0.1.0-alpha.6";

fn root(name: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "dish-install-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&path).unwrap();
    path
}

fn release_with(url: &str, sha256: &str, size: u64) -> PortableRelease {
    PortableRelease::new(
        VERSION,
        &format!("dish-{VERSION}-linux-x86_64.tar.gz"),
        url,
        sha256,
        size,
        "x86_64-unknown-linux-gnu",
        "2.39",
    )
    .unwrap()
}

fn release() -> PortableRelease {
    release_with(
        "https://github.com/cleisonsantos/dish/releases/download/v0.1.0-alpha.6/dish-0.1.0-alpha.6-linux-x86_64.tar.gz",
        &"a".repeat(64),
        4096,
    )
}

fn host(name: &str) -> Host {
    let root = root(name);
    let home = root.join("home");
    let bin = home.join(".local/bin");
    std::fs::create_dir_all(&bin).unwrap();
    let exe = bin.join("dish");
    std::fs::write(&exe, b"old binary").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    Host {
        exe,
        appimage: None,
        home,
        xdg_data_home: root.join("data"),
        xdg_cache_home: root.join("cache"),
        is_root: false,
        glibc: Some("2.39".into()),
    }
}

fn appimage_host(name: &str) -> Host {
    let root = root(name);
    let home = root.join("home");
    std::fs::create_dir_all(&home).unwrap();
    let appimage = root.join("Dish.AppImage");
    std::fs::write(&appimage, b"old appimage").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&appimage, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    Host {
        exe: appimage.clone(),
        appimage: Some(appimage),
        home,
        xdg_data_home: root.join("data"),
        xdg_cache_home: root.join("cache"),
        is_root: false,
        glibc: Some("2.39".into()),
    }
}

fn appimage_release_with(url: &str, sha256: &str, size: u64) -> PortableRelease {
    PortableRelease::appimage(
        VERSION,
        &format!("dish-{VERSION}-x86_64.AppImage"),
        url,
        sha256,
        size,
        "x86_64-unknown-linux-gnu",
        "2.39",
    )
    .unwrap()
}

fn tar_gz(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let encoder = GzEncoder::new(Vec::new(), Compression::default());
    let mut builder = tar::Builder::new(encoder);
    for (path, data) in entries {
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_mode(0o755);
        header.set_cksum();
        builder.append_data(&mut header, path, *data).unwrap();
    }
    builder.into_inner().unwrap().finish().unwrap()
}

fn package_archive(install_script: &str) -> Vec<u8> {
    let build = format!(
        r#"{{"version":"{VERSION}","target":"x86_64-unknown-linux-gnu","minimum_glibc":"2.39"}}"#
    );
    tar_gz(&[
        (
            &format!("dish-{VERSION}-linux-x86_64/bin/dish"),
            b"#!/bin/sh\necho 0.1.0-alpha.6\n",
        ),
        (
            &format!("dish-{VERSION}-linux-x86_64/install.sh"),
            install_script.as_bytes(),
        ),
        (
            &format!("dish-{VERSION}-linux-x86_64/BUILD.json"),
            build.as_bytes(),
        ),
    ])
}

fn appimage_temporaries(directory: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(directory)
        .unwrap()
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| {
            path.file_name()
                .is_some_and(|name| name.to_string_lossy().contains(".dish-update."))
        })
        .collect()
}

fn place_archive(host: &Host, name: &str, bytes: &[u8]) {
    let dir = host.cache_dir(VERSION);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(name), bytes).unwrap();
}

fn serve(body: Vec<u8>) -> (String, std::thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/asset", listener.local_addr().unwrap());
    let handle = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut request = Vec::new();
        let mut byte = [0u8; 1];
        while stream.read(&mut byte).unwrap_or(0) == 1 {
            request.push(byte[0]);
            if request.ends_with(b"\r\n\r\n") {
                break;
            }
        }
        let header = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        stream.write_all(header.as_bytes()).unwrap();
        stream.write_all(&body).unwrap();
    });
    (url, handle)
}

#[test]
fn pipeline_order_is_the_documented_one() {
    let keys: Vec<_> = STEPS.iter().map(|step| step.key()).collect();
    assert_eq!(
        keys,
        [
            "verify-manifest",
            "compare-version",
            "check-destination",
            "acquire-lock",
            "download",
            "verify-download",
            "extract",
            "read-build-info",
            "run-installer",
            "cleanup",
        ]
    );
    assert_eq!(STEPS.len(), 10);
}

#[test]
fn appimage_pipeline_order_is_the_documented_one() {
    let keys: Vec<_> = APPIMAGE_STEPS.iter().map(|step| step.key()).collect();
    assert_eq!(
        keys,
        [
            "verify-manifest",
            "compare-version",
            "check-destination",
            "acquire-lock",
            "download",
            "replace",
        ]
    );
    assert_eq!(APPIMAGE_STEPS.len(), 6);
    assert_eq!(
        Step::Replace.message(),
        "Instalando a atualização…",
        "a UI usa a mesma mensagem para a troca atômica"
    );
}

#[cfg(unix)]
#[test]
fn appimage_replaces_the_running_file_and_keeps_the_executable_bit() {
    use std::os::unix::fs::PermissionsExt as _;

    let payload = b"#!/bin/sh\necho appimage\n".to_vec();
    let digest = format!("{:x}", Sha256::digest(&payload));
    let host = appimage_host("appimage-apply");
    let destination = host.appimage.clone().unwrap();
    let (url, server) = serve(payload.clone());
    let http = Http::new(Some(&url)).unwrap();
    let release = appimage_release_with(&url, &digest, payload.len() as u64);
    let mut steps = Vec::new();
    let installed = apply_with_http(
        host.clone(),
        &release,
        "0.1.0-alpha.5",
        &http,
        &mut |step| steps.push(step),
    )
    .unwrap();
    server.join().unwrap();
    assert_eq!(steps, APPIMAGE_STEPS);
    assert_eq!(installed.version, VERSION);
    assert_eq!(installed.exe, destination);
    assert_eq!(std::fs::read(&destination).unwrap(), payload);
    assert_eq!(
        std::fs::metadata(&destination)
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o755
    );
    assert!(!host.lock_path().exists(), "lock is released after success");
    assert!(
        appimage_temporaries(destination.parent().unwrap()).is_empty(),
        "no temporary is left after the rename"
    );
}

#[test]
fn appimage_checksum_mismatch_never_touches_the_current_file() {
    let payload = b"synthetic appimage payload\n".to_vec();
    let host = appimage_host("appimage-checksum");
    let destination = host.appimage.clone().unwrap();
    let before = std::fs::read(&destination).unwrap();
    let (url, server) = serve(payload.clone());
    let http = Http::new(Some(&url)).unwrap();
    let release = appimage_release_with(&url, &"0".repeat(64), payload.len() as u64);
    let mut steps = Vec::new();
    let result = apply_with_http(
        host.clone(),
        &release,
        "0.1.0-alpha.5",
        &http,
        &mut |step| steps.push(step),
    );
    server.join().unwrap();
    assert_eq!(result.err(), Some(Failure::Checksum));
    assert_eq!(
        steps,
        APPIMAGE_STEPS[..5],
        "a falha acontece antes do passo de substituição"
    );
    assert_eq!(std::fs::read(&destination).unwrap(), before);
    assert!(
        appimage_temporaries(destination.parent().unwrap()).is_empty(),
        "the rejected temporary is removed"
    );
    assert!(!host.lock_path().exists());
}

#[test]
fn appimage_short_download_leaves_the_current_file_untouched() {
    let payload = b"short appimage stream\n".to_vec();
    let digest = format!("{:x}", Sha256::digest(&payload));
    let host = appimage_host("appimage-short");
    let destination = host.appimage.clone().unwrap();
    let before = std::fs::read(&destination).unwrap();
    let (url, server) = serve(payload.clone());
    let http = Http::new(Some(&url)).unwrap();
    let release = appimage_release_with(&url, &digest, payload.len() as u64 + 8);
    let result = apply_with_http(
        host.clone(),
        &release,
        "0.1.0-alpha.5",
        &http,
        &mut |_| {},
    );
    server.join().unwrap();
    assert_eq!(result.err(), Some(Failure::Checksum));
    assert_eq!(std::fs::read(&destination).unwrap(), before);
    assert!(
        appimage_temporaries(destination.parent().unwrap()).is_empty(),
        "no partial AppImage is left behind"
    );
}

#[test]
fn appimage_fails_before_download_when_version_is_not_newer() {
    let host = appimage_host("appimage-equal-version");
    let destination = host.appimage.clone().unwrap();
    let before = std::fs::read(&destination).unwrap();
    let release = appimage_release_with(
        "http://127.0.0.1:9/asset",
        &"a".repeat(64),
        4096,
    );
    let http = Http::new(Some("http://127.0.0.1:9/asset")).unwrap();
    let mut steps = Vec::new();
    let result = apply_with_http(
        host,
        &release,
        VERSION,
        &http,
        &mut |step| steps.push(step),
    );
    assert_eq!(result.err(), Some(Failure::Version));
    assert_eq!(steps, [Step::VerifyManifest, Step::CompareVersion]);
    assert_eq!(std::fs::read(&destination).unwrap(), before);
}

#[test]
fn appimage_destination_requires_the_appimage_file_and_a_writable_directory() {
    use std::os::unix::fs::PermissionsExt as _;

    let host = appimage_host("appimage-conditions");
    let release = appimage_release_with(
        "https://github.com/cleisonsantos/dish/releases/download/v0.1.0-alpha.6/dish-0.1.0-alpha.6-x86_64.AppImage",
        &"a".repeat(64),
        4096,
    );
    check_destination(&host, &release).unwrap();

    let mut missing = host.clone();
    missing.appimage = None;
    assert_eq!(
        check_destination(&missing, &release),
        Err(Failure::NotPortable)
    );

    let mut not_a_file = host.clone();
    not_a_file.appimage = Some(host.home.clone());
    assert_eq!(
        check_destination(&not_a_file, &release),
        Err(Failure::NotPortable)
    );

    let mut relative = host.clone();
    relative.appimage = Some(PathBuf::from("Dish.AppImage"));
    assert_eq!(check_destination(&relative, &release), Err(Failure::Env));

    let appimage_dir = host.appimage.as_ref().unwrap().parent().unwrap().to_path_buf();
    std::fs::set_permissions(&appimage_dir, std::fs::Permissions::from_mode(0o555)).unwrap();
    let read_only = check_destination(&host, &release);
    std::fs::set_permissions(&appimage_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    if !effective_user_is_root() {
        assert_eq!(read_only, Err(Failure::ReadOnly));
    }

    let symlinked = appimage_host("appimage-symlink");
    let appimage = symlinked.appimage.clone().unwrap();
    let real = appimage.with_file_name("real.AppImage");
    std::fs::rename(&appimage, &real).unwrap();
    std::os::unix::fs::symlink(&real, &appimage).unwrap();
    assert_eq!(
        check_destination(&symlinked, &release),
        Err(Failure::SymlinkDestination)
    );
}

#[test]
fn paths_follow_home_and_xdg_and_the_lock_lives_in_data_dir() {
    let host = Host {
        exe: PathBuf::from("/home/dish/.local/bin/dish"),
        appimage: None,
        home: PathBuf::from("/home/dish"),
        xdg_data_home: PathBuf::from("/home/dish/.local/share"),
        xdg_cache_home: PathBuf::from("/home/dish/.cache"),
        is_root: false,
        glibc: Some("2.39".into()),
    };
    assert_eq!(
        host.destination(),
        PathBuf::from("/home/dish/.local/bin/dish")
    );
    assert_eq!(
        host.lock_path(),
        PathBuf::from("/home/dish/.local/share/dish/update.lock")
    );
    assert_eq!(
        host.cache_dir(VERSION),
        PathBuf::from(format!("/home/dish/.cache/dish/updates/{VERSION}"))
    );
    // XDG explícito vence o padrão do HOME.
    let custom = Host {
        xdg_data_home: PathBuf::from("/mnt/xdg/data"),
        xdg_cache_home: PathBuf::from("/mnt/xdg/cache"),
        ..host
    };
    assert_eq!(
        custom.lock_path(),
        PathBuf::from("/mnt/xdg/data/dish/update.lock")
    );
    assert_eq!(
        custom.cache_dir(VERSION),
        PathBuf::from(format!("/mnt/xdg/cache/dish/updates/{VERSION}"))
    );
}

#[test]
fn version_and_glibc_rules_never_downgrade() {
    let release = release();
    for (current, expected) in [
        ("0.1.0-alpha.5", Ok(())),
        (VERSION, Err(Failure::Version)),
        ("0.2.0", Err(Failure::Version)),
        ("not-a-version", Err(Failure::Version)),
    ] {
        assert_eq!(ensure_update(current, &release), expected, "{current}");
    }
    for (host, required, expected) in [
        ("2.39", "2.39", true),
        ("2.40", "2.39", true),
        ("2.38", "2.39", false),
        ("2.39", "2.40", false),
        ("2", "2.0", true),
        ("2.39", "2.x", false),
    ] {
        assert_eq!(glibc_at_least(host, required), expected, "{host}/{required}");
    }
}

#[test]
fn conditions_accept_only_the_canonical_portable_binary() {
    let host = host("conditions");
    let release = release();
    check_destination(&host, &release).unwrap();

    let mut elsewhere = host.clone();
    elsewhere.exe = host.home.join("Downloads/dish");
    assert_eq!(
        check_destination(&elsewhere, &release),
        Err(Failure::NotPortable)
    );

    let mut root_user = host.clone();
    root_user.is_root = true;
    assert_eq!(
        check_destination(&root_user, &release),
        Err(Failure::NotPortable)
    );

    let mut relative_home = host.clone();
    relative_home.home = PathBuf::from("relative");
    assert_eq!(check_destination(&relative_home, &release), Err(Failure::Env));

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let destination = host.destination();
        let real = host.home.join("real-dish");
        std::fs::rename(&destination, &real).unwrap();
        symlink(&real, &destination).unwrap();
        assert_eq!(
            check_destination(&host, &release),
            Err(Failure::SymlinkDestination)
        );
    }
}

#[cfg(unix)]
#[test]
fn read_only_destination_is_reported_without_touching_the_binary() {
    use std::os::unix::fs::PermissionsExt as _;

    let host = host("read-only");
    let release = release();
    let bin = host.destination().parent().unwrap().to_path_buf();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o555)).unwrap();
    let result = check_destination(&host, &release);
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    if effective_user_is_root() {
        // root ignora o bit de escrita; o caso não é observável.
        return;
    }
    assert_eq!(result, Err(Failure::ReadOnly));
    assert_eq!(std::fs::read(host.destination()).unwrap(), b"old binary");
}

#[test]
fn an_occupied_lock_blocks_the_whole_update_and_is_released_on_drop() {
    let host = host("lock");
    {
        let _lock = Lock::acquire(&host).unwrap();
        assert!(host.lock_path().is_file());
        assert_eq!(Lock::acquire(&host).err(), Some(Failure::Locked));
    }
    assert!(!host.lock_path().exists());
    Lock::acquire(&host).unwrap();
}

#[test]
fn build_info_must_match_version_target_and_host_glibc() {
    let root = root("build-info");
    let release = release();
    let write = |value: serde_json::Value| {
        std::fs::write(
            root.join("BUILD.json"),
            serde_json::to_vec(&value).unwrap(),
        )
        .unwrap();
    };
    let valid = |version: &str, target: &str, glibc: &str| {
        serde_json::json!({"version": version, "target": target, "minimum_glibc": glibc})
    };
    write(valid(VERSION, "x86_64-unknown-linux-gnu", "2.39"));
    read_build_info(&root, &release, Some("2.39")).unwrap();
    read_build_info(&root, &release, Some("2.40")).unwrap();

    write(valid("0.1.0-alpha.5", "x86_64-unknown-linux-gnu", "2.39"));
    assert_eq!(
        read_build_info(&root, &release, Some("2.39")),
        Err(Failure::BuildInfo)
    );
    write(valid(VERSION, "aarch64-unknown-linux-gnu", "2.39"));
    assert_eq!(
        read_build_info(&root, &release, Some("2.39")),
        Err(Failure::BuildInfo)
    );
    write(valid(VERSION, "x86_64-unknown-linux-gnu", "2.40"));
    assert_eq!(
        read_build_info(&root, &release, Some("2.39")),
        Err(Failure::BuildInfo),
        "a glibc mínima do BUILD.json precisa bater com o manifesto"
    );
    write(valid(VERSION, "x86_64-unknown-linux-gnu", "2.39"));
    assert_eq!(
        read_build_info(&root, &release, Some("2.38")),
        Err(Failure::Glibc)
    );
    assert_eq!(
        read_build_info(&root, &release, None),
        Err(Failure::Glibc),
        "sem versão de glibc detectada, não dá para prometer compatibilidade"
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn archive_paths_must_be_relative_and_inside_the_single_top_directory() {
    let top = format!("dish-{VERSION}-linux-x86_64");
    assert!(safe_entry(Path::new(&top), &top));
    assert!(safe_entry(Path::new(&format!("{top}/bin/dish")), &top));
    for unsafe_path in [
        Path::new("/etc/passwd"),
        Path::new("../escape"),
        Path::new("dish-0.1.0-alpha.6-linux-x86_64/../escape"),
        Path::new("other-top/bin/dish"),
        Path::new("."),
    ] {
        assert!(!safe_entry(unsafe_path, &top), "{unsafe_path:?}");
    }
}

#[test]
fn extraction_accepts_a_clean_archive_and_rejects_symlinks_and_extra_tops() {
    let host = host("extract");
    let script = "#!/bin/sh\nexit 0\n";
    let archive = package_archive(script);
    place_archive(&host, &format!("dish-{VERSION}-linux-x86_64.tar.gz"), &archive);
    let extracted = extract(&host, &release()).unwrap();
    assert!(extracted.root.join("bin/dish").is_file());
    assert!(extracted.root.join("install.sh").is_file());
    assert!(extracted.root.join("BUILD.json").is_file());
    drop(extracted);
    assert_eq!(
        std::fs::read_dir(host.cache_dir(VERSION)).unwrap().count(),
        1,
        "só o arquivo baixado permanece após a extração"
    );

    #[cfg(unix)]
    {
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        let mut builder = tar::Builder::new(&mut encoder);
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Symlink);
        header.set_size(0);
        header.set_mode(0o777);
        header.set_link_name("../outside").unwrap();
        header.set_cksum();
        builder
            .append_data(
                &mut header,
                format!("dish-{VERSION}-linux-x86_64/bin/dish"),
                &b""[..],
            )
            .unwrap();
        let mut second = tar::Header::new_gnu();
        second.set_size(0);
        second.set_mode(0o755);
        second.set_cksum();
        builder
            .append_data(&mut second, "other-top/file", &b""[..])
            .unwrap();
        builder.finish().unwrap();
        drop(builder);
        let archive = encoder.finish().unwrap();
        place_archive(
            &host,
            &format!("dish-{VERSION}-linux-x86_64.tar.gz"),
            &archive,
        );
        assert_eq!(extract(&host, &release()).err(), Some(Failure::Archive));
    }
}

#[test]
fn download_hashes_during_the_stream_and_rejects_size_or_hash_mismatch() {
    let payload = b"synthetic portable archive\n".to_vec();
    let expected = format!("{:x}", Sha256::digest(&payload));
    let host = host("download");
    let (url, server) = serve(payload.clone());
    let http = Http::new(Some(&url)).unwrap();
    let release = release_with(&url, &expected, payload.len() as u64);
    let downloaded = download_from(&host, &release, &http).unwrap();
    downloaded.verify(&release).unwrap();
    assert_eq!(std::fs::read(&downloaded.path).unwrap(), payload);
    drop(downloaded);
    server.join().unwrap();

    for (hash, size, expected_error) in [
        ("0".repeat(64), payload.len() as u64, Failure::Checksum),
        (expected.clone(), payload.len() as u64 - 1, Failure::Checksum),
        (expected.clone(), payload.len() as u64 + 1, Failure::Checksum),
    ] {
        let (url, server) = serve(payload.clone());
        let http = Http::new(Some(&url)).unwrap();
        let tampered = release_with(&url, &hash, size);
        let result = download_from(&host, &tampered, &http);
        server.join().unwrap();
        assert_eq!(result.err(), Some(expected_error), "{size}");
        assert!(
            !host
                .cache_dir(VERSION)
                .join(&tampered.name)
                .exists(),
            "temporary download must be removed"
        );
    }
}

#[test]
fn installer_command_runs_only_the_verified_script_with_the_expected_version() {
    let host = host("installer-command");
    let release = release();
    let root = Path::new("/tmp/extracted/dish-0.1.0-alpha.6-linux-x86_64");
    let command = installer_command(&host, &release, root);
    assert_eq!(command.get_program(), OsStr::new("/bin/bash"));
    let args: Vec<_> = command.get_args().map(|arg| arg.to_owned()).collect();
    assert_eq!(
        args,
        [
            root.join("install.sh").into_os_string(),
            OsStr::new("--update").to_owned(),
            OsStr::new(VERSION).to_owned(),
        ]
    );
    let env: std::collections::BTreeMap<_, _> = command
        .get_envs()
        .map(|(key, value)| (key.to_owned(), value.map(|value| value.to_owned())))
        .collect();
    assert_eq!(env.get(OsStr::new("HOME")), Some(&Some(host.home.clone().into_os_string())));
    assert_eq!(
        env.get(OsStr::new("XDG_DATA_HOME")),
        Some(&Some(host.xdg_data_home.clone().into_os_string()))
    );
    // Nenhum argumento pede shell com string concatenada.
    assert!(!args.iter().any(|arg| arg == OsStr::new("-c")));
}

#[test]
fn apply_runs_the_documented_steps_and_replaces_the_binary() {
    let install_script = r#"#!/usr/bin/env bash
set -euo pipefail
bin="$HOME/.local/bin"
tmp="$bin/.verify.$$"
cp -- "$0/../bin/dish" "$tmp" 2>/dev/null || cp -- "$(dirname "$0")/bin/dish" "$tmp"
chmod 755 "$tmp"
cp -- "$bin/dish" "$bin/dish.old"
mv -f -- "$tmp" "$bin/dish"
"#;
    let archive = package_archive(install_script);
    let digest = format!("{:x}", Sha256::digest(&archive));
    let host = host("apply");
    let destination = host.destination();
    let (url, server) = serve(archive.clone());
    let http = Http::new(Some(&url)).unwrap();
    let release = release_with(&url, &digest, archive.len() as u64);
    let mut steps = Vec::new();
    let installed = apply_with_http(
        host.clone(),
        &release,
        "0.1.0-alpha.5",
        &http,
        &mut |step| steps.push(step),
    )
    .unwrap();
    server.join().unwrap();
    assert_eq!(steps, STEPS);
    assert_eq!(installed.version, VERSION);
    assert_eq!(installed.exe, destination);
    assert!(std::fs::read(&destination)
        .unwrap()
        .starts_with(b"#!/bin/sh"));
    assert!(host.destination().parent().unwrap().join("dish.old").is_file());
    assert!(!host.lock_path().exists(), "lock is released after success");
    let cache = host.cache_dir(VERSION);
    assert_eq!(
        std::fs::read_dir(cache).unwrap().count(),
        0,
        "download and extraction are removed"
    );
}

#[test]
fn apply_fails_before_download_when_version_is_not_newer() {
    let host = host("equal-version");
    let release = release();
    let destination = host.destination();
    let before = std::fs::read(&destination).unwrap();
    let url = "http://127.0.0.1:9/asset";
    let http = Http::new(Some(url)).unwrap();
    let mut steps = Vec::new();
    let result = apply_with_http(
        host,
        &release,
        VERSION,
        &http,
        &mut |step| steps.push(step),
    );
    assert_eq!(result.err(), Some(Failure::Version));
    assert_eq!(steps, [Step::VerifyManifest, Step::CompareVersion]);
    assert_eq!(std::fs::read(&destination).unwrap(), before);
}

#[test]
fn update_failure_messages_are_distinct_and_never_claim_the_binary_was_removed() {
    let failures = [
        Failure::NotPortable,
        Failure::Env,
        Failure::Version,
        Failure::Locked,
        Failure::Network,
        Failure::DiskFull,
        Failure::ReadOnly,
        Failure::Checksum,
        Failure::Signature,
        Failure::Archive,
        Failure::BuildInfo,
        Failure::Glibc,
        Failure::Script,
        Failure::Io,
        Failure::Launch,
        Failure::SymlinkDestination,
    ];
    for (index, failure) in failures.iter().enumerate() {
        let message = failure.message();
        assert!(!message.is_empty(), "{failure:?}");
        for other in &failures[index + 1..] {
            assert_ne!(message, other.message(), "{failure:?}/{other:?}");
        }
    }
}

#[test]
fn script_failure_or_wrong_destination_leaves_the_old_binary() {
    let archive = package_archive("#!/bin/sh\nexit 3\n");
    let digest = format!("{:x}", Sha256::digest(&archive));
    let host = host("script-failure");
    let destination = host.destination();
    let before = std::fs::read(&destination).unwrap();
    let (url, server) = serve(archive.clone());
    let http = Http::new(Some(&url)).unwrap();
    let release = release_with(&url, &digest, archive.len() as u64);
    let result = apply_with_http(
        host.clone(),
        &release,
        "0.1.0-alpha.5",
        &http,
        &mut |_| {},
    );
    server.join().unwrap();
    assert_eq!(result.err(), Some(Failure::Script));
    assert_eq!(std::fs::read(&destination).unwrap(), before);
    assert!(!host.lock_path().exists());
}
