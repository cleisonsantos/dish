//! A deliberately small syntax highlighter for fenced code.
//!
//! The Markdown renderer has no highlighting dependency. This module tokenises
//! only the languages that actually show up in sessions, with one pass over the
//! block: comments, strings, numbers, identifiers and punctuation. Everything it
//! does not recognise stays plain text, and an unknown fence language yields
//! `None`, so the caller can keep the block in one colour (fail-closed).
//!
//! Tokens always cover the input exactly, contiguous and in order. The Markdown
//! layer depends on that: `StyledText::with_runs` panics when runs do not add up
//! to the text length, and selection/search split those runs by offset.

/// The semantic role a token gets from the theme's code palette.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TokenRole {
    Text,
    Keyword,
    String,
    Number,
    Comment,
    Type,
    Punctuation,
    Added,
    Removed,
}

/// A byte range of the code and its role.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Token {
    pub start: usize,
    pub len: usize,
    pub role: TokenRole,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Language {
    Rust,
    JavaScript,
    Python,
    Shell,
    Json,
    Toml,
    Yaml,
    Sql,
    Diff,
}

/// Highlight `code` as `language`. `None` means "no highlighting": unknown or
/// absent language, which the renderer paints with the default code colour.
pub fn tokens(language: Option<&str>, code: &str) -> Option<Vec<Token>> {
    let language = detect(language?)?;
    Some(match language {
        Language::Diff => diff_tokens(code),
        _ => scan(language, code),
    })
}

fn detect(raw: &str) -> Option<Language> {
    let raw = raw.trim().trim_start_matches('.');
    let name = raw
        .split(|character: char| {
            character.is_whitespace() || matches!(character, ',' | '{' | '}' | '(' | ')')
        })
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    match name.as_str() {
        "rust" | "rs" => Some(Language::Rust),
        "javascript" | "js" | "jsx" | "mjs" | "cjs" | "typescript" | "ts" | "tsx" => {
            Some(Language::JavaScript)
        }
        "python" | "py" | "python3" => Some(Language::Python),
        "shell" | "sh" | "bash" | "zsh" | "fish" | "console" | "sh-session" => {
            Some(Language::Shell)
        }
        "json" | "jsonc" | "json5" => Some(Language::Json),
        "toml" => Some(Language::Toml),
        "yaml" | "yml" => Some(Language::Yaml),
        "sql" | "sqlite" | "postgres" | "postgresql" | "mysql" => Some(Language::Sql),
        "diff" | "patch" | "udiff" => Some(Language::Diff),
        _ => None,
    }
}

// ------------------------------------------------------------------- palavras

const RUST_KEYWORDS: &[&str] = &[
    "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum",
    "extern", "false", "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move",
    "mut", "pub", "ref", "return", "self", "Self", "static", "struct", "super", "trait", "true",
    "type", "unsafe", "use", "where", "while", "yield", "box", "macro", "union", "default",
];

const RUST_TYPES: &[&str] = &[
    "bool", "char", "str", "u8", "u16", "u32", "u64", "u128", "usize", "i8", "i16", "i32",
    "i64", "i128", "isize", "f32", "f64",
];

const JS_KEYWORDS: &[&str] = &[
    "async", "await", "break", "case", "catch", "class", "const", "continue", "debugger",
    "default", "delete", "do", "else", "export", "extends", "false", "finally", "for", "from",
    "function", "if", "import", "in", "instanceof", "let", "new", "null", "of", "return",
    "static", "super", "switch", "this", "throw", "true", "try", "typeof", "var", "void",
    "while", "with", "yield", "as", "declare", "enum", "implements", "interface", "keyof",
    "namespace", "private", "protected", "public", "readonly", "satisfies", "type", "abstract",
];

const JS_TYPES: &[&str] = &[
    "any", "bigint", "boolean", "never", "number", "object", "string", "symbol", "unknown",
];

