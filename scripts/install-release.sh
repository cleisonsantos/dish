#!/usr/bin/env bash
# Instalador portátil do Dish. Sem sudo: instala em ~/.local e no XDG_DATA_HOME.
set -euo pipefail
root="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
action=""
update_version=""

usage() {
    cat <<'EOF'
Uso: ./install.sh [install|uninstall]
     ./install.sh --update <versão>

Sem argumento, mostra um menu (Instalar / Desinstalar / Sair) quando há
terminal; sem terminal, instala, como antes.

  install     instala em ~/.local/bin e cria o atalho no menu de aplicativos
  uninstall   remove o Dish instalado por este pacote
  --update    troca um Dish portátil já instalado (uso interno do auto-update:
              sem menu, sem prompt e com backup em ~/.local/bin/dish.old)
  -h, --help  mostra esta ajuda
EOF
}

die() {
    printf '%s\n' "$*" >&2
    exit 1
}

# Mesmos caminhos nos dois modos: instalação manual e --update.
destination_dir() {
    printf '%s' "$HOME/.local/bin"
}

share_dir() {
    printf '%s' "${XDG_DATA_HOME:-$HOME/.local/share}"
}

installed_path() {
    printf '%s/dish' "$(destination_dir)"
}

require_platform() {
    [[ "$(uname -s)" == Linux && "$(uname -m)" == x86_64 ]] || {
        echo 'Este pacote requer Linux x86_64.' >&2; exit 1;
    }
}

