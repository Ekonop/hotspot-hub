# Architecture

Single-radio concurrent STA+AP. The Wi-Fi card exposes one PHY with an
interface combination like `#{managed} <= 2, #{AP} <= 1, #channels <= 1`,
so station and AP must share one channel.

```text
campus/router ──(STA wlan0, DHCP client)── host ──NAT/masquerade── (AP ap0, 10.42.0.1/24)── clients
                                            └─ dnsmasq (DHCP 10.42.0.10-254, DNS) on ap0
```

## Components

| Piece | Role |
|---|---|
| `ap0` (via `iw phy phy0 interface add ap0 type __ap`) | Virtual AP interface on the same PHY/channel as STA |
| NM profile `Hotspot-Shared` | SSID/security/band/channel/binding to `ap0`, shared IPv4 |
| `hotspot-channelsync.sh` | Poll-safe sync: reads STA channel/freq (`iw dev`), maps `<3000MHz=bg else a`, updates profile, restarts AP |
| `90-hotspot-channelsync` (NM dispatcher) | Event-driven sync on STA up/reapply/connectivity/DHCP change |
| `hotspot-channelsync.service` | 10 s poll fallback + recreates `ap0` after reboot |
| `99-hotspot.conf` | Persists `net.ipv4.ip_forward=1` |
| `hotspot-hub.sudoers` (`%wheel` NOPASSWD, scoped) | Passwordless panel ops |
| `hotspot-hub-tray.py` / `hotspot-hub-flet.py` | Primary UI: modern Flet interface + system tray with async command dispatch, live bandwidth delta monitor, highlighted Wi-Fi uplink status, client management dialogs, and automated scheduling |
| `hotspot-hub.py` (PyQt6 tray + dropdown canvas) | Legacy UI: `PanelSection` cards (Hotspot/WARP/System/Health), tray menu fallback |

## Traffic notes

- Host VPNs (e.g. WARP via fwmark+policy table) typically cover local sockets
  only; NATed hotspot clients follow the main table directly. Both can stay on.
- `nm-shared-ap0` nftables chain masquerades `10.42.0.0/24` to the uplink.

## Splitwire data path

Splitwire is an optional provider, not part of the base hotspot stack.

**WARP mode (full tunnel).** `core/splitwire.py` starts the Splitwire daemon in
WARP mode, then discovers the policy table that carries the default route via
`CloudflareWARP` (`ip -4 route show table all`). It installs:

1. `ip rule add pref 25 from 10.42.0.0/24 lookup <warp-table>` — client flows
   leave through WARP; host-originated traffic keeps its normal policy.
2. `10.42.0.0/24 dev ap0 scope link` inside that table so client→client and
   client→gateway traffic stays on the LAN.
3. `table inet hotspot_splitwire` with a forward chain clamping TCP MSS
   (`tcp option maxseg size set rt mtu`, WireGuard MTU 1280) and a postrouting
   chain masquerading `10.42.0.0/24` to the WARP interface.

`warp-cli tunnel ip add-range 10.42.0.0/24` excludes the LAN from Splitwire's
own capture rules. DNS is resolved by the host's dnsmasq on `10.42.0.1`; its
upstream queries follow the host's WARP route, so client DNS never leaks to the
filtered uplink.

**SNI bypass mode.** `ciadpi` and the PAC server bind to `10.42.0.1` (never
`0.0.0.0`); clients opt in with the PAC URL shown in the dashboard. No
transparent redirection is installed, so there is no firewall residue in this
mode and no way for the proxy to be reached from the WAN.

Teardown is exact and idempotent: the state file drives deletion of the rule,
the LAN route and the nftables table, and the same cleanup runs from
`hotspot_stop()`, app exit, `SIGTERM`/`SIGINT`, and `Engine::new()`'s crash
recovery path. Splitwire's daemon independently restores desktop proxy keys and
kills `ciadpi` on `SIGTERM`/`SIGKILL` recovery.
