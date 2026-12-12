/* Tauri adapter for the Tanatl renderer (derived from Fluent Explorer). No Node/Electron runtime. */
(() => {
  'use strict';
  // A notice closes by itself after a while, but stays while the pointer rests on it to read or copy.
  let noticeTimer = 0;
  const closeLater = (el, ms) => {
    clearTimeout(noticeTimer);
    noticeTimer = setTimeout(() => el.matches?.(':hover') ? closeLater(el, 2000) : el.remove(), ms);
  };
  const showError = (error, warning=false) => {
    const message = error?.message || String(error || 'Error desconocido');
    if(!warning)console.error(error);
    let el = document.getElementById('app-error');
    if (!el) {
      el = document.createElement('div');
      el.id = 'app-error'; el.setAttribute('role', 'alert');
      Object.assign(el.style, { position:'fixed', bottom:'32px', left:'16px', right:'16px', zIndex:10000, padding:'12px 16px', border:'1px solid #b73535', borderRadius:'8px', background:'#fff1f1', color:'#812020', whiteSpace:'pre-wrap', userSelect:'text' });
      const dismiss = document.createElement('button');
      dismiss.textContent = '×'; dismiss.setAttribute('aria-label','Cerrar aviso');
      Object.assign(dismiss.style, { float:'right', padding:'0 8px', color:'inherit' });
      dismiss.onclick = () => el.remove();
      el.append(dismiss, document.createElement('span'));
      document.body.append(el);
    }
    el.lastChild.textContent = message;
    el.setAttribute('role',warning?'status':'alert');
    Object.assign(el.style,warning?{borderColor:'#a87918',background:'#fff5d6',color:'#63470c'}:{borderColor:'#b73535',background:'#fff1f1',color:'#812020'});
    closeLater(el, warning ? 6000 : 12000);
  };
  window.showAppError = showError;
  // Data URLs carry image bytes, so a count AND byte budget keeps folder browsing bounded.
  const cacheLimits = new WeakMap();
  window.resizeUrlCache = (cache, entries, bytes) => cacheLimits.get(cache)?.(entries, bytes);
  window.createUrlCache = (maxItems = 256, maxChars = 12 * 1024 * 1024) => {
    const target = Object.create(null), order = new Map();
    let chars = 0;
    const remove = key => { if (order.has(key)) { chars -= order.get(key); order.delete(key); delete target[key]; } };
    const trim = () => {
      while (order.size > maxItems || chars > maxChars) remove(order.keys().next().value);
    };
    const cache = new Proxy(target, {
      set(_target, key, value) {
        remove(key);
        if (typeof value !== 'string' || value.length > maxChars) return true;
        target[key] = value; order.set(key, value.length); chars += value.length;
        trim();
        return true;
      },
      deleteProperty(_target, key) { remove(key); return true; },
    });
    cacheLimits.set(cache, (items, bytes) => { maxItems = Math.max(0, items); maxChars = Math.max(0, bytes); trim(); });
    return cache;
  };
  addEventListener('error', event => showError(event.error || event.message));
  addEventListener('unhandledrejection', event => { showError(event.reason); event.preventDefault(); });
  const tauri = window.__TAURI__;
  if (!tauri?.core || !tauri?.window || !tauri?.event) {
    addEventListener('DOMContentLoaded', () => showError('Abre Tanatl desde la aplicación. El puente nativo no está disponible.'));
    return;
  }
  const invoke = tauri.core.invoke;
  const current = tauri.window.getCurrentWindow();
  const call = (method, ...args) => invoke('backend_call', { method, args });
  const listeners = new Map();
  const fullScreenListeners = new Set();
  let beforeClose = null, closing = false, allowClose = false;
  // Each Explorer window hears only its own targeted events plus app-wide broadcasts:
  // a global listener would also receive another window's searches and drag phases.
  const subscribe = (name, cb) => {
    if (!listeners.has(name)) listeners.set(name, current.listen(name, event => {
      for (const fn of listeners.get(name).callbacks) fn(event.payload);
    }));
    const task = listeners.get(name);
    if (!task.callbacks) task.callbacks = new Set();
    task.callbacks.add(cb);
    task.catch(showError);
    return () => task.callbacks.delete(cb);
  };
  const reportFullscreen = async () => {
    const on = await current.isFullscreen();
    for (const cb of fullScreenListeners) cb(on);
    return on;
  };
  const api = {};
  const methods = ['readdir','readdirPaged','listImages','scanImages','getThumb','getVideoThumb','getCachedThumbs','generateThumbBatch','cancelThumbBatch','newBatchId','imageUrl','displayImage','homedir','quickPaths','openFile','trash','rename','smartRename','copy','smartCopy','moveTo','copyFile','mkdir','stat','openTerminal','getAppsForFile','openWith','setDefaultApp','getSortedList','clipSet','clipGet','loadCfg','saveCfg','sessionSave','sessionLoad','memoryLoad','memorySave','memoryCacheFolder','memorySyncFolder','netListMounted','getResourceUsage','clearThumbQueue','logClient','reportViewer'];
  const thumbnailMethods = new Set(['getThumb','getVideoThumb']);
  methods.push('resourcePolicy','netMount','netProbe','netEnumShares','netScan','netTest','netTrustHost','netStatus','netUnmount','quickPreview','videoPrepare','videoRelease','transferStart','transferList','transferCancel','transferRetry','transferResolve','permanentDelete');
  methods.push('taskList','taskCancel','taskDetach','toolCatalog','automationList','automationSave','automationRemove','automationRun','automationMode','netServerDetails','setToolEnabled','analyzeFiles','conversionCapabilities','checkConversion','convertFiles','desktopTool','toolPreference','transferPause','transferResume','transferSave');
  methods.push('folderEntries','zipPhotoList','zipPhotoPreview','zipPhotoExtract');
  methods.push('undo','undoStatus','bulkRenamePreview','bulkRename','trashList','trashRestore','trashEmpty','archive','deviceList','deviceMount','deviceUnmount','computerDrives','folderSpace');
  const valueMethods = new Set(['listImages','scanImages','getAppsForFile','imageUrl','displayImage','homedir','quickPaths','loadCfg','sessionLoad','memoryLoad','getSortedList','clipGet','netListMounted','getResourceUsage','getCachedThumbs','generateThumbBatch']);
  const launchMethods = new Set(['openFile','openTerminal','openWith']);
  // Other Explorer windows reload these after a successful write instead of overwriting it later.
  methods.push('netPinSet','netFolderOpen','netServers','netServerOpen','netServerSave','netServerPolicy','netServerForget','netServerRemove','netKeys','netKeyCreate','netKeyUnlock');
  methods.push('cloudSetEnabled','cloudAccounts','cloudSetupBegin','cloudSetupCancel','cloudSetup','cloudFolders','cloudPairs','cloudAdd','cloudRun','cloudAutomatic','cloudRemove');
  const sharedConfig = {
    setToolEnabled: () => 'tool-registry',
    cloudSetup: () => 'cloud-accounts', cloudSetEnabled: () => 'cloud', cloudAdd: () => 'cloud', cloudRun: () => 'cloud', cloudAutomatic: () => 'cloud', cloudRemove: () => 'cloud',
    netServerDetails: () => 'network-servers', netPinSet: () => 'network-servers', netServerSave: () => 'network-servers', netServerRemove: () => 'network-servers',
    netServerPolicy: () => 'network-servers', netServerForget: () => 'network-servers',
    netServerOpen: args => args[1] && 'network-servers',
    saveCfg: args => args[0], memorySave: () => 'memory'
  };
  for (const method of methods) api[method] = async (...args) => {
    const result = await call(method, ...args);
    if (method.startsWith('transfer') && method !== 'transferList' && result?.ok === 1) tauri.event.emit('fx:tasks-changed', {}).catch(showError);
    const key = Object.hasOwn(sharedConfig,method) && sharedConfig[method](args);
    if (key && (result?.ok !== 0 || method==='cloudRun') && !result?.skipped) tauri.event.emit('fx:cfg-changed', { key, from: current.label }).catch(showError);
    if(result?.ok===1&&result.metadataWarnings?.length)showError('Copia completada. Algunos atributos no se pudieron conservar:\n'+result.metadataWarnings.slice(0,8).join('\n'),true);
    if (result?.ok === 0) {
      if (thumbnailMethods.has(method)) { console.warn(`${method}: ${result.error}`); return null; }
      if (valueMethods.has(method)) throw new Error(result.error || `No se pudo completar ${method}`);
      if (launchMethods.has(method)) showError(result.error);
    }
    return result;
  };
  Object.assign(api, {
    pickProgram: () => invoke('plugin:dialog|open', { options:{multiple:false} }),
    pathForFile: () => undefined, // OS paths arrive through Tauri drag-drop events.
    clearImageCache: () => undefined,
    sessionSaveSync: () => undefined, // Close is awaited through onCloseRequested below.
    imageBytes: async path => {
      const result = await call('imageBytes', path);
      if (!result?.ok) return result;
      const binary = atob(result.base64);
      return { ...result, buf:Uint8Array.from(binary, character => character.charCodeAt(0)) };
    },
    imageAnimation: async path => {
      const result = await call('imageAnimation', path);
      if(!result?.ok)throw new Error(result?.error||'Animación no disponible');
      return 'data:'+result.mime+';base64,'+result.base64;
    },
    openPhotos: (folder, image, sorted) => invoke('open_photos', { folder, image, sorted }),
    // `main` restores and saves the session; `explorer-N` windows open one folder and never save it.
    isSecondaryWindow: () => current.label !== 'main',
    openWindow: folder => invoke('open_window', { folder }),
    explorerWindowCount: async () => (await tauri.window.getAllWindows()).filter(w => w.label === 'main' || w.label.startsWith('explorer-')).length,
    onTasksChanged: cb => subscribe('fx:tasks-changed', cb),
    onResourceWindows: cb => subscribe('fx:resource-windows', cb),
    onCfgChanged: cb => subscribe('fx:cfg-changed', message => { if (message?.from !== current.label) cb(message); }),
    searchStart: async (id, root, query, opts) => {
      await Promise.all([...listeners.values()]);
      return invoke('search_start', { id, root, query, opts });
    },
    searchCancel: id => invoke('search_cancel', { id }),
    onSearchResult: cb => subscribe('search:result', cb),
    onSearchProgress: cb => subscribe('search:progress', cb),
    onSearchDone: cb => subscribe('search:done', cb),
    watchFolders: async folders => {
      await listeners.get('fx:folder-changed');
      return invoke('watch_folders',{folders});
    },
    onFolderChanged: cb => subscribe('fx:folder-changed',cb),
    onRefresh: cb => subscribe('fx:refresh', cb),
    takeOpenRequests: async () => {
      await listeners.get('fx:open-paths');
      return invoke('take_open_requests');
    },
    onDevicesChanged: cb => subscribe('fx:devices-changed',cb),
    onTerminalState: cb => subscribe('fx:terminal-state',cb),
    takeFileRequests: () => invoke('take_file_requests'),
    onFileRequests: cb => subscribe('fx:file-requests',cb),
    onOpenPaths: cb => subscribe('fx:open-paths', cb),
    nativeDrag: (paths, immediate=true) => invoke('prepare_drag', {paths:Array.isArray(paths)?paths:[paths],immediate}).catch(showError),
    cancelNativeDrag: () => invoke('cancel_drag').catch(showError),
    onNativeDrag: cb => subscribe('native-drag',cb),
    winMin: () => current.minimize(),
    winMax: () => current.toggleMaximize(),
    winClose: () => current.close(),
    winIsFullScreen: () => current.isFullscreen(),
    winSetFullScreen: async on => { await current.setFullscreen(!!on); return reportFullscreen(); },
    winToggleFullScreen: async () => { await current.setFullscreen(!await current.isFullscreen()); return reportFullscreen(); },
    onFullScreen: cb => { fullScreenListeners.add(cb); reportFullscreen().catch(showError); return () => fullScreenListeners.delete(cb); },
    pickFiles: (multiple = false) => invoke('plugin:dialog|open', { options:{ directory:false, multiple } }),
    pickFolder: async () => invoke('plugin:dialog|open', { options:{ directory:true, multiple:false } }),
    beforeClose: cb => { beforeClose = cb; },
    onNativeDrop: cb => current.onDragDropEvent(event => cb(event.payload)),
    capabilities: { networkMount:true, permanentDelete:true, nativeDrag:true },
  });
  window.api = api;
  current.onCloseRequested(async event => {
    if (allowClose) return;
    event.preventDefault();
    if (closing) return;
    closing = true;
    try {
      if (beforeClose && await beforeClose() === false) return;
      allowClose = true;
      await current.close();
    } catch (error) { allowClose = false; showError(error); }
    finally { closing = false; }
  }).catch(showError);
  current.onResized(() => reportFullscreen().catch(showError)).catch(showError);
  addEventListener('DOMContentLoaded', () => {
    const bar = document.querySelector('.titlebar');
    bar?.addEventListener('mousedown', event => {
      if (event.button === 0 && !event.target.closest('button,input,select')) current.startDragging().catch(showError);
    });
    bar?.addEventListener('dblclick', event => {
      if (!event.target.closest('button,input,select')) current.toggleMaximize().catch(showError);
    });
  });
})();
