# Fluent Explorer 0.4.1 — panel lateral de vista previa

Fecha: 2026-11-06. Host de instalación y pruebas nativas: SistemasGR.

## Comportamiento

La vista previa aparece a la derecha, junto al explorador. Permanece abierta al navegar y cambia con la selección del panel activo, incluso usando flechas, pestañas o la vista dividida. No es un diálogo y no atrapa el foco.

- **Vista previa**, **Espacio** y **Alt+P** muestran u ocultan el panel. **Esc** y el botón de cierre también lo ocultan. Espacio sobre un control conserva su acción normal.
- Nombre, tipo, tamaño del archivo, creación, modificación, ubicación y permisos. Una carpeta no provoca un cálculo recursivo de tamaño. Varias selecciones muestran un resumen; sin selección se invita a elegir un archivo.
- Texto literal, imágenes y PDF paginado. **Abrir archivo** usa la aplicación del sistema y conserva el panel.
- Cambiar la selección descarta resultados anteriores y libera el canvas. Repetir la misma selección no vuelve a cargar el archivo ni reinicia su página PDF.
- El panel aparece inicialmente en esta versión. Después conserva la preferencia elegida; las escrituras se ordenan y el cierre espera a que terminen.

Se mantienen los límites de lectura y renderizado de [0.4.0](VERIFICACION-0.4.0.md). Los formatos sin vista previa conservan sus detalles y apertura externa. Las fechas no disponibles se indican como tales; el tamaño de la miniatura no se presenta como dimensiones originales.

## Validación

- **106 pruebas Rust correctas**, tres integraciones optativas omitidas, sin cambios funcionales en el backend.
- Checkers de frontend: selección por clic/teclado y menú contextual, foco no modal, texto seguro, respuestas de preview/stat obsoletas, cola de previews, liberación de bitmaps, páginas PDF, selección vacía/múltiple/carpetas y escritura ordenada de preferencias.
- **73 comprobaciones nativas correctas** en WebKit/Tauri con archivos temporales. Incluyen botón real, geometría lateral, actualización al seleccionar, navegación con panel abierto, cambio de foco entre paneles, PDF de dos páginas, detalles y persistencia. Conservan pruebas de transferencias/conflictos, guardia de cierre, Photos y guardado final de sesión.
- Cargo check y compilaciones debug/release correctos. La release habitual excluye el arnés QA.
- Revisión visual en DVG OS, claro y oscuro a 1180×680; ventana mínima de 800×500. Desplazamiento independiente para los detalles que no caben.

No se repitieron las integraciones contra servidores SMB/SSHFS de 0.4.0: este cambio afecta al panel y sus preferencias, sin modificar protocolos o montajes.

## Evidencias

- [Smoke nativo](verificacion-0.4.1/smoke.json).
- [Panel DVG OS](capturas-0.4.1/panel-dvg.png), [claro](capturas-0.4.1/panel-claro.png), [oscuro](capturas-0.4.1/panel-oscuro.png) y [ventana mínima](capturas-0.4.1/panel-800x500.png).

Las capturas contienen sólo archivos sintéticos. Instalación en la ruta y menú habituales de SistemasGR, conservando sesión, redes y confianza SSH. Fuente guardada en Git y sincronizada en completa; no se instala ni abre la aplicación gráfica allí.
