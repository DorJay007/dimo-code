use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use tree_sitter::{Language, Node, Parser};

#[derive(Default, Serialize, Deserialize)]
pub(super) struct Syntax {
    pub defs: Vec<Def>,
    pub refs: Vec<(String, usize)>,
    pub calls: Vec<(String, usize)>,
    pub imports: Vec<String>,
    pub parsed: bool,
}
#[derive(Serialize, Deserialize)]
pub(super) struct Def {
    pub name: String,
    pub kind: String,
    pub start: usize,
    pub end: usize,
    pub signature: String,
    pub scope: String,
}

pub(crate) fn language(ext: &str) -> Option<Language> {
    Some(
        match ext {
            "rs" => tree_sitter_rust::LANGUAGE,
            "js" | "jsx" | "mjs" | "cjs" => tree_sitter_javascript::LANGUAGE,
            "ts" | "mts" | "cts" => tree_sitter_typescript::LANGUAGE_TYPESCRIPT,
            "tsx" => tree_sitter_typescript::LANGUAGE_TSX,
            "py" | "pyi" => tree_sitter_python::LANGUAGE,
            "java" => tree_sitter_java::LANGUAGE,
            "go" => tree_sitter_go::LANGUAGE,
            "c" | "h" => tree_sitter_c::LANGUAGE,
            "cpp" | "cc" | "cxx" | "hpp" => tree_sitter_cpp::LANGUAGE,
            _ => return None,
        }
        .into(),
    )
}

fn name(mut n: Node<'_>, src: &str) -> Option<String> {
    for _ in 0..12 {
        if n.kind().ends_with("identifier") || n.kind() == "name" {
            let s = src.get(n.byte_range())?;
            return (s.len() <= 160).then(|| s.to_owned());
        }
        n = [
            "name",
            "field",
            "property",
            "attribute",
            "declarator",
            "function",
            "type",
            "pattern",
            "left",
        ]
        .iter()
        .find_map(|k| n.child_by_field_name(k))?;
    }
    None
}
fn markdown(src: &str) -> Syntax {
    let mut result = Syntax::default();
    let mut fence = None;
    let mut previous = "";
    for (index, line) in src.lines().enumerate() {
        let trimmed = line.trim_start_matches(' ');
        let indented = line.len() - trimmed.len() > 3;
        let marker = trimmed.chars().next().unwrap_or_default();
        let count = trimmed.chars().take_while(|ch| *ch == marker).count();
        if !indented && matches!(marker, '`' | '~') && count >= 3 {
            match fence {
                None => fence = Some((marker, count)),
                Some((kind, width))
                    if marker == kind && count >= width && trimmed[count..].trim().is_empty() =>
                {
                    fence = None
                }
                _ => {}
            }
            previous = "";
            continue;
        }
        if fence.is_some() || indented {
            previous = "";
            continue;
        }
        let (start, name) =
            if marker == '#' && count <= 6 && trimmed[count..].starts_with(char::is_whitespace) {
                let title = trimmed[count..].trim();
                let stripped = title.trim_end_matches('#');
                (
                    index + 1,
                    if stripped.ends_with(char::is_whitespace) {
                        stripped.trim_end()
                    } else {
                        title
                    },
                )
            } else if matches!(marker, '=' | '-')
                && trimmed.trim_end().len() == count
                && !previous.is_empty()
            {
                (index, previous)
            } else {
                previous = trimmed.trim();
                continue;
            };
        previous = "";
        if name.is_empty() || result.defs.len() >= 4096 {
            continue;
        }
        if let Some(last) = result.defs.last_mut() {
            last.end = start - 1;
        }
        let title = name.chars().take(160).collect::<String>();
        result.defs.push(Def {
            name: title.clone(),
            signature: title,
            kind: "heading".into(),
            start,
            end: start,
            scope: String::new(),
        });
    }
    if let Some(last) = result.defs.last_mut() {
        last.end = src.lines().count();
    }
    result
}

pub(crate) fn extract_symbol_skeleton(ext: &str, src: &str, max_symbols: usize) -> Vec<String> {
    let parsed = parse(ext, src);
    let mut out = Vec::new();
    for def in parsed.defs {
        if matches!(
            def.kind.as_str(),
            "assignment" | "let_declaration" | "variable_declarator" | "declaration"
        ) && def.end == def.start
        {
            continue;
        }
        let sig = def.signature.trim();
        let compact: String = sig.chars().take(100).collect();
        let entry = if def.scope.is_empty() {
            format!("L{}-L{} {}", def.start, def.end, compact)
        } else {
            format!("L{}-L{} [{}] {}", def.start, def.end, def.scope, compact)
        };
        out.push(entry);
        if out.len() >= max_symbols {
            break;
        }
    }
    out
}