const PYTHON_KEYWORDS: &[&str] = &[
    "False", "None", "True", "and", "as", "assert", "async", "await", "break", "class",
    "continue", "def", "del", "elif", "else", "except", "finally", "for", "from", "global",
    "if", "import", "in", "is", "lambda", "match", "case", "nonlocal", "not", "or", "pass",
    "raise", "return", "try", "while", "with", "yield",
];

const PYTHON_TYPES: &[&str] = &[
    "bool", "bytes", "dict", "float", "int", "list", "object", "set", "str", "tuple",
];

const SHELL_KEYWORDS: &[&str] = &[
    "alias", "break", "case", "command", "continue", "coproc", "declare", "do", "done",
    "elif", "else", "esac", "eval", "exec", "exit", "export", "false", "fi", "for", "function",
    "if", "in", "local", "readonly", "return", "select", "set", "shift", "source", "then",
    "time", "trap", "true", "typeset", "unalias", "unset", "until", "while",
];

const JSON_KEYWORDS: &[&str] = &["false", "null", "true"];

const CONFIG_KEYWORDS: &[&str] = &["false", "no", "null", "off", "on", "true", "yes"];

const SQL_KEYWORDS: &[&str] = &[
    "add", "all", "alter", "and", "as", "asc", "begin", "between", "by", "case", "check",
    "column", "commit", "constraint", "create", "database", "default", "delete", "desc",
    "distinct", "drop", "else", "end", "exists", "foreign", "from", "full", "group", "having",
    "in", "index", "inner", "insert", "into", "is", "join", "key", "left", "like", "limit",
    "not", "null", "offset", "on", "or", "order", "outer", "primary", "references",
    "returning", "right", "rollback", "select", "set", "table", "then", "union", "unique",
    "update", "values", "view", "when", "where", "with",
];

const SQL_TYPES: &[&str] = &[
    "bigint", "blob", "boolean", "char", "date", "datetime", "decimal", "double", "float",
    "int", "integer", "json", "numeric", "real", "serial", "smallint", "text", "time",
    "timestamp", "uuid", "varchar",
];

fn contains(list: &[&str], word: &str, ignore_case: bool) -> bool {
    list.iter().any(|entry| {
        if ignore_case {
            entry.eq_ignore_ascii_case(word)
        } else {
            *entry == word
        }
    })
}

fn keyword(language: Language, word: &str, ignore_case: bool) -> bool {
    let list = match language {
        Language::Rust => RUST_KEYWORDS,
        Language::JavaScript => JS_KEYWORDS,
        Language::Python => PYTHON_KEYWORDS,
        Language::Shell => SHELL_KEYWORDS,
        Language::Json => JSON_KEYWORDS,
        Language::Toml | Language::Yaml => CONFIG_KEYWORDS,
        Language::Sql => SQL_KEYWORDS,
        Language::Diff => return false,
    };
    contains(list, word, ignore_case)
}

fn type_name(language: Language, word: &str, ignore_case: bool) -> bool {
    let list = match language {
        Language::Rust => RUST_TYPES,
        Language::JavaScript => JS_TYPES,
        Language::Python => PYTHON_TYPES,
        Language::Sql => SQL_TYPES,
        _ => return false,
    };
    contains(list, word, ignore_case)
}

// --------------------------------------------------------------------- spans

/// Collects recognised tokens. `finish` fills the gaps with `Text` and merges
/// adjacent equal roles, so the result covers the block exactly.
struct Spans {
    items: Vec<Token>,
}

impl Spans {
    fn new() -> Self {
        Self { items: Vec::new() }
    }

    fn push(&mut self, start: usize, end: usize, role: TokenRole) {
        if end <= start {
            return;
        }
        if let Some(last) = self.items.last_mut() {
            if last.role == role && last.start + last.len == start {
                last.len += end - start;
                return;
            }
        }
        self.items.push(Token {
            start,
            len: end - start,
            role,
        });
    }

