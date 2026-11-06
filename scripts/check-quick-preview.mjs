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
  append(...children) {for (const child of children) {child.parentElement = this; this.children.push(child);}}
  replaceChildren(...children) {for (const child of this.children) child.parentElement = null; this.children = []; this.append(...children);}
  setAttribute(key, value) {this.attributes[key] = value;}
  addEventListener(key, action) {(this.handlers ??= {})[key] = action;}
  focus() {document.activeElement = this;}
  showModal() {assert.equal(this.tagName, 'DIALOG'); this.open = true;}
  close() {this.open = false;}
  get isConnected() {return document.body.contains(this);}
  contains(node) {return node === this || this.children.some(child => child.contains(node));}
  querySelectorAll(selector) {
    const descendants = this.children.flatMap(child => [child, ...child.querySelectorAll('*')]);
    if (selector === '*') return descendants;
    if (selector === 'button:not([disabled]),[tabindex="0"]') return descendants.filter(child => (child.tagName === 'BUTTON' && !child.disabled) || child.tabIndex === 0);
    if (selector === 'canvas') return descendants.filter(child => child.tagName === 'CANVAS');
    if (selector.startsWith('#')) return descendants.filter(child => child.id === selector.slice(1));
    if (selector.startsWith('.')) return descendants.filter(child => child.className === selector.slice(1));
    return [];
  }
  querySelector(selector) {return this.querySelectorAll(selector)[0] ?? null;}
  getContext() {return {drawImage() {}};}
}
document.createElement = tag => new Element(tag);
document.body = new Element('body');
document.querySelector = selector => document.body.querySelector(selector);
document.getElementById = id => document.querySelector('#' + id);
document.addEventListener = (name, callback) => listeners.set(name, callback);
const find = id => document.getElementById(id);
const body = new Element('div'); body.className = 'body';
const panes = new Element('div'); panes.id = 'panes';
const caller = new Element('button'); caller.id = 'preview-toggle';
const fileList = new Element('div');
document.body.append(caller, body); body.append(panes); panes.append(fileList); fileList.focus();
const requests = [], stats = [], openedFiles = [], visibility = [];
let decodedClosed = 0, deferDecode = false, decodeRequest;
const bitmap = () => ({width: 16, height: 8, close() {decodedClosed++;}});
const context = vm.createContext({document, Blob, Uint8Array,
  atob: value => Buffer.from(value, 'base64').toString('binary'),
  api: {
    quickPreview: (path, options) => new Promise((resolve, reject) => requests.push({path, options, resolve, reject})),
    stat: path => new Promise((resolve, reject) => stats.push({path, resolve, reject})),
    openFile: async path => {openedFiles.push(path); return {ok: 1};},
  },
  createImageBitmap: async () => deferDecode ? new Promise(resolve => {decodeRequest = resolve;}) : bitmap(),
});
context.window = context;
vm.runInContext(readFileSync(new URL('../frontend/quick-preview.js', import.meta.url), 'utf8'), context);
const preview = context.QuickPreview;
preview.configure({onVisibilityChange: open => visibility.push(open)});
const settle = () => new Promise(resolve => setImmediate(resolve));
const key = (value, target = document.activeElement, options = {}) => {
  const event = {key: value, target, ...options, preventDefault() {this.prevented = true;}, stopPropagation() {this.stopped = true;}};
  listeners.get('keydown')(event); return event;
};
const textResult = content => ({ok: 1, kind: 'text', content, truncated: false});
const imageResult = (kind = 'image', extra = {}) => ({ok: 1, kind, name: 'image.png', mime: 'image/png', imageBase64: 'AA==', ...extra});
const hostile = '<img src=x onerror=bad()> & "nombre"';
const entry = {path: '/fixture/archivo.txt', name: hostile, ext: 'txt', size: 3, modifiedMs: 1793923200000};

