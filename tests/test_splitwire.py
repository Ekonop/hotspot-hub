"""Unit tests for the Splitwire integration (no root, no network).

The real CLI is stubbed at the module boundary so these run on any machine.
"""

from __future__ import annotations

import json
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

REPO_ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(REPO_ROOT))

from core import splitwire as sw  # noqa: E402


class WarpRouteTableTests(unittest.TestCase):
    def test_prefers_dedicated_table(self) -> None:
        out = "\n".join(
            [
                "default via 10.21.32.1 dev wlan0 proto dhcp metric 600",
                "default dev CloudflareWARP table 65743 scope link",
                "10.42.0.0/24 dev ap0 scope link",
            ]
        )
        with patch.object(sw, "_run", return_value=(0, out)):
            self.assertEqual(sw._warp_table("CloudflareWARP"), "65743")

    def test_main_table_when_only_route(self) -> None:
        out = "default dev CloudflareWARP scope link"
        with patch.object(sw, "_run", return_value=(0, out)):
            self.assertEqual(sw._warp_table("CloudflareWARP"), "main")

    def test_warp_table_finds_split_prefix_routes(self):
        out = "\n".join(
            [
                "default via 172.20.10.1 dev wlan0 proto dhcp metric 602",
                "0.0.0.0/5 dev CloudflareWARP table 65743 proto static scope link",
                "8.0.0.0/7 dev CloudflareWARP table 65743 proto static scope link",
                "11.0.0.0/8 dev CloudflareWARP table 65743 proto static scope link",
            ]
        )
        with patch.object(sw, "_run", return_value=(0, out)):
            self.assertEqual(sw._warp_table("CloudflareWARP"), "65743")

    def test_skips_local_table_routes(self) -> None:
        out = "\n".join(
            [
                "local 10.42.0.1 dev ap0 table local scope host src 10.42.0.1",
                "broadcast 10.42.0.255 dev CloudflareWARP table local scope link",
                "0.0.0.0/5 dev CloudflareWARP table 65743 scope link",
            ]
        )
        with patch.object(sw, "_run", return_value=(0, out)):
            self.assertEqual(sw._warp_table("CloudflareWARP"), "65743")

    def test_missing_interface(self) -> None:
        with patch.object(sw, "_run", return_value=(0, "default via 1.1.1.1 dev wlan0")):
            self.assertIsNone(sw._warp_table("CloudflareWARP"))


