"""Xvfb regression: the content search panel expands and reduces without losing results."""
from pathlib import Path

helper_path = Path(__file__).with_name("desktop_smoke.py")
helpers = helper_path.read_text().split('with tempfile.TemporaryDirectory(prefix="dish-desktop-") as temp:')[0]
exec(compile(helpers, str(helper_path), "exec"))

with tempfile.TemporaryDirectory(prefix="dish-search-expand-") as temporary:
    temp = Path(temporary)
    project = temp / "project"
    project.mkdir()
    (temp / "home").mkdir()
    agent = temp / "agent"
    sessions = agent / "sessions" / "test"
    sessions.mkdir(parents=True)
    session = temp / "session.jsonl"
    session.write_text("\n".join(json.dumps(record) for record in [
        {"type": "session", "cwd": str(project), "id": "synthetic-expand"},
        {"type": "session_info", "name": "Expand"},
    ]) + "\n")
    # O snippet é a linha inteira do arquivo: esta precisa passar dos 520px do
    # painel compacto para o modo ampliado ter o que mostrar.
    long_line = ("contexto longo para o painel de busca " * 12 + "agulhalonga " + "cauda " * 40).strip()
    assert len(long_line) > 400, len(long_line)
    history = temp / "messages.json"
    history.write_text(json.dumps([
        {"role": "user", "content": [{"type": "text", "text": long_line}]},
        # A chamada de ferramenta é só um marco de pintura: quando o grupo de
        # atividade aparece, o histórico do Pi já chegou ao estado da conversa.
        {"role": "assistant", "content": [
            {"type": "toolCall", "id": "expand-history-call", "name": "read",
             "arguments": {"path": "notes.txt"}}]},
    ]))
    wrapper = temp / "fake-pi"
    wrapper.write_text(f'#!/bin/sh\nexec python3 "{ROOT}/tests/fixtures/fake_pi.py" "$@"\n')
    wrapper.chmod(0o700)
    trace = UiTrace(temp / "ui.jsonl")
    env = dict(os.environ, HOME=str(temp / "home"), DISH_PI_BIN=str(wrapper),
               PI_CODING_AGENT_DIR=str(agent), XDG_CONFIG_HOME=str(temp / "config"),
               XDG_DATA_HOME=str(temp / "data"), XDG_SESSION_TYPE="x11",
               DISH_TEST_UI_LOG=str(trace.path),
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

    def search_node():
        node = probe("content-search")
        return node if node and visible_point(node) else None

    def settled():
        node = search_node()
        data = node["data"] if node else None
        if data and data["query"] == "agulhalonga" and not data["loading"]:
            return data
        return None

    def click_probe(identity):
        wait_for(lambda: probe(identity) and visible_point(probe(identity)),
                 f"Probe not painted: {identity}")
        click(window, *visible_point(probe(identity)))

    def history_loaded():
        return trace.matching(lambda node: node["id"].startswith("activity-")
                              and "expand-history-call" in node["data"].get("tools", []))

    window = None
    try:
        wait_for(lambda: find_window(), "Window not created")
        window = find_window()
        prepare_window(window)
        UI_TRACES[window] = trace
        wait_for(lambda: probe("composer-input") and visible_point(probe("composer-input")),
                 "Composer did not render")
        wait_for(history_loaded, "Synthetic history did not reach the transcript")

        chord("Control_L", "Shift_L", "f")
        type_text("agulhalonga")
        data = wait_for(settled, "Content search did not settle with the long line")
        assert data["hits"], "Search returned no hits for the long line"
        assert data["expanded"] is False, f"Panel opened expanded: {data}"
        hits = data["hits"]

        click_probe("content-search-expand")
        wait_for(lambda: (current := settled()) is not None and current["expanded"] is True,
                 "Expand did not mark the panel as expanded")
        assert settled()["hits"] == hits, "Expanding rebuilt the search results"
        assert search_node() is not None, "Panel stopped painting after expanding"

        click_probe("content-search-expand")
        wait_for(lambda: (current := settled()) is not None and current["expanded"] is False,
                 "Reduce did not restore the compact panel")
        assert settled()["hits"] == hits, "Reducing rebuilt the search results"
        assert search_node() is not None, "Panel stopped painting after reducing"
        assert process.poll() is None, (temp / "dish.log").read_text()
        print("Search expand smoke passed: expand/reduce keeps the same hits")
    except Exception:
        screenshot = tempfile.mktemp(prefix="dish-search-expand-failure-", suffix=".png")
        subprocess.run(["import", "-window", str(window) if window else "root", screenshot], check=False)
        print("Search expand failure screenshot:", screenshot)
        if window:
            save_ui_trace(window, "dish-search-expand")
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
