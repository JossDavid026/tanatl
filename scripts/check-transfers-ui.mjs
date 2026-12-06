import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import vm from 'node:vm';

const code = readFileSync(new URL('../frontend/transfers.js', import.meta.url), 'utf8');
const settle = async () => { for (let i = 0; i < 4; i++) await new Promise(resolve => setImmediate(resolve)); };

function fixture() {
  const document = { activeElement: null, hidden: false };
  class Element {
    constructor(tag) {
      this.tagName = tag.toUpperCase(); this.children = []; this.attributes = {};
      this.dataset = {}; this.handlers = {}; this.disabled = false; this.hidden = false;
      this.scrollTop = 0; this._text = ''; this.className = '';
      this.classList = { toggle: (name, enabled) => {
        const names = new Set(this.className.split(/\s+/).filter(Boolean));
        if (enabled) names.add(name); else names.delete(name);
        this.className = [...names].join(' ');
      } };
    }
    set textContent(value) { this._text = String(value); this.children = []; }
    get textContent() { return this._text + this.children.map(child => child.textContent).join(''); }
    set innerHTML(_) { throw new Error('Transfer content must never be parsed as HTML'); }
    append(...children) { for (const child of children) { child.parent = this; this.children.push(child); } }
    replaceChildren(...children) { for (const child of this.children) child.parent = null; this.children = []; this._text = ''; this.append(...children); }
    setAttribute(name, value) { this.attributes[name] = String(value); }
    addEventListener(name, callback) { this.handlers[name] = callback; }
    contains(node) { return node === this || this.children.some(child => child.contains(node)); }
    focus() { document.activeElement = this; }
    querySelectorAll(selector) {
      const descendants = this.children.flatMap(child => [child, ...child.querySelectorAll('*')]);
      if (selector === '*') return descendants;
      if (selector === '[data-transfer-key]') return descendants.filter(child => child.dataset.transferKey);
      if (selector.startsWith('.')) return descendants.filter(child => child.className.split(/\s+/).includes(selector.slice(1)));
      return descendants.filter(child => child.tagName === selector.toUpperCase());
    }
    querySelector(selector) { return this.querySelectorAll(selector)[0] || null; }
    async click() { if (!this.disabled) await this.handlers.click?.({ target: this }); }
  }
  document.createElement = tag => new Element(tag);
  document.createTextNode = text => { const node = new Element('#text'); node.textContent = text; return node; };
  document.body = new Element('body');
  document.getElementById = id => document.body.querySelectorAll('*').find(node => node.id === id);
  const toggle = new Element('button'); toggle.id = 'transfer-toggle'; document.body.append(toggle);
  const calls = [], errors = [], timers = new Map(); let timerId = 0, jobs = [], tasks = [], accept = true;
  const record = (method, args) => { calls.push({ method, args }); return { ok: 1 }; };
  const api = {
    taskList: async () => { record('taskList', []); return { ok: 1, jobs: structuredClone(jobs), tasks: structuredClone(tasks) }; },
    taskCancel: async (...args) => record('taskCancel', args),
    transferResolve: async (...args) => record('transferResolve', args),
    transferCancel: async (...args) => record('transferCancel', args),
    transferRetry: async (...args) => record('transferRetry', args),
    transferStart: async (...args) => record('transferStart', args),
  };
  const context = vm.createContext({
    document, api, showAppError: error => errors.push(error), uiConfirm: async () => accept,
    setTimeout(callback, delay) { const id = ++timerId; timers.set(id, { callback, delay }); return id; },
    clearTimeout(id) { timers.delete(id); },
  });
  context.window = context;
  vm.runInContext(code, context);
  return {
    ui: context.Transfers, document, api, calls, errors, timers, set tasks(value){ tasks=value; },
    set jobs(value) { jobs = value; }, set accept(value) { accept = value; },
    find: key => document.body.querySelectorAll('[data-transfer-key]').find(node => node.dataset.transferKey === key),
    panel: () => document.getElementById('transfer-panel'),
    runTimer(delay) { const entry = [...timers].find(([, timer]) => timer.delay === delay); assert(entry, `Expected ${delay}ms timer`); timers.delete(entry[0]); entry[1].callback(); },
  };
}

const base = { id: 'job-1', action: 'copy', state: 'running', sources: ['/fixture/source.txt'], destination: '/fixture/destination', bytesDone: 50, bytesTotal: 100, filesDone: 0, filesTotal: 1, speedBytesPerSecond: 25, etaSeconds: 2, canCancel: true, results: [] };

// Names, remote errors and metadata warnings must stay literal text.
const view = fixture(), hostile = '<img src=x onerror=bad()> & "archivo"';
view.jobs = [{ ...base, sources: [`/fixture/${hostile}`], destination: `/dest/${hostile}`, error: hostile, results: [{ source: '/one', target: '/two', action: 'copy', metadataWarnings: [hostile] }] }];
await view.ui.refresh(); view.ui.show();
assert(view.panel().textContent.includes(hostile));
assert.equal(view.panel().querySelectorAll('img').length, 0);
assert(view.panel().querySelector('.transfer-count').textContent.startsWith('50%'));
assert.equal(view.panel().querySelector('progress').value, 50);
assert.equal(view.timers.size, 1, 'Only active work should schedule polling');
view.jobs = [{ ...base, bytesDone: 100, canCancel: false, phase: 'publishing' }];
await view.ui.refresh();
assert(view.panel().querySelector('.transfer-count').textContent.startsWith('99%'), 'Uncommitted work must never claim completion');
assert.equal(view.find('cancel-job-1').disabled, true);
assert(view.panel().textContent.includes('Confirmando archivos'));
await view.find('cancel-job-1').click();
assert.equal(view.calls.filter(call => call.method === 'transferCancel').length, 0);
view.jobs = [{ ...base, state: 'completed', bytesDone: 100, filesDone: 1 }];
await view.ui.refresh();
assert(view.panel().querySelector('.transfer-count').textContent.startsWith('100%'));
assert.equal(view.timers.size, 0, 'Completed history must not keep an idle poll alive');
view.jobs = []; await view.ui.refresh();
assert.equal(view.timers.size, 0);
assert(view.panel().textContent.includes('Las copias y movimientos'));
view.ui.hide(); assert.equal(view.panel().hidden, true);
assert.equal(view.document.activeElement.id, 'transfer-toggle');