    fn finish(self, len: usize) -> Vec<Token> {
        let mut out: Vec<Token> = Vec::with_capacity(self.items.len() + 1);
        let mut offset = 0;
        for token in self.items {
            if token.start > offset {
                push_merged(
                    &mut out,
                    Token {
                        start: offset,
                        len: token.start - offset,
                        role: TokenRole::Text,
                    },
                );
            }
            // Defensive: an overlapping token would break run coverage. The
            // scanner never emits one, but skipping is safer than a panic.
            if token.start < offset {
                continue;
            }
            push_merged(&mut out, token);
            offset = token.start + token.len;
        }
        if offset < len {
            push_merged(
                &mut out,
                Token {
                    start: offset,
                    len: len - offset,
                    role: TokenRole::Text,
                },
            );
        }
        out
    }
}

fn push_merged(out: &mut Vec<Token>, token: Token) {
    if token.len == 0 {
        return;
    }
    if let Some(last) = out.last_mut() {
        if last.role == token.role && last.start + last.len == token.start {
            last.len += token.len;
            return;
        }
    }
    out.push(token);
}

// --------------------------------------------------------------------- lexer

fn char_at(code: &str, index: usize) -> Option<char> {
    code.get(index..).and_then(|rest| rest.chars().next())
}

fn next_significant(code: &str, mut index: usize) -> Option<char> {
    while let Some(character) = char_at(code, index) {
        if !character.is_whitespace() {
            return Some(character);
        }
        index += character.len_utf8();
    }
    None
}

fn is_ident_start(character: char) -> bool {
    character.is_alphabetic() || character == '_' || character == '$'
}

fn is_ident_continue(character: char) -> bool {
    character.is_alphanumeric() || character == '_' || character == '$'
}

fn scan(language: Language, code: &str) -> Vec<Token> {
    let mut lexer = Lexer {
        language,
        code,
        pos: 0,
        spans: Spans::new(),
        command_position: true,
    };
    while let Some(character) = char_at(code, lexer.pos) {
        if character.is_whitespace() {
            if character == '\n' && language == Language::Shell {
                lexer.command_position = true;
            }
            lexer.pos += character.len_utf8();
            continue;
        }
        if lexer.comment() {
            continue;
        }
        if lexer.raw_string() {
            continue;
        }
        // Lifetimes must win over the quote scanner: `'a` is a type, while
        // `'a'` is a character literal and falls through to `string`.
        if language == Language::Rust && lexer.lifetime() {
            continue;
        }
        if matches!(character, '"' | '\'' | '`') && lexer.string(character) {
            continue;
        }
        if language == Language::Shell && lexer.variable() {
            continue;
        }
        if character.is_ascii_digit() && lexer.number() {
            continue;
        }
        if is_ident_start(character) {
            lexer.identifier();
            continue;
        }
        lexer.punctuation(character);
    }
    lexer.spans.finish(code.len())
}

struct Lexer<'a> {
    language: Language,
    code: &'a str,
    pos: usize,
    spans: Spans,
    /// Shell only: the next word is a command, not an argument.
    command_position: bool,
}

