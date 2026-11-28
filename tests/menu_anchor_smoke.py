"""Xvfb: os menus do composer não cobrem a linha de chips (#232).

Com o seletor de modelo ou o menu de nível de raciocínio abertos, o popup
ancora acima da linha de chips: o rodapé do popup fica acima do chip que o
abre, que continua visível e clicável. Janelas baixas continuam cobertas pelo
`snap_to_window` (popup nunca vaza pelo topo).

Só probes de pintura (sem OCR): a geometria vem do `DISH_TEST_UI_LOG`.
"""
from pathlib import Path
import json
import subprocess
import sys
import tempfile
import time

sys.path.insert(0, str(Path(__file__).resolve().parent))

helper_path = Path(__file__).with_name("desktop_smoke.py")
helpers = helper_path.read_text().split('with tempfile.TemporaryDirectory(prefix="dish-desktop-") as temp:')[0]
exec(compile(helpers, str(helper_path), "exec"))

from ui_test_support import UiTrace, visible_point


# Margem que o `snap_to_window_with_margin` garante ao popup dentro da janela.
PANEL_MARGIN = 8


def panel_bottom(node):
    """Borda inferior do painel do popup a partir do probe (canvas interno)."""
    _, y, _, height = node["bounds"]
    return y + height


def wait_gone(trace, identity, description):
    wait_for(lambda: trace.node(identity) is None, description)


with tempfile.TemporaryDirectory(prefix="dish-menu-anchor-") as temporary:
    temp = Path(temporary)
    project = temp / "project"
    project.mkdir()
    (temp / "home").mkdir()
    agent = temp / "agent"
    sessions = agent / "sessions" / "test"
    sessions.mkdir(parents=True)
    archive = sessions / "archive.jsonl"
    records = [{"type": "session", "cwd": str(project), "id": "menu-anchor"},
               {"type": "session_info", "name": "Menu anchor"}]
    archive.write_text("\n".join(json.dumps(record) for record in records) + "\n")
    wrapper = temp / "pi"
    wrapper.write_text(f'#!/bin/sh\nexec python3 "{ROOT}/tests/fixtures/fake_pi.py" "$@"\n')
    wrapper.chmod(0o700)
    env = dict(os.environ, HOME=str(temp / "home"), DISH_PI_BIN=str(wrapper),
               PI_CODING_AGENT_DIR=str(agent), XDG_CONFIG_HOME=str(temp / "config"),
               XDG_DATA_HOME=str(temp / "data"), XDG_SESSION_TYPE="x11",
               DISH_TEST_UI_LOG=str(temp / "ui.jsonl"))
    env.pop("WAYLAND_DISPLAY", None)
    env.pop("PI_CODING_AGENT_SESSION_DIR", None)
    log = open(temp / "dish.log", "w")
    # A aparência segue o desktop por padrão; fixa o escuro como nos outros
    # smokes que verificam o visual.
    (temp / "config/dish").mkdir(parents=True, exist_ok=True)
    (temp / "config/dish/state.json").write_text(json.dumps({"appearance": "dark"}))

    process = subprocess.Popen([os.environ.get("DISH_TEST_BIN", str(ROOT / "target/debug/dish")), str(project)],
                               env=env, stdout=log, stderr=log)

    window = None
    try:
        wait_for(lambda: find_window(), "Menu anchor window not created")
        window = find_window()
        trace = UI_TRACES[window] = UiTrace(temp / "ui.jsonl")
        prepare_window(window)
        model_chip = wait_ui(window, "composer-model-probe", "Model chip did not render")
        effort_chip = wait_ui(window, "composer-effort-probe", "Effort chip did not render")
        prepare_window(window)

        def assert_above(popup_identity, chip, label):
            """O rodapé do popup fica acima do chip que o abre; topo dentro da janela."""
            popup = wait_ui(window, popup_identity, f"{label} did not open")
            bottom = panel_bottom(popup)
            top = popup["bounds"][1]
            chip_top = chip["bounds"][1]
            assert bottom <= chip_top, (
                f"{label} covers the chips row: popup bottom {bottom} > chip top {chip_top} "
                f"(popup={popup['bounds']}, chip={chip['bounds']})")
            assert top >= PANEL_MARGIN, (
                f"{label} leaks past the window top: popup top {top} < margin {PANEL_MARGIN}")
            print(f"{label}: popup bottom {bottom} <= chip top {chip_top}")

        # 1. Seletor de modelo (Ctrl+Shift+M): popup acima do chip.
        chord("Control_L", "Shift_L", "m")
        assert_above("model-picker-probe", model_chip, "Model picker")

        # 2. A linha segue clicável: o clique no chip fecha o menu.
        click(window, *visible_point(model_chip))
        wait_gone(trace, "model-picker-probe", "Clicking the model chip did not close the picker")

        # 3. Menu de esforço: o clique abre; popup acima do chip.
        click(window, *visible_point(effort_chip))
        assert_above("effort-menu-probe", effort_chip, "Effort menu")

        # 4. E o clique no chip fecha de volta.
        click(window, *visible_point(effort_chip))
        wait_gone(trace, "effort-menu-probe", "Clicking the effort chip did not close the menu")

        assert process.poll() is None, (temp / "dish.log").read_text()
        print("Menu anchor smoke passed")
    except Exception:
        screenshot = tempfile.mktemp(prefix="dish-menu-anchor-failure-", suffix=".png")
        subprocess.run(["import", "-window", str(window) if window else "root", screenshot], check=False)
        print("Menu anchor failure screenshot:", screenshot)
        if window:
            save_ui_trace(window, "dish-menu-anchor")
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
