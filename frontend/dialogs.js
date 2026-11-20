/* Small asynchronous dialogs: consistent keyboard/focus behavior in WebKit and the browser. */
(() => {
  'use strict';
  let queue = Promise.resolve();
  function show(kind, message, options = {}) {
    const run = () => new Promise(resolve => {
      const previousFocus = document.activeElement;
      const dialog = document.createElement('dialog');
      dialog.className = 'ui-dialog'; dialog.id = 'ui-dialog';
      dialog.setAttribute('aria-modal', 'true');
      dialog.setAttribute('aria-labelledby', 'ui-dialog-title');
      dialog.setAttribute('aria-describedby', 'ui-dialog-message');
      const form = document.createElement('form');
      const title = document.createElement('h2');
      title.id = 'ui-dialog-title';
      title.textContent = options.title || (kind === 'prompt' ? 'Nueva carpeta' : kind === 'confirm' ? 'Confirmar' : 'Información del archivo');
      const description = document.createElement(kind === 'prompt' ? 'label' : 'p');
      description.id = 'ui-dialog-message'; description.textContent = String(message);
      form.append(title, description);
      let input;
      if (kind === 'prompt') {
        input = document.createElement('input');
        input.id = 'ui-dialog-input'; input.name = 'value'; input.type = 'text';
        input.value = String(options.value ?? ''); input.required = true;
        input.autocomplete = 'off'; input.spellcheck = false;
        description.htmlFor = input.id;
        form.append(input);
      }
      const actions = document.createElement('div'); actions.className = 'ui-dialog-actions';
      let finished = false;
      const finish = result => {
        if (finished) return; finished = true;
        dialog.close(); dialog.remove();
        if (previousFocus?.isConnected) previousFocus.focus();
        resolve(result);
      };
      let cancel;
      if (kind !== 'alert') {
        cancel = document.createElement('button');
        cancel.type = 'button'; cancel.className = 'ui-dialog-cancel';
        cancel.textContent = options.cancelLabel || 'Cancelar';
        cancel.addEventListener('click', () => finish(kind === 'prompt' ? null : false));
        actions.append(cancel);
      }
      const accept = document.createElement('button');
      accept.type = 'submit'; accept.className = 'ui-dialog-accept';
      accept.textContent = options.acceptLabel || 'Aceptar';
      actions.append(accept); form.append(actions); dialog.append(form); document.body.append(dialog);
      form.addEventListener('submit', event => {
        event.preventDefault();
        if (!input || form.reportValidity()) finish(input ? input.value : true);
      });
      dialog.addEventListener('cancel', event => { event.preventDefault(); finish(kind === 'prompt' ? null : false); });
      // Prevent file-manager shortcuts from running while the modal owns the keyboard.
      dialog.addEventListener('keydown', event => event.stopPropagation());
      dialog.showModal();
      const initial = input || cancel || accept;
      initial.focus(); if (input) input.select();
    });
    const result = queue.then(run);
    queue = result.catch(() => {});
    return result;
  }
  window.uiPrompt = (message, value = '', options = {}) => show('prompt', message, { ...options, value });
  window.uiConfirm = (message, options = {}) => show('confirm', message, options);
  window.uiAlert = (message, options = {}) => show('alert', message, options);
  window.uiConfirmPermanentDelete = (paths, notice = '') => {
    const preview = paths.slice(0, 8).join('\n') + (paths.length > 8 ? '\n…' : '');
    const question = paths.length === 1 ? '¿Eliminar este elemento permanentemente?' : `¿Eliminar permanentemente ${paths.length} elementos?`;
    const warning = 'Se incluye todo el contenido de las carpetas. La operación no se puede deshacer desde Tanatl.';
    return window.uiConfirm([notice, question, preview, warning].filter(Boolean).join('\n\n'), {
      title: 'Eliminar permanentemente', acceptLabel: 'Eliminar permanentemente'
    });
  };
})();