await preview.syncSelection([entry], '/fixture');
assert.equal(requests.length + stats.length, 0, 'A hidden sidebar must not fetch previews or metadata');
const opened = preview.toggle();
assert.equal(preview.isOpen(), true);
assert.equal(find('quick-preview').tagName, 'ASIDE');
assert.equal(find('quick-preview').parentElement, body, 'Sidebar belongs beside panes in the main flex layout');
assert.equal(find('quick-preview').attributes['aria-modal'], undefined);
assert.equal(document.activeElement, fileList, 'Opening the sidebar must preserve file-list focus');
assert.equal(find('quick-preview-title').textContent, 'Vista previa · ' + hostile);
assert.equal(find('quick-preview-name').textContent, hostile);
assert.equal(find('quick-preview-name').children.length, 0, 'Hostile names must remain literal');
assert.equal(find('quick-preview-location').textContent, '/fixture');
assert.equal(key('Delete', fileList).stopped, undefined, 'Explorer shortcuts outside sidebar remain available');
assert.equal(key('Escape', fileList).prevented, undefined, 'Escape outside sidebar remains available');
requests.shift().resolve(textResult(hostile));
await opened;
assert.equal(find('quick-preview-text').textContent, hostile);
assert.equal(find('quick-preview-status').textContent, '', 'Successful sidebar previews keep compact status spacing');
assert.equal(find('quick-preview-text').children.length, 0, 'File content must remain literal text');
assert.equal(key(' ', find('quick-preview-text')).prevented, undefined, 'Text selection/navigation must remain available');
assert.equal(key('ArrowRight', find('quick-preview-text')).prevented, undefined);
const openButton = find('quick-preview-open'); openButton.focus();
assert.equal(openButton.textContent, 'Abrir archivo');
assert.equal(openButton.title, 'Abrir con la aplicación predeterminada');
assert.equal(key('Tab').prevented, undefined, 'Sidebar must not trap keyboard focus');
assert.equal(key(' ').prevented, undefined, 'Space on a button keeps native activation');
await openButton.handlers.click();
assert.deepEqual(openedFiles, [entry.path]);
assert.equal(preview.isOpen(), true, 'Opening in the default application keeps the sidebar');
const firstStat = stats.shift();
firstStat.resolve({ok: 1, stats: {size: 42, created: '2026-11-05T12:00:00Z', modified: '2026-11-06T12:00:00Z', permissions: '640', isDirectory: false}});
await settle();
assert.equal(find('quick-preview-size').textContent, '42 bytes');
assert.equal(find('quick-preview-permissions').textContent, '640');
assert.notEqual(find('quick-preview-created').textContent, 'No disponible');
await preview.syncSelection([{...entry}], '/fixture');
assert.equal(requests.length + stats.length, 0, 'Unchanged selections must not reload');
key('Escape');
assert.equal(preview.isOpen(), false);
assert.equal(document.activeElement, caller, 'Closing from inside sidebar restores the toolbar toggle');
assert.equal(find('quick-preview-content').children.length, 0);

const oldOpened = preview.open('/fixture/stale.txt');
const staleRequest = requests.shift(), staleStat = stats.shift();
preview.close();
fileList.focus();
preview.open('/fixture/current.txt');
const currentStat = stats.shift();
assert.equal(requests.length, 0, 'Close/reopen must not overlap preview processes');
staleRequest.resolve(textResult('old private content'));
staleStat.resolve({ok: 1, stats: {size: 999, permissions: '777'}});
await settle();
assert.equal(find('quick-preview-content').children.length, 0, 'Stale previews must never restore old content');
assert.notEqual(find('quick-preview-size').textContent, '999 bytes', 'Stale stat must never overwrite current metadata');
assert.equal(requests[0].path, '/fixture/current.txt');
currentStat.resolve({ok: 1, stats: {size: 12, permissions: '600', modified: '2026-11-06T12:00:00Z'}});
requests.shift().resolve(textResult('current'));
await oldOpened;
assert.equal(find('quick-preview-text').textContent, 'current');
assert.equal(find('quick-preview-size').textContent, '12 bytes');
assert.equal(document.activeElement, fileList);
preview.close();
assert.equal(document.activeElement, fileList, 'Closing from toolbar/file list preserves current focus');

