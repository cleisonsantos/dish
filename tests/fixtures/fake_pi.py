#!/usr/bin/env python3
"""Local test fixture: no model, network access, or user files."""
import json
import os
import queue
import sys
import threading
import time

if sys.argv[1:4] == ["mcp", "list", "--json"]:
    # Synthetic read-only inventory for the settings smoke. The log line (same
    # shape as the command log) lets the smoke count executions, and the delay
    # lets the interface paint "checking" before the process exits.
    if os.environ.get("DISH_FAKE_PI_LOG"):
        with open(os.environ["DISH_FAKE_PI_LOG"], "a") as log:
            log.write(json.dumps({"pid": os.getpid(), "cwd": os.getcwd(),
                                  "argv": sys.argv[1:],
                                  "command": {"type": "mcp_list"}}) + "\n")
    time.sleep(1.2)
    print('{"servers":[{"name":"synthetic","scope":"global",'
          '"source":"/tmp/agent/mcp.json","enabled":true,'
          '"exposure":"codemode","transport":"synthetic-mcp",'
          '"state":"connected","tools":["alpha","beta"],'
          '"toolExposure":{"alpha":"direct"},"resources":true},'
          '{"name":"offline","scope":"global",'
          '"source":"/tmp/agent/mcp.json","enabled":false,'
          '"exposure":"direct","transport":"offline-mcp",'
          '"state":"disabled","tools":[]}],"errors":[]}')
    sys.exit(0)

if "--version" in sys.argv:
    print("0.84.4")
    sys.exit(0)

lock = threading.Lock()
session_file = None
session_name = None
session_id = str(os.getpid())
if "--session" in sys.argv:
    session_file = sys.argv[sys.argv.index("--session") + 1]
if "--fork" in sys.argv:
    source = sys.argv[sys.argv.index("--fork") + 1]
    with open(source, encoding="utf-8") as session:
        source_lines = session.readlines()
    inherited = []
    for line in source_lines[1:]:
        inherited.append(line)
        try:
            entry = json.loads(line)
        except ValueError:
            continue
        if entry.get("type") == "session_info" and isinstance(entry.get("name"), str):
            session_name = entry["name"]
    session_id = f"fork-{os.getpid()}"
    agent_dir = os.environ.get("PI_CODING_AGENT_DIR") or os.path.join(
        os.path.expanduser("~"), ".pi", "agent")
    fork_sessions = os.path.join(agent_dir, "sessions", "fork")
    os.makedirs(fork_sessions, exist_ok=True)
    session_file = os.path.join(
        fork_sessions, f"{int(time.time() * 1000)}-{os.getpid()}.jsonl")
    with open(session_file, "w", encoding="utf-8") as session:
        session.write(json.dumps(
            {"type": "session", "cwd": os.getcwd(), "id": session_id}) + "\n")
        session.writelines(inherited)
opened_saved = session_file is not None


def _under_chat(cwd):
    # Aditivo do histórico de chat (#169): como o Pi real, uma conversa nova
    # num cwd sob <data>/dish/chat ganha arquivo de sessão próprio, com o
    # cwd de chat no cabeçalho — é ele que a descoberta do Dish encontra.
    # Fora do chat o comportamento continua o de sempre: nenhum arquivo.
    data = os.environ.get("XDG_DATA_HOME") or os.path.join(
        os.path.expanduser("~"), ".local", "share")
    root = os.path.realpath(os.path.join(data, "dish", "chat"))
    real = os.path.realpath(cwd)
    return real == root or real.startswith(root + os.sep)


if session_file is None and _under_chat(os.getcwd()):
    agent_dir = os.environ.get("PI_CODING_AGENT_DIR") or os.path.join(
        os.path.expanduser("~"), ".pi", "agent")
    chat_sessions = os.path.join(agent_dir, "sessions", "chat")
    os.makedirs(chat_sessions, exist_ok=True)
    session_file = os.path.join(
        chat_sessions, f"{os.getpid()}-{int(time.time() * 1000)}.jsonl")
    with open(session_file, "w", encoding="utf-8") as session:
        session.write(json.dumps(
            {"type": "session", "cwd": os.getcwd(), "id": str(os.getpid())}) + "\n")
level = "low"
# Modelo corrente deste processo: set_model o troca e get_state o devolve,
# como o Pi real (a confirmação volta no data da resposta ao set_model).
current_model = {"id": "fake-model", "provider": "test", "reasoning": True}
if os.environ.get("DISH_FAKE_PI_DIAGNOSTIC"):
    # Synthetic payloads for the privacy smoke: one invalid JSONL frame on
    # stdout and one stderr error. Neither may reach the app's default logs.
    secret = "sk-live-SYNTHETIC-PRIVACY-0123456789"
    print(f'{{"type":"message","token":"{secret}"', flush=True)
    print(f"fatal Error: token={secret}", file=sys.stderr, flush=True)
