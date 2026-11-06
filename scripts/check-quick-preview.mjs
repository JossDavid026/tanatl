import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import vm from 'node:vm';

const listeners = new Map();
const document = {activeElement: null};
class Element {
  constructor(tag) {
    this.tagName = tag.toUpperCase(); this.children = []; this.attributes = {};
    this.hidden = false; this.disabled = false;
    this.classList = {toggle() {}};
  }
  append(...children) {for (const child of children) {child.parent = this; this.children.push(child);}}
  replaceChildren(...children) {for (const child of this.children) child.parent = null; this.children = []; this.append(...children);}
  setAttribute(key, value) {this.attributes[key] = value;}
  addEventListener(key, action) {(this.handlers ??= {})[key] = action;}
  focus() {document.activeElement = this;}
  showModal() {this.open = true;}
  close() {this.open = false;}
  contains(node) {return node === this || this.children.some(child => child.contains(node));}
  get isConnected() {return document.body.contains(this);}
  querySelectorAll(selector) {
    const descendants = this.children.flatMap(child => [child, ...child.querySelectorAll('*')]);
    if (selector === '*') return descendants;
    if (selector === 'canvas') return descendants.filter(child => child.tagName === 'CANVAS');
    return descendants.filter(child => (child.tagName === 'BUTTON' && !child.disabled) || child.tabIndex === 0);
  }
  querySelector(selector) {return this.querySelectorAll(selector)[0] ?? null;}
  getContext() {return {drawImage() {}};}
}
document.createElement = tag => new Element(tag);
document.body = new Element('body');
document.addEventListener = (name, callback) => listeners.set(name, callback);
const find = id => document.body.querySelectorAll('*').find(element => element.id === id);
const caller = new Element('button'); document.body.append(caller); caller.focus();
const requests = [];
let decodedClosed = 0;
const context = vm.createContext({document, Blob, Uint8Array,
  atob: value => Buffer.from(value, 'base64').toString('binary'),
  api: {quickPreview: (path, options) => new Promise((resolve, reject) => requests.push({path, options, resolve, reject}))},
  createImageBitmap: async () => ({width: 16, height: 8, close() {decodedClosed++;}}),
});
context.window = context;
vm.runInContext(readFileSync(new URL('../frontend/quick-preview.js', import.meta.url), 'utf8'), context);
const preview = context.QuickPreview;
const settle = () => new Promise(resolve => setImmediate(resolve));
const key = (value, shiftKey = false) => {
  const event = {key: value, shiftKey, preventDefault() {this.prevented = true;}, stopPropagation() {this.stopped = true;}};
  listeners.get('keydown')(event); return event;
};

const hostile = '<img src=x onerror=bad()> & "nombre"';
const opened = preview.open({path: '/fixture/archivo.txt', name: hostile});
assert.equal(find('quick-preview-title').textContent, 'Vista previa · ' + hostile);
assert.equal(document.activeElement, find('quick-preview-close'));
requests.shift().resolve({ok: 1, kind: 'text', content: hostile, truncated: false});
await opened;
assert.equal(find('quick-preview-text').textContent, hostile, 'File content must remain literal text');
assert.equal(find('quick-preview-text').children.length, 0);
const openButton = find('quick-preview-open'); openButton.focus();
assert.equal(key('Tab').prevented, true);
assert.equal(document.activeElement, find('quick-preview-close'), 'Tab must wrap inside the dialog');
key('Tab', true);
assert.equal(document.activeElement, openButton, 'Shift+Tab must wrap inside the dialog');
assert.equal(key('Delete').stopped, true, 'File manager shortcuts must not escape the preview');
assert.equal(key(' ').prevented, true);
assert.equal(preview.isOpen(), false);
assert.equal(document.activeElement, caller, 'Closing must restore caller focus');
assert.equal(find('quick-preview-content').children.length, 0, 'Closing must release preview content');

const stale = preview.open('/fixture/stale.txt');
const staleRequest = requests.shift();
preview.close();
preview.open('/fixture/current.txt');
assert.equal(requests.length, 0, 'Closing/reopening must not overlap decoders');
staleRequest.resolve({ok: 1, kind: 'text', content: 'old private content'});
await settle();
assert.equal(find('quick-preview-content').children.length, 0, 'A stale response must never restore old content');
assert.equal(requests[0].path, '/fixture/current.txt');
requests.shift().resolve({ok: 1, kind: 'text', content: 'current'});
await stale;
assert.equal(find('quick-preview-text').textContent, 'current');
preview.close();

const pdf = preview.open('/fixture/document.pdf');
requests.shift().resolve({ok: 1, kind: 'pdf', name: 'document.pdf', mime: 'image/png', imageBase64: 'AA==', page: 1, pages: 2});
await pdf;
assert.equal(find('quick-preview-page').textContent, 'Página 1 de 2');
assert.equal(find('quick-preview-previous').disabled, true);
assert.equal(decodedClosed, 1, 'Rendered bitmaps must release decoded buffers');
key('ArrowRight');
assert.equal(requests[0].options.page, 2);
assert.equal(find('quick-preview-content').children.length, 0, 'A new page must clear old pixels immediately');
key('ArrowRight');
assert.equal(requests.length, 1, 'Repeated paging while busy must not create more processes');
requests.shift().resolve({ok: 1, kind: 'pdf', name: 'document.pdf', mime: 'image/png', imageBase64: 'AA==', page: 2, pages: 2});
await settle();
assert.equal(find('quick-preview-page').textContent, 'Página 2 de 2');
assert.equal(find('quick-preview-next').disabled, true);
assert.equal(decodedClosed, 2);
key('Escape');
assert.equal(preview.isOpen(), false);

const failed = preview.open('/fixture/missing.pdf');
requests.shift().reject(new Error('Archivo no disponible'));
await failed;
assert.match(find('quick-preview-status').textContent, /Archivo no disponible/);
assert.equal(find('quick-preview-status').attributes.role, 'alert');
assert.equal(find('quick-preview-content').children.length, 0);
preview.close();
console.log('Quick preview verified: literal text/names, focus trap/restore, isolated shortcuts, serial requests, stale-response rejection, PDF paging and bitmap release, visible errors.');
