"""Headless Xvfb probe smoke: menus de contexto com o botão direito (#323).

Valida exclusivamente via sondas de pintura (`DISH_TEST_UI_LOG`) e clipboard
(`xclip`), sem OCR:
1. Linha de sessão: botão direito abre `Ações da sessão` no cursor (reuso),
   Fixar e Fechar funcionam, Esc/clique fora/teclado funcionam, abrir e fechar
   duas vezes seguidas funciona.
2. Cabeçalho do grupo/pasta: Nova sessão nesta pasta, Nova sessão em outra
   pasta…, Recolher/Expandir grupo e Copiar caminho da pasta.
3. Composer: Cortar, Copiar, Colar (clipboard GPUI) e Selecionar tudo.
4. Texto da resposta: Copiar resposta e Copiar trecho (com seleção).
5. Clamp nas bordas da janela e bloqueio quando outro menu/modal está aberto.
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

from ui_test_support import UiTrace, visible_point


def right_click(window, x, y):
    root_x, root_y, child = ctypes.c_int(), ctypes.c_int(), ctypes.c_ulong()
    x11.XTranslateCoordinates(
        display, window, root_window, 0, 0,
        ctypes.byref(root_x), ctypes.byref(root_y), ctypes.byref(child),
    )
    xtst.XTestFakeMotionEvent(display, -1, root_x.value + int(round(x)), root_y.value + int(round(y)), 0)
    xtst.XTestFakeButtonEvent(display, 3, True, 0)
    xtst.XTestFakeButtonEvent(display, 3, False, 0)
    x11.XFlush(display)
    time.sleep(0.15)


def double_click(window, x, y):
    root_x, root_y, child = ctypes.c_int(), ctypes.c_int(), ctypes.c_ulong()
    x11.XTranslateCoordinates(
        display, window, root_window, 0, 0,
        ctypes.byref(root_x), ctypes.byref(root_y), ctypes.byref(child),
    )
    xtst.XTestFakeMotionEvent(display, -1, root_x.value + int(round(x)), root_y.value + int(round(y)), 0)
    for _ in range(2):
        xtst.XTestFakeButtonEvent(display, 1, True, 0)
        xtst.XTestFakeButtonEvent(display, 1, False, 0)
        x11.XFlush(display)
        time.sleep(0.05)
    time.sleep(0.15)


def assert_inside_viewport(node, width, height, label):
    x, y, w, h = node["bounds"]
    assert w > 0 and h > 0, f"{label} has empty bounds: {node['bounds']}"
    assert x >= 0 and y >= 0, f"{label} leaks top/left: {node['bounds']}"
    assert x + w <= width + 1, f"{label} leaks right ({x + w} > {width}): {node['bounds']}"
    assert y + h <= height + 1, f"{label} leaks bottom ({y + h} > {height}): {node['bounds']}"


def wait_gone(window, trace, identity, description):
    wait_for(lambda: trace.node(identity) is None, description)


def wait_menu(window, identity, description, condition=lambda node: True):
    return wait_ui(window, identity, description, condition=condition)


EXPECTED_REPLY = "Resposta sintetica para validar menu de contexto."

with tempfile.TemporaryDirectory(prefix="dish-context-menu-") as temporary:
    temp = Path(temporary)
    project = temp / "ctx-project"
    archives = temp / "agent/sessions/test"
    config = temp / "config/dish"
    for path in (project, archives, config, temp / "home", temp / "runtime"):
        path.mkdir(parents=True, mode=0o700)

    paths = {}
    for offset, title in enumerate(("Alfa", "Beta")):
        path = archives / f"{title}.jsonl"
        records = [
            {"type": "session", "cwd": str(project), "id": title},
            {"type": "session_info", "name": title},
        ]
        path.write_text("\n".join(map(json.dumps, records)) + "\n")
        os.utime(path, (1720000000 + offset, 1720000000 + offset))
        paths[title] = path

    history_file = temp / "history.json"
    history_file.write_text(json.dumps([
        {"role": "user", "content": [{"type": "text", "text": "Pergunta de teste"}]},
        {"role": "assistant", "content": [{"type": "text", "text": EXPECTED_REPLY}]},
    ]))

    # Cabe dentro do Xvfb 1280x960 usado pelo tests/run_ui.sh: uma janela mais
    # larga que a tela e centralizada em root_x negativo, fazendo o XTest
    # grampear cliques na borda esquerda da janela para x=0 da tela.
    (config / "state.json").write_text(json.dumps({
        "window_size": [1240, 860],
        "navigation_open": True,
        "navigation_width": 260,
        "session_order": "name",
        "appearance": "dark",
        "reduce_motion": True,
        "update_policy": "off",
        "generated_titles": False,
    }))

    wrapper = temp / "fake-pi"
    wrapper.write_text(f'#!/bin/sh\nexec /usr/bin/python3 "{ROOT}/tests/fixtures/fake_pi.py" "$@"\n')
    wrapper.chmod(0o700)

    trace = UiTrace(temp / "ui.jsonl")
    env = dict(
        os.environ,
        HOME=str(temp / "home"),
        DISH_PI_BIN=str(wrapper),
        PI_CODING_AGENT_DIR=str(temp / "agent"),
        XDG_CONFIG_HOME=str(config.parent),
        XDG_DATA_HOME=str(temp / "data"),
        XDG_RUNTIME_DIR=str(temp / "runtime"),
        DISH_TEST_UI_LOG=str(trace.path),
        DISH_FAKE_PI_LOG=str(temp / "events.jsonl"),
        DISH_FAKE_METADATA_HISTORY=str(history_file),
        XDG_SESSION_TYPE="x11",
    )
    env.pop("WAYLAND_DISPLAY", None)
    env.pop("PI_CODING_AGENT_SESSION_DIR", None)

    def nav_rows():
        return {
            node["data"]["title"]: node
            for node in trace.poll().values()
            if node["id"].startswith(("nav-live-", "nav-saved-"))
        }

    def live_rows():
        return [
            node
            for node in trace.poll().values()
            if node["id"].startswith("nav-live-")
        ]

    with (temp / "dish.log").open("w") as log:
        process = subprocess.Popen(
            [
                os.environ.get("DISH_TEST_BIN", str(ROOT / "target/debug/dish")),
                "--session",
                str(paths["Alfa"]),
                str(project),
            ],
            env=env,
            stdout=log,
            stderr=log,
        )
        window = None
        try:
            window = wait_for(find_window, "Dish window did not open")
            UI_TRACES[window] = trace
            prepare_window(window)

            attrs = XWindowAttributes()
            assert x11.XGetWindowAttributes(display, window, ctypes.byref(attrs))
            win_w, win_h = attrs.width, attrs.height

            wait_ui(window, "rail", condition=lambda node: node["data"]["drawer"])
            wait_for(
                lambda: {"Alfa", "Beta"} <= nav_rows().keys(),
                "Expected Alfa and Beta rows to paint",
                timeout=30,
            )
            reply_node = wait_ui(window, "selection-reply-text-1-0", "Assistant reply did not paint")
            composer_node = wait_ui(window, "composer-input", "Composer did not paint")
            folder_id = f"nav-project-{project}"
            folder_node = wait_ui(window, folder_id, "Folder header did not paint")

            # ------------------------------------------------------------------
            # 1. Linha de sessão: abrir, fechar com Esc, abrir de novo, fechar
            #    clicando fora, e Fixar pelo menu de contexto.
            # ------------------------------------------------------------------
            beta_row = nav_rows()["Beta"]
            bx, by = visible_point(beta_row)
            right_click(window, bx, by)
            session_menu = wait_menu(window, "session-actions-menu", "Session context menu did not open")
            assert_inside_viewport(session_menu, win_w, win_h, "session-actions-menu")
            assert abs(session_menu["bounds"][0] - bx) <= 24, (session_menu["bounds"], bx)
            assert abs(session_menu["bounds"][1] - by) <= 24, (session_menu["bounds"], by)
            assert not nav_rows()["Beta"]["data"]["active"], "Right-click must not activate Beta"

            # Esc fecha.
            press("Escape")
            wait_gone(window, trace, "session-actions-menu", "Escape did not close session context menu")

            # Abrir e fechar pela segunda vez seguida (clique fora).
            right_click(window, bx, by)
            wait_menu(window, "session-actions-menu", "Session context menu did not reopen")
            cx_out, cy_out = visible_point(composer_node)
            click(window, cx_out, cy_out)
            wait_gone(window, trace, "session-actions-menu", "Outside click did not close session context menu")

            # Fixar Beta a partir do menu de contexto.
            right_click(window, bx, by)
            pin_item = wait_menu(window, "session-action-0", "Pin action did not paint")
            click(window, *visible_point(pin_item))
            wait_gone(window, trace, "session-actions-menu", "Session menu did not close after Pin")
            wait_ui(
                window,
                "nav-list",
                "Pin from context menu did not pin Beta",
                condition=lambda node: node["data"]["pinned"][node["data"]["titles"].index("Beta")],
            )
            print("1. Session row context menu passed (open/close x2, anchor, Esc, outside click, Pin)")

            # ------------------------------------------------------------------
            # 2. Cabeçalho do grupo/pasta: copiar caminho, recolher/expandir
            #    (mouse + teclado) e nova sessão nesta pasta + fechar sessão.
            # ------------------------------------------------------------------
            fx, fy = visible_point(folder_node)
            right_click(window, fx, fy)
            folder_menu = wait_menu(window, "folder-context-menu", "Folder context menu did not open")
            assert_inside_viewport(folder_menu, win_w, win_h, "folder-context-menu")
            assert folder_menu["data"]["actions"] == [
                "new-here", "new-other", "toggle-collapse", "copy-path"
            ], folder_menu["data"]

            copy_path_item = wait_menu(window, "folder-context-item-copy-path", "Copy path item missing")
            click(window, *visible_point(copy_path_item))
            wait_gone(window, trace, "folder-context-menu", "Folder menu did not close after copy-path")
            wait_for(
                lambda: clipboard_text() == str(project),
                f"Expected folder path in clipboard, got {clipboard_text()!r}",
            )

            # Recolher grupo via clique.
            right_click(window, fx, fy)
            collapse_item = wait_menu(window, "folder-context-item-toggle-collapse", "Collapse item missing")
            assert collapse_item["data"]["label"] == "Recolher grupo", collapse_item["data"]
            click(window, *visible_point(collapse_item))
            wait_gone(window, trace, "folder-context-menu", "Folder menu did not close after collapse")
            wait_ui(
                window,
                folder_id,
                "Folder did not collapse",
                condition=lambda node: node["data"]["collapsed"] is True,
            )

            # Expandir grupo via teclado (Down x2 + Return).
            right_click(window, fx, fy)
            expand_item = wait_menu(window, "folder-context-item-toggle-collapse", "Expand item missing")
            assert expand_item["data"]["label"] == "Expandir grupo", expand_item["data"]
            press("Down")
            press("Down")
            wait_menu(
                window,
                "folder-context-menu",
                "Keyboard Down did not select toggle-collapse",
                condition=lambda node: node["data"]["selected"] == 2,
            )
            press("Return")
            wait_gone(window, trace, "folder-context-menu", "Enter did not execute/close folder menu")
            wait_ui(
                window,
                folder_id,
                "Folder did not expand via keyboard",
                condition=lambda node: node["data"]["collapsed"] is False,
            )

            # Nova sessão nesta pasta -> cria segunda sessão viva.
            before_live = len(live_rows())
            right_click(window, fx, fy)
            new_here = wait_menu(window, "folder-context-item-new-here", "New session item missing")
            click(window, *visible_point(new_here))
            wait_gone(window, trace, "folder-context-menu", "Folder menu did not close after new-here")
            wait_for(
                lambda: len(live_rows()) == before_live + 1,
                f"Expected live sessions to grow from {before_live}",
                timeout=15,
            )

            # Fechar a nova sessão pelo menu de contexto da linha (via teclado: Down + Return).
            newest_live = next(row for row in live_rows() if row["data"]["title"] != "Alfa")
            right_click(window, *visible_point(newest_live))
            close_item = wait_menu(window, "session-action-1", "Close session item missing")
            assert close_item["data"]["enabled"] is True, close_item["data"]
            press("Down")
            wait_menu(
                window,
                "session-actions-menu",
                "Keyboard Down did not highlight Fechar sessão",
                condition=lambda node: node["data"]["selected"] == 1,
            )
            press("Return")
            wait_gone(window, trace, "session-actions-menu", "Session menu did not close after Fechar")
            wait_for(
                lambda: len(live_rows()) == before_live,
                "Close session from context menu did not close the extra live session",
                timeout=15,
            )
            print("2. Folder header context menu + Close session from row context menu passed")

            # ------------------------------------------------------------------
            # 3. Composer: Selecionar tudo, Cortar, Colar, Copiar.
            # ------------------------------------------------------------------
            composer_node = wait_ui(window, "composer-input")
            click(window, *visible_point(composer_node))
            type_text("ola mundo")
            wait_ui(
                window,
                "frame",
                "Composer did not receive typed draft",
                condition=lambda node: node["data"]["draft"] == "ola mundo",
            )

            # Sem seleção: Cortar e Copiar desabilitados; Colar e Selecionar tudo habilitados.
            right_click(window, *visible_point(composer_node))
            comp_menu = wait_menu(window, "context-menu", "Composer context menu did not open")
            assert_inside_viewport(comp_menu, win_w, win_h, "composer context-menu")
            assert comp_menu["data"]["kind"] == "composer", comp_menu["data"]
            assert comp_menu["data"]["actions"] == ["cut", "copy", "paste", "select-all"], comp_menu["data"]
            assert comp_menu["data"]["enabled"] == [False, False, True, True], comp_menu["data"]

            select_all_item = wait_menu(window, "context-menu-item-select-all", "Select all item missing")
            click(window, *visible_point(select_all_item))
            wait_gone(window, trace, "context-menu", "Composer menu did not close after select-all")
            wait_ui(
                window,
                "composer-input",
                "Select all did not select the draft",
                condition=lambda node: node["data"]["stats"]["selected"] == len("ola mundo"),
            )

            # Com seleção: Copiar grava no clipboard preservando o draft.
            composer_node = wait_ui(window, "composer-input")
            right_click(window, *visible_point(composer_node))
            comp_menu = wait_menu(window, "context-menu", "Composer context menu did not reopen")
            assert comp_menu["data"]["enabled"] == [True, True, True, True], comp_menu["data"]
            copy_item = wait_menu(window, "context-menu-item-copy", "Copy item missing")
            click(window, *visible_point(copy_item))
            wait_gone(window, trace, "context-menu", "Composer menu did not close after copy")
            wait_for(
                lambda: clipboard_text() == "ola mundo",
                f"Copy did not write to clipboard: {clipboard_text()!r}",
            )
            assert trace.node("frame")["data"]["draft"] == "ola mundo"

            # Cortar limpa o draft e grava no clipboard.
            right_click(window, *visible_point(composer_node))
            comp_menu = wait_menu(window, "context-menu", "Composer context menu did not reopen for cut")
            assert comp_menu["data"]["enabled"] == [True, True, True, True], comp_menu["data"]
            cut_item = wait_menu(window, "context-menu-item-cut", "Cut item missing")
            click(window, *visible_point(cut_item))
            wait_gone(window, trace, "context-menu", "Composer menu did not close after cut")
            wait_ui(
                window,
                "frame",
                "Cut did not empty the composer",
                condition=lambda node: node["data"]["draft"] == "",
            )
            wait_for(
                lambda: clipboard_text() == "ola mundo",
                f"Cut did not write to clipboard: {clipboard_text()!r}",
            )

            # Colar devolve o texto ao composer.
            composer_node = wait_ui(window, "composer-input")
            right_click(window, *visible_point(composer_node))
            paste_item = wait_menu(window, "context-menu-item-paste", "Paste item missing")
            click(window, *visible_point(paste_item))
            wait_gone(window, trace, "context-menu", "Composer menu did not close after paste")
            wait_ui(
                window,
                "frame",
                "Paste did not restore the draft",
                condition=lambda node: node["data"]["draft"] == "ola mundo",
            )
            print("3. Composer context menu passed (Select all, Copy, Cut, Paste via clipboard)")

            # ------------------------------------------------------------------
            # 4. Texto da resposta: Copiar resposta e Copiar trecho (seleção).
            # ------------------------------------------------------------------
            reply_node = wait_ui(window, "selection-reply-text-1-0", "Assistant reply not visible")
            rx, ry, rw, rh = reply_node["visible"]
            right_click(window, rx + 24, ry + min(12, rh / 2))
            resp_menu = wait_menu(window, "context-menu", "Response context menu did not open")
            assert_inside_viewport(resp_menu, win_w, win_h, "response context-menu")
            assert resp_menu["data"]["kind"] == "response", resp_menu["data"]
            assert resp_menu["data"]["actions"] == ["copy-reply"], resp_menu["data"]
            copy_reply = wait_menu(window, "context-menu-item-copy-reply", "Copy reply item missing")
            click(window, *visible_point(copy_reply))
            wait_gone(window, trace, "context-menu", "Response menu did not close after copy-reply")
            wait_for(
                lambda: clipboard_text() == EXPECTED_REPLY,
                f"Expected full reply in clipboard, got {clipboard_text()!r}",
            )

            # Seleciona a primeira palavra com duplo clique e valida "Copiar trecho".
            double_click(window, rx + 24, ry + min(12, rh / 2))
            right_click(window, rx + 24, ry + min(12, rh / 2))
            resp_menu = wait_menu(window, "context-menu", "Response menu with selection did not open")
            assert resp_menu["data"]["actions"] == ["copy-selection", "copy-reply"], resp_menu["data"]
            copy_sel = wait_menu(window, "context-menu-item-copy-selection", "Copy selection item missing")
            click(window, *visible_point(copy_sel))
            wait_gone(window, trace, "context-menu", "Response menu did not close after copy-selection")
            wait_for(
                lambda: (text := clipboard_text()) and text in EXPECTED_REPLY and text != EXPECTED_REPLY,
                f"Expected selected snippet in clipboard, got {clipboard_text()!r}",
            )
            print("4. Response text context menu passed (Copiar resposta + Copiar trecho)")

            # ------------------------------------------------------------------
            # 5. Clamp perto da borda inferior-direita e bloqueio com outro menu.
            # ------------------------------------------------------------------
            composer_node = wait_ui(window, "composer-input")
            comp_x, comp_y, comp_w, comp_h = composer_node["visible"]
            right_click(window, comp_x + comp_w - 6, comp_y + comp_h - 6)
            clamped = wait_menu(window, "context-menu", "Clamped context menu did not open")
            assert_inside_viewport(clamped, win_w, win_h, "clamped context-menu")
            press("Escape")
            wait_gone(window, trace, "context-menu", "Escape did not close clamped context menu")

            # Com o seletor de modelos aberto, botão direito não abre menu de contexto.
            click(window, *visible_point(composer_node))
            chord("Control_L", "Shift_L", "m")
            wait_menu(window, "model-picker-probe", "Model picker did not open")
            right_click(window, *visible_point(composer_node))
            time.sleep(0.25)
            expose_window(window)
            assert trace.node("context-menu") is None, "Context menu opened over model picker"
            press("Escape")
            wait_gone(window, trace, "model-picker-probe", "Model picker did not close")
            print("5. Edge clamping and mutual exclusion passed")

            # ------------------------------------------------------------------
            # 6. Bifurcar sessão salva: processo novo com --fork, arquivo novo
            #    e linha viva ativa sem tocar no arquivo nem na sessão original.
            # ------------------------------------------------------------------
            events_path = temp / "events.jsonl"

            def fake_events():
                return read_events(events_path) if events_path.exists() else []

            def flag_target(argv, flag):
                if flag not in argv:
                    return None
                index = argv.index(flag)
                return argv[index + 1] if index + 1 < len(argv) else None

            def process_alive(pid):
                try:
                    os.kill(pid, 0)
                    return True
                except ProcessLookupError:
                    return False

            alfa_path = paths["Alfa"].resolve()
            beta_path = paths["Beta"].resolve()

            def original_pid_from_log():
                for entry in fake_events():
                    session = flag_target(entry.get("argv", []), "--session")
                    if session and Path(session).resolve() == alfa_path:
                        return entry["pid"]
                return None

            original_pid = wait_for(
                original_pid_from_log, "Original Pi process missing from fake Pi log"
            )
            assert process_alive(original_pid), "Original Pi is not alive before fork"
            beta_bytes = beta_path.read_bytes()
            sessions_root = temp / "agent" / "sessions"
            before_files = {path.resolve() for path in sessions_root.rglob("*.jsonl")}
            live_before = len(live_rows())

            beta_row = next(
                node for node in trace.poll().values()
                if node["id"].startswith("nav-saved-") and node["data"]["title"] == "Beta"
            )
            right_click(window, *visible_point(beta_row))
            wait_menu(window, "session-actions-menu", "Saved Beta context menu did not open")
            fork_item = wait_menu(window, "session-action-3", "Fork action did not paint")
            assert fork_item["data"]["label"] == "Bifurcar sessão", fork_item["data"]
            assert fork_item["data"]["enabled"] is True, fork_item["data"]
            click(window, *visible_point(fork_item))
            wait_gone(window, trace, "session-actions-menu", "Session menu did not close after fork")

            wait_for(
                lambda: len(live_rows()) == live_before + 1
                and any(node["data"]["title"] == "Beta" and node["data"]["active"]
                        for node in live_rows()),
                "Fork did not add an active live Beta session",
                timeout=20,
            )
            fork_entry = wait_for(
                lambda: next((
                    entry for entry in fake_events()
                    if entry.get("argv")
                    and flag_target(entry["argv"], "--fork") == str(beta_path)
                    and "--session" not in entry["argv"]
                ), None),
                "Fork did not launch Pi with --fork <Beta> and without --session",
                timeout=20,
            )
            assert fork_entry["pid"] != original_pid, "Fork reused the original Pi process"
            assert Path(fork_entry.get("cwd", "")).resolve() == project.resolve(), fork_entry

            def new_fork_files():
                current = {path.resolve() for path in sessions_root.rglob("*.jsonl")}
                return current - before_files

            new_files = wait_for(
                new_fork_files, "Fork did not create a new session file", timeout=20
            )
            assert len(new_files) == 1, new_files
            assert beta_path not in new_files, new_files
            assert beta_path.read_bytes() == beta_bytes, "Fork modified the original Beta file"
            assert paths["Alfa"].resolve() not in new_files, new_files
            assert process_alive(original_pid), "Fork stopped the original Pi process"
            print("6. Fork session from saved row context menu passed")

            assert process.poll() is None, (temp / "dish.log").read_text()
            print("Context menu smoke passed")
        except Exception:
            if window is not None:
                save_ui_trace(window, "dish-context-menu")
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
