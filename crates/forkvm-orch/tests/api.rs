//! Orchestrator API behaviour that needs no VM: startup on an empty data
//! dir, error statuses, `/stats` and `/tree` shapes, served over real HTTP.

use forkvm_orch::{router, Orch, OrchConfig};
use forkvm_vmm::Ctx;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;

fn http(addr: SocketAddr, method: &str, path: &str, body: Option<&str>) -> (u16, serde_json::Value) {
    let mut s = TcpStream::connect(addr).unwrap();
    let body = body.unwrap_or("");
    let mut req = format!("{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n");
    if !body.is_empty() {
        req.push_str(&format!("Content-Type: application/json\r\nContent-Length: {}\r\n", body.len()));
    }
    req.push_str("\r\n");
    s.write_all(req.as_bytes()).unwrap();
    s.write_all(body.as_bytes()).unwrap();
    let mut raw = String::new();
    s.read_to_string(&mut raw).unwrap();
    let status: u16 = raw.split_whitespace().nth(1).unwrap().parse().unwrap();
    let payload = raw.split_once("\r\n\r\n").map(|(_, b)| b).unwrap_or("");
    (status, serde_json::from_str(payload).unwrap_or(serde_json::Value::Null))
}

#[test]
fn error_statuses_and_empty_state_over_http() {
    let data: PathBuf = std::env::temp_dir().join(format!("forkvm-orch-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&data);
    std::fs::create_dir_all(&data).unwrap();
    let ctx = Ctx::new(data.clone(), PathBuf::from("/nonexistent/firecracker"));
    let orch = Orch::start(ctx, OrchConfig::default()).expect("start on an empty data dir");

    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
    let listener = rt.block_on(tokio::net::TcpListener::bind("127.0.0.1:0")).unwrap();
    let addr = listener.local_addr().unwrap();
    rt.spawn(async move { axum::serve(listener, router(orch)).await });

    let (st, stats) = http(addr, "GET", "/stats", None);
    assert_eq!(st, 200);
    assert_eq!(
        (stats["live_envs"].as_u64(), stats["nodes"].as_u64(), stats["layers"].as_u64()),
        (Some(0), Some(0), Some(0))
    );
    assert_eq!(stats["max_live_envs"].as_u64(), Some(16));
    let (st, tree) = http(addr, "GET", "/tree", None);
    assert_eq!(st, 200);
    assert!(tree["nodes"].as_array().unwrap().is_empty() && tree["envs"].as_array().unwrap().is_empty());

    // Unknown image, and image names that are not plain path components.
    let (st, body) = http(addr, "POST", "/envs", Some(r#"{"image":"nope"}"#));
    assert_eq!(st, 404, "{body}");
    assert!(body["error"].as_str().unwrap().contains("nope"));
    for bad in [r#"{"image":"../etc"}"#, r#"{"image":"a/b"}"#, r#"{"image":""}"#, r#"{"image":".hidden"}"#] {
        assert_eq!(http(addr, "POST", "/envs", Some(bad)).0, 400, "{bad}");
    }

    // Unknown ids.
    assert_eq!(http(addr, "POST", "/envs/deadbeef/exec", Some(r#"{"argv":["true"]}"#)).0, 404);
    assert_eq!(http(addr, "POST", "/envs/deadbeef/fork", Some(r#"{"n":2}"#)).0, 404);
    assert_eq!(http(addr, "POST", "/envs/deadbeef/checkpoint", None).0, 404);
    assert_eq!(http(addr, "POST", "/nodes/deadbeef/spawn", Some(r#"{"n":1}"#)).0, 404);
    assert_eq!(http(addr, "DELETE", "/envs/deadbeef", None).0, 404);
    assert_eq!(http(addr, "DELETE", "/nodes/deadbeef", None).0, 404);
    // Malformed bodies are client errors, not 500s.
    let st = http(addr, "POST", "/envs/deadbeef/fork", Some(r#"{"n":"two"}"#)).0;
    assert!((400..500).contains(&st), "{st}");
    assert_eq!(http(addr, "GET", "/nothing", None).0, 404);

    let _ = std::fs::remove_dir_all(&data);
}
