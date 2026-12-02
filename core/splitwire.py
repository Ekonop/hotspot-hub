"""Splitwire integration — WARP unblocker and SNI-bypass provider.

Splitwire (https://github.com/Ekonop/Splitwire, branch ``feat/linux-support``)
ships a headless ``splitwire-cli`` with a per-user daemon.  This module is the
only place in hotspot-hub that talks to it:

* it configures the bypass listener on the hotspot gateway (never on 0.0.0.0),
* it routes hotspot client traffic through WARP with policy routing plus a
  dedicated, removable nftables table (MSS clamping included),
* it restores every rule it creates on stop, hotspot shutdown or app exit.

Nothing here is WARP-specific inside Splitwire; all Linux policy routing lives
in hotspot-hub because the hotspot topology is ours, not Splitwire's.
"""

from __future__ import annotations

import json
import logging
import os
import re
import shutil
import subprocess
import tempfile
import time
from pathlib import Path
from typing import Any

from .config import CONFIG_DIR, load_app_config

logger = logging.getLogger("hotspot-hub")

STATE_FILE = CONFIG_DIR / "splitwire-routing.json"
NFT_TABLE = "hotspot_splitwire"
RULE_PREF = 25
DEFAULT_GATEWAY = "10.42.0.1"
WARP_IFACE = os.environ.get("HOTSPOT_HUB_WARP_IFACE", "CloudflareWARP")
DEFAULT_PAC_PORT = 19590

_CLI_CACHE: str | None = None
_STATUS_AT = 0.0
_STATUS_CACHE: dict[str, Any] | None = None
STATUS_TTL = 3.0


# --------------------------------------------------------------- small helpers


def _cli() -> str | None:
    """Locate splitwire-cli without assuming a system-wide install."""
    global _CLI_CACHE
    if _CLI_CACHE and os.path.isfile(_CLI_CACHE):
        return _CLI_CACHE
    explicit = os.environ.get("SPLITWIRE_CLI") or load_app_config().get("splitwire_cli") or ""
    candidates = [
        explicit,
        shutil.which("splitwire-cli") or "",
        os.path.expanduser("~/.local/bin/splitwire-cli"),
        "/usr/local/bin/splitwire-cli",
        "/usr/bin/splitwire-cli",
    ]
    for c in candidates:
        if c and os.path.isfile(c) and os.access(c, os.X_OK):
            _CLI_CACHE = c
            return c
    return None


def available() -> bool:
    """True when splitwire-cli is installed for this user."""
    return _cli() is not None


def _run(argv: list[str], timeout: float = 30) -> tuple[int, str]:
    try:
        p = subprocess.run(argv, capture_output=True, text=True, timeout=timeout)
        return p.returncode, (p.stdout or p.stderr).strip()
    except (OSError, subprocess.TimeoutExpired) as e:
        return 1, str(e)


def _json_call(args: list[str], timeout: float = 30) -> dict[str, Any] | None:
    cli = _cli()
    if not cli:
        return None
    rc, out = _run([cli, *args, "--json"], timeout=timeout)
    if not out:
        return None
    try:
        data = json.loads(out)
    except json.JSONDecodeError:
        logger.debug("splitwire-cli %s returned non-JSON: %s", args, out[:200])
        return None
    if isinstance(data, dict):
        data.setdefault("_rc", rc)
    return data


def _set(key: str, value: Any, timeout: float = 15) -> bool:
    data = _json_call(["set", key, json.dumps(value)], timeout=timeout)
    return bool(data and data.get("_rc") == 0)


def _priv(argv: list[str], timeout: float = 20) -> tuple[int, str]:
    from . import services as hub

    return hub.priv(argv, timeout=timeout)


def gateway() -> str:
    """The hotspot gateway address clients can reach Splitwire on."""
    cfg = load_app_config()
    bind = str(
        os.environ.get("SPLITWIRE_LAN_BIND") or cfg.get("splitwire_lan_bind") or DEFAULT_GATEWAY
    ).strip()
    return bind or DEFAULT_GATEWAY


# ------------------------------------------------------------------- status


def status(force: bool = False) -> dict[str, Any]:
    """Normalized Splitwire status; never raises.

    A short TTL keeps a 2.5 s UI poll from shelling out to warp-cli four times
    per tick; start/stop always invalidate it.
    """
    global _STATUS_AT, _STATUS_CACHE
    now = time.monotonic()
    if not force and _STATUS_CACHE is not None and now - _STATUS_AT < STATUS_TTL:
        return dict(_STATUS_CACHE)
    result = _status_uncached()
    _STATUS_CACHE, _STATUS_AT = result, now
    return dict(result)


