"""Replay the golden fixtures against the Rust server and report drift.

Usage: .venv/bin/python parity/compare.py [--only SUBSTRING] [--verbose]

Each case gets its own server process and its own copy of the synthetic seed,
mirroring how the fixtures were captured: TZ=UTC, the clock-driven values pinned
via the manifest, and the same password and plugin token. A case passes when the
response (status, content type, redirect, cache headers, cookie, body) and the
per-table database digests afterwards both match.
"""

import argparse
import base64
import hashlib
import http.server
import json
import os
import pathlib
import re
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time

import httpx

ROOT = pathlib.Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))

from parity.seed import UPSTREAMS, copy_db, pin_mtimes, synthetic_seed

BIN = ROOT / "target" / "debug" / "athenaeum"
TOKEN_RE = re.compile(r"\d+\|[0-9a-f]{32}\|[0-9a-f]{64}")


def normalize_cookie(value: str) -> str:
    parts = []
    for part in value.split(";"):
        part = part.strip()
        if "=" in part:
            name, _, raw = part.partition("=")
            raw = TOKEN_RE.sub("<token>", raw)
            if name == "expires":
                raw = "<date>"
            parts.append(f"{name}={raw}")
        else:
            parts.append(part)
    return "; ".join(parts)


def capture_response(response) -> dict:
    content_type = response.headers.get("content-type", "")
    out = {
        "status": response.status_code,
        "content_type": content_type,
        "location": response.headers.get("location"),
        "cache_control": response.headers.get("cache-control"),
        "content_disposition": response.headers.get("content-disposition"),
    }
    cookie = response.headers.get("set-cookie")
    if cookie:
        out["set_cookie"] = normalize_cookie(cookie)
    if content_type.startswith(("text/", "application/json")):
        out["body"] = response.content.decode("utf-8", "replace")
    else:
        out["body_sha256"] = hashlib.sha256(response.content).hexdigest()
        out["body_size"] = len(response.content)
    return out


SKIP_TABLES: set[str] = set()

SPINE_RE = re.compile(r'"(bg|fg)":"#[0-9a-fA-F]{6}"')


def mask_spine(body: str) -> str:
    return SPINE_RE.sub(r'"\1":"<color>"', body)


def digests(db_path: pathlib.Path, mask_spine: bool = False) -> tuple[dict, int]:
    import sqlite3

    con = sqlite3.connect(f"file:{db_path}?mode=ro", uri=True)
    con.row_factory = sqlite3.Row
    out = {}
    names = [r[0] for r in con.execute(
        "SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name")]
    for name in names:
        rows = [dict(r) for r in con.execute(f"SELECT * FROM {name} ORDER BY rowid")]
        if mask_spine and name == "books":
            for row in rows:
                row.pop("spine_bg", None)
                row.pop("spine_fg", None)
        out[name] = {
            "rows": len(rows),
            "sha256": hashlib.sha256(
                json.dumps(rows, sort_keys=True, ensure_ascii=False).encode()).hexdigest(),
        }
    version = con.execute("PRAGMA user_version").fetchone()[0]
    con.close()
    return out, version


def start_stub():
    class Handler(http.server.BaseHTTPRequestHandler):
        def do_GET(self):
            for fragment, payload in UPSTREAMS:
                if fragment in self.path:
                    if isinstance(payload, bytes):
                        body, kind = payload, "image/jpeg"
                    else:
                        body, kind = json.dumps(payload).encode(), "application/json"
                    self.send_response(200)
                    self.send_header("Content-Type", kind)
                    self.send_header("Content-Length", str(len(body)))
                    self.end_headers()
                    self.wfile.write(body)
                    return
            self.send_response(404)
            self.send_header("Content-Length", "0")
            self.end_headers()

        def log_message(self, *args):
            pass

    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    return server


def free_port() -> int:
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def start_server(db_path: pathlib.Path, manifest: dict, stub_base: str) -> tuple[subprocess.Popen, str]:
    port = free_port()
    env = {
        **os.environ,
        "ATHENAEUM_DB": str(db_path),
        "ATHENAEUM_PORT": str(port),
        "ATHENAEUM_PASSWORD": manifest["password"],
        "ATHENAEUM_PLUGIN_TOKEN": manifest["plugin_token"],
        "ATHENAEUM_STATIC_V": str(manifest.get("static_v", 1700000000)),
        "TZ": "UTC",
        "ATHENAEUM_STUB_HTTP": stub_base,
        "ATHENAEUM_NOW": str(manifest["frozen_ts"]),
    }
    process = subprocess.Popen(
        [str(BIN)], cwd=str(ROOT), env=env,
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )
    base = f"http://127.0.0.1:{port}"
    deadline = time.time() + 15
    while time.time() < deadline:
        try:
            httpx.get(base + "/login", timeout=1, follow_redirects=False)
            return process, base
        except httpx.HTTPError:
            if process.poll() is not None:
                raise RuntimeError(f"server exited with {process.returncode}")
            time.sleep(0.05)
    raise RuntimeError("server did not become ready")


