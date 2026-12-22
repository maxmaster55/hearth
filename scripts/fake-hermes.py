#!/usr/bin/env python3
"""A stand-in for the Hermes API, just enough for the Agent page.

    python3 scripts/fake-hermes.py PORT KEY

A message with "restart" in it asks for approval first; any other is answered
after one command. "slow" runs until it is stopped. Prints each answer it gets.
"""
import http.server
import json
import queue
import re
import sys
import uuid

PORT, KEY = int(sys.argv[1]), sys.argv[2]
RUNS = {}


class Handler(http.server.BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def reply(self, status, body):
        data = json.dumps(body).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def allowed(self):
        if self.headers.get("Authorization") == f"Bearer {KEY}":
            return True
        self.reply(401, {"error": "key"})
        return False

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers.get("Content-Length") or 0)) or b"{}")
        if not self.allowed():
            return
        if self.path == "/v1/runs":
            run = "run_" + uuid.uuid4().hex
            RUNS[run] = {"text": body["input"], "said": queue.Queue(), "prompt": None}
            return self.reply(202, {"run_id": run})
        run, _, verb = self.path.removeprefix("/v1/runs/").partition("/")
        if run not in RUNS:
            return self.reply(404, {})
        if verb == "stop":
            RUNS[run]["said"].put("stop")
            return self.reply(200, {})
        # The real one refuses a body with anything missing or extra.
        if set(body) != {"choice", "request_id", "execution_generation"}:
            return self.reply(400, {"error": "fields"})
        if body["request_id"] != RUNS[run]["prompt"] or body["execution_generation"] != 7:
            return self.reply(409, {"error": "stale"})
        RUNS[run]["prompt"] = None
        print("answer", body["choice"], flush=True)
        RUNS[run]["said"].put(body["choice"])
        return self.reply(200, {})

    def do_GET(self):
        if not self.allowed():
            return
        run = re.fullmatch(r"/v1/runs/(run_[0-9a-f]{32})/events", self.path)
        state = RUNS.get(run and run[1])
        if not state:
            return self.reply(404, {})
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()
        seq = 0

        def send(event, **fields):
            nonlocal seq
            seq += 1
            data = json.dumps({"event": event, "seq": seq, **fields})
            self.wfile.write(f"id: {seq}\ndata: {data}\n\n".encode())
            self.wfile.flush()

        if "slow" in state["text"]:
            send("tool.started", tool="server_run", preview="sleep 1000")
            state["said"].get()
            return send("run.cancelled")
        if "restart" not in state["text"]:
            send("tool.started", tool="tool_describe", preview="Reading tool details")
            send("tool.completed", tool="tool_describe", error=False)
            send("tool.started", tool="server_run", preview="uptime")
            send("tool.completed", tool="server_run", error=False, preview="")
            return send("run.completed", output="Up 3 days. <img src=x onerror=window.pwned=1>")
        command = "docker restart jellyfin"
        question = state["prompt"] = uuid.uuid4().hex
        send("tool.started", tool="server_run", tool_call_id="c1", preview=command)
        send("approval.request", kind="approval", prompt_id=state["prompt"], execution_generation=7,
             command="<server_run>", description=f"Jellyfin stopped answering.\n$ {command}")
        choice = state["said"].get()
        if choice == "stop":
            return send("run.cancelled")
        send("approval.settled", prompt_id=question, execution_generation=7)
        send("tool.completed", tool="server_run", tool_call_id="c1", error=choice == "deny", preview="")
        send("run.completed", output="Jellyfin is back." if choice == "once" else "Fine, I left it alone.")


http.server.ThreadingHTTPServer(("127.0.0.1", PORT), Handler).serve_forever()
