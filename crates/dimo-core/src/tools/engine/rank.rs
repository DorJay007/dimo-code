use super::super::retrieval::tokens;
use super::{
    store::{Key, Workspace, digest},
    vector::Encoder,
};
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

#[derive(Default)]
struct Chunk {
    terms: Vec<String>,
    definitions: Vec<String>,
    calls: Vec<String>,
    path: String,
    start: usize,
    end: usize,
    symbol: String,
    key: Key,
    len: usize,
    offset: usize,
    stop: usize,
}
#[derive(Default)]
pub(super) struct Rank {
    chunks: Vec<Chunk>,
    postings: BTreeMap<String, BTreeMap<usize, usize>>,
    symbols: BTreeMap<String, Vec<usize>>,
    callers: BTreeMap<String, Vec<usize>>,
    files: BTreeMap<String, Vec<usize>>,
    free: Vec<usize>,
    length: usize,
    avg: f64,
}
fn expand(q: &str) -> String {
    let mut s = q.to_owned();
    for (cn, en) in [
        ("供应商", "provider providers"),
        ("模型", "model"),
        ("初始化", "create runtime initialize"),
        ("会话", "session messages"),
        ("压缩", "compact compaction"),
        ("工具", "tool tools"),
        ("输入", "input prompt"),
        ("循环", "loop runtime"),
        ("调用", "call execute"),
        ("权限", "permission permissions"),
        ("审批", "approve gate"),
        ("历史", "history"),
        ("索引", "index"),
        ("测试", "test"),
        ("配置", "config"),
        ("沙箱", "sandbox"),
        ("文件", "file"),
        ("编辑", "edit"),
        ("取消", "abort cancel"),
        ("流式", "stream"),
        ("并发", "parallel concurrency"),
        ("恢复", "restore resume"),
        ("记忆", "memory"),
        ("规则", "rules"),
        ("分支", "branch fork"),
    ] {
        if q.contains(cn) {
            s.push(' ');
            s.push_str(en);
        }
    }
    s
}
impl Rank {
    pub fn update(
        &mut self,
        w: &Workspace,
        paths: &[String],
        embed: bool,
    ) -> Result<(BTreeMap<Key, String>, Vec<Key>)> {
        let mut sorted_paths = paths.to_vec();
        sorted_paths.sort();
        sorted_paths.dedup();
        let r = self;
        let mut inputs = BTreeMap::new();
        let mut removed = Vec::new();
        for path in &sorted_paths {
            for index in r.files.remove(path).unwrap_or_default() {
                let chunk = std::mem::take(&mut r.chunks[index]);
                r.length -= chunk.len;
                removed.push(chunk.key);
                for term in chunk.terms {
                    if let Some(post) = r.postings.get_mut(&term) {
                        post.remove(&index);
                        if post.is_empty() {
                            r.postings.remove(&term);
                        }
                    }
                }
                for (names, table) in [
                    (chunk.calls, &mut r.callers),
                    (chunk.definitions, &mut r.symbols),
                ] {
                    for name in names {
                        if let Some(list) = table.get_mut(&name) {
                            list.retain(|entry| *entry != index);
                            if list.is_empty() {
                                table.remove(&name);
                            }
                        }
                    }
                }
                r.free.push(index);
            }
        }
        for path in &sorted_paths {
            let Some(id) = w.cache.paths.get(path) else {
                continue;
            };
            let doc = &w.cache.docs[id];
            let text = &w.texts[path];
            let mut offsets = vec![0];
            offsets.extend(text.match_indices('\n').map(|(i, _)| i + 1));
            offsets.push(text.len());
            let indices = r.files.entry(path.clone()).or_default();
            for &(start, end) in &doc.ranges {
                let (offset, stop) = (offsets[start - 1], offsets[end]);
                let body = &text[offset..stop];
                let idx = r.free.pop().unwrap_or_else(|| {
                    r.chunks.push(Chunk::default());
                    r.chunks.len() - 1
                });
                indices.push(idx);
                ensure!(idx < 200000, "超过分块上限");
                let mut counts = BTreeMap::new();
                let mut len = 0;
                tokens(body, |t| {
                    *counts.entry(t).or_insert(0) += 1;
                    len += 1
                });
                let terms = counts.keys().cloned().collect();
                r.length += len;
                for (term, tf) in counts {
                    r.postings.entry(term).or_default().insert(idx, tf);
                }
                let defs = &doc.syntax.defs;
                let first = defs.partition_point(|d| d.start < start);
                let mut symbol = String::new();
                let mut definitions = Vec::new();
                for def in defs[first..].iter().take_while(|d| d.start <= end) {
                    if symbol.is_empty() {
                        symbol = def.name.clone();
                    }
                    r.symbols.entry(def.name.clone()).or_default().push(idx);
                    definitions.push(def.name.clone());
                }
                if symbol.is_empty()
                    && let Some(d) = doc.syntax.owner(start)
                {
                    symbol = d.name.clone();
                }
                let mut words = String::new();
                tokens(&format!("{path} {symbol} {symbol}"), |t| {
                    words.push_str(&t);
                    words.push(' ')
                });
                let input = format!("{words} {}", &body[..body.floor_char_boundary(2048)]);
                let mut key = digest(format!("{path}\0{start}\0{input}"));
                key[0] = digest(path)[0];
                if embed {
                    inputs.insert(key, input);
                }
                r.chunks[idx] = Chunk {
                    terms,
                    definitions,
                    calls: Vec::new(),
                    path: path.clone(),
                    start,
                    end,
                    symbol,
                    key,
                    len,
                    offset,
                    stop,
                };
            }
            for (name, line) in &doc.syntax.calls {
                let pos = doc.ranges.partition_point(|(_, end)| end < line);
                if pos < doc.ranges.len() {
                    let index = indices[pos];
                    r.chunks[index].calls.push(name.clone());
                    r.callers.entry(name.clone()).or_default().push(index);
                }
            }
        }
        r.avg = (r.length as f64 / r.count().max(1) as f64).max(1.);
        Ok((inputs, removed))
    }
    pub fn count(&self) -> usize {
        self.chunks.len() - self.free.len()
    }
    pub fn search(
        &self,
        w: &Workspace,
        model: Option<&Encoder>,
        q: &str,
        mode: &str,
        prefix: &str,
        k: usize,
    ) -> Result<Vec<Value>> {
        ensure!(
            !q.trim().is_empty() && q.len() <= 4096 && (1..=12).contains(&k),
            "查询参数无效"
        );
        ensure!(mode != "vector" || model.is_some(), "未配置本地向量模型");
        let hybrid = mode == "hybrid";
        let query = if hybrid { expand(q) } else { q.into() };
        let mut terms = std::collections::BTreeSet::new();
        tokens(&query, |t| {
            terms.insert(t);
        });
        let n = self.chunks.len();
        let mut lexical = vec![0.; n];
        let mut structure = vec![0.; n];
        let mut scores = vec![0.; n];
        if mode != "vector" {
            for term in &terms {
                if let Some(post) = self.postings.get(term) {
                    let idf = ((self.count() as f64 + 1.) / (post.len() as f64 + 0.5)).ln();
                    for (&i, &tf) in post {
                        let f = tf as f64;
                        lexical[i] += idf * f * 2.5
                            / (f + 1.5 * (0.25 + 0.75 * self.chunks[i].len as f64 / self.avg));
                    }
                }
            }
        }
        if hybrid {
            for (i, c) in self.chunks.iter().enumerate() {
                if c.symbol.eq_ignore_ascii_case(q.trim()) {
                    structure[i] += 20.;
                }
                tokens(&c.symbol, |s| {
                    if terms.contains(&s) {
                        structure[i] += 3.
                    }
                });
                tokens(&c.path, |s| {
                    if terms.contains(&s) {
                        structure[i] += 1.
                    }
                });
                if structure[i] > 0. {
                    structure[i] += lexical[i] * 0.1;
                }
            }
        }
        let mut vectors = vec![0.; n];
        if mode != "bm25"
            && let Some(m) = model
        {
            let ranks: HashMap<_, _> = w
                .cache
                .vectors
                .nearest(m, q)
                .into_iter()
                .enumerate()
                .map(|(i, key)| (key, (64 - i) as f64))
                .collect();
            for (i, c) in self.chunks.iter().enumerate() {
                vectors[i] = *ranks.get(&c.key).unwrap_or(&0.);
            }
        }
        let sorted = |values: &[f64]| {
            let mut order: Vec<_> = (0..n)
                .filter(|&i| {
                    values[i] > 0.
                        && !self.chunks[i].path.is_empty()
                        && self.chunks[i].path.starts_with(prefix)
                })
                .collect();
            order.sort_by(|&a, &b| {
                values[b].total_cmp(&values[a]).then_with(|| {
                    (&self.chunks[a].path, self.chunks[a].start)
                        .cmp(&(&self.chunks[b].path, self.chunks[b].start))
                })
            });
            order
        };
        for (list, weight) in [(&lexical, 1.), (&structure, 1.4), (&vectors, 0.85)] {
            for (rank, i) in sorted(list).into_iter().take(100).enumerate() {
                scores[i] += weight / (16. + rank as f64);
            }
        }
        if hybrid {
            for i in sorted(&scores).into_iter().take(8) {
                let boost = scores[i] * 0.22;
                let mut seen = HashSet::new();
                let chunk = &self.chunks[i];
                let outgoing = chunk
                    .calls
                    .iter()
                    .filter_map(|name| self.symbols.get(name))
                    .filter(|indices| indices.len() <= 8);
                let incoming = chunk
                    .definitions
                    .iter()
                    .filter(|name| self.symbols[*name].len() <= 8)
                    .filter_map(|name| self.callers.get(name));
                for &j in outgoing.chain(incoming).flatten() {
                    if j != i && seen.insert(j) {
                        scores[j] += boost;
                    }
                }
            }
        }
        let mut results = vec![];
        let mut paths = HashSet::new();
        let mut seen = HashSet::new();
        for i in sorted(&scores) {
            let c = &self.chunks[i];
            let text = &w.texts[&c.path][c.offset..c.stop];
            if paths.contains(&c.path) || !seen.insert(digest(text.trim())) {
                continue;
            }
            paths.insert(&c.path);
            let mut snippet = String::new();
            for (j, s) in text.lines().enumerate() {
                let line = format!("{}#{}| {}\n", c.start + j, super::super::hash(s), s);
                if snippet.len() + line.len() > 2400 {
                    snippet.push_str(&line[..line.floor_char_boundary(2400 - snippet.len())]);
                    snippet.push('…');
                    break;
                }
                snippet.push_str(&line);
            }
            results.push(json!({"path":c.path,"offset":c.offset,"start":c.start,"end":c.end,"symbol":c.symbol,"score":scores[i],"bm25":lexical[i],"vectorRank":if vectors[i]>0.{Some(65-vectors[i] as usize)}else{None},"snippet":snippet,"clipped":snippet.ends_with('…')}));
            if results.len() == k {
                break;
            }
        }
        Ok(results)
    }
}

