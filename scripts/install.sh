#!/bin/sh
# Instalador de uma linha do Dish: baixa o manifesto assinado da release
# (latest.json + latest.json.minisig), confere a assinatura minisign/Ed25519 e o
# SHA-256 do .tar.gz portátil e só então extrai e delega a instalação ao
# install.sh do próprio pacote.
set -eu

# Chave pública minisign (Ed25519) das releases. Deve ser idêntica a
# UPDATE_PUBLIC_KEY em src/update.rs; tests/test_install_script.py compara as duas.
install_public_key=RWTtGSFer94FZx9C2/b1vt6P5eS9t7J3n1xxO9yGSnrS2uTSreg0QgyG

action=install
assume_yes=0
no_desktop=0
prefix=
requested_tag=

usage() {
    cat <<'EOF'
Uso: install.sh [opções]

Baixa o Dish portátil (Linux x86_64) do GitHub Releases, confere o manifesto
assinado (latest.json com minisign/Ed25519) e o SHA-256 do arquivo antes de
extrair, e instala sem sudo em ~/.local/bin/dish, com o atalho e as licenças em
${XDG_DATA_HOME:-~/.local/share}. Sem terminal, segue sem pedir confirmação.

  --version <tag>   instala uma versão específica (v0.1.0-beta.12 ou 0.1.0-beta.12)
  --update          atualiza uma instalação existente: guarda o binário e o
                    atalho atuais e os restaura se a instalação falhar
  --prefix <dir>    instala sob <dir> em vez de $HOME: o instalador do pacote roda
                    com HOME=<dir> e XDG_DATA_HOME=<dir>/.local/share, então o
                    binário fica em <dir>/.local/bin/dish
  --no-desktop      não deixa o atalho em applications/dish.desktop
  -y, --yes         não pede confirmação
  --uninstall       remove a instalação existente
  -h, --help        mostra esta ajuda
EOF
}

valid_tag() {
    case "$1" in
        v*) version=${1#v} ;;
        *) return 1 ;;
    esac
    case "$version" in
        ''|*[!0-9A-Za-z.-]*) return 1 ;;
    esac
    core=${version%%-*}
    case "$core" in
        *.*.*) ;;
        *) return 1 ;;
    esac
    major=${core%%.*}
    rest=${core#*.}
    minor=${rest%%.*}
    patch=${rest#*.}
    for part in "$major" "$minor" "$patch"; do
        case "$part" in
            ''|*[!0-9]*|0?*) return 1 ;;
        esac
    done
    if [ "$core" != "$version" ]; then
        prerelease=${version#"$core"-}
        case "$prerelease" in
            ''|*[!0-9A-Za-z.-]*) return 1 ;;
        esac
    fi
    return 0
}

