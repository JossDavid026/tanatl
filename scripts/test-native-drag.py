#!/usr/bin/env python3
"""Drag from the real Tauri window to a separate GTK app on an isolated Xvfb display.

Requires Xvfb, libXtst and python-gobject. Uses only temporary fixture files.
"""
import ctypes
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import time
from urllib.parse import unquote, urlparse

REPO = Path(__file__).resolve().parents[1]


def receiver(root):
    import gi
    gi.require_version('Gtk', '3.0')
    from gi.repository import Gtk, Gdk
    window = Gtk.Window(title='Fluent Drag Receiver')
    window.set_default_size(380, 650)
    window.move(1200, 0)
    window.add(Gtk.Label(label='Drop test files here'))
    window.drag_dest_set(Gtk.DestDefaults.ALL, [Gtk.TargetEntry.new('text/uri-list', 0, 0)], Gdk.DragAction.COPY)

    def received(_widget, context, _x, _y, selection, _info, timestamp):
        try:
            uris = selection.get_uris() or []
            copied = []
            for uri in uris:
                source = Path(unquote(urlparse(uri).path))
                if source.parent != root / 'files':
                    raise RuntimeError('Unexpected file outside the fixture')
                destination = root / 'received' / source.name
                shutil.copyfile(source, destination)
                copied.append(source.name)
            (root / 'received.json').write_text(json.dumps({'ok': bool(copied), 'files': copied, 'uris': uris}))
            Gtk.drag_finish(context, bool(copied), False, timestamp)
        except Exception as error:
            (root / 'received.json').write_text(json.dumps({'ok': False, 'error': str(error)}))
            Gtk.drag_finish(context, False, False, timestamp)

    window.connect('drag-data-received', received)
    window.connect('destroy', Gtk.main_quit)
    window.show_all()
    (root / 'receiver-ready').touch()
    Gtk.main()


def wait_for(path, process, timeout=30):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if path.exists():
            return
        if process.poll() is not None:
            raise RuntimeError(f'Process exited with {process.returncode} before {path.name}')
        time.sleep(.1)
    raise RuntimeError(f'Timeout waiting for {path.name}')


