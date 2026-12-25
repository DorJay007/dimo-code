use super::*;
use crate::tools::shell::compress;

#[test]
fn incremental_matches_rebuild() -> Result<()> {
    let root = tempfile::tempdir()?;
    let home = tempfile::tempdir()?;
    let root = root.path().canonicalize()?;
    let changed = root.join("entry.rs");
    std::fs::write(&changed, "fn entry() { helper(1); }")?;
    std::fs::write(root.join("helper.rs"), "fn helper(value: usize) {}")?;
    let stop = AtomicBool::new(false);
    let mut index = Engine::open(&root, home.path(), true, &stop, true)?;
    let call = Call::parse("map", "repo_map", r#"{"focus":["entry.rs"]}"#)?;
    let (map, hit) = index.cached_request(call.clone(), 4096)?;
    assert!(!hit);
    std::fs::write(&changed, "fn entry() { helper(2); }")?;
    index.refresh_paths(&stop, Some(std::slice::from_ref(&changed)))?;
    assert_eq!(index.ws.parsed, 1);
    assert_eq!(index.cached_request(call.clone(), 4096)?, (map, true));
    std::fs::write(&changed, "fn renamed() { helper(3); }")?;
    index.refresh_paths(&stop, Some(&[changed]))?;
    assert!(!index.cached_request(call, 4096)?.1);
    let rebuild = Engine::open(&root, home.path(), true, &stop, true)?;
    for query in ["entry", "helper", "renamed"] {
        let search = |engine: &Engine| engine.rank.search(&engine.ws, None, query, "hybrid", "", 8);
        assert_eq!(search(&index)?, search(&rebuild)?);
    }
    std::fs::write(root.join(".dimoignore"), "entry.rs\n")?;
    index.refresh(&stop)?;
    assert!(!index.ws.texts.contains_key("entry.rs"));
    Ok(())
}

#[test]
#[ignore = "offline timing; run with sh bench/core.sh"]
fn offline_core_bench() -> Result<()> {
    let mut raw = String::new();
    for index in 0..2500 {
        raw.push_str(&format!("\x1b[32mtest suite::case_{index} ... ok\x1b[0m\n"));
    }
    raw.push_str("test failed_case ... FAILED\nerror: assertion failed\n --> src/lib.rs:17:3\ntest result: FAILED. 2500 passed; 1 failed\n");
    let compressed = compress("cargo test", &raw);
    assert!(compressed.contains("src/lib.rs:17:3"));
    let mut compression = Vec::new();
    for _ in 0..101 {
        let start = Instant::now();
        std::hint::black_box(compress("cargo test", &raw));
        compression.push(start.elapsed().as_micros());
    }
    compression.sort_unstable();
    let root = tempfile::tempdir()?;
    let home = tempfile::tempdir()?;
    let root = root.path().canonicalize()?;
    for index in 0..1000 {
        std::fs::write(
            root.join(format!("module_{index}.rs")),
            format!(
                "pub fn symbol_{index}() {{ symbol_{}(); }}\n",
                (index + 1) % 1000
            ),
        )?;
    }
    let stop = AtomicBool::new(false);
    let mut engine = Engine::open(&root, home.path(), true, &stop, true)?;
    let mut maps = Vec::new();
    for tokens in [1024, 1536, 2048] {
        let start = Instant::now();
        let result = outline::map(&engine.ws, &["module_0.rs".into()], tokens, 8192);
        let elapsed = start.elapsed().as_micros();
        let used = result["map"].as_str().unwrap().len();
        assert!(used > 0 && used <= tokens);
        maps.push(json!({"budget":tokens,"upperBound":used,"us":elapsed}));
    }
    let changed = root.join("module_0.rs");
    let mut incremental = Vec::new();
    for iteration in 0..101 {
        std::fs::write(
            &changed,
            format!("pub fn symbol_0() {{ symbol_1(); }} // {iteration}\n"),
        )?;
        let start = Instant::now();
        engine.refresh_paths(&stop, Some(std::slice::from_ref(&changed)))?;
        incremental.push(start.elapsed().as_micros());
        assert_eq!(engine.ws.parsed, 1);
    }
    incremental.sort_unstable();
    println!(
        "{}",
        json!({"rawBytes":raw.len(),"compressedBytes":compressed.len(),"compressMedianUs":compression[50],"compressP95Us":compression[95],"repoMap":maps,"files":engine.ws.texts.len(),"semantic":engine.encoder.is_some(),"incrementalMedianUs":incremental[50],"incrementalP95Us":incremental[95]})
    );
    Ok(())
}
