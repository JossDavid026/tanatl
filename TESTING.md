# Testing Checklist (run on the Linux PC)

> ⚠️ **DEPLOY FIRST:** the installed app runs from `~/.local/share/tanatl/`, not the git repo.
> After `git pull`, run **`npm run build`** and **`python3 scripts/install-local.py`** (or launch
> from the repo with `npm start`) or you'll still be running the old code.
> Parts of this checklist come from the Electron version (`winex-debug.log`, version 1.10.0).
> **Confirm the deploy:** `head -1 ~/.cache/winex-debug.log` should show `"version":"1.10.0"`.
> (The `winex-debug.log` in ~/Downloads is an old copy — always read the one in `~/.cache/`.)

## v1.10.0 — SMB auth overhaul (core), Windows "Map Network Drive" feel
Requires `smbclient` + `cifs-utils` (the installer adds both). The old `gio mount` stdin-credential
piping was unreliable; auth now uses a proper pre-flight + kernel mount with credentials files.
- [ ] **Add Network Location** → type host/IP, username, password (leave user empty for guest).
- [ ] **📁 Show Shares** lists the server's shares (admin `$` shares hidden, like Windows); click one
      to fill the Share field. Wrong password here shows "Wrong username or password."
- [ ] **Add & Connect** with a correct password mounts and opens the share (fast — kernel mount.cifs;
      you may get a one-time pkexec password prompt for the privileged mount step).
- [ ] **Bad password** → it does NOT dump raw errors; it says "Wrong username or password." and puts
      the cursor back in the password box. **Wrong share** → "That share does not exist." **Server off**
      → "Can't reach <host>…" within ~3 s (TCP 445 probe, not ping).
- [ ] Reconnecting a saved share that now needs a different password re-opens the dialog pre-filled.
- [ ] Security check: while a share is mounting, `ps aux | grep mount.cifs` should **not** show the
      password (it now goes through a temp 600 credentials file, not the command line).
- [ ] Guest shares (empty username) still mount.

> Still TODO (next iteration, agreed): store passwords in the keyring via `secret-tool` (today they're
> still in `~/.config/winex-networks.json`), "reconnect at sign-in" auto-mount on launch, sidebar
> online/offline indicator, and the full Windows-style dialog redesign.

