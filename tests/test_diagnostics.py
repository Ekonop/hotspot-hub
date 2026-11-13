"""Unit tests for Hotspot Hub diagnostics and self-healing engine."""

import sys
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
if str(REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(REPO_ROOT))

import unittest
from unittest.mock import MagicMock, patch

from core.diagnostics import check_port_listening, diagnose_system, repair_hotspot, restart_component


class TestHotspotDiagnostics(unittest.TestCase):
    @patch("core.diagnostics.socket.create_connection")
    def test_check_port_listening_open(self, mock_conn):
        mock_conn.return_value.__enter__.return_value = MagicMock()
        self.assertTrue(check_port_listening("127.0.0.1", 53))

    @patch("core.diagnostics.socket.create_connection", side_effect=OSError("connection refused"))
    def test_check_port_listening_closed(self, mock_conn):
        self.assertFalse(check_port_listening("127.0.0.1", 53))

    @patch("core.diagnostics.run")
    @patch("core.diagnostics.iface_info")
    @patch("core.diagnostics.active_cons")
    def test_diagnose_system_healthy(self, mock_cons, mock_iface, mock_run):
        mock_cons.return_value = {"Hotspot-Shared": "ap0"}
        mock_iface.side_effect = lambda iface: {
            "ap0": {"ssid": "TestHotspot", "channel": "1", "clients_count": 1},
            "wlan0": {"ssid": "CampusWiFi", "channel": "1"},
        }.get(iface, {})

        def fake_run(cmd):
            if cmd == ["ip", "rule", "show"]:
                return "0: from all lookup local\n30: from 10.42.0.0/24 lookup main\n30: from all iif ap0 lookup main\n32766: from all lookup main\n"
            if cmd == ["cat", "/proc/sys/net/ipv4/ip_forward"]:
                return "1\n"
            if "systemctl" in cmd and "hotspot-channelsync" in cmd:
                return "active\n"
            if "systemctl" in cmd and "shairport-sync" in cmd:
                return "active\n"
            if "systemctl" in cmd and "avahi-daemon" in cmd:
                return "active\n"
            if "hostname" in cmd:
                return "myhost\n"
            if "avahi-resolve-host-name" in cmd:
                return "myhost.local 10.42.0.1\n"
            if "ip" in cmd and "-br" in cmd:
                return "ap0 UP 10.42.0.1/24\n"
            return ""

        mock_run.side_effect = fake_run

        with patch("core.diagnostics.test_dns_resolution", return_value=(True, 12.0, "17.253.144.10")):
            with patch("core.diagnostics.test_apple_private_relay", return_value=(True, "unblocked (NOERROR)")):
                report = diagnose_system()
                self.assertTrue(report["healthy"])
                self.assertTrue(report["routing"]["bypass_rule_active"])
                self.assertTrue(report["routing"]["ip_forward_ok"])
                self.assertTrue(report["sync"]["in_sync"])
                self.assertFalse(report["apple"]["loopback_poisoned"])

    @patch("core.diagnostics.priv")
    def test_repair_hotspot(self, mock_priv):
        mock_priv.return_value = (0, "ok")
        success, actions = repair_hotspot()
        self.assertTrue(success)
        self.assertGreater(len(actions), 0)

    @patch("core.diagnostics.run")
    @patch("core.diagnostics.run_rc")
    @patch("core.diagnostics.priv")
    def test_restart_component(self, mock_priv, mock_rc, mock_run):
        mock_rc.return_value = (0, "ok")
        mock_priv.return_value = (0, "ok")
        ok, msg = restart_component("dns")
        self.assertTrue(ok)
        self.assertIn("dnsmasq", msg)

        ok, msg = restart_component("airplay")
        self.assertTrue(ok)
        self.assertIn("AirPlay", msg)


if __name__ == "__main__":
    unittest.main()
