# Fluent Explorer · Rust + Tauri

Gestor de archivos para Linux con la interfaz de Fluent Explorer, migrado progresivamente desde Electron a **Tauri 2 + Rust**. Conserva el diseño inspirado en Windows 11 y agrega temas **Claro, Oscuro y DVG OS** (carbón, carmín y oro).

Basado en [ssfahim/fluent-explorer](https://github.com/ssfahim/fluent-explorer), revisión `fdbed65`, versión original 1.10.2. Se conserva su licencia MIT y atribución. El original está marcado con el tag `upstream-electron-1.10.2`; su documentación está en [docs/UPSTREAM.md](docs/UPSTREAM.md).

## Primera etapa

- Ventanas Explorer y Photos con backend Rust; sin Electron ni Node en ejecución.
- Navegación, pestañas, dos paneles, historial, vistas, ordenamiento y búsqueda recursiva cancelable.
- Crear carpetas, copiar, renombrar, mover dentro del mismo volumen y enviar a la papelera.
- Copias con nombre alternativo ante colisiones; renombrado/movimiento sin sobrescribir.
- Preferencias, temas, favoritos y sesión persistentes; guardado ordenado al cerrar.
- Miniaturas y fotos JPEG, PNG, WebP y primer fotograma de GIF. Imágenes grandes con límites explícitos.
- Integración con aplicaciones/terminal del escritorio y carpetas de red ya montadas.

Todavía pendientes: montaje/descubrimiento SMB desde la app, arrastre hacia otras aplicaciones, movimiento entre volúmenes, borrado permanente, miniaturas de vídeo, GIF animado y formatos adicionales (SVG, HEIC, TIFF…). Los controles pendientes explican su estado. Los errores de operaciones se muestran y conservan el origen.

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

```sh
npm test
npm run build:debug
npm run test:smoke
npm run build
```

El ejecutable optimizado queda en `src-tauri/target/release/fluent-explorer-tauri`. La compilación habitual no incluye el arnés de pruebas.

Para agregarlo al menú del usuario: `python3 scripts/install-local.py`. La primera instalación selecciona DVG OS; las preferencias existentes se conservan.

Para medir la interfaz real con archivos temporales:

```sh
cargo build --release --features qa --manifest-path src-tauri/Cargo.toml
python3 scripts/capture-performance.py --binary src-tauri/target/release/fluent-explorer-tauri
```

Las capturas usan Spectacle en KDE. `--source /carpeta/con/png` permite utilizar copias de imágenes de muestra; los originales no se modifican. Las evidencias se escriben en `.artifacts/`, fuera de Git. Volver a compilar sin `--features qa` para distribuir.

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

Desde otra laptop: clonar el repo, instalar dependencias y ejecutar `npm ci`. Los archivos de bloqueo de npm/Cargo están versionados. Los binarios deben compilarse para las bibliotecas de cada distribución.

## Capturas y mediciones

[Resultados del 6 de noviembre de 2026](docs/VERIFICACION.md): 30 pruebas Rust, 24 comprobaciones nativas, capturas individuales y consumo del proceso completo, incluido WebKit.

![Fluent Explorer con el tema DVG OS y dos paneles](docs/capturas/01-dvg.png)
