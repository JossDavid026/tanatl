import './check-assets.mjs';
import './check-network-management.mjs';
import './check-quick-preview.mjs';
import './check-transfers-ui.mjs';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import vm from 'node:vm';

const root = new URL('../', import.meta.url);
const read = name => readFileSync(new URL(name, root), 'utf8');
for (const file of ['smoke', 'preview', 'drag']) new vm.Script(read(`tests/${file}.js`), {filename:`tests/${file}.js`});
const scriptOf = name => [...read(`frontend/${name}`).matchAll(/<script\b([^>]*)>([\s\S]*?)<\/script>/g)].filter(match => !match[1].includes('src=')).map(match => match[2]).join('\n');
for (const name of ['explorer.html', 'photos.html']) new vm.Script(scriptOf(name), { filename:name });
new vm.Script(read('frontend/bridge.js'), { filename:'bridge.js' });
new vm.Script(read('frontend/dialogs.js'), { filename:'dialogs.js' });
for(const file of ['cloud-sync.js','transfers.js','network-management.js','quick-preview.js','file-tools.js','computer-view.js','virtual-folders.js','power-tools.js'])new vm.Script(read('frontend/'+file),{filename:file});
for(const name of ['explorer.html','photos.html','file-conversion.js','visual-comparison.js'])assert(!/\b(?:prompt|confirm|alert)\(/.test(scriptOf(name)),`${name} must use asynchronous app dialogs`);

const events = new Map();
const calls = [];
let closeHandler, closed = 0, saves = 0;
const element = () => ({ addEventListener(){}, classList:{ add(){}, remove(){}, toggle(){} }, style:{}, dataset:{}, focus(){}, append(){}, setAttribute(){}, querySelectorAll:()=>[], querySelector:()=>null });
const elements = new Map();
const documentListeners = new Map();
const document = { addEventListener(name,cb){if(!documentListeners.has(name))documentListeners.set(name,[]);documentListeners.get(name).push(cb);}, getElementById(id){ if (!elements.has(id)) elements.set(id, element()); return elements.get(id); }, querySelectorAll:()=>[], querySelector:()=>null, createElement:element, body:element() };
const emitted = [];
const nativeWindow = {
  label:'main', async listen(name, cb){events.set(name,cb); return ()=>{};},
  async minimize(){}, async toggleMaximize(){}, async isFullscreen(){return false;}, async setFullscreen(){},
  async onResized(){}, async startDragging(){}, async onDragDropEvent(){},
  async onCloseRequested(cb){closeHandler=cb;},
  async close(){const event={preventDefault(){this.prevented=true;}}; await closeHandler(event); if(!event.prevented)closed++;},
};
let nativeFailure=false;
const context = vm.createContext({ console:{...console,warn(){}}, document, Uint8Array, URL, URLSearchParams, location:{ search:'' }, atob:data=>Buffer.from(data,'base64').toString('binary'),
  addEventListener(){}, setInterval(){}, setTimeout(){}, clearTimeout(){}, showAppError(){},
  confirm:()=>true, prompt:()=>null, alert(){},
  __TAURI__:{ core:{ async invoke(command, payload){ calls.push({command,payload}); if(nativeFailure)return {ok:0,error:'native failure'}; if(payload?.method==='imageBytes')return {ok:1,base64:'YWJj',mime:'image/jpeg'}; return {ok:1}; } }, event:{ async listen(){throw Error('Explorer events must be scoped to the current window');}, async emit(name,payload){emitted.push({name,payload});} }, window:{getCurrentWindow:()=>nativeWindow, async getAllWindows(){return [nativeWindow];}} },
});
context.window=context;
vm.runInContext(read('frontend/bridge.js'), context);
vm.runInContext(read('frontend/icons.js'), context);
const api=context.api;
const cache=context.createUrlCache(2,6);
cache.a='aaa';cache.b='bbb';cache.c='cc';
assert.equal(cache.a,undefined,'Cache must evict the oldest URL');
assert.equal(cache.b,'bbb');
cache.tooLarge='0123456';
assert.equal(cache.tooLarge,undefined,'Oversized URLs must not bypass the byte budget');
delete cache.b;cache.d='dddd';
assert.equal(cache.c,'cc');assert.equal(cache.d,'dddd');
context.resizeUrlCache(cache,1,4);
assert.equal(cache.c,undefined);assert.equal(cache.d,'dddd','Shrinking preserves the retained URL');
context.resizeUrlCache(cache,4,12);cache.e='ee';
assert.equal(cache.d,'dddd','Growing the budget does not evict decoded URLs');
const preloadMethods = [...read('preload.js').matchAll(/^\s{2}(\w+):/gm)].map(match=>match[1]);
for(const method of preloadMethods) assert.equal(typeof api[method], 'function', `Missing preload method: ${method}`);
for(const name of ['explorer.html','photos.html']) {
  for(const method of [...read(`frontend/${name}`).matchAll(/\bapi\.(\w+)/g)].map(match=>match[1])) assert.equal(typeof api[method], 'function', `${name}: missing ${method}`);
}
await api.readdir('/folder');
assert.equal(calls.at(-1).command, 'backend_call');
assert.equal(calls.at(-1).payload.method, 'readdir');
assert.deepEqual(Array.from(calls.at(-1).payload.args), ['/folder']);
assert.deepEqual(Array.from((await api.imageBytes('/image')).buf), [97,98,99]);
nativeFailure=true;
assert.equal(await api.getThumb('/corrupt'),null,'Thumbnail errors must normalize to null');
await assert.rejects(api.listImages('/denied'),/native failure/,'Array methods must reject structured failures');
await assert.rejects(api.displayImage('/denied'),/native failure/,'URL methods must reject structured failures');
nativeFailure=false;
let received;
api.onSearchResult(message=>received=message);
await api.searchStart(7,'/folder','a',{limit:5});
events.get('search:result')({payload:{id:7,items:[]}});
assert.equal(received.id,7);
assert.equal(calls.at(-1).command,'search_start');
await api.saveCfg('bookmarks',{favourites:['/x'],bookmarks:[]});
assert.deepEqual(JSON.parse(JSON.stringify(emitted.at(-1))),{name:'fx:cfg-changed',payload:{key:'bookmarks',from:'main'}},'Saved preferences must notify the other Explorer windows');
let foreignConfig=0;api.onCfgChanged(()=>foreignConfig++);
events.get('fx:cfg-changed')({payload:{key:'settings',from:'main'}});
events.get('fx:cfg-changed')({payload:{key:'settings',from:'explorer-1'}});
assert.equal(foreignConfig,1,'A window must ignore its own preference broadcasts');
nativeFailure=true;await api.saveCfg('settings',{});nativeFailure=false;
assert.equal(emitted.length,1,'Failed preference writes must not be broadcast');
assert.equal(api.isSecondaryWindow(),false);
await api.openWindow('/folder');
assert.deepEqual({command:calls.at(-1).command,folder:calls.at(-1).payload.folder},{command:'open_window',folder:'/folder'});
assert.equal(await api.explorerWindowCount(),1);
api.beforeClose(async()=>{saves++;});
await api.winClose();
assert.equal(saves,1,'OS close must await session save');
assert.equal(closed,1,'OS close should resume exactly once after save');

// Execute renderers without starting the app, so real action functions can be exercised.
vm.runInContext(read('frontend/dialogs.js'),context);
context.uiConfirm=async()=>true;context.uiPrompt=async()=>null;context.uiAlert=async()=>{};context.showAppError=()=>{};
let rendererCloseSave;
api.beforeClose=callback=>{rendererCloseSave=callback;};
context.CloudSync={beforeClose:async()=>true,resume(){}};
context.Transfers={configure(){},beforeClose:async()=>true};
let previewOpen=false,previewOptions,previewSelection=[],previewFolder='';
let largePreviewOpen=false,largePreviewEntry;
context.QuickPreview={
  configure(options){previewOptions=options;},
  syncSelection(entries,folder){previewSelection=Array.from(entries);previewFolder=folder;},
  isOpen:()=>previewOpen,
  isLargeOpen:()=>largePreviewOpen,
  openLarge(entry){largePreviewEntry=entry;largePreviewOpen=true;},
  closeLarge(){largePreviewOpen=false;},
  toggle(){previewOpen=!previewOpen;previewOptions.onVisibilityChange(previewOpen);},
  close(){previewOpen=false;previewOptions.onVisibilityChange(false);},
  open(entry){previewSelection=[entry];previewOpen=true;previewOptions.onVisibilityChange(true);}
};
vm.runInContext(read('frontend/network-management.js'),context);
vm.runInContext(read('frontend/network-view.js'),context);
vm.runInContext(read('frontend/computer-view.js'),context);
api.netStatus=async()=>({ok:1,mounts:[]});
vm.runInContext(scriptOf('explorer.html').replace('init().catch(showAppError);',''),context);
// The preview follows Explorer selection, without intercepting its navigation.
context.previewPaneElement=element();
vm.runInContext(`
  tabs=[{id:1,path:'/preview',entries:[{name:'first.txt',path:'/preview/first.txt'},{name:'second.txt',path:'/preview/second.txt'}],sel:new Set(),vm:'list',search:''}];
  tabs[0].filtered=tabs[0].entries;
  panes=[{tabId:1,el:previewPaneElement,wrap:previewPaneElement}];focusedPaneIdx=0;
`,context);
// «Este equipo» is a page, not a folder: no watcher, transfer or terminal may receive its id.
assert.equal(context.isVirtualPage('tanatl:equipo'),true);
assert.equal(context.isVirtualPage('/tanatl:equipo'),false);
assert.equal(context.virtualLabel('tanatl:equipo'),'Este equipo');
assert.equal(context.virtualIcon('tanatl:red'),'network');
assert.equal(vm.runInContext('ComputerView.size(62646587392)',context),'63 GB');
assert.equal(vm.runInContext('ComputerView.size(1500000000)',context),'1.5 GB');
assert.equal(vm.runInContext('ComputerView.size(0)',context),'0 B');
context.sel({},'/preview/first.txt');
assert.equal(previewSelection[0].name,'first.txt','Click selection must update the side panel');
assert.equal(previewFolder,'/preview');
context.togglePreviewPane();
assert(previewOpen);
const explorerKey=documentListeners.get('keydown').at(-1);
const key=(value,extra={})=>({key:value,target:{tagName:'DIV',closest:()=>null},preventDefault(){this.prevented=true;},...extra});
explorerKey(key('ArrowDown'));
assert.equal(previewSelection[0].name,'second.txt','Open side panel must allow arrow navigation in Explorer');
// A toolbar button keeps focus after a click: file shortcuts must still reach the list,
// while Enter/Space stay with the button itself.
const toolbarButton={tagName:'BUTTON',closest:selector=>selector==='button'?{}:null};
explorerKey(key('a',{ctrlKey:true,target:toolbarButton}));
assert.equal(vm.runInContext('tabs[0].sel.size',context),2,'Ctrl+A must work after clicking a toolbar button');
const buttonEnter=key('Enter',{target:toolbarButton});explorerKey(buttonEnter);
assert(!buttonEnter.prevented,'Enter on a focused button keeps its native activation');
context.sel({},'/preview/second.txt');
context.sel({ctrlKey:true},'/preview/first.txt');
assert.equal(previewSelection.length,2,'Multiple selection must reach the details panel');
explorerKey(key('ArrowUp',{target:{tagName:'PRE',closest:selector=>selector==='#quick-preview'?{}:null}}));
assert.equal(previewSelection.length,2,'Reading preview text must not change Explorer selection');
explorerKey(key('p',{altKey:true}));
assert(!previewOpen,'Alt+P toggles the panel');
context.previewItem('/preview/second.txt');
assert.equal(previewSelection[0].path,'/preview/second.txt','Context-menu preview selects the requested file');
assert.deepEqual(Array.from(vm.runInContext('tabs[0].sel',context)),['/preview/second.txt']);
assert.equal(vm.runInContext('tabs[0].cursor',context),'/preview/second.txt','Context-menu preview moves the keyboard cursor to the file');
assert.equal(vm.runInContext('tabs[0].anchor',context),'/preview/second.txt','Shift navigation must start at the context-menu file');
explorerKey(key(' ',{code:'Space'}));
assert(largePreviewOpen,'Space opens the large preview');
assert.equal(largePreviewEntry.path,'/preview/second.txt');
assert(previewOpen,'Space must leave the side panel open');
explorerKey(key('ArrowUp'));
assert.deepEqual(Array.from(vm.runInContext('tabs[0].sel',context)),['/preview/second.txt'],'Modal keys must not navigate the file list');
context.QuickPreview.closeLarge();
context.QuickPreview.close();
explorerKey(key(' ',{code:'Space',repeat:true}));
assert(!largePreviewOpen,'Holding Space must not reopen the modal');
explorerKey(key(' ',{code:'Space'}));
assert(largePreviewOpen&&!previewOpen,'Space must also work when the side panel is hidden');
context.QuickPreview.closeLarge();
await new Promise(resolve=>setImmediate(resolve));
// Rubber-band selection: releasing the band must not let the trailing click clear it.
const mouseMove=documentListeners.get('mousemove').at(-1),mouseUp=documentListeners.get('mouseup').at(-1);
vm.runInContext('rbState={paneIdx:0,sx:10,sy:10}',context);
mouseMove({clientX:120,clientY:90});mouseUp({clientX:120,clientY:90});
assert.equal(vm.runInContext('dragJustHappened',context),true,'The click after a rubber band must not clear the selection');
await new Promise(resolve=>setImmediate(resolve));
vm.runInContext('dragJustHappened=false;rbState={paneIdx:0,sx:10,sy:10}',context);
mouseMove({clientX:12,clientY:11});mouseUp({clientX:12,clientY:11});
assert.equal(vm.runInContext('dragJustHappened',context),false,'A plain click on empty space still clears the selection');
// Clicks in the file pane, as WebKit delivers them.
await new Promise(resolve=>setImmediate(resolve));
context.ResizeObserver??=class{observe(){}};
const paneHandlers={},tileClasses=new Map();
const fakeTile=(path,left)=>({dataset:{path},getBoundingClientRect:()=>({left,right:left+40,top:20,bottom:60}),
  classList:{toggle(name,on){tileClasses.set(path,on);},add(){tileClasses.set(path,true);},remove(){tileClasses.set(path,false);}}});
context.testPaneEl={...element(),addEventListener(name,fn){paneHandlers[name]=fn;},
  querySelectorAll:()=>[fakeTile('/preview/first.txt',0),fakeTile('/preview/second.txt',200)]};
const savedPaneEl=vm.runInContext('panes[0].el',context);
vm.runInContext('panes[0].el=testPaneEl;wirePane(panes[0])',context);
const tileTarget=path=>({closest:selector=>selector==='.gi,.li,.ti'?{dataset:{path,name:path.split('/').pop()}}:null});
const emptyTarget={closest:()=>null};
const mouse=(target,extra={})=>({button:0,target,clientX:5,clientY:5,preventDefault(){},stopPropagation(){},...extra});
const selection=()=>Array.from(vm.runInContext('tabs[0].sel',context)).sort();
const pressRelease=async(target,extra={},clickTarget=target)=>{
  paneHandlers.mousedown(mouse(target,extra));mouseUp(mouse(target,extra));paneHandlers.click(mouse(clickTarget,extra));
  await new Promise(resolve=>setImmediate(resolve));
};
vm.runInContext("tabs[0].sel=new Set(['/preview/first.txt']);dragJustHappened=false",context);
await pressRelease(emptyTarget,{ctrlKey:true});
assert.deepEqual(selection(),['/preview/first.txt'],'Ctrl+click on empty space keeps the selection');
// WebKit retargets the click to the pane when the pressed tile was redrawn before the release.
await pressRelease(tileTarget('/preview/second.txt'),{ctrlKey:true},emptyTarget);
assert.deepEqual(selection(),['/preview/first.txt','/preview/second.txt'],'Ctrl+click adds the pressed file even if the click lands on the pane');
await pressRelease(tileTarget('/preview/first.txt'),{},emptyTarget);
assert.deepEqual(selection(),['/preview/first.txt'],'A plain click selects the pressed file even if the click lands on the pane');
// Ctrl+drag on empty space adds the band to the selection.
paneHandlers.mousedown(mouse(emptyTarget,{ctrlKey:true,clientX:190,clientY:10}));
mouseMove({clientX:300,clientY:80});mouseUp({clientX:300,clientY:80});
assert.deepEqual(selection(),['/preview/first.txt','/preview/second.txt'],'Ctrl+drag adds the band to the selection');
assert.equal(tileClasses.get('/preview/first.txt'),true,'Files selected before a Ctrl+drag stay highlighted');
await new Promise(resolve=>setImmediate(resolve));
vm.runInContext('dragJustHappened=false',context);
paneHandlers.mousedown(mouse(emptyTarget,{clientX:190,clientY:10}));
mouseMove({clientX:300,clientY:80});mouseUp({clientX:300,clientY:80});
assert.deepEqual(selection(),['/preview/second.txt'],'A plain drag replaces the selection');
await new Promise(resolve=>setImmediate(resolve));
vm.runInContext('dragJustHappened=false',context);
await pressRelease(emptyTarget);
assert.deepEqual(selection(),[],'A plain click on empty space clears the selection');
context.savedPaneEl=savedPaneEl;vm.runInContext('panes[0].el=savedPaneEl',context);
// Ctrl+H shows hidden files in every pane and keeps the choice in the settings.
vm.runInContext(`settings.showHidden=false;hiddenRefreshes=0;refreshAllPanes=async()=>{hiddenRefreshes++;};
  tabs[0].sel=new Set(['/preview/.config','/preview/first.txt'])`,context);
explorerKey(key('h',{ctrlKey:true}));
await new Promise(resolve=>setImmediate(resolve));
assert.equal(vm.runInContext('showHidden()',context),true,'Ctrl+H turns hidden files on');
assert.equal(vm.runInContext('hiddenRefreshes',context),1,'Ctrl+H relists the panes');
assert(calls.some(({payload})=>payload?.method==='saveCfg'&&payload.args?.[0]==='settings'&&payload.args[1].showHidden===true),'The choice is saved');
explorerKey(key('H',{ctrlKey:true}));
await new Promise(resolve=>setImmediate(resolve));
assert.equal(vm.runInContext('showHidden()',context),false,'Ctrl+H again hides them');
assert.deepEqual(selection(),['/preview/first.txt'],'Hiding them drops hidden files from the selection');
vm.runInContext("panes[0].dirtyFolder=null;clearTimeout(panes[0].watchTimer);panes[0].watchTimer=1",context);
context.folderChanged({folder:'/preview',names:['.bash_history']});
assert.equal(vm.runInContext('panes[0].dirtyFolder',context),null,'A hidden file change does nothing while hidden files are off');
vm.runInContext('settings.showHidden=true',context);
context.folderChanged({folder:'/preview',names:['.bash_history']});
assert.equal(vm.runInContext('panes[0].dirtyFolder',context),'/preview','A hidden file change refreshes the folder while they are shown');
vm.runInContext('settings.showHidden=false;panes[0].dirtyFolder=null;panes[0].watchTimer=null;panes[0].changedNames=null',context);
// The status bar shows the free space of the disk that holds the folder.
assert.equal(vm.runInContext("folderSpaces.set('/preview',{ok:1,free:45e9,total:500e9});spaceText('/preview')",context),'45 GB libres de 500 GB');
assert.equal(vm.runInContext("folderSpaces.set('/remoto',null);spaceText('/remoto')",context),'','A network folder shows no free space');
// External drive rows in the sidebar show how much space is left.
{
  vm.runInContext(read('frontend/file-tools.js'),context);
  const originalDeviceList=api.deviceList,originalFolderSpace=api.folderSpace,originalCreate=document.createElement,originalRender=vm.runInContext('renderSB',context);
  api.deviceList=async()=>({ok:1,devices:[{id:'/dev/sdb1',name:'USB',mounted:true,path:'/run/media/usb'},{id:'/dev/sdc1',name:'SD',mounted:false},{id:'/dev/sdd1',name:'Red',mounted:true,path:'/run/media/red'}]});
  const asked=[];api.folderSpace=async path=>{asked.push(path);return path==='/run/media/usb'?{ok:1,free:12e9,total:32e9}:{ok:0};};
  vm.runInContext('renderSB=()=>{}',context);
  document.createElement=tag=>{const n=element();n.tag=tag;n.children=[];n.append=(...k)=>n.children.push(...k);return n;};
  await context.FileTools.refreshDevices();
  const sidebar={children:[],append(...k){this.children.push(...k);}};
  context.FileTools.appendDevices(sidebar);
  const rows=sidebar.children.filter(n=>n.className==='file-tools-device');
  const spaces=rows.map(row=>row.children.find(n=>n.className==='file-tools-device-space')?.textContent??'');
  assert.deepEqual(asked,['/run/media/usb','/run/media/red'],'Only mounted drives are measured');
  assert.deepEqual(spaces,['12 GB libres de 32 GB','',''],'A drive shows its free space only when it can be read');
  api.deviceList=originalDeviceList;api.folderSpace=originalFolderSpace;document.createElement=originalCreate;context.renderSB=originalRender;
}
const originalSaveCfg=api.saveCfg,previewWrites=[],finishPreviewWrites=[];
api.saveCfg=async(name,value)=>{previewWrites.push({name,value});await new Promise(resolve=>finishPreviewWrites.push(resolve));return {ok:1};};
context.togglePreviewPane();
await new Promise(resolve=>setImmediate(resolve));
context.togglePreviewPane();
await new Promise(resolve=>setImmediate(resolve));
assert.equal(previewWrites.length,1,'Visibility preferences must save in order when toggled quickly');
assert.equal(previewWrites[0].value.previewPane,true,'Queued preferences must preserve their own snapshot');
finishPreviewWrites.shift()();
await new Promise(resolve=>setImmediate(resolve));
assert.equal(previewWrites.length,2);
assert.equal(previewWrites[1].value.previewPane,false,'The last toggle must be the last persisted preference');
finishPreviewWrites.shift()();
await new Promise(resolve=>setImmediate(resolve));api.saveCfg=originalSaveCfg;
const sessionStarts=[],sessionFinishes=[],releaseWrites=[];
api.sessionSave=async snapshot=>{
  sessionStarts.push(snapshot);
  await new Promise(resolve=>releaseWrites.push(resolve));
  sessionFinishes.push(snapshot.tabs[0].path);
  return {ok:1};
};
let sessionSnapshot={tabs:[{path:'/first',hist:['/first']}],panes:[0]};
context.sessionData=()=>sessionSnapshot;
const earlierSave=context.saveSession();
sessionSnapshot.tabs[0].hist.push('/mutated-after-enqueue');
sessionSnapshot={tabs:[{path:'/second',hist:['/second']}],panes:[0]};
const laterSave=context.saveSession();
sessionSnapshot={tabs:[{path:'/final',hist:['/final']}],panes:[0]};
let closeFinished=false;
const finalSave=rendererCloseSave().then(()=>{closeFinished=true;});
await new Promise(resolve=>setImmediate(resolve));
assert.equal(sessionStarts.length,1,'Session writes must never overlap');
assert.deepEqual(Array.from(sessionStarts[0].tabs[0].hist),['/first'],'Enqueued session must be a deep snapshot');
assert.equal(closeFinished,false,'Close must wait for queued writes');
releaseWrites.shift()();await earlierSave;
await new Promise(resolve=>setImmediate(resolve));
assert.equal(sessionStarts.length,2);
releaseWrites.shift()();await laterSave;
await new Promise(resolve=>setImmediate(resolve));
assert.equal(sessionStarts.length,3);
assert.equal(closeFinished,false,'Close must wait for its final write');
releaseWrites.shift()();await finalSave;
assert.deepEqual(sessionFinishes,['/first','/second','/final'],'Final session must be the last persisted payload');

// Navigation while a thumbnail chunk is running must stop all remaining old chunks.
vm.runInContext(`
  tabs=[{id:1,path:'/old'}];
  globalThis.stalePane={tabId:1,loadVersion:1,pending:new Set(Array.from({length:65},(_,i)=>'/old/'+i)),imgMap:new Map()};
`,context);
let thumbnailChunks=0,releaseChunk;
api.getCachedThumbs=async()=>({});
api.generateThumbBatch=async()=>{thumbnailChunks++;await new Promise(resolve=>{releaseChunk=resolve;});return {'/old/0':'data:image/jpeg;base64,stale'};};
const oldFlush=context.flushThumbs(context.stalePane);
await new Promise(resolve=>setImmediate(resolve));
assert.equal(thumbnailChunks,1);
vm.runInContext("stalePane.loadVersion++;tabs[0].path='/new';",context);
releaseChunk();await oldFlush;
assert.equal(thumbnailChunks,1,'Navigation must cancel remaining old thumbnail chunks');
assert.equal(vm.runInContext("thumbCache['/old/0']",context),undefined,'Stale results must not enter the current thumbnail cache');
assert.equal(context.stalePane.flushing,false,'Cancelled thumbnail flush must release the pane');
const hostileNames = [`quotes'\"<>&`, `new\nline\rname`, `');globalThis.injected=1;//`, `\"><img src=x onerror=alert(1)>`, `literal&amp;&#39;`, 'back\\slash', '\u2028\u2029'];
const decode = text => text.replace(/&quot;/g,'"').replace(/&#39;/g,"'").replace(/&#13;/g,'\r').replace(/&#10;/g,'\n').replace(/&lt;/g,'<').replace(/&gt;/g,'>').replace(/&amp;/g,'&');
for(const value of hostileNames){
  const escaped=context.esc(value);
  assert(!/["<>\n\r]/.test(escaped), 'Attribute must contain no markup or raw line breaks');
  context.capture=value=>{received=value;};
  vm.runInContext(`capture('${decode(escaped)}')`,context);
  assert.equal(received,value,'Inline handler must preserve the exact filename');
  assert.equal(context.injected,undefined,'Filename must never execute code');
  assert.equal(decode(context.escAttr(value)),value,'Data attributes must preserve CR/LF and literal entities');
}
vm.runInContext(`
  globalThis.testTab={path:'/dest',entries:[{name:'a',path:'/a'},{name:'b',path:'/b'}],sel:new Set(['/a','/b']),searchResults:new Map()};
  testTab.filtered=testTab.entries;
  ct=()=>testTab;tabs=[testTab];panes=[];
`,context);
api.trash=async path=>path==='/a'?{ok:1}:{ok:0,error:'denied'};
await context.deleteSel();
assert.deepEqual(Array.from(context.testTab.entries,e=>e.name),['b'],'Failed trash must remain visible');
assert.deepEqual(Array.from(context.testTab.sel),['/b'],'Failed trash must remain selected');

vm.runInContext("testTab.entries=[{name:'a',path:'/a'},{name:'b',path:'/b'}];testTab.filtered=testTab.entries;testTab.sel=new Set(['/a','/b']);",context);
let permanentRequests=[];
api.permanentDelete=async(path,options)=>{permanentRequests.push({path,confirm:options.confirm});return path==='/a'?{ok:1}:{ok:0,error:'denied'};};
context.uiConfirm=async()=>false;
await context.permDeleteSel();
assert.equal(permanentRequests.length,0,'Cancelled permanent deletion never reaches the backend');
context.uiConfirm=async(message)=>{assert.match(message,/no se puede deshacer/);return true;};
await context.permDeleteSel();
assert.deepEqual(permanentRequests,[{path:'/a',confirm:true},{path:'/b',confirm:true}]);
assert.deepEqual(Array.from(context.testTab.entries,e=>e.name),['b'],'Failed permanent deletion must remain visible');
assert.deepEqual(Array.from(context.testTab.sel),['/b'],'Failed permanent deletion must remain selected');
context.uiConfirm=async()=>true;

// Credentials enumerate folders first; only the chosen folder is mounted and persisted.
function resetNetworkDialog(values={}){
  context.showNetDlg();
  elements.set('netStatus',element());elements.set('netShares',{...element(),innerHTML:''});
  for(const [id,value] of Object.entries({nType:'smb',nPort:values.nType==='sshfs'?'22':'445',nName:'Test NAS',nHost:'server',nDomain:'WORKGROUP',nUser:'fixture',nPass:'fixture-only-password',...values}))document.getElementById(id).value=value;
  context.updateNetworkProtocol();
}
const listedShares=()=>Array.from(vm.runInContext('_enumShares',context));
vm.runInContext('netLoc={locations:[]};renderSB=()=>{};nav=()=>{};',context);
let networkSaved,enumerationLoc,mountLoc,enumerationCredential;
const mountRequests=[];
api.netEnumShares=async loc=>{enumerationLoc=loc;enumerationCredential=loc.pass;return {ok:1,shares:['hostile \'"><img data-evil src=x>','shared']};};
api.netMount=async loc=>{mountLoc=loc;mountRequests.push(JSON.parse(JSON.stringify(loc)));return {ok:1,mountPath:'/tmp/fixture-mount'};};
api.saveCfg=async(name,value)=>{if(name==='networks')networkSaved=JSON.parse(JSON.stringify(value));return {ok:1};};
resetNetworkDialog();
assert(!document.getElementById('modals').innerHTML.includes('id="nShare"'),'The dialog must not ask users to type a share name');
await context.pickShares();
assert.equal(enumerationLoc.host,'server');
assert.equal(enumerationCredential,'fixture-only-password','Folder enumeration must receive the entered credentials');
assert.equal(enumerationLoc.pass,undefined,'Enumeration request objects release their password after completion');
assert.equal(enumerationLoc.share,undefined,'Enumerating folders must not require a share name');
assert.equal(mountRequests.length,0,'Listing folders must not mount any folder automatically');
assert.match(document.getElementById('netShares').innerHTML,/data-net-share="1"/,'Each listed folder must be selectable');
assert(!document.getElementById('netShares').innerHTML.includes('<img data-evil'),'Folder names cannot inject markup');
assert(document.getElementById('netShares').innerHTML.includes('&lt;img data-evil'),'Hostile folder markup must remain escaped text');
await context.useShare(1);
assert.equal(mountRequests[0].pass,'fixture-only-password');
assert.equal(mountRequests[0].share,'shared','Mount only the selected folder');
assert.equal(mountLoc.pass,undefined,'Mount request objects release their password after completion');
assert.equal(networkSaved.locations.length,1);
assert.equal(networkSaved.locations[0].pass,undefined,'Network preferences must exclude passwords');
assert(!JSON.stringify(networkSaved).includes('fixture-only-password'),'Serialized network configuration must contain no password');
assert.equal(document.getElementById('nPass').value,'','Successful connection clears the input password');
assert.equal(vm.runInContext('netLoc.locations[0].pass',context),undefined,'Live bookmarks must not retain credentials');

for(const result of [{ok:0,code:'auth',error:'Fixture authentication failed'},{ok:1,shares:[]}]){
  resetNetworkDialog();
  api.netEnumShares=async()=>result;
  const before=mountRequests.length;
  await context.pickShares();
  assert.deepEqual(listedShares(),[],'Failed or empty enumeration must not retain folder choices');
  assert.equal(document.getElementById('netShares').innerHTML,'');
  await context.useShare(0);
  assert.equal(mountRequests.length,before,'Failed or empty enumeration must never mount');
}

// Edits invalidate both existing choices and an enumeration response that is still pending.
for(const [field,value] of Object.entries({nHost:'another-server',nPort:'1445',nUser:'another-user',nDomain:'OTHERGROUP',nPass:'another-password'})){
  resetNetworkDialog();
  api.netEnumShares=async()=>({ok:1,shares:['old-folder']});
  await context.pickShares();
  const before=mountRequests.length;
  document.getElementById(field).value=value;
  context.invalidateNetworkShares();
  assert.deepEqual(listedShares(),[],`${field} edits must discard old folder choices`);
  assert.equal(document.getElementById('netShares').innerHTML,'');
  await context.useShare(0);
  assert.equal(mountRequests.length,before,`${field} edits must require a new enumeration`);

  resetNetworkDialog();
  let releaseEnumeration;
  api.netEnumShares=()=>new Promise(resolve=>{releaseEnumeration=resolve;});
  const pending=context.pickShares();
  document.getElementById(field).value=value;
  context.invalidateNetworkShares();
  releaseEnumeration({ok:1,shares:['late-old-folder']});
  await pending;
  assert.deepEqual(listedShares(),[],`Late enumeration after a ${field} edit must be discarded`);
  await context.useShare(0);
  assert.equal(mountRequests.length,before,'Discarded enumeration cannot authorize a mount');
}
resetNetworkDialog();
api.netEnumShares=async()=>({ok:1,shares:['old-folder']});
await context.pickShares();
document.getElementById('nHost').value='programmatically-changed-server';
const beforeMismatchedMount=mountRequests.length;
await context.useShare(0);
assert.equal(mountRequests.length,beforeMismatchedMount,'An identity mismatch must reject old folder choices even without an input event');

resetNetworkDialog();
let releaseOldDialog;
api.netEnumShares=()=>new Promise(resolve=>{releaseOldDialog=resolve;});
const oldDialogRequest=context.pickShares();
context.clsMod();
resetNetworkDialog({nHost:'new-dialog-server'});
releaseOldDialog({ok:1,shares:['old-dialog-folder']});
await oldDialogRequest;
assert.deepEqual(listedShares(),[],'Closing and reopening a dialog must discard old enumeration responses');
assert.equal(document.getElementById('nHost').value,'new-dialog-server');
assert.equal(document.getElementById('netShares').innerHTML,'','Old responses must not render folders into the new dialog');

api.netScan=async()=>({ok:0,code:'nodiscovery',error:'Discovery unavailable; enter a host'});
await context.scanNet();
assert.match(document.getElementById('netStatus').textContent,/Discovery unavailable/,'Discovery failures need a useful visible message');

// Discovery offers a choice; passwords and folder choices belong to a specific endpoint.
resetNetworkDialog({nHost:'original-server',nPass:'original-password'});
api.netEnumShares=async()=>({ok:1,shares:['original-folder']});
await context.pickShares();
api.netScan=async()=>[
  {hostname:'first.local',address:'192.0.2.10',port:445},
  {hostname:'NAS <img data-evil src=x>',address:'192.0.2.20',port:1445},
  {hostname:'same-host-other-service.local',address:'192.0.2.20',port:2445},
];
await context.scanNet();
assert.equal(document.getElementById('nHost').value,'original-server','Discovering servers must not silently replace the selected server');
assert.equal(document.getElementById('nPass').value,'original-password','Discovery alone must not discard a typed password');
assert.match(document.getElementById('netStatus').innerHTML,/useServer\(1\)/,'Every server needs a selectable result');
assert(!document.getElementById('netStatus').innerHTML.includes('<img'),'Discovered names cannot inject markup');
context.useServer(1);
assert.equal(document.getElementById('nHost').value,'192.0.2.20');
assert.deepEqual(listedShares(),[],'Changing server clears the previous folder choices');
assert.equal(document.getElementById('nPass').value,'','Changing server clears the previous password');
assert.equal(context.curNetLoc().port,1445,'Use the selected service port');
let probedServer;
api.netProbe=async loc=>{probedServer=loc;return {ok:1};};
await context.testHost();
assert.equal(probedServer.port,1445,'Test Connection checks the selected port');
assert.equal(probedServer.pass,undefined,'Probing server reachability must not send a password');
document.getElementById('nPass').value='selected-password';
await context.pickShares();
context.useServer(1);
assert.equal(document.getElementById('nPass').value,'selected-password','Reselecting the same server preserves credentials');
assert.deepEqual(listedShares(),['original-folder'],'Reselecting the same server preserves folder choices');
context.useServer(2);
assert.equal(document.getElementById('nPass').value,'','Changing only the service port must clear the password');
assert.deepEqual(listedShares(),[],'Changing only the service port must discard the folder choices');
assert.equal(context.curNetLoc().port,2445);
context.useServer(1);
document.getElementById('nPass').value='selected-password';
await context.pickShares();
const beforeSelectedMount=mountRequests.length;
await context.useShare(0);
assert.equal(mountRequests.length,beforeSelectedMount+1);
assert.equal(mountRequests.at(-1).host,'192.0.2.20');
assert.equal(mountRequests.at(-1).port,1445,'Folder selection must mount on the discovered service port');
assert.equal(mountRequests.at(-1).pass,'selected-password','Only the explicitly selected server receives the entered mount password');
assert(!JSON.stringify(networkSaved).includes('selected-password'),'Selected endpoint credentials must not enter persisted JSON');
context.clsMod();
document.getElementById('nHost').value='new-dialog-server';
context.useServer(1);
assert.equal(document.getElementById('nHost').value,'new-dialog-server','Closed dialogs discard their discovered server choices');

// SSH keeps the folder-first flow and makes protocol, port and key authentication explicit.
resetNetworkDialog();
api.netEnumShares=async()=>({ok:1,shares:['old-smb-folder']});
await context.pickShares();
document.getElementById('nType').value='sshfs';
context.changeNetworkProtocol();
assert.equal(document.getElementById('nPort').value,'22','Switching to SSH selects its default port');
assert.equal(document.getElementById('nPass').value,'','A protocol change discards credentials for the previous service');
assert.deepEqual(listedShares(),[],'A protocol change discards previous folder choices');
assert.equal(document.getElementById('netDomain').hidden,true);
assert.equal(document.getElementById('netDiscover').hidden,true);
assert.match(document.getElementById('netPasswordHint').textContent,/llaves SSH|agente/);
let sshDiscoveryRequests=0;
api.netScan=async()=>{sshDiscoveryRequests++;return [];};
await context.scanNet();
assert.equal(sshDiscoveryRequests,0,'SSH must not invoke SMB discovery');
await context.testHost();
assert.deepEqual(JSON.parse(JSON.stringify(probedServer)),{type:'sshfs',host:'server',port:22},'SSH reachability sends the endpoint without credentials');
document.getElementById('nPort').value='';
assert.equal(context.curNetLoc().port,22,'An empty SSH port uses 22');
document.getElementById('nType').value='smb';
context.changeNetworkProtocol();
assert.equal(document.getElementById('nPort').value,'445','Switching back to SMB restores port 445');
assert.equal(document.getElementById('netDomain').hidden,false);
assert.equal(document.getElementById('netDiscover').hidden,false);

resetNetworkDialog({nType:'sshfs',nUser:''});
let sshEnumerationRequests=0;
api.netEnumShares=async()=>{sshEnumerationRequests++;return {ok:1,shares:['.','/']};};
await context.pickShares();
assert.equal(sshEnumerationRequests,0,'SSH requires a username before contacting the backend');
assert.match(document.getElementById('netStatus').textContent,/usuario SSH/);
for(const port of ['0','65536','2.5','invalid']){
  resetNetworkDialog({nType:'sshfs',nPort:port});
  await context.pickShares();
  assert.equal(sshEnumerationRequests,0,'Invalid ports must not reach the backend');
  assert.match(document.getElementById('netStatus').textContent,/puerto/);
}

const hostileSshFolder='/quotes\'\"><img data-evil src=x>';
const sshFolders=['.','/',hostileSshFolder];
for(const [shareIndex,share] of sshFolders.entries()){
  resetNetworkDialog({nType:'sshfs',nName:'',nPass:''});
  let sshEnumeration;
  api.netEnumShares=async loc=>{sshEnumeration=JSON.parse(JSON.stringify(loc));return {ok:1,shares:sshFolders};};
  const before=mountRequests.length;
  await context.pickShares();
  assert.equal(sshEnumeration.type,'sshfs');
  assert.equal(sshEnumeration.pass,'','An empty password must allow SSH key or agent authentication');
  assert.equal(sshEnumeration.domain,'','SMB domains must not leak into SSH requests');
  assert.equal(mountRequests.length,before,'SSH enumeration must not mount automatically');
  const markup=document.getElementById('netShares').innerHTML;
  assert.match(markup,/Carpeta personal/,'Home must have a readable label');
  assert.match(markup,/Raíz del servidor/,'Root must have a readable label');
  assert(!markup.includes('<img data-evil'),'SSH folder labels must escape markup');
  assert(markup.includes('&lt;img data-evil'),'Hostile SSH folder markup must remain escaped text');
  await context.useShare(shareIndex);
  assert.equal(mountRequests.at(-1).share,share,'Friendly labels must preserve the actual remote path');
  assert.equal(mountRequests.at(-1).pass,'','Mounting with SSH keys must not require a password');
  const saved=networkSaved.locations.find(loc=>loc.type==='sshfs'&&loc.share===share);
  assert(saved,'The selected SSH path must be bookmarked');
  assert.equal(saved.name,share==='.'?'Carpeta personal':share==='/'?'Raíz del servidor':share);
  assert(!Object.hasOwn(saved,'pass'),'SSH bookmarks must exclude even empty passwords');
}
resetNetworkDialog({nType:'sshfs',nPass:'ssh-fixture-password'});
api.netEnumShares=async()=>({ok:1,shares:['.']});
await context.pickShares();
await context.useShare(0);
assert(!JSON.stringify(networkSaved).includes('ssh-fixture-password'),'SSH passwords must never enter saved JSON');
assert.equal(document.getElementById('nPass').value,'','A successful SSH connection clears the password input');

// A new host key is trusted only after the visible fingerprint is explicitly accepted.
const hostKeyChallenge={ok:0,code:'hostkey',host:'server',port:22,keyType:'ssh-ed25519',fingerprint:'SHA256:fixture-fingerprint',trustToken:'fixture-one-time-token'};
let trustRequests=[],hostKeyAttempts=0,confirmationMessages=[];
api.netTrustHost=async loc=>{trustRequests.push(JSON.parse(JSON.stringify(loc)));return {ok:1};};
const challengeEnumeration=async()=>{hostKeyAttempts++;return {...hostKeyChallenge};};
function resetHostKeyDialog(){
  resetNetworkDialog({nType:'sshfs',nPass:'ssh-trust-password'});
  trustRequests=[];hostKeyAttempts=0;confirmationMessages=[];
  api.netEnumShares=challengeEnumeration;
}
resetHostKeyDialog();
context.uiConfirm=async(message,options)=>{confirmationMessages.push({message,options});return false;};
await context.pickShares();
assert.equal(hostKeyAttempts,1);
assert.equal(confirmationMessages.length,1);
assert.deepEqual(trustRequests,[],'Declining a host key must not write trust');
assert.deepEqual(listedShares(),[],'Declining trust must not expose folder choices');

resetHostKeyDialog();
let acceptFingerprint;
context.uiConfirm=(message,options)=>{confirmationMessages.push({message,options});return new Promise(resolve=>{acceptFingerprint=resolve;});};
api.netEnumShares=async loc=>{hostKeyAttempts++;return hostKeyAttempts===1?{...hostKeyChallenge}:{ok:1,shares:['.']};};
const waitingForTrust=context.pickShares();
await new Promise(resolve=>setImmediate(resolve));
assert.equal(confirmationMessages.length,1);
assert.match(confirmationMessages[0].message,/server:22/);
assert.match(confirmationMessages[0].message,/ssh-ed25519/);
assert(confirmationMessages[0].message.includes(hostKeyChallenge.fingerprint),'The exact fingerprint must be visible before acceptance');
assert.deepEqual(trustRequests,[],'Displaying the fingerprint does not authorize trust');
assert.equal(hostKeyAttempts,1,'Do not retry while the confirmation is pending');
acceptFingerprint(true);
await waitingForTrust;
assert.deepEqual(trustRequests,[{type:'sshfs',host:'server',port:22,trustToken:'fixture-one-time-token'}],'Trust must use exactly the challenged endpoint and token without credentials');
assert.equal(hostKeyAttempts,2,'Accepting a fingerprint retries the original operation once');
assert.deepEqual(listedShares(),['.']);
assert(!JSON.stringify(networkSaved).includes('ssh-trust-password'));

resetHostKeyDialog();
context.uiConfirm=async()=>{confirmationMessages.push('accepted');return true;};
await context.pickShares();
assert.equal(hostKeyAttempts,2,'A repeated host-key challenge must not create a trust retry loop');
assert.equal(confirmationMessages.length,1);
assert.equal(trustRequests.length,1);
assert.deepEqual(listedShares(),[]);

resetHostKeyDialog();
api.netEnumShares=async()=>({ok:0,code:'hostkeychanged',error:'Changed SSH key blocked'});
await context.pickShares();
assert.equal(confirmationMessages.length,0,'Changed host keys must never receive an accept-new-key prompt');
assert.deepEqual(trustRequests,[]);
assert.match(document.getElementById('netStatus').textContent,/Changed SSH key blocked/);

for(const challenge of [
  {...hostKeyChallenge,host:'different-server'},
  {...hostKeyChallenge,port:2222},
  {...hostKeyChallenge,trustToken:''},
  {...hostKeyChallenge,fingerprint:''},
]){
  resetHostKeyDialog();
  api.netEnumShares=async()=>challenge;
  context.uiConfirm=async()=>{confirmationMessages.push('unexpected');return true;};
  await context.pickShares();
  assert.deepEqual(confirmationMessages,[],'Incomplete or mismatched host challenges must not ask for trust');
  assert.deepEqual(trustRequests,[],'Only the challenged endpoint may be trusted');
}
for(const [enteredHost,canonicalHost] of [['SERVER','server'],['[0:0:0:0:0:0:0:1]','::1']]){
  resetHostKeyDialog();
  document.getElementById('nHost').value=enteredHost;
  api.netEnumShares=async()=>{hostKeyAttempts++;return hostKeyAttempts===1?{...hostKeyChallenge,host:canonicalHost}:{ok:1,shares:['.']};};
  context.uiConfirm=async()=>true;
  await context.pickShares();
  assert.equal(trustRequests.length,1,'Equivalent hostname and IPv6 spellings must accept the same challenge');
  assert.equal(trustRequests[0].host,enteredHost);
  assert.equal(hostKeyAttempts,2);
}

resetHostKeyDialog();
context.uiConfirm=async()=>true;
let finishTrustWrite;
api.netTrustHost=()=>new Promise(resolve=>{finishTrustWrite=resolve;});
const pendingTrustWrite=context.pickShares();
await new Promise(resolve=>setImmediate(resolve));
assert.equal(typeof finishTrustWrite,'function');
document.getElementById('nPass').value='replacement-after-trust';
context.invalidateNetworkShares();
finishTrustWrite({ok:1});
await pendingTrustWrite;
assert.equal(hostKeyAttempts,1,'Changes while trust is being written must prevent a retry with stale credentials');
assert.deepEqual(listedShares(),[]);
api.netTrustHost=async loc=>{trustRequests.push(JSON.parse(JSON.stringify(loc)));return {ok:1};};

// A key discovered during the chosen folder's mount uses the same explicit trust flow.
resetHostKeyDialog();
api.netEnumShares=async()=>({ok:1,shares:['/']});
await context.pickShares();
const successfulMount=api.netMount,mountChallenges=[];
api.netMount=async loc=>{mountChallenges.push(JSON.parse(JSON.stringify(loc)));return mountChallenges.length===1?{...hostKeyChallenge}:successfulMount(loc);};
context.uiConfirm=async message=>{confirmationMessages.push(message);return true;};
await context.useShare(0);
assert.equal(confirmationMessages.length,1);
assert.equal(trustRequests.length,1);
assert.equal(mountChallenges.length,2,'Trust retries the selected mount once');
assert(mountChallenges.every(loc=>loc.type==='sshfs'&&loc.share==='/'&&loc.pass==='ssh-trust-password'),'The selected path and credentials survive only in the pending mount request');
assert(!JSON.stringify(networkSaved).includes('ssh-trust-password'),'Trusted mounts must also exclude passwords from saved configuration');
api.netMount=successfulMount;

for(const mutation of ['protocol','password','host','port','close']){
  resetHostKeyDialog();
  let finishConfirmation;
  context.uiConfirm=()=>new Promise(resolve=>{finishConfirmation=resolve;});
  const pending=context.pickShares();
  await new Promise(resolve=>setImmediate(resolve));
  assert.equal(typeof finishConfirmation,'function');
  if(mutation==='protocol'){document.getElementById('nType').value='smb';context.changeNetworkProtocol();}
  else if(mutation==='close'){context.clsMod();resetNetworkDialog({nType:'sshfs',nHost:'replacement-server'});}
  else {document.getElementById({password:'nPass',host:'nHost',port:'nPort'}[mutation]).value={password:'replacement-password',host:'replacement-server',port:'2222'}[mutation];context.invalidateNetworkShares();}
  finishConfirmation(true);
  await pending;
  assert.deepEqual(trustRequests,[],`${mutation} changes during confirmation must cancel trust`);
  assert.equal(hostKeyAttempts,1,`${mutation} changes during confirmation must not retry`);
  assert.deepEqual(listedShares(),[],`${mutation} changes must not restore stale folders`);
}

for(const mutation of ['protocol','password','close']){
  resetHostKeyDialog();
  let finishChallenge;
  api.netEnumShares=()=>{hostKeyAttempts++;return new Promise(resolve=>{finishChallenge=resolve;});};
  context.uiConfirm=async()=>{confirmationMessages.push('unexpected');return true;};
  const pending=context.pickShares();
  if(mutation==='protocol'){document.getElementById('nType').value='smb';context.changeNetworkProtocol();}
  else if(mutation==='close'){context.clsMod();resetNetworkDialog({nType:'sshfs',nHost:'replacement-server'});}
  else {document.getElementById('nPass').value='replacement-password';context.invalidateNetworkShares();}
  finishChallenge({...hostKeyChallenge});
  await pending;
  assert.deepEqual(confirmationMessages,[],`A late host-key response after ${mutation} must not prompt`);
  assert.deepEqual(trustRequests,[]);
  assert.deepEqual(listedShares(),[]);
}
context.uiConfirm=async()=>true;

let clipboard={paths:['/a','/b','/c'],action:'cut'},trashed=[],transferRequests=[];
api.clipGet=async()=>clipboard;
api.clipSet=async value=>{clipboard=value;return {ok:1};};
api.smartCopy=async()=>{throw Error('UI must use the queue');};
api.moveTo=async()=>{throw Error('UI must use the queue');};
api.trash=async path=>{trashed.push(path);return path==='/a'?{ok:1}:{ok:0,error:'trash failed'};};
context.Transfers.start=async(sources,destination,action='copy')=>{transferRequests.push(JSON.parse(JSON.stringify({sources,destination,action})));};
vm.runInContext('tabs=[];addEntries=async()=>{};',context);
await context.pasteHere();
assert.deepEqual(transferRequests[0],{sources:['/a','/b','/c'],destination:'/dest',action:'move'});
assert.deepEqual(trashed,[],'Cut must never trash originals');
assert.deepEqual(Array.from(clipboard.paths),['/a','/b','/c'],'Queued cut keeps all originals until confirmed');
await context.applyTransferResult({ok:1,source:'/a',target:'/dest/a (2)',action:'moved',sourceRetained:false});
await context.applyTransferResult({ok:1,source:'/b',target:'/dest/b',action:'moved',sourceRetained:true});
assert.deepEqual(Array.from(clipboard.paths),['/b','/c'],'Only successfully retired sources leave clipboard');
clipboard={paths:['/a'],action:'copy'};
await context.pasteHere();
assert.equal(transferRequests.at(-1).action,'copy');
vm.runInContext(`
  tabs=[{id:1,path:'/source',entries:[{name:'a',path:'/source/a'}],sel:new Set(['/source/a'])},{id:2,path:'/target'}];
  panes=[{tabId:1},{tabId:2}];loadDirInto=async()=>{};
  document.elementFromPoint=()=>({closest:selector=>selector==='[data-isdir="1"]'?{getAttribute:()=>'/target'}:null});
  globalThis.startTestDrag=()=>{dragState={srcPath:'/source/a',srcName:'a',srcPaneIdx:0,active:true,dropTile:{getAttribute:()=>'/target'}};};
`,context);
context.startTestDrag();await documentListeners.get('mouseup')[0]({ctrlKey:false});
assert.deepEqual(transferRequests.at(-1),{sources:['/source/a'],destination:'/target',action:'move'});
assert.deepEqual(trashed,[],'Internal drag move must not trash the source');
context.startTestDrag();await documentListeners.get('mouseup')[0]({ctrlKey:true});
assert.equal(transferRequests.at(-1).action,'copy','Ctrl-drag routes to copy queue');

let added=0;
context.uiPrompt=async()=> 'new folder';
api.mkdir=async()=>({ok:0,error:'denied'});
context.recordAdd=()=>added++;
vm.runInContext('addEntries=async()=>recordAdd();',context);
await context.newFolder();
assert.equal(added,0,'Failed mkdir must not add a folder');
context.uiConfirm=async()=>false;
let cancelledTrashCalls=0;api.trash=async()=>{cancelledTrashCalls++;return {ok:1};};
await context.deleteSel();
assert.equal(cancelledTrashCalls,0,'Cancel must not trash any files');
context.uiPrompt=async()=>null;
let cancelledMkdirCalls=0;api.mkdir=async()=>{cancelledMkdirCalls++;return {ok:1};};
await context.newFolder();
assert.equal(cancelledMkdirCalls,0,'Cancel must not create a directory');

// Both renderers must share the same escaping behavior.
const photoContext=vm.createContext({...context,window:null});photoContext.window=photoContext;
vm.runInContext(scriptOf('photos.html').replace('init().catch(showAppError);',''),photoContext);
for(const value of hostileNames)assert.equal(photoContext.esc(value),context.esc(value));
let observerCallback, thumbRequests=0;
const galleryImage={...element(),dataset:{gpath:'/visible.jpg'},removeAttribute(name){if(name==='src')delete this.src;}};
photoContext.document.querySelectorAll=()=>[galleryImage];
photoContext.IntersectionObserver=class {constructor(cb){observerCallback=cb;}observe(){}disconnect(){}};
api.getThumb=async()=>{thumbRequests++;return 'data:image/jpeg;base64,AA==';};
photoContext.loadGalThumbs();
assert.equal(thumbRequests,0,'Gallery must not fetch offscreen images');
observerCallback([{target:galleryImage,isIntersecting:true}]);
await new Promise(resolve=>setImmediate(resolve));
assert.equal(thumbRequests,1);
assert(galleryImage.src,'Visible gallery images should load');
observerCallback([{target:galleryImage,isIntersecting:false}]);
assert.equal(galleryImage.src,undefined,'Offscreen gallery image data must be released');
observerCallback([{target:galleryImage,isIntersecting:true}]);
assert.equal(thumbRequests,1,'Returning to a cached image should not decode again');

// An unsupported file must replace the old pixels with its own visible error.
let closedBitmaps=0,clearedCanvases=0,paintedImages=0;
const canvasClasses=new Set(),gifClasses=new Set();
photoContext.fixtureBM={close(){closedBitmaps++;}};
photoContext.fixtureCanvas={width:640,height:480,classList:{add:name=>canvasClasses.add(name),remove:name=>canvasClasses.delete(name)}};
photoContext.fixtureContext={clearRect(){clearedCanvases++;}};
photoContext.fixtureGif={src:'data:image/gif;base64,old',classList:{add:name=>gifClasses.add(name),remove:name=>gifClasses.delete(name)},removeAttribute(name){if(name==='src')delete this.src;}};
photoContext.Blob=Blob;photoContext.recordPaint=()=>paintedImages++;
vm.runInContext(`
  images=[{path:'/old.jpg',name:'old.jpg',ext:'jpg'},{path:'/unsupported.svg',name:'unsupported.svg',ext:'svg'}];
  liveBM=fixtureBM;vcanvas=fixtureCanvas;vctx=fixtureContext;gifImg=fixtureGif;
  updUI=()=>{};scheduleFilm=()=>{};preloadNear=()=>{};fitCanvas=()=>true;drawBM=()=>recordPaint();
`,photoContext);
api.imageBytes=async()=>({ok:0,error:'Unsupported format: svg'});
await photoContext.display(1);
assert.equal(closedBitmaps,1,'Failed image must release the previous bitmap');
assert.equal(vm.runInContext('liveBM',photoContext),null);
assert.equal(clearedCanvases,1,'Failed image must clear the previous canvas pixels');
assert(canvasClasses.has('hid'),'Canvas must hide the previous picture after failure');
assert.equal(photoContext.fixtureGif.src,undefined,'Failed image must release any previous GIF');
assert.equal(elements.get('vbg').style.backgroundImage,'none','Failed image must clear the previous backdrop');
assert.equal(elements.get('viewerError').hidden,false,'Decoder errors must be visible inside the viewer');
assert.match(elements.get('viewerError').textContent,/unsupported\.svg.*Unsupported format: svg/);
api.imageBytes=async()=>{throw new Error('Read denied');};
await photoContext.display(1);
assert.match(elements.get('viewerError').textContent,/Read denied/,'Rejected image reads must also be visible');
api.imageBytes=async()=>({ok:1,buf:new Uint8Array([1]),mime:'image/jpeg'});
photoContext.createImageBitmap=async()=>({width:1,height:1,close(){}});
await photoContext.display(0);
assert.equal(elements.get('viewerError').hidden,true,'A valid image must clear the previous error');
assert(!canvasClasses.has('hid'),'A valid image must restore the canvas');
assert.equal(paintedImages,1,'A valid image should render normally after a failed one');

// Leaving the viewer during a decode must not resurrect an invisible bitmap or animation.
let finishBackgroundRead,discardedBackgroundBitmap=0;
api.imageBytes=()=>new Promise(resolve=>{finishBackgroundRead=resolve;});
photoContext.createImageBitmap=async()=>({width:2,height:2,close(){discardedBackgroundBitmap++;}});
vm.runInContext("mode='viewer';renderBar=()=>{};updStat=()=>{};",photoContext);
const pendingPhoto=photoContext.display(0);
await new Promise(resolve=>setImmediate(resolve));
photoContext.toGallery();
finishBackgroundRead({ok:1,buf:new Uint8Array([1]),mime:'image/jpeg'});
await pendingPhoto;
assert.equal(vm.runInContext('liveBM',photoContext),null,'A late decoder must not restore hidden pixels');
assert.equal(discardedBackgroundBitmap,1,'A bitmap decoded after leaving Photos must be released');

// Photos can offer permanent deletion only after SMB reports an unavailable trash.
vm.runInContext(read('frontend/dialogs.js'),photoContext);
vm.runInContext("mode='viewer';vi=0;display=()=>{};",photoContext);
const photoDeleteRequests=[];
api.trash=async()=>({ok:0,code:'trash-unavailable',error:'Este recurso SMB no admite la papelera de Tanatl.'});
api.permanentDelete=async(path,options)=>{photoDeleteRequests.push({path,confirm:options.confirm});return {ok:1};};
photoContext.uiConfirm=async message=>{assert.match(message,/no admite la papelera/);return false;};
await photoContext.deleteCurrent();
assert.deepEqual(photoDeleteRequests,[],'Cancelling deletion in Photos must preserve the file');
assert.equal(vm.runInContext('images[0].path',photoContext),'/old.jpg');
photoContext.uiConfirm=async()=>true;
await photoContext.deleteCurrent();
assert.deepEqual(photoDeleteRequests,[{path:'/old.jpg',confirm:true}]);
assert.equal(vm.runInContext('images[0].path',photoContext),'/unsupported.svg');

// Exercise actual dialog lifecycle and queuing without a browser dependency.
const modalDocument={activeElement:null};
function modalElement(tag){
  const node={tag,children:[],handlers:{},isConnected:true,
    setAttribute(name,value){this[name]=value;},
    append(...children){for(const child of children){child.parent=this;this.children.push(child);}},
    addEventListener(name,fn){this.handlers[name]=fn;},
    focus(){modalDocument.activeElement=this;},select(){this.selected=true;},
    showModal(){this.open=true;},close(){this.open=false;},
    remove(){this.isConnected=false;this.parent.children=this.parent.children.filter(child=>child!==this);},
    reportValidity(){return true;},
  };return node;
}
modalDocument.createElement=modalElement;modalDocument.body=modalElement('body');
const priorFocus=modalElement('button');priorFocus.focus();
const dialogContext=vm.createContext({document:modalDocument});dialogContext.window=dialogContext;
vm.runInContext(read('frontend/dialogs.js'),dialogContext);
const inputResult=dialogContext.uiPrompt('<img src=x onerror=bad()>',`quotes'\"<>&`,{title:'Safe title'});
await new Promise(resolve=>setImmediate(resolve));
let dialog=modalDocument.body.children[0],form=dialog.children[0];
assert.equal(dialog['aria-labelledby'],'ui-dialog-title');
assert.equal(form.children[1].textContent,'<img src=x onerror=bad()>','Dialog messages must be plain text');
assert.equal(modalDocument.activeElement.tag,'input','Prompt must focus its input');
assert(modalDocument.activeElement.selected,'Prompt must select the existing name');
modalDocument.activeElement.value='new\nfolder';
form.handlers.submit({preventDefault(){}});
assert.equal(await inputResult,'new\nfolder');
assert.equal(modalDocument.activeElement,priorFocus,'Closing must restore prior focus');
const cancelResult=dialogContext.uiConfirm('Trash?');
const queuedResult=dialogContext.uiAlert('Queued information');
await new Promise(resolve=>setImmediate(resolve));
assert.equal(modalDocument.body.children.length,1,'Only one modal may be active');
dialog=modalDocument.body.children[0];
dialog.handlers.cancel({preventDefault(){}});
assert.equal(await cancelResult,false,'Escape must cancel confirmation');
await new Promise(resolve=>setImmediate(resolve));
dialog=modalDocument.body.children[0];
assert.equal(dialog.children[0].children[1].textContent,'Queued information');
dialog.children[0].handlers.submit({preventDefault(){}});
await queuedResult;
assert.equal(modalDocument.body.children.length,0);
// Error notices close by themselves, but not while the pointer rests on them.
{
  const timers=[];let removed=0,hover=false,banner=null;
  const notice=()=>({style:{},setAttribute(){},append(...children){this.children=children;},get lastChild(){return this.children.at(-1);},remove(){removed++;},matches:()=>hover});
  const noticeDocument={getElementById:id=>id==='app-error'&&!removed?banner:null,createElement:()=>{const el=notice();banner??=el;return el;},body:{append(){}}};
  const noticeContext=vm.createContext({document:noticeDocument,console:{...console,error(){}},setTimeout:(fn,ms)=>{timers.push({fn,ms});return timers.length;},clearTimeout(){},addEventListener(){},location:{search:''},
    __TAURI__:{core:{invoke:async()=>({ok:1})},event:{listen:async()=>()=>{}}}});
  noticeContext.window=noticeContext;
  vm.runInContext(read('frontend/bridge.js'),noticeContext);
  noticeContext.showAppError('Falló');
  assert.equal(timers.at(-1).ms,12000,'An error notice closes after a while');
  hover=true;timers.at(-1).fn();
  assert.equal(removed,0,'A notice under the pointer stays open');
  hover=false;timers.at(-1).fn();
  assert.equal(removed,1,'The notice closes once the pointer leaves');
}
console.log(`Frontend verified: 2 inline scripts, bridge parity (${preloadMethods.length} methods), safe filenames/dialogs, bounded caches, lazy gallery, decoder failures/recovery/cancellation, session ordering, thumbnail cancellation, move routing, partial trash/cut/permanent-delete failures, network password exclusion, discovery/server/port selection, SMB/SSH folder browsing, key authentication, explicit fingerprint trust and stale-request cancellation.`);
