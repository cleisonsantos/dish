"""Xvfb: a lista de sessões indica rolagem em vez de cortar em silêncio (#238).

Com mais sessões do que a área mostra, um trilho fino à direita aparece com o
polegar na posição atual — sem interação nenhuma, só pela pintura (o canvas de
convergência pede o quadro em que o `ScrollHandle` aprende os próprios
limites). Roda, clique no trilho, arrasto do polegar e teclado movem a
posição; com poucas sessões (cabe tudo) não há barra. Só probes de pintura
(sem OCR): a geometria vem do `DISH_TEST_UI_LOG`.
"""
from pathlib import Path
import json
import os
import subprocess
import sys
import tempfile
import time

sys.path.insert(0, str(Path(__file__).resolve().parent))

helper_path = Path(__file__).with_name("desktop_smoke.py")
helpers = helper_path.read_text().split('with tempfile.TemporaryDirectory(prefix="dish-desktop-") as temp:')[0]
exec(compile(helpers, str(helper_path), "exec"))

from ui_test_support import UiTrace

SESSIONS = 30


def scroll_data(window):
    """Dados de rolagem do probe `nav-list`, quando a lista foi pintada."""
    node = UI_TRACES[window].node("nav-list")
    return node["data"]["scroll"] if node else None


def scrollbar(window):
    return UI_TRACES[window].node("nav-scrollbar")


def thumb_center(node):
    """Centro do polegar em coordenadas da janela (probe + dados do quadro)."""
    x, y, width, _ = node["bounds"]
    return round(x + width / 2), round(y + node["data"]["thumb_top"]
                                       + node["data"]["thumb_height"] / 2)


