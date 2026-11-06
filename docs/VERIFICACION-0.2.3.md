# Fluent Explorer 0.2.3 — 6 de noviembre de 2026

David aclaró que quiere conservar el formulario de conexión y quitar Share Name: escribir el servidor y sus credenciales, ver las carpetas compartidas y seleccionar una para montarla.

El diálogo ahora usa **Ver carpetas** como acción principal. Presenta los recursos devueltos por el servidor como botones con icono de carpeta; elegir uno lo monta, guarda el acceso sin contraseña y abre su contenido. No solicita el nombre del recurso. Se tradujeron los controles del diálogo al español y se añadió desplazamiento para ventanas pequeñas.

Cambiar servidor, puerto o credenciales descarta la lista anterior. Las respuestas pendientes también se descartan al editar o cerrar el diálogo. Los nombres remotos se escapan antes de mostrarlos. Una enumeración vacía o fallida no monta nada, y elegir otro recurso al reconectar no reemplaza un acceso guardado distinto.

## Verificación

- `npm test`: **68 pruebas Rust correctas** y comprobaciones frontend del flujo completo. Incluyen selección, nombres con caracteres HTML, fallos/vacíos, cambios de identidad, respuestas tardías, puerto y exclusión de contraseñas.
- **1 integración Samba aislada correcta**, con lectura/escritura de archivos sintéticos, autenticación y operaciones del core.
- **45 comprobaciones nativas correctas** en Tauri/WebKit: descubrimiento del NAS, ausencia de Share Name, contraseña incorrecta, listado autenticado de Samba, clic en carpeta que monta y abre, persistencia sin contraseña y cierre con sesión final. [Reporte](verificacion-0.2.3/smoke.json).
- `cargo check`, formato, compilación debug y release correctos. Binario distribuido sin arnés QA.
- Inspección visual del diálogo nativo en Xvfb a 1280×800. La ventana de Fluent es de 1180×680; todos los controles son alcanzables y la lista tiene desplazamiento.

El servidor Samba temporal sólo escuchó en loopback, dentro de un namespace. Al terminar quedaron desmontados/eliminados el fixture, sus procesos RPC y los paquetes extraídos; el puerto de prueba quedó libre. El montaje real del NAS se conservó. No se modificaron documentos ni credenciales personales.

![Selección de una carpeta del servidor de prueba](capturas-0.2.3/carpetas-red.png)

El descubrimiento sigue siendo mDNS local. Las demás capacidades y límites de red permanecen descritos en [0.2.2](VERIFICACION-0.2.2.md) y [0.2.0](VERIFICACION-0.2.0.md).