# Confere a assinatura minisign moderna (ED: Ed25519 sobre BLAKE2b-512 dos bytes
# exatos do manifesto) usando somente openssl. A chave é sempre a embutida acima;
# não existe opção para bypassar nem trocar a chave.
verify_manifest() {
    vm_manifest=$1
    vm_signature=$2
    if [ ! -f "$vm_manifest" ] || [ ! -f "$vm_signature" ]; then
        printf 'Manifesto assinado ausente; nada foi instalado.\n' >&2
        return 1
    fi
    (
        set -e
        vm_tmp=$(mktemp -d) || {
            printf 'Não foi possível criar um diretório temporário.\n' >&2
            exit 1
        }
        trap 'rm -rf "$vm_tmp"' EXIT

        if ! printf '%s' "$install_public_key" | base64 -d > "$vm_tmp/key.raw" 2>/dev/null; then
            printf 'A chave pública embutida não decodifica; nada foi instalado.\n' >&2
            exit 1
        fi
        vm_key_size=$(wc -c < "$vm_tmp/key.raw" | tr -d '[:space:]')
        if [ "$vm_key_size" != 42 ]; then
            printf 'A chave pública embutida tem tamanho inválido; nada foi instalado.\n' >&2
            exit 1
        fi
        vm_key_alg=$(dd if="$vm_tmp/key.raw" bs=1 count=2 2>/dev/null)
        if [ "$vm_key_alg" != Ed ]; then
            printf 'A chave pública embutida não é uma chave minisign Ed25519; nada foi instalado.\n' >&2
            exit 1
        fi
        dd if="$vm_tmp/key.raw" bs=1 skip=2 count=8 of="$vm_tmp/key.id" 2>/dev/null

        # minisign base64 -> DER SPKI Ed25519: prefixo fixo + 32 bytes da chave.
        {
            printf '\060\052\060\005\006\003\053\145\160\003\041\000'
            tail -c 32 "$vm_tmp/key.raw"
        } > "$vm_tmp/key.der"

        vm_line=$(sed -n '2p' "$vm_signature")
        if [ -z "$vm_line" ]; then
            printf 'Assinatura do manifesto inválida; nada foi instalado.\n' >&2
            exit 1
        fi
        if ! printf '%s' "$vm_line" | base64 -d > "$vm_tmp/packet.bin" 2>/dev/null; then
            printf 'Assinatura do manifesto inválida; nada foi instalado.\n' >&2
            exit 1
        fi
        vm_packet_size=$(wc -c < "$vm_tmp/packet.bin" | tr -d '[:space:]')
        if [ "$vm_packet_size" != 74 ]; then
            printf 'Assinatura do manifesto inválida; nada foi instalado.\n' >&2
            exit 1
        fi
        vm_packet_alg=$(dd if="$vm_tmp/packet.bin" bs=1 count=2 2>/dev/null)
        if [ "$vm_packet_alg" != ED ]; then
            printf 'Assinatura do manifesto usa algoritmo não suportado (esperado ED); nada foi instalado.\n' >&2
            exit 1
        fi
        dd if="$vm_tmp/packet.bin" bs=1 skip=2 count=8 of="$vm_tmp/packet.id" 2>/dev/null
        if ! cmp -s "$vm_tmp/key.id" "$vm_tmp/packet.id"; then
            printf 'Assinatura do manifesto foi feita por outra chave; nada foi instalado.\n' >&2
            exit 1
        fi
        tail -c 64 "$vm_tmp/packet.bin" > "$vm_tmp/sig.bin"

        if ! openssl dgst -blake2b512 -binary "$vm_manifest" > "$vm_tmp/digest.bin" 2>/dev/null; then
            printf 'Não foi possível calcular o hash do manifesto; nada foi instalado.\n' >&2
            exit 1
        fi
        if ! openssl pkeyutl -verify -pubin -keyform DER -inkey "$vm_tmp/key.der" -rawin \
            -in "$vm_tmp/digest.bin" -sigfile "$vm_tmp/sig.bin" >/dev/null 2>&1; then
            printf 'Assinatura do manifesto não confere; nada foi instalado.\n' >&2
            exit 1
        fi
    )
}

# Somente para os testes: verifica um manifesto isolado com a chave embutida,
# sem instalar nada e sem aceitar outra chave.
if [ "${1:-}" = "--verify-manifest" ]; then
    if [ $# -ne 3 ]; then
        printf 'Uso interno: %s --verify-manifest <manifesto> <assinatura>\n' "$0" >&2
        exit 2
    fi
    if ! command -v openssl >/dev/null 2>&1; then
        printf 'Comando obrigatório não encontrado: openssl\n' >&2
        exit 1
    fi
    if verify_manifest "$2" "$3"; then
        exit 0
    fi
    exit 1
fi

while [ $# -gt 0 ]; do
    case "$1" in
        --version)
            [ $# -ge 2 ] || { printf 'Falta o valor de --version.\n\n' >&2; usage >&2; exit 2; }
            requested_tag=$2
            shift 2
            ;;
        --prefix)
            [ $# -ge 2 ] || { printf 'Falta o valor de --prefix.\n\n' >&2; usage >&2; exit 2; }
            prefix=$2
            shift 2
            ;;
        --no-desktop) no_desktop=1; shift ;;
        --yes|-y) assume_yes=1; shift ;;
        --uninstall)
            if [ "$action" = update ]; then
                printf '%s\n\n' '--update e --uninstall não podem ser usados juntos.' >&2
                usage >&2
                exit 2
            fi
            action=uninstall
            shift
            ;;
        --update)
            if [ "$action" = uninstall ]; then
                printf '%s\n\n' '--update e --uninstall não podem ser usados juntos.' >&2
                usage >&2
                exit 2
            fi
            action=update
            shift
            ;;
        --help|-h) usage; exit 0 ;;
        *) printf 'Opção desconhecida: %s\n\n' "$1" >&2; usage >&2; exit 2 ;;
    esac
