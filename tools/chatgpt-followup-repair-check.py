"""Read-only check of one desktop UserMessage in storage and the phone state API."""
import argparse
import json
import os
from pathlib import Path
import sqlite3
import urllib.parse
import urllib.request


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--thread", required=True)
    parser.add_argument("--item", required=True)
    parser.add_argument("--output", type=Path)
    args = parser.parse_args()
    root = Path(os.environ.get("CODEX_HOME", str(Path.home() / ".codex")))
    database = max(root.glob("state_*.sqlite"), key=lambda p: int(p.stem[6:]))
    with sqlite3.connect(database.as_uri() + "?mode=ro", uri=True) as db:
        row = db.execute("SELECT rollout_path FROM threads WHERE id=?", (args.thread,)).fetchone()
    assert row, "Exact source thread must exist"
    source = None
    with open(row[0], encoding="utf-8") as stream:
        for line in stream:
            record = json.loads(line)
            payload = record.get("payload", {})
            item = payload.get("item", {})
            if (record.get("type") == "event_msg" and payload.get("type") == "item_completed"
                    and item.get("type") == "UserMessage" and item.get("id") == args.item):
                source = payload
    assert source, "Structured source user item must exist"
    content = source["item"]["content"]
    assert all(block.get("type") == "text" for block in content), "This check expects a text-only followup"
    expected = "\n".join(block["text"] for block in content)
    profile = Path(os.environ["APPDATA"]) / "com.linger.app"
    stored = json.loads((profile / "sessions.json").read_text(encoding="utf-8"))
    bindings = [s for s in stored["sessions"] if s.get("chatgptThreadId") == args.thread
                and s.get("pageThreadId", args.thread) == args.thread]
    assert len(bindings) == 1, "Exact thread must have one consistent Linger binding"
    session = bindings[0]

    def check(messages):
        hits = [m for m in messages if m.get("chatgptUserItemId") == args.item]
        return (len(hits) == 1 and hits[0]["role"] == "user"
                and hits[0]["body"] == expected and hits[0]["ts"] == source["completed_at_ms"])

    settings = json.loads((profile / "settings.json").read_text(encoding="utf-8"))
    query = urllib.parse.urlencode({"k": settings["mobileSyncToken"], "view": session["id"]})
    url = "http://127.0.0.1:%d/api/state?%s" % (int(settings.get("mobileSyncPort", 7802)), query)
    with urllib.request.urlopen(url, timeout=20) as response:
        frame = json.load(response)
    active = frame.get("activeSession") or {}
    report = {"threadId": args.thread, "sessionId": session["id"], "userItemId": args.item,
              "sourceTimestamp": source["completed_at_ms"], "stored": check(session["messages"]),
              "phoneState": active.get("id") == session["id"] and check(active.get("messages", []))}
    report["ok"] = report["stored"] and report["phoneState"]
    if args.output:
        args.output.write_text(json.dumps(report, ensure_ascii=False, indent=2), encoding="utf-8")
    print(json.dumps(report, ensure_ascii=False))
    return 0 if report["ok"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