def _invalidate() -> None:
    global _STATUS_CACHE
    _STATUS_CACHE = None


def _status_uncached() -> dict[str, Any]:
    if not available():
        return {
            "available": False,
            "phase": "off",
            "mode": "off",
            "error": None,
            "endpoint": None,
            "pac_url": None,
            "socks": None,
            "health": None,
            "detail": "splitwire-cli not installed",
        }
    data = _json_call(["status"], timeout=15)
    if not data or data.get("_rc") != 0:
        return {
            "available": True,
            "phase": "off",
            "mode": "off",
            "error": None,
            "endpoint": None,
            "pac_url": None,
            "socks": None,
            "health": None,
            "detail": "daemon not running",
        }
    state = data.get("state") or {}
    warp = data.get("warp") or {}
    health = state.get("health")
    return {
        "available": True,
        "phase": str(state.get("phase") or "off"),
        "mode": str(state.get("mode") or "off"),
        "error": state.get("error"),
        "endpoint": state.get("endpoint") or warp.get("endpoint"),
        "pac_url": state.get("pac_url"),
        "socks": state.get("socks_proxy"),
        "http_proxy": state.get("http_proxy"),
        "bind": state.get("bind"),
        "health": health,
        "desktop_backend": state.get("desktop_backend"),
        "warp_connected": bool(warp.get("connected")),
        "warp_full_tunnel": bool(warp.get("full_tunnel")),
        "registration": warp.get("registration") or {},
        "install_hint": warp.get("install_hint"),
        "daemon": bool(data.get("daemon_running")),
        "ciadpi": bool(data.get("ciadpi_running")),
    }


def progress() -> str | None:
    """Latest endpoint-hunt progress line from the daemon event ring."""
    events = _json_call(["events"], timeout=10)
    if not events:
        return None
    items = events.get("events") if isinstance(events, dict) else events
    if not isinstance(items, list):
        return None
    for ev in reversed(items):
        if isinstance(ev, dict) and ev.get("kind") == "warp_progress":
            return str(ev.get("message") or "") or None
    return None


def health() -> dict[str, Any] | None:
    """Run Splitwire's routed health check (never a direct probe)."""
    data = _json_call(["health"], timeout=180)
    if not data or data.get("_rc") != 0:
        return None
    return data


def log_tail(lines: int = 80) -> str:
    """Combined daemon + ciadpi log tail for the diagnostic view."""
    state_dir = Path(os.environ.get("XDG_STATE_HOME", Path.home() / ".local/state")) / "splitwire"
    chunks: list[str] = []
    for name in ("splitwire.log", "ciadpi.log"):
        path = state_dir / name
        if not path.is_file():
            continue
        try:
            text = path.read_text(encoding="utf-8", errors="replace").splitlines()
            chunks.append(f"--- {name} (last {lines}) ---\n" + "\n".join(text[-lines:]))
        except OSError:
            continue
    return "\n\n".join(chunks) or "no Splitwire logs yet"


# ----------------------------------------------------------------- lifecycle


def _ap_has_ip(gateway: str) -> bool:
    rc, out = _run(["ip", "-4", "-o", "addr", "show", "dev", _ap_iface()], timeout=10)
    return rc == 0 and f"inet {gateway}/" in out


def start(mode: str) -> tuple[bool, str]:
    """Start WARP or the SNI bypass.  Returns (ok, message)."""
    mode = mode if mode in ("warp", "bypass") else "warp"
    _invalidate()
    # Switching WARP -> bypass leaves client routing behind otherwise.
    remove_routing()
    if not available():
        return False, "splitwire-cli not installed (run Splitwire's linux/install.sh)"
    if mode == "bypass":
        # Clients reach ciadpi/PAC through the hotspot gateway only.  Splitwire
        # rejects wildcard or public bind addresses.
        if not _ap_has_ip(gateway()):
            return False, f"hotspot gateway {gateway()} is not up; start the hotspot first"
        if not _set("lan_bind", gateway()):
            return False, f"could not bind Splitwire to {gateway()}"
        if not _set("desktop_proxy", False):
            return False, "could not disable desktop proxy for headless use"
    else:
        if not _set("find_endpoint", True):
            return False, "could not enable endpoint search"
        if not _set("desktop_proxy", False):
            return False, "could not disable desktop proxy"

    data = _json_call(["start", "--mode", mode], timeout=900)
    if not data or data.get("_rc") != 0:
        err = (data or {}).get("error") or {}
        msg = err.get("message") if isinstance(err, dict) else None
        remove_routing()
        return False, msg or "Splitwire failed to start"

    if mode == "warp":
        ok, msg = apply_routing()
        if not ok:
            _json_call(["stop"], timeout=60)
            remove_routing()
            return False, msg
    _invalidate()
    return True, f"Splitwire {mode} active"


