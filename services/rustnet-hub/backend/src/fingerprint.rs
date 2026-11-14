use std::collections::HashMap;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct DeviceFingerprint {
    pub mac: String,
    pub ip: String,
    pub name: String,
    pub vendor: String,
    pub os_family: String,
    pub device_type: String,
    pub model: String,
    pub is_randomized_mac: bool,
    pub confidence_score: u8,
    pub first_seen: String,
    pub last_seen: String,
}

pub struct FingerprintEngine {
    known_devices: HashMap<String, DeviceFingerprint>,
}

impl FingerprintEngine {
    pub fn new() -> Self {
        Self {
            known_devices: HashMap::new(),
        }
    }

    /// Check if a MAC address has the IEEE 802 locally-administered bit set
    pub fn is_randomized_mac(mac: &str) -> bool {
        let clean = mac.replace([':', '-'], "");
        if clean.len() >= 2 {
            if let Ok(first_byte) = u8::from_str_radix(&clean[0..2], 16) {
                return (first_byte & 0x02) != 0;
            }
        }
        false
    }

    /// Match OUI prefix to hardware vendor
    pub fn lookup_oui(mac: &str) -> Option<String> {
        let clean = mac.to_lowercase().replace([':', '-'], "");
        if clean.len() < 6 {
            return None;
        }
        let prefix = &clean[0..6];

        // Curated high-accuracy IEEE OUI prefixes
        let vendor = match prefix {
            // Apple Inc.
            "000393" | "000502" | "000a27" | "000a95" | "000d93" | "0010fa" | "001124"
            | "001451" | "0016cb" | "0017f2" | "0019e3" | "001b63" | "001cb3" | "001d4f"
            | "001e52" | "001ec2" | "0021e9" | "002241" | "002312" | "002332" | "00236c"
            | "0023df" | "002436" | "002500" | "00254b" | "0025bc" | "002608" | "00264a"
            | "0026b0" | "0026bb" | "28cfe9" | "3c0754" | "406c8f" | "444c0c" | "5855ca"
            | "64a341" | "68dbca" | "70ece4" | "787b8a" | "80e650" | "8866a5" | "907240"
            | "a483e7" | "acbc32" | "b817c2" | "bcd11f" | "c82a14" | "d0817a" | "dca904"
            | "e4ce8f" | "f01898" | "f4f15a" | "f81edf" | "fc25ec" => "Apple",

            // Samsung Electronics
            "0007ab" | "001247" | "0015b9" | "00166b" | "0016db" | "0017c9" | "0017d5"
            | "0018af" | "001a8a" | "001c43" | "001d25" | "001e7d" | "002119" | "0023d6"
            | "002454" | "002637" | "0808c2" | "1449e0" | "183a2d" | "244b03" | "34c3ac"
            | "4844f7" | "5c0a5b" | "680571" | "8c7712" | "9401c2" | "b0ec71" | "cc07ab"
            | "d059e4" | "e8508b" | "f02572" | "f47b5e" => "Samsung",

            // Google LLC
            "001a11" | "3c5a37" | "546009" | "703eac" | "94ebcd" | "a47733" | "d86c63"
            | "f88fca" | "f4f5e8" | "20dfb9" => "Google",

            // Espressif Systems (IoT / ESP32 / ESP8266)
            "18fe34" | "240ac4" | "246f28" | "2c3ae8" | "30aea4" | "3c71bf" | "4c11ae"
            | "5443b2" | "600194" | "840d8e" | "84f3eb" | "9097d5" | "a4cf12" | "a4e57c"
            | "ac67b2" | "b4e62d" | "bcddc2" | "c44f33" | "cc50e3" | "d8a01d" | "dc4f22"
            | "e09806" | "e8db84" | "ecfabc" => "Espressif (IoT)",

            // Raspberry Pi Foundation
            "b827eb" | "dca632" | "e45f01" | "28cdc1" => "Raspberry Pi",

            // Intel Corporate
            "0002b3" | "000347" | "000423" | "000cf1" | "000e0c" | "001302" | "001320"
            | "0013ce" | "001500" | "0016ea" | "001b21" | "001cc0" | "001e64" | "00215c"
            | "00216a" | "0022fb" | "002314" | "0024d7" | "0026c7" | "00270e" | "00dbdf"
            | "081196" | "3413e8" | "3cf862" | "4851b7" | "58946b" | "6805ca" | "8086f2"
            | "84a938" | "8c8d28" | "a434d9" | "ac74b1" => "Intel",

            // Microsoft Corporation
            "00155d" | "001dd8" | "002248" | "0025ae" | "281878" | "3059b7" | "70b5e8"
            | "7c1e52" | "985fd3" | "dc9840" => "Microsoft",

            // Xiaomi Communications
            "009ec8" | "14f65a" | "286c07" | "34ce00" | "50642b" | "64cc2e" | "7802f8"
            | "8cbebe" | "98fae3" | "a4c361" | "acc1ee" | "b0e5ed" | "c40bcb" | "d4970b"
            | "f8a45f" => "Xiaomi",

            // Sony (PlayStation / Xperia)
            "00041f" | "001315" | "0015c1" | "0019c1" | "001d0d" | "00248d" | "709e29"
            | "7cbb8a" | "bc60a7" | "f8461c" => "Sony",

            // Nintendo Co., Ltd.
            "0009bf" | "001656" | "0017ab" | "0019fd" | "001b7a" | "001e35" | "001f32"
            | "002147" | "0022d7" | "0023cc" | "00241e" | "0025a0" | "002659" | "34af2c"
            | "78a2a0" | "9458cb" | "b87826" => "Nintendo",

            // Amazon Technologies (Kindle / Echo / FireTV)
            "00fc8b" | "0c47c9" | "18742e" | "34d270" | "44650d" | "50dce7" | "6837e9"
            | "747548" | "84d6d0" | "ac63be" | "f0272d" => "Amazon",

            // OnePlus / Oppo / Vivo
            "102ab3" | "2c598a" | "38a4ed" | "64a2f9" | "9c2ea1" | "c8bf4c" | "e446da" => {
                "OnePlus / Oppo"
            }

            // Huawei Device
            "001882" | "001e10" | "00259e" | "00464b" | "0425c5" | "0819a6" | "101b54"
            | "200bc7" | "286ed4" | "34cdbe" => "Huawei",

            _ => return None,
        };
        Some(vendor.to_string())
    }

