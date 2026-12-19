"""Measure navigation hitboxes on a dedicated Xvfb display.

xvfb-run --server-num=88 -s '-screen 0 1800x1200x24' python3 tests/nav_hover_smoke.py
"""
import math
import os
from pathlib import Path

# Check before loading the shared XTest helpers, which open DISPLAY on import.
assert os.environ.get("DISPLAY") == ":88", "Navigation hover smoke requires Xvfb :88"
helper_path = Path(__file__).with_name("desktop_smoke.py")
helpers = helper_path.read_text().split('with tempfile.TemporaryDirectory(prefix="dish-desktop-") as temp:')[0]
exec(compile(helpers, str(helper_path), "exec"))


def contains(bounds, x, y):
    left, top, width, height = bounds
    return left <= x < left + width and top <= y < top + height


def pointer_matches(pointer, x, y, tolerance=0.1):
    # XInput2 delivers FP1616 subpixel coordinates (e.g. 82.00125 for 82).
    return abs(pointer[0] - x) <= tolerance and abs(pointer[1] - y) <= tolerance


def center(node):
    x, y, width, height = node["visible"]
    return round(x + width / 2), round(y + height / 2)


def move(window, x, y):
    root_x, root_y, child = ctypes.c_int(), ctypes.c_int(), ctypes.c_ulong()
    assert x11.XTranslateCoordinates(display, window, root_window, 0, 0,
                                     ctypes.byref(root_x), ctypes.byref(root_y), ctypes.byref(child))
    assert xtst.XTestFakeMotionEvent(display, -1, root_x.value + x, root_y.value + y, 0)
    x11.XFlush(display)


def row_bounds(rows):
    return {title: row["bounds"] for title, row in rows.items()}


def sweep(window, trace, rows, columns):
    edges = set()
    for row in rows.values():
        _, top, _, height = row["visible"]
        edges.update((math.ceil(top), math.ceil(top + height)))
    positions = set(range(min(edges) - 1, max(edges) + 2, 4))
    positions.update(y + offset for y in edges for offset in (-1, 0, 1))
    by_id = {row["id"]: row for row in rows.values()}

    with trace.path.open() as stream:
        stream.seek(0, os.SEEK_END)
        for x in columns:
            for y in sorted(positions):
                observed = {}
                move(window, x, y)

                def all_rows_reported():
                    while True:
                        offset = stream.tell()
                        line = stream.readline()
                        if not line.endswith("\n"):
                            stream.seek(offset)
                            break
                        node = json.loads(line)
                        if node["id"] == "nav-hover" and pointer_matches(node["data"]["pointer"], x, y):
                            observed[node["data"]["row"]] = node
                    return by_id.keys() <= observed.keys()

                wait_for(all_rows_reported, f"No complete hit test at {(x, y)}")
                hovered = {key for key, node in observed.items() if node["data"]["hovered"]}
                expected = {
                    key for key, row in by_id.items()
                    if contains(row["visible"], *observed[key]["data"]["pointer"])
                }
                assert len(hovered) <= 1 and hovered == expected, ((x, y), hovered, expected, observed)
                assert {key: node["bounds"] for key, node in observed.items()} == {
                    key: row["bounds"] for key, row in by_id.items()
                }, ((x, y), observed)
                print(json.dumps({"pointer": [x, y], "hovered": sorted(hovered),
                                  "bounds": {key: node["bounds"] for key, node in observed.items()}}))


