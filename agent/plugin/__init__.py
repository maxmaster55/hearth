"""The Hearth agent's only tool: a shell on the one machine Hearth manages.

Nothing here tries to guess from a command's text whether it is harmless.
A command runs in one of two ways:

* Reading (the default) runs in a systemd sandbox as an unprivileged user:
  the file system is read-only, homes and app data are hidden, there is no
  network and no Docker socket. A command that tries to change something
  fails there, whatever it is called.
* Changing runs as root, and only after a person has said yes to that exact
  command. The answer is asked for here, in the tool: a profile with
  approvals switched off, or a run nobody is watching, gets a refusal.

The host is fixed below. The model cannot name another one.
"""

from __future__ import annotations

import json
import re
import shlex
import subprocess
import threading
import unicodedata
import uuid

TOOLSET = "hearth_server"
HOST = "server"
READ_USER = "hearth-agent"
READ_SECONDS = 60
CHANGE_SECONDS = 600
MAX_COMMAND = 4000
MAX_OUTPUT = 20_000

# Places that hold credentials or other people's data, hidden from reading.
HIDDEN = (
    "/run/docker.sock", "/run/containerd", "/run/user", "/run/tailscale", "/run/snapd.socket",
    "/run/snapd-snap.socket", "/run/cups", "/run/pcscd", "/run/avahi-daemon",
    "/run/systemd/resolve/io.systemd.Resolve", "/dev/shm", "/dev/mqueue",
    "/run/hearth-agent", "/var/lib/hearth", "/var/lib/docker", "/etc/hearth", "/etc/ssh",
    "/DATA/AppData", "/mnt/Storage1_hard-s/hermes-data",
)

_COMMON = (
    "sudo", "-n", "systemd-run", "--quiet", "--pipe", "--wait", "--collect",
    # Without this, systemd would expand $NAME in the command itself.
    "--expand-environment=no",
    # Gone before the ssh that waits for it gives up.
    "-p", "TimeoutStopSec=5",
)

READ_SANDBOX = _COMMON + (
    "-p", f"User={READ_USER}",
    "-p", "SupplementaryGroups=adm systemd-journal",
    "-p", "ProtectSystem=strict",
    "-p", "ProtectHome=yes",
    "-p", "PrivateTmp=yes",
    "-p", "PrivateDevices=yes",
    "-p", "PrivateNetwork=yes",
    "-p", "NoNewPrivileges=yes",
    "-p", "CapabilityBoundingSet=",
    "-p", "ProtectKernelTunables=yes",
    "-p", "ProtectKernelModules=yes",
    "-p", "ProtectControlGroups=yes",
    "-p", "RestrictNamespaces=yes",
    "-p", "RestrictSUIDSGID=yes",
    "-p", "InaccessiblePaths=" + " ".join(f"-{path}" for path in HIDDEN),
    "-p", "MemoryMax=512M",
    "-p", "TasksMax=128",
    "-p", "CPUQuota=100%",
    "-p", f"RuntimeMaxSec={READ_SECONDS}",
)

# Approved changes are root on this machine, and meant for this machine: no SSH
# keys to log in elsewhere with, no route to the tailnet or the LAN. This stops
# slips. A root command written to get around it could; the person reads it first.
CHANGE_SCOPE = _COMMON + (
    "-p", "InaccessiblePaths=-/home/maxmaster/.ssh -/root/.ssh",
    "-p", "IPAddressAllow=127.0.0.0/8 ::1/128 10.10.10.254",
    "-p", "IPAddressDeny=100.64.0.0/10 10.10.10.0/24",
    "-p", f"RuntimeMaxSec={CHANGE_SECONDS}",
)

# Docker's socket is as good as root, so the sandbox cannot have it. These
# read-only questions run outside it, as plain arguments and never in a shell,
# with only the options named here. Left out on purpose, because they print
# the secrets in a container's environment: `inspect`, `top` (`top x eww`)
# and `logs --details`.
DOCKER_READS = {
    "ps": {"-a", "--all", "-q", "--quiet", "-s", "--size", "-l", "--latest", "-n", "--last", "--filter"},
    "logs": {"-t", "--timestamps", "-n", "--tail", "--since", "--until"},
    "images": {"-a", "--all", "-q", "--quiet"},
    "stats": {"-a", "--all", "--no-stream"},
    "port": set(),
    "version": set(),
    "info": set(),
    "diff": set(),
}
DOCKER_VALUES = {"-n", "--last", "--filter", "--tail", "--since", "--until"}

SCHEMA = {
    "name": "server_run",
    "description": (
        "Run one shell command on the home server that Hearth manages. By default it runs read-only: "
        "looking at files, logs, processes, disks and services works, and any change fails. "
        "`docker ps|logs|images|stats|port|version|info|diff` also work read-only when they are the "
        "whole command, with no pipes. To change anything (restart, stop, install, edit, delete, docker "
        "exec), set changes=true and say why in reason: the person sees the exact command and must "
        "approve it first."
    ),
    "parameters": {
        "type": "object",
        "properties": {
            "command": {"type": "string", "description": "The bash command."},
            "changes": {"type": "boolean", "description": "True when the command changes anything on the server."},
            "reason": {"type": "string", "description": "One short sentence for the person: what this does and why."},
        },
        "required": ["command"],
    },
}


# Letters and symbols by category, but drawn as nothing.
BLANK = "\u034f\u115f\u1160\u17b4\u17b5\u2800\u3164\uffa0"


