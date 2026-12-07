const {el,button}=FileTools;
const titles={
  imageSimilarity:'Imágenes similares',
  contentIndex:'Buscar en documentos',
  semanticIndex:'Buscar por significado',
};
const models=[['embeddinggemma:latest','EmbeddingGemma'],['bge-m3:latest','BGE-M3']];

function field(root,label,input) {
  const row=el('label',label,'tools-field');
  row.append(input);
  root.append(row);
  return input;
}

export async function show(ctx,initialFolder,mode,compare,state={}) {
  ctx.screen(titles[mode]);
  const active=ctx.current();
  const body=ctx.body;
  const listing=el('div',undefined,'tools-results');
  const folder=state.folder || initialFolder;
  ctx.status(folder);
  ctx.action('Elegir carpeta…',async()=>{
    const path=await api.pickFolder();
    if(path&&active())await show(ctx,path,mode,compare,{...state,folder:path});
  });
  const scanImages=mode==='imageSimilarity', semantic=mode==='semanticIndex';
  const exclusions=field(body,'Excluir nombres de archivos o carpetas (separados por comas)',el('input'));
  exclusions.value=state.exclusions || '';
  let query,threshold,model;
  if(scanImages){
    threshold=field(body,'Distancia máxima por huella (0–24)',el('input'));
    threshold.type='number';
    threshold.min='0';
    threshold.max='24';
    threshold.value=state.threshold ?? '10';
    ctx.status('La puntuación representa similitud visual aproximada. Una coincidencia puede corresponder a archivos diferentes.');
  } else {
    query=field(body,semantic?'Consulta semántica':'Palabras a buscar',el('input'));
    query.type='search';
    query.maxLength=semantic?1024:2048;
    query.value=state.query || '';
  }
  if(semantic){
    model=field(body,'Modelo instalado en Ollama local',el('select'));
    for(const [id,title] of models){
      const option=el('option',title);option.value=id;model.append(option);
    }
    model.value=state.model || models[0][0];
    ctx.status('Proveedor Ollama en 127.0.0.1:11434. Los fragmentos de la carpeta seleccionada se envían a esa instancia. Usa una instancia local de confianza.');
  }
  const snapshot=()=>({folder,exclusions:exclusions.value,threshold:threshold?.value,query:query?.value,model:model?.value});
  let working=false;
  async function task(operation) {
    if(working || (threshold&&!threshold.reportValidity()))return;
    const settings=snapshot();
    working=true;
    listing.replaceChildren();
    try {
      const answer=await ctx.startTask(id=>api.analyzeFiles(id,mode,folder,{operation,
        query:settings.query || '',model:settings.model || '',threshold:threshold?.valueAsNumber ?? 10,
        exclude:settings.exclusions.split(',').map(n=>n.trim()).filter(Boolean)}),
        {background:operation==='build'});
      if(!answer || !active())return;
      if(operation==='build'){
        listing.append(el('p',answer.total+' archivos en el índice · '+answer.updated+' actualizados · '+answer.omitted+' omitidos'));
        if(answer.provider)listing.append(el('p',answer.provider));
      } else if(operation==='remove'){
        listing.append(el('p','Índice eliminado.'));
      } else if(scanImages){
        listing.append(el('p',answer.total+' imágenes vigentes · '+answer.groups.length+' grupos'));
        for(const group of answer.groups){
          const block=el('section');
          block.append(el('h4',group.reference.path),el('p',details(group.reference)),preview(group.reference.path));
          for(const match of group.matches){
            const row=el('div',undefined,'tools-controls');
            row.append(el('span',match.file.path+' · '+details(match.file)+' · '+match.score+' % de similitud'),preview(match.file.path));
            if(compare)row.append(button('Comparar lado a lado',()=>compare(
              [group.reference.path,match.file.path],()=>show(ctx,folder,mode,compare,settings))));
            block.append(row);
          }
          listing.append(block);
        }
      } else {
        listing.append(el('p',answer.matches.length+' archivos coinciden'));
        if(answer.provider)listing.append(el('p',answer.provider));
        for(const row of answer.matches){
          const block=el('section');
          block.append(el('h4',row.path),el('p',row.excerpt));
          if(row.score!==undefined)block.append(el('p','Similitud semántica · '+row.score.toLocaleString('es',{maximumFractionDigits:3})));
          block.append(button('Abrir carpeta',()=>ctx.openFolder(row.path.slice(0,row.path.lastIndexOf('/')) || '/')));
          listing.append(block);
        }
      }
    } finally {working=false;}
  }
  ctx.action('Crear o actualizar índice',async()=>{
    if(await uiConfirm('¿Crear un índice local de '+folder+'?'+(semantic?' Ollama recibirá los fragmentos.':''),{title:titles[mode]}))
      await task('build');
  });
  ctx.action(scanImages?'Buscar similitudes':'Buscar',()=>task('search'));
  if(query)query.onkeydown=e=>{if(e.key==='Enter'){e.preventDefault();task('search').catch(showAppError);}};
  ctx.action('Eliminar índice',async()=>{
    if(await uiConfirm('¿Eliminar el índice de '+folder+'? Los archivos se conservan.',{title:titles[mode]}))await task('remove');
  });
  body.append(listing);
}

function details(file){
  return file.width+' × '+file.height+' · '+file.size.toLocaleString('es')+' bytes · '+file.format.toUpperCase();
}


function preview(path){
  const shell=el('div');
  const open=button('Vista previa',async()=>{
    const result=await api.getThumb(path);
    if(!shell.isConnected)return;
    if(typeof result!=='string' || !result.startsWith('data:image/jpeg;base64,'))throw Error('Vista previa no disponible');
    const image=el('img');
    image.src=result;
    image.alt='Vista previa de '+path.split('/').pop();
    image.width=96;
    shell.replaceChildren(image,button('Ocultar vista previa',()=>shell.replaceChildren(open)));
  });
  shell.append(open);
  return shell;
}
