const { button, el } = FileTools;
const formats = {
  images: [['png','PNG'], ['jpeg','JPEG'], ['webp','WebP'], ['avif','AVIF'], ['tiff','TIFF']],
  audio: [['mp3','MP3'], ['flac','FLAC'], ['wav','WAV'], ['ogg','OGG (Vorbis)'], ['opus','Opus'], ['aac','AAC']],
  documents: [['pdf','PDF'], ['docx','DOCX'], ['odt','ODT']],
  video: [['mp4','MP4'], ['mkv','MKV'], ['webm','WebM']],
};
const image = /\.(png|jpe?g|webp|avif|heic|heif|tiff?|gif|bmp|ico)$/i;
const video = /\.(mp4|mov|m4v|mkv|webm|3gp|avi|wmv|flv|mpe?g|ts|m2ts)$/i;
const basename = path => path.split('/').pop();

const templates = [
  ['Video de alta calidad','video','mkv',null,95], ['Video para móviles','video','mp4',720,76],
  ['Video comprimido','video','mp4',720,55], ['Video 720p','video','mp4',720,80],
  ['Video 1080p','video','mp4',1080,80], ['Video 4K','video','mp4',2160,85],
  ['Audio sin pérdida','audio','flac',null,80], ['Audio comprimido','audio','mp3',null,70],
  ['Imágenes para web','images','webp',1600,75], ['Imágenes de alta calidad','images','png',null,85],
  ['Extracción de audio','audio','aac',null,85],
];
const documentFile = /\.(odt|docx|ods|xlsx|odp|pptx)$/i;

