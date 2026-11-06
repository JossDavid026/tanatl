/* Local, read-only sidebar. Preview requests/decode stay serial and retain no cache. */
(() => {
  'use strict';
  let panel, title, status, content, details, previous, next, counter, openButton;
  let path = '', page = 1, pages = 0, selection = [], folderPath = '', fingerprint = '';
  let generation = 0, selectionRevision = 0, pending = null, processing = false;
  let onVisibilityChange = null;
  const detailValues = {};

  function node(tag, className, text) {
    const element = document.createElement(tag);
    if (className) element.className = className;
    if (text) element.textContent = text;
    return element;
  }

  function button(label, icon, action, id) {
    const element = node('button', 'quick-preview-button');
    element.type = 'button'; element.id = id; element.title = label;
    element.setAttribute('aria-label', label);
    if (window.DvgIcons?.action) element.innerHTML = window.DvgIcons.action(icon);
    else element.textContent = label;
    element.addEventListener('click', action);
    return element;
  }

  function initialize() {
    if (panel) return;
    panel = node('aside', 'quick-preview');
    panel.id = 'quick-preview'; panel.hidden = true;
    panel.setAttribute('aria-labelledby', 'quick-preview-title');
    const header = node('div', 'quick-preview-header');
    title = node('h2'); title.id = 'quick-preview-title';
    header.append(title, button('Cerrar panel de vista previa (Esc)', 'close', close, 'quick-preview-close'));
    const scroll = node('div', 'quick-preview-scroll');
    status = node('p', 'quick-preview-status'); status.id = 'quick-preview-status';
    status.setAttribute('role', 'status'); status.setAttribute('aria-live', 'polite');
    content = node('div', 'quick-preview-content'); content.id = 'quick-preview-content';
    details = node('dl', 'quick-preview-details'); details.id = 'quick-preview-details';
    for (const [id, label] of Object.entries({name: 'Nombre', type: 'Tipo', size: 'Tamaño', created: 'Creado', modified: 'Modificado', location: 'Ubicación', permissions: 'Permisos', dimensions: 'Dimensiones', pages: 'Páginas'})) {
      const row = node('div', 'quick-preview-detail');
      const term = node('dt', '', label), value = node('dd');
      value.id = 'quick-preview-' + id; row.append(term, value); details.append(row);
      detailValues[id] = value;
    }
    scroll.append(status, content, details);
    const footer = node('div', 'quick-preview-footer');
    const pagination = node('div', 'quick-preview-pagination');
    previous = button('Página anterior (←)', 'back', () => changePage(-1), 'quick-preview-previous');
    counter = node('span'); counter.id = 'quick-preview-page';
    next = button('Página siguiente (→)', 'forward', () => changePage(1), 'quick-preview-next');
    pagination.append(previous, counter, next);
    openButton = node('button', 'quick-preview-open', 'Abrir archivo');
    openButton.type = 'button'; openButton.id = 'quick-preview-open';
    openButton.title = 'Abrir con la aplicación predeterminada';
    openButton.addEventListener('click', async () => {
      const target = path, revision = selectionRevision;
      if (!target || openButton.disabled) return;
      try {
        const result = await window.api.openFile(target);
        if (result?.ok === 0) throw new Error(result.error || 'No se pudo abrir el archivo.');
      } catch (error) {
        if (revision === selectionRevision && isOpen()) showStatus('No se pudo abrir el archivo: ' + (error?.message || error), true);
      }
    });
    footer.append(pagination, openButton); panel.append(header, scroll, footer);
    (document.querySelector('.body') || document.body).append(panel);
  }

  function isOpen() { return !!panel && !panel.hidden; }
  function configure(options = {}) { onVisibilityChange = typeof options.onVisibilityChange === 'function' ? options.onVisibilityChange : null; }

  function clearContent() {
    const canvas = content?.querySelector('canvas');
    if (canvas) { canvas.width = 1; canvas.height = 1; }
    content?.replaceChildren();
  }

  function showStatus(message, error = false) {
    status.textContent = message;
    status.setAttribute('role', error ? 'alert' : 'status');
    status.classList.toggle('quick-preview-error', error);
  }

  function setDetail(id, value) {
    detailValues[id].textContent = value ?? 'No disponible';
    detailValues[id].parentElement.hidden = value === null;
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

  function showEntryDetails(entry) {
    details.hidden = false;
    setDetail('name', entry.name);
    setDetail('type', entryType(entry));
    setDetail('size', isDirectory(entry) ? 'No calculado para carpetas' : formatBytes(entry.size));
    setDetail('created', formatDate(entry.created ?? entry.createdMs));
    setDetail('modified', formatDate(entry.modifiedMs ?? entry.modified));
    setDetail('location', parentPath(entry.path));
    setDetail('permissions', entry.permissions || 'No disponible');
    setDetail('dimensions', null); setDetail('pages', null);
  }

  async function loadDetails(entry, revision) {
    if (!window.api.stat) return;
    try {
      const result = await window.api.stat(entry.path);
      if (revision !== selectionRevision || !isOpen() || result?.ok !== 1 || !result.stats) return;
      const stats = result.stats;
      setDetail('size', stats.isDirectory ? 'No calculado para carpetas' : formatBytes(stats.size));
      setDetail('created', formatDate(stats.created));
      setDetail('modified', formatDate(stats.modified));
      setDetail('permissions', stats.permissions || 'No disponible');
    } catch { /* Cached listing details remain useful if stat is unavailable. */ }
  }

  function updatePages() {
    previous.hidden = next.hidden = counter.hidden = pages === 0;
    previous.disabled = processing || page <= 1;
    next.disabled = processing || page >= pages;
    counter.textContent = pages ? `Página ${page} de ${pages}` : '';
  }

  async function paintImage(result, request) {
    if (!['image/jpeg', 'image/png'].includes(result.mime) || typeof result.imageBase64 !== 'string' || result.imageBase64.length > 28 * 1024 * 1024) {
      throw new Error('La imagen de vista previa no es válida.');
    }
    const binary = atob(result.imageBase64);
    const bytes = Uint8Array.from(binary, character => character.charCodeAt(0));
    const bitmap = await createImageBitmap(new Blob([bytes], {type: result.mime}));
    try {
      if (request.generation !== generation || !isOpen()) return;
      const canvas = node('canvas', 'quick-preview-image');
      canvas.id = 'quick-preview-image'; canvas.width = bitmap.width; canvas.height = bitmap.height;
      canvas.setAttribute('role', 'img');
      canvas.setAttribute('aria-label', result.kind === 'pdf' ? `Página ${result.page} de ${result.pages} de ${result.name}` : result.name);
      canvas.getContext('2d').drawImage(bitmap, 0, 0); content.append(canvas);
      if (result.kind === 'image' && result.originalWidth > 0 && result.originalHeight > 0) {
        setDetail('dimensions', `${result.originalWidth} × ${result.originalHeight} px`);
      }
    } finally { bitmap.close(); }
  }

  async function processRequests() {
    if (processing) return;
    processing = true; updatePages();
    try {
      while (pending) {
        const request = pending; pending = null;
        try {
          const result = await window.api.quickPreview(request.path, {page: request.page});
          if (request.generation !== generation || !isOpen()) continue;
          if (!result || result.ok === 0) throw new Error(result?.error || 'No se recibió una vista previa.');
          clearContent();
          if (result.kind === 'text') {
            const text = node('pre', 'quick-preview-text'); text.id = 'quick-preview-text';
            text.tabIndex = 0; text.textContent = result.content;
            text.setAttribute('aria-label', 'Contenido del archivo'); content.append(text);
            showStatus(result.truncated ? 'Se muestran los primeros 256 KiB. Abre el archivo completo con su aplicación.' : '');
          } else if (result.kind === 'image' || result.kind === 'pdf') {
            if (result.kind === 'pdf') {page = result.page; pages = result.pages; setDetail('pages', String(pages));}
            await paintImage(result, request);
            if (request.generation !== generation || !isOpen()) continue;
            showStatus('');
          } else showStatus(result.message || 'Este formato no tiene vista previa. Ábrelo con la aplicación predeterminada.');
        } catch (error) {
          if (request.generation === generation && isOpen()) {
            clearContent(); showStatus('No se pudo mostrar la vista previa: ' + (error?.message || error), true);
          }
        }
      }
    } finally {
      processing = false;
      if (panel) {content.setAttribute('aria-busy', 'false'); updatePages();}
    }
  }

  function requestPage() {
    generation++;
    clearContent(); showStatus('Cargando vista previa…');
    content.setAttribute('aria-busy', 'true');
    pending = {path, page, generation};
    return processRequests();
  }

  function renderSelection() {
    generation++; selectionRevision++; pending = null; path = ''; page = 1; pages = 0;
    clearContent(); updatePages(); content.setAttribute('aria-busy', 'false');
    openButton.hidden = openButton.disabled = true;
    for (const id of Object.keys(detailValues)) setDetail(id, null);
    details.hidden = true;
    title.textContent = 'Vista previa';
    if (!selection.length) {
      showStatus('Selecciona un archivo para ver su vista previa y sus detalles.');
      return Promise.resolve();
    }
    if (selection.length > 1) {
      const files = selection.filter(entry => !isDirectory(entry));
      const folders = selection.length - files.length;
      title.textContent = `${selection.length} elementos seleccionados`;
      showStatus(`${files.length} archivos · ${folders} carpetas. Selecciona un solo archivo para ver su vista previa.`);
      details.hidden = false;
      setDetail('size', formatBytes(files.reduce((total, entry) => total + (Number.isFinite(entry.size) && entry.size > 0 ? entry.size : 0), 0)) + ' en archivos; carpetas sin calcular');
      setDetail('location', folderPath || 'Varias ubicaciones');
      return Promise.resolve();
    }
    const entry = selection[0]; path = entry.path;
    title.textContent = 'Vista previa · ' + entry.name;
    showEntryDetails(entry); loadDetails(entry, selectionRevision);
    if (isDirectory(entry)) {
      showStatus('Carpeta · Selecciona un archivo para ver su contenido.');
      return Promise.resolve();
    }
    openButton.hidden = openButton.disabled = false;
    return requestPage();
  }

  function normalizeEntry(entry) {
    if (typeof entry === 'string') entry = {path: entry};
    if (!entry || typeof entry.path !== 'string' || !entry.path) return null;
    return {...entry, name: entry.name || entry.path.split('/').filter(Boolean).pop() || entry.path};
  }

  function syncSelection(entries = [], folder = '') {
    const normalized = (Array.isArray(entries) ? entries : []).map(normalizeEntry).filter(Boolean);
    const signature = JSON.stringify([folder, normalized.map(entry => [entry.path, entry.name, entry.ext, isDirectory(entry), entry.size, entry.modified, entry.modifiedMs, entry.createdMs, entry.permissions, entry.isSymlink])]);
    if (signature === fingerprint) return Promise.resolve();
    fingerprint = signature; selection = normalized; folderPath = folder;
    return isOpen() ? renderSelection() : Promise.resolve();
  }

  function open(entry) {
    let updated = Promise.resolve();
    if (entry !== undefined) {
      const supplied = typeof entry === 'string' ? {path: entry} : entry;
      const remembered = selection.find(selected => selected.path === supplied?.path);
      const target = normalizeEntry({...remembered, ...supplied});
      const folder = remembered && folderPath ? folderPath : target ? parentPath(target.path) : folderPath;
      updated = syncSelection(target ? [target] : [], folder);
    }
    initialize();
    if (isOpen()) return updated;
    panel.hidden = false; onVisibilityChange?.(true);
    return renderSelection();
  }

  function close() {
    if (!isOpen()) return;
    const restoreFocus = panel.contains(document.activeElement);
    generation++; selectionRevision++; pending = null; path = ''; pages = 0;
    clearContent(); panel.hidden = true; onVisibilityChange?.(false);
    if (restoreFocus) document.getElementById('preview-toggle')?.focus();
  }

  function toggle() { return isOpen() ? close() : open(); }

  function changePage(offset) {
    if (!pages || processing || page + offset < 1 || page + offset > pages) return;
    page += offset; requestPage();
  }

  function handleKey(event) {
    if (!isOpen() || !panel.contains(event.target || document.activeElement)) return false;
    if (event.key === 'Escape') {event.preventDefault(); event.stopPropagation(); close(); return true;}
    const target = event.target || document.activeElement;
    if (target?.isContentEditable || ['INPUT', 'TEXTAREA', 'SELECT', 'BUTTON', 'A', 'PRE'].includes(target?.tagName)) return false;
    if (pages && (event.key === 'ArrowLeft' || event.key === 'ArrowRight')) {
      event.preventDefault(); event.stopPropagation(); changePage(event.key === 'ArrowLeft' ? -1 : 1); return true;
    }
    return false;
  }

  document.addEventListener('keydown', handleKey, true);
  window.QuickPreview = {configure, syncSelection, toggle, open, close, isOpen, handleKey};
})();
