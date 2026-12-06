//! ShiftVault printer core: read-only protocols for Bambu, Snapmaker U1, Anycubic and FlashForge.
//!
//! Shared by the ShiftVault Desktop app and the ShiftVault Connector (Raspberry Pi / Unraid / Windows).
//! READ-ONLY by design: MQTT subscribe + one `pushall` request, camera stills, Moonraker GETs.
//! Nothing here sends print/pause/temperature commands. Secrets are passed in by the caller;
//! this crate never stores them.

use base64::Engine;
use rumqttc::{AsyncClient, ConnectReturnCode, Event, MqttOptions, Packet, QoS, TlsConfiguration, Transport};
use std::sync::Arc;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};
use tokio::{io::{AsyncReadExt, AsyncWriteExt}, net::TcpStream, time::timeout};

pub mod pairing;

const PUSHALL: &str = r#"{"pushing":{"sequence_id":"1","command":"pushall","version":1,"push_target":1}}"#;
pub const KINDS: [&str; 6] = ["bambu_x1", "bambu_a1", "bambu_p1", "snapmaker_u1", "anycubic", "flashforge"];

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Printer {
    #[serde(default)]
    pub id: String,
    pub name: String,
    pub kind: String,
    pub host: String,
    #[serde(default)]
    pub serial: String,
}

#[derive(Serialize, Default, Clone)]
#[serde(rename_all = "camelCase")]
pub struct PrinterStatus {
    pub ok: bool,
    pub message: String,
    pub state: String,
    pub job: String,
    pub progress: Option<i64>,
    pub remaining_min: Option<i64>,
    pub nozzle: Option<f64>,
    pub bed: Option<f64>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TestStep {
    pub name: String,
    pub ok: bool,
    pub detail: String,
    pub ms: u128,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Discovered {
    pub ip: String,
    pub serial: String,
    pub name: String,
    pub model: String,
    pub suggested_kind: String,
}

/// Host must be a bare hostname/IP (optionally with :port). No schemes or paths.
pub fn valid_host(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= 253
        && host.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':' | '_'))
}

pub fn split_host(host: &str, default_port: u16) -> (String, u16) {
    if let Some((h, p)) = host.rsplit_once(':') {
        if let Ok(port) = p.parse::<u16>() {
            if !h.contains(':') {
                return (h.to_string(), port);
            }
        }
    }
    (host.to_string(), default_port)
}

// ---------------------------------------------------------------- TLS helper

fn tls_connector() -> Result<native_tls::TlsConnector, String> {
    // Printers use self-signed certificates. Verification is disabled ONLY for
    // sockets this module opens to the user-configured printer host.
    native_tls::TlsConnector::builder()
        .danger_accept_invalid_certs(true)
        .danger_accept_invalid_hostnames(true)
        .build()
        .map_err(|e| e.to_string())
}

async fn tcp_probe(host: &str, port: u16) -> Result<(), String> {
    match timeout(Duration::from_secs(4), TcpStream::connect((host, port))).await {
        Ok(Ok(_)) => Ok(()),
        Ok(Err(e)) => Err(e.to_string()),
        Err(_) => Err("timed out (printer unreachable from this network?)".into()),
    }
}

// ---------------------------------------------------------------- Bambu status (MQTT)

fn merge_print(st: &mut PrinterStatus, print: &Value) {
    if let Some(s) = print.get("gcode_state").and_then(Value::as_str) {
        st.state = s.to_string();
    }
    if let Some(s) = print.get("subtask_name").and_then(Value::as_str).filter(|s| !s.is_empty()) {
        st.job = s.to_string();
    } else if st.job.is_empty() {
        if let Some(s) = print.get("gcode_file").and_then(Value::as_str) {
            st.job = s.to_string();
        }
    }
    if let Some(n) = print.get("mc_percent").and_then(Value::as_i64) {
        st.progress = Some(n);
    }
    if let Some(n) = print.get("mc_remaining_time").and_then(Value::as_i64) {
        st.remaining_min = Some(n);
    }
    if let Some(n) = print.get("nozzle_temper").and_then(Value::as_f64) {
        st.nozzle = Some(n);
    }
    if let Some(n) = print.get("bed_temper").and_then(Value::as_f64) {
        st.bed = Some(n);
    }
}

async fn bambu_status(host: &str, serial: &str, code: &str) -> Result<PrinterStatus, String> {
    if serial.is_empty() || code.is_empty() {
        return Err("Serial number and access code are required".into());
    }
    let (h, port) = split_host(host, 8883);
    let client_id = format!("svfeed-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
    let mut opts = MqttOptions::new(client_id, h, port);
    opts.set_credentials("bblp", code);
    opts.set_keep_alive(Duration::from_secs(20));
    opts.set_max_packet_size(2_000_000, 8_192);
    opts.set_transport(Transport::tls_with_config(TlsConfiguration::Rustls(Arc::new(mqtt_tls_config()))));

    let report = format!("device/{serial}/report");
    let request = format!("device/{serial}/request");
    let (client, mut events) = AsyncClient::new(opts, 10);
    let mut st = PrinterStatus::default();

    let run = async {
        loop {
            match events.poll().await {
                Ok(Event::Incoming(Packet::ConnAck(ack))) => {
                    if ack.code != ConnectReturnCode::Success {
                        return Err(format!("MQTT refused ({:?}) - check serial number and access code", ack.code));
                    }
                    client.subscribe(report.clone(), QoS::AtMostOnce).await.map_err(|e| e.to_string())?;
                    // Read-only request: asks the printer to send its full status once.
                    client.publish(request.clone(), QoS::AtMostOnce, false, PUSHALL).await.map_err(|e| e.to_string())?;
                }
                Ok(Event::Incoming(Packet::Publish(p))) => {
                    if let Ok(v) = serde_json::from_slice::<Value>(&p.payload) {
                        if let Some(print) = v.get("print") {
                            merge_print(&mut st, print);
                            if !st.state.is_empty() {
                                return Ok(());
                            }
                        }
                    }
                }
                Ok(_) => {}
                Err(e) => return Err(format!("MQTT connection error: {e}")),
            }
        }
    };
    let result = timeout(Duration::from_secs(12), run).await;
    let _ = client.disconnect().await;
    match result {
        Ok(Ok(())) => {
            st.ok = true;
            st.message = "ok".into();
            Ok(st)
        }
        Ok(Err(e)) => Err(e),
        Err(_) => Err("No status report received within 12s (connected but silent?)".into()),
    }
}

/// rustls config that accepts the printer's self-signed certificate (MQTT only).
fn mqtt_tls_config() -> rumqttc::tokio_rustls::rustls::ClientConfig {
    use rumqttc::tokio_rustls::rustls::{
        self,
        client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
        pki_types::{CertificateDer, ServerName, UnixTime},
        DigitallySignedStruct, SignatureScheme,
    };
    #[derive(Debug)]
    struct AcceptPrinterCert;
    impl ServerCertVerifier for AcceptPrinterCert {
        fn verify_server_cert(&self, _e: &CertificateDer<'_>, _i: &[CertificateDer<'_>], _s: &ServerName<'_>, _o: &[u8], _n: UnixTime) -> Result<ServerCertVerified, rustls::Error> {
            Ok(ServerCertVerified::assertion())
        }
        fn verify_tls12_signature(&self, _m: &[u8], _c: &CertificateDer<'_>, _d: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
            Ok(HandshakeSignatureValid::assertion())
        }
        fn verify_tls13_signature(&self, _m: &[u8], _c: &CertificateDer<'_>, _d: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
            Ok(HandshakeSignatureValid::assertion())
        }
        fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
            vec![
                SignatureScheme::RSA_PKCS1_SHA256, SignatureScheme::ECDSA_NISTP256_SHA256, SignatureScheme::RSA_PSS_SHA256,
                SignatureScheme::ED25519, SignatureScheme::RSA_PKCS1_SHA384, SignatureScheme::ECDSA_NISTP384_SHA384,
                SignatureScheme::RSA_PSS_SHA384, SignatureScheme::RSA_PKCS1_SHA512, SignatureScheme::RSA_PSS_SHA512,
            ]
        }
    }
    rustls::ClientConfig::builder()
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(AcceptPrinterCert))
        .with_no_client_auth()
}

