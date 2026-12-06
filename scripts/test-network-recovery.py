#!/usr/bin/env python3
"""Exercise Tanatl against disposable SSHFS and WebDAV servers on isolated loopback."""
from contextlib import contextmanager
import os
from pathlib import Path
import secrets
import shutil
import socket
import subprocess
import sys
import tempfile
import time

REPO = Path(__file__).resolve().parents[1]
MANIFEST = REPO / "crates/explorer-core/Cargo.toml"


def run_test(name, env):
    result = subprocess.run(
        ["cargo", "test", "--lib", "--locked", "--offline", "--manifest-path", MANIFEST,
         name, "--", "--ignored", "--exact"],
        cwd=REPO, env=env, timeout=240, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
    )
    print(result.stdout, end="", flush=True)
    result.check_returncode()
    if f"test {name} ... ok" not in result.stdout:
        raise RuntimeError(f"Cargo no confirmó la ejecución de {name}")


@contextmanager
def server(protocol, directory, port, options, env):
    address = ("127.0.0.1", port)
    command = ["rclone", "serve", protocol, directory, "--config", "/dev/null",
               "--addr", f"{address[0]}:{port}", *options]
    with subprocess.Popen(command, env=env, stdin=subprocess.DEVNULL,
                          stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL) as proc:
        try:
            for _ in range(100):
                if proc.poll() is not None:
                    raise RuntimeError(f"El servidor temporal {protocol} salió con {proc.returncode}")
                try:
                    with socket.create_connection(address, timeout=0.2):
                        break
                except OSError:
                    time.sleep(0.1)
            else:
                raise TimeoutError(f"El servidor temporal {protocol} no respondió")
            yield
        finally:
            if proc.poll() is None:
                proc.terminate()
                try:
                    proc.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    proc.kill()


def sshfs(root, env):
    directory = root / "sftp"
    directory.mkdir()
    (directory / "fixture.txt").write_text("Tanatl\n")
    (directory / "folder with spaces").mkdir()
    keys = Path(env["TMPDIR"])
    for name in ("host_ed25519", "alternate_ed25519", "client_ed25519"):
        subprocess.run(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-f", keys / name],
                       check=True, env=env)
    alternate = keys / "alternate_hosts"
    public_fields = (keys / "alternate_ed25519.pub").read_text().split()[:2]
    alternate.write_text("[127.0.0.1]:18433 " + " ".join(public_fields) + "\n")
    password = secrets.token_urlsafe(24)
    options = ["--user", "fixture", "--authorized-keys", keys / "client_ed25519.pub",
               "--key", keys / "host_ed25519"]
    with server("sftp", directory, 18433, options, dict(env, RCLONE_PASS=password)):
        run_test("sshfs::integration_tests::isolated_sshfs_trust_auth_enumeration_and_roundtrip",
                 dict(env, FLUENT_SSHFS_TEST_HOST="127.0.0.1", FLUENT_SSHFS_TEST_PORT="18433",
                      FLUENT_SSHFS_TEST_USER="fixture", FLUENT_SSHFS_TEST_PASS=password,
                      FLUENT_SSHFS_TEST_CLIENT_KEY=str(keys / "client_ed25519"),
                      FLUENT_SSHFS_TEST_CHANGED_HOSTS=str(alternate)))


def webdav(root, env):
    directory = root / "webdav"
    directory.mkdir()
    config = root / "test-rclone.conf"
    config.write_text("[NextcloudFixture]\ntype = webdav\nurl = http://127.0.0.1:18434/\n"
                      "vendor = other\n\n[DriveFixture]\ntype = drive\n")
    with server("webdav", directory, 18434, [], env):
        run_test("cloud::tests::bisync_with_disposable_webdav_account",
                 dict(env, FLUENT_CLOUD_FIXTURE_CONFIG=str(config)))


def fixture_mounts(root):
    # The fixture prefix contains no whitespace. Mounts created below it can.
    fields = [line.split() for line in Path("/proc/self/mountinfo").read_text().splitlines()]
    return [entry[4].replace(r"\040", " ") for entry in fields
            if entry[4].startswith(str(root) + "/")]


def main():
    namespaces = tuple(os.readlink(f"/proc/self/ns/{kind}") for kind in ("net", "mnt"))
    if len(sys.argv) == 1:
        subprocess.run(["unshare", "--user", "--map-root-user", "--net", "--mount",
                        "--propagation", "private", sys.executable, __file__, *namespaces],
                       check=True)
        return
    if len(sys.argv) != 3 or any(current == parent for current, parent in zip(namespaces, sys.argv[1:])):
        raise RuntimeError("Se necesitan espacios privados de red y montaje")
    if {name for _, name in socket.if_nameindex()} != {"lo"}:
        raise RuntimeError("El espacio de red debe contener únicamente loopback")
    subprocess.run(["ip", "link", "set", "lo", "up"], check=True)
    root = Path(tempfile.mkdtemp(prefix="tanatl-network-recovery-", dir="/tmp"))
    try:
        env = {k: v for k, v in os.environ.items()
               if not k.startswith(("RCLONE_", "FLUENT_SSHFS_TEST_", "FLUENT_CLOUD_FIXTURE_"))
               and k != "SSH_AUTH_SOCK"}
        for name in ("XDG_CONFIG_HOME", "XDG_CACHE_HOME", "XDG_RUNTIME_DIR", "TMPDIR"):
            (root / name).mkdir(mode=0o700)
            env[name] = str(root / name)
        sshfs(root, env)
        webdav(root, env)
    finally:
        for path in fixture_mounts(root):
            subprocess.run(["fusermount3", "-u", "-z", "--", path], check=False, timeout=5)
        if fixture_mounts(root):
            raise RuntimeError(f"El montaje temporal sigue activo en {root}")
        shutil.rmtree(root)


if __name__ == "__main__":
    main()
