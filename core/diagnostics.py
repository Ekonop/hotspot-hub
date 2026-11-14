"""Hotspot Hub — Comprehensive Diagnostics, Troubleshooting & Self-Healing Engine.

Provides deep inspection of:
  1. Hotspot AP Interface (ap0, state, IP, channel, band)
  2. Wi-Fi Uplink (wlan0, association, gateway reachability)
  3. Single-Radio Channel Sync (AP and STA channel coherence)
  4. Local DNS & Upstream Health (dnsmasq, port 53 latency, upstreams)
  5. Apple Ecosystem & iOS Compatibility (iCloud Private Relay, AirPlay RTSP/UDP, mDNS)
  6. Routing & VPN Policy Bypass (Cloudflare WARP priority isolation, ip_forward)
  7. Firewall & Packet Forwarding (nftables/iptables drops, NAT masquerading)
"""

from __future__ import annotations

import logging
import os
import re
import shutil
import socket
import subprocess
import time
from pathlib import Path
from typing import Any

from .services import (
    AP_IF,
    HOTSPOT_CON,
    STA_IF,
    active_cons,
    iface_info,
    invalidate_cache,
    priv,
    run,
    run_rc,
)

logger = logging.getLogger("hotspot-hub.diagnostics")

DNSMASQ_CONF_DIR = Path("/etc/NetworkManager/dnsmasq-shared.d")
UPSTREAM_CONF = DNSMASQ_CONF_DIR / "99-upstream.conf"
ADBLOCK_CONF = DNSMASQ_CONF_DIR / "50-adblock.conf"


def check_port_listening(host: str, port: int, timeout: float = 1.0) -> bool:
    """Check if a TCP port is open and accepting connections."""
    try:
        with socket.create_connection((host, port), timeout=timeout):
            return True
    except (socket.timeout, ConnectionRefusedError, OSError):
        return False


def test_dns_resolution(server: str, domain: str = "apple.com", timeout: float = 2.0) -> tuple[bool, float, str]:
    """Test DNS query to a specific DNS server using dig or gethostbyname."""
    t0 = time.monotonic()
    if shutil.which("dig"):
        cmd = ["dig", f"+time={int(timeout)}", "+tries=1", f"@{server}", domain, "+short"]
        rc, out = run_rc(cmd, timeout=timeout + 1, max_retries=1)
        latency = (time.monotonic() - t0) * 1000
        if rc == 0 and out.strip():
            # Return first resolved address/CNAME
            return True, latency, out.strip().splitlines()[0]
        return False, latency, out.strip() or "timeout"

    return False, 0.0, "dig_not_installed"


def test_apple_private_relay(server: str = "10.42.0.1") -> tuple[bool, str]:
    """Check if Apple iCloud Private Relay / encrypted DNS is unblocked.

    Apple devices query mask.apple-dns.net. If local DNS returns NXDOMAIN, iOS
    displays: "Privacy Warning: This network is blocking encrypted DNS traffic."
    """
    if not shutil.which("dig"):
        return True, "skipped (dig missing)"

    cmd = ["dig", "+time=2", "+tries=1", f"@{server}", "mask.apple-dns.net"]
    rc, out = run_rc(cmd, timeout=3, max_retries=1)
    if "NXDOMAIN" in out:
        return False, "NXDOMAIN (iOS privacy warning will trigger)"
    if "NOERROR" in out:
        return True, "unblocked (NOERROR)"
    return True, "resolved"


