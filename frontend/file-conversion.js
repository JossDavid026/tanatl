const { button, el } = FileTools;
const formats = {
  images: [['png','PNG'], ['jpeg','JPEG'], ['webp','WebP'], ['avif','AVIF'], ['tiff','TIFF']],
  audio: [['mp3','MP3'], ['flac','FLAC'], ['wav','WAV'], ['ogg','OGG (Vorbis)'], ['opus','Opus'], ['aac','AAC']],
  video: [['mp4','MP4'], ['mkv','MKV'], ['webm','WebM']],
};
const image = /\.(png|jpe?g|webp|avif|heic|heif|tiff?|gif|bmp|ico)$/i;
const video = /\.(mp4|mov|m4v|mkv|webm|3gp|avi|wmv|flv|mpe?g|ts|m2ts)$/i;
const basename = path => path.split('/').pop();

export async function show(ctx, initial, folder) {
  const { body, screen, status, current, startTask, openFolder } = ctx;
  screen('Convertir archivos');
  const active = current();
  const capabilities = await api.conversionCapabilities();
  if (!active()) return;
  let paths = [...new Set(initial)];
  let destination = paths.length ? parentFolder(paths[0]) : folder;
  const files = el('details'), count = el('summary'), list = el('ul');
  files.append(count, list);
  body.append(files);
  const selection = el('div', undefined, 'tools-controls');
  const progress = status('');
  progress.after(selection);
  const choose = button('Elegir archivos…', async () => {
    const selected = await api.pickFiles(true);
    if (!active() || !selected?.length) return;
    paths = [...new Set(selected)];
    paint(true);
  });
  const pickDestination = button('Cambiar destino…', async () => {
    const selected = await api.pickFolder();
    if (!active() || !selected) return;
    destination = selected;
    dest.textContent = destination;
  });
  const dest = el('p', destination, 'file-tools-status');
  dest.setAttribute('aria-label','Carpeta de destino');
  selection.append(choose, pickDestination);
  selection.after(dest);
  const controls = el('div', undefined, 'file-tools-fields');
  body.append(controls);
  const field = (label, input) => {
    const row = el('label', label);
    row.append(input);
    controls.append(row);
    return row;
  };
  const type = el('select'), format = el('select'), conflict = el('select');
  const limit = el('input'), quality = el('input');
  const add = (select, value, label, available = true) => {
    const option = el('option', available ? label : label + ' · Falta el conversor');
    option.value = value;
    option.disabled = !available;
    select.append(option);
  };
  add(type,'images','Imagen',capabilities.images);
  add(type,'audio','Audio o extraer audio de video',capabilities.audioVideo);
  add(type,'video','Video',capabilities.audioVideo);
  add(conflict,'keepBoth','Conservar ambos (numerar salida)');
  add(conflict,'skip','Omitir los nombres ocupados');
  field('Tipo de salida', type);
  field('Formato', format);
  field('Si el nombre ya existe', conflict);
  const dimensionRow = field('Lado máximo en píxeles', limit);
  field('Calidad o compresión (1 a 100)', quality);
  limit.type = quality.type = 'number';
  limit.min = '64';
  limit.max = '8192';
  limit.placeholder = 'Tamaño original';
  quality.min = '1';
  quality.max = '100';
  quality.value = '80';
  quality.required = true;
  const requirement = status('');
  format.onchange = () => { quality.disabled = ['wav','tiff'].includes(format.value); };
  function configureType() {
    format.replaceChildren();
    for (const [id,label] of formats[type.value] || []) add(format,id,label);
    format.onchange();
    dimensionRow.firstChild.textContent = type.value === 'video' ? 'Altura máxima en píxeles' : 'Lado máximo en píxeles';
    dimensionRow.hidden = type.value === 'audio' || !type.value;
    limit.disabled = dimensionRow.hidden;
    requirement.textContent = [
      capabilities.images ? '' : 'Falta ImageMagick (magick) para convertir imágenes.',
      capabilities.audioVideo ? '' : 'Falta FFmpeg para convertir audio y video.',
    ].filter(Boolean).join(' ');
  }
  type.onchange = () => { configureType(); convert.disabled = !paths.length || paths.length > 100 || !type.value; };
  const convert = button('Iniciar conversión', async () => {
    if (!type.value || !format.value || !paths.length || !destination) return;
    if (!quality.reportValidity() || !limit.reportValidity()) return;
    const request = {
      sources: paths, destination, format: format.value, conflict: conflict.value,
      quality: quality.valueAsNumber, maxDimension: limit.disabled || !limit.value ? null : limit.valueAsNumber,
    };
    screen('Conversión de archivos');
    const showing = current();
    const message = status('En cola · ' + destination);
    const result = await startTask(id => api.convertFiles(id, request), { background: true });
    if (!showing()) return;
    if (!result?.report) { message.remove(); return; }
    const report = result.report;
    message.textContent = [
      report.cancelled ? 'Conversión cancelada' : '',
      'Guardados: ' + report.outputs.length, 'Omitidos: ' + report.skipped.length, 'Errores: ' + report.errors.length,
    ].filter(Boolean).join(' · ');
    ctx.action('Abrir carpeta de destino', () => openFolder(destination));
    const results = el('ul', undefined, 'tools-conversion-results');
    for (const path of report.outputs) results.append(el('li', basename(path)));
    for (const path of report.skipped) results.append(el('li', basename(path) + ' · Nombre ocupado'));
    for (const failure of report.errors) results.append(el('li', basename(failure.path) + ' · ' + failure.message));
    if (results.children.length) body.append(results);
  });
  body.append(convert);
  function paint(setType) {
    count.textContent = paths.length ? paths.length + ' archivos seleccionados' : 'Ningún archivo seleccionado';
    list.replaceChildren(...paths.slice(0,100).map(path => el('li',path)));
    if (setType) {
      const chosen = paths.length && paths.every(path => image.test(path)) ? 'images' :
        paths.some(path => video.test(path)) ? 'video' : 'audio';
      const option = [...type.options].find(option => option.value === chosen && !option.disabled)
        || [...type.options].find(option => !option.disabled);
      type.value = option?.value || '';
      configureType();
    }
    progress.textContent = paths.length > 100 ? 'Selecciona hasta 100 archivos por lote.' : '';
    convert.disabled = !paths.length || paths.length > 100 || !type.value;
  }
  paint(true);
}