class RoutingTests(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.state = Path(self.tmp.name) / "routing.json"
        self.calls: list[list[str]] = []
        self.nft_rulesets: list[str] = []

        def fake_priv(argv: list[str], timeout: float = 20) -> tuple[int, str]:
            self.calls.append(list(argv))
            if argv[:3] == ["nft", "list", "table"]:
                return 1, "No such file"
            if argv[:2] == ["nft", "-f"]:
                self.nft_rulesets.append(Path(argv[2]).read_text())
            return 0, ""

        self.patches = [
            patch.object(sw, "STATE_FILE", self.state),
            patch.object(sw, "_priv", side_effect=fake_priv),
            patch.object(sw, "_ap_iface", return_value="ap0"),
            patch.object(
                sw,
                "_warp_table",
                return_value="65743",
            ),
        ]
        for p in self.patches:
            p.start()

    def tearDown(self) -> None:
        for p in self.patches:
            p.stop()
        self.tmp.cleanup()

    def test_apply_adds_policy_rule_mss_and_masquerade(self) -> None:
        ok, msg = sw.apply_routing()
        self.assertTrue(ok, msg)
        flat = [" ".join(c) for c in self.calls]
        self.assertTrue(any("ip rule add pref 25 from 10.42.0.0/24 lookup 65743" in c for c in flat))
        self.assertTrue(any("ip route add 10.42.0.0/24 dev ap0" in c for c in flat))
        self.assertTrue(self.nft_rulesets, "nft -f was not called")
        body = self.nft_rulesets[-1]
        self.assertIn("tcp option maxseg size set rt mtu", body)
        self.assertIn('ip saddr 10.42.0.0/24 oifname "CloudflareWARP" masquerade', body)
        state = json.loads(self.state.read_text())
        self.assertEqual(state["table"], "65743")
        self.assertTrue(state["rule"] and state["route"] and state["nft"])

    def test_remove_deletes_rule_route_and_table(self) -> None:
        sw.apply_routing()
        self.calls.clear()
        sw.remove_routing()
        flat = [" ".join(c) for c in self.calls]
        self.assertTrue(any("ip rule del pref 25 from 10.42.0.0/24 lookup 65743" in c for c in flat))
        self.assertTrue(any("ip route del 10.42.0.0/24 dev ap0" in c for c in flat))
        self.assertFalse(self.state.exists())

    def test_failed_nft_apply_removes_rule_and_state(self) -> None:
        def fail_nft(argv: list[str], timeout: float = 20) -> tuple[int, str]:
            self.calls.append(list(argv))
            if argv[:3] == ["nft", "list", "table"]:
                return 1, "No such file"
            if argv[:2] == ["nft", "-f"]:
                return 1, "syntax error"
            return 0, ""

        with patch.object(sw, "_priv", side_effect=fail_nft):
            ok, msg = sw.apply_routing()
        self.assertFalse(ok)
        self.assertIn("syntax error", msg)
        self.assertFalse(self.state.exists())
        flat = [" ".join(c) for c in self.calls]
        self.assertTrue(any("ip rule del pref 25" in c for c in flat))

    def test_main_table_skips_policy_rule(self) -> None:
        with patch.object(sw, "_warp_table", return_value="main"):
            ok, msg = sw.apply_routing()
        self.assertTrue(ok, msg)
        self.assertFalse(any("ip rule" in " ".join(c) for c in self.calls))


class LifecycleTests(unittest.TestCase):
    def test_gateway_env_override(self) -> None:
        with patch.dict("os.environ", {"SPLITWIRE_LAN_BIND": "127.0.0.1"}):
            self.assertEqual(sw.gateway(), "127.0.0.1")

    def test_lan_cidr(self) -> None:
        self.assertEqual(sw._lan_cidr("10.42.0.1"), "10.42.0.0/24")
        self.assertEqual(sw._lan_cidr("garbage"), "10.42.0.0/24")

    def test_bypass_start_binds_gateway_and_skips_desktop_proxy(self) -> None:
        sets: list[tuple[str, object]] = []
        with (
            patch.object(sw, "available", return_value=True),
            patch.object(sw, "remove_routing"),
            patch.object(sw, "_ap_has_ip", return_value=True),
            patch.object(sw, "_set", side_effect=lambda k, v: sets.append((k, v)) or True),
            patch.object(sw, "_json_call", return_value={"_rc": 0}),
            patch.object(sw, "apply_routing") as route,
            patch.object(sw, "gateway", return_value="10.42.0.1"),
        ):
            ok, msg = sw.start("bypass")
        self.assertTrue(ok, msg)
        self.assertIn(("lan_bind", "10.42.0.1"), sets)
        self.assertIn(("desktop_proxy", False), sets)
        route.assert_not_called()

    def test_failed_start_removes_routing(self) -> None:
        with (
            patch.object(sw, "available", return_value=True),
            patch.object(sw, "_set", return_value=True),
            patch.object(sw, "_json_call", return_value={"_rc": 1, "error": {"message": "boom"}}),
            patch.object(sw, "remove_routing") as cleanup,
        ):
            ok, msg = sw.start("warp")
        self.assertFalse(ok)
        self.assertEqual(msg, "boom")
        self.assertGreaterEqual(cleanup.call_count, 1)


class StatusTests(unittest.TestCase):
    def test_unavailable_shape(self) -> None:
        with patch.object(sw, "available", return_value=False):
            st = sw.status(force=True)
        self.assertFalse(st["available"])
        self.assertEqual(st["phase"], "off")

    def test_running_bypass_shape(self) -> None:
        payload = {
            "_rc": 0,
            "state": {
                "phase": "on",
                "mode": "bypass",
                "pac_url": "http://10.42.0.1:19590/splitwire.pac?v=1",
                "socks_proxy": "socks5h://10.42.0.1:1080",
                "health": {"open": 3, "blocked": 2, "unreachable": 1, "sites": []},
            },
            "warp": {},
            "daemon_running": True,
            "ciadpi_running": True,
        }
        with (
            patch.object(sw, "available", return_value=True),
            patch.object(sw, "_json_call", return_value=payload),
        ):
            st = sw.status(force=True)
        self.assertEqual(st["phase"], "on")
        self.assertEqual(st["mode"], "bypass")
        self.assertTrue(st["ciadpi"])
        self.assertEqual(st["health"]["open"], 3)


if __name__ == "__main__":
    unittest.main()