const pdfEntry = {path: '/fixture/document.pdf', name: 'document.pdf', ext: 'pdf', size: 2048};
await preview.syncSelection([pdfEntry], '/fixture');
const pdf = preview.open(pdfEntry);
const pdfStat = stats.shift();
requests.shift().resolve(imageResult('pdf', {page: 1, pages: 2}));
await pdf;
assert.equal(find('quick-preview-page').textContent, 'Página 1 de 2');
assert.equal(find('quick-preview-pages').textContent, '2');
assert.equal(find('quick-preview-previous').disabled, true);
assert.equal(decodedClosed, 1, 'Rendered bitmap buffers must close');
assert.equal(key('ArrowRight', fileList).prevented, undefined, 'File-list arrows cannot paginate the PDF');
assert.equal(key('ArrowRight', find('quick-preview-next')).prevented, undefined, 'Button arrows keep native behavior');
const oldCanvas = find('quick-preview-image');
key('ArrowRight', find('quick-preview-content'));
assert.equal(requests[0].options.page, 2);
assert.equal(oldCanvas.width, 1, 'Paging must immediately release previous canvas pixels');
assert.equal(find('quick-preview-content').children.length, 0);
key('ArrowRight', find('quick-preview-content'));
assert.equal(requests.length, 1, 'Repeated paging while busy must not create more processes');
pdfStat.resolve({ok: 1, stats: {size: 2048, permissions: '644'}});
requests.shift().resolve(imageResult('pdf', {page: 2, pages: 2}));
await settle();
assert.equal(find('quick-preview-page').textContent, 'Página 2 de 2');
assert.equal(find('quick-preview-next').disabled, true);
assert.equal(find('quick-preview-permissions').textContent, '644', 'PDF paging must not invalidate selection metadata');
assert.equal(decodedClosed, 2);
await preview.open(pdfEntry);
await preview.syncSelection([pdfEntry], '/fixture');
await preview.open(pdfEntry.path);
await preview.open({path: pdfEntry.path});
assert.equal(requests.length + stats.length, 0, 'Reopening the current entry and subsequent selection sync must preserve its folder, metadata and PDF page');
assert.equal(find('quick-preview-page').textContent, 'Página 2 de 2');

preview.syncSelection([{path: '/fixture/folder', name: hostile, isDirectory: true, size: 99999}], '/fixture');
const folderStat = stats.shift();
assert.equal(requests.length, 0, 'Folders show metadata without preview or recursive scan');
assert.equal(find('quick-preview-type').textContent, 'Carpeta');
assert.equal(find('quick-preview-size').textContent, 'No calculado para carpetas');
assert.equal(find('quick-preview-open').hidden, true);
assert.equal(find('quick-preview-page').hidden, true);
folderStat.resolve({ok: 1, stats: {size: 99999, isDirectory: true, permissions: '755'}});
await settle();
assert.equal(find('quick-preview-size').textContent, 'No calculado para carpetas');
preview.syncSelection([{path: '/fixture/a', size: 20}, {path: '/fixture/b', size: 30}, {path: '/fixture/folder', isDirectory: true, size: 99999}], '/fixture');
assert.equal(requests.length + stats.length, 0, 'Multiple selection must not start per-item preview/stat work');
assert.equal(find('quick-preview-title').textContent, '3 elementos seleccionados');
assert.match(find('quick-preview-status').textContent, /2 archivos · 1 carpetas/);
assert.match(find('quick-preview-size').textContent, /^50 bytes en archivos/);
assert.equal(find('quick-preview-open').hidden, true);
preview.syncSelection([], '/fixture/other');
assert.match(find('quick-preview-status').textContent, /Selecciona un archivo/);
assert.equal(find('quick-preview-details').hidden, true);

