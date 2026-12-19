"""MCP stdio e registro: stdlib, dados sintéticos, nenhuma janela."""
import hashlib
import json
import os
from pathlib import Path
import selectors
import socket
import subprocess
import sys
import tempfile
import threading
import unittest

ROOT = Path(__file__).resolve().parents[1]
BIN = Path(os.environ.get("DISH_TEST_BIN", ROOT / "target/debug/dish")).resolve()
FIELDS = set("details_open navigation_open show_thinking generated_titles completion_sound hidden_models pinned_sessions session_order session_layout project_order appearance reduce_motion theme pi_auto_check pi_auto_install update_policy".split())


class McpTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(prefix="dish-mcp-test-")
        self.addCleanup(self.tmp.cleanup)
        self.home = Path(self.tmp.name)
        self.env = {key: value for key, value in os.environ.items()
                    if not key.startswith(("PI_", "DISH_", "XDG_")) and key not in ("DISPLAY", "WAYLAND_DISPLAY")}
        self.env.update(HOME=str(self.home), XDG_CONFIG_HOME=str(self.home / "config"),
                        XDG_CACHE_HOME=str(self.home / "cache"), XDG_DATA_HOME=str(self.home / "data"),
                        XDG_STATE_HOME=str(self.home / "state"), XDG_RUNTIME_DIR=str(self.home / "runtime"))
        # Nenhum Node: exercita a indisponibilidade sem consultar dados reais.
        self.env["PATH"] = str(self.home / "empty-bin")

    def command(self, *args):
        return subprocess.run([str(BIN), *args], env=self.env, cwd=self.home,
                              capture_output=True, text=True, timeout=10)

    def _mcp_results(self, requests, extra_env=None):
        """Sobe um --mcp-serve, roda os pedidos [(method, params)] e devolve os results."""
        env = dict(self.env)
        env.update(extra_env or {})
        process = subprocess.Popen([str(BIN), "--mcp-serve"], env=env, cwd=self.home,
                                   stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        selector = selectors.DefaultSelector()
        selector.register(process.stdout, selectors.EVENT_READ)
        try:
            def read():
                self.assertTrue(selector.select(timeout=10), "servidor não respondeu")
                line = process.stdout.readline()
                self.assertTrue(line, "servidor encerrou")
                return json.loads(line)

            def send(value):
                process.stdin.write((json.dumps(value) + "\n").encode())
                process.stdin.flush()

            send({"jsonrpc": "2.0", "id": 1, "method": "initialize",
                  "params": {"protocolVersion": "2024-11-05", "capabilities": {},
                             "clientInfo": {"name": "test", "version": "1"}}})
            self.assertEqual(read()["id"], 1)
            send({"jsonrpc": "2.0", "method": "notifications/initialized"})
            results = []
            for index, (method, params) in enumerate(requests, start=2):
                value = {"jsonrpc": "2.0", "id": index, "method": method}
                if params is not None:
                    value["params"] = params
                send(value)
                response = read()
                self.assertEqual(response["id"], index)
                self.assertNotIn("error", response)
                results.append(response["result"])
            process.stdin.close()
            self.assertEqual(process.wait(timeout=5), 0)
            self.assertEqual(process.stderr.read(), b"")
            return results
        finally:
            selector.close()
            if process.poll() is None:
                process.kill()
            for stream in (process.stdin, process.stdout, process.stderr):
                try:
                    stream.close()
                except Exception:
                    pass

    def _fake_control(self, response):
        """Servidor AF_UNIX falso em thread: uma conexão, uma resposta pronta.

        Devolve (sock_path, token, received, thread) — received ganha o
        pedido decodificado quando o cliente se conecta.
        """
        directory = self.home / "control"
        directory.mkdir(parents=True, exist_ok=True)
        sock_path = directory / "control.sock"
        token = "ab" * 32
        token_path = directory / "control.token"
        token_path.write_text(token + "\n")
        token_path.chmod(0o600)
        received = []
        ready = threading.Event()

        def serve():
            server = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            try:
                server.bind(str(sock_path))
                server.listen(1)
                server.settimeout(3)
                ready.set()
                connection, _ = server.accept()
                connection.settimeout(5)
                data = b""
                while b"\n" not in data:
                    chunk = connection.recv(65536)
                    if not chunk:
                        break
                    data += chunk
                received.append(json.loads(data.splitlines()[0].decode()))
                connection.sendall((json.dumps(response) + "\n").encode())
                connection.close()
            except Exception:
                ready.set()
            finally:
                server.close()

        thread = threading.Thread(target=serve, daemon=True)
        thread.start()
        self.assertTrue(ready.wait(timeout=5), "servidor falso não subiu")
        return sock_path, token, received, thread

    def test_stdio_read_only(self):
        state = self.home / "config/dish/state.json"
        state.parent.mkdir(parents=True)
        state.write_text(json.dumps({"generated_titles": False, "navigation_width": 987,
                                     "last_update_etag": "not-exported", "future_field": "not-exported"}))
        before = state.read_bytes(), state.stat().st_mtime_ns
        sessions = self.home / ".pi/agent/sessions/project"
        sessions.mkdir(parents=True)
        for index in range(3):
            (sessions / f"session{index}.jsonl").write_text(
                json.dumps({"type": "session", "id": str(index), "cwd": "/synthetic/project"}) + "\n" +
                json.dumps({"type": "session_info", "name": f"Synthetic {index}"}) + "\n")
        process = subprocess.Popen([str(BIN), "--mcp-serve"], env=self.env, cwd=self.home,
                                   stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        self.addCleanup(lambda: process.poll() is None and process.kill())
        selector = selectors.DefaultSelector()
        self.addCleanup(selector.close)
        selector.register(process.stdout, selectors.EVENT_READ)

        def read():
            self.assertTrue(selector.select(timeout=10), "servidor não respondeu")
            line = process.stdout.readline()
            self.assertTrue(line, "servidor encerrou")
            return json.loads(line)

        def send(value):
            process.stdin.write((json.dumps(value) + "\n").encode())
            process.stdin.flush()

        request_id = 0

        def rpc(method, params=None):
            nonlocal request_id
            request_id += 1
            value = {"jsonrpc": "2.0", "id": request_id, "method": method}
            if params is not None:
                value["params"] = params
            send(value)
            response = read()
            self.assertEqual(response["id"], request_id)
            self.assertEqual(response["jsonrpc"], "2.0")
            self.assertNotIn("error", response)
            return response["result"]

        def call(name, args=None):
            return rpc("tools/call", {"name": name, "arguments": args or {}})

        def data(name, args=None):
            result = call(name, args)
            self.assertFalse(result["isError"])
            value = json.loads(result["content"][0]["text"])
            self.assertEqual(value["source"], "disk")
            self.assertIs(value["gui"], False)
            return value["data"]

        self.assertEqual(rpc("initialize", {"protocolVersion": "2024-11-05", "capabilities": {},
                                          "clientInfo": {"name": "test", "version": "1"}})["protocolVersion"], "2024-11-05")
        send({"jsonrpc": "2.0", "method": "notifications/initialized"})
        listing = rpc("tools/list")["tools"]
        self.assertEqual({tool["name"] for tool in listing},
                         {"dish_status", "dish_preferences", "dish_sessions", "dish_providers", "dish_settings_sections", "dish_session_new", "dish_sessions_create", "dish_session_trash", "dish_open_settings", "dish_preferences_set"})
        read_only = {"dish_status", "dish_preferences", "dish_sessions", "dish_providers", "dish_settings_sections"}
        for tool in listing:
            self.assertIs(tool["annotations"]["readOnlyHint"], tool["name"] in read_only)
            # O id da seção de atalhos é literalmente "keys": a guarda é
            # contra campo de credencial, não contra esse valor do enum.
            schema = json.dumps(tool["inputSchema"]).lower().replace('"keys"', "")
            for term in ("key", "token", "secret", "password", "auth"):
                self.assertNotIn(term, schema)
        prefs = data("dish_preferences")
        self.assertEqual(set(prefs), FIELDS)
        self.assertIs(prefs["generated_titles"], False)
        self.assertNotIn("not-exported", json.dumps(prefs))
        status = data("dish_status")
        self.assertIs(status["gui"], False)
        self.assertIsNone(status["session"])
        self.assertEqual(len(data("dish_sessions")["sessions"]), 3)
        limited = data("dish_sessions", {"cwd": "/synthetic/project", "limit": 2})["sessions"]
        self.assertEqual(len(limited), 2)
        self.assertTrue(all(not session["open"] and not session["running"] for session in limited))
        self.assertEqual(data("dish_sessions", {"cwd": "/elsewhere"})["sessions"], [])
        self.assertEqual(len(data("dish_settings_sections")["sections"]), 9)
        providers = call("dish_providers")
        self.assertIs(providers["isError"], True)
        self.assertEqual(providers["content"][0]["text"], "Não foi possível consultar os provedores do Pi.")
        for name, args in [("dish_sessions", {"limit": 501}), ("dish_preferences", {"extra": 1}),
                           ("dish_open_settings", {})]:
            self.assertIs(call(name, args)["isError"], True)
        process.stdin.write(b"invalid-json\n")
        process.stdin.flush()
        self.assertEqual(read()["error"]["code"], -32700)
        self.assertEqual(set(data("dish_preferences")), FIELDS)  # processo sobrevive ao erro
        process.stdin.close()
        self.assertEqual(process.wait(timeout=2), 0)
        self.assertEqual(process.stderr.read(), b"")
        process.stdout.close()
        process.stderr.close()
        self.assertEqual((state.read_bytes(), state.stat().st_mtime_ns), before)

    def test_session_trash_over_control_socket(self):
        sock_path, token, received, thread = self._fake_control(
            {"ok": True, "result": {"path": "/synthetic/project/session0.jsonl", "title": "Synthetic 0",
                                     "trashed": "/tmp/trash/x.jsonl", "undo": True, "undo_seconds": 10}})
        result, = self._mcp_results(
            [("tools/call", {"name": "dish_session_trash",
                              "arguments": {"path": "/synthetic/project/session0.jsonl"}})],
            {"DISH_CONTROL_SOCKET": str(sock_path)})
        thread.join(timeout=5)
        self.assertFalse(result["isError"])
        self.assertEqual(len(received), 1)
        self.assertEqual(received[0]["token"], token)
        self.assertEqual(received[0]["method"], "session_trash")
        self.assertEqual(received[0]["params"], {"path": "/synthetic/project/session0.jsonl"})
        value = json.loads(result["content"][0]["text"])
        self.assertEqual(value["source"], "gui")
        self.assertIs(value["gui"], True)
        self.assertEqual(value["path"], "/synthetic/project/session0.jsonl")
        self.assertEqual(value["title"], "Synthetic 0")
        self.assertEqual(value["trashed"], "/tmp/trash/x.jsonl")
        self.assertIs(value["undo"], True)
        self.assertEqual(value["undo_seconds"], 10)

    def test_session_trash_cancel_becomes_is_error(self):
        sock_path, _token, received, thread = self._fake_control(
            {"ok": False, "error": "Exclusão cancelada pelo usuário."})
        result, = self._mcp_results(
            [("tools/call", {"name": "dish_session_trash",
                              "arguments": {"path": "/synthetic/project/session0.jsonl"}})],
            {"DISH_CONTROL_SOCKET": str(sock_path)})
        thread.join(timeout=5)
        self.assertEqual(len(received), 1)
        self.assertIs(result["isError"], True)
        self.assertIn("cancelada", result["content"][0]["text"])

    def test_session_trash_invalid_args_never_touch_socket(self):
        sock_path, _token, received, thread = self._fake_control({"ok": True, "result": {}})
        results = self._mcp_results(
            [("tools/call", {"name": "dish_session_trash", "arguments": {}}),
             ("tools/call", {"name": "dish_session_trash", "arguments": {"path": ""}}),
             ("tools/call", {"name": "dish_session_trash", "arguments": {"path": 42}}),
             ("tools/call", {"name": "dish_session_trash", "arguments": {"path": "/x", "extra": True}})],
            {"DISH_CONTROL_SOCKET": str(sock_path)})
        for result in results:
            self.assertIs(result["isError"], True)
        thread.join(timeout=4)
        self.assertEqual(received, [])

    def test_session_trash_without_socket_is_clear_error(self):
        missing = self.home / "missing" / "control.sock"
        result, = self._mcp_results(
            [("tools/call", {"name": "dish_session_trash",
                              "arguments": {"path": "/synthetic/project/session0.jsonl"}})],
            {"DISH_CONTROL_SOCKET": str(missing)})
        self.assertIs(result["isError"], True)
        text = result["content"][0]["text"]
        self.assertIn("Dish em execução", text)
        self.assertNotIn("Comando equivalente", text)

    def test_session_new_ok_over_control_socket(self):
        sock_path, token, received, thread = self._fake_control(
            {"ok": True, "result": {"cwd": "/synthetic/project", "accepted": True, "prompt": True}})
        result, = self._mcp_results(
            [("tools/call", {"name": "dish_session_new",
                              "arguments": {"cwd": "/synthetic/project", "prompt": "começa aqui"}})],
            {"DISH_CONTROL_SOCKET": str(sock_path)})
        thread.join(timeout=5)
        self.assertFalse(result["isError"])
        self.assertEqual(len(received), 1)
        self.assertEqual(received[0]["token"], token)
        self.assertEqual(received[0]["method"], "session_new")
        self.assertEqual(received[0]["params"], {"cwd": "/synthetic/project", "prompt": "começa aqui"})
        value = json.loads(result["content"][0]["text"])
        self.assertEqual(value["source"], "gui")
        self.assertIs(value["gui"], True)
        self.assertIs(value["accepted"], True)
        self.assertEqual(value["cwd"], "/synthetic/project")

    def test_session_new_server_error_becomes_is_error(self):
        sock_path, _token, received, thread = self._fake_control(
            {"ok": False, "error": "Já existe uma sessão sendo aberta synthetic"})
        result, = self._mcp_results(
            [("tools/call", {"name": "dish_session_new", "arguments": {"cwd": "/synthetic/project"}})],
            {"DISH_CONTROL_SOCKET": str(sock_path)})
        thread.join(timeout=5)
        self.assertEqual(len(received), 1)
        self.assertIs(result["isError"], True)
        self.assertIn("Já existe uma sessão sendo aberta synthetic", result["content"][0]["text"])

    def test_session_new_without_socket_suggests_equivalent_command(self):
        missing = self.home / "missing" / "control.sock"
        result, = self._mcp_results(
            [("tools/call", {"name": "dish_session_new",
                              "arguments": {"cwd": "/synthetic/project", "prompt": "olá"}})],
            {"DISH_CONTROL_SOCKET": str(missing)})
        self.assertIs(result["isError"], True)
        text = result["content"][0]["text"]
        self.assertIn('dish /synthetic/project "olá"', text)

    def test_session_new_invalid_args_never_touch_socket(self):
        sock_path, _token, received, thread = self._fake_control({"ok": True, "result": {}})
        results = self._mcp_results(
            [("tools/call", {"name": "dish_session_new", "arguments": {}}),
             ("tools/call", {"name": "dish_session_new", "arguments": {"cwd": "/x", "prompt": 42}}),
             ("tools/call", {"name": "dish_session_new", "arguments": {"cwd": "/x", "extra": True}})],
            {"DISH_CONTROL_SOCKET": str(sock_path)})
        for result in results:
            self.assertIs(result["isError"], True)
        thread.join(timeout=4)
        self.assertEqual(received, [])

    def test_sessions_create_over_control_socket(self):
        sock_path, token, received, thread = self._fake_control(
            {"ok": True, "result": {"created": [
                {"cwd": "/synthetic/a", "prompt": False},
                {"cwd": "/synthetic/b", "prompt": True},
            ], "failed": [], "count": 2}})
        result, = self._mcp_results(
            [("tools/call", {"name": "dish_sessions_create", "arguments": {"sessions": [
                {"cwd": "/synthetic/a"},
                {"cwd": "/synthetic/b", "prompt": "começa aqui"},
            ]}})],
            {"DISH_CONTROL_SOCKET": str(sock_path)})
        thread.join(timeout=5)
        self.assertFalse(result["isError"])
        self.assertEqual(len(received), 1)
        self.assertEqual(received[0]["token"], token)
        self.assertEqual(received[0]["method"], "sessions_create")
        self.assertEqual(received[0]["params"], {"sessions": [
            {"cwd": "/synthetic/a"},
            {"cwd": "/synthetic/b", "prompt": "começa aqui"},
        ]})
        value = json.loads(result["content"][0]["text"])
        self.assertEqual(value["source"], "gui")
        self.assertIs(value["gui"], True)
        self.assertEqual(value["count"], 2)
        self.assertEqual(len(value["created"]), 2)
        self.assertEqual(value["failed"], [])

    def test_sessions_create_invalid_args_never_touch_socket(self):
        sock_path, _token, received, thread = self._fake_control({"ok": True, "result": {}})
        invalid = [
            {},
            {"sessions": "nope"},
            {"sessions": []},
            {"sessions": [{"cwd": f"/synthetic/{index}"} for index in range(5)]},
            {"sessions": [{"prompt": "sem pasta"}]},
            {"sessions": [{"cwd": ""}]},
            {"sessions": [{"cwd": "/synthetic/a", "prompt": 42}]},
            {"sessions": [{"cwd": "/synthetic/a", "extra": True}]},
            {"sessions": [{"cwd": "/synthetic/a"}], "extra": True},
        ]
        results = self._mcp_results(
            [("tools/call", {"name": "dish_sessions_create", "arguments": arguments})
             for arguments in invalid],
            {"DISH_CONTROL_SOCKET": str(sock_path)})
        for result in results:
            self.assertIs(result["isError"], True)
        self.assertEqual(results[2]["content"][0]["text"], "Envie de 1 a 4 sessões por pedido.")
        self.assertEqual(results[3]["content"][0]["text"], "Envie de 1 a 4 sessões por pedido.")
        thread.join(timeout=4)
        self.assertEqual(received, [])

    def test_sessions_create_without_socket_suggests_equivalent_commands(self):
        missing = self.home / "missing" / "control.sock"
        result, = self._mcp_results(
            [("tools/call", {"name": "dish_sessions_create", "arguments": {"sessions": [
                {"cwd": "/synthetic/a"},
                {"cwd": "/synthetic/b", "prompt": "olá"},
            ]}})],
            {"DISH_CONTROL_SOCKET": str(missing)})
        self.assertIs(result["isError"], True)
        text = result["content"][0]["text"]
        self.assertIn("Dish em execução", text)
        self.assertIn('dish /synthetic/a; dish /synthetic/b "olá"', text)

    def test_open_settings_over_control_socket(self):
        sock_path, token, received, thread = self._fake_control(
            {"ok": True, "result": {"section": "about", "opened": True}})
        result, = self._mcp_results(
            [("tools/call", {"name": "dish_open_settings",
                              "arguments": {"section": "about"}})],
            {"DISH_CONTROL_SOCKET": str(sock_path)})
        thread.join(timeout=5)
        self.assertFalse(result["isError"])
        self.assertEqual(len(received), 1)
        self.assertEqual(received[0]["token"], token)
        self.assertEqual(received[0]["method"], "settings_open")
        self.assertEqual(received[0]["params"], {"section": "about"})
        value = json.loads(result["content"][0]["text"])
        self.assertEqual(value["source"], "gui")
        self.assertIs(value["gui"], True)
        self.assertEqual(value["section"], "about")
        self.assertIs(value["opened"], True)

    def test_preferences_set_over_control_socket(self):
        sock_path, token, received, thread = self._fake_control(
            {"ok": True, "result": {"name": "show_thinking", "value": False, "applied": True}})
        result, = self._mcp_results(
            [("tools/call", {"name": "dish_preferences_set",
                              "arguments": {"name": "show_thinking", "value": False}})],
            {"DISH_CONTROL_SOCKET": str(sock_path)})
        thread.join(timeout=5)
        self.assertFalse(result["isError"])
        self.assertEqual(len(received), 1)
        self.assertEqual(received[0]["token"], token)
        self.assertEqual(received[0]["method"], "preferences_set")
        self.assertEqual(received[0]["params"], {"name": "show_thinking", "value": False})
        value = json.loads(result["content"][0]["text"])
        self.assertEqual(value["source"], "gui")
        self.assertIs(value["gui"], True)
        self.assertEqual(value["name"], "show_thinking")
        self.assertIs(value["value"], False)
        self.assertIs(value["applied"], True)

    def test_preferences_set_volume_over_control_socket(self):
        sock_path, _token, received, thread = self._fake_control(
            {"ok": True, "result": {"name": "completion_sound_volume", "value": 35, "applied": True}})
        result, = self._mcp_results(
            [("tools/call", {"name": "dish_preferences_set",
                              "arguments": {"name": "completion_sound_volume", "value": 35}})],
            {"DISH_CONTROL_SOCKET": str(sock_path)})
        thread.join(timeout=5)
        self.assertFalse(result["isError"])
        self.assertEqual(len(received), 1)
        self.assertEqual(received[0]["method"], "preferences_set")
        self.assertEqual(received[0]["params"], {"name": "completion_sound_volume", "value": 35})
        value = json.loads(result["content"][0]["text"])
        self.assertEqual(value["value"], 35)
        self.assertIs(value["applied"], True)

    def test_control_actions_invalid_args_never_touch_socket(self):
        sock_path, _token, received, thread = self._fake_control({"ok": True, "result": {}})
        invalid = [
            ("dish_open_settings", {}),
            ("dish_open_settings", {"section": "desconhecida"}),
            ("dish_open_settings", {"section": 42}),
            ("dish_open_settings", {"section": "about", "extra": True}),
            ("dish_preferences_set", {}),
            ("dish_preferences_set", {"name": "show_thinking"}),
            ("dish_preferences_set", {"name": "desconhecida", "value": True}),
            ("dish_preferences_set", {"name": "show_thinking", "value": "sim"}),
            ("dish_preferences_set", {"name": "show_thinking", "value": 1}),
            ("dish_preferences_set", {"name": "completion_sound_volume", "value": 101}),
            ("dish_preferences_set", {"name": "completion_sound_volume", "value": -1}),
            ("dish_preferences_set", {"name": "completion_sound_volume", "value": 35.5}),
            ("dish_preferences_set", {"name": "completion_sound_volume", "value": True}),
            ("dish_preferences_set", {"name": "show_thinking", "value": True, "extra": 1}),
        ]
        results = self._mcp_results(
            [("tools/call", {"name": name, "arguments": arguments}) for name, arguments in invalid],
            {"DISH_CONTROL_SOCKET": str(sock_path)})
        for result in results:
            self.assertIs(result["isError"], True)
        thread.join(timeout=4)
        self.assertEqual(received, [])

    def test_control_actions_without_socket_are_clear_errors(self):
        missing = self.home / "missing" / "control.sock"
        results = self._mcp_results(
            [("tools/call", {"name": "dish_open_settings", "arguments": {"section": "about"}}),
             ("tools/call", {"name": "dish_preferences_set", "arguments": {"name": "show_thinking", "value": False}}),
             ("tools/call", {"name": "dish_session_trash", "arguments": {"path": "/synthetic/project/session0.jsonl"}})],
            {"DISH_CONTROL_SOCKET": str(missing)})
        for result in results:
            self.assertIs(result["isError"], True)
            text = result["content"][0]["text"]
            self.assertIn("Dish em execução", text)
            self.assertNotIn("Comando equivalente", text)

    def test_tools_list_never_exposes_control_secret(self):
        directory = self.home / "control"
        directory.mkdir(parents=True, exist_ok=True)
        (directory / "control.token").write_text("cd" * 32 + "\n")
        listing, = self._mcp_results(
            [("tools/list", None)],
            {"DISH_CONTROL_SOCKET": str(directory / "control.sock")})
        self.assertNotIn("cd" * 32, json.dumps(listing))
        session_new = next(tool for tool in listing["tools"] if tool["name"] == "dish_session_new")
        self.assertIs(session_new["annotations"]["readOnlyHint"], False)
        schema = session_new["inputSchema"]
        self.assertEqual(schema["required"], ["cwd"])
        self.assertIs(schema["additionalProperties"], False)
        self.assertEqual(set(schema["properties"]), {"cwd", "prompt"})
        sessions_create = next(tool for tool in listing["tools"] if tool["name"] == "dish_sessions_create")
        self.assertIs(sessions_create["annotations"]["readOnlyHint"], False)
        create_schema = sessions_create["inputSchema"]
        self.assertEqual(create_schema["required"], ["sessions"])
        self.assertIs(create_schema["additionalProperties"], False)
        self.assertEqual(set(create_schema["properties"]), {"sessions"})
        batch_schema = create_schema["properties"]["sessions"]
        self.assertEqual((batch_schema["minItems"], batch_schema["maxItems"]), (1, 4))
        self.assertEqual(batch_schema["items"]["required"], ["cwd"])
        self.assertIs(batch_schema["items"]["additionalProperties"], False)
        self.assertEqual(set(batch_schema["items"]["properties"]), {"cwd", "prompt"})
        open_settings = next(tool for tool in listing["tools"] if tool["name"] == "dish_open_settings")
        self.assertIs(open_settings["annotations"]["readOnlyHint"], False)
        self.assertEqual(open_settings["inputSchema"]["required"], ["section"])
        self.assertEqual(len(open_settings["inputSchema"]["properties"]["section"]["enum"]), 9)
        session_trash = next(tool for tool in listing["tools"] if tool["name"] == "dish_session_trash")
        self.assertIs(session_trash["annotations"]["readOnlyHint"], False)
        trash_schema = session_trash["inputSchema"]
        self.assertEqual(trash_schema["required"], ["path"])
        self.assertIs(trash_schema["additionalProperties"], False)
        self.assertEqual(set(trash_schema["properties"]), {"path"})
        prefs_set = next(tool for tool in listing["tools"] if tool["name"] == "dish_preferences_set")
        self.assertIs(prefs_set["annotations"]["readOnlyHint"], False)
        self.assertEqual(set(prefs_set["inputSchema"]["required"]), {"name", "value"})
        self.assertEqual(len(prefs_set["inputSchema"]["properties"]["name"]["enum"]), 8)
        for tool in listing["tools"]:
            lowered = json.dumps(tool["inputSchema"]).lower().replace('"keys"', "")
            for term in ("key", "token", "secret", "password", "auth"):
                self.assertNotIn(term, lowered)

    def test_provider_projection_excludes_unlisted_fields(self):
        node = self.home / "empty-bin/node"
        node.parent.mkdir()
        payload = {"ok": True, "data": {"pi": {"version": "1.5.0"}, "providers": [
            {"id": "synthetic", "models": 3, "configured": True, "source": "stored",
             "future_field": "never-export", "auth": {"api_key": {"name": "never-export"},
                                                         "oauth": {"name": "never-export"}}}]}}
        node.write_text("#!" + sys.executable + "\nprint(" + repr(json.dumps(payload)) + ")\n")
        node.chmod(0o700)
        requests = [{"jsonrpc": "2.0", "id": index, "method": "tools/call",
                     "params": {"name": name, "arguments": {}}}
                    for index, name in enumerate(("dish_providers", "dish_status"), 1)]
        result = subprocess.run([str(BIN), "--mcp-serve"], env=self.env, cwd=self.home,
                                input="".join(json.dumps(request) + "\n" for request in requests),
                                text=True, capture_output=True, timeout=10)
        self.assertEqual(result.returncode, 0, result.stderr)
        responses = [json.loads(line)["result"] for line in result.stdout.splitlines()]
        self.assertEqual(len(responses), 2)
        data = [json.loads(response["content"][0]["text"])["data"] for response in responses]
        self.assertEqual(data[0]["providers"], [{"id": "synthetic", "models": 3,
                                               "configured": True, "source": "stored"}])
        self.assertEqual(data[1]["pi_version"], "1.5.0")
        self.assertNotIn("never-export", result.stdout)

    def test_registry_ownership_and_idempotence(self):
        path = self.home / ".pi/agent/mcp.json"
        path.parent.mkdir(parents=True)
        foreign = b'{ "mcpServers": {"dish": {"command":"foreign"}} }\n'
        path.write_bytes(foreign)
        before = hashlib.sha256(path.read_bytes()).hexdigest()
        result = self.command("--install-mcp")
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(hashlib.sha256(path.read_bytes()).hexdigest(), before)
        self.assertEqual(self.command("--uninstall-mcp").returncode, 0)
        self.assertEqual(path.read_bytes(), foreign)
        path.write_text('{"mcpServers":{"other":{"command":"other"}},"extra":true}')
        self.assertEqual(self.command("--install-mcp").returncode, 0)
        first = path.read_bytes(), path.stat().st_mtime_ns
        self.assertEqual(self.command("--install-mcp").returncode, 0)
        self.assertEqual((path.read_bytes(), path.stat().st_mtime_ns), first)
        self.assertEqual(json.loads(path.read_bytes())["mcpServers"]["dish"]["x-dish-managed"], "176")
        self.assertEqual(self.command("--uninstall-mcp").returncode, 0)
        self.assertEqual(json.loads(path.read_bytes()), {"mcpServers": {"other": {"command": "other"}}, "extra": True})
        first = path.read_bytes(), path.stat().st_mtime_ns
        self.assertEqual(self.command("--uninstall-mcp").returncode, 0)
        self.assertEqual((path.read_bytes(), path.stat().st_mtime_ns), first)
        self.assertEqual(self.command("--install-mcp", "--project").returncode, 0)
        self.assertTrue((self.home / ".pi/mcp.json").exists())
        self.assertNotEqual(self.command("--model", "test", "--mcp-serve").returncode, 0)

    def test_help_lists_install_agent(self):
        result = self.command("--help")
        self.assertEqual(result.returncode, 0)
        self.assertIn("--install-agent", result.stdout)
        self.assertIn("--uninstall-agent", result.stdout)

    def test_install_agent_creates_skills_and_is_idempotent(self):
        roots = self.home / ".pi/agent/skills"
        result = self.command("--install-agent")
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        first = {}
        for name in ("dish-settings", "dish-sessions", "dish-diagnose"):
            path = roots / name / "SKILL.md"
            self.assertTrue(path.is_file(), path)
            content = path.read_bytes()
            self.assertTrue(content)
            self.assertIn(b'dish-managed: "176"', content)
            first[path] = (hashlib.sha256(content).hexdigest(), path.stat().st_mtime_ns)
        result = self.command("--install-agent")
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        for path, expected in first.items():
            self.assertEqual((hashlib.sha256(path.read_bytes()).hexdigest(),
                              path.stat().st_mtime_ns), expected)

    def test_install_agent_project_uses_cwd(self):
        result = self.command("--install-agent", "--project")
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("confiar no projeto", result.stdout)
        for name in ("dish-settings", "dish-sessions", "dish-diagnose"):
            path = self.home / ".pi/skills" / name / "SKILL.md"
            self.assertTrue(path.is_file(), path)
            self.assertIn(b'dish-managed: "176"', path.read_bytes())
        self.assertFalse((self.home / ".pi/agent/skills").exists())

    def test_uninstall_agent_removes_skills_and_is_idempotent(self):
        self.assertEqual(self.command("--install-agent").returncode, 0)
        result = self.command("--uninstall-agent")
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        for name in ("dish-settings", "dish-sessions", "dish-diagnose"):
            self.assertFalse((self.home / ".pi/agent/skills" / name / "SKILL.md").exists())
            self.assertFalse((self.home / ".pi/agent/skills" / name).exists())
        result = self.command("--uninstall-agent")
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_agent_skills_never_touch_foreign_skill(self):
        foreign = self.home / ".pi/agent/skills/dish-sessions/SKILL.md"
        foreign.parent.mkdir(parents=True)
        foreign.write_bytes(b"---\nname: dish-sessions\ndescription: alheia\n---\nconteudo\n")
        before = hashlib.sha256(foreign.read_bytes()).hexdigest()
        result = self.command("--install-agent")
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(hashlib.sha256(foreign.read_bytes()).hexdigest(), before)
        for name in ("dish-settings", "dish-diagnose"):
            self.assertFalse((self.home / ".pi/agent/skills" / name / "SKILL.md").exists())
        result = self.command("--uninstall-agent")
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(hashlib.sha256(foreign.read_bytes()).hexdigest(), before)

    def test_agent_invalid_argument_combinations_create_nothing(self):
        cases = [("--install-agent", "extra"), ("--install-agent", "--mcp-serve"),
                 ("--install-agent", "--project", "extra"),
                 ("--install-agent", "--uninstall-agent")]
        for args in cases:
            result = self.command(*args)
            self.assertNotEqual(result.returncode, 0, args)
            self.assertFalse((self.home / ".pi/agent/skills").exists(), args)
            self.assertFalse((self.home / ".pi/skills").exists(), args)


if __name__ == "__main__":
    unittest.main(verbosity=2)
