// Browse ZIP members by their central-directory index, including repeated names.
window.ZipPhotos=(()=>{
  function node(tag,text){
    const element=document.createElement(tag);
    if(text!==undefined)element.textContent=text;
    return element;
  }
  function button(label,action){
    const b=node('button',label);
    b.type='button';b.className='mbtn s';b.addEventListener('click',action);
    return b;
  }
  async function open(path){
    if(document.getElementById('zip-photos'))return;
    const restore=document.activeElement;
    const dialog=node('dialog');
    dialog.id='zip-photos';dialog.className='file-tools-dialog';
    dialog.setAttribute('aria-labelledby','zip-photo-title');
    const title=node('h2',path.split('/').pop());
    title.id='zip-photo-title';
    const layout=node('div');layout.className='zip-photo-layout';
    const list=node('select');list.size=10;list.setAttribute('aria-label','Fotos del ZIP');
    const figure=node('figure');figure.tabIndex=0;
    const image=node('img');image.alt='';
    const caption=node('figcaption');
    const status=node('p','Leyendo el ZIP…');
    status.className='file-tools-status';status.setAttribute('role','status');
    const actions=node('div');actions.className='mbtns';
    const previous=button('Anterior',()=>select(index-1));
    const next=button('Siguiente',()=>select(index+1));
    const enlarge=button('Ampliar',toggleLarge);enlarge.title='Ampliar o reducir (Espacio)';
    const extract=button('Extraer foto…',save);
    const external=button('Abrir ZIP en otra aplicación',()=>api.openFile(path).catch(showAppError));
    const close=button('Cerrar',()=>dialog.close());
    actions.append(previous,next,enlarge,extract,external,close);
    figure.append(image,caption);layout.append(list,figure);
    dialog.append(title,layout,status,actions);document.body.append(dialog);
    let photos=[],version,index=-1,reading=false,pending=null,saving=false;
    function controls(){
      previous.disabled=index<=0;next.disabled=index<0||index>=photos.length-1;
      enlarge.disabled=index<0;extract.disabled=index<0||saving;
    }
    function toggleLarge(){
      if(index<0)return;
      const large=dialog.classList.toggle('zip-photo-large');
      enlarge.textContent=large?'Reducir':'Ampliar';
      enlarge.setAttribute('aria-expanded',String(large));
      (large?figure:list).focus();
    }
    function select(position){
      if(position<0||position>=photos.length||position===index)return;
      index=position;list.selectedIndex=index;
      const photo=photos[index];
      caption.textContent=`${index+1} / ${photos.length} · ${photo.name}`;
      image.removeAttribute('src');image.alt='';
      status.textContent='Cargando foto…';
      controls();pending=photo;loadPreview();
    }
    async function loadPreview(){
      if(reading)return;
      reading=true;
      try{
        while(dialog.open&&pending){
          const photo=pending;pending=null;
          try{
            const result=await api.zipPhotoPreview(path,version,photo.index);
            if(!dialog.open||photo!==photos[index])continue;
            if(!result?.ok)throw Error(result?.error||'No se pudo mostrar la foto.');
            image.alt=photo.name;image.src=result.image;
            status.textContent='';
          }catch(error){
            if(dialog.open&&photo===photos[index])status.textContent=error.message||String(error);
          }
        }
      }finally{reading=false;}
    }
    async function save(){
      const photo=photos[index];
      if(!photo||saving)return;
      saving=true;controls();
      try{
        const folder=await api.pickFolder();
        if(!folder||!dialog.open)return;
        const result=await api.zipPhotoExtract(path,version,photo.index,folder);
        if(!result?.ok)throw Error(result?.error||'No se pudo extraer la foto.');
        status.textContent='Foto guardada en '+result.path;
      }catch(error){status.textContent=error.message||String(error);}
      finally{saving=false;controls();}
    }
    list.addEventListener('change',()=>select(list.selectedIndex));
    list.addEventListener('dblclick',toggleLarge);
    dialog.addEventListener('keydown',event=>{
      event.stopPropagation();
      if(index<0)return;
      if(['ArrowLeft','ArrowRight','ArrowUp','ArrowDown'].includes(event.key)){
        event.preventDefault();
        select(index+(['ArrowLeft','ArrowUp'].includes(event.key)?-1:1));
      }else if(event.code==='Space'&&!event.target.closest('button')){
        event.preventDefault();if(!event.repeat)toggleLarge();
      }
    });
    dialog.addEventListener('cancel',event=>{
      if(dialog.classList.contains('zip-photo-large')){event.preventDefault();toggleLarge();}
    });
    dialog.addEventListener('close',()=>{
      pending=null;image.removeAttribute('src');dialog.remove();
      if(restore?.isConnected)restore.focus();
    });
    controls();dialog.showModal();
    try{
      const result=await api.zipPhotoList(path);
      if(!dialog.open)return;
      if(!result?.ok)throw Error(result?.error||'No se pudo leer el ZIP.');
      photos=result.images;version=result.version;
      if(!photos.length){
        status.textContent='Este ZIP no contiene fotos.';
        const opened=await api.openFile(path);
        if(dialog.open&&opened?.ok!==0)dialog.close();
        return;
      }
      for(const photo of photos)list.append(node('option',photo.name));
      select(0);list.focus();
    }catch(error){if(dialog.open)status.textContent=error.message||String(error);}
  }
  return {open};
})();
