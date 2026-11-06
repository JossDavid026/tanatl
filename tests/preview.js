// Opt-in debug harness for repeatable native captures and resource measurements.
(async () => {
  const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));
  const label = window.__TAURI__.window.getCurrentWindow().label;
  if (label !== 'main') return;
  try {
    for (let i=0; i<150 && (!window.api || typeof ct!=='function' || !ct()?.entries?.length); i++) await sleep(100);
    const cfg = await api.loadCfg('preview', {});
    const root = await api.homedir();
    await setTheme(cfg.theme || 'dvg');
    if (cfg.scene === 'networksshfs') {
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
    await window.__TAURI__.core.invoke('smoke_report', {report:{ok:true,phase:'ready',scene:cfg.scene,theme:cfg.theme}});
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
