import unittest
from unittest.mock import patch, MagicMock
from core.services import (
    is_randomized_mac,
    send_dynamic_island_alert,
    send_dynamic_island_device,
    send_dynamic_island_privacy,
    privacy_mode_status,
    toggle_privacy_mode,
)

class TestNetworkIntelligence(unittest.TestCase):
    def test_randomized_mac_detection(self):
        # Locally administered bit (bit 1 of first byte) is set:
        # e.g. 02:xx, 06:xx, 0a:xx, 0e:xx, 12:xx, da:xx
        self.assertTrue(is_randomized_mac("02:00:00:00:00:01"))
        self.assertTrue(is_randomized_mac("da:a1:19:bb:cc:dd"))
        self.assertTrue(is_randomized_mac("7e:bb:cc:dd:ee:ff"))

        # Burned-in globally unique hardware MACs (bit 1 is 0):
        self.assertFalse(is_randomized_mac("00:03:93:00:11:22"))
        self.assertFalse(is_randomized_mac("b8:27:eb:11:22:33"))
        self.assertFalse(is_randomized_mac("dc:a6:32:44:55:66"))
        self.assertFalse(is_randomized_mac(""))

    @patch("subprocess.run")
    def test_send_dynamic_island_alert(self, mock_run):
        mock_run.return_value = MagicMock(returncode=0)
        res = send_dynamic_island_alert(
            "arp_spoofing",
            "Gateway Poisoning Detected",
            "Rogue MAC b8:27:eb:11:22:33 advertising 10.42.0.1",
            "critical",
            "b8:27:eb:11:22:33",
        )
        self.assertTrue(res)
        mock_run.assert_called_once()
        args = mock_run.call_args[0][0]
        self.assertEqual(args[0], "busctl")
        self.assertIn("postSecurityAlert", args)
        self.assertIn("arp_spoofing", args)

    @patch("subprocess.run")
    def test_send_dynamic_island_device(self, mock_run):
        mock_run.return_value = MagicMock(returncode=0)
        res = send_dynamic_island_device("da:a1:19:11:22:33", "iPhone 15", "Apple", "10.42.0.15", True)
        self.assertTrue(res)
        mock_run.assert_called_once()
        args = mock_run.call_args[0][0]
        self.assertIn("postDeviceAlert", args)

    @patch("subprocess.run")
    def test_send_dynamic_island_privacy(self, mock_run):
        mock_run.return_value = MagicMock(returncode=0)
        res = send_dynamic_island_privacy(True, "WARP + DoH + Shield")
        self.assertTrue(res)
        mock_run.assert_called_once()
        args = mock_run.call_args[0][0]
        self.assertIn("postPrivacyAlert", args)

    @patch("core.services.adblock_status")
    @patch("core.services.warp_status")
    def test_privacy_mode_status(self, mock_warp, mock_adblock):
        mock_warp.return_value = "Connected"
        mock_adblock.return_value = {"enabled": True, "rules_count": 140000}
        st = privacy_mode_status()
        self.assertIn("vpn_active", st)
        self.assertIn("doh_upstream", st)
        self.assertIn("tracker_blocking_active", st)

if __name__ == "__main__":
    unittest.main()
