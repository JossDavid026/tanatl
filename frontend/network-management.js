/* Live network state comes from local mount tables, never an authentication probe. */
(function () {
  'use strict';

  let mounts = [];
  let snapshotReady = false;
  let snapshotFresh = false;
  let generation = 0;
  let callbacks = {};
  const disconnecting = new Set();

  const protocol = location => String(location?.type || 'smb');
  const host = location => String(location?.host || '').trim().replace(/^\[|\]$/g, '').replace(/\.$/, '').toLowerCase();
  const port = location => Number(location?.port || (protocol(location) === 'sshfs' ? 22 : 445));
  const user = location => String(location?.user || '');
  const share = location => {
    const value = String(location?.share || (protocol(location) === 'sshfs' ? '.' : ''));
    return protocol(location) === 'smb' ? value.toLowerCase() : value;
  };

  function sameIdentity(left, right) {
    return protocol(left) === protocol(right) && host(left) !== ''
      && host(left) === host(right) && port(left) === port(right)
      && user(left) === user(right) && share(left) === share(right);
  }

  function findMount(location) {
    const savedPath = String(location?.mountPath || location?.path || '');
    return mounts.find(mount => {
      const exactPath = savedPath && mount.path === savedPath;
      // System mounts can lack endpoint metadata. An exact saved root is their
      // only identity; they remain visible without gaining unmount permission.
      if (exactPath && (!host(location) || !host(mount))) return true;
      return sameIdentity(location, mount);
    });
  }

  function statusFor(location) {
    const mount = findMount(location);
    const path = mount?.path || String(location?.mountPath || location?.path || '');
    if (path && disconnecting.has(path)) {
      return { state: 'disconnecting', label: 'Desconectando…', path, canUnmount: false, mount };
    }
    if (!snapshotReady || !snapshotFresh) {
      return { state: 'unknown', label: 'Estado sin comprobar', path, canUnmount: false };
    }
    if (!mount) return { state: 'disconnected', label: 'Desconectado', path: '', canUnmount: false };
    return { state: 'connected', label: 'Conectado', path, canUnmount: mount.canUnmount === true, mount };
  }

  function render() {
    if (typeof callbacks.render === 'function') callbacks.render();
  }

  async function refresh() {
    const current = ++generation;
    let result;
    try {
      result = await window.api.netStatus();
    } catch (_) {
      result = { ok: 0, code: 'statusunavailable', error: 'No se pudo actualizar el estado de red.' };
    }
    if (current !== generation) return result;
    snapshotReady = true;
    snapshotFresh = result?.ok === 1 && Array.isArray(result.mounts);
    if (snapshotFresh) {
      mounts = result.mounts.filter(mount => mount && typeof mount.path === 'string' && mount.path.startsWith('/'));
    }
    render();
    return result;
  }

  async function unmount(location) {
    const status = statusFor(location);
    if (status.state === 'disconnecting') {
      return { ok: 0, code: 'busy', error: 'La desconexión de este recurso ya está en curso.' };
    }
    if (status.state !== 'connected') {
      return { ok: 0, code: 'notmounted', error: 'Actualiza el estado de red antes de desconectar este recurso.' };
    }
    if (!status.canUnmount) {
      return { ok: 0, code: 'unsupported', error: 'Este montaje se administra con la herramienta del sistema que lo conectó.' };
    }
    const path = status.path;
    disconnecting.add(path);
    ++generation;
    render();
    let result;
    try {
      result = await window.api.netUnmount({ path, type: status.mount.type });
    } catch (_) {
      result = { ok: 0, code: 'unmount', error: 'No se pudo desconectar el recurso. Actualiza el estado y vuelve a intentar.' };
    } finally {
      disconnecting.delete(path);
    }
    if (result?.ok === 1) {
      mounts = mounts.filter(mount => mount.path !== path);
      if (typeof callbacks.onDisconnected === 'function') callbacks.onDisconnected(path, location);
    }
    await refresh();
    return result;
  }

  window.NetworkManagement = Object.freeze({
    configure(options) { callbacks = options || {}; },
    refresh,
    statusFor,
    unmount,
  });
})();
