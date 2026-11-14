use std::collections::{HashMap, VecDeque};
use std::net::Ipv4Addr;
use std::time::Instant;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SecurityAlert {
    pub id: String,
    pub timestamp: String,
    pub threat_type: String, // "arp_spoofing", "rogue_dhcp", "dns_hijacking", "port_scan"
    pub severity: String,    // "critical", "warning", "info"
    pub title: String,
    pub details: String,
    pub offending_mac: String,
    pub offending_ip: String,
    pub mitigated: bool,
}

pub struct IntrusionDetectionEngine {
    arp_bindings: HashMap<Ipv4Addr, (String, Instant)>,
    recent_alerts: VecDeque<SecurityAlert>,
    gateway_ip: Ipv4Addr,
    gateway_mac: Option<String>,
}

impl IntrusionDetectionEngine {
    pub fn new() -> Self {
        let gw_ip = "10.42.0.1".parse::<Ipv4Addr>().unwrap();
        let gw_mac = Self::detect_local_ap_mac();
        Self {
            arp_bindings: HashMap::new(),
            recent_alerts: VecDeque::with_capacity(100),
            gateway_ip: gw_ip,
            gateway_mac: gw_mac,
        }
    }

    /// Read ap0 interface hardware address from /sys
    fn detect_local_ap_mac() -> Option<String> {
        let paths = ["/sys/class/net/ap0/address", "/sys/class/net/wlan0/address"];
        for p in paths {
            if let Ok(addr) = std::fs::read_to_string(p) {
                let trimmed = addr.trim().to_lowercase();
                if !trimmed.is_empty() {
                    return Some(trimmed);
                }
            }
        }
        None
    }

    /// Process ARP table entry and detect spoofing / gateway poisoning
    pub fn inspect_arp_entry(&mut self, ip: Ipv4Addr, mac: &str) -> Option<SecurityAlert> {
        let mac_lower = mac.to_lowercase();
        let now = Instant::now();

        // 1. Gateway Poisoning Check: Non-host MAC claiming gateway IP 10.42.0.1
        if ip == self.gateway_ip {
            if let Some(ref my_mac) = self.gateway_mac {
                if &mac_lower != my_mac && mac_lower != "00:00:00:00:00:00" {
                    return Some(self.create_alert(
                        "arp_spoofing",
                        "critical",
                        "Gateway Impersonation (ARP Spoofing)",
                        &format!(
                            "Rogue device {} is advertising gateway IP 10.42.0.1 to intercept traffic!",
                            mac_lower
                        ),
                        &mac_lower,
                        &ip.to_string(),
                    ));
                }
            }
        }

        // 2. Client IP Conflict / MitM Check
        if let Some((existing_mac, last_seen)) = self.arp_bindings.get(&ip) {
            if existing_mac != &mac_lower
                && mac_lower != "00:00:00:00:00:00"
                && existing_mac != "00:00:00:00:00:00"
                && now.duration_since(*last_seen).as_secs() < 300
            {
                let alert = self.create_alert(
                    "arp_spoofing",
                    "critical",
                    "Duplicate IP / ARP Poisoning",
                    &format!(
                        "MAC {} is claiming IP {} previously bound to {}",
                        mac_lower, ip, existing_mac
                    ),
                    &mac_lower,
                    &ip.to_string(),
                );
                return Some(alert);
            }
        }

        self.arp_bindings.insert(ip, (mac_lower, now));
        None
    }

    /// Inspect DHCP packets: Check for rogue DHCP servers offering IP configurations
    #[allow(dead_code)]
    pub fn inspect_dhcp_server(&mut self, src_ip: Ipv4Addr, src_mac: &str) -> Option<SecurityAlert> {
        let mac_lower = src_mac.to_lowercase();
        // Any DHCP server traffic not from our gateway 10.42.0.1 is rogue
        if src_ip != self.gateway_ip {
            return Some(self.create_alert(
                "rogue_dhcp",
                "critical",
                "Rogue DHCP Server Detected",
                &format!(
                    "Unauthorized DHCP server {} ({}) active on hotspot network! Potential Evil Twin.",
                    src_ip, mac_lower
                ),
                &mac_lower,
                &src_ip.to_string(),
            ));
        }
        None
    }

