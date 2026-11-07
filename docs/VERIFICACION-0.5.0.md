# Fluent Explorer 0.5.0

Verificado el 2026-11-06 en IdeapadS81 (CachyOS, Plasma Wayland) y compilado también en completa (Debian).

- 111 pruebas Rust correctas; tres integraciones de red requieren fixtures externos y permanecen ignoradas en la ejecución normal.
- Comprobaciones de JavaScript, puente nativo, nombres no confiables y vistas previas correctas.
- `cargo check` y `npm run build:debug` correctos en completa.
- 98 comprobaciones de la ventana real Tauri/WebKit correctas. Incluyen el nuevo ciclo de renombrar/deshacer, lote con vista previa/deshacer, copiar/deshacer, listar/restaurar/vaciar una selección de la papelera y mostrar un archivo seleccionado. [Resultado completo](verificacion-0.5.0/smoke.json).
- Ark creó un ZIP de prueba y extrajo un RAR del corpus público de libarchive; `unrar t` validó el archivo. La prueba usa archivos temporales, sin documentos personales.
- La enumeración USB se prueba con inventario sintético: incluye volúmenes externos y excluye particiones del sistema. Sin USB físico conectado para probar montaje real en esta sesión.

## Límites explícitos

El historial de Deshacer vive en memoria durante la sesión y conserva hasta 50 entradas. Comprueba la identidad, contenido y atributos de los destinos; un archivo modificado o un nombre ocupado bloquea la reversión. Los reemplazos no son reversibles y limpian el historial anterior. Las transferencias con varios archivos se deshacen por archivo, en orden inverso. Renombrar un lote sí forma una entrada completa. Un fallo tardío conserva los cambios terminados para poder deshacerlos.

ZIP/7z/RAR usa los diálogos nativos de Ark, incluidos destino, contraseñas y conflictos. Se incluye extracción RAR; crear RAR requiere el ejecutable opcional `rar` y su licencia. No se guardan contraseñas de archivos comprimidos en Fluent.

El servicio FileManager1 acepta archivos locales y carpetas montadas. El servicio D-Bus de usuario tiene prioridad cuando hay varios gestores instalados. La selección respeta el nombre literal del archivo.