impl Lexer<'_> {
    fn comment(&mut self) -> bool {
        let rest = &self.code[self.pos..];
        let line = match self.language {
            Language::Rust | Language::JavaScript | Language::Json => rest.starts_with("//"),
            Language::Sql => rest.starts_with("--"),
            Language::Python | Language::Shell | Language::Toml | Language::Yaml => {
                rest.starts_with('#')
            }
            Language::Diff => false,
        };
        if line {
            let end = rest
                .find('\n')
                .map_or(self.code.len(), |offset| self.pos + offset);
            self.spans.push(self.pos, end, TokenRole::Comment);
            self.pos = end;
            return true;
        }
        let block = matches!(
            self.language,
            Language::Rust | Language::JavaScript | Language::Json | Language::Sql
        ) && rest.starts_with("/*");
        if block {
            let end = rest
                .find("*/")
                .map_or(self.code.len(), |offset| self.pos + offset + 2);
            self.spans.push(self.pos, end, TokenRole::Comment);
            self.pos = end;
            return true;
        }
        false
    }

    fn raw_string(&mut self) -> bool {
        if self.language != Language::Rust {
            return false;
        }
        let start = self.pos;
        let mut index = start + 1;
        let mut hashes = 0;
        while char_at(self.code, index) == Some('#') {
            hashes += 1;
            index += 1;
        }
        if char_at(self.code, index) != Some('"') {
            return false;
        }
        index += 1;
        let closing = format!("\"{}", "#".repeat(hashes));
        let end = self.code[index..]
            .find(&closing)
            .map_or(self.code.len(), |offset| index + offset + closing.len());
        self.spans.push(start, end, TokenRole::String);
        self.pos = end;
        true
    }

    fn string(&mut self, quote: char) -> bool {
        if quote == '`' && !matches!(self.language, Language::JavaScript | Language::Shell) {
            return false;
        }
        let start = self.pos;
        let triple = self.language == Language::Python
            && (self.code[start..].starts_with("\"\"\"")
                || self.code[start..].starts_with("'''"));
        let delimiter_len = if triple { 3 } else { quote.len_utf8() };
        let mut index = start + delimiter_len;
        while index < self.code.len() {
            let Some(character) = char_at(self.code, index) else {
                break;
            };
            if character == '\\' {
                index += 1
                    + char_at(self.code, index + 1)
                        .map_or(0, |escaped| escaped.len_utf8());
                continue;
            }
            if self.language == Language::Sql && character == '\'' {
                if char_at(self.code, index + 1) == Some('\'') {
                    index += 2;
                    continue;
                }
                index += 1;
                break;
            }
            if triple {
                if self.code[index..].starts_with(&self.code[start..start + 3]) {
                    index += 3;
                    break;
                }
            } else if character == quote {
                index += character.len_utf8();
                break;
            }
            index += character.len_utf8();
        }
        let end = index.min(self.code.len());
        let role = if matches!(
            self.language,
            Language::Json | Language::Toml | Language::Yaml
        ) && next_significant(self.code, end).is_some_and(|next| {
            next == ':'
                || (matches!(self.language, Language::Toml | Language::Yaml) && next == '=')
        }) {
            TokenRole::Type
        } else {
            TokenRole::String
        };
        self.spans.push(start, end, role);
        self.pos = end;
        true
    }

    fn variable(&mut self) -> bool {
        if char_at(self.code, self.pos) != Some('$') {
            return false;
        }
        let start = self.pos;
        let mut index = start + 1;
        match char_at(self.code, index) {
            Some('{') => {
                index += 1;
                index = self.code[index..]
                    .find('}')
                    .map_or(self.code.len(), |offset| index + offset + 1);
            }
            Some('?' | '!' | '#' | '@' | '*' | '-' | '$') => {
                index += 1;
            }
            Some(character) if character.is_ascii_digit() => {
                while let Some(digit) = char_at(self.code, index) {
                    if !digit.is_ascii_digit() {
                        break;
                    }
                    index += 1;
                }
            }
            Some(character) if is_ident_start(character) => {
                while let Some(character) = char_at(self.code, index) {
                    if !is_ident_continue(character) {
                        break;
                    }
                    index += character.len_utf8();
                }
            }
            _ => return false,
        }
        self.spans.push(start, index, TokenRole::Type);
        self.pos = index;
        true
    }

    fn lifetime(&mut self) -> bool {
        let start = self.pos;
        if char_at(self.code, start) != Some('\'') {
            return false;
        }
        let Some(first) = char_at(self.code, start + 1) else {
            return false;
        };
        if !is_ident_continue(first) {
            return false;
        }
        let mut index = start + 1;
        while let Some(character) = char_at(self.code, index) {
            if !is_ident_continue(character) {
                break;
            }
            index += character.len_utf8();
        }
        // `'a'` is a character literal, not a lifetime.
        if char_at(self.code, index) == Some('\'') {
            return false;
        }
        self.spans.push(start, index, TokenRole::Type);
        self.pos = index;
        true
    }

    fn number(&mut self) -> bool {
        let start = self.pos;
        let mut index = start;
        while let Some(character) = char_at(self.code, index) {
            let exponent_sign = matches!(character, '+' | '-')
                && index > start
                && matches!(char_at(self.code, index - 1), Some('e' | 'E'));
            if character.is_ascii_alphanumeric()
                || matches!(character, '_' | '.')
                || exponent_sign
            {
                index += 1;
            } else {
                break;
            }
        }
        self.spans.push(start, index, TokenRole::Number);
        self.pos = index;
        true
    }

    fn identifier(&mut self) {
        let start = self.pos;
        let mut index = start;
        while let Some(character) = char_at(self.code, index) {
            if !is_ident_continue(character) {
                break;
            }
            index += character.len_utf8();
        }
        let word = &self.code[start..index];
        let next = next_significant(self.code, index);
        let role = if self.language == Language::Shell {
            self.shell_role(word, next)
        } else {
            self.generic_role(word, next)
        };
        self.spans.push(start, index, role);
        self.pos = index;
    }

    fn generic_role(&self, word: &str, next: Option<char>) -> TokenRole {
        let language = self.language;
        let ignore_case = language == Language::Sql;
        if keyword(language, word, ignore_case) {
            return TokenRole::Keyword;
        }
        if type_name(language, word, ignore_case) {
            return TokenRole::Type;
        }
        if language == Language::Json {
            return if next == Some(':') {
                TokenRole::Type
            } else {
                TokenRole::Text
            };
        }
        if matches!(language, Language::Toml | Language::Yaml) {
            return if matches!(next, Some('=') | Some(':')) {
                TokenRole::Type
            } else {
                TokenRole::Text
            };
        }
        if word.chars().next().is_some_and(char::is_uppercase) {
            return TokenRole::Type;
        }
        if next == Some('(') {
            return TokenRole::Type;
        }
        TokenRole::Text
    }

    fn shell_role(&mut self, word: &str, next: Option<char>) -> TokenRole {
        let is_keyword = contains(SHELL_KEYWORDS, word, false);
        if self.command_position {
            self.command_position = false;
            if is_keyword {
                self.command_position =
                    matches!(word, "if" | "then" | "elif" | "else" | "do" | "while" | "until" | "for");
                return TokenRole::Keyword;
            }
            if next == Some('=') {
                return TokenRole::Type;
            }
            return TokenRole::Type;
        }
        if is_keyword {
            self.command_position = matches!(word, "then" | "elif" | "else" | "do");
            return TokenRole::Keyword;
        }
        if next == Some('=') {
            return TokenRole::Type;
        }
        TokenRole::Text
    }

    fn punctuation(&mut self, character: char) {
        let start = self.pos;
        self.pos += character.len_utf8();
        if self.language == Language::Shell
            && matches!(character, '|' | ';' | '&' | '(' | '{')
        {
            self.command_position = true;
        }
        self.spans.push(start, self.pos, TokenRole::Punctuation);
    }
}

