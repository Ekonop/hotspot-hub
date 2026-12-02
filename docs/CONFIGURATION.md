# Configuration

All names are generic. Defaults work for a typical single-radio laptop
(`wlan0` STA + `ap0` AP). Override without editing code:

| Setting | Env var | Default |
|---|---|---|
| STA interface | `HOTSPOT_HUB_STA_IF` | `wlan0` |
| AP interface | `HOTSPOT_HUB_AP_IF` | `ap0` |
| NM hotspot profile | `HOTSPOT_HUB_CON` | `Hotspot-Shared` |
| Docs path (Open Documentation) | `HOTSPOT_HUB_DOCS` | `~/doc/hotspot-system/README.md`, else repo `docs/README.md` |
| Toggle shortcut | `HOTSPOT_HUB_SHORTCUT` | `Ctrl+Alt+H` |

The channel-sync script honors `STA_IF`, `AP_IF`, `HOTSPOT_CON` the same way.

| Band policy (2.4GHz-pinned SSIDs) | `BAND_POLICY_SSIDS` | `KIIT-WIFI-DU` (colon-delimited, empty = off) |

## Wi-Fi profile

The package never ships secrets. Create the hotspot profile on first install:

```bash
/usr/share/hotspot-hub/setup-profile.sh        # prompts SSID + passphrase
/usr/share/hotspot-hub/setup-profile.sh --ssid MyHub --password 'long-random-psk'
/usr/share/hotspot-hub/setup-profile.sh --show  # inspect (no secrets printed)
```

Security applied: WPA2-Personal (or WPA3-SAE if supported and enabled),
`proto rsn`, `pairwise/group ccmp`, IPv4 shared `10.42.0.1/24`, IPv6 disabled.
WPA3-SAE is auto-detected via `iw phy` and can be enabled during setup via
`--wpa3` or through the configuration dialog.

## Wi-Fi power management

Hotspot Hub installs `src/99-hotspot-powersave.conf` to
`/etc/NetworkManager/conf.d/` which sets `[connection] wifi.powersave = 2`
(disable) for **all** Wi-Fi connections. On MediaTek MT7922/MT7921 adapters a
client left in 802.11 power-save can drop the uplink or miss DHCP/ARP renewals,
which shows up as "limited connectivity" on the laptop and for hotspot clients
— especially on campus/enterprise networks (802.1X). Power-save off keeps the
single radio responsive for concurrent STA+AP.

`setup-profile.sh` also sets `802-11-wireless.powersave 2` on the `Hotspot-Shared`
profile itself, so the setting survives even if the global conf file is removed.
Trade-off: slightly higher battery draw on the Wi-Fi radio while connected.

## Band policy (2.4GHz on campus SSIDs)

On a single radio (`#channels <= 1`) the AP must share the STA's channel, so a
2.4GHz hotspot is only possible while the STA is also on 2.4GHz.
`hotspot-channelsync.sh` therefore pins the **STA connection to `band=bg`**
whenever the active SSID is in `BAND_POLICY_SSIDS` (default `KIIT-WIFI-DU`), and
reconnects the STA if it is currently on 5GHz. The normal channel-sync then keeps
the hotspot on the same 2.4GHz channel.

Set `BAND_POLICY_SSIDS=""` in the service environment to disable, or add more
SSIDs colon-separated (e.g. `KIIT-WIFI-DU:KIIT-WIFI-C`).

## MAC Filtering

Hotspot Hub supports client access control through allow and block lists located in
`~/.config/hotspot-hub/`:

- `allowed_macs.txt`: Allowed client MAC addresses (one per line).
- `blocked_macs.txt`: Blocked client MAC addresses (one per line).
- `config.json`: Stores `mac_filter_enabled` (boolean) and `mac_filter_mode` (`"allow"` or `"deny"`).

When MAC filtering is enabled, unauthorized stations are automatically kicked
using `iw dev ap0 station del <mac>`. MACs can be managed via the System card's
"MAC Filter" dialog, the Connected Clients dialog, or via `hotspot-hub-cli mac-filter`.

## 5GHz Band Support

The Wi-Fi band can be configured as `2.4GHz`, `5GHz`, or `Auto`:
- In the GUI: via the Band selector dropdown in the Hotspot card.
- In CLI: `hotspot-hub-cli band [2.4GHz|5GHz|Auto]`.
- In setup: `setup-profile.sh --band [2.4|5|auto]`.

Available channels on the adapter's Wi-Fi PHY are automatically validated before
applying band modifications to NetworkManager. Preference is persisted in
`~/.config/hotspot-hub/config.json`.

## Window Geometry Persistence

`DropdownPanel` window dimensions and position are stored and restored via `QSettings`
under organization `hotspot-hub`. The maximum width restriction has been removed,
and a resize grip is provided at the bottom-right corner.

## Firewall / forwarding / VPN coexistence

- `net.ipv4.ip_forward=1` via `src/99-hotspot.conf`.
- UFW (if present): `ufw allow in on ap0` and
  `ufw route allow in on ap0 out on wlan0`. Without these, DHCP from
  `dnsmasq` never reaches clients (empty leases, `authorized yes` but
  `rx >> tx`).
- VPN/WARP bypass: VPN clients (e.g. WARP table `65743`) capture most public
  space, including NATed hotspot flows. `hotspot-channelsync.sh` therefore
  enforces a bypass **at pref 50** — both `from <ap-subnet> lookup main` and
  `from all iif <ap-if> lookup main`. The pref-50 value matters: WARP changes
  its capture-rule priority between runs (seen 32765 / 999 / 99), so any
  hardcoded lower-priority bypass gets silently outranked and clients lose
  internet. The script deletes stale duplicates and re-adds every run
  (10 s poll + NM events), so it is self-repairing. Verify with:
  `ip route get 8.8.8.8 from <client-ip> iif ap0` (expect `dev <uplink>`).

## Splitwire (WARP / SNI bypass)

Splitwire settings live in `~/.config/hotspot-hub/config.json`:

| Key | Default | Purpose |
|-----|---------|---------|
| `splitwire_mode` | `"off"` | Last selected mode (`off`, `warp`, `bypass`); also gates shutdown cleanup |
| `splitwire_cli` | `""` | Explicit `splitwire-cli` path (auto-detected on `PATH` and `~/.local/bin`) |
| `splitwire_lan_bind` | `"10.42.0.1"` | Gateway address clients reach the bypass PAC/SOCKS listener on |

Environment overrides: `SPLITWIRE_CLI`, `SPLITWIRE_LAN_BIND`,
`HOTSPOT_HUB_WARP_IFACE` (default `CloudflareWARP`).

Operational state (not user config) is written to
`~/.config/hotspot-hub/splitwire-routing.json` only while WARP client routing is
active. It records the policy rule preference (25), table, LAN CIDR and nftables
table so teardown is exact.

**Interaction with the VPN bypass:** `hotspot-channelsync.sh` keeps clients on
the main table at preference 50. Splitwire installs its rule at preference 25,
so WARP wins *only while Splitwire is on*. On stop the rule is deleted and the
channelsync bypass takes over again. The dedicated `inet hotspot_splitwire`
table clamps TCP MSS to the tunnel MTU and masquerades client traffic; it never
modifies NetworkManager's `nm-shared-ap0` table.
