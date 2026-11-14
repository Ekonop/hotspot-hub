mod classifier;
mod conntrack;
mod db;
mod fingerprint;
mod ids;
mod nftables;
mod privacy;

use axum::{
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        State,
    },
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use classifier::{EnsembleCoordinator, ModelVote};
use conntrack::AttributionEngine;
use db::RollingDb;
use fingerprint::DeviceFingerprint;
use ids::SecurityAlert;
use nftables::{ClientBandwidth, FlowAccountingEngine, TrafficSummary};
use privacy::{PrivacyEngine, PrivacyStatus};
use std::{collections::HashMap, net::Ipv4Addr, net::SocketAddr, sync::Arc, time::Duration};
use tokio::sync::{broadcast, Mutex};
use tower_http::cors::CorsLayer;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct TrafficRecord {
    pub conn_id: String,
    pub timestamp: String,
    pub client_mac: String,
    pub client_ip: String,
    pub client_name: String,
    pub process: String,
    pub domain: String,
    pub protocol: String,
    pub bandwidth_bps: u64, // Instantaneous throughput speed (bits per second)
    pub total_bytes: u64,   // Total volume transferred on connection (bytes)
    pub category: String,
    pub risk_level: String, // "safe", "low", "warning", "danger"
    pub risk_score: u8,
    pub threat_tags: Vec<String>,
    pub team_verdicts: Vec<ModelVote>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct FlowBatch {
    pub timestamp: String,
    pub iface_bps: u64,
    pub iface_rx_bps: u64,
    pub iface_tx_bps: u64,
    pub ads_restricted: u64,
    pub data_saved_bytes: u64,
    pub records: Vec<TrafficRecord>,
    pub devices: Vec<DeviceFingerprint>,
    pub top_talkers: Vec<ClientBandwidth>,
    pub security_alerts: Vec<SecurityAlert>,
    pub privacy_status: PrivacyStatus,
}

fn read_ap0_bytes() -> (u64, u64) {
    if let Ok(content) = std::fs::read_to_string("/proc/net/dev") {
        for line in content.lines() {
            if line.contains("ap0:") {
                let parts: Vec<&str> = line.split_whitespace().collect();
                if parts.len() >= 10 {
                    let rx = parts[1].parse::<u64>().unwrap_or(0);
                    let tx = parts[9].parse::<u64>().unwrap_or(0);
                    return (rx, tx);
                }
            }
        }
    }
    (0, 0)
}

#[derive(Debug, serde::Deserialize)]
pub struct BlockRequest {
    pub mac: String,
}

#[derive(Debug, serde::Deserialize)]
pub struct SinkholeRequest {
    pub domain: String,
}

#[derive(Debug, serde::Deserialize)]
pub struct MangleRuleRequest {
    pub rule: String,
    pub enable: bool,
}

#[derive(Debug, serde::Deserialize)]
pub struct FlowKillRequest {
    pub client_ip: String,
    pub target_ip: String,
}

#[derive(Debug, serde::Deserialize)]
pub struct PrivacyToggleReq {
    pub enabled: bool,
}

struct AppState {
    tx: broadcast::Sender<String>,
    engine: Arc<Mutex<AttributionEngine>>,
    db: Arc<RollingDb>,
    flow_accounting: Arc<Mutex<FlowAccountingEngine>>,
    privacy: Arc<Mutex<PrivacyEngine>>,
}

#[tokio::main]
async fn main() {
    let (tx, _rx) = broadcast::channel::<String>(2000);
    let engine = Arc::new(Mutex::new(AttributionEngine::new()));
    let db = Arc::new(
        RollingDb::new("/tmp/hotspot_traffic.db").expect("Failed to initialize SQLite rolling database"),
    );
    let flow_accounting = Arc::new(Mutex::new(FlowAccountingEngine::new()));
    let privacy = Arc::new(Mutex::new(PrivacyEngine::new()));

    FlowAccountingEngine::ensure_nftables_accounting().await;

    let state = Arc::new(AppState {
        tx: tx.clone(),
        engine: engine.clone(),
        db: db.clone(),
        flow_accounting: flow_accounting.clone(),
        privacy: privacy.clone(),
    });

    // 1. Spawning RustNet supervisor in background
    let tx_clone = tx.clone();
    let engine_clone = engine.clone();
    let db_clone = db.clone();
    let acct_clone = flow_accounting.clone();
    let priv_clone = privacy.clone();

    tokio::spawn(async move {
        run_rustnet_supervisor(tx_clone, engine_clone, db_clone, acct_clone, priv_clone).await;
    });

    // 2. Background database pruning task (every 5 minutes)
    let db_prune = db.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(300)).await;
            db_prune.prune_older_than_1h();
        }
    });

    // 3. API & WebSocket Router
    let app = Router::new()
        .route("/", get(|| async { axum::response::Html(include_str!("../../frontend/index.html")) }))
        .route("/wpad.dat", get(wpad_handler))
        .route("/proxy.pac", get(wpad_handler))
        .route("/ws", get(ws_handler))
        .route("/api/export/pcapng", post(export_pcapng))
        .route("/api/clients/block", post(block_client))
        .route("/api/threats/sinkhole", post(sinkhole_domain))
        .route("/api/mangle/status", get(mangle_status))
        .route("/api/mangle/toggle", post(mangle_toggle))
        .route("/api/flows/kill", post(flow_kill))
        .route("/api/adblock/status", get(adblock_status))
        .route("/api/adblock/toggle", post(adblock_toggle))
        .route("/api/adblock/update", post(adblock_update))
        // Network Intelligence endpoints
        .route("/api/devices", get(get_devices))
        .route("/api/traffic/summary", get(get_traffic_summary))
        .route("/api/ids/alerts", get(get_ids_alerts))
        .route("/api/ids/test-spoof", post(trigger_test_spoof))
        .route("/api/privacy/status", get(get_privacy_status))
        .route("/api/privacy/toggle", post(toggle_privacy))
        .route("/api/health", get(|| async { Json(serde_json::json!({"status": "ok", "service": "rustnet-hub"})) }))
        .layer(CorsLayer::permissive())
        .with_state(state);

    let addr = SocketAddr::from(([0, 0, 0, 0], 9090));
    println!("🚀 RustNet Hub Bridge running at http://{}", addr);
    let listener = tokio::net::TcpListener::bind(addr).await.unwrap();
    axum::serve(listener, app).await.unwrap();
}

