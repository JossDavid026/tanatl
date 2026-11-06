#!/usr/bin/env python3
"""Exercise the real Tauri/WebKit window using temporary files and an opt-in debug harness."""
import json
import os
from pathlib import Path
import struct
import subprocess
import tempfile
import zlib

REPO = Path(__file__).resolve().parents[1]

def png(width=48, height=32):
    def chunk(kind, data):
        return struct.pack('!I', len(data)) + kind + data + struct.pack('!I', zlib.crc32(kind + data))
    pixels = b''.join(b'\0' + bytes((166, 27, 36, 255)) * width for _ in range(height))
    return b'\x89PNG\r\n\x1a\n' + chunk(b'IHDR', struct.pack('!2I5B', width, height, 8, 6, 0, 0, 0)) + chunk(b'IDAT', zlib.compress(pixels)) + chunk(b'IEND', b'')

def main():
    binary = Path(os.environ.get('FLUENT_BINARY', REPO / 'src-tauri/target/debug/fluent-explorer-tauri'))
    if not binary.is_file():
        raise SystemExit('Run npm run build:debug first')
    artifacts = REPO / '.artifacts'
    artifacts.mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory(prefix='fluent-smoke-') as folder:
        root = Path(folder)
        files = root / 'files'
        files.mkdir()
        (files / 'nested').mkdir()
        (files / 'hello.txt').write_text('hello world\n')
        (files / 'nested/needle.txt').write_text('recursive match')
        (files / 'sample.png').write_bytes(png())
        (files / 'unsupported.svg').write_text('<svg xmlns="http://www.w3.org/2000/svg"/>')
        (files / 'evil&\"\'><img data-evil src=x onerror=\"window.__injected=1\">.txt').write_text('literal name')
        report = root / 'report.json'
        env = os.environ.copy()
        env.update(FLUENT_SMOKE_ROOT=str(root), FLUENT_SMOKE_REPORT=str(report))
        env.update(XDG_CONFIG_HOME=str(root/'xdg-config'), XDG_CACHE_HOME=str(root/'xdg-cache'), XDG_DATA_HOME=str(root/'xdg-data'))
        # WebKit's display connection is real; all files/configuration remain temporary.
        with (artifacts / 'smoke-runtime.log').open('w') as log:
            try:
                process = subprocess.run([str(binary)], env=env, stdout=log, stderr=subprocess.STDOUT, timeout=90)
            except subprocess.TimeoutExpired:
                raise SystemExit('Native smoke test timed out; see .artifacts/smoke-runtime.log')
        if not report.exists():
            raise SystemExit('No native report; see .artifacts/smoke-runtime.log')
        data = json.loads(report.read_text())
        (artifacts / 'smoke.json').write_text(json.dumps(data, indent=2, ensure_ascii=False) + '\n')
        print(json.dumps(data, indent=2, ensure_ascii=False))
        raise SystemExit(0 if data.get('ok') and process.returncode == 0 else 1)

if __name__ == '__main__':
    main()