pub(super) fn parse(ext: &str, src: &str) -> Syntax {
    if matches!(ext.to_ascii_lowercase().as_str(), "md" | "markdown" | "mdx") {
        return markdown(src);
    }
    let mut result = Syntax::default();
    let mut parser = Parser::new();
    let Some(tree) = language(ext)
        .and_then(|l| parser.set_language(&l).ok())
        .and_then(|_| parser.parse(src, None))
    else {
        return result;
    };
    result.parsed = true;
    let mut cursor = tree.walk();
    let mut ancestors: Vec<(usize, usize)> = vec![];
    loop {
        let n = cursor.node();
        let k = n.kind();
        let line = n.start_position().row + 1;
        while ancestors
            .last()
            .is_some_and(|(end, _)| *end <= n.start_byte())
        {
            ancestors.pop();
        }
        if matches!(
            k,
            "function_item"
                | "function_signature_item"
                | "function_declaration"
                | "function_definition"
                | "method_definition"
                | "method_declaration"
                | "constructor_declaration"
                | "class_definition"
                | "class_declaration"
                | "interface_declaration"
                | "struct_item"
                | "struct_specifier"
                | "class_specifier"
                | "enum_specifier"
                | "enum_item"
                | "enum_declaration"
                | "trait_item"
                | "impl_item"
                | "type_spec"
                | "type_alias_declaration"
                | "mod_item"
                | "variable_declarator"
                | "const_item"
                | "let_declaration"
                | "assignment"
                | "var_spec"
                | "declaration"
                | "namespace_definition"
        ) && let Some(symbol) = name(n, src)
        {
            let scope = ancestors
                .last()
                .map(|&(_, i)| result.defs[i].name.clone())
                .unwrap_or_default();
            if n.end_position().row + 1 > line {
                ancestors.push((n.end_byte(), result.defs.len()));
            }
            result.defs.push(Def {
                name: symbol,
                scope,
                kind: k.into(),
                start: line,
                end: n.end_position().row + 1,
                signature: src[n.byte_range()]
                    .lines()
                    .next()
                    .unwrap_or_default()
                    .chars()
                    .take(200)
                    .collect(),
            });
        } else if matches!(
            k,
            "call_expression" | "call" | "method_invocation" | "new_expression"
        ) && let Some(symbol) = name(n, src)
        {
            result.calls.push((symbol, line));
        } else if k.ends_with("identifier")
            && n.named_child_count() == 0
            && n.byte_range().len() <= 160
        {
            result.refs.push((src[n.byte_range()].into(), line));
        } else if matches!(
            k,
            "import_statement"
                | "import_from_statement"
                | "import_declaration"
                | "use_declaration"
                | "preproc_include"
                | "export_statement"
                | "extends_clause"
                | "superclass"
                | "class_heritage"
        ) {
            let target = n.child_by_field_name("source").unwrap_or(n);
            if target.byte_range().len() < 400 {
                result
                    .imports
                    .push(src[target.byte_range()].trim_matches(['\'', '"']).into());
            }
        }
        if cursor.goto_first_child() {
            continue;
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                return result;
            }
        }
    }
}
impl Syntax {
    pub fn owner(&self, line: usize) -> Option<&Def> {
        self.defs
            .iter()
            .rev()
            .find(|d| d.start <= line && line <= d.end)
    }
    pub fn ranges(&self, src: &str) -> Vec<(usize, usize)> {
        let lines: Vec<_> = src.lines().collect();
        let mut starts = BTreeMap::new();
        starts.insert(1, ());
        for d in &self.defs {
            if d.end > d.start
                || !matches!(
                    d.kind.as_str(),
                    "assignment" | "let_declaration" | "variable_declarator" | "declaration"
                )
            {
                let mut i = d.start;
                while i > 1
                    && d.kind != "heading"
                    && d.start - i < 5
                    && lines
                        .get(i - 2)
                        .is_some_and(|s| s.trim().starts_with(['/', '#', '*']))
                {
                    i -= 1;
                }
                starts.insert(i, ());
                if d.end < lines.len() {
                    starts.insert(d.end + 1, ());
                }
            }
        }
        starts.insert(lines.len() + 1, ());
        let mut ranges = vec![];
        let mut start = 1;
        for end in starts.into_keys().skip(1) {
            while start < end {
                let stop = (start + 40).min(end);
                if lines[start - 1..stop - 1]
                    .iter()
                    .any(|s| !s.trim().is_empty())
                {
                    ranges.push((start, stop - 1));
                }
                start = stop;
            }
        }
        ranges
    }
}

#[test]
fn markdown_headings_exclude_fences_and_define_chunks() {
    let source = "# Index\nintro\n```rust\n# not a heading\n```\n配置说明\n---\n使用\n## C#\n";
    let syntax = parse("MD", source);
    assert_eq!(
        syntax
            .defs
            .iter()
            .map(|item| item.name.as_str())
            .collect::<Vec<_>>(),
        ["Index", "配置说明", "C#"]
    );
    assert_eq!(syntax.ranges(source), [(1, 5), (6, 8), (9, 9)]);
}
#[cfg(test)]
#[test]
fn languages() {
    for (ext, code) in [
        ("rs", "fn start(){ next(); }"),
        ("js", "function start(){ next(); }"),
        ("ts", "function start(){ next(); }"),
        ("py", "def start(): next()"),
        ("go", "package p\nfunc start(){ next() }"),
        ("java", "class A { void start(){next();} }"),
        ("c", "void start(){next();}"),
        ("cpp", "void start(){next();}"),
    ] {
        let s = parse(ext, code);
        assert!(
            s.defs.iter().any(|d| d.name == "start") && s.calls.iter().any(|c| c.0 == "next"),
            "{ext}"
        );
    }
}
