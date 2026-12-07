/* The backend owns jobs. This view polls only while a job needs attention. */
(() => {
  'use strict';
  const activeStates = new Set(['queued', 'planning', 'running', 'conflict']);
  const labels = {review:'Requiere intervención',saved:'Pendiente de reanudar',queued:'En cola', planning:'Calculando tamaño', running:'Transfiriendo', conflict:'Elige qué hacer', completed:'Completada', failed:'No se pudo completar', cancelled:'Cancelada'};
  const taskNames={imageSimilarity:'Huellas de imágenes',contentIndex:'Índice de documentos',semanticIndex:'Índice semántico',connectionMount:'Conectar perfil',tailnet:'Consulta de Tailscale',gitOperation:'Operación Git',automationPreview:'Simular regla',search:'Búsqueda',hash:'SHA-256',compare:'Comparación de carpetas',storage:'Uso de almacenamiento',duplicates:'Archivos duplicados',indexBuild:'Crear índice',indexRefresh:'Actualizar índice',indexRemove:'Quitar índice',convert:'Conversión de archivos',conversionCheck:'Comprobar motor multimedia',visualCompare:'Comparación visual'};
  let tasks=[],refreshPending=false, panelHost=null;
  let recoveryErrors=[],jobs = [], timer = null, polling = null, panel = null, opened = false, closing = false;
  let callbacks = {}, pollFailures = 0, layoutSignature = '';
  const delivered = new Set(), applyToAll = new Map();
  const el = (tag, className, value) => {
    const node = document.createElement(tag);
    if (className) node.className = className;
    if (value !== undefined) node.textContent = String(value);
    return node;
  };
  const bytes = value => {
    const n = Number(value) || 0;
    if (n < 1024) return `${n} B`;
    const unit = Math.min(4, Math.floor(Math.log(n) / Math.log(1024)));
    return `${(n / 1024 ** unit).toLocaleString('es-MX', {maximumFractionDigits:1})} ${['B','KB','MB','GB','TB'][unit]}`;
  };
  const duration = seconds => {
    if (!Number.isFinite(seconds) || seconds < 0) return 'Calculando tiempo';
    if (seconds < 60) return `Quedan ${Math.ceil(seconds)} s`;
    if (seconds < 3600) return `Quedan ${Math.ceil(seconds / 60)} min`;
    return `Quedan ${(seconds / 3600).toFixed(1)} h`;
  };
  const basename = path => String(path || '').split('/').filter(Boolean).pop() || '/';
  function button(label, key, action, className = '') {
    const node = el('button', `transfer-button ${className}`, label);
    node.type = 'button'; node.dataset.transferKey = key;
    node.addEventListener('click', async () => {
      node.disabled = true;
      try { await action(); } catch (error) { showAppError(error); }
      finally { node.disabled = false; }
    });
    return node;
  }
  function ensurePanel() {
    if (panel) return panel;
    panel = el('section', 'transfer-panel'); panel.id = 'transfer-panel';
    panel.setAttribute('aria-label', 'Centro de tareas'); panel.hidden = true;
    panel.addEventListener('keydown', event => { if (event.key === 'Escape') { event.preventDefault(); hide(); } });
    document.body.append(panel);
    return panel;
  }
  function summary(job) {
    if(job.paused && activeStates.has(job.state))return 'Pausada';
    const state = labels[job.state] || job.state;
    if (job.state !== 'running') return state;
    const phase = job.phase === 'verifying' ? 'Verificando' : job.phase === 'publishing' ? 'Confirmando archivos' : 'Transfiriendo';
    return `${phase} · ${bytes(job.speedBytesPerSecond)}/s · ${duration(job.etaSeconds)}`;
  }
  function updateProgress(card, job) {
    const progress = card.querySelector('progress');
    progress.max = Math.max(1, Number(job.bytesTotal) || 1);
    if (job.state !== 'planning' && job.state !== 'queued') progress.value = job.state === 'completed' ? progress.max : Math.min(progress.max, Number(job.bytesDone) || 0);
    progress.setAttribute('aria-label', 'Progreso');
    const percent = job.bytesTotal > 0 ? Math.min(job.state === 'completed' ? 100 : 99, Math.floor(100 * job.bytesDone / job.bytesTotal)) : job.state === 'completed' ? 100 : 0;
    card.querySelector('.transfer-count').textContent = `${percent}% · ${bytes(job.bytesDone)} de ${bytes(job.bytesTotal)} · ${job.filesDone || 0} de ${job.filesTotal || 0} archivos`;
    card.querySelector('.transfer-state').textContent = summary(job);
    const current = card.querySelector('.transfer-current');
    if (current) current.textContent = activeStates.has(job.state) ? basename(job.currentPath || job.source) : '';
  }
  function comparison(title, item) {
    const row = el('div', 'transfer-compare-item');
    row.append(el('strong', '', title), el('span', 'transfer-path', item?.path));
    const date = new Date(item?.modifiedAt);
    row.append(el('span', 'transfer-muted', `${item?.kind === 'directory' ? 'Carpeta · ' : ''}${bytes(item?.size)} · ${Number.isNaN(date.getTime()) ? 'Fecha no disponible' : date.toLocaleString('es-MX')}`));
    return row;
  }
  function conflictView(job) {
    const conflict = job.conflict, box = el('div', 'transfer-conflict');
    box.setAttribute('role', 'group'); box.setAttribute('aria-label', 'Archivo existente');
    box.append(el('strong', '', `Ya existe «${basename(conflict.target?.path)}»`));
    box.append(comparison('Origen', conflict.source), comparison('Destino', conflict.target));
    if (conflict.sameEntry) box.append(el('p', 'transfer-muted', 'Es el mismo archivo de origen. Puedes crear otra copia u omitirlo.'));
    else if (conflict.source?.kind === 'directory' || conflict.target?.kind === 'directory') box.append(el('p', 'transfer-muted', 'Reemplazar sustituye toda la carpeta del destino y su contenido.'));
    const label = el('label', 'transfer-apply'), check = el('input'); check.type = 'checkbox';
    check.checked = !!applyToAll.get(job.id); check.dataset.transferKey = `all-${job.id}`;
    check.addEventListener('change', () => applyToAll.set(job.id, check.checked));
    label.append(check, document.createTextNode('Aplicar a los demás conflictos de esta transferencia')); box.append(label);
    const actions = el('div', 'transfer-actions');
    for (const [choice, title] of [['keep_both','Conservar ambos'],['skip','Omitir'],['replace','Reemplazar']]) {
      if (choice === 'replace' && conflict.sameEntry) continue;
      actions.append(button(title, `${choice}-${job.id}`, async () => {
        const result = await api.transferResolve(job.id, {conflictId:conflict.id, choice, applyToAll:check.checked});
        if (!result?.ok) throw new Error(result?.error || 'No se pudo resolver el conflicto.');
        await refresh();
      }, choice === 'replace' ? 'transfer-replace' : ''));
    }
    box.append(actions); return box;
  }
  function updateTask(card, task) {
    const phase=task.state==='running'?'En curso':labels[task.state]||task.state;
    const text=[activeStates.has(task.state)&&!task.canCancel?'Cancelando…':phase,task.elapsedSeconds+' s'];
    if(task.bytesDone!=null)text.push(bytes(task.bytesDone)+' de '+bytes(task.bytesTotal));
    if(task.scanned!=null){
      if(task.kind==='indexBuild'||task.kind==='indexRefresh'){
        text.push(task.scanned+' carpetas revisadas',task.matches+' cambios');
      }else{
        text.push(task.scanned+' revisados',task.matches+' coincidencias');
      }
    }
    if(task.itemsTotal!=null)text.push(task.itemsDone+' de '+task.itemsTotal+' archivos procesados');
    if(task.itemPercent!=null)text.push(task.itemPercent+' % del archivo actual');
    card.querySelector('.transfer-state').textContent=text.join(' · ');
  }
  function taskCard(task) {
    const card=el('article','transfer-job task-operation');
    card.dataset.taskId=String(task.id);
    card.append(el('h3','',taskNames[task.kind]||task.kind),el('p','transfer-path',task.path),el('p','transfer-state'));
    updateTask(card,task);
    if(task.detail)card.append(el('p',task.state==='failed'?'transfer-error':'transfer-path',task.detail));
    if(task.canCancel)card.append(button('Cancelar','task-cancel-'+task.id,()=>action('taskCancel',task.id)));
    return card;
  }
  function render() {
    const active = [...jobs,...tasks].filter(job => activeStates.has(job.state));
    const toggle = document.getElementById('transfer-toggle');
    if (toggle) {
      toggle.textContent = active.length ? `Tareas (${active.length})` : 'Tareas';
      toggle.setAttribute('aria-expanded', String(opened));
      toggle.classList.toggle('needs-attention', [...jobs,...tasks].some(job => job.state === 'conflict' || job.state === 'failed' || job.state === 'review'));
    }
    if (!opened) return;
    ensurePanel();
    const signature = JSON.stringify([recoveryErrors,tasks.map(({id,state,canCancel,detail})=>[id,state,canCancel,detail]),jobs.map(({id,state,paused,canCancel,canRetry,action,sources,destination,error,conflict,results}) => ({id,state,paused,canCancel,canRetry,action,sources,destination,error,conflict,results}))]);
    if (signature === layoutSignature && panel.querySelector('.transfer-list')) {
      for (const card of panel.querySelectorAll('.transfer-job')) {
        const job = jobs.find(job => job.id === card.dataset.jobId);
        if (job) updateProgress(card, job);
        else {const task=tasks.find(t=>String(t.id)===card.dataset.taskId);if(task)updateTask(card,task);}
      }
      return;
    }
    layoutSignature = signature;
    const focusKey = panel.contains(document.activeElement) ? document.activeElement.dataset.transferKey : null;
    const scroll = panel.querySelector('.transfer-list')?.scrollTop || 0;
    panel.replaceChildren();
    const heading = el('div', 'transfer-heading');
    heading.append(el('h2', '', 'Centro de tareas'), button('Ocultar', 'hide', hide)); panel.append(heading);
    const list = el('div', 'transfer-list');
    for(const error of recoveryErrors)list.append(el('p','transfer-error','No se pudo leer la transferencia guardada · '+error));
    if (!jobs.length && !tasks.length) list.append(el('p', 'transfer-empty', 'Las copias y movimientos, búsquedas y análisis aparecerán aquí.'));
    const priority = job => job.state === 'conflict' ? 0 : activeStates.has(job.state) ? 1 : 2;
    const rows=[...jobs].reverse().concat(tasks).sort((left,right)=>priority(left)-priority(right));
    for (const job of rows) {
      if(job.kind && job.action===undefined){list.append(taskCard(job));continue;}
      const card = el('article', `transfer-job transfer-job-${job.state}`); card.dataset.jobId = job.id;
      const count = job.sources?.length || 1;
      const target = count > 1 ? `${count} elementos` : basename(job.sources?.[0] || job.source || job.currentPath);
      card.append(el('h3', '', job.ruleName || `${job.action === 'move' ? 'Mover' : 'Copiar'} ${target}`));
      if(job.ruleName) card.append(el('p','transfer-path','Regla · '+target));
      card.append(el('p', 'transfer-path', `A ${job.destination || '/'}`));
      card.append(el('progress'), el('div', 'transfer-count'), el('p', 'transfer-state'), el('p', 'transfer-current transfer-path'));
      updateProgress(card, job);
      if (job.error) { const error = el('p', 'transfer-error', job.error); error.setAttribute('role', 'alert'); card.append(error); }
      const warnings = job.results?.flatMap(result => result.metadataWarnings || []) || [];
      if (warnings.length) card.append(el('p', 'transfer-muted', warnings.slice(0, 4).join(' · ')));
      if (job.conflict && job.state === 'conflict') card.append(conflictView(job));
      const actions = el('div', 'transfer-actions');
      if (['planning','running','queued'].includes(job.state)&&job.canCancel!==false)actions.append(button(job.paused?'Reanudar':'Pausar', 'pause-'+job.id,()=>action(job.paused?'transferResume':'transferPause',job.id)));
      if(job.state==='saved')actions.append(button('Reanudar pendientes','retry-'+job.id,()=>action('transferRetry',job.id)),button('Descartar','discard-'+job.id,()=>action('transferCancel',job.id)));
      if (activeStates.has(job.state)) {const cancel = button('Cancelar', `cancel-${job.id}`, () => action('transferCancel', job.id));cancel.disabled = job.canCancel === false;actions.append(cancel);}
      if(job.state==='failed'||job.state==='review')actions.append(button('Descartar pendientes','discard-'+job.id,()=>action('transferCancel',job.id)));
      if ((job.state === 'failed' || job.state === 'cancelled') && job.canRetry !== false) actions.append(button('Reintentar pendientes', `retry-${job.id}`, () => action('transferRetry', job.id)));
      card.append(actions); list.append(card);
    }
    panel.append(list); list.scrollTop = scroll;
    if (focusKey) Array.from(panel.querySelectorAll('[data-transfer-key]')).find(node => node.dataset.transferKey === focusKey)?.focus({preventScroll:true});
  }
  function show(host) {
    opened=true;
    const section=ensurePanel();
    if(host?.open && panelHost!==host){
      panelHost=host;host.append(section);
      host.addEventListener('close',hide,{once:true});
    }
    section.hidden=false;render();
  }
  function hide() {
    opened=false;
    if(panel)panel.hidden=true;
    if(panelHost){panelHost.removeEventListener('close',hide);document.body.append(panel);panelHost=null;}
    render();document.getElementById('transfer-toggle')?.focus();
  }
  async function reconcile() {
    for (const job of jobs) for (const result of job.results || []) {
      const key = `${job.id}\0${result.source}\0${result.target}\0${result.action}`;
      if (delivered.has(key)) continue;
      await callbacks.onResult?.(result, job);
      delivered.add(key);
    }
    // Keep client bookkeeping bounded together with the backend history.
    const ids = new Set(jobs.map(job => String(job.id)));
    for (const key of delivered) if (!ids.has(key.split('\0')[0])) delivered.delete(key);
    for (const id of applyToAll.keys()) if (!ids.has(String(id))) applyToAll.delete(id);
  }
  function invalidate() {
    if(polling)refreshPending=true;
    else refresh().catch(reportPollingError);
  }
  async function refresh() {
    if (polling) return polling;
    clearTimeout(timer); timer = null;
    polling = (async () => {
      do {
        refreshPending=false;
        const result=await api.taskList();
        if(!result?.ok || !Array.isArray(result.jobs) || !Array.isArray(result.tasks))throw new Error(result?.error || 'No se pudo consultar el centro de tareas.');
        recoveryErrors=result.recoveryErrors||[];jobs=result.jobs;tasks=result.tasks;pollFailures=0;
        await reconcile();render();
      } while(refreshPending);
      if ([...jobs,...tasks].some(job => activeStates.has(job.state))) timer = setTimeout(() => refresh().catch(reportPollingError), document.hidden ? 1500 : 500);
      return jobs;
    })().finally(() => { polling = null; });
    return polling;
  }
  function reportPollingError(error) {
    if (pollFailures++ === 0) showAppError(error);
    if (pollFailures < 4) timer = setTimeout(() => refresh().catch(reportPollingError), 2000);
  }
  async function action(method, id) {
    const result = await api[method](id);
    if (!result?.ok) throw new Error(result?.error || 'No se pudo actualizar la transferencia.');
    return refresh();
  }
  async function start(sources, destination, action = 'copy', networkMount) {
    if (closing) throw new Error('Espera a que termine el cierre de transferencias.');
    if (!sources?.length) return null;
    const result = await api.transferStart({sources, destination, action, ...(networkMount?{networkMount}:{})});
    if (!result?.ok) { showAppError(result?.error || 'No se pudo iniciar la transferencia.'); return null; }
    show(); await refresh(); return result;
  }
  async function beforeClose() {
    await refresh();
    const transfersActive=()=>jobs.some(job=>activeStates.has(job.state));
    const background=()=>tasks.filter(task=>(task.detached||task.kind==='convert')&&activeStates.has(task.state));
    if (!transfersActive() && !background().length) return true;
    show();
    const messages=[];
    if(transfersActive())messages.push('Puedes guardar las transferencias pendientes y reanudarlas la próxima vez que abras Tanatl.');
    if(background().some(task=>task.kind!=='convert'))messages.push('Al cerrar la última ventana se cancelarán los cálculos e índices que siguen en segundo plano.');
    if(background().some(task=>task.kind==='convert'))messages.push('Al cerrar se cancelarán las conversiones. Se conservan las salidas ya guardadas.');
    const accepted = await uiConfirm(messages.join(' '), {title:'Tareas en curso', acceptLabel:transfersActive()?'Guardar pendientes y cerrar':'Cancelar tareas y cerrar', cancelLabel:'Volver'});
    if (!accepted) return false;
    closing = true;
    try {
      for(const task of background())await action('taskCancel',task.id);
      for (const job of jobs.filter(job => activeStates.has(job.state) && job.canCancel !== false)) await action('transferSave', job.id);
      const deadline = Date.now() + 20000;
      while (transfersActive() || background().length) {
        if (Date.now() >= deadline) throw new Error('Hay tareas que siguen liberando sus archivos. Espera un momento y vuelve a cerrar.');
        await new Promise(resolve => setTimeout(resolve, 200)); await refresh();
      }
      return true;
    } finally { closing = false; }
  }
  window.Transfers = {start, refresh, invalidate, show, hide, beforeClose, configure(options) {callbacks = options || {};}, get jobs() {return jobs;}};
})();
