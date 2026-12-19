---
name: dish-sessions
description: Listar sessões do Dish, criar uma nova sessão ou um lote de até 4 sessões em série em pastas com prompt inicial e pedir a exclusão de uma sessão com confirmação humana, pelas ferramentas MCP dish_sessions, dish_session_new, dish_sessions_create e dish_session_trash. Usar quando o usuário pede para ver, abrir, criar ou apagar sessões do Dish — nunca mova arquivos de sessão à mão.
metadata:
  dish-managed: "176"
---

# Sessões do Dish

Cada sessão viva do Dish é um processo do Pi. Você pode ou não
estar rodando dentro do Dish; as ações abaixo exigem a janela do
Dish aberta, mas a listagem funciona sem janela, lendo o disco.

## Ferramentas

- `dish_sessions(cwd?, limit?)` — lista sessões salvas como
  `{path, cwd, title, named, modified, open, running, pinned}`.
  `cwd` (opcional) limita à pasta; `limit` (opcional) limita a
  quantidade. Sem janela, `open`/`running` vêm `false`.
- `dish_session_new(cwd, prompt?)` — abre uma nova sessão na janela
  do Dish já aberta, na pasta `cwd`, com `prompt` inicial opcional.
  Exige a janela aberta. Crie sessões **em série** (uma chamada de
  cada vez), não em paralelo.
- `dish_sessions_create(sessions)` — cria de 1 a 4 sessões novas em
  série na janela do Dish já aberta, no mesmo pedido. Cada item é
  `{cwd, prompt?}` (`prompt` opcional). A resposta sai quando o lote
  termina: `{created: [{cwd, prompt}], failed: [{cwd, error}], count}`.
  Exige a janela aberta. Para "crie N sessões com estes N prompts",
  prefira esta ferramenta a N chamadas de `dish_session_new`.
- `dish_session_trash(path)` — pede a exclusão da sessão em `path`.
  Exige a janela aberta e abre o modal de confirmação do Dish: só
  o clique do humano move o arquivo para a lixeira.

## Equivalente por CLI (sem Dish aberto)

`dish_session_new` e `dish_sessions_create` exigem a janela. Quando o
Dish não está aberto, o equivalente humano é rodar `dish <pasta> "<prompt>"`
no terminal para cada item (nova janela naquela pasta, já com o prompt).
Não há equivalente por ferramenta para criar sem janela.

## Exclusão (`dish_session_trash`)

- Não existe atalho para confirmar: a confirmação é sempre o clique
  do humano no modal. Nunca tente contornar.
- A resposta de sucesso é `{path, title, trashed, undo,
  undo_seconds}`; o Desfazer vale por 10 s na janela.
- Se a pessoa cancelar, a ferramenta devolve erro
  `"Exclusão cancelada pelo usuário."` — relate isso, não tente de
  novo sem ela pedir.
- A espera pode chegar a 120 s (até a pessoa clicar ou cancelar).
- A única sessão viva não pode ser excluída; sessões de chat ficam
  fora desta ferramenta.

## Regra de ouro

Nunca mova, renomeie ou apague arquivos de sessão à mão (nem os do
diretório de sessões do Pi): use `dish_sessions` para localizar e
`dish_session_trash` para excluir — assim o Dish confirma com o
usuário e oferece Desfazer.
