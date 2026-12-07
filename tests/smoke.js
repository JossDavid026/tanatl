// Actual WebKit/Tauri integration checks, injected only in an opted-in debug build.
(async () => {
  const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));
  async function measureWindow(phase){
    if(!await api.loadCfg('measure-windows',false))return;
    if(phase==='closed5s')await sleep(5000);
    await api.saveCfg('window-sample',phase);
    for(let i=0;i<100;i++){
      if(await api.loadCfg('window-sampled','')===phase)return;
      await sleep(50);
    }
    throw Error('No se recibió la muestra de memoria: '+phase);
  }
  const windowLabel = window.__TAURI__.window.getCurrentWindow().label;
  if (windowLabel.startsWith('explorer-')) {
    // Window opened from the sidebar menu: its own folder, its own search events, no session writes.
    const report = payload => window.__TAURI__.event.emitTo('main', 'smoke-window', payload);
    try {
      for (let i = 0; i < 100 && (!window.api || typeof ct !== 'function' || !ct()?.entries?.length); i++) await sleep(100);
      const folder = new URLSearchParams(location.search).get('folder');
      if (!api.isSecondaryWindow() || tabs.length !== 1 || ct().path !== folder) throw Error('Explorer window did not open only its folder');
      if (!ct().entries.some(entry => entry.name === 'desktop-fixture.txt')) throw Error('Explorer window did not list its folder');
      const pendingSearch=new Promise((resolve, reject) => {
        const timer = setTimeout(() => reject(Error('Explorer window search timed out')), 10000);
        api.onSearchDone(m => { if (m.id === 987) { clearTimeout(timer); resolve(); } });
        api.searchStart(987, folder, 'desktop', {maxResults:10,maxDepth:2}).catch(reject);
      });
      await Transfers.refresh();Transfers.show();
      const foreign=(await api.taskList()).tasks.find(t=>t.path.endsWith('/task-hash.bin')&&t.canCancel);
      const button=foreign && document.querySelector('[data-transfer-key="task-cancel-'+foreign.id+'"]');
      if(!button)throw Error('The other window did not expose its active hash');
      button.click();Transfers.hide();
      await pendingSearch;
      await nav(folder + '/..');
      await measureWindow('open');
      const budget=await api.resourcePolicy(folder);
      await report({ok:true, path:folder, windows:budget.windows, cache:perf.cache, totalCache:budget.budget.cache});
      document.querySelector('.titlebar .wb .cl').click();
    } catch (error) { await report({ok:false, error:String(error)}); }
    return;
  }
  if (windowLabel !== 'main') {
    try {
      for (let i=0; i<150 && (typeof liveBM === 'undefined' || !liveBM); i++) await sleep(100);
      if (!liveBM || !document.querySelector('#vcanvas')?.width) throw Error('Photos canvas did not decode');
      if (getComputedStyle(document.querySelector('.vtop > div:last-child')).display !== 'flex') throw Error('Photos toolbar layout blocked by CSP');
      await display(1);
      if (liveBM || document.querySelector('#viewerError')?.hidden) throw Error('Corrupt photo retained old pixels');
      await display(0);
      if (!liveBM) throw Error('Photos did not recover from unsupported format');
      const width=liveBM.width;
      if(images.length>2){
        await display(2);
        for(let i=0;i<40&&!gifImg.naturalWidth;i++)await sleep(50);
        if(!gifImg.src.startsWith('data:image/gif;')||!gifImg.naturalWidth)throw Error('GIF animation did not render');
        toGallery();
        if(gifImg.getAttribute('src')||liveBM)throw Error('Hidden viewer retained animation or bitmap');
      }
      await window.__TAURI__.event.emitTo('main','smoke-photo',{ok:true,width});
      document.querySelector('.titlebar .wb .cl').click();
    } catch(error) { await window.__TAURI__.event.emitTo('main','smoke-photo',{ok:false,error:String(error)}); }
    return;
  }
  const results = [];
  const timings = {};
  try {
    for (let i = 0; i < 100 && (!window.api || typeof ct !== 'function' || !ct()?.entries?.length); i++) await sleep(100);
    timings.firstObservedListingMs=Math.round(window.performance.now());
    await explorerReady;
    const root = await api.homedir();
    function check(name, ok) { if (!ok) throw Error(name); results.push(name); }
    check('Explorer initialization finishes with the effective native profile',
      ['light','balanced','power','custom'].includes(resourceInfo?.effective));
    const reopen=await api.loadCfg('smoke-reopen-pin',null);
    if(reopen){
      const link=[...document.querySelectorAll('#nr-pins .nr-shortcut')].find(b=>b.querySelector('strong').textContent===reopen.name);
      check('The sidebar restores the logical NAS favourite in a fresh process',!!link);
      const disconnected=await api.netUnmount({path:reopen.mount,type:'smb'});
      check('The persisted favourite can be tested with its share unmounted',disconnected.ok===1);
      // The status refresh may have replaced the sidebar node.
      document.querySelector('#nr-pins .nr-shortcut').click();
      const atFavourite=()=>ct().path.endsWith('/'+reopen.name)&&ct().entries.some(e=>e.name==='needle.txt');
      for(let i=0;i<300&&!atFavourite();i++)await sleep(50);
      if(!atFavourite()){
        const status=await api.netStatus(),alert=document.querySelector('#app-error')?.textContent||document.querySelector('#netStatus')?.textContent;
        throw Error('No se abrió el favorito de prueba: '+JSON.stringify({path:ct().path,entries:ct().entries.map(e=>e.name),pane:focusedPane().el.innerText.slice(0,300),loading:focusedPane().loading,listing:await api.readdirPaged(ct().path,0,10),alert,mounts:status.mounts?.filter(m=>m.type==='smb').map(m=>m.path)}));
      }
      check('One click remounts and opens the nested NAS folder after restarting',true);
      const mount=NetworkView.mountOrigin(ct())[0];
      document.querySelector('#nr-pins .nr-unpin').click();
      for(let i=0;i<100&&document.querySelector('#nr-pins .nr-unpin');i++)await sleep(40);
      check('Unpinning preserves the remote folder and its files',!document.querySelector('#nr-pins .nr-unpin')&&(await api.stat(ct().path+'/needle.txt')).ok===1);
      await nav(root);
      check('The reopened share disconnects cleanly',(await api.netUnmount({path:mount,type:'smb'})).ok===1);
      await window.__TAURI__.core.invoke('smoke_report',{report:{ok:true,results,expectClose:true}});
      document.querySelector('.titlebar .wb .cl').click();return;
    }
    check('Rust IPC lists real fixture files', ct().entries.some(e => e.name === 'hello.txt'));
    check('Webview does not run Electron or Node', !window.require && !!window.__TAURI__);
    const r = await api.readdir(root);
    check('Directory metadata', r.ok && r.entries.find(e => e.name === 'hello.txt')?.size === 12);
    const desktopLink=[...document.querySelectorAll('#sidebar .si')].find(element=>element.textContent.trim()==='Escritorio');
    check('Quick access resolves the existing localized desktop',qp.desktop===root+'/Escritorio'&&!!desktopLink);
    desktopLink.click();
    for(let i=0;i<50&&!ct().entries.some(entry=>entry.name==='desktop-fixture.txt');i++)await sleep(50);
    check('Escritorio sidebar click opens the real folder',ct().path===root+'/Escritorio'&&ct().entries.some(entry=>entry.name==='desktop-fixture.txt'));
    await nav(root);
    const tabsBeforeSidebarMenu=tabs.length;
    [...document.querySelectorAll('#sidebar .si')].find(element=>element.textContent.trim()==='Escritorio').dispatchEvent(new MouseEvent('contextmenu',{bubbles:true,cancelable:true,clientX:40,clientY:120}));
    const sidebarNewTab=[...document.querySelectorAll('#ctx .ci')].find(element=>element.textContent.includes('Abrir en nueva pestaña'));
    check('Sidebar folder right-click offers a new tab',document.getElementById('ctx').style.display==='block'&&!!sidebarNewTab);
    sidebarNewTab.click();
    for(let i=0;i<50&&ct().path!==root+'/Escritorio';i++)await sleep(50);
    check('Sidebar new tab opens the folder in another tab',tabs.length===tabsBeforeSidebarMenu+1&&ct().path===root+'/Escritorio'&&document.getElementById('ctx').style.display==='none');
    closeTab(ct().id);await sleep(100);
    await nav(root);
    document.querySelector('.vt button:nth-child(2)').click(); await sleep(100);
    check('Toolbar click works under shipped CSP', ct().vm==='list');
    document.querySelector('.vt button:first-child').click(); await sleep(100);
    check('Names cannot inject HTML', !window.__injected && !document.querySelector('img[data-evil]'));
    const checkDvgImages=async()=>{
      const icons=[...document.querySelectorAll('img.dvg-icon, img.app-mark')];
      await Promise.all(icons.map(icon=>icon.decode()));
      return icons.length>5 && icons.every(icon=>icon.naturalWidth>0 && !icon.hasAttribute('data-fpath'));
    };
    check('DVG local SVG icons decode under shipped CSP',await checkDvgImages());
    for(const mode of ['list','tiles','grid']){
      setVM(mode);await sleep(50);
      check('DVG icons keep their proportions in '+mode,await checkDvgImages() && [...document.querySelectorAll('.fi .dvg-icon')].every(icon=>getComputedStyle(icon).objectFit==='contain' && icon.getBoundingClientRect().width>0));
    }
    check('SVG toolbar actions inherit the current theme',getComputedStyle(document.querySelector('.tb .dvg-action')).stroke!=='none');

    const dialogWork = newFolder();
    await sleep(100);
    document.querySelector('#ui-dialog-input').value='Desde la interfaz';
    document.querySelector('#ui-dialog .ui-dialog-accept').click();
    await dialogWork;
    check('Themed dialog creates a real folder', (await api.stat(root+'/Desde la interfaz')).stats?.isDirectory === true);
    for (const theme of ['light','dark','dvg']) {
      await setTheme(theme);
      check('Theme '+theme+' applies and persists', settings.theme===theme && (await api.loadCfg('settings',{})).theme===theme);
      check('DVG icons render in theme '+theme, await checkDvgImages());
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
    const waitFor=async(test,label,attempts=150)=>{for(let i=0;i<attempts;i++){if(await test())return;await sleep(50);}throw Error('Timed out: '+label);};
    const originalPath=ct().path;
    const terminalPath=root+'/nested/Terminal con espacios';
    const terminalButton=()=>document.getElementById('terminal-here');
    const terminalVisible=()=>terminalButton()?.getAttribute('aria-pressed')==='true';
    const terminalRuns=async()=>((await api.quickPreview(root+'/.terminal-opened')).content||'').trim().split('\n');
    const pressTerminalKey=(shiftKey=false)=>document.body.dispatchEvent(
      new KeyboardEvent('keydown',{key:'F4',shiftKey,bubbles:true,cancelable:true}));
    await nav(terminalPath);
    const heightBeforeTerminal=innerHeight;
    terminalButton().click();
    await waitFor(async()=>terminalVisible()&&(await terminalRuns())[0]===terminalPath,'embedded PTY in folder with spaces');
    await waitFor(()=>innerHeight<heightBeforeTerminal-100,'native terminal shares the Explorer window');
    check('The embedded terminal uses a PTY and does not invoke the external emulator',(await api.stat(root+'/.external-terminal')).ok===0);
    pressTerminalKey();
    await waitFor(()=>!terminalVisible()&&innerHeight===heightBeforeTerminal,'F4 hides embedded terminal');
    pressTerminalKey(true);
    await waitFor(terminalVisible,'Shift+F4 shows the existing session');
    check('Hiding and showing the terminal keeps the same shell',(await terminalRuns()).length===1);
    await nav(root+'/nested');
    focusedPane().el.dispatchEvent(new MouseEvent('contextmenu',{bubbles:true,cancelable:true,clientX:250,clientY:200}));
    const backgroundTerminal=document.querySelector('#ctx .ci');
    check('Right-clicking empty folder space offers Open Terminal Here',backgroundTerminal?.textContent.includes('Abrir terminal aquí'));
    backgroundTerminal.click();
    await waitFor(async()=>(await terminalRuns())[1]===root+'/nested','Open Here launches a tab in the requested directory');
    check('Opening another folder embeds a second local shell without displacing the first',(await terminalRuns()).length===2);
    terminalButton().click();
    await waitFor(()=>!terminalVisible(),'toolbar hides terminal');
    await nav(originalPath);
    check('Explorer chrome is in Spanish',document.documentElement.lang==='es'&&document.getElementById('toolbar').textContent.includes('Pegar')&&document.getElementById('sidebar').textContent.includes('Acceso rápido'));
    QuickPreview.close();
    const selectPreview=name=>{const tile=[...focusedPane().el.querySelectorAll('[data-name]')].find(element=>element.dataset.name===name);if(!tile)throw Error('Missing preview tile: '+name);tile.click();};
    const previewName=()=>document.getElementById('quick-preview-name')?.textContent;
    selectPreview('preview.txt');
    focusedPane().el.tabIndex=0;focusedPane().el.focus();
    document.body.dispatchEvent(new KeyboardEvent('keydown',{key:' ',code:'Space',bubbles:true}));
    await waitFor(()=>document.getElementById('quick-preview-large-text'),'Space large text preview');
    check('Space opens the large preview with the side panel hidden',QuickPreview.isLargeOpen()&&!QuickPreview.isOpen()&&document.getElementById('quick-preview-large').open&&document.getElementById('quick-preview-large').getBoundingClientRect().width>650);
    check('Large text preview displays markup literally',document.getElementById('quick-preview-large-text').textContent.startsWith('<img data-preview-evil')&&!document.querySelector('[data-preview-evil]'));
    document.getElementById('quick-preview-large').dispatchEvent(new KeyboardEvent('keydown',{key:'Delete',bubbles:true}));await sleep(50);
    check('Large preview prevents file deletion shortcuts',!document.getElementById('ui-dialog')&&(await api.stat(root+'/preview.txt')).ok===1);
    document.getElementById('quick-preview-large').dispatchEvent(new KeyboardEvent('keydown',{key:' ',code:'Space',repeat:true,bubbles:true}));
    check('Holding Space does not immediately close the large preview',QuickPreview.isLargeOpen());
    document.getElementById('quick-preview-large').dispatchEvent(new KeyboardEvent('keydown',{key:' ',code:'Space',bubbles:true}));
    check('Space closes only the large preview and restores focus',!QuickPreview.isLargeOpen()&&!QuickPreview.isOpen()&&document.activeElement===focusedPane().el&&!document.getElementById('quick-preview-large-text'));
    document.body.dispatchEvent(new KeyboardEvent('keydown',{key:'p',altKey:true,bubbles:true}));
    await waitFor(()=>document.getElementById('quick-preview-text'),'Alt+P side text preview');
    check('Alt+P opens the independent side panel',QuickPreview.isOpen()&&!QuickPreview.isLargeOpen()&&document.getElementById('quick-preview-text').textContent.startsWith('<img data-preview-evil'));
    const previewPanel=document.getElementById('quick-preview'),panelBox=previewPanel.getBoundingClientRect(),panesBox=document.getElementById('panes').getBoundingClientRect();
    check('Preview is a right side panel alongside navigable files',previewPanel.tagName==='ASIDE'&&!previewPanel.hasAttribute('aria-modal')&&panesBox.right<=panelBox.left+1&&panelBox.right<=innerWidth&&panesBox.width>200);
    await waitFor(()=>document.getElementById('quick-preview-modified')?.textContent&&document.getElementById('quick-preview-details').getAttribute('aria-busy')!=='true','file details');
    check('Preview exposes file name type size date and location',previewName()==='preview.txt'&&!!document.getElementById('quick-preview-type').textContent&&/\d/.test(document.getElementById('quick-preview-size').textContent)&&document.getElementById('quick-preview-location').textContent.includes(root));
    selectPreview('sample.png');await waitFor(()=>document.getElementById('quick-preview-image'),'image selection preview');
    check('Clicking another file updates the same open panel',QuickPreview.isOpen()&&previewName()==='sample.png'&&document.getElementById('quick-preview-image').width===48&&!document.getElementById('quick-preview-text'));
    document.body.dispatchEvent(new KeyboardEvent('keydown',{key:' ',code:'Space',bubbles:true}));
    await waitFor(()=>document.getElementById('quick-preview-large-image'),'large image preview');
    check('Both image preview modes can coexist',QuickPreview.isOpen()&&QuickPreview.isLargeOpen()&&document.getElementById('quick-preview-large-image').width===48&&document.getElementById('quick-preview-image').width===48);
    document.getElementById('quick-preview-large-close').click();
    check('Closing large image releases its pixels but keeps the sidebar',!QuickPreview.isLargeOpen()&&!document.getElementById('quick-preview-large-image')&&document.getElementById('quick-preview-image').width===48);
    selectPreview('vector.svg');
    await waitFor(()=>previewName()==='vector.svg'&&document.getElementById('quick-preview-image'),'SVG with DOCTYPE sidebar preview');
    check('SVG with standard DOCTYPE renders in the sidebar',document.getElementById('quick-preview-image').width===48);
    document.dispatchEvent(new KeyboardEvent('keydown',{key:' ',code:'Space',bubbles:true}));
    await waitFor(()=>document.getElementById('quick-preview-large-image'),'SVG with DOCTYPE large preview');
    check('SVG with standard DOCTYPE renders in the large preview',document.getElementById('quick-preview-large-image').width===48);
    document.getElementById('quick-preview-large-close').click();
    const demoVideo=ct().entries.find(entry=>entry.name==='video.mp4');
    if(demoVideo){
      await QuickPreview.openLarge(demoVideo);
      await waitFor(()=>document.querySelector('#quick-preview-large video')?.readyState>=1,'video metadata');
      const video=document.querySelector('#quick-preview-large video');
      check('The Tanatl viewer decodes real video',video.videoWidth===96&&video.duration>=2.9);
      video.muted=true;
      video.currentTime=1.5;
      await video.play();
      await waitFor(()=>video.currentTime>1.6,'playback after seeking');
      QuickPreview.closeLarge();
      check('Closing the video viewer stops playback and releases its source',video.paused&&!video.hasAttribute('src'));
    }
    const mimePath=root+'/mime-elegido.json';
    await showOpenWith(mimePath);
    const chooser=document.getElementById('open-with-dialog');
    const appPicker=chooser.querySelector('select');
    check('Open With also lists file-capable applications without MIME associations',
      !!appPicker.querySelector('optgroup[label="Otras aplicaciones instaladas"] option[value="tanatl-test-open.desktop"]'));
    appPicker.value='tanatl-test-open.desktop';
    chooser.querySelector('[data-action="default"]').click();
    await waitFor(()=>chooser.querySelector('#open-with-status').textContent.startsWith('Se guardó'),'save MIME association');
    chooser.querySelector('[data-action="close"]').click();
    await openItem(mimePath,false);
    await waitFor(async ()=>(await api.stat(root+'/.mime-opened')).ok===1,'launch the new MIME default');
    const launched=await api.quickPreview(root+'/.mime-opened');
    check('The normal file-open path uses the persisted desktop association',launched.content===mimePath);
    selectPreview('sample.png');
    await waitFor(()=>previewName()==='sample.png'&&document.getElementById('quick-preview-image'),'restore PNG preview');
    const imageIndex=ct().filtered.findIndex(entry=>entry.name==='sample.png'),previousEntry=ct().filtered[Math.max(0,imageIndex-1)];
    focusedPane().el.tabIndex=0;focusedPane().el.focus();
    focusedPane().el.dispatchEvent(new KeyboardEvent('keydown',{key:'ArrowLeft',bubbles:true}));
    check('Arrow selection continues while preview is open',ct().sel.has(previousEntry.path)&&previewName()===previousEntry.name&&document.activeElement===focusedPane().el);
    selectPreview('preview.pdf');
    await waitFor(()=>document.getElementById('quick-preview-page').textContent==='Página 1 de 2'&&!document.getElementById('quick-preview-next').disabled,'PDF first page');
    check('PDF preview renders first page',document.getElementById('quick-preview-image').height>document.getElementById('quick-preview-image').width);
    document.getElementById('quick-preview-next').click();
    await waitFor(()=>document.getElementById('quick-preview-page').textContent==='Página 2 de 2'&&!document.getElementById('quick-preview-previous').disabled,'PDF next page');
    check('PDF next-page button changes the rendered page',document.getElementById('quick-preview-image').width>document.getElementById('quick-preview-image').height);
    const sidebarPdf=document.getElementById('quick-preview-image');
    document.body.dispatchEvent(new KeyboardEvent('keydown',{key:' ',code:'Space',bubbles:true}));
    await waitFor(()=>document.getElementById('quick-preview-large-page')?.textContent==='Página 1 de 2'&&!document.getElementById('quick-preview-large-next').disabled,'large PDF first page');
    check('Large PDF opens without changing the sidebar page',document.getElementById('quick-preview-page').textContent==='Página 2 de 2'&&document.getElementById('quick-preview-large-image').height>document.getElementById('quick-preview-large-image').width);
    document.getElementById('quick-preview-large-next').click();
    await waitFor(()=>document.getElementById('quick-preview-large-page').textContent==='Página 2 de 2'&&!document.getElementById('quick-preview-large-previous').disabled,'large PDF second page');
    check('Large PDF pagination renders independently',document.getElementById('quick-preview-large-image').width>document.getElementById('quick-preview-large-image').height);
    document.getElementById('quick-preview-large-open').focus();
    document.getElementById('quick-preview-large-open').dispatchEvent(new KeyboardEvent('keydown',{key:'Tab',bubbles:true,cancelable:true}));
    check('Large preview keeps keyboard focus inside its dialog',document.activeElement===document.getElementById('quick-preview-large-close'));
    document.getElementById('quick-preview-large').dispatchEvent(new KeyboardEvent('keydown',{key:'Escape',bubbles:true}));
    check('Escape preserves the sidebar PDF canvas page and visibility',!QuickPreview.isLargeOpen()&&QuickPreview.isOpen()&&document.getElementById('quick-preview-image')===sidebarPdf&&document.getElementById('quick-preview-page').textContent==='Página 2 de 2'&&settings.previewPane===true);
    selectPreview('Escritorio');
    await waitFor(()=>document.getElementById('quick-preview-type')?.textContent==='Carpeta','folder details');
    check('Folder selection shows details and releases previous PDF pixels',QuickPreview.isOpen()&&previewName()==='Escritorio'&&!document.getElementById('quick-preview-image'));
    await nav(root+'/Escritorio');
    check('Navigating folders leaves the panel open and clears old selection',QuickPreview.isOpen()&&!document.getElementById('quick-preview-image')&&!document.getElementById('quick-preview-text')&&previewName()!=='Escritorio');
    await nav(root);selectPreview('hello.txt');
    sel({ctrlKey:true},root+'/sample.png');
    check('Multiple selection shows a summary instead of stale pixels',QuickPreview.isOpen()&&document.getElementById('quick-preview-title').textContent.includes('2 elementos')&&!document.getElementById('quick-preview-text')&&!document.getElementById('quick-preview-image'));
    selectPreview('hello.txt');
    toggleSplit();await nav(root+'/Escritorio');selectPreview('desktop-fixture.txt');
    await waitFor(()=>document.getElementById('quick-preview-text'),'second pane preview');
    check('Preview follows selection in the focused split pane',previewName()==='desktop-fixture.txt');
    setFocus(0);await waitFor(()=>previewName()==='hello.txt'&&document.getElementById('quick-preview-text'),'first pane preview');
    check('Switching split focus restores that pane selection',previewName()==='hello.txt');toggleSplit();
    document.getElementById('quick-preview-close').click();
    check('Close button hides preview and updates toolbar state',!QuickPreview.isOpen()&&document.getElementById('preview-toggle').getAttribute('aria-expanded')==='false'&&!document.getElementById('quick-preview-text'));
    document.getElementById('preview-toggle').click();
    await waitFor(()=>document.getElementById('quick-preview-text'),'toolbar reopens preview');
    check('Toolbar reopens preview for the existing selection',previewName()==='hello.txt'&&document.getElementById('preview-toggle').getAttribute('aria-expanded')==='true');
    document.getElementById('quick-preview').dispatchEvent(new KeyboardEvent('keydown',{key:'Escape',bubbles:true}));
    check('Escape releases quick preview',!QuickPreview.isOpen()&&!document.getElementById('quick-preview-image'));
    await settingsSaves; // Wait for the final snapshot, not an earlier false value between queued writes.
    await waitFor(async()=>(await api.loadCfg('settings',{})).previewPane===false,'preview preference saved');
    check('Panel visibility preference persists',(await api.loadCfg('settings',{})).previewPane===false);
    await api.mkdir(root+'/transfers');
    const waitJob=async(id,state)=>{let job;await waitFor(async()=>{await Transfers.refresh();job=Transfers.jobs.find(j=>j.id===id);return job?.state===state;},'transfer '+state);return job;};
    let job=await Transfers.start([root+'/hello.txt'],root+'/transfers');await waitJob(job.id,'completed');
    check('Transfer panel copies real files and reports completion',(await api.stat(root+'/transfers/hello.txt')).ok===1&&document.querySelector('.transfer-job-completed'));
    job=await Transfers.start([root+'/hello.txt'],root+'/transfers');let conflict=await waitJob(job.id,'conflict');
    check('Collision compares source and destination',document.querySelector('.transfer-conflict').textContent.includes('Origen')&&document.querySelector('.transfer-conflict').textContent.includes('Destino')&&conflict.conflict.source.size===12);
    document.querySelector(`[data-transfer-key="keep_both-${job.id}"]`).click();await waitJob(job.id,'completed');
    check('Conservar ambos creates an alternate file',(await api.readdir(root+'/transfers')).entries.length===2);
    job=await Transfers.start([root+'/collision-source/hello.txt'],root+'/transfers');await waitJob(job.id,'conflict');
    document.querySelector(`[data-transfer-key="replace-${job.id}"]`).click();await waitJob(job.id,'completed');
    check('Reemplazar publishes the chosen source',(await api.quickPreview(root+'/transfers/hello.txt')).content==='Replacement fixture\n');
    job=await Transfers.start([root+'/hello.txt'],root+'/transfers');await waitJob(job.id,'conflict');
    document.querySelector(`[data-transfer-key="skip-${job.id}"]`).click();await waitJob(job.id,'completed');
    check('Omitir preserves the existing destination',(await api.quickPreview(root+'/transfers/hello.txt')).content==='Replacement fixture\n');
    job=await Transfers.start([root+'/hello.txt'],root+'/transfers');await waitJob(job.id,'conflict');
    document.querySelector('.titlebar .wb .cl').click();
    await waitFor(()=>document.getElementById('ui-dialog'),'close transfer guard');document.querySelector('#ui-dialog .ui-dialog-cancel').click();await sleep(100);
    check('Declining close keeps the app and pending transfer open',(await api.transferList()).jobs.find(j=>j.id===job.id).state==='conflict');
    document.querySelector(`[data-transfer-key="cancel-${job.id}"]`).click();await waitJob(job.id,'cancelled');
    check('Cancellation preserves source and destination',(await api.stat(root+'/hello.txt')).ok===1&&(await api.quickPreview(root+'/transfers/hello.txt')).content==='Replacement fixture\n');
    document.querySelector(`[data-transfer-key="retry-${job.id}"]`).click();await waitJob(job.id,'conflict');
    document.querySelector(`[data-transfer-key="skip-${job.id}"]`).click();await waitJob(job.id,'completed');
    check('Retry returns pending item to collision decision',Transfers.jobs.find(j=>j.id===job.id).results.some(result=>result.action==='skipped'));
    Transfers.hide();
    {
      const pasteTarget=root+'/portapapeles';
      await api.mkdir(pasteTarget);
      const original=root+'/preview.txt',copy=root+'/transfers/preview.txt',moved=pasteTarget+'/preview.txt';
      const originalText=(await api.quickPreview(original)).content;
      const toolbarButton=label=>document.querySelector('#toolbar button[aria-label="'+label+'"]');
      async function selectForClipboard(path,button,action){
        await waitFor(()=>tileForPath(focusedPane(),path),'selectable clipboard fixture');
        tileForPath(focusedPane(),path).click();toolbarButton(button).click();
        await waitFor(async()=>{
          const clip=await api.clipGet();
          return clip.action===action&&clip.paths.length===1&&clip.paths[0]===path;
        },'toolbar '+button);
      }
      await nav(root);
      await selectForClipboard(original,'Copiar','copy');
      await nav(root+'/transfers');toolbarButton('Pegar').click();
      await waitFor(async()=>(await api.stat(copy)).ok===1,'paste copied file');
      check('Toolbar Copy and Paste preserve the original and its contents',
        (await api.quickPreview(copy)).content===originalText&&(await api.stat(original)).ok===1);
      Transfers.hide();
      await selectForClipboard(copy,'Cortar','cut');
      check('Toolbar Cut leaves its source in place before Paste',(await api.stat(copy)).ok===1);
      await nav(pasteTarget);toolbarButton('Pegar').click();
      await waitFor(async()=>(await api.stat(moved)).ok===1&&(await api.stat(copy)).ok===0,'paste cut file');
      check('Toolbar Cut and Paste move only the selected file',
        (await api.quickPreview(moved)).content===originalText&&(await api.stat(original)).ok===1);
      Transfers.hide();await nav(root);
    }

    const mounts=await api.netStatus();check('Network status reads a native mount snapshot',mounts.ok===1&&Array.isArray(mounts.mounts));
    check('Network disconnect refuses local folders',(await api.netUnmount({path:root,type:'smb'})).ok===0&&(await api.stat(root+'/hello.txt')).ok===1);
    const thumb = await api.getThumb(root + '/sample.png');
    check('Rust generates thumbnail', typeof thumb === 'string' && thumb.startsWith('data:image/'));
    const bytes = await api.imageBytes(root + '/sample.png');
    check('Photo bytes decode in WebKit', bytes.ok === 1 && (await createImageBitmap(new Blob([bytes.buf]))).width > 0);
    const vector = await api.imageBytes(root+'/vector.svg');
    check('SVG rasterizes safely and decodes in WebKit',vector.ok===1&&(await createImageBitmap(new Blob([vector.buf]))).width===48);
    if((await api.stat(root+'/video.mp4')).ok===1)check('Native video thumbnail decodes in WebKit',typeof(await api.getVideoThumb(root+'/video.mp4'))==='string');
    check('Permanent delete requires explicit confirmation',(await api.permanentDelete(root+'/hello.txt')).ok===0);
    check('Invalid network host is rejected',(await api.netTest('smb://user:password@example.com')).ok===0);
    showNetDlg();await sleep(50);
    check('SMB dialog exposes active connection controls',!document.querySelector('.mbtns .p').disabled&&document.querySelector('#nPass').type==='password');
    check('Network connection does not ask for a share name',!document.getElementById('nShare')&&document.getElementById('netBrowse').textContent==='Ver carpetas');
    clsMod();const folderBeforeRed=ct().path;
    document.querySelector('button[onclick="nav(NetworkView.root)"]').click();
    await waitFor(()=>focusedPane().el.querySelector('.nr-page h1')?.textContent==='Red','Red entry point');
    focusedPane().el.querySelector('.nr-heading button').click();
    await waitFor(()=>document.getElementById('nr-policy'),'server-root connection fields');
    check('The main Red action opens a server root without choosing a share',document.getElementById('netBrowse').textContent==='Abrir equipo'&&!document.getElementById('nShare'));
    clsMod();
    const cloudFixture=await api.loadCfg('smoke-cloud',{});
    const netButton=text=>[...focusedPane().el.querySelectorAll('.nr-page button')].find(b=>b.textContent===text);
    const settingsDialog=document.getElementById('app-settings'),master=document.getElementById('cloud-enabled');
    async function openSettings(){
      document.getElementById('settings-open').click();
      await waitFor(()=>settingsDialog.open,'open Settings');
    }
    async function setCloud(value){
      if(master.checked!==value)master.click();
      await waitFor(()=>!master.disabled&&CloudSync.enabled===value&&Boolean(netButton('Nube'))===value,'cloud preference and network navigation');
    }
    function closeSettings(){settingsDialog.querySelector('button').click();}
    check('Cloud is off by default and hidden in Red',!netButton('Nube')&&!(await api.cloudPairs()).enabled);
    await openSettings();
    check('Settings exposes an accessible cloud switch',master.getAttribute('role')==='switch'&&!master.checked);
    await setCloud(true);closeSettings();
    if(cloudFixture.available){
      netButton('Nube').click();
      await waitFor(()=>focusedPane().el.querySelectorAll('.cloud-account').length===2,'isolated Drive and Nextcloud accounts');
      check('Cloud tab exposes both providers',focusedPane().el.textContent.includes('Google Drive')&&focusedPane().el.textContent.includes('Nextcloud'));
      netButton('Conectar cuenta').click();
      await waitFor(()=>document.querySelector('dialog[aria-label="Conectar cuenta"][open]'),'browser login dialog');
      const login=document.querySelector('dialog[aria-label="Conectar cuenta"]'), service=login.querySelector('select');
      const server=login.querySelector('input[type=text]'), start=login.querySelector('button[type=submit]');
      check('Drive offers browser login without requiring credentials',service.value==='drive'&&server.parentElement.hidden&&!start.disabled);
      service.value='nextcloud';service.dispatchEvent(new Event('change'));
      check('Nextcloud requires only its server address',!server.parentElement.hidden&&server.required&&!login.querySelector('input[type=password]')&&!login.querySelector('form').checkValidity());
      server.value='file:///invalid';start.click();
      await waitFor(()=>!start.disabled&&login.querySelector('[role=status]').textContent.includes('HTTPS'),'native address validation');
      login.querySelector('.ui-dialog-cancel').click();
      await waitFor(()=>!login.isConnected,'close account dialog');
      check('Cancel leaves configured accounts intact',(await api.cloudAccounts()).accounts.length===2);
      if(cloudFixture.remote){
        netButton('Vincular carpeta').click();
        await waitFor(()=>document.querySelector('.cloud-dialog select'),'cloud link dialog');
        const dialog=document.querySelector('.cloud-dialog'),select=dialog.querySelector('select');
        select.value='NextcloudFixture';select.dispatchEvent(new Event('change'));
        const remoteButton=()=>[...dialog.querySelectorAll('.cloud-folders button')].find(b=>b.textContent===cloudFixture.remote+' ›');
        await waitFor(remoteButton,'remote subfolder');remoteButton().click();
        await waitFor(()=>dialog.querySelector('.cloud-browser>strong').textContent.endsWith(cloudFixture.remote)&&dialog.textContent.includes('aunque no tenga subcarpetas'),'entered remote folder');
        const picker=api.pickFolder;
        try{
          api.pickFolder=async()=>cloudFixture.local;
          [...dialog.querySelectorAll('button')].find(b=>b.textContent==='Elegir carpeta local').click();
          await waitFor(()=>!dialog.querySelector('[type=submit]').disabled,'valid cloud pair');dialog.querySelector('[type=submit]').click();
        }finally{api.pickFolder=picker;}
        await waitFor(()=>netButton('Sincronizar ahora'),'cloud pair');
        NetworkView.refreshBadges();
        check('Mount refresh leaves the cloud card status intact',focusedPane().el.querySelector('.cloud-pair .nr-state').textContent.includes('Pendiente'));
        netButton('Sincronizar ahora').click();await waitFor(()=>document.querySelector('#ui-dialog'),'first sync prompt');
        document.querySelector('#ui-dialog .ui-dialog-cancel').click();
        check('First sync waits for confirmation',(await api.stat(cloudFixture.local+'/desde-nube.txt')).ok===0);
        netButton('Sincronizar ahora').click();await waitFor(()=>document.querySelector('#ui-dialog'),'first sync confirmation');
        document.querySelector('#ui-dialog button[type=submit]').click();
        await waitFor(()=>focusedPane().el.textContent.includes('Última sincronización'),'cloud sync completion');
        check('WebKit sync downloads from the selected remote folder',(await api.stat(cloudFixture.local+'/desde-nube.txt')).ok===1);
        await openSettings();
        const auto=document.querySelector('#cloud-schedule-list input');auto.click();
        for(let i=0;i<30&&!(await api.cloudPairs()).pairs[0].automatic;i++)await sleep(50);
        check('Automatic sync preference persists after initial success',(await api.cloudPairs()).pairs[0].automatic);
        await setCloud(false);
        const paused=await api.cloudPairs();
        check('Turning cloud off preserves folder and schedule',!paused.enabled&&paused.pairs[0].automatic&&!netButton('Nube'));
        check('Disabled cloud rejects manual sync and skips scheduled work',(await api.cloudRun(paused.pairs[0].id)).ok===0&&(await api.cloudRun(paused.pairs[0].id,true)).skipped);
        await setCloud(true);
        check('Settings restores the selected schedule',document.querySelector('#cloud-schedule-list input').checked);
        closeSettings();await NetworkView.section(focusedPane(),'Nube');
        focusedPane().el.querySelector('.cloud-pair summary').click();
        netButton('Desvincular carpeta').click();await waitFor(()=>document.querySelector('#ui-dialog'),'unlink confirmation');
        document.querySelector('#ui-dialog button[type=submit]').click();
        await waitFor(()=>!focusedPane().el.querySelector('.cloud-pair'),'cloud unlinked');
        check('Unlink keeps local content',(await api.stat(cloudFixture.local+'/desde-nube.txt')).ok===1);
      }
    }
    await openSettings();await setCloud(false);closeSettings();
    check('Turning cloud off returns Red to its folders',focusedPane().el.querySelector('.nr-tab[aria-current=page]')?.textContent==='Carpetas');
    goBack();await waitFor(()=>ct().path===folderBeforeRed,'Back from Red');
    showNetDlg();
    const netFixture=await api.loadCfg('smoke-network',{});
    if(netFixture.discoveryHost){
      document.getElementById('nHost').value='unchanged.example';
      document.getElementById('nPass').value='old-fixture-password';
      document.querySelector('button[onclick="scanNet()"]').click();
      for(let i=0;i<70&&document.getElementById('netStatus').dataset.busy;i++)await sleep(100);
      const index=_netServers.findIndex(server=>server.address===netFixture.discoveryHost||server.hostname===netFixture.discoveryHost);
      check('Find Servers discovers the expected real SMB advertisement',index>=0);
      check('Discovery keeps the current host until a server is selected',document.getElementById('nHost').value==='unchanged.example');
      document.querySelector(`[data-net-server="${index}"]`).click();
      check('Discovered server is selectable under shipped CSP',document.getElementById('nHost').value===(_netServers[index].address||_netServers[index].hostname));
      check('Selecting another server clears the previous share list and password',!_enumShares.length&&!document.getElementById('nPass').value);
    }
    clsMod();
    await api.saveCfg('networks',{locations:[{type:'smb',host:'fixture',share:'test',user:'fixture',pass:'fixture-only-password'}]});
    check('Native persistence never stores SMB passwords',!(await api.loadCfg('networks',{})).locations[0].pass);
    if(netFixture.port){
      const loc={type:'smb',host:'127.0.0.1',port:netFixture.port,share:'FluentFixture',user:'root',domain:'WORKGROUP',pass:'FluentFixtureOnly-2026'};
      showNetDlg(loc);
      document.getElementById('nPass').value='wrong-fixture-password';
      document.getElementById('netBrowse').click();
      for(let i=0;i<180&&document.getElementById('netStatus').dataset.busy;i++)await sleep(100);
      check('Wrong credentials show an error without offering folders',!document.querySelector('[data-net-share]')&&['auth','account'].includes(document.getElementById('netStatus').dataset.errorCode));
      document.getElementById('nPass').value=loc.pass;
      document.getElementById('nPass').dispatchEvent(new Event('input',{bubbles:true}));
      document.getElementById('netBrowse').click();
      for(let i=0;i<180&&document.getElementById('netStatus').dataset.busy;i++)await sleep(100);
      const shareIndex=_enumShares.indexOf('FluentFixture');
      check('Ver carpetas lists real authenticated SMB folders',shareIndex>=0&&!!document.querySelector(`[data-net-share="${shareIndex}"]`));
      document.querySelector(`[data-net-share="${shareIndex}"]`).click();
      for(let i=0;i<180&&document.getElementById('netStatus')?.dataset.busy;i++)await sleep(100);
      if(document.getElementById('nPass'))throw Error('SMB fixture: '+document.getElementById('netStatus').textContent);
      check('Choosing a folder mounts it and closes the connection dialog',!document.getElementById('nPass'));
      const saved=(await api.loadCfg('networks',{})).locations.find(location=>location.host===loc.host&&location.port===loc.port&&location.share===loc.share);
      check('Selected network folder is saved without its password',!!saved?.mountPath&&!saved.pass);
      check('Selected SMB folder opens in Explorer',ct().path===saved.mountPath&&(await api.readdir(saved.mountPath)).entries.some(entry=>entry.name==='fixture.txt'));
      const copiedForDeletion=await api.smartCopy(root+'/hello.txt',saved.mountPath);
      check('Creates a disposable SMB deletion fixture',copiedForDeletion.ok===1);
      const remoteFile=saved.mountPath+'/'+(copiedForDeletion.newName||'hello.txt');
      await loadDir();
      ct().sel=new Set([remoteFile]);
      const permanentChoice=async()=>{
        await waitFor(()=>document.querySelector('#ui-dialog-title')?.textContent==='Eliminar permanentemente','SMB permanent deletion choice');
        check('SMB explains the missing trash and shows the affected path',
          document.querySelector('#ui-dialog-message').textContent.includes('no admite la papelera')&&
          document.querySelector('#ui-dialog-message').textContent.includes(remoteFile));
        check('The file still exists while awaiting explicit confirmation',(await api.stat(remoteFile)).ok===1);
      };
      document.querySelector('button[aria-label="Mover a la papelera"]').click();
      await waitFor(()=>document.querySelector('#ui-dialog .ui-dialog-accept'),'SMB trash confirmation');
      document.querySelector('#ui-dialog .ui-dialog-accept').click();
      await permanentChoice();
      document.querySelector('#ui-dialog .ui-dialog-cancel').click();
      check('Cancelling SMB deletion preserves the file and selection',(await api.stat(remoteFile)).ok===1&&ct().sel.has(remoteFile));
      const confirmedRemoteDeletion=delCtx(remoteFile);
      await waitFor(()=>document.querySelector('#ui-dialog .ui-dialog-accept'),'SMB context menu trash confirmation');
      document.querySelector('#ui-dialog .ui-dialog-accept').click();
      await permanentChoice();
      document.querySelector('#ui-dialog .ui-dialog-accept').click();
      await confirmedRemoteDeletion;
      check('Confirmed SMB deletion removes only the selected file',
        (await api.stat(remoteFile)).ok===0&&!ct().sel.has(remoteFile)&&(await api.stat(saved.mountPath+'/fixture.txt')).ok===1);
      await NetworkManagement.refresh();
      const savedIndex=netLoc.locations.findIndex(location=>location.mountPath===saved.mountPath);
      check('Sidebar displays a connected SMB folder',NetworkManagement.statusFor(netLoc.locations[savedIndex]).state==='connected'&&!!document.querySelector(`[onclick="disconnectNet(${savedIndex})"]`));
      document.querySelector(`[onclick="disconnectNet(${savedIndex})"]`).click();
      await waitFor(()=>NetworkManagement.statusFor(netLoc.locations[savedIndex]).state==='disconnected','SMB sidebar disconnect');
      check('Disconnect keeps the saved network access',netLoc.locations[savedIndex].mountPath===saved.mountPath);
      await mountNet(savedIndex);
      check('Reconnect asks for credentials without retaining the password',document.getElementById('nPass').value==='');
      const legacyWallet=document.getElementById('nr-wallet');
      check('The legacy SMB shortcut now offers KWallet',!!legacyWallet);
      legacyWallet.checked=!!netFixture.wallet;
      document.getElementById('nPass').value=loc.pass;document.getElementById('netBrowse').click();
      for(let i=0;i<200&&document.getElementById('netStatus')?.dataset.busy;i++)await sleep(100);
      if(document.getElementById('nPass'))throw Error('Reconexión SMB de prueba: '+document.getElementById('netStatus').textContent);
      await waitFor(()=>ct().path===saved.mountPath&&ct().entries.some(entry=>entry.name==='fixture.txt'),'SMB sidebar returns to the mounted folder');
      check('Sidebar reconnect opens the real SMB folder',true);
      if(netFixture.wallet){
        const remembered=(await api.netServers()).servers.find(s=>s.host===loc.host&&s.port===loc.port);
        check('Remembering a credential from the legacy bookmark enables the wallet profile',remembered?.wallet);
      }
      await disconnectNet(savedIndex);
      if(netFixture.secondShare){
        await nav(NetworkView.root);await showServerDialog();
        document.getElementById('nHost').value=loc.host;document.getElementById('nPort').value=loc.port;
        document.getElementById('nUser').value=loc.user;document.getElementById('nPass').value=loc.pass;
        document.getElementById('nName').value='NAS de prueba';
        document.getElementById('nr-wallet').checked=!!netFixture.wallet;
        document.getElementById('netBrowse').click();
        const shares=()=>[...focusedPane().el.querySelectorAll('.nr-card')];
        await waitFor(()=>shares().some(b=>b.textContent.includes(netFixture.secondShare)),'NAS root lists both shares');
        const rootTab=ct().path, profile=(await api.netServers()).servers.find(s=>NetworkView.route(s.id)===rootTab);
        check('A single NAS bookmark lists both real shares',!!profile&&shares().some(b=>b.textContent.includes('FluentFixture'))&&!document.getElementById('nPass'));
        const loginFiles=[];
        for(const [share,expected] of [['FluentFixture','fixture.txt'],[netFixture.secondShare,'segunda.txt']]){
          const b=shares().find(b=>b.querySelector('strong').textContent===share);
          b.dispatchEvent(new MouseEvent('dblclick',{bubbles:true}));
          await waitFor(()=>ct().entries.some(e=>e.name===expected),'read mounted share '+share);
          check('SMB '+share+' opens without another password',!document.getElementById('nPass')&&ct().path.startsWith('/'));
          loginFiles.push(ct().path+'/'+expected);
          goUp();await waitFor(()=>ct().path===rootTab&&shares().length>0,'Up returns to NAS root');
        }
        const share=netFixture.secondShare,mount=loginFiles[1].slice(0,-'/segunda.txt'.length);
        const stamp=String(Date.now()),leaf='Familia '+stamp;
        await nav(mount);check('Create a nested NAS test folder',(await api.mkdir(mount+'/'+leaf)).ok===1);
        await api.smartCopy(root+'/nested/needle.txt',mount+'/'+leaf);
        await loadDir();
        const folderTile=focusedPane().el.querySelector('[data-name="'+leaf+'"]');
        folderTile.dispatchEvent(new MouseEvent('contextmenu',{bubbles:true,cancelable:true}));
        document.querySelector('#ctx [data-pin-folder]').click();
        await waitFor(()=>document.querySelector('#nr-pins .nr-shortcut')?.textContent.includes(leaf),'logical NAS pin');
        const pins=(await api.netServers()).servers.find(s=>s.id===profile.id).pins;
        check('The favourite stores the share and subfolder without a mount path',pins.length===1&&pins[0].share===share&&pins[0].parts.join('/')===leaf&&!JSON.stringify(pins).includes(mount));
        await nav(rootTab);
        await NetworkManagement.refresh();check('Drop target starts disconnected',(await NetworkManagement.unmount({...profile,share})).ok===1);
        const sourceDir=root+'/envios-'+stamp;
        await api.mkdir(sourceDir);await api.smartCopy(root+'/hello.txt',sourceDir);
        const sent='Arrastre '+stamp+'.txt';await api.smartRename(sourceDir+'/hello.txt',sent);
        await openInOtherPane(sourceDir);
        const sourcePane=focusedPane(),nasPane=panes.find(p=>p!==sourcePane);
        const cardForDrop=()=>[...nasPane.el.querySelectorAll('[data-network-drop]')].find(b=>b.querySelector('strong').textContent===share);
        const src=sourcePane.el.querySelector('[data-name="'+sent+'"]'),card=cardForDrop();
        card.scrollIntoView({block:'nearest'});src.scrollIntoView({block:'nearest'});
        const point=node=>{const r=node.getBoundingClientRect();return {clientX:r.left+r.width/2,clientY:r.top+r.height/2,bubbles:true,button:0};};
        src.dispatchEvent(new MouseEvent('mousedown',point(src)));card.dispatchEvent(new MouseEvent('mousemove',point(card)));
        check('Dragging over a NAS card highlights the copy destination',card.classList.contains('dov')&&dragGhostEl.textContent.startsWith('Copiar'));
        card.dispatchEvent(new MouseEvent('mouseup',point(card)));
        await waitFor(async()=>(await api.transferList()).jobs.some(j=>j.sources.includes(sourceDir+'/'+sent)&&j.state==='completed'),'NAS card drop copy');
        check('An internal drop mounts the share, copies the file and keeps the original',(await api.stat(mount+'/'+sent)).ok===1&&(await api.stat(sourceDir+'/'+sent)).ok===1);
        Transfers.hide();toggleSplit();await nav(rootTab);
        const nativeName='Externo '+stamp+'.txt';await api.smartCopy(root+'/hello.txt',sourceDir);await api.smartRename(sourceDir+'/hello.txt',nativeName);
        const target=document.querySelector('#nr-pins .nr-shortcut');target.scrollIntoView({block:'nearest'});const pos=point(target);
        await handleNativeDrop({type:'drop',paths:[sourceDir+'/'+nativeName],position:{x:pos.clientX*devicePixelRatio,y:pos.clientY*devicePixelRatio}});
        await waitFor(async()=>(await api.transferList()).jobs.some(j=>j.sources.includes(sourceDir+'/'+nativeName)&&j.state==='completed'),'native card drop copy');
        check('A native drop on a pinned subfolder writes into that exact directory',(await api.stat(mount+'/'+leaf+'/'+nativeName)).ok===1&&(await api.stat(sourceDir+'/'+nativeName)).ok===1);
        Transfers.hide();
        const conflict=await target.copyDropped([sourceDir+'/'+nativeName]);
        await waitJob(conflict.id,'conflict');
        document.querySelector('[data-transfer-key="keep_both-'+conflict.id+'"]').click();
        await waitJob(conflict.id,'completed');Transfers.hide();
        check('A repeated network drop uses the normal keep-both conflict resolver',(await api.readdir(mount+'/'+leaf)).entries.filter(e=>e.name.startsWith('Externo '+stamp)).length===2);
        await api.saveCfg('smoke-pin-result',{name:leaf,files:[mount+'/'+sent,mount+'/'+leaf+'/'+nativeName]});
        const fresh=(await api.netServers()).servers.find(s=>s.id===profile.id);
        check('The NAS is saved once with both visited shares and no password',fresh.recent.length===2&&!JSON.stringify(fresh).includes(loc.pass));
        if(netFixture.wallet) {
          check('Saved SMB password is usable through the desktop keyring',fresh.wallet&&(await api.netServerOpen(fresh.id)).ok===1);
          check('Automatic login can be enabled for the saved NAS',(await api.netServerPolicy(fresh.id,'login')).ok===1);
          check('Forgetting the credential requests authentication again',(await api.netServerForget(fresh.id)).ok===1&&(await api.netServerOpen(fresh.id)).code==='auth');
        }
        for(const share of fresh.recent){await NetworkManagement.refresh();await NetworkManagement.unmount({...fresh,share});}
        if(netFixture.wallet){
          const before=(await api.transferList()).jobs.length;
          const pinLink=document.querySelector('#nr-pins .nr-shortcut');
          await pinLink.copyDropped([sourceDir+'/'+nativeName]);
          await waitFor(()=>document.getElementById('netBrowse')?.textContent==='Conectar y continuar','drop asks for missing credentials');
          document.querySelector('[data-net-cancel]').click();
          check('Cancelling authentication leaves the original and creates no transfer',(await api.transferList()).jobs.length===before&&(await api.stat(sourceDir+'/'+nativeName)).ok===1);
          const setup=await api.netServerSave({...loc,name:'NAS de prueba',wallet:true,policy:'login'});
          check('A login profile can be recreated after forgetting its credential',setup.ok===1);
          await api.saveCfg('smoke-login-files',loginFiles);
        }else await api.netServerRemove(fresh.id);
        await NetworkView.reload();await nav(root);
      }
    }
    if(netFixture.testKeys){
      const created=await api.netKeyCreate('tanatl_fixture');
      const keys=await api.netKeys(),k=keys.keys.find(k=>k.name==='tanatl_fixture');
      check('Desktop SSH key creation returns a public Ed25519 identity and fingerprint',!!created.ok&&k.public.startsWith('ssh-ed25519 ')&&k.fingerprint.startsWith('SHA256:'));
      check('Creating a second key cannot overwrite the first',(await api.netKeyCreate('tanatl_fixture')).ok===0);
      check('The desktop agent unlocks the selected key',(await api.netKeyUnlock('tanatl_fixture')).ok===1);
    }
    if(netFixture.sshPort){
      showNetDlg();
      const protocol=document.getElementById('nType');protocol.value='sshfs';protocol.dispatchEvent(new Event('change',{bubbles:true}));
      check('SSHFS selection uses port 22 and hides SMB controls',document.getElementById('nPort').value==='22'&&getComputedStyle(document.getElementById('netDomain')).display==='none'&&getComputedStyle(document.getElementById('netDiscover')).display==='none');
      const loc={type:'sshfs',host:'127.0.0.1',port:netFixture.sshPort,user:'fluentfixture',pass:'FluentFixtureOnly-2026'};
      showNetDlg(loc);document.getElementById('nPass').value=loc.pass;
      const waitIdle=async()=>{for(let i=0;i<200&&document.getElementById('netStatus')?.dataset.busy;i++)await sleep(100);};
      const waitTrust=async()=>{for(let i=0;i<150&&!document.getElementById('ui-dialog');i++)await sleep(100);return document.getElementById('ui-dialog-message')?.textContent||'';};
      document.getElementById('netBrowse').click();
      check('First SSH connection displays the actual server fingerprint',(await waitTrust()).includes(netFixture.sshFingerprint));
      document.querySelector('#ui-dialog .ui-dialog-cancel').click();await waitIdle();
      check('Declining SSH trust offers no folders and keeps connection unsaved',!_enumShares.length&&!(await api.loadCfg('networks',{})).locations.some(location=>location.type==='sshfs'));
      document.getElementById('netBrowse').click();
      check('Declined SSH key remains untrusted on retry',(await waitTrust()).includes(netFixture.sshFingerprint));
      document.querySelector('#ui-dialog .ui-dialog-accept').click();await waitIdle();
      check('SSHFS lists remote home, root and real folders',_enumShares.includes('.')&&_enumShares.includes('/')&&_enumShares.includes('folder with spaces'));
      check('SSHFS home and root labels are readable',document.getElementById('netShares').textContent.includes('Carpeta personal')&&document.getElementById('netShares').textContent.includes('Raíz del servidor'));
      document.getElementById('nPass').value='wrong-fixture-password';document.getElementById('nPass').dispatchEvent(new Event('input',{bubbles:true}));
      document.getElementById('netBrowse').click();await waitIdle();
      check('SSHFS rejects a wrong password without listing folders',!_enumShares.length&&document.getElementById('netStatus').textContent.includes('autenticación SSH'));
      document.getElementById('nPass').value=loc.pass;document.getElementById('nPass').dispatchEvent(new Event('input',{bubbles:true}));
      document.getElementById('netBrowse').click();await waitIdle();
      const folderIndex=_enumShares.indexOf('folder with spaces');
      check('SSHFS can retry after a password error',folderIndex>=0);
      document.querySelector(`[data-net-share="${folderIndex}"]`).click();await waitIdle();
      const saved=(await api.loadCfg('networks',{})).locations.find(location=>location.type==='sshfs'&&location.share==='folder with spaces');
      check('Selecting an SSH folder mounts and opens it',!!saved?.mountPath&&ct().path===saved.mountPath&&(await api.readdir(saved.mountPath)).entries.some(entry=>entry.name==='nested.txt'));
      check('SSHFS bookmark preserves protocol and port without password',saved.port===loc.port&&saved.user===loc.user&&!saved.pass);
      check('SSHFS mounted list keeps its connection metadata',(await api.netListMounted()).some(mount=>mount.path===saved.mountPath&&mount.type==='sshfs'&&mount.host===loc.host&&mount.port===loc.port));
      await NetworkManagement.refresh();
      const savedIndex=netLoc.locations.findIndex(location=>location.mountPath===saved.mountPath);
      document.querySelector(`[onclick="disconnectNet(${savedIndex})"]`).click();
      await waitFor(()=>NetworkManagement.statusFor(netLoc.locations[savedIndex]).state==='disconnected','SSHFS sidebar disconnect');
      check('Sidebar disconnect unmounts managed SSHFS',(await api.netListMounted()).every(mount=>mount.path!==saved.mountPath));
      await mountNet(savedIndex);document.getElementById('nPass').value=loc.pass;
      document.getElementById('netBrowse').click();await waitIdle();
      document.querySelector(`[data-net-share="${_enumShares.indexOf('folder with spaces')}"]`).click();await waitIdle();
      check('Sidebar reconnect reuses the trusted SSH identity',NetworkManagement.statusFor(netLoc.locations[savedIndex]).state==='connected'&&(await api.readdir(ct().path)).entries.some(entry=>entry.name==='nested.txt'));

      if(netFixture.freshSshAccount){
        // Only the disposable SSH fixture opts into installing this synthetic public key.
        const home=await api.netMount({...loc,share:'.'});
        check('SSH fixture home is accessible',!!home.ok);
        const sshDir=home.mountPath+'/.ssh';
        if(!(await api.stat(sshDir)).ok)await api.mkdir(sshDir);
        const authorized=sshDir+'/authorized_keys';
        if((await api.stat(authorized)).ok)throw Error('The SSH fixture requires a fresh test account');
        const copied=await api.smartCopy(root+'/.ssh/tanatl_fixture.pub',sshDir);
        check('The SSH test server accepts the temporary public key file',copied.ok===1&&(await api.smartRename(sshDir+'/tanatl_fixture.pub','authorized_keys')).ok===1);
        try{
          await nav(NetworkView.root);await showServerDialog();
          const type=document.getElementById('nType');type.value='sshfs';type.dispatchEvent(new Event('change',{bubbles:true}));
          document.getElementById('nHost').value=loc.host;document.getElementById('nPort').value=loc.port;
          document.getElementById('nUser').value=loc.user;document.getElementById('nr-identity').value='tanatl_fixture';
          document.getElementById('netBrowse').click();await waitIdle();
          if(document.getElementById('netStatus'))throw Error('SSH con llave de prueba: '+document.getElementById('netStatus').textContent);
          const server=(await api.netServers()).servers.find(p=>p.type==='sshfs');
          check('The selected SSH key opens the real server root without a password',server?.identity==='tanatl_fixture'&&ct().entries.some(e=>e.name==='etc'));
          const sshPin={share:'/',parts:['home',loc.user,'folder with spaces']};
          check('SSHFS also accepts a logical favourite below its root',(await api.netPinSet(server.id,sshPin,true)).ok===1);
          await NetworkView.reload();
          const favorite=[...document.querySelectorAll('#nr-pins .nr-shortcut')].find(b=>b.querySelector('strong').textContent==='folder with spaces');
          const localDir=root+'/envio-ssh';await api.mkdir(localDir);await api.smartCopy(root+'/hello.txt',localDir);
          const file='SSH '+Date.now()+'.txt';await api.smartRename(localDir+'/hello.txt',file);
          const transfer=await favorite.copyDropped([localDir+'/'+file]);await waitJob(transfer.id,'completed');Transfers.hide();
          check('A copy to a nested SSHFS favourite lands in the remote directory',(await api.stat(home.mountPath+'/folder with spaces/'+file)).ok===1);
          await api.netPinSet(server.id,sshPin,false);await NetworkView.reload();
          await NetworkManagement.refresh();await NetworkManagement.unmount({...server,share:'/'});
        }finally{
          const revoked=await api.smartRename(authorized,'tanatl-revoked-'+Date.now()+'.pub');
          check('The disposable SSH account revokes the test key',revoked.ok===1);
          await NetworkManagement.refresh();await NetworkManagement.unmount({...loc,share:'.'});
        }
      }

      await nav(root);
    }
    await api.saveCfg('smoke', {text:'carmín', theme:'dvg'});
    check('Configuration persists', (await api.loadCfg('smoke', {})).text === 'carmín');
    const first = tabs.length; addTab(root + '/created'); await sleep(350);
    check('Tabs navigate', tabs.length === first + 1 && ct().path === root + '/created');
    ct().sel=new Set([root+'/created/renamed.txt']);
    const deletion=deleteSel(); await sleep(100);
    document.querySelector('#ui-dialog .ui-dialog-accept').click(); await deletion;
    check('Confirmed trash updates the real directory', !(await api.readdir(root+'/created')).entries.some(e=>e.name==='renamed.txt'));
    await api.smartCopy(root+'/hello.txt',root+'/created');await loadDir();ct().sel=new Set([root+'/created/hello.txt']);
    const cancelled=permDeleteSel();await sleep(100);document.querySelector('#ui-dialog .ui-dialog-cancel').click();await cancelled;
    check('Cancel permanent deletion preserves real fixture',(await api.stat(root+'/created/hello.txt')).ok===1);
    const permanent=permDeleteSel();await sleep(100);document.querySelector('#ui-dialog .ui-dialog-accept').click();await permanent;
    check('Confirmed permanent deletion removes only selected fixture',(await api.stat(root+'/created/hello.txt')).ok===0&&(await api.stat(root+'/hello.txt')).ok===1);
    // New file tools use only this smoke fixture, including trash selection.
    await api.mkdir(root+'/tools');
    await api.smartCopy(root+'/hello.txt',root+'/tools');
    await api.smartCopy(root+'/preview.txt',root+'/tools');
    check('Undo records a rename',(await api.smartRename(root+'/tools/hello.txt','undo-name.txt')).ok===1&&(await api.undoStatus()).available);
    check('Undo restores the original name',(await api.undo()).ok===1&&(await api.stat(root+'/tools/hello.txt')).ok===1);
    await nav(root+'/tools');ct().sel=new Set([root+'/tools/hello.txt',root+'/tools/preview.txt']);
    await FileTools.bulkRename();
    check('Bulk rename displays reviewed names',document.querySelector('.file-tools-preview').textContent.includes('Archivo-001.txt'));
    [...document.querySelectorAll('.file-tools-dialog button')].find(b=>b.textContent==='Aplicar cambios').click();
    await waitFor(()=>(api.stat(root+'/tools/Archivo-001.txt')).then(r=>r.ok===1),'bulk rename apply');
    await waitFor(()=>!document.querySelector('.file-tools-dialog'),'bulk dialog closes');
    check('Bulk rename changes both fixture files',(await api.stat(root+'/tools/Archivo-002.txt')).ok===1);
    check('Undo restores a complete rename batch',(await api.undo()).ok===1&&(await api.stat(root+'/tools/preview.txt')).ok===1);
    await api.mkdir(root+'/tools/copied');
    const toolJob=await api.transferStart({sources:[root+'/tools/hello.txt'],destination:root+'/tools/copied',action:'copy'});
    await waitJob(toolJob.id,'completed');
    check('Undo copy sends only the copy to trash',(await api.undo()).ok===1&&(await api.stat(root+'/tools/copied/hello.txt')).ok===0&&(await api.stat(root+'/tools/hello.txt')).ok===1);
    const trashedCopy=(await api.trashList()).items.find(i=>i.original===root+'/tools/copied/hello.txt');
    check('Trash lists original paths',!!trashedCopy);
    await FileTools.trash();
    const trashRow=[...document.querySelectorAll('.file-tools-trash-row')].find(row=>row.textContent.includes(root+'/tools/copied/hello.txt'));
    check('Trash UI renders native entries',!!trashRow);
    trashRow.querySelector('input').click();
    [...document.querySelectorAll('.file-tools-dialog button')].find(b=>b.textContent==='Restaurar seleccionados').click();
    await waitFor(()=>document.getElementById('ui-dialog'),'restore confirmation');
    document.querySelector('#ui-dialog .ui-dialog-accept').click();
    await waitFor(()=>(api.stat(root+'/tools/copied/hello.txt')).then(r=>r.ok===1),'trash restore');
    check('Trash restores the selected file',(await api.stat(root+'/tools/copied/hello.txt')).ok===1);
    await waitFor(()=>document.querySelector('.file-tools-dialog')?.dataset.busy!=='true','trash restore finished');
    document.querySelector('.file-tools-dialog').close();
    await api.trash(root+'/tools/copied/hello.txt');
    const toPurge=(await api.trashList()).items.find(i=>i.original===root+'/tools/copied/hello.txt');
    check('Empty trash requires explicit confirmation',(await api.trashEmpty({ids:[toPurge.id]})).ok===0);
    check('Empty trash removes only the reviewed selection',(await api.trashEmpty({ids:[toPurge.id],confirmed:true})).ok===1&&!(await api.trashList()).items.some(i=>i.id===toPurge.id));
    check('External drive section and native inventory exist',document.getElementById('sidebar').textContent.includes('Unidades externas')&&Array.isArray((await api.deviceList()).devices));
    showCtx({preventDefault(){},stopPropagation(){},clientX:20,clientY:20},root+'/fixture.rar',false,false,false);
    check('Context menu exposes ZIP 7z and RAR',document.getElementById('ctx').textContent.includes('ZIP, 7z, RAR'));hideCtx();
    const takeRequests=api.takeFileRequests;api.takeFileRequests=async()=>[{folder:root+'/tools',select:['preview.txt']}];
    await openFileRequests();api.takeFileRequests=takeRequests;
    check('Show in folder selects the requested item',ct().path===root+'/tools'&&ct().sel.has(root+'/tools/preview.txt'));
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
    const searchFor=query=>{
      const box=document.getElementById('searchBox');
      box.value=query;
      box.dispatchEvent(new Event('input',{bubbles:true}));
    };
    await nav(root);
    document.body.dispatchEvent(new KeyboardEvent('keydown',{key:'F3',bubbles:true}));
    check('F3 focuses the search field',document.activeElement.id==='searchBox');
    const searchTab=ct(),otherTab=newTab(root+'/nested');
    searchFor('hello.txt');
    await assignTabToPane(focusedPaneIdx,otherTab);
    await waitFor(()=>!searchTab.searching,'background tab search');
    check('Debounced search stays with its original tab',searchTab.searchResults.has(root+'/collision-source/hello.txt')&&!ct().search);
    await assignTabToPane(focusedPaneIdx,searchTab.id);
    const topLevel=root+'/hello.txt',duplicate=root+'/collision-source/hello.txt';
    const selectedPaths=()=>[...focusedPane().el.querySelectorAll('.sel[data-path]')].map(tile=>tile.dataset.path);
    setVM('grid');
    check('Grid disambiguates equal search results by their folders',
      tileForPath(focusedPane(),topLevel).querySelector('.result-folder')?.textContent==='Carpeta actual'&&
      tileForPath(focusedPane(),duplicate).querySelector('.result-folder')?.textContent==='./collision-source');
    const duplicateTile=tileForPath(focusedPane(),duplicate);
    duplicateTile.click();
    QuickPreview.open();
    await waitFor(()=>document.getElementById('quick-preview-text')?.textContent.includes('Replacement fixture'),'preview of nested duplicate');
    await copySelection('copy');
    const copied=await api.clipGet();
    check('Search selects and copies only the clicked path among equal names',
      JSON.stringify(selectedPaths())===JSON.stringify([duplicate])&&JSON.stringify(copied.paths)===JSON.stringify([duplicate]));
    duplicateTile.dispatchEvent(new MouseEvent('mousedown',{bubbles:true,button:0}));
    const pathsPreparedForDrag=dragState?.paths||[];
    duplicateTile.dispatchEvent(new MouseEvent('mouseup',{bubbles:true,button:0}));
    await api.cancelNativeDrag();
    check('Dragging a search result prepares only its exact path',
      JSON.stringify(pathsPreparedForDrag)===JSON.stringify([duplicate]));
    const renamed=root+'/collision-source/hello-renamed.txt';
    await startRename(duplicate);
    const renameInput=focusedPane().el.querySelector('.rename-input');
    renameInput.value='hello-renamed.txt';
    renameInput.dispatchEvent(new KeyboardEvent('keydown',{key:'Enter',bubbles:true}));
    await waitFor(async()=>!ct().searching&&!tileForPath(focusedPane(),duplicate)&&(await api.stat(renamed)).ok===1,'rename nested duplicate');
    check('Rename in search preserves the identically named root file',
      (await api.stat(topLevel)).ok===1&&(await api.stat(duplicate)).ok===0&&!tileForPath(focusedPane(),duplicate));
    searchFor(' hello*.txt ');
    check('Editing the query immediately clears earlier recursive rows and selection',
      !tileForPath(focusedPane(),topLevel)&&selectedPaths().length===0);
    await waitFor(()=>!ct().searching,'wildcard search');
    check('Wildcard search matches the current folder and its subfolders with one row per path',
      ct().filtered.filter(entry=>entry.path===topLevel).length===1&&!!tileForPath(focusedPane(),renamed));
    const result=tileForPath(focusedPane(),renamed);
    check('Unique search names keep a single grid caption',!result.querySelector('.result-folder'));
    result.dispatchEvent(new MouseEvent('contextmenu',{bubbles:true,cancelable:true}));
    [...document.querySelectorAll('#ctx .ci')].find(item=>item.textContent.includes('Mostrar en su carpeta')).click();
    await waitFor(()=>ct().path===root+'/collision-source'&&selectedPaths().includes(renamed),'show matching file in parent');
    check('Show in folder reveals the exact result and clears the query',!ct().search&&selectedPaths().length===1);
    await nav(root);searchFor('hello*.txt');
    await waitFor(()=>!ct().searching,'search before trash');
    tileForPath(focusedPane(),renamed).click();
    const trashSearchResult=deleteSel();
    await waitFor(()=>document.querySelector('#ui-dialog .ui-dialog-accept'),'trash search result confirmation');
    document.querySelector('#ui-dialog .ui-dialog-accept').click();
    await trashSearchResult;
    check('Trashing a recursive result removes only that path',
      (await api.stat(topLevel)).ok===1&&(await api.stat(renamed)).ok===0&&!tileForPath(focusedPane(),renamed));
    searchFor('hello*');
    await waitFor(()=>!ct().searching,'search before refresh');
    await api.mkdir(root+'/nested/hello-after-search');
    document.getElementById('searchBox').dispatchEvent(new KeyboardEvent('keydown',{key:'F5',bubbles:true}));
    await waitFor(()=>!ct().searching&&tileForPath(focusedPane(),root+'/nested/hello-after-search'),'F5 refreshes recursive matches');
    check('F5 repeats the active search and finds new nested results',ct().search==='hello*');
    await nav(root);
    // Native IPC, actual dialog controls and a real WebKit layout on Wayland.
    const clickTool=label=>[...document.querySelectorAll('.file-tools-dialog button')].find(b=>b.textContent===label)?.click();
    document.querySelector('button[onclick="PowerTools.open()"]').click();
    await waitFor(()=>document.querySelector('button[data-tool-id="search"]'),'catalog loaded on demand');
    clickTool('Administrar herramientas');
    await waitFor(()=>document.querySelector('input[data-tool-id="hash"]'),'registry choices');
    const hashToggle=()=>document.querySelector('input[data-tool-id="hash"]');
    hashToggle().click();
    await waitFor(async()=>!(await api.toolCatalog()).tools.find(t=>t.id==='hash').enabled,'disabled hash saved');
    clickTool('‹ Herramientas');
    await waitFor(()=>document.querySelector('button[data-tool-id="search"]'),'catalog reopened');
    check('Disabled tool is absent from the launcher',!document.querySelector('button[data-tool-id="hash"]'));
    clickTool('Administrar herramientas');
    await waitFor(()=>hashToggle(),'registry reopened');
    hashToggle().click();
    await waitFor(async()=>(await api.toolCatalog()).tools.find(t=>t.id==='hash').enabled,'enabled hash saved');
    clickTool('‹ Herramientas');
    await waitFor(()=>document.querySelector('button[data-tool-id="hash"]'),'hash available again');
    check('Registry exposes real optional program availability',(await api.toolCatalog()).tools.filter(t=>t.program).every(t=>typeof t.available==='boolean'));

    clickTool('Búsqueda avanzada');
    const advancedFields=document.querySelectorAll('.tools-field input');
    advancedFields[0].value='*.txt';advancedFields[1].value='txt';advancedFields[6].value='recursive match';
    const searchAt=window.performance.now();
    clickTool('Buscar');
    await waitFor(()=>!ct().searching && ct().filtered.length===1,'advanced search result');
    timings.contentSearchMs=Math.round(window.performance.now()-searchAt);
    check('Advanced text and metadata filters exclude local nonmatches',ct().filtered[0].path===root+'/nested/needle.txt');
    await nav(root+'/advanced-search');
    await PowerTools.open();clickTool('Búsqueda avanzada');
    await waitFor(()=>document.querySelector('.tools-field textarea'),'advanced search options');
    const searchControl=(label)=>[...document.querySelectorAll('.tools-field')]
      .find(row=>row.firstChild.textContent===label).querySelector('input,select,textarea');
    searchControl('Nombre o patrón').value='^\\.?report[0-9]+\\.';
    searchControl('Usar expresión regular en el nombre').click();
    searchControl('Incluir archivos y carpetas ocultos').click();
    searchControl('Tipo de archivo').value='document';
    searchControl('Carpetas adicionales, una ruta por línea').value=root+'/advanced-other';
    searchControl('Excluir carpetas por nombre o ruta, una por línea').value='omit';
    clickTool('Buscar');
    await waitFor(()=>!ct().searching,'advanced search across folders');
    check('Advanced search combines roots, exclusions, regex, hidden files and type',
      ct().filtered.map(entry=>entry.name).sort().join(',')==='.Report3.txt,Report1.txt');
    await nav(root);
    const productDir=root+'/productividad';
    await nav(productDir);
    const pickPowerContext=async (path, selection, title)=>{
      ct().sel=new Set(selection);
      showCtx(new MouseEvent('contextmenu',{clientX:200,clientY:200}),path,false,path.endsWith('.png'),false);
      await waitFor(()=>[...document.querySelectorAll('#ctx button')].some(button=>button.textContent===title),'productivity context menu');
      [...document.querySelectorAll('#ctx button')].find(button=>button.textContent===title).click();
    };
    const visualClose=async()=>{
      clickTool('Cerrar');
      await waitFor(()=>!document.querySelector('.file-tools-dialog'),'close productivity tool');
    };
    await PowerTools.open(productDir);clickTool('Administrador de conexiones');
    await waitFor(()=>document.querySelector('.file-tools-body')?.textContent.includes('Crear perfil SFTP, NFS o WebDAV'),'connections dashboard');
    clickTool('Crear perfil SFTP, NFS o WebDAV');
    const setting=label=>[...document.querySelectorAll('.file-tools-fields label')].find(n=>n.firstChild.textContent.trim()===label)?.querySelector('input,select');
    setting('Protocolo').value='davs';setting('Protocolo').dispatchEvent(new Event('change'));setting('Nombre').value='WebDAV sintético';setting('Servidor').value='qa.invalid';
    clickTool('Guardar perfil');await waitFor(()=>document.querySelector('.file-tools-body')?.textContent.includes('WebDAV sintético'),'saved connection');
    check('Connection manager saves chosen profiles without contacting the host',(await api.desktopTool('connectionList',productDir)).profiles.some(x=>x.profile.host==='qa.invalid'&&!x.mountPath));
    await visualClose();
    const gitFixture=root+'/repositorio de prueba';
    if((await api.stat(gitFixture+'/.git')).ok===1){
      await nav(gitFixture);await PowerTools.open(gitFixture);clickTool('Panel Git');
      await waitFor(()=>document.querySelector('.file-tools-body')?.textContent.includes('Informe inicial'),'git commit history');
      const changes=[...document.querySelectorAll('.file-tools-body details')].find(d=>d.querySelector('summary').textContent.startsWith('Cambios e ignorados'));
      changes.open=true;clickTool('Comparar lado a lado');
      await waitFor(()=>document.querySelector('table.visual-text')?.textContent.includes('Segunda línea'),'git comparison');
      check('Git panel compares the working tree with the reviewed index',document.querySelector('table.visual-text').textContent.includes('Primera línea'));
      await visualClose();await nav(productDir);
    }
    const autoDest=root+'/medicion/salida';
    const draft={version:1,name:'Archivar PDF de prueba',description:'Regla del smoke',sources:[productDir],
      destination:autoDest,kind:'file',any:false,conditions:[{type:'extension',value:'pdf'}],excluded:[],
      action:'copy',limit:50,priority:5};
    const savedRule=await api.automationSave(draft);
    check('A new rule is saved disabled',savedRule.ok===1 && (await api.automationList()).rules.some(r=>r.id===savedRule.id&&!r.enabled));
    await PowerTools.open(productDir);
    clickTool('Reglas de archivos');
    await waitFor(()=>document.querySelector('.file-tools-body')?.textContent.includes('Archivar PDF de prueba · Desactivada'),'saved rule visible');
    clickTool('Archivar PDF de prueba · Desactivada');
    clickTool('Simular regla');
    await waitFor(()=>document.querySelector('.tools-conversion-results')?.textContent.includes(autoDest+'/documento.pdf'),'rule preview result');
    check('A simulated copy shows the real destination without writing it',
      (await api.stat(autoDest+'/documento.pdf')).ok!==1&&(await api.stat(productDir+'/documento.pdf')).ok===1);
    check('The simulation appears in the task center',
      (await api.taskList()).tasks.some(t=>t.kind==='automationPreview' && t.state==='completed'));
    const execute=[...document.querySelectorAll('.file-tools-body button')].find(b=>/^Copiar [1-9].* archivos? simulados?$/.test(b.textContent));
    check('A saved simulated selection offers manual execution',!!execute);
    execute.click();
    await waitFor(()=>document.querySelector('#ui-dialog .ui-dialog-accept'),'manual rule confirmation');
    document.querySelector('#ui-dialog .ui-dialog-accept').click();
    await waitFor(async()=>(await api.stat(autoDest+'/documento.pdf')).ok===1,'simulated file copied');
    await waitFor(async()=>(await api.automationList()).runs.some(r=>r.ruleId===savedRule.id&&r.state==='completed'),'durable rule history');
    check('Manual rule executes the selection and preserves the source',(await api.stat(productDir+'/documento.pdf')).ok===1);
    clickTool('Volver a la regla');
    const ruleControl=name=>[...document.querySelectorAll('.file-tools-fields label')].find(n=>n.firstChild.textContent===name)?.querySelector('select,input');
    const op=ruleControl('Acción prevista');
    op.value='rename';op.dispatchEvent(new Event('change'));
    ruleControl('Prefijo del nombre').value='archivado-';
    clickTool('Simular regla');
    await waitFor(()=>document.querySelector('.tools-conversion-results')?.textContent.includes(productDir+'/archivado-documento.pdf'),'rename simulation');
    check('Rename preview stays in its source folder and leaves both paths untouched',
      (await api.stat(productDir+'/archivado-documento.pdf')).ok!==1 && (await api.stat(productDir+'/documento.pdf')).ok===1);
    await visualClose();
    const organization={...draft,name:'Ordenar copia por extensión',action:'byExtension',sources:[autoDest]};
    const organizationRule=await api.automationSave(organization);
    check('The organization rule is saved disabled',organizationRule.ok===1);
    await PowerTools.open(productDir);clickTool('Reglas de archivos');
    await waitFor(()=>document.querySelector('.file-tools-body')?.textContent.includes('Ordenar copia por extensión · Desactivada'),'organization rule');
    clickTool('Ordenar copia por extensión · Desactivada');
    clickTool('Simular regla');
    const organized=autoDest+'/pdf/documento.pdf';
    await waitFor(()=>document.querySelector('.tools-conversion-results')?.textContent.includes(organized),'nested organization destination');
    check('Organization preview shows the folder and preserves the original',
      document.querySelector('.tools-conversion-results').textContent.includes('Crear carpeta · '+autoDest+'/pdf') &&
      (await api.stat(autoDest+'/pdf')).ok!==1 && (await api.stat(autoDest+'/documento.pdf')).ok===1);
    clickTool('Mover 1 archivo simulado');
    await waitFor(()=>document.querySelector('#ui-dialog .ui-dialog-accept'),'organization confirmation');
    document.querySelector('#ui-dialog .ui-dialog-accept').click();
    await waitFor(async()=>(await api.automationList()).runs.some(r=>r.ruleId===organizationRule.id&&r.state==='completed'),'organization completed');
    check('The confirmed rule moves only the simulated file into the new folder',
      (await api.stat(organized)).ok===1 && (await api.stat(autoDest+'/documento.pdf')).ok!==1 &&
      (await api.stat(productDir+'/documento.pdf')).ok===1);
    await visualClose();
    const editedFolder=autoDest+'/pdf';
    const editedFile=editedFolder+'/revisado-documento.pdf';
    const localEdit={...draft,sources:[editedFolder],destination:null};
    async function applyLocalEdit(name,options,command){
      const saved=await api.automationSave({...localEdit,...options,name});
      check('Saved local rule '+name,saved.ok===1);
      await PowerTools.open(productDir);
      clickTool('Reglas de archivos');
      await waitFor(()=>document.querySelector('.file-tools-body')?.textContent.includes(name+' · Desactivada'),'saved local edit');
      clickTool(name+' · Desactivada');
      clickTool('Simular regla');
      await waitFor(()=>[...document.querySelectorAll('.file-tools-dialog button')].some(b=>b.textContent===command),'authorized edit command');
      clickTool(command);
      await waitFor(()=>document.querySelector('#ui-dialog .ui-dialog-accept'),'local edit consent');
      document.querySelector('#ui-dialog .ui-dialog-accept').click();
      await waitFor(async()=>(await api.automationList()).runs.some(r=>r.ruleId===saved.id&&r.state==='completed'),'local rule completed');
      await visualClose();
    }
    await applyLocalEdit('Renombrado probado',{action:'rename',argument:'revisado-'},'Renombrar 1 archivo simulado');
    check('Local rename publishes the expected name',(await api.stat(editedFile)).ok===1&&(await api.stat(organized)).ok!==1);
    await applyLocalEdit('Etiqueta probada',{action:'tag',argument:'Revisado'},'Etiquetar 1 archivo simulado');
    check('Local tag keeps the edited file',(await api.stat(editedFile)).ok===1);
    await applyLocalEdit('Carpeta por nombre probada',{action:'createFolder',destination:autoDest},'Crear carpetas para 1 archivo simulado');
    check('Local folder creation publishes the stem and keeps the file',
      (await api.stat(autoDest+'/revisado-documento')).ok===1&&(await api.stat(editedFile)).ok===1);
    const catalog=(await api.toolCatalog()).tools;
    check('Intelligence and the command palette are off by default',
      ['imageSimilarity','contentIndex','semanticIndex','palette'].every(id=>catalog.some(t=>t.id===id&&!t.enabled)));
    for(const id of ['contentIndex','imageSimilarity','palette'])await api.setToolEnabled(id,true);
    await nav(productDir);
    await PowerTools.open(productDir,'palette');
    await waitFor(()=>document.querySelector('.file-tools-body input[type=search]'),'optional command palette');
    const paletteInput=document.querySelector('.file-tools-body input[type=search]');
    paletteInput.value='documentos';paletteInput.dispatchEvent(new Event('input'));
    check('Universal palette filters the enabled command catalog in Spanish',
      [...document.querySelectorAll('.file-tools-body button')].some(b=>b.textContent==='Buscar en documentos · Inteligencia local'));
    clickTool('Buscar en documentos · Inteligencia local');
    await waitFor(()=>document.querySelector('.file-tools-body')?.textContent.includes('Crear o actualizar índice'),'text index controls');
    clickTool('Crear o actualizar índice');
    await waitFor(()=>document.querySelector('#ui-dialog .ui-dialog-accept'),'index consent');
    document.querySelector('#ui-dialog .ui-dialog-accept').click();
    await waitFor(()=>document.querySelector('.file-tools-body .tools-results')?.textContent.includes('archivos en el índice'),'text indexed');
    document.querySelector('.file-tools-body input[type=search]').value='Tanatl';
    clickTool('Buscar');
    await waitFor(()=>document.querySelector('.file-tools-body .tools-results')?.textContent.includes('informe.odt'),'ODT extracted');
    check('FTS finds real excerpts extracted from a local OpenDocument file',
      document.querySelector('.file-tools-body .tools-results').textContent.includes('[Tanatl]'));
    clickTool('Eliminar índice');
    await waitFor(()=>document.querySelector('#ui-dialog .ui-dialog-accept'),'index removal consent');
    document.querySelector('#ui-dialog .ui-dialog-accept').click();
    await waitFor(()=>document.querySelector('.file-tools-body .tools-results')?.textContent.includes('Índice eliminado.'),'private index removed');
    await visualClose();
    await PowerTools.open(productDir);
    clickTool('Imágenes similares');
    await waitFor(()=>document.querySelector('.file-tools-body input[type=number]'),'similarity controls');
    document.querySelector('.file-tools-body input[type=number]').value='24';
    clickTool('Crear o actualizar índice');
    await waitFor(()=>document.querySelector('#ui-dialog .ui-dialog-accept'),'perceptual consent');
    document.querySelector('#ui-dialog .ui-dialog-accept').click();
    await waitFor(()=>document.querySelector('.file-tools-body .tools-results')?.textContent.includes('archivos en el índice'),'image hashes indexed');
    clickTool('Buscar similitudes');
    await waitFor(()=>document.querySelector('.file-tools-body .tools-results')?.textContent.includes('similitud'),'image pair from hashes');
    clickTool('Comparar lado a lado');
    await waitFor(()=>[...document.querySelectorAll('.file-tools-dialog button')].some(button=>button.textContent==='Comparar archivos'),'similarity pair selected');
    clickTool('Comparar archivos');
    await waitFor(()=>document.querySelectorAll('.visual-images img').length===2,'perceptual result side by side');
    check('Perceptual matches open the shared visual comparator',true);
    await visualClose();
    const textLeft=productDir+'/texto origen.txt',textRight=productDir+'/texto destino.txt';
    await pickPowerContext(textLeft,[textLeft,textRight],'Comparación visual…');
    await waitFor(()=>[...document.querySelectorAll('.file-tools-dialog button')].some(button=>button.textContent==='Comparar archivos'),'text pair controls');
    clickTool('Comparar archivos');
    await waitFor(()=>document.querySelector('.visual-text tbody tr[data-kind=changed]'),'visual text diff');
    const diff=document.querySelector('.visual-text');
    check('Visual text diff aligns added, deleted and modified lines and escapes markup',
      !!diff.querySelector('[data-kind=added]')&&!!diff.querySelector('[data-kind=removed]')&&
      diff.textContent.includes('<img data-unsafe-visual src=x>')&&!diff.querySelector('img'));
    await visualClose();
    const imageLeft=productDir+'/imagen origen.png',imageRight=productDir+'/imagen destino.png';
    await pickPowerContext(imageLeft,[imageLeft,imageRight],'Comparación visual…');
    await waitFor(()=>[...document.querySelectorAll('.file-tools-dialog button')].some(button=>button.textContent==='Comparar archivos'),'image pair controls');
    clickTool('Comparar archivos');
    await waitFor(()=>document.querySelectorAll('.visual-images img').length===2,'side-by-side comparison');
    clickTool('Antes y después');
    await waitFor(()=>document.querySelector('.file-tools-body input[type=range]'),'comparison divider');
    check('Image comparison can switch from side-by-side to a keyboard-adjustable split',
      document.querySelectorAll('.visual-image-stack img').length===2);
    clickTool('Diferencias');
    await waitFor(()=>document.querySelector('canvas.visual-difference'),'visual difference map');
    check('Image comparison renders a real difference map',document.querySelector('canvas.visual-difference').width===160);
    await visualClose();
    const documentPair=await api.analyzeFiles(++searchSeq,'visualCompare',root+'/preview.pdf',productDir+'/documento.pdf',2);
    check('Visual comparison renders the requested page of each PDF',
      documentPair.pdf&&documentPair.left.page===2&&documentPair.right.page===2&&documentPair.left.imageBase64.length>100);
    if((await api.conversionCapabilities()).images){
      await pickPowerContext(imageLeft,[imageLeft,imageRight],'Convertir archivos…');
      await waitFor(()=>document.querySelector('.file-tools-fields select'),'conversion settings');
      [...document.querySelectorAll('.file-tools-fields select')][1].value='jpeg';
      clickTool('Iniciar conversión');
      await waitFor(()=>document.querySelector('.tools-conversion-results')?.textContent.includes('imagen origen (2).jpg'),'native conversion output');
      check('Batch conversion keeps both origins and puts numbered outputs next to occupied names',
        (await api.stat(imageLeft)).ok===1&&(await api.stat(imageRight)).ok===1&&
        (await api.stat(productDir+'/imagen origen.jpg')).stats.size===14&&
        (await api.stat(productDir+'/imagen origen (2).jpg')).ok===1&&
        (await api.stat(productDir+'/imagen destino.jpg')).ok===1);
      check('The completed conversion appears with both items in the unified task center',
        (await api.taskList()).tasks.some(task=>task.kind==='convert'&&task.state==='completed'&&task.itemsDone===2&&task.itemsTotal===2));
      await visualClose();
    }
    const officeCaps=await api.conversionCapabilities();
    if(officeCaps.documents){
      const path=productDir+'/informe.odt';
      await pickPowerContext(path,[path],'Convertir archivos…');
      await waitFor(()=>document.querySelector('.file-tools-body')?.textContent.includes('Motor previsto · LibreOffice aislado'),'document converter');
      clickTool('Iniciar conversión');
      await waitFor(()=>document.querySelector('.tools-conversion-results')?.textContent.includes('informe.pdf'),'document export',300);
      check('Isolated document conversion from the explorer creates a PDF and keeps the original',
        (await api.stat(productDir+'/informe.pdf')).stats.size>100 && (await api.stat(path)).ok===1);
      await visualClose();
      const sheet=productDir+'/tabla.xlsx';
      await pickPowerContext(sheet,[sheet],'Convertir archivos…');
      if(officeCaps.spreadsheetLimitation){
        await waitFor(()=>document.querySelector('.file-tools-body')?.textContent.includes(officeCaps.spreadsheetLimitation),'spreadsheet version limitation');
        check('Incompatible Calc build explains the limitation before starting a task',
          [...document.querySelectorAll('.file-tools-body button')].find(b=>b.textContent==='Iniciar conversión')?.disabled === true);
      } else {
        await waitFor(()=>document.querySelector('.file-tools-body')?.textContent.includes('Motor previsto · LibreOffice aislado'),'spreadsheet converter');
        clickTool('Iniciar conversión');
        await waitFor(()=>document.querySelector('.tools-conversion-results')?.textContent.includes('tabla.pdf'),'spreadsheet export',300);
        check('Supported Calc installation exports the synthetic spreadsheet',
          (await api.stat(productDir+'/tabla.pdf')).stats.size>100 && (await api.stat(sheet)).ok===1);
      }
      await visualClose();
    }
    if((await api.conversionCapabilities()).audioVideo && (await api.stat(root+'/video.mp4')).ok===1){
      await nav(root);
      const path=root+'/video.mp4';
      await pickPowerContext(path,[path],'Convertir archivos…');
      const control=label=>[...document.querySelectorAll('.file-tools-fields label')].find(n=>n.firstChild.textContent===label)?.querySelector('select,input');
      await waitFor(()=>control('Aceleración') && document.querySelector('.file-tools-body').textContent.includes('Motor previsto'),'video encoder probe');
      const pick=(name,value)=>{const input=control(name);input.value=value;input.dispatchEvent(new Event('change'));};
      pick('Perfil multimedia','Video 720p');pick('Aceleración','cpu');
      check('Video preset previews the real CPU encoder and resolution',
        control('Altura máxima en píxeles').value==='720'&&document.querySelector('.file-tools-body').textContent.includes('CPU · libx264'));
      const profileName=document.querySelector('input[aria-label="Nombre del perfil"]');
      profileName.closest('details').open=true;profileName.value='Prueba 720p';clickTool('Guardar perfil');
      await waitFor(async()=>!!(await api.loadCfg('conversion-profiles',{}))['Prueba 720p'],'saved conversion profile');
      clickTool('Iniciar conversión');
      await waitFor(()=>document.querySelector('.tools-conversion-results')?.textContent.includes('video (2).mp4'),'video CPU conversion');
      check('Conversion through the video preset publishes a playable-sized file',(await api.stat(root+'/video (2).mp4')).stats.size>100);
      await visualClose();
      const native=await api.conversionCapabilities('video');
      const encoder=native.engines?.find(e=>e.codec==='h264');
      if(encoder){
        const gpuPath=root+'/video gpu.mp4';
        await pickPowerContext(gpuPath,[gpuPath],'Convertir archivos…');
        await waitFor(()=>control('Aceleración') && !control('Aceleración').options[3].disabled,'verified GPU choices');
        pick('Aceleración','manual'); pick('Codificador y dispositivo',encoder.id);
        await waitFor(()=>document.querySelector('.file-tools-body')?.textContent.includes('Motor previsto · '+encoder.encoder+' · '+encoder.device),'GPU selection probe');
        check('Manual acceleration names the tested device before conversion',control('Codificador y dispositivo').value===encoder.id);
        clickTool('Iniciar conversión');
        await waitFor(()=>document.querySelector('.tools-conversion-results'),'GPU video conversion');
        const gpuResult=document.querySelector('.tools-conversion-results').textContent;
        if(!gpuResult.includes('video gpu (2).mp4')) throw Error('Resultado de FFmpeg · '+gpuResult);
        check('Manual hardware encoder publishes a separate video',(await api.stat(root+'/video gpu (2).mp4')).stats.size>100);
        await visualClose();
      }
    }
    await nav(root);
    const listSize=await api.loadCfg('smoke-list-size',12000);
    timings.listingEntries=listSize;
    const navigationAt=window.performance.now();
    await nav(root+'/grande');
    timings.firstPageMs=Math.round(window.performance.now()-navigationAt);
    await waitFor(()=>!focusedPane().paging&&ct().filtered.length===listSize,'virtual folder enumeration',600);
    timings.completeListingMs=Math.round(window.performance.now()-navigationAt);
    for(const view of ['grid','list','tiles']){
      setVM(view);moveCursor('end',false);
      check('Virtual '+view+' reveals End with bounded DOM',ct().cursor.endsWith(String(listSize-1).padStart(5,'0')+'.item')&&!!tileForPath(focusedPane(),ct().cursor)&&focusedPane().el.querySelectorAll('[data-path]').length<700);
      moveCursor('home',false);
    }
    await nav(root);
    await PowerTools.open(root+'/hello.txt');clickTool('SHA-256');
    await waitFor(()=>document.querySelector('.file-tools-dialog code'),'hash dialog');
    const digest=document.querySelector('.file-tools-dialog code').textContent;
    check('Hash dialog reads actual selected file',digest.length===64);
    clickTool('Ver tareas');await Transfers.refresh();
    const hashRow=(await api.taskList()).tasks.find(t=>t.path===root+'/hello.txt'&&t.kind==='hash');
    const hashBytes=(await api.stat(root+'/hello.txt')).stats.size;
    check('Completed hash reports exact bytes and stays readable within the tool dialog',hashRow.detail===digest&&hashRow.bytesDone===hashBytes&&hashRow.bytesTotal===hashBytes&&document.querySelector('.file-tools-dialog #transfer-panel').textContent.includes(digest));
    Transfers.hide();
    document.querySelector('.file-tools-dialog').close();await sleep(30);
    const closeTools=async()=>{document.querySelector('.file-tools-dialog')?.close();await waitFor(()=>!document.querySelector('.file-tools-dialog'),'tools dialog closed');};
    const hasToolText=text=>document.querySelector('.file-tools-body')?.textContent.includes(text);
    document.getElementById('settings-open').click();
    await waitFor(()=>document.getElementById('app-settings').open,'settings open for performance');
    [...document.querySelectorAll('#app-settings button')].find(b=>b.textContent==='Rendimiento…').click();
    clickTool('Personalizado');
    await waitFor(()=>hasToolText('Trabajadores de CPU'),'custom resource fields');
    const customFields=[...document.querySelectorAll('.file-tools-dialog input')];
    customFields[0].value='1';customFields[3].value='4';
    const fieldNamed=name=>customFields.find(input=>input.closest('label')?.textContent.trim()===name);
    fieldNamed('Miniaturas en carpetas').checked=false;
    fieldNamed('Hilos por codificador').value='3';
    fieldNamed('Conversiones simultáneas').value='2';
    clickTool('Guardar límites');
    await waitFor(()=>perf.thumbnails===false&&perf.cpu===1,'native shared budget applied');
    const policy=await api.resourcePolicy(root);
    check('Settings apply a persisted custom memory and worker budget to the native process',
      policy.profile==='custom'&&policy.budget.encoderThreads===1&&policy.budget.conversionJobs===1&&policy.budget.cache===4&&policy.budget.cpu===1&&
      (await api.loadCfg('settings',{})).performanceCustom.thumbnails===false);
    check('Disabling automatic thumbnails retains manual image preview',
      !!(await api.displayImage(root+'/vector.svg'))&&!focusedPane().el.querySelector('img[data-fpath]'));
    clickTool('Automático');
    await waitFor(()=>resourceInfo.profile==='auto'&&perf.thumbnails,'restore automatic profile');
    check('Automatic mode reports Linux observations',resourceInfo.hardware.logical>=1&&resourceInfo.hardware.totalMib>0);
    await closeTools();
    const thumbAt=window.performance.now();
    const measuredThumbnail=await api.getThumb(root+'/medicion/miniatura.png');
    timings.firstThumbnailMs=Math.round(window.performance.now()-thumbAt);
    check('Timed thumbnail returns actual pixels',typeof measuredThumbnail==='string' && measuredThumbnail.startsWith('data:image/'));
    const copyAt=window.performance.now();
    const benchCopy=await api.transferStart({sources:[root+'/medicion/copia.bin'],destination:root+'/medicion/salida',action:'copy'});
    await waitJob(benchCopy.id,'completed');
    timings.copy8MiBMs=Math.round(window.performance.now()-copyAt);
    check('Timed transfer publishes the 8 MiB fixture',(await api.stat(root+'/medicion/salida/copia.bin')).stats.size===8*1024*1024);
    await Transfers.refresh();Transfers.show();
    const center=document.querySelector('#transfer-panel');
    check('Task center shows a real copy, content search and calculated hash together',center.textContent.includes('copia.bin')&&center.textContent.includes('revisados')&&center.textContent.includes('SHA-256'));
    Transfers.hide();
    const sourceDir=root+'/comparar/origen',targetDir=root+'/comparar/destino';
    await nav(sourceDir);toggleSplit();await nav(targetDir);setFocus(0);
    await PowerTools.open();clickTool('Comparar carpetas');
    await waitFor(()=>hasToolText('Solo en origen · 1'),'compare panel directories');
    check('Comparison separates identical, modified and exclusive files',hasToolText('Idéntico · 1')&&hasToolText('Modificado · 1'));
    clickTool('Preparar copia origen → destino');check('Sync preview lists both planned copies',hasToolText('2 elementos para copiar'));
    await closeTools();
    check('Preview leaves destination untouched',(await api.stat(targetDir+'/extra.dat')).ok===0);
    await PowerTools.open();clickTool('Archivos duplicados');
    await waitFor(()=>hasToolText('1 grupos con contenido idéntico'),'duplicate files dialog');
    await closeTools();await PowerTools.open();clickTool('Uso de almacenamiento');
    await waitFor(()=>!!document.querySelector('.tools-categories meter'),'allocated space graph');
    check('Storage results offer drilldown and largest files',hasToolText('Archivos de mayor tamaño'));
    await closeTools();await PowerTools.open();clickTool('Índice de nombres');
    await waitFor(()=>hasToolText('Crear índice'),'index creation offered');clickTool('Crear índice');
    await waitFor(()=>hasToolText('3 entradas'),'index created');
    const queryIndex=document.querySelector('.file-tools-body input[type=search]');
    queryIndex.value='EXTRA';queryIndex.dispatchEvent(new Event('input'));
    await waitFor(()=>hasToolText('extra.dat')&&!hasToolText('variante.dat'),'indexed prefix results');
    check('Optional SQLite index can be searched through its dialog',hasToolText('extra.dat'));
    await api.mkdir(sourceDir+'/incremental-prueba');
    clickTool('Actualizar índice');
    await waitFor(()=>hasToolText('4 entradas')&&hasToolText('incremental-prueba'),'incremental index updated in dialog');
    check('Refreshing the existing index through the dialog adds the new folder',hasToolText('incremental-prueba'));
    await api.trash(sourceDir+'/incremental-prueba');
    await waitFor(async()=>!(await api.stat(sourceDir+'/incremental-prueba')).ok,'remove temporary indexed folder');
    await closeTools();await PowerTools.open();clickTool('Espacios de trabajo');
    await waitFor(()=>hasToolText('Guardar pestañas y paneles'),'workspace editor');
    document.querySelector('.tools-field input').value='Par de prueba';clickTool('Guardar pestañas y paneles');
    await waitFor(()=>hasToolText('Abrir Par de prueba'),'workspace saved');await closeTools();
    toggleSplit();await nav(root);
    await PowerTools.open();clickTool('Espacios de trabajo');await waitFor(()=>hasToolText('Abrir Par de prueba'),'workspace list');
    clickTool('Abrir Par de prueba');
    await waitFor(()=>panes.length===2&&tabOfPane(panes[1]).path===targetDir&&!panes.some(p=>p.loading),'workspace restored');
    check('Workspace restores both panes and focus',focusedPaneIdx===0&&ct().path===sourceDir);
    await PowerTools.open();clickTool('Comparar carpetas');await waitFor(()=>hasToolText('Preparar copia en ambos sentidos'),'sync directions');
    clickTool('Preparar copia en ambos sentidos');clickTool('Añadir a Transferencias');
    await waitFor(async()=>(await api.stat(targetDir+'/extra.dat')).ok===1,'sync published by transfer queue');
    check('Bidirectional sync copies the exclusive file and preserves divergent bytes',
      (await api.stat(targetDir+'/variante.dat')).stats.size===7 && (await api.stat(sourceDir+'/variante.dat')).stats.size===6);
    toggleSplit();await nav(root);
    const watched=root+'/vigilar',editPath=watched+'/foto-22.txt';
    await nav(watched);setVM('list');
    const watchPane=focusedPane();
    tileForPath(watchPane,editPath).click();
    watchPane.el.scrollTop=400;
    await startRename(editPath);
    const edit=watchPane.el.querySelector('.rename-input');
    edit.value='edición sin terminar';
    const scroll=watchPane.el.scrollTop;
    await api.mkdir(root+'/.iniciar-cambio');
    await waitFor(()=>watchPane.dirtyFolder===watched,'external change during rename');
    await sleep(250);
    check('External changes preserve the active rename and typed text',
      edit.isConnected&&document.activeElement===edit&&edit.value==='edición sin terminar');
    edit.dispatchEvent(new KeyboardEvent('keydown',{key:'Escape',bubbles:true}));
    await waitFor(()=>tileForPath(watchPane,watched+'/apareció.txt'),'external file appears automatically');
    check('Automatic refresh preserves scroll and selection',
      scroll>0&&Math.abs(watchPane.el.scrollTop-scroll)<3&&tileForPath(watchPane,editPath).classList.contains('sel'));
    await api.smartRename(watched+'/apareció.txt','cambió.txt');
    await waitFor(()=>tileForPath(watchPane,watched+'/cambió.txt')&&!tileForPath(watchPane,watched+'/apareció.txt'),'external rename');
    await api.trash(watched+'/cambió.txt');
    await waitFor(()=>!tileForPath(watchPane,watched+'/cambió.txt'),'external deletion');
    check('Renamed and removed entries update without F5',true);
    toggleSplit();await nav(root+'/nested');
    await api.mkdir(watched+'/otro-panel');
    await waitFor(()=>tileForPath(watchPane,watched+'/otro-panel'),'watch in the unfocused pane');
    check('The unfocused split pane updates independently',ct().path===root+'/nested');
    toggleSplit();
    const replaced=root+'/reponer';
    await nav(replaced);
    await api.mkdir(root+'/.reemplazar-carpeta');
    await waitFor(()=>tileForPath(focusedPane(),replaced+'/nuevo.txt')&&!tileForPath(focusedPane(),replaced+'/anterior.txt'),'replaced directory at the same path');
    await api.mkdir(replaced+'/después');
    await waitFor(()=>tileForPath(focusedPane(),replaced+'/después'),'watch attached to replacement');
    check('Replacing the open directory reattaches live updates to the new one',true);
    await nav(root);setVM('grid');
    const zip=root+'/álbum.zip';
    tileForPath(focusedPane(),zip).dispatchEvent(new MouseEvent('contextmenu',{bubbles:true}));
    [...document.querySelectorAll('#ctx button')].find(button=>button.textContent.includes('Ver fotos del ZIP')).click();
    const album=()=>document.getElementById('zip-photos');
    await waitFor(()=>album()?.querySelector('img').naturalWidth===48,'ZIP preview');
    const select=album().querySelector('select');
    check('ZIP lists nested photos with their exact member paths',
      [...select.options].map(o=>o.text).join('|')==='Primera/foto.png|Segunda/foto.png');
    select.dispatchEvent(new KeyboardEvent('keydown',{key:'ArrowDown',bubbles:true,cancelable:true}));
    await waitFor(()=>album().querySelector('img').naturalWidth===72,'second ZIP photo');
    select.dispatchEvent(new KeyboardEvent('keydown',{key:' ',code:'Space',bubbles:true,cancelable:true}));
    check('Space enlarges the selected ZIP photo and Escape returns to the list',
      album().classList.contains('zip-photo-large')&&getComputedStyle(select).display==='none');
    album().dispatchEvent(new Event('cancel',{cancelable:true}));
    check('ZIP gallery restores keyboard focus to the photo list',document.activeElement===select);
    const albumButton=label=>[...album().querySelectorAll('button')].find(b=>b.textContent===label);
    const picker=api.pickFolder;
    api.pickFolder=async()=>watched;
    try{
      albumButton('Extraer foto…').click();
      await waitFor(()=>album().querySelector('[role="status"]').textContent.includes('Foto guardada'),'extract selected photo');
      albumButton('Extraer foto…').click();
      await waitFor(()=>album().querySelector('[role="status"]').textContent.includes('Ya existe'),'existing extraction protected');
      check('Extracting one photo keeps both the ZIP and an existing destination',(await api.stat(zip)).ok===1);
    }finally{api.pickFolder=picker;}
    albumButton('Cerrar').click();
    await waitFor(()=>!album(),'ZIP closes');
    await new Promise(async (resolve, reject) => {
      const timer = setTimeout(() => reject(Error('Photos window timed out')), 20000);
      const unlisten = await window.__TAURI__.event.listen('smoke-photo', event => {
        clearTimeout(timer); unlisten();
        event.payload.ok ? resolve() : reject(Error(event.payload.error));
      });
      const paths=[root+'/sample.png',root+'/corrupt.png'];
      if((await api.stat(root+'/animation.gif')).ok===1)paths.push(root+'/animation.gif');
      await api.openPhotos(root,root+'/sample.png',paths);
    });
    check('Separate Photos window renders real image', true);
    for(let i=0;i<50&&(await window.__TAURI__.window.getAllWindows()).some(w=>w.label.startsWith('photos-'));i++)await sleep(100);
    check('Photos close button actually destroys its window',!(await window.__TAURI__.window.getAllWindows()).some(w=>w.label.startsWith('photos-')));
    clearTimeout(_sessTmr);await queueSessionSave(sessionData());
    await measureWindow('before');
    const sessionBeforeWindow=JSON.stringify(await api.sessionLoad());
    let leakedSearch=false;api.onSearchDone(m=>{if(m.id===987)leakedSearch=true;});
    const windowReport=new Promise(async (resolve, reject) => {
      const timer = setTimeout(() => reject(Error('Explorer window timed out')), 20000);
      const unlisten = await window.__TAURI__.event.listen('smoke-window', event => {
        clearTimeout(timer); unlisten();
        event.payload.ok ? resolve(event.payload) : reject(Error(event.payload.error));
      });
    });
    const taskPath=root+'/../task-hash.bin';
    await PowerTools.open(taskPath);clickTool('SHA-256');
    await waitFor(async()=>(await api.taskList()).tasks.some(t=>t.path===taskPath&&t.canCancel),'hash appeared');
    clickTool('Continuar en segundo plano');
    await waitFor(async()=>!document.querySelector('.file-tools-dialog') && (await api.taskList()).tasks.some(t=>t.path===taskPath&&t.detached&&t.canCancel),'hash continues after closing the tool');
    check('Background hash stays active after its dialog closes',!document.querySelector('#transfer-panel').hidden);
    Transfers.hide();
    [...document.querySelectorAll('#sidebar .si')].find(element=>element.textContent.trim()==='Escritorio').dispatchEvent(new MouseEvent('contextmenu',{bubbles:true,cancelable:true,clientX:40,clientY:120}));
    const sidebarItems=[...document.querySelectorAll('#ctx .ci')].map(element=>element.textContent.trim());
    check('Sidebar menu offers window, split, path and favourite actions',['Abrir en nueva ventana','Abrir en panel dividido','Copiar ruta','Agregar a Favoritos'].every(label=>sidebarItems.includes(label)));
    [...document.querySelectorAll('#ctx .ci')].find(element=>element.textContent.trim()==='Abrir en nueva ventana').click();
    const secondary=await windowReport;
    check('Secondary window cancels the original hash in the shared task center',(await api.taskList()).tasks.some(t=>t.path===taskPath&&t.state==='cancelled'));

    check('Sidebar new window opens the real folder',secondary.path===root+'/Escritorio');
    check('A second explorer receives its share of the memory budget',secondary.windows===2 && secondary.cache===Math.floor(secondary.totalCache/2));
    for(let i=0;i<50&&(await window.__TAURI__.window.getAllWindows()).some(w=>w.label.startsWith('explorer-'));i++)await sleep(100);
    check('Explorer window closes on its own',!(await window.__TAURI__.window.getAllWindows()).some(w=>w.label.startsWith('explorer-')));
    await measureWindow('closed');
    await measureWindow('closed5s');
    check('Explorer window events stay in that window',!leakedSearch);
    check('Explorer window leaves the main session untouched',JSON.stringify(await api.sessionLoad())===sessionBeforeWindow&&tabs.length>=1);
    await openInOtherPane(root+'/Escritorio');
    check('Sidebar split action shows the folder beside the current one',splitOn&&panes.length===2&&ct().path===root+'/Escritorio');
    toggleSplit();await sleep(100);
    await nav(root+'/nested');
    clearTimeout(_sessTmr);
    const expectedSession=sessionData();
    // Store an intentionally stale snapshot. The real close handler must replace it.
    await queueSessionSave({tabs:[],panes:[]});
    await window.__TAURI__.core.invoke('smoke_report', {report:{ok:true,results,timings,automaticProfile:resourceInfo.effective,logicalCpus:resourceInfo.hardware.logical,expectClose:true,expectedSession}});
    document.querySelector('.titlebar .wb .cl').click();
  } catch (error) {
    await window.__TAURI__.core.invoke('smoke_report', {report:{ok:false,results,error:String(error),stack:error.stack}});
  }
})();
