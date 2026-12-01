/* Read-only preview surfaces share one bounded, serial request/decode queue. */
(() => {
  'use strict';
  let sidebar = null, large = null, selection = [], folderPath = '', fingerprint = '';
  let processing = false, onVisibilityChange = null;
  const pending = new Map();

  function node(tag, className, text) {
    const element = document.createElement(tag);
    if (className) element.className = className;
    if (text) element.textContent = text;
    return element;
  }

  function button(view, label, icon, action, suffix) {
    const element = node('button', 'quick-preview-button');
    element.type = 'button'; element.id = view.id + '-' + suffix; element.title = label;
    element.setAttribute('aria-label', label);
    if (window.DvgIcons?.action) element.innerHTML = window.DvgIcons.action(icon);
    else element.textContent = label;
    element.addEventListener('click', action);
    return element;
  }

  function createView(modal = false) {
    const view = {id: modal ? 'quick-preview-large' : 'quick-preview', modal, path: '', page: 1, pages: 0, generation: 0, revision: 0, busy: false, detailValues: {}};
    view.root = node(modal ? 'dialog' : 'aside', modal ? 'quick-preview quick-preview-large' : 'quick-preview');
    view.root.id = view.id;
    if (!modal) view.root.hidden = true;
    else view.root.setAttribute('aria-modal', 'true');
    view.root.setAttribute('aria-labelledby', view.id + '-title');
    const header = node('div', 'quick-preview-header');
    view.title = node('h2'); view.title.id = view.id + '-title';
    view.closeButton = button(view, modal ? 'Cerrar vista previa (Esc o Espacio)' : 'Cerrar panel de vista previa (Esc)', 'close', () => modal ? closeLarge() : close(), 'close');
    header.append(view.title, view.closeButton);
    const scroll = node('div', 'quick-preview-scroll');
    view.status = node('p', 'quick-preview-status'); view.status.id = view.id + '-status';
    view.status.setAttribute('role', 'status'); view.status.setAttribute('aria-live', 'polite');
    view.content = node('div', 'quick-preview-content'); view.content.id = view.id + '-content';
    view.details = node('dl', 'quick-preview-details'); view.details.id = view.id + '-details';
    for (const [id, label] of Object.entries({name: 'Nombre', type: 'Tipo', size: 'Tamaño', created: 'Creado', modified: 'Modificado', location: 'Ubicación', permissions: 'Permisos', dimensions: 'Dimensiones', pages: 'Páginas'})) {
      const row = node('div', 'quick-preview-detail');
      const term = node('dt', '', label), value = node('dd');
      value.id = view.id + '-' + id; row.append(term, value); view.details.append(row);
      view.detailValues[id] = value;
    }
    scroll.append(view.status, view.content, view.details);
    const footer = node('div', 'quick-preview-footer');
    const pagination = node('div', 'quick-preview-pagination');
    view.previous = button(view, 'Página anterior (←)', 'back', () => changePage(view, -1), 'previous');
    view.counter = node('span'); view.counter.id = view.id + '-page';
    view.next = button(view, 'Página siguiente (→)', 'forward', () => changePage(view, 1), 'next');
    pagination.append(view.previous, view.counter, view.next);
    view.openButton = node('button', 'quick-preview-open', modal ? 'Abrir con la aplicación predeterminada' : 'Abrir archivo');
    view.openButton.title = 'Abrir con la aplicación predeterminada';
    view.openButton.type = 'button'; view.openButton.id = view.id + '-open';
    view.openButton.addEventListener('click', () => openFile(view));
    if (modal) {
      const hint = node('span', 'quick-preview-hint', 'Esc o Espacio para cerrar');
      hint.id = view.id + '-hint'; view.root.setAttribute('aria-describedby', hint.id);
      footer.append(hint);
    }
    footer.append(pagination, view.openButton); view.root.append(header, scroll, footer);
    if (modal) view.root.addEventListener('cancel', event => {event.preventDefault(); closeLarge();});
    (modal ? document.body : document.querySelector('.body') || document.body).append(view.root);
    return view;
  }

  function isViewOpen(view) { return !!view && (view.modal ? !!view.root.open : !view.root.hidden); }
  function isOpen() { return isViewOpen(sidebar); }
  function isLargeOpen() { return isViewOpen(large); }
  function configure(options = {}) { onVisibilityChange = typeof options.onVisibilityChange === 'function' ? options.onVisibilityChange : null; }

  async function openFile(view) {
    const target = view.path, revision = view.revision;
    if (!target || view.openButton.disabled) return;
    try {
      const result = await window.api.openFile(target);
      if (result?.ok === 0) throw new Error(result.error || 'No se pudo abrir el archivo.');
    } catch (error) {
      if (revision === view.revision && isViewOpen(view)) showStatus(view, 'No se pudo abrir el archivo: ' + (error?.message || error), true);
    }
  }

  function clearContent(view) {
    const video = view.content.querySelector('video');
    if (video) {
      video.pause(); video.removeAttribute('src'); video.load();
    }
    if (view.videoId) {
      window.api.videoRelease(view.videoId).catch(console.warn);
      view.videoId = null;
    }
    const canvas = view.content.querySelector('canvas');
    if (canvas) { canvas.width = 1; canvas.height = 1; }
    view.content.replaceChildren();
  }

  function showStatus(view, message, error = false) {
    view.status.textContent = message;
    view.status.setAttribute('role', error ? 'alert' : 'status');
    view.status.classList.toggle('quick-preview-error', error);
  }

  function setDetail(view, id, value) {
    view.detailValues[id].textContent = value ?? 'No disponible';
    view.detailValues[id].parentElement.hidden = value === null;
  }

  function formatBytes(value) {
    if (typeof value !== 'number' || !Number.isFinite(value) || value < 0) return 'No disponible';
    if (value < 1024) return `${value.toLocaleString('es-MX')} bytes`;
    const units = ['KiB', 'MiB', 'GiB', 'TiB'];
    let size = value / 1024, unit = 0;
    while (size >= 1024 && unit < units.length - 1) {size /= 1024; unit++;}
    return `${size.toLocaleString('es-MX', {maximumFractionDigits: 1})} ${units[unit]} (${value.toLocaleString('es-MX')} bytes)`;
  }

  function formatDate(value) {
    if (value === undefined || value === null || value === '' || value === 0) return 'No disponible';
    const date = new Date(value);
    return Number.isNaN(date.getTime()) ? 'No disponible' : date.toLocaleString('es-MX');
  }

  function isDirectory(entry) { return !!(entry.isDirectory || entry.isDir); }
  function parentPath(target) { return target.slice(0, target.lastIndexOf('/')) || '/'; }
  function entryType(entry) {
    if (isDirectory(entry)) return entry.isSymlink ? 'Enlace a carpeta' : 'Carpeta';
    const extension = entry.ext || entry.name?.split('.').slice(1).pop();
    const type = extension ? 'Archivo ' + extension.toUpperCase() : 'Archivo';
    return entry.isSymlink ? 'Enlace · ' + type : type;
  }

  function showEntryDetails(view, entry) {
    view.details.hidden = false;
    setDetail(view, 'name', entry.name); setDetail(view, 'type', entryType(entry));
    setDetail(view, 'size', isDirectory(entry) ? 'No calculado para carpetas' : formatBytes(entry.size));
    setDetail(view, 'created', formatDate(entry.created ?? entry.createdMs));
    setDetail(view, 'modified', formatDate(entry.modifiedMs ?? entry.modified));
    setDetail(view, 'location', parentPath(entry.path));
    setDetail(view, 'permissions', entry.permissions || 'No disponible');
    setDetail(view, 'dimensions', null); setDetail(view, 'pages', null);
  }

  async function loadDetails(view, entry, revision) {
    if (!window.api.stat) return;
    try {
      const result = await window.api.stat(entry.path);
      if (revision !== view.revision || !isViewOpen(view) || result?.ok !== 1 || !result.stats) return;
      const stats = result.stats;
      setDetail(view, 'size', stats.isDirectory ? 'No calculado para carpetas' : formatBytes(stats.size));
      setDetail(view, 'created', formatDate(stats.created));
      setDetail(view, 'modified', formatDate(stats.modified));
      setDetail(view, 'permissions', stats.permissions || 'No disponible');
    } catch { /* Listing details remain useful if stat is unavailable. */ }
  }

  function updatePages(view) {
    view.previous.hidden = view.next.hidden = view.counter.hidden = view.pages === 0;
    view.previous.disabled = view.busy || view.page <= 1;
    view.next.disabled = view.busy || view.page >= view.pages;
    view.counter.textContent = view.pages ? `Página ${view.page} de ${view.pages}` : '';
  }

  function currentRequest(request) { return request.generation === request.view.generation && isViewOpen(request.view); }

  async function paintImage(result, request) {
    if (!['image/jpeg', 'image/png'].includes(result.mime) || typeof result.imageBase64 !== 'string' || result.imageBase64.length > 28 * 1024 * 1024) {
      throw new Error('La imagen de vista previa no es válida.');
    }
    const binary = atob(result.imageBase64);
    const bytes = Uint8Array.from(binary, character => character.charCodeAt(0));
    const bitmap = await createImageBitmap(new Blob([bytes], {type: result.mime}));
    try {
      if (!currentRequest(request)) return;
      const view = request.view, canvas = node('canvas', 'quick-preview-image');
      canvas.id = view.id + '-image'; canvas.width = bitmap.width; canvas.height = bitmap.height;
      canvas.setAttribute('role', 'img');
      canvas.setAttribute('aria-label', result.kind === 'pdf' ? `Página ${result.page} de ${result.pages} de ${result.name}` : result.name);
      canvas.getContext('2d').drawImage(bitmap, 0, 0); view.content.append(canvas);
      if (result.kind === 'image' && result.originalWidth > 0 && result.originalHeight > 0) {
        setDetail(view, 'dimensions', `${result.originalWidth} × ${result.originalHeight} px`);
      }
    } finally { bitmap.close(); }
  }

  async function renderResult(result, request) {
    const view = request.view;
    if (!result || result.ok === 0) throw new Error(result?.error || 'No se recibió una vista previa.');
    clearContent(view);
    if (result.kind === 'text') {
      const text = node('pre', 'quick-preview-text'); text.id = view.id + '-text';
      text.tabIndex = 0; text.textContent = result.content;
      text.setAttribute('aria-label', 'Contenido del archivo'); view.content.append(text);
      showStatus(view, result.truncated ? 'Se muestran los primeros 256 KiB. Abre el archivo completo con su aplicación.' : view.modal ? 'Vista previa de texto · UTF-8' : '');
    } else if (result.kind === 'video') {
      if (!view.modal) {
        const play = node('button', 'quick-preview-open', 'Ver video en Tanatl');
        play.type = 'button';
        play.onclick = () => openLarge(request.path);
        view.content.append(play); showStatus(view, '');
        return;
      }
      const source = await window.api.videoPrepare(request.path);
      if (!source?.ok) throw Error(source?.error || 'No se pudo abrir el video.');
      if (!currentRequest(request)) {
        await window.api.videoRelease(source.id);
        return;
      }
      view.videoId = source.id;
      const video = node('video', 'quick-preview-video');
      video.controls = true; video.preload = 'metadata'; video.playsInline = true; video.tabIndex = 0;
      video.setAttribute('aria-label', result.name);
      video.addEventListener('error', () => {
        if (!currentRequest(request) || view.videoId !== source.id) return;
        clearContent(view);
        showStatus(view, 'El visor no pudo decodificar este video. Puedes abrirlo con la aplicación predeterminada.', true);
      });
      video.src = source.url; view.content.append(video); showStatus(view, '');
      view.title.textContent = 'Video · ' + result.name;
    } else if (result.kind === 'image' || result.kind === 'pdf') {
      if (result.kind === 'pdf') {view.page = result.page; view.pages = result.pages; setDetail(view, 'pages', String(view.pages));}
      await paintImage(result, request);
      if (!currentRequest(request)) return;
      showStatus(view, view.modal ? (result.kind === 'pdf' ? 'PDF · Usa las flechas para cambiar de página.' : 'Vista previa de imagen') : '');
    } else showStatus(view, result.message || 'Este formato no tiene vista previa. Ábrelo con la aplicación predeterminada.');
  }

  async function processRequests() {
    if (processing) return;
    processing = true;
    try {
      while (pending.size) {
        const [view, request] = pending.entries().next().value;
        pending.delete(view);
        try {
          const result = await window.api.quickPreview(request.path, {page: request.page});
          if (currentRequest(request)) await renderResult(result, request);
        } catch (error) {
          if (currentRequest(request)) {
            clearContent(view); showStatus(view, 'No se pudo mostrar la vista previa: ' + (error?.message || error), true);
          }
        } finally {
          if (request.generation === view.generation) {
            view.busy = false; view.content.setAttribute('aria-busy', 'false'); updatePages(view);
          }
        }
      }
    } finally { processing = false; }
  }

  function requestPage(view) {
    view.generation++; view.busy = true;
    clearContent(view); showStatus(view, 'Cargando vista previa…');
    view.content.setAttribute('aria-busy', 'true'); updatePages(view);
    pending.set(view, {view, path: view.path, page: view.page, generation: view.generation});
    return processRequests();
  }

  function resetView(view) {
    view.generation++; view.revision++; pending.delete(view);
    view.path = ''; view.page = 1; view.pages = 0; view.busy = false;
    clearContent(view); updatePages(view); view.content.setAttribute('aria-busy', 'false');
    view.openButton.hidden = view.openButton.disabled = true;
    for (const id of Object.keys(view.detailValues)) setDetail(view, id, null);
    view.details.hidden = true; view.title.textContent = 'Vista previa';
  }

  function renderSelection(view, entries, folder) {
    resetView(view);
    if (!entries.length) {
      showStatus(view, 'Selecciona un archivo para ver su vista previa y sus detalles.');
      return Promise.resolve();
    }
    if (entries.length > 1) {
      const files = entries.filter(entry => !isDirectory(entry)), folders = entries.length - files.length;
      view.title.textContent = `${entries.length} elementos seleccionados`;
      showStatus(view, `${files.length} archivos · ${folders} carpetas. Selecciona un solo archivo para ver su vista previa.`);
      view.details.hidden = false;
      setDetail(view, 'size', formatBytes(files.reduce((total, entry) => total + (Number.isFinite(entry.size) && entry.size > 0 ? entry.size : 0), 0)) + ' en archivos; carpetas sin calcular');
      setDetail(view, 'location', folder || 'Varias ubicaciones');
      return Promise.resolve();
    }
    const entry = entries[0]; view.path = entry.path;
    view.title.textContent = 'Vista previa · ' + entry.name;
    showEntryDetails(view, entry);
    if (!view.modal) loadDetails(view, entry, view.revision);
    if (isDirectory(entry)) {
      showStatus(view, 'Carpeta · Selecciona un archivo para ver su contenido.');
      return Promise.resolve();
    }
    view.openButton.hidden = view.openButton.disabled = false;
    return requestPage(view);
  }

  function normalizeEntry(entry) {
    if (typeof entry === 'string') entry = {path: entry};
    if (!entry || typeof entry.path !== 'string' || !entry.path) return null;
    return {...entry, name: entry.name || entry.path.split('/').filter(Boolean).pop() || entry.path};
  }

  function rememberEntry(entry) {
    const supplied = typeof entry === 'string' ? {path: entry} : entry;
    const remembered = selection.find(selected => selected.path === supplied?.path);
    return normalizeEntry({...remembered, ...supplied});
  }

  function syncSelection(entries = [], folder = '') {
    const normalized = (Array.isArray(entries) ? entries : []).map(normalizeEntry).filter(Boolean);
    const signature = JSON.stringify([folder, normalized.map(entry => [entry.path, entry.name, entry.ext, isDirectory(entry), entry.size, entry.modified, entry.modifiedMs, entry.createdMs, entry.permissions, entry.isSymlink])]);
    if (signature === fingerprint) return Promise.resolve();
    fingerprint = signature; selection = normalized; folderPath = folder;
    return isOpen() ? renderSelection(sidebar, selection, folderPath) : Promise.resolve();
  }

  function open(entry) {
    let updated = Promise.resolve();
    if (entry !== undefined) {
      const target = rememberEntry(entry);
      const remembered = selection.some(selected => selected.path === target?.path);
      const folder = remembered && folderPath ? folderPath : target ? parentPath(target.path) : folderPath;
      updated = syncSelection(target ? [target] : [], folder);
    }
    sidebar ||= createView();
    if (isOpen()) return updated;
    sidebar.root.hidden = false; onVisibilityChange?.(true);
    return renderSelection(sidebar, selection, folderPath);
  }

  function close() {
    if (!isOpen()) return;
    const restoreFocus = sidebar.root.contains(document.activeElement);
    resetView(sidebar); sidebar.root.hidden = true; onVisibilityChange?.(false);
    if (restoreFocus) document.getElementById('preview-toggle')?.focus();
  }

  function openLarge(entry) {
    const target = entry === undefined ? selection[0] : rememberEntry(entry);
    if (!target || isDirectory(target)) return Promise.resolve();
    large ||= createView(true);
    if (!isLargeOpen()) {
      large.previousFocus = document.activeElement;
      large.root.showModal(); large.closeButton.focus();
    }
    return renderSelection(large, [target], parentPath(target.path));
  }

  function closeLarge() {
    if (!isLargeOpen()) return;
    resetView(large); large.root.close();
    if (large.previousFocus?.isConnected) large.previousFocus.focus();
    large.previousFocus = null;
  }

  function toggle() { return isOpen() ? close() : open(); }

  function changePage(view, offset) {
    if (!view.pages || view.busy || view.page + offset < 1 || view.page + offset > view.pages) return;
    view.page += offset; requestPage(view);
  }

  function handleLargeKey(event) {
    const videoFocused = event.target?.closest?.('video');
    if (videoFocused && !['Escape', 'Tab'].includes(event.key)) return true;
    event.stopPropagation();
    if (event.repeat && [' ', 'Spacebar'].includes(event.key)) {event.preventDefault(); return true;}
    if (['Escape', ' ', 'Spacebar'].includes(event.key)) {event.preventDefault(); closeLarge();}
    else if (event.key === 'ArrowLeft' || event.key === 'ArrowRight') {
      event.preventDefault(); changePage(large, event.key === 'ArrowLeft' ? -1 : 1);
    } else if (event.key === 'Tab') {
      const focusable = [...large.root.querySelectorAll('button:not([disabled]),[tabindex="0"]')].filter(element => !element.hidden);
      const first = focusable[0], last = focusable[focusable.length - 1];
      if (event.shiftKey && (document.activeElement === first || !large.root.contains(document.activeElement))) {event.preventDefault(); last?.focus();}
      else if (!event.shiftKey && (document.activeElement === last || !large.root.contains(document.activeElement))) {event.preventDefault(); first?.focus();}
    }
    return true;
  }

  function handleKey(event) {
    if (isLargeOpen()) return handleLargeKey(event);
    if (!isOpen() || !sidebar.root.contains(event.target || document.activeElement)) return false;
    if (event.key === 'Escape') {event.preventDefault(); event.stopPropagation(); close(); return true;}
    const target = event.target || document.activeElement;
    if (target?.isContentEditable || ['INPUT', 'TEXTAREA', 'SELECT', 'BUTTON', 'A', 'PRE'].includes(target?.tagName)) return false;
    if (sidebar.pages && (event.key === 'ArrowLeft' || event.key === 'ArrowRight')) {
      event.preventDefault(); event.stopPropagation(); changePage(sidebar, event.key === 'ArrowLeft' ? -1 : 1); return true;
    }
    return false;
  }

  document.addEventListener('keydown', handleKey, true);
  window.QuickPreview = {configure, syncSelection, toggle, open, close, isOpen, openLarge, closeLarge, isLargeOpen, handleKey};
})();
