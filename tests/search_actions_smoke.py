"""Xvfb regression: row actions, painted navigation and drawn empty state (#179)."""
from pathlib import Path

helper_path = Path(__file__).with_name("desktop_smoke.py")
helpers = helper_path.read_text().split('with tempfile.TemporaryDirectory(prefix="dish-desktop-") as temp:')[0]
exec(compile(helpers, str(helper_path), "exec"))

with tempfile.TemporaryDirectory(prefix="dish-search-actions-") as temporary:
    temp = Path(temporary)
    project = temp / "project"
    project.mkdir()
    (temp / "home").mkdir()
    agent = temp / "agent"
    sessions = agent / "sessions" / "test"
    sessions.mkdir(parents=True)
    session = temp / "session.jsonl"
    session.write_text("\n".join(json.dumps(record) for record in [
        {"type": "session", "cwd": str(project), "id": "synthetic-actions"},
        {"type": "session_info", "name": "Ações"},
    ]) + "\n")
    # Sessão salva na mesma pasta: a busca de projeto pinta dois grupos.
    archive = sessions / "archive-actions.jsonl"
    archive.write_text("\n".join(json.dumps(record) for record in [
        {"type": "session", "cwd": str(project), "id": "synthetic-actions-archive"},
        {"type": "session_info", "name": "Arquivo ações"},
        {"type": "message", "message": {"role": "assistant", "content": [
            {"type": "text", "text": "memória arquivada com agulha-um no texto"}]}},
        {"type": "message", "message": {"role": "assistant", "content": [
            {"type": "text", "text": "segunda memória com agulha-dois"}]}},
    ]) + "\n")
    # Histórico da sessão viva: duas mensagens com a agulha e uma chamada de
    # ferramenta que serve de marco de pintura (activity-*).
    history = temp / "messages.json"
    history.write_text(json.dumps([
        {"role": "user", "content": [{"type": "text", "text": "pergunta com agulha-alfa"}]},
        {"role": "assistant", "content": [{"type": "text", "text": "resposta sem a palavra"}]},
        {"role": "user", "content": [{"type": "text", "text": "outra linha com agulha-beta"}]},
        {"role": "assistant", "content": [
            {"type": "toolCall", "id": "actions-history-call", "name": "read",
             "arguments": {"path": "notes.txt"}}]},
    ]))
    wrapper = temp / "fake-pi"
    wrapper.write_text(f'#!/bin/sh\nexec python3 "{ROOT}/tests/fixtures/fake_pi.py" "$@"\n')
    wrapper.chmod(0o700)
    trace = UiTrace(temp / "ui.jsonl")
    log_path = temp / "events.jsonl"
    env = dict(os.environ, HOME=str(temp / "home"), DISH_PI_BIN=str(wrapper),
               PI_CODING_AGENT_DIR=str(agent), XDG_CONFIG_HOME=str(temp / "config"),
               XDG_DATA_HOME=str(temp / "data"), DISH_FAKE_PI_LOG=str(log_path),
               XDG_SESSION_TYPE="x11", DISH_TEST_UI_LOG=str(trace.path),
               DISH_FAKE_METADATA_HISTORY=str(history))
    env.pop("WAYLAND_DISPLAY", None)
    env.pop("PI_CODING_AGENT_SESSION_DIR", None)
    log = open(temp / "dish.log", "w")
    (temp / "config/dish").mkdir(parents=True, exist_ok=True)
    (temp / "config/dish/state.json").write_text(json.dumps({"appearance": "dark"}))

    process = subprocess.Popen(
        [os.environ.get("DISH_TEST_BIN", str(ROOT / "target/debug/dish")),
         "--session", str(session), str(project)],
        env=env, stdout=log, stderr=log)

    def probe(identity):
        return trace.node(identity)

    def wait_probe(identity, description=None, timeout=10):
        def ready():
            # Sem WM o primeiro quadro não chega sozinho: cada poll pede expose.
            expose_window(window)
            node = probe(identity)
            if node and visible_point(node):
                return node
            return None
        return wait_for(ready, description or f"Probe not painted: {identity}", timeout)

    def poll_until(predicate, description, timeout=10):
        # Sem WM o quadro seguinte precisa ser provocado; todos os waits do
        # roteiro passam por aqui, não só o primeiro probe.
        def ready():
            expose_window(window)
            return predicate()
        return wait_for(ready, description, timeout)

    def search_data():
        node = probe("content-search")
        return node["data"] if node and visible_point(node) else None

    def settled(query):
        data = search_data()
        if data and not data["loading"] and data["query"] == query:
            return data
        return None

    def click_probe(identity):
        node = wait_probe(identity)
        click(window, *visible_point(node))

    def prompt_count():
        return sum(event.get("command", {}).get("type") == "prompt"
                   for event in read_events(log_path))

    def clipboard_or_none():
        try:
            return clipboard_text()
        except AssertionError:
            return None

    def set_clipboard(text):
        # O xclip fica dono da seleção até o app copiar por cima; -quiet só
        # silencia o output, não desanexa o processo. Por isso devolvemos o
        # holder vivo (run/wait bloqueariam aqui) e quem chama o mantém.
        holder = subprocess.Popen(["xclip", "-selection", "clipboard", "-in", "-quiet"],
                                  stdin=subprocess.PIPE, stdout=subprocess.DEVNULL,
                                  stderr=subprocess.DEVNULL)
        holder.stdin.write(text.encode())
        holder.stdin.close()
        poll_until(lambda: clipboard_or_none() == text, "Sentinel was not placed on the clipboard")
        return holder

    def history_loaded():
        return trace.matching(lambda node: node["id"].startswith("activity-")
                              and "actions-history-call" in node["data"].get("tools", []))

    def project_results():
        data = settled("agulha")
        if data and data["hits"] and len(data["groups"]) >= 2:
            return data
        return None

    window = None
    try:
        wait_for(lambda: find_window(), "Window not created")
        window = find_window()
        prepare_window(window)
        UI_TRACES[window] = trace
        wait_probe("composer-input", "Composer did not render")
        poll_until(history_loaded, "Synthetic history did not reach the transcript")
        prompts_before_actions = prompt_count()

        # 1. Busca de projeto com dois grupos e sem bloco de vazio.
        chord("Control_L", "Shift_L", "f")
        type_text("agulha")
        data = poll_until(project_results, "Project search did not return two groups", timeout=30)
        assert probe("content-search-empty") is None, "empty state painted with results"

        # 2. Com a lista no topo e sem seleção, recolher o grupo 0 esconde suas
        #    linhas sem mexer numa seleção que não existe.
        assert data["selected"] is None
        assert data["groups"][0]["collapsed"] is False
        click_probe("content-search-group-0")

        def group_zero_collapsed():
            current = settled("agulha")
            if current and current["groups"][0]["collapsed"]:
                return current
            return None

        collapsed = poll_until(group_zero_collapsed, "Group 0 did not collapse")
        assert len(collapsed["visible"]) == \
            len(collapsed["hits"]) - collapsed["groups"][0]["count"], \
            f"visible={collapsed['visible']} hits={len(collapsed['hits'])} " \
            f"count={collapsed['groups'][0]['count']}"
        assert collapsed["selected"] is None, \
            f"collapse created a selection: {collapsed['selected']!r}"

        # 3. Tab seleciona o primeiro item pintado e anda só por ele: o grupo
        #    recolhido não entra na rotação.
        visible = list(collapsed["visible"])
        assert visible, f"visible list is empty: {collapsed}"
        press("Tab")
        poll_until(lambda: (current := settled("agulha"))
                   and current["selected"] == current["visible"][0],
                   "Tab did not select the first painted hit")
        data = settled("agulha")
        selected = data["selected"]
        assert selected == visible[0], f"Tab selected {selected!r}, expected {visible[0]!r}"
        for _ in range(3):
            previous_selected = settled("agulha")["selected"]
            press("Tab")
            poll_until(lambda: (current := settled("agulha")) is not None
                       and current["selected"] is not None
                       and (current["selected"] != previous_selected
                            or len(current["visible"]) == 1),
                       "Tab did not advance the painted selection")
            current = settled("agulha")
            assert current["selected"] in current["visible"], \
                f"Tab reached a hidden hit: {current['selected']!r}"

        # 4. Copiar pelo controle da linha: clipboard + rótulo, sem abrir.
        data = settled("agulha")
        selected = data["selected"]
        snippet = data["hits"][selected]["snippet"]
        click_probe(f"content-search-copy-{selected}")
        poll_until(lambda: (current := settled("agulha")) and current["copied"] == selected,
                 "Copy did not mark the selected row")
        poll_until(lambda: (current := probe(f"content-search-copy-{selected}"))
                 and current["data"]["copied"] and current["data"].get("label") == "Copiado",
                 "Copy label did not change to Copiado")
        poll_until(lambda: clipboard_or_none() == snippet,
                 f"Clipboard is not the snippet: {clipboard_or_none()!r}")
        assert search_data() is not None, "Copy closed the search panel"
        assert prompt_count() == prompts_before_actions, "Copy started a Pi prompt"

        # 5. Alt+C copia a seleção mesmo com o clipboard com outro dono.
        sentinel = "sentinela-do-smoke-acoes"
        sentinel_holder = set_clipboard(sentinel)
        chord("Alt_L", "c")
        poll_until(lambda: clipboard_or_none() == snippet, "Alt+C did not copy the selected snippet")
        assert search_data() is not None, "Alt+C closed the search panel"

        # 6. Abrir pelo controle da linha fecha o painel sem prompt novo.
        selected = settled("agulha")["selected"]
        assert selected is not None
        click_probe(f"content-search-open-{selected}")
        poll_until(lambda: search_data() is None, "Open control did not close the panel")
        assert prompt_count() == prompts_before_actions, "Open control started a Pi prompt"

        # 7. Estado vazio desenhado: teclas não selecionam, não abrem, não copiam.
        chord("Control_L", "Shift_L", "f")
        poll_until(lambda: search_data() is not None, "Content search did not reopen")
        type_text("zzzz-sem-resultado")

        def empty_results():
            current = settled("zzzz-sem-resultado")
            if current and current["hits"] == []:
                return current
            return None

        empty = poll_until(empty_results, "Empty search did not settle without hits")
        assert empty["visible"] == [], f"empty search still has painted hits: {empty['visible']}"
        empty_node = wait_probe("content-search-empty", "Drawn empty state is missing")
        assert empty_node["data"]["query"] == "zzzz-sem-resultado", empty_node["data"]
        sentinel_holder = set_clipboard(sentinel)
        press("Tab")
        press("Return")
        chord("Alt_L", "c")
        # Teclas sem alvo são no-op: não há estado novo para esperar, então o
        # smoke amostra um intervalo curto provando que nada mudou.
        deadline = time.monotonic() + 0.6
        while time.monotonic() < deadline:
            expose_window(window)
            assert search_data() is not None, "Empty-state keys closed the panel"
            assert clipboard_or_none() == sentinel, "Empty-state keys wrote to the clipboard"
            assert prompt_count() == prompts_before_actions, "Empty-state keys started a Pi prompt"
            time.sleep(0.05)
        press("Escape")
        poll_until(lambda: search_data() is None, "Escape did not close the empty search")

        assert process.poll() is None, (temp / "dish.log").read_text()
        print("Search actions smoke passed: copy/open, collapsed navigation, empty state")
    except Exception:
        screenshot = tempfile.mktemp(prefix="dish-search-actions-failure-", suffix=".png")
        subprocess.run(["import", "-window", str(window) if window else "root", screenshot], check=False)
        print("Search actions failure screenshot:", screenshot)
        if window:
            save_ui_trace(window, "dish-search-actions")
        print((temp / "dish.log").read_text())
        raise
    finally:
        if process.poll() is None:
            process.terminate()
            try:
                process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait()
        log.close()