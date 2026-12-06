// Network roots have their own navigation entries. Only real mounted paths are
// passed to the filesystem, transfers, external apps and directory watchers.
const NetworkView=(()=>{
  const root='tanatl:red';
  const policies={manual:'Manual',open:'Al abrir el equipo',login:'Al iniciar mi sesión'};
  const listings=new Map();
  let servers=[],keys=[],reloadVersion=0;
  const route=id=>root+'/'+id;
  const isPage=path=>typeof path==='string'&&(path===root||path.startsWith(root+'/'));
  const serverAt=path=>servers.find(s=>route(s.id)===path);
  const label=path=>path===root?'Red':serverAt(path)?.name||'Equipo de red';
  function node(tag,cls,text){
    const e=document.createElement(tag);if(cls)e.className=cls;if(text!==undefined)e.textContent=text;return e;
  }
  function icon(name,folder){
    const e=node('span','nr-icon');
    e.innerHTML=name==='folder'?DvgIcons.folder(folder):DvgIcons.asset(name);
    return e;
  }
  function button(text,action,cls='nr-secondary'){
    const b=node('button',cls,text);b.type='button';b.addEventListener('click',()=>Promise.resolve().then(action).catch(showAppError));return b;
  }
  function checked(r){if(!r?.ok)throw Error(r?.error||'La operación de red no se pudo completar.');return r;}
  function redraw(){for(const pane of panes){if(isPage(tabOfPane(pane)?.path))paint(pane);}if(ct())renderSB();}
  async function reload(){
    const gen=++reloadVersion,r=checked(await api.netServers());if(gen!==reloadVersion)return;servers=r.servers;
    for(const id of listings.keys())if(!servers.some(s=>s.id===id))listings.delete(id);
    redraw();
  }
  function mountOrigin(t){
    const entry=Object.entries(t?.networkMounts||{}).filter(([p])=>t.path===p||t.path.startsWith(p+'/')).sort((a,b)=>b[0].length-a[0].length)[0];
    return entry?[entry[0],entry[1].id,entry[1].name]:null;
  }

  function folderAt(path,tab=ct()){
    if(!path?.startsWith('/'))return null;
    // A folder opened in a new tab can share a mount with the original tab.
    const origins=Object.assign({},...tabs.map(t=>t.networkMounts),tab?.networkMounts);
    for(const server of servers){
      const shares=server.type==='sshfs'?['/']:new Set([...server.recent,...(server.pins||[]).map(p=>p.share)]);
      for(const share of shares){
        const state=NetworkManagement.statusFor({...server,share});
        if(state.state==='connected'&&!origins[state.path])origins[state.path]={id:server.id,name:share};
      }
    }
    const origin=mountOrigin({networkMounts:origins,path});
    if(!origin)return null;
    const [base,id,name]=origin,server=servers.find(s=>s.id===id);
    if(!server)return null;
    const pin={share:server.type==='sshfs'?'/':name,parts:path.slice(base.length).split('/').filter(Boolean)};
    return {server,pin};
  }
  const samePin=(a,b)=>a.share===b.share&&a.parts.length===b.parts.length&&a.parts.every((p,i)=>p===b.parts[i]);
  const pinned=(server,pin)=>(server.pins||[]).some(p=>samePin(p,pin));
  async function setPin(server,pin,enabled){
    checked(await api.netPinSet(server.id,pin,enabled));await reload();
  }
  async function pinPath(path,enabled=true){
    const folder=folderAt(path);
    if(!folder)return false;
    await setPin(folder.server,folder.pin,enabled);return true;
  }
  function pinAction(path){
    const folder=folderAt(path);
    if(!folder)return null;
    const enable=!pinned(folder.server,folder.pin);
    return {enable,label:enable?'Anclar a Favoritos':'Desanclar de Favoritos'};
  }
  async function withFolder(server,pin,action,allowPrompt=true){
    const result=await api.netFolderOpen(server.id,pin);
    if(!result?.ok&&allowPrompt&&['auth','denied','wallet','hostkey'].includes(result?.code)){
      if(document.querySelector('.network-modal'))throw Error('Termina la conexión pendiente antes de iniciar otra.');
      await showServerDialog(server,()=>withFolder(server,pin,action,false));return;
    }
    return action(checked(result));
  }
  function appendPins(box){
    for(const server of servers)for(const pin of server.pins||[]){
      const name=pin.parts.at(-1)||(pin.share==='/'?server.name:pin.share);
      const context=[server.name,...(pin.share==='/'?[]:[pin.share]),...pin.parts].join(' › ');
      const row=node('div','nr-pin'),open=button('',()=>{
        const pane=focusedPane(),tab=tabOfPane(pane),path=tab.path;
        return withFolder(server,pin,r=>{
          if(tabOfPane(pane)===tab&&tab.path===path)return mounted(pane,server.id,r.mountPath,pin.share==='/'?null:pin.share,r.path);
        });
      },'si nr-shortcut');
      enableDrop(open,paths=>copyToCard({...server,share:pin.share},paths,pin.parts));
      open.title=context;const text=node('span','nr-pin-caption');
      text.append(node('strong','',name),node('small','',context));open.append(icon('folder-favorite'),text);
      const remove=button('×',()=>setPin(server,pin,false),'nr-unpin');
      remove.title='Desanclar '+name;remove.setAttribute('aria-label',remove.title);
      row.append(open,remove);box.append(row);
    }
  }
  function dropTarget(element){return element?.closest('[data-network-drop]');}
  function enableDrop(element,copy){
    element.dataset.networkDrop='';
    let pending=0;
    element.copyDropped=async paths=>{
      pending++;element.setAttribute('aria-busy','true');element.querySelector('.nr-state')?.refreshState();
      try{return await copy(paths);}
      finally{if(!--pending){element.removeAttribute('aria-busy');element.querySelector('.nr-state')?.refreshState();}}
    };
  }
  async function copyToCard(loc,paths,parts=[]){
    const sources=[...new Set(paths.filter(p=>typeof p==='string'&&p.startsWith('/')))];
    if(!sources.length)return;
    const transfer=r=>Transfers.start(sources,r.path||r.mountPath,'copy',r.mountPath);
    const server=servers.find(s=>s.id===loc.id);
    if(server)return withFolder(server,{share:loc.share,parts},transfer);
    // Older bookmarks can point to an SSH home or a system-managed mount.
    await NetworkManagement.refresh();
    const state=NetworkManagement.statusFor(loc);
    if(state.state==='connected')return transfer({mountPath:state.path});
    if(state.state==='disconnecting')throw Error('La carpeta se está desconectando.');
    if(!loc.host||!['smb','sshfs'].includes(loc.type||'smb'))throw Error('Conecta este recurso en el sistema y vuelve a soltar los archivos.');
    if(loc.type!=='sshfs')return openLegacyFolder(loc,transfer,true);
    const result=await api.netMount(loc);
    if(result?.ok)return transfer(result);
    if(!['auth','denied','hostkey'].includes(result?.code))return checked(result);
    if(document.querySelector('.network-modal'))throw Error('Termina la conexión pendiente antes de iniciar otra.');
    showNetDlg(loc);
    const dialog=document.querySelector('.network-modal'),browse=document.getElementById('netBrowse');
    dialog.querySelector('p').textContent='Conecta la carpeta para copiar los archivos seleccionados a '+loc.share+'.';
    for(const id of ['nType','nHost','nPort','nUser','nDomain','nName','netDiscover'])document.getElementById(id).disabled=true;
    browse.textContent='Conectar y copiar';
    browse.onclick=()=>networkTask(async active=>{
      const credentials={...loc,pass:document.getElementById('nPass').value};
      let mounted;try{mounted=await runNetworkRequest('netMount',credentials,active);}finally{delete credentials.pass;}
      if(!active())return;
      if(!mounted.ok)return showNetFail(mounted);
      clsMod();await transfer(mounted).catch(showAppError);
    });
    document.getElementById('nPass').focus();
  }
  function savedEndpoint(loc){
    return servers.find(server=>server.type==='smb'&&server.host.toLowerCase()===loc.host.toLowerCase()
      &&server.port===(loc.port||445)&&server.user===(loc.user||'')
      &&(server.domain||'WORKGROUP')===(loc.domain||'WORKGROUP'));
  }
  async function openLegacyFolder(loc,action,copy=false){
    const saved=savedEndpoint(loc);
    const share=loc.share;
    const result=saved
      ?await api.netServerOpen(saved.id,share)
      :(share&&loc.user?{code:'auth'}:await api.netMount(loc));
    if(result?.ok)return action(result);
    if(!['auth','account','pwexpired','denied','hostkey','wallet'].includes(result?.code))
      return checked(result);
    if(document.querySelector('.network-modal'))throw Error('Termina la conexión pendiente antes de iniciar otra.');
    await showServerDialog(saved,action,{...loc,copy});
    showNetFail(result);
    document.getElementById('nPass')?.focus();
  }

  function appendSidebar(box){
    for(const s of servers){const b=button('',()=>enter(focusedPane(),s),'si nr-shortcut');b.classList.toggle('a',ct()?.path===route(s.id));b.append(icon('server'),node('span','',s.name));box.append(b);}
  }
  async function keysReload(){keys=checked(await api.netKeys()).keys;}
  async function section(pane,page){
    if(page==='Nube'&&!CloudSync.enabled)return;
    const tab=tabOfPane(pane);tab.networkSection=page;tab.networkSelected='';saveSessionSoon();
    if(page==='Llaves SSH')await keysReload();
    if(page==='Nube')await CloudSync.load();
    if(tabOfPane(pane)===tab)paint(pane);
  }
  function mounted(pane,id,path,name,destination=path){
    const t=tabOfPane(pane);t.networkMounts={...t.networkMounts,[path]:{id,name:name||'Raíz del servidor'}};
    return navPane(panes.indexOf(pane),destination);
  }
  async function enter(pane,server){
    const tab=tabOfPane(pane),path=route(server.id);
    await navPane(panes.indexOf(pane),path);
    if(server.type==='sshfs'&&server.policy!=='manual'&&tabOfPane(pane)===tab&&tab.path===path){
      await connect(pane,server);
    }
  }
  function rememberResult(s,r){listings.set(s.id,{shares:r.shares||[],path:r.mountPath||'',error:null});}
  async function connect(pane,s,share){
    const t=tabOfPane(pane),path=t.path, ticket=t.networkTicket=(t.networkTicket||0)+1;
    const active=()=>panes.includes(pane)&&tabOfPane(pane)===t&&t.path===path&&t.networkTicket===ticket;
    t.networkBusy=share?'Abriendo '+share+'…':'Conectando con '+s.name+'…';paint(pane);
    try{
      const r=await api.netServerOpen(s.id,share||null);
      if(!active())return;
      if(!r?.ok){
        t.networkNotice=r?.error||'No se pudo conectar.';t.networkRetry=s.id;
        return;
      }
      t.networkNotice='';t.networkRetry=false;
      if(share||s.type==='sshfs'){
        if(s.type==='sshfs')rememberResult(s,r);
        await Promise.all([reload(),NetworkManagement.refresh()]);if(!active())return;
        t.networkBusy='';await mounted(pane,s.id,r.mountPath,share);
        return;
      }
      rememberResult(s,r);
    }catch(error){
      if(active()){t.networkNotice=error.message||String(error);t.networkRetry=s.id;}
    }finally{if(active()){t.networkBusy='';paint(pane);}}
  }
  async function load(pane){
    const t=tabOfPane(pane);t.networkTicket=(t.networkTicket||0)+1;t.networkBusy='';t.networkNotice='';t.networkRetry=false;
    if(t.networkLocation!==t.path){t.networkLocation=t.path;t.networkSelected='';}
    const s=serverAt(t.path);paint(pane);
    if(t.path===root&&t.networkSection==='Nube')await CloudSync.load();
    if(s&&s.type==='smb'&&!listings.has(s.id)&&s.policy!=='manual')await connect(pane,s);
  }
  async function refresh(pane){
    const t=tabOfPane(pane);const path=t.path;
    await Promise.all([reload(),NetworkManagement.refresh()]);if(tabOfPane(pane)!==t||t.path!==path)return;
    const s=serverAt(path);if(s)await connect(pane,s);else if(t.networkSection==='Llaves SSH'){await keysReload();paint(pane);}else if(t.networkSection==='Nube')await CloudSync.load();
  }
  function field(box,k,v){const row=node('div','nr-field');row.append(node('dt','',k),node('dd','',v));box.append(row);}
  function panel(parent,name,kind,symbol){const wrap=node('section','nr-detail');const h=node('header');const group=node('div');group.append(node('h3','',name),node('small','',kind));h.append(icon(symbol,name),group);wrap.append(h);parent.append(wrap);return wrap;}
  function addDisconnect(d,loc){
    const st=NetworkManagement.statusFor(loc);
    if(st.canUnmount)d.append(button('Desconectar carpeta',async()=>{checked(await NetworkManagement.unmount(loc));redraw();}));
  }
  function serverDetails(parent,pane,s){
    const d=panel(parent,s.name,'Equipo guardado','server'),list=node('dl');
    field(list,'Servidor',s.host+' · '+s.port);field(list,'Protocolo',s.type==='smb'?'SMB':'SSHFS');field(list,'Acceso',s.wallet?'Llavero del escritorio':s.identity||s.user||'Invitado');d.append(list);
    const label=node('label','','Montaje');const select=node('select');label.append(select);for(const [v,n] of Object.entries(policies)){const o=node('option','',n);o.value=v;o.selected=v===s.policy;select.append(o);}d.append(label);
    select.onchange=async()=>{try{checked(await api.netServerPolicy(s.id,select.value));await reload();}catch(e){select.value=s.policy;showAppError(e);}};
    const at=tabOfPane(pane).path===route(s.id);
    const action=at&&s.type==='smb'&&listings.has(s.id)?'Actualizar carpetas':at?'Conectar equipo':'Abrir equipo';
    d.append(button(action,()=>at?connect(pane,s):enter(pane,s),'nr-primary'));
    const more=node('details','nr-manage');more.append(node('summary','','Gestionar acceso'),button('Editar acceso',()=>showServerDialog(s)));d.append(more);
    if(s.type==='sshfs')addDisconnect(more,{...s,share:'/'});
    if(s.wallet)more.append(button('Olvidar contraseña',async()=>{if(await uiConfirm('¿Quitar del llavero la contraseña de '+s.name+'?')){checked(await api.netServerForget(s.id));listings.delete(s.id);await reload();}}));
    more.append(button('Quitar equipo',async()=>{if(await uiConfirm('¿Quitar el acceso guardado a '+s.name+'? Los montajes abiertos siguen disponibles.')){checked(await api.netServerRemove(s.id));await reload();if(at)await navPane(panes.indexOf(pane),root);}}));
  }
  function card(grid,t,pane,key,name,caption,symbol,open,loc){

    const b=node('button','nr-card');b.type='button';b.classList.toggle('chosen',t.networkSelected===key);b.setAttribute('aria-pressed',String(t.networkSelected===key));
    b.append(icon(symbol,name),node('strong','',name),node('small','',caption));
    if(loc){
      enableDrop(b,paths=>copyToCard(loc,paths));
      const badge=node('span','nr-state');
      badge.refreshState=()=>{
        if(b.hasAttribute('aria-busy')){badge.textContent='Preparando copia…';badge.dataset.state='busy';return;}
        const st=NetworkManagement.statusFor(loc);
        badge.textContent=st.state==='connected'?'Conectada':st.state==='disconnected'?'Sin montar':st.label;
        badge.dataset.state=st.state;
      };
      badge.refreshState();b.append(badge);
    }
    b.onclick=()=>{t.networkSelected=key;for(const c of grid.querySelectorAll('.nr-card')){c.classList.toggle('chosen',c===b);c.setAttribute('aria-pressed',String(c===b));}paintDetail(pane);};
    b.ondblclick=()=>open().catch(showAppError);b.onkeydown=e=>{if(e.key==='Enter'){e.preventDefault();open().catch(showAppError);}};grid.append(b);
  }
  function choices(pane){
    const t=tabOfPane(pane),s=serverAt(t.path);
    if(s?.type==='sshfs')return [{key:s.id+'/',name:'Raíz del servidor',caption:s.name,symbol:'folder',loc:{...s,share:'/'},open:()=>connect(pane,s)}];
    if(s)return (listings.get(s.id)?.shares||[]).map(n=>({key:n,name:n,caption:'Carpeta compartida',symbol:'folder',loc:{...s,share:n},open:()=>connect(pane,s,n)}));
    if(t.networkSection==='Llaves SSH')return keys.map(k=>({key:k.name,name:k.name,caption:k.kind,symbol:'computer',keyInfo:k,open:async()=>{t.networkSelected=k.name;paint(pane);}}));
    if(t.networkSection==='Equipos')return servers.map(s=>({key:s.id,name:s.name,caption:s.type==='smb'?'Servidor SMB':'Servidor SSHFS',symbol:'server',server:s,open:()=>enter(pane,s)}));
    const recent=servers.flatMap(s=>s.recent.map(n=>({key:s.id+'/'+n,name:n,caption:s.name,symbol:'folder',loc:{...s,share:n},open:()=>connect(pane,s,n)})));
    return recent.concat(netLoc.locations.map((l,i)=>({key:'saved/'+i,name:l.name||l.share||l.host,caption:l.host,symbol:'folder',loc:l,open:()=>mountNet(i)})));
  }
  function paintDetail(pane){
    const t=tabOfPane(pane),box=pane.el.querySelector('.nr-inspector');if(!box)return;box.replaceChildren();
    const s=serverAt(t.path),item=choices(pane).find(i=>i.key===t.networkSelected);
    if(item?.keyInfo){
      const k=item.keyInfo,d=panel(box,k.name,'Llave SSH','computer'),dl=node('dl');field(dl,'Huella pública',k.fingerprint);d.append(dl,button('Copiar clave pública',()=>copyPathText(k.public),'nr-primary'),button('Desbloquear en el agente',async()=>{checked(await api.netKeyUnlock(k.name));await uiAlert('La llave está disponible en el agente SSH.');}));return;
    }
    if(item?.server){serverDetails(box,pane,item.server);return;}
    if(item){
      const d=panel(box,item.name,'Carpeta de red','folder'),dl=node('dl'),owner=s||servers.find(server=>server.id===item.loc?.id);
      field(dl,'Equipo',owner?.name||item.caption);
      if(owner){
        field(dl,'Acceso',owner.wallet?'Llavero del escritorio':owner.identity||owner.user||'Invitado');
        field(dl,'Montaje del equipo',policies[owner.policy]);
      }
      d.append(dl,button('Abrir carpeta',item.open,'nr-primary'));
      if(owner&&item.loc){
        const pin={share:item.loc.share,parts:[]},enabled=pinned(owner,pin);
        d.append(button(enabled?'Desanclar de Favoritos':'Anclar a Favoritos',()=>setPin(owner,pin,!enabled)));
      }
      if(item.loc)addDisconnect(d,item.loc);return;
    }
    if(s){serverDetails(box,pane,s);return;}
    if(t.networkSection!=='Llaves SSH'&&servers.length){serverDetails(box,pane,servers[0]);return;}
    const isKeys=t.networkSection==='Llaves SSH',d=panel(box,isKeys?'Acceso con llave':'Conectar un equipo',isKeys?'OpenSSH':'SMB y SSHFS',isKeys?'computer':'network');
    d.append(node('p','nr-message',isKeys?'Puedes elegir una llave de este equipo al conectar por SSHFS.':'Añade el NAS una vez para ver sus carpetas compartidas.'),button(isKeys?'Crear llave SSH':'Añadir equipo',isKeys?()=>newKey(pane):()=>showServerDialog(),'nr-primary'));
  }
  async function newKey(pane){const n=await uiPrompt('Nombre de la nueva llave SSH. OpenSSH te pedirá la frase de paso en una ventana del escritorio.','tanatl_personal',{title:'Crear llave Ed25519'});if(!n)return;checked(await api.netKeyCreate(n));await section(pane,'Llaves SSH');}
  function paint(pane){
    const t=tabOfPane(pane);if(!isPage(t?.path))return;
    const s=serverAt(t.path), home=t.path===root;
    const el=pane.el, wrap=node('div','nr-page');el.replaceChildren(wrap);
    const top=node('header','nr-heading');
    if(home&&t.networkSection==='Nube'&&!CloudSync.enabled)t.networkSection='Carpetas';
    const cloud=home&&t.networkSection==='Nube',ssh=home&&t.networkSection==='Llaves SSH';
    const primary=cloud?button('Vincular carpeta',CloudSync.add,'nr-primary'):ssh?button('Crear llave SSH',()=>newKey(pane),'nr-primary'):button('＋ Añadir equipo',()=>showServerDialog(),'nr-primary');
    top.append(node('h1','',home?'Red':label(t.path)),primary);wrap.append(top);
    if(home){
      const tabs=node('nav','nr-tabs');tabs.setAttribute('aria-label','Secciones de Red');
      for(const name of ['Carpetas','Equipos','Nube','Llaves SSH']){
        if(name==='Nube'&&!CloudSync.enabled)continue;
        const b=button(name,()=>section(pane,name),'nr-tab');
        if((t.networkSection||'Carpetas')===name)b.setAttribute('aria-current','page');
        tabs.append(b);
      }
      wrap.append(tabs);
    }
    if(cloud){CloudSync.render(wrap,pane);return;}
    const cols=node('div','nr-columns'),main=node('section','nr-main'),detail=node('div','nr-inspector');wrap.append(cols);cols.append(main,detail);
    if(!home&&!s){main.append(node('p','nr-message','Este equipo ya no está guardado.'),button('Volver a Red',()=>navPane(panes.indexOf(pane),root)));return;}
    const items=choices(pane);main.append(node('h2','',home?(t.networkSection==='Equipos'?'Equipos guardados':t.networkSection==='Llaves SSH'?'Llaves de este equipo':'Mis carpetas'):'Carpetas del equipo'));
    if(items.length){
      const grid=node('div','nr-grid');for(const i of items)card(grid,t,pane,i.key,i.name,i.caption,i.symbol,i.open,i.loc);main.append(grid);
    }else if(!t.networkBusy){
      const msg=home?(t.networkSection==='Llaves SSH'?'No hay llaves disponibles en este equipo.':t.networkSection==='Equipos'?'Todavía no hay equipos guardados.':'Las carpetas que abras en tus equipos aparecerán aquí.'):(listings.has(s.id)&&s.type==='smb'?'El servidor no anunció carpetas compartidas para esta cuenta.':'Conecta el equipo para abrir su raíz.');
      main.append(node('p','nr-message',msg));
    }
    if(t.networkBusy){const msg=node('p','nr-message',t.networkBusy);msg.setAttribute('role','status');main.append(msg);}
    if(t.networkNotice){const m=node('p','nr-message',t.networkNotice);m.setAttribute('role','alert');main.append(m);const failed=servers.find(server=>server.id===t.networkRetry);if(failed)main.append(button('Revisar acceso',()=>showServerDialog(failed)));}
    if(home&&(!t.networkSection||t.networkSection==='Carpetas')){
      main.append(node('h2','nr-subtitle','Equipos guardados'));
      for(const server of servers){const b=button('',()=>enter(pane,server),'nr-row');b.append(icon('server'),node('strong','',server.name),node('small','',server.type.toUpperCase()),node('span','nr-chevron','›'));main.append(b);}
      if(!servers.length)main.append(button('Añadir mi primer equipo',()=>showServerDialog()));
    }
    paintDetail(pane);
  }
  function refreshBadges(){
    for(const badge of document.querySelectorAll('.nr-card .nr-state'))badge.refreshState();
  }
  return {root,route,isPage,label,appendPins,pinPath,pinAction,dropTarget,refreshBadges,load,paint,section,reload,refresh,appendSidebar,mountOrigin,mounted,rememberResult,openLegacyFolder};
})();