const unsupported = preview.open('/fixture/video.bin'); stats.shift().reject(new Error('No disponible'));
requests.shift().resolve({ok: 1, kind: 'unsupported', message: 'Formato sin vista previa'});
await unsupported;
assert.equal(find('quick-preview-status').textContent, 'Formato sin vista previa');
assert.equal(find('quick-preview-content').children.length, 0);
assert.equal(find('quick-preview-open').disabled, false);
const failed = preview.open('/fixture/missing.pdf'); stats.shift().resolve({ok: 0});
requests.shift().reject(new Error('Archivo no disponible'));
await failed;
assert.match(find('quick-preview-status').textContent, /Archivo no disponible/);
assert.equal(find('quick-preview-status').attributes.role, 'alert');

// A newer selection replaces queued work while one bitmap decode is still running.
deferDecode = true;
preview.open('/fixture/image.png'); const imageStat = stats.shift();
requests.shift().resolve(imageResult()); await settle();
assert.equal(typeof decodeRequest, 'function');
preview.syncSelection([{path: '/fixture/queued.txt'}]); const queuedStat = stats.shift();
preview.syncSelection([{path: '/fixture/latest.txt'}]); const latestStat = stats.shift();
assert.equal(requests.length, 0, 'Selection changes cannot overlap a bitmap decoder');
imageStat.resolve({ok: 1, stats: {size: 1000}});
queuedStat.resolve({ok: 1, stats: {size: 2000}});
latestStat.resolve({ok: 1, stats: {size: 3000}});
decodeRequest(bitmap()); deferDecode = false; await settle();
assert.equal(decodedClosed, 3, 'Discarded decoded bitmap must also close');
assert.equal(find('quick-preview-image'), null, 'Stale decoded image must not paint');
assert.equal(requests.length, 1);
assert.equal(requests[0].path, '/fixture/latest.txt', 'Only the newest queued selection gets previewed');
requests.shift().resolve(textResult('latest')); await settle();
assert.equal(find('quick-preview-text').textContent, 'latest');
assert.match(find('quick-preview-size').textContent, /3,000 bytes/);
const image = preview.open('/fixture/image.png'); stats.shift().resolve({ok: 0});
requests.shift().resolve(imageResult()); await image;
assert.equal(find('quick-preview-dimensions').parentElement.hidden, true, 'Scaled bitmap size must not masquerade as original dimensions');
const currentCanvas = find('quick-preview-image');
preview.close();
assert.equal(currentCanvas.width, 1);
assert.deepEqual(visibility.slice(0, 4), [true, false, true, false]);
assert.equal(requests.length, 0);
// The large modal is independent of the sidebar preference and its cached selection.
const visibilityBeforeModal = [...visibility];
await preview.syncSelection([entry], '/fixture');
caller.focus();
const largeText = preview.openLarge(entry);
assert.equal(preview.isOpen(), false, 'A large preview must not reveal the hidden sidebar');
assert.equal(preview.isLargeOpen(), true);
assert.equal(find('quick-preview-large').tagName, 'DIALOG');
assert.equal(find('quick-preview-large').attributes['aria-modal'], 'true');
assert.equal(find('quick-preview-large-title').textContent, 'Vista previa · ' + hostile);
assert.equal(document.activeElement, find('quick-preview-large-close'));
assert.equal(stats.length, 0, 'Large preview does not fetch invisible metadata');
requests.shift().resolve(textResult(hostile)); await largeText;
assert.equal(find('quick-preview-large-text').textContent, hostile);
assert.equal(find('quick-preview-large-text').children.length, 0);
key('Tab', undefined, {shiftKey: true});
assert.equal(document.activeElement, find('quick-preview-large-open'), 'Shift+Tab wraps focus inside the modal');
key('Tab');
assert.equal(document.activeElement, find('quick-preview-large-close'), 'Tab wraps focus inside the modal');
assert.equal(key('Delete').stopped, true, 'Large modal isolates destructive Explorer shortcuts');
assert.equal(key(' ', undefined, {repeat: true}).prevented, true);
assert.equal(preview.isLargeOpen(), true, 'Held Space cannot immediately close a newly opened modal');
key(' ');
assert.equal(preview.isLargeOpen(), false);
assert.equal(document.activeElement, caller, 'Large modal restores its previous focus');
assert.deepEqual(visibility, visibilityBeforeModal, 'Modal opening/closing must never write the sidebar preference');
assert.equal(find('quick-preview-large-content').children.length, 0);

