# Fluent Explorer 0.2.0 — 6 de noviembre de 2026

Continuación de la migración Rust/Tauri, realizada en **SistemasGR**. Conserva la interfaz y los temas de 0.1.0. Código de origen MIT y atribución preservados.

## Funciones y comportamiento

- **Mover entre discos locales:** copia a staging privado, compara SHA256 y estructura, publica sin sobrescribir y sólo después retira el origen. Preserva enlaces, fechas, permisos y atributos. Se probaron transferencias reales entre `/tmp` y `/dev/shm`, colisiones y fallos durante copia/publicación/retiro. Los errores pueden dejar una copia verificada y una ubicación recuperable; el mensaje lo indica. No es una instantánea transaccional frente a escritores externos.
- **Copiar:** destino propiedad del usuario receptor; preservación de metadatos como mejor esfuerzo, con aviso visible cuando no se pueden conservar. Mantiene verificación de bytes y estructura. No necesita privilegios para copiar archivos legibles propiedad de root. Copias reales hacia GVfs/SMB verificadas.
- **Borrado permanente:** confirmación explícita tanto en menú contextual como con Shift+Delete; cancelación no llama al backend. Protege raíces, puntos de montaje, pseudoFS y configuración. Borra enlaces sin seguirlos; comunica borrados parciales. Las entradas que fallan permanecen seleccionadas.
- **SMB:** formulario operativo, lista de recursos, conexión GIO/GVfs, prueba TCP445 y descubrimiento de anuncios mDNS. La autenticación viaja por memoria o stdin (`PASSWD_FD`); no por argv, archivos ni logs. `PasswordSave::Never`. Preferencias con lista permitida de campos; al cargar configuración antigua se eliminan contraseñas. Reconectar solicita la contraseña si hace falta.
- **Arrastre externo:** GTK publica `text/uri-list`, copia uno o varios archivos y conserva los originales. Las rutas usan codificación URI. Preparaciones tardías se invalidan por generación de gesto; soltar, cancelar y destruir la ventana las descartan. El evento de movimiento físico inicia el arrastre, conservando el contexto de entrada Wayland.
- **Multimedia:** BMP, ICO, TIFF y SVG seguro; AVIF/HEIC/HEIF con ImageMagick 7/libheif; miniaturas de vídeo con FFmpeg y GIF animados acotados. Caché verificada por SHA256. Salir del visor libera bitmap/GIF y descarta respuestas de decodificación pendientes.

## Límites comprobados

- Los movimientos EXDEV hacia GVfs fallan conservando el origen si el destino no admite preservar exactamente los metadatos. **Copiar a SMB sí funciona**, con avisos sobre atributos. No se degrada un movimiento a una copia seguida de borrado sin verificación.
- No se atraviesan submontajes ni se transfieren dispositivos/FIFO como archivos ordinarios. No existe cancelación pública de transferencias; las pruebas de interrupción son inyecciones controladas.
- La búsqueda de servidores encuentra anuncios mDNS, no todos los equipos de la LAN. Sin Avahi/daemon hay mensaje útil y se puede escribir host/IP. El montaje NFS desde el formulario sigue pendiente.
- Arrastre físico de varios archivos probado entre Tauri y otra aplicación GTK con **X11/Xvfb/XTest**. La aplicación y el resto de las pruebas también se ejecutaron en Hyprland/Wayland, pero falta validar físicamente el arrastre externo en distintos compositores Wayland.
- SVG: máximo 2 MiB, 20 000 nodos y profundidad 64; sin scripts/eventos, recursos externos, `foreignObject`, `image`, `use`, filtros o animación. Rasterización local.
- GIF animado: máximo 512 px por lado, 120 fotogramas, 8 millones de píxeles acumulados, 8 MiB de entrada/salida, hasta 25 fps. Si no cumple, el visor muestra una vista estática.
- Vídeo: miniatura del primer fotograma, que puede ser negro. Reproducción con la aplicación externa del sistema.
- HEIF/AVIF: requiere `magick` de ImageMagick 7 con libheif. Se comprobaron orientación y transparencia sobre blanco. Imágenes que exceden presupuestos se rechazan con mensaje.
- Decodificadores externos: un hilo, límite de tiempo (4 s para inspección y 8 s para decodificación), salida acotada y 768 MiB máximos de espacio de direcciones; ImageMagick limita memoria a 256 MiB y desactiva cachés de mapa/disco. Los originales nunca se modifican.

## Verificación