async fn ws_handler(
    ws: WebSocketUpgrade,
    State(state): State<Arc<AppState>>,
) -> impl IntoResponse {
    ws.on_upgrade(|socket| handle_socket(socket, state))
}

async fn handle_socket(mut socket: WebSocket, state: Arc<AppState>) {
    let mut rx = state.tx.subscribe();
    while let Ok(msg) = rx.recv().await {
        if socket.send(Message::Text(msg.into())).await.is_err() {
            break;
        }
    }
}

/// Spawns and supervises `sudo -n rustnet --headless --output jsonl -i ap0 --no-localhost -r 500`
async fn run_rustnet_supervisor(
    tx: broadcast::Sender<String>,
    engine: Arc<Mutex<AttributionEngine>>,
    db: Arc<RollingDb>,
    flow_accounting: Arc<Mutex<FlowAccountingEngine>>,
    privacy: Arc<Mutex<PrivacyEngine>>,
) {
    loop {
        println!("📡 Launching supervised RustNet daemon on interface ap0...");
        let child = tokio::process::Command::new("sudo")
            .args([
                "-n",
                "rustnet",
                "--headless",
                "--output",
                "jsonl",
                "-i",
                "ap0",
                "--no-localhost",
                "-r",
                "500",
            ])
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn();

        match child {
            Ok(mut proc) => {
                use tokio::io::{AsyncBufReadExt, BufReader};
                let mut conn_rate_map: std::collections::HashMap<String, (u64, f64, std::time::Instant)> = std::collections::HashMap::new();
                let (mut last_ap0_rx, mut last_ap0_tx) = read_ap0_bytes();
                let mut last_ap0_time = std::time::Instant::now();

                if let Some(stdout) = proc.stdout.take() {
                    let mut reader = BufReader::new(stdout).lines();
                    while let Ok(Some(line)) = reader.next_line().await {
                        // Parse JSON snapshot from RustNet
                        if let Ok(val) = serde_json::from_str::<serde_json::Value>(&line) {
                            if let Some(conns) = val.get("connections").and_then(|c| c.as_array()) {
                                let mut eng = engine.lock().await;
                                eng.refresh_leases();

                                let mut batch_records = Vec::new();
                                let mut client_ip_map: HashMap<Ipv4Addr, (String, String)> = HashMap::new();

                                for conn in conns {
                                    let conn_id = conn.get("id").and_then(|i| i.as_str()).unwrap_or("").to_string();
                                    let protocol = conn.get("protocol").and_then(|p| p.as_str()).unwrap_or("TCP");
                                    let local_ip_str = conn.get("local").and_then(|l| l.get("ip")).and_then(|i| i.as_str()).unwrap_or("");
                                    let remote_ip_str = conn.get("remote").and_then(|r| r.get("ip")).and_then(|i| i.as_str()).unwrap_or("");
                                    let local_port = conn.get("local").and_then(|l| l.get("port")).and_then(|p| p.as_u64()).unwrap_or(0);
                                    let remote_port = conn.get("remote").and_then(|r| r.get("port")).and_then(|p| p.as_u64()).unwrap_or(0);
                                    let service = conn.get("service").and_then(|s| s.as_str()).unwrap_or("");
                                    let app = conn.get("application").and_then(|a| a.as_str()).unwrap_or("");

                                    // Identify if local or remote is the hotspot client (10.42.0.x)
                                    let (client_ip_str, dst_str, dst_port) = if local_ip_str.starts_with("10.42.0.") {
                                        (local_ip_str, format!("{}:{}", remote_ip_str, remote_port), remote_port)
                                    } else if remote_ip_str.starts_with("10.42.0.") {
                                        (remote_ip_str, format!("{}:{}", local_ip_str, local_port), local_port)
                                    } else {
                                        continue;
                                    };

                                    let (mac, name) = if let Ok(ip) = client_ip_str.parse::<Ipv4Addr>() {
                                        let res = eng.lookup(&ip);
                                        client_ip_map.insert(ip, res.clone());
                                        res
                                    } else {
                                        ("Unknown MAC".into(), "Client".into())
                                    };

                                    let bytes_sent = conn.get("traffic").and_then(|t| t.get("bytes_sent")).and_then(|b| b.as_u64()).unwrap_or(0);
                                    let bytes_recv = conn.get("traffic").and_then(|t| t.get("bytes_received")).and_then(|b| b.as_u64()).unwrap_or(0);
                                    let total_bytes = bytes_sent + bytes_recv;

                                    let out_rate = conn.get("traffic").and_then(|t| t.get("outgoing_bytes_per_second")).and_then(|r| r.as_f64()).unwrap_or(0.0);
                                    let in_rate = conn.get("traffic").and_then(|t| t.get("incoming_bytes_per_second")).and_then(|r| r.as_f64()).unwrap_or(0.0);

                                    let now_inst = std::time::Instant::now();
                                    let rate_bytes_sec = if (out_rate + in_rate) > 0.0 {
                                        out_rate + in_rate
                                    } else if let Some((prev_b, prev_rate, prev_t)) = conn_rate_map.get(&conn_id) {
                                        let dt = now_inst.duration_since(*prev_t).as_secs_f64();
                                        if dt > 0.0 && total_bytes > *prev_b {
                                            (total_bytes - *prev_b) as f64 / dt
                                        } else if dt < 3.0 && *prev_rate > 0.0 {
                                            *prev_rate * 0.85
                                        } else {
                                            0.0
                                        }
                                    } else {
                                        total_bytes as f64 / 0.5
                                    };

                                    if !conn_id.is_empty() {
                                        conn_rate_map.insert(conn_id.clone(), (total_bytes, rate_bytes_sec, now_inst));
                                    }

                                    if conn_rate_map.len() > 3000 {
                                        conn_rate_map.retain(|_, (_, _, t)| now_inst.duration_since(*t).as_secs() < 60);
                                    }

                                    let process_name = if let Some(proc) = conn.get("process").and_then(|p| p.get("name")).and_then(|n| n.as_str()) {
                                        proc.to_string()
                                    } else if !app.is_empty() {
                                        app.to_string()
                                    } else if !service.is_empty() {
                                        service.to_string()
                                    } else {
                                        "NAT Forward".to_string()
                                    };

                                    let domain = if let Some(h) = conn.get("hostname").and_then(|h| h.as_str()) {
                                        h.to_string()
                                    } else {
                                        dst_str
                                    };

                                    // Run the Team of Classifiers on this flow
                                    let ensemble = EnsembleCoordinator::classify(&domain, dst_port as u16, protocol, rate_bytes_sec);

                                    let now_str = chrono::Utc::now().to_rfc3339();
                                    let record = TrafficRecord {
                                        conn_id: conn_id.clone(),
                                        timestamp: now_str.clone(),
                                        client_mac: mac,
                                        client_ip: client_ip_str.to_string(),
                                        client_name: name,
                                        process: process_name,
                                        domain,
                                        protocol: protocol.to_string(),
                                        bandwidth_bps: (rate_bytes_sec * 8.0) as u64,
                                        total_bytes,
                                        category: ensemble.category,
                                        risk_level: ensemble.risk_level,
                                        risk_score: ensemble.risk_score,
                                        threat_tags: ensemble.threat_tags.clone(),
                                        team_verdicts: ensemble.team_verdicts,
                                    };

                                    let tags_joined = ensemble.threat_tags.join(", ");
                                    db.insert(
                                        &record.timestamp,
                                        &record.client_mac,
                                        &record.client_ip,
                                        &record.client_name,
                                        &record.process,
                                        &record.domain,
                                        &record.protocol,
                                        record.bandwidth_bps,
                                        &record.category,
                                        &record.risk_level,
                                        record.risk_score,
                                        &tags_joined,
                                    );

                                    let dom_lower = record.domain.to_lowercase();
                                    let is_ad = record.category == "Telemetry & Ads"
                                        || dom_lower.contains("doubleclick")
                                        || dom_lower.contains("googlesyndication")
                                        || dom_lower.contains("googleadservices")
                                        || dom_lower.contains("adservice")
                                        || dom_lower.contains("criteo")
                                        || dom_lower.contains("taboola");
                                    if is_ad {
                                        let is_video = dom_lower.contains("googlevideo")
                                            || dom_lower.contains("youtube")
                                            || dom_lower.contains("tiktok")
                                            || dom_lower.contains("unityads")
                                            || dom_lower.contains("applovin");
                                        db.record_ad_restriction(is_video);
                                    }

                                    batch_records.push(record);
                                }

                                // Compute real kernel interface throughput on ap0
                                let now_inst = std::time::Instant::now();
                                let (cur_rx, cur_tx) = read_ap0_bytes();
                                let dt_iface = now_inst.duration_since(last_ap0_time).as_secs_f64();

                                let (iface_rx_rate, iface_tx_rate) = if dt_iface > 0.0 && cur_rx >= last_ap0_rx && cur_tx >= last_ap0_tx {
                                    ((cur_rx - last_ap0_rx) as f64 / dt_iface, (cur_tx - last_ap0_tx) as f64 / dt_iface)
                                } else {
                                    (0.0, 0.0)
                                };

                                last_ap0_rx = cur_rx;
                                last_ap0_tx = cur_tx;
                                last_ap0_time = now_inst;

                                let iface_bps = ((iface_rx_rate + iface_tx_rate) * 8.0) as u64;
                                let iface_rx_bps = (iface_rx_rate * 8.0) as u64;
                                let iface_tx_bps = (iface_tx_rate * 8.0) as u64;
                                let (ads_restricted, data_saved_bytes) = db.get_adblock_stats();

                                // Flow accounting & top talkers
                                let mut acct = flow_accounting.lock().await;
                                let traffic_sum = acct.collect_traffic_summary(&client_ip_map);

                                // Fingerprinted devices & IDS alerts
                                let devices = eng.get_fingerprints();
                                let security_alerts = eng.ids.get_alerts();
                                let privacy_status = privacy.lock().await.get_status();

                                let batch = FlowBatch {
                                    timestamp: chrono::Utc::now().to_rfc3339(),
                                    iface_bps,
                                    iface_rx_bps,
                                    iface_tx_bps,
                                    ads_restricted,
                                    data_saved_bytes,
                                    records: batch_records,
                                    devices,
                                    top_talkers: traffic_sum.top_talkers,
                                    security_alerts,
                                    privacy_status,
                                };

                                if let Ok(json_str) = serde_json::to_string(&batch) {
                                    let _ = tx.send(json_str);
                                }
                            }
                        }
                    }
                }
                let _ = proc.wait().await;
            }
            Err(e) => {
                eprintln!("⚠️ Error executing rustnet via sudo: {}. Retrying in 3s...", e);
                tokio::time::sleep(Duration::from_secs(3)).await;
            }
        }
    }
}

