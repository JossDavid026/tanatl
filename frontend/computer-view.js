// «Este equipo»: discos internos y unidades externas con su espacio usado y libre,
// como la vista Equipo de Windows. Las rutas y etiquetas sólo entran al DOM como texto.
const ComputerView=(()=>{
  const root='tanatl:equipo';
  const isPage=path=>path===root;
  const label=()=>'Este equipo';
  let drives=[],error='',loaded=false,version=0,busy=false;
  function node(tag,cls,text){
    const e=document.createElement(tag);if(cls)e.className=cls;if(text!==undefined)e.textContent=text;return e;
  }
  function button(text,action,cls='nr-secondary'){
    const b=node('button',cls,text);b.type='button';
    b.addEventListener('click',event=>{event.stopPropagation();Promise.resolve().then(action).catch(showAppError);});
    return b;
  }
  function checked(r){if(!r?.ok)throw Error(r?.error||'No se pudo completar la operación con la unidad.');return r;}
  // Unidades decimales, como las anuncian los fabricantes y GNOME/KDE.
  function size(bytes){
    const units=['B','KB','MB','GB','TB','PB'];let value=Number(bytes)||0,i=0;
    while(value>=1000&&i<units.length-1){value/=1000;i++;}
    return value.toLocaleString('es-MX',{maximumFractionDigits:value<10&&i?1:0})+' '+units[i];
  }
  const percent=d=>d.total?Math.min(100,Math.round(d.used/d.total*100)):0;
  function redraw(){
    for(const pane of panes)if(isPage(tabOfPane(pane)?.path))paint(pane);
    if(isPage(ct()?.path))updStat();
  }
  async function reload(){
    const current=++version;
    try{const r=checked(await api.computerDrives());if(current!==version)return;drives=r.drives;error='';}
    catch(e){if(current!==version)return;error=e?.message||String(e);}
    loaded=true;redraw();
  }
  async function load(pane){paint(pane);await reload();}
  function refresh(){return reload();}
  async function act(work){
    if(busy)return;busy=true;redraw();
    try{await work();}finally{busy=false;await FileTools.refreshDevices().catch(()=>{});await reload();}
  }
  function mount(drive){
    return act(async()=>{const r=checked(await api.deviceMount(drive.device));if(r.path)await nav(r.path);});
  }
  async function unmount(drive){
    if(!await uiConfirm(`¿Desmontar ${drive.name}? Cierra primero sus archivos abiertos.`,{title:'Desmontar unidad',acceptLabel:'Desmontar'}))return;
    return act(async()=>{checked(await api.deviceUnmount(drive.device));});
  }
  function meter(drive){
    const used=percent(drive),bar=node('div','pc-bar'),fill=node('span');
    bar.setAttribute('role','meter');bar.setAttribute('aria-valuemin','0');bar.setAttribute('aria-valuemax','100');bar.setAttribute('aria-valuenow',String(used));
    bar.setAttribute('aria-label',`${used}% usado`);
    fill.style.width=used+'%';if(used>=90)bar.classList.add('full');
    bar.append(fill);return bar;
  }
  function actions(b){const row=node('div','pc-actions');b.disabled=busy;row.append(b);return row;}
  function card(drive){
    const box=node('div','pc-drive');box.setAttribute('role','listitem');
    if(!drive.mounted){
      box.classList.add('unmounted');
      const head=node('div','pc-open'),icon=node('span','pc-icon');icon.innerHTML=DvgIcons.asset('drive');
      const text=node('span','pc-text');text.append(node('strong','',drive.name),node('small','',[drive.filesystem,drive.total?size(drive.total):'','Sin montar'].filter(Boolean).join(' · ')));
      head.append(icon,text);box.append(head);
      box.append(actions(button('Montar y abrir',()=>mount(drive),'nr-primary')));
      return box;
    }
    const open=button('',()=>nav(drive.path),'pc-open');
    open.title=drive.path;open.setAttribute('aria-label',`Abrir ${drive.name}, ${size(drive.free)} libres de ${size(drive.total)}`);
    const icon=node('span','pc-icon');icon.innerHTML=DvgIcons.asset('drive');
    const text=node('span','pc-text');
    text.append(node('strong','',drive.name),meter(drive),node('span','pc-space',`${size(drive.free)} libres de ${size(drive.total)}`));
    const facts=[drive.filesystem,`${size(drive.used)} usados`,drive.readOnly?'Solo lectura':''].filter(Boolean).join(' · ');
    text.append(node('small','',facts),node('small','pc-path',drive.path));
    open.append(icon,text);box.append(open);
    open.addEventListener('auxclick',event=>{if(event.button===1){event.preventDefault();addTab(drive.path);}});
    open.addEventListener('contextmenu',event=>window.showSbCtx?.(event,drive.path));
    if(drive.canUnmount)box.append(actions(button('Desmontar',()=>unmount(drive))));
    return box;
  }
  function section(main,title,items,empty){
    main.append(node('h2','',title));
    if(!items.length){main.append(node('p','nr-message',empty));return;}
    const list=node('div','pc-grid');list.setAttribute('role','list');list.setAttribute('aria-label',title);
    for(const d of items)list.append(card(d));main.append(list);
  }
  function paint(pane){
    const t=tabOfPane(pane);if(!isPage(t?.path))return;
    const wrap=node('div','nr-page pc-page'),top=node('header','nr-heading');
    top.append(node('h1','','Este equipo'),button('Actualizar',reload));wrap.append(top);
    pane.el.replaceChildren(wrap);
    if(error){const m=node('p','nr-message',error);m.setAttribute('role','alert');wrap.append(m);}
    if(!loaded){const m=node('p','nr-message','Leyendo las unidades…');m.setAttribute('role','status');wrap.append(m);return;}
    section(wrap,'Discos',drives.filter(d=>!d.removable),'No se encontraron discos internos montados.');
    section(wrap,'Unidades externas',drives.filter(d=>d.removable),'Conecta una memoria USB o un disco externo y aparecerá aquí.');
  }
  function status(){
    const mounted=drives.filter(d=>d.mounted);
    if(!mounted.length)return label();
    const free=mounted.reduce((s,d)=>s+(d.free||0),0),total=mounted.reduce((s,d)=>s+(d.total||0),0);
    return `${mounted.length} unidad${mounted.length===1?'':'es'} · ${size(free)} libres de ${size(total)}`;
  }
  function init(){
    // Conectar o quitar una USB refresca la vista abierta sin sondear periódicamente.
    api.onDevicesChanged?.(()=>{if(panes.some(p=>isPage(tabOfPane(p)?.path)))reload().catch(showAppError);});
  }
  return {root,isPage,label,load,refresh,paint,reload,status,size,init};
})();
