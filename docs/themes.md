# Temas do Dish

O Dish traz quatro temas embutidos, agrupados em **Escuros** e **Claros** na
seção **Aparência** das configurações. Também aceita temas seus em JSON.

| Aparência | Nome | Id | Papel e acento |
| --- | --- | --- | --- |
| Escuro | Noite | `dish-dark` | Papel escuro esverdeado, acento verdete |
| Escuro | Ardósia | `dish-slate` | Escuro azulado, acento azul claro |
| Claro | Papel | `dish-light` | Quase branco, acento verde-tinta |
| Claro | Névoa | `dish-mist` | Cinza quente, acento azul-tinta |

Escolher um tema aplica sua paleta imediatamente e salva a escolha para a próxima
abertura. A tipografia e a composição não mudam entre temas; cada tema tem um
único acento, que marca o que está vivo ou disponível (enviar, foco, o agente
trabalhando, o nível de esforço escolhido). As cores de execução, erro, aviso e
conteúdo novo continuam independentes.

Temas embutidos removidos no redesign (`dish-dim`, `dish-midnight`,
`dish-plum`, `dish-paper`, `dish-lavender`, `dish-sage`): uma preferência salva
com um deles volta ao tema padrão da aparência.

## Onde os arquivos ficam

| Sistema | Diretório |
| --- | --- |
| Linux / macOS | `$XDG_CONFIG_HOME/dish/themes/` (padrão `~/.config/dish/themes/`) |
| Windows | `%APPDATA%\dish\themes\` |

Um arquivo `.json` por tema. O botão **Abrir pasta de temas** na seção
Aparência cria o diretório se preciso e o abre no gerenciador de arquivos.

Os temas são lidos **quando o Dish abre**. Depois de editar ou criar um
arquivo, feche e abra o Dish de novo para vê-lo na lista.

## Formato

```json
{
  "$schema": "https://raw.githubusercontent.com/cleisonsantos/dish/main/docs/theme-v1.schema.json",
  "name": "Meu tema",
  "appearance": "dark",
  "colors": {
    "bg": "#0c0e12",
    "surface": "#101318",
    "surface2": "#171b21",
    "inset": "#08090d",
    "hover": "#1b1f26",
    "line": "#22262e",
    "lineSoft": "#191d23",
    "lineStrong": "#2e343d",
    "text": "#e9ebee",
    "dim": "#a6aeb8",
    "faint": "#858d97",
    "onAccent": "#0c0e12",
    "accent": "#86c2ac",
    "running": "#86c2ac",
    "failure": "#cf5f92",
    "warn": "#d8a24a",
    "attention": "#2ecc71",
    "ok": "#a6aeb8",
    "gitAdded": "#81b88b",
    "gitRemoved": "#d98282",
    "code": {
      "text": "#e9ece7",
      "keyword": "#c792ea",
      "string": "#b4c98a",
      "number": "#d9b06a",
      "comment": "#8b948c",
      "type": "#7fb8de",
      "punctuation": "#aab2ab",
      "added": "#9ccf8a",
      "removed": "#e3a3b8",
      "header": "#b5bcb5",
      "bg": "#0e100f"
    }
  }
}
```

- `name`: o nome na lista. Sem ele, vale o nome do arquivo.
- `appearance`: `dark` ou `light` (padrão `dark`). Define de qual tema
  embutido vêm as cores que você não declarar: `Noite` no escuro, `Papel`
  no claro.
- `colors`: as cores, em `#rrggbb` ou `#rrggbbaa`.
- `$schema`: opcional; serve para o editor validar e completar o arquivo.
  O esquema está em [`docs/theme-v1.schema.json`](theme-v1.schema.json).

### Papéis das cores

| Chave | Papel |
| --- | --- |
| `bg` | Fundo da janela, atrás da conversa. |
| `surface` | Painéis: navegação, inspetor, cartões flutuantes. |
| `surface2` | Superfícies elevadas: compositor, pedido do usuário, linha ativa. |
| `inset` | Poços: código, saída de ferramenta, campos de busca. |
| `hover` | Realce de linha sob o mouse ou teclado. |
| `line`, `lineSoft`, `lineStrong` | Fios, do mais sutil ao mais firme. |
| `text`, `dim`, `faint` | Texto principal, secundário e metadados. |
| `accent` | O acento do tema: enviar, foco, nível de esforço escolhido. |
| `onAccent` | Texto sobre o acento (a seta do botão de enviar, por exemplo). |
| `running` | Execução em andamento. Nos embutidos, igual ao acento. |
| `failure` | Falha. |
| `warn` | Aviso de recurso (contexto cheio). |
| `attention` | Resposta nova ainda não lida. |
| `ok` | Sucesso: neutro de propósito. |
| `gitAdded`, `gitRemoved` | Diff do rodapé de Git. |
| `code` | Objeto opcional com a paleta dos blocos de código. |

### Paleta de código

`colors.code` é opcional. Um arquivo antigo, sem essa seção, carrega normalmente
e herda a paleta do tema base da `appearance`. Cada chave ausente também cai no
base; o fundo do bloco acompanha o `inset` do próprio tema.

| Chave | Papel |
| --- | --- |
| `text` | Texto padrão, identificadores sem papel especial e espaço. |
| `keyword` | Palavras-chave (`fn`, `const`, `def`, `SELECT`). |
| `string` | Strings e literais de texto. |
| `number` | Números. |
| `comment` | Comentários e metadados de diff. |
| `type` | Tipos e nomes de função. |
| `punctuation` | Chaves, parênteses, operadores e separadores. |
| `added`, `removed` | Linhas adicionadas/removidas em um diff. |
| `header` | Rótulo da linguagem no cabeçalho do bloco. |
| `bg` | Fundo do poço do bloco. |

Só as linguagens reconhecidas recebem realce: Rust, JavaScript/TypeScript,
Python, shell, JSON, TOML/YAML, SQL e diff. Fence sem linguagem ou linguagem
desconhecida continua em texto padrão, sem erro.

## Validação e erros

- Chave ausente em `colors`: o valor do tema base da `appearance`.
- JSON inválido, cor fora de `#rrggbb`/`#rrggbbaa` ou `appearance`
  desconhecida: o arquivo é ignorado e um aviso na interface nomeia o
  arquivo e o problema. O Dish abre normalmente.
- Chaves desconhecidas são ignoradas, para o formato poder crescer.

O Dish não verifica contraste nem a separação entre cores de status de
temas do usuário — os testes automáticos cobrem apenas os embutidos.
Confira o resultado nas duas superfícies em que cada cor aparece: nos
temas claros, por exemplo, `text`, `dim` e `faint` precisam de 4,5:1
sobre `bg`, `surface`, `surface2` e `inset`. Na paleta de código, cada papel
precisa de 4,5:1 sobre `code.bg` (por padrão, o `inset` do tema).
