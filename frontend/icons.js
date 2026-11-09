(function () {
  'use strict';
  // Only these local assets may become URLs. File names and paths select keys,
  // never markup, attributes or URL fragments.
  const assetNames = [
    'folder', 'folder-documents', 'folder-downloads', 'folder-pictures', 'folder-music',
    'folder-videos', 'folder-code', 'folder-home', 'folder-favorite', 'file',
    'file-document', 'file-pdf', 'file-image', 'file-video', 'file-audio', 'file-code',
    'file-archive', 'file-spreadsheet', 'file-presentation', 'file-executable', 'file-text',
    'drive', 'network', 'server', 'trash', 'computer'
  ];
  const assets = Object.freeze(Object.fromEntries(assetNames.map(name => [name, 'assets/dvg/' + name + '.svg'])));
  const folderAliases = {
    documents: ['documents', 'documentos', 'docs'],
    downloads: ['downloads', 'descargas'],
    pictures: ['pictures', 'images', 'photos', 'imagenes', 'fotos'],
    music: ['music', 'musica'],
    videos: ['videos', 'movies', 'peliculas'],
    code: ['code', 'codigo', 'projects', 'proyectos', 'src', 'repos', 'dev'],
    home: ['home', 'inicio'],
    favorite: ['favorites', 'favourites', 'favoritos']
  };
  const folderKinds = new Map(Object.entries(folderAliases).flatMap(([kind, names]) => names.map(name => [name, kind])));
  const extensions = {
    document: 'doc docx odt rtf pages', pdf: 'pdf',
    image: 'jpg jpeg png webp gif bmp ico tif tiff svg avif heic heif jxl raw cr2 nef dng',
    video: 'mp4 avi mkv mov webm flv wmv m4v mpg mpeg ogv 3gp',
    audio: 'mp3 wav flac ogg aac m4a opus wma aiff alac',
    code: 'py js jsx ts tsx html htm css scss sass json xml yaml yml toml rs go c h cpp hpp cc cs java kt kts swift rb php vue svelte sql lua sh bash zsh fish ps1 conf ini',
    archive: 'zip gz tar tgz bz2 xz zst 7z rar iso',
    spreadsheet: 'xls xlsx ods csv tsv numbers',
    presentation: 'ppt pptx odp key', executable: 'deb rpm appimage exe msi apk flatpak snap bin run',
    text: 'txt md markdown log tex rst nfo'
  };
  const fileKinds = new Map(Object.entries(extensions).flatMap(([kind, names]) => names.split(' ').map(ext => [ext, kind])));
  const paths = Object.freeze({
    add: '<path d="M12 5v14M5 12h14"/>', close: '<path d="m6 6 12 12M18 6 6 18"/>',
    minimize: '<path d="M5 12h14"/>', maximize: '<rect x="5" y="5" width="14" height="14" rx="1"/>',
    cut: '<circle cx="6" cy="6" r="3"/><circle cx="6" cy="18" r="3"/><path d="m8.5 7.5 12 12M8.5 16.5 20 4"/>',
    copy: '<rect x="8" y="8" width="12" height="12" rx="2"/><path d="M16 8V4H4v12h4"/>',
    paste: '<rect x="5" y="5" width="14" height="16" rx="2"/><rect x="9" y="3" width="6" height="4" rx="1"/>',
    rename: '<path d="m5 15 10-10 4 4L9 19l-5 1zM13 7l4 4"/>',
    trash: '<path d="M4 6h16M9 6V3h6v3M6 6l1 15h10l1-15M10 10v7M14 10v7"/>',
    folder: '<path d="M3 7V5h6l2 2h10v13H3z"/>',
    terminal: '<rect x="3" y="4" width="18" height="16" rx="2"/><path d="m7 9 3 3-3 3M13 15h4"/>',
    image: '<rect x="3" y="3" width="18" height="18" rx="2"/><circle cx="8" cy="8" r="1.5"/><path d="m3 17 5-5 4 4 4-6 5 7"/>',
    split: '<rect x="3" y="4" width="18" height="16" rx="2"/><path d="M12 4v16"/>',
    details: '<rect x="3" y="4" width="18" height="16" rx="2"/><path d="M14 4v16M17 8h1M17 12h1M17 16h1"/>',
    grid: '<rect x="3" y="3" width="7" height="7" rx="1"/><rect x="14" y="3" width="7" height="7" rx="1"/><rect x="3" y="14" width="7" height="7" rx="1"/><rect x="14" y="14" width="7" height="7" rx="1"/>',
    list: '<path d="M9 5h12M9 12h12M9 19h12M3 5h1M3 12h1M3 19h1"/>',
    tiles: '<rect x="3" y="4" width="6" height="6" rx="1"/><rect x="3" y="14" width="6" height="6" rx="1"/><path d="M13 5h8M13 9h5M13 15h8M13 19h5"/>',
    clear: '<path d="m14 3 7 7-9 11H3v-9zM8 7l9 9M3 21h18"/>',
    pin: '<path d="m9 3 12 12M10 4l-4 7-3 1 9 9 1-3 7-4M8 16l-5 5"/>',
    search: '<circle cx="10" cy="10" r="6"/><path d="m15 15 6 6"/>',
    back: '<path d="m13 5-7 7 7 7M6 12h15"/>', forward: '<path d="m11 5 7 7-7 7M18 12H3"/>',
    up: '<path d="m5 13 7-7 7 7M12 6v15"/>', down: '<path d="m5 11 7 7 7-7M12 18V3"/>',
    refresh: '<path d="M20 5v6h-6M4 19v-6h6M5 8a8 8 0 0 1 13-3l2 3M4 16l2 3a8 8 0 0 0 13-3"/>',
    star: '<path d="m12 3 3 6 7 1-5 5 1 7-6-3-6 3 1-7-5-5 7-1z"/>',
    bookmark: '<path d="M6 3h12v18l-6-4-6 4z"/>',
    network: '<rect x="8" y="3" width="8" height="6" rx="1"/><rect x="2" y="16" width="8" height="5" rx="1"/><rect x="14" y="16" width="8" height="5" rx="1"/><path d="M12 9v4M6 16v-3h12v3"/>',
    server: '<rect x="4" y="3" width="16" height="7" rx="2"/><rect x="4" y="14" width="16" height="7" rx="2"/><path d="M8 6.5h.1M8 17.5h.1M13 6.5h4M13 17.5h4"/>',
    warning: '<path d="m12 3 10 18H2zM12 9v5M12 17h.01"/>',
    info: '<circle cx="12" cy="12" r="9"/><path d="M12 11v6M12 7h.01"/>',
    eye: '<path d="M2 12s4-7 10-7 10 7 10 7-4 7-10 7S2 12 2 12z"/><circle cx="12" cy="12" r="3"/>',
    fit: '<path d="M3 9V3h6M15 3h6v6M21 15v6h-6M9 21H3v-6"/><rect x="7" y="8" width="10" height="8" rx="1"/>',
    fill: '<path d="M9 3v6H3M15 3v6h6M21 15h-6v6M9 21v-6H3"/>',
    fullscreen: '<path d="M3 9V3h6M15 3h6v6M21 15v6h-6M9 21H3v-6"/>',
    film: '<rect x="3" y="3" width="18" height="18" rx="2"/><path d="M7 3v18M17 3v18M3 8h4M3 16h4M17 8h4M17 16h4"/>',
    tools: '<path d="m14 6 4-3a6 6 0 0 1-7 8L4 21l-3-3 10-7a6 6 0 0 1 8-7l-4 4z"/>',
    open: '<path d="M14 3h7v7M21 3 11 13M10 5H3v16h16v-7"/>',
    window: '<rect x="3" y="5" width="18" height="15" rx="2"/><path d="M3 9h18M6 7h.01M8.5 7h.01"/>',
    bug: '<rect x="7" y="7" width="10" height="13" rx="5"/><path d="m9 3 3 4 3-4M3 8l4 3M3 15h4M3 22l5-5M21 8l-4 3M21 15h-4M21 22l-5-5M12 7v13"/>',
    chevronLeft: '<path d="m15 5-7 7 7 7"/>', chevronRight: '<path d="m9 5 7 7-7 7"/>'
  });
  function asset(name) {
    const url = Object.hasOwn(assets, name) ? assets[name] : assets.file;
    return '<img class="dvg-icon" src="' + url + '" alt="" aria-hidden="true" draggable="false">';
  }
  function action(name) {
    return '<svg class="dvg-action" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true" focusable="false">' + (Object.hasOwn(paths, name) ? paths[name] : paths.info) + '</svg>';
  }
  function folder(name) {
    const base = String(name || '').replace(/\\/g, '/').split('/').filter(Boolean).pop() || '';
    const normalized = base.normalize('NFD').replace(/[\u0300-\u036f]/g, '').toLowerCase();
    const kind = folderKinds.get(normalized);
    return asset(kind ? 'folder-' + kind : 'folder');
  }
  function file(entry = {}) {
    if (entry.isDirectory) return folder(entry.name || entry.path);
    if (entry.isVideo) return asset('file-video');
    if (entry.isImage) return asset('file-image');
    const ext = String(entry.ext || String(entry.name || '').split('.').pop() || '').replace(/^\./, '').toLowerCase();
    const kind = fileKinds.get(ext);
    return asset(kind ? 'file-' + kind : 'file');
  }
  window.DvgIcons = Object.freeze({ asset, action, folder, file });
})();