done

if [ "$(id -u)" = 0 ]; then
    printf 'Dish é instalado por usuário em ~/.local e nunca precisa de sudo.\nExecute como seu usuário normal, sem sudo.\n' >&2
    exit 1
fi

system=$(uname -s)
machine=$(uname -m)
if [ "$system" != Linux ] || [ "$machine" != x86_64 ]; then
    printf 'Dish via este instalador requer Linux x86_64; detectado: %s %s. Veja os outros pacotes em https://github.com/cleisonsantos/dish/releases\n' "$system" "$machine" >&2
    exit 1
fi

missing=0
for command_name in curl tar sha256sum bash python3 openssl; do
    if ! command -v "$command_name" >/dev/null 2>&1; then
        printf 'Comando obrigatório não encontrado: %s\n' "$command_name" >&2
        missing=1
    fi
done
if [ "$missing" -ne 0 ]; then
    exit 1
fi

if [ -n "$prefix" ]; then
    case "$prefix" in
        /*) ;;
        *) printf '--prefix precisa de um caminho absoluto (começando com /).\n' >&2; exit 2 ;;
    esac
fi

if [ -n "$prefix" ]; then
    child_home=$prefix
    child_data=$prefix/.local/share
else
    child_home=${HOME:?HOME não está definido}
    child_data=${XDG_DATA_HOME:-$HOME/.local/share}
fi
bin_dir=$child_home/.local/bin

if [ "$action" = update ] && [ ! -f "$bin_dir/dish" ]; then
    printf 'Não há instalação Dish em %s; --update só atualiza uma instalação existente.\nUse a instalação normal, sem --update.\n' "$bin_dir" >&2
    exit 1
fi

api_url=${DISH_INSTALL_API_URL:-https://api.github.com/repos/cleisonsantos/dish/releases?per_page=10}
base_url=${DISH_INSTALL_BASE_URL:-https://github.com/cleisonsantos/dish/releases/download}
base_url=${base_url%/}

if [ -n "$requested_tag" ]; then
    case "$requested_tag" in
        v*) tag=$requested_tag ;;
        *) tag=v$requested_tag ;;
    esac
else
    if ! releases=$(curl -fsSL --proto '=https,file' --tlsv1.2 "$api_url"); then
        printf 'Falha ao consultar %s\n' "$api_url" >&2
        exit 1
    fi
    tag=$(printf '%s\n' "$releases" | sed -n '/"tag_name"/{s/.*"tag_name"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p;q;}')
fi

if ! valid_tag "$tag"; then
    printf 'Versão inválida: %s\n' "$tag" >&2
    exit 2
fi
version=${tag#v}

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
trap 'exit 1' INT TERM

download() {
    if ! curl -fsSL --proto '=https,file' --tlsv1.2 -o "$2" "$1"; then
        printf 'Falha ao baixar %s\n' "$1" >&2
        exit 1
    fi
}

manifest_url=$base_url/$tag/latest.json
manifest_signature_url=$manifest_url.minisig
if ! curl -fsSL --proto '=https,file' --tlsv1.2 -o "$tmp/latest.json" "$manifest_url"; then
    printf 'A versão %s não publica manifesto assinado (latest.json); nada foi instalado.\nBaixe o .tar.gz portátil de %s/%s e verifique-o com o .sha256 da mesma release.\n' "$tag" "$base_url" "$tag" >&2
    exit 1
fi
if ! curl -fsSL --proto '=https,file' --tlsv1.2 -o "$tmp/latest.json.minisig" "$manifest_signature_url"; then
    printf 'A versão %s não publica a assinatura do manifesto (latest.json.minisig); nada foi instalado.\nBaixe o .tar.gz portátil de %s/%s e verifique-o com o .sha256 da mesma release.\n' "$tag" "$base_url" "$tag" >&2
    exit 1
fi
if ! verify_manifest "$tmp/latest.json" "$tmp/latest.json.minisig"; then
    exit 1
fi

# Lê o asset portátil do manifesto já verificado. Nada de sed em JSON.
if ! manifest_fields=$(python3 - "$tmp/latest.json" "$tag" "$version" <<'PY'
import json
import re
import sys

path, tag, version = sys.argv[1], sys.argv[2], sys.argv[3]


def fail(message):
    print(message, file=sys.stderr)
    raise SystemExit(1)


try:
    with open(path, encoding="utf-8") as handle:
        manifest = json.load(handle)
except (OSError, ValueError):
    fail("Manifesto assinado ilegível ou inválido; nada foi instalado.")

if not isinstance(manifest, dict):
    fail("Manifesto assinado inválido; nada foi instalado.")
if manifest.get("tag") != tag:
    fail("O manifesto assinado pertence a %r, não a %s; nada foi instalado."
         % (manifest.get("tag"), tag))
if manifest.get("version") != version:
    fail("A versão %r do manifesto assinado não é %s; nada foi instalado."
         % (manifest.get("version"), version))

assets = manifest.get("assets")
if not isinstance(assets, list):
    fail("O manifesto assinado não lista assets; nada foi instalado.")
selected = [asset for asset in assets
            if isinstance(asset, dict) and asset.get("kind") == "portable-linux-x86_64"]
if len(selected) != 1:
    fail("O manifesto assinado não descreve exatamente um pacote portátil Linux x86_64; nada foi instalado.")
asset = selected[0]
expected = "dish-%s-linux-x86_64.tar.gz" % version
name = asset.get("name")
if name != expected:
    fail("O manifesto assinado aponta para %r em vez de %s; nada foi instalado."
         % (name, expected))
sha256 = asset.get("sha256")
if not isinstance(sha256, str) or re.fullmatch(r"[0-9a-f]{64}", sha256) is None:
    fail("O manifesto assinado não traz um SHA-256 válido para %s; nada foi instalado." % expected)
print(name)
print(sha256)
PY
); then
    exit 1
fi
asset=$(printf '%s\n' "$manifest_fields" | sed -n '1p')
manifest_hash=$(printf '%s\n' "$manifest_fields" | sed -n '2p')
if [ "$asset" != "dish-$version-linux-x86_64.tar.gz" ] || [ "${#manifest_hash}" -ne 64 ]; then
    printf 'Manifesto assinado inválido; nada foi instalado.\n' >&2
    exit 1
fi

archive_url=$base_url/$tag/$asset
checksum_url=$archive_url.sha256

download "$archive_url" "$tmp/$asset"
download "$checksum_url" "$tmp/$asset.sha256"

expected_hash=
expected_name=
extra=
read -r expected_hash expected_name extra < "$tmp/$asset.sha256" || true
checksum_ok=1
case "$expected_hash" in
    *[!0-9a-f]*|'') checksum_ok=0 ;;
esac
if [ "${#expected_hash}" -ne 64 ]; then
    checksum_ok=0
fi
case "$expected_name" in
    "$asset"|*"$asset") ;;
    *) checksum_ok=0 ;;
esac
if [ -n "$extra" ]; then
    checksum_ok=0
fi
if [ "$checksum_ok" -eq 0 ]; then
    printf 'Checksum inválido em %s.sha256; nada foi instalado.\n' "$asset" >&2
    exit 1
fi
if [ "$expected_hash" != "$manifest_hash" ]; then
    printf 'O .sha256 da release diverge do hash do manifesto assinado para %s; nada foi instalado.\n' "$asset" >&2
    exit 1
fi
actual=$(sha256sum "$tmp/$asset")
actual=${actual%% *}
if [ "$actual" != "$manifest_hash" ]; then
    printf 'Checksum não confere para %s; nada foi instalado.\n' "$asset" >&2
    exit 1
fi

mkdir "$tmp/pkg"
if ! tar -xzf "$tmp/$asset" -C "$tmp/pkg" --no-same-owner; then
    printf 'Falha ao extrair %s.\n' "$asset" >&2
    exit 1
fi
pkg_dir=$tmp/pkg/dish-$version-linux-x86_64
if [ ! -f "$pkg_dir/install.sh" ]; then
    printf 'Pacote inválido: install.sh não encontrado.\n' >&2
    exit 1
fi

run_action=install
if [ "$action" = uninstall ]; then
    run_action=uninstall
fi

run_package_installer() {
    if [ -n "$prefix" ]; then
        HOME=$prefix XDG_DATA_HOME=$prefix/.local/share bash "$pkg_dir/install.sh" "$run_action" </dev/null
    else
        bash "$pkg_dir/install.sh" "$run_action" </dev/null
    fi
}

desktop_file=$child_data/applications/dish.desktop
desktop_existed=1
if [ "$action" = install ] && [ ! -e "$desktop_file" ]; then
    desktop_existed=0
fi

if [ "$assume_yes" -eq 0 ] && (exec </dev/tty) 2>/dev/null; then
    case "$action" in
        install) printf 'Dish %s será instalado em %s.\n' "$version" "$bin_dir" ;;
        update) printf 'Dish %s será instalado em %s, substituindo a versão atual.\n' "$version" "$bin_dir" ;;
        uninstall) printf 'Dish %s será removido de %s.\n' "$version" "$bin_dir" ;;
    esac
    printf 'Continuar? [S/n] '
    answer=
    IFS= read -r answer < /dev/tty || answer=
    case "$answer" in
        n|N) printf 'Nada foi alterado.\n'; exit 0 ;;
    esac
fi

if [ "$action" = update ]; then
    backup_bin=$tmp/previous-dish
    backup_desktop=$tmp/previous-dish.desktop
    had_desktop=0
    if ! cp -p "$bin_dir/dish" "$backup_bin"; then
        printf 'Não foi possível guardar o binário atual; nada foi alterado.\n' >&2
        exit 1
    fi
    if [ -f "$desktop_file" ]; then
        if ! cp -p "$desktop_file" "$backup_desktop"; then
            printf 'Não foi possível guardar o atalho atual; nada foi alterado.\n' >&2
            exit 1
        fi
        had_desktop=1
    fi

    restore_previous() {
        printf 'A atualização falhou; restaurando a instalação anterior.\n' >&2
        if ! cp -p "$backup_bin" "$bin_dir/dish" 2>/dev/null; then
            if ! cat "$backup_bin" > "$bin_dir/dish" 2>/dev/null; then
                printf 'Não foi possível restaurar %s.\n' "$bin_dir/dish" >&2
                return 1
            fi
        fi
        chmod +x "$bin_dir/dish" 2>/dev/null || true
        if [ "$had_desktop" -eq 1 ]; then
            if [ ! -d "$child_data/applications" ]; then
                mkdir -p "$child_data/applications" 2>/dev/null || true
            fi
            cp -p "$backup_desktop" "$desktop_file" 2>/dev/null || true
        else
            rm -f "$desktop_file"
        fi
        printf 'Nada foi alterado: o Dish anterior continua instalado em %s.\n' "$bin_dir/dish" >&2
    }

    if run_package_installer; then
        if [ ! -f "$bin_dir/dish" ] || [ ! -x "$bin_dir/dish" ]; then
            restore_previous
            exit 1
        fi
        printf 'Dish atualizado para %s em %s.\n' "$version" "$bin_dir"
    else
        restore_previous
        exit 1
    fi
else
    run_package_installer
fi

if [ "$action" = install ] && [ "$no_desktop" -eq 1 ] && [ "$desktop_existed" -eq 0 ]; then
    # install-release.sh sempre cria o atalho; removemos apenas o que este
    # instalador acabou de criar, para não apagar um atalho anterior.
    if [ -f "$desktop_file" ]; then
        rm -f "$desktop_file"
    fi
    if command -v update-desktop-database >/dev/null 2>&1; then
        update-desktop-database "$child_data/applications" >/dev/null 2>&1 || true
    fi
fi

if [ "$action" = install ]; then
    case ":${PATH:-}:" in
        *":$bin_dir:"*) ;;
        *) printf 'Dica: %s não está no PATH; adicione essa pasta ao PATH para executar "dish".\n' "$bin_dir" ;;
    esac
fi
