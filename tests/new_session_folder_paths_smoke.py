"""Xvfb: os dois caminhos novos para escolher a pasta de uma sessão nova.

O layout é "Lista única" (sem o + do cabeçalho do grupo) e a janela tem 1600px
para a navegação abrir. O app começa em alfa; beta só tem uma sessão salva. O
primeiro caminho é o teclado: Ctrl+K, destacar a linha de beta e Ctrl+Enter cria
o processo na pasta da linha destacada. O segundo é o menu do botão "Nova":
escolher alfa volta a criar fora da pasta ativa.

A prova é sempre o `cwd` do processo do fake Pi, nunca pixels/OCR. Os probes
`nav-list`, `nav-new-session-menu`, `nav-new-session-picker` e
`nav-new-session-choice-*` carregam a informação necessária.
"""
from pathlib import Path

helper_path = Path(__file__).with_name("desktop_smoke.py")
helpers = helper_path.read_text().split('with tempfile.TemporaryDirectory(prefix="dish-desktop-") as temp:')[0]
exec(compile(helpers, str(helper_path), "exec"))

with tempfile.TemporaryDirectory(prefix="dish-new-session-paths-") as temporary:
    temp = Path(temporary)
    (temp / "home").mkdir()
    alfa, beta = temp / "alfa", temp / "beta"
    sessions = temp / "agent" / "sessions" / "test"
    sessions.mkdir(parents=True)
    titles = {alfa: "SESSAO ALFA", beta: "SESSAO BETA"}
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
    # Lista única é justamente o layout onde o + do grupo não existe.
    state.write_text(json.dumps({
        "appearance": "dark",
        "navigation_open": True,
        "session_layout": "flat",
        "window_size": [1600, 1000],
    }))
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

    def started_folders():
        return [entry.get("cwd", "") for entry in events()
                if entry.get("command", {}).get("type") == "get_messages"]

    window = None

    def nav():
        node = UI_TRACES[window].node("nav-list") if window in UI_TRACES else None
        return node["data"] if node else {}

    def selected():
        return nav().get("selected")

    def active_project():
        node = UI_TRACES[window].node("frame") if window in UI_TRACES else None
        return node["data"].get("project") if node else None

    def highlight(title):
        # A ordem muda com a atividade; anda até o probe concordar, sem
        # depender de uma posição fixa.
        for _ in range(len(nav().get("titles", [])) + 2):
            if selected() == title:
                return
            press("Down")
            time.sleep(0.15)
        raise AssertionError(f"Destaque não chegou em {title!r}\n{nav()}")

    def open_folder_menu():
        # A sessão recém-criada ainda está montando quando o clique chega; o
        # painel pode reapintar sob o cursor. Tenta o mesmo controle de novo,
        # sempre esperando o probe, em vez de dormir um tempo fixo.
        for _ in range(3):
            click_ui(window, "nav-new-session-menu")
            try:
                wait_for(lambda: (node := UI_TRACES[window].node("nav-new-session-picker"))
                         and visible_point(node),
                         "O menu de pasta não abriu", timeout=5)
                return
            except AssertionError:
                continue
        raise AssertionError("O menu de pasta não abriu depois de três cliques")

    def click_choice(folder):
        def visible_choice():
            node = UI_TRACES[window].matching(
                lambda node: node["id"].startswith("nav-new-session-choice-")
                and node["data"].get("path")
                and Path(node["data"]["path"]).resolve() == folder.resolve())
            return node if node and visible_point(node) else None
        node = wait_for(visible_choice,
                        f"A pasta {folder.name} não apareceu no menu de nova sessão\n"
                        f"{UI_TRACES[window].node('nav-new-session-picker') if window in UI_TRACES else None}",
                        timeout=20)
        click(window, *visible_point(node))

    try:
        wait_for(lambda: find_window(), "Janela do Dish não foi criada")
        window = find_window()
        UI_TRACES[window] = UiTrace(trace_path)
        prepare_window(window)
        wait_ui(window, "nav-list", "A navegação não foi pintada")
        wait_for(lambda: started_folders(), "Fake Pi não iniciou a sessão ativa", timeout=30)
        wait_for(lambda: all(title in nav().get("titles", []) for title in titles.values()),
                 f"As duas pastas não apareceram na lista única\n{nav()}", timeout=30)

        # 1. Teclado: Ctrl+K destaca beta; Ctrl+Enter cria na pasta destacada.
        chord("Control_L", "k")
        wait_for(lambda: nav().get("selected"), "A busca não destacou nenhuma sessão", timeout=10)
        highlight(titles[beta])
        before = len(started_folders())
        before_titles = len(nav().get("titles", []))
        before_new = nav().get("titles", []).count("Nova conversa")
        chord("Control_L", "Return")
        wait_for(lambda: len(started_folders()) > before,
                 "Ctrl+Enter não iniciou uma sessão", timeout=20)
        created = started_folders()[before:]
        assert created and all(Path(folder).resolve() == beta.resolve() for folder in created), \
            f"Ctrl+Enter criou em {created}, não em {beta}\n{nav()}"
        wait_for(lambda: active_project()
                 and Path(active_project()).resolve() == beta.resolve(),
                 f"A sessão nova de beta não ficou ativa\n{nav()}", timeout=20)
        wait_for(lambda: len(nav().get("titles", [])) > before_titles,
                 f"A sessão nova não entrou na lista única\n{nav()}", timeout=20)
        assert nav().get("titles", []).count("Nova conversa") > before_new, nav()

        # 2. Menu: o botão novo abre as pastas; alfa volta a ser escolhida.
        open_folder_menu()
        before = len(started_folders())
        before_titles = len(nav().get("titles", []))
        click_choice(alfa)
        wait_for(lambda: len(started_folders()) > before,
                 "O menu não iniciou uma sessão", timeout=20)
        created = started_folders()[before:]
        assert created and all(Path(folder).resolve() == alfa.resolve() for folder in created), \
            f"O menu criou em {created}, não em {alfa}\n{nav()}"
        wait_for(lambda: len(nav().get("titles", [])) > before_titles,
                 f"A sessão do menu não entrou na lista única\n{nav()}", timeout=20)
        assert process.poll() is None, (temp / "dish.log").read_text()
        print("New session folder paths smoke passed")
    except Exception:
        log.flush()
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
