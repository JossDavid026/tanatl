#!/usr/bin/env python3
"""Isolated loopback SSH/SFTP fixture: no real accounts, home folders or services.

Requires Linux user/mount namespaces, OpenSSH, openssl and ordinary subordinate
UID/GID mappings. Run as a regular user:

    python3 crates/explorer-core/tests/ssh_fixture.py --port 2226

The JSON ready record supplies paths for a synthetic private key, pinned hosts,
an empty hosts file and a deliberately changed host key. The synthetic account
is fluentfixture / FluentFixtureOnly-2026, with home /share. Its SFTP chroot
contains only generated files; /share has fixture.txt and "folder with spaces".
Always use StrictHostKeyChecking=yes with the supplied knownHosts file. The
clientKey supports public-key auth; password auth uses a temporary shadow file
inside a minimal chroot, with PAM disabled. Neither modifies host account data.

Ctrl+C/SIGTERM stops the daemon and its sessions, then removes the entire temp
runtime. Unmount any SSHFS clients before stopping this fixture. No service is
installed and no listening socket is opened outside 127.0.0.1.
"""

import argparse
import json
import os
from pathlib import Path
import re
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import time


PASSWORD = "FluentFixtureOnly-2026"
USERNAME = "fluentfixture"


def copy_runtime_binary(source, runtime):
    """Copy a binary and its resolved dynamic dependencies into the temp root."""
    source = Path(source)
    if not source.is_file():
        raise RuntimeError(f"Required OpenSSH runtime binary is unavailable: {source}")
    files = {source}
    output = subprocess.run(["ldd", str(source)], capture_output=True, text=True, check=True)
    if "not found" in output.stdout:
        raise RuntimeError(f"Missing runtime dependency for {source}")
    files.update(Path(value) for value in re.findall(r"(/[\w./+_-]+)", output.stdout))
    for file in files:
        destination = runtime / file.relative_to("/")
        destination.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(file, destination)


def keypair(path):
    subprocess.run(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-f", str(path)],
                   check=True, stdin=subprocess.DEVNULL)


