use crate::fingerprint::{DeviceFingerprint, FingerprintEngine};
use crate::ids::IntrusionDetectionEngine;
use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::net::Ipv4Addr;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ClientDevice {
    pub ip: Ipv4Addr,
    pub mac: String,
    pub hostname: String,
    pub fingerprint: Option<DeviceFingerprint>,
}

#[allow(dead_code)]
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct NatFlow {
    pub client_ip: Ipv4Addr,
    pub client_mac: String,
    pub client_name: String,
    pub client_port: u16,
    pub dst_ip: Ipv4Addr,
    pub dst_port: u16,
    pub protocol: String,
    pub bytes: u64,
}

pub struct AttributionEngine {
    pub clients_by_ip: HashMap<Ipv4Addr, ClientDevice>,
    pub custom_names: HashMap<String, String>,
    pub fingerprinter: FingerprintEngine,
    pub ids: IntrusionDetectionEngine,
}

impl AttributionEngine {
    pub fn new() -> Self {
        let mut engine = Self {
            clients_by_ip: HashMap::new(),
            custom_names: HashMap::new(),
            fingerprinter: FingerprintEngine::new(),
            ids: IntrusionDetectionEngine::new(),
        };
        engine.refresh_custom_names();
        engine.refresh_leases();
        engine
    }

    /// Load user-assigned custom device names from Hotspot Hub's devicenames.json
    pub fn refresh_custom_names(&mut self) {
        let mut candidates = Vec::new();
        if let Ok(home) = std::env::var("HOME") {
            candidates.push(format!("{}/.config/hotspot-hub/devicenames.json", home));
        }
        if let Ok(entries) = std::fs::read_dir("/home") {
            for entry in entries.flatten() {
                let p = entry.path().join(".config/hotspot-hub/devicenames.json");
                if p.is_file() {
                    candidates.push(p.to_string_lossy().to_string());
                }
            }
        }
        candidates.push("/root/.config/hotspot-hub/devicenames.json".to_string());

        for path in candidates {
            if let Ok(file) = File::open(&path) {
                let reader = BufReader::new(file);
                if let Ok(map) = serde_json::from_reader::<_, HashMap<String, String>>(reader) {
                    for (mac, name) in map {
                        let trimmed = name.trim();
                        if !trimmed.is_empty() {
                            self.custom_names.insert(mac.to_lowercase(), trimmed.to_string());
                        }
                    }
                }
            }
        }
    }

    /// Read active ARP table entries on ap0 interface and run IDS checks
    pub fn refresh_arp(&mut self) {
        if let Ok(file) = File::open("/proc/net/arp") {
            let reader = BufReader::new(file);
            for line in reader.lines().flatten().skip(1) {
                let parts: Vec<&str> = line.split_whitespace().collect();
                if parts.len() >= 6 {
                    let ip_str = parts[0];
                    let mac = parts[3].to_lowercase();
                    let device = parts[5];
                    if device == "ap0" && mac != "00:00:00:00:00:00" {
                        if let Ok(ip) = ip_str.parse::<Ipv4Addr>() {
                            // Run IDS check on ARP entry
                            self.ids.inspect_arp_entry(ip, &mac);

                            let custom = self.custom_names.get(&mac).cloned();
                            let hostname = custom.clone().unwrap_or_else(|| "Client Device".into());

                            let fp = self.fingerprinter.fingerprint(
                                &mac,
                                ip_str,
                                &hostname,
                                custom.as_deref(),
                                None,
                                None,
                            );

                            match self.clients_by_ip.get_mut(&ip) {
                                Some(existing) => {
                                    existing.mac = mac.clone();
                                    existing.fingerprint = Some(fp);
                                    if let Some(c) = custom {
                                        existing.hostname = c;
                                    } else if existing.hostname == "Client Device" && hostname != "Client Device" {
                                        existing.hostname = hostname;
                                    }
                                }
                                None => {
                                    self.clients_by_ip.insert(
                                        ip,
                                        ClientDevice {
                                            ip,
                                            mac,
                                            hostname,
                                            fingerprint: Some(fp),
                                        },
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    /// Read active DHCP leases from NetworkManager / dnsmasq and correlate with fingerprinting
    pub fn refresh_leases(&mut self) {
        self.refresh_custom_names();
        self.refresh_arp();

        let lease_paths = [
            "/var/lib/NetworkManager/dnsmasq-ap0.leases",
            "/var/lib/misc/dnsmasq.leases",
        ];

        for path in &lease_paths {
            if let Ok(file) = File::open(path) {
                let reader = BufReader::new(file);
                for line in reader.lines().flatten() {
                    let parts: Vec<&str> = line.split_whitespace().collect();
                    if parts.len() >= 4 {
                        let mac = parts[1].to_lowercase();
                        if let Ok(ip) = parts[2].parse::<Ipv4Addr>() {
                            let custom = self.custom_names.get(&mac).cloned();
                            let raw_hostname = if parts[3] != "*" && !parts[3].is_empty() {
                                parts[3].to_string()
                            } else {
                                "Client Device".into()
                            };

                            let fp = self.fingerprinter.fingerprint(
                                &mac,
                                &ip.to_string(),
                                &raw_hostname,
                                custom.as_deref(),
                                None,
                                None,
                            );

                            let hostname = if let Some(c) = custom {
                                c
                            } else if raw_hostname != "Client Device" {
                                raw_hostname
                            } else {
                                fp.name.clone()
                            };

                            self.clients_by_ip.insert(
                                ip,
                                ClientDevice {
                                    ip,
                                    mac,
                                    hostname,
                                    fingerprint: Some(fp),
                                },
                            );
                        }
                    }
                }
            }
        }
    }

    /// Look up client device by IP address (custom names prioritized)
    pub fn lookup(&self, ip: &Ipv4Addr) -> (String, String) {
        match self.clients_by_ip.get(ip) {
            Some(dev) => {
                let mac = dev.mac.to_lowercase();
                let name = if let Some(custom) = self.custom_names.get(&mac) {
                    custom.clone()
                } else if !dev.hostname.is_empty() && dev.hostname != "Client Device" {
                    dev.hostname.clone()
                } else if let Some(ref fp) = dev.fingerprint {
                    fp.name.clone()
                } else {
                    "Client Device".into()
                };
                (mac, name)
            }
            None => ("Unknown MAC".into(), "Hotspot Client".into()),
        }
    }

    pub fn get_fingerprints(&self) -> Vec<DeviceFingerprint> {
        self.fingerprinter.get_all()
    }
}