def stop() -> tuple[bool, str]:
    """Stop Splitwire and remove every hotspot routing artifact."""
    _invalidate()
    remove_routing()
    if not available():
        return True, "no Splitwire install"
    data = _json_call(["stop"], timeout=90)
    _invalidate()
    if data and data.get("_rc") == 0:
        return True, "Splitwire stopped"
    return False, "Splitwire stop failed (rules were still removed)"


def apply_routing() -> tuple[bool, str]:
    """Route hotspot-client traffic through the active WARP full tunnel.

    The default route inside WARP lives in its own policy table on Linux.  A
    rule with a lower preference than NetworkManager's VPN-bypass rules (30)
    sends only ``10.42.0.0/24`` there; the host itself keeps its normal route.
    A dedicated nftables table clamps TCP MSS for WireGuard's 1280-byte MTU and
    masquerades client traffic to the WARP interface.
    """
    iface = WARP_IFACE
    table = None
    deadline = time.monotonic() + 10
    while time.monotonic() < deadline:
        table = _warp_table(iface)
        if table:
            break
        time.sleep(0.5)
    if not table:
        return False, f"WARP interface {iface} has no default route yet"

    lan = _lan_cidr(gateway())
    state: dict[str, Any] = {"iface": iface, "table": table, "lan": lan, "rule": False, "route": False, "nft": False}

    if table != "main":
        # Persist intent first: a crash between the rule and the state write
        # would otherwise leave an unowned policy rule behind.
        state["rule"] = True
        state["route"] = True
        _write_state(state)
        rc, out = _priv(["ip", "rule", "add", "pref", str(RULE_PREF), "from", lan, "lookup", table])
        if rc != 0 and "File exists" not in out:
            remove_routing()
            return False, f"could not add WARP policy rule: {out}"

        # Keep the LAN directly reachable inside the WARP table so clients can
        # still talk to the gateway and to each other.
        rc, out = _priv(["ip", "route", "add", lan, "dev", _ap_iface(), "scope", "link", "table", table])
        if rc != 0 and "File exists" not in out:
            logger.warning("splitwire: LAN route in table %s: %s", table, out)

    # Record intent before creating the table: a crash mid-apply must still be
    # recoverable by the next cleanup.
    state["nft"] = True
    _write_state(state)

    ruleset = f"""table inet {NFT_TABLE} {{
  chain forward {{
    type filter hook forward priority filter; policy accept;
    iifname "{_ap_iface()}" oifname "{iface}" tcp flags syn tcp option maxseg size set rt mtu
    iifname "{iface}" oifname "{_ap_iface()}" tcp flags syn tcp option maxseg size set rt mtu
    iifname "{_ap_iface()}" meta nfproto ipv6 drop
  }}
  chain postrouting {{
    type nat hook postrouting priority srcnat; policy accept;
    ip saddr {lan} oifname "{iface}" masquerade
  }}
}}
"""
    ok, out = _nft_apply(ruleset)
    if not ok:
        remove_routing()
        return False, f"could not install hotspot Splitwire firewall: {out}"
    state["nft"] = True
    _write_state(state)
    logger.info("splitwire: client traffic routed via %s table %s", iface, table)
    return True, f"clients routed through WARP ({iface}, table {table})"


