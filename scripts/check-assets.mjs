import assert from 'node:assert/strict';
import {readFileSync, existsSync} from 'node:fs';
import vm from 'node:vm';
const root = new URL('../', import.meta.url);
const read = name => readFileSync(new URL(name, root), 'utf8');
const context = vm.createContext({window:{}});
vm.runInContext(read('frontend/icons.js'), context);
const icons = context.window.DvgIcons;
const catalog = JSON.parse(read('frontend/assets/dvg/catalog.json'));
for (const [name, path] of Object.entries(catalog.assets)) {
  assert(existsSync(new URL('frontend/'+path, root)), `Missing asset ${path}`);
  assert(icons.asset(name).includes(`src="${path}"`), `Unmapped asset ${name}`);
}
for (const [name, kind] of [['Imágenes','pictures'], ['Vídeos','videos'], ['Música','music'], ['Documents','documents'], ['Descargas','downloads'], ['Proyectos','code']]) {
  assert(icons.file({isDirectory:true,name}).includes(`folder-${kind}.svg`),name);
}
for (const [ext,kind] of [['PDF','pdf'], ['tsx','code'], ['heic','image'], ['mkv','video'], ['xlsx','spreadsheet'], ['7z','archive'], ['opus','audio']]) {
  assert(icons.file({ext}).includes(`file-${kind}.svg`),ext);
}
for (const hostile of ['../../etc/passwd', '\"><script>alert(1)</script>', '__proto__', 'constructor']) {
  assert.equal(icons.asset(hostile), icons.asset('file'));
  assert.equal(icons.action(hostile), icons.action('info'));
  assert.equal(icons.file({ext:hostile}), icons.asset('file'));
}
assert(icons.file({isImage:true,ext:'unknown'}).includes('file-image.svg'));
assert(icons.file({isVideo:true,ext:'unknown'}).includes('file-video.svg'));
assert(icons.file({ext:'unknown'}).includes('/file.svg'));
console.log(`DVG assets verified: ${Object.keys(catalog.assets).length} local SVGs, localized folders, file families and untrusted-name fallbacks.`);
