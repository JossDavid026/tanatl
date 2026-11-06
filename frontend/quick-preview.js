/* Local, read-only preview. One request/decode at a time, with no retained cache. */
(() => {
  'use strict';
  let dialog, title, status, content, previous, next, counter, closeButton;
  let previousFocus = null, path = '', page = 1, pages = 0;
  let generation = 0, pending = null, processing = false;

  function node(tag, className, text) {
    const element = document.createElement(tag);
    if (className) element.className = className;
    if (text) element.textContent = text;
    return element;
  }

  function button(label, icon, action, id) {
    const element = node('button', 'quick-preview-button');
    element.type = 'button';
    element.id = id;
    element.title = label;
    element.setAttribute('aria-label', label);
    if (window.DvgIcons?.action) element.innerHTML = window.DvgIcons.action(icon);
    else element.textContent = label;
    element.addEventListener('click', action);
    return element;
  }

  function initialize() {
    if (dialog) return;
    dialog = node('dialog', 'quick-preview');
    dialog.id = 'quick-preview';
    dialog.setAttribute('aria-modal', 'true');
    dialog.setAttribute('aria-labelledby', 'quick-preview-title');
    dialog.setAttribute('aria-describedby', 'quick-preview-hint');
    const header = node('div', 'quick-preview-header');
    title = node('h2'); title.id = 'quick-preview-title';
    closeButton = button('Cerrar vista previa (Esc o Espacio)', 'close', close, 'quick-preview-close');
    header.append(title, closeButton);
    status = node('p', 'quick-preview-status');
    status.id = 'quick-preview-status'; status.setAttribute('role', 'status');
    status.setAttribute('aria-live', 'polite');
    content = node('div', 'quick-preview-content'); content.id = 'quick-preview-content';
    const footer = node('div', 'quick-preview-footer');
    const hint = node('span', 'quick-preview-hint', 'Esc o Espacio para cerrar');
    hint.id = 'quick-preview-hint';
    const pagination = node('div', 'quick-preview-pagination');
    previous = button('Página anterior (←)', 'back', () => changePage(-1), 'quick-preview-previous');
    counter = node('span'); counter.id = 'quick-preview-page';
    next = button('Página siguiente (→)', 'forward', () => changePage(1), 'quick-preview-next');
    pagination.append(previous, counter, next);
    const openButton = node('button', 'quick-preview-open', 'Abrir con la aplicación predeterminada');
    openButton.type = 'button'; openButton.id = 'quick-preview-open';
    openButton.addEventListener('click', async () => {
      const target = path;
      try {
        const result = await window.api.openFile(target);
        if (result?.ok === 0) throw new Error(result.error || 'No se pudo abrir el archivo.');
        if (path === target) close();
      } catch (error) {
        if (path === target && isOpen()) showStatus('No se pudo abrir el archivo: ' + (error?.message || error), true);
      }
    });
    footer.append(hint, pagination, openButton);
    dialog.append(header, status, content, footer);
    dialog.addEventListener('cancel', event => { event.preventDefault(); close(); });
    document.body.append(dialog);
  }

  function isOpen() { return !!dialog?.open; }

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
      canvas.getContext('2d').drawImage(bitmap, 0, 0);
      content.append(canvas);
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
            showStatus(result.truncated ? 'Se muestran los primeros 256 KiB. Abre el archivo completo con su aplicación.' : 'Vista previa de texto · UTF-8');
          } else if (result.kind === 'image' || result.kind === 'pdf') {
            if (result.kind === 'pdf') {page = result.page; pages = result.pages;}
            await paintImage(result, request);
            if (request.generation !== generation || !isOpen()) continue;
            showStatus(result.kind === 'pdf' ? 'PDF · Usa las flechas para cambiar de página.' : 'Vista previa de imagen');
          } else {
            showStatus(result.message || 'Este formato no tiene vista previa. Ábrelo con la aplicación predeterminada.');
          }
        } catch (error) {
          if (request.generation === generation && isOpen()) {
            clearContent();
            showStatus('No se pudo mostrar la vista previa: ' + (error?.message || error), true);
          }
        }
      }
    } finally {
      processing = false;
      if (dialog) {content.setAttribute('aria-busy', 'false'); updatePages();}
    }
  }

  function requestPage() {
    generation++;
    clearContent(); showStatus('Cargando vista previa…');
    content.setAttribute('aria-busy', 'true');
    pending = {path, page, generation};
    return processRequests();
  }

  function open(entry) {
    const target = typeof entry === 'string' ? entry : entry?.path;
    if (!target || entry?.isDir || entry?.isDirectory) return Promise.resolve();
    initialize();
    if (!isOpen()) {previousFocus = document.activeElement; dialog.showModal();}
    path = target; page = 1; pages = 0;
    title.textContent = 'Vista previa · ' + (typeof entry === 'object' && entry.name || target.split('/').pop());
    updatePages(); closeButton.focus();
    return requestPage();
  }

  function close() {
    if (!isOpen()) return;
    generation++; pending = null; path = ''; pages = 0;
    clearContent(); dialog.close();
    if (previousFocus?.isConnected) previousFocus.focus();
    previousFocus = null;
  }

  function changePage(offset) {
    if (!pages || processing || page + offset < 1 || page + offset > pages) return;
    page += offset;
    requestPage();
  }

  function handleKey(event) {
    if (!isOpen()) return false;
    // Consume all manager shortcuts while the modal owns keyboard focus.
    event.stopPropagation();
    if (['Escape', ' ', 'Spacebar'].includes(event.key)) {event.preventDefault(); close();}
    else if (event.key === 'ArrowLeft' || event.key === 'ArrowRight') {
      event.preventDefault(); changePage(event.key === 'ArrowLeft' ? -1 : 1);
    } else if (event.key === 'Tab') {
      const focusable = [...dialog.querySelectorAll('button:not([disabled]),[tabindex="0"]')].filter(element => !element.hidden);
      const first = focusable[0], last = focusable[focusable.length - 1];
      if (event.shiftKey && (document.activeElement === first || !dialog.contains(document.activeElement))) {event.preventDefault(); last?.focus();}
      else if (!event.shiftKey && (document.activeElement === last || !dialog.contains(document.activeElement))) {event.preventDefault(); first?.focus();}
    }
    return true;
  }

  document.addEventListener('keydown', event => handleKey(event), true);
  window.QuickPreview = {open, close, isOpen, handleKey};
})();