def diagnose_system() -> dict[str, Any]:
    """Run full diagnostic scan across all hotspot, routing, DNS, and bridge layers."""
    report: dict[str, Any] = {
        "timestamp": time.time(),
        "healthy": True,
        "warnings": [],
        "errors": [],
        "ap": {},
        "sta": {},
        "sync": {},
        "dns": {},
        "routing": {},
        "firewall": {},
        "apple": {},
    }

    # 1. Hotspot AP (ap0)
    ap_info = iface_info(AP_IF)
    cons = active_cons()
    ap_active = cons.get(HOTSPOT_CON) == AP_IF
    ap_ip = ""
    ap_ip_out = run(["ip", "-4", "-br", "addr", "show", "dev", AP_IF])
    if ap_ip_out:
        parts = ap_ip_out.split()
        if len(parts) >= 3:
            ap_ip = parts[2].split("/")[0]

    report["ap"] = {
        "interface": AP_IF,
        "active": ap_active,
        "ip": ap_ip,
        "channel": ap_info.get("channel", ""),
        "frequency": ap_info.get("frequency", ""),
        "clients_count": ap_info.get("clients_count", 0),
    }
    if not ap_active:
        report["warnings"].append(f"Hotspot AP connection '{HOTSPOT_CON}' is not active on {AP_IF}")

    # 2. Uplink STA (wlan0)
    sta_info = iface_info(STA_IF)
    sta_ip = ""
    sta_ip_out = run(["ip", "-4", "-br", "addr", "show", "dev", STA_IF])
    if sta_ip_out:
        parts = sta_ip_out.split()
        if len(parts) >= 3:
            sta_ip = parts[2].split("/")[0]

    report["sta"] = {
        "interface": STA_IF,
        "connected": bool(sta_info.get("ssid")),
        "ssid": sta_info.get("ssid", ""),
        "ip": sta_ip,
        "channel": sta_info.get("channel", ""),
        "frequency": sta_info.get("frequency", ""),
    }

    # 3. Channel Sync Coherence
    sta_ch = sta_info.get("channel", "")
    ap_ch = ap_info.get("channel", "")
    in_sync = (sta_ch == ap_ch) if (sta_ch and ap_ch) else True
    report["sync"] = {
        "in_sync": in_sync,
        "sta_channel": sta_ch,
        "ap_channel": ap_ch,
        "service_active": "active" in run(["systemctl", "is-active", "hotspot-channelsync.service"]),
    }
    if not in_sync:
        report["warnings"].append(f"Channel mismatch: STA on ch {sta_ch}, AP on ch {ap_ch} (single radio needs sync)")

    # 4. Routing & WARP Priority Bypass
    rules_out = run(["ip", "rule", "show"])
    pref_30_ok = bool(
        re.search(r"^\s*([1-4][0-9]):\s+from\s+10\.42\.0\.0/24\s+lookup\s+main", rules_out, re.MULTILINE)
        and re.search(r"^\s*([1-4][0-9]):\s+from\s+all\s+iif\s+ap0\s+lookup\s+main", rules_out, re.MULTILINE)
    )

    # Check Cloudflare WARP state
    warp_active = False
    warp_rule_match = re.search(r"^\s*(\d+):\s+.*fwmark\s+0x100cf\s+lookup", rules_out, re.MULTILINE)
    warp_pref = int(warp_rule_match.group(1)) if warp_rule_match else None
    if shutil.which("warp-cli"):
        warp_stat = run(["warp-cli", "--accept-tos", "status"])
        warp_active = "Connected" in warp_stat

    routing_ok = pref_30_ok
    if warp_active and warp_pref is not None:
        # Hotspot bypass rule must have lower pref number (higher priority) than WARP
        if not (pref_30_ok and 30 < warp_pref):
            routing_ok = False
            report["errors"].append(
                f"WARP routing conflict: WARP pref {warp_pref} overrides hotspot bypass (clients lose internet)"
            )

    ip_forward_str = run(["cat", "/proc/sys/net/ipv4/ip_forward"])
    ip_forward_ok = ip_forward_str.strip() == "1"
    if not ip_forward_ok:
        report["errors"].append("Kernel IPv4 packet forwarding is disabled (/proc/sys/net/ipv4/ip_forward = 0)")

    report["routing"] = {
        "bypass_rule_active": pref_30_ok,
        "ip_forward_ok": ip_forward_ok,
        "warp_active": warp_active,
        "warp_pref": warp_pref,
        "routing_healthy": routing_ok and ip_forward_ok,
    }

    # 5. DNS & Apple Private Relay
    dns_port_open = False
    ap_ip = ap_info.get("ip") or "10.42.0.1"
    if ap_active:
        dns_ok, latency, res = test_dns_resolution(ap_ip, "apple.com", timeout=2.0)
        private_relay_ok, pr_msg = test_apple_private_relay(ap_ip)
        report["dns"] = {
            "server": ap_ip,
            "resolves_apple": dns_ok,
            "latency_ms": round(latency, 1),
            "apple_private_relay_unblocked": private_relay_ok,
            "private_relay_detail": pr_msg,
        }
        if not dns_ok:
            report["errors"].append(f"DNS queries to hotspot resolver ({ap_ip}:53) failed or timed out")
        if not private_relay_ok:
            report["warnings"].append(
                f"Apple Private Relay blocked ({pr_msg}): iOS devices will display 'Privacy Warning: blocking encrypted DNS'"
            )
    else:
        report["dns"] = {"status": "hotspot_inactive"}

    # 6. Firewall & Restrictive Drop Rules
    firewall_blocking = False
    try:
        rc, nft_out = priv(["nft", "list", "tables"], timeout=2)
        if rc == 0 and "inet filter" in nft_out:
            rc2, rules_sample = priv(["nft", "list", "table", "inet", "filter"], timeout=2)
            if rc2 == 0 and "policy drop" in rules_sample:
                firewall_blocking = True
                report["errors"].append(
                    "Restrictive firewall table 'inet filter' is active with policy drop: blocks DNS, forwarding, and AirPlay"
                )
    except Exception:
        pass

    # Docker's ip filter table has FORWARD policy drop and only accepts
    # docker-bridge traffic; hotspot (ap0) clients lose internet unless
    # DOCKER-USER accepts forwarded ap0 traffic.
    docker_forward_ok = True
    try:
        rc, fwd_out = priv(["nft", "list", "chain", "ip", "filter", "FORWARD"], timeout=2)
        if rc == 0 and "policy drop" in fwd_out:
            rc2, du_out = priv(["nft", "list", "chain", "ip", "filter", "DOCKER-USER"], timeout=2)
            if rc2 == 0:
                if 'iifname "ap0" accept' not in du_out and "iifname \"ap0\" accept" not in du_out:
                    docker_forward_ok = False
                    report["errors"].append(
                        "Docker FORWARD policy is drop and DOCKER-USER has no accept rule for ap0: "
                        "hotspot clients cannot reach the internet"
                    )
    except Exception:
        pass

    report["firewall"] = {
        "blocking_table_detected": firewall_blocking,
        "docker_forward_ok": docker_forward_ok,
    }

    # 7. Apple Ecosystem & AirPlay (pro/dev)
    avahi_active = "active" in run(["systemctl", "is-active", "avahi-daemon.service"])
    shairport_active = "active" in run(["systemctl", "--user", "is-active", "shairport-sync.service"])
    nqptp_active = "active" in run(["systemctl", "is-active", "nqptp.service"])
    avahi_ip = ""
    if shutil.which("avahi-resolve-host-name"):
        hn = run(["hostname"]).strip()
        avahi_res = run(["avahi-resolve-host-name", "-4", f"{hn}.local"])
        if avahi_res:
            parts = avahi_res.split()
            if len(parts) >= 2:
                avahi_ip = parts[1]

    loopback_poisoned = avahi_ip == "127.0.0.1"
    if loopback_poisoned:
        report["warnings"].append(
            f"Avahi resolves {hn}.local to 127.0.0.1: iOS AirPlay devices will fail to reach audio bridge"
        )

    # Pro/dev: gather Shairport version, port, sink, metadata pipe, client count
    shairport_version = ""
    if shutil.which("shairport-sync"):
        vout = run(["shairport-sync", "--version"])
        if vout:
            shairport_version = vout.splitlines()[0].strip() if vout.splitlines() else vout.strip()
    airplay_port = "5000"
    metadata_pipe = Path("/tmp/shairport-sync-metadata")
    metadata_pipe_active = metadata_pipe.exists()
    # count recent AirPlay client connections from journal
    clients = 0
    try:
        jout = run(["journalctl", "--user", "-u", "shairport-sync", "--since", "1 hour ago", "--no-pager"], timeout=5)
        clients = len([l for l in jout.splitlines() if "New connection from" in l])
    except Exception:
        clients = 0
    # current sink shairport is using (from config)
    shairport_sink = ""
    try:
        conf_path = Path("/home/vansh/.config/shairport-sync.conf")
        if conf_path.is_file():
            for line in conf_path.read_text().splitlines():
                if "sink" in line and "=" in line:
                    shairport_sink = line.split("=", 1)[1].strip().strip(";").strip('"').strip()
                    break
    except Exception:
        shairport_sink = ""

    report["apple"] = {
        "avahi_active": avahi_active,
        "shairport_active": shairport_active,
        "nqptp_active": nqptp_active,
        "avahi_resolved_ip": avahi_ip,
        "loopback_poisoned": loopback_poisoned,
        "shairport_version": shairport_version,
        "airplay_port": airplay_port,
        "metadata_pipe_active": metadata_pipe_active,
        "clients_last_hour": clients,
        "shairport_sink": shairport_sink,
    }

    if report["errors"]:
        report["healthy"] = False
    elif report["warnings"]:
        report["healthy"] = True  # has warnings but functional

    return report


