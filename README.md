# Tanatl · Rust + Tauri

**Tanatl** («canasta» en náhuatl) es el explorador de archivos de DVG OS. Hasta la 0.5 se llamó Fluent Explorer.

Gestor de archivos para Linux con la interfaz de Fluent Explorer, migrado progresivamente desde Electron a **Tauri 2 + Rust**. Conserva el diseño inspirado en Windows 11 y agrega temas **Claro, Oscuro y DVG OS** (carbón, carmín y oro).

Basado en [ssfahim/fluent-explorer](https://github.com/ssfahim/fluent-explorer), revisión `fdbed65`, versión original 1.10.2. Se conserva su licencia MIT y atribución. El original está marcado con el tag `upstream-electron-1.10.2`; su documentación está en [docs/UPSTREAM.md](docs/UPSTREAM.md).

## Red en la rama de desarrollo

En **Red → Añadir equipo**, elige el NAS detectado o escribe su dirección y pulsa **Abrir equipo**. Tanatl guarda un acceso por servidor y cuenta. En SMB, la raíz muestra los recursos compartidos como carpetas. Un doble clic monta y abre la elegida, y **Subir** vuelve al NAS. En SSHFS, Tanatl abre la raíz remota y respeta los permisos de tu usuario.

Dentro del NAS puedes hacer clic derecho sobre una subcarpeta y elegir **Anclar a Favoritos**. El botón **+** de Favoritos ancla la carpeta abierta. El acceso recuerda el equipo y la ruta. Arrastra archivos desde otro panel sobre una tarjeta de carpeta en Red o sobre una carpeta anclada para copiarlos. Tanatl conecta el recurso y muestra el progreso y los conflictos en **Transferencias**.

**Recordar contraseña** usa el llavero del escritorio mediante `secret-tool` (Arch: `libsecret`). La opción **Al iniciar mi sesión** vuelve a conectar las carpetas SMB visitadas o la raíz SSHFS. En **Red → Llaves SSH** puedes crear una llave Ed25519, copiar su parte pública para autorizarla en tu servidor y desbloquearla en el agente. La creación requiere un diálogo de OpenSSH como `ksshaskpass`.

### Sincronizar Google Drive y Nextcloud

La nube viene desactivada. Abre **Ajustes** en la barra inferior y marca **Activar Google Drive y Nextcloud**. En **Red → Nube**, usa **Conectar cuenta** para abrir el asistente de rclone, o **Actualizar cuentas** si ya la configuraste. Para Google Drive elige `drive`, indica tu cliente OAuth de escritorio y autoriza la cuenta en tu navegador. Para Nextcloud elige `webdav`, proveedor `nextcloud`, y usa la URL WebDAV que aparece en los ajustes de Archivos de Nextcloud y una contraseña de aplicación. Las credenciales las administra rclone. Tanatl guarda las rutas, el nombre de la cuenta y el historial de sincronización. Se probó con rclone 1.76. [Cómo crear un cliente OAuth para Google Drive](https://rclone.org/drive/#making-your-own-client-id).

Pulsa **Vincular carpeta**, navega hasta la subcarpeta remota y elige la carpeta local. **Sincronizar ahora** combina ambas. En la primera pasada, si rclone reemplaza una versión local, la guarda en **Opciones de sincronización → Copias iniciales**. En las siguientes, las eliminaciones se propagan y las ediciones simultáneas se conservan con nombres de conflicto cuando rclone detecta cambios en ambos lados. Google Docs, Hojas de cálculo, Presentaciones y accesos directos de Drive se consultan en la web.

Tras la primera sincronización, elige en **Ajustes → Sincronización automática** las carpetas que se actualizarán cada 15 minutos mientras Tanatl esté abierto. Al desactivar la nube se oculta la pestaña, las copias en curso pueden terminar y se conservan las carpetas vinculadas y sus horarios. **Desvincular carpeta** conserva tus archivos y las copias iniciales. Estas últimas se guardan dentro de `$XDG_CONFIG_HOME/tanatl/cloud/sync-*/copias-iniciales/` (por defecto bajo `~/.config`).


## Versión 0.6.1: vistas previas SVG

- Los SVG exportados con una declaración DOCTYPE estándar se muestran en miniaturas, Fotos, el panel lateral y la vista grande con Espacio. La declaración se descarta sin cargar recursos externos; entidades y DTD internas siguen desactivadas.

## Versión 0.6.0: ahora se llama Tanatl

- Ejecutable `tanatl`, aplicación `com.dvguzman.tanatl` (app_id/WM_CLASS y .desktop) y paquete `tanatl`, que reemplaza a `fluent-explorer`. El paquete conserva los comandos `fluent-explorer` y `fluent-explorer-tauri` y un .desktop oculto con el nombre viejo para atajos y docks existentes.
- Al iniciar, si solo existe `~/.config/fluent-explorer-tauri` (o la caché), se renombra a `~/.config/tanatl` y en su lugar queda un enlace, para que las rutas guardadas sigan valiendo. Si hay un montaje SSHFS activo dentro de la carpeta vieja, no se mueve y se sigue usando hasta que se desmonte.

## Versión 0.5.0

- **Deshacer (Ctrl+Z):** copias y movimientos de la cola, cambios de nombre y lotes. Historial de esta sesión (hasta 50 entradas), con verificación de contenido y conflictos. Una copia deshecha va a la papelera. Los reemplazos no se pueden deshacer y vacían el historial anterior.
- **Papelera:** lista, ubicación original, restauración de seleccionados y vaciado confirmado de los elementos mostrados. Los archivos nuevos que lleguen después no se eliminan por accidente.
- **Comprimidos:** menú contextual para crear ZIP/7z y extraer ZIP/7z/RAR mediante los diálogos de Ark. Requiere `ark`, `7zip` y `unrar`; crear RAR requiere además la herramienta opcional `rar` y su licencia.
- **Unidades externas:** detección por eventos de GIO, montaje/desmontaje con UDisks, sin forzar discos ocupados. Las transferencias del explorador bloquean estas acciones. No ofrece particiones del sistema ni desbloqueo de unidades cifradas.
- **Renombrado por lotes:** F2 con varios archivos, numeración o reemplazo literal, vista previa y conflictos antes de aplicar. Ante un fallo tardío se conservan los cambios completados en Deshacer.
- **Mostrar en carpeta:** interfaz `org.freedesktop.FileManager1`, con selección del archivo y propiedades. El paquete proporciona el servicio D-Bus; el servicio de usuario predeterminado tiene prioridad si hay varios exploradores instalados.

## Vistas previas (desde 0.4.2)

**Dos vistas previas disponibles:** **Espacio** abre el archivo seleccionado en grande y vuelve a cerrarlo; **Esc** también cierra esa vista. El botón **Vista previa** o **Alt+P** muestran u ocultan el panel lateral derecho con detalles. Cada vista conserva su propia página PDF y cerrar la grande deja el panel como estaba. [Comportamiento y verificación](docs/VERIFICACION-0.4.2.md).

El panel lateral cambia al seleccionar con clic o teclado, sigue el panel activo en la vista dividida y muestra nombre, tipo, tamaño, fechas, ubicación y permisos. PDF con páginas, imágenes y texto; resumen para varias selecciones. Su visibilidad se conserva entre sesiones. [Detalles del panel](docs/VERIFICACION-0.4.1.md).

**Transferencias con progreso y cancelación**, decisiones de colisión (Reemplazar/Omitir/Conservar ambos), estado y desconexión de SMB/SSHFS, **vista rápida con Espacio** para texto/imágenes/PDF y toda la interfaz en español. [Comportamiento, límites y verificación](docs/VERIFICACION-0.4.0.md).

Corrige el falso aviso de cambio de llave SSH al conectar en el puerto 22. Los registros anteriores se adaptan conservando exactamente la huella ya confiada. [Verificación](docs/VERIFICACION-0.3.3.md).

Los accesos rápidos usan las carpetas existentes y muestran su nombre real, como **Escritorio** y **Documentos**. Si XDG no define una carpeta válida, se buscan los nombres habituales en inglés y español; se omiten los accesos sin destino. [Verificación](docs/VERIFICACION-0.3.2.md).

**SSHFS (SSH/SFTP)** se suma al selector de protocolo. Introduce servidor, puerto y usuario; usa una contraseña o deja el campo vacío para tus llaves SSH. **Ver carpetas** muestra la carpeta personal, la raíz y las subcarpetas del usuario. Seleccionar una la monta y abre. La primera conexión solicita confirmar la huella del servidor; una llave cambiada bloquea la conexión. [Detalle y resultados](docs/VERIFICACION-0.3.0.md).

La conexión de red conserva el formulario de servidor y credenciales. **Ver carpetas** lista los recursos disponibles; elegir uno lo monta y abre directamente. Ya no se escribe Share Name. El diálogo está en español y las listas se descartan al cambiar de servidor o credenciales. [Detalle y resultados](docs/VERIFICACION-0.2.3.md).

Corrige el error `plugin:window|destroy not allowed by ACL` al cerrar Explorer o Photos. La prueba nativa verifica que ambas ventanas desaparezcan, que el proceso termine normalmente y que se conserve la última sesión. [Detalle y resultados](docs/VERIFICACION-0.2.1.md).

- Ventanas Explorer y Photos con backend Rust; sin Electron ni Node en ejecución.
- Navegación, pestañas, dos paneles, historial, vistas, ordenamiento y búsqueda recursiva cancelable.
- Crear carpetas, copiar, renombrar, mover dentro del mismo volumen o entre discos locales, papelera y borrado permanente con confirmación.
- Cola de copias y movimientos, cancelación/reintento y elección explícita ante colisiones; sin sobrescrituras silenciosas.
- Panel lateral con detalles y vista previa de texto, imágenes y PDF paginado mediante Poppler, sin interrumpir la navegación.
- Preferencias, temas, favoritos y sesión persistentes; guardado ordenado al cerrar.
- Miniaturas y fotos JPEG, PNG, WebP, BMP, ICO, TIFF y SVG seguro; GIF animados con límites explícitos.
- AVIF/HEIC/HEIF mediante ImageMagick 7 con libheif; miniaturas de vídeo mediante FFmpeg.
- Conexión SMB desde la app, listado de recursos, prueba de conexión y descubrimiento de servidores anunciados por mDNS. El llavero del escritorio puede recordar la contraseña de los equipos guardados.
- SSHFS real con contraseña, llaves predeterminadas o agente SSH; puerto configurable y confianza explícita por servidor.
- Arrastre de uno o varios archivos hacia otras aplicaciones, como copia, además del movimiento/copia entre paneles.
- Integración con aplicaciones/terminal del escritorio y carpetas de red ya montadas.

Las transferencias verifican contenido antes de retirar el origen y nunca sobrescriben silenciosamente. Las copias pueden avisar si el destino no conserva permisos, fechas o atributos; el movimiento entre volúmenes exige conservarlos. Por eso **copiar a SMB funciona, pero mover hacia GVfs puede fallar conservando el origen**. Los errores durante el retiro indican la ubicación recuperable. No se garantiza una instantánea atómica de carpetas que otros procesos estén modificando.

SVG admite un subconjunto sin scripts, recursos externos ni filtros. Los GIF que superan el presupuesto se muestran estáticos. El vídeo se abre con la aplicación del sistema; el visor integrado muestra imágenes. El montaje NFS desde la app y la validación física del arrastre con varios compositores Wayland siguen pendientes. El arrastre externo está probado con GTK/X11 y usa el evento físico GTK para Wayland.

## Desarrollo

Requiere Linux, Rust/Cargo y Node.js 22+ para las herramientas de compilación.

Arch/CachyOS:

```sh
sudo pacman -S --needed base-devel webkit2gtk-4.1
npm ci
npm start
```

Debian 13/Ubuntu compatibles:

```sh
sudo apt install build-essential pkg-config libwebkit2gtk-4.1-dev libgtk-3-dev libssl-dev
npm ci
npm start
```

`wl-clipboard` permite interoperar con el portapapeles de archivos en Wayland. Sin él, copiar/pegar dentro de la app sigue disponible. `xdg-utils`, `gio` y un terminal instalado atienden la apertura externa.

Dependencias opcionales en Arch/CachyOS: `gvfs`, `gvfs-smb` y `smbclient` para SMB; `avahi` para descubrimiento mDNS; `ffmpeg` para vídeo; `imagemagick` con libheif para AVIF/HEIF. En Debian: `gvfs-backends`, `gvfs-fuse`, `smbclient` y `avahi-utils`; para HEIF se requiere un ejecutable **`magick` de ImageMagick 7**. Sin alguna herramienta, la operación correspondiente informa el requisito. El descubrimiento sólo encuentra servidores que se anuncian; siempre se puede escribir un nombre o IP.

La vista rápida de PDF requiere `pdfinfo` y `pdftoppm` (Arch: `poppler`; Debian: `poppler-utils`). No requiere navegador externo ni conexión a Internet.

SSHFS requiere `sshfs`, OpenSSH y `fusermount3` (Arch: `openssh`/`fuse3`; Debian: `openssh-client`/`fuse3`), y que el servidor permita SFTP. Usa conexión directa al host/IP; no interpreta alias, `ProxyJump` ni opciones de `~/.ssh/config`. Las llaves con frase de acceso deben estar cargadas en el agente SSH. Las huellas se guardan en un archivo privado de Fluent, independiente de `~/.ssh/known_hosts`. Los montajes permanecen disponibles al cerrar Explorer y se reutilizan al abrirlo.

```sh
npm test
npm run build:debug
npm run test:smoke
npm run build
```

`python3 scripts/test-native-drag.py` comprueba el arrastre físico entre dos aplicaciones dentro de Xvfb (requiere Xvfb, libXtst y python-gobject). La prueba SMB aislada y sus requisitos se describen en [la verificación de 0.2.0](docs/VERIFICACION-0.2.0.md).

El ejecutable optimizado queda en `src-tauri/target/release/fluent-explorer-tauri`. La compilación habitual no incluye el arnés de pruebas.

Para agregarlo al menú del usuario: `python3 scripts/install-local.py`. La primera instalación selecciona DVG OS; las preferencias existentes se conservan.

Para medir la interfaz real con archivos temporales:

```sh
cargo build --release --features qa --manifest-path src-tauri/Cargo.toml
python3 scripts/capture-performance.py --binary src-tauri/target/release/fluent-explorer-tauri
```

Las capturas usan Spectacle en KDE o Grim en Hyprland. `--source /carpeta/con/png` permite utilizar copias de imágenes de muestra; los originales no se modifican. Las evidencias se escriben en `.artifacts/`, fuera de Git. Volver a compilar sin `--features qa` para distribuir.

## Organización

| Ruta | Función |
| --- | --- |
| `frontend/` | Interfaz, puente Tauri, diálogos y temas |
| `crates/explorer-core/` | Archivos, persistencia, miniaturas, búsquedas y métricas |
| `src-tauri/` | Aplicación, ventanas y permisos |
| `tests/`, `scripts/` | Verificación nativa, capturas y mediciones |
| Archivos Electron en raíz | Referencia original; excluidos del ejecutable Tauri |

Configuración en `$XDG_CONFIG_HOME/fluent-explorer-tauri` (normalmente `~/.config/fluent-explorer-tauri`) y caché en `$XDG_CACHE_HOME/fluent-explorer-tauri`. No reutiliza configuraciones del original automáticamente.

La política de contenido conserva hashes/nonces de Tauri para los bloques de scripts/estilos y permite los atributos de eventos/estilos heredados. No permite contenido remoto, iframes ni navegación externa dentro de las ventanas. Las pruebas nativas comprueban clics reales y estilos calculados; una llamada directa a una función JavaScript no detecta un bloqueo de CSP.

## Continuidad entre equipos

- Git privado: `git@git.dvguzman.com:DavidGC026/fluent-explorer-tauri.git`.
- **completa:** `/srv/projects/Personales/fluent-explorer-tauri`.
- **IdeapadS81:** `/home/david/Proyectos/fluent-explorer`.
- **SistemasGR:** `/home/david/Proyectos/fluent-explorer`.

Desde otra laptop: clonar el repo, instalar dependencias y ejecutar `npm ci`. Los archivos de bloqueo de npm/Cargo están versionados. Los binarios deben compilarse para las bibliotecas de cada distribución.

## Capturas y mediciones

[Resultados del 6 de noviembre de 2026](docs/VERIFICACION.md): 30 pruebas Rust, 24 comprobaciones nativas, capturas individuales y consumo del proceso completo, incluido WebKit.

[Continuación 0.2.0 del 6 de noviembre de 2026](docs/VERIFICACION-0.2.0.md): operaciones entre discos, SMB, formatos, arrastre y mediciones.

[Corrección 0.2.1 del 6 de noviembre de 2026](docs/VERIFICACION-0.2.1.md): cierre de ventanas y persistencia final de la sesión.

[Corrección 0.2.2 del 6 de noviembre de 2026](docs/VERIFICACION-0.2.2.md): descubrimiento real de SMB, selección de servidores y errores independientes del idioma.

[Conexión 0.2.3 del 6 de noviembre de 2026](docs/VERIFICACION-0.2.3.md): selección de carpetas compartidas desde el mismo formulario, captura y prueba de montaje real.

[SSHFS 0.3.0 del 6 de noviembre de 2026](docs/VERIFICACION-0.3.0.md): autenticación con contraseña/llaves, identidad del servidor y selección de carpetas remotas.

![Fluent Explorer con el tema DVG OS y dos paneles](docs/capturas/01-dvg.png)

### Assets dvguzman (0.3.1)

La identidad carmín/oro usa 26 SVG locales para carpetas, tipos de archivo y dispositivos, más la marca de la aplicación. Explorer y Photos comparten controles vectoriales que heredan el color del tema. Las carpetas especiales reconocen nombres en español e inglés. Se conserva la geometría de Windows 11 y la carga de miniaturas reales.

Los originales editables están en `frontend/assets/dvg/` y `frontend/assets/brand/`; `frontend/icons.js` selecciona únicamente rutas fijas para que los nombres de archivos nunca se conviertan en URLs ni HTML. `node scripts/check-assets.mjs` comprueba categorías y entradas hostiles. `python3 scripts/render-brand-icons.py` regenera el SVG del lanzador y los cuatro PNG RGBA de Tauri mediante ImageMagick.
