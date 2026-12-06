const {el,button}=FileTools;

async function query(method,root,opts) {
  const result=await api.desktopTool(method,root,opts);
  if(!result.ok && result.error)throw Error(result.error);
  return result;
}
function field(parent,label,placeholder='') {
  const row=el('label',label+' '),input=el('input');
  input.placeholder=placeholder;row.append(input);parent.append(row);return input;
}
function group(parent,name) {
  const details=el('details');details.append(el('summary',name));parent.append(details);return details;
}
const kinds={new:'Nuevo',ignored:'Ignorado',conflict:'Conflicto',tracked:'Con cambios'};
const letters={M:'modificado',A:'añadido',D:'eliminado',T:'tipo cambiado',U:'en conflicto'};
export async function show(ctx,folder,refresh=false) {
  ctx.screen('Panel Git');
  const active=ctx.current();
  const repo=await query('gitPanel',folder,{refresh});
  if(!active())return;
  const root=repo.root||folder;
  const reload=()=>show(ctx,root,true);
  async function change(action,label,extra={}) {
    if(!await uiConfirm(label+' en '+root+'?',{title:'Confirmar operación Git'}))return;
    const result=await ctx.startTask(id=>api.analyzeFiles(id,'gitOperation',root,{
      root,branch:repo.branch,oid:repo.oid,review:repo.review,action,confirmed:true,...extra
    }));
    if(result && active())await reload();
  }
  if(!repo.root){
    ctx.status('La carpeta está fuera de un repositorio.');
    ctx.action('Inicializar repositorio aquí',()=>change('init','¿Inicializar un repositorio'));
    const url=field(ctx.body,'URL HTTPS o SSH'),folderName=field(ctx.body,'Nombre de la carpeta nueva');
    ctx.action('Clonar repositorio',()=>change('clone','¿Clonar en '+folderName.value,{url:url.value.trim(),folder:folderName.value}));
    return;
  }
  ctx.status(repo.summary);
  if(repo.upstream)ctx.status(repo.upstream+' · '+repo.ahead+' por enviar · '+repo.behind+' por incorporar según las referencias locales');
  ctx.action('Actualizar estado local',reload);
  async function detail(opts,title) {
    const response=await query('gitDetail',root,opts);
    if(!active())return;
    ctx.screen(title);
    ctx.action('Volver al repositorio',reload);
    if(response.rows) {
      const view=ctx.current();const {textDiff}=await import('./visual-comparison.js');
      if(view())textDiff(ctx.body,response.rows,'Índice','Archivo de trabajo');
    } else if(response.files) {
      for(const file of response.files)ctx.action(file,async()=>{
        const view=ctx.current(),diff=await query('gitDetail',root,{view:'commitDiff',oid:opts.oid,file});
        if(view()){ctx.screen(file);ctx.action('Volver al repositorio',reload);ctx.body.append(el('pre',diff.text||'Sin diferencias de texto.'));}
      });
    } else ctx.body.append(el('pre',response.text||'Sin diferencias de texto.'));
  }
  const files=group(ctx.body,'Cambios e ignorados · '+repo.count);
  if(repo.count>repo.rows.length)files.append(el('p','Se muestran los primeros '+repo.rows.length+' archivos.'));
  for(const row of repo.rows) {
    const line=el('div',undefined,'tools-controls');
    const [x,y]=row.xy;
    line.append(el('span',row.path+' · '+(row.kind==='tracked'?
      [x!=='.'?'Preparado · '+(letters[x]||x):'',y!=='.'?'Trabajo · '+(letters[y]||y):''].filter(Boolean).join(' · '):kinds[row.kind])));
    if(row.addressable && row.kind!=='ignored') {
      const spec={file:row.path,xy:row.xy,kind:row.kind};
      if(row.kind!=='tracked'||y!=='.')line.append(button('Preparar',()=>change('stage','¿Preparar '+row.path,spec)));
      if(row.kind==='tracked' && x!=='.')line.append(button('Quitar del índice',()=>change('unstage','¿Quitar del índice '+row.path,spec)),
        button('Diff preparado',()=>detail({view:'staged',file:row.path},row.path)));
      if(row.kind==='tracked' && y!=='.')line.append(button('Diff de trabajo',()=>detail({view:'diff',file:row.path},row.path)));
      if(row.kind==='tracked' && y==='M')line.append(button('Comparar lado a lado',()=>detail({view:'visual',file:row.path},row.path)));
    }
    files.append(line);
  }
  const commits=group(ctx.body,'Historial de commits');
  for(const [oid,who,when,title] of repo.commits)commits.append(button(oid.slice(0,9)+' · '+title+' · '+who+' · '+when,
    ()=>detail({view:'commit',oid},'Archivos del commit '+oid.slice(0,9))));
  if(repo.staged&&!repo.conflicts) {
    const message=field(ctx.body,'Mensaje del commit');
    ctx.action('Crear commit',()=>change('commit','¿Crear el commit con los cambios preparados',{message:message.value}));
  }
  const refs=group(ctx.body,'Ramas');
  for(const ref of repo.branches) {
    if(ref.startsWith('refs/heads/')&&ref.slice(11)!==repo.branch) refs.append(button(ref.slice(11),()=>change('switch','¿Cambiar a '+ref.slice(11),{value:ref.slice(11)})));
    else refs.append(el('p',ref.replace(/^refs\/(heads|remotes)\//,'')));
  }
  const newBranch=field(refs,'Nombre de rama');
  refs.append(button('Crear rama',()=>change('branch','¿Crear la rama '+newBranch.value,{value:newBranch.value})));
  const stash=group(ctx.body,'Cambios guardados en stash'),message=field(stash,'Descripción');
  stash.append(button('Guardar cambios en stash',()=>change('stash','¿Guardar los cambios y archivos nuevos en stash',{message:message.value})));
  for(const [ref,id,title] of repo.stashes)stash.append(button('Aplicar '+ref+' · '+title,()=>change('apply','¿Aplicar '+ref+' conservando el stash',{value:id})));
  const remotes=group(ctx.body,'Remotos configurados');
  for(const remote of repo.remotes) {
    const line=el('div',undefined,'tools-controls');line.append(el('span',remote));
    for(const [op,label] of [['fetch','Fetch'],['pull','Pull por avance rápido'],['push','Push']])line.append(button(label,()=>change(op,'¿'+label+' con '+remote+(op==='fetch'?'':' para '+repo.branch),{remote})));
    remotes.append(line);
  }
  if(!repo.remotes.length)remotes.append(el('p','Este repositorio no tiene remotos configurados.'));
}
