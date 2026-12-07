const {el,button} = FileTools;

const actions = {
  inspect:'Detectar coincidencias', copy:'Copiar', move:'Mover', rename:'Renombrar con un prefijo',
  tag:'Añadir una etiqueta', createFolder:'Crear una carpeta por nombre', compress:'Comprimir cada entrada en ZIP',
  trash:'Enviar a la papelera', custom:'Acción personalizada registrada',
  byAlbum:'Mover por artista y álbum', webImage:'Convertir a WebP', copyRemote:'Copiar a un montaje remoto',
  byExtension:'Mover a subcarpetas por extensión', byMonth:'Mover por año y mes de modificación',
};
const movingActions = new Set(['move','byExtension','byMonth','byAlbum']);
const editVerbs = {rename:'Renombrar',tag:'Etiquetar',createFolder:'Crear carpetas para'};
const operators = {
  extension:'Extensiones separadas por comas', name:'Nombre contiene', pattern:'Expresión regular',
  mime:'Tipo MIME', minBytes:'Tamaño mínimo (bytes)', maxBytes:'Tamaño máximo (bytes)',
  olderDays:'Antigüedad mínima (días)', modifiedSince:'Modificado desde (fecha)', tag:'Etiqueta',
  inFolder:'Ruta de carpeta', duplicate:'Con duplicado exacto en el origen', minWidth:'Ancho mínimo de imagen (px)',
  minHeight:'Alto mínimo de imagen (px)', artist:'Artista', album:'Álbum',
};
const templates = [
  ['Organizar Descargas','byExtension',[]],
  ['Clasificar documentos PDF','move',[['extension','pdf']]],
  ['Organizar fotografías por año y mes','byMonth',[['extension','jpg,jpeg,png,webp,heic,tif,tiff']]],
  ['Organizar música por artista y álbum','byAlbum',[['extension','mp3,flac,m4a,ogg,opus,wav']]],
  ['Preparar imágenes para publicación web','webImage',[['extension','jpg,jpeg,png,tif,tiff,heic']]],
  ['Copiar documentos a un NAS','copyRemote',[['extension','pdf,docx,odt,xlsx,ods,pptx,odp']]],
  ['Archivar por antigüedad','move',[['olderDays',365]]],
  ['Detectar archivos grandes','inspect',[['minBytes',104857600]]],
  ['Clasificar archivos comprimidos','byExtension',[['extension','zip,7z,rar,tar,gz,bz2,xz,zst']]],
  ['Organizar capturas de pantalla','move',[['pattern','(?i)captura|screenshot']]],
];

function select(entries) {
  const node=el('select');
  for(const [value,label] of entries) {
    const option=el('option',label);
    option.value=value;
    node.append(option);
  }
  return node;
}

function defaults() {
  return {version:1,name:'',description:'',sources:[],destination:null,kind:'file',any:false,
    conditions:[],excluded:[],action:'inspect',limit:100,priority:5};
}

export async function show(ctx) {
  ctx.screen('Reglas de archivos');
  const active=ctx.current();
  const result=await api.automationList();
  if(!active()) return;
  if(!result.ok) throw Error(result.error);
  ctx.action('Crear regla',()=>edit(ctx,defaults()));
  const states={completed:'Completada',cancelled:'Cancelada',saved:'Pendiente',failed:'Fallida',review:'Requiere intervención'};
  if(result.runs?.length) {
    const history=el('details'); history.append(el('summary','Historial de ejecuciones'));
    for(const r of result.runs){
      const item=el('details');
      item.append(el('summary',new Date(r.time).toLocaleString('es')+' · '+r.name+' · '+(states[r.state]||r.state)+' · '+r.processed+' procesados · '+r.skipped+' omitidos'));
      if(r.error)item.append(el('p',r.error));
      for(const e of r.entries||[])item.append(el('p',({moved:'Movido',copied:'Copiado',skipped:'Omitido',renamed:'Renombrado',tagged:'Etiquetado',created:'Carpeta creada'}[e.action]||e.action)+' · '+e.source+' → '+e.target));
      history.append(item);
    }
    ctx.body.append(history);
  }
  if(result.rules.length) {
    ctx.body.append(el('h3','Reglas guardadas'));
    for(const entry of result.rules)
      ctx.action(entry.rule.name+(entry.enabled?' · Activa':' · Desactivada'),()=>edit(ctx,entry.rule,entry));
  }
  const details=el('details');
  details.append(el('summary','Plantillas desactivadas'));
  for(const [name,action,conditions] of templates)
    details.append(button(name,()=>edit(ctx,{...defaults(),name,action,
      conditions:conditions.map(([type,value])=>({type,value}))})));
  ctx.body.append(details);
}