// ---------------------------------------------------------------------- diff

fn diff_tokens(code: &str) -> Vec<Token> {
    let mut spans = Spans::new();
    let mut start = 0;
    while start < code.len() {
        let end = code[start..]
            .find('\n')
            .map_or(code.len(), |offset| start + offset + 1);
        let line = &code[start..end];
        let role = if line.starts_with("+++")
            || line.starts_with("---")
            || line.starts_with("diff ")
            || line.starts_with("index ")
            || line.starts_with("new file")
            || line.starts_with("deleted file")
            || line.starts_with("similarity ")
            || line.starts_with("rename ")
        {
            Some(TokenRole::Comment)
        } else if line.starts_with("@@") {
            Some(TokenRole::Keyword)
        } else if line.starts_with('+') {
            Some(TokenRole::Added)
        } else if line.starts_with('-') {
            Some(TokenRole::Removed)
        } else if line.starts_with("\\ ") {
            Some(TokenRole::Comment)
        } else {
            None
        };
        if let Some(role) = role {
            spans.push(start, end, role);
        }
        start = end;
    }
    spans.finish(code.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn highlighted(language: &str, code: &str) -> Vec<Token> {
        tokens(Some(language), code).expect("linguagem conhecida")
    }

    fn assert_covered(code: &str, tokens: &[Token]) {
        let mut offset = 0;
        for token in tokens {
            assert_eq!(token.start, offset, "buraco ou sobreposição em {code:?}");
            assert!(token.len > 0, "token vazio em {code:?}");
            assert!(code.is_char_boundary(token.start));
            assert!(code.is_char_boundary(token.start + token.len));
            offset += token.len;
        }
        assert_eq!(offset, code.len(), "runs não cobrem o texto em {code:?}");
    }

    fn role_at(code: &str, tokens: &[Token], needle: &str) -> TokenRole {
        let start = code.find(needle).unwrap_or_else(|| panic!("{needle:?} não está em {code:?}"));
        tokens
            .iter()
            .find(|token| token.start <= start && start < token.start + token.len)
            .map(|token| token.role)
            .unwrap_or_else(|| panic!("sem token em {needle:?}"))
    }

    #[test]
    fn rust_sample_exercises_every_role_it_has() {
        let code = concat!(
            "// soma\n",
            "pub fn soma(entrada: u32) -> u32 {\n",
            "    let texto = \"olá\";\n",
            "    let n = 42;\n",
            "    n + entrada\n",
            "}\n",
        );
        let tokens = highlighted("rust", code);
        assert_covered(code, &tokens);
        assert_eq!(role_at(code, &tokens, "// soma"), TokenRole::Comment);
        assert_eq!(role_at(code, &tokens, "pub"), TokenRole::Keyword);
        assert_eq!(role_at(code, &tokens, "soma(entrada"), TokenRole::Type);
        assert_eq!(role_at(code, &tokens, "u32"), TokenRole::Type);
        assert_eq!(role_at(code, &tokens, "\"olá\""), TokenRole::String);
        assert_eq!(role_at(code, &tokens, "42"), TokenRole::Number);
        assert_eq!(role_at(code, &tokens, "{"), TokenRole::Punctuation);
    }

    #[test]
    fn rust_lifetimes_and_raw_strings_stay_together() {
        let code = "fn f<'a>(x: &'a str) -> &'a str { r#\"texto \"cru\"\"# }";
        let tokens = highlighted("rust", code);
        assert_covered(code, &tokens);
        assert_eq!(role_at(code, &tokens, "'a>"), TokenRole::Type);
        assert_eq!(role_at(code, &tokens, "r#\"texto \"cru\"\"#"), TokenRole::String);
    }

    #[test]
    fn javascript_typescript_sample_exercises_roles() {
        let code = concat!(
            "// conta\n",
            "const total = 42;\n",
            "function somar(a, b) {\n",
            "  return `x=${a + b}`;\n",
            "}\n",
            "class Caixa {}\n",
        );
        let tokens = highlighted("ts", code);
        assert_covered(code, &tokens);
        assert_eq!(role_at(code, &tokens, "// conta"), TokenRole::Comment);
        assert_eq!(role_at(code, &tokens, "const"), TokenRole::Keyword);
        assert_eq!(role_at(code, &tokens, "42"), TokenRole::Number);
        assert_eq!(role_at(code, &tokens, "somar(a"), TokenRole::Type);
        assert_eq!(role_at(code, &tokens, "`x=${a + b}`"), TokenRole::String);
        assert_eq!(role_at(code, &tokens, "Caixa"), TokenRole::Type);
        assert_eq!(role_at(code, &tokens, "{"), TokenRole::Punctuation);
    }

    #[test]
    fn python_sample_exercises_roles() {
        let code = concat!(
            "# conta\n",
            "def somar(x):\n",
            "    \"\"\"doc\"\"\"\n",
            "    texto = \"olá\"\n",
            "    return x + 42\n",
            "\n",
            "class Caixa:\n",
            "    pass\n",
        );
        let tokens = highlighted("python", code);
        assert_covered(code, &tokens);
        assert_eq!(role_at(code, &tokens, "# conta"), TokenRole::Comment);
        assert_eq!(role_at(code, &tokens, "def"), TokenRole::Keyword);
        assert_eq!(role_at(code, &tokens, "somar(x"), TokenRole::Type);
        assert_eq!(role_at(code, &tokens, "\"\"\"doc\"\"\""), TokenRole::String);
        assert_eq!(role_at(code, &tokens, "\"olá\""), TokenRole::String);
        assert_eq!(role_at(code, &tokens, "42"), TokenRole::Number);
        assert_eq!(role_at(code, &tokens, "Caixa"), TokenRole::Type);
        assert_eq!(role_at(code, &tokens, "pass"), TokenRole::Keyword);
    }

    #[test]
    fn shell_sample_exercises_roles() {
        let code = concat!(
            "#!/bin/sh\n",
            "# conta\n",
            "if [ -n \"$USER\" ]; then\n",
            "    echo $HOME\n",
            "    sleep 2\n",
            "fi\n",
        );
        let tokens = highlighted("bash", code);
        assert_covered(code, &tokens);
        assert_eq!(role_at(code, &tokens, "#!/bin/sh"), TokenRole::Comment);
        assert_eq!(role_at(code, &tokens, "if"), TokenRole::Keyword);
        assert_eq!(role_at(code, &tokens, "\"$USER\""), TokenRole::String);
        assert_eq!(role_at(code, &tokens, "echo"), TokenRole::Type);
        assert_eq!(role_at(code, &tokens, "$HOME"), TokenRole::Type);
        assert_eq!(role_at(code, &tokens, "2"), TokenRole::Number);
        assert_eq!(role_at(code, &tokens, "fi"), TokenRole::Keyword);
    }

    #[test]
    fn json_keys_and_values_take_different_roles() {
        let code = "{\n  \"name\": \"dish\",\n  \"version\": 2,\n  \"ok\": true\n}\n";
        let tokens = highlighted("json", code);
        assert_covered(code, &tokens);
        assert_eq!(role_at(code, &tokens, "\"name\""), TokenRole::Type);
        assert_eq!(role_at(code, &tokens, "\"dish\""), TokenRole::String);
        assert_eq!(role_at(code, &tokens, "2"), TokenRole::Number);
        assert_eq!(role_at(code, &tokens, "true"), TokenRole::Keyword);
        assert_eq!(role_at(code, &tokens, "{"), TokenRole::Punctuation);
    }

    #[test]
    fn toml_and_yaml_samples_exercise_roles() {
        let toml = "# tema\nname = \"dish\"\nversion = 2\nenabled = true\n";
        let tokens = highlighted("toml", toml);
        assert_covered(toml, &tokens);
        assert_eq!(role_at(toml, &tokens, "# tema"), TokenRole::Comment);
        assert_eq!(role_at(toml, &tokens, "name"), TokenRole::Type);
        assert_eq!(role_at(toml, &tokens, "\"dish\""), TokenRole::String);
        assert_eq!(role_at(toml, &tokens, "2"), TokenRole::Number);
        assert_eq!(role_at(toml, &tokens, "true"), TokenRole::Keyword);
        assert_eq!(role_at(toml, &tokens, "="), TokenRole::Punctuation);

        let yaml = "# tema\nname: \"dish\"\nport: 8080\nenabled: true\n";
        let tokens = highlighted("yaml", yaml);
        assert_covered(yaml, &tokens);
        assert_eq!(role_at(yaml, &tokens, "name"), TokenRole::Type);
        assert_eq!(role_at(yaml, &tokens, "\"dish\""), TokenRole::String);
        assert_eq!(role_at(yaml, &tokens, "8080"), TokenRole::Number);
        assert_eq!(role_at(yaml, &tokens, "true"), TokenRole::Keyword);
    }

    #[test]
    fn sql_sample_is_case_insensitive_and_has_roles() {
        let code = concat!(
            "-- conta\n",
            "select name, 42 from users where id = 'x';\n",
            "CREATE TABLE caixa (id INTEGER);\n",
        );
        let tokens = highlighted("sql", code);
        assert_covered(code, &tokens);
        assert_eq!(role_at(code, &tokens, "-- conta"), TokenRole::Comment);
        assert_eq!(role_at(code, &tokens, "select"), TokenRole::Keyword);
        assert_eq!(role_at(code, &tokens, "42"), TokenRole::Number);
        assert_eq!(role_at(code, &tokens, "'x'"), TokenRole::String);
        assert_eq!(role_at(code, &tokens, "CREATE"), TokenRole::Keyword);
        assert_eq!(role_at(code, &tokens, "INTEGER"), TokenRole::Type);
        assert_eq!(role_at(code, &tokens, ";"), TokenRole::Punctuation);
    }

    #[test]
    fn diff_marks_added_removed_and_metadata_separately() {
        let code = concat!(
            "diff --git a/x b/x\n",
            "--- a/x\n",
            "+++ b/x\n",
            "@@ -1 +1 @@\n",
            "-old\n",
            "+new\n",
        );
        let tokens = highlighted("diff", code);
        assert_covered(code, &tokens);
        assert_eq!(role_at(code, &tokens, "diff --git"), TokenRole::Comment);
        assert_eq!(role_at(code, &tokens, "--- a/x"), TokenRole::Comment);
        assert_eq!(role_at(code, &tokens, "+++ b/x"), TokenRole::Comment);
        assert_eq!(role_at(code, &tokens, "@@ -1"), TokenRole::Keyword);
        assert_eq!(role_at(code, &tokens, "-old"), TokenRole::Removed);
        assert_eq!(role_at(code, &tokens, "+new"), TokenRole::Added);
    }

    #[test]
    fn unknown_or_missing_language_stays_plain() {
        assert!(tokens(None, "fn main() {}").is_none());
        assert!(tokens(Some("brainfuck"), "fn main() {}").is_none());
        assert!(tokens(Some(""), "fn main() {}").is_none());
        assert!(tokens(Some("text"), "texto comum").is_none());
        assert_eq!(detect(" .rs "), Some(Language::Rust));
        assert_eq!(detect("ts,title=foo"), Some(Language::JavaScript));
        assert_eq!(detect("C++"), None);
    }

    #[test]
    fn incomplete_streams_never_lose_text_or_panic() {
        for (language, code) in [
            ("rust", "fn main("),
            ("rust", "let s = \"unterminated"),
            ("rust", "/* comentário"),
            ("rust", "r#\"cru"),
            ("javascript", "const t = `x"),
            ("python", "s = \"\"\"doc"),
            ("python", "'"),
            ("shell", "echo ${HOME"),
            ("sql", "SELECT 'x"),
            ("json", "{\"chave\": \"valor"),
        ] {
            let tokens = highlighted(language, code);
            assert_covered(code, &tokens);
        }
    }

    #[test]
    fn every_prefix_of_a_rust_block_stays_covered() {
        let code = concat!(
            "// soma\n",
            "pub fn soma(entrada: u32) -> u32 {\n",
            "    let texto = \"olá\";\n",
            "    42\n",
            "}\n",
        );
        let mut boundaries: Vec<usize> = code.char_indices().map(|(index, _)| index).collect();
        boundaries.push(code.len());
        for end in boundaries {
            let prefix = &code[..end];
            let tokens = highlighted("rust", prefix);
            assert_covered(prefix, &tokens);
        }
    }

    #[test]
    fn unicode_identifiers_and_strings_keep_byte_coverage() {
        let code = "fn ação(café: &str) { let texto = \"ação 😀\"; }";
        let tokens = highlighted("rust", code);
        assert_covered(code, &tokens);
        assert_eq!(role_at(code, &tokens, "\"ação 😀\""), TokenRole::String);
        assert_eq!(role_at(code, &tokens, "ação(café"), TokenRole::Type);
    }
}
