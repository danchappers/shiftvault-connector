//! End-to-end check of setup, login, pairing and sync against a running connector.
//! Usage: cargo run -p shiftvault-connector --example e2e -- http://127.0.0.1:8787
use printer_core::pairing::*;
use serde_json::json;

#[tokio::main]
async fn main() {
    let base = std::env::args().nth(1).unwrap_or("http://127.0.0.1:8787".into());
    let c = reqwest::Client::builder().cookie_store(true).build().unwrap();
    let s: serde_json::Value = c.get(format!("{base}/api/session")).send().await.unwrap().json().await.unwrap();
    println!("session: {s}");
    assert_eq!(s["setup"], true);

    let r = c.post(format!("{base}/api/setup")).json(&json!({"username":"tester","password":"short"})).send().await.unwrap();
    println!("weak password -> {}", r.status());
    assert_eq!(r.status(), 400);
    let r = c.post(format!("{base}/api/setup")).json(&json!({"username":"tester","password":"longenough1"})).send().await.unwrap();
    println!("setup -> {}", r.status());
    assert!(r.status().is_success());

    // via tunnel headers: must be refused
    let r = c.post(format!("{base}/api/pair/start")).header("cf-connecting-ip", "1.2.3.4").send().await.unwrap();
    println!("pair/start via tunnel header -> {} (expect 403)", r.status());
    assert_eq!(r.status(), 403);

    let r: serde_json::Value = c.post(format!("{base}/api/pair/start")).send().await.unwrap().json().await.unwrap();
    let code = normalise_code(r["code"].as_str().unwrap());
    println!("pair code issued: {}", r["code"]);

    let payload = serde_json::to_vec(&SyncPayload { printers: vec![
        SyncPrinter { id: "abc-1".into(), name: "Test A1".into(), kind: "bambu_a1".into(), host: "192.0.2.10".into(), serial: "01P00A000000000".into(), secret: "12345678".into() },
        SyncPrinter { id: "abc-2".into(), name: "Bad".into(), kind: "nonsense".into(), host: "x".into(), serial: "".into(), secret: "".into() },
    ]}).unwrap();

    // wrong code first
    let bad = seal(&kdf("WRONGWRO"), &payload).unwrap();
    let r = c.post(format!("{base}/api/pair")).json(&bad).send().await.unwrap();
    println!("wrong code -> {} (expect 403)", r.status());
    assert_eq!(r.status(), 403);

    let env = seal(&kdf(&code), &payload).unwrap();
    let r: serde_json::Value = c.post(format!("{base}/api/pair")).json(&env).send().await.unwrap().json().await.unwrap();
    println!("pair ok, printers accepted: {} (expect 1)", r["count"]);
    assert_eq!(r["count"], 1);
    let reply_env: Envelope = serde_json::from_value(r).unwrap();
    let reply: PairReply = serde_json::from_slice(&open(&kdf(&code), &reply_env).unwrap()).unwrap();

    // code is one-use
    let r = c.post(format!("{base}/api/pair")).json(&env).send().await.unwrap();
    println!("code reuse -> {} (expect 403)", r.status());
    assert_eq!(r.status(), 403);

    // sync with token
    let payload2 = serde_json::to_vec(&SyncPayload { printers: vec![
        SyncPrinter { id: "abc-1".into(), name: "Renamed".into(), kind: "snapmaker_u1".into(), host: "192.0.2.11".into(), serial: "".into(), secret: "".into() },
    ]}).unwrap();
    let env2 = seal(&kdf(&reply.sync_token), &payload2).unwrap();
    let r = c.post(format!("{base}/api/sync")).header("X-Sync-Id", token_id(&reply.sync_token)).json(&env2).send().await.unwrap();
    println!("sync -> {}", r.status());
    assert!(r.status().is_success());
    let r = c.post(format!("{base}/api/sync")).header("X-Sync-Id", "nope").json(&env2).send().await.unwrap();
    println!("sync wrong id -> {} (expect 403)", r.status());
    assert_eq!(r.status(), 403);

    let st: serde_json::Value = c.get(format!("{base}/api/state")).send().await.unwrap().json().await.unwrap();
    println!("state: {st}");
    assert_eq!(st["printers"][0]["name"], "Renamed");
    assert!(!st.to_string().contains("12345678"), "secret leaked to dashboard");

    // logout + login
    c.post(format!("{base}/api/logout")).send().await.unwrap();
    let r = c.get(format!("{base}/api/state")).send().await.unwrap();
    println!("state after logout -> {} (expect 401)", r.status());
    assert_eq!(r.status(), 401);
    let r = c.post(format!("{base}/api/login")).json(&json!({"username":"tester","password":"wrongwrong"})).send().await.unwrap();
    println!("bad login -> {}", r.status());
    assert_eq!(r.status(), 401);
    let r = c.post(format!("{base}/api/login")).json(&json!({"username":"Tester","password":"longenough1"})).send().await.unwrap();
    println!("login -> {}", r.status());
    assert!(r.status().is_success());
    println!("ALL OK");
}