def remove_routing() -> None:
    """Idempotently remove rules, routes and the nftables table we created."""
    state = _read_state()
    if state:
        if state.get("nft"):
            _nft_delete()
        if state.get("rule"):
            _priv(
                [
                    "ip",
                    "rule",
                    "del",
                    "pref",
                    str(RULE_PREF),
                    "from",
                    str(state.get("lan") or _lan_cidr(gateway())),
                    "lookup",
                    str(state.get("table")),
                ]
            )
        if state.get("route"):
            _priv(
                [
                    "ip",
                    "route",
                    "del",
                    str(state.get("lan") or _lan_cidr(gateway())),
                    "dev",
                    _ap_iface(),
                    "scope",
                    "link",
                    "table",
                    str(state.get("table")),
                ]
            )
        try:
            STATE_FILE.unlink(missing_ok=True)
        except OSError:
            pass


def reconcile_startup() -> None:
    """Drop routing left by a crashed run and never resume a stale tunnel.

    A fresh launch starts with the shield off: the user can re-enable it, but
    an orphaned WARP route or nftables table must not silently persist.
    """
    remove_routing()
    try:
        cfg = load_app_config()
        if cfg.get("splitwire_mode") in ("warp", "bypass"):
            stop()
            cfg["splitwire_mode"] = "off"
            from .config import save_app_config

            save_app_config(cfg)
    except Exception as e:
        logger.warning("splitwire: startup reconciliation failed: %s", e)


def diagnostics() -> str:
    """Plain-text diagnostic blob for the UI/download button."""
    st = status()
    lines = ["# Splitwire diagnostics", f"generated: {time.strftime('%Y-%m-%d %H:%M:%S')}"]
    for key in (
        "available",
        "phase",
        "mode",
        "endpoint",
        "pac_url",
        "socks",
        "bind",
        "warp_connected",
        "warp_full_tunnel",
        "daemon",
        "ciadpi",
        "error",
    ):
        lines.append(f"{key}: {st.get(key)}")
    if st.get("health"):
        lines.append("health: " + json.dumps(st["health"], sort_keys=True))
    table = _warp_table(WARP_IFACE)
    lines.append(f"warp_table: {table or 'none'}")
    lines.append("\n## logs\n" + log_tail())
    return "\n".join(lines)


# ------------------------------------------------------------- implementation


def _ap_iface() -> str:
    from . import services as hub

    return hub.AP_IF


def _lan_cidr(address: str) -> str:
    parts = address.split(".")
    if len(parts) != 4:
        return "10.42.0.0/24"
    return ".".join(parts[:3]) + ".0/24"


def _warp_table(iface: str) -> str | None:
    """Find the policy table holding WARP's routes.

    Current WARP splits the internet into a long list of prefixes instead of installing a
    ``default`` route, so any route through the interface identifies the table. A default
    route is preferred when an older client still installs one.
    """
    rc, out = _run(["ip", "-4", "route", "show", "table", "all"], timeout=10)
    if rc != 0:
        return None
    defaults: list[str] = []
    others: list[str] = []
    for line in out.splitlines():
        fields = line.split()
        if "dev" not in fields or fields[fields.index("dev") + 1] != iface:
            continue
        m = re.search(r"\btable\s+(\S+)", line)
        table = m.group(1) if m else "main"
        if table in ("local", "default", "unspec"):
            continue
        (defaults if fields[0] == "default" else others).append(table)
    # Prefer a dedicated table; WARP normally uses one even if it also touches main.
    for group in (defaults, others):
        for t in group:
            if t != "main":
                return t
        if group:
            return group[0]
    return None


def _read_state() -> dict[str, Any] | None:
    try:
        return json.loads(STATE_FILE.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError):
        return None


def _write_state(state: dict[str, Any]) -> None:
    try:
        CONFIG_DIR.mkdir(parents=True, exist_ok=True)
        tmp = STATE_FILE.with_suffix(".tmp")
        tmp.write_text(json.dumps(state, indent=2), encoding="utf-8")
        tmp.replace(STATE_FILE)
    except OSError as e:
        logger.warning("splitwire: could not persist routing state: %s", e)


def _nft_apply(ruleset: str) -> tuple[bool, str]:
    _nft_delete()
    path = None
    try:
        with tempfile.NamedTemporaryFile("w", suffix=".nft", delete=False, encoding="utf-8") as f:
            f.write(ruleset)
            path = f.name
        rc, out = _priv(["nft", "-f", path])
        return rc == 0, out
    finally:
        if path:
            try:
                os.unlink(path)
            except OSError:
                pass


def _nft_delete() -> None:
    rc, _ = _priv(["nft", "list", "table", "inet", NFT_TABLE])
    if rc == 0:
        _priv(["nft", "delete", "table", "inet", NFT_TABLE])