def main():
    artifacts = REPO / '.artifacts'
    artifacts.mkdir(exist_ok=True)
    binary = Path(os.environ.get('FLUENT_BINARY', REPO / 'src-tauri/target/debug/fluent-explorer-tauri'))
    processes = []
    with tempfile.TemporaryDirectory(prefix='fluent-drag-') as temporary, (artifacts / 'drag-runtime.log').open('w') as log:
        root = Path(temporary)
        (root / 'files').mkdir()
        (root / 'received').mkdir()
        original = root / 'files/drag # ñ.txt'
        original.write_text('Drag fixture: the original must remain.\n')
        second = root / 'files/second.txt'
        second.write_text('Second selection fixture.\n')
        read_fd, write_fd = os.pipe()
        xserver = subprocess.Popen(['Xvfb', '-displayfd', str(write_fd), '-screen', '0', '1600x900x24', '-nolisten', 'tcp'], pass_fds=[write_fd], stdout=log, stderr=log)
        processes.append(xserver)
        os.close(write_fd)
        with os.fdopen(read_fd, 'r') as display_pipe:
            display_number = display_pipe.readline().strip()
        if not display_number.isdigit():
            xserver.terminate()
            xserver.wait(timeout=5)
            raise RuntimeError('Xvfb did not report a display number')
        display = ':' + display_number
        env = dict(os.environ, DISPLAY=display, GDK_BACKEND='x11', WEBKIT_DISABLE_COMPOSITING_MODE='1')
        env.pop('WAYLAND_DISPLAY', None)
        env.update(FLUENT_SMOKE_ROOT=str(root), FLUENT_SMOKE_REPORT=str(root / 'report.json'), FLUENT_PREVIEW='1', FLUENT_DRAG_QA='1', XDG_CONFIG_HOME=str(root/'xdg-config'), XDG_CACHE_HOME=str(root/'xdg-cache'), XDG_DATA_HOME=str(root/'xdg-data'))
        try:
            target = subprocess.Popen([sys.executable, __file__, '--receiver', str(root)], env=env, stdout=log, stderr=log)
            processes.append(target)
            wait_for(root / 'receiver-ready', target)
            app = subprocess.Popen([str(binary)], env=env, stdout=log, stderr=log)
            processes.append(app)
            wait_for(root / 'report.json', app)
            report = json.loads((root / 'report.json').read_text())
            if not report.get('ok'):
                raise RuntimeError(report)
            xlib = ctypes.CDLL('libX11.so.6')
            xtest = ctypes.CDLL('libXtst.so.6')
            xlib.XOpenDisplay.argtypes = [ctypes.c_char_p]
            xlib.XOpenDisplay.restype = ctypes.c_void_p
            connection = xlib.XOpenDisplay(display.encode())
            if not connection:
                raise RuntimeError('Could not connect to isolated display')
            xlib.XDefaultRootWindow.argtypes = [ctypes.c_void_p]
            xlib.XDefaultRootWindow.restype = ctypes.c_ulong
            xlib.XQueryTree.argtypes = [ctypes.c_void_p, ctypes.c_ulong, ctypes.POINTER(ctypes.c_ulong), ctypes.POINTER(ctypes.c_ulong), ctypes.POINTER(ctypes.POINTER(ctypes.c_ulong)), ctypes.POINTER(ctypes.c_uint)]
            xlib.XFetchName.argtypes = [ctypes.c_void_p, ctypes.c_ulong, ctypes.POINTER(ctypes.c_char_p)]
            xlib.XFree.argtypes = [ctypes.c_void_p]
            xlib.XMoveResizeWindow.argtypes = [ctypes.c_void_p, ctypes.c_ulong, ctypes.c_int, ctypes.c_int, ctypes.c_uint, ctypes.c_uint]
            xlib.XFlush.argtypes = [ctypes.c_void_p]
            xtest.XTestFakeMotionEvent.argtypes = [ctypes.c_void_p, ctypes.c_int, ctypes.c_int, ctypes.c_int, ctypes.c_ulong]
            xtest.XTestFakeButtonEvent.argtypes = [ctypes.c_void_p, ctypes.c_uint, ctypes.c_int, ctypes.c_ulong]
            root_window = xlib.XDefaultRootWindow(connection)
            root_out, parent = ctypes.c_ulong(), ctypes.c_ulong()
            children, count = ctypes.POINTER(ctypes.c_ulong)(), ctypes.c_uint()
            xlib.XQueryTree(connection, root_window, ctypes.byref(root_out), ctypes.byref(parent), ctypes.byref(children), ctypes.byref(count))
            names = []
            for index in range(count.value):
                name = ctypes.c_char_p()
                if xlib.XFetchName(connection, children[index], ctypes.byref(name)):
                    title = name.value.decode(errors='replace')
                    names.append(title)
                    if title == 'Fluent Explorer':
                        xlib.XMoveResizeWindow(connection, children[index], 0, 0, 1180, 680)
                    elif title == 'Fluent Drag Receiver':
                        xlib.XMoveResizeWindow(connection, children[index], 1200, 0, 380, 650)
                    xlib.XFree(name)
            xlib.XFree(children)
            xlib.XFlush(connection)
            time.sleep(.3)

            def move(x, y):
                xtest.XTestFakeMotionEvent(connection, 0, round(x), round(y), 0)
                xlib.XFlush(connection)
                time.sleep(.04)

            x, y = report['x'], report['y']
            move(x, y)
            xtest.XTestFakeButtonEvent(connection, 1, 1, 0)
            xlib.XFlush(connection)
            time.sleep(.3)  # IPC prepares only the fixture selected by this press.
            for position in range(round(x) + 8, 1350, 12):
                move(position, y)
            xtest.XTestFakeButtonEvent(connection, 1, 0, 0)
            xlib.XFlush(connection)
            wait_for(root / 'received.json', app, 8)
            received = json.loads((root / 'received.json').read_text())
            if not received.get('ok') or set(received['files']) != {original.name,second.name}:
                raise RuntimeError(received)
            if original.read_bytes() != (root / 'received' / original.name).read_bytes():
                raise RuntimeError('Drag changed file contents or removed its source')
            if second.read_bytes() != (root / 'received' / second.name).read_bytes():
                raise RuntimeError('Second selected file was not copied intact')
            result = {'ok': True, 'transport': 'GTK/X11 physical XTest events', 'windows': names, 'files': received['files'], 'sourcePreserved': original.exists()}
            (artifacts / 'native-drag.json').write_text(json.dumps(result, indent=2, ensure_ascii=False)+'\n')
            print(json.dumps(result, ensure_ascii=False))
        finally:
            for process in reversed(processes):
                process.terminate()
                try:
                    process.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait()


if __name__ == '__main__':
    if len(sys.argv) == 3 and sys.argv[1] == '--receiver':
        receiver(Path(sys.argv[2]))
    else:
        main()