export async function show(ctx, initial, folder, retry) {
  const { body, screen, status, current, startTask, openFolder } = ctx;
  screen('Convertir archivos');
  const active = current();
  const [capabilities, saved] = await Promise.all([api.conversionCapabilities(),api.loadCfg('conversion-profiles',{})]);
  if (!active()) return;
  let paths = [...new Set(initial)];
  let destination = retry?.destination ?? (paths.length ? parentFolder(paths[0]) : folder);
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
  add(type,'documents','Documentos',capabilities.documents);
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
  const preset = el('select'), codec = el('select'), bitrate = el('input'), mode = el('select'), device = el('select');
  const presets = new Map();
  function register(id, name, value) {
    if (!value || !formats[value.type]?.some(([format]) => format === value.format)) return;
    if (!presets.has(id)) add(preset,id,name,[...type.options].some(o=>o.value===value.type && !o.disabled));
    presets.set(id,value);
  }
  add(preset,'','Ajustes actuales');
  for (const [name,type,format,maxDimension,quality] of templates)
    register(name,name,{type,format,maxDimension,quality});
  for (const [name,value] of Object.entries(saved || {})) register('user/'+name,name+' · Personal',value);
  field('Perfil multimedia',preset);
  const codecRow = field('Códec de video',codec);
  const rateRow = field('Bitrate objetivo en kbit/s (opcional)',bitrate);
  bitrate.type = 'number'; bitrate.step = '1';
  for (const [id,label] of [['auto','Automática'],['cpu','Solo CPU'],['gpu','Preferir GPU'],['manual','Selección manual']]) add(mode,id,label);
  const modeRow = field('Aceleración',mode);
  const deviceRow = field('Codificador y dispositivo',device);
  const engineStatus = status('');
  let hardware, pending, selectedEngine;
  let lastCheck = '', checkRevision = 0, checkedSelection, timer;
  function checkSelectedEngine(candidate) {
    const request = candidate && paths.length && paths.length<=100
      ? {...values(), sources:paths, destination, conflict:conflict.value, engine:candidate.id} : null;
    const key=request ? JSON.stringify(request) : '';
    if(lastCheck===key) return;
    const revision=++checkRevision;
    clearTimeout(timer);
    ctx.cancelCheck();
    lastCheck=key;
    checkedSelection=null;
    if(request) timer=setTimeout(async()=>{
      if(!active() || revision!==checkRevision) return;
      let result;
      try { result=await ctx.checkConversion(request); }
      catch(error) { result={ok:0,error:String(error)}; }
      if(active() && revision===checkRevision) {checkedSelection=result;paintEngine();}
    },200);
  }
  function paintEngine() {
    const video = type.value === 'video';
    modeRow.hidden = codecRow.hidden = !video;
    const compatible = hardware?.engines?.filter(e=>e.codec === codec.value) || [];
    const cpuAvailable = !hardware || hardware.cpu?.includes(codec.value);
    mode.options[1].disabled = !cpuAvailable;
    mode.options[2].disabled = mode.options[3].disabled = !compatible.length;
    const previous = device.value;
    device.replaceChildren();
    for(const e of compatible) add(device,e.id,e.encoder+' · '+e.device);
    if(compatible.some(e=>e.id===previous)) device.value=previous;
    deviceRow.hidden = !video || mode.value !== 'manual';
    const useGpu = mode.value === 'manual' || mode.value === 'gpu' || (mode.value === 'auto' && (hardware?.preferHardware || !cpuAvailable));
    selectedEngine = video && useGpu ? compatible.find(e=>e.id===device.value) : undefined;
    checkSelectedEngine(selectedEngine);
    const checking = !!selectedEngine && !checkedSelection;
    const rejection = selectedEngine && checkedSelection && !checkedSelection.compatible;
    if(rejection) selectedEngine=undefined;
    const waiting = video && (!hardware || checking);
    const missing = video && !selectedEngine && (mode.value === 'manual' || !cpuAvailable);
    const name = video ? (selectedEngine ? selectedEngine.encoder+' · '+selectedEngine.device : 'CPU · '+(codec.value==='vp9'?'libvpx-vp9':'libx264'))
      : ({images:'ImageMagick',audio:'FFmpeg · CPU',documents:'LibreOffice aislado'})[type.value];
    engineStatus.textContent = waiting ? 'Comprobando codificadores del equipo…' : name ? 'Motor previsto · '+name : '';
    if(checking) engineStatus.textContent='Verificando un fotograma de cada origen con el motor seleccionado…';
    if(missing) engineStatus.textContent='El motor seleccionado no está disponible para este códec.';
    if(rejection) engineStatus.textContent+=' · GPU sin verificar para esta selección. '+(checkedSelection.path?basename(checkedSelection.path)+' · ':'')+(checkedSelection.reason||checkedSelection.error||'Comprobación interrumpida.');
    if (video && hardware && !compatible.length) engineStatus.textContent += hardware.allowed
      ? ' · Sin codificador GPU verificado para esta salida.' : ' · GPU desactivada en Rendimiento.';
    convert.disabled = !paths.length || paths.length > 100 || !type.value || !format.value || waiting || missing;
  }
  function configureFormat(preferredCodec) {
    const previous = preferredCodec || codec.value;
    codec.replaceChildren();
    if (type.value === 'video') {
      if(format.value !== 'webm') add(codec,'h264','H.264');
      if(format.value !== 'mp4') add(codec,'vp9','VP9');
      if([...codec.options].some(o=>o.value===previous)) codec.value=previous;
      if (!pending && !hardware) {
        pending = api.conversionCapabilities('video').then(result => {
          if (!active()) return;
          hardware = result?.engines ? result : {allowed:true,engines:[],cpu:[]}; paintEngine();
        }).catch(() => { if(active()) {hardware={allowed:true,engines:[],cpu:[]}; paintEngine();} });
      }
    }
    rateRow.hidden = !(type.value==='video' || ['mp3','ogg','opus','aac'].includes(format.value));
    bitrate.disabled = rateRow.hidden;
    bitrate.min = type.value==='video'?'64':'32'; bitrate.max = type.value==='video'?'80000':'320';
    quality.disabled = type.value==='documents' || ['wav','tiff'].includes(format.value) || (!bitrate.disabled && !!bitrate.value);
    paintEngine();
  }
  function configureType() {
    const sheetReason = type.value === 'documents' && paths.some(p=>/\.(ods|xlsx)$/i.test(p))
      ? capabilities.spreadsheetLimitation : null;
    format.replaceChildren();
    for (const [id,label] of formats[type.value] || []) {
      const ok = type.value !== 'documents' || (paths.length > 0 && paths.every(p=>
        id==='pdf' ? documentFile.test(p) : id==='odt' ? /\.docx$/i.test(p) : /\.odt$/i.test(p)));
      add(format,id,label);
      format.lastChild.disabled = !ok || !!sheetReason;
    }
    if(format.selectedOptions[0]?.disabled) format.value=[...format.options].find(o=>!o.disabled)?.value || '';
    dimensionRow.firstChild.textContent = type.value === 'video' ? 'Altura máxima en píxeles' : 'Lado máximo en píxeles';
    dimensionRow.hidden = !['images','video'].includes(type.value);
    limit.disabled = dimensionRow.hidden;
    requirement.textContent = [
      capabilities.images ? '' : 'Falta ImageMagick para imágenes.',
      capabilities.audioVideo ? '' : 'Falta FFmpeg para audio y video.',
      capabilities.documents ? '' : 'Documentos requieren LibreOffice y bubblewrap disponibles.',
      sheetReason,
    ].filter(Boolean).join(' ');
    configureFormat();
  }
  function values() {
    return {type:type.value,format:format.value,quality:quality.valueAsNumber,
      maxDimension:limit.disabled || !limit.value ? null : limit.valueAsNumber,
      bitrateKbps:bitrate.disabled || !bitrate.value ? null : bitrate.valueAsNumber,
      videoCodec:type.value==='video'?codec.value:null};
  }
  function applyProfile(p) {
    type.value=p.type; bitrate.value=p.bitrateKbps??''; quality.value=p.quality??80; limit.value=p.maxDimension??'';
    configureType(); format.value=p.format; configureFormat(p.videoCodec);
  }
  preset.onchange = () => { const p=presets.get(preset.value); if(p) applyProfile(p); };
  type.onchange = () => { preset.value=''; bitrate.value=''; configureType(); };
  format.onchange = () => { preset.value=''; configureFormat(); };
  codec.onchange = () => { preset.value=''; paintEngine(); };
  mode.onchange = device.onchange = paintEngine;
  quality.oninput = limit.oninput = () => {preset.value='';paintEngine();};
  bitrate.oninput = () => {preset.value=''; configureFormat();};
  const save = el('details'), profileName = el('input');
  profileName.maxLength=64; profileName.placeholder='Nombre del perfil'; profileName.setAttribute('aria-label','Nombre del perfil');
  save.append(el('summary','Guardar ajustes como perfil'),profileName,button('Guardar perfil',async()=>{
    const name=profileName.value.trim();
    if(!name || !format.value || !quality.reportValidity() || !limit.reportValidity() || !bitrate.reportValidity()) return;
    const key='user/'+name, value=values();
    if(presets.has(key) && !await uiConfirm('¿Reemplazar «'+name+'»?',{title:'Perfil multimedia'})) return;
    const result=await api.toolPreference('conversion-profiles',name,value);
    if(!result?.ok) throw Error(result?.error || 'No se pudo guardar el perfil');
    register(key,name+' · Personal',value); preset.value=key; save.open=false;
  }));
  body.append(save);
  const convert = button('Iniciar conversión', async () => {
    if (!type.value || !format.value || !paths.length || !destination) return;
    if (convert.disabled || !quality.reportValidity() || !limit.reportValidity() || !bitrate.reportValidity()) return;
    const request = {
      sources: paths, destination, conflict: conflict.value,
      ...values(), engine: selectedEngine?.id || "cpu",
    };
    screen('Conversión de archivos');
    const showing = current();
    const message = status('En cola · ' + destination);
    const result = await startTask(id => api.convertFiles(id, request), { background: true });
    if (!showing()) return;
    if (!result?.report) {
      message.remove();
      if(request.engine!=='cpu') ctx.action('Revisar con CPU',()=>show(ctx,request.sources,folder,request));
      return;
    }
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
    if (request.engine !== 'cpu' && report.errors.length && !report.cancelled)
      ctx.action('Revisar los fallidos con CPU',()=>show(ctx,report.errors.map(e=>e.path),folder,request));
  });
  body.append(convert);
  function paint(setType) {
    count.textContent = paths.length ? paths.length + ' archivos seleccionados' : 'Ningún archivo seleccionado';
    list.replaceChildren(...paths.slice(0,100).map(path => el('li',path)));
    if (setType) {
      const chosen = paths.length && paths.every(path => image.test(path)) ? 'images' :
        paths.some(path => video.test(path)) ? 'video' : paths.length && paths.every(path=>documentFile.test(path)) ? 'documents' : 'audio';
      const option = [...type.options].find(option => option.value === chosen && !option.disabled)
        || [...type.options].find(option => !option.disabled);
      type.value = option?.value || '';
      configureType();
    }
    progress.textContent = paths.length > 100 ? 'Selecciona hasta 100 archivos por lote.' : '';
    paintEngine();
  }
  paint(true);
  if(retry) {mode.value='cpu'; conflict.value=retry.conflict; applyProfile(retry);}
}