// ---------------------------------------------------------------- Snapmaker U1 (Moonraker)

fn moonraker_base(host: &str) -> String {
    let (h, port) = split_host(host, 7125);
    format!("http://{h}:{port}")
}

fn http() -> Result<reqwest::Client, String> {
    reqwest::Client::builder().timeout(Duration::from_secs(8)).build().map_err(|e| e.to_string())
}

async fn u1_status(host: &str, api_key: &str) -> Result<PrinterStatus, String> {
    let url = format!(
        "{}/printer/objects/query?print_stats&display_status&extruder&heater_bed",
        moonraker_base(host)
    );
    let mut req = http()?.get(url);
    if !api_key.is_empty() {
        req = req.header("X-Api-Key", api_key);
    }
    let resp = req.send().await.map_err(|e| format!("Moonraker request failed: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("Moonraker returned HTTP {}", resp.status()));
    }
    let v: Value = resp.json().await.map_err(|e| e.to_string())?;
    let s = &v["result"]["status"];
    let mut st = PrinterStatus { ok: true, message: "ok".into(), ..Default::default() };
    st.state = s["print_stats"]["state"].as_str().unwrap_or("").to_string();
    st.job = s["print_stats"]["filename"].as_str().unwrap_or("").to_string();
    st.progress = s["display_status"]["progress"].as_f64().map(|p| (p * 100.0).round() as i64);
    st.nozzle = s["extruder"]["temperature"].as_f64();
    st.bed = s["heater_bed"]["temperature"].as_f64();
    Ok(st)
}

static U1_WAKE: OnceLock<Mutex<HashMap<String, Instant>>> = OnceLock::new();

async fn u1_wake(host: &str, key: &str) {
    let claim = {
        let mut map = U1_WAKE.get_or_init(|| Mutex::new(HashMap::new())).lock().unwrap();
        let ok = map.get(key).map(|t| t.elapsed() >= Duration::from_secs(10)).unwrap_or(true);
        if ok {
            map.insert(key.to_string(), Instant::now());
        }
        ok
    };
    if !claim {
        return;
    }
    use futures_util::{SinkExt, StreamExt};
    let (h, port) = split_host(host, 7125);
    let url = format!("ws://{h}:{port}/websocket");
    let work = async {
        let (mut ws, _) = tokio_tungstenite::connect_async(url).await.ok()?;
        let msg = r#"{"jsonrpc":"2.0","method":"camera.start_monitor","params":{"domain":"lan","interval":0},"id":1}"#;
        ws.send(tokio_tungstenite::tungstenite::Message::Text(msg.into())).await.ok()?;
        while let Some(Ok(m)) = ws.next().await {
            if let Ok(text) = m.into_text() {
                if let Ok(v) = serde_json::from_str::<Value>(&text) {
                    if v.get("id").and_then(Value::as_i64) == Some(1) {
                        break;
                    }
                }
            }
        }
        Some(())
    };
    let _ = timeout(Duration::from_secs(6), work).await;
}

async fn u1_camera(host: &str, api_key: &str, key: &str) -> Result<Vec<u8>, String> {
    u1_wake(host, key).await;
    let url = format!("{}/server/files/camera/monitor.jpg", moonraker_base(host));
    let mut req = http()?.get(url);
    if !api_key.is_empty() {
        req = req.header("X-Api-Key", api_key);
    }
    let resp = req.send().await.map_err(|e| format!("Camera request failed: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("monitor.jpg returned HTTP {}", resp.status()));
    }
    let bytes = resp.bytes().await.map_err(|e| e.to_string())?.to_vec();
    check_jpeg(bytes)
}

// ---------------------------------------------------------------- Anycubic Kobra (LAN Mode only, status only)

fn md5_hex(text: &str) -> String {
    use md5::{Digest, Md5};
    let mut h = Md5::new();
    h.update(text.as_bytes());
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// sign = md5(md5(token[:16]) + ts + nonce)
fn anycubic_sign(token: &str, ts: u128, nonce: &str) -> String {
    let first = md5_hex(&token.chars().take(16).collect::<String>());
    md5_hex(&format!("{first}{ts}{nonce}"))
}

/// AES-128-CBC, key = token[16:32], IV = local_token padded/truncated to 16, PKCS7.
fn anycubic_decrypt(info_b64: &str, token: &str, local_token: &str) -> Result<Value, String> {
    use aes::cipher::{block_padding::Pkcs7, BlockDecryptMut, KeyIvInit};
    let key = token.as_bytes().get(16..32).ok_or("Anycubic token too short")?;
    let mut iv = [0u8; 16];
    let lt = local_token.as_bytes();
    let n = lt.len().min(16);
    iv[..n].copy_from_slice(&lt[..n]);
    let ct = base64::engine::general_purpose::STANDARD.decode(info_b64).map_err(|e| e.to_string())?;
    let pt = cbc::Decryptor::<aes::Aes128>::new_from_slices(key, &iv)
        .map_err(|e| e.to_string())?
        .decrypt_padded_vec_mut::<Pkcs7>(&ct)
        .map_err(|_| "Could not decrypt Anycubic credentials".to_string())?;
    serde_json::from_slice(&pt).map_err(|e| e.to_string())
}

fn anycubic_state(project: &Value, printer_state: &str) -> String {
    let pause = project.get("pause").and_then(Value::as_i64);
    let st = project.get("state").and_then(Value::as_str).unwrap_or("").to_ascii_lowercase();
    match st.as_str() {
        "printing" | "print" => match pause {
            Some(1) | Some(2) => "PAUSE".into(),
            Some(4) => "CANCELLED".into(),
            _ => "RUNNING".into(),
        },
        "pausing" | "paused" => "PAUSE".into(),
        "stop" | "stopping" | "stopped" | "cancel" | "cancelled" | "canceled" => "CANCELLED".into(),
        "idle" | "standby" | "ready" | "free" | "" => {
            if matches!(printer_state.to_ascii_lowercase().as_str(), "free" | "idle" | "ready" | "standby" | "") {
                "IDLE".into()
            } else {
                "BUSY".into()
            }
        }
        other => other.to_ascii_uppercase(),
    }
}

fn anycubic_merge(info: &Value) -> PrinterStatus {
    let project = info.get("project").cloned().unwrap_or(Value::Null);
    let temp = info.get("temp").cloned().unwrap_or(Value::Null);
    let printer_state = info.get("state").and_then(Value::as_str).unwrap_or("");
    let num = |v: &Value| v.as_f64().or_else(|| v.as_str().and_then(|s| s.parse().ok()));
    PrinterStatus {
        ok: true,
        message: "ok".into(),
        state: anycubic_state(&project, printer_state),
        job: project.get("filename").and_then(Value::as_str).unwrap_or("").to_string(),
        progress: num(&project["progress"]).map(|p| p.round() as i64),
        remaining_min: num(&project["remain_time"]).map(|p| p.round() as i64),
        nozzle: num(&temp["curr_nozzle_temp"]),
        bed: num(&temp["curr_hotbed_temp"]),
    }
}

struct AcLink { h: String, bhost: String, bport: u16, username: String, password: String, model_id: String, device_id: String }

/// Steps 1-2 of the Anycubic LAN handshake: /info, then the signed request that returns the local MQTT credentials.
async fn anycubic_link(host: &str) -> Result<AcLink, String> {
    let (h, _) = split_host(host, 18910);
    let client = http()?;

    // 1. Unauthenticated info endpoint on the printer (LAN Mode only).
    let info: Value = client
        .get(format!("http://{h}:18910/info"))
        .send()
        .await
        .map_err(|e| format!("Cannot reach printer on port 18910 ({e}). Check the IP and that LAN Mode is on."))?
        .json()
        .await
        .map_err(|e| format!("Unexpected reply from printer: {e}"))?;
    let ctrl_type = info["ctrlType"].as_str().unwrap_or("").to_ascii_lowercase();
    if ctrl_type == "cloud" {
        return Err("Printer is in CLOUD mode. Anycubic only allows local access in LAN Mode - enable LAN Mode on the printer.".into());
    }
    let token = info["token"].as_str().ok_or("Printer did not return a token (LAN Mode required)")?;
    let ctrl_url = info["ctrlInfoUrl"].as_str().ok_or("Printer did not return ctrlInfoUrl")?;
    let model_id = match &info["modelId"] {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        _ => return Err("Printer did not return modelId".into()),
    };

    // 2. Signed request for the local MQTT credentials.
    let ts = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
    let nonce: String = uuid::Uuid::new_v4().simple().to_string().chars().take(6).collect();
    let did = uuid::Uuid::new_v4().simple().to_string().to_ascii_uppercase();
    let sign = anycubic_sign(token, ts, &nonce);
    let ctrl: Value = client
        .post(format!("{ctrl_url}?ts={ts}&nonce={nonce}&sign={sign}&did={did}"))
        .header("Content-Type", "application/json")
        .send()
        .await
        .map_err(|e| format!("Credential request failed: {e}"))?
        .json()
        .await
        .map_err(|e| e.to_string())?;
    if ctrl["code"].as_i64().unwrap_or(0) != 200 {
        return Err(format!("Printer refused the credential request: {}", ctrl["message"].as_str().or(ctrl["msg"].as_str()).unwrap_or("unknown")));
    }
    let enc = ctrl["data"]["info"].as_str().ok_or("Credential reply missing data.info")?;
    let local_token = ctrl["data"]["token"].as_str().ok_or("Credential reply missing data.token")?;
    let creds = anycubic_decrypt(enc, token, local_token)?;
    let broker = creds["broker"].as_str().ok_or("Credentials missing broker")?;
    let rest = broker.split("://").nth(1).unwrap_or(broker);
    let (bhost, bport) = match rest.split('/').next().unwrap_or(rest).rsplit_once(':') {
        Some((bh, bp)) => (bh.to_string(), bp.parse::<u16>().unwrap_or(9883)),
        None => (rest.to_string(), 9883),
    };
    let bhost = if bhost.is_empty() { h.clone() } else { bhost };
    let device_id = creds["deviceId"].as_str().unwrap_or("").to_string();
    let username = creds["username"].as_str().unwrap_or("").to_string();
    let password = creds["password"].as_str().unwrap_or("").to_string();
    Ok(AcLink { h, bhost, bport, username, password, model_id, device_id })
}

async fn anycubic_status(host: &str) -> Result<PrinterStatus, String> {
    let AcLink { bhost, bport, username, password, model_id, device_id, .. } = anycubic_link(host).await?;

    // 3. Read-only MQTT: subscribe to reports, publish the allowed `info` query only.
    let mut opts = MqttOptions::new(format!("svfeed-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]), bhost, bport);
    opts.set_credentials(username, password);
    opts.set_keep_alive(Duration::from_secs(30));
    opts.set_max_packet_size(2_000_000, 8_192);
    opts.set_transport(Transport::tls_with_config(TlsConfiguration::Rustls(Arc::new(mqtt_tls_config()))));
    let prefix = format!("anycubic/anycubicCloud/v1/printer/public/{model_id}/{device_id}");
    let query_topic = format!("anycubic/anycubicCloud/v1/web/printer/{model_id}/{device_id}/info");
    let (mqtt, mut events) = AsyncClient::new(opts, 10);

    let requester = {
        let mqtt = mqtt.clone();
        let topic = query_topic.clone();
        tokio::spawn(async move {
            loop {
                let ts = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
                let body = serde_json::json!({"type":"info","action":"query","timestamp":ts,"msgid":uuid::Uuid::new_v4().to_string(),"data":{"taskid":"-1"}});
                let _ = mqtt.publish(topic.clone(), QoS::AtMostOnce, false, body.to_string()).await;
                tokio::time::sleep(Duration::from_secs(4)).await;
            }
        })
    };

    let run = async {
        loop {
            match events.poll().await {
                Ok(Event::Incoming(Packet::ConnAck(ack))) => {
                    if ack.code != ConnectReturnCode::Success {
                        return Err(format!("Anycubic MQTT refused ({:?})", ack.code));
                    }
                    mqtt.subscribe(format!("{prefix}/#"), QoS::AtMostOnce).await.map_err(|e| e.to_string())?;
                }
                Ok(Event::Incoming(Packet::Publish(p))) => {
                    if let Ok(v) = serde_json::from_slice::<Value>(&p.payload) {
                        let kind = v["type"].as_str().unwrap_or("");
                        let data = if v["data"].is_object() { v["data"].clone() } else { v.clone() };
                        if kind == "info" && (data.get("project").is_some() || data.get("state").is_some()) {
                            return Ok(anycubic_merge(&data));
                        }
                    }
                }
                Ok(_) => {}
                Err(e) => return Err(format!("Anycubic MQTT error: {e}")),
            }
        }
    };
    let result = timeout(Duration::from_secs(15), run).await;
    requester.abort();
    let _ = mqtt.disconnect().await;
    result.unwrap_or_else(|_| Err("Connected but no status report received within 15s".into()))
}

static AC_CAM_LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();

async fn anycubic_grab(ffmpeg: &Path, url: &str) -> Result<Vec<u8>, String> {
    let out: PathBuf = std::env::temp_dir().join(format!("svfeed-{}.jpg", uuid::Uuid::new_v4().simple()));
    let (out2, url, ff) = (out.clone(), url.to_string(), ffmpeg.to_path_buf());
    let r = tokio::task::spawn_blocking(move || run_ffmpeg(&ff, &url, &out2)).await.map_err(|e| e.to_string())?;
    let bytes = std::fs::read(&out);
    let _ = std::fs::remove_file(&out);
    r?;
    check_jpeg(bytes.map_err(|e| e.to_string())?)
}

/// Anycubic camera still (Kobra X verified; same mechanism as Kobra 3 / S1). The printer only serves its
/// FLV stream on :18088 after a `video`/`startCapture` MQTT message. If the stream is already up we just
/// grab a frame; otherwise we send that one message (the only non-read message for Anycubic), wait for the
/// port to open, then have ffmpeg decode a single frame.
async fn anycubic_jpeg(host: &str) -> Result<Vec<u8>, String> {
    let _guard = AC_CAM_LOCK.get_or_init(|| tokio::sync::Mutex::new(())).lock().await;
    let ffmpeg = find_ffmpeg().ok_or("ffmpeg.exe not found (keep it next to this app)")?;
    let (h0, _) = split_host(host, 18910);
    // The camera takes ~10 s to start, so reuse a recent picture instead of restarting it every poll.
    static LAST: OnceLock<std::sync::Mutex<HashMap<String, (Instant, Vec<u8>)>>> = OnceLock::new();
    let cache = LAST.get_or_init(|| std::sync::Mutex::new(HashMap::new()));
    if let Some((at, bytes)) = cache.lock().ok().and_then(|m| m.get(&h0).cloned()) {
        if at.elapsed() < Duration::from_secs(30) {
            return Ok(bytes);
        }
    }
    // Stream may still be running from a moment ago: one quick try before sending the start message.
    if let Ok(b) = anycubic_grab(&ffmpeg, &format!("http://{h0}:18088/flv")).await {
        if let Ok(mut m) = cache.lock() { m.insert(h0.clone(), (Instant::now(), b.clone())); }
        return Ok(b);
    }
    let r = anycubic_start_and_grab(host, &ffmpeg).await;
    if let Ok(b) = &r {
        if let Ok(mut m) = cache.lock() { m.insert(h0, (Instant::now(), b.clone())); }
    }
    r
}

async fn anycubic_start_and_grab(host: &str, ffmpeg: &Path) -> Result<Vec<u8>, String> {
    let ffmpeg = ffmpeg.to_path_buf();
    let link = anycubic_link(host).await?;
    let AcLink { h, bhost, bport, username, password, model_id, device_id } = link;

    let mut opts = MqttOptions::new(format!("svfeed-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]), bhost, bport);
    opts.set_credentials(username, password);
    opts.set_keep_alive(Duration::from_secs(30));
    opts.set_max_packet_size(2_000_000, 8_192);
    opts.set_transport(Transport::tls_with_config(TlsConfiguration::Rustls(Arc::new(mqtt_tls_config()))));
    let prefix = format!("anycubic/anycubicCloud/v1/printer/public/{model_id}/{device_id}");
    let web = format!("anycubic/anycubicCloud/v1/web/printer/{model_id}/{device_id}");
    let (mqtt, mut events) = AsyncClient::new(opts, 10);

    let mut notes: Vec<String> = Vec::new();
    let mut stream_url = format!("http://{h}:18088/flv");
    let phase = async {
        loop {
            match events.poll().await {
                Ok(Event::Incoming(Packet::ConnAck(ack))) => {
                    if ack.code != ConnectReturnCode::Success {
                        return Err(format!("Anycubic MQTT refused ({:?})", ack.code));
                    }
                    mqtt.subscribe(format!("{prefix}/#"), QoS::AtMostOnce).await.map_err(|e| e.to_string())?;
                    let ts = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
                    let start = serde_json::json!({"type":"video","action":"startCapture","timestamp":ts,"msgid":uuid::Uuid::new_v4().to_string(),"data":null});
                    let info = serde_json::json!({"type":"info","action":"query","timestamp":ts,"msgid":uuid::Uuid::new_v4().to_string(),"data":{"taskid":"-1"}});
                    mqtt.publish(format!("{web}/video"), QoS::AtMostOnce, false, start.to_string()).await.map_err(|e| e.to_string())?;
                    mqtt.publish(format!("{web}/info"), QoS::AtMostOnce, false, info.to_string()).await.map_err(|e| e.to_string())?;
                }
                Ok(Event::Incoming(Packet::Publish(p))) => {
                    if let Ok(v) = serde_json::from_slice::<Value>(&p.payload) {
                        match v["type"].as_str().unwrap_or("") {
                            "video" => notes.push(format!("printer answered the video command: {}", String::from_utf8_lossy(&p.payload).chars().take(160).collect::<String>())),
                            "info" => {
                                // The printer advertises its stream address; only trust it if it points at the printer itself.
                                if let Some(u) = v["data"]["urls"]["rtspUrl"].as_str() {
                                    if u.starts_with("http://") && u.contains(h.as_str()) {
                                        stream_url = u.to_string();
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                }
                Ok(_) => {}
                Err(e) => return Err(format!("Anycubic MQTT error: {e}")),
            }
        }
    };
    let phase_result: Result<Result<(), String>, _> = timeout(Duration::from_secs(2), phase).await;
    if let Ok(Err(e)) = phase_result {
        return Err(e);
    }
    // Keep the MQTT session serviced while we wait for the stream.
    let pump = tokio::spawn(async move { while events.poll().await.is_ok() {} });

    let result: Result<Vec<u8>, String> = async {
        // The stream server listens all the time but answers 404 until the camera is on, so just retry the grab.
        let mut last = String::new();
        for _ in 0..24 {
            match anycubic_grab(&ffmpeg, &stream_url).await {
                Ok(b) => return Ok(b),
                Err(e) => {
                    last = e;
                    tokio::time::sleep(Duration::from_millis(600)).await;
                }
            }
        }
        let note = if notes.is_empty() { String::new() } else { format!(" ({})", notes.join("; ")) };
        Err(format!("Sent startCapture{note}, but no picture came back: {last}"))
    }
    .await;
    pump.abort();
    let _ = mqtt.disconnect().await;
    result
}

// ---------------------------------------------------------------- FlashForge (Creator 5 / 5 Pro, Adventurer 5M / 5M Pro)
// Local HTTP API on :8898 (POST /detail with serialNumber + checkCode) and MJPEG camera on :8080.
// Community-documented, unofficial. Field names differ slightly between models/firmware, so the
// parser tries several keys and the test report lists which fields the printer actually returned.

fn ff_check(v: &Value) -> Result<(), String> {
    let code = v["code"].as_i64().unwrap_or(-99);
    let msg = v["message"].as_str().unwrap_or("");
    match code {
        0 => Ok(()),
        -2 => Err("Printer says 'Lan mode error': on this firmware local access only works when the printer's LAN-only mode is switched on.".into()),
        1 => Err(format!("Wrong serial number or check code ({msg}). Re-read both from the printer's screen.")),
        -1 => Err("Printer rejected the request. Check the serial number (it starts with SN) and check code.".into()),
        c => Err(format!("Printer returned code {c}: {msg}")),
    }
}

async fn ff_post(h: &str, path: &str, body: Value) -> Result<Value, String> {
    let resp = http()?
        .post(format!("http://{h}:8898{path}"))
        .json(&body)
        .send()
        .await
        .map_err(|e| format!("Cannot reach the printer API on port 8898 ({e}). Check the IP, that the printer is on, and LAN access."))?;
    resp.json::<Value>().await.map_err(|e| format!("Unexpected reply from printer: {e}"))
}

async fn ff_detail(host: &str, serial: &str, code: &str) -> Result<Value, String> {
    if serial.is_empty() || code.is_empty() {
        return Err("Serial number and check code are required".into());
    }
    let (h, _) = split_host(host, 8898);
    let v = ff_post(&h, "/detail", serde_json::json!({"serialNumber": serial, "checkCode": code})).await?;
    ff_check(&v)?;
    Ok(if v["detail"].is_object() { v["detail"].clone() } else { v })
}

fn ff_state(s: &str) -> String {
    match s.to_ascii_lowercase().as_str() {
        "printing" => "RUNNING".into(),
        "pause" | "paused" | "pausing" => "PAUSE".into(),
        "ready" | "" => "IDLE".into(),
        "completed" => "FINISH".into(),
        "cancel" | "canceling" => "CANCELLED".into(),
        "error" => "FAILED".into(),
        other => other.to_ascii_uppercase(),
    }
}

fn ff_merge(d: &Value) -> PrinterStatus {
    let num = |v: &Value| v.as_f64().or_else(|| v.as_str().and_then(|s| s.parse().ok()));
    let progress = num(&d["printProgress"]).map(|p| if p <= 1.0 { (p * 100.0).round() as i64 } else { p.round() as i64 });
    let nozzle = num(&d["rightTemp"]).or_else(|| {
        let temps = d["nozzleTemps"].as_array()?;
        let targets = d["nozzleTargetTemps"].as_array();
        let idx = targets
            .and_then(|t| t.iter().position(|x| x.as_f64().unwrap_or(0.0) > 0.0))
            .unwrap_or(0);
        temps.get(idx).and_then(num)
    });
    let bed = ["platTemp", "platformTemp", "bedTemp", "heatbedTemp"].iter().find_map(|k| num(&d[*k]));
    PrinterStatus {
        ok: true,
        message: "ok".into(),
        state: ff_state(d["status"].as_str().unwrap_or("")),
        job: d["printFileName"].as_str().unwrap_or("").to_string(),
        progress,
        remaining_min: num(&d["estimatedTime"]).map(|sec| (sec / 60.0).round() as i64),
        nozzle,
        bed,
    }
}

async fn flashforge_status(host: &str, serial: &str, code: &str) -> Result<PrinterStatus, String> {
    Ok(ff_merge(&ff_detail(host, serial, code).await?))
}

/// Pull the first complete JPEG out of an MJPEG byte stream.
fn extract_jpeg(buf: &[u8]) -> Option<Vec<u8>> {
    let start = buf.windows(2).position(|w| w == [0xFF, 0xD8])?;
    let end = buf[start + 2..].windows(2).position(|w| w == [0xFF, 0xD9])? + start + 2 + 2;
    Some(buf[start..end].to_vec())
}

async fn ff_stream_frame(h: &str) -> Result<Vec<u8>, String> {
    let work = async {
        let client = reqwest::Client::builder().build().map_err(|e| e.to_string())?;
        let mut resp = client
            .get(format!("http://{h}:8080/?action=stream"))
            .send()
            .await
            .map_err(|e| format!("camera stream not available ({e})"))?;
        let mut buf: Vec<u8> = Vec::new();
        while let Some(chunk) = resp.chunk().await.map_err(|e| e.to_string())? {
            buf.extend_from_slice(&chunk);
            if let Some(jpg) = extract_jpeg(&buf) {
                return Ok(jpg);
            }
            if buf.len() > 4_000_000 {
                break;
            }
        }
        Err("camera stream ended without a frame".to_string())
    };
    timeout(Duration::from_secs(8), work).await.map_err(|_| "camera stream timed out".to_string())?
}

static FF_CAM_LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();

/// The camera only serves one viewer at a time and must be switched on first. This sends the single
/// "camera on" message the printer needs (the only non-read message in this app), waits, then grabs one frame.
async fn flashforge_jpeg(host: &str, serial: &str, code: &str) -> Result<Vec<u8>, String> {
    let _guard = FF_CAM_LOCK.get_or_init(|| tokio::sync::Mutex::new(())).lock().await;
    let d = ff_detail(host, serial, code).await?;
    if d.get("cameraStreamUrl").and_then(Value::as_str) == Some("") {
        return Err("Printer reports no camera installed (Adventurer 5M has none; the Pro models include one)".into());
    }
    let (h, _) = split_host(host, 8898);
    let variants = [
        serde_json::json!({"serialNumber": serial, "checkCode": code, "payload": {"cmd": "streamCtrl_cmd", "args": {"action": "open"}}}),
        serde_json::json!({"serialNumber": serial, "checkCode": code, "cmd": "streamCtrl", "args": {"action": "open"}}),
    ];
    let mut last = String::from("camera did not start");
    for body in variants {
        let _ = ff_post(&h, "/control", body).await;
        tokio::time::sleep(Duration::from_millis(2500)).await;
        match ff_stream_frame(&h).await {
            Ok(frame) => return check_jpeg(frame),
            Err(e) => last = e,
        }
    }
    Err(last)
}

fn printable_runs(buf: &[u8]) -> Vec<String> {
    let mut runs = Vec::new();
    let mut cur = String::new();
    for &b in buf {
        if (0x20..0x7F).contains(&b) {
            cur.push(b as char);
        } else {
            if cur.trim().len() >= 4 {
                runs.push(cur.trim().to_string());
            }
            cur.clear();
        }
    }
    if cur.trim().len() >= 4 {
        runs.push(cur.trim().to_string());
    }
    runs
}

fn parse_ff_discovery(ip: &str, buf: &[u8]) -> Option<Discovered> {
    let runs = printable_runs(buf);
    let serial = runs.iter().find(|r| r.starts_with("SN") && r.len() >= 8 && r.len() <= 24 && r.chars().all(|c| c.is_ascii_alphanumeric())).cloned()?;
    let model = runs.iter().filter(|r| **r != serial && r.chars().any(|c| c.is_ascii_alphabetic())).max_by_key(|r| r.len()).cloned().unwrap_or_default();
    Some(Discovered { ip: ip.to_string(), serial, name: model.clone(), model, suggested_kind: "flashforge".into() })
}

struct LocalIface {
    ip: std::net::Ipv4Addr,
    broadcast: Option<std::net::Ipv4Addr>,
}

/// Every usable IPv4 adapter address (no loopback / link-local), so scans reach each connected LAN.
fn local_ipv4_interfaces() -> Vec<LocalIface> {
    let mut out: Vec<LocalIface> = Vec::new();
    for ifc in if_addrs::get_if_addrs().unwrap_or_default() {
        if let if_addrs::IfAddr::V4(v4) = ifc.addr {
            if v4.ip.is_loopback() || v4.ip.is_link_local() || v4.ip.is_unspecified() {
                continue;
            }
            if out.iter().any(|o| o.ip == v4.ip) {
                continue;
            }
            out.push(LocalIface { ip: v4.ip, broadcast: v4.broadcast });
        }
    }
    out
}

pub async fn discover_flashforge() -> Result<Vec<Discovered>, String> {
    tokio::task::spawn_blocking(|| {
        use std::net::{Ipv4Addr, SocketAddrV4, UdpSocket};
        // One socket per network adapter so the broadcast goes out of every LAN, not only the default route.
        let mut socks: Vec<(UdpSocket, Vec<Ipv4Addr>)> = Vec::new();
        for ifc in local_ipv4_interfaces() {
            if let Ok(s) = UdpSocket::bind(SocketAddrV4::new(ifc.ip, 0)) {
                if s.set_broadcast(true).is_ok() {
                    s.set_read_timeout(Some(Duration::from_millis(60))).ok();
                    let mut targets = vec![Ipv4Addr::BROADCAST];
                    if let Some(b) = ifc.broadcast { targets.push(b); }
                    socks.push((s, targets));
                }
            }
        }
        if socks.is_empty() {
            return Err("No usable network adapter found".to_string());
        }
        let mut found: HashMap<String, Discovered> = HashMap::new();
        let end = Instant::now() + Duration::from_secs(4);
        let mut last_send: Option<Instant> = None;
        let mut buf = [0u8; 2048];
        while Instant::now() < end {
            if last_send.map(|t| t.elapsed() > Duration::from_millis(1500)).unwrap_or(true) {
                for (s, targets) in &socks {
                    for t in targets {
                        let _ = s.send_to(b"discover", SocketAddrV4::new(*t, 48899));
                    }
                }
                last_send = Some(Instant::now());
            }
            for (s, _) in &socks {
                if let Ok((n, from)) = s.recv_from(&mut buf) {
                    let ip = from.ip().to_string();
                    if let Some(d) = parse_ff_discovery(&ip, &buf[..n]) {
                        found.insert(ip, d);
                    }
                }
            }
        }
        Ok(found.into_values().collect())
    })
    .await
    .map_err(|e| e.to_string())?
}

// ---------------------------------------------------------------- Bambu cameras

fn check_jpeg(bytes: Vec<u8>) -> Result<Vec<u8>, String> {
    if bytes.len() < 100 || !bytes.starts_with(&[0xFF, 0xD8]) {
        return Err("Camera returned data that is not a JPEG".into());
    }
    Ok(bytes)
}

/// A1 / A1 mini (and, experimentally, P1): TLS on :6000, 64-byte auth packet, then framed JPEGs.
async fn bambu_jpeg_6000(host: &str, code: &str) -> Result<Vec<u8>, String> {
    if code.is_empty() {
        return Err("Access code is required".into());
    }
    let (h, _) = split_host(host, 6000);
    let work = async {
        let tcp = TcpStream::connect((h.as_str(), 6000)).await.map_err(|e| format!("Cannot connect to :6000 ({e})"))?;
        let cx = tokio_native_tls::TlsConnector::from(tls_connector()?);
        let mut tls = cx.connect(&h, tcp).await.map_err(|e| format!("TLS handshake failed: {e}"))?;

        let mut auth = Vec::with_capacity(64);
        for v in [0x40u32, 0x3000, 0, 0] {
            auth.extend_from_slice(&v.to_le_bytes());
        }
        let mut user = b"bblp".to_vec();
        user.resize(32, 0);
        let mut pass = code.as_bytes().to_vec();
        pass.resize(32, 0);
        auth.extend_from_slice(&user);
        auth.extend_from_slice(&pass);
        tls.write_all(&auth).await.map_err(|e| e.to_string())?;

        for _ in 0..40 {
            let mut hdr = [0u8; 16];
            tls.read_exact(&mut hdr).await.map_err(|e| format!("Camera socket closed ({e}) - wrong access code or video disabled?"))?;
            let size = u32::from_le_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]) as usize;
            if size == 0 {
                continue;
            }
            if size > 12_000_000 {
                return Err("Camera stream desynchronised".into());
            }
            let mut data = vec![0u8; size];
            tls.read_exact(&mut data).await.map_err(|e| e.to_string())?;
            if data.starts_with(&[0xFF, 0xD8]) && data.ends_with(&[0xFF, 0xD9]) && data.len() >= 100 {
                return Ok(data);
            }
        }
        Err("No JPEG frame received".into())
    };
    timeout(Duration::from_secs(12), work).await.map_err(|_| "Camera timed out".to_string())?
}

fn find_ffmpeg() -> Option<PathBuf> {
    let name = if cfg!(windows) { "ffmpeg.exe" } else { "ffmpeg" };
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let local = dir.join(name);
            if local.is_file() {
                return Some(local);
            }
        }
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).map(|d| d.join(name)).find(|p| p.is_file())
}

/// X1 family: RTSPS on :322 decoded to one JPEG by ffmpeg (sidecar candidate for the real app).
async fn x1_jpeg(host: &str, code: &str) -> Result<Vec<u8>, String> {
    if code.is_empty() {
        return Err("Access code is required".into());
    }
    let ffmpeg = find_ffmpeg().ok_or("ffmpeg.exe not found (put it next to this app or on PATH)")?;
    let (h, _) = split_host(host, 322);
    let url = format!("rtsps://bblp:{code}@{h}:322/streaming/live/1");
    let out: PathBuf = std::env::temp_dir().join(format!("svfeed-{}.jpg", uuid::Uuid::new_v4().simple()));
    let out2 = out.clone();
    let result = tokio::task::spawn_blocking(move || run_ffmpeg(&ffmpeg, &url, &out2)).await.map_err(|e| e.to_string())?;
    let bytes = std::fs::read(&out);
    let _ = std::fs::remove_file(&out);
    result?;
    check_jpeg(bytes.map_err(|e| e.to_string())?)
}

fn run_ffmpeg(ffmpeg: &Path, url: &str, out: &Path) -> Result<(), String> {
    // Newer ffmpeg builds (Windows) accept `-tls_verify 0`; older ones (Debian/Raspberry Pi OS) reject the option but
    // already skip certificate checks by default. So try with it, and retry without if ffmpeg does not know it.
    match run_ffmpeg_once(ffmpeg, url, out, true) {
        Err(e) if e.contains("tls_verify") && e.contains("not found") => run_ffmpeg_once(ffmpeg, url, out, false),
        other => other,
    }
}

fn run_ffmpeg_once(ffmpeg: &Path, url: &str, out: &Path, tls_flag: bool) -> Result<(), String> {
    let mut cmd = std::process::Command::new(ffmpeg);
    if url.starts_with("http://") {
        // Plain HTTP-FLV (Anycubic): no RTSP/TLS options, but a read timeout and a short probe.
        cmd.args(["-hide_banner", "-loglevel", "error", "-rw_timeout", "8000000", "-probesize", "1000000", "-analyzeduration", "3000000", "-i"]);
    } else {
        cmd.args(["-hide_banner", "-loglevel", "error", "-rtsp_transport", "tcp", "-timeout", "5000000"]);
        if tls_flag {
            cmd.args(["-tls_verify", "0"]);
        }
        cmd.arg("-i");
    }
    cmd.arg(url)
        .args(["-frames:v", "1", "-q:v", "2", "-y"])
        .arg(out)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW: never flash a console
    }
    let mut child = cmd.spawn().map_err(|e| format!("Could not start ffmpeg: {e}"))?;
    let started = Instant::now();
    loop {
        match child.try_wait().map_err(|e| e.to_string())? {
            Some(status) => {
                if status.success() {
                    return Ok(());
                }
                let mut err = String::new();
                if let Some(mut s) = child.stderr.take() {
                    use std::io::Read;
                    let _ = s.read_to_string(&mut err);
                }
                // Never echo the URL (it contains the access code).
                let err: String = err.lines().filter(|l| !l.contains("rtsps://")).collect::<Vec<_>>().join(" ");
                return Err(format!("ffmpeg failed: {}", err.chars().take(200).collect::<String>()));
            }
            None if started.elapsed() > Duration::from_secs(20) => {
                let _ = child.kill();
                return Err("ffmpeg timed out".into());
            }
            None => std::thread::sleep(Duration::from_millis(80)),
        }
    }
}

// ---------------------------------------------------------------- public entry points

pub fn camera_supported(kind: &str) -> bool {
    matches!(kind, "bambu_x1" | "bambu_a1" | "bambu_p1" | "snapmaker_u1" | "flashforge" | "anycubic")
}

/// Read one status snapshot. `secret` is the access/check code or API key (empty if none).
pub async fn status_for(p: &Printer, secret: &str) -> Result<PrinterStatus, String> {
    if p.kind == "snapmaker_u1" {
        u1_status(&p.host, secret).await
    } else if p.kind == "anycubic" {
        anycubic_status(&p.host).await
    } else if p.kind == "flashforge" {
        flashforge_status(&p.host, &p.serial, secret).await
    } else {
        bambu_status(&p.host, &p.serial, secret).await
    }
}

/// Like `status_for` but never errors: failures become an offline status with a message.
pub async fn status_or_offline(p: &Printer, secret: &str) -> PrinterStatus {
    match status_for(p, secret).await {
        Ok(s) => s,
        Err(e) => PrinterStatus { ok: false, message: e, ..Default::default() },
    }
}

/// Read one camera still as JPEG bytes.
pub async fn camera_for(p: &Printer, secret: &str) -> Result<Vec<u8>, String> {
    match p.kind.as_str() {
        "bambu_x1" => x1_jpeg(&p.host, secret).await,
        "bambu_a1" | "bambu_p1" => bambu_jpeg_6000(&p.host, secret).await,
        "snapmaker_u1" => u1_camera(&p.host, secret, &p.id).await,
        "flashforge" => flashforge_jpeg(&p.host, &p.serial, secret).await,
        "anycubic" => anycubic_jpeg(&p.host).await,
        _ => Err("Camera not supported for this printer type".into()),
    }
}

pub async fn test_printer(p: &Printer, secret: &str) -> Result<Vec<TestStep>, String> {
    let mut steps = Vec::new();
    let secret = secret.to_string();

    let (status_port, cam_port) = match p.kind.as_str() {
        "bambu_x1" => (8883, 322),
        "bambu_a1" | "bambu_p1" => (8883, 6000),
        "anycubic" => (18910, 18910),
        "flashforge" => (8898, 8080),
        _ => (7125, 7125),
    };
    let (h, _) = split_host(&p.host, status_port);

    let t = Instant::now();
    let r = tcp_probe(&h, status_port).await;
    steps.push(TestStep { name: format!("Reach status port {status_port}"), ok: r.is_ok(), detail: r.clone().err().unwrap_or_else(|| "open".into()), ms: t.elapsed().as_millis() });
    if cam_port != status_port {
        let t = Instant::now();
        let r = tcp_probe(&h, cam_port).await;
        let mut detail = r.clone().err().unwrap_or_else(|| "open".into());
        if r.is_err() && p.kind == "bambu_x1" {
            detail.push_str(" - X1: turn on 'LAN Mode Liveview' in the printer's network settings");
        }
        steps.push(TestStep { name: format!("Reach camera port {cam_port}"), ok: r.is_ok(), detail, ms: t.elapsed().as_millis() });
    }

    if !p.kind.starts_with("bambu") || (!secret.is_empty() && !p.serial.is_empty()) {
        let t = Instant::now();
        let r = status_for(p, &secret).await;
        let detail = match &r {
            Ok(s) => format!("state {} | job '{}' | {}% | nozzle {:?} bed {:?}", s.state, s.job, s.progress.unwrap_or(-1), s.nozzle, s.bed),
            Err(e) => e.clone(),
        };
        steps.push(TestStep { name: "Status (read-only)".into(), ok: r.is_ok(), detail, ms: t.elapsed().as_millis() });
    } else {
        steps.push(TestStep { name: "Status (read-only)".into(), ok: false, detail: "Serial number and access code needed".into(), ms: 0 });
    }

    if p.kind == "flashforge" {
        let t = Instant::now();
        let r = ff_detail(&p.host, &p.serial, &secret).await;
        let (ok, detail) = match &r {
            Ok(d) => {
                let mut keys: Vec<&str> = d.as_object().map(|o| o.keys().map(String::as_str).collect()).unwrap_or_default();
                keys.sort();
                (true, keys.join(", "))
            }
            Err(e) => (false, e.clone()),
        };
        steps.push(TestStep { name: "Fields the printer reports".into(), ok, detail, ms: t.elapsed().as_millis() });
    }
    if p.kind == "anycubic" {
        let t = Instant::now();
        let r = anycubic_jpeg(&p.host).await;
        steps.push(TestStep {
            name: "Camera still (may send one 'start camera' message)".into(),
            ok: r.is_ok(),
            detail: match &r { Ok(b) => format!("JPEG, {} KB", b.len() / 1024), Err(e) => e.clone() },
            ms: t.elapsed().as_millis(),
        });
        return Ok(steps);
    }
    let t = Instant::now();
    let r = camera_for(p, &secret).await;
    steps.push(TestStep {
        name: "Camera still".into(),
        ok: r.is_ok(),
        detail: match &r { Ok(b) => format!("JPEG, {} KB", b.len() / 1024), Err(e) => e.clone() },
        ms: t.elapsed().as_millis(),
    });
    Ok(steps)
}

// ---------------------------------------------------------------- Bambu SSDP discovery

fn kind_for_model(model: &str) -> &'static str {
    match model.to_ascii_uppercase().as_str() {
        "BL-P001" | "BL-P002" | "C13" => "bambu_x1",
        "N1" | "N2S" => "bambu_a1",
        "C11" | "C12" => "bambu_p1",
        _ => "",
    }
}

fn parse_ssdp(text: &str) -> Option<Discovered> {
    let (mut ip, mut serial, mut name, mut model) = (String::new(), String::new(), String::new(), String::new());
    for line in text.lines() {
        let Some((k, v)) = line.split_once(':') else { continue };
        let v = v.trim();
        match k.trim().to_ascii_lowercase().as_str() {
            "location" => ip = v.to_string(),
            "usn" => serial = v.to_string(),
            "devname.bambu.com" => name = v.to_string(),
            "devmodel.bambu.com" => model = v.to_string(),
            _ => {}
        }
    }
    if ip.is_empty() || serial.is_empty() {
        return None;
    }
    let suggested_kind = kind_for_model(&model).to_string();
    Some(Discovered { ip, serial, name, model, suggested_kind })
}


pub async fn discover_bambu() -> Result<Vec<Discovered>, String> {
    tokio::task::spawn_blocking(|| {
        use socket2::{Domain, Protocol, Socket, Type};
        use std::net::{Ipv4Addr, SocketAddrV4, UdpSocket};
        let group = Ipv4Addr::new(239, 255, 255, 250);
        let target = SocketAddrV4::new(group, 1990);
        let ifaces = local_ipv4_interfaces();
        if ifaces.is_empty() {
            return Err("No usable network adapter found".to_string());
        }

        let new_udp = |bind: SocketAddrV4| -> Option<Socket> {
            let s = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP)).ok()?;
            s.set_reuse_address(true).ok()?;
            s.bind(&bind.into()).ok()?;
            Some(s)
        };

        // A sender per adapter (multicast leaves through that adapter) ...
        let mut probes: Vec<UdpSocket> = Vec::new();
        for ifc in &ifaces {
            if let Some(s) = new_udp(SocketAddrV4::new(ifc.ip, 0)) {
                let _ = s.set_multicast_if_v4(&ifc.ip);
                let _ = s.set_multicast_ttl_v4(2);
                let u: UdpSocket = s.into();
                u.set_read_timeout(Some(Duration::from_millis(40))).ok();
                probes.push(u);
            }
        }
        // ... plus a listener on :1990 joined on every adapter (printers also announce themselves unprompted).
        let listener: Option<UdpSocket> = new_udp(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 1990)).map(|s| {
            for ifc in &ifaces {
                let _ = s.join_multicast_v4(&group, &ifc.ip);
            }
            let u: UdpSocket = s.into();
            u.set_read_timeout(Some(Duration::from_millis(40))).ok();
            u
        });

        let msearch = "M-SEARCH * HTTP/1.1\r\nHOST: 239.255.255.250:1990\r\nMAN: \"ssdp:discover\"\r\nMX: 3\r\nST: urn:bambulab-com:device:3dprinter:1\r\n\r\n";
        let send_all = |probes: &[UdpSocket]| {
            for p in probes {
                let _ = p.send_to(msearch.as_bytes(), target);
            }
        };
        send_all(&probes);

        let mut found: HashMap<String, Discovered> = HashMap::new();
        let end = Instant::now() + Duration::from_secs(8);
        let mut resent = false;
        let mut buf = [0u8; 2048];
        while Instant::now() < end {
            if !resent && end.saturating_duration_since(Instant::now()) < Duration::from_secs(5) {
                send_all(&probes);
                resent = true;
            }
            for sock in probes.iter().chain(listener.iter()) {
                if let Ok((n, _)) = sock.recv_from(&mut buf) {
                    if let Some(d) = parse_ssdp(&String::from_utf8_lossy(&buf[..n])) {
                        found.insert(d.serial.clone(), d);
                    }
                }
            }
        }
        Ok(found.into_values().collect())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_validation() {
        assert!(valid_host("192.168.1.50"));
        assert!(valid_host("printer.local:7125"));
        assert!(!valid_host("http://192.168.1.50"));
        assert!(!valid_host("a/b"));
        assert!(!valid_host(""));
    }

    #[test]
    fn host_split() {
        assert_eq!(split_host("10.0.0.5", 7125), ("10.0.0.5".into(), 7125));
        assert_eq!(split_host("10.0.0.5:8080", 7125), ("10.0.0.5".into(), 8080));
    }

    #[test]
    fn ssdp_parse_and_model_map() {
        let t = "NOTIFY * HTTP/1.1\r\nLocation: 192.168.1.20\r\nUSN: 01P00A000000000\r\nDevModel.bambu.com: N2S\r\nDevName.bambu.com: Arnold\r\n\r\n";
        let d = parse_ssdp(t).unwrap();
        assert_eq!(d.ip, "192.168.1.20");
        assert_eq!(d.serial, "01P00A000000000");
        assert_eq!(d.suggested_kind, "bambu_a1");
        assert_eq!(kind_for_model("BL-P001"), "bambu_x1");
        assert!(parse_ssdp("garbage").is_none());
    }

    #[test]
    fn merge_reads_fields() {
        let v: Value = serde_json::json!({"gcode_state":"RUNNING","subtask_name":"Benchy","mc_percent":42,"mc_remaining_time":30,"nozzle_temper":220.5,"bed_temper":60.0});
        let mut st = PrinterStatus::default();
        merge_print(&mut st, &v);
        assert_eq!(st.state, "RUNNING");
        assert_eq!(st.job, "Benchy");
        assert_eq!(st.progress, Some(42));
        assert_eq!(st.nozzle, Some(220.5));
    }

    /// Live experiment against a real printer: set SV_ANYCUBIC_IP and run
    /// `cargo test anycubic_camera_live -- --ignored --nocapture`.
    #[tokio::test]
    #[ignore]
    async fn anycubic_camera_live() {
        let ip = std::env::var("SV_ANYCUBIC_IP").expect("set SV_ANYCUBIC_IP");
        let r = anycubic_jpeg(&ip).await;
        println!("RESULT: {:?}", r.as_ref().map(|b| b.len()));
        if let Err(e) = &r { println!("ERROR: {e}"); }
    }

    #[test]
    fn anycubic_sign_matches_spec() {
        // sign = md5(md5(token[:16]) + ts + nonce)
        let token = "0123456789abcdefFEDCBA9876543210";
        let expected = md5_hex(&format!("{}{}{}", md5_hex("0123456789abcdef"), 1700000000000u128, "abc123"));
        assert_eq!(anycubic_sign(token, 1700000000000, "abc123"), expected);
        assert_eq!(md5_hex("a"), "0cc175b9c0f1b6a831c399e269772661");
    }

    #[test]
    fn anycubic_decrypt_roundtrip() {
        use aes::cipher::{block_padding::Pkcs7, BlockEncryptMut, KeyIvInit};
        let token = "0123456789abcdefFEDCBA9876543210";
        let local = "localtok";
        let mut iv = [0u8; 16];
        iv[..local.len()].copy_from_slice(local.as_bytes());
        let plain = br#"{"broker":"mqtts://192.168.1.93:9883","username":"u","password":"p","deviceId":"d"}"#;
        let ct = cbc::Encryptor::<aes::Aes128>::new_from_slices(&token.as_bytes()[16..32], &iv).unwrap().encrypt_padded_vec_mut::<Pkcs7>(plain);
        let b64 = base64::engine::general_purpose::STANDARD.encode(ct);
        let v = anycubic_decrypt(&b64, token, local).unwrap();
        assert_eq!(v["broker"], "mqtts://192.168.1.93:9883");
    }

    #[test]
    fn anycubic_status_mapping() {
        let info: Value = serde_json::json!({"state":"busy","project":{"state":"printing","pause":0,"filename":"x.gcode","progress":"37","remain_time":12},"temp":{"curr_nozzle_temp":210,"curr_hotbed_temp":60}});
        let st = anycubic_merge(&info);
        assert_eq!(st.state, "RUNNING");
        assert_eq!(st.progress, Some(37));
        assert_eq!(st.nozzle, Some(210.0));
        let paused: Value = serde_json::json!({"project":{"state":"printing","pause":1}});
        assert_eq!(anycubic_merge(&paused).state, "PAUSE");
        let idle: Value = serde_json::json!({"state":"free"});
        assert_eq!(anycubic_merge(&idle).state, "IDLE");
    }

    #[test]
    fn flashforge_status_mapping() {
        let d: Value = serde_json::json!({"status":"printing","printProgress":0.42,"printFileName":"cube.gcode","platTemp":60.0,"rightTemp":215.5,"estimatedTime":3600});
        let st = ff_merge(&d);
        assert_eq!(st.state, "RUNNING");
        assert_eq!(st.progress, Some(42));
        assert_eq!(st.remaining_min, Some(60));
        assert_eq!(st.nozzle, Some(215.5));
        assert_eq!(st.bed, Some(60.0));
        let c5: Value = serde_json::json!({"status":"pause","nozzleTemps":[25.0,210.0,25.0,25.0],"nozzleTargetTemps":[0,215,0,0]});
        let st = ff_merge(&c5);
        assert_eq!(st.state, "PAUSE");
        assert_eq!(st.nozzle, Some(210.0));
        assert_eq!(ff_state("ready"), "IDLE");
        assert!(ff_check(&serde_json::json!({"code":0})).is_ok());
        assert!(ff_check(&serde_json::json!({"code":-2})).unwrap_err().contains("LAN-only"));
        assert!(ff_check(&serde_json::json!({"code":1,"message":"Access code is different"})).is_err());
    }

    #[test]
    fn mjpeg_frame_extraction() {
        let mut stream = b"--boundary\r\nContent-Type: image/jpeg\r\n\r\n".to_vec();
        stream.extend_from_slice(&[0xFF, 0xD8, 1, 2, 3, 0xFF, 0xD9]);
        stream.extend_from_slice(b"\r\n--boundary");
        assert_eq!(extract_jpeg(&stream).unwrap(), vec![0xFF, 0xD8, 1, 2, 3, 0xFF, 0xD9]);
        assert!(extract_jpeg(&[0xFF, 0xD8, 1, 2]).is_none());
    }

    #[test]
    fn flashforge_discovery_parse() {
        let mut buf = vec![0u8; 8];
        buf.extend_from_slice(b"Creator 5 Pro");
        buf.extend_from_slice(&[0u8; 5]);
        buf.extend_from_slice(b"SN1234567890");
        buf.push(0);
        let d = parse_ff_discovery("192.168.1.9", &buf).unwrap();
        assert_eq!(d.serial, "SN1234567890");
        assert_eq!(d.model, "Creator 5 Pro");
        assert!(parse_ff_discovery("x", b"nothing here").is_none());
    }

    #[test]
    fn jpeg_check() {
        assert!(check_jpeg(vec![0xFF, 0xD8, 0, 0]).is_err());
        let mut ok = vec![0xFF, 0xD8];
        ok.extend(vec![1u8; 200]);
        assert!(check_jpeg(ok).is_ok());
    }
}
