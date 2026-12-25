use super::store::{Key, digest};
use anyhow::{Result, ensure};
use instant_distance::{Builder, HnswMap, Point, Search};
use model2vec_rs::model::StaticModel;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap},
    fs,
    path::PathBuf,
    sync::atomic::{AtomicBool, Ordering},
};

pub struct Encoder {
    pub id: Key,
    model: StaticModel,
}
impl Encoder {
    pub fn load() -> Result<Option<Self>> {
        let Some(dir) = std::env::var_os("DIMO_EMBED_MODEL").map(PathBuf::from) else {
            return Ok(None);
        };
        ensure!(dir.is_absolute(), "需要本地模型绝对路径");
        let tok = fs::read(dir.join("tokenizer.json"))?;
        let weights = fs::read(dir.join("model.safetensors"))?;
        let cfg = fs::read(dir.join("config.json"))?;
        let id = digest([digest(&tok), digest(&weights), digest(&cfg)].concat());
        let model = StaticModel::from_bytes(tok, weights, cfg, Some(true))?;
        ensure!((1..=4096).contains(&model.dim()), "模型维度无效");
        Ok(Some(Self { id, model }))
    }
}
#[derive(Clone, Serialize, Deserialize)]
struct Embedding(Vec<f32>);
impl Point for Embedding {
    fn distance(&self, other: &Self) -> f32 {
        (1. - self.0.iter().zip(&other.0).map(|(a, b)| a * b).sum::<f32>()).max(0.)
    }
}
#[derive(Default, Serialize, Deserialize)]
pub struct Vectors {
    shards: BTreeMap<u8, Shard>,
}
#[derive(Default, Serialize, Deserialize)]
struct Shard {
    model: Key,
    graph: Option<HnswMap<Embedding, Key>>,
}
impl Vectors {
    pub fn update(
        &mut self,
        model: &Encoder,
        inputs: BTreeMap<Key, String>,
        removed: &[Key],
        full: bool,
        cancel: &AtomicBool,
    ) -> Result<usize> {
        let mut groups = BTreeMap::<u8, BTreeMap<Key, String>>::new();
        for (key, input) in inputs {
            groups.entry(key[0]).or_default().insert(key, input);
        }
        let removed: std::collections::HashSet<_> = removed.iter().copied().collect();
        for key in &removed {
            groups.entry(key[0]).or_default();
        }
        if full {
            self.shards.retain(|id, _| groups.contains_key(id));
        }
        let mut encoded = 0;
        for (id, group) in groups {
            encoded += self
                .shards
                .entry(id)
                .or_default()
                .update(model, group, &removed, full, cancel)?;
        }
        Ok(encoded)
    }
    pub fn nearest(&self, model: &Encoder, query: &str) -> Vec<Key> {
        let point = Embedding(model.model.encode(&[query.to_owned()]).remove(0));
        let mut candidates = Vec::new();
        for graph in self
            .shards
            .values()
            .filter_map(|shard| shard.graph.as_ref())
        {
            candidates.extend(
                graph
                    .search(&point, &mut Search::default())
                    .take(64)
                    .map(|item| (item.distance, *item.value)),
            );
        }
        candidates.sort_by(|left, right| left.0.total_cmp(&right.0).then(left.1.cmp(&right.1)));
        candidates
            .into_iter()
            .take(64)
            .map(|(_, key)| key)
            .collect()
    }
}
impl Shard {
    pub fn update(
        &mut self,
        model: &Encoder,
        inputs: BTreeMap<Key, String>,
        removed: &std::collections::HashSet<Key>,
        full: bool,
        cancel: &AtomicBool,
    ) -> Result<usize> {
        let mut points = HashMap::new();
        if self.model == model.id
            && let Some(graph) = &self.graph
        {
            for (pid, v) in graph.iter() {
                let k = graph.values[pid.into_inner() as usize];
                if inputs.contains_key(&k) || (!full && !removed.contains(&k)) {
                    points.insert(k, v);
                }
            }
            if inputs.keys().all(|key| points.contains_key(key))
                && points.len() == graph.values.len()
            {
                return Ok(0);
            }
        }
        let mut ready: BTreeMap<_, _> = points.into_iter().map(|(k, v)| (k, v.clone())).collect();
        let mut todo = vec![];
        for (k, text) in inputs {
            if !ready.contains_key(&k) {
                todo.push((k, text));
            }
        }
        for batch in todo.chunks(64) {
            ensure!(!cancel.load(Ordering::Relaxed), "已取消");
            let texts = batch.iter().map(|(_, s)| s.clone()).collect::<Vec<_>>();
            for ((k, _), v) in batch.iter().zip(model.model.encode(&texts)) {
                ensure!(v.iter().all(|x| x.is_finite()), "无效向量");
                ready.insert(*k, Embedding(v));
            }
        }
        let (keys, points): (Vec<_>, Vec<_>) = ready.into_iter().unzip();
        self.graph = (!keys.is_empty()).then(|| {
            Builder::default()
                .seed(42)
                .ef_search(64)
                .ef_construction(64)
                .build(points, keys)
        });
        self.model = model.id;
        Ok(todo.len())
    }
}