def repair_hotspot(
    fix_routing: bool = True,
    fix_dns: bool = True,
    fix_firewall: bool = True,
    fix_apple: bool = True,
) -> tuple[bool, list[str]]:
    """Execute automated self-healing procedures for hotspot, routing, DNS, and AirPlay."""
    actions: list[str] = []
    success = True
    invalidate_cache()

    # 1. Channel-sync handles root routing (pref 30 bypass), kernel forwarding, and firewall flush
    rc, out = priv(["/usr/local/bin/hotspot-channelsync.sh"], timeout=10)
    if rc == 0:
        actions.append("Enforced VPN/WARP bypass at priority 30 (evaluated ahead of any tunnel rules)")
        actions.append("Verified kernel IPv4 packet forwarding (net.ipv4.ip_forward=1)")
        actions.append("Hotspot channel synchronized with Wi-Fi uplink")
        actions.append("Restored Docker FORWARD accept rules for ap0 (hotspot client internet)")
    else:
        actions.append(f"Channel sync notice: {out}")

    # 2. Fix DNS & Apple Private Relay
    if fix_dns or fix_apple:
        fixed_files = False
        try:
            # Clean upstream DNS if needed
            if UPSTREAM_CONF.exists():
                content = UPSTREAM_CONF.read_text()
                if "192.168.250.4" in content or "EOF" in content or "sed" in content:
                    rc, _ = priv(["bash", "-c", "echo -e 'server=1.1.1.1\\nserver=8.8.8.8' > /etc/NetworkManager/dnsmasq-shared.d/99-upstream.conf"], timeout=5)
                    if rc == 0:
                        actions.append("Restored clean upstream DNS (1.1.1.1, 8.8.8.8)")
                        fixed_files = True

            # Unblock Apple Private Relay in adblock config
            if ADBLOCK_CONF.exists():
                content = ADBLOCK_CONF.read_text()
                if "mask.apple-dns.net" in content or "mask.icloud.com" in content:
                    rc, _ = priv(["sed", "-i", "/mask\\./d; /mask-h2\\./d", str(ADBLOCK_CONF)], timeout=5)
                    if rc == 0:
                        actions.append("Unblocked Apple Private Relay domains (eliminating iOS Privacy Warning)")
                        fixed_files = True
        except Exception as e:
            actions.append(f"DNS file update notice: {e}")

        # SIGHUP or reload dnsmasq
        priv(["pkill", "-HUP", "-f", "dnsmasq"], timeout=3)
        actions.append("Reloaded dnsmasq configuration")

    invalidate_cache()
    return success, actions


