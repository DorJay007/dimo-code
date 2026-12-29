use super::hash;
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

pub(super) fn schema() -> Value {
    json!({"name":"codebase_search","description":"Local BM25 search of authorized snapshots by keywords and code symbols, with Hashline snippets.","parameters":{"type":"object","properties":{"query":{"type":"string"},"top_k":{"type":"integer","minimum":1,"maximum":12},"path_prefix":{"type":"string"}},"required":["query"],"additionalProperties":false}})
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Query {
    query: String,
    top_k: Option<usize>,
    path_prefix: Option<String>,
}

fn parse(args: &Value) -> Result<Query> {
    let q: Query =
        serde_json::from_value(args.clone()).map_err(|_| anyhow::anyhow!("索引查询参数错误"))?;
    ensure!(
        (1..=12).contains(&q.top_k.unwrap_or(6)) && !q.query.trim().is_empty(),
        "索引查询无效"
    );
    Ok(q)
}

pub(super) fn validate(args: &Value) -> Result<()> {
    parse(args).map(drop)
}

pub(super) fn tokens(text: &str, mut emit: impl FnMut(String)) {
    let mut add = |s: &str| {
        if !(2..=128).contains(&s.len()) {
            return;
        }
        let s = s.to_lowercase();
        if !matches!(
            s.as_str(),
            "the"
                | "and"
                | "for"
                | "with"
                | "this"
                | "from"
                | "return"
                | "const"
                | "let"
                | "function"
                | "import"
                | "export"
                | "async"
                | "class"
                | "pub"
                | "fn"
        ) {
            emit(s);
        }
    };
    for word in text.split(|c: char| !c.is_alphanumeric() && c != '_') {
        add(word);
        let mut start = 0;
        for (i, c) in word.char_indices() {
            if c == '_'
                || (c.is_ascii_uppercase()
                    && i > 0
                    && (word.as_bytes()[i - 1].is_ascii_lowercase()
                        || word.as_bytes()[i - 1].is_ascii_digit()))
            {
                add(&word[start..i]);
                start = i + usize::from(c == '_');
            }
        }
        if start > 0 {
            add(&word[start..]);
        }
    }
}

pub(super) fn slash_path(path: String) -> String {
    if path.contains('\\') {
        path.replace('\\', "/")
    } else {
        path
    }
}

#[derive(Default)]
struct Doc {
    len: usize,
    // Weighted frequency, first occurrence, first definition.
    terms: BTreeMap<String, (usize, usize, Option<usize>)>,
}
pub(super) struct Index(BTreeMap<String, Doc>);
impl Index {
    pub(super) fn build(files: &BTreeMap<String, String>) -> Self {
        static DEFINITION: std::sync::LazyLock<Option<regex::Regex>> = std::sync::LazyLock::new(|| {
            regex::Regex::new(r"^\s*(?:(?:pub|export|default|async|public|static)\s+)*(?:fn|def|func|function|struct|class|enum|trait|interface|type|const)\s+([\w$]+)").ok()
        });
        let mut docs = BTreeMap::new();
        for (path, text) in files {
            let mut doc = Doc::default();
            tokens(path, |t| {
                doc.terms.entry(t).or_default().0 += 2;
                doc.len += 2;
            });
            for (i, line) in text.lines().enumerate() {
                tokens(line, |t| {
                    doc.len += 1;
                    let term = doc.terms.entry(t).or_default();
                    term.0 += 1;
                    if term.1 == 0 {
                        term.1 = i + 1;
                    }
                });
                if line.len() <= 512
                    && let Some(cap) = DEFINITION.as_ref().and_then(|re| re.captures(line))
                {
                    tokens(&cap[1], |t| {
                        let term = doc.terms.entry(t).or_default();
                        term.0 += 4;
                        term.2.get_or_insert(i + 1);
                    });
                }
            }
            docs.insert(path.clone(), doc);
        }
        Self(docs)
    }
    pub(super) fn search(&self, files: &BTreeMap<String, String>, args: &Value) -> Result<String> {
        let q = parse(args)?;
        let limit = q.top_k.unwrap_or(6);
        let prefix = slash_path(q.path_prefix.unwrap_or_default());
        let mut terms = BTreeSet::new();
        tokens(&q.query, |t| {
            terms.insert(t);
        });
        let n = self.0.len().max(1) as f64;
        let avg = (self.0.values().map(|d| d.len).sum::<usize>() as f64 / n).max(1.0);
        let weights = terms
            .into_iter()
            .map(|t| {
                let df = self.0.values().filter(|d| d.terms.contains_key(&t)).count() as f64;
                (t, ((n + 1.0) / (df + 0.5)).ln())
            })
            .collect::<Vec<_>>();
        let mut hits = vec![];
        for (path, doc) in &self.0 {
            if !path.starts_with(prefix.trim_start_matches("./")) {
                continue;
            }
            let mut score = 0.0;
            let mut anchors = BTreeMap::new();
            for (term, idf) in &weights {
                if let Some(&(tf, first, symbol)) = doc.terms.get(term) {
                    let tf = tf as f64;
                    let mut weight =
                        idf * tf * 2.5 / (tf + 1.5 * (0.25 + 0.75 * doc.len as f64 / avg));
                    if symbol.is_some() {
                        weight += if term == &q.query.trim().to_lowercase() {
                            8.0
                        } else {
                            2.2
                        };
                    }
                    score += weight;
                    *anchors
                        .entry(symbol.unwrap_or(first).max(1))
                        .or_insert(0.0_f64) += weight;
                }
            }
            if let Some((line, _)) = anchors.into_iter().max_by(|a, b| a.1.total_cmp(&b.1)) {
                hits.push((score, path, line));
            }
        }
        hits.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(b.1)));
        let mut out = String::new();
        for (score, path, line) in hits.into_iter().take(limit) {
            if !super::inspect::append(&mut out, &format!("### {path} (score={score:.2})")) {
                break;
            }
            for (i, s) in files[path]
                .lines()
                .enumerate()
                .take(line + 14)
                .skip(line.saturating_sub(5))
            {
                if !super::inspect::append(&mut out, &format!("{}#{}| {s}", i + 1, hash(s))) {
                    return Ok(out);
                }
            }
        }
        if out.is_empty() {
            out.push_str("No relevant codebase matches in authorized snapshots.");
        }
        Ok(out)
    }
}
