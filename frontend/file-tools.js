/* Native paths only enter the DOM as text. All operations have explicit actions. */
(() => {
  'use strict';
  const api=window.api;
  let devices=[],refreshing=false,undoing=false,activeDialog=null;
  function el(tag,text,cls){const n=document.createElement(tag);if(text!==undefined)n.textContent=text;if(cls)n.className=cls;return n;}
  function button(text,action){const b=el('button',text,'mbtn s');b.type='button';b.onclick=async()=>{try{await action();}catch(error){
    const body=b.closest('dialog[open]')?.querySelector('.file-tools-body');
    if(!body){showAppError(error);return;}
    let message=body.querySelector('[role=alert]');
    if(!message){message=el('p',undefined,'file-tools-status');message.setAttribute('role','alert');body.prepend(message);}
    message.textContent=error?.message||String(error);message.scrollIntoView({block:'nearest'});
  }};return b;}
  function checked(r){if(!r?.ok)throw new Error(r?.error||'No se pudo completar la operación');return r;}
  function dialog(title){
    if(activeDialog){activeDialog.focus();return null;}
    const previous=document.activeElement,d=el('dialog',undefined,'file-tools-dialog'),body=el('div',undefined,'file-tools-body'),actions=el('div',undefined,'mbtns');
    d.setAttribute('aria-label',title);d.append(el('h2',title),body,actions);document.body.append(d);activeDialog=d;
    d.addEventListener('keydown',e=>e.stopPropagation());
    d.addEventListener('cancel',e=>{if(d.dataset.busy==='true')e.preventDefault();});
    d.addEventListener('close',()=>{d.remove();activeDialog=null;if(previous?.isConnected)previous.focus();});
    actions.append(button('Cerrar',()=>{if(d.dataset.busy!=='true')d.close();}));d.showModal();return {d,body,actions};
  }
  async function undo(){if(undoing)return;undoing=true;try{checked(await api.undo());await refreshAllPanes();}finally{undoing=false;}}
  async function trash(){
    const view=dialog('Papelera');if(!view)return;
    const {d,body,actions}=view;let items=[],chosen=new Set();
    const status=el('p','Cargando…','file-tools-status'),list=el('div',undefined,'file-tools-list');body.append(status,list);
    const restore=button('Restaurar seleccionados',()=>apply('trashRestore')),empty=button('Vaciar papelera',()=>apply('trashEmpty')),reload=button('Actualizar',refresh);actions.prepend(restore,empty,reload);
    async function refresh(){
      const r=checked(await api.trashList());if(!d.isConnected)return;items=r.items;chosen.clear();list.replaceChildren();
      status.textContent=items.length?`${items.length} elementos · Se restauran a su ubicación original.`:'La papelera está vacía.';restore.disabled=true;empty.disabled=!items.length;
      for(const item of items){const row=el('label',undefined,'file-tools-trash-row'),check=el('input'),text=el('span');check.type='checkbox';check.onchange=()=>{check.checked?chosen.add(item.id):chosen.delete(item.id);restore.disabled=!chosen.size;};text.append(el('strong',item.name),el('small',item.original));if(item.deleted>0)text.append(el('small',new Date(item.deleted*1000).toLocaleString()));row.append(check,text);list.append(row);}
    }
    async function apply(method){
      if(d.dataset.busy==='true')return;const ids=method==='trashEmpty'?items.map(i=>i.id):[...chosen];if(!ids.length)return;
      const question=method==='trashEmpty'?`¿Eliminar definitivamente los ${ids.length} elementos mostrados? Esta acción no se puede deshacer.`:`¿Restaurar ${ids.length} elementos? Los nombres ocupados se conservarán.`;
      if(!await uiConfirm(question,{title:method==='trashEmpty'?'Vaciar papelera':'Restaurar archivos',acceptLabel:method==='trashEmpty'?'Eliminar definitivamente':'Restaurar'}))return;
      d.dataset.busy='true';restore.disabled=empty.disabled=reload.disabled=true;
      try{const r=await api[method]({ids,confirmed:true});await refresh();await refreshAllPanes();checked(r);}finally{d.dataset.busy='false';reload.disabled=false;}
    }
    await refresh();
  }
  async function bulkRename(paths){
    paths=paths||selectedEntries(ct()).map(entry=>entry.path);if(!paths.length)return;const view=dialog('Renombrar varios archivos');if(!view)return;
    const {d,body,actions}=view;let generation=0,reviewed=null;const fields=el('div',undefined,'file-tools-fields');
    function field(label,input){const row=el('label',label);row.append(input);fields.append(row);return input;}
    const mode=field('Operación',el('select'));for(const [value,label] of [['number','Numeración'],['replace','Reemplazar texto']]){const o=el('option',label);o.value=value;mode.append(o);}
    const text=field('Prefijo / texto que buscar',el('input'));text.value='Archivo-';const replacement=field('Reemplazar por',el('input'));
    const start=field('Empezar en',el('input'));start.type='number';start.min='0';start.max='1000000000';start.value='1';const digits=field('Dígitos',el('input'));digits.type='number';digits.min='1';digits.max='9';digits.value='3';
    const status=el('p','','file-tools-status'),table=el('table',undefined,'file-tools-preview');body.append(fields,status,table);
    const apply=button('Aplicar cambios',async()=>{
      if(!reviewed||d.dataset.busy==='true')return;d.dataset.busy='true';apply.disabled=true;fields.querySelectorAll('input,select').forEach(e=>e.disabled=true);
      try{const result=await api.bulkRename({...options(),reviewed});await refreshAllPanes();checked(result);d.close();}finally{d.dataset.busy='false';fields.querySelectorAll('input,select').forEach(e=>e.disabled=false);if(d.isConnected)await preview();}
    });apply.disabled=true;actions.prepend(apply);
    function options(){return {paths,mode:mode.value,text:text.value,replacement:replacement.value,start:Number(start.value),digits:Number(digits.value)};}
    async function preview(){
      const current=++generation;reviewed=null;apply.disabled=true;status.textContent='Calculando vista previa…';replacement.disabled=mode.value!=='replace';start.disabled=digits.disabled=mode.value!=='number';
      const r=await api.bulkRenamePreview(options());if(current!==generation||!d.isConnected)return;table.replaceChildren();if(!r?.ok){status.textContent=r?.error||'No se pudo calcular la vista previa';return;}
      const head=el('tr');head.append(el('th','Nombre actual'),el('th','Nombre nuevo'));table.append(head);
      for(const row of r.rows){const tr=el('tr');tr.append(el('td',row.name),el('td',row.newName+(row.conflict?' — nombre ocupado':'')));if(row.conflict)tr.className='file-tools-conflict';table.append(tr);}
      reviewed=r.rows;apply.disabled=!r.valid||!r.rows.some(row=>row.changed);status.textContent=r.valid?'Revisa los nombres antes de aplicar. Se conserva la extensión al numerar.':'Hay nombres ocupados o repetidos. Ajusta las opciones.';
    }
    fields.addEventListener('input',()=>preview().catch(showAppError));await preview();
  }
  async function archive(action,paths){checked(await api.archive(action,paths));}
  function context(menu,path,isDir){
    const selection=selectedEntries(ct()),paths=selection.some(e=>e.path===path)?selection.map(e=>e.path):[path];menu.append(el('div',undefined,'csp'));
    function item(label,fn,before=null){const b=button(label,()=>{hideCtx();return fn();});b.className='ci';menu.insertBefore(b,before);return b;}
    item('Comprimir… (ZIP, 7z)',()=>archive('create',paths));if(/\.(zip|7z|rar|tar|gz|bz2|xz|zst|tgz)$/i.test(path))item('Extraer… (ZIP, 7z, RAR)',()=>archive('extract',[path]));if(paths.length>1)item('Renombrar selección…',()=>bulkRename(paths));item('Deshacer · Ctrl+Z',undo);
    const tools=item('Herramientas del archivo…',()=>PowerTools.open(path));
    if(!isDir){
      const selectedFiles=selection.some(entry=>entry.path===path)
        ? selection.filter(entry=>!entry.isDirectory).map(entry=>entry.path) : [path];
      api.toolCatalog().then(result=>{
        if(!tools.isConnected||!result?.ok)return;
        if(result.tools.some(tool=>tool.id==='convert'&&tool.enabled)&&selectedFiles.some(file=>/\.(png|jpe?g|webp|avif|heic|heif|tiff?|gif|bmp|ico|mp4|mov|m4v|mkv|webm|3gp|avi|wmv|flv|mpe?g|ts|m2ts|mp3|flac|wav|ogg|opus|aac|m4a|mka|wma|oga|docx|odt|xlsx|ods|pptx|odp)$/i.test(file))){
          item('Convertir archivos…',()=>PowerTools.open(path,'convert',selectedFiles),tools);
        }
        if(result.tools.some(tool=>tool.id==='visualCompare'&&tool.enabled)&&selectedFiles.length<=2){
          item('Comparación visual…',()=>PowerTools.open(path,'visualCompare',selectedFiles),tools);
        }
      }).catch(()=>{});
    }
    menu.style.maxHeight='calc(100vh - 24px)';menu.style.overflowY='auto';
  }
  let devicesDirty=false;
  async function refreshDevices(){
    devicesDirty=true;
    if(refreshing)return;
    refreshing=true;
    try{
      do{
        devicesDirty=false;
        const list=checked(await api.deviceList()).devices;
        // Capacidad de las unidades montadas; si no se puede leer, la fila queda sin ella.
        await Promise.all(list.filter(d=>d.mounted&&d.path).map(async d=>{try{const r=await api.folderSpace(d.path);if(r?.ok===1)d.space=r;}catch{}}));
        devices=list;
        renderSB();
      }while(devicesDirty);
    }finally{refreshing=false;}
  }
  function deviceSpace(space){return `${ComputerView.size(space.free)} libres de ${ComputerView.size(space.total)}`;}
  function appendDevices(sidebar){
    const title=el('div','Unidades externas','st');title.append(button('↻',refreshDevices));sidebar.append(title);if(!devices.length){sidebar.append(el('div','Sin unidades externas','file-tools-device-empty'));return;}
    for(const device of devices){const row=el('div',undefined,'file-tools-device');row.append(button(`${device.name}${device.mounted?'':' · Montar'}`,async()=>{const r=device.mounted?device:checked(await api.deviceMount(device.id));await refreshDevices();if(r.path)await nav(r.path);}));if(device.space)row.append(el('small',deviceSpace(device.space),'file-tools-device-space'));if(device.mounted&&device.path)row.oncontextmenu=event=>window.showSbCtx?.(event,device.path);if(device.mounted)row.append(button('Desmontar',async()=>{if(!await uiConfirm(`¿Desmontar ${device.name}? Cierra primero sus archivos abiertos.`,{title:'Desmontar unidad',acceptLabel:'Desmontar'}))return;checked(await api.deviceUnmount(device.id));await refreshDevices();}));sidebar.append(row);}
  }
  async function init(){api.onDevicesChanged?.(()=>refreshDevices().catch(showAppError));addEventListener('focus',()=>refreshDevices().catch(showAppError));await refreshDevices();}
  window.FileTools={dialog,button,el,undo,trash,bulkRename,archive,context,appendDevices,refreshDevices,deviceSpace,init};
})();
