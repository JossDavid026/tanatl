# Fluent Explorer 0.4.0 — transferencias, red y vista rápida

Fecha: 2026-11-06. Equipo de desarrollo y prueba nativa: SistemasGR.

David aprobó cinco mejoras para usar el explorador a diario: transferencias visibles, gestión de conexiones, decisiones ante colisiones, vista rápida y español en toda la interfaz. Se conserva el diseño DVG y el formulario de servidor → Ver carpetas → seleccionar.

## Comportamiento

- **Transferencias:** copiar, pegar, cortar y arrastrar dentro del explorador usan una cola serial. El panel muestra porcentaje, bytes, velocidad, tiempo estimado, archivo actual y fase de verificación. Se puede ocultar mientras continúa el trabajo. Cancelar descarta el elemento incompleto; reintentar procesa sólo elementos pendientes. Los movimientos dentro del mismo sistema de archivos conservan el renombrado atómico.
- **Colisiones:** se muestran ruta, tamaño y fecha de origen/destino. Conservar ambos crea un nombre alternativo; Omitir deja el destino intacto; Reemplazar exige una decisión explícita. En carpetas, reemplazar sustituye el árbol completo, sin mezclar contenidos. Aplicar a los demás sólo afecta esa transferencia. Copiar en la propia carpeta permite conservar ambos u omitir y nunca reemplazar el propio origen.
- **Red:** la barra lateral distingue conectado, desconectado y estado sin comprobar. Abrir reutiliza sólo un montaje real; Conectar vuelve al flujo de credenciales. Desconectar desmonta SMB de GVfs o SSHFS administrado por Fluent sin forzar montajes ocupados. Quitar acceso elimina únicamente el marcador. Los montajes del sistema aparecen, pero se gestionan desde su herramienta original.
- **Vista rápida:** seleccionar un archivo y pulsar Espacio abre texto, imágenes o PDF. PDF tiene paginación y flechas. Escape/Espacio cierran y restituyen el foco. También hay Vista rápida en el menú contextual y un botón para abrir con la aplicación del sistema.
- **Español:** Explorer, Fotos, diálogos, menús, estados, etiquetas y mensajes propios del backend. Los nombres reales de carpetas/archivos y los diagnósticos originales del sistema se conservan.

## Decisiones de integridad y recursos

`TransferManager` pertenece a cada `ExplorerCore`; admite hasta 32 trabajos pendientes, 64 en historial y 1000 orígenes por trabajo. No guarda la cola en disco. La interfaz consulta cada 500 ms sólo durante trabajos activos y actualiza el progreso sin recrear continuamente los controles. El panel no bloquea la navegación. Cerrar con trabajo pendiente permite volver o cancelar y esperar la limpieza antes de guardar la última sesión.

Copias y movimientos entre dispositivos usan staging, verificación de contenido/metadatos y publicación atómica. La decisión de reemplazo se vincula a la identidad y contenido del destino: un cambio concurrente bloquea la sustitución o restaura/conserva los datos para recuperación. Después del punto de publicación, el elemento termina su confirmación antes de aceptar una cancelación. Los fallos posteriores a publicación conservan el resultado para que un reintento no duplique archivos. No se garantiza una instantánea transaccional de carpetas modificadas por otros programas.

Los montajes y admisión de transferencias comparten un bloqueo para impedir desmontar un recurso usado por la cola. El estado de red procede de tablas locales de montajes: indica montaje disponible, no una prueba de disponibilidad del servidor. No envía contraseñas ni reconecta en segundo plano. Si no se puede leer el estado, se muestra sin comprobar en vez de asumir desconectado.

La vista rápida muestra texto UTF-8 literal hasta 256 KiB. PDF usa `pdfinfo`/`pdftoppm` (paquetes Poppler) con snapshot temporal de hasta 64 MiB, páginas hasta 1600 px, memoria/proceso hasta 512 MiB, salida hasta 16 MiB y plazos de 4/8 segundos. Rechaza archivos especiales, limita procesos y descarta respuestas obsoletas. No ejecuta HTML ni habilita iframes/contenido remoto. Las imágenes usan el decodificador acotado existente. Sin Poppler se muestra el requisito y permanece la apertura externa.

## Verificación

Resultado: **106 pruebas Rust correctas (3 integraciones optativas omitidas por defecto), 86 comprobaciones nativas y comprobaciones JavaScript correctas**. El ciclo real SMB/SSHFS se ejecutó por separado y también dentro del smoke nativo. Clippy no reporta avisos.

La evidencia final está en `docs/verificacion-0.4.0/`. Las pruebas sólo escribieron en fixtures temporales; los servidores Samba/SFTP escucharon en loopback, en espacios de nombres aislados. Se conservaron los montajes personales existentes.

- Pruebas Rust: colas, cancelación, reintento parcial, colisiones, reemplazo de árboles, carreras de destino, renombrado local, movimiento entre dispositivos, guardias de desmontaje, límites de vista rápida y traducciones.
- JavaScript: API, rutas de pegado/arrastre, portapapeles parcial, foco, texto hostil, peticiones obsoletas, paginación, botones de conflicto, estado de montajes, sondeo sin trabajo y cierre coordinado.
- Ventana nativa WebKit/Tauri: controles reales bajo CSP, vista previa de texto/imagen/PDF, conflictos y reintento, idiomas, cierre natural de Fotos/Explorer y sesión final.
- Ciclo real SMB/SSHFS: montar, leer, estado, supervivencia al recrear el core, rechazar rutas no administradas, desconectar, reconectar y conservar montajes ocupados.
- Compilaciones debug/release y Clippy; instalación por usuario conservando preferencias, sesión, huellas SSH y rutas XDG. Fuente y build de completa sincronizados; no se abre allí una aplicación gráfica.

## Límites

La cola es de la sesión actual; no reanuda automáticamente después de un cierre forzado. La copia hacia GVfs admite avisos de metadatos; mover entre dispositivos exige preservarlos y puede fallar conservando el origen. Un reemplazo que el sistema de archivos no puede realizar atómicamente falla explícitamente. No se agregaron NFS interno, vídeo integrado ni guardado de contraseñas.

## Capturas con archivos sintéticos

![Transferencias y decisión de colisión](capturas-0.4.0/transfer-panel.png)

![Vista rápida de PDF](capturas-0.4.0/quick-preview.png)
