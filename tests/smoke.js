// Actual WebKit/Tauri integration checks, injected only in an opted-in debug build.
(async () => {
  const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));
  if (window.__TAURI__.window.getCurrentWindow().label !== 'main') {
    try {
      for (let i=0; i<150 && (typeof liveBM === 'undefined' || !liveBM); i++) await sleep(100);
      if (!liveBM || !document.querySelector('#vcanvas')?.width) throw Error('Photos canvas did not decode');
      if (getComputedStyle(document.querySelector('.vtop > div:last-child')).display !== 'flex') throw Error('Photos toolbar layout blocked by CSP');
      await display(1);
      if (liveBM || document.querySelector('#viewerError')?.hidden) throw Error('Unsupported photo retained old pixels');
      await display(0);
      if (!liveBM) throw Error('Photos did not recover from unsupported format');
      await window.__TAURI__.event.emitTo('main','smoke-photo',{ok:true,width:liveBM.width});
      await window.__TAURI__.window.getCurrentWindow().close();
    } catch(error) { await window.__TAURI__.event.emitTo('main','smoke-photo',{ok:false,error:String(error)}); }
    return;
  }
  const results = [];
  try {
    for (let i = 0; i < 100 && (!window.api || typeof ct !== 'function' || !ct()?.entries?.length); i++) await sleep(100);
    const root = await api.homedir();
    function check(name, ok) { if (!ok) throw Error(name); results.push(name); }
    check('Rust IPC lists real fixture files', ct().entries.some(e => e.name === 'hello.txt'));
    check('Webview does not run Electron or Node', !window.require && !!window.__TAURI__);
    const r = await api.readdir(root);
    check('Directory metadata', r.ok && r.entries.find(e => e.name === 'hello.txt')?.size === 12);
    document.querySelector('.vt button:nth-child(2)').click(); await sleep(100);
    check('Toolbar click works under shipped CSP', ct().vm==='list');
    document.querySelector('.vt button:first-child').click(); await sleep(100);
    check('Names cannot inject HTML', !window.__injected && !document.querySelector('img[data-evil]'));
    const dialogWork = newFolder();
    await sleep(100);
    document.querySelector('#ui-dialog-input').value='Desde la interfaz';
    document.querySelector('.ui-dialog-accept').click();
    await dialogWork;
    check('Themed dialog creates a real folder', (await api.stat(root+'/Desde la interfaz')).stats?.isDirectory === true);
    for (const theme of ['light','dark','dvg']) {
      await setTheme(theme);
      check('Theme '+theme+' applies and persists', settings.theme===theme && (await api.loadCfg('settings',{})).theme===theme);
    }
    check('Create directory', (await api.mkdir(root + '/created')).ok === 1);
    const copy = await api.smartCopy(root + '/hello.txt', root + '/created');
    check('Copy file', copy.ok === 1);
    const both = await api.smartCopy(root + '/hello.txt', root + '/created');
    check('Collision keeps both', both.ok === 1 && both.action === 'kept_both');
    check('Rename copied file', (await api.smartRename(root + '/created/hello.txt', 'renamed.txt')).ok === 1);
    check('Refuse traversal rename', (await api.smartRename(root + '/created/renamed.txt', '../escaped.txt')).ok === 0);
    await api.mkdir(root+'/moved');
    check('Atomic move succeeds', (await api.moveTo(root+'/created/'+both.newName,root+'/moved')).ok === 1);
    check('Move relocates rather than duplicates', (await api.stat(root+'/created/'+both.newName)).ok===0 && (await api.stat(root+'/moved/'+both.newName)).ok===1);
    const thumb = await api.getThumb(root + '/sample.png');
    check('Rust generates thumbnail', typeof thumb === 'string' && thumb.startsWith('data:image/'));
    const bytes = await api.imageBytes(root + '/sample.png');
    check('Photo bytes decode in WebKit', bytes.ok === 1 && (await createImageBitmap(new Blob([bytes.buf]))).width > 0);
    await api.saveCfg('smoke', {text:'carmín', theme:'dvg'});
    check('Configuration persists', (await api.loadCfg('smoke', {})).text === 'carmín');
    const first = tabs.length; addTab(root + '/created'); await sleep(350);
    check('Tabs navigate', tabs.length === first + 1 && ct().path === root + '/created');
    ct().sel=new Set(['renamed.txt']);
    const deletion=deleteSel(); await sleep(100);
    document.querySelector('.ui-dialog-accept').click(); await deletion;
    check('Confirmed trash updates the real directory', !(await api.readdir(root+'/created')).entries.some(e=>e.name==='renamed.txt'));
    await saveSession();
    check('Session saves', (await api.sessionLoad()).tabs.length === tabs.length);
    await new Promise((resolve, reject) => {
      const timer = setTimeout(() => reject(Error('Recursive search timed out')), 10000);
      let seen = false;
      api.onSearchResult(m => { if (m.id === 987) seen ||= m.items.some(e => e.name === 'needle.txt'); });
      api.onSearchDone(m => { if (m.id === 987) { clearTimeout(timer); seen ? resolve() : reject(Error('Recursive search missing result')); } });
      api.searchStart(987, root, 'needle', {maxResults:100,maxDepth:8});
    });
    check('Recursive search streams results', true);
    await new Promise(async (resolve, reject) => {
      const timer = setTimeout(() => reject(Error('Photos window timed out')), 20000);
      const unlisten = await window.__TAURI__.event.listen('smoke-photo', event => {
        clearTimeout(timer); unlisten();
        event.payload.ok ? resolve() : reject(Error(event.payload.error));
      });
      await api.openPhotos(root,root+'/sample.png',[root+'/sample.png',root+'/unsupported.svg']);
    });
    check('Separate Photos window renders real image', true);
    await window.__TAURI__.core.invoke('smoke_report', {report:{ok:true,results}});
  } catch (error) {
    await window.__TAURI__.core.invoke('smoke_report', {report:{ok:false,results,error:String(error),stack:error.stack}});
  }
})();
