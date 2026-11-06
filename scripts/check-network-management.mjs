import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import vm from 'node:vm';

const code = readFileSync(new URL('../frontend/network-management.js', import.meta.url), 'utf8');
const mount = { path: '/run/user/1000/gvfs/smb-share:server=NAS,share=Photos,user=david', type: 'smb', host: 'NAS', port: 445, user: 'david', share: 'Photos', canUnmount: true };
const saved = { ...mount, mountPath: '/old/path', host: 'nas.', share: 'photos' };
let response = { ok: 1, mounts: [mount] };
let unmountCalls = 0;
let releaseUnmount;
let disconnected;
const context = vm.createContext({
  window: {
    api: {
      netStatus: async () => response,
      netUnmount: async options => {
        unmountCalls++;
        assert.equal(options.path, mount.path);
        assert.equal(options.type, 'smb');
        return new Promise(resolve => { releaseUnmount = resolve; });
      },
    },
  },
});
vm.runInContext(code, context);
const network = context.window.NetworkManagement;
network.configure({ onDisconnected(path) { disconnected = path; } });
assert.equal(network.statusFor(saved).state, 'unknown');
await network.refresh();
assert.equal(network.statusFor(saved).state, 'connected');
assert.equal(network.statusFor(saved).path, mount.path);
for (const patch of [{ user: 'other' }, { host: 'other' }, { port: 1445 }, { share: 'other' }, { type: 'sshfs' }]) {
  assert.equal(network.statusFor({ ...saved, ...patch }).state, 'disconnected');
}

// Out-of-order refreshes cannot replace a newer mounted snapshot.
let releaseOld;
context.window.api.netStatus = () => new Promise(resolve => { releaseOld = resolve; });
const oldRefresh = network.refresh();
context.window.api.netStatus = async () => ({ ok: 1, mounts: [] });
await network.refresh();
releaseOld({ ok: 1, mounts: [mount] });
await oldRefresh;
assert.equal(network.statusFor(saved).state, 'disconnected');

// An unreadable snapshot means unknown, never an inferred disconnect or reconnect.
context.window.api.netStatus = async () => response;
await network.refresh();
response = { ok: 0, code: 'statusunavailable' };
await network.refresh();
assert.equal(network.statusFor(saved).state, 'unknown');
assert.equal((await network.unmount(saved)).ok, 0);
assert.equal(unmountCalls, 0);

response = { ok: 1, mounts: [mount] };
await network.refresh();
const operation = network.unmount(saved);
assert.equal(network.statusFor(saved).state, 'disconnecting');
assert.equal((await network.unmount(saved)).code, 'busy');
assert.equal(unmountCalls, 1);
releaseUnmount({ ok: 0, code: 'busy', error: 'Recurso en uso.' });
assert.equal((await operation).code, 'busy');
assert.equal(network.statusFor(saved).state, 'connected');
assert.equal(disconnected, undefined);

const success = network.unmount(saved);
response = { ok: 1, mounts: [] };
releaseUnmount({ ok: 1, unmounted: true });
assert.equal((await success).ok, 1);
assert.equal(disconnected, mount.path);
assert.equal(network.statusFor(saved).state, 'disconnected');

const external = { path: '/mnt/system', type: 'smb', host: '', canUnmount: false };
response = { ok: 1, mounts: [external] };
await network.refresh();
assert.equal(network.statusFor({ mountPath: external.path }).state, 'connected');
assert.equal((await network.unmount({ mountPath: external.path })).code, 'unsupported');
assert.equal(unmountCalls, 2);
console.log('Estado de red: identidades, generaciones y desconexión segura verificados.');