## v1.9.8 — the ACTUAL recurring crash: filmstrip thumbnails decoding in main
1.9.7 proved memory/GPU are now flat (~10 GB free, GPU ~260 MB), yet it still died at the *same*
~image-200 point as 1.9.6, and the crash log had **no** render/child-process-gone entry — meaning the
**main process** itself crashed (that's why both windows die). The only native code left in main during
a scrub was **filmstrip thumbnail generation**: `display()` called `renderFilm()` → `getThumb()` →
`sharp`/`nativeImage` for ~30 thumbs on EVERY navigation, so a fast scrub fired hundreds of synchronous
native decodes through your broken libvips → native crash at ~200. Fixes:
- **Filmstrip is now debounced** — it only rebuilds/loads thumbs ~220 ms *after* you stop navigating,
  so holding the arrow never touches the thumbnail decoder.
- **`sharp` self-disables** after its first JPEG failure (your libvips build can't decode JPEG), so it
  stops being a main-process crash liability; thumbnails use `nativeImage` only.

Test:
- [ ] Hold → through /mnt/movies/Pics **past 1000, ideally to the end**. It must not force-quit.
- [ ] The filmstrip still fills in with thumbnails a moment after you stop scrubbing.
- [ ] If it STILL dies, send `~/.cache/winex-crash.log`. A `child-process-gone`/`render-process-gone`
      now points at a child; a bare `unclean_shutdown` (no other entry) = main-process native crash,
      and the next suspect is `nativeImage` itself (we'd move thumbnailing fully into the renderer).

## v1.9.7 — kill the *process* crash (GPU + main-process decode), not just OOM
The 1.9.6 logs proved the renderer RAM is now flat (~165 MB) with ~10 GB free, yet it still died at
~200 — so it was a **process crash**, not OOM: (a) the GPU process climbed to ~520 MB on the
integrated GPU, and (b) every image was still decoded by `nativeImage` in the **main** process
(your libvips can't do JPEG), whose native fault takes down BOTH windows. 1.9.7:
- **No image decode in main** — the viewer now gets raw bytes and decodes in the renderer (Chromium).
- **Software canvas** (`willReadFrequently`) — no per-image GPU texture upload; GPU process stays idle.
- **GPU rasterization is now opt-in** (`FLUENT_GPU_RASTER=1`); default lets Chromium decide.
- Main-process JS faults are now written to `~/.cache/winex-crash.log`.

Test:
- [ ] Hold → through /mnt/movies/Pics past 1000. In `~/.cache/winex-debug.log` the `GPU` working set
      should now stay low/flat (not jump to ~500 MB), `Tab` stays flat, free RAM barely moves.
- [ ] If it STILL force-quits: first run `FLUENT_NO_GPU=1 ~/.local/share/win-explorer/launch-explorer.sh`
      and scrub again. If that survives, it's purely the GPU driver. Either way send me
      **`~/.cache/winex-crash.log`** — it will now have a `child-process-gone`/`render-process-gone`
      (with reason) or an `unclean_shutdown` entry pinpointing it.

## v1.9.6 — REAL flat-memory fix: canvas + createImageBitmap()+close()
The viewer no longer puts full images in an `<img>` (Chromium kept every decode in its cache →
OOM). It now fetches display-sized JPEG **bytes**, decodes with `createImageBitmap()`, paints to a
single reused `<canvas>`, then `close()`s the bitmap — at most ONE decoded image is alive at a time.
- [ ] **Hold → through /mnt/movies/Pics past 1000.** It must NOT force-quit. Memory should stay
      ~flat (the per-process `mem` lines in `~/.cache/winex-debug.log` should plateau, not climb).
- [ ] Counter and image stay in sync the whole time (no stall-at-16 desync).
- [ ] **Animated GIFs still animate** (they use the one fallback `<img>`, not the canvas).
- [ ] Zoom (wheel / `+` `-` / `0`), Fit/Fill (⊡ top-right), and fullscreen all redraw correctly
      (canvas re-fits on resize / fullscreen toggle). Image fills the viewport edge-to-edge.
- [ ] **Crash log now works without kernel perms:** if it *ever* still force-quits, the NEXT launch
      writes an `unclean_shutdown` entry (with the last memory sample + the image it died on) to
      `~/.cache/winex-crash.log`. There are also `low_memory_warning` entries if free RAM dips.
      Send me **both** `~/.cache/winex-debug.log` and `~/.cache/winex-crash.log`.

## v1.9.4 — scrub-crash root cause (cache purge) + crash evidence + Fit/Fill
- [ ] **Hold → through your /mnt/movies/Pics folder past 300, ideally 1000+.** It should NOT crash.
- [ ] While doing so, watch memory: open `~/.cache/winex-debug.log` afterward — there are now `mem`
      lines every 5s with per-process working-set (look at `type:"GPU"` and `type:"Tab"`). It should
      **sawtooth** (climb, then drop when the cache is purged) rather than climb forever.
- [ ] If it ever still crashes, send me **both** `~/.cache/winex-debug.log` (the mem curve) and
      `~/.cache/winex-crash.log` (reason / prior OOM-kill detection). On next launch the app scans
      the kernel log and records if the last session was OOM-killed.
- [ ] **Fit/Fill button** (⊡ beside the ⛶ fullscreen button): Fit = whole image; Fill = covers the
      screen, cropping. The bottom Fit/Fill buttons match. Combine with fullscreen for edge-to-edge.
- [ ] If you suspect the GPU, launch with `FLUENT_NO_GPU=1 ~/.local/share/win-explorer/launch-explorer.sh`
      and compare — it disables hardware acceleration entirely.

## v1.9.3 — scrub-crash fix #2 (display-sizing) + crash logs
- [ ] Hold **→** through a folder of large photos for a long time (300+). It should NOT crash and RAM
      should stay low/flat (the viewer now shows ≤2048px copies, not full-res decodes).
- [ ] Press the fullscreen button (⛶ / F11 / double-click): the **bottom Fit/Fill/100% bar** hides
      along with the top bar; move the mouse to reveal them.
- [ ] If anything ever crashes again, check **`~/.cache/winex-crash.log`** — it now records the
      reason (e.g. `oom`) and memory. Send me that file.

## v1.9.2 — scrubbing crash fix
- [ ] In the viewer, **hold down → (or ←)** and let it scrub through hundreds/thousands of images.
      The app should stay alive (no force-quit) and land on whatever image you stop at. RAM should
      stay flat (watch the Explorer status bar / system monitor).

## v1.9.0 — viewer fullscreen + delete
- [ ] In the image viewer, click **⛶** (or press **F11**): the window goes **true fullscreen** —
      titlebar + top toolbar + bottom status bar all disappear, only the image shows.
- [ ] Press **Esc** (or ⛶ / F11 again): exits fullscreen, everything comes back. Try triggering
      fullscreen with the window-manager's own F11 too — the panels should still hide/show correctly.
- [ ] **Delete** in the viewer sends the current photo to Trash and shows the next one (check it
      lands in your Trash / is recoverable).
- [ ] **Double-clicking the image** now also toggles true fullscreen (same as ⛶ / F11); double-click
      again or Esc exits.
- [ ] **F11** in the Explorer window also toggles fullscreen (hides its titlebar); Esc exits.

## v1.8.0 — Explorer modernization
- [ ] Click a file, then use **←/→/↑/↓** to move the selection (↑/↓ moves a whole row in grid view);
      **Shift+arrows** extends; **Home/End** jump to first/last; **Enter** opens the focused item.
- [ ] **Ctrl+L** or **Alt+D** (or click the blank part of the breadcrumb) → type/paste a path → Enter
      navigates; Esc cancels.
- [ ] **F2** on a selected file → edit the name in place (stem pre-selected) → Enter renames, Esc cancels.
- [ ] **Ctrl+F** focuses the search box; **Ctrl+Shift+N** creates a new folder.
- [ ] Arrow keys / type-ahead do nothing while you're typing in the search or address box (no interference).

## v1.7.0
- [ ] **Thumbnails appear** for your JPEG folders (the sharp "unsupported image format" failure now
      falls back to nativeImage). Check `~/.cache/winex-debug.log` — `sharp_fail_fallback` entries are
      expected/fine; persistent `thumb_error` means even nativeImage failed (rare).
- [ ] **Immersive viewer:** open an image → double-click it (or the ⛶ button) → all chrome hides,
      only the image shows on black. Move the mouse → chrome returns; idle ~3s → it auto-hides.
- [ ] **Navigation:** ‹ › chevrons and ←/→ keys move between images; Esc returns to the gallery.
      Paging feels instant (blurred backdrop + preloaded neighbours).
- [ ] **F** toggles filmstrip; wheel / `+` `-` zoom; `Ctrl+0` fit; `F11` fullscreen.
- [ ] **Explorer type-ahead:** with a folder focused, type the first letters of a file → it selects/
      scrolls to it.
- [ ] App feels smoother (GPU accel). If you get visual artifacts or a black window, relaunch with
      `FLUENT_NO_GPU=1 ~/.local/share/win-explorer/launch-explorer.sh`.

## v1.6.2 fixes
- [ ] Open a folder with **thousands of images/videos** → thumbnails load (progressively as you
      scroll). Previously they barely loaded at all.
- [ ] Press **Ctrl+R** → refreshes the current folder in place; does NOT reload the app to Home.



These changes were written and statically verified on macOS, but the SMB / clipboard /
drag code paths only execute on Linux. Run through this on your home PC after
`npm run build` and `python3 scripts/install-local.py` (or `npm start` from source).

## 1. Back / Forward history (the dedup bug)
- [ ] Open a folder, click into a subfolder, then click the **current** breadcrumb segment or the
      active sidebar item a few times. Press **Back once** → it should move to the previous folder
      immediately (before the fix it needed 2–3 presses or did nothing).
- [ ] Back → Forward returns you to where you were.
- [ ] Navigate A → B → C, press Back to B, then open D. Forward should be disabled (C was truncated).
- [ ] Scroll halfway down a big folder, enter a subfolder, press **Back** → scroll position restored.
- [ ] Switch between tabs → each tab restores its own scroll position.

## 2. SMB / network shares
- [ ] Add a share (sidebar Network → +). Browsing a folder with many files should feel much faster
      (parallel stat + 64-thread pool). 
- [ ] A folder containing one unreachable/locked file should still list (file shows with no size/date
      instead of freezing or vanishing).
- [ ] If you have `cifs-utils` installed and click connect, you may get a **pkexec password prompt**
      offering the fast kernel mount. Cancelling it falls back to the gvfs mount (no prompt path).
- [ ] "Test Connection" still pings; "Scan LAN" still finds hosts.

## 3. Clipboard interop (the big one)
- [ ] Requires `xclip` (X11) or `wl-clipboard` (Wayland) — the installer now adds them.
- [ ] Copy a file in **Nemo/Nautilus**, switch to Fluent Explorer, **Ctrl+V** → file pastes in.
- [ ] Copy a file in Fluent (Ctrl+C), paste in **Nemo** → file appears.
- [ ] Cut (Ctrl+X) in Fluent, paste elsewhere → original is moved (trashed) only after a confirmed copy.
- [ ] Filenames with spaces / unicode round-trip correctly.

## 4. Drag and drop (reworked — most important to test)
- [ ] **Internal move**: drag a file onto a folder tile inside the app → it moves into that folder.
- [ ] Hold **Ctrl** while dragging onto a folder → it copies instead of moving.
- [ ] Drag a multi-selection onto a folder → all selected items move.
- [ ] A plain click still selects; a double-click still opens (drag only starts after ~6px of movement).
- [ ] **Drag OUT**: drag a file and release it on the desktop / a Nemo window → it copies out
      (native drag kicks in once the pointer leaves the window).
- [ ] **Drop IN**: drag a file from Nemo/desktop into the file list → copies into current folder.
- [ ] Drop a file onto the toolbar/sidebar → nothing breaks (no more "window navigates to file://" blank-out).

## 5. Render speed (large folders)
- [ ] Open a folder with thousands of images. Scrolling should stay smooth; thumbnails load as they
      come into view (~400px before). RAM stays bounded.
- [ ] Selection, rubber-band drag-select, and Ctrl+A still work across the folder.

## 6. Split view (v1.6 — verified structurally in a browser, confirm UX on Linux)
- [ ] Click **⊟⊟ Split** in the toolbar → a second pane opens on the right at Home; the focused
      pane has an accent left-border and each pane shows its folder path in a slim header.
- [ ] Click a tab → it loads into the **focused** pane. Click/F6 to switch which pane is focused;
      the toolbar, address bar, and sidebar follow the focused pane.
- [ ] Each pane navigates independently (double-click folders in either) and can have its own
      sort/view mode.
- [ ] **Drag a file from one pane onto the other pane** (empty area → its folder; onto a folder tile
      → into it). Move by default, Ctrl = copy.
- [ ] **Copy in pane A (Ctrl+C), focus pane B, paste (Ctrl+V)** → file lands in pane B's folder.
      Same for Cut (Ctrl+X).
- [ ] Click **⊟⊟ Split** again → collapses back to a single pane; the other tab stays in the tab bar.
- [ ] Relaunch → split state and both panes' folders are restored.

## 7. v1.6.1 bug fixes (confirm on Linux)
- [ ] Open a folder with **many images/videos** → thumbnails load as you scroll (the `loading="lazy"`
      regression that blocked `localthumb://` fetches is removed).
- [ ] Press **Ctrl+R** (or Cmd+R) in a folder → it **refreshes the current folder in place**, does
      NOT reload the app or jump to Home. Scroll position is kept. Works in both panes when split.
- [ ] Quit and relaunch → you land back on the folders you had open (session is saved on navigation).

## If something regresses
The changes are grouped by area (history, SMB, clipboard, drag, render). The drag rework in
`explorer.html` is the riskiest piece and is self-contained in the "INTERNAL DRAG" section — if it
misbehaves it can be reverted on its own. Nothing here is committed yet; commit when you're happy.

## Multimedia adaptativa

Ejecuta `npm test` y `npm run build:debug && npm run test:smoke` desde la raíz. Para la prueba de dos CPU usa `taskset -c 0,1 npm run test:smoke` con afinidad disponible en esas CPU. Las pruebas de conversión crean sus propios archivos. Las de LibreOffice necesitan bubblewrap y una instalación que incluya Writer, Calc e Impress. Si utilizas una instalación portátil, añade su directorio `program` al PATH del proceso de prueba. La prueba de ausencia de conversores utiliza un proceso hijo con un PATH vacío.

Para repetir la medición de FFmpeg ejecuta `python3 scripts/benchmark-conversion.py`. Los tiempos incluyen el arranque del proceso y la codificación de un clip sintético. Se verifica cada salida con ffprobe.

### Documentos y simulación de reglas

Para probar Writer, Calc e Impress con los mismos límites de Tanatl, añade el subdirectorio `program` de LibreOffice al principio del PATH. Ejecuta `cargo test --manifest-path crates/explorer-core/Cargo.toml --lib conversion::verification::real_office`. La prueba de Writer exporta PDF y comprueba la ida y vuelta entre ODT y DOCX. La de Calc e Impress exporta ODS, XLSX, ODP y PPTX. Hay dos entradas OOXML sintéticas en `crates/explorer-core/tests/fixtures/`. Los ensayos generan los paquetes OpenDocument en el directorio temporal. En la compilación alfa identificada en la hoja de ruta, la prueba comprueba el rechazo explícito de Calc y conserva las exportaciones de Impress.

Ejecuta `cargo test --manifest-path crates/explorer-core/Cargo.toml --lib automation::tests` para verificar los borradores, las omisiones, los conflictos, las etiquetas, los enlaces, la cancelación y el historial. El smoke de escritorio abre el diálogo real, simula una copia y un cambio de nombre y comprueba los dos directorios. Usa `TANATL_SMOKE_ENTRIES=100000 npm run test:smoke` para la carpeta grande.

### Recuperación del diario v2

`cargo test --manifest-path crates/explorer-core/Cargo.toml --lib transfers::recovery_tests` lanza procesos hijos sobre carpetas temporales. Cada hijo sale sin ejecutar destructores en la transición elegida. Se verifica la ventana entre rename y persistencia, el reintento concurrente, una segunda instancia, sustituciones, enlaces, colisiones, cambios posteriores y diarios antiguos. La prueba entre volúmenes utiliza /dev/shm además del directorio temporal habitual y requiere montajes distintos. La prueba de identidad de montaje cambia el ID persistido. No requiere privilegios de montaje. Un corte eléctrico, la reutilización física de inodos y un remontaje real de SMB, NFS o SSHFS requieren ensayos adicionales.

Las pruebas de automation::tests cubren el uso único de la selección por revisión, conflictos sobrevenidos, autorización de movimiento, cambios de archivo y exclusión de escrituras recientes. El smoke usa el diálogo de confirmación de la ventana para copiar un PDF sintético y comprueba el historial persistente.

Para comprobar notify, la apertura y la programación, ejecuta `cargo test --manifest-path src-tauri/Cargo.toml automation_watch`. Se observan los directorios temporales con notify y se adelanta el vencimiento del temporizador de prueba tras comprobar que se programó a un minuto. Se verifica la copia, la persistencia del resultado y la retirada del observador. Para sustituir un montaje conservando dispositivo e inodo, usa `unshare --user --map-root-user --mount --propagation private env TANATL_PRIVATE_MOUNT_TEST=1 cargo test --manifest-path crates/explorer-core/Cargo.toml replacing_mount_with_bind -- --ignored`. Requiere espacios de nombres de usuario y util-linux.

Las pruebas `git::tests` utilizan repositorios temporales, identidades de prueba y un remoto SSH desconectado en loopback. Cubren cambios preparados, historial, stash, nombres con corchetes, un índice editado desde otro proceso y conflictos de merge. El smoke abre el panel y compara el índice con el archivo de trabajo. Las pruebas no envían commits a un servidor.

Las pruebas `connections::tests` cubren ausencia del ejecutable, respuestas JSON de Tailscale, selección del nodo, filtrado de direcciones y rechazo de campos de credenciales. El smoke guarda un perfil WebDAV de un dominio .invalid mediante la interfaz sin intentar montarlo. Para comprobar un montaje se necesita un recurso autorizado y el backend GVfs correspondiente.

Las pruebas de recuperación interrumpen también un segundo proceso durante el reintento, quitan el destino antes de la siguiente apertura y comprueban que no se vuelve a publicar. Se prueba la caída entre el retiro de nombre y la eliminación del origen, la sustitución del directorio temporal con archivos ajenos, identidades sintéticas de inodo reutilizado y un escritor que mantiene abierto un archivo de mtime antiguo.

En IdeapadS81 se repitieron el smoke de Wayland sobre 100 000 entradas en tmpfs, el de afinidad limitada a dos CPU y el ensayo del temporizador de un minuto con `TANATL_QA_REAL_INTERVAL=1 cargo test --manifest-path src-tauri/Cargo.toml`. El entorno de dos CPU utiliza afinidad sobre el mismo portátil. Para la escritura activa se usa un descriptor abierto sobre un archivo sintético. El ensayo de montaje usa un bind real en un espacio de nombres de usuario.

Tras compilar el núcleo, ejecuta `python3 scripts/test-network-recovery.py` para lanzar las dos pruebas sobre loopback con rclone, sshfs, OpenSSH, fusermount3, iproute2 y util-linux. El ensayo opcional `isolated_sshfs_trust_auth_enumeration_and_roundtrip` usa un servidor SSH/SFTP desechable en loopback, dos claves de host distintas para comprobar la confianza y una clave de cliente temporal. Crea `fixture.txt` y `folder with spaces` en la raíz servida. La prueba monta por SSHFS, interrumpe un movimiento preparado hacia una carpeta temporal del montaje y reabre dos veces el diario local. Comprueba que la cola exige revisión, que conserva el origen y que el destino sigue vacío. En IdeapadS81 se ejecutó con `rclone serve sftp` en espacios de nombres privados de usuario, red y montaje. La prueba WebDAV de bisync usó otro servidor rclone de loopback.

### Organización por extensión, fecha o metadatos de audio

Ejecuta `cargo test --manifest-path crates/explorer-core/Cargo.toml --lib automation::tests` y `cargo test --manifest-path crates/explorer-core/Cargo.toml --lib transfers::recovery_tests`. Las pruebas crean su propio material de ensayo. La prueba de artista y álbum usa FFmpeg y ffprobe para generar dos pistas, incluida una etiqueta con separadores de ruta.

Los procesos hijos se interrumpen antes de crear la carpeta, después de crearla, después de verificarla, tras publicar su nombre y después de persistir un resultado. Las pruebas comprueban reutilización de la misma carpeta, sustitución de identidades, ausencia de movimientos duplicados, reconciliación del historial y conservación de los archivos cuando se requiere intervención. El smoke de escritorio abre una regla guardada, comprueba que la simulación no crea el destino y completa el movimiento desde el diálogo de confirmación.

### Acciones locales del diario v4

`npm test` incluye renombrado con preservación de identidad, modo y atributos, etiquetado que conserva atributos existentes, exclusión de rutas sustituidas, colisiones y reglas concurrentes. Las pruebas de `transfers::recovery_tests` interrumpen los procesos hijos en `EditIntent`, `EditPublicationGap`, `FolderPublicationGap` e `ItemCompleted`.

### Inteligencia local y paleta

`cargo test --manifest-path crates/explorer-core/Cargo.toml --lib intelligence` verifica dHash y pHash sobre imágenes redimensionadas, actualización incremental, exclusión de enlaces y rutas sensibles, extracción de HTML y OpenDocument, consultas Unicode, cancelación, archivos modificados y eliminación de una base dañada. `cargo test --manifest-path crates/explorer-core/Cargo.toml --lib pdf_text_is_read_in_the_isolated_reader -- --ignored` prueba texto real en un PDF sintético y requiere Poppler, bubblewrap y prlimit.

`python3 scripts/test-local-embeddings.py` usa un espacio de red privado con un servidor temporal de API compatible con Ollama. Verifica la integración HTTP, el cambio de digest y dimensión, la consulta del archivo real y la eliminación de vectores. Los vectores sintéticos no miden calidad semántica. Para usar un modelo real, abre **Herramientas → Administrar herramientas**, habilita **Buscar por significado**, selecciona una carpeta sintética y un modelo GGUF previamente instalado en Ollama local. Tanatl no descarga el modelo.

El smoke de escritorio verifica que las herramientas y la paleta están desactivadas al inicio. Después habilita la paleta y busca la acción de documentos, crea y elimina un índice FTS5, comprueba un fragmento real extraído de ODT y abre la comparación de un par obtenido de huellas. Añade también pruebas desde la interfaz para renombrar, etiquetar y crear carpetas con archivos sintéticos.
