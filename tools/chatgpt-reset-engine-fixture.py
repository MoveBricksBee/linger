"""Run the installed Codex engine against a loopback-only reset-card fixture."""
import argparse
import base64
import datetime as dt
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import subprocess
import tempfile
import threading
import time


ACCOUNT = "9f24e7a6-68f3-400c-ade0-00be028ad019"
USER_A = "fixture-user-a"
USER_B = "fixture-user-b"
CARD_A1 = "fixture-card-a1"
CARD_A2 = "fixture-card-a2"
REQUEST_ID = "1a234567-1234-4234-8234-123456789012"


def auth(user):
    def encode(value):
        return base64.urlsafe_b64encode(json.dumps(value).encode()).decode().rstrip("=")

    token = ".".join((
        encode({"alg": "none", "typ": "JWT"}),
        encode({"exp": int(time.time()) + 3600, "email": user + "@example.invalid",
                "https://api.openai.com/auth": {"chatgpt_account_id": ACCOUNT,
                    "chatgpt_user_id": user, "user_id": user, "chatgpt_plan_type": "plus"}}),
        "Zml4dHVyZQ",
    ))
    return {"auth_mode": "chatgpt", "tokens": {"id_token": token, "access_token": token,
        "refresh_token": "fixture-only", "account_id": ACCOUNT}, "last_refresh": dt.datetime.now(dt.timezone.utc).isoformat()}


class Upstream(BaseHTTPRequestHandler):
    def log_message(self, *_args):
        pass

    def answer(self, payload, status=200):
        data = json.dumps(payload).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_GET(self):
        user = self.server.users.get(self.headers.get("Authorization"))
        if self.path == "/api/codex/accounts/check":
            return self.answer({"accounts": [{"id": ACCOUNT, "workspace_backend_origin": "https://chatgpt.com",
                "account_routing_override": "NO_CONSTRAINT"}]})
        if self.path == "/api/codex/usage" and user:
            with self.server.guard:
                used = 3 if self.server.effects and user == USER_A else 92
            return self.answer({"account_id": ACCOUNT, "user_id": user, "plan_type": "plus",
                "rate_limit": {"allowed": True, "limit_reached": False, "secondary_window": None,
                    "primary_window": {"used_percent": used, "limit_window_seconds": 604800,
                        "reset_after_seconds": 600, "reset_at": int(time.time()) + 600}}})
        if self.path == "/api/codex/rate-limit-reset-credits" and user:
            with self.server.guard:
                rows = [{"id": card, "reset_type": "codex_rate_limits", "status": "available",
                    "granted_at": "2026-01-01T01:00:00Z", "title": "Full reset"}
                    for card in self.server.inventory[user]]
            return self.answer({"available_count": len(rows), "credits": rows})
        return self.answer({})

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        user = self.server.users.get(self.headers.get("Authorization"))
        account = self.headers.get("ChatGPT-Account-Id")
        target = body.get("credit_id")
        key = body.get("redeem_request_id")
        with self.server.guard:
            self.server.calls.append((user, account, target, key))
            if self.path != "/api/codex/rate-limit-reset-credits/consume" or not user or account != ACCOUNT:
                return self.answer({"error": "bad fixture identity"}, 400)
            if (user, target, key) in self.server.effects:
                return self.answer({"code": "already_redeemed", "windows_reset": 0})
            if target not in self.server.inventory[user]:
                return self.answer({"code": "no_credit", "windows_reset": 0})
            self.server.inventory[user].remove(target)
            self.server.effects.append((user, target, key))
        # The server committed but the client did not receive a valid receipt.
        self.answer({"error": "lost fixture response"}, 502)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("test_binary", type=Path)
    args = parser.parse_args()
    tmp = Path(tempfile.gettempdir()).resolve()
    with tempfile.TemporaryDirectory(prefix="linger-reset-engine-", dir=tmp) as folder:
        home = Path(folder).resolve()
        assert home.parent == tmp and home.name.startswith("linger-reset-engine-")
        with ThreadingHTTPServer(("127.0.0.1", 0), Upstream) as server:
            a, b = auth(USER_A), auth(USER_B)
            server.guard = threading.Lock()
            server.users = {"Bearer " + a["tokens"]["access_token"]: USER_A,
                            "Bearer " + b["tokens"]["access_token"]: USER_B}
            # B shares A's workspace and even has a card with the same opaque ID.
            server.inventory = {USER_A: [CARD_A1, CARD_A2], USER_B: [CARD_A2]}
            server.calls, server.effects = [], []
            base = f"http://127.0.0.1:{server.server_port}"
            (home / "auth.json").write_text(json.dumps(a), encoding="utf-8")
            (home / "account-b.json").write_text(json.dumps(b), encoding="utf-8")
            for filename in ("auth.lock", "auth.json.lock"):
                (home / filename).touch()
            (home / "config.toml").write_text(
                f'cli_auth_credentials_store="file"\nchatgpt_base_url="{base}"\nweb_search="disabled"\n'
                '[features]\napps=false\nplugins=false\nhooks=false\nmemories=false\n',
                encoding="utf-8",
            )
            env = {**os.environ, "LINGER_RESET_TEST_HOME": str(home), "LINGER_RESET_TEST_BASE": base}
            env["NO_PROXY"] = "localhost,127.0.0.1"
            thread = threading.Thread(target=server.serve_forever, daemon=True)
            thread.start()
            try:
                test = subprocess.run([
                    str(args.test_binary.resolve()),
                    "quota::chatgpt_native::tests::installed_engine_exact_reset_against_loopback",
                    "--exact", "--ignored", "--nocapture",
                ], env=env, cwd=home, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                    text=True, encoding="utf-8", errors="replace", timeout=120,
                    creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
                print(test.stdout, end="")
                test.check_returncode()
                selected = (USER_A, ACCOUNT, CARD_A2, REQUEST_ID)
                assert server.calls == [selected, selected], server.calls
                assert server.effects == [(USER_A, CARD_A2, REQUEST_ID)], server.effects
                assert server.inventory == {USER_A: [CARD_A1], USER_B: [CARD_A2]}
                print("Native engine fixture passed: selected A2 once, A1 and B unchanged, same UUID on retry.")
            finally:
                server.shutdown()
                thread.join(timeout=5)


if __name__ == "__main__":
    main()
