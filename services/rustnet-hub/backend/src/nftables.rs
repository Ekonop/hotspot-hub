use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::net::Ipv4Addr;
use std::time::Instant;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ClientBandwidth {
    pub mac: String,
    pub ip: String,
    pub name: String,
    pub rx_bps: u64,
    pub tx_bps: u64,
    pub total_bytes: u64,
    pub active_flows: u32,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct TrafficSummary {
    pub total_bps: u64,
    pub rx_bps: u64,
    pub tx_bps: u64,
    pub top_talkers: Vec<ClientBandwidth>,
    pub protocol_distribution: HashMap<String, u64>,
    pub category_distribution: HashMap<String, u64>,
}

pub struct FlowAccountingEngine {
    last_poll: Instant,
    client_byte_history: HashMap<Ipv4Addr, (u64, u64, Instant)>, // (rx_bytes, tx_bytes, time)
}

impl FlowAccountingEngine {
    pub fn new() -> Self {
        Self {
            last_poll: Instant::now(),
            client_byte_history: HashMap::new(),
        }
    }

    /// Ensure kernel nftables accounting table exists
    pub async fn ensure_nftables_accounting() {
        let check = tokio::process::Command::new("sudo")
            .args(["-n", "nft", "list", "table", "inet", "hotspot_acct"])
            .output()
            .await;

        let needs_setup = match check {
            Ok(out) => !out.status.success(),
            Err(_) => true,
        };

        if needs_setup {
            let ruleset = "table inet hotspot_acct {\n    chain forward_acct {\n        type filter hook forward priority -5; policy accept;\n        iifname \"ap0\" ip saddr 10.42.0.0/24 counter\n        oifname \"ap0\" ip daddr 10.42.0.0/24 counter\n    }\n}\n";
            let child = tokio::process::Command::new("sudo")
                .args(["-n", "nft", "-f", "-"])
                .stdin(std::process::Stdio::piped())
                .spawn();
            if let Ok(mut c) = child {
                if let Some(mut stdin) = c.stdin.take() {
                    use tokio::io::AsyncWriteExt;
                    let _ = stdin.write_all(ruleset.as_bytes()).await;
                }
            }
        }
    }

    /// Read nf_conntrack to aggregate per-client bandwidth and active flows
    pub fn collect_traffic_summary(
        &mut self,
        clients: &HashMap<Ipv4Addr, (String, String)>, // ip -> (mac, name)
    ) -> TrafficSummary {
        let now = Instant::now();
        let mut client_flows: HashMap<Ipv4Addr, (u64, u64, u32)> = HashMap::new(); // rx, tx, flow_count
        let mut proto_dist: HashMap<String, u64> = HashMap::new();

        if let Ok(file) = File::open("/proc/net/nf_conntrack") {
            let reader = BufReader::new(file);
            for line in reader.lines().flatten() {
                if !line.contains("10.42.0.") {
                    continue;
                }

                let mut client_ip: Option<Ipv4Addr> = None;
                let mut is_tx = false;
                let mut bytes = 0u64;
                let mut proto = "TCP".to_string();

                if line.contains("udp") {
                    proto = "UDP".to_string();
                } else if line.contains("icmp") {
                    proto = "ICMP".to_string();
                }

                for token in line.split_whitespace() {
                    if token.starts_with("src=10.42.0.") && client_ip.is_none() {
                        if let Ok(ip) = token[4..].parse::<Ipv4Addr>() {
                            client_ip = Some(ip);
                            is_tx = true;
                        }
                    } else if token.starts_with("dst=10.42.0.") && client_ip.is_none() {
                        if let Ok(ip) = token[4..].parse::<Ipv4Addr>() {
                            client_ip = Some(ip);
                            is_tx = false;
                        }
                    } else if token.starts_with("bytes=") {
                        let b = token[6..].parse::<u64>().unwrap_or(0);
                        bytes = bytes.max(b);
                    }
                }

                if let Some(ip) = client_ip {
                    let entry = client_flows.entry(ip).or_insert((0, 0, 0));
                    if is_tx {
                        entry.1 += bytes;
                    } else {
                        entry.0 += bytes;
                    }
                    entry.2 += 1;

                    *proto_dist.entry(proto).or_insert(0) += bytes;
                }
            }
        }

        let mut top_talkers = Vec::new();
        let mut total_rx_bps = 0u64;
        let mut total_tx_bps = 0u64;

        for (ip, (mac, name)) in clients {
            let (cur_rx, cur_tx, flows) = client_flows.get(ip).copied().unwrap_or((0, 0, 0));

            let (rx_bps, tx_bps) = if let Some((prev_rx, prev_tx, prev_t)) = self.client_byte_history.get(ip) {
                let dt = now.duration_since(*prev_t).as_secs_f64();
                if dt > 0.0 {
                    let drx = cur_rx.saturating_sub(*prev_rx);
                    let dtx = cur_tx.saturating_sub(*prev_tx);
                    (((drx as f64 / dt) * 8.0) as u64, ((dtx as f64 / dt) * 8.0) as u64)
                } else {
                    (0, 0)
                }
            } else {
                (0, 0)
            };

            self.client_byte_history.insert(*ip, (cur_rx, cur_tx, now));

            total_rx_bps += rx_bps;
            total_tx_bps += tx_bps;

            top_talkers.push(ClientBandwidth {
                mac: mac.clone(),
                ip: ip.to_string(),
                name: name.clone(),
                rx_bps,
                tx_bps,
                total_bytes: cur_rx + cur_tx,
                active_flows: flows,
            });
        }

        // Sort top talkers descending by throughput
        top_talkers.sort_by(|a, b| (b.rx_bps + b.tx_bps).cmp(&(a.rx_bps + a.tx_bps)));

        self.last_poll = now;

        TrafficSummary {
            total_bps: total_rx_bps + total_tx_bps,
            rx_bps: total_rx_bps,
            tx_bps: total_tx_bps,
            top_talkers,
            protocol_distribution: proto_dist,
            category_distribution: HashMap::new(),
        }
    }
}