// ── Network Intelligence Handlers ────────────────────────────────────

async fn get_devices(State(state): State<Arc<AppState>>) -> Json<Vec<DeviceFingerprint>> {
    let eng = state.engine.lock().await;
    Json(eng.get_fingerprints())
}

async fn get_traffic_summary(State(state): State<Arc<AppState>>) -> Json<TrafficSummary> {
    let eng = state.engine.lock().await;
    let mut client_ip_map: HashMap<Ipv4Addr, (String, String)> = HashMap::new();
    for (ip, dev) in &eng.clients_by_ip {
        client_ip_map.insert(*ip, (dev.mac.clone(), dev.hostname.clone()));
    }
    let mut acct = state.flow_accounting.lock().await;
    Json(acct.collect_traffic_summary(&client_ip_map))
}

async fn get_ids_alerts(State(state): State<Arc<AppState>>) -> Json<Vec<SecurityAlert>> {
    let eng = state.engine.lock().await;
    Json(eng.ids.get_alerts())
}

async fn trigger_test_spoof(State(state): State<Arc<AppState>>) -> Json<SecurityAlert> {
    let mut eng = state.engine.lock().await;
    let alert = eng.ids.create_alert(
        "arp_spoofing",
        "critical",
        "Gateway Impersonation (Simulated Test)",
        "Rogue device b8:27:eb:11:22:33 is broadcasting gateway IP 10.42.0.1",
        "b8:27:eb:11:22:33",
        "10.42.0.1",
    );
    Json(alert)
}

