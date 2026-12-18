---
name: dish-diagnose
description: Diagnosticar o Dish pelas ferramentas MCP dish_status, dish_providers e dish_preferences — versão, modelo, provedores configurados e preferências — e localizar os logs (dish.log redigido e crash.log) no Linux e no Windows, além de (re)instalar o registro MCP e as skills do agente. Usar quando algo do Dish parece errado ou o usuário pede versão, provedores ou logs.
metadata:
  dish-managed: "176"
---

# Diagnóstico do Dish

Ferramentas de leitura do servidor MCP do Dish (`dish_*`). As
leituras funcionam **sem janela aberta**, lendo o disco; não pedem
nenhum segredo.

## Ferramentas e campos

- `dish_status()` — `{version, pi_version, appearance, theme, gui,
  model}`. `model` é `null` sem a janela do Dish aberta (ele só
  existe com a janela). Use para confirmar versão do Dish e do Pi.
- `dish_providers()` — `[{id, models, configured, source}]`: quais
  provedores existem, quantos modelos cada um expõe e se está
  configurado. **Não traz credenciais** — nunca peça uma chave de
  API ao usuário para diagnosticar; `configured`/`source` bastam.
- `dish_preferences()` — as preferências de UI atuais (ver também a
  skill `dish-settings`).

## Onde estão os logs

| Sistema | Diretório |
| --- | --- |
| Linux, com `XDG_STATE_HOME` | `$XDG_STATE_HOME/dish/` |
| Linux, sem `XDG_STATE_HOME` | `~/.local/share/dish/logs/` |
| Windows | `%LOCALAPPDATA%\dish\logs\` |

Arquivos: `dish.log` (avisos, com `dish.log.1` anterior),
`crash.log` (relatório da queda mais recente, com `crash.log.1`).

- O `dish.log` é **redigido** antes de ir ao disco (segredos, `$HOME`
  e caminhos de sessão viram marcadores) — é seguro de compartilhar.
- Ao abrir de novo, o Dish empurra o `crash.log` atual para `crash.log.1`.
  Então: **copie o `crash.log` antes de reabrir o app**, senão ele se perde.

## Registro MCP ausente ou quebrado

Se as ferramentas `dish_*` não aparecem no agente:

- Diagnóstico: confira `dish_status` por outro caminho (ex.:
  `dish --mcp-serve` responde?) e se existe registro em
  `~/.pi/agent/mcp.json` (usuário) ou `<projeto>/.pi/mcp.json`.
- Reinstalar: `dish --install-mcp` (usuário) ou
  `dish --install-mcp --project` (projeto; o Pi só lê o registro do
  projeto depois de confiar nele). Remover: `dish --uninstall-mcp`
  (idem, com `--project`).
- As skills do próprio Dish se (re)instalam com
  `dish --install-agent` / `--uninstall-agent` (usuário em
  `~/.pi/agent/skills/`; `--project` usa `<projeto>/.pi/skills/`).
  Elas são cópia de arquivo: nunca sobrescrevem skill que o Dish
  não criou.

Se algo persistir, peça ao usuário para copiar `crash.log` (antes de
reabrir) e as últimas linhas do `dish.log` — já redigido.
