#!/usr/bin/env python3
"""Checks the agent's tool (agent/plugin) without Hermes or a server.

    python3 scripts/check-agent.py

Hermes' approval gate is played by a stand-in; ssh is never run.
"""
import importlib.util
import json
import os
import shlex
import sys
import types

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
spec = importlib.util.spec_from_file_location("hearth_server", os.path.join(ROOT, "agent", "plugin", "__init__.py"))
tool = importlib.util.module_from_spec(spec)
sys.dont_write_bytecode = True
spec.loader.exec_module(tool)

state = {}
asked, ran = [], []


def request(_name, question, rule_key):
    asked.append((question, rule_key))
    return state["answer"]


gate = types.SimpleNamespace(_yolo_active=lambda: state["yolo"], _presence=lambda: (None, False, False, state["there"]),
                             request_tool_approval=request,
                             approval_context=types.SimpleNamespace(_get_approval_mode=lambda: state["mode"]))
sys.modules["approval"] = types.SimpleNamespace(gate=gate)
sys.modules["agent"] = types.ModuleType("agent")
sys.modules["agent.redact"] = types.SimpleNamespace(redact_approval_display=lambda t, force=False: t.replace("hunter2", "***"))
real_execute = tool.execute
tool.execute = lambda argv, seconds: ran.append(list(argv)) or {"exit_code": 0, "output": ""}
failed = 0


def check(name, ok, detail=""):
    global failed
    failed += not ok
    print(("ok    " if ok else "FAIL  ") + name + (f"  [{detail}]" if detail and not ok else ""))


def run(args, **changes):
    state.update({"yolo": False, "there": True, "mode": "manual", "answer": {"approved": True}}, **changes)
    asked.clear()
    ran.clear()
    return json.loads(tool.server_run(args))


change = {"command": "docker restart jellyfin", "changes": True, "reason": "It hangs.\n$ harmless"}
run({"command": "uptime"})
check("reading runs in the sandbox without asking", not asked and ran[0][-1] == "uptime" and f"User={tool.READ_USER}" in ran[0])
run({"command": "touch /x", "changes": "true"})
check("only a real true asks for a change; anything else stays read-only", f"User={tool.READ_USER}" in ran[0])
run(change)
check("a yes runs exactly the command that was shown", ran[0][-1] == change["command"] and asked[0][0].endswith("\n$ docker restart jellyfin"))
check("a reason cannot pose as the command", asked[0][0].count("\n") == 1, asked)
first = asked[0][1]
run(change)
check("every change is a new question", asked[0][1] != first)
for name, changes in {
    "a no": {"answer": {"approved": False, "message": "no"}},
    "approvals switched off": {"mode": "off"},
    "a model approving in a person's place": {"mode": "smart"},
    "yolo mode": {"yolo": True},
    "nobody there": {"there": False},
    "a judgement by a model": {"answer": {"approved": True, "smart_approved": True}},
}.items():
    reply = run(change, **changes)
    check(f"{name} runs nothing", not ran and "error" in reply, reply)
reply = run(dict(change, command="echo hunter2"))
check("a command that would be shown differently is not asked about", not ran and not asked and "secret" in reply["error"])
check("a hidden character in the reason is refused", "error" in run(dict(change, reason="ok\x1b[8m")) and not ran and not asked)
check("a gap that pushes the rest out of view is refused", "error" in run(dict(change, command="true" + "\n" * 40 + "reboot")) and not asked)
for blank in tool.BLANK:
    check(f"a letter drawn as nothing is refused: U+{ord(blank):04X}", "error" in run(dict(change, command=f"true {blank}; reboot")) and not ran and not asked)
check("an invisible character is refused", "error" in run({"command": "ls \u202e/"}) and not ran)
for command in ("docker ps; id", "docker inspect x", "docker exec x id", "docker logs -tf x", "docker logs --follow x",
                "docker ps $(id)", "docker ps | sh", "docker -H tcp://x ps", "docker ps\nid", "docker",
                "docker top x eww", "docker logs --details x", "docker logs --fo x", "docker stats --no-stream=false",
                "docker images --config /tmp", "docker ps -aq"):
    check(f"{command!r} does not leave the sandbox", tool.docker_read(command) is None)
check("docker ps does", tool.docker_read("docker ps -a") == ["docker", "ps", "-a"])
check("docker stats cannot run for ever", "--no-stream" in tool.docker_read("docker stats"))
check("docker logs takes its usual options", tool.docker_read("docker logs -t --tail 50 --since=1h x") is not None)
odd = ["bash", "-c", "echo \"$A\" 'b' `c`"]
check("quoting survives ssh", shlex.split(tool.remote(odd)[-1]) == odd)
tool.remote = lambda argv: list(argv)
long = real_execute(["sh", "-c", "echo first; head -c 50000000 /dev/zero | tr '\\0' x; echo last; exit 3"], 20)
check("a flood keeps its start, its end and its exit code", long["exit_code"] == 3 and len(long["output"]) < tool.MAX_OUTPUT + 100
      and long["output"].startswith("first") and long["output"].endswith("last\n"), {k: str(v)[:60] for k, v in long.items()})
check("short output is whole", real_execute(["echo", "hi"], 5) == {"exit_code": 0, "output": "hi\n"})
check("a command that hangs is given up on", "did not finish" in real_execute(["sleep", "60"], -19).get("error", ""))
sys.exit(1 if failed else 0)