async fn get_privacy_status(State(state): State<Arc<AppState>>) -> Json<PrivacyStatus> {
    let priv_eng = state.privacy.lock().await;
    Json(priv_eng.get_status())
}

async fn toggle_privacy(
    State(state): State<Arc<AppState>>,
    Json(payload): Json<PrivacyToggleReq>,
) -> Json<PrivacyStatus> {
    let mut priv_eng = state.privacy.lock().await;
    let res = priv_eng.toggle(payload.enabled).await;
    Json(res)
}

// ── Existing Inspection & Block Handlers ──────────────────────────────

/// Trigger an annotated PCAPNG capture via RustNet
async fn export_pcapng() -> Response {
    let filename = format!("/tmp/hotspot-capture-{}.pcapng", chrono::Utc::now().timestamp());
    let _ = tokio::process::Command::new("sudo")
        .args([
            "-n",
            "rustnet",
            "--pcapng-export",
            &filename,
            "--duration",
            "5",
            "-i",
            "ap0",
            "--headless",
        ])
        .output()
        .await;

    if std::path::Path::new(&filename).exists() {
        if let Ok(bytes) = tokio::fs::read(&filename).await {
            let _ = tokio::fs::remove_file(&filename).await;
            return (
                [
                    (axum::http::header::CONTENT_TYPE, "application/vnd.tcpdump.pcap"),
                    (axum::http::header::CONTENT_DISPOSITION, "attachment; filename=\"hotspot_capture.pcapng\""),
                ],
                bytes,
            ).into_response();
        }
    }

    Json(serde_json::json!({"status": "error", "message": "Failed to capture PCAPNG"})).into_response()
}