install_dish() {
    require_platform
    [[ -x "$root/bin/dish" ]] || { echo 'Binário do pacote não encontrado.' >&2; exit 1; }
    command -v python3 >/dev/null || { echo 'Python 3 é necessário para instalar o atalho.' >&2; exit 1; }
    local bin_dir data_dir
    bin_dir=$(destination_dir)
    data_dir=$(share_dir)
    [[ "$HOME" = /* && "$data_dir" = /* ]] || { echo 'HOME e XDG_DATA_HOME devem ser caminhos absolutos.' >&2; exit 1; }
    # Quote the executable according to the Desktop Entry specification, not shell syntax.
    local exec_path
    exec_path=$(printf '%s' "$bin_dir/dish" | python3 -c 'import sys; s=sys.stdin.read(); print(s.replace("\\", "\\\\\\\\").replace("\"", "\\\"").replace("`", "\\`").replace("$", "\\$").replace("%", "%%"), end="")')
    install -Dm755 "$root/bin/dish" "$bin_dir/dish"
    install -Dm644 "$root/share/icons/dish.png" "$data_dir/icons/hicolor/512x512/apps/dish.png"
    mkdir -p "$data_dir/applications" "$data_dir/dish/licenses"
    cp -R "$root/share/licenses/." "$data_dir/dish/licenses/"
    printf '[Desktop Entry]\nType=Application\nName=Dish\nComment=Desktop interface for the Pi coding agent\nExec="%s"\nIcon=dish\nTerminal=false\nCategories=Development;\n' "$exec_path" > "$data_dir/applications/dish.desktop"
    if command -v update-desktop-database >/dev/null; then update-desktop-database "$data_dir/applications" || true; fi
    if command -v gtk-update-icon-cache >/dev/null && [[ -f "$data_dir/icons/hicolor/index.theme" ]]; then
        gtk-update-icon-cache -f -t "$data_dir/icons/hicolor" || true
    fi
    printf 'Instalado: %s\nAbra Dish pelo menu de aplicativos. O Pi pode ser configurado na primeira abertura.\n' "$bin_dir/dish"
}

uninstall_dish() {
    # A remoção vive em uninstall.sh para existir num só lugar; o pacote sempre
    # traz os dois scripts lado a lado.
    [[ -f "$root/uninstall.sh" ]] || { echo 'uninstall.sh não encontrado ao lado do install.sh.' >&2; exit 1; }
    exec bash "$root/uninstall.sh"
}

# Modo interno do auto-update (#210): sem menu e sem prompt. O Rust só executa
# este script depois de conferir assinatura, checksum, versão e BUILD.json.
# Nenhuma escrita toca o destino em uso; a troca final é um rename no mesmo
# diretório, precedida de um binário temporário verificado e de dish.old.
update_dish() {
    require_platform
    [[ -n "$update_version" ]] || die 'Falta a versão esperada para --update.'
    case "$update_version" in
        ''|*[!0-9A-Za-z.-]*) die "Versão inválida para --update: $update_version" ;;
    esac
    [[ -x "$root/bin/dish" ]] || die 'Binário do pacote não encontrado.'
    [[ -f "$root/BUILD.json" ]] || die 'BUILD.json não encontrado no pacote.'
    command -v python3 >/dev/null || die 'Python 3 é necessário para atualizar com segurança.'
    command -v timeout >/dev/null || die 'O comando timeout é necessário para validar o binário.'
    local bin_dir data_dir
    bin_dir=$(destination_dir)
    data_dir=$(share_dir)
    [[ "$HOME" = /* && "$data_dir" = /* ]] || die 'HOME e XDG_DATA_HOME devem ser caminhos absolutos.'
    local destination="$bin_dir/dish"
    [[ -f "$destination" && ! -L "$destination" ]] || die "Destino inválido ou link simbólico: $destination"
    [[ ! -e "$bin_dir/dish.old" || ( -f "$bin_dir/dish.old" && ! -L "$bin_dir/dish.old" ) ]] || die "dish.old inválido: $bin_dir/dish.old"

    python3 - "$root/BUILD.json" "$update_version" <<'PY' || die 'BUILD.json não corresponde à versão pedida.'
import json, sys
with open(sys.argv[1], encoding="utf-8") as handle:
    info = json.load(handle)
if info.get("version") != sys.argv[2]:
    raise SystemExit(1)
if info.get("target") != "x86_64-unknown-linux-gnu":
    raise SystemExit(1)
PY

    local bin_tmp="$bin_dir/.dish.$update_version.$$.tmp"
    local old_tmp="$bin_dir/.dish.old.$$.tmp"
    local licenses_tmp="$data_dir/dish/.licenses.$$.tmp"
    local licenses_old="$data_dir/dish/.licenses.$$.old"
    local icon_tmp="$data_dir/icons/hicolor/512x512/apps/.dish.png.$$.tmp"
    local desktop_tmp="$data_dir/applications/.dish.desktop.$$.tmp"
    cleanup_update_temps() {
        rm -f -- "${bin_tmp:-}" "${old_tmp:-}" "${icon_tmp:-}" "${desktop_tmp:-}" 2>/dev/null || true
        rm -rf -- "${licenses_tmp:-}" "${licenses_old:-}" 2>/dev/null || true
    }
    trap cleanup_update_temps EXIT

    # create_new + 0755 + fsync: o temporário nunca segue um link pré-criado.
    python3 - "$root/bin/dish" "$bin_tmp" <<'PY' || die 'Não foi possível preparar o binário temporário.'
import os, shutil, sys
source, destination = sys.argv[1], sys.argv[2]
fd = os.open(destination, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o755)
try:
    with open(source, "rb") as incoming, os.fdopen(fd, "wb", closefd=False) as outgoing:
        shutil.copyfileobj(incoming, outgoing)
        outgoing.flush()
    os.fsync(fd)
finally:
    os.close(fd)
os.chmod(destination, 0o755)
PY

    local reported
    if ! reported=$(timeout 5 "$bin_tmp" --version 2>/dev/null); then
        die 'O binário novo não executou --version; nada foi trocado.'
    fi
    case "$reported" in
        "$update_version"|"${update_version%%-*}") ;;
        *) die 'O binário novo reportou outra versão; nada foi trocado.' ;;
    esac

    # Metadados primeiro: uma falha aqui ainda mantém o binário atual, porque o
    # rename do destino só acontece no fim.
    local licenses="$data_dir/dish/licenses"
    mkdir -p -- "$data_dir/dish"
    [[ -d "$root/share/licenses" ]] || die 'Licenças do pacote não encontradas.'
    rm -rf -- "$licenses_tmp"
    cp -R "$root/share/licenses/." "$licenses_tmp"
    if [[ -e "$licenses" ]]; then
        mv -- "$licenses" "$licenses_old"
        mv -- "$licenses_tmp" "$licenses"
        rm -rf -- "$licenses_old"
    else
        mv -- "$licenses_tmp" "$licenses"
    fi

    mkdir -p -- "$data_dir/icons/hicolor/512x512/apps" "$data_dir/applications"
    install -m644 "$root/share/icons/dish.png" "$icon_tmp"
    mv -f -- "$icon_tmp" "$data_dir/icons/hicolor/512x512/apps/dish.png"

    local exec_path
    exec_path=$(printf '%s' "$bin_dir/dish" | python3 -c 'import sys; s=sys.stdin.read(); print(s.replace("\\", "\\\\\\\\").replace("\"", "\\\"").replace("`", "\\`").replace("$", "\\$").replace("%", "%%"), end="")')
    printf '[Desktop Entry]\nType=Application\nName=Dish\nComment=Desktop interface for the Pi coding agent\nExec="%s"\nIcon=dish\nTerminal=false\nCategories=Development;\n' "$exec_path" > "$desktop_tmp"
    chmod 644 "$desktop_tmp"
    mv -f -- "$desktop_tmp" "$data_dir/applications/dish.desktop"

    # dish.old primeiro: se algo falhar daqui para trás, o destino ainda é o
    # binário atual. Hard link quando possível; cópia com fsync como fallback.
    if ! ln -f -- "$destination" "$bin_dir/dish.old" 2>/dev/null; then
        python3 - "$destination" "$old_tmp" <<'PY' || die 'Não foi possível preservar o binário atual em dish.old.'
import os, shutil, sys
source, destination = sys.argv[1], sys.argv[2]
fd = os.open(destination, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o755)
try:
    with open(source, "rb") as incoming, os.fdopen(fd, "wb", closefd=False) as outgoing:
        shutil.copyfileobj(incoming, outgoing)
        outgoing.flush()
    os.fsync(fd)
finally:
    os.close(fd)
os.chmod(destination, 0o755)
PY
        mv -f -- "$old_tmp" "$bin_dir/dish.old"
    fi

    # Troca atômica: rename no mesmo diretório + fsync do diretório. O processo
    # em execução continua no inode antigo; nunca abrimos o destino para escrita.
    python3 - "$bin_tmp" "$destination" <<'PY' || die 'O rename final falhou; o Dish atual continua instalado.'
import os, sys
os.replace(sys.argv[1], sys.argv[2])
fd = os.open(os.path.dirname(sys.argv[2]), os.O_RDONLY)
try:
    os.fsync(fd)
finally:
    os.close(fd)
PY

    if command -v update-desktop-database >/dev/null; then update-desktop-database "$data_dir/applications" || true; fi
    if command -v gtk-update-icon-cache >/dev/null && [[ -f "$data_dir/icons/hicolor/index.theme" ]]; then
        gtk-update-icon-cache -f -t "$data_dir/icons/hicolor" || true
    fi
    printf 'Atualizado: %s (versão %s; backup em %s)\n' "$destination" "$update_version" "$bin_dir/dish.old"
}

choose_action() {
    if [[ -e "$(installed_path)" ]]; then
        printf '\nDish já instalado em %s\n' "$(installed_path)"
    fi
    printf '\n  i  Instalar\n  u  Desinstalar\n  q  Sair\n\n'
    while :; do
        printf 'Escolha [i]: '
        local key=""
        IFS= read -r key || key=""
        case "$key" in
            ""|i|I|y|Y) action=install; return ;;
            u|U) action=uninstall; return ;;
            q|Q|n|N) echo 'Nada foi alterado.'; exit 0 ;;
            *) printf 'Escolha i, u ou q.\n' ;;
        esac
    done
}

case "${1:-}" in
    "") ;;
    install|--install|-i) action=install ;;
    uninstall|--uninstall|-u) action=uninstall ;;
    --update)
        action=update
        [[ $# -eq 2 ]] || { printf 'Uso: %s --update <versão>\n' "$0" >&2; exit 2; }
        update_version=$2
        ;;
    -h|--help|help) usage; exit 0 ;;
    *) printf 'Opção desconhecida: %s\n\n' "$1" >&2; usage >&2; exit 2 ;;
esac

if [[ -z "$action" ]]; then
    if [[ -t 0 ]]; then
        choose_action
    else
        action=install
        printf 'Sem terminal interativo; instalando. Use "%s uninstall" para remover.\n' "$0"
    fi
fi

case "$action" in
    install) install_dish ;;
    update) update_dish ;;
    uninstall) uninstall_dish ;;
esac