running = False
prompts = queue.Queue()
dialog_answer = threading.Event()
selection_response = ("Primeiro **parágrafo** com ação e café.\n\n"
                      "Segundo parágrafo selecionável.\n\n"
                      "```sh\nprintf 'ação\\n'\necho café\n```\n\n"
                      "Final da resposta.")


def emit(record):
    with lock:
        print(json.dumps(record), flush=True)
        if os.environ.get("DISH_FAKE_PI_LOG"):
            with open(os.environ["DISH_FAKE_PI_LOG"], "a") as log:
                log.write(json.dumps({"pid": os.getpid(), "cwd": os.getcwd(),
                                      "argv": sys.argv[1:], "record": record}) + "\n")


def run(message, images):
    global level
    emit({"type": "agent_start"})
    if message == "test-exit":
        os._exit(1)
    if message == "test-empty":
        emit({"type": "agent_end", "messages": []})
        return
    content = [{"type": "text", "text": message}] + images
    if session_file and _under_chat(os.getcwd()):
        # A linha do usuário é o título que a descoberta do Dish lê.
        with open(session_file, "a", encoding="utf-8") as session:
            session.write(json.dumps({"type": "message", "message": {
                "role": "user", "content": content}}) + "\n")
    emit({"type": "message_start", "message": {"role": "user", "content": content}})
    emit({"type": "message_end", "message": {"role": "user", "content": content}})
    assistant_start = {"role": "assistant", "content": []}
    if message.startswith("metadata"):
        assistant_start["timestamp"] = int(time.time() * 1000)
    emit({"type": "message_start", "message": assistant_start})
    if message == "metadata-tool":
        call = {"type": "toolCall", "id": "metadata-live-call", "name": "bash",
                "arguments": {"command": "printf 'ação\\n'\necho COMANDO_AO_VIVO"}}
        emit({"type": "message_end", "message": {
            **assistant_start, "stopReason": "toolUse", "content": [call]}})
        emit({"type": "tool_execution_start", "toolCallId": call["id"], "toolName": "bash", "args": call["arguments"]})
        time.sleep(0.2)
        result = {"content": [{"type": "text", "text": "ação\nCOMANDO_AO_VIVO"}]}
        emit({"type": "tool_execution_end", "toolCallId": call["id"], "toolName": "bash", "result": result, "isError": False})
        emit({"type": "message_end", "message": {"role": "toolResult", "toolCallId": call["id"],
              "timestamp": int(time.time() * 1000), "isError": False, **result}})
        emit({"type": "agent_end", "messages": []})
        return
    emit({"type": "message_update", "assistantMessageEvent": {
        "type": "text_start", "contentIndex": 0}})
    if message == "select-many":
        dialog_answer.clear()
        options = ["PRIMEIRA alternativa"] + [
            f"Alternativa {index:03d} para revisar o código" for index in range(1, 59)
        ] + ["ULTIMA alternativa"]
        options[30] += " com uma descrição longa que precisa quebrar em várias linhas " * 4
        emit({"type": "extension_ui_request", "method": "select", "id": "fake-select-many",
              "title": "Escolher alternativa", "options": options,
              "message": "Leia as opções antes de continuar. " * 30})
        dialog_answer.wait(60)
    if message == "dialog":
        time.sleep(0.5)
        level = "max"
        emit({"type": "thinking_level_changed", "level": level})
        emit({"type": "extension_ui_request", "method": "input",
              "id": "fake-dialog", "title": "Fake Pi needs input"})
        dialog_answer.wait(10)
    for index in range(5):
        time.sleep(0.2 if message.startswith("long-activity") else 0.5 if message.startswith("long") else 0.2)
        stream_gate = os.environ.get("DISH_FAKE_PI_STREAM_GATE_DIR")
        if stream_gate and message == "long-search-stability":
            # Let the regression test inspect search while advancing one delta
            # at a time. Normal fixtures and real Pi are unaffected.
            with open(os.path.join(stream_gate, f"ready-{index}"), "w") as ready:
                ready.write("ready")
            deadline = time.monotonic() + 30
            while not os.path.exists(os.path.join(stream_gate, f"release-{index}")) and time.monotonic() < deadline:
                time.sleep(0.01)
        delta = f"{message} / {os.path.basename(os.getcwd())} / {index}\n"
        if message == "table":
            delta = ("Tabela de teste\n\n| Arquivo | Avaliação |\n| --- | --- |\n"
                     "| `dish-icon.svg` | Conceito próprio, mas sobrecarregado. |\n"
                     "| `dish-logo.svg` | Prato em perspectiva, com filete dourado. |\n\n") if index == 0 else ""
        elif message == "selection":
            delta = selection_response if index == 0 else ""
        elif message == "long-scroll" and index == 0:
            delta = "\n\n".join(f"Parágrafo de teste {i}: conteúdo para ler sem saltos." for i in range(100)) + "\n\n"
        emit({"type": "message_update", "assistantMessageEvent": {
            "type": "text_delta", "contentIndex": 0,
            "delta": delta}})
    gate_dir = os.environ.get("DISH_FAKE_PI_RUN_GATE_DIR")
    if gate_dir and message.startswith("long-activity"):
        # Deterministic UI tests release completion only after navigating away.
        deadline = time.monotonic() + 30
        while not os.path.exists(os.path.join(gate_dir, message)) and time.monotonic() < deadline:
            time.sleep(0.05)
    if message == "test-error":
        emit({"type": "turn_end", "message": {"role": "assistant", "stopReason": "error", "errorMessage": "Synthetic failure"}})
    emit({"type": "message_end", "message": {"role": "assistant",
          "stopReason": "aborted" if message == "test-interrupted" else "error" if message == "test-error" else "stop",
          "content": [{"type": "text", "text": (
              "| Arquivo | Avaliação |\n| --- | --- |\n"
              "| `dish-icon.svg` | Conceito próprio, mas sobrecarregado. |\n"
              "| `dish-logo.svg` | Prato em perspectiva, com filete dourado. |"
          ) if message == "table" else selection_response if message == "selection" else f"Finished {message} in {os.getcwd()}"}]}})
    emit({"type": "agent_end", "messages": []})


