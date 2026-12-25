use super::theme::Theme;
use ratatui::style::{Modifier, Style};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Lang {
    Rust,
    JsTs,
    Python,
    Go,
    CFamily,
    Json,
    TomlYaml,
    Shell,
    Sql,
    Diff,
    Plain,
}

fn classify_lang(lang: &str) -> Lang {
    match lang.trim().to_ascii_lowercase().as_str() {
        "rs" | "rust" => Lang::Rust,
        "js" | "jsx" | "mjs" | "cjs" | "ts" | "tsx" | "mts" | "cts" | "javascript" | "typescript" => {
            Lang::JsTs
        }
        "py" | "python" | "pyi" => Lang::Python,
        "go" | "golang" => Lang::Go,
        "c" | "h" | "cpp" | "cc" | "cxx" | "hpp" | "java" => Lang::CFamily,
        "json" | "jsonc" | "jsonl" => Lang::Json,
        "toml" | "yaml" | "yml" | "ini" => Lang::TomlYaml,
        "sh" | "bash" | "zsh" | "shell" | "fish" => Lang::Shell,
        "sql" => Lang::Sql,
        "diff" | "patch" => Lang::Diff,
        _ => Lang::Plain,
    }
}

fn is_keyword(lang: Lang, word: &str) -> bool {
    match lang {
        Lang::Rust => matches!(
            word,
            "fn" | "let"
                | "mut"
                | "pub"
                | "struct"
                | "enum"
                | "impl"
                | "trait"
                | "for"
                | "in"
                | "while"
                | "loop"
                | "if"
                | "else"
                | "match"
                | "return"
                | "use"
                | "mod"
                | "crate"
                | "super"
                | "self"
                | "Self"
                | "const"
                | "static"
                | "type"
                | "where"
                | "async"
                | "await"
                | "move"
                | "ref"
                | "as"
                | "break"
                | "continue"
                | "unsafe"
                | "extern"
                | "dyn"
                | "true"
                | "false"
        ),
        Lang::JsTs => matches!(
            word,
            "function"
                | "const"
                | "let"
                | "var"
                | "return"
                | "if"
                | "else"
                | "for"
                | "while"
                | "switch"
                | "case"
                | "break"
                | "continue"
                | "import"
                | "export"
                | "from"
                | "default"
                | "class"
                | "extends"
                | "implements"
                | "interface"
                | "type"
                | "enum"
                | "async"
                | "await"
                | "try"
                | "catch"
                | "finally"
                | "throw"
                | "new"
                | "this"
                | "typeof"
                | "keyof"
                | "readonly"
                | "as"
                | "in"
                | "of"
                | "true"
                | "false"
                | "null"
                | "undefined"
        ),
        Lang::Python => matches!(
            word,
            "def" | "class"
                | "return"
                | "if"
                | "elif"
                | "else"
                | "for"
                | "in"
                | "while"
                | "break"
                | "continue"
                | "import"
                | "from"
                | "as"
                | "with"
                | "try"
                | "except"
                | "finally"
                | "raise"
                | "pass"
                | "yield"
                | "lambda"
                | "async"
                | "await"
                | "and"
                | "or"
                | "not"
                | "is"
                | "None"
                | "True"
                | "False"
        ),
        Lang::Go => matches!(
            word,
            "func" | "package"
                | "import"
                | "type"
                | "struct"
                | "interface"
                | "var"
                | "const"
                | "if"
                | "else"
                | "for"
                | "range"
                | "switch"
                | "case"
                | "default"
                | "return"
                | "go"
                | "defer"
                | "chan"
                | "select"
                | "map"
                | "break"
                | "continue"
                | "true"
                | "false"
                | "nil"
        ),
        Lang::CFamily => matches!(
            word,
            "void" | "int"
                | "long"
                | "short"
                | "char"
                | "float"
                | "double"
                | "bool"
                | "boolean"
                | "auto"
                | "const"
                | "static"
                | "struct"
                | "class"
                | "enum"
                | "public"
                | "private"
                | "protected"
                | "virtual"
                | "override"
                | "final"
                | "return"
                | "if"
                | "else"
                | "for"
                | "while"
                | "switch"
                | "case"
                | "break"
                | "continue"
                | "namespace"
                | "using"
                | "template"
                | "typename"
                | "new"
                | "delete"
                | "try"
                | "catch"
                | "throw"
                | "import"
                | "package"
                | "extends"
                | "implements"
                | "true"
                | "false"
                | "null"
                | "nullptr"
        ),
        Lang::Json => matches!(word, "true" | "false" | "null"),
        Lang::TomlYaml => matches!(word, "true" | "false" | "null" | "yes" | "no"),
        Lang::Shell => matches!(
            word,
            "if" | "then"
                | "else"
                | "elif"
                | "fi"
                | "for"
                | "in"
                | "do"
                | "done"
                | "while"
                | "case"
                | "esac"
                | "function"
                | "export"
                | "local"
                | "return"
                | "exit"
                | "set"
                | "echo"
                | "cd"
                | "cargo"
                | "git"
        ),
        Lang::Sql => {
            let up = word.to_ascii_uppercase();
            matches!(
                up.as_str(),
                "SELECT"
                    | "FROM"
                    | "WHERE"
                    | "INSERT"
                    | "INTO"
                    | "VALUES"
                    | "UPDATE"
                    | "SET"
                    | "DELETE"
                    | "CREATE"
                    | "TABLE"
                    | "INDEX"
                    | "JOIN"
                    | "LEFT"
                    | "RIGHT"
                    | "INNER"
                    | "ON"
                    | "GROUP"
                    | "ORDER"
                    | "BY"
                    | "LIMIT"
                    | "AS"
                    | "AND"
                    | "OR"
                    | "NOT"
                    | "NULL"
                    | "PRIMARY"
                    | "KEY"
            )
        }
        Lang::Diff | Lang::Plain => false,
    }
}

