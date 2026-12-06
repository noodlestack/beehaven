#!/usr/bin/env python3
"""
Beehaven v0.3.0 — Zero-Dependency Apache Guacamole Sandbox Companion CLI

Inspired by the Python Apache Guacamole ecosystem (`pyguacamole`, `guacapy`),
this helper lets developers probe `guacd` (`apache/guacamole-server`), speak a
raw Guacamole protocol handshake check, and start/stop the local Docker `guacd`
+ VNC sandbox stack in one command.
"""

import argparse
import os
import socket
import subprocess
import sys
from pathlib import Path


def encode_guac(opcode: str, *args: str) -> bytes:
    parts = [f"{len(opcode)}.{opcode}"]
    for a in args:
        parts.append(f"{len(a)}.{a}")
    return (",".join(parts) + ";").encode("utf-8")


def probe_guacd(host: str, port: int, timeout: float = 2.0) -> int:
    print(f"Probing Apache guacd at {host}:{port} ...")
    try:
        with socket.create_connection((host, port), timeout=timeout) as sock:
            sock.sendall(encode_guac("select", "ssh"))
            data = sock.recv(4096).decode("utf-8", errors="replace")
            if "4.args," in data:
                print(f"[OK] guacd responded with valid Guacamole handshake: {data[:120]}...")
                return 0
            print(f"[WARN] Unexpected response from {host}:{port}: {data[:120]}")
            return 1
    except OSError as exc:
        print(f"[OFFLINE] Could not reach guacd at {host}:{port}: {exc}")
        print("Tip: start it with `python scripts/guac_sandbox_ctl.py up`")
        return 1


def compose_file() -> Path:
    return Path(__file__).resolve().parent.parent / "docker" / "guacamole-sandbox.compose.yml"


def run_compose(extra_args: list[str]) -> int:
    cf = compose_file()
    if not cf.exists():
        print(f"[ERROR] Compose file not found: {cf}", file=sys.stderr)
        return 1
    cmd = ["docker", "compose", "-f", str(cf), *extra_args]
    print("Running:", " ".join(cmd))
    return subprocess.call(cmd)


def main() -> int:
    parser = argparse.ArgumentParser(
        description="Beehaven Apache Guacamole (`guacd`) & Sandbox Companion CLI"
    )
    sub = parser.add_subparsers(dest="command", required=True)

    p_probe = sub.add_parser("probe", help="Test Guacamole protocol handshake against guacd")
    p_probe.add_argument("--host", default=os.environ.get("GUACD_HOST", "127.0.0.1"))
    p_probe.add_argument("--port", type=int, default=int(os.environ.get("GUACD_PORT", "4822")))

    p_up = sub.add_parser("up", help="Start local Apache guacd (and optional VNC sandbox)")
    p_up.add_argument("--with-vnc", action="store_true", help="Also start isolated VNC sandbox container")

    sub.add_parser("down", help="Stop local Apache guacd & sandbox containers")
    sub.add_parser("status", help="Show Docker Compose status for Beehaven Guacamole stack")

    args = parser.parse_args()
    if args.command == "probe":
        return probe_guacd(args.host, args.port)
    if args.command == "up":
        extra = ["--profile", "sandbox", "up", "-d"] if args.with_vnc else ["up", "-d"]
        return run_compose(extra)
    if args.command == "down":
        return run_compose(["--profile", "sandbox", "down"])
    if args.command == "status":
        return run_compose(["--profile", "sandbox", "ps"])
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
