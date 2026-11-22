#!/usr/bin/env python3
"""Shares a folder through the real hearth-priv and real Samba, then reads
it back with smbclient, and makes and removes a person's account.

This changes the machine: it writes /etc/samba/hearth.conf, adds the
include line to /etc/samba/smb.conf, creates the accounts `hearthcheck` and
`hearthcheck2` in the hearth-share group, turns on `allow_mount` in
/etc/hearth/helper.conf, and starts smbd if it is not running. It undoes
all of that but the include line, which is harmless.
Where the kernel has cifs, it also connects to the share as a remote one,
through the helper. Run it as root on a test machine, with --yes. Without
root, Samba, smbclient or --yes it skips.

Build the helper first: cargo build -p hearth-priv.
"""
import json, os, shutil, subprocess, sys, tempfile

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
TARGET = os.environ.get("CARGO_TARGET_DIR", os.path.join(ROOT, "target"))
PRIV = os.path.join(TARGET, "debug", "hearth-priv")
USER, PASSWORD = "hearthcheck", "check samba 42"
PERSON = "hearthcheck2"
FOLDER = "/mnt/hearth/hearth-check"
CONF = "/etc/hearth/helper.conf"
failed = False


def check(name, ok, detail=""):
    global failed
    print(f"{'ok  ' if ok else 'FAIL'}  {name}" + ("" if ok else f"  [{detail}]"))
    failed |= not ok


def helper(request):
    """One request to hearth-priv, as hearthd would send it."""
    out = subprocess.run([PRIV], input=json.dumps(request), capture_output=True, text=True, timeout=120)
    return json.loads(out.stdout or "{}")


def smbclient(password, command):
    return subprocess.run(["smbclient", f"//127.0.0.1/{USER}", "-U", f"{USER}%{password}", "-c", command],
                          capture_output=True, text=True, timeout=60)


def remote_share():
    """Connects to the share as a remote one, through the helper's cifs
    mount with the password in its environment, when the kernel has cifs."""
    kernel = open("/proc/filesystems").read()
    if "cifs" not in kernel.split() or not shutil.which("mount.cifs"):
        print("skip  connecting to the share with mount -t cifs: this kernel or machine has no cifs")
        return
    target = "/mnt/hearth/hearth-check-remote"
    reply = helper({"op": "mount", "source": f"//127.0.0.1/{USER}", "target": target, "fstype": "cifs",
                    "username": USER, "password": PASSWORD, "owner": [0, 0]})
    check("the helper connects to a share with its login", reply.get("ok"), reply)
    try:
        check("the remote share's files read back", os.path.exists(os.path.join(target, "hello.txt")))
    finally:
        helper({"op": "umount", "target": target})
        shutil.rmtree(target, ignore_errors=True)


def person_lifecycle():
    """A Hearth person's account, made and removed by the helper."""
    name = PERSON
    reply = helper({"op": "add_person", "username": name})
    check("the helper makes a person's account", reply.get("ok"), reply)
    entry = subprocess.run(["getent", "passwd", name], capture_output=True, text=True).stdout.strip().split(":")
    group = subprocess.run(["getent", "group", "hearth-share"], capture_output=True, text=True).stdout
    status = subprocess.run(["passwd", "-S", name], capture_output=True, text=True).stdout.split()
    check("it is a person's account that cannot log in, in hearth-share", len(entry) == 7 and int(entry[2]) >= 1000
          and entry[4] == "Hearth account" and entry[6] == "/usr/sbin/nologin" and name in group
          and status[1:2] == ["L"], (entry, group, status))
    reply = helper({"op": "smbpasswd", "username": name, "password": PASSWORD})
    check("it takes a Samba password", reply.get("ok"), reply)
    reply = helper({"op": "remove_person", "username": name})
    gone = subprocess.run(["getent", "passwd", name], capture_output=True).returncode != 0
    samba = subprocess.run(["pdbedit", "-L"], capture_output=True, text=True).stdout
    check("removing the person takes the account and the Samba password away", reply.get("ok") and gone
          and f"{name}:" not in samba, (reply, samba))


