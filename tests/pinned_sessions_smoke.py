"""Xvfb UI test: fixar uma sessão no topo do grupo e sobreviver ao restart.

Duas sessões salvas na mesma pasta, com mtime diferente: beta (mais nova)
aparece primeiro. O item "Fixar sessão" do menu de ações de alfa precisa movê-la
para o topo, gravar `pinned_sessions` no state.json e manter a ordem após reabrir.
Desafixar devolve a ordem por atividade.
"""
from pathlib import Path

helper_path = Path(__file__).with_name("desktop_smoke.py")
helpers = helper_path.read_text().split('with tempfile.TemporaryDirectory(prefix="dish-desktop-") as temp:')[0]
exec(compile(helpers, str(helper_path), "exec"))

with tempfile.TemporaryDirectory(prefix="dish-pin-") as temporary:
    temp = Path(temporary)
    project = temp / "proj"
    project.mkdir()
    agent = temp / "agent"
    sessions = agent / "sessions" / "test"
    sessions.mkdir(parents=True)
    now = time.time()
    paths = {}
    for name, age in (("alfa", 3600), ("beta", 0)):
        path = sessions / f"{name}.jsonl"
        path.write_text(json.dumps({"type": "session", "cwd": str(project), "id": name}) + "\n"
                        + json.dumps({"type": "session_info", "name": name}) + "\n")
        os.utime(path, (now - age, now - age))
        paths[name] = path
    wrapper = temp / "fake-pi"
    wrapper.write_text(f'#!/bin/sh\nexec /usr/bin/python3 "{ROOT}/tests/fixtures/fake_pi.py" "$@"\n')
    wrapper.chmod(0o700)
    config = temp / "config" / "dish"
    config.mkdir(parents=True)
    state = config / "state.json"
    # Canvas estreito auto-colapsa a navegação; fixa a geometria e a gaveta
    # como em nav_hit_area_smoke para as linhas salvas sempre pintarem.
    state.write_text(json.dumps({
        "appearance": "dark",
        "window_size": [1240, 860],
        "navigation_open": True,
    }))
    trace = UiTrace(temp / "ui.jsonl")
    env = dict(os.environ, DISH_PI_BIN=str(wrapper), PI_CODING_AGENT_DIR=str(agent),
               XDG_CONFIG_HOME=str(temp / "config"), XDG_DATA_HOME=str(temp / "data"),
               DISH_FAKE_PI_LOG=str(temp / "events.jsonl"), DISH_TEST_UI_LOG=str(trace.path),
               XDG_SESSION_TYPE="x11")
    env.pop("WAYLAND_DISPLAY", None)
    env.pop("PI_CODING_AGENT_SESSION_DIR", None)
    log = open(temp / "dish.log", "w")

    def launch():
        return subprocess.Popen(
            [os.environ.get("DISH_TEST_BIN", str(ROOT / "target/release/dish")), str(project)],
            env=env, stdout=log, stderr=log)

    def pinned():
        try:
            return [Path(path) for path in json.loads(state.read_text()).get("pinned_sessions", [])]
        except (FileNotFoundError, json.JSONDecodeError):
            return []

    def row(label):
        """BBox pintada da linha salva, no mesmo formato que find_word devolvia."""
        def painted():
            node = trace.matching(
                lambda item: item["id"].startswith("nav-saved-")
                and item["data"].get("title") == label
                and visible_point(item) is not None)
            if node is None:
                return None
            x, y, width, height = node["visible"]
            return (round(x), round(y), round(width), round(height))
        return wait_state(painted, f"linha {label} não encontrada")

    def state_text():
        try:
            return state.read_text()
        except FileNotFoundError:
            return "<state.json ausente>"

    def diagnose(description):
        """Estado real, não só a expectativa: separa clique perdido de pino não salvo."""
        return (f"{description}\nstate.json: {state_text()}\n"
                f"ui trace: {trace.describe()}")

    def wait_state(predicate, description, timeout=20):
        try:
            return wait_for(predicate, description, timeout=timeout)
        except AssertionError:
            raise AssertionError(diagnose(description)) from None

    def menu_visible():
        # O probe `frame` registra session_menu no STATE real do paint;
        # assim um retry nunca re-clica (e fecha) um menu já aberto.
        frame = trace.node("frame")
        return bool(frame and frame["data"].get("session_menu"))

    def wait_menu(timeout=5):
        try:
            return wait_for(menu_visible, "", timeout=timeout)
        except AssertionError:
            return False

    def open_menu(label):
        """Clica o centro real do botão de ações pelo probe de pintura.

        A coordenada fixa do alfinete era do layout antigo. Aqui a geometria
        vem do paint, e o retry é só para o frame ainda não ter pintado o nó.
        """
        identity = f"session-actions-saved-{paths[label]}"
        for attempt in range(4):
            node = UI_TRACES[window].node(identity)
            if node is None or visible_point(node) is None:
                node = wait_ui(window, identity, f"Botão de ações de {label} não pintou",
                               timeout=20 if attempt == 0 else 5)
            click(window, *visible_point(node))
            if wait_menu():
                return
            # Um clique pode chegar antes do frame que reposiciona a linha;
            # espera um paint novo e resolve o centro de novo, sem repetir a
            # asserção nem togglar um menu já aberto.
            generation = trace.generation
            expose_window(window)
            wait_for(lambda: trace.poll() and trace.generation > generation,
                     "Menu não produziu novo paint", timeout=5)
        raise AssertionError(diagnose(f"Menu de ações de {label} não abriu"))

    def click_action(label):
        """Clica o item do menu por OCR, como em session_actions_smoke."""
        box = wait_state(lambda: find_word(window, label),
                         f"Item {label} não pintou no menu", timeout=20)
        x, y, width, height = box
        click(window, x + width // 2, y + height // 2)

    def toggle_pin(label):
        action = "Desafixar" if paths[label] in pinned() else "Fixar"
        open_menu(label)
        click_action(action)

    def leave_rail(window):
        """Tira o mouse do rail: com hover, a lista congela a ordem anterior."""
        root_x, root_y, child = ctypes.c_int(), ctypes.c_int(), ctypes.c_ulong()
        x11.XTranslateCoordinates(display, window, root_window, 0, 0,
                                  ctypes.byref(root_x), ctypes.byref(root_y), ctypes.byref(child))
        xtst.XTestFakeMotionEvent(display, -1, root_x.value + 620, root_y.value + 420, 0)
        x11.XFlush(display)
        time.sleep(0.4)

    def events():
        return read_events(temp / "events.jsonl")

    def get_messages_count():
        return sum(1 for entry in events() if entry.get("command", {}).get("type") == "get_messages")

    def wait_ready(after=0, generation=0):
        wait_for(lambda: find_window(), "Window not created", timeout=30)
        wait_for(lambda: get_messages_count() > after, "Fake session not initialized", timeout=30)
        active = find_window()
        UI_TRACES[active] = trace
        x11.XSetInputFocus(display, active, 1, 0)
        expose_window(active)
        wait_for(lambda: find_word(active, "Pergunte"), "Composer did not render", timeout=30)
        # A gaveta precisa ter pintado antes de exigir as linhas: sem ela as
        # sondas nav-saved-* são recortadas e o OCR nunca vê alfa/beta.
        wait_state(lambda: (node := UI_TRACES[active].node("rail"))
                   and node["data"].get("drawer") is True,
                   "Navigation drawer did not open", timeout=20)
        wait_for(lambda: find_word(active, "alfa") and find_word(active, "beta"),
                 "Saved sessions did not render", timeout=20)
        wait_for(lambda: trace.poll() and trace.generation > generation,
                 "UI paint trace did not refresh", timeout=30)
        return active

    process = launch()
    try:
        window = wait_ready()
        assert row("beta")[1] < row("alfa")[1], diagnose("Atividade deveria ordenar beta antes de alfa")
        toggle_pin("alfa")
        leave_rail(window)
        wait_state(lambda: paths["alfa"] in pinned(), "Pino não foi salvo")
        wait_state(lambda: row("alfa")[1] < row("beta")[1], "Alfa fixada não subiu ao topo")

        # Reinicia: a ordem fixada tem de sobreviver.
        before = get_messages_count()
        trace.poll()
        generation = trace.generation
        process.terminate()
        process.wait(timeout=5)
        log.flush()
        process = launch()
        window = wait_ready(before, generation)
        wait_state(lambda: row("alfa")[1] < row("beta")[1], "Ordem fixada não sobreviveu ao restart")
        assert paths["alfa"] in pinned(), diagnose("Pino sumiu do state.json no restart")

        # Desafixa e a ordem por atividade volta.
        toggle_pin("alfa")
        leave_rail(window)
        wait_state(lambda: not pinned(), "Pino não foi removido")
        wait_state(lambda: row("beta")[1] < row("alfa")[1], "Ordem por atividade não voltou")
        assert process.poll() is None, (
            f"Dish saiu antes do fim do teste\n{(temp / 'dish.log').read_text()}\n"
            + diagnose(""))
        print("Pinned sessions smoke passed")
    finally:
        process.terminate()
        try:
            process.wait(timeout=5)
        except subprocess.TimeoutExpired:
            process.kill()
        log.close()
