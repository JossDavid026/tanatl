/* Native dialogs share the explorer's focused tab, transfer queue and path picker. */
(() => {
  'use strict';
  const { el, button, dialog } = FileTools;
  const checked = (result) => {
    if (result?.ok === 0) throw Error(result.error);
    return result;
  };
  const size = (n) => (n === 0 ? '0 B' : fmt(n));
  const tool = async (...args) => checked(await api.desktopTool(...args));
  const join = (root, name) => root.replace(/\/$/, '') + '/' + name;
  const labels = {
    equal: 'Idéntico',
    changed: 'Modificado',
    left: 'Solo en origen',
    right: 'Solo en destino',
    type: 'Tipo incompatible',
  };
  function pages(parent, items, make) {
    const list = el('div', undefined, 'tools-results'),
      controls = el('div', undefined, 'tools-controls');
    let page = 0;
    const paint = () => {
      list.replaceChildren(...items.slice(page * 80, (page + 1) * 80).map(make));
      controls.replaceChildren();
      if (items.length <= 80) return;
      if (page)
        controls.append(
          button('Anterior', () => {
            page--;
            paint();
          }),
        );
      controls.append(el('span', page + 1 + ' / ' + Math.ceil(items.length / 80)));
      if ((page + 1) * 80 < items.length)
        controls.append(
          button('Siguiente', () => {
            page++;
            paint();
          }),
        );
    };
    paint();
    parent.append(list, controls);
  }

  async function restoreWorkspace(snapshot) {
    if (!snapshot?.tabs?.length) throw Error('El espacio no contiene pestañas.');
    // Resolve the saved logical share before replacing the current tabs. A stale
    // SSHFS mountpoint may still be an ordinary empty directory on disk.
    const restored = [];
    for (const saved of snapshot.tabs) {
      const item = { ...saved },
        origin = NetworkView.mountOrigin(item);
      if (origin) {
        const [base, id, share] = origin;
        const info = await api.netServers();
        checked(info);
        const server = info.servers.find((s) => s.id === id);
        if (!server) throw Error('El equipo guardado ya no está disponible en Red.');
        const parts = item.path.slice(base.length).split('/').filter(Boolean);
        const r = checked(
          await api.netFolderOpen(id, { share: server.type === 'sshfs' ? '/' : share, parts }),
        );
        item.path = r.path;
        item.hist = item.hist?.map((p) =>
          p === base || p.startsWith(base + '/') ? r.mountPath + p.slice(base.length) : p,
        );
        item.networkMounts = { ...item.networkMounts, [r.mountPath]: { id, name: share } };
      }
      restored.push(item);
    }
    tabs.forEach(cancelSearch);
    for (const pane of panes) disposePane(pane);
    panes = [];
    tabs = [];
    focusedPaneIdx = 0;
    const ids = restored.map((item) => newTab(item.path, item));
    splitOn = !!snapshot.split && ids.length > 1;
    document.getElementById('panes').classList.toggle('split', splitOn);
    createPane(ids[snapshot.panes?.[0]] || ids[0]);
    if (splitOn) createPane(ids[snapshot.panes?.[1]] || ids[1]);
    setFocus(snapshot.focus === 1 && splitOn ? 1 : 0);
    await Promise.all(panes.map((_, i) => loadPane(i)));
    await saveSession();
  }

  async function open(selected, initialPage, preferred = []) {
    const tab = ct(),
      root = tab.path,
      path = selected || selectedEntries(tab)[0]?.path || root;
    const entries = selectedEntries(tab);
    const selection = preferred.length ? preferred : selected && !entries.some(entry=>entry.path===selected)
      ? [selected] : entries.filter(entry=>!entry.isDirectory).map(entry=>entry.path);
    let visualEnabled = true;
    const view = dialog('Herramientas');
    if (!view) return;
    const { body, d } = view;
    let generation = 0,
      scanId = 0;
    function cancel() {
      generation++;
      if (scanId) {
        api.searchCancel(scanId).catch(showAppError);
        scanId = 0;
      }
    }
    let catalogPage = null;
    const unsubscribe = api.onCfgChanged(({key}) => {
      if (key === 'tool-registry' && d.open && catalogPage) catalogPage().catch(showAppError);
    });
    d.addEventListener('close', () => { cancel(); unsubscribe(); }, { once: true });
    function screen(title) {
      cancel();
      catalogPage=null;
      body.replaceChildren();
      const header = el('div', undefined, 'tools-controls');
      header.append(button('‹ Herramientas', () => menu()), el('h3', title));
      body.append(header);
    }
    const status = (text) => {
      const p = el('p', text, 'file-tools-status');
      p.setAttribute('role', 'status');
      body.append(p);
      return p;
    };
    const action = (label, fn) => { const item = button(label, fn); body.append(item); return item; };
    const handlers = {
      compare,
      storage: () => scan('storage', root),
      duplicates: () => scan('duplicates', root),
      search,
      index,
      convert,
      visualCompare: () => visualCompare(selection),
      imageSimilarity: () => intelligence('imageSimilarity'),
      contentIndex: () => intelligence('contentIndex'),
      semanticIndex: () => intelligence('semanticIndex'),
      palette,
      git,
      connections:async()=>{
        const active=current(),panel=await import('./connections.js');
        if(active())return panel.show(context,root);
      },
      workspaces,
      performance,
      automation: async () => {
        const active = current();
        const module = await import('./automation.js');
        if (active()) return module.show(context);
      },
      nfs,
      custom,
      hash: () => scan('hash', path),
      tags,
      access,
      versions,
      forge: () => tool('forge', selected || root),
      music,
      share: () => tool('share', path),
      dvg: () => tool('dvg', path),
    };
    async function menu(manage = false) {
      cancel();
      const token = generation;
      catalogPage = () => menu(manage);
      const { tools } = checked(await api.toolCatalog());
      visualEnabled = tools.some(tool => tool.id === 'visualCompare' && tool.enabled);
      if (token !== generation || !d.open) return;
      body.replaceChildren();
      if (manage) {
        const header = el('div', undefined, 'tools-controls');
        header.append(
          button('‹ Herramientas', () => menu()),
          el('h3', 'Administrar herramientas'),
        );
        body.append(header);
      } else {
        status(path);
        action('Administrar herramientas', () => menu(true));
      }
      for (const section of new Set(tools.map((t) => t.section))) {
        const items = tools.filter((t) => t.section === section && (manage || t.enabled));
        if (!items.length) continue;
        body.append(el('h3', section));
        const group = el('div', undefined, manage ? 'tools-registry' : 'tools-grid');
        for (const t of items) {
          if (!handlers[t.id]) throw Error('Herramienta sin acción: ' + t.title);
          const requirement = t.program
            ? (t.available ? 'Disponible: ' : 'Falta el programa ') + t.program
            : '';
          if (manage) {
            const row = el('label'),
              input = el('input');
            input.type = 'checkbox';
            input.checked = t.enabled;
            input.disabled = !t.configurable;
            input.dataset.toolId = t.id;
            input.setAttribute('aria-label', t.title);
            input.onchange = async () => {
              input.disabled = true;
              try {
                checked(await api.setToolEnabled(t.id, input.checked));
              } catch (error) {
                input.checked = !input.checked;
                showAppError(error);
              } finally {
                input.disabled = !t.configurable;
              }
            };
            const caption = el('span', t.title);
            caption.append(el('small', [t.capability, requirement].filter(Boolean).join(' ')));
            row.append(input, caption);
            group.append(row);
          } else {
            const label = t.available ? t.title : t.title + ' · Falta ' + t.program;
            const launch = button(label, handlers[t.id]);
            launch.disabled = !t.available;
            launch.title = t.capability;
            launch.dataset.toolId = t.id;
            group.append(launch);
          }
        }
        body.append(group);
      }
    }
    function backgroundButton(id) {
      const token = generation;
      const b = button('Continuar en segundo plano', async () => {
        if (token !== generation || scanId !== id) return;
        checked(await api.taskDetach(id));
        if (token !== generation || !d.open) return;
        scanId = 0;
        // Invalidate the dialog callback while the native worker keeps its permit.
        generation++;
        d.addEventListener('close', () => Transfers.show(), { once: true });
        d.close();
      });
      body.append(b);
      return b;
    }
    const current = () => {
      const token = generation;
      return () => token === generation && d.open;
    };
    async function startTask(invoke, {background = false} = {}) {
      const active = current(), id = (scanId = ++searchSeq);
      const detach = background ? backgroundButton(id) : null;
      action('Ver tareas', () => Transfers.show(d));
      try {
        return checked(await invoke(id));
      } catch (error) {
        if (active()) status(error.message || String(error));
        return null;
      } finally {
        detach?.remove();
        if (scanId === id) scanId = 0;
      }
    }
    async function checkConversion(request) {
      const id=++searchSeq;
      scanId=id;
      try { return await api.checkConversion(id,request); }
      finally { if(scanId===id) scanId=0; }
    }
    function cancelCheck() {
      if(scanId) api.searchCancel(scanId).catch(showAppError);
      scanId=0;
    }
    const context = {body, screen, status, action, current, startTask, checkConversion, cancelCheck, async openFolder(folder) {
      d.close();
      await nav(folder);
    }};
    async function convert() {
      const active = current();
      const module = await import('./file-conversion.js');
      if (active()) return module.show(context, selection, root);
    }
    async function visualCompare(paths, previous) {
      const active = current();
      const module = await import('./visual-comparison.js');
      if (active()) return module.show(context, paths, previous);
    }
    async function intelligence(mode) {
      const active=current();
      const module=await import('./intelligence.js');
      if(active()) await module.show(context, root, mode, visualEnabled ? visualCompare : null);
    }
    async function palette() {
      screen('Paleta de comandos');
      const active=current();
      const {tools}=checked(await api.toolCatalog());
      if(!active())return;
      const input=field('Buscar comando','search');
      const list=el('div',undefined,'tools-grid');
      body.append(list);
      const normalize=text=>text.normalize('NFD').replace(/\p{Diacritic}/gu,'').toLowerCase();
      const paint=()=>{
        const words=normalize(input.value.trim()).split(/\s+/);
        const matches=tools.filter(t=>t.id!=='palette'&&t.enabled&&t.available&&words.every(word=>
          normalize(t.title+' '+t.section+' '+t.capability+' '+t.keywords).includes(word)));
        list.replaceChildren(...matches.map(t=>button(t.title+' · '+t.section,handlers[t.id])));
        if(!matches.length)list.append(el('p','Ningún comando disponible coincide.'));
      };
      input.oninput=paint;
      input.onkeydown=e=>{if(e.key==='Enter'){e.preventDefault();list.querySelector('button')?.click();}};
      paint();
      input.focus();
    }
    async function scan(mode, folder, other) {
      const titles = {
        storage: 'Uso de almacenamiento',
        duplicates: 'Archivos duplicados',
        hash: 'SHA-256',
        compare: 'Comparación de carpetas',
      };
      screen(titles[mode]);
      status(other ? folder + ' ↔ ' + other : folder);
      const message = status('Leyendo…'),
        id = ++searchSeq,
        token = generation;
      scanId = id;
      const background=mode==='hash'?backgroundButton(id):null;
      action('Ver tareas',()=>Transfers.show(d));
      try {
        const result = checked(await api.analyzeFiles(id, mode, folder, other || null));
        if (token !== generation) return;
        message.remove();
        if (mode === 'hash') {
          const digest = el('code', result.hash);
          body.append(digest);
          const expected = field('SHA-256 esperado', 'text');
          const verdict = status('');
          expected.oninput = () => {
            verdict.textContent = !expected.value
              ? ''
              : expected.value.trim().toLowerCase() === result.hash
                ? 'Coincide'
                : 'No coincide';
          };
        } else if (mode === 'storage') {
          const total = result.children.reduce((n, c) => n + c.size, 0);
          status(
            size(total) +
              ' asignados en las entradas de esta carpeta. Los enlaces duros se cuentan una vez.',
          );
          if (result.skipped)
            status(result.skipped + ' rutas omitidas por acceso o por estar repetidas.');
          const categories = el('div', undefined, 'tools-categories');
          for (const [category, bytes] of Object.entries(result.categories)) {
            const meter = el('meter');
            meter.max = total || 1;
            meter.value = bytes;
            meter.setAttribute('aria-label', category);
            const row = el('div', category + ' · ' + size(bytes));
            row.append(meter);
            categories.append(row);
          }
          body.append(categories, el('h3', 'Por archivo o carpeta'));
          pages(body, result.children, (c) => {
            const row = el('div', undefined, 'tools-storage');
            row.append(
              button(c.path.split('/').pop() + ' · ' + size(c.size), () =>
                c.directory ? scan(mode, c.path) : reveal(c.path),
              ),
            );
            const meter = el('meter');
            meter.max = total || 1;
            meter.value = c.size;
            row.append(meter);
            return row;
          });
          if (result.largest.length) {
            body.append(el('h3', 'Archivos de mayor tamaño'));
            pages(body, result.largest, (f) =>
              button(size(f.size) + ' · ' + f.path, () => reveal(f.path)),
            );
          }
          if(checked(await api.toolCatalog()).tools.some(t=>t.id==='duplicates'&&t.enabled) && token===generation)
            action('Buscar duplicados aquí', () => scan('duplicates', folder));
        } else if (mode === 'duplicates') {
          status(result.groups.length + ' grupos con contenido idéntico (SHA-256).');
          pages(body, result.groups, (group) => {
            const details = el('details');
            details.append(
              el('summary', group.paths.length + ' archivos · ' + size(group.size) + ' cada uno'),
            );
            details.ontoggle = () => {
              if (details.open && details.childElementCount === 1)
                pages(details, group.paths, (p) => button(p, () => reveal(p)));
            };
            return details;
          });
        } else comparison(folder, other, result.rows);
      } catch (error) {
        if (token === generation) message.textContent = String(error.message || error);
      } finally {
        background?.remove();
        if (scanId === id) scanId = 0;
      }
    }
    async function reveal(file) {
      d.close();
      await nav(parentFolder(file));
      selectAndReveal(focusedPane(), [file]);
    }
    async function compare() {
      const other = splitOn ? tabOfPane(panes[1 - focusedPaneIdx])?.path : null;
      const dest = other?.startsWith('/') && other !== root ? other : await api.pickFolder();
      if (!dest) return;
      if (root === dest || root.startsWith(join(dest, '')) || dest.startsWith(join(root, '')))
        throw Error('Selecciona dos carpetas independientes.');
      await scan('compare', root, dest);
    }
    function comparison(left, right, rows) {
      const counts = {};
      for (const row of rows) counts[row.state] = (counts[row.state] || 0) + 1;
      status(
        Object.keys(labels)
          .map((k) => labels[k] + ' · ' + (counts[k] || 0))
          .join('   '),
      );
      pages(body, rows, (row) => {
        const line = el('div', labels[row.state] + ' · ' + row.path, 'tools-controls');
        if (visualEnabled && row.state === 'changed' && row.leftFile && row.rightFile) {
          line.append(button('Comparación visual', () => visualCompare(
            [join(left,row.path),join(right,row.path)],
            () => { screen('Comparación de carpetas'); comparison(left,right,rows); }
          )));
        }
        if (row.state === 'left' && row.leftFile || row.state === 'right' && row.rightFile) {
          const file = join(row.state === 'left' ? left : right,row.path);
          line.append(button('Abrir con…', () => showOpenWith(file)));
        }
        return line;
      });
      action('Preparar copia origen → destino', () => preview(left, right, 'left'));
      action('Preparar copia destino → origen', () => preview(right, left, 'right'));
      action('Preparar copia en ambos sentidos', () => preview(left, right, 'both'));
      function preview(from, to, direction) {
        screen('Vista previa de sincronización');
        const exclusive = new Set(
          rows.filter((r) => ['left', 'right', 'type'].includes(r.state)).map((r) => r.path),
        );
        const plan = [];
        for (const row of rows) {
          const both = direction === 'both';
          if (!(
            (both && ['left', 'right'].includes(row.state)) ||
            row.state === direction ||
            (!both && row.state === 'changed')
          ))
            continue;
          let ancestor = row.path,
            covered = false;
          while (ancestor.includes('/')) {
            ancestor = ancestor.slice(0, ancestor.lastIndexOf('/'));
            if (exclusive.has(ancestor)) {
              covered = true;
              break;
            }
          }
          if (covered) continue;
          const reverse = both && row.state === 'right',
            source = join(reverse ? to : from, row.path),
            target = join(reverse ? from : to, row.path);
          plan.push({ source, destination: parentFolder(target) });
        }
        status(
          plan.length +
            ' elementos para copiar. Las carpetas exclusivas incluyen su contenido. ' +
            (direction === 'both'
              ? 'Los archivos modificados en ambos lados requieren elegir una dirección.'
              : 'Los reemplazos se confirman en Transferencias.'),
        );
        pages(body, plan, (item) => el('div', item.source + ' → ' + item.destination));
        if (plan.length)
          action('Añadir a Transferencias', async () => {
            const batches = new Map();
            for (const item of plan) {
              if (!batches.has(item.destination)) batches.set(item.destination, []);
              batches.get(item.destination).push(item.source);
            }
            d.close();
            for (const [dest, sources] of batches) {
              const mount = panes
                .map((p) => NetworkView.mountOrigin(tabOfPane(p)))
                .find((m) => m && (dest === m[0] || dest.startsWith(m[0] + '/')));
              for (let i = 0; i < sources.length; i += 1000)
                if (!(await Transfers.start(sources.slice(i, i + 1000), dest, 'copy', mount?.[0])))
                  return;
            }
          });
      }
    }
    function field(label, type, value = '') {
      const row = el('label', label, 'tools-field'),
        input = el('input');
      input.type = type;
      input.value = value;
      row.append(input);
      body.append(row);
      return input;
    }
    function search() {
      screen('Búsqueda avanzada');
      const filters = tab.filters || {};
      status('Carpeta actual · ' + root);
      const name = field('Nombre o patrón', 'text', tab.search || ''),
        ext = field('Extensión', 'text', filters.extension || ''),
        min = field('Tamaño mínimo en bytes', 'number', filters.minBytes ?? ''),
        max = field('Tamaño máximo en bytes', 'number', filters.maxBytes ?? ''),
        after = field('Modificado desde', 'date'),
        before = field('Modificado hasta (inclusive)', 'date'),
        content = field('Contiene el texto literal', 'text', filters.content || ''),
        tag = field('Etiqueta exacta', 'text', filters.tag || '');
      const searchField = (label, element) => {
        const row = el('label', label, 'tools-field');
        row.append(element);
        body.append(row);
        return element;
      };
      const type = searchField('Tipo de archivo', el('select'));
      for (const [value, label] of [
        ['any', 'Todos'], ['file', 'Archivos'], ['directory', 'Carpetas'],
        ['image', 'Imágenes'], ['video', 'Videos'], ['document', 'Documentos'], ['other', 'Otros'],
      ]) {
        const option = el('option', label);
        option.value = value;
        type.append(option);
      }
      type.value = filters.entryType || 'any';
      const regex = field('Usar expresión regular en el nombre', 'checkbox');
      regex.checked = Boolean(filters.regex);
      const hidden = field('Incluir archivos y carpetas ocultos', 'checkbox');
      hidden.checked = Boolean(filters.includeHidden);
      const roots = searchField('Carpetas adicionales, una ruta por línea', el('textarea'));
      roots.rows = 2;
      roots.value = (filters.extraRoots || []).join('\n');
      action('Añadir carpeta…', async () => {
        const folder = await api.pickFolder();
        if (folder && roots.isConnected && !lines(roots).includes(folder) && folder !== root) {
          roots.value = [...lines(roots), folder].join('\n');
        }
      });
      const excluded = searchField('Excluir carpetas por nombre o ruta, una por línea', el('textarea'));
      excluded.rows = 2;
      excluded.value = (filters.excludeDirectories || []).join('\n');
      const totalBudget = field('Límite de lectura total en MiB', 'number', filters.readLimitMib ?? '128'),
        fileBudget = field('Límite de lectura por archivo en MiB', 'number', filters.fileLimitMib ?? '8');
      totalBudget.min = fileBudget.min = '1';
      totalBudget.max = '4096';
      fileBudget.max = '1024';
      min.min = max.min = '0';
      for (const input of [name, content]) input.maxLength = 4096;
      const lines = (control) => control.value.split('\n').map(line => line.trim()).filter(Boolean);
      const localDate = (ms) => {
        const date = new Date(ms);
        return [
          date.getFullYear(),
          String(date.getMonth() + 1).padStart(2, '0'),
          String(date.getDate()).padStart(2, '0'),
        ].join('-');
      };
      if (filters.afterMs != null) after.value = localDate(filters.afterMs);
      if (filters.beforeMs != null) before.value = localDate(filters.beforeMs - 1);
      action('Buscar', () => {
        const opts = {
          extension: ext.value.trim(), content: content.value, tag: tag.value.trim(),
          entryType: type.value, regex: regex.checked, includeHidden: hidden.checked,
          extraRoots: lines(roots), excludeDirectories: lines(excluded),
        };
        if (opts.extraRoots.length > 7 || opts.extraRoots.some(path => !path.startsWith('/'))) {
          throw Error('Añade hasta siete rutas de carpeta absolutas.');
        }
        for (const [key, input] of [
          ['minBytes', min], ['maxBytes', max],
          ['readLimitMib', totalBudget], ['fileLimitMib', fileBudget],
        ]) {
          if (!input.value) continue;
          if (!input.reportValidity() || !Number.isSafeInteger(input.valueAsNumber)) return;
          opts[key] = input.valueAsNumber;
        }
        if (after.value) opts.afterMs = new Date(after.value + 'T00:00:00').getTime();
        if (before.value) {
          const date = new Date(before.value + 'T00:00:00');
          date.setDate(date.getDate() + 1);
          opts.beforeMs = date.getTime();
        }
        if (opts.minBytes > opts.maxBytes || opts.afterMs >= opts.beforeMs)
          throw Error('Revisa el orden de los límites.');
        tab.filters = opts;
        resetSearchQuery(tab, name.value.trim() || (opts.regex ? '.*' : '*'));
        d.close();
        renderABar();
        renderTabContents(tab);
      });
    }
    async function index() {
      screen('Índice de nombres');
      const token = generation;
      const lookup = async (prefix) =>
        checked(await api.analyzeFiles(++searchSeq, 'indexSearch', root, prefix));
      const result = await lookup('');
      if (token !== generation) return;
      if (result.indexed)
        status(result.total + ' entradas · Actualizado ' + new Date(result.created).toLocaleString());
      else
        status(
          'Crea un índice local de nombres para buscar por prefijo. Al actualizar se vuelven a leer las carpetas que cambiaron.',
        );
      action(result.indexed ? 'Actualizar índice' : 'Crear índice', async () => {
        screen(result.indexed ? 'Actualizando índice' : 'Creando índice');
        status(root);
        const current = generation,
          id = (scanId = ++searchSeq);
        const background=backgroundButton(id);
        action('Ver tareas',()=>Transfers.show(d));
        try {
          await api.analyzeFiles(id, 'indexBuild', root, null);
          if (current === generation) await index();
        } catch (error) {
          if (current === generation) status(String(error));
        } finally {
          background.remove();
          if (scanId === id) scanId = 0;
        }
      });
      if (!result.indexed) return;
      action('Quitar índice', async () => {
        await api.analyzeFiles(++searchSeq, 'indexRemove', root, null);
        await index();
      });
      const prefix = field('Nombre que empieza con', 'search'),
        out = el('div');
      body.append(out);
      let revision = 0;
      function paint(found) {
        out.replaceChildren();
        if (found.capped)
          out.append(el('p', 'Primeras 1 000 coincidencias. Escribe más letras para acotar.'));
        pages(out, found.paths, (p) =>
          button(p, async () => {
            const file = join(root, p);
            checked(await api.stat(file));
            await reveal(file);
          }),
        );
      }
      paint(result);
      prefix.oninput = async () => {
        const request = ++revision;
        try {
          const found = await lookup(prefix.value);
          if (request === revision && token === generation) paint(found);
        } catch (error) {
          if (request === revision && token === generation) out.textContent = String(error);
        }
      };
    }
    async function git() {
      const active=current();
      const panel=await import('./git-panel.js');
      if(active())return panel.show(context,root);
    }
    async function tags() {
      screen('Etiqueta del archivo');
      const previous = (await tool('tagGet', path)).tag;
      const input = field('Categoría (vacía para quitar)', 'text', previous);
      action('Guardar etiqueta', async () => {
        await tool('tagSet', path, input.value);
        d.close();
      });
    }
    async function access() {
      screen('Permisos y ACL');
      const details = await tool('access', path);
      const bits = field('Permisos en octal', 'text', details.mode);
      action('Aplicar permisos', async () => {
        await tool('mode', path, bits.value);
        await access();
      });
      const owner = field('Propietario y grupo', 'text', details.uid + ':' + details.gid);
      action('Cambiar propietario y grupo', async () => {
        await tool('owner', path, owner.value);
        await access();
      });
      status(details.acl);
      const acl = field('Entrada ACL, por ejemplo u:david:rw-', 'text');
      action('Aplicar entrada ACL', async () => {
        await tool('acl', path, acl.value);
        await access();
      });
    }
    async function versions() {
      screen('Versiones de Snapper');
      const result = await tool('versions', path);
      status(result.versions.length + ' versiones disponibles');
      pages(body, result.versions, ([id, p]) => button('#' + id + ' · ' + p, () => reveal(p)));
    }
    async function nfs() {
      screen('Conectar NFS');
      const uri = field('Exportación NFS', 'text', 'nfs://');
      action('Montar y abrir', async () => {
        const result = await tool('nfs', uri.value);
        d.close();
        await nav(result.path);
      });
    }
    function performance() {
      screen('Perfil de rendimiento');
      const active = settings.performance || 'auto';
      const labels = {auto:'Automático', light:'Ligero', balanced:'Equilibrado', power:'Alto rendimiento', custom:'Personalizado'};
      const save = async (id, custom) => {
        const revision=generation;
        if (custom) settings.performanceCustom = custom;
        settings.performance = id;
        checked(await saveSettings());
        await applyPerformance(root);
        if(d.open && revision===generation)performance();
      };
      for(const [id,label] of Object.entries(labels)){
        const b=button(label,()=>save(id)); b.setAttribute('aria-pressed',String(id===active));body.append(b);
      }
      if(resourceInfo){
        const h=resourceInfo.hardware;
        status('Perfil efectivo · '+labels[resourceInfo.effective]+(resourceInfo.limited?' (ahorro temporal)':'')+
          ' · '+h.logical+' procesadores lógicos · '+perf.cpu+' trabajadores · '+perf.cache.toLocaleString('es',{maximumFractionDigits:2})+' MiB de caché en esta ventana.');
      }
      if (resourceInfo) {
        const h = resourceInfo.hardware;
        const details = el('details');
        details.append(el('summary', 'Hardware y límites detectados'));
        const kinds = {unknown:'Desconocido',remote:'Remoto',ssd:'SSD',nvme:'NVMe',hdd:'Disco mecánico'};
        const facts = [
          ['Núcleos físicos', h.physical], ['RAM total (MiB)', h.totalMib],
          ['RAM disponible (MiB)', h.availableMib], ['Límite de RAM del cgroup (MiB)', h.memoryLimitMib],
          ['Cuota de CPU del cgroup', h.cpuQuota], ['Carga media (1 min)', h.load],
          ['Presión de CPU (%, 10 s)', h.cpuPressure], ['Presión de memoria (%, 10 s)', h.memoryPressure], ['Presión de E/S (%, 10 s)', h.ioPressure],
          ['Almacenamiento', kinds[resourceInfo.storageType]], ['Batería (%)', h.batteryPercent],
          ['Corriente externa', h.acOnline===null?null:h.acOnline?'Sí':'No'],
        ];
        for(const [label,value] of facts) if(value!=null)details.append(el('div',label+' · '+value));
        body.append(details);
      }
      if(active==='power'){
        const refresh=field('Actualizar índices locales existentes al detectar cambios o al abrir la carpeta (cada 24 h)','checkbox');
        refresh.checked=settings.performanceIndexRefresh===true;
        refresh.onchange=()=>{settings.performanceIndexRefresh=refresh.checked;save(active).catch(showAppError);};
      }
      if(active!=='custom')return;
      const values=settings.performanceCustom||{};
      const inputs={};
      for(const [key,label,min,max,initial] of [
        ['cpu','Trabajadores de CPU',1,16,3], ['storage','Lecturas de almacenamiento simultáneas',1,16,2],
        ['network','Lecturas remotas simultáneas',1,8,2], ['cache','Caché de miniaturas compartida (MiB)',4,512,24],
        ['queue','Lecturas en espera',1,96,24], ['margin','Precarga alrededor de la vista (px)',0,1500,240],
        ['encoderThreads','Hilos por codificador',1,16,2], ['conversionJobs','Conversiones simultáneas',1,4,1],
        ['conversionMemoryMib','Memoria por conversor (MiB, datos privados para documentos)',512,3072,1536],
        ['conversionNice','Prioridad del conversor (0 normal, 19 mínima)',0,19,5],
        ['previewSide','Lado máximo de la vista previa (px)',800,3200,2400]
      ]){
        const input=field(label,'number',values[key]??initial);
        input.min=min;input.max=max;input.step=1;input.required=true;inputs[key]=input;
      }
      const hardware=field('Permitir aceleración multimedia por hardware','checkbox');hardware.checked=values.hardwareEncoding!==false;
      const thumbs=field('Miniaturas en carpetas','checkbox');thumbs.checked=values.thumbnails!==false;
      const indexes=field('Actualizar índices locales existentes al detectar cambios o al abrir la carpeta (cada 24 h)','checkbox');
      indexes.checked=values.refreshIndexes===true;
      action('Guardar límites',async()=>{
        const options={hardwareEncoding:hardware.checked,thumbnails:thumbs.checked,refreshIndexes:indexes.checked};
        for(const [key,input] of Object.entries(inputs)){
          if(!input.reportValidity())return;
          options[key]=input.valueAsNumber;
        }
        await save('custom',options);
      });
    }
    async function workspaces() {
      screen('Espacios de trabajo');
      const spaces = await api.loadCfg('workspaces', {});
      const name = field('Nombre del espacio', 'text');
      action('Guardar pestañas y paneles', async () => {
        const key = name.value.trim();
        if (!key) return;
        if (
          Object.hasOwn(spaces, key) &&
          !(await uiConfirm('¿Reemplazar «' + key + '»?', { title: 'Espacio de trabajo' }))
        )
          return;
        checked(
          await api.toolPreference('workspaces', key, { ...sessionData(), focus: focusedPaneIdx }),
        );
        await workspaces();
      });
      for (const [key, value] of Object.entries(spaces)) {
        const row = el('div', undefined, 'tools-controls');
        row.append(
          button('Abrir ' + key, async () => {
            d.close();
            await restoreWorkspace(value);
          }),
          button('Quitar ' + key, async () => {
            checked(await api.toolPreference('workspaces', key, null));
            await workspaces();
          }),
        );
        body.append(row);
      }
    }
    async function custom() {
      screen('Acciones personalizadas');
      const actions = await api.loadCfg('custom-actions', {});
      const name = field('Nombre de la acción', 'text');
      action('Elegir ejecutable o script', async () => {
        if (!name.value.trim()) throw Error('Escribe el nombre de la acción.');
        const exe = await api.pickProgram();
        if (!exe) return;
        checked(await api.toolPreference('custom-actions', name.value.trim(), exe));
        await custom();
      });
      status(
        'Cada ejecutable recibe la ruta seleccionada como primer argumento. Los scripts necesitan permiso de ejecución.',
      );
      for (const [key, exe] of Object.entries(actions)) {
        const row = el('div', undefined, 'tools-controls');
        row.append(
          button(key, () => tool('custom', path, key)),
          el('small', exe),
          button('Quitar', async () => {
            checked(await api.toolPreference('custom-actions', key, null));
            await custom();
          }),
        );
        body.append(row);
      }
    }
    async function music() {
      screen('Biblioteca de Disaylix');
      status(
        'Selecciona la carpeta de música de tu servidor Navidrome, local o montada. Tanatl copiará allí la selección para que el servidor la indexe.',
      );
      const dest = await api.loadCfg('music-library', '');
      async function send(folder) {
        if (!folder) return;
        const mounts = checked(await api.netStatus()).mounts;
        const remote = mounts
          .filter((m) => m.path && (folder === m.path || folder.startsWith(m.path + '/')))
          .sort((a, b) => b.path.length - a.path.length)[0];
        const saved = await api.loadCfg('music-mount', '');
        if (saved && !remote) throw Error('Vuelve a conectar la biblioteca de música.');
        d.close();
        await Transfers.start([path], folder, 'copy', remote?.path);
      }
      if (dest) action('Copiar a ' + dest, () => send(dest));
      action('Elegir biblioteca…', async () => {
        const folder = await api.pickFolder();
        if (!folder) return;
        const mounts = checked(await api.netStatus()).mounts;
        const remote = mounts.find(
          (m) => m.path && (m.path === folder || folder.startsWith(m.path + '/')),
        );
        checked(await api.saveCfg('music-mount', remote?.path || ''));
        checked(await api.saveCfg('music-library', folder));
        await music();
      });
    }
    if (initialPage === 'performance') performance();
    else if (['convert','visualCompare','palette'].includes(initialPage)) {
      const catalog = checked(await api.toolCatalog());
      if (!d.open) return;
      if (catalog.tools.some(tool => tool.id === initialPage && tool.enabled)) await handlers[initialPage]();
      else await menu();
    } else await menu();
  }
  window.PowerTools = { open, restoreWorkspace };
})();
