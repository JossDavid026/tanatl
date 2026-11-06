# Fluent Explorer 0.2.1 — 6 de noviembre de 2026

Al pulsar cerrar en 0.2.0, Explorer mostraba `Command plugin:window|destroy not allowed by ACL` y la ventana permanecía abierta. Photos tenía el mismo problema.

El SDK de Tauri llama a `destroy()` después de aceptar un evento `onCloseRequested`. La capacidad local permitía `close`, pero faltaba `core:window:allow-destroy`. Se agrega ese permiso a las ventanas ya autorizadas: `main` y `photos-*`. Se conserva el guardado de sesión antes de cerrar y no cambia el acceso a contenido remoto. Véase [la referencia oficial de permisos de Tauri](https://v2.tauri.app/reference/acl/core-permissions/).

La prueba anterior informaba que Photos había decodificado la imagen y luego terminaba la aplicación con `app.exit`, sin comprobar que la ventana hubiera cerrado. El nuevo smoke pulsa los botones de la barra de título y espera la desaparición real de Photos. Después escribe una sesión deliberadamente obsoleta, cierra Explorer, exige que el proceso termine con código 0 y comprueba que el archivo de sesión contenga las pestañas actuales.

## Verificación en SistemasGR

- Antes de agregar el permiso, la prueba nueva falló en `Photos close button actually destroys its window`, reproduciendo el error.
- Después: **35 comprobaciones nativas correctas** en Tauri/WebKit y Hyprland/Wayland, incluidas las tres de cierre y persistencia. [Reporte](verificacion-0.2.1/smoke.json).
- `npm test`: **65 pruebas Rust correctas** y comprobaciones frontend; la integración Samba queda omitida porque esta ejecución no levanta su servidor.
- `cargo check --manifest-path src-tauri/Cargo.toml`, `cargo fmt --check`, compilación debug y compilación optimizada correctos.
- Archivos, imágenes y sesión de prueba en directorios temporales. No se usaron documentos personales.

La instancia 0.2.0 que David reportó quedó cerrada a petición suya. La instalación 0.2.1 requiere el binario recompilado; reemplazar el archivo no modifica los permisos de un proceso anterior que siga en ejecución.

Los resultados SMB, arrastre y consumo de 0.2.0 permanecen en [su informe](VERIFICACION-0.2.0.md); no se repitieron para este cambio de permisos.
