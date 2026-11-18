// Opt-in debug harness for repeatable native captures and resource measurements.
(async () => {
  const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));
  const label = window.__TAURI__.window.getCurrentWindow().label;
  if (label !== 'main') return;
  try {
    for (let i=0; i<150 && (!window.api || typeof ct!=='function' || !ct()?.entries?.length); i++) await sleep(100);
    const cfg = await api.loadCfg('preview', {});
    const layout = {};
    const rect = element => {const box=element.getBoundingClientRect();return {x:box.x,y:box.y,width:box.width,height:box.height};};
    const root = await api.homedir();
    await setTheme(cfg.theme || 'dvg');
    if (cfg.scene === 'transfers') {
      await nav(root + '/Destino');
      const result = await Transfers.start([root + '/Origen/Informe de proyecto.pdf'], root + '/Destino', 'copy');
      if (!result?.ok) throw new Error('No se pudo iniciar la transferencia de prueba.');
      for (let i=0; i<100 && !Transfers.jobs.some(job=>job.state==='conflict'); i++) {await sleep(100); await Transfers.refresh();}
      if (document.querySelectorAll('.transfer-compare-item').length!==2) throw new Error('No apareció la comparación del conflicto real.');
      Transfers.show();
      layout.panel=rect(document.getElementById('transfer-panel'));
      layout.conflict=rect(document.querySelector('.transfer-job .transfer-conflict'));
      layout.actions=[...document.querySelectorAll('.transfer-job .transfer-conflict button')].map(button=>({label:button.textContent,foreground:getComputedStyle(button).color,background:getComputedStyle(button).backgroundColor,...rect(button)}));
      if (layout.panel.y+layout.panel.height>innerHeight) throw new Error('El panel de transferencias quedó fuera de la ventana.');
    } else if (cfg.scene === 'quickpreview' || cfg.scene === 'largepreview') {
      await nav(root + '/Proyectos');
      const entry=ct().filtered.find(entry=>entry.name==='Vista previa de proyecto.pdf');
      sel({},entry.path);await QuickPreview.open(entry);
      for(let i=0;i<150&&(!document.getElementById('quick-preview-image')||document.getElementById('quick-preview-next').disabled);i++)await sleep(50);
      const canvas=document.getElementById('quick-preview-image');
      if (!canvas || !canvas.width || !document.getElementById('quick-preview-page').textContent.includes('Página 1 de 2')) throw new Error('La vista previa PDF no mostró la primera página.');
      layout.panel=rect(document.getElementById('quick-preview'));
      layout.panes=rect(document.getElementById('panes'));
      layout.image=rect(canvas);
      layout.details=rect(document.getElementById('quick-preview-details'));
      layout.page=document.getElementById('quick-preview-page').textContent;
      layout.nonmodal=document.getElementById('quick-preview').tagName==='ASIDE'&&!document.getElementById('quick-preview').hasAttribute('aria-modal');
      if(!layout.nonmodal||layout.panes.x+layout.panes.width>layout.panel.x+1||layout.panel.x+layout.panel.width>innerWidth||layout.panel.y+layout.panel.height>innerHeight)throw new Error('El panel de vista previa no deja espacio para navegar.');
      if(cfg.scene==='largepreview'){
        await QuickPreview.openLarge(entry);
        for(let i=0;i<150&&(!document.getElementById('quick-preview-large-image')||document.getElementById('quick-preview-large-next').disabled);i++)await sleep(50);
        const largeImage=document.getElementById('quick-preview-large-image');
        if(!largeImage||!QuickPreview.isLargeOpen()||!QuickPreview.isOpen())throw new Error('Las dos vistas previas no coexisten.');
        layout.modal=rect(document.getElementById('quick-preview-large'));
        layout.largeImage=rect(largeImage);
        if(layout.modal.width<600||layout.largeImage.height<=layout.image.height||layout.modal.y+layout.modal.height>innerHeight)throw new Error('La vista grande no usa el espacio disponible.');
      }
    } else if (cfg.scene === 'networksshfs') {
      showNetDlg({type:'sshfs',name:'Servidor de prueba',host:'127.0.0.1',port:cfg.networkPort||2226,user:'fluentfixture'});
      document.getElementById('nPass').value='FluentFixtureOnly-2026';
      const listing=pickShares();
      for(let i=0;i<150&&!document.getElementById('ui-dialog');i++)await sleep(100);
      if(!cfg.fingerprint||!document.getElementById('ui-dialog-message')?.textContent.includes(cfg.fingerprint))throw new Error('Unexpected SSH fixture fingerprint');
      document.querySelector('.ui-dialog-accept').click();
      await listing;
      if(!_enumShares.includes('folder with spaces'))throw new Error('The isolated SSH fixture is not available');
    } else if (cfg.scene === 'network') {
      showNetDlg({name:'Servidor de prueba',host:'127.0.0.1',port:cfg.networkPort||1446,user:'root',domain:'WORKGROUP'});
      document.getElementById('nPass').value='FluentFixtureOnly-2026';
      await pickShares();
      if(!_enumShares.includes('FluentFixture'))throw new Error('The isolated SMB fixture is not available');
    } else if (cfg.scene === 'images' || cfg.scene === 'photos') {
      await nav(root + '/Imágenes');
      setIconSize('lg');
      if (cfg.scene === 'photos') {
        const files = ct().entries.filter(e=>e.isImage).map(e=>e.path);
        await api.openPhotos(ct().path,files[0],files);
      }
    } else {
      await nav(root + '/Proyectos');
      if (cfg.split) {
        toggleSplit();
        await sleep(200);
        await navPane(1, root + '/Imágenes');
      }
    }
    // Wait for visible thumbnail pixels, not a fixed timer that could capture placeholders.
    if (cfg.scene !== 'photos') {
      for (let i=0; i<240; i++) {
        const visible=[...document.querySelectorAll('.content img[data-fpath]')].filter(img=>{
          const r=img.getBoundingClientRect(), parent=img.closest('.content').getBoundingClientRect();
          return r.bottom>parent.top && r.top<parent.bottom;
        });
        if (!visible.length || visible.every(img=>img.naturalWidth>0)) break;
        await sleep(250);
      }
    }
    await sleep(1500);
    await window.__TAURI__.core.invoke('smoke_report', {report:{ok:true,phase:'ready',scene:cfg.scene,theme:cfg.theme,viewport:{width:innerWidth,height:innerHeight},layout}});
    if (cfg.exercise) {
      await sleep(5000);
      await window.__TAURI__.core.invoke('smoke_report', {report:{ok:true,phase:'browsing'}});
      for (let i=0; i<24; i++) {
        const el=focusedPane().el;
        el.scrollTop=(i%12)*240;
        await sleep(500);
      }
      focusedPane().el.scrollTop=0;
      await sleep(3000);
      await window.__TAURI__.core.invoke('smoke_report', {report:{ok:true,phase:'idle'}});
    }
  } catch(error) {
    await window.__TAURI__.core.invoke('smoke_report', {report:{ok:false,error:String(error),stack:error.stack}});
  }
})();