pub fn graph(w: &Workspace, q: &str) -> Value {
    #[cfg(windows)]
    let normalized = q.contains('\\').then(|| q.replace('\\', "/"));
    #[cfg(windows)]
    let q = normalized.as_deref().unwrap_or(q);
    let mut rows = vec![];
    let mut frontier = BTreeSet::from([q.to_owned()]);
    let mut visited = BTreeSet::new();
    for depth in 0..3 {
        let mut next = BTreeSet::new();
        for (path, key) in &w.cache.paths {
            let s = &w.cache.docs[key].syntax;
            if q.is_empty() || q == path {
                rows.push(json!({"path":path,"imports":s.imports.iter().take(8).collect::<Vec<_>>(),"definitions":s.defs.iter().take(6).map(|d|&d.name).collect::<Vec<_>>()}));
            } else {
                for d in &s.defs {
                    if rows.len() >= 120 {
                        break;
                    }
                    if frontier.contains(&d.name) {
                        rows.push(json!({"path":path,"definition":d,"depth":depth}));
                    }
                }
                for (callee, line) in &s.calls {
                    if rows.len() >= 120 {
                        break;
                    }
                    if frontier.contains(callee) {
                        let owner = s
                            .defs
                            .iter()
                            .rev()
                            .find(|d| {
                                d.start <= *line
                                    && *line <= d.end
                                    && (d.kind.contains("function") || d.kind.contains("method"))
                            })
                            .map(|d| d.name.as_str())
                            .unwrap_or("<module>");
                        rows.push(json!({"path":path,"line":line,"caller":owner,"callee":callee,"depth":depth}));
                        next.insert(owner.to_owned());
                    }
                }
                if depth == 0 {
                    for (_, line) in s.refs.iter().filter(|(name, _)| name == q).take(8) {
                        rows.push(json!({"path":path,"reference":q,"line":line}));
                    }
                }
            }
            if rows.len() >= 120 {
                break;
            }
        }
        visited.extend(frontier);
        next.retain(|n| !visited.contains(n));
        frontier = next;
        if frontier.is_empty() || rows.len() >= 120 {
            break;
        }
    }
    rows.truncate(120);
    json!({"resolution":"AST name candidates, not type resolved","relations":rows})
}
