import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import vm from 'node:vm';

const root = new URL('../', import.meta.url);
const read = name => readFileSync(new URL(name, root), 'utf8');
const scriptOf = name => [...read(`frontend/${name}`).matchAll(/<script\b([^>]*)>([\s\S]*?)<\/script>/g)].filter(match => !match[1].includes('src=')).map(match => match[2]).join('\n');
for (const name of ['explorer.html', 'photos.html']) new vm.Script(scriptOf(name), { filename:name });
new vm.Script(read('frontend/bridge.js'), { filename:'bridge.js' });
new vm.Script(read('frontend/dialogs.js'), { filename:'dialogs.js' });
for(const name of ['explorer.html','photos.html'])assert(!/\b(?:prompt|confirm|alert)\(/.test(scriptOf(name)),`${name} must use asynchronous app dialogs`);

const events = new Map();
const calls = [];
let closeHandler, closed = 0, saves = 0;
const element = () => ({ addEventListener(){}, classList:{ add(){}, remove(){}, toggle(){} }, style:{}, dataset:{}, focus(){}, append(){}, setAttribute(){}, querySelectorAll:()=>[], querySelector:()=>null });
const elements = new Map();
const documentListeners = new Map();
const document = { addEventListener(name,cb){if(!documentListeners.has(name))documentListeners.set(name,[]);documentListeners.get(name).push(cb);}, getElementById(id){ if (!elements.has(id)) elements.set(id, element()); return elements.get(id); }, querySelectorAll:()=>[], querySelector:()=>null, createElement:element, body:element() };
const nativeWindow = {
  async minimize(){}, async toggleMaximize(){}, async isFullscreen(){return false;}, async setFullscreen(){},
  async onResized(){}, async startDragging(){}, async onDragDropEvent(){},
  async onCloseRequested(cb){closeHandler=cb;},
  async close(){const event={preventDefault(){this.prevented=true;}}; await closeHandler(event); if(!event.prevented)closed++;},
};
let nativeFailure=false;
const context = vm.createContext({ console:{...console,warn(){}}, document, Uint8Array, URLSearchParams, location:{ search:'' }, atob:data=>Buffer.from(data,'base64').toString('binary'),
  addEventListener(){}, setInterval(){}, setTimeout(){}, clearTimeout(){}, showAppError(){},
  confirm:()=>true, prompt:()=>null, alert(){},
  __TAURI__:{ core:{ async invoke(command, payload){ calls.push({command,payload}); if(nativeFailure)return {ok:0,error:'native failure'}; if(payload?.method==='imageBytes')return {ok:1,base64:'YWJj',mime:'image/jpeg'}; return {ok:1}; } }, event:{ async listen(name, cb){events.set(name,cb); return ()=>{};} }, window:{getCurrentWindow:()=>nativeWindow} },
});
context.window=context;
vm.runInContext(read('frontend/bridge.js'), context);
const api=context.api;
const cache=context.createUrlCache(2,6);
cache.a='aaa';cache.b='bbb';cache.c='cc';
assert.equal(cache.a,undefined,'Cache must evict the oldest URL');
assert.equal(cache.b,'bbb');
cache.tooLarge='0123456';
assert.equal(cache.tooLarge,undefined,'Oversized URLs must not bypass the byte budget');
delete cache.b;cache.d='dddd';
assert.equal(cache.c,'cc');assert.equal(cache.d,'dddd');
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
api.beforeClose(async()=>{saves++;});
await api.winClose();
assert.equal(saves,1,'OS close must await session save');
assert.equal(closed,1,'OS close should resume exactly once after save');

// Execute renderers without starting the app, so real action functions can be exercised.
context.uiConfirm=async()=>true;context.uiPrompt=async()=>null;context.uiAlert=async()=>{};context.showAppError=()=>{};
let rendererCloseSave;
api.beforeClose=callback=>{rendererCloseSave=callback;};
vm.runInContext(scriptOf('explorer.html').replace('init().catch(showAppError);',''),context);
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
  globalThis.testTab={path:'/dest',entries:[{name:'a',path:'/a'},{name:'b',path:'/b'}],sel:new Set(['a','b'])};
  ct=()=>testTab;dropEntries=names=>{testTab.entries=testTab.entries.filter(e=>!names.includes(e.name));};
`,context);
api.trash=async path=>path==='/a'?{ok:1}:{ok:0,error:'denied'};
await context.deleteSel();
assert.deepEqual(Array.from(context.testTab.entries,e=>e.name),['b'],'Failed trash must remain visible');
assert.deepEqual(Array.from(context.testTab.sel),['b'],'Failed trash must remain selected');

vm.runInContext("testTab.entries=[{name:'a',path:'/a'},{name:'b',path:'/b'}];testTab.sel=new Set(['a','b']);",context);
let permanentRequests=[];
api.permanentDelete=async(path,options)=>{permanentRequests.push({path,confirm:options.confirm});return path==='/a'?{ok:1}:{ok:0,error:'denied'};};
context.uiConfirm=async()=>false;
await context.permDeleteSel();
assert.equal(permanentRequests.length,0,'Cancelled permanent deletion never reaches the backend');
context.uiConfirm=async(message)=>{assert.match(message,/cannot be undone/);return true;};
await context.permDeleteSel();
assert.deepEqual(permanentRequests,[{path:'/a',confirm:true},{path:'/b',confirm:true}]);
assert.deepEqual(Array.from(context.testTab.entries,e=>e.name),['b'],'Failed permanent deletion must remain visible');
assert.deepEqual(Array.from(context.testTab.sel),['b'],'Failed permanent deletion must remain selected');
context.uiConfirm=async()=>true;

// Credentials enumerate folders first; only the chosen folder is mounted and persisted.
function resetNetworkDialog(values={}){
  context.showNetDlg();
  elements.set('netStatus',element());elements.set('netShares',{...element(),innerHTML:''});
  for(const [id,value] of Object.entries({nType:'smb',nName:'Test NAS',nHost:'server',nDomain:'WORKGROUP',nUser:'fixture',nPass:'fixture-only-password',...values}))document.getElementById(id).value=value;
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
assert(!document.getElementById('netShares').innerHTML.includes('<img'),'Folder names cannot inject markup');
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
for(const [field,value] of Object.entries({nHost:'another-server',nUser:'another-user',nDomain:'OTHERGROUP',nPass:'another-password'})){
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

let clipboard={paths:['/a','/b','/c'],action:'cut'}, trashed=[],movedPaths=[],copyRequests=0;
api.clipGet=async()=>clipboard;
api.clipSet=async value=>{clipboard=value;return {ok:1};};
api.smartCopy=async()=>{copyRequests++;return {ok:1};};
api.moveTo=async path=>{movedPaths.push(path);return path==='/a'?{ok:1,action:'kept_both',newName:'a (2)'}:{ok:0,error:'move failed'};};
api.trash=async path=>{trashed.push(path);return path==='/a'?{ok:1}:{ok:0,error:'trash failed'};};
vm.runInContext('tabs=[];',context);
vm.runInContext('addEntries=async()=>{};',context);
await context.pasteHere();
assert.deepEqual(movedPaths,['/a','/b','/c'],'Cut must use the atomic move command');
assert.equal(copyRequests,0,'Cut must not copy before moving');
assert.deepEqual(trashed,[],'Cut must never trash originals');
assert.deepEqual(Array.from(clipboard.paths),['/b','/c'],'Failed cut operations must remain on clipboard');
clipboard={paths:['/a'],action:'copy'};movedPaths=[];
await context.pasteHere();
assert.equal(copyRequests,1,'Copy must retain smartCopy behavior');
assert.deepEqual(movedPaths,[],'Copy must never invoke moveTo');
vm.runInContext(`
  tabs=[{id:1,path:'/source',entries:[{name:'a',path:'/source/a'}],sel:new Set(['a'])},{id:2,path:'/target'}];
  panes=[{tabId:1},{tabId:2}];loadDirInto=async()=>{};
  globalThis.startTestDrag=()=>{dragState={srcPath:'/source/a',srcName:'a',srcPaneIdx:0,active:true,dropTile:{getAttribute:()=>'/target'}};};
`,context);
context.startTestDrag();
await documentListeners.get('mouseup')[0]({ctrlKey:false});
assert.deepEqual(movedPaths,['/source/a'],'Internal drag move must use moveTo');
assert.equal(copyRequests,1,'Internal drag move must not copy the source');
assert.deepEqual(trashed,[],'Internal drag move must not trash the source');
context.startTestDrag();
await documentListeners.get('mouseup')[0]({ctrlKey:true});
assert.equal(copyRequests,2,'Ctrl-drag must use smartCopy');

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
console.log(`Frontend verified: 2 inline scripts, bridge parity (${preloadMethods.length} methods), safe filenames/dialogs, bounded caches, lazy gallery, decoder failures/recovery/cancellation, session ordering, thumbnail cancellation, move routing, partial trash/cut/permanent-delete failures, SMB password exclusion, discovery errors, server/port selection and shared-folder browsing/mounting.`);