with tempfile.TemporaryDirectory(prefix="dish-nav-hover-") as directory:
    temp = Path(directory)
    project = temp / "hover-project"
    archives = temp / "agent/sessions/test"
    config = temp / "config/dish"
    gates = temp / "run-gates"
    for path in (project, archives, config, gates, temp / "home", temp / "runtime"):
        path.mkdir(parents=True, mode=0o700)
    paths = {}
    for title in ("Alfa", "Beta", "Gama"):
        path = archives / f"{title}.jsonl"
        records = [{"type": "session", "cwd": str(project), "id": title},
                   {"type": "session_info", "name": title}]
        path.write_text("\n".join(map(json.dumps, records)) + "\n")
        os.utime(path, (1720000000, 1720000000))
        paths[title] = path
    (config / "state.json").write_text(json.dumps({
        "window_size": [1600, 1000],
        "navigation_open": True,
        "navigation_width": 200,
        "session_order": "name",
        "appearance": "dark",
        "reduce_motion": True,
        "update_policy": "off",
        "unread_sessions": {str(paths["Beta"]): 1720000000000},
    }))
    wrapper = temp / "fake-pi"
    wrapper.write_text(f'#!/bin/sh\nexec /usr/bin/python3 "{ROOT}/tests/fixtures/fake_pi.py" "$@"\n')
    wrapper.chmod(0o700)
    trace = UiTrace(temp / "ui.jsonl")
    env = dict(os.environ, HOME=str(temp / "home"), DISH_PI_BIN=str(wrapper),
               PI_CODING_AGENT_DIR=str(temp / "agent"), XDG_CONFIG_HOME=str(config.parent),
               XDG_DATA_HOME=str(temp / "data"), XDG_RUNTIME_DIR=str(temp / "runtime"),
               DISH_TEST_UI_LOG=str(trace.path), DISH_TEST_NAV_HOVER="1",
               DISH_FAKE_PI_RUN_GATE_DIR=str(gates), XDG_SESSION_TYPE="x11")
    env.pop("WAYLAND_DISPLAY", None)
    env.pop("PI_CODING_AGENT_SESSION_DIR", None)

    def rows():
        return {node["data"]["title"]: node for node in trace.poll().values()
                if node["id"].startswith(("nav-live-", "nav-saved-"))}

    def beta_read():
        current = rows()
        if current.keys() == paths.keys():
            data = current["Beta"]["data"]
            if data["active"] and not data["unread"] and current["Beta"]["id"].startswith("nav-live-"):
                return current

    with (temp / "dish.log").open("w") as log:
        assert find_window() is None, "An existing Dish window is already on :88"
        process = subprocess.Popen(
            [os.environ.get("DISH_TEST_BIN", str(ROOT / "target/debug/dish")),
             "--session", str(paths["Alfa"]), str(project)],
            env=env, stdout=log, stderr=log)
        window = None
        try:
            window = wait_for(find_window, "Dish did not open on Xvfb :88")
            attributes = XWindowAttributes()
            assert x11.XGetWindowAttributes(display, window, ctypes.byref(attributes))
            assert attributes.root == root_window
            assert (attributes.width, attributes.height) == (1600, 1000)
            UI_TRACES[window] = trace
            prepare_window(window)
            wait_ui(window, "rail", condition=lambda node: node["data"]["drawer"])
            wait_for(lambda: rows().keys() == paths.keys() and rows()["Beta"]["data"]["unread"],
                     "The unread Beta and its neighbors did not paint", timeout=30)
            before = rows()
            # Densidade (#321): linha de sessão ≤52px, sem sobreposição e hit-area ≥24px.
            ordered = sorted(before.values(), key=lambda row: row["bounds"][1])
            for index, row in enumerate(ordered):
                _, top, _, height = row["bounds"]
                assert 40.0 <= height <= 52.0, ("Session row height out of density target", row)
                if index > 0:
                    _, prev_top, _, prev_height = ordered[index - 1]["bounds"]
                    assert top >= prev_top + prev_height, ("Session rows overlap", ordered[index - 1], row)
            action = wait_ui(window, before["Beta"]["data"]["actions"])
            assert action["bounds"][2] >= 24.0 and action["bounds"][3] >= 24.0, (
                "Session action hit-area shrunk below 24px", action)
            columns = (82, center(action)[0])
            sweep(window, trace, before, columns)

            click(window, *center(action))
            wait_for(lambda: trace.node("frame")["data"]["session_menu"], "Session menu did not open")
            assert not rows()["Beta"]["data"]["active"]
            press("Escape")
            wait_for(lambda: not trace.node("frame")["data"]["session_menu"], "Session menu did not close")

            click(window, columns[0], center(before["Beta"])[1])
            after = wait_for(beta_read, "Clicking Beta did not open it and clear the unread state")
            assert row_bounds(before) == row_bounds(after), (before, after)
            sweep(window, trace, after, columns)

            # Finish a real background turn with the pointer over Beta's neighbor.
            chord("Control_L", "l")
            type_text("long-activity-hover")
            press("Return")
            wait_for(lambda: rows()["Beta"]["data"]["running"], "Beta did not start running")
            click(window, columns[0], center(after["Alfa"])[1])
            wait_for(lambda: rows()["Alfa"]["data"]["active"], "Alfa did not become active")
            move(window, columns[0], center(after["Gama"])[1])
            wait_for(lambda: rows()["Gama"]["data"]["hovered"], "Gama did not receive hover")
            running = rows()
            assert row_bounds(running) == row_bounds(after), (running, after)
            (gates / "long-activity-hover").touch()

            def completed():
                current = rows()
                beta = current["Beta"]["data"]
                return current if beta["unread"] and not beta["running"] else None

            done = wait_for(completed, "Background completion did not mark Beta unread")
            assert row_bounds(done) == row_bounds(running), (running, done)
            assert [title for title, row in done.items() if row["data"]["hovered"]] == ["Gama"], done

            action = wait_ui(window, done["Beta"]["data"]["actions"])
            action_x, _, action_width, _ = action["bounds"]
            # The equally wide pin sits immediately to the left of the menu, with a 2 px gap.
            click(window, round(action_x - 2 - action_width / 2), center(action)[1])
            wait_ui(window, "nav-list", "Pin did not affect Beta",
                    condition=lambda node: node["data"]["pinned"][node["data"]["titles"].index("Beta")])

            chord("Control_L", "k")
            wait_ui(window, "nav-search")
            previous = trace.node("nav-list")["data"]["selected"]
            press("Tab")
            wait_ui(window, "nav-list", "Tab did not move the search highlight",
                    condition=lambda node: node["data"]["selected"] != previous)
            print("Navigation hover smoke passed")
        except Exception:
            if window is not None:
                save_ui_trace(window, "dish-nav-hover")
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