// One panel observes both engines but only offers operations each supports.
const mixed=fixture();
mixed.jobs=[base];mixed.tasks=[{id:1,kind:'search',state:'running',path:hostile,elapsedSeconds:2,scanned:7,matches:1,canCancel:true}];
await mixed.ui.refresh();mixed.ui.show();
assert(mixed.panel().textContent.includes('7 revisados'));
assert(mixed.panel().textContent.includes(hostile));
assert.equal(mixed.panel().querySelectorAll('img').length,0);
await mixed.find('task-cancel-1').click();
assert.equal(mixed.calls.find(c=>c.method==='taskCancel').args[0],1);
mixed.tasks=[{state:'cancelled',id:1,kind:'search',elapsedSeconds:3,canCancel:false}];mixed.jobs=[];
await mixed.ui.refresh();assert.equal(mixed.timers.size,0);
assert(!mixed.find('task-cancel-1'));

// Conflict controls carry the backend token and current apply-all choice.
const conflict = fixture();
conflict.jobs = [{ ...base, state: 'conflict', conflict: { id: 'conflict-token', source: { path: `/source/${hostile}`, size: 100, kind: 'directory' }, target: { path: `/target/${hostile}`, size: 80, kind: 'directory' } } }];
await conflict.ui.refresh(); conflict.ui.show();
assert(conflict.panel().textContent.includes('Reemplazar sustituye toda la carpeta'));
const apply = conflict.find('all-job-1'); apply.checked = true; apply.handlers.change();
await conflict.find('replace-job-1').click();
const resolved = conflict.calls.find(call => call.method === 'transferResolve');
assert.equal(resolved.args[0], 'job-1');
assert.deepEqual(JSON.parse(JSON.stringify(resolved.args[1])), { conflictId: 'conflict-token', choice: 'replace', applyToAll: true });
assert.equal(conflict.find('all-job-1').checked, true, 'Refresh must preserve the apply-all selection');
conflict.find('all-job-1').checked = false;
await conflict.find('skip-job-1').click();
assert.equal(conflict.calls.filter(call => call.method === 'transferResolve').at(-1).args[1].choice, 'skip');
assert.equal(conflict.calls.filter(call => call.method === 'transferResolve').at(-1).args[1].applyToAll, false);

// Partial successes are delivered once across progress/retry refreshes.
const results = fixture(), delivered = [];
const completeItem = { source: '/fixture/source.txt', target: '/fixture/destination/source.txt', action: 'copy' };
results.ui.configure({ onResult: async (item, job) => delivered.push({ item, job: job.id }) });
results.jobs = [{ ...base, state: 'failed', error: 'Prueba de fallo', results: [completeItem] }];
await results.ui.refresh(); results.ui.show(); await results.ui.refresh();
assert.equal(delivered.length, 1);
await results.find('retry-job-1').click();
assert.equal(results.calls.filter(call => call.method === 'transferRetry').length, 1);
assert.equal(results.calls.find(call => call.method === 'transferRetry').args[0], 'job-1');
assert.equal(delivered.length, 1, 'Retry must not reconcile previously completed items again');
results.jobs = [{ ...base, state: 'completed', results: [completeItem, { ...completeItem, source: '/fixture/second.txt', target: '/fixture/destination/second.txt' }] }];
await results.ui.refresh(); await results.ui.refresh();
assert.equal(delivered.length, 2);
assert.equal(results.timers.size, 0);

// Declining close must leave every job untouched and prevent session saving.
const decline = fixture(); decline.jobs = [base]; decline.accept = false;
let declinedSave = false;
const declined = await decline.ui.beforeClose();
if (declined) declinedSave = true;
assert.equal(declined, false);
assert.equal(declinedSave, false);
assert.equal(decline.calls.filter(call => call.method === 'transferCancel').length, 0);

// Accepted close cancels cancellable jobs, waits for a commit boundary, then
// permits the caller to save the final session. It must never cancel a commit.
const close = fixture();
close.jobs = [base, { ...base, id: 'committing', canCancel: false, phase: 'publishing' }];
close.api.transferSave = async id => { close.calls.push({ method: 'transferSave', args: [id] }); return { ok: 1 }; };
let saved = false;
const closing = close.ui.beforeClose().then(accepted => { if (accepted) saved = true; return accepted; });
await settle();
assert.equal(saved, false, 'Session saving must wait for transfer cleanup');
assert.deepEqual(close.calls.filter(call => call.method === 'transferSave').map(call => call.args[0]), ['job-1']);
await assert.rejects(close.ui.start(['/new'], '/destination'), /cierre de transferencias/);
close.jobs = [{ ...base, state: 'cancelled' }, { ...base, id: 'committing', state: 'completed', canCancel: false }];
close.runTimer(200); await settle();
assert.equal(await closing, true);
assert.equal(saved, true);
assert.equal(close.timers.size, 0, 'A finished close must stop polling');

console.log('Transferencias UI: texto literal, conflictos, progreso, cancelación, reintento, reconciliación única, sondeo y cierre coordinado verificados.');