function edit(ctx, draft, entry) {
  ctx.screen(entry?'Editar regla':'Crear regla');
  const active=ctx.current();
  if(entry?.enabled)ctx.action('Desactivar ejecución automática',async()=>{
    const r=await api.automationMode({mode:'manual'},entry.id,entry.revision);
    if(!r.ok)throw Error(r.error);
    if(active())await show(ctx);
  });
  if(entry?.history?.length) {
    const history=el('details'); history.append(el('summary','Simulaciones guardadas'));
    for(const run of entry.history) history.append(el('p',new Date(run.time).toLocaleString('es')+' · '+run.operations+' operaciones · '+run.conflicts+' conflictos'));
    ctx.body.append(history);
  }
  const fields=el('div',undefined,'file-tools-fields');
  const field=(label,node)=>{
    const row=el('label',label);
    row.append(node); fields.append(row);
    return node;
  };
  const input=(label,value,type='text')=>{
    const node=el('input');
    node.type=type; node.value=value;
    return field(label,node);
  };
  ctx.body.append(fields);
  const name=input('Nombre',draft.name), description=input('Descripción',draft.description);
  name.maxLength=128; name.required=true; description.maxLength=512;
  const sources=[...draft.sources], excluded=[...draft.excluded];
  let destination=draft.destination;
  function folders(label,paths,max) {
    const container=el('div'), list=el('ul');
    const paint=()=>list.replaceChildren(...paths.map((path,i)=>{
      const row=el('li',path+' ');
      row.append(button('Quitar',()=>{paths.splice(i,1);paint();}));
      return row;
    }));
    container.append(el('strong',label),list,button('Añadir carpeta a '+label.toLowerCase(),async()=>{
      const path=await api.pickFolder();
      if(path && active() && !paths.includes(path) && paths.length<max){paths.push(path);paint();}
    }));
    paint(); fields.append(container);
  }
  folders('Orígenes',sources,8);
  const kind=field('Evaluar',select([['file','Archivos'],['folder','Carpetas']]));
  kind.value=draft.kind;
  const join=field('Coincidencia',select([['all','Todas las condiciones (AND)'],['any','Cualquier condición (OR)']]));
  join.value=draft.any?'any':'all';
  const clauses=[], clauseBox=el('div');
  function clause(initial={type:'extension',value:''}) {
    if(clauses.length>=12) return;
    const row=el('div',undefined,'tools-controls');
    const op=select(Object.entries(operators)),value=el('input');
    op.value=initial.type; op.setAttribute('aria-label','Condición');
    const configure=()=>{
      value.setAttribute('aria-label',operators[op.value]); value.required=true;
      value.type=['minBytes','maxBytes','olderDays','minWidth','minHeight'].includes(op.value)?'number':op.value==='modifiedSince'?'date':'text';
      value.hidden=op.value==='duplicate'; value.required=!value.hidden; value.min='0'; value.step='1';
    };
    configure();
    if(op.value==='modifiedSince') {
      const day=new Date(Number(initial.value)*1000);
      value.value=Number.isNaN(day.getTime())?'':day.toLocaleDateString('sv-SE');
    } else value.value=initial.value;
    op.onchange=()=>{value.value='';configure();};
    const item={op,value};
    clauses.push(item);
    row.append(op,value,button('Quitar condición',()=>{clauses.splice(clauses.indexOf(item),1);row.remove();}));
    clauseBox.append(row);
  }
  draft.conditions.forEach(c=>clause(c));
  fields.append(clauseBox,button('Añadir condición',()=>clause()));
  const action=field('Acción prevista',select(Object.entries(actions)));
  action.value=draft.action;
  const arg=input('Prefijo del nombre',draft.argument || '');
  const tag=input('Etiqueta que se añadiría',draft.action==='tag'?draft.argument:'');
  const custom=field('Acción registrada',select([['','Elige una acción']]));
  const trash=field('Autorizo incluir la papelera en esta simulación',el('input'));
  trash.type='checkbox';trash.checked=!!draft.allowTrash;
  let customLoaded=false;
  const hasDestination=()=>!['inspect','tag','trash','custom','rename'].includes(action.value);
  const dest=el('p'),pick=button('Elegir destino…',async()=>{
    const path=await api.pickFolder();
    if(path && active()){destination=path;paintDest();}
  });
  function paintDest(){
    pick.hidden=dest.hidden=!hasDestination();
    arg.parentElement.hidden=action.value!=='rename';tag.parentElement.hidden=action.value!=='tag';
    trash.parentElement.hidden=action.value!=='trash';custom.parentElement.hidden=action.value!=='custom';
    if(action.value==='custom' && !customLoaded){
      customLoaded=true;
      api.loadCfg('custom-actions',{}).then(items=>{
        if(!active()) return;
        for(const key of Object.keys(items || {}).sort()) {
          const option=el('option',key);option.value=key;custom.append(option);
        }
        if(draft.action==='custom') custom.value=draft.argument || '';
      }).catch(()=>ctx.status('No se pudo leer el registro de acciones personalizadas.'));
    }
    dest.textContent=destination || 'Elige la carpeta de destino.';
  }
  action.onchange=()=>{trash.checked=false;paintDest();};paintDest();fields.append(pick,dest);
  folders('Exclusiones',excluded,32);
  const limit=input('Máximo de operaciones',draft.limit,'number');
  limit.min='1';limit.max='500';limit.required=true;
  const priority=input('Prioridad de la regla',draft.priority,'number');
  priority.min='0';priority.max='9';priority.required=true;
  ctx.status('La simulación revisa las entradas directas de los orígenes. Los nombres ocupados se omiten.');
  function read() {
    if(![name,limit,priority,...clauses.map(c=>c.value)].every(n=>n.reportValidity())) return null;
    if(!sources.length) throw Error('Elige al menos una carpeta de origen.');
    if(hasDestination()&&!destination) throw Error('Elige una carpeta de destino.');
    const value={rename:arg.value,tag:tag.value.trim(),custom:custom.value}[action.value];
    if(value!==undefined && !value) throw Error('Completa el parámetro de la acción.');
    if(action.value==='trash' && !trash.checked) throw Error('Confirma el uso de la papelera en esta simulación.');
    const conditions=clauses.map(({op,value})=>({type:op.value,value:op.value==='duplicate'?true:value.type==='number'?value.valueAsNumber:
      value.type==='date'?Math.floor(new Date(value.value+'T00:00:00').getTime()/1000):value.value}));
    return {version:1,name:name.value.trim(),description:description.value,sources:[...sources],excluded:[...excluded],
      ...(value===undefined?{}:{argument:value}),...(action.value==='trash'?{allowTrash:true}:{}),
      destination:hasDestination()?destination:null,action:action.value,kind:kind.value,any:join.value==='any',conditions,
      limit:limit.valueAsNumber,priority:priority.valueAsNumber};
  }
  ctx.action('Simular regla',async()=>{
    const spec=read();
    if(!spec) return;
    ctx.screen('Simulación de regla');
    const shown=ctx.current();
    const label=ctx.status('Revisando carpetas…');
    const result=await ctx.startTask(id=>api.analyzeFiles(id,'automationPreview',spec.sources[0],spec));
    if(!shown()) return;
    label.remove();
    ctx.action('Volver a la regla',()=>edit(ctx,spec,entry));
    if(!result) return;
    ctx.status(result.scanned+' entradas revisadas · '+result.operations+' operaciones previstas · '+result.conflicts+' conflictos · '+result.omittedCount+' omitidas.');
    ctx.status('Espacio requerido para los archivos · '+result.bytes.toLocaleString('es')+' bytes'+(result.unknownSpace?' · Hay salidas de tamaño desconocido.':''));
    if(result.truncated) ctx.status('Se alcanzó el límite. La simulación muestra una parte de las entradas.');
    if(result.runToken && entry && spec.action==='copy') {
      const mode=select([['change','Al cambiar una carpeta'],['open','Al abrir una carpeta'],['scheduled','Cada intervalo']]);
      mode.setAttribute('aria-label','Disparador de la regla');ctx.body.append(mode);
      const minutes=el('input');minutes.type='number';minutes.min='1';minutes.max='10080';minutes.value='15';
      const duration=el('label','Intervalo en minutos ');duration.append(minutes);ctx.body.append(duration);
      mode.onchange=()=>{duration.hidden=mode.value!=='scheduled';};mode.onchange();
      ctx.action('Autorizar copia automática',async()=>{
        if(!minutes.reportValidity() || !await uiConfirm('¿Permitir que esta regla copie futuros archivos a '+spec.destination+' mientras Tanatl esté abierto? Los nombres ocupados se omitirán.',{title:'Habilitar regla'}))return;
        const r=await api.automationMode({mode:mode.value,minutes:minutes.valueAsNumber,token:result.runToken,confirmed:true},entry.id,entry.revision);
        if(!r.ok)throw Error(r.error);
        if(shown())await show(ctx);
      });
    }
    if(result.executableCount && result.runToken && entry) {
      const moving=movingActions.has(spec.action), verb=editVerbs[spec.action] || (moving?'Mover':'Copiar');
      const count=result.executableCount;
      const files=count+(spec.kind==='folder'?(count===1?' carpeta':' carpetas'):(count===1?' archivo':' archivos'));
      const simulated=spec.kind==='folder'?(count===1?' simulada':' simuladas'):(count===1?' simulado':' simulados');
      const run=ctx.action(verb+' '+files+simulated,async()=>{
        const destination=spec.destination?' a '+spec.destination:'';
        if(!await uiConfirm('¿'+verb+' '+files+destination+'?'+(moving?' Se retirarán los archivos de origen tras verificar el destino.':'')+(result.folders.length?' Se crearán las subcarpetas necesarias.':''),{title:'Ejecutar regla'})) return;
        const started=await api.automationRun(result.runToken,entry.id,entry.revision,moving || spec.action==='rename');
        if(!started.ok) throw Error(started.error);
        if(shown()){run?.remove();ctx.status('Ejecución en el centro de tareas · '+started.id);}
      });
    } else if(result.runToken && !entry) ctx.status('Guarda la regla y vuelve a simularla para ejecutar la selección.');
    else if(spec.action==='copy' || movingActions.has(spec.action) || editVerbs[spec.action]) ctx.status('Para ejecutar se necesitan entradas locales estables, con identidad verificable y sin conflictos.');
    if(spec.action==='trash') ctx.status('La ubicación final en la papelera la asigna el sistema al ejecutar.');
    if(spec.action==='custom') ctx.status('El programa registrado puede tener efectos propios. La simulación solo enumera las entradas que recibiría.');
    const list=el('ul',undefined,'tools-conversion-results');
    for(const path of result.folders) list.append(el('li','Crear carpeta · '+path));
    for(const row of result.rows) {
      const item=el('li',actions[spec.action]+(spec.argument?' «'+spec.argument+'»':'')+' · '+row.source+(row.target?' → '+row.target:''));
      if(row.conflict) item.append(el('small',' · Omitir · '+row.conflict));
      if(row.writing) item.append(el('small',' · Excluido de la ejecución por escritura activa o comprobación incompleta'));
      if(row.recent) item.append(el('small',' · Modificación reciente, podría seguir en escritura'));
      list.append(item);
    }
    ctx.body.append(list);
    if(result.omitted.length) {
      const more=el('details');more.append(el('summary','Entradas omitidas (hasta 100)'));
      for(const row of result.omitted) more.append(el('p',row.path+' · '+row.reason));
      ctx.body.append(more);
    }
  });
  ctx.action('Guardar regla desactivada',async()=>{
    const spec=read();if(!spec) return;
    const result=await api.automationSave(spec,entry?.id??null,entry?.revision??null);
    if(!result.ok) throw Error(result.error);
    if(active()) await show(ctx);
  });
  if(entry) ctx.action('Quitar regla guardada',async()=>{
    if(!await uiConfirm('¿Quitar «'+entry.rule.name+'» del catálogo de reglas?',{title:'Quitar regla'})) return;
    const result=await api.automationRemove(null,entry.id,entry.revision);
    if(!result.ok) throw Error(result.error);
    if(active()) await show(ctx);
  });
  ctx.action('Ver reglas',()=>show(ctx));
}
