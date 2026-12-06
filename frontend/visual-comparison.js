const { el, button } = FileTools;

export async function show(ctx, initial, previous) {
  const { body, screen, status, action, current, startTask } = ctx;
  const pair = [initial[0] || '', initial[1] || ''];
  selectPair();

  function selectPair() {
    screen('Comparación visual');
    if (previous) action('Volver a las carpetas comparadas', previous);
    const active = current();
    const values = [status(pair[0] || 'Selecciona el archivo de origen'), status(pair[1] || 'Selecciona el archivo de destino')];
    const controls = el('div', undefined, 'tools-controls');
    body.append(controls);
    const compare = button('Comparar archivos', () => compareAt(1));
    const enable = () => { compare.disabled = !pair[0] || !pair[1] || pair[0] === pair[1]; };
    for (const [index, label] of ['Elegir origen…','Elegir destino…'].entries()) {
      controls.append(button(label, async () => {
        const path = await api.pickFiles();
        if (!active() || !path) return;
        pair[index] = path;
        values[index].textContent = path;
        enable();
      }));
    }
    controls.append(compare);
    enable();
  }

  async function compareAt(page) {
    screen('Comparación visual');
    action('Cambiar archivos', selectPair);
    const active = current();
    const pending = status('Leyendo los archivos…');
    const result = await startTask(id => api.analyzeFiles(id, 'visualCompare', pair[0], pair[1], page));
    if (!active()) return;
    pending.remove();
    if (!result) return;
    render(result, page);
  }

  function render(result, page) {
    const header = el('div', undefined, 'visual-pair');
    for (const file of [result.left, result.right]) {
      const column = el('section', undefined, 'visual-file');
      column.title = file.path;
      column.append(el('h4', file.name));
      const details = [
        file.width && file.height ? file.width + ' × ' + file.height + ' px' : '',
        file.extension?.toUpperCase(),
        file.bytes ? fmt(file.bytes) : '0 B',
        file.modifiedMs != null ? new Date(file.modifiedMs).toLocaleString() : '',
      ];
      column.append(el('p', details.filter(Boolean).join(' · ')));
      column.append(button('Abrir con…', () => showOpenWith(file.path)));
      header.append(column);
    }
    body.append(header);
    if (result.kind === 'text') {
      textDiff(body, result.rows, result.left.name, result.right.name);
      return;
    }
    if (result.pdf) {
      const max = Math.min(result.left.pages, result.right.pages);
      const bar = el('div', undefined, 'tools-controls'), label = el('label', 'Página en ambos PDF '), number = el('input');
      number.type = 'number';
      number.min = '1';
      number.max = String(max);
      number.value = String(page);
      number.required = true;
      label.append(number);
      bar.append(label, button('Comparar página', () => {
        if (number.reportValidity()) return compareAt(number.valueAsNumber);
      }), el('span', 'Páginas: ' + result.left.pages + ' / ' + result.right.pages));
      body.append(bar);
    }
    imageDiff(body, result.left, result.right, current());
  }
}

export function textDiff(body, rows, left, right) {
  const controls = el('div', undefined, 'tools-controls'), onlyChanges = el('input');
  onlyChanges.type = 'checkbox';
  const label = el('label');
  label.append(onlyChanges, document.createTextNode(' Mostrar solo cambios'));
  controls.append(label);
  const region = el('div', undefined, 'visual-text-scroll');
  region.tabIndex = 0;
  region.setAttribute('aria-label', 'Diferencias por línea');
  const pages = el('div', undefined, 'tools-controls');
  body.append(controls, region, pages);
  const counts = {added:0,removed:0,changed:0};
  for (const row of rows) if (row.kind !== 'equal') counts[row.kind]++;
  controls.prepend(el('span', 'Añadidas: ' + counts.added + ' · Eliminadas: ' + counts.removed + ' · Modificadas: ' + counts.changed));
  let page = 0;
  const size = 160;
  function paint() {
    const visible = onlyChanges.checked ? rows.filter(row => row.kind !== 'equal') : rows;
    const table = el('table', undefined, 'visual-text');
    const cols = el('colgroup');
    for (const width of ['3em','','3em','']) {
      const col = el('col');
      if (width) col.style.width = width;
      cols.append(col);
    }
    table.append(cols);
    const head = table.createTHead().insertRow();
    for (const name of [left, right]) {
      const column = el('th',name);
      column.colSpan = 2;
      head.append(column);
    }
    const contents = table.createTBody();
    for (const row of visible.slice(page * size, (page + 1) * size)) {
      const tr = contents.insertRow();
      tr.dataset.kind = row.kind;
      for (const line of [row.left, row.right]) {
        tr.append(el('td', line ? String(line.number) : '', 'visual-line-number'), el('td', line?.text || '', 'visual-line'));
      }
    }
    region.replaceChildren(visible.length ? table : el('p','No hay diferencias en las líneas mostradas.'));
    region.scrollTop = 0;
    pages.replaceChildren();
    if (page) pages.append(button('Anterior', () => { page--; paint(); }));
    if ((page + 1) * size < visible.length) pages.append(button('Siguiente', () => { page++; paint(); }));
  }
  onlyChanges.onchange = () => { page = 0; paint(); };
  paint();
}

