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
    let orch2 = orch.clone();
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

    // File routes (ADR-011): path checks come first, then the env lookup.
    assert_eq!(http(addr, "GET", "/envs/deadbeef/files?path=/etc/hostname", None).0, 404);
    assert_eq!(http(addr, "PUT", "/envs/deadbeef/files?path=/root/x", Some("hello")).0, 404);
    assert_eq!(http(addr, "GET", "/envs/deadbeef/files?path=etc/hostname", None).0, 400);
    assert_eq!(http(addr, "PUT", "/envs/deadbeef/files?path=relative", Some("x")).0, 400);
    assert_eq!(http(addr, "PUT", "/envs/deadbeef/files?path=/root/x&mode=999", Some("x")).0, 400);
    assert_eq!(http(addr, "PUT", "/envs/deadbeef/files?path=/root/x&mode=17777", Some("x")).0, 400);
    let st = http(addr, "GET", "/envs/deadbeef/files", None).0; // no path
    assert!((400..500).contains(&st), "{st}");
    let big = "a".repeat(forkvm_orch::state::MAX_FILE_BYTES + 1);
    let (st, body) = http(addr, "PUT", "/envs/deadbeef/files?path=/root/x", Some(&big));
    assert_eq!(st, 413, "{body}");

    // Prewarm of an image that does not exist fails (startup would abort).
    let err = rt.block_on(orch2.prewarm(&["nope".to_string()])).unwrap_err();
    assert_eq!(err.status.as_u16(), 404, "{}", err.message);

    let _ = std::fs::remove_dir_all(&data);
}

/// M6 task 5: a node the startup recovery cannot vouch for is reported in
/// `/stats` (`quarantined_nodes`) and left on disk; an uncommitted node dir
/// is deleted.
#[test]
fn quarantined_nodes_are_reported_in_stats() {
    let data: PathBuf = std::env::temp_dir().join(format!("forkvm-orch-quarantine-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&data);
    std::fs::create_dir_all(data.join("nodes/nbroken")).unwrap();
    std::fs::write(data.join("nodes/nbroken/node.json"), b"{not json").unwrap();
    std::fs::create_dir_all(data.join("nodes/nhalf")).unwrap();
    std::fs::write(data.join("nodes/nhalf/vmstate"), b"x").unwrap();
    let ctx = Ctx::new(data.clone(), PathBuf::from("/nonexistent/firecracker"));
    let orch = Orch::start(ctx, OrchConfig::default()).expect("start");

    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
    let listener = rt.block_on(tokio::net::TcpListener::bind("127.0.0.1:0")).unwrap();
    let addr = listener.local_addr().unwrap();
    rt.spawn(async move { axum::serve(listener, router(orch)).await });

    let (st, stats) = http(addr, "GET", "/stats", None);
    assert_eq!(st, 200);
    assert_eq!(stats["quarantined_nodes"].as_u64(), Some(1), "{stats}");
    assert_eq!(stats["quarantined"][0]["id"].as_str(), Some("nbroken"));
    assert_eq!(stats["nodes"].as_u64(), Some(0));
    assert!(data.join("nodes/nbroken/node.json").exists(), "a quarantined node must not be deleted");
    assert!(!data.join("nodes/nhalf").exists(), "an uncommitted node dir must be deleted");
    drop(rt);
    let _ = std::fs::remove_dir_all(&data);
}

/// ADR-010: one owner per data dir (a second orchestrator or
/// `discard-quarantined` is refused while one runs), and
/// `discard-quarantined` deletes exactly the quarantined nodes, after which
/// a start serves the rest with nothing quarantined.
#[test]
fn data_dir_lock_and_discard_quarantined() {
    let data: PathBuf = std::env::temp_dir().join(format!("forkvm-orch-discard-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&data);
    std::fs::create_dir_all(data.join("nodes/nbroken")).unwrap();
    std::fs::write(data.join("nodes/nbroken/node.json"), b"{not json").unwrap();
    let ctx = || Ctx::new(data.clone(), PathBuf::from("/nonexistent/firecracker"));

    let orch = Orch::start(ctx(), OrchConfig::default()).expect("first start");
    let second = Orch::start(ctx(), OrchConfig::default());
    assert!(second.is_err(), "a second orchestrator on the same data dir must be refused");
    assert!(forkvm_orch::state::discard_quarantined(&ctx()).is_err(), "discard must be refused while one runs");
    drop(orch);

    let gone = forkvm_orch::state::discard_quarantined(&ctx()).expect("discard");
    assert_eq!(gone.iter().map(|q| q.id.as_str()).collect::<Vec<_>>(), ["nbroken"]);
    assert!(!data.join("nodes/nbroken").exists());
    let orch = Orch::start(ctx(), OrchConfig::default()).expect("start after discard");
    assert_eq!(orch.stats()["quarantined_nodes"].as_u64(), Some(0));
    drop(orch);
    let _ = std::fs::remove_dir_all(&data);
}
