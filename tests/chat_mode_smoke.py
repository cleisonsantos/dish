"""Xvfb UI test: modo chat do #169 (toggle, sessão sem projeto, anexo e persistência).
O app abre em Desenvolver com um projeto e uma sessão salva. O segmento Chat
esconde a navegação, sobe um Pi próprio em $XDG_DATA_HOME/dish/chat/main e
grava workspace_mode=chat. A resposta do Pi falso é provada por OCR e pelo log
do processo. Sem argumentos, o relançamento abre direto no Chat; Desenvolver
traz a navegação de volta sem listar a conversa de chat entre as sessões.
"""
from pathlib import Path
helper_path = Path(__file__).with_name("desktop_smoke.py")
helpers = helper_path.read_text().split('with tempfile.TemporaryDirectory(prefix="dish-desktop-") as temp:')[0]
exec(compile(helpers, str(helper_path), "exec"))
with tempfile.TemporaryDirectory(prefix="dish-chat-mode-") as temporary:
    temp = Path(temporary)
    project = temp / "projeto"
    project.mkdir()
    (temp / "home").mkdir()
    agent = temp / "agent"
    sessions = agent / "sessions" / "test"
    sessions.mkdir(parents=True)
    archive = sessions / "arquivo.jsonl"
    archive.write_text(
        json.dumps({"type": "session", "cwd": str(project), "id": "projeto-169"}) + "\n"
        + json.dumps({"type": "session_info", "name": "Projeto"}) + "\n")
    # Credencial sintética do passo 7b: o fake Pi só expõe o claude-fake
    # (anthropic) no catálogo quando o auth.json do agente tem a chave
    # "anthropic" — é o modelo do outro provedor na troca do modo chat.
    (agent / "auth.json").write_text(json.dumps(
        {"anthropic": {"type": "api_key", "key": "fake"}}))
    wrapper = temp / "fake-pi"
    wrapper.write_text(f'#!/bin/sh\nexec /usr/bin/python3 "{ROOT}/tests/fixtures/fake_pi.py" "$@"\n')
    wrapper.chmod(0o700)
    config = temp / "config" / "dish"
    config.mkdir(parents=True)
    state = config / "state.json"
    # A gaveta precisa começar aberta e a janela larga: sem as duas chaves a
    # navegação recolhe sozinha e o `nav-list` nunca é pintado.
    state.write_text(json.dumps({"appearance": "dark", "window_size": [1600, 1000],
                                 "navigation_open": True}))
    # Anexo do passo 7: o clipe lê este arquivo a cada clique e entrega o
    # caminho ao mesmo `attach_paths` de colar e soltar. `inspect_file`
    # canonicaliza, então é o canônico que `compose_message` cita no prompt.
    nota = temp / "nota.txt"
    nota.write_text("conteúdo do anexo", encoding="utf-8")
    nota = nota.resolve()
    pick_paths = temp / "pick-paths.txt"
    pick_paths.write_text(f"{nota}\n")
    events_path = temp / "events.jsonl"
    chat_dir = temp / "data" / "dish" / "chat" / "main"
    env = dict(os.environ, HOME=str(temp / "home"), DISH_PI_BIN=str(wrapper),
               PI_CODING_AGENT_DIR=str(agent), XDG_CONFIG_HOME=str(temp / "config"),
               XDG_DATA_HOME=str(temp / "data"), DISH_FAKE_PI_LOG=str(events_path),
               DISH_TEST_PICK_PATHS=str(pick_paths), DISH_DEBUG="ingest",
               XDG_SESSION_TYPE="x11")
    env.pop("WAYLAND_DISPLAY", None)
    env.pop("PI_CODING_AGENT_SESSION_DIR", None)
    log = open(temp / "dish.log", "w")
    binary = os.environ.get("DISH_TEST_BIN", str(ROOT / "target/release/dish"))
    def launch(ui_log, *arguments):
        return subprocess.Popen([binary, *arguments],
                                env=dict(env, DISH_TEST_UI_LOG=str(ui_log)),
                                stdout=log, stderr=log)
    def events():
        return read_events(events_path)
    def pi_pids():
        return {entry["pid"] for entry in events() if "pid" in entry}
    def live_pids(pids):
        """`kill(pid, 0)` não envia sinal: só diz se o pid ainda existe.
        ProcessLookupError = morto; PermissionError = vivo, de outro dono."""
        alive = set()
        for pid in pids:
            try:
                os.kill(pid, 0)
            except ProcessLookupError:
                continue
            except PermissionError:
                pass
            alive.add(pid)
        return alive
    def stop(current):
        if current.poll() is None:
            current.terminate()
            try:
                current.wait(timeout=5)
            except subprocess.TimeoutExpired:
                current.kill()
                current.wait()
        # O Dish pode sair antes dos Pi que abriu; um deles ainda escrevendo em
        # events.jsonl faz o TemporaryDirectory falhar com "Directory not
        # empty". Só a pasta é apagada quando não existe mais nenhum pid do
        # log, e o conjunto de pids precisa parar de crescer: um Pi recém-aberto
        # pelo Dish ainda não escreveu a primeira linha (daí dois polls iguais).
        pids, survivors, deadline = set(), set(), time.monotonic() + 5
        while True:
            known = pi_pids()
            survivors = live_pids(known)
            if not survivors and known == pids:
                break
            pids = known
            if time.monotonic() >= deadline:
                break
            time.sleep(0.05)
        log.flush()
        assert not survivors, (
            f"Pi(s) {sorted(survivors)} continuam vivos depois do Dish sair; "
            f"a pasta temporária não pode ser apagada com escritor ativo")
    def saved_state():
        # A escrita é atômica: no meio dela o arquivo some ou fica parcial.
        try:
            return json.loads(state.read_text())
        except (FileNotFoundError, json.JSONDecodeError):
            return {}
    window = None
    def wait_probe(identity, description, condition=lambda node: True, timeout=30):
        """Espera um probe pintado; expõe a janela a cada poll.
        Xvfb não tem WM: sem `expose_window` repetido a janela não recebe o
        primeiro frame e nenhum probe chega ao trace.
        """
        def ready():
            expose_window(window)
            node = UI_TRACES[window].node(identity)
            return node and visible_point(node) and condition(node)
        wait_for(ready, description, timeout=timeout)
        return UI_TRACES[window].node(identity)
    def wait_absent(identity, description, after=None, timeout=30):
        """Ausência depois de um clique só vale num frame posterior: o trace
        anterior ainda carrega o nó que o `cx.notify()` vai remover. Sem
        `after`, o frame atual basta (o app pode já estar parado)."""
        def ready():
            expose_window(window)
            trace = UI_TRACES[window]
            return (after is None or trace.generation > after) and trace.node(identity) is None
        wait_for(ready, description, timeout=timeout)
    def ready_window(ui_log):
        wait_for(lambda: find_window(), "Janela do Dish não foi criada", timeout=30)
        found = find_window()
        UI_TRACES[found] = UiTrace(ui_log)
        prepare_window(found)
        x11.XSetInputFocus(display, found, 1, 0)
        return found
    def nav_data():
        node = UI_TRACES[window].node("nav-list") if window else None
        return node["data"] if node else None
    def chat_pid():
        # O fake Pi registra o `cwd` de cada comando: é a prova de qual
        # diretório cada processo usa.
        return next((entry["pid"] for entry in events()
                     if Path(entry["cwd"]).resolve() == chat_dir.resolve()
                     and entry.get("command", {}).get("type") in ("get_state", "get_messages")), None)
    def prompt_received(pid):
        return any(entry.get("pid") == pid
                   and entry.get("command", {}).get("type") == "prompt"
                   and entry["command"].get("message") == "chatmode"
                   for entry in events())
    def attachment_prompt_received(pid):
        """O composer cita o texto digitado e o caminho canônico do anexo."""
        expected = f'leia o anexo\n\nArquivos anexados:\n- "{nota}"'
        return any(entry.get("pid") == pid
                   and entry.get("command", {}).get("type") == "prompt"
                   and entry["command"].get("message") == expected
                   for entry in events())
    def has_project_nav(data):
        """Navegação de Desenvolver com o projeto e sem a conversa de chat.
        A conversa de chat tem título "chatmode" (primeira mensagem), então o
        filtro é o que a mantém fora de `titles`."""
        return bool(data and "Projeto" in data["titles"]
                    and "chatmode" not in data["titles"]
                    and any(Path(path).resolve() == project.resolve()
                            for path in data["projects"]))
    def transcript_data():
        node = UI_TRACES[window].node("transcript") if window else None
        return node["data"] if node else None
    process = launch(temp / "ui-1.jsonl", str(project))
    try:
        # Passo 1: abre em Desenvolver.
        window = ready_window(temp / "ui-1.jsonl")
        wait_probe("mode-switch", "Toggle de modo não apareceu no modo Desenvolver",
                   condition=lambda node: node["data"]["mode"] == "develop")
        # Passo 2: a sessão salva do projeto está na navegação.
        wait_probe("nav-list", "Lista de navegação não apareceu no modo Desenvolver")
        wait_for(lambda: "Projeto" in (nav_data() or {}).get("titles", []),
                 "Sessão 'Projeto' não apareceu na navegação; a lista é pintada "
                 "só com a gaveta aberta", timeout=30)
        # Passo 3: Chat troca o modo e esconde a navegação.
        generation = UI_TRACES[window].generation
        click_ui(window, "mode-chat")
        wait_probe("mode-switch", "Clique no segmento Chat não trocou o modo",
                   condition=lambda node: node["data"]["mode"] == "chat")
        wait_absent("nav-list", "Navegação de sessões continuou no modo chat",
                    after=generation)
        # Passo 4: o Pi do chat roda no diretório próprio.
        pid = wait_for(chat_pid,
                       f"Pi do chat não iniciou em {chat_dir}; últimos eventos: "
                       f"{json.dumps(events()[-4:], ensure_ascii=False)}", timeout=30)
        wait_probe("frame", "A conversa ativa não é a do modo chat",
                   condition=lambda node: Path(node["data"]["project"]).resolve()
                   == chat_dir.resolve())
        # Passo 5: enviar uma mensagem no composer do chat.
        click_ui(window, "composer-input")
        wait_probe("composer-input", "Composer do chat não recebeu o foco",
                   condition=lambda node: node["data"]["focused"])
        type_text("chatmode")
        wait_probe("frame", "O texto digitado não chegou ao composer do chat",
                   condition=lambda node: node["data"]["draft"] == "chatmode")
        press("Return")
        wait_for(lambda: prompt_received(pid),
                 "O Pi do chat não recebeu o prompt 'chatmode'", timeout=30)
        # Passo 6: a resposta do fake Pi aparece na tela. "Finished" só existe
        # no texto final ("Finished chatmode in <cwd>"); o balão do usuário
        # traz apenas "chatmode".
        def response_visible():
            return find_word(window, "Finished") is not None
        try:
            wait_for(response_visible, "Resposta do Pi falso não apareceu (OCR 'Finished')",
                     timeout=45)
        except AssertionError as error:
            screenshot = temp / "failure-response.png"
            subprocess.run(["import", "-window", str(window), str(screenshot)], check=False)
            raise AssertionError(
                f"{error}\ntranscript={json.dumps(transcript_data(), ensure_ascii=False)}\n"
                f"screenshot={screenshot}") from error
        assert find_word(window, "chatmode") is not None, \
            f"Pergunta 'chatmode' não apareceu na tela; transcript={json.dumps(transcript_data())}"
        # Passo 6b: selecionar um trecho mostra as três ações; clicar preenche
        # o composer (sem enviar) e devolve o foco, limpando a seleção (#169).
        click_ui(window, "composer-input")
        type_text("selection")
        press("Return")
        wait_for(lambda: any(entry.get("pid") == pid
                             and entry.get("command", {}).get("type") == "prompt"
                             and entry["command"].get("message") == "selection"
                             for entry in events()),
                 "O Pi do chat não recebeu o prompt 'selection'", timeout=30)
        def response_finished():
            expose_window(window)
            frame = UI_TRACES[window].node("frame")
            done = UI_TRACES[window].matching(lambda node:
                node["id"].startswith("selection-reply-text-")
                and "Final da resposta." in node["data"].get("text", ""))
            return frame and not frame["data"]["executing"] and done
        wait_for(response_finished, "Resposta rica não terminou antes da seleção", timeout=45)
        selected = wait_for(lambda: UI_TRACES[window].matching(lambda node:
            node["id"].startswith("selection-reply-text-")
            and node["data"].get("text", "").startswith("Primeiro parágrafo")),
            "Resposta rica para a seleção não foi pintada", timeout=30)
        crop = tuple(round(value) for value in selected["visible"])
        first = wait_for(lambda: find_word(window, "Primeiro", crop=crop),
                         "Palavra 'Primeiro' não apareceu na resposta", timeout=30)
        click(window, first[0] + first[2] // 2, first[1] + first[3] // 2)
        click(window, first[0] + first[2] // 2, first[1] + first[3] // 2)
        def action_bar():
            expose_window(window)
            return UI_TRACES[window].matching(lambda node:
                node["id"].startswith("selection-actions-") and visible_point(node))
        bar = wait_for(action_bar, "Barra de ações não apareceu após o duplo clique", timeout=30)
        assert bar["data"]["actions"] == ["review", "summarize", "translate"], bar["data"]
        bar_generation = UI_TRACES[window].generation
        review = wait_for(lambda: UI_TRACES[window].matching(lambda node:
            node["id"].startswith("selection-action-review-") and visible_point(node)),
            "Botão Revisar não apareceu na barra", timeout=30)
        prompts_before = len([entry for entry in events()
                              if entry.get("pid") == pid
                              and entry.get("command", {}).get("type") == "prompt"])
        click(window, *visible_point(review))
        try:
            wait_probe("frame", "A ação Revisar não preencheu o composer",
                       condition=lambda node: node["data"]["draft"] == "Revise este texto:\n\nPrimeiro")
        except AssertionError as error:
            node = UI_TRACES[window].node("composer-input")
            actions = UI_TRACES[window].matching(
                lambda item: item["id"].startswith("selection-actions-"))
            raise AssertionError(
                f"{error}\nprobe composer-input="
                f"{json.dumps(node['data'] if node else None, ensure_ascii=False)}\n"
                f"probe selection-actions={json.dumps(actions, ensure_ascii=False)}") from error
        assert len([entry for entry in events()
                    if entry.get("pid") == pid
                    and entry.get("command", {}).get("type") == "prompt"]) == prompts_before, \
            "Clicar em Revisar enviou uma mensagem ao Pi"
        wait_absent(bar["id"], "Barra de ações continuou depois de Revisar", after=bar_generation)
        wait_probe("composer-input", "O foco não voltou ao composer depois da ação",
                   condition=lambda node: node["data"]["focused"])
        press("Return")
        wait_for(lambda: any(entry.get("pid") == pid
                             and entry.get("command", {}).get("type") == "prompt"
                             and entry["command"].get("message", "").startswith("Revise este texto:")
                             for entry in events()),
                 "O Pi não recebeu o prompt da ação Revisar", timeout=30)
        # Passo 7: anexar um arquivo de texto no composer do chat. O clipe usa
        # o gancho `DISH_TEST_PICK_PATHS`; a ingestão roda em thread própria e
        # a sonda só marca o anexo depois que o caminho foi lido e o `loading`
        # voltou a falso.
        wait_probe("attach-button", "Botão Anexar não apareceu no composer do chat")
        click_ui(window, "attach-button")
        try:
            wait_probe("composer-input",
                       "O clique em Anexar não anexou nota.txt no modo chat",
                       condition=lambda node: not node["data"]["loading"]
                       and any(item.get("kind") == "file"
                               and item.get("name") == "nota.txt"
                               for item in node["data"]["attachments"]))
        except AssertionError as error:
            node = UI_TRACES[window].node("composer-input")
            raise AssertionError(
                f"{error}\nprobe composer-input="
                f"{json.dumps(node['data'] if node else None, ensure_ascii=False)}\n"
                f"últimos eventos do Pi falso="
                f"{json.dumps(events()[-4:], ensure_ascii=False)}") from error
        attached = UI_TRACES[window].node("composer-input")["data"]["attachments"]
        assert len(attached) == 1 and attached[0].get("kind") == "file" \
            and attached[0].get("name") == "nota.txt" \
            and not attached[0].get("missing"), attached
        click_ui(window, "composer-input")
        wait_probe("composer-input", "Composer do chat não recebeu o foco depois do anexo",
                   condition=lambda node: node["data"]["focused"])
        type_text("leia o anexo")
        wait_probe("frame", "O texto não chegou ao composer depois do anexo",
                   condition=lambda node: node["data"]["draft"] == "leia o anexo")
        press("Return")
        try:
            wait_for(lambda: attachment_prompt_received(pid),
                     "O Pi do chat não recebeu o prompt com o anexo", timeout=30)
        except AssertionError as error:
            node = UI_TRACES[window].node("composer-input")
            received = [entry["command"].get("message") for entry in events()
                        if entry.get("pid") == pid
                        and entry.get("command", {}).get("type") == "prompt"]
            raise AssertionError(
                f"{error}\nprobe composer-input="
                f"{json.dumps(node['data'] if node else None, ensure_ascii=False)}\n"
                f"prompts do Pi do chat={json.dumps(received, ensure_ascii=False)}\n"
                f"últimos eventos do Pi falso="
                f"{json.dumps(events()[-4:], ensure_ascii=False)}") from error
        # Passo 7b: no modo chat, o seletor do composer troca o modelo pelo do
        # outro provedor. A prova é tripla — o evento set_model chega ao pid
        # do Pi do chat, o probe do composer passa a mostrar o modelo novo e
        # o prompt seguinte cai na mesma conversa.
        def model_switch_received():
            return any(entry.get("pid") == pid
                       and entry.get("command", {}).get("type") == "set_model"
                       and entry["command"].get("provider") == "anthropic"
                       and entry["command"].get("modelId") == "claude-fake"
                       for entry in events())
        def post_model_prompt_received():
            return any(entry.get("pid") == pid
                       and entry.get("command", {}).get("type") == "prompt"
                       and entry["command"].get("message") == "chatposmodelo"
                       for entry in events())
        chord("Control_L", "Shift_L", "m")
        wait_probe("model-picker-probe", "Seletor de modelo não abriu no modo chat")
        found = wait_for(lambda: find_word(window, "claude-fake"),
                         "Modelo claude-fake não apareceu no seletor do modo chat",
                         timeout=30)
        click(window, found[0] + found[2] // 2, found[1] + found[3] // 2)
        try:
            wait_for(model_switch_received,
                     "set_model anthropic/claude-fake não chegou ao Pi do chat",
                     timeout=30)
        except AssertionError as error:
            model_probe = UI_TRACES[window].node("composer-model-probe")
            raise AssertionError(
                f"{error}\nprobe composer-model-probe="
                f"{json.dumps(model_probe['data'] if model_probe else None, ensure_ascii=False)}\n"
                f"últimos eventos do Pi falso={json.dumps(events()[-4:], ensure_ascii=False)}") from error
        wait_probe("composer-model-probe",
                   "Rótulo do composer não trocou para claude-fake no modo chat",
                   condition=lambda node: node["data"].get("model") == "claude-fake"
                   and node["data"].get("provider") == "anthropic")
        wait_probe("frame", "Resposta anterior ainda executando após a troca de modelo",
                   condition=lambda node: not node["data"]["executing"], timeout=45)
        click_ui(window, "composer-input")
        wait_probe("composer-input",
                   "Composer do chat não recebeu o foco depois da troca de modelo",
                   condition=lambda node: node["data"]["focused"])
        type_text("chatposmodelo")
        wait_probe("frame", "Texto pós-modelo não chegou ao composer do chat",
                   condition=lambda node: node["data"]["draft"] == "chatposmodelo")
        press("Return")
        try:
            wait_for(post_model_prompt_received,
                     "Prompt pós-troca de modelo não chegou ao Pi do chat", timeout=30)
        except AssertionError as error:
            received = [entry["command"].get("message") for entry in events()
                        if entry.get("pid") == pid
                        and entry.get("command", {}).get("type") == "prompt"]
            raise AssertionError(
                f"{error}\nprompts do Pi do chat={json.dumps(received, ensure_ascii=False)}\n"
                f"últimos eventos do Pi falso={json.dumps(events()[-4:], ensure_ascii=False)}") from error
        # Passo 7c: Desenvolver e voltar ao Chat reusa a mesma conversa — o
        # rótulo do modelo continua o claude-fake escolhido no passo 7b.
        click_ui(window, "mode-develop")
        wait_probe("mode-switch", "Clique em Desenvolver não saiu do modo chat",
                   condition=lambda node: node["data"]["mode"] == "develop")
        click_ui(window, "mode-chat")
        wait_probe("mode-switch", "Clique em Chat não voltou ao modo chat",
                   condition=lambda node: node["data"]["mode"] == "chat")
        wait_probe("composer-model-probe",
                   "Modelo não continuou claude-fake ao voltar para o modo chat",
                   condition=lambda node: node["data"].get("model") == "claude-fake"
                   and node["data"].get("provider") == "anthropic")
        # Passo 8: a escolha fica gravada em state.json.
        wait_for(lambda: saved_state().get("workspace_mode") == "chat",
                 f"workspace_mode=chat não foi gravado: {saved_state()!r}", timeout=20)
        # Passo 9: sem argumentos, relança direto no modo chat persistido.
        stop(process)
        process = launch(temp / "ui-2.jsonl")
        window = ready_window(temp / "ui-2.jsonl")
        wait_probe("mode-switch", "Relançamento sem argumentos não abriu no modo chat",
                   condition=lambda node: node["data"]["mode"] == "chat")
        wait_absent("nav-list", "Navegação apareceu no modo chat após o relançamento")
        # Passo 10: Desenvolver volta à navegação do projeto, sem a conversa de
        # chat (mesmo com o título "chatmode" que ela recebeu).
        click_ui(window, "mode-develop")
        wait_probe("mode-switch", "Clique em Desenvolver não voltou ao modo Desenvolver",
                   condition=lambda node: node["data"]["mode"] == "develop")
        wait_for(lambda: has_project_nav(nav_data()),
                 "Navegação não voltou com o projeto, ou a conversa de chat entrou "
                 f"na lista; nav-list={json.dumps(nav_data(), ensure_ascii=False)}", timeout=30)
        assert process.poll() is None, (temp / "dish.log").read_text()
        print("Chat mode smoke passed")
    except Exception:
        screenshot = temp / "failure.png"
        subprocess.run(["import", "-window", str(window) if window else "root", str(screenshot)],
                       check=False)
        print("Chat mode failure screenshot:", screenshot)
        if window:
            save_ui_trace(window, "dish-chat-mode")
        print((temp / "dish.log").read_text())
        raise
    finally:
        stop(process)
        log.close()
