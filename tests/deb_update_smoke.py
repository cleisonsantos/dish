"""Fluxo assistido do `.deb` sem polkit real (#230).

O download vem de um servidor loopback; o `sha256`/tamanho vêm do JSON de
teste. `DISH_TEST_PKEXEC` aponta para um script que só registra os argumentos e
sai com o código pedido, então nenhum diálogo de senha é aberto. As sondas
`update-*` chegam pelo `DISH_TEST_UI_LOG`.
"""
import atexit
import hashlib
import http.server
import json
import os
from pathlib import Path
import subprocess
import tempfile
import threading

helper_path = Path(__file__).with_name("desktop_smoke.py")
helpers = helper_path.read_text().split('with tempfile.TemporaryDirectory(prefix="dish-desktop-") as temp:')[0]
exec(compile(helpers, str(helper_path), "exec"))
from ui_test_support import read_events

VERSION = "0.1.0-alpha.6"


def script(path, body):
    path.write_text("#!/bin/sh\n" + body + "\n")
    path.chmod(0o700)
    return path


with tempfile.TemporaryDirectory(prefix="dish-deb-update-") as temporary:
    temp = Path(temporary)
    project = temp / "project"
    project.mkdir()
    agent = temp / "agent"
    agent.mkdir()
    payload = b"synthetic deb payload\n"
    wrapper = temp / "fake-pi"
    wrapper.write_text(f'#!/bin/sh\nexec /usr/bin/python3 "{ROOT}/tests/fixtures/fake_pi.py" "$@"\n')
    wrapper.chmod(0o700)
    state = temp / "config/dish/state.json"
    state.parent.mkdir(parents=True)
    state.write_text(json.dumps({"appearance": "dark"}))

    class Payload(http.server.BaseHTTPRequestHandler):
        def do_GET(self):
            body = payload if self.path == "/payload.deb" else b"{}"
            self.send_response(200)
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def log_message(self, *args):
            pass

    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Payload)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    origin = f"http://127.0.0.1:{server.server_address[1]}/latest.json"

    pkexec = script(
        temp / "fake-pkexec",
        '''
printf '%s\\n' "$@" > "$FAKE_PKEXEC_LOG"
for last; do :; done
test -f "$last" || { echo missing > "$FAKE_PKEXEC_LOG.missing"; exit 90; }
grep -q password "$FAKE_PKEXEC_LOG" && exit 91
exit "${FAKE_PKEXEC_EXIT:-0}"
''',
    )
    dpkg_query = script(temp / "fake-dpkg-query", 'printf %s "$FAKE_DPKG_VERSION"')
    apt_get = script(temp / "fake-apt-get", "exit 0")

    log = (temp / "dish.log").open("w")
    processes = []

    def cleanup():
        for process in processes:
            if process.poll() is None:
                process.terminate()
                try:
                    process.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    process.kill()
        server.shutdown()

    atexit.register(cleanup)

    def release_file(case, sha):
        path = case / "release.json"
        path.write_text(json.dumps({
            "version": VERSION,
            "name": f"dish-pi_{VERSION}_amd64.deb",
            "url": f"http://127.0.0.1:{server.server_address[1]}/payload.deb",
            "sha256": sha,
            "size": len(payload),
        }))
        return path

    def launch(name, sha, exit_code):
        case = temp / name
        case.mkdir()
        tmp = case / "tmp"
        tmp.mkdir()
        trace = case / "ui.jsonl"
        pkexec_log = case / "pkexec.log"
        env = dict(
            os.environ,
            DISH_PI_BIN=str(wrapper),
            PI_CODING_AGENT_DIR=str(agent),
            XDG_CONFIG_HOME=str(case / "config"),
            XDG_DATA_HOME=str(case / "data"),
            XDG_SESSION_TYPE="x11",
            DISH_NO_UPDATE_CHECK="1",
            DISH_UPDATE_URL=origin,
            DISH_TEST_DEB_UPDATE=str(release_file(case, sha)),
            DISH_TEST_PKEXEC=str(pkexec),
            DISH_TEST_APT_GET=str(apt_get),
            DISH_TEST_DPKG_QUERY=str(dpkg_query),
            DISH_TEST_UI_LOG=str(trace),
            TMPDIR=str(tmp),
            FAKE_PKEXEC_LOG=str(pkexec_log),
            FAKE_PKEXEC_EXIT=str(exit_code),
            FAKE_DPKG_VERSION=VERSION,
        )
        env.pop("WAYLAND_DISPLAY", None)
        env.pop("PI_CODING_AGENT_SESSION_DIR", None)
        process = subprocess.Popen(
            [os.environ.get("DISH_TEST_BIN", str(ROOT / "target/release/dish")), str(project)],
            env=env,
            stdout=log,
            stderr=log,
        )
        processes.append(process)
        return case, tmp, trace, pkexec_log, process

    def events(trace):
        return [item for item in read_events(trace) if item.get("id", "").startswith("update-")]

    def node(trace, identity):
        return next((item for item in events(trace) if item["id"] == identity), None)

    def stop(process):
        process.terminate()
        process.wait(timeout=10)

    digest = hashlib.sha256(payload).hexdigest()

    # Aceite: download → checksum → caixa (falsa) → instalação → pronto.
    case, tmp, trace, pkexec_log, process = launch("accepted", digest, 0)
    wait_for(lambda: node(trace, "update-ready"), "Fluxo assistido não chegou a ready")
    order = [item["id"] for item in events(trace)]
    for expected in [
        "update-downloading",
        "update-verifying",
        "update-awaiting-polkit",
        "update-installing",
        "update-ready",
    ]:
        assert expected in order, f"{expected} ausente: {order}"
    assert order.index("update-downloading") < order.index("update-verifying") < \
        order.index("update-awaiting-polkit") < order.index("update-installing") < \
        order.index("update-ready"), order
    ready = node(trace, "update-ready")["data"]
    assert ready["state"] == "ready" and "Reinicie o Dish" in ready["message"], ready
    assert ready["confirmed"] is True, ready
    args = pkexec_log.read_text().splitlines()
    assert args[1:4] == ["install", "-y", "-q"], args
    assert args[0].endswith("apt-get"), args
    assert args[-1].startswith("/") and args[-1].endswith(f"dish-update-{VERSION}.deb"), args
    assert "sh" not in args and "-c" not in args, args
    assert not list(tmp.glob("dish-update-*.deb")), "temporário ficou depois do sucesso"
    assert not (case / "pkexec.log.missing").exists(), "pkexec não viu o .deb validado"
    stop(process)

    # Cancelamento do polkit: nada instalado, temporário removido, sem ready.
    case, tmp, trace, pkexec_log, process = launch("cancelled", digest, 126)
    wait_for(lambda: node(trace, "update-cancelled"), "Fluxo não registrou cancelamento")
    cancelled = node(trace, "update-cancelled")["data"]
    assert cancelled["message"] == "Instalação cancelada. Nada foi instalado.", cancelled
    assert not node(trace, "update-ready"), "cancelamento virou ready"
    assert not list(tmp.glob("dish-update-*.deb")), "temporário ficou após cancelar"
    stop(process)

    # Checksum divergente: falha antes de qualquer pkexec.
    case, tmp, trace, pkexec_log, process = launch("checksum", "0" * 64, 0)
    wait_for(lambda: node(trace, "update-failed"), "Fluxo não registrou falha de checksum")
    failed = node(trace, "update-failed")["data"]
    assert "checksum" in failed["message"], failed
    assert not pkexec_log.exists(), "pkexec foi chamado com checksum errado"
    assert not list(tmp.glob("dish-update-*.deb")), "temporário ficou após checksum falhar"
    stop(process)

    server.shutdown()
    assert all(process.poll() is not None for process in processes)
