"""Xvfb UI test: socket de controle da instância viva (#176, fase 2b).

Tudo contra o app real com Fake Pi e nenhum teclado: `settings_open` abre as
Configurações na seção pedida, `preferences_set` altera preferências com a
mesma persistência dos toggles, chamadas inválidas não escrevem nada e
`session_new` abre a sessão na janela já aberta. O token do socket nunca
aparece em mensagem de falha.
"""
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
import socket
import threading
import unicodedata
helper_path = Path(__file__).with_name("desktop_smoke.py")
helpers = helper_path.read_text().split('with tempfile.TemporaryDirectory(prefix="dish-desktop-") as temp:')[0]
exec(compile(helpers, str(helper_path), "exec"))


class RegistryHandler(BaseHTTPRequestHandler):
    """Local npm-metadata stub: never reaches the real registry during a smoke."""

    def do_GET(self):
        body = json.dumps({
            "name": "@earendil-works/pi-coding-agent",
            "version": "0.84.5",
        }).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *_args):
        pass


registry = ThreadingHTTPServer(("127.0.0.1", 0), RegistryHandler)
threading.Thread(target=registry.serve_forever, daemon=True).start()

with tempfile.TemporaryDirectory(prefix="dish-control-") as temporary:
    temp = Path(temporary)
    pasta_b = temp / "pasta-b"
    pasta_b.mkdir()
    (temp / "home").mkdir()
    (temp / "runtime").mkdir()
    wrapper = temp / "fake-pi"
    wrapper.write_text(f'#!/bin/sh\nexec /usr/bin/python3 "{ROOT}/tests/fixtures/fake_pi.py" "$@"\n')
    wrapper.chmod(0o700)
    trace = UiTrace(temp / "ui.jsonl")
    log_path = temp / "events.jsonl"
    session = temp / "session.jsonl"
    session.write_text(json.dumps({"type": "session", "cwd": str(temp), "id": "control-test"}) + "\n")
    control_sock = temp / "control.sock"
    token_path = control_sock.with_suffix(".token")
    env = dict(os.environ, HOME=str(temp / "home"), DISH_PI_BIN=str(wrapper),
               PI_CODING_AGENT_DIR=str(temp / "agent"),
               XDG_CONFIG_HOME=str(temp / "config"), XDG_DATA_HOME=str(temp / "data"),
               XDG_STATE_HOME=str(temp / "state"), XDG_RUNTIME_DIR=str(temp / "runtime"),
               DISH_FAKE_PI_LOG=str(log_path), XDG_SESSION_TYPE="x11",
               DISH_TEST_UI_LOG=str(trace.path),
               DISH_CONTROL_SOCKET=str(control_sock),
               DISH_PI_REGISTRY_URL=f"http://127.0.0.1:{registry.server_port}/latest")
    env.pop("WAYLAND_DISPLAY", None)
    env.pop("PI_CODING_AGENT_SESSION_DIR", None)
    # A aparência segue o desktop por padrão; fixa o escuro como nos demais smokes.
    (temp / "config/dish").mkdir(parents=True, exist_ok=True)
    state_path = temp / "config/dish/state.json"
    state_path.write_text(json.dumps({"appearance": "dark"}))
    log = open(temp / "dish.log", "w")

    process = subprocess.Popen([os.environ.get("DISH_TEST_BIN", str(ROOT / "target/release/dish")), "--session", str(session), str(temp)],
                               env=env, stdout=log, stderr=log)
    window = None
    stored_token = {"value": None}

    def events():
        return [json.loads(line) for line in log_path.read_text().splitlines()] if log_path.exists() else []

    def commands(kind):
        return [entry for entry in events() if entry.get("command", {}).get("type") == kind]

    def probe_data(identity):
        node = trace.node(identity)
        return node["data"] if node else None

    def poll_probe(identity):
        # Sem WM no Xvfb, pedir um novo quadro a cada sondagem: é o que faz a
        # janela pintar nos smokes vizinhos (references/ui-smoke-authoring.md).
        if window:
            expose_window(window)
            node = trace.node(identity)
            if node and visible_point(node):
                return node["data"]
            return None
        return probe_data(identity)

    def saved_state():
        # A escrita das preferências é assíncrona e atômica; ler no meio pode
        # ver o arquivo antigo ou sumido por um instante.
        try:
            return json.loads(state_path.read_text())
        except (FileNotFoundError, json.JSONDecodeError):
            return {}

    def control(method, params=None, token=None):
        payload = {"token": token if token is not None else stored_token["value"],
                   "method": method, "params": params or {}}
        client = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        client.settimeout(10)
        try:
            client.connect(str(control_sock))
            client.sendall((json.dumps(payload) + "\n").encode())
            data = b""
            while b"\n" not in data:
                chunk = client.recv(65536)
                if not chunk:
                    break
                data += chunk
        finally:
            client.close()
        assert data, f"Socket de controle encerrou sem responder a {method}"
        return json.loads(data.splitlines()[0].decode())

    def assert_ok(response, label):
        assert response.get("ok") is True, f"{label} recusado: {response.get('error')}"

    def assert_refused(response, label, error=None):
        assert response.get("ok") is False, f"{label} devia ser recusado, veio ok"
        if error is not None:
            assert response.get("error") == error, f"{label}: erro inesperado"

    def wait_settings_section(section):
        def ready():
            data = poll_probe("settings-page")
            return data if data and data.get("section") == section else None
        return wait_for(ready, f"Configurações não abriu na seção {section}", timeout=30)

    try:
        wait_for(lambda: find_window(), "Window not created", timeout=30)
        window = find_window()
        UI_TRACES[window] = trace
        prepare_window(window)
        wait_for(lambda: commands("get_messages"), "Fake session not initialized", timeout=30)
        x11.XSetInputFocus(display, window, 1, 0)
        x11.XFlush(display)
        wait_for(lambda: poll_probe("nav-list"), "Lista de navegação não foi pintada", timeout=30)

        wait_for(lambda: control_sock.exists() and token_path.exists(),
                 "Socket de controle ou token não apareceram", timeout=30)
        stored_token["value"] = token_path.read_text().strip()
        assert stored_token["value"], "Token do socket de controle vazio"

        # settings_open: abre as Configurações sem teclado, na seção pedida.
        assert_ok(control("settings_open", {"section": "about"}), "settings_open about")
        wait_settings_section("about")
        assert_ok(control("settings_open", {"section": "app"}), "settings_open app")
        wait_settings_section("app")

        # preferences_set: mesma persistência e mesmo espelho na tela aberta.
        assert_ok(control("preferences_set", {"name": "show_thinking", "value": False}),
                  "preferences_set show_thinking")
        wait_for(lambda: saved_state().get("show_thinking") is False,
                 "show_thinking não persistiu em state.json", timeout=30)

        def thinking_mirrored():
            data = poll_probe("settings-page")
            return data if data and data.get("options", [None] * 6)[2] is False else None

        wait_for(thinking_mirrored, "Espelho de show_thinking não acompanhou na tela", timeout=30)
        assert_ok(control("preferences_set", {"name": "completion_sound_volume", "value": 35}),
                  "preferences_set completion_sound_volume")
        wait_for(lambda: saved_state().get("completion_sound_volume") == 35,
                 "completion_sound_volume não persistiu em state.json", timeout=30)

        def volume_mirrored():
            data = poll_probe("settings-page")
            return data if data and data.get("sound_volume") == 35 else None

        wait_for(volume_mirrored, "Espelho do volume não acompanhou na tela", timeout=30)

        # Chamadas inválidas: recusadas e sem escrever nada.
        before = saved_state()
        assert_refused(control("settings_open", {"section": "app"}, token="token-errado-de-teste"),
                       "token errado", "Token inválido.")
        assert_refused(control("metodo_nope", {}), "método desconhecido", "Método desconhecido.")
        assert_refused(control("settings_open", {"section": "desconhecida"}),
                       "seção desconhecida", "Seção desconhecida.")
        assert_refused(control("preferences_set", {"name": "desconhecida", "value": True}),
                       "preferência desconhecida", "Preferência desconhecida.")
        assert_refused(control("preferences_set", {"name": "show_thinking", "value": "sim"}),
                       "valor de tipo errado", "Valor inválido para show_thinking.")
        time.sleep(1)
        assert saved_state() == before, "Chamada inválida alterou state.json"

        # session_new: sessão nova na janela existente, com prompt inicial.
        assert_ok(control("session_new", {"cwd": str(pasta_b), "prompt": "começa aqui"}),
                  "session_new")
        expected_cwd = str(pasta_b.resolve())

        def prompt_arrived():
            for entry in events():
                command = entry.get("command", {})
                if (entry.get("cwd") == expected_cwd and command.get("type") == "prompt"
                        and command.get("message") == "começa aqui"):
                    return entry
            return None

        wait_for(prompt_arrived, "Prompt inicial não chegou ao Pi da pasta B", timeout=30)

        def project_listed():
            data = poll_probe("nav-list")
            if not data:
                return None
            for project in data.get("projects", []):
                if str(Path(project).resolve()) == expected_cwd:
                    return data
            return None

        wait_for(project_listed, "Projeto da pasta B não apareceu na navegação", timeout=30)
        print("Control socket smoke passed", flush=True)
    except Exception:
        print("settings-page probe:", poll_probe("settings-page") if window else None, flush=True)
        print("nav-list probe:", poll_probe("nav-list") if window else None, flush=True)
        print("ui trace:", trace.path, trace.path.stat().st_size if trace.path.exists() else "missing",
              sorted(trace.poll().keys()), flush=True)
        if window:
            attributes = XWindowAttributes()
            if x11.XGetWindowAttributes(display, window, ctypes.byref(attributes)):
                print("window size:", attributes.width, attributes.height, flush=True)
        print((temp / "dish.log").read_text(), flush=True)
        raise
    finally:
        process.terminate()
        try:
            process.wait(timeout=5)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()
        log.close()
        registry.shutdown()
        for pid in {entry["pid"] for entry in events() if "pid" in entry}:
            try:
                os.kill(pid, 15)
            except ProcessLookupError:
                pass