function imageDiff(body, left, right, active) {
  const controls = el('div', undefined, 'tools-controls'), content = el('div');
  const notice = el('p', '', 'file-tools-status');
  body.append(controls, content, notice);
  const bitmap = file => {
    if (file.mime !== 'image/png' || !file.imageBase64) throw Error('La vista previa es inválida.');
    const img = el('img');
    img.src = 'data:image/png;base64,' + file.imageBase64;
    img.alt = file.name;
    return img;
  };
  const first = bitmap(left), second = bitmap(right);
  let revision = 0;
  const modes = [
    ['Lado a lado', sideBySide], ['Superposición', () => interactive('overlay')],
    ['Antes y después', () => interactive('split')], ['Diferencias', differences],
  ];
  const buttons = modes.map(([label, paint]) => button(label, async () => {
    const request = ++revision;
    for (const control of buttons) control.setAttribute('aria-pressed', String(control.textContent === label));
    notice.textContent = '';
    await paint(() => active() && request === revision);
  }));
  controls.append(...buttons);
  buttons[0].setAttribute('aria-pressed', 'true');
  sideBySide();

  function sideBySide() {
    const pair = el('div', undefined, 'visual-pair visual-images');
    pair.append(first, second);
    content.replaceChildren(pair);
  }

  function interactive(mode) {
    const frame = el('div', undefined, 'visual-image-stack');
    const label = el('label', mode === 'split' ? 'Separación antes y después ' : 'Opacidad del destino ');
    const range = el('input');
    range.type = 'range';
    range.min = '0';
    range.max = '100';
    range.value = '50';
    const top = second.cloneNode();
    frame.append(first.cloneNode(), top);
    label.append(range);
    range.oninput = () => {
      if (mode === 'split') top.style.clipPath = 'inset(0 ' + (100 - range.valueAsNumber) + '% 0 0)';
      else top.style.opacity = range.valueAsNumber / 100;
    };
    range.oninput();
    content.replaceChildren(label, frame);
  }

  async function differences(alive) {
    await Promise.all([first.decode(), second.decode()]);
    if (!alive()) return;
    const w = Math.max(first.naturalWidth, second.naturalWidth);
    const h = Math.max(first.naturalHeight, second.naturalHeight);
    const surface = image => {
      const canvas = el('canvas');
      canvas.width = w;
      canvas.height = h;
      const context = canvas.getContext('2d', { willReadFrequently: true });
      context.drawImage(image, 0, 0);
      return [canvas, context, context.getImageData(0, 0, w, h)];
    };
    const [canvas, context, difference] = surface(first);
    const [, , other] = surface(second);
    let changed = 0;
    const base = difference.data, next = other.data;
    for (let i = 0; i < base.length; i += 4) {
      const delta = Math.max(
        Math.abs(base[i] - next[i]), Math.abs(base[i+1] - next[i+1]),
        Math.abs(base[i+2] - next[i+2]), Math.abs(base[i+3] - next[i+3]),
      );
      if (delta) changed++;
      base[i] = delta ? 255 : 23;
      base[i+1] = delta ? Math.max(50, 185 - delta) : 23;
      base[i+2] = delta ? 55 : 23;
      base[i+3] = 255;
    }
    context.putImageData(difference, 0, 0);
    canvas.setAttribute('role','img');
    canvas.setAttribute('aria-label','Mapa de diferencias de la vista previa');
    canvas.className = 'visual-difference';
    content.replaceChildren(canvas);
    notice.textContent = changed.toLocaleString() + ' píxeles distintos en la vista previa (' + w + ' × ' + h + ' px)';
  }
}
