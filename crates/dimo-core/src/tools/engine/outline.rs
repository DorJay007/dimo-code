use super::{store::Workspace, syntax::Def};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
pub(super) fn same(left: &super::syntax::Syntax, right: &super::syntax::Syntax) -> bool {
    left.defs
        .iter()
        .map(signature)
        .eq(right.defs.iter().map(signature))
        && left
            .refs
            .iter()
            .chain(&left.calls)
            .map(|entry| &entry.0)
            .eq(right.refs.iter().chain(&right.calls).map(|entry| &entry.0))
}

fn signature(def: &Def) -> &str {
    def.signature
        .split(['{', '='])
        .next()
        .unwrap_or_default()
        .trim_end()
        .trim_end_matches(':')
}

pub(super) fn file(workspace: &Workspace, path: &str, budget: usize) -> Value {
    let Some(key) = workspace.cache.paths.get(path) else {
        return json!({"error":"Not indexed or not found."});
    };
    let defs = &workspace.cache.docs[key].syntax.defs;
    let mut rows = Vec::new();
    let mut size = 48;
    for def in defs {
        let item = json!({"name":def.name,"kind":def.kind,"scope":def.scope,"start":def.start,"end":def.end,"signature":signature(def)});
        size += item.to_string().len() + 1;
        if size > budget {
            break;
        }
        rows.push(item);
    }
    json!({"symbols":rows,"clipped":rows.len()<defs.len()})
}

#[cfg(test)]
pub(super) fn map(workspace: &Workspace, focus: &[String], tokens: usize, budget: usize) -> Value {
    map_with_counter(workspace, focus, tokens, budget, &str::len)
}
pub(super) fn map_with_counter(
    workspace: &Workspace,
    focus: &[String],
    tokens: usize,
    budget: usize,
    counter: &dyn Fn(&str) -> usize,
) -> Value {
    let files: Vec<_> = workspace
        .cache
        .paths
        .iter()
        .map(|(path, key)| (path, &workspace.cache.docs[key].syntax))
        .filter(|(_, tree)| !tree.defs.is_empty() || !tree.refs.is_empty())
        .collect();
    let mut owners = BTreeMap::<&str, BTreeSet<usize>>::new();
    let mut seed = vec![0.0; files.len()];
    for (index, (path, tree)) in files.iter().enumerate() {
        if focus.contains(path) {
            seed[index] = 1.0;
        }
        for def in &tree.defs {
            owners.entry(&def.name).or_default().insert(index);
        }
    }
    let total = seed.iter().sum::<f64>();
    for weight in &mut seed {
        *weight = if total > 0.0 {
            *weight / total
        } else {
            1.0 / files.len() as f64
        };
    }
    let edges: Vec<_> = files
        .iter()
        .enumerate()
        .map(|(index, (_, tree))| {
            tree.refs
                .iter()
                .chain(&tree.calls)
                .filter_map(|(name, _)| owners.get(name.as_str()))
                .filter(|targets| targets.len() <= 16)
                .flatten()
                .copied()
                .filter(|target| *target != index)
                .collect::<BTreeSet<_>>()
        })
        .collect();
    let mut scores = seed.clone();
    for _ in 0..24 {
        let mut next = vec![0.0; files.len()];
        let mut restart = 0.15;
        for (targets, score) in edges.iter().zip(scores) {
            if targets.is_empty() {
                restart += 0.85 * score;
            }
            for target in targets {
                next[*target] += 0.85 * score / targets.len() as f64;
            }
        }
        for (rank, prior) in next.iter_mut().zip(&seed) {
            *rank += restart * prior;
        }
        scores = next;
    }
    let mut order: Vec<_> = (0..files.len()).collect();
    order.sort_by(|left, right| {
        scores[*right]
            .total_cmp(&scores[*left])
            .then_with(|| files[*left].0.cmp(files[*right].0))
    });
    let mut lines = String::new();
    let mut stops = vec![0];
    'files: for index in order {
        let (path, tree) = files[index];
        for def in &tree.defs {
            let sig = signature(def);
            if sig.is_empty() {
                continue;
            }
            lines.push_str(path);
            lines.push_str(": ");
            lines.push_str(sig);
            lines.push('\n');
            stops.push(lines.len());
            if lines.len() > budget {
                break 'files;
            }
        }
    }
    let count = stops.partition_point(|end| {
        *end == 0
            || counter(&lines[..*end]) <= tokens
                && serde_json::to_vec(&lines[..*end])
                    .is_ok_and(|bytes| bytes.len() + 64 <= budget)
    });
    let end = stops.get(count.saturating_sub(1)).copied().unwrap_or(0);
    json!({"map":&lines[..end],"tokenUpperBound":if end==0{0}else{counter(&lines[..end])},"clipped":end<lines.len()})
}

#[cfg(test)]
#[test]
fn focus_and_budget() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let home = tempfile::tempdir()?;
    for (name, text) in [
        ("a.rs", "fn unrelated() {}"),
        ("b.rs", "fn helper() {}"),
        ("c.rs", "fn main() { helper(); }"),
    ] {
        std::fs::write(root.path().join(name), text)?;
    }
    let mut workspace = Workspace::open(root.path(), home.path(), true)?;
    workspace.scan(&Default::default())?;
    let focus = ["c.rs".into()];
    let result = map(&workspace, &focus, 1536, 8192);
    assert!(
        result["map"]
            .as_str()
            .unwrap()
            .starts_with("c.rs: fn main()\nb.rs: fn helper()"),
        "{result}"
    );
    for limit in 1..100 {
        assert!(
            map(&workspace, &focus, limit, 8192)["map"]
                .as_str()
                .unwrap()
                .len()
                <= limit
        );
    }
    assert_eq!(file(&workspace, "c.rs", 1024)["symbols"][0]["start"], 1);
    let counted = map_with_counter(&workspace, &focus, 2, 8192, &|text| text.lines().count());
    assert_eq!(counted["map"].as_str().unwrap().lines().count(), 2);
    Ok(())
}