async function showServerDialog(saved=null,onConnected=null,legacy=null,seed=null){
  const pane=focusedPane(),tab=tabOfPane(pane);
  showNetDlg(saved||legacy||seed);
  const context=serverDialog={saved,pane,tab,origin:tab.path,onConnected,legacy,seed};
  document.getElementById('network-title').lastChild.textContent=saved?' Editar acceso al equipo':' Conectar un equipo';
  document.querySelector('.network-modal > p').textContent=legacy
    ?'Conecta la carpeta «'+(legacy.share||legacy.name)+'». Puedes guardar su contraseña en el llavero.'
    :'Abre el servidor como una carpeta. Dentro encontrarás los recursos disponibles para tu cuenta.';
  const browse=document.getElementById('netBrowse');browse.textContent=legacy?.copy?'Conectar y copiar':onConnected?'Conectar y continuar':'Abrir equipo';
  const fields=document.createElement('div');fields.className='nr-options';
  fields.innerHTML='<div id="nr-key-field" hidden><label for="nr-identity">Llave SSH</label><select id="nr-identity"><option value="">Agente o llaves predeterminadas</option></select></div><label><input id="nr-wallet" type="checkbox"> Recordar contraseña en el llavero de este equipo</label><label for="nr-policy">Montaje</label><select id="nr-policy"><option value="open">Al abrir el equipo</option><option value="manual">Manual</option><option value="login">Al iniciar mi sesión</option></select>';
  document.getElementById('netPasswordHint').after(fields);
  document.getElementById('nr-wallet').checked=saved?.wallet===true;
  document.getElementById('nr-policy').value=saved?.policy||'open';
  if(saved||legacy){
    for(const id of ['nHost','nPort',...(saved?['nUser','nDomain']:[])])document.getElementById(id).readOnly=true;
    document.getElementById('nType').disabled=true;document.getElementById('netDiscover').hidden=true;
  }
  updateNetworkProtocol();
  if(saved||legacy)document.getElementById('netDiscover').hidden=true;
  try{
    const r=await api.netKeys();if(serverDialog!==context||!r.ok)return;
    const select=document.getElementById('nr-identity');
    for(const k of r.keys)select.add(new Option(k.name,k.name));select.value=saved?.identity||'';
  }catch(e){if(serverDialog===context)netMsg('No se pudieron cargar las llaves SSH.');}
}
function connectServerDialog(){
  const context=serverDialog;
  return networkTask(async active=>{
    if(!context||context!==serverDialog)return;
    const loc=curNetLoc(),ssh=loc.type==='sshfs',saved=context.saved;
    loc.wallet=document.getElementById('nr-wallet').checked;
    loc.policy=document.getElementById('nr-policy').value;
    loc.identity=ssh?document.getElementById('nr-identity').value:'';
    if(!loc.host||ssh&&!loc.user)return netMsg('Indica servidor y usuario para la conexión.');
    if(ssh&&loc.identity&&loc.wallet)return netMsg('Desmarca Recordar contraseña en el llavero para usar esta llave SSH.');
    if(ssh&&loc.identity&&loc.pass)return netMsg('Deja la contraseña vacía para usar la llave SSH elegida.');
    if(loc.wallet&&!loc.pass&&!saved?.wallet)return netMsg('Escribe la contraseña que quieres guardar en el llavero.');
    if(loc.policy==='login'&&!ssh&&loc.user&&!loc.wallet)return netMsg('Para conectar esta cuenta al iniciar sesión, marca Recordar contraseña en el llavero.');
    const share=ssh?'/':context.legacy?.share;
    if(share)loc.share=share;
    const revision=networkShareRevision,valid=()=>active()&&serverDialog===context&&revision===networkShareRevision;
    netMsg(context.legacy?'Conectando la carpeta…':'Abriendo la raíz del equipo…');
    try{
      const reuse=saved&&!loc.pass&&networkIdentity(saved)===networkIdentity(loc)&&saved.identity===loc.identity;
      const result=reuse?await api.netServerOpen(saved.id,ssh?null:share):await runNetworkRequest(share?'netMount':'netEnumShares',loc,valid);
      if(!valid())return;
      if(!result?.ok)return showNetFail(result);
      if(loc.wallet&&loc.pass)netMsg('Guardando la contraseña en el llavero del escritorio…');
      if(context.seed?.tailnet)loc.tailnet=context.seed.tailnet;
      const r=await api.netServerSave(loc);if(!valid())return;if(!r?.ok)return showNetFail(r);
      if(!context.legacy)NetworkView.rememberResult(r.server,result);
      await NetworkView.reload();if(!valid())return;clsMod();
      if(context.onConnected){await context.onConnected(result).catch(showAppError);return;}
      const {pane,tab,origin}=context;
      if(!panes.includes(pane)||tabOfPane(pane)!==tab||tab.path!==origin)return;
      if(ssh)await NetworkView.mounted(pane,r.server.id,result.mountPath);
      else await navPane(panes.indexOf(pane),NetworkView.route(r.server.id));
    }finally{delete loc.pass;}
  });
}