/// Block a malicious or offending client MAC address
async fn block_client(Json(payload): Json<BlockRequest>) -> Response {
    let mac = payload.mac.trim().to_lowercase();
    if mac.is_empty() || mac.len() != 17 {
        return Json(serde_json::json!({"status": "error", "message": "Invalid MAC address"})).into_response();
    }

    println!("🚨 Initiating Emergency Client Block for: {}", mac);

    // 1. Kick device off the access point immediately
    let _ = tokio::process::Command::new("sudo")
        .args(["-n", "iw", "dev", "ap0", "station", "del", &mac])
        .output()
        .await;

    // 2. Persist to Hotspot Hub blocked MACs
    let config_dir = std::path::PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/home/vansh".into()))
        .join(".config/hotspot-hub");
    let blocked_path = config_dir.join("blocked_macs.json");

    let mut list: Vec<String> = if let Ok(data) = tokio::fs::read_to_string(&blocked_path).await {
        serde_json::from_str(&data).unwrap_or_default()
    } else {
        Vec::new()
    };

    if !list.contains(&mac) {
        list.push(mac.clone());
        let _ = tokio::fs::create_dir_all(&config_dir).await;
        if let Ok(serialized) = serde_json::to_string_pretty(&list) {
            let _ = tokio::fs::write(&blocked_path, serialized).await;
        }
    }

    Json(serde_json::json!({
        "status": "success",
        "message": format!("Client {} kicked and permanently blocked.", mac)
    })).into_response()
}

