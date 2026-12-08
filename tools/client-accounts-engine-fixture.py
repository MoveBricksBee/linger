"""Exercise Linger's account switcher with the installed Codex engine and loopback accounts."""
import argparse
import json
import os
from pathlib import Path
import runpy
import subprocess
import tempfile
import threading
import time
from http.server import ThreadingHTTPServer


fixture = runpy.run_path(str(Path(__file__).with_name("chatgpt-reset-engine-fixture.py")))
workspace_ids = {
    "A": "5709254d-c503-4182-b051-f4e842b34cf1",
    "B": "9f24e7a6-68f3-400c-ade0-00be028ad019",
    "C": "dd03470d-7c12-4e23-aece-c1b7bc9e5a42",
}


class Usage(fixture["Upstream"]):
    def do_GET(self):
        key = self.server.identities.get(self.headers.get("Authorization"))
        if self.path.startswith("/api/codex/accounts/check"):
            workspaces = [workspace_ids[key]] if key else workspace_ids.values()
            return self.answer({"accounts": [
                {"id": workspace, "workspace_backend_origin": "https://chatgpt.com",
                 "account_routing_override": "NO_CONSTRAINT"} for workspace in workspaces
            ]})
        if not key:
            return self.answer({"error": "unrecognized fixture identity"}, 401)
        workspace = workspace_ids[key]
        if self.path == "/api/codex/usage":
            used = 100 if (self.server.root / ("empty-" + key)).exists() else 21
            self.server.usage_reads.add(key)
            return self.answer({
                "account_id": workspace, "user_id": "fixture-user-" + key.lower(),
                "plan_type": "plus", "rate_limit": {"allowed": used < 100, "limit_reached": used == 100,
                    "primary_window": {"used_percent": used, "limit_window_seconds": 18000,
                                       "reset_after_seconds": 3600, "reset_at": int(time.time()) + 3600},
                    "secondary_window": None}})
        if self.path == "/api/codex/rate-limit-reset-credits":
            return self.answer({"available_count": 0, "credits": []})
        return self.answer({})

    def do_POST(self):
        self.server.writes.append(self.path)
        self.answer({"error": "read-only upstream"}, 405)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("test_binary", type=Path)
    binary = parser.parse_args().test_binary.resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="linger-client-accounts-") as folder:
        root = Path(folder).resolve()
        with ThreadingHTTPServer(("127.0.0.1", 0), Usage) as server:
            base = f"http://127.0.0.1:{server.server_port}"
            server.identities = {}
            server.root, server.usage_reads, server.writes = root, set(), []
            for key, workspace in workspace_ids.items():
                profile = root / key
                profile.mkdir()
                make_auth = fixture["auth"]
                make_auth.__globals__["ACCOUNT"] = workspace
                auth = make_auth("fixture-user-" + key.lower())
                server.identities["Bearer " + auth["tokens"]["access_token"]] = key
                (profile / "auth.json").write_text(json.dumps(auth), encoding="utf-8")
                (profile / "config.toml").write_text(
                    f'cli_auth_credentials_store="file"\nchatgpt_base_url="{base}"\n'
                    '[features]\napps=false\nplugins=false\nhooks=false\n', encoding="utf-8")
            default = root / "default"
            default.mkdir()
            env = {k: v for k, v in os.environ.items() if not k.upper().startswith(("OPENAI_", "CHATGPT_", "CODEX_"))}
            env.update(CODEX_HOME=str(default), NO_PROXY="localhost,127.0.0.1",
                       LINGER_TEST_CLIENT_ACCOUNTS_BASE=base, LINGER_CLIENT_ACCOUNTS_FIXTURE=str(root))
            worker = threading.Thread(target=server.serve_forever, daemon=True)
            worker.start()
            try:
                subprocess.run([str(binary), "client_account_commands::tests::installed_engine_manual_and_exhausted_switch",
                                "--exact", "--ignored", "--nocapture"], env=env, cwd=root, timeout=220, check=True,
                               creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
                assert server.usage_reads == set(workspace_ids), server.usage_reads
                assert not server.writes, server.writes
                print("Fixture identities and prioritized failover verified; no model or credential writes upstream.")
            finally:
                server.shutdown()
                worker.join(timeout=3)


if __name__ == "__main__":
    main()
