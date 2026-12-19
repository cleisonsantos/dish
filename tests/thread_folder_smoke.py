"""Xvfb: sessão-thread sem pasta (#322) — Ctrl+N nasce sem Pi, o prompt fica
pendente e o chip de pasta do cabeçalho escolhe a pasta dentro da sessão.

O sinal de "Pi não iniciou" é o log do fake Pi (zero `get_messages` novo);
o de "nasceu na pasta escolhida" é o `cwd` do processo novo no mesmo log.
Trocar a pasta de uma sessão que já conversou pede confirmação antes.
"""
from pathlib import Path

helper_path = Path(__file__).with_name("desktop_smoke.py")
helpers = helper_path.read_text().split('with tempfile.TemporaryDirectory(prefix="dish-desktop-") as temp:')[0]
exec(compile(helpers, str(helper_path), "exec"))

with tempfile.TemporaryDirectory(prefix="dish-thread-folder-") as temporary:
    temp = Path(temporary)
    (temp / "home").mkdir()
    alfa, beta = temp / "alfa", temp / "beta"
    sessions = temp / "agent" / "sessions" / "test"
    sessions.mkdir(parents=True)
    titles = {alfa: "SESSAO UM", beta: "SESSAO DOIS"}
    now = time.time()
    for project, age in ((alfa, 7200), (beta, 60)):
        project.mkdir()
        path = sessions / f"{project.name}.jsonl"
        path.write_text(json.dumps({"type": "session", "cwd": str(project), "id": project.name}) + "\n"
                        + json.dumps({"type": "session_info", "name": titles[project]}) + "\n")
        os.utime(path, (now - age, now - age))

    wrapper = temp / "fake-pi"
    wrapper.write_text(f'#!/bin/sh\nexec /usr/bin/python3 "{ROOT}/tests/fixtures/fake_pi.py" "$@"\n')
    wrapper.chmod(0o700)
    config = temp / "config" / "dish"
    config.mkdir(parents=True)
    state = config / "state.json"
    state.write_text(json.dumps({"appearance": "dark"}))
    log_path = temp / "events.jsonl"
    trace_path = temp / "ui.jsonl"
    env = dict(os.environ, HOME=str(temp / "home"), DISH_PI_BIN=str(wrapper),
               PI_CODING_AGENT_DIR=str(temp / "agent"), XDG_CONFIG_HOME=str(temp / "config"),
               XDG_DATA_HOME=str(temp / "data"), DISH_FAKE_PI_LOG=str(log_path),
               DISH_TEST_UI_LOG=str(trace_path), XDG_SESSION_TYPE="x11")
    env.pop("WAYLAND_DISPLAY", None)
    env.pop("PI_CODING_AGENT_SESSION_DIR", None)
    log = open(temp / "dish.log", "w")
    process = subprocess.Popen(
        [os.environ.get("DISH_TEST_BIN", str(ROOT / "target/release/dish")), str(alfa)],
        env=env, stdout=log, stderr=log)

    def events():
        if not log_path.exists():
            return []
        entries = []
        for line in log_path.read_text().splitlines():
            try:
                entries.append(json.loads(line))
            except json.JSONDecodeError:
                continue
        return entries

    def commands(kind):
        return [entry for entry in events() if entry.get("command", {}).get("type") == kind]

    def started_folders():
        return [entry.get("cwd", "") for entry in commands("get_messages")]

    def frame():
        node = UI_TRACES[window].node("frame") if window in UI_TRACES else None
        return node["data"] if node else {}

    def nav_projects():
        node = UI_TRACES[window].node("nav-list") if window in UI_TRACES else None
        return node["data"].get("projects", []) if node else []

    def choose_folder_via_chip(folder):
        # O menu recém-aberto ainda pode estar montando sob o cursor:
        # retenta o chip até o seletor pintar visível (padrão dos demais).
        for _ in range(3):
            click_ui(window, "session-folder-chip")
            try:
                wait_for(lambda: (node := UI_TRACES[window].node("nav-new-session-picker"))
                         and visible_point(node),
                         "Seletor de pasta não abriu pelo chip", timeout=5)
                break
            except AssertionError:
                continue
        else:
            raise AssertionError("Seletor de pasta não abriu depois de três cliques no chip")

        def visible_choice():
            node = UI_TRACES[window].matching(
                lambda node: node["id"].startswith("nav-new-session-choice-")
                and node["data"].get("path")
                and Path(node["data"]["path"]).resolve() == Path(folder).resolve())
            return node if node and visible_point(node) else None

        node = wait_for(visible_choice, f"Pasta {folder} fora do seletor", timeout=20)
        click(window, *visible_point(node))

    window = None
    try:
        wait_for(lambda: find_window(), "Janela do Dish não foi criada")
        window = find_window()
        UI_TRACES[window] = UiTrace(trace_path)
        prepare_window(window)
        wait_ui(window, "nav-list", "A navegação não foi pintada")
        wait_for(lambda: started_folders(), "Fake Pi não iniciou a sessão ativa", timeout=30)
        assert Path(started_folders()[0]).resolve() == alfa.resolve(), started_folders()

        # Ctrl+N: sessão sem pasta, composer pronto, nenhum Pi novo.
        before_starts = len(started_folders())
        before_prompts = len(commands("prompt"))
        chord("Control_L", "n")
        wait_for(lambda: frame().get("folderless") is True,
                 f"Ctrl+N não criou a sessão sem pasta\n{frame()}", timeout=20)
        time.sleep(0.5)
        assert len(started_folders()) == before_starts, \
            f"Pi iniciou antes de haver pasta: {started_folders()}"
        assert "Sem pasta" in nav_projects(), nav_projects()
        chip = wait_ui(window, "session-folder-chip", "Chip de pasta ausente no cabeçalho")
        assert chip["data"].get("folder") is None, chip

        # Enviar sem pasta não dispara o Pi: o prompt fica pendente.
        type_text("thread prompt")
        press("Return")
        time.sleep(0.5)
        assert len(commands("prompt")) == before_prompts, commands("prompt")
        assert frame().get("draft") == "", frame()

        # A escolha dentro da sessão sobe o Pi na pasta e envia o pendente.
        choose_folder_via_chip(beta)
        wait_for(lambda: len(started_folders()) > before_starts
                 and Path(started_folders()[-1]).resolve() == beta.resolve(),
                 f"Pi não iniciou em beta: {started_folders()}", timeout=30)
        wait_for(lambda: any(c.get("command", {}).get("message") == "thread prompt"
                             and Path(c.get("cwd", "")).resolve() == beta.resolve()
                             for c in commands("prompt")),
                 f"Prompt pendente não foi enviado em beta: {commands('prompt')}", timeout=30)
        wait_for(lambda: frame().get("folderless") is False
                 and Path(frame().get("project") or "").resolve() == beta.resolve(),
                 f"Sessão não assumiu beta\n{frame()}", timeout=20)
        wait_for(lambda: "Sem pasta" not in nav_projects(),
                 f"Sessão resolvida continuou no grupo Sem pasta\n{nav_projects()}", timeout=20)

        # Trocar a pasta de quem já conversou confirma antes de reiniciar.
        wait_for(lambda: any(item.get("record", {}).get("type") == "agent_end"
                             for item in events()),
                 "Resposta ao prompt pendente não terminou", timeout=30)
        before_starts = len(started_folders())
        choose_folder_via_chip(alfa)
        wait_ui(window, "confirm-folder-switch", "Confirmação de troca de pasta não apareceu")
        click_ui(window, "confirm-folder-switch")
        wait_for(lambda: len(started_folders()) > before_starts
                 and Path(started_folders()[-1]).resolve() == alfa.resolve(),
                 f"Troca não reiniciou o Pi em alfa: {started_folders()}", timeout=30)
        wait_for(lambda: Path(frame().get("project") or "").resolve() == alfa.resolve(),
                 f"Sessão trocada não assumiu alfa\n{frame()}", timeout=20)

        # Esc fecha o seletor aberto pelo chip, sem efeito colateral.
        chord("Control_L", "n")
        wait_for(lambda: frame().get("folderless") is True,
                 "Segunda sessão sem pasta não nasceu", timeout=20)
        click_ui(window, "session-folder-chip")
        wait_ui(window, "nav-new-session-picker", "Seletor não reabriu pelo chip")
        press("Escape")
        wait_for(lambda: UI_TRACES[window].node("nav-new-session-picker") is None,
                 "Esc não fechou o seletor de pasta", timeout=20)

        assert process.poll() is None, (temp / "dish.log").read_text()
        print("Thread folder smoke passed")
    except Exception:
        log.flush()
        print("FRAME", frame())
        print("PICKER", UI_TRACES[window].node("nav-new-session-picker") if window in UI_TRACES else None)
        print("EVENTS", events()[-6:])
        print((temp / "dish.log").read_text())
        raise
    finally:
        process.terminate()
        try:
            process.wait(timeout=5)
        except subprocess.TimeoutExpired:
            process.kill()
        log.close()
        for pid in {entry.get("pid") for entry in events() if entry.get("pid")}:
            try:
                os.kill(pid, 15)
            except ProcessLookupError:
                pass