def main():
    missing = [tool for tool in ("smbd", "smbclient", "testparm", "useradd") if not shutil.which(tool)]
    if os.geteuid() != 0 or missing or not os.path.exists(PRIV) or "--yes" not in sys.argv:
        print("check-samba: skipped. It needs root, Samba, smbclient, a built hearth-priv and --yes, "
              "because it changes this machine's Samba setup" + (f" (missing: {', '.join(missing)})" if missing else "") + ".")
        return
    started = subprocess.run(["pgrep", "-x", "smbd"], capture_output=True).returncode != 0
    helper_conf = open(CONF).read() if os.path.exists(CONF) else None
    os.makedirs(os.path.dirname(CONF), exist_ok=True)
    with open(CONF, "w") as f:
        f.write((helper_conf or "") + "\nallow_mount = true\n")
    os.makedirs(FOLDER, exist_ok=True)
    for path in ("/mnt", "/mnt/hearth", FOLDER):
        os.chmod(path, 0o755)
    with open(os.path.join(FOLDER, "hello.txt"), "w") as f:
        f.write("hello from hearth\n")
    subprocess.run(["groupadd", "-f", "hearth-share"], check=True)
    subprocess.run(["useradd", "-M", "-s", "/usr/sbin/nologin", "-G", "hearth-share", USER], capture_output=True)
    try:
        reply = helper({"op": "smbpasswd", "username": USER, "password": PASSWORD})
        check("the helper sets the Samba password", reply.get("ok"), reply)
        share = {"name": USER, "path": FOLDER, "users": [USER], "read_only": True}
        guest = {"name": "hearthguest", "path": FOLDER, "guest": True, "read_only": True}
        reply = helper({"op": "samba_conf", "shares": [share, guest], "mac": True})
        check("the helper writes the share and the include line", reply.get("ok"), reply)
        conf = subprocess.run(["testparm", "-s"], capture_output=True, text=True).stdout
        check("Samba reads the share, for its people only", f"[{USER}]" in conf and f"valid users = {USER}" in conf
              and "force user" not in conf and "fruit:metadata = stream" in conf, conf[-800:])
        if started:
            subprocess.run(["smbd", "-D"], check=True)
        else:
            check("the helper has Samba reload", helper({"op": "smbcontrol"}).get("ok"))
        with tempfile.TemporaryDirectory() as tmp:
            got = os.path.join(tmp, "hello.txt")
            out = smbclient(PASSWORD, f"get hello.txt {got}")
            check("the file reads back over SMB", os.path.exists(got) and open(got).read() == "hello from hearth\n",
                  out.stderr or out.stdout)
            out = smbclient("not the password", "ls")
            check("a wrong password is refused", out.returncode != 0, out.stdout)
            out = smbclient(PASSWORD, "put /etc/hostname written.txt")
            check("a read-only share takes no files", not os.path.exists(os.path.join(FOLDER, "written.txt")), out.stdout)
            out = subprocess.run(["smbclient", "//127.0.0.1/hearthguest", "-N", "-c", "ls"],
                                 capture_output=True, text=True, timeout=60)
            check("a guest share lists without a password", "hello.txt" in out.stdout, out.stderr or out.stdout)
            out = subprocess.run(["smbclient", f"//127.0.0.1/{USER}", "-N", "-c", "ls"],
                                 capture_output=True, text=True, timeout=60)
            check("a people's share does not let a guest in", "hello.txt" not in out.stdout, out.stdout)
            remote_share()
        person_lifecycle()
    finally:
        helper({"op": "samba_conf", "shares": []})
        if not started:
            helper({"op": "smbcontrol"})
        else:
            subprocess.run(["pkill", "-x", "smbd"])
        subprocess.run(["smbpasswd", "-x", USER], capture_output=True)
        subprocess.run(["userdel", USER], capture_output=True)
        subprocess.run(["smbpasswd", "-x", PERSON], capture_output=True)
        subprocess.run(["userdel", PERSON], capture_output=True)
        shutil.rmtree(FOLDER, ignore_errors=True)
        if helper_conf is None:
            os.remove(CONF)
        else:
            with open(CONF, "w") as f:
                f.write(helper_conf)
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()
