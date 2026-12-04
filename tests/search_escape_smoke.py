"""Xvfb regression: Esc leaves content search from every focus location."""
from pathlib import Path

helper_path = Path(__file__).with_name("desktop_smoke.py")
helpers = helper_path.read_text().split('with tempfile.TemporaryDirectory(prefix="dish-desktop-") as temp:')[0]
exec(compile(helpers, str(helper_path), "exec"))

with tempfile.TemporaryDirectory(prefix="dish-search-escape-") as temporary:
    temp = Path(temporary)
    project = temp / "project"
    project.mkdir()
    (temp / "home").mkdir()
    agent = temp / "agent"
    sessions = agent / "sessions" / "test"
    sessions.mkdir(parents=True)
    session = temp / "session.jsonl"
    session.write_text("\n".join(json.dumps(record) for record in [
        {"type": "session", "cwd": str(project), "id": "synthetic-escape"},
        {"type": "session_info", "name": "Escape"},
        {"type": "message", "message": {"role": "user", "content": [
            {"type": "text", "text": "needle para a busca"}]}},
    ]) + "\n")
    wrapper = temp / "fake-pi"
    wrapper.write_text(f'#!/bin/sh\nexec python3 "{ROOT}/tests/fixtures/fake_pi.py" "$@"\n')
    wrapper.chmod(0o700)
    trace = UiTrace(temp / "ui.jsonl")
    log_path = temp / "events.jsonl"
    env = dict(os.environ, HOME=str(temp / "home"), DISH_PI_BIN=str(wrapper),
               PI_CODING_AGENT_DIR=str(agent), XDG_CONFIG_HOME=str(temp / "config"),
               XDG_DATA_HOME=str(temp / "data"), DISH_FAKE_PI_LOG=str(log_path),
               XDG_SESSION_TYPE="x11", DISH_TEST_UI_LOG=str(trace.path))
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

    def search_open():
        return probe("content-search") is not None

    def settings_open():
        return probe("settings-page") is not None

    def click_probe(identity):
        wait_for(lambda: probe(identity) and visible_point(probe(identity)),
                 f"Probe not painted: {identity}")
        click(window, *visible_point(probe(identity)))

    def open_search():
        chord("Control_L", "Shift_L", "f")
        wait_for(search_open, "Content search did not open")

    def escape_closes(label):
        press("Escape")
        wait_for(lambda: not search_open(), f"Escape did not close search: {label}")
        assert process.poll() is None, (temp / "dish.log").read_text()

    window = None
    try:
        wait_for(lambda: find_window(), "Window not created")
        window = find_window()
        prepare_window(window)
        UI_TRACES[window] = trace
        wait_for(lambda: probe("composer-input") and visible_point(probe("composer-input")),
                 "Composer did not render")

        # Campo de busca: o binding local e o interceptor devem convergir.
        open_search()
        escape_closes("search field")

        # Composer/transcript: o escape global não pode virar no-op.
        open_search()
        click_probe("composer-input")
        escape_closes("composer focus")

        # Barra lateral: foco fora da árvore do estado da conversa.
        open_search()
        chord("Control_L", "l")
        escape_closes("prompt focus")

        # Configurações abertas: o gate de abertura não vale para o fechamento.
        open_search()
        click_probe("rail-settings")
        wait_for(settings_open, "Settings did not open over search")
        frame = trace.generation
        escape_closes("settings focus")
        # O próximo Esc precisa de um quadro já pintado sem o painel: o foco
        # das configurações é decidido durante a renderização seguinte.
        wait_for(lambda: trace.generation > frame + 1, "Window did not repaint after closing search")
        press("Escape")
        wait_for(lambda: not settings_open(), "Escape did not close settings afterwards", timeout=20)

        print("Search escape smoke passed: field, composer, prompt and settings focus")
    except Exception:
        screenshot = tempfile.mktemp(prefix="dish-search-escape-failure-", suffix=".png")
        subprocess.run(["import", "-window", str(window) if window else "root", screenshot], check=False)
        print("Search escape failure screenshot:", screenshot)
        if window:
            save_ui_trace(window, "dish-search-escape")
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
