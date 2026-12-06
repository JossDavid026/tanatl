#!/usr/bin/env python3
"""Exercise the real Tauri/WebKit window using temporary files and an opt-in debug harness."""
import json
import os
import shlex
import shutil
from pathlib import Path
import struct
import subprocess
import tempfile
import threading
import time
import zipfile
import zlib
from contextlib import contextmanager

REPO = Path(__file__).resolve().parents[1]

@contextmanager
def smoke_directory():
    # SSHFS mounts intentionally survive Explorer. Detach our synthetic mounts
    # before removing the temporary tree, never walk into a remote filesystem.
    folder = tempfile.mkdtemp(prefix='fluent-smoke-')
    try:
        yield folder
    finally:
        def mounted_paths():
            found = []
            for line in Path('/proc/self/mountinfo').read_text().splitlines():
                left, right = line.split(' - ', 1)
                path = left.split()[4].replace('\\040', ' ').replace('\\011', '\t').replace('\\012', '\n').replace('\\134', '\\')
                if path.startswith(folder + '/'):
                    found.append((path, right.split()))
            return found
        for path, fields in mounted_paths():
            if fields[0] == 'fuse.sshfs' and fields[1].startswith('fluent-sshfs-'):
                subprocess.run(['fusermount3', '-u', '-z', '--', path], timeout=5, check=False)
        if mounted_paths():
            raise RuntimeError('Fixture mounts could not be detached; temporary tree retained at ' + folder)
        shutil.rmtree(folder)

def png(width=48, height=32):
    def chunk(kind, data):
        return struct.pack('!I', len(data)) + kind + data + struct.pack('!I', zlib.crc32(kind + data))
    pixels = b''.join(b'\0' + bytes((166, 27, 36, 255)) * width for _ in range(height))
    return b'\x89PNG\r\n\x1a\n' + chunk(b'IHDR', struct.pack('!2I5B', width, height, 8, 6, 0, 0, 0)) + chunk(b'IDAT', zlib.compress(pixels)) + chunk(b'IEND', b'')

def pdf():
    objects = [
        b'<< /Type /Catalog /Pages 2 0 R >>',
        b'<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>',
        b'<< /Type /Page /Parent 2 0 R /MediaBox [0 0 72 144] >>',
        b'<< /Type /Page /Parent 2 0 R /MediaBox [0 0 144 72] >>',
    ]
    content = bytearray(b'%PDF-1.4\n')
    offsets = []
    for index, obj in enumerate(objects, 1):
        offsets.append(len(content))
        content.extend(f'{index} 0 obj\n'.encode() + obj + b'\nendobj\n')
    xref = len(content)
    content.extend(b'xref\n0 5\n0000000000 65535 f \n')
    for offset in offsets:
        content.extend(f'{offset:010} 00000 n \n'.encode())
    content.extend(f'trailer\n<< /Size 5 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n'.encode())
    return content

def run_window_samples(binary, env, log, config, memory):
    """Collect rollups only when an opted-in test window signals it is ready."""
    import psutil
    from process_memory import sample_tree, mib
    (config / 'measure-windows.json').write_text('true')
    request = config / 'window-sample.json'
    acknowledgment = config / 'window-sampled.json'
    with subprocess.Popen([str(binary)], env=env, stdout=log, stderr=subprocess.STDOUT) as proc:
        try:
            app = psutil.Process(proc.pid)
            deadline = time.monotonic() + 90
            while proc.poll() is None:
                if time.monotonic() >= deadline:
                    raise subprocess.TimeoutExpired(str(binary), 90)
                if request.exists():
                    phase = json.loads(request.read_text())
                    if phase in ('before', 'open', 'closed', 'closed5s') and phase not in memory:
                        totals, _, _ = sample_tree(app)
                        memory[phase] = {key: mib(value) for key, value in totals.items()}
                        pending = acknowledgment.with_suffix('.tmp')
                        pending.write_text(json.dumps(phase))
                        pending.replace(acknowledgment)
                time.sleep(0.05)
            return proc
        finally:
            if proc.poll() is None:
                proc.kill()
                proc.wait()