- `npm test`: **65 pruebas Rust correctas**, más comprobaciones frontend. La prueba Samba que requiere servidor se omite en esta ejecución general y se ejecuta por separado.
- `cargo test --manifest-path src-tauri/Cargo.toml native_drag::tests`: **3 pruebas correctas**, incluidas las carreras de preparación/cancelación y codificación de rutas.
- Prueba Samba aislada: **1 prueba correcta** con autenticación válida/inválida, recurso inexistente, montaje, lectura/escritura, copia de árbol con hardlinks, colisiones y borrado permanente de fixtures.
- `cargo check`, `npm run build:debug`, compilación optimizada y Clippy con `-D warnings`: correctos.
- Ventana real Tauri/WebKit: **36 comprobaciones correctas**; clics bajo CSP, temas, archivos, SVG, vídeo, SMB, diálogos de cancelación/borrado, búsqueda, sesión y Photos. Photos decodifica GIF, comprueba liberación al volver a galería y recuperación tras imagen corrupta.
- `scripts/test-native-drag.py`: eventos físicos XTest en un Xvfb aislado; aplicación receptora GTK separada recibe dos archivos, incluidos espacios, `#` y `ñ`; contenido y originales comprobados.
- Se usaron exclusivamente archivos y credenciales sintéticos. No se modificaron documentos personales ni se instalaron servicios Samba. Las pruebas que montan/desmontan el mismo fixture SMB se ejecutan **en secuencia**.

El arnés sólo existe en debug o con `--features qa`. La distribución se compila de nuevo sin ese feature.

## Repetir la prueba SMB

Requiere Samba, GIO/GVfs SMB/FUSE y namespaces de usuario sin privilegios. El servidor escucha únicamente en loopback y usa directorios temporales. No usar recursos ni contraseñas reales.

```sh
python3 crates/explorer-core/tests/smb_fixture.py --port 1446
```

Si Samba no está instalado se puede pasar `--samba-root /directorio/con/paquetes/extraidos` con paquetes de Samba y smbclient coincidentes. En otra terminal:

```sh
FLUENT_SMB_FIXTURE_PORT=1446 cargo test --manifest-path crates/explorer-core/Cargo.toml isolated_samba_authentication_mount_and_file_roundtrip -- --ignored --nocapture
FLUENT_SMB_FIXTURE_PORT=1446 npm run test:smoke
```

Finalizar el servidor con Ctrl+C limpia sus procesos y temporales. Desmontar el fixture tras el smoke, que deja la conexión abierta hasta el cierre de la sesión GVfs.

## Consumo en SistemasGR

Intel Core Ultra 7 265, Hyprland/Wayland y WebKitGTK 2.54.2. Binario optimizado con el arnés QA. PSS suma todo el árbol de procesos y reparte memoria compartida; 100 % de CPU equivale a un núcleo. Se usaron 72 PNG sintéticos de 1600×1000, no fotografías personales. No son una comparación directa con la medición anterior de la IdeaPad.

| Escenario | PSS medio | CPU media de un núcleo |
| --- | ---: | ---: |
| Vista clara sencilla | 241.6 MiB | 0.12 % |
| DVG, dos paneles | 260.0 MiB | 1.06 % |
| Carpeta de imágenes, reposo posterior | 253.3 MiB | 1.12 % |
| Desplazamiento de imágenes | 255.2 MiB | 5.98 % |
| Explorer y Photos | 348.5 MiB | 1.22 % |

Pico PSS de Explorer+Photos: 352.6 MiB. El RSS sumado es mayor por páginas compartidas; ambos valores y todas las muestras están en [performance.json](verificacion-0.2.0/performance.json). También se conservan [los resultados nativos](verificacion-0.2.0/smoke.json) y [la transferencia entre aplicaciones](verificacion-0.2.0/native-drag.json).

![DVG con dos paneles y archivos sintéticos](capturas-0.2.0/01-dvg.png)

![Photos con imagen sintética](capturas-0.2.0/04-fotos-dvg.png)

## Fuentes técnicas

Integración según las APIs primarias de [GTK para iniciar un arrastre](https://docs.gtk.org/gtk3/method.Widget.drag_begin_with_coordinates.html), [GIO para montar volúmenes](https://docs.gtk.org/gio/method.File.mount_enclosing_volume.html), [política de contraseñas GIO](https://docs.gtk.org/gio/method.MountOperation.set_password_save.html), [smbclient](https://www.samba.org/samba/docs/current/man-html/smbclient.1.html), [formatos ImageMagick](https://imagemagick.org/formats/) y [resolución de imágenes SVG](https://docs.rs/usvg/0.45.1/usvg/struct.ImageHrefResolver.html).
