const {el,button}=FileTools;

function checked(result){if(!result?.ok)throw Error(result?.error||'No se pudo completar la operación.');return result;}
function section(ctx,name){const details=el('details');details.append(el('summary',name));ctx.body.append(details);return details;}
function field(body,label,value='',type='text'){
  const row=el('label',label+' '),input=el('input');input.type=type;
  if(type==='checkbox')input.checked=!!value;else input.value=value;
  row.append(input);body.append(row);return input;
}
function choices(body,label,options,selected){
  const row=el('label',label+' '),select=el('select');
  for(const [key,name] of options){const o=el('option',name);o.value=key;select.append(o);}
  select.value=selected;row.append(select);body.append(row);return select;
}
const tags=value=>value.split(',').map(s=>s.trim()).filter(Boolean);
async function desktop(root,mode,args){return checked(await api.desktopTool(mode,root,args));}
function edit(ctx,root,initial={},id){
  ctx.screen(id?'Editar conexión':'Crear conexión de sistema');
  const form=el('div',undefined,'file-tools-fields');ctx.body.append(form);
  const defaults={sftp:22,davs:443,nfs:2049};
  const protocol=choices(form,'Protocolo',[['sftp','SFTP'],['davs','WebDAV con TLS'],['nfs','NFS']],initial.protocol||'sftp');
  const name=field(form,'Nombre',initial.name),host=field(form,'Servidor',initial.host);
  const port=field(form,'Puerto',initial.port||defaults[protocol.value],'number'),user=field(form,'Usuario',initial.user);
  const remote=field(form,'Ruta remota',initial.remotePath||'/');
  const labels=field(form,'Etiquetas separadas por comas',(initial.tags||[]).join(', ')),fav=field(form,'Favorito',initial.favorite,'checkbox');
  const limit=field(form,'Límite de transferencia en KiB/s (0 para ilimitado)',initial.limitKib||0,'number');
  const retry=field(form,'Reintentar hasta tres veces si el servidor no responde',initial.reconnect,'checkbox');
  port.min=1;port.max=65535;limit.min=0;limit.max=1048576;name.required=host.required=remote.required=true;
  const update=()=>{user.disabled=protocol.value==='nfs'||!!id;};
  protocol.onchange=()=>{port.value=defaults[protocol.value];update();};update();
  if(id){for(const n of [protocol,host,port,user,remote])n.disabled=true;}
  ctx.action('Guardar perfil',async()=>{
    if(![name,host,port,remote,limit].every(n=>n.reportValidity()))return;
    await desktop(root,'connectionSave',{name:name.value,protocol:protocol.value,host:host.value,port:port.valueAsNumber,
      user:protocol.value==='nfs'?'':user.value,remotePath:remote.value,tags:tags(labels.value),favorite:fav.checked,
      reconnect:retry.checked,limitKib:limit.valueAsNumber,tailnet:initial.tailnet||null});
    await show(ctx,root);
  });
  ctx.action('Volver a Conexiones',()=>show(ctx,root));
}
async function details(ctx,root,server,peer){
  ctx.screen(server.name);
  const labels=field(ctx.body,'Etiquetas separadas por comas',(server.tags||[]).join(', '));
  const fav=field(ctx.body,'Favorito',server.favorite,'checkbox');
  ctx.status(server.type.toUpperCase()+' · '+server.host+' · '+server.port);
  if(peer)ctx.status('Asociar con '+peer.name+' en Tailscale');
  const linked=peer?.id||server.tailnet;
  const bind=linked?field(ctx.body,'Asociar con el dispositivo de Tailscale',true,'checkbox'):null;
  ctx.action('Guardar preferencias',async()=>{
    checked(await api.netServerDetails(server.id,{tags:tags(labels.value),favorite:fav.checked,tailnet:bind?.checked?linked:null}));await show(ctx,root);
  });
  ctx.action('Abrir acceso guardado',()=>showServerDialog(server));
  ctx.action('Volver a Conexiones',()=>show(ctx,root));
}
async function tailnet(ctx,root,servers,systems){
  ctx.screen('Dispositivos de Tailscale');const active=ctx.current();
  ctx.action('Volver a Conexiones',()=>show(ctx,root));
  const r=await ctx.startTask(id=>api.analyzeFiles(id,'tailnet',root,{action:'list'}));
  if(!r||!active())return;
  ctx.status('Estado local de Tailscale · '+r.state);
  if(!r.peers.length)ctx.status('Tailscale no informó de dispositivos accesibles.');
  for(const peer of r.peers){
    const box=section(ctx,peer.name);
    box.append(el('p',peer.ips.join(' · ')),el('p',peer.online===true?'En línea según Tailscale':peer.online===false?'Sin conexión según Tailscale':'Disponibilidad desconocida'));
    if(peer.lastSeen)box.append(el('p','Último estado conocido · '+new Date(peer.lastSeen).toLocaleString('es')));
    const ip=peer.ips[0];
    box.append(button('Comprobar conectividad con el equipo',async()=>{
      const p=await ctx.startTask(id=>api.analyzeFiles(id,'tailnet',root,{action:'ping',id:peer.id,ip}));
      if(p?.reachable&&active())box.append(el('p','El equipo respondió a Tailscale.'));
    }));
    for(const type of ['smb','sshfs'])box.append(button('Configurar '+type.toUpperCase(),()=>showServerDialog(null,null,null,{type,name:peer.name,host:ip,tailnet:peer.id})));
    box.append(button('Crear perfil SFTP',()=>edit(ctx,root,{name:peer.name,host:ip,tailnet:peer.id,protocol:'sftp'})));
    if(servers.length){
      const select=choices(box,'Acceso existente',servers.map(s=>[s.id,s.name]),servers[0].id);
      box.append(button('Asociar dispositivo',()=>details(ctx,root,servers.find(s=>s.id===select.value),peer)));
    }
    if(systems.length){
      const select=choices(box,'Perfil de sistema existente',systems.map(s=>[s.id,s.profile.name]),systems[0].id);
      box.append(button('Asociar con el perfil',()=>{const target=systems.find(s=>s.id===select.value);edit(ctx,root,{...target.profile,tailnet:peer.id},target.id);}));
    }
  }
}
export async function show(ctx,root){
  ctx.screen('Administrador de conexiones');const active=ctx.current();
  const [servers,system,mounts,queue]=await Promise.all([api.netServers(),desktop(root,'connectionList'),api.netStatus(),api.transferList()]);
  if(!active())return;checked(servers);checked(queue);
  const entries=servers.servers.slice().sort((a,b)=>Number(b.favorite)-Number(a.favorite)||a.name.localeCompare(b.name));
  ctx.action('Añadir equipo SMB o SSHFS',()=>showServerDialog());
  ctx.action('Crear perfil SFTP, NFS o WebDAV',()=>edit(ctx,root));
  ctx.action('Consultar dispositivos de Tailscale',()=>tailnet(ctx,root,entries,system.profiles));
  ctx.action('Google Drive, Nextcloud y rclone',async()=>{
    if(!CloudSync.enabled){await CloudSync.openSettings();return;}
    await ctx.openFolder(NetworkView.root);await NetworkView.section(focusedPane(),'Nube');
  });
  for(const s of entries){
    const line=section(ctx,(s.favorite?'★ ':'')+s.name+' · '+s.type.toUpperCase());
    line.append(el('p',[s.host,s.port,(s.tags||[]).join(', ')].filter(Boolean).join(' · ')),
      el('p',s.wallet?'Autenticación mediante llavero':s.identity?'Llave SSH seleccionada':'Autenticación de la sesión'),
      button('Abrir equipo',()=>showServerDialog(s)),button('Preferencias del acceso',()=>details(ctx,root,s)));
  }
  for(const {id,profile:p,mountPath} of system.profiles){
    const line=section(ctx,(p.favorite?'★ ':'')+p.name+' · '+(p.protocol==='davs'?'WebDAV con TLS':p.protocol.toUpperCase()));
    line.append(el('p',p.host+':'+p.port+' · '+p.remotePath),el('p',p.tags.join(', ')));
    const connected=mounts.ok&&mountPath&&mounts.mounts.some(m=>m.type===p.protocol&&String(m.host||'').toLowerCase()===p.host.toLowerCase()&&Number(m.port)===p.port&&(!p.user||m.user===p.user)&&(m.path===mountPath||mountPath.startsWith(m.path+'/')));
    line.append(el('p',connected?'Montada · '+mountPath:mounts.ok?'Sin montaje activo':'Estado de montaje pendiente'));
    line.append(button('Conectar y abrir',async()=>{const r=await ctx.startTask(n=>api.analyzeFiles(n,'connectionMount',root,{id}));if(active()&&r?.path)await ctx.openFolder(r.path);}),
      button('Editar perfil',()=>edit(ctx,root,p,id)),button('Quitar perfil',async()=>{
        if(!await uiConfirm('¿Quitar el perfil '+p.name+'?',{title:'Quitar perfil'}))return;
        await desktop(root,'connectionRemove',{id});await show(ctx,root);
      }));
  }
  const live=section(ctx,'Montajes activos');
  if(!mounts.ok)live.append(el('p',mounts.error||'No se pudo leer el estado de los montajes.'));
  else if(!mounts.mounts.length)live.append(el('p','Sin montajes de red activos.'));
  else for(const mount of mounts.mounts)live.append(button(mount.type+' · '+mount.path,()=>ctx.openFolder(mount.path)));
  const jobs=section(ctx,'Transferencias y errores');
  for(const job of queue.jobs.filter(j=>j.networkMount||[j.destination,...j.sources].some(p=>p&&mounts.mounts?.some(m=>p===m.path||p.startsWith(m.path+'/')))))
    jobs.append(el('p',job.destination+' · '+(job.error||job.phase)));
  jobs.append(button('Abrir centro de tareas',()=>Transfers.show()));
  ctx.action('Actualizar conexiones',()=>show(ctx,root));
}
