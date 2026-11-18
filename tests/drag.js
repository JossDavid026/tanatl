// Physical X11/GTK drag fixture. Python supplies pointer events and checks the receiving app.
(async()=>{
  const sleep=ms=>new Promise(resolve=>setTimeout(resolve,ms));
  try{
    for(let i=0;i<100&&(!window.api||typeof ct!=='function'||!ct()?.entries?.length);i++)await sleep(100);
    const name='drag # ñ.txt';
    ct().sel=new Set(ct().entries.filter(entry=>[name,'second.txt'].includes(entry.name)).map(entry=>entry.path));syncSelectionCSS();await sleep(200);
    const tile=[...document.querySelectorAll('[data-name]')].find(e=>e.getAttribute('data-name')===name);
    if(!tile)throw Error('Drag fixture tile missing');
    const rect=tile.getBoundingClientRect();
    await window.__TAURI__.core.invoke('smoke_report',{report:{ok:true,phase:'ready',x:rect.x+rect.width/2,y:rect.y+rect.height/2}});
    api.onNativeDrag(async event=>{
      if(event.phase==='ended')await window.__TAURI__.core.invoke('smoke_report',{report:{ok:true,phase:'ended'}});
    });
  }catch(error){await window.__TAURI__.core.invoke('smoke_report',{report:{ok:false,error:String(error)}});}
})();
