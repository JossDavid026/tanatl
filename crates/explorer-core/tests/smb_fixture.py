#!/usr/bin/env python3
"""Temporary loopback Samba fixture; requires Samba and unprivileged user namespaces.

Run with installed Samba, or --samba-root DIR containing extracted, matching
samba and smbclient packages. No system configuration or service is installed.
The fixture's synthetic password is FluentFixtureOnly-2026; never use a real one.
With this running, execute the ignored Rust test with FLUENT_SMB_FIXTURE_PORT.
"""
import argparse
import json
import os
from pathlib import Path
import signal
import shutil
import subprocess
import sys
import tempfile


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--samba-root", type=Path)
    parser.add_argument("--port", type=int, default=1445)
    parser.add_argument("--inside-namespace", action="store_true", help=argparse.SUPPRESS)
    options = parser.parse_args()
    if not 1024 <= options.port <= 65535:
        parser.error("Choose an unprivileged TCP port (1024–65535)")
    if not options.inside_namespace:
        if os.getuid() == 0:
            parser.error("Start as a regular user; this fixture creates its own user namespace")
        command = ["unshare", "--user", "--map-auto", "--map-root-user", "--setgroups", "allow", "--mount",
                   sys.executable, str(Path(__file__).resolve()), "--inside-namespace", "--port", str(options.port)]
        if options.samba_root:
            command.extend(["--samba-root", str(options.samba_root.resolve())])
        runner = subprocess.Popen(command)
        def stop_runner(*_):
            runner.send_signal(signal.SIGTERM)
        signal.signal(signal.SIGTERM, stop_runner)
        try:
            return runner.wait()
        except KeyboardInterrupt:
            stop_runner()
            return runner.wait()

    environment = os.environ.copy()
    if options.samba_root:
        package_root = options.samba_root.resolve()
        module_path = package_root / "usr/lib/samba"
        # This bind belongs only to our private mount namespace.
        subprocess.run(["mount", "--bind", str(module_path), "/usr/lib/samba"], check=True)
        environment["LD_LIBRARY_PATH"] = f"{module_path}:{package_root / 'usr/lib'}"
        binaries = package_root / "usr/bin"
        smbd, smbpasswd = binaries / "smbd", binaries / "smbpasswd"
    else:
        smbd, smbpasswd = shutil.which("smbd"), shutil.which("smbpasswd")
        if not smbd or not smbpasswd:
            parser.error("Samba is unavailable; supply --samba-root with extracted packages")

    with tempfile.TemporaryDirectory(prefix="fluent-smb-fixture-") as temporary:
        base = Path(temporary)
        for directory in ["state", "private", "cache", "lock", "run", "share"]:
            (base / directory).mkdir(mode=0o700)
        (base / "share/fixture.txt").write_text("Only synthetic Fluent Explorer network QA.\n")
        config = base / "smb.conf"
        config.write_text(f"""[global]
server role = standalone server
security = user
workgroup = WORKGROUP
interfaces = 127.0.0.1
bind interfaces only = yes
smb ports = {options.port}
disable netbios = yes
server min protocol = SMB2
server max protocol = SMB3
log file = {base}/samba.log
log level = 0
state directory = {base}/state
private dir = {base}/private
cache directory = {base}/cache
lock directory = {base}/lock
pid directory = {base}/run
ncalrpc dir = {base}/run/ncalrpc
passdb backend = smbpasswd:{base}/private/passdb
load printers = no
printing = bsd
printcap name = /dev/null
map to guest = Never
[FluentFixture]
path = {base}/share
read only = no
browseable = yes
valid users = root
force user = root
""")
        subprocess.run([str(smbpasswd), "-L", "-s", "-a", "root", "-c", str(config)],
                       input="FluentFixtureOnly-2026\nFluentFixtureOnly-2026\n", text=True,
                       env=environment, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, check=True)
        process = subprocess.Popen([str(smbd), "-F", "--no-process-group", "-l", str(base), "-s", str(config)],
                                   env=environment, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                                   start_new_session=True)
        def stop(*_):
            raise KeyboardInterrupt
        signal.signal(signal.SIGTERM, stop)
        signal.signal(signal.SIGINT, stop)
        try:
            print(json.dumps({"host": "127.0.0.1", "port": options.port, "share": "FluentFixture",
                              "user": "root", "domain": "WORKGROUP", "fixtureRoot": str(base / "share")}), flush=True)
            return process.wait(timeout=1800)
        except KeyboardInterrupt:
            return 0
        finally:
            try:
                os.killpg(process.pid, signal.SIGTERM)
            except ProcessLookupError:
                pass
            try:
                process.wait(timeout=3)
            except subprocess.TimeoutExpired:
                os.killpg(process.pid, signal.SIGKILL)
                process.wait()
            # Samba's RPC helper daemonizes into its own process group. It is
            # still confined to our private mount namespace and temporary config.
            namespace = os.readlink("/proc/self/ns/mnt")
            for entry in Path("/proc").iterdir():
                if not entry.name.isdecimal() or int(entry.name) == os.getpid():
                    continue
                try:
                    if os.readlink(entry / "ns/mnt") != namespace:
                        continue
                    arguments = (entry / "cmdline").read_bytes().split(b"\0")
                    exact_config = os.fsencode(config)
                    if not any(argument == exact_config or argument == b"--configfile=" + exact_config for argument in arguments):
                        continue
                    os.kill(int(entry.name), signal.SIGTERM)
                except (FileNotFoundError, PermissionError, ProcessLookupError):
                    pass


if __name__ == "__main__":
    raise SystemExit(main())