const sharedEntry = {path: '/fixture/shared.pdf', name: 'shared.pdf', ext: 'pdf', size: 100};
const shared = preview.open(sharedEntry);
stats.shift().resolve({ok: 0});
requests.shift().resolve(imageResult('pdf', {page: 1, pages: 3})); await shared;
find('quick-preview-next').handlers.click();
const sidebarPageRequest = requests.shift();
assert.equal(sidebarPageRequest.options.page, 2);
const focusBeforeLarge = find('quick-preview-open'); focusBeforeLarge.focus();
const visibilityWithSidebar = [...visibility];
preview.openLarge('/fixture/large.pdf');
assert.equal(preview.isOpen(), true, 'Opening a large modal keeps the visible sidebar');
assert.equal(requests.length, 0, 'Modal and sidebar share one serial preview process');
sidebarPageRequest.resolve(imageResult('pdf', {page: 2, pages: 3})); await settle();
assert.equal(requests.length, 1);
assert.equal(requests[0].path, '/fixture/large.pdf');
const preservedSidebarCanvas = find('quick-preview-image');
requests.shift().resolve(imageResult('pdf', {page: 1, pages: 4})); await settle();
assert.equal(find('quick-preview-page').textContent, 'Página 2 de 3');
assert.equal(find('quick-preview-large-page').textContent, 'Página 1 de 4');
const firstLargeCanvas = find('quick-preview-large-image');
key('ArrowRight');
const obsoleteLargeRequest = requests.shift();
assert.equal(obsoleteLargeRequest.options.page, 2);
assert.equal(firstLargeCanvas.width, 1, 'Large PDF paging releases previous pixels');
preview.closeLarge();
assert.equal(document.activeElement, focusBeforeLarge);
assert.equal(find('quick-preview-image'), preservedSidebarCanvas, 'Closing large preserves the sidebar canvas');
assert.equal(preservedSidebarCanvas.width, 16, 'Closing large must not clear sidebar pixels');
assert.equal(find('quick-preview-page').textContent, 'Página 2 de 3');
preview.openLarge('/fixture/latest-large.pdf');
assert.equal(requests.length, 0, 'Closing/reopening large cannot overlap an unfinished PDF request');
obsoleteLargeRequest.resolve(imageResult('pdf', {page: 2, pages: 4})); await settle();
assert.equal(find('quick-preview-large-content').children.length, 0, 'Late responses cannot restore the previous modal document');
assert.equal(requests[0].path, '/fixture/latest-large.pdf');
requests.shift().resolve(imageResult('pdf', {page: 1, pages: 2})); await settle();
const latestLargeCanvas = find('quick-preview-large-image');
key('Escape');
assert.equal(preview.isLargeOpen(), false);
assert.equal(latestLargeCanvas.width, 1, 'Closing the modal releases its canvas');
assert.equal(find('quick-preview-image'), preservedSidebarCanvas);
assert.equal(find('quick-preview-page').textContent, 'Página 2 de 3');
assert.deepEqual(visibility, visibilityWithSidebar, 'Modal lifecycle leaves visible-sidebar preferences untouched');
await preview.syncSelection([sharedEntry], '/fixture');
assert.equal(requests.length, 0, 'Modal lifecycle preserves sidebar selection deduplication');
preview.close();
assert.equal(preservedSidebarCanvas.width, 1);
assert.equal(stats.length + requests.length, 0);
console.log('Quick preview sidebar and large modal verified: nonmodal focus, selection sync/deduplication, literal text, metadata races, serial previews/decode, PDF paging, bitmap cleanup, folder/multiple/empty selections and visible errors, independent modal/sidebar lifecycles, modal focus/shortcuts and cross-surface serialization.');
