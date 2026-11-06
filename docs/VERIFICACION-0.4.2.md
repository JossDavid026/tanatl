# Fluent Explorer 0.4.2 — dos vistas previas

Fecha: 2026-11-06. David aclaró que quería conservar la vista grande con Espacio y sumar el panel lateral tipo Windows. Las dos opciones están disponibles.

- **Espacio:** abre en grande el archivo seleccionado; otro Espacio o **Esc** cierra esa vista. Mantener la tecla pulsada no la cierra de inmediato.
- **Vista previa / Alt+P:** muestra u oculta el panel lateral derecho con detalles, conservando su preferencia entre sesiones.
- Cerrar la vista grande devuelve el foco y deja el panel lateral como estaba: mismo archivo, página PDF, imagen y visibilidad. También funciona si el panel estaba oculto.
- El menú contextual ofrece las dos acciones. La grande contiene el foco y bloquea los atajos de operaciones de archivos; la lateral permite seguir navegando.

Ambas superficies reutilizan el renderizado seguro de texto, imágenes y PDF. Una cola común limita las solicitudes y decodificaciones a una a la vez, con un pendiente por superficie. Cada una descarta sus respuestas obsoletas y libera sus propios bitmaps al cerrarse. La vista grande no realiza consultas de metadatos que no muestra.

## Verificación

- 106 pruebas core correctas, tres integraciones optativas omitidas.
- Checkers frontend correctos: ambos atajos, menú contextual, preferencia independiente, foco, Tab, Espacio repetido, PDFs independientes, cierre/reapertura con respuestas tardías, liberación de imágenes y ausencia de solicitudes concurrentes entre las dos vistas.
- **84 comprobaciones nativas correctas** en WebKit/Tauri, incluidos texto literal, imagen y PDF en ambas vistas, cierre grande con el panel visible/oculto, navegación y foco del lateral, bloqueo de Delete en modal y conservación exacta del canvas/página lateral. Se mantienen las pruebas de transferencias y del cierre real de Explorer/Photos.
- Cargo check y builds debug/release correctos. Release normal sin arnés QA.
- Revisión visual del modal sobre el panel lateral a 1180×680 y 800×500, usando sólo documentos sintéticos. No se repitieron conexiones SMB/SSHFS reales: no hay cambios en sus protocolos.

## Evidencia

[Resultados nativos](verificacion-0.4.2/smoke.json), [resumen de comprobaciones](verificacion-0.4.2/checks.json), [vista grande con lateral detrás](capturas-0.4.2/vista-grande.png) y [ventana mínima](capturas-0.4.2/vista-grande-800x500.png).

Instalación en SistemasGR mediante cierre normal, conservando sesión, preferencias, redes y confianza SSH. Código en Git y fuente sincronizada en completa; no se instala ni abre GUI allí.
