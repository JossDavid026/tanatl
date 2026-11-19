// The renderer sees account names and folder metadata. rclone owns authentication.
const CloudSync=(()=>{
  let pairs=[], accounts=[], accountError='', loaded=false, revision=0, accountRevision=0, closing=false, timer;
  const active=new Set();
  let enabled=false;
  function el(tag,cls,text){
    const n=document.createElement(tag);
    if(cls)n.className=cls;
    if(text!==undefined)n.textContent=text;
    return n;
  }
  function action(label,fn,cls='nr-secondary'){
    const b=el('button',cls,label);b.type='button';
    b.onclick=()=>Promise.resolve().then(fn).catch(showAppError);return b;
  }
  function checked(result){if(!result?.ok)throw Error(result?.error||'No se pudo completar la operación.');return result;}
  const provider=t=>t==='drive'?'Google Drive':'Nextcloud / WebDAV';
  const destination=p=>p.account+' / '+(p.remote||'Raíz');
  function repaint(allNetworkRoots=false){
    for(const pane of panes){
      const t=tabOfPane(pane);
      if(t?.path===NetworkView.root&&(allNetworkRoots||t.networkSection==='Nube'))NetworkView.paint(pane);
    }
  }
  function schedule(){
    clearTimeout(timer);
    if(closing||!enabled)return;
    if(pairs.some(p=>p.running&&!active.has(p.id))){
      timer=setTimeout(()=>refresh().catch(showAppError),3000);return;
    }
    const due=pairs.filter(p=>p.automatic&&p.lastSuccess&&!p.running&&!active.has(p.id));
    if(!due.length)return;
    const next=Math.min(...due.map(p=>p.lastAttempt*1000+900000));
    timer=setTimeout(()=>tick().catch(showAppError),Math.max(1000,next-Date.now()));
  }
  async function refresh(){
    const ticket=++revision;
    const r=checked(await api.cloudPairs());
    if(ticket!==revision)return;
    const changed=enabled!==r.enabled;
    enabled=r.enabled;pairs=r.pairs;
    if(changed&&!enabled){
      accountRevision++;loaded=false;accounts=[];accountError='';
      document.querySelector('.cloud-dialog[open]')?.close();
    }
    schedule();repaint(changed);updateSettings();
  }
  async function load(){
    if(!enabled)return;
    const request=++accountRevision;
    try{const r=checked(await api.cloudAccounts());if(request!==accountRevision)return;accounts=r.accounts;accountError='';}
    catch(e){if(request!==accountRevision)return;accounts=[];accountError=e.message||String(e);}
    loaded=true;await refresh();
  }
  async function tick(){
    for(const p of [...pairs]){
      if(p.automatic&&p.lastSuccess&&!p.running&&!active.has(p.id)&&Date.now()>=p.lastAttempt*1000+900000){
        await sync(p,true);
      }
    }
    await refresh();
  }
  async function sync(p,automatic=false){
    if(!enabled||closing||active.has(p.id))return;
    if(!automatic&&!p.lastSuccess){
      const yes=await uiConfirm('Se combinarán los archivos de '+p.local+' y '+destination(p)+'. Si una versión local debe reemplazarse en esta primera copia, podrás recuperarla en «Copias iniciales». Después, los cambios y las eliminaciones se aplicarán en ambos lados.',{title:'Primera sincronización',acceptLabel:'Sincronizar'});
      if(!yes)return;
    }
    if(!enabled||closing||active.has(p.id))return;
    active.add(p.id);repaint();
    try{checked(await api.cloudRun(p.id,automatic));}
    catch(e){if(!automatic)showAppError(e);}
    finally{active.delete(p.id);await refresh();}
  }
  function setup(afterConnect){
    if(!enabled||document.querySelector('.cloud-dialog[open]'))return;
    const dialog=el('dialog','ui-dialog cloud-dialog'), form=el('form');
    dialog.setAttribute('aria-label','Conectar cuenta');
    const prior=document.activeElement;
    const service=el('label','','Servicio'), select=el('select');
    for(const [value,title] of [['drive','Google Drive'],['nextcloud','Nextcloud']]){
      const option=el('option','',title);option.value=value;select.append(option);
    }
    service.append(select);
    const address=el('label','','Dirección de Nextcloud'), server=el('input');
    server.type='text';server.inputMode='url';server.placeholder='https://nube.ejemplo.com';
    server.autocapitalize='none';server.spellcheck=false;address.append(server);
    const advanced=el('details'), file=el('input'), fileLabel=el('label','','Cliente de escritorio de Google (JSON)');
    file.type='file';file.accept='.json,application/json';fileLabel.append(file);
    advanced.append(el('summary','','Opciones de Google'),fileLabel);
    const notice=el('p','nr-message');notice.setAttribute('role','status');
    const hint=el('p','nr-message','Autoriza el acceso en tu navegador. Tanatl guardará la conexión en el llavero de este equipo.');
    const footer=el('div','ui-dialog-actions'), cancel=action('Cancelar',()=>dialog.close(),'ui-dialog-cancel');
    const connect=el('button','ui-dialog-accept','Abrir navegador');connect.type='submit';
    footer.append(cancel,connect);
    form.append(el('h2','','Conectar cuenta'),service,address,advanced,hint,notice,footer);
    dialog.append(form);
    let pending='',busy=false;
    function update(){
      const nc=select.value==='nextcloud';
      address.hidden=!nc;server.required=nc;advanced.hidden=nc;
      select.disabled=busy;server.disabled=busy;file.disabled=busy;connect.disabled=busy;
      connect.textContent=busy?'Esperando autorización…':'Abrir navegador';
    }
    select.onchange=()=>{notice.textContent='';update();if(!address.hidden)server.focus();};
    const stop=()=>{if(pending){const id=pending;pending='';api.cloudSetupCancel(id).catch(showAppError);}};
    form.onsubmit=async event=>{
      event.preventDefault();if(busy)return;
      busy=true;update();notice.textContent='';
      try{
        let client=null;
        if(select.value==='drive'&&file.files.length){
          try{
            const selected=file.files[0];if(selected.size>65536)throw Error();
            const data=JSON.parse(await selected.text()).installed;
            if(!data?.client_id||!data.client_secret)throw Error();
            client={client_id:data.client_id,client_secret:data.client_secret};
          }catch{throw Error('Elige el archivo JSON de un cliente de escritorio de Google.');}
        }
        if(!dialog.open)return;
        pending=checked(await api.cloudSetupBegin()).id;
        if(!dialog.open){stop();return;}
        notice.textContent='Completa el acceso en tu navegador y vuelve a Tanatl.';
        const result=checked(await api.cloudSetup(pending,select.value,server.value.trim(),client));
        pending='';
        if(!dialog.open)return;
        dialog.close();await load();
        if(afterConnect===true&&enabled&&accounts.some(a=>a.name===result.name))await add(result.name);
      }catch(error){
        if(dialog.open){notice.textContent=error.message||String(error);busy=false;update();}
      }finally{stop();}
    };
    dialog.addEventListener('keydown',e=>e.stopPropagation());
    dialog.addEventListener('close',()=>{
      stop();window.removeEventListener('pagehide',stop);dialog.remove();
      if(prior?.isConnected)prior.focus();
    },{once:true});
    window.addEventListener('pagehide',stop);
    document.body.append(dialog);update();dialog.showModal();select.focus();
  }
  function render(wrap,pane){
    const body=el('div','nr-columns'),main=el('section','nr-main'),info=el('aside','nr-detail');
    wrap.append(body);body.append(main,info);
    main.append(el('h2','','Carpetas sincronizadas'));
    if(!pairs.length)main.append(el('p','nr-message','Vincula una carpeta de esta PC con una carpeta de tu nube para sincronizar sus archivos.'));
    for(const p of pairs){
      const card=el('article','nr-detail cloud-pair'),head=el('header'),titles=el('div');
      titles.append(el('h3','',p.local.split('/').pop()),el('small','',provider(p.provider)+' · '+destination(p)));
      const symbol=el('span','nr-icon');symbol.setAttribute('aria-hidden','true');symbol.innerHTML=DvgIcons.folder(p.local.split('/').pop());
      head.append(symbol,titles);card.append(head,el('p','cloud-path',p.local));
      const busy=p.running||active.has(p.id);
      const status=el('p','nr-state',busy?'Sincronizando…':p.error||(!p.lastSuccess?'Pendiente de la primera sincronización':'Última sincronización · '+new Date(p.lastSuccess*1000).toLocaleString()));
      status.dataset.state=p.error?'error':p.lastSuccess?'connected':'pending';status.setAttribute('role','status');card.append(status);
      const actions=el('div','cloud-actions');
      const run=action(busy?'Sincronizando…':'Sincronizar ahora',()=>sync(p),'nr-primary');run.disabled=busy;
      actions.append(run,action('Abrir carpeta',()=>navPane(panes.indexOf(pane),p.local)));card.append(actions);
      const more=el('details','nr-manage');more.append(el('summary','','Opciones de sincronización'));
      if(p.backups)more.append(action('Copias iniciales',()=>navPane(panes.indexOf(pane),p.backups)));
      const remove=action('Desvincular carpeta',async()=>{
        if(await uiConfirm('Se detendrá la sincronización de '+destination(p)+'. Conservarás los archivos locales y remotos.',{title:'Desvincular carpeta',acceptLabel:'Desvincular'})){
          checked(await api.cloudRemove(p.id));await refresh();
        }
      });remove.disabled=busy;more.append(remove);card.append(more);main.append(card);
    }
    info.append(el('h3','','Cuentas'),el('p','nr-message',accountError||(loaded&&!accounts.length?'Conecta tu primera cuenta de Google Drive o Nextcloud.':loaded?'Disponibles en este equipo':'Cargando cuentas…')));
    for(const a of accounts){const row=el('div','cloud-account');row.append(el('strong','',a.name),el('small','',provider(a.provider)));info.append(row);}
    info.append(action('Conectar cuenta',setup),action('Actualizar cuentas',load));
  }
  async function add(preselected){
    if(!enabled)return;
    if(!loaded)await load();
    if(!enabled)return;
    if(!accounts.length){if(accountError)throw Error(accountError);setup(true);return;}
    const dialog=el('dialog','ui-dialog cloud-dialog'),form=el('form'),title=el('h2','','Vincular carpeta');
    dialog.setAttribute('aria-label','Vincular carpeta');dialog.append(form);
    const prior=document.activeElement;
    let local='',path='',ticket=0,ready=false,saving=false;
    const accountLabel=el('label','','Cuenta'),account=el('select');
    const choose=el('option','','Selecciona una cuenta');choose.value='';choose.disabled=true;account.append(choose);
    for(const a of accounts){const opt=el('option','',a.name+' · '+provider(a.provider));opt.value=a.name;account.append(opt);}
    account.value=typeof preselected==='string'?preselected:accounts.length===1?accounts[0].name:'';accountLabel.append(account);
    const browser=el('fieldset','cloud-browser'),legend=el('legend','','Carpeta en la nube');
    const crumb=el('strong'),rows=el('div','cloud-folders'),notice=el('p','nr-message');
    notice.setAttribute('role','status');
    const up=action('Subir un nivel',()=>browse(path.split('/').slice(0,-1).join('/')));
    browser.append(legend,crumb,up,rows);
    const localLabel=el('strong','','Carpeta en esta PC'),localPath=el('span','cloud-path','Ninguna seleccionada');
    const pick=action('Elegir carpeta local',async()=>{const dir=await api.pickFolder();if(typeof dir==='string'){local=dir;localPath.textContent=dir;update();}});
    const footer=el('div','ui-dialog-actions'),cancel=action('Cancelar',()=>dialog.close(),'ui-dialog-cancel');
    const commit=el('button','ui-dialog-accept','Vincular');commit.type='submit';
    footer.append(cancel,commit);
    const hint=el('p','nr-message');
    form.append(title,accountLabel,browser,localLabel,localPath,pick,hint,notice,footer);
    function update(){commit.disabled=saving||!local||!ready;}
    async function browse(next){
      const generation=++ticket;path=next;ready=false;update();rows.replaceChildren();
      if(!account.value){crumb.textContent='Elige una cuenta para ver sus carpetas.';up.disabled=true;notice.textContent='';return;}
      crumb.textContent=account.value+' / '+(path||'Raíz');up.disabled=!path;
      hint.textContent=accounts.find(a=>a.name===account.value)?.provider==='drive'?'Los documentos de Google y los accesos directos se consultan en Drive.':'';
      notice.textContent='Buscando subcarpetas…';
      try{
        const r=checked(await api.cloudFolders(account.value,path));
        if(generation!==ticket||!dialog.open)return;
        for(const name of r.folders){const b=action(name+' ›',()=>browse(next?next+'/'+name:name),'nr-row');rows.append(b);}
        ready=true;notice.textContent=r.folders.length?'':'Puedes vincular esta carpeta aunque no tenga subcarpetas.';
      }catch(e){if(generation===ticket)notice.textContent=e.message||String(e);}
      if(generation===ticket)update();
    }
    account.onchange=()=>browse('');
    form.onsubmit=async e=>{
      e.preventDefault();if(commit.disabled)return;saving=true;update();
      try{checked(await api.cloudAdd(account.value,path,local));dialog.close();await refresh();}
      catch(e){notice.textContent=e.message||String(e);saving=false;update();}
    };
    dialog.addEventListener('keydown',e=>e.stopPropagation());
    dialog.addEventListener('close',()=>{ticket++;dialog.remove();if(prior?.isConnected)prior.focus();},{once:true});
    document.body.append(dialog);dialog.showModal();account.focus();await browse('');
  }
  function updateSettings(){
    const dialog=document.getElementById('app-settings');
    if(!dialog.open)return;
    const master=document.getElementById('cloud-enabled');
    if(!master.disabled)master.checked=enabled;
    const group=document.getElementById('cloud-schedules');group.hidden=!enabled;
    if(!enabled)return;
    const list=document.getElementById('cloud-schedule-list');
    document.getElementById('cloud-frequency').textContent=pairs.length
      ?'Elige las carpetas que se actualizarán cada 15 minutos mientras Tanatl esté abierto.'
      :'Vincula una carpeta en Red → Nube y sincronízala una vez para activar su actualización automática.';
    const controls=new Map([...list.querySelectorAll('input')].map(box=>[box.value,box]));
    for(const p of pairs){
      let box=controls.get(p.id);controls.delete(p.id);
      if(!box){
        const label=el('label','settings-option'),caption=el('span');
        box=el('input');box.type='checkbox';box.value=p.id;box.onchange=()=>changeSetting(box);
        caption.append(el('strong','',p.local.split('/').pop()),el('small','',destination(p)));
        label.append(box,caption);list.append(label);
      }
      if(!box.dataset.saving)box.checked=p.automatic;
      box.disabled=Boolean(box.dataset.saving)||!p.lastSuccess||p.running||active.has(p.id);
      box.parentElement.querySelector('small').textContent=destination(p)+(p.lastSuccess?'':' · Pendiente de la primera sincronización');
    }
    for(const box of controls.values())box.parentElement.remove();
  }
  async function openSettings(){
    const dialog=document.getElementById('app-settings');
    if(!dialog.open)dialog.showModal();
    document.getElementById('settings-error').textContent='';
    updateSettings();await refresh();
  }
  async function changeSetting(box){
    const error=document.getElementById('settings-error');error.textContent='';
    box.dataset.saving='true';box.disabled=true;
    try{
      checked(box.id==='cloud-enabled'?await api.cloudSetEnabled(box.checked):await api.cloudAutomatic(box.value,box.checked));
    }catch(e){error.textContent=e.message||String(e);}
    finally{
      delete box.dataset.saving;box.disabled=false;
      try{await refresh();}catch(e){error.textContent=e.message||String(e);updateSettings();}
    }
  }
  async function beforeClose(){
    closing=true;clearTimeout(timer);
    const busy=async()=>active.size>0||checked(await api.cloudPairs()).pairs.some(p=>p.running);
    try{
      if(await busy()){
        const wait=await uiConfirm('Hay una carpeta sincronizándose. Puedes seguir usando Tanatl o cerrar la ventana cuando termine.',{title:'Sincronización en curso',acceptLabel:'Cerrar al terminar',cancelLabel:'Seguir usando Tanatl'});
        if(!wait){resume();return false;}
        while(await busy())await new Promise(resolve=>setTimeout(resolve,500));
      }
      return true;
    }catch(e){resume();throw e;}
  }
  function resume(){closing=false;schedule();}
  return {render,add,load,refresh,openSettings,changeSetting,beforeClose,resume,get enabled(){return enabled;}};
})();
