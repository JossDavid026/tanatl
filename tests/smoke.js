// Actual WebKit/Tauri integration checks, injected only in an opted-in debug build.
(async () => {
  const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));
  if (window.__TAURI__.window.getCurrentWindow().label !== 'main') {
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
  try {
    for (let i = 0; i < 100 && (!window.api || typeof ct !== 'function' || !ct()?.entries?.length); i++) await sleep(100);
    const root = await api.homedir();
    function check(name, ok) { if (!ok) throw Error(name); results.push(name); }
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
    document.querySelector('.ui-dialog-accept').click();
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
    const waitFor=async(test,label)=>{for(let i=0;i<150;i++){if(await test())return;await sleep(50);}throw Error('Timed out: '+label);};
    check('Explorer chrome is in Spanish',document.documentElement.lang==='es'&&document.getElementById('toolbar').textContent.includes('Pegar')&&document.getElementById('sidebar').textContent.includes('Acceso rápido'));
    QuickPreview.close();
    const selectPreview=name=>{const tile=[...focusedPane().el.querySelectorAll('[data-name]')].find(element=>element.dataset.name===name);if(!tile)throw Error('Missing preview tile: '+name);tile.click();};
    const previewName=()=>document.getElementById('quick-preview-name')?.textContent;
    selectPreview('preview.txt');
    document.body.dispatchEvent(new KeyboardEvent('keydown',{key:' ',code:'Space',bubbles:true}));
    await waitFor(()=>document.getElementById('quick-preview-text'),'Space text preview');
    check('Space opens literal text without executing markup',QuickPreview.isOpen()&&document.getElementById('quick-preview-text').textContent.startsWith('<img data-preview-evil')&&!document.querySelector('[data-preview-evil]'));
    const previewPanel=document.getElementById('quick-preview'),panelBox=previewPanel.getBoundingClientRect(),panesBox=document.getElementById('panes').getBoundingClientRect();
    check('Preview is a right side panel alongside navigable files',previewPanel.tagName==='ASIDE'&&!previewPanel.hasAttribute('aria-modal')&&panesBox.right<=panelBox.left+1&&panelBox.right<=innerWidth&&panesBox.width>200);
    await waitFor(()=>document.getElementById('quick-preview-modified')?.textContent&&document.getElementById('quick-preview-details').getAttribute('aria-busy')!=='true','file details');
    check('Preview exposes file name type size date and location',previewName()==='preview.txt'&&!!document.getElementById('quick-preview-type').textContent&&/\d/.test(document.getElementById('quick-preview-size').textContent)&&document.getElementById('quick-preview-location').textContent.includes(root));
    selectPreview('sample.png');await waitFor(()=>document.getElementById('quick-preview-image'),'image selection preview');
    check('Clicking another file updates the same open panel',QuickPreview.isOpen()&&previewName()==='sample.png'&&document.getElementById('quick-preview-image').width===48&&!document.getElementById('quick-preview-text'));
    const imageIndex=ct().filtered.findIndex(entry=>entry.name==='sample.png'),previousName=ct().filtered[Math.max(0,imageIndex-1)].name;
    focusedPane().el.tabIndex=0;focusedPane().el.focus();
    focusedPane().el.dispatchEvent(new KeyboardEvent('keydown',{key:'ArrowLeft',bubbles:true}));
    check('Arrow selection continues while preview is open',ct().sel.has(previousName)&&previewName()===previousName&&document.activeElement===focusedPane().el);
    selectPreview('preview.pdf');
    await waitFor(()=>document.getElementById('quick-preview-page').textContent==='Página 1 de 2'&&!document.getElementById('quick-preview-next').disabled,'PDF first page');
    check('PDF preview renders first page',document.getElementById('quick-preview-image').height>document.getElementById('quick-preview-image').width);
    document.getElementById('quick-preview-next').click();
    await waitFor(()=>document.getElementById('quick-preview-page').textContent==='Página 2 de 2'&&!document.getElementById('quick-preview-previous').disabled,'PDF next page');
    check('PDF next-page button changes the rendered page',document.getElementById('quick-preview-image').width>document.getElementById('quick-preview-image').height);
    selectPreview('Escritorio');
    await waitFor(()=>document.getElementById('quick-preview-type')?.textContent==='Carpeta','folder details');
    check('Folder selection shows details and releases previous PDF pixels',QuickPreview.isOpen()&&previewName()==='Escritorio'&&!document.getElementById('quick-preview-image'));
    await nav(root+'/Escritorio');
    check('Navigating folders leaves the panel open and clears old selection',QuickPreview.isOpen()&&!document.getElementById('quick-preview-image')&&!document.getElementById('quick-preview-text')&&previewName()!=='Escritorio');
    await nav(root);selectPreview('hello.txt');
    sel({ctrlKey:true},'sample.png');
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
    await waitFor(()=>document.getElementById('ui-dialog'),'close transfer guard');document.querySelector('.ui-dialog-cancel').click();await sleep(100);
    check('Declining close keeps the app and pending transfer open',(await api.transferList()).jobs.find(j=>j.id===job.id).state==='conflict');
    document.querySelector(`[data-transfer-key="cancel-${job.id}"]`).click();await waitJob(job.id,'cancelled');
    check('Cancellation preserves source and destination',(await api.stat(root+'/hello.txt')).ok===1&&(await api.quickPreview(root+'/transfers/hello.txt')).content==='Replacement fixture\n');
    document.querySelector(`[data-transfer-key="retry-${job.id}"]`).click();await waitJob(job.id,'conflict');
    document.querySelector(`[data-transfer-key="skip-${job.id}"]`).click();await waitJob(job.id,'completed');
    check('Retry returns pending item to collision decision',Transfers.jobs.find(j=>j.id===job.id).results.some(result=>result.action==='skipped'));
    Transfers.hide();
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
      check('Choosing a folder mounts it and closes the connection dialog',!document.getElementById('nPass'));
      const saved=(await api.loadCfg('networks',{})).locations.find(location=>location.host===loc.host&&location.port===loc.port&&location.share===loc.share);
      check('Selected network folder is saved without its password',!!saved?.mountPath&&!saved.pass);
      check('Selected SMB folder opens in Explorer',ct().path===saved.mountPath&&(await api.readdir(saved.mountPath)).entries.some(entry=>entry.name==='fixture.txt'));
      await NetworkManagement.refresh();
      const savedIndex=netLoc.locations.findIndex(location=>location.mountPath===saved.mountPath);
      check('Sidebar displays a connected SMB folder',NetworkManagement.statusFor(netLoc.locations[savedIndex]).state==='connected'&&!!document.querySelector(`[onclick="disconnectNet(${savedIndex})"]`));
      document.querySelector(`[onclick="disconnectNet(${savedIndex})"]`).click();
      await waitFor(()=>NetworkManagement.statusFor(netLoc.locations[savedIndex]).state==='disconnected','SMB sidebar disconnect');
      check('Disconnect keeps the saved network access',netLoc.locations[savedIndex].mountPath===saved.mountPath);
      await mountNet(savedIndex);
      check('Reconnect asks for credentials without retaining the password',document.getElementById('nPass').value==='');
      document.getElementById('nPass').value=loc.pass;document.getElementById('netBrowse').click();
      await waitFor(()=>!document.getElementById('netStatus')?.dataset.busy,'SMB reconnect folders');
      document.querySelector(`[data-net-share="${_enumShares.indexOf('FluentFixture')}"]`).click();
      await waitFor(()=>!document.getElementById('nPass'),'SMB reconnect mount');
      check('Sidebar reconnect opens the real SMB folder',(await api.readdir(ct().path)).entries.some(entry=>entry.name==='fixture.txt'));
      await disconnectNet(savedIndex);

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
      document.querySelector('.ui-dialog-cancel').click();await waitIdle();
      check('Declining SSH trust offers no folders and keeps connection unsaved',!_enumShares.length&&!(await api.loadCfg('networks',{})).locations.some(location=>location.type==='sshfs'));
      document.getElementById('netBrowse').click();
      check('Declined SSH key remains untrusted on retry',(await waitTrust()).includes(netFixture.sshFingerprint));
      document.querySelector('.ui-dialog-accept').click();await waitIdle();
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

      await nav(root);
    }
    await api.saveCfg('smoke', {text:'carmín', theme:'dvg'});
    check('Configuration persists', (await api.loadCfg('smoke', {})).text === 'carmín');
    const first = tabs.length; addTab(root + '/created'); await sleep(350);
    check('Tabs navigate', tabs.length === first + 1 && ct().path === root + '/created');
    ct().sel=new Set(['renamed.txt']);
    const deletion=deleteSel(); await sleep(100);
    document.querySelector('.ui-dialog-accept').click(); await deletion;
    check('Confirmed trash updates the real directory', !(await api.readdir(root+'/created')).entries.some(e=>e.name==='renamed.txt'));
    await api.smartCopy(root+'/hello.txt',root+'/created');await loadDir();ct().sel=new Set(['hello.txt']);
    const cancelled=permDeleteSel();await sleep(100);document.querySelector('.ui-dialog-cancel').click();await cancelled;
    check('Cancel permanent deletion preserves real fixture',(await api.stat(root+'/created/hello.txt')).ok===1);
    const permanent=permDeleteSel();await sleep(100);document.querySelector('.ui-dialog-accept').click();await permanent;
    check('Confirmed permanent deletion removes only selected fixture',(await api.stat(root+'/created/hello.txt')).ok===0&&(await api.stat(root+'/hello.txt')).ok===1);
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
      const paths=[root+'/sample.png',root+'/corrupt.png'];
      if((await api.stat(root+'/animation.gif')).ok===1)paths.push(root+'/animation.gif');
      await api.openPhotos(root,root+'/sample.png',paths);
    });
    check('Separate Photos window renders real image', true);
    for(let i=0;i<50&&(await window.__TAURI__.window.getAllWindows()).some(w=>w.label.startsWith('photos-'));i++)await sleep(100);
    check('Photos close button actually destroys its window',!(await window.__TAURI__.window.getAllWindows()).some(w=>w.label.startsWith('photos-')));
    await nav(root+'/nested');
    clearTimeout(_sessTmr);
    const expectedSession=sessionData();
    // Store an intentionally stale snapshot. The real close handler must replace it.
    await queueSessionSave({tabs:[],panes:[]});
    await window.__TAURI__.core.invoke('smoke_report', {report:{ok:true,results,expectClose:true,expectedSession}});
    document.querySelector('.titlebar .wb .cl').click();
  } catch (error) {
    await window.__TAURI__.core.invoke('smoke_report', {report:{ok:false,results,error:String(error),stack:error.stack}});
  }
})();
