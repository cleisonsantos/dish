"""Xvfb: clicar no editor com a navegação encaixada preserva a sessão e os menus."""
from pathlib import Path

helper_path = Path(__file__).with_name("desktop_smoke.py")
helpers = helper_path.read_text().split('with tempfile.TemporaryDirectory(prefix="dish-desktop-") as temp:')[0]
exec(compile(helpers, str(helper_path), "exec"))


def center(node):
    x, y, width, height = node["visible"]
    assert width >= 4 and height >= 4, node
    return round(x + width / 2), round(y + height / 2)


with tempfile.TemporaryDirectory(prefix="dish-nav-hit-") as directory:
    temp = Path(directory)
    (temp / "home").mkdir()
    alfa, beta = temp / "alfa", temp / "beta"
    archives = temp / "agent/sessions/test"
    archives.mkdir(parents=True)
    for project, count in ((alfa, 9), (beta, 18)):
        project.mkdir()
        for index in range(count):
            session = f"{project.name}-{index:02d}"
            archive = archives / f"{session}.jsonl"
            records = [
                {"type": "session", "cwd": str(project), "id": session},
                {"type": "session_info", "name": f"Sessão {session} " + "W" * 180},
            ]
            archive.write_text("\n".join(map(json.dumps, records)) + "\n")
            mtime = 1720000000 + (100 if project == alfa else 0) - index
            os.utime(archive, (mtime, mtime))

    wrapper = temp / "fake-pi"
    wrapper.write_text(f'#!/bin/sh\nexec /usr/bin/python3 "{ROOT}/tests/fixtures/fake_pi.py" "$@"\n')
    wrapper.chmod(0o700)
    config = temp / "config/dish"
    config.mkdir(parents=True)
    (config / "state.json").write_text(json.dumps({
        "window_size": [1600, 1000],
        "navigation_open": True,
        "appearance": "dark",
        "reduce_motion": True,
        "update_policy": "off",
    }))
    trace = UiTrace(temp / "ui.jsonl")
    env = dict(os.environ, HOME=str(temp / "home"), DISH_PI_BIN=str(wrapper),
               PI_CODING_AGENT_DIR=str(temp / "agent"), XDG_CONFIG_HOME=str(config.parent),
               XDG_DATA_HOME=str(temp / "data"), DISH_TEST_UI_LOG=str(trace.path),
               XDG_SESSION_TYPE="x11")
    env.pop("WAYLAND_DISPLAY", None)
    env.pop("PI_CODING_AGENT_SESSION_DIR", None)

    def session_state():
        nodes = trace.poll()
        active = [node["id"] for node in nodes.values()
                  if node["id"].startswith(("nav-live-", "nav-saved-"))
                  and node["data"].get("active")]
        frame = nodes["frame"]["data"]
        return (frame["project"], active, frame["new_session_menu"],
                frame["session_menu"], frame["confirming_close"])

    with (temp / "dish.log").open("w") as log:
        process = subprocess.Popen(
            [os.environ.get("DISH_TEST_BIN", str(ROOT / "target/debug/dish")), str(alfa),
             "--session", str(archives / "alfa-00.jsonl")],
            env=env, stdout=log, stderr=log)
        window = None
        try:
            window = wait_for(find_window, "Dish window did not open")
            UI_TRACES[window] = trace
            prepare_window(window)
            # Sem navigation_open a gaveta auto-colapsa no canvas estreito do
            # runner e o probe nav-list nunca pintou, por mais tempo que espere.
            wait_ui(window, "rail", "Navigation drawer did not open",
                    condition=lambda node: node["data"].get("drawer") is True, timeout=20)
            def both_projects(node):
                return {str(alfa), str(beta)}.issubset(node["data"].get("projects", []))

            # A descoberta das 27 sessões publica os projetos na sonda num
            # encadeamento fora da UI; sob carga do runner ela pode passar de
            # 10 s. Espera a MESMA condição com prazo compatível e, se falhar,
            # mostra o que a sonda realmente publicou.
            try:
                wait_ui(window, "nav-list", "Both projects must be in the catalog",
                        condition=both_projects, timeout=40)
            except AssertionError:
                node = trace.node("nav-list")
                raise AssertionError(
                    "Both projects must be in the catalog\n"
                    f"nav-list node: {node}\n"
                    f"ui trace: {trace.describe()}"
                ) from None
            composer = wait_ui(window, "composer-input", "Saved transcript did not load",
                               condition=lambda node: node["visible"][1] > 700)
            rail = wait_ui(window, "rail")
            assert rail["data"]["drawer"], rail
            nav_right = rail["visible"][0] + rail["visible"][2]
            assert composer["visible"][0] >= nav_right + 12, (rail, composer)

            before = session_state()
            assert before[0] == str(alfa) and len(before[1]) == 1 and not any(before[2:]), before
            composer_center = center(composer)
            for point in (composer_center, (round(nav_right + 12), composer_center[1])):
                click(window, *point)
                # Expose requests a fresh frame even when the click leaves state unchanged.
                generation = trace.generation
                expose_window(window)
                wait_for(lambda: trace.poll() and trace.generation > generation,
                         f"No complete paint after click at {point}")
                assert session_state() == before, (point, before, session_state(), trace.describe())

            # As linhas com títulos longos continuam dentro do painel.
            for node in trace.poll().values():
                if node["id"].startswith(("nav-live-", "nav-saved-")) and node["visible"][3] > 0:
                    x, _, width, _ = node["visible"]
                    assert x + width <= nav_right, node

            for dismiss in (lambda: press("Escape"), lambda: click(window, *composer_center)):
                click_ui(window, "nav-new-session-menu")
                wait_ui(window, "nav-new-session-picker", "Folder picker did not paint")
                assert session_state()[2], "Folder picker did not open"
                dismiss()
                wait_for(lambda: trace.node("nav-new-session-picker") is None
                         and session_state() == before, "Folder picker did not dismiss")

            beta_row = wait_for(lambda: trace.matching(
                lambda node: node["data"].get("title", "").startswith("Sessão beta-")
                and visible_point(node)), "No visible Beta session")
            click(window, *visible_point(beta_row))
            wait_for(lambda: session_state()[0] == str(beta), "Navigation could not open Beta")
            print("Navigation hit-area smoke passed")
        except Exception:
            if window is not None:
                save_ui_trace(window, "dish-nav-hit")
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