def replay(client: httpx.Client, request: dict) -> list[dict]:
    files = {
        name: (spec["filename"], base64.b64decode(spec["b64"]), spec["content_type"])
        for name, spec in (request.get("files") or {}).items()
    }
    responses = []
    for _ in range(request.get("repeat", 1)):
        response = client.request(
            request["method"],
            request["path"],
            data=request.get("data"),
            json=request.get("json"),
            files=files or None,
            headers=request.get("headers"),
        )
        responses.append(capture_response(response))
    return responses


def describe(expected: dict, actual: dict, expected_db: dict, actual_db: dict) -> str:
    if expected["status"] != actual["status"]:
        return f"status {actual['status']} != {expected['status']}"
    for field in ("content_type", "location", "cache_control", "content_disposition", "set_cookie"):
        if expected.get(field) != actual.get(field):
            return f"{field} {actual.get(field)!r} != {expected.get(field)!r}"
    if expected.get("body") != actual.get("body"):
        if "body" in expected:
            a, b = expected["body"], actual.get("body") or ""
            i = next((i for i, (x, y) in enumerate(zip(a, b)) if x != y), min(len(a), len(b)))
            return f"body differs at {i} ({len(a)} vs {len(b)} bytes): {a[max(0,i-40):i+40]!r}"
        return "binary body differs"
    for table, want in expected_db.items():
        if SKIP_TABLES and table in SKIP_TABLES:
            continue
        got = actual_db.get(table)
        if got != want:
            return f"db table {table} {got} != {want}"
    return ""


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--dir", default=str(ROOT / "parity" / "fixtures"))
    parser.add_argument("--only", default=None, help="substring filter on case file names")
    parser.add_argument("--verbose", action="store_true")
    parser.add_argument("--max-failures", type=int, default=15)
    parser.add_argument("--ignore-spine-colors", action="store_true",
                        help="treat the adaptive-palette spine shades as free; Pillow and the Rust port disagree by a few units")
    args = parser.parse_args()

    if args.ignore_spine_colors:
        SKIP_TABLES.add("books")
    fixture_dir = pathlib.Path(args.dir)
    manifest = json.loads((fixture_dir / "manifest.json").read_text())
    cases = [p for p in sorted(fixture_dir.glob("*.json")) if p.name != "manifest.json"]
    if args.only:
        cases = [p for p in cases if args.only in p.name]
    if not cases:
        print("no cases")
        return 2

    seed_root = pathlib.Path(tempfile.mkdtemp(prefix="athenaeum-seed-"))
    seed_name = manifest.get("seed", "synthetic")
    if seed_name == "synthetic":
        seed_db = seed_root / "synthetic.db"
        synthetic_seed(seed_db)
        pin_mtimes(seed_root / "covers")
    else:
        seed_db = seed_root / "seed.db"
        copy_db(fixture_dir / seed_name, seed_db)
        shutil.copytree(fixture_dir / "covers", seed_root / "covers")

    stub = start_stub()
    stub_base = f"http://127.0.0.1:{stub.server_address[1]}"

    passed = 0
    failures = []
    kinds = {}
    for path in cases:
        doc = json.loads(path.read_text())
        work = pathlib.Path(tempfile.mkdtemp(prefix="athenaeum-case-"))
        db_path = work / "athenaeum.db"
        copy_db(seed_db, db_path)
        shutil.copytree(seed_root / "covers", work / "covers")
        process = None
        try:
            process, base = start_server(db_path, manifest, stub_base)
            client = httpx.Client(base_url=base, follow_redirects=False, timeout=20)
            if doc["request"].get("auth"):
                client.post("/login", data={"password": manifest["password"]})
            responses = replay(client, doc["request"])
            client.close()
            actual_db, actual_version = digests(db_path, args.ignore_spine_colors)
        finally:
            if process is not None:
                process.terminate()
                process.wait(timeout=10)
            shutil.rmtree(work, ignore_errors=True)

        reason = ""
        if args.ignore_spine_colors:
            for expected in doc["responses"]:
                if "body" in expected:
                    expected["body"] = mask_spine(expected["body"])
            for actual in responses:
                if "body" in actual:
                    actual["body"] = mask_spine(actual["body"])
        for expected, actual in zip(doc["responses"], responses):
            reason = describe(expected, actual, doc.get("db", {}), actual_db)
            if reason:
                break
        if not reason and actual_version != doc.get("db_user_version"):
            reason = f"user_version {actual_version} != {doc.get('db_user_version')}"
        if reason:
            kind = reason.split(" ")[0]
            kinds[kind] = kinds.get(kind, 0) + 1
            failures.append((path.stem, reason))
        else:
            passed += 1
            if args.verbose:
                print(f"pass {path.stem}")

    shutil.rmtree(seed_root, ignore_errors=True)
    stub.shutdown()

    print(f"\n{passed}/{len(cases)} cases match")
    if failures:
        print("mismatch kinds:", ", ".join(f"{k}={v}" for k, v in sorted(kinds.items())))
        for name, reason in failures[: args.max_failures]:
            print(f"  {name}: {reason}")
        if len(failures) > args.max_failures:
            print(f"  ... {len(failures) - args.max_failures} more")
    return 0 if passed == len(cases) else 1


if __name__ == "__main__":
    sys.exit(main())