    /// Synthesize device fingerprint from MAC, DHCP hostname, lease info, and mDNS
    pub fn fingerprint(
        &mut self,
        mac: &str,
        ip: &str,
        hostname: &str,
        custom_name: Option<&str>,
        dhcp_opt55: Option<&str>,
        mdns_model: Option<&str>,
    ) -> DeviceFingerprint {
        let mac_lower = mac.to_lowercase();
        let is_randomized = Self::is_randomized_mac(&mac_lower);

        let mut vendor = Self::lookup_oui(&mac_lower).unwrap_or_else(|| {
            if is_randomized {
                "Private MAC (Randomized)".to_string()
            } else {
                "Generic Vendor".to_string()
            }
        });

        let mut os_family = "Unknown OS".to_string();
        let mut device_type = "device".to_string(); // phone, tablet, laptop, iot, console, device
        let mut model = "Unknown Model".to_string();
        let mut confidence: u8 = 40;

        let host_lower = hostname.to_lowercase();

        // 1. Analyze DHCP Option 55 Signature (Parameter Request List)
        if let Some(opt55) = dhcp_opt55 {
            if opt55.contains("121,3,6,15,119,252") || opt55.starts_with("1,121,3,6") {
                os_family = "iOS / macOS".to_string();
                confidence += 25;
            } else if opt55.contains("1,3,6,15,26,28,51,58,59") {
                os_family = "Android".to_string();
                device_type = "phone".to_string();
                confidence += 25;
            } else if opt55.contains("1,15,3,6,44,46,47,31,33,121") || opt55.contains("249,43") {
                os_family = "Windows".to_string();
                device_type = "laptop".to_string();
                confidence += 25;
            } else if opt55.contains("1,3,6,12,15,26,28,42") {
                os_family = "Linux".to_string();
                confidence += 20;
            }
        }

        // 2. Analyze Hostname & mDNS tags
        if host_lower.contains("iphone") {
            vendor = "Apple".to_string();
            os_family = "iOS".to_string();
            device_type = "phone".to_string();
            model = "Apple iPhone".to_string();
            confidence = confidence.max(90);
        } else if host_lower.contains("ipad") {
            vendor = "Apple".to_string();
            os_family = "iPadOS".to_string();
            device_type = "tablet".to_string();
            model = "Apple iPad".to_string();
            confidence = confidence.max(90);
        } else if host_lower.contains("macbook") {
            vendor = "Apple".to_string();
            os_family = "macOS".to_string();
            device_type = "laptop".to_string();
            model = "Apple MacBook".to_string();
            confidence = confidence.max(90);
        } else if host_lower.contains("galaxy") || host_lower.contains("samsung") {
            vendor = "Samsung".to_string();
            os_family = "Android".to_string();
            device_type = "phone".to_string();
            model = "Samsung Galaxy".to_string();
            confidence = confidence.max(85);
        } else if host_lower.contains("pixel") {
            vendor = "Google".to_string();
            os_family = "Android".to_string();
            device_type = "phone".to_string();
            model = "Google Pixel".to_string();
            confidence = confidence.max(85);
        } else if host_lower.contains("oneplus") {
            vendor = "OnePlus".to_string();
            os_family = "Android".to_string();
            device_type = "phone".to_string();
            confidence = confidence.max(85);
        } else if host_lower.contains("xiaomi") || host_lower.contains("redmi") || host_lower.contains("poco") {
            vendor = "Xiaomi".to_string();
            os_family = "Android".to_string();
            device_type = "phone".to_string();
            confidence = confidence.max(80);
        } else if host_lower.starts_with("desktop-") || host_lower.starts_with("laptop-") || host_lower.contains("win") {
            os_family = "Windows".to_string();
            device_type = "laptop".to_string();
            confidence = confidence.max(75);
        } else if host_lower.contains("raspberrypi") || host_lower.contains("raspi") {
            vendor = "Raspberry Pi".to_string();
            os_family = "Linux".to_string();
            device_type = "iot".to_string();
            model = "Raspberry Pi Single-Board".to_string();
            confidence = confidence.max(95);
        } else if host_lower.contains("esp32") || host_lower.contains("esp8266") || host_lower.contains("tasmota") {
            vendor = "Espressif".to_string();
            os_family = "Embedded FreeRTOS".to_string();
            device_type = "iot".to_string();
            model = "ESP32/ESP8266 Microcontroller".to_string();
            confidence = confidence.max(95);
        } else if host_lower.contains("playstation") || host_lower.contains("ps4") || host_lower.contains("ps5") {
            vendor = "Sony".to_string();
            os_family = "PlayStation OS".to_string();
            device_type = "console".to_string();
            model = "Sony PlayStation".to_string();
            confidence = confidence.max(95);
        } else if host_lower.contains("switch") || host_lower.contains("nintendo") {
            vendor = "Nintendo".to_string();
            os_family = "Nintendo Horizon".to_string();
            device_type = "console".to_string();
            model = "Nintendo Switch".to_string();
            confidence = confidence.max(95);
        }

        // 3. mDNS Model Override if available
        if let Some(m) = mdns_model {
            if !m.is_empty() {
                model = m.to_string();
                confidence = confidence.max(95);
            }
        }

        // User custom friendly name takes display priority
        let final_name = if let Some(custom) = custom_name {
            if !custom.trim().is_empty() {
                custom.to_string()
            } else if !hostname.is_empty() && hostname != "Client Device" && hostname != "*" {
                hostname.to_string()
            } else {
                format!("{} ({})", vendor, &mac_lower[mac_lower.len().saturating_sub(5)..])
            }
        } else if !hostname.is_empty() && hostname != "Client Device" && hostname != "*" {
            hostname.to_string()
        } else {
            format!("{} ({})", vendor, &mac_lower[mac_lower.len().saturating_sub(5)..])
        };

        let now = chrono::Utc::now().to_rfc3339();

        let fp = DeviceFingerprint {
            mac: mac_lower.clone(),
            ip: ip.to_string(),
            name: final_name,
            vendor,
            os_family,
            device_type,
            model,
            is_randomized_mac: is_randomized,
            confidence_score: confidence.min(100),
            first_seen: self
                .known_devices
                .get(&mac_lower)
                .map(|d| d.first_seen.clone())
                .unwrap_or_else(|| now.clone()),
            last_seen: now,
        };

        self.known_devices.insert(mac_lower, fp.clone());
        fp
    }

    pub fn get_all(&self) -> Vec<DeviceFingerprint> {
        self.known_devices.values().cloned().collect()
    }
}
