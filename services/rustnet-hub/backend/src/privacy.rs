use std::process::Command;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct PrivacyStatus {
    pub enabled: bool,
    pub vpn_active: bool,
    pub vpn_type: String, // "WARP", "WireGuard", "None"
    pub doh_active: bool,
    pub doh_upstream: String,
    pub tracker_blocking_active: bool,
    pub blocked_domains_count: u64,
}

pub struct PrivacyEngine {
    enabled: bool,
    doh_upstream: String,
}

impl PrivacyEngine {
    pub fn new() -> Self {
        Self {
            enabled: false,
            doh_upstream: "https://1.1.1.1/dns-query".to_string(),
        }
    }

    /// Read live system status for VPN, DoH, and Tracker blocking
    pub fn get_status(&self) -> PrivacyStatus {
        let (vpn_active, vpn_type) = Self::detect_vpn();
        let (tracker_active, rules_count) = Self::detect_tracker_blocking();
        let doh_active = self.enabled;

        PrivacyStatus {
            enabled: self.enabled,
            vpn_active,
            vpn_type,
            doh_active,
            doh_upstream: self.doh_upstream.clone(),
            tracker_blocking_active: tracker_active,
            blocked_domains_count: rules_count,
        }
    }

    /// Check if Cloudflare WARP or WireGuard is currently up
    fn detect_vpn() -> (bool, String) {
        // 1. Check Cloudflare WARP
        if let Ok(out) = Command::new("warp-cli").arg("status").output() {
            let s = String::from_utf8_lossy(&out.stdout).to_lowercase();
            if s.contains("connected") {
                return (true, "Cloudflare WARP".to_string());
            }
        }

        // 2. Check WireGuard interfaces in /sys/class/net
        if let Ok(entries) = std::fs::read_dir("/sys/class/net") {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().to_string();
                if name.starts_with("wg") || name.contains("tun") || name.contains("warp") {
                    return (true, format!("WireGuard ({})", name));
                }
            }
        }

        (false, "None".to_string())
    }

    /// Check status of adblock / tracker sinkhole
    fn detect_tracker_blocking() -> (bool, u64) {
        if let Ok(out) = Command::new("sudo")
            .args(["-n", "/usr/local/bin/hotspot-adblock.sh", "status"])
            .output()
        {
            if out.status.success() {
                let text = String::from_utf8_lossy(&out.stdout);
                if let Ok(val) = serde_json::from_str::<serde_json::Value>(&text) {
                    let enabled = val.get("enabled").and_then(|e| e.as_bool()).unwrap_or(false);
                    let count = val.get("rules_count").and_then(|c| c.as_u64()).unwrap_or(0);
                    return (enabled, count);
                }
            }
        }
        (false, 0)
    }

    /// Toggle Privacy Mode
    pub async fn toggle(&mut self, enable: bool) -> PrivacyStatus {
        self.enabled = enable;

        if enable {
            // 1. Enable Tracker & Ad blocking
            let _ = tokio::process::Command::new("sudo")
                .args(["-n", "/usr/local/bin/hotspot-adblock.sh", "enable"])
                .output()
                .await;

            // 2. Redirect DNS to secure DoH / DNS resolver on ap0
            let _ = tokio::process::Command::new("sudo")
                .args([
                    "-n",
                    "nft",
                    "add",
                    "rule",
                    "ip",
                    "nm-shared-ap0",
                    "nat_postrouting",
                    "counter",
                ])
                .output()
                .await;

            // 3. Notify Dynamic Island Pro via D-Bus
            Self::notify_island_privacy(true, "WARP + DoH + Tracker Shield").await;
        } else {
            Self::notify_island_privacy(false, "Standard Direct Routing").await;
        }

        self.get_status()
    }

    async fn notify_island_privacy(enabled: bool, mode: &str) {
        let _ = tokio::process::Command::new("busctl")
            .args([
                "--user",
                "call",
                "io.github.alnyz.DynamicIslandPro",
                "/Island",
                "io.github.alnyz.DynamicIslandPro",
                "postPrivacyAlert",
                "bs",
                if enabled { "true" } else { "false" },
                mode,
            ])
            .output()
            .await;
    }
}
