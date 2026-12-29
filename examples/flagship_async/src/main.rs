use axum::{routing::{get, post}, Json, Router};
use serde::{Deserialize, Serialize};
use std::time::Instant;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;

#[derive(Deserialize)]
struct ComputeReq {
    id: u64,
    items: Vec<u64>,
}

#[derive(Serialize)]
struct ComputeResp {
    id: u64,
    sum: u64,
    hash: u64,
}

async fn plaintext() -> &'static str {
    "hello_ftlc_tokio_axum"
}

async fn compute(Json(req): Json<ComputeReq>) -> Json<ComputeResp> {
    let mut sum = 0u64;
    let mut h = 0xcbf29ce484222325u64 ^ req.id;
    for x in req.items {
        sum = sum.wrapping_add(x);
        h = (h ^ x).wrapping_mul(0x100000001b3);
    }
    Json(ComputeResp { id: req.id, sum, hash: h })
}

async fn read_http_response(stream: &mut TcpStream, buf: &mut Vec<u8>) -> Vec<u8> {
    buf.clear();
    let mut tmp = [0u8; 2048];
    let header_end;
    loop {
        let n = stream.read(&mut tmp).await.expect("read");
        assert!(n > 0, "unexpected EOF");
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            header_end = pos + 4;
            break;
        }
    }
    let hdr = std::str::from_utf8(&buf[..header_end]).unwrap();
    let cl: usize = hdr
        .lines()
        .find_map(|l| {
            let (k, v) = l.split_once(':')?;
            if k.eq_ignore_ascii_case("content-length") {
                v.trim().parse().ok()
            } else {
                None
            }
        })
        .expect("content-length");
    while buf.len() < header_end + cl {
        let n = stream.read(&mut tmp).await.expect("read body");
        assert!(n > 0);
        buf.extend_from_slice(&tmp[..n]);
    }
    buf[header_end..header_end + cl].to_vec()
}

fn fnv1a(bytes: &[u8]) -> u64 {
    let mut h = 0xcbf29ce484222325u64;
    for &b in bytes {
        h = (h ^ (b as u64)).wrapping_mul(0x100000001b3);
    }
    h
}

#[tokio::main(flavor = "multi_thread", worker_threads = 4)]
async fn main() {
    let app = Router::new()
        .route("/plaintext", get(plaintext))
        .route("/compute", post(compute));

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    // 1. HTTP/1.1 keep-alive plaintext: 16 tasks x 1,250 reqs = 20,000 reqs
    let t0 = Instant::now();
    let mut handles = Vec::new();
    for tid in 0..16u64 {
        handles.push(tokio::spawn(async move {
            let mut s = TcpStream::connect(addr).await.unwrap();
            let _ = s.set_nodelay(true);
            let req = b"GET /plaintext HTTP/1.1\r\nHost: localhost\r\nConnection: keep-alive\r\n\r\n";
            let mut buf = Vec::with_capacity(512);
            let mut acc = 0u64;
            for i in 0..1250u64 {
                s.write_all(req).await.unwrap();
                let body = read_http_response(&mut s, &mut buf).await;
                acc = acc.wrapping_add(fnv1a(&body) ^ (tid * 10000 + i));
            }
            acc
        }));
    }
    let mut h_plain = 0u64;
    for h in handles {
        h_plain = h_plain.wrapping_add(h.await.unwrap());
    }
    let ms_plain = t0.elapsed().as_secs_f64() * 1000.0;

    // 2. HTTP/1.1 keep-alive JSON POST: 16 tasks x 625 reqs = 10,000 reqs
    let t1 = Instant::now();
    let mut handles = Vec::new();
    for tid in 0..16u64 {
        handles.push(tokio::spawn(async move {
            let mut s = TcpStream::connect(addr).await.unwrap();
            let _ = s.set_nodelay(true);
            let mut buf = Vec::with_capacity(512);
            let mut acc = 0u64;
            for i in 0..625u64 {
                let id = tid * 1000 + i;
                let payload = format!(r#"{{"id":{},"items":[{},{},{},{},{},{}]}}"#, id, id + 1, id + 2, id * 3, id * 5, id + 7, id + 11);
                let req = format!(
                    "POST /compute HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n{}",
                    payload.len(),
                    payload
                );
                s.write_all(req.as_bytes()).await.unwrap();
                let body = read_http_response(&mut s, &mut buf).await;
                acc = acc.wrapping_add(fnv1a(&body));
            }
            acc
        }));
    }
    let mut h_json = 0u64;
    for h in handles {
        h_json = h_json.wrapping_add(h.await.unwrap());
    }
    let ms_json = t1.elapsed().as_secs_f64() * 1000.0;

    // 3. Tokio work-stealing task spawn + mpsc fan-in (50,000 tasks)
    let t2 = Instant::now();
    let (tx, mut rx) = mpsc::channel::<u64>(1024);
    for i in 0..50_000u64 {
        let txc = tx.clone();
        tokio::spawn(async move {
            let v = i.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407) >> 17;
            let _ = txc.send(v).await;
        });
    }
    drop(tx);
    let mut h_sched = 0u64;
    while let Some(v) = rx.recv().await {
        h_sched = h_sched.wrapping_add(v);
    }
    let ms_sched = t2.elapsed().as_secs_f64() * 1000.0;

    server.abort();
    println!(
        "ASYNC_OK plain={:#x}:{:.2}ms json={:#x}:{:.2}ms sched={:#x}:{:.2}ms",
        h_plain, ms_plain, h_json, ms_json, h_sched, ms_sched
    );
}