    /// Inspect DNS resolution: Check for DNS hijacking / tampering
    #[allow(dead_code)]
    pub fn inspect_dns_anomaly(
        &mut self,
        client_ip: &str,
        client_mac: &str,
        domain: &str,
        resolved_ip: &str,
    ) -> Option<SecurityAlert> {
        // Flag NXDOMAIN redirection or reserved RFC1918 poisoning of public domains
        let is_public = domain.contains(".com") || domain.contains(".org") || domain.contains(".net") || domain.contains(".io");
        let is_private_ip = resolved_ip.starts_with("10.") || resolved_ip.starts_with("192.168.") || resolved_ip.starts_with("127.");

        if is_public && is_private_ip && !domain.contains("local") && !domain.contains("hotspot") {
            return Some(self.create_alert(
                "dns_hijacking",
                "warning",
                "DNS Rebinding / Hijack Detected",
                &format!(
                    "Query for public domain '{}' resolved to local address {} (requested by {})",
                    domain, resolved_ip, client_ip
                ),
                client_mac,
                client_ip,
            ));
        }
        None
    }

    /// Internal alert builder & dispatcher
    pub fn create_alert(
        &mut self,
        threat_type: &str,
        severity: &str,
        title: &str,
        details: &str,
        mac: &str,
        ip: &str,
    ) -> SecurityAlert {
        let alert = SecurityAlert {
            id: format!("alert-{}", chrono::Utc::now().timestamp_millis()),
            timestamp: chrono::Utc::now().to_rfc3339(),
            threat_type: threat_type.to_string(),
            severity: severity.to_string(),
            title: title.to_string(),
            details: details.to_string(),
            offending_mac: mac.to_string(),
            offending_ip: ip.to_string(),
            mitigated: false,
        };

        // Keep rolling alert log
        if self.recent_alerts.len() >= 100 {
            self.recent_alerts.pop_front();
        }
        self.recent_alerts.push_back(alert.clone());

        // Dispatch alert asynchronously to Dynamic Island Pro via D-Bus
        let threat_clone = threat_type.to_string();
        let title_clone = title.to_string();
        let details_clone = details.to_string();
        let severity_clone = severity.to_string();
        let mac_clone = mac.to_string();

        tokio::spawn(async move {
            Self::notify_dynamic_island(
                &threat_clone,
                &title_clone,
                &details_clone,
                &severity_clone,
                &mac_clone,
            ).await;
        });

        alert
    }

    /// Notify Dynamic Island Pro via D-Bus session bus
    pub async fn notify_dynamic_island(
        threat_type: &str,
        title: &str,
        details: &str,
        severity: &str,
        mac: &str,
    ) {
        // 1. Try busctl to DynamicIslandPro interface
        let _ = tokio::process::Command::new("busctl")
            .args([
                "--user",
                "call",
                "io.github.alnyz.DynamicIslandPro",
                "/Island",
                "io.github.alnyz.DynamicIslandPro",
                "postSecurityAlert",
                "sssss",
                threat_type,
                title,
                details,
                severity,
                mac,
            ])
            .output()
            .await;

        // 2. Fallback to standard freedesktop notifications if severity is critical
        if severity == "critical" {
            let _ = tokio::process::Command::new("notify-send")
                .args([
                    "-u",
                    "critical",
                    "-i",
                    "security-high",
                    &format!("⚠️ Hotspot Security: {}", title),
                    details,
                ])
                .output()
                .await;
        }
    }

    pub fn get_alerts(&self) -> Vec<SecurityAlert> {
        self.recent_alerts.iter().cloned().collect()
    }
}
