---
name: dish-settings
description: Abrir as Configurações do Dish e mudar preferências de interface (detalhes, navegação, pensar visível, som e notificações, movimento reduzido) pelas ferramentas MCP dish_settings_sections, dish_open_settings, dish_preferences e dish_preferences_set. Usar quando o usuário pede para abrir Configurações ou ajustar uma preferência de UI — nunca para credenciais.
metadata:
  dish-managed: "176"
---

# Configurações e preferências do Dish

Você pode ou não estar rodando dentro do Dish. As ferramentas abaixo
são do servidor MCP do Dish (`dish --mcp-serve`, servindo a ferramenta
`dish_*`); elas só agem quando a janela do Dish está aberta.

## Ferramentas

- `dish_settings_sections()` — lista as seções de Configurações
  disponíveis, cada uma como `{id, description}`. Consulte antes de
  abrir uma seção que você não tem certeza de que existe.
- `dish_open_settings(section)` — abre Configurações na seção
  `section` (uma string: um dos ids abaixo). Exige a janela do Dish
  aberta; falha com erro claro se um modal ou uma confirmação
  estiver aberto.
- `dish_preferences()` — lê as preferências atuais. Funciona sem
  janela, lendo o disco.
- `dish_preferences_set(name, value)` — muda uma preferência. Exige
  a janela do Dish aberta (fala com ela pelo socket de controle).

## Ids de seção (os 9 atuais)

`app`, `appearance`, `navigation`, `providers`, `models`, `mcp`,
`sessions`, `keys`, `about`.

## Preferências que `dish_preferences_set` aceita

Booleanos (`value` true/false): `details_open`, `navigation_open`,
`show_thinking`, `generated_titles`, `completion_sound`,
`completion_notification`, `reduce_motion`.

Inteiro `completion_sound_volume`, de 0 a 100 (inclusive).

Qualquer outro nome é recusado. Não invente nomes de preferência:
leia `dish_preferences` para ver o estado atual.

## Limites e regras

- As ações (`dish_open_settings`, `dish_preferences_set`) exigem a
  janela do Dish aberta; sem ela, devolvem erro. As leituras
  funcionam sem janela.
- No app, o usuário abre Configurações com **F1**.
- Credenciais e chaves de API **nunca** são tocadas por essas
  ferramentas: não peça, não leia nem altere chaves por aqui. Não há
  ferramenta nem seção de Configurações para isso — o usuário as
  gerencia nos provedores do Pi. (A seção `keys` é de atalhos de
  teclado, não de chaves.)
- Não edite `state.json` à mão para mudar preferência: use
  `dish_preferences_set` com a janela aberta, ou peça ao usuário
  para mudar pelas Configurações.
- Se o usuário não está no Dish, explique o que fazer na janela
  (F1 → seção) em vez de fingir que mudou algo.