def main():
    binary = Path(os.environ.get('FLUENT_BINARY', REPO / 'src-tauri/target/debug/tanatl'))
    if not binary.is_file():
        raise SystemExit('Run npm run build:debug first')
    artifacts = REPO / '.artifacts'
    artifacts.mkdir(exist_ok=True)
    with smoke_directory() as folder:
        root = Path(folder)
        files = root / 'files'
        files.mkdir()
        large = files / 'grande'
        large.mkdir()
        # Sparse input keeps a real cancellable hash alive while a second window opens.
        with (root / 'task-hash.bin').open('wb') as pending_hash:
            pending_hash.truncate(4 * 1024**3)
        timing = files / 'medicion'
        timing.mkdir()
        (timing / 'salida').mkdir()
        (timing / 'miniatura.png').write_bytes(png(257, 192))
        (timing / 'copia.bin').write_bytes(bytes(range(256)) * 32768)
        count = int(os.environ.get('TANATL_SMOKE_ENTRIES', '12000'))
        if not 1000 <= count <= 100000:
            raise ValueError('TANATL_SMOKE_ENTRIES debe estar entre 1 000 y 100 000')
        (root / 'config').mkdir(exist_ok=True)
        (root / 'config/smoke-list-size.json').write_text(str(count))
        for index in range(count):
            (large / f'elemento-{index:05}.item').touch()
        for side in ("origen", "destino"):
            folder = files / "comparar" / side
            folder.mkdir(parents=True)
            (folder / "común.dat").write_bytes(b"igual")
            (folder / "variante.dat").write_text(side)
        (files / "comparar/origen/extra.dat").write_bytes(b"igual")
        (files / 'nested').mkdir()
        (files / 'Escritorio').mkdir()
        (files / 'Escritorio/desktop-fixture.txt').write_text('Localized desktop fixture')
        (files / 'hello.txt').write_text('hello world\n')
        (files / 'preview.txt').write_text('<img data-preview-evil src=x> Texto literal')
        (files / 'preview.pdf').write_bytes(pdf())
        (files / 'collision-source').mkdir()
        (files / 'collision-source/hello.txt').write_text('Replacement fixture\n')
        (files / 'nested/needle.txt').write_text('recursive match')
        for relative in ('advanced-search/Report1.txt', 'advanced-search/omit/Report2.txt',
                         'advanced-other/.Report3.txt', 'advanced-other/Report4.jpg'):
            result = files / relative
            result.parent.mkdir(parents=True, exist_ok=True)
            result.write_text('Fixture avanzado')
        (files / 'sample.png').write_bytes(png())
        productivity = files / 'productividad'
        productivity.mkdir()
        git_fixture = files / 'repositorio de prueba'
        git_fixture.mkdir()
        if shutil.which('git'):
            for args in [['init', '-q'], ['config','core.hooksPath','/dev/null'], ['config','user.name','Tanatl QA'], ['config','user.email','qa@example.invalid'], ['config','commit.gpgSign','false']]:
                subprocess.run(['git','-C',str(git_fixture),*args],check=True)
            (git_fixture / 'informe.txt').write_text('Primera línea\n')
            subprocess.run(['git','-C',str(git_fixture),'add','informe.txt'],check=True)
            subprocess.run(['git','-C',str(git_fixture),'commit','-qm','Informe inicial'],check=True)
            (git_fixture / 'informe.txt').write_text('Segunda línea\n')
        (productivity / 'imagen origen.png').write_bytes(png(160, 80))
        (productivity / 'imagen destino.png').write_bytes(png(100, 50))
        (productivity / 'documento.pdf').write_bytes(pdf())
        shutil.copyfile(REPO / 'crates/explorer-core/tests/fixtures/tabla.xlsx', productivity / 'tabla.xlsx')
        with zipfile.ZipFile(productivity / 'informe.odt','w') as doc:
            doc.writestr('mimetype','application/vnd.oasis.opendocument.text')
            doc.writestr('META-INF/manifest.xml','<manifest:manifest xmlns:manifest="urn:oasis:names:tc:opendocument:xmlns:manifest:1.0"><manifest:file-entry manifest:full-path="/" manifest:media-type="application/vnd.oasis.opendocument.text"/><manifest:file-entry manifest:full-path="content.xml" manifest:media-type="text/xml"/></manifest:manifest>')
            doc.writestr('content.xml','<office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"><office:body><office:text><text:p>Tanatl</text:p></office:text></office:body></office:document-content>')
        (productivity / 'imagen origen.jpg').write_text('nombre ocupado')
        (productivity / 'texto origen.txt').write_text('inicio\nquitar\nancla\n<img data-unsafe-visual src=x>\nfinal\n')
        (productivity / 'texto destino.txt').write_text('inicio\nancla\n<img data-unsafe-visual src=y>\nfinal\nañadir\n')
        (files / 'unsupported.svg').write_text('<svg xmlns="http://www.w3.org/2000/svg"/>')
        (files / 'vector.svg').write_text('<?xml version="1.0" standalone="no"?>\n<!DOCTYPE svg PUBLIC "-//W3C//DTD SVG 1.1//EN" "http://www.w3.org/Graphics/SVG/1.1/DTD/svg11.dtd">\n<svg xmlns="http://www.w3.org/2000/svg" width="48" height="32"><rect width="48" height="32" fill="#a61b24"/></svg>')
        (files / 'corrupt.png').write_bytes(b'not an image')
        if shutil.which('magick'):
            subprocess.run(['magick','-size','48x32','-delay','10','xc:#a61b24','-size','48x32','-delay','10','xc:#d9ae54','-loop','0',str(files/'animation.gif')],check=True,timeout=10)
        if shutil.which('ffmpeg'):
            subprocess.run(['ffmpeg','-v','error','-f','lavfi','-i','testsrc2=s=96x64:r=12','-t','3','-threads','1','-c:v','libx264','-movflags','+faststart',str(files/'video.mp4')],check=True,timeout=15)
            subprocess.run(['ffmpeg','-v','error','-f','lavfi','-i','testsrc2=s=320x240:r=10:d=1','-threads','1','-c:v','libx264',str(files/'video gpu.mp4')],check=True,timeout=15)
        (files / 'evil&\"\'><img data-evil src=x onerror=\"window.__injected=1\">.txt').write_text('literal name')
        album = files / 'álbum.zip'
        with zipfile.ZipFile(album, 'w', zipfile.ZIP_DEFLATED) as archive:
            archive.writestr('Primera/foto.png', png())
            archive.writestr('Segunda/foto.png', png(72, 36))
            archive.writestr('notas.txt', 'Prueba')
        watched = files / 'vigilar'
        watched.mkdir()
        for index in range(90):
            (watched / f'foto-{index:02}.txt').write_text('Fixture')
        replaceable = files / 'reponer'
        replaceable.mkdir()
        (replaceable / 'anterior.txt').touch()
        stopped = threading.Event()
        def external_writer():
            while not stopped.wait(0.05):
                if (files / '.iniciar-cambio').is_dir():
                    (watched / 'apareció.txt').write_text('Cambio externo')
                    break
            while not stopped.wait(0.05):
                if (files / '.reemplazar-carpeta').is_dir():
                    replaceable.rename(files / 'retirada')
                    replaceable.mkdir()
                    (replaceable / 'nuevo.txt').touch()
                    return
        writer = threading.Thread(target=external_writer, daemon=True)
        report = root / 'report.json'
        network_fixture = {}
        if os.environ.get('FLUENT_SMB_FIXTURE_PORT'):
            network_fixture['port'] = int(os.environ['FLUENT_SMB_FIXTURE_PORT'])
        if os.environ.get('FLUENT_DISCOVERY_EXPECT_HOST'):
            network_fixture['discoveryHost'] = os.environ['FLUENT_DISCOVERY_EXPECT_HOST']
        if os.environ.get('FLUENT_SSH_FIXTURE_PORT'):
            network_fixture['sshPort'] = int(os.environ['FLUENT_SSH_FIXTURE_PORT'])
            network_fixture['sshFingerprint'] = os.environ['FLUENT_SSH_FIXTURE_FINGERPRINT']
        if os.environ.get('FLUENT_SMB_SECOND_SHARE'):
            network_fixture['secondShare'] = os.environ['FLUENT_SMB_SECOND_SHARE']
        if os.environ.get('FLUENT_TEST_ISOLATED_WALLET') == '1':
            network_fixture['wallet'] = True
            network_fixture['testKeys'] = True
        if network_fixture.get('testKeys') and os.environ.get('FLUENT_TEST_FRESH_SSH_ACCOUNT') == '1':
            network_fixture['freshSshAccount'] = True
        if network_fixture:
            (root / 'config').mkdir(exist_ok=True)
            (root / 'config/smoke-network.json').write_text(json.dumps(network_fixture))
        env = os.environ.copy()
        env.update(FLUENT_SMOKE_ROOT=str(root), FLUENT_SMOKE_REPORT=str(report))
        env.update(XDG_CONFIG_HOME=str(root/'xdg-config'), XDG_CACHE_HOME=str(root/'xdg-cache'), XDG_DATA_HOME=str(root/'xdg-data'))
        applications = root / 'xdg-data/applications'
        applications.mkdir(parents=True)
        writer_script = root / 'open-fixture'
        writer_script.write_text('#!/bin/sh\nprintf "%s" "$1" > ' + shlex.quote(str(files / '.mime-opened')) + '\n')
        writer_script.chmod(0o700)
        (applications / 'tanatl-test-open.desktop').write_text(
            '[Desktop Entry]\nType=Application\nName=Tanatl MIME test\n'
            f'Exec="{writer_script}" %f\n')
        (files / 'mime-elegido.json').write_text('{"default": true}\n')
        (files / 'nested/Terminal con espacios').mkdir()
        commands = root / 'bin'
        commands.mkdir()
        terminal = commands / 'fixture-shell'
        terminal.write_text('#!/bin/sh\n[ -t 0 ] && [ -t 1 ] || exit 1\n'
                            'pwd >> ' + shlex.quote(str(files / '.terminal-opened')) + '\n'
                            'while IFS= read -r line; do :; done\n')
        terminal.chmod(0o700)
        external = commands / 'kitty'
        external.write_text('#!/bin/sh\ntouch ' + shlex.quote(str(files / '.external-terminal')) + '\n')
        external.chmod(0o700)
        env['SHELL'] = str(terminal)
        env['PATH'] = str(commands) + os.pathsep + env.get('PATH', '')
        # The cloud tab must never inherit an operator's real Drive/WebDAV profiles.
        configured_fixture = os.environ.get('FLUENT_CLOUD_FIXTURE_CONFIG')
        cloud_config = root / 'rclone.conf'
        cloud_config.write_text('[DriveFixture]\ntype = drive\n[NextcloudFixture]\ntype = webdav\nvendor = nextcloud\nurl = http://127.0.0.1:1/\n')
        env['RCLONE_CONFIG'] = configured_fixture or str(cloud_config)
        if shutil.which('rclone'):
            (root / 'config').mkdir(exist_ok=True)
            cloud_fixture = {'available': True}
            if configured_fixture:
                remote = root.name
                local = root / 'cloud-local'
                local.mkdir()
                (local / 'desde-pc.txt').write_text('contenido local')
                seed = root / 'desde-nube.txt'
                seed.write_text('contenido remoto')
                subprocess.run(['rclone', 'copyto', str(seed), 'NextcloudFixture:' + remote + '/desde-nube.txt'], env=env, timeout=30, check=True)
                cloud_fixture.update(local=str(local), remote=remote)
            (root / 'config/smoke-cloud.json').write_text(json.dumps(cloud_fixture))
        # WebKit's display connection is real; all files/configuration remain temporary.
        window_memory = {}
        with (artifacts / 'smoke-runtime.log').open('w') as log:
            writer.start()
            try:
                if os.environ.get('TANATL_SMOKE_MEMORY') == '1':
                    (root / 'config').mkdir(exist_ok=True)
                    process = run_window_samples(binary, env, log, root / 'config', window_memory)
                else:
                    process = subprocess.run([str(binary)], env=env, stdout=log, stderr=subprocess.STDOUT, timeout=90)
            except subprocess.TimeoutExpired:
                raise SystemExit('Native smoke test timed out; see .artifacts/smoke-runtime.log')
            finally:
                stopped.set()
                writer.join()
        if not report.exists():
            raise SystemExit('No native report; see .artifacts/smoke-runtime.log')
        data = json.loads(report.read_text())
        if window_memory:
            data["explorerWindowsMiB"] = window_memory
        if data.get('ok'):
            if (files / 'vigilar/foto.png').read_bytes() != png(72, 36):
                data.update(ok=False, error='The extracted ZIP member differs from the selected original')
            else:
                data['results'].append('ZIP extraction preserves the selected original bytes')
        if data.get('ok') and data.get('expectClose'):
            saved = json.loads((root / 'config/session.json').read_text())
            if saved != data['expectedSession'] or process.returncode != 0:
                data.update(ok=False, error='Titlebar close did not preserve the final session or exit normally')
            else:
                data['results'].extend([
                    'Explorer close button exits the native app normally',
                    'Closing flushes the final session after an older snapshot',
                ])
        if data.get('ok') and network_fixture.get('sshPort'):
            locations = json.loads((root / 'config/networks.json').read_text())['locations']
            mounted = next(location for location in locations if location.get('type') == 'sshfs')
            probe = subprocess.run(['cat', '--', str(Path(mounted['mountPath']) / 'nested.txt')], capture_output=True, timeout=5)
            if probe.returncode or probe.stdout != b'Synthetic SFTP folder.\n':
                data.update(ok=False, error='SSHFS mount stopped working after Explorer closed')
            else:
                data['results'].append('SSHFS remains readable after Explorer closes normally')
        if data.get('ok') and network_fixture.get('wallet') and network_fixture.get('secondShare'):
            paths = [Path(p) for p in json.loads((root / 'config/smoke-login-files.json').read_text())]
            desktop = root / 'autostart/com.dvguzman.tanatl-network.desktop'
            assert '--mount-network-at-login' in desktop.read_text()
            assert len(paths) == 2 and all(not p.exists() for p in paths)
            pinned = json.loads((root / 'config/smoke-pin-result.json').read_text())
            subprocess.run([str(binary), '--mount-network-at-login'], env=env, timeout=35, check=True)
            assert all(p.is_file() for p in paths), [(p.name, p.exists(), list(p.parent.parent.glob('smb-share*'))) for p in paths]
            data['results'].append('A fresh Tanatl process restores both SMB mounts from the unlocked test keyring with Explorer closed')
            assert all(Path(p).read_bytes() == (files / 'hello.txt').read_bytes() for p in pinned['files'])
            data['results'].append('Both remote drop targets contain the original bytes')
            (root / 'config/smoke-reopen-pin.json').write_text(json.dumps({'name':pinned['name'],'mount':str(paths[1].parent)}))
            followup = root / 'pin-report.json'
            restored_process = subprocess.run([str(binary)], env={**env, 'FLUENT_SMOKE_REPORT':str(followup)}, timeout=45)
            reopened = json.loads(followup.read_text())
            assert reopened['ok'] and restored_process.returncode == 0, reopened
            data['results'].extend(reopened['results'])

        (artifacts / 'smoke.json').write_text(json.dumps(data, indent=2, ensure_ascii=False) + '\n')
        print(json.dumps(data, indent=2, ensure_ascii=False))
        raise SystemExit(0 if data.get('ok') and process.returncode == 0 else 1)

if __name__ == '__main__':
    main()
