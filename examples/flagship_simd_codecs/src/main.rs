use pulldown_cmark::{html, Options, Parser};
use simd_json::prelude::*;
use std::hint::black_box;
use std::time::Instant;

fn fnv1a(bytes: &[u8]) -> u64 {
    let mut h = 0xcbf29ce484222325u64;
    for &b in bytes {
        h = (h ^ (b as u64)).wrapping_mul(0x100000001b3);
    }
    h
}

fn main() {
    // 1. BLAKE3 AVX2 hashing over 256 MiB (4 x 64 MiB)
    let mut raw = vec![0u8; 64 * 1024 * 1024];
    let mut st = 0x1234_5678_9abc_def0u64;
    for chunk in raw.chunks_exact_mut(8) {
        st = st.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        chunk.copy_from_slice(&st.to_le_bytes());
    }
    let t0 = Instant::now();
    let mut hasher = blake3::Hasher::new();
    for _ in 0..4 {
        hasher.update(black_box(&raw));
    }
    let b3 = hasher.finalize();
    let ms_b3 = t0.elapsed().as_secs_f64() * 1000.0;
    let h_b3 = u64::from_le_bytes(b3.as_bytes()[0..8].try_into().unwrap());

    // 2. lz4_flex block compress + decompress over 64 MiB realistic text
    let sample = b"fn compress_block(src: &[u8], dst: &mut Vec<u8>) -> usize { let mut hash = 0x9e3779b1u32; for (i, &b) in src.iter().enumerate() { hash = hash.rotate_left(5) ^ (b as u32); } dst.len() }\n";
    let mut text64 = Vec::with_capacity(64 * 1024 * 1024);
    let mut idx = 0u32;
    while text64.len() < 64 * 1024 * 1024 {
        text64.extend_from_slice(sample);
        if idx % 17 == 0 {
            text64.extend_from_slice(format!("// block_id={} crc={:08x}\n", idx, idx.wrapping_mul(2654435761)).as_bytes());
        }
        idx += 1;
    }
    text64.truncate(64 * 1024 * 1024);
    let t1 = Instant::now();
    let comp = lz4_flex::block::compress_prepend_size(black_box(&text64));
    let decomp = lz4_flex::block::decompress_size_prepended(black_box(&comp)).unwrap();
    let ms_lz4 = t1.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(decomp.len(), text64.len());
    let h_lz4 = (comp.len() as u64) ^ fnv1a(&decomp[..4096]) ^ fnv1a(&decomp[decomp.len() - 4096..]);

    // 3. pulldown-cmark: parse & render 8 MiB realistic Markdown to HTML
    let md_unit = "# Benchmark Section\n\nThis is **bold**, *italic*, `inline_code`, and a [link](https://example.com/path?a=1&b=2).\n\n| Col A | Col B | Col C |\n|---|---:|---|\n| alpha | 12345 | ok |\n| beta | 67890 | fast |\n\n```rust\nfn main() { println!(\"hello {}\", 42); }\n```\n\n- item one\n- item two\n- item three\n\n";
    let md_doc = md_unit.repeat((8 * 1024 * 1024) / md_unit.len());
    let mut html_out = String::with_capacity(md_doc.len() * 2);
    let t2 = Instant::now();
    let parser = Parser::new_ext(black_box(&md_doc), Options::all());
    html::push_html(&mut html_out, parser);
    let ms_md = t2.elapsed().as_secs_f64() * 1000.0;
    let h_md = fnv1a(html_out.as_bytes());

    // 4. simd-json: AVX2 structural parse of 16 MiB JSON array of objects
    let mut json_buf = String::with_capacity(17 * 1024 * 1024);
    json_buf.push('[');
    let mut k = 0u64;
    while json_buf.len() < 16 * 1024 * 1024 {
        if k > 0 {
            json_buf.push(',');
        }
        json_buf.push_str(&format!(
            r#"{{"id":{},"name":"worker_{}","active":{},"score":{},"tags":["avx2","ftlc","rust"]}}"#,
            k,
            k % 1000,
            if k % 2 == 0 { "true" } else { "false" },
            (k * 37) % 10000
        ));
        k += 1;
    }
    json_buf.push(']');
    let mut json_bytes = json_buf.into_bytes();
    let t3 = Instant::now();
    let val = simd_json::to_borrowed_value(black_box(&mut json_bytes)).expect("simd_json parse");
    let mut sum = 0u64;
    if let Some(arr) = val.as_array() {
        for item in arr {
            if let Some(s) = item.get("score").and_then(|v| v.as_u64()) {
                sum = sum.wrapping_add(s);
            }
        }
    }
    let ms_sjson = t3.elapsed().as_secs_f64() * 1000.0;

    println!(
        "SIMD_CODECS_OK b3={:#x}:{:.2}ms lz4={:#x}:{:.2}ms cmark={:#x}:{:.2}ms sjson={:#x}:{:.2}ms",
        h_b3, ms_b3, h_lz4, ms_lz4, h_md, ms_md, sum, ms_sjson
    );
}