/// Sinkhole a malicious C2 / tracking domain via dnsmasq
async fn sinkhole_domain(Json(payload): Json<SinkholeRequest>) -> Response {
    let domain = payload.domain.trim().to_lowercase();
    if domain.is_empty() {
        return Json(serde_json::json!({"status": "error", "message": "Invalid domain"})).into_response();
    }

    println!("🛡️ Adding domain to dnsmasq sinkhole: {}", domain);
    let output = tokio::process::Command::new("sudo")
        .args(["-n", "/usr/local/bin/hotspot-adblock.sh", "add", &domain])
        .output()
        .await;

    match output {
        Ok(out) if out.status.success() => Json(serde_json::json!({
            "status": "success",
            "message": format!("Domain {} sinkholed via dnsmasq.", domain)
        })).into_response(),
        _ => Json(serde_json::json!({
            "status": "error",
            "message": "Failed to sinkhole domain."
        })).into_response(),
    }
}

use std::sync::atomic::{AtomicBool, Ordering};

static MANGLE_TTL: AtomicBool = AtomicBool::new(false);
static MANGLE_MSS: AtomicBool = AtomicBool::new(false);
static MANGLE_QOS: AtomicBool = AtomicBool::new(false);
static MANGLE_HTTP: AtomicBool = AtomicBool::new(false);

async fn mangle_status() -> Response {
    let mut ttl_active = MANGLE_TTL.load(Ordering::Relaxed);
    let mut mss_active = MANGLE_MSS.load(Ordering::Relaxed);
    let mut qos_active = MANGLE_QOS.load(Ordering::Relaxed);
    let mut http_active = MANGLE_HTTP.load(Ordering::Relaxed);

    // Check TTL mangle rule from iptables if available
    if let Ok(out) = tokio::process::Command::new("iptables").args(&["-t", "mangle", "-S", "POSTROUTING"]).output().await {
        if out.status.success() {
            let s = String::from_utf8_lossy(&out.stdout);
            ttl_active = s.contains("--ttl-set 64");
            MANGLE_TTL.store(ttl_active, Ordering::Relaxed);
        }
    }

    // Check TCP MSS clamping and DSCP rules
    if let Ok(out) = tokio::process::Command::new("iptables").args(&["-t", "mangle", "-S", "FORWARD"]).output().await {
        if out.status.success() {
            let s = String::from_utf8_lossy(&out.stdout);
            mss_active = s.contains("--clamp-mss-to-pmtu");
            qos_active = s.contains("--set-dscp 0x2e") || s.contains("--set-dscp 46");
            MANGLE_MSS.store(mss_active, Ordering::Relaxed);
            MANGLE_QOS.store(qos_active, Ordering::Relaxed);
        }
    }

    // Check Privoxy HTTP header sanitizer
    let user_action = "/etc/privoxy/user.action";
    if let Ok(content) = tokio::fs::read_to_string(user_action).await {
        http_active = content.contains("Hotspot Hub Privacy Header Mangle");
        MANGLE_HTTP.store(http_active, Ordering::Relaxed);
    }

    Json(serde_json::json!({
        "ttl_cloak": ttl_active,
        "mss_clamp": mss_active,
        "qos_tag": qos_active,
        "dscp_qos": qos_active,
        "http_clean": http_active,
        "http_sanitize": http_active,
    })).into_response()
}