fn is_primitive_type(lang: Lang, word: &str) -> bool {
    match lang {
        Lang::Rust => matches!(
            word,
            "u8" | "u16"
                | "u32"
                | "u64"
                | "u128"
                | "usize"
                | "i8"
                | "i16"
                | "i32"
                | "i64"
                | "i128"
                | "isize"
                | "f32"
                | "f64"
                | "bool"
                | "char"
                | "str"
                | "String"
                | "Vec"
                | "Option"
                | "Result"
                | "Box"
                | "Arc"
                | "HashMap"
                | "BTreeMap"
        ),
        Lang::JsTs => matches!(
            word,
            "string" | "number" | "boolean" | "any" | "unknown" | "never" | "void" | "Promise" | "Record" | "Array"
        ),
        Lang::Go => matches!(
            word,
            "string" | "int" | "int64" | "uint64" | "float64" | "bool" | "byte" | "rune" | "error" | "any"
        ),
        Lang::Python => matches!(
            word,
            "int" | "str" | "float" | "bool" | "list" | "dict" | "tuple" | "set" | "bytes"
        ),
        _ => false,
    }
}

/// Tokenizes a single line of code into `(slice, Style)` spans using a lightweight lexer.
pub(super) fn highlight_line<'a>(
    lang_name: &str,
    line: &'a str,
    theme: &Theme,
) -> Vec<(&'a str, Style)> {
    let lang = classify_lang(lang_name);
    let base = theme.style(theme.text, theme.code_bg);
    if line.is_empty() {
        return Vec::new();
    }
    if lang == Lang::Diff {
        let style = if line.starts_with("+++") || line.starts_with("---") || line.starts_with("@@") {
            theme.style(theme.diff_hunk_fg, theme.diff_hunk_bg).add_modifier(Modifier::BOLD)
        } else if line.starts_with('+') {
            theme.style(theme.diff_add_fg, theme.diff_add_bg)
        } else if line.starts_with('-') {
            theme.style(theme.diff_del_fg, theme.diff_del_bg)
        } else {
            base
        };
        return vec![(line, style)];
    }
    if lang == Lang::Plain {
        return vec![(line, theme.style(theme.code_fg, theme.code_bg))];
    }

    let bytes = line.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut spans: Vec<(&'a str, Style)> = Vec::new();

    let push = |spans: &mut Vec<(&'a str, Style)>, seg: &'a str, style: Style| {
        if !seg.is_empty() {
            spans.push((seg, style));
        }
    };

    let comment_style = theme
        .style(theme.syn_comment, theme.code_bg)
        .add_modifier(Modifier::ITALIC);
    let string_style = theme.style(theme.syn_string, theme.code_bg);
    let number_style = theme.style(theme.syn_number, theme.code_bg);
    let keyword_style = theme
        .style(theme.syn_keyword, theme.code_bg)
        .add_modifier(Modifier::BOLD);
    let type_style = theme.style(theme.syn_type, theme.code_bg);
    let macro_style = theme.style(theme.syn_macro, theme.code_bg);

    while i < len {
        let b = bytes[i];

        // Line comments
        if (matches!(lang, Lang::Rust | Lang::JsTs | Lang::Go | Lang::CFamily | Lang::Json)
            && b == b'/'
            && i + 1 < len
            && bytes[i + 1] == b'/')
            || (matches!(lang, Lang::Python | Lang::TomlYaml | Lang::Shell) && b == b'#')
            || (lang == Lang::Sql && b == b'-' && i + 1 < len && bytes[i + 1] == b'-')
        {
            push(&mut spans, &line[i..], comment_style);
            break;
        }

        // Rust attributes (#[...] or #![...]) / C preprocessor (#include)
        if b == b'#'
            && (lang == Lang::Rust && (bytes.get(i + 1) == Some(&b'[') || bytes.get(i + 1) == Some(&b'!'))
                || lang == Lang::CFamily)
        {
            let start = i;
            if lang == Lang::CFamily {
                i = len;
            } else {
                while i < len && bytes[i] != b']' {
                    i += 1;
                }
                if i < len {
                    i += 1;
                }
            }
            push(&mut spans, &line[start..i], macro_style);
            continue;
        }

        // Python / TS decorators
        if b == b'@' && matches!(lang, Lang::Python | Lang::JsTs | Lang::CFamily) {
            let start = i;
            i += 1;
            while i < len && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'_' | b'.')) {
                i += 1;
            }
            push(&mut spans, &line[start..i], macro_style);
            continue;
        }

        // Shell variables ($VAR / ${VAR})
        if b == b'$' && lang == Lang::Shell {
            let start = i;
            i += 1;
            if i < len && bytes[i] == b'{' {
                while i < len && bytes[i] != b'}' {
                    i += 1;
                }
                if i < len {
                    i += 1;
                }
            } else {
                while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
            }
            push(&mut spans, &line[start..i], macro_style);
            continue;
        }

        // Strings ("...", '...', `...`)
        if b == b'"'
            || (b == b'\'' && lang != Lang::Rust)
            || (b == b'`' && matches!(lang, Lang::JsTs | Lang::Go | Lang::Shell))
        {
            let quote = b;
            let start = i;
            i += 1;
            while i < len {
                if bytes[i] == b'\\' && i + 1 < len {
                    i += 2;
                    continue;
                }
                if bytes[i] == quote {
                    i += 1;
                    break;
                }
                i += 1;
            }
            // In JSON, quoted strings followed by `:` are object keys
            let is_json_key = lang == Lang::Json
                && line[i..].trim_start().starts_with(':');
            push(
                &mut spans,
                &line[start..i],
                if is_json_key { macro_style } else { string_style },
            );
            continue;
        }

        // Rust char literal or lifetime ('a vs 'x')
        if b == b'\'' && lang == Lang::Rust {
            let start = i;
            if i + 2 < len && bytes[i + 1] == b'\\' && i + 3 < len && bytes[i + 3] == b'\'' {
                i += 4;
                push(&mut spans, &line[start..i], string_style);
                continue;
            }
            if i + 2 < len && bytes[i + 2] == b'\'' {
                i += 3;
                push(&mut spans, &line[start..i], string_style);
                continue;
            }
            i += 1;
            while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            push(&mut spans, &line[start..i], type_style);
            continue;
        }

        // Numbers
        if b.is_ascii_digit() {
            let start = i;
            i += 1;
            while i < len
                && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'_' | b'.'))
            {
                i += 1;
            }
            push(&mut spans, &line[start..i], number_style);
            continue;
        }

        // Identifiers / keywords / types / macros / TOML-YAML keys
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            i += 1;
            while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let word = &line[start..i];
            if lang == Lang::Rust && i < len && bytes[i] == b'!' {
                i += 1;
                push(&mut spans, &line[start..i], macro_style);
            } else if lang == Lang::TomlYaml
                && matches!(line[i..].trim_start().as_bytes().first(), Some(b'=' | b':'))
            {
                push(&mut spans, word, macro_style);
            } else if is_keyword(lang, word) {
                push(&mut spans, word, keyword_style);
            } else if is_primitive_type(lang, word)
                || (word.len() > 1
                    && word.as_bytes()[0].is_ascii_uppercase()
                    && word.bytes().any(|c| c.is_ascii_lowercase()))
            {
                push(&mut spans, word, type_style);
            } else {
                push(&mut spans, word, base);
            }
            continue;
        }

        // TOML section headers [section]
        if b == b'[' && lang == Lang::TomlYaml && line[..i].trim().is_empty() {
            let start = i;
            while i < len && bytes[i] != b']' {
                i += 1;
            }
            if i < len {
                i += 1;
            }
            push(&mut spans, &line[start..i], keyword_style);
            continue;
        }

        // Non-ASCII or punctuation: advance one UTF-8 char
        let Some(ch) = line[i..].chars().next() else {
            break;
        };
        let next = i + ch.len_utf8();
        push(&mut spans, &line[i..next], base);
        i = next;
    }

    spans
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn highlights_rust_keywords_strings_and_comments() {
        let theme = Theme::dark(false);
        let spans = highlight_line("rust", "pub fn demo() -> String { println!(\"hi\"); // ok", &theme);
        assert!(spans.iter().any(|(t, s)| *t == "pub" && s.fg == Some(theme.syn_keyword)));
        assert!(spans.iter().any(|(t, s)| *t == "String" && s.fg == Some(theme.syn_type)));
        assert!(spans.iter().any(|(t, s)| *t == "println!" && s.fg == Some(theme.syn_macro)));
        assert!(spans.iter().any(|(t, s)| *t == "\"hi\"" && s.fg == Some(theme.syn_string)));
        assert!(spans.iter().any(|(t, s)| *t == "// ok" && s.fg == Some(theme.syn_comment)));
    }

    #[test]
    fn highlights_json_keys_and_values() {
        let theme = Theme::light(false);
        let spans = highlight_line("json", r#"  "model": "gpt-5.3", "tokens": 42"#, &theme);
        assert!(spans.iter().any(|(t, s)| *t == "\"model\"" && s.fg == Some(theme.syn_macro)));
        assert!(spans.iter().any(|(t, s)| *t == "\"gpt-5.3\"" && s.fg == Some(theme.syn_string)));
        assert!(spans.iter().any(|(t, s)| *t == "42" && s.fg == Some(theme.syn_number)));
    }
}
