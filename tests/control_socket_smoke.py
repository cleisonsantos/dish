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
    # Sessão salva numa raiz de descoberta (PI_CODING_AGENT_DIR já é temp/agent):
    # é ela que a ferramenta session_trash manda para a lixeira.
    saved_dir = temp / "agent/sessions/control"
    saved_dir.mkdir(parents=True, exist_ok=True)
    saved = saved_dir / "control-saved.jsonl"
    saved.write_text(
        json.dumps({"type": "session", "cwd": str(temp), "id": "control-saved"}) + "\n" +
        json.dumps({"type": "session_info", "name": "control-trash"}) + "\n")
    control_sock = temp / "control.sock"
    token_path = control_sock.with_suffix(".token")
    # Sem check diário de update: ele persiste last_update_etag de forma
    # assíncrona em state.json, o que não é o que este smoke mede.
    env = dict(os.environ, HOME=str(temp / "home"), DISH_PI_BIN=str(wrapper),
               DISH_NO_UPDATE_CHECK="1",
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

    def poll_probe(identity):
        # A janela já recebeu o Expose inicial em `prepare_window`; a partir daí
        # o loop de refresh do GPUI redesenha sozinho quando o estado suja.
        # Repetir `XClearArea` a cada sondagem (20 Hz) inunda o event loop X11:
        # cada Expose pinta um quadro síncrono e, com render lento (llvmpipe no
        # CI), o loop nunca volta a ocioso para drenar as tarefas de foreground
        # — inclusive o handler do socket de controle. Por isso aqui só se lê
        # o trace; quem pede o primeiro quadro é `prepare_window`.
        node = trace.node(identity)
        if node and visible_point(node):
            return node["data"]
        return None

    def saved_state():
        # A escrita das preferências é assíncrona e atômica; ler no meio pode
        # ver o arquivo antigo ou sumido por um instante.
        try:
            return json.loads(state_path.read_text())
        except (FileNotFoundError, json.JSONDecodeError):
            return {}

    def control(method, params=None, token=None, timeout=10):
        payload = {"token": token if token is not None else stored_token["value"],
                   "method": method, "params": params or {}}
        client = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        client.settimeout(timeout)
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
        assert stored_token["value"] not in json.dumps(response), "Token vazio em mensagem de falha"

    def nav_agent_count(data):
        agent = data.get("agent", [])
        titles = data.get("titles", [])
        assert len(agent) == len(titles), \
            f"Probe agent desalinhado de titles: {len(agent)} != {len(titles)}"
        return sum(1 for marked in agent if marked)

    trash_reply = {}

    def trash_thread(path):
        """session_trash numa thread: a chamada espera a decisão na janela."""
        def run():
            trash_reply["response"] = control("session_trash", {"path": path}, timeout=60)
        thread = threading.Thread(target=run, daemon=True)
        thread.start()
        return thread

    def confirm_probe_data():
        data = poll_probe("session-delete-confirm")
        return data if data and data.get("path") == str(saved) else None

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
        before_new = wait_for(lambda: poll_probe("nav-list"),
                              "Lista de navegação não apareceu antes de session_new", timeout=30)
        assert nav_agent_count(before_new) == 0, \
            f"Sessão humana (--session) foi marcada como criada pelo agente: {before_new.get('agent')}"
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

        def agent_marked_after_new():
            data = poll_probe("nav-list")
            if not data:
                return None
            return data if nav_agent_count(data) >= 1 else None

        after_new = wait_for(agent_marked_after_new,
                             "Sessão criada por session_new não ganhou a marca do agente",
                             timeout=30)
        assert nav_agent_count(after_new) == 1, \
            f"session_new devia marcar exatamente 1 sessão do agente, veio {after_new.get('agent')}"

        # sessions_create: lote de 3 sessões em série, cada uma com prompt
        # inicial na sua pasta, e a resposta só sai quando o lote termina.
        lote_dir = [temp / "lote-1", temp / "lote-2", temp / "lote-3"]
        lote_prompts = ["lote um", "lote dois", "lote três"]
        for folder in lote_dir:
            folder.mkdir()
        expected_lote = [(str(folder.resolve()), prompt)
                         for folder, prompt in zip(lote_dir, lote_prompts)]
        before_batch = wait_for(lambda: poll_probe("nav-list"),
                                "Lista de navegação sumiu antes do lote", timeout=30)
        before_batch_projects = before_batch.get("projects", [])
        before_batch_agent = nav_agent_count(before_batch)
        assert before_batch_agent == 1, \
            f"Antes do lote devia haver 1 sessão do agente, veio {before_batch.get('agent')}"
        response = control("sessions_create", {"sessions": [
            {"cwd": str(folder), "prompt": prompt}
            for folder, prompt in zip(lote_dir, lote_prompts)
        ]}, timeout=60)
        assert_ok(response, "sessions_create")
        lote_result = response.get("result") or {}
        assert lote_result.get("count") == 3, f"Contagem errada no lote: {lote_result}"
        assert len(lote_result.get("created", [])) == 3, f"Criadas não listadas: {lote_result}"
        assert lote_result.get("failed") == [], f"Lote teve falhas: {lote_result}"

        def batch_prompts_arrived():
            entries = events()
            for expected_cwd, expected_prompt in expected_lote:
                if not any(
                    entry.get("cwd") == expected_cwd
                    and entry.get("command", {}).get("type") == "prompt"
                    and entry.get("command", {}).get("message") == expected_prompt
                    for entry in entries
                ):
                    return None
            return entries

        wait_for(batch_prompts_arrived,
                 "Prompts iniciais do lote não chegaram aos Pi das pastas", timeout=30)

        def batch_projects_listed():
            data = poll_probe("nav-list")
            if not data:
                return None
            listed = {str(Path(project).resolve()) for project in data.get("projects", [])}
            if not all(expected_cwd in listed for expected_cwd, _ in expected_lote):
                return None
            if len(data.get("projects", [])) != len(before_batch_projects) + 3:
                return None
            return data

        wait_for(batch_projects_listed,
                 "Projetos do lote não apareceram na navegação", timeout=30)

        def batch_agent_marked():
            data = poll_probe("nav-list")
            if not data:
                return None
            return data if nav_agent_count(data) >= before_batch_agent + 3 else None

        after_batch = wait_for(batch_agent_marked,
                               "Sessões do lote não ganharam a marca do agente", timeout=30)
        after_batch_agent = nav_agent_count(after_batch)
        assert after_batch_agent == before_batch_agent + 3, \
            f"Lote devia marcar 3 sessões novas do agente, veio {after_batch.get('agent')}"
        assert after_batch_agent == 4, \
            f"Depois do lote deviam existir 4 sessões do agente, veio {after_batch.get('agent')}"

        # Lotes inválidos: recusa clara e nenhuma sessão aberta.
        assert_refused(control("sessions_create", {"sessions": [
            {"cwd": str(temp / f"lote-extra-{index}")} for index in range(5)
        ]}), "lote com 5 sessões", "Envie de 1 a 4 sessões por pedido.")
        assert_refused(control("sessions_create", {"sessions": []}),
                       "lote vazio", "Envie de 1 a 4 sessões por pedido.")
        assert_refused(control("sessions_create", {"sessions": [{"prompt": "sem pasta"}]}),
                       "item sem cwd", "Parâmetro sessions inválido.")
        before_invalid = poll_probe("nav-list")
        assert before_invalid is not None, "nav-list sumiu antes das chamadas inválidas"
        missing_batch_dir = temp / "lote-inexistente"
        response = control("sessions_create", {"sessions": [{"cwd": str(missing_batch_dir)}]},
                           timeout=10)
        assert_refused(response, "item com pasta inexistente")
        error = response.get("error", "")
        assert "pasta" in error and str(missing_batch_dir) in error, \
            f"Erro de pasta inexistente pouco claro: {response}"
        time.sleep(0.5)
        after_invalid = poll_probe("nav-list")
        assert after_invalid is not None, "nav-list sumiu depois das chamadas inválidas"
        assert after_invalid.get("projects") == before_invalid.get("projects"), \
            "Chamada inválida do lote mudou os projetos da navegação"
        assert len(after_invalid.get("titles", [])) == len(before_invalid.get("titles", [])), \
            "Chamada inválida do lote abriu sessão nova"

        # session_trash: o catálogo descobriu a sessão salva control-trash.
        def trash_listed():
            data = poll_probe("nav-list")
            return data if data and "control-trash" in data.get("titles", []) else None

        wait_for(trash_listed, "Sessão salva control-trash não apareceu na navegação", timeout=30)

        # Cancelar: o modal abre, Esc devolve o foco e nada muda em disco.
        thread = trash_thread(str(saved))
        def confirm_modal_saved():
            data = confirm_probe_data()
            return data if data and data.get("live") is False else None
        wait_for(confirm_modal_saved, "Modal de confirmação não abriu para a sessão salva", timeout=30)
        chord("Escape")
        wait_for(lambda: poll_probe("session-delete-confirm") is None,
                 "Modal de confirmação não fechou após Esc", timeout=30)
        thread.join(timeout=60)
        response = trash_reply.get("response") or {}
        assert response.get("ok") is False, f"session_trash cancelado devia falhar, veio {response}"
        assert "cancelada" in response.get("error", ""), f"Erro de cancelamento inesperado: {response}"
        assert_refused(response, "session_trash cancelado")
        assert saved.exists(), "Cancelar moveu o arquivo para a lixeira"
        trash_dir = temp / "data/dish/trash"
        assert not any(trash_dir.glob("*.jsonl")), "Cancelar moveu um .jsonl para a lixeira"

        # Confirmar: Tab seleciona a ação destrutiva, Enter confirma; a resposta
        # sai quando o arquivo já está na lixeira e o "Desfazer" está na tela.
        thread = trash_thread(str(saved))
        wait_for(confirm_probe_data, "Modal de confirmação não abriu de novo", timeout=30)
        chord("Tab")
        chord("Return")
        thread.join(timeout=60)
        response = trash_reply.get("response") or {}
        assert response.get("ok") is True, f"session_trash confirmado falhou: {response.get('error')}"
        result = response.get("result") or {}
        assert result.get("path") == str(saved), f"Caminho original diferente na resposta: {result}"
        assert result.get("undo") is True, f"Desfazer não sinalizado: {result}"
        trashed = result.get("trashed")
        assert trashed and Path(trashed).exists(), f"Arquivo não está na lixeira: {result}"
        assert Path(trashed).is_relative_to(trash_dir), f"Arquivo fora da lixeira do Dish: {trashed}"
        assert Path(str(trashed)).with_suffix(".json").exists(), f"Metadados da lixeira ausentes: {trashed}"
        assert stored_token["value"] not in json.dumps(response), "Token vazio em mensagem de sucesso"
        wait_for(lambda: not saved.exists(), "Arquivo original não saiu do lugar", timeout=30)
        def undo_visible():
            data = poll_probe("frame")
            return data if data and data.get("undo_sessions") == 1 else None
        wait_for(undo_visible, "Desfazer (undo_sessions=1) não apareceu no probe", timeout=30)

        # Pedidos inválidos: erro claro, nenhum modal abriu, nada em disco.
        response = control("session_trash", {"path": str(temp / "nao-existe.jsonl")})
        assert response.get("ok") is False and "Sessão não encontrada" in response.get("error", ""), \
            f"Sessão inexistente devia ser recusada: {response}"
        response = control("session_trash", {"path": str(saved), "extra": 1})
        assert response.get("ok") is False and response.get("error") == "Parâmetro desconhecido.", \
            f"Chave extra devia ser recusada: {response}"
        response = control("session_trash", {})
        assert response.get("ok") is False and response.get("error") == "Parâmetro path inválido.", \
            f"Path ausente devia ser recusado: {response}"
        assert poll_probe("session-delete-confirm") is None, "Pedido inválido abriu o modal"

        print("Control socket smoke passed", flush=True)
    except Exception as error:
        print("failure:", repr(error), flush=True)
        print("settings-page probe:", poll_probe("settings-page") if window else None, flush=True)
        print("nav-list probe:", poll_probe("nav-list") if window else None, flush=True)
        print("session-delete-confirm probe:",
              poll_probe("session-delete-confirm") if window else None, flush=True)
        print("trash thread reply:", trash_reply.get("response"), flush=True)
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