async fn mangle_toggle(Json(payload): Json<MangleRuleRequest>) -> Response {
    let rule_name = payload.rule.as_str();

    match rule_name {
        "ttl_cloak" => {
            MANGLE_TTL.store(payload.enable, Ordering::Relaxed);
            let _ = tokio::process::Command::new("iptables")
                .args(&["-t", "mangle", "-D", "POSTROUTING", "-o", "wlan0", "-j", "TTL", "--ttl-set", "64"])
                .output().await;
            if payload.enable {
                let _ = tokio::process::Command::new("iptables")
                    .args(&["-t", "mangle", "-A", "POSTROUTING", "-o", "wlan0", "-j", "TTL", "--ttl-set", "64"])
                    .output().await;
            }
        }
        "mss_clamp" => {
            MANGLE_MSS.store(payload.enable, Ordering::Relaxed);
            let _ = tokio::process::Command::new("iptables")
                .args(&["-t", "mangle", "-D", "FORWARD", "-p", "tcp", "--tcp-flags", "SYN,RST", "SYN", "-j", "TCPMSS", "--clamp-mss-to-pmtu"])
                .output().await;
            if payload.enable {
                let _ = tokio::process::Command::new("iptables")
                    .args(&["-t", "mangle", "-A", "FORWARD", "-p", "tcp", "--tcp-flags", "SYN,RST", "SYN", "-j", "TCPMSS", "--clamp-mss-to-pmtu"])
                    .output().await;
            }
        }
        "qos_tag" | "dscp_qos" => {
            MANGLE_QOS.store(payload.enable, Ordering::Relaxed);
            let _ = tokio::process::Command::new("iptables")
                .args(&["-t", "mangle", "-D", "FORWARD", "-o", "wlan0", "-j", "DSCP", "--set-dscp", "46"])
                .output().await;
            if payload.enable {
                let _ = tokio::process::Command::new("iptables")
                    .args(&["-t", "mangle", "-A", "FORWARD", "-o", "wlan0", "-j", "DSCP", "--set-dscp", "46"])
                    .output().await;
            }
        }
        "http_clean" | "http_sanitize" => {
            MANGLE_HTTP.store(payload.enable, Ordering::Relaxed);
            let user_action = "/etc/privoxy/user.action";
            if let Ok(mut content) = tokio::fs::read_to_string(user_action).await {
                let block = "\n# Hotspot Hub Privacy Header Mangle\n{ +hide-user-agent{HotspotHub/PrivacyClient} +hide-referrer{conditional-forge} }\n/\n";
                if payload.enable {
                    if !content.contains("Hotspot Hub Privacy Header Mangle") {
                        content.push_str(block);
                        let _ = tokio::fs::write(user_action, content).await;
                    }
                } else {
                    let cleaned = content.replace(block, "");
                    let _ = tokio::fs::write(user_action, cleaned).await;
                }
                let _ = tokio::process::Command::new("systemctl")
                    .args(&["restart", "privoxy.service"])
                    .output().await;
            }
        }
        _ => return Json(serde_json::json!({"status": "error", "message": "Unknown rule"})).into_response(),
    }

    mangle_status().await
}