def worker():
    global running
    while True:
        message, images = prompts.get()
        running = True
        run(message, images)
        running = False
        emit({"type": "queue_update", "steering": [], "followUp": []})
        emit({"type": "agent_settled"})


threading.Thread(target=worker, daemon=True).start()


for line in sys.stdin:
    command = json.loads(line)
    kind = command["type"]
    if os.environ.get("DISH_FAKE_PI_LOG"):
        with lock:
            with open(os.environ["DISH_FAKE_PI_LOG"], "a") as log:
                log.write(json.dumps({"pid": os.getpid(), "cwd": os.getcwd(),
                                      "argv": sys.argv[1:], "command": command}) + "\n")
    if kind == "test_exit":
        sys.exit(0)
    data = {"pid": os.getpid(), "cwd": os.getcwd()}
    if kind == "get_state":
        data.update({"sessionId": session_id, "sessionFile": session_file,
                     "sessionName": session_name, "thinkingLevel": level,
                     "isStreaming": running,
                     "model": current_model})
    elif kind == "get_available_thinking_levels":
        data["levels"] = ["off", "low", "high", "max"]
    elif kind == "get_available_models":
        models = [{"id": "fake-model", "provider": "test", "reasoning": True}]
        # O login de provedor grava no auth.json do agente (fixture do SDK).
        # Reler aqui é o que torna visível a atualização da conversa aberta.
        try:
            with open(os.path.join(os.environ.get("PI_CODING_AGENT_DIR", ""), "auth.json")) as auth:
                stored = json.load(auth)
        except (OSError, ValueError):
            stored = {}
        if "anthropic" in stored:
            models.append({"id": "claude-fake", "provider": "anthropic", "reasoning": True})
        data["models"] = models
    elif kind == "get_messages" and os.environ.get("DISH_FAKE_METADATA_HISTORY"):
        with open(os.environ["DISH_FAKE_METADATA_HISTORY"], encoding="utf-8") as history:
            data["messages"] = json.load(history)
    elif kind == "get_messages":
        data["messages"] = [
            {"role": "user" if index % 2 == 0 else "assistant",
             "content": [{"type": "text", "text": f"Saved conversation message {index}"}]}
            for index in range(24)
        ] if opened_saved else []
    elif kind == "get_commands":
        data["commands"] = []
    elif kind == "set_model":
        current_model = {"id": command["modelId"], "provider": command["provider"],
                         "reasoning": True}
        data.update(current_model)
    elif kind == "set_thinking_level":
        level = command["level"]
    elif kind == "prompt":
        if running:
            emit({"type": "queue_update", "steering": [], "followUp": [command["message"]]})
        prompts.put((command["message"], command.get("images", [])))
    elif kind == "extension_ui_response":
        dialog_answer.set()
    emit({"type": "response", "id": command.get("id"), "command": kind,
          "success": True, "data": data})