with tempfile.TemporaryDirectory(prefix="dish-session-scroll-") as temporary:
    temp = Path(temporary)
    project = temp / "proj"
    project.mkdir()
    (temp / "home").mkdir()
    agent = temp / "agent"
    sessions = agent / "sessions" / "test"
    sessions.mkdir(parents=True)
    now = time.time()
    for index in range(SESSIONS):
        name = f"sessao-{index:02d}"
        path = sessions / f"{name}.jsonl"
        path.write_text(json.dumps({"type": "session", "cwd": str(project), "id": name}) + "\n"
                        + json.dumps({"type": "session_info", "name": name}) + "\n")
        os.utime(path, (now - index * 60, now - index * 60))
    wrapper = temp / "fake-pi"
    wrapper.write_text(f'#!/bin/sh\nexec /usr/bin/python3 "{ROOT}/tests/fixtures/fake_pi.py" "$@"\n')
    wrapper.chmod(0o700)
    config = temp / "config" / "dish"
    config.mkdir(parents=True)
    # Janela larga de propósito: abaixo de 1120px a navegação se recolhe
    # sozinha (workspace.rs) e a lista nunca pinta — o teste precisa do painel.
    (config / "state.json").write_text(json.dumps(
        {"appearance": "dark", "window_size": [1600, 1000]}))
    env = dict(os.environ, HOME=str(temp / "home"), DISH_PI_BIN=str(wrapper),
               PI_CODING_AGENT_DIR=str(agent), XDG_CONFIG_HOME=str(temp / "config"),
               XDG_DATA_HOME=str(temp / "data"), DISH_FAKE_PI_LOG=str(temp / "events.jsonl"),
               DISH_TEST_UI_LOG=str(temp / "ui-1.jsonl"), XDG_SESSION_TYPE="x11")
    env.pop("WAYLAND_DISPLAY", None)
    env.pop("PI_CODING_AGENT_SESSION_DIR", None)
    log = open(temp / "dish.log", "w")

    def launch(ui_log, extra_env=None):
        return subprocess.Popen(
            [os.environ.get("DISH_TEST_BIN", str(ROOT / "target/debug/dish")), str(project)],
            env=dict(env, DISH_TEST_UI_LOG=str(ui_log), **(extra_env or {})),
            stdout=log, stderr=log)

    def messages_for(events_name):
        path = temp / events_name
        if not path.exists():
            return 0
        return sum(1 for line in path.read_text().splitlines() if line
                   and json.loads(line).get("command", {}).get("type") == "get_messages")

    def stop():
        process.terminate()
        try:
            process.wait(timeout=5)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()
        log.flush()

    window = None

    def wait_ready(ui_log, events_name, after):
        wait_for(lambda: find_window(), "Janela do Dish não foi criada")
        current = find_window()
        UI_TRACES[current] = UiTrace(ui_log)
        prepare_window(current)
        wait_for(lambda: messages_for(events_name) > after,
                 "Fake Pi não inicializou a sessão", timeout=30)
        expose_window(current)
        # A gaveta de sessões vem fechada por padrão e o estado persiste entre
        # lançamentos: só manda o atalho quando a lista ainda não foi pintada —
        # de novo fecharia a gaveta que o lançamento anterior abriu.
        if UI_TRACES[current].node("nav-list") is None:
            prepare_window(current)
            # O desenho atual alterna a gaveta pelo prato da barra (rail,
            # #233): o clique no botão não depende de contexto de teclado,
            # ao contrário do atalho (registrado no contexto do editor).
            plate = wait_ui(current, "rail-sessions", "Botão de sessões não foi pintado")
            click(current, *visible_point(plate))
        wait_for(lambda: UI_TRACES[current].node("nav-list") is not None,
                 "Lista de navegação não foi pintada", timeout=30)
        return current

    process = launch(temp / "ui-1.jsonl")
    try:
        # 1. Muitas sessões: transbordo reconhecido e barra pintada sem
        # interação nenhuma — este é o primeiro quadro em que o ScrollHandle
        # aprende os próprios limites.
        window = wait_ready(temp / "ui-1.jsonl", "events.jsonl", 0)
        wait_for(lambda: bool(scroll_data(window) and scroll_data(window)["overflow"]),
                 "Lista não reconheceu o transbordo no probe", timeout=20)
        bar = wait_ui(window, "nav-scrollbar", "Barra de rolagem não apareceu com lista longa")
        track_x, track_y, track_w, track_h = bar["bounds"]
        thumb_top = bar["data"]["thumb_top"]
        thumb_h = bar["data"]["thumb_height"]
        assert 0 <= thumb_top, f"Polegar fora do trilho: {thumb_top}"
        assert thumb_top + thumb_h <= track_h + 2, (
            f"Polegar vaza do trilho: topo {thumb_top} + altura {thumb_h} > trilho {track_h}")
        assert thumb_h < track_h, "Polegar do tamanho do trilho não indica posição"
        assert 0. <= bar["data"]["progress"] <= 1., "Progresso fora da faixa"
        print(f"Lista longa: trilho {track_h:.0f}px, polegar {thumb_h:.0f}px no topo {thumb_top:.0f}")

        # 2. Roda do mouse sobre a lista move a posição indicada.
        before = scroll_data(window)["progress"]
        list_x, list_y, _, list_h = wait_ui(window, "nav-list")["visible"]
        wheel_at(window, round(list_x + 10), round(list_y + list_h / 2), 5, 4)
        wait_for(lambda: (d := scroll_data(window)) and d["progress"] > before + 0.02,
                 "Roda não moveu a posição da lista", timeout=20)
        print(f"Roda: progresso {before:.2f} → {scroll_data(window)['progress']:.2f}")

        # 3. Clique no trilho salta para o ponto clicado (abaixo, ~80%).
        before = scroll_data(window)["progress"]
        click(window, round(track_x + track_w / 2), round(track_y + track_h * 0.8))
        wait_for(lambda: (d := scroll_data(window)) and d["progress"] > 0.4,
                 "Clique no trilho não saltou a posição", timeout=20)
        print(f"Trilho: progresso {before:.2f} → {scroll_data(window)['progress']:.2f}")

        # 4. Arrastar o polegar para cima volta a lista — e o polegar junto.
        before = scroll_data(window)["progress"]
        start = thumb_center(scrollbar(window))
        drag(window, start, (start[0], start[1] - 200))
        wait_for(lambda: (d := scroll_data(window)) and d["progress"] < before - 0.05,
                 "Arrastar o polegar não moveu a lista", timeout=20)
        moved = scrollbar(window)["data"]
        print(f"Arrasto: progresso {before:.2f} → {scroll_data(window)['progress']:.2f}, "
              f"polegar no topo {moved['thumb_top']:.0f}")

        # 5. Teclado: navegar além do visível rola a lista pelas âncoras (a
        # direção depende de onde o destaque estava; o que importa é mover).
        before = scroll_data(window)["progress"]
        chord("Control_L", "k")  # foca a busca da navegação
        for _ in range(20):
            press("Down")
        wait_for(lambda: (d := scroll_data(window))
                 and abs(d["progress"] - before) > 0.02,
                 "Teclado não rolou a lista", timeout=20)
        print(f"Teclado: progresso {before:.2f} → {scroll_data(window)['progress']:.2f}")

        assert process.poll() is None, (temp / "dish.log").read_text()

        # 6. Poucas sessões: a lista inteira cabe — nada de barra.
        before = messages_for("events.jsonl")
        stop()
        agent2 = temp / "agent2"
        (agent2 / "sessions" / "test").mkdir(parents=True)
        for index in range(2):
            name = f"curta-{index}"
            path = agent2 / "sessions" / "test" / f"{name}.jsonl"
            path.write_text(json.dumps({"type": "session", "cwd": str(project), "id": name}) + "\n"
                            + json.dumps({"type": "session_info", "name": name}) + "\n")
        config2 = temp / "config2" / "dish"
        config2.mkdir(parents=True)
        process = launch(temp / "ui-2.jsonl", extra_env={
            "PI_CODING_AGENT_DIR": str(agent2),
            "DISH_FAKE_PI_LOG": str(temp / "events-2.jsonl"),
            "XDG_CONFIG_HOME": str(temp / "config2"),
        })
        window = wait_ready(temp / "ui-2.jsonl", "events-2.jsonl", 0)
        wait_for(lambda: bool(scroll_data(window)) and scroll_data(window)["overflow"] is False,
                 "Lista curta não reconheceu que cabe inteira", timeout=20)
        wait_for(lambda: scrollbar(window) is None,
                 "Barra de rolagem apareceu com a lista inteira visível", timeout=20)
        assert process.poll() is None, (temp / "dish.log").read_text()
        print("Session scroll smoke passed")
    except Exception:
        screenshot = tempfile.mktemp(prefix="dish-session-scroll-failure-", suffix=".png")
        subprocess.run(["import", "-window", str(window) if window else "root", screenshot],
                       check=False)
        print("Session scroll failure screenshot:", screenshot)
        if window:
            save_ui_trace(window, "dish-session-scroll")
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
