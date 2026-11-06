# Acceso a Escritorio · 0.3.2 · 2026-11-06

David reportó que el acceso **Desktop** apuntaba a una carpeta inexistente; la carpeta real de SistemasGR es `~/Escritorio`. `XDG_DESKTOP_DIR="$HOME/"` desactiva la entrada XDG, y el respaldo anterior construía `~/Desktop` sin comprobarlo.

Ahora los accesos rápidos priorizan rutas XDG existentes, buscan los nombres habituales en inglés/español cuando no hay una ruta válida y omiten entradas sin destino. La barra lateral muestra el nombre real de la carpeta, escapado como texto. No se cambia `user-dirs.dirs`, se crean carpetas ni se renombran archivos. Los homes de prueba no toman rutas de las carpetas personales del sistema.

- **75 pruebas core** y comprobaciones de frontend/assets correctas.
- **46 comprobaciones nativas** con archivos temporales: se crea únicamente `Escritorio`, se verifica el destino y se pulsa su acceso lateral para abrir el archivo de prueba. También pasan iconos, temas, operaciones, Photos y el cierre real con sesión final.
- `cargo check --locked`, compilación debug y release correctos; diferencias sin errores de formato.
- Release normal instalada y abierta en Wayland. Barra lateral **Escritorio**, **Documentos**, **Descargas**, **Música**, **Imágenes** y **Vídeos** confirmada visualmente. Preferencias, sesión final, conexiones guardadas y configuración XDG conservadas al instalar.
- **12,244,256 bytes**, SHA256 `3697d8a9fa6c07ef5e013acbf4c637ed396fd7c4e7e9295282edca4b252d8b2a`. Binario instalado idéntico al compilado y sin arnés QA.

Se conservan SSHFS de 0.3.0 y los assets dvguzman de 0.3.1. Evidencia: [smoke.json](verificacion-0.3.2/smoke.json) e [install.json](verificacion-0.3.2/install.json). La captura del home personal usada para verificar la instalación no se publica en Git.
