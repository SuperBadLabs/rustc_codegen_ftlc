use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::hint::black_box;
use std::time::Instant;

#[derive(Serialize, Deserialize, Debug, Clone)]
struct Metric {
    name: String,
    value: f64,
    tags: Vec<String>,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
struct TelemetryBatch {
    batch_id: u64,
    host: String,
    ok: bool,
    metrics: Vec<Metric>,
}

fn make_batches(n: usize) -> Vec<TelemetryBatch> {
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let mut metrics = Vec::with_capacity(4);
        for j in 0..4usize {
            metrics.push(Metric {
                name: format!("cpu.core{}.load", j),
                value: ((i * 17 + j * 31) % 1000) as f64 * 0.125 + 0.5,
                tags: vec![format!("zone-{}", i % 8), format!("rack-{}", (i + j) % 16)],
            });
        }
        out.push(TelemetryBatch {
            batch_id: i as u64,
            host: format!("node-{:04}.prod.internal", i % 256),
            ok: (i % 7) != 0,
            metrics,
        });
    }
    out
}

#[inline(never)]
fn bench_serde_json(batches: &[TelemetryBatch]) -> u64 {
    let mut acc = 0u64;
    for b in batches {
        let s = serde_json::to_string(black_box(b)).unwrap();
        let back: TelemetryBatch = serde_json::from_str(black_box(&s)).unwrap();
        acc = acc
            .wrapping_add(s.len() as u64)
            .wrapping_add(back.batch_id)
            .wrapping_add((back.metrics[0].value * 8.0) as u64);
    }
    acc
}

#[inline(never)]
fn bench_miniz_deflate(corpus: &[u8]) -> u64 {
    let mut acc = 0u64;
    for _ in 0..2 {
        let comp = miniz_oxide::deflate::compress_to_vec(black_box(corpus), 6);
        let decomp = miniz_oxide::inflate::decompress_to_vec(black_box(&comp)).unwrap();
        assert_eq!(decomp.len(), corpus.len());
        acc = acc
            .wrapping_add(comp.len() as u64)
            .wrapping_add(decomp[0] as u64)
            .wrapping_add(decomp[decomp.len() - 1] as u64);
    }
    acc
}

#[inline(never)]
fn bench_sha256(buf: &[u8]) -> u64 {
    let mut hasher = Sha256::new();
    for _ in 0..16 {
        hasher.update(black_box(buf));
    }
    let digest = hasher.finalize();
    u64::from_le_bytes(digest[0..8].try_into().unwrap())
}

#[inline(never)]
fn bench_indexmap_hashmap() -> u64 {
    let mut im: IndexMap<String, u64> = IndexMap::with_capacity(40_000);
    let mut hm: HashMap<u64, u64> = HashMap::with_capacity(40_000);
    for i in 0..40_000u64 {
        let k = format!("svc_{:05}", i);
        let v = i.wrapping_mul(2654435761) ^ (i >> 7);
        im.insert(k, v);
        hm.insert(i, v);
    }
    let mut acc = 0u64;
    for i in 0..80_000u64 {
        let idx = (i.wrapping_mul(7919)) % 40_000;
        let k = format!("svc_{:05}", idx);
        if let Some(&v) = im.get(black_box(&k)) {
            acc = acc.wrapping_add(v);
        }
        if let Some(&v2) = hm.get(&idx) {
            acc ^= v2.rotate_left(13);
        }
    }
    acc
}

#[inline(never)]
fn bench_regex_lite(lines: &[String]) -> u64 {
    let re = regex_lite::Regex::new(
        r"(ERROR|WARN|INFO)\s+\[([a-z0-9_-]+)\]\s+latency=([0-9]+\.[0-9]+)ms\s+code=([0-9]{3})",
    )
    .unwrap();
    let mut matched = 0u64;
    let mut byte_sum = 0u64;
    for _ in 0..2 {
        for line in lines {
            if let Some(caps) = re.captures(black_box(line.as_str())) {
                matched += 1;
                byte_sum += caps.get(2).unwrap().as_str().len() as u64;
                byte_sum += caps.get(4).unwrap().as_str().as_bytes()[0] as u64;
            }
        }
    }
    matched * 1000 + byte_sum
}

fn time_median<F: FnMut() -> u64>(mut f: F, runs: usize) -> (f64, u64) {
    let _ = f(); // warmup
    let mut times = Vec::with_capacity(runs);
    let mut last = 0u64;
    for _ in 0..runs {
        let t0 = Instant::now();
        last = black_box(f());
        times.push(t0.elapsed().as_secs_f64() * 1000.0);
    }
    times.sort_by(|a, b| a.partial_cmp(b).unwrap());
    (times[runs / 2], last)
}

fn main() {
    let batches = make_batches(2500);
    let corpus = serde_json::to_string(&batches).unwrap().into_bytes(); // ~1 MB JSON corpus
    let sha_buf: Vec<u8> = (0..1_048_576usize)
        .map(|i| ((i.wrapping_mul(31) ^ (i >> 5)) & 0xff) as u8)
        .collect();
    let levels = ["INFO", "WARN", "ERROR", "DEBUG"];
    let lines: Vec<String> = (0..15_000usize)
        .map(|i| {
            format!(
                "2026-12-29T12:00:{:02}Z {} [worker-{:02}] latency={}.{:02}ms code={}",
                i % 60,
                levels[i % 4],
                i % 32,
                (i * 13) % 500,
                i % 100,
                if i % 11 == 0 { 503 } else { 200 }
            )
        })
        .collect();

    let (t_json, h_json) = time_median(|| bench_serde_json(&batches), 5);
    let (t_zlib, h_zlib) = time_median(|| bench_miniz_deflate(&corpus), 5);
    let (t_sha, h_sha) = time_median(|| bench_sha256(&sha_buf), 5);
    let (t_map, h_map) = time_median(bench_indexmap_hashmap, 5);
    let (t_re, h_re) = time_median(|| bench_regex_lite(&lines), 5);

    println!("BENCH serde_json   ms={t_json:.2} hash={h_json:#018x}");
    println!("BENCH miniz_oxide  ms={t_zlib:.2} hash={h_zlib:#018x}");
    println!("BENCH sha2_256     ms={t_sha:.2} hash={h_sha:#018x}");
    println!("BENCH indexmap_hm  ms={t_map:.2} hash={h_map:#018x}");
    println!("BENCH regex_lite   ms={t_re:.2} hash={h_re:#018x}");
}