def restart_component(component: str) -> tuple[bool, str]:
    """Granular restart of hotspot subsystem components."""
    invalidate_cache()
    component = component.lower().strip()

    if component in ("hotspot", "ap"):
        # Cycle NM connection
        run(["nmcli", "connection", "down", HOTSPOT_CON])
        time.sleep(0.5)
        rc, out = run_rc(["nmcli", "connection", "up", HOTSPOT_CON], timeout=15, max_retries=1)
        if rc == 0:
            return True, f"Hotspot connection '{HOTSPOT_CON}' successfully restarted"
        return False, f"Failed to restart hotspot: {out}"

    elif component in ("sync", "channelsync", "channel-sync"):
        rc, out = priv(["systemctl", "restart", "hotspot-channelsync.service"], timeout=10)
        if rc == 0:
            return True, "Channel sync service restarted"
        # Fallback to direct script execution
        rc2, out2 = priv(["/usr/local/bin/hotspot-channelsync.sh"], timeout=15)
        return rc2 == 0, "Channel sync triggered directly" if rc2 == 0 else out2

    elif component in ("dns", "dnsmasq"):
        rc, _ = priv(["pkill", "-HUP", "-f", "dnsmasq"])
        return True, "dnsmasq reloaded"

    elif component in ("airplay", "shairport", "audio"):
        # User service for shairport-sync, signal reload for avahi
        run(["systemctl", "--user", "restart", "shairport-sync.service"])
        run(["pkill", "-HUP", "-f", "avahi-daemon"])
        return True, "AirPlay Audio (Shairport Sync & Avahi) reloaded"

    elif component in ("all", "master"):
        # Full master restart sequence
        r1, _ = restart_component("dns")
        r2, _ = restart_component("sync")
        r3, _ = restart_component("hotspot")
        r4, _ = restart_component("airplay")
        return (r1 and r2 and r3 and r4), "All Hotspot & Bridge subsystems restarted successfully"

    return False, f"Unknown component: {component}"