def prepare(base, port):
    runtime = base / "runtime"
    runtime.mkdir(mode=0o755)
    for directory in ["etc/ssh", "var/empty", "usr/share/empty.sshd", "run/sshd", "dev", "sftp/share/folder with spaces"]:
        (runtime / directory).mkdir(parents=True, exist_ok=True)
    sshd = Path(shutil.which("sshd") or "/usr/sbin/sshd")
    copy_runtime_binary(sshd, runtime)
    # OpenSSH 9.8+ splits session/authentication into separate executables.
    for directory in [Path("/usr/lib/ssh"), Path("/usr/libexec/openssh"), Path("/usr/lib/openssh")]:
        for name in ["sshd-session", "sshd-auth"]:
            if (directory / name).is_file():
                copy_runtime_binary(directory / name, runtime)
    copy_runtime_binary(Path("/bin/sh"), runtime)
    for device in ["null", "zero", "random", "urandom"]:
        target = runtime / "dev" / device
        target.touch()
        subprocess.run(["mount", "--bind", f"/dev/{device}", str(target)], check=True)
    host_key = runtime / "etc/ssh/host_ed25519"
    client_key, changed_key = base / "client_ed25519", base / "changed_ed25519"
    for key in [host_key, client_key, changed_key]:
        keypair(key)
    (runtime / "etc/ssh/authorized_keys").write_text(client_key.with_suffix(".pub").read_text())
    hashed = subprocess.run(["openssl", "passwd", "-6", "-stdin"], input=PASSWORD + "\n",
                            capture_output=True, text=True, check=True).stdout.strip()
    (runtime / "etc/passwd").write_text(
        f"root:x:0:0:Fixture root:/root:/bin/sh\n"
        f"sshd:x:74:74:Privilege separation:/var/empty:/bin/sh\n"
        f"nobody:x:65534:65534:Privilege separation:/var/empty:/bin/sh\n"
        f"{USERNAME}:x:1000:1000:Synthetic fixture:/share:/bin/sh\n")
    (runtime / "etc/group").write_text(f"root:x:0:\nsshd:x:74:\nnobody:x:65534:\n{USERNAME}:x:1000:\n")
    (runtime / "etc/shadow").write_text(f"root:!:20000:0:99999:7:::\nsshd:!:20000:0:99999:7:::\n{USERNAME}:{hashed}:20000:0:99999:7:::\n")
    (runtime / "etc/shadow").chmod(0o600)
    (runtime / "etc/nsswitch.conf").write_text("passwd: files\ngroup: files\nshadow: files\n")
    share = runtime / "sftp/share"
    (share / "fixture.txt").write_text("Only synthetic Fluent Explorer SSHFS QA.\n")
    (share / "folder with spaces/nested.txt").write_text("Synthetic SFTP folder.\n")
    for directory, _, files in os.walk(share):
        for name in [Path(directory), *(Path(directory) / name for name in files)]:
            os.chown(name, 1000, 1000)
    config = runtime / "etc/ssh/sshd_config"
    config.write_text(f"""ListenAddress 127.0.0.1
Port {port}
HostKey /etc/ssh/host_ed25519
PidFile /run/sshd/sshd.pid
AuthorizedKeysFile /etc/ssh/authorized_keys
PasswordAuthentication yes
PubkeyAuthentication yes
KbdInteractiveAuthentication no
UsePAM no
PermitRootLogin no
AllowUsers {USERNAME}
StrictModes yes
UseDNS no
DisableForwarding yes
PermitTTY no
PermitUserRC no
ChrootDirectory /sftp
ForceCommand internal-sftp -d /share
Subsystem sftp internal-sftp
LogLevel VERBOSE
""")
    known, unknown, changed = base / "known_hosts", base / "unknown_hosts", base / "changed_known_hosts"
    def host_entry(key):
        fields = key.with_suffix(".pub").read_text().split()
        return f"[127.0.0.1]:{port} {fields[0]} {fields[1]}\n"
    known.write_text(host_entry(host_key))
    changed.write_text(host_entry(changed_key))
    unknown.touch()
    fingerprint = subprocess.run(["ssh-keygen", "-l", "-f", str(host_key.with_suffix(".pub"))],
                                 capture_output=True, text=True, check=True).stdout.split()[1]
    return runtime, sshd, {
        "host": "127.0.0.1", "port": port, "user": USERNAME, "remotePath": "/share",
        "clientKey": str(client_key), "knownHosts": str(known), "unknownHosts": str(unknown),
        "changedHosts": str(changed), "fingerprint": fingerprint,
        "fixtureRoot": str(share), "fixtureBase": str(base),
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--port", type=int, default=2226)
    parser.add_argument("--inside-namespace", action="store_true", help=argparse.SUPPRESS)
    options = parser.parse_args()
    if not 1024 <= options.port <= 65535:
        parser.error("Choose an unprivileged TCP port (1024–65535)")
    if not options.inside_namespace:
        if os.getuid() == 0:
            parser.error("Start as a regular user; this fixture creates its own root user namespace")
        command = ["unshare", "--user", "--map-auto", "--map-root-user", "--setgroups", "allow", "--mount",
                   sys.executable, str(Path(__file__).resolve()), "--inside-namespace", "--port", str(options.port)]
        runner = subprocess.Popen(command)
        def stop_runner(*_):
            runner.send_signal(signal.SIGTERM)
        signal.signal(signal.SIGTERM, stop_runner)
        signal.signal(signal.SIGINT, stop_runner)
        return runner.wait()

    def stop(*_):
        raise KeyboardInterrupt
    signal.signal(signal.SIGTERM, stop)
    signal.signal(signal.SIGINT, stop)
    os.umask(0o022)
    with tempfile.TemporaryDirectory(prefix="fluent-ssh-fixture-") as temporary:
        base = Path(temporary)
        process = None
        try:
            runtime, sshd, ready = prepare(base, options.port)
            command = ["chroot", str(runtime), str(sshd), "-D", "-e", "-f", "/etc/ssh/sshd_config"]
            with (base / "sshd.log").open("w") as log:
                process = subprocess.Popen(command, stdout=log, stderr=log, start_new_session=True)
                for _ in range(100):
                    if process.poll() is not None:
                        raise RuntimeError((base / "sshd.log").read_text())
                    try:
                        with socket.create_connection(("127.0.0.1", options.port), timeout=0.1):
                            break
                    except OSError:
                        time.sleep(0.05)
                else:
                    raise RuntimeError("Isolated sshd did not open its loopback port")
                print(json.dumps(ready), flush=True)
                process.wait(timeout=1800)
        except KeyboardInterrupt:
            return 0
        finally:
            if process is not None:
                try:
                    os.killpg(process.pid, signal.SIGTERM)
                except ProcessLookupError:
                    pass
                try:
                    process.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    os.killpg(process.pid, signal.SIGKILL)
                    process.wait()
            # A private session can outlive the listener; kill only our mount namespace.
            namespace = os.readlink("/proc/self/ns/mnt")
            for entry in Path("/proc").iterdir():
                if not entry.name.isdecimal() or int(entry.name) == os.getpid():
                    continue
                try:
                    if os.readlink(entry / "ns/mnt") == namespace:
                        os.kill(int(entry.name), signal.SIGTERM)
                except (FileNotFoundError, PermissionError, ProcessLookupError):
                    pass
            for device in ["null", "zero", "random", "urandom"]:
                subprocess.run(["umount", str(base / "runtime/dev" / device)],
                               stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)


if __name__ == "__main__":
    sys.exit(main())
