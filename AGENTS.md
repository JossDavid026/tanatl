# Fluent Explorer Tauri

Migración progresiva del proyecto MIT `ssfahim/fluent-explorer` (base `fdbed65`).

- Interfaz: HTML/CSS/JavaScript en `frontend/`, respetar el diseño tipo Windows 11.
- `frontend/bridge.js` adapta `window.api` a comandos Tauri; no usar Node/Electron en la aplicación.
- `crates/explorer-core/`: lógica Rust independiente de ventanas. Operaciones bloqueantes fuera del hilo gráfico.
- `src-tauri/`: ventanas, permisos, eventos y arranque. Solo contenido local tiene acceso al backend.
- Los archivos originales de Electron se conservan como referencia; el ejecutable solo incluye `frontend/`.
- Temas: claro, oscuro y DVG OS (carbón, carmín, oro y marfil). Mantener contraste y navegación por teclado.
- Evitar tareas periódicas innecesarias y cachés sin límite. Medir memoria de todo el árbol de procesos WebKit.
- Operaciones de archivos: no sobrescribir silenciosamente, no retirar el original si falla una copia, propagar errores.
- Los nombres/rutas son datos no confiables para HTML y comandos; usar escape correcto y argumentos separados.
- Configuración y caché propias en directorios XDG `fluent-explorer-tauri`; guardar en JSON sólo metadatos de los equipos. La persistencia de contraseñas requiere consentimiento y usa el llavero Secret Service del escritorio.
- Comprobar `npm test`, `cargo check --manifest-path src-tauri/Cargo.toml`, `npm run build:debug` y `npm run test:smoke`.
- Las pruebas de interfaz usan archivos temporales, no los documentos personales de David.
- Cierre: Tauri `onCloseRequested` termina llamando `destroy`; conservar `core:window:allow-destroy` para `main`/`photos-*`. El smoke debe salir por el botón real, comprobar la desaparición de Photos y leer la sesión final; no sustituir ese cierre por `app.exit`.
- Red: `avahi-browse --parsable` aún traduce tipos de servicio; conservar `--no-db-lookup` para recibir `_smb._tcp`. Clasificar errores GIO por código antes del texto localizado. Buscar servidores no debe cambiar el host ni enviar credenciales hasta que el usuario seleccione uno.
- Conexión de red: Red guarda cada servidor una vez. Presentar los recursos SMB como carpetas de una raíz navegable y montar al entrar. En SSHFS, abrir la raíz remota. Conservar los marcadores antiguos. Invalidar listas/respuestas al cambiar servidor, puerto, usuario, dominio o contraseña; no reintroducir entrada manual del recurso como requisito.
- SSHFS: backend real `sshfs.rs`, conexión directa, contraseñas sólo por stdin y llaves/agente con campo vacío. Confirmar la huella exacta antes de fijarla; jamás aceptar automáticamente una llave cambiada. Los montajes sobreviven al cierre; las pruebas deben desmontar sus fixtures antes de borrar los directorios temporales.
- Huellas SSH: OpenSSH busca `host` para puerto 22 y `[host]:puerto` para puertos distintos. Mantener la migración exacta de pins antiguos `[host]:22` y las pruebas de búsqueda real con ssh-keygen; una prueba sólo en puerto alto no detecta esta diferencia.
- Accesos rápidos: respetar rutas XDG existentes y el nombre real de la carpeta. SistemasGR tiene XDG_DESKTOP_DIR apuntando a HOME (desactivado), pero ~/Escritorio sí existe; no inventar ~/Desktop ni modificar la configuración XDG del usuario. Los fixtures con home propio no deben importar carpetas personales del sistema.
- No versionar credenciales, cachés, `target`, node_modules ni perfiles de usuario.

Continuidad autorizada por David: repositorio privado `git.dvguzman.com/DavidGC026/fluent-explorer-tauri`, rama `main`.
En **IdeapadS81**: `/home/david/Proyectos/fluent-explorer`.
En **completa**: `/srv/projects/Personales/fluent-explorer-tauri`.
En **SistemasGR**: `/home/david/Proyectos/fluent-explorer`.
Al terminar, commit/push y sincronizar la copia de completa preservando cambios ajenos.

0.2.0: `file_operations.rs` aplica staging/verificación/no-sobrescritura. Copy usa metadatos mejor esfuerzo con `metadataWarnings`; move EXDEV exige preservarlos. No convertir fallos de retiro en éxitos. SMB usa `network.rs`/GVfs; contraseñas de conexión sólo en memoria/pipe salvo que se elija el llavero, `storage.rs` elimina credenciales de preferencias antiguas. `native_drag.rs` invalida preparaciones tardías por generación del gesto; no retirar esa protección ni borrar originales tras drag externo. `media/` limita procesos/decodificación y SVG.

0.4.0: todas las copias/pegado/arrastres del renderer pasan por `transfers.js` → `TransferManager`; no reintroducir bucles que omitan cola/conflictos. `transferStart`/`transferRetry` y `netUnmount` comparten admisión; nunca desmontar durante transferencias. Conservar distinción entre quitar marcador y desconectar, y no inferir montaje a partir de `stat` del directorio vacío. El cierre puede devolver false antes de guardar sesión; no ignorar esa decisión en bridge.js. QuickPreview usa texto literal y PDF rasterizado local, sin aflojar CSP; procesar respuestas obsoletas y liberar bitmaps. Interfaz y mensajes propios en español, sin traducir nombres de archivos ni valores internos.

0.4.1: panel lateral derecho con vista previa y detalles, sincronizado con la selección del panel enfocado: no bloquear navegación, atrapar Tab ni robar foco al cambiar archivo. Selecciones iguales conservan la página PDF, y selección vacía/múltiple/carpeta libera los píxeles anteriores. Distinguir fechas/metadatos del archivo de los del raster reducido. Guardar preferencias en orden y esperar su escritura al cerrar.

0.4.2: David aclaró que quiere AMBAS vistas: Espacio abre/cierra la vista grande de 0.4.0; botón Vista previa/Alt+P alternan el panel derecho. La grande usa diálogo modal con foco contenido y Esc para cerrar; bloquea atajos destructivos del explorador. Abrirla/cerrarla no debe cambiar la preferencia, visibilidad, selección ni página PDF del panel lateral. Mantener una cola común de lecturas/renderizado para que ambas superficies no compitan por el backend PDF; descartar respuestas obsoletas y liberar sólo los píxeles de la superficie cerrada.

Ventanas múltiples (rama `fix/menu-barra-lateral`, 2026-11-09): «Abrir en nueva ventana» crea `explorer-N` (`windows.rs`, comando `open_window`). Sólo `main` restaura/guarda la sesión y toma las peticiones pendientes al arrancar; `explorer-N` abre su carpeta (`?folder=`) y nunca escribe la sesión. `bridge.js` escucha con `current.listen` y el backend usa `emit_to(label)` para búsquedas, arrastre nativo, rutas y archivos pedidos: un `listen` global recibiría eventos de otras ventanas (el smoke lo detecta). Preferencias compartidas: tras `saveCfg`/`memorySave` se difunde `fx:cfg-changed` y las demás ventanas recargan esa clave. Las transferencias son de toda la app: sólo la última ventana del explorador pregunta antes de cancelarlas. Si `main` ya no existe, lanzador/D-Bus usan la `explorer-N` más reciente o recrean `main`.
