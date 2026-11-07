# Tanatl 0.6.1 — SVG con DOCTYPE

Verificado el 2026-11-07 en IdeapadS81 (CachyOS, KDE/Wayland).

El SVG de Descargas fallaba en Tanatl 0.6.0 instalado con «XML with DTD detected». La declaración PUBLIC estándar de SVG 1.1 disparaba el rechazo de DTD del parser. PNG y JPG funcionaban.

El lector descarta solamente la declaración DOCTYPE del prólogo, respetando comillas, comentarios e instrucciones XML. No consulta su URL. Los subconjuntos internos y entidades siguen bloqueados; conserva los límites de bytes, nodos, profundidad y píxeles y los resolutores externos desactivados. usvg recibe el mismo documento ya validado, sin volver a analizarlo.

Validación:

- 117 pruebas Rust correctas y tres integraciones externas optativas omitidas; pruebas nuevas de PUBLIC/SYSTEM y bloqueo de entidades.
- Comprobaciones JavaScript, `cargo check --locked`, compilación debug y formato del módulo SVG correctos.
- 100 comprobaciones nativas Tauri/WebKit: SVG con DOCTYPE en el panel y en la vista grande, conversión para Fotos, regresiones PNG/PDF, foco, independencia de superficies, cierre real y guardado de sesión.
- Prueba de sólo lectura del SVG real de Descargas con `getThumb`, `imageBytes` y `quickPreview`: las tres correctas, usando caché/configuración temporales.

Evidencia sintética: [smoke.json](verificacion-0.6.1/smoke.json), [regression.json](verificacion-0.6.1/regression.json). No se versiona el archivo personal de Descargas.