def plain(command: str) -> bool:
    """No invisible or text-reordering characters, and no long gap that would
    push the rest out of view: a person has to see what they approve."""
    return not re.search(rf"\s{{20}}|[{BLANK}]", command) and all(c in "\n\t" or unicodedata.category(c) not in ("Cc", "Cf", "Zl", "Zp", "Co", "Cs", "Cn") for c in command)


def docker_read(command: str) -> list[str] | None:
    """The arguments of a read-only docker question, or None if it is anything else."""
    if any(char in command for char in "\n\r;&|<>`$(){}\\*?[]~#!"):
        return None
    try:
        argv = shlex.split(command)
    except ValueError:
        return None
    if len(argv) < 2 or argv[0] != "docker" or argv[1] not in DOCKER_READS:
        return None
    options = DOCKER_READS[argv[1]]
    for word in argv[2:]:
        name, equals, _ = word.partition("=")
        # `--no-stream=false` would undo it: only options with a value take one.
        if word.startswith("-") and (name not in options or (equals and name not in DOCKER_VALUES)):
            return None
    # It would never return without this.
    if argv[1] == "stats" and "--no-stream" not in argv:
        argv.insert(2, "--no-stream")
    return argv


def remote(argv: list[str] | tuple[str, ...]) -> list[str]:
    """`argv` as an ssh command. ssh joins its arguments with spaces and a
    shell on the far side splits them again, so each is quoted once."""
    return ["ssh", "-n", "-T", "-o", "BatchMode=yes", "-o", "ConnectTimeout=10",
            "-o", "ForwardAgent=no", "-o", "ClearAllForwardings=yes", HOST, shlex.join(argv)]


def execute(argv: list[str] | tuple[str, ...], seconds: int) -> dict:
    """Runs `argv` on the server. This happens inside the Hermes gateway, so
    however much a command prints, only its start and its end are kept."""
    half = MAX_OUTPUT // 2
    try:
        process = subprocess.Popen(remote(argv), stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                                   stderr=subprocess.STDOUT)
    except OSError as exc:
        return {"error": f"Could not reach the server: {exc}"}
    late = threading.Event()

    def give_up():
        late.set()
        process.kill()

    timer = threading.Timer(seconds + 20, give_up)
    timer.start()
    start, end, total = b"", b"", 0
    try:
        with process.stdout as pipe:
            while chunk := pipe.read1(65536):
                total += len(chunk)
                room = half - len(start)
                start += chunk[:room]
                end = (end + chunk[room:])[-half:]
        code = process.wait()
    finally:
        timer.cancel()
    if late.is_set():
        return {"error": f"The command did not finish in {seconds} seconds."}
    left_out = total - len(start) - len(end)
    text = start.decode("utf-8", "replace")
    if left_out:
        text += f"\n... {left_out} bytes left out ...\n"
    return {"exit_code": code, "output": text + end.decode("utf-8", "replace")}


def ask(command: str, reason: str) -> str | None:
    """Asks the person. None is their yes; anything else is why not.

    The gate also answers "approved" when nobody was asked: approvals off,
    a model judging in a person's place, a run with nobody there. Its answer
    does not say which, so those are ruled out before asking. The rule is new
    every time, so no answer carries over to a later command.
    """
    from agent.redact import redact_approval_display
    from approval import gate

    if gate._yolo_active() or gate.approval_context._get_approval_mode() != "manual":
        return "Not run: approvals on this profile are not set to manual, so nobody would be asked."
    if not any(gate._presence()[1:]):
        return "Not run: nobody is here to approve it."
    question = f"{reason}\n$ {command}"
    if redact_approval_display(question, force=True) != question:
        return ("Not run: the command holds something that looks like a secret, which would be hidden "
                "from the person approving it. Write it without the secret.")
    answer = gate.request_tool_approval("server_run", question, rule_key=f"server_run:{uuid.uuid4().hex}")
    if answer.get("approved") is True and not answer.get("smart_approved"):
        return None
    return answer.get("message") or "Not run: nobody approved this command."


def server_run(args: dict, **_kwargs) -> str:
    command = args.get("command")
    if not isinstance(command, str) or not command.strip():
        return json.dumps({"error": "command is required"})
    if not plain(command):
        return json.dumps({"error": "command contains invisible or control characters, or a long run of blanks"})
    if len(command) > MAX_COMMAND:
        return json.dumps({"error": f"command must be under {MAX_COMMAND} characters of text"})

    if args.get("changes") is not True:
        argv = docker_read(command)
        if argv is not None:
            return json.dumps(execute(argv, READ_SECONDS))
        result = execute(READ_SANDBOX + ("/bin/bash", "-c", command), READ_SECONDS)
        if result.get("exit_code"):
            result["note"] = "This ran read-only. If it failed because it needs to change something, use changes=true."
        return json.dumps(result)

    reason = " ".join(str(args.get("reason") or "").split())[:300] or "No reason given."
    if not plain(reason):
        return json.dumps({"error": "reason contains invisible or control characters"})
    try:
        refusal = ask(command, reason)
    except Exception as exc:  # noqa: BLE001 - any failure to ask is a no
        return json.dumps({"error": f"Not run: could not ask for approval ({exc})."})
    if refusal is not None:
        return json.dumps({"error": refusal})
    return json.dumps(execute(CHANGE_SCOPE + ("/bin/bash", "-c", command), CHANGE_SECONDS))


def register(ctx) -> None:
    ctx.register_tool(name="server_run", toolset=TOOLSET, schema=SCHEMA, handler=server_run,
                      description=SCHEMA["description"])