async fn flow_kill(Json(payload): Json<FlowKillRequest>) -> Response {
    let client_ip = payload.client_ip.trim();
    let target_ip = payload.target_ip.trim();

    if client_ip.is_empty() || target_ip.is_empty() {
        return Json(serde_json::json!({"status": "error", "message": "Invalid IP address"})).into_response();
    }

    // Inject TCP RST via iptables REJECT
    let _ = tokio::process::Command::new("iptables")
        .args(&["-I", "FORWARD", "1", "-s", client_ip, "-d", target_ip, "-p", "tcp", "-j", "REJECT", "--reject-with", "tcp-reset"])
        .output().await;
    let _ = tokio::process::Command::new("iptables")
        .args(&["-I", "FORWARD", "1", "-s", target_ip, "-d", client_ip, "-p", "tcp", "-j", "REJECT", "--reject-with", "tcp-reset"])
        .output().await;

    let c_ip = client_ip.to_string();
    let t_ip = target_ip.to_string();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(2)).await;
        let _ = tokio::process::Command::new("iptables")
            .args(&["-D", "FORWARD", "-s", &c_ip, "-d", &t_ip, "-p", "tcp", "-j", "REJECT", "--reject-with", "tcp-reset"])
            .output().await;
        let _ = tokio::process::Command::new("iptables")
            .args(&["-D", "FORWARD", "-s", &t_ip, "-d", &c_ip, "-p", "tcp", "-j", "REJECT", "--reject-with", "tcp-reset"])
            .output().await;
    });

    Json(serde_json::json!({
        "status": "success",
        "message": format!("TCP RST injected. Flow terminated between {} and {}", client_ip, target_ip)
    })).into_response()
}

async fn wpad_handler() -> impl IntoResponse {
    (
        [(axum::http::header::CONTENT_TYPE, "application/x-ns-proxy-autoconfig")],
        r#"function FindProxyForURL(url, host) {
    if (isPlainHostName(host) ||
        shExpMatch(host, "*.local") ||
        isInNet(dnsResolve(host), "10.0.0.0", "255.0.0.0") ||
        isInNet(dnsResolve(host), "172.16.0.0", "255.240.0.0") ||
        isInNet(dnsResolve(host), "192.168.0.0", "255.255.0.0") ||
        isInNet(dnsResolve(host), "127.0.0.0", "255.0.0.0")) {
        return "DIRECT";
    }
    return "PROXY 10.42.0.1:8118; DIRECT";
}"#,
    )
}

async fn adblock_status(State(state): State<Arc<AppState>>) -> Response {
    let output = tokio::process::Command::new("/usr/local/bin/hotspot-adblock.sh")
        .arg("status")
        .output()
        .await;
    let (ads_restricted, data_saved_bytes) = state.db.get_adblock_stats();
    match output {
        Ok(out) => {
            let s = String::from_utf8_lossy(&out.stdout).to_string();
            let mut val = serde_json::from_str::<serde_json::Value>(&s).unwrap_or(serde_json::json!({"enabled": false}));
            if let Some(obj) = val.as_object_mut() {
                obj.insert("ads_restricted".into(), serde_json::json!(ads_restricted));
                obj.insert("data_saved_bytes".into(), serde_json::json!(data_saved_bytes));
            }
            Json(val).into_response()
        }
        Err(_) => Json(serde_json::json!({
            "enabled": false,
            "ads_restricted": ads_restricted,
            "data_saved_bytes": data_saved_bytes,
            "error": "status check failed"
        })).into_response(),
    }
}

#[derive(Debug, serde::Deserialize)]
pub struct AdblockToggleReq {
    pub enabled: bool,
}

async fn adblock_toggle(
    State(state): State<Arc<AppState>>,
    Json(payload): Json<AdblockToggleReq>,
) -> Response {
    let arg = if payload.enabled { "enable" } else { "disable" };
    let _ = tokio::process::Command::new("sudo")
        .arg("-n")
        .arg("/usr/local/bin/hotspot-adblock.sh")
        .arg(arg)
        .output()
        .await;
    adblock_status(State(state)).await
}

async fn adblock_update(State(state): State<Arc<AppState>>) -> Response {
    let _ = tokio::process::Command::new("sudo")
        .arg("-n")
        .arg("/usr/local/bin/hotspot-adblock.sh")
        .arg("update")
        .output()
        .await;
    adblock_status(State(state)).await
}
