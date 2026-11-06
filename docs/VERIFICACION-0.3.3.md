# Confianza SSH en puerto 22 · 0.3.3 · 2026-11-06

David reportó un aviso de cambio de llave al conectar por SSHFS con una llave de usuario válida. El registro de Fluent contenía la misma clave pública que OpenSSH ya confiaba, pero con nombre `[host]:22`. OpenSSH busca `host` para el puerto estándar; el formato con corchetes corresponde a puertos diferentes. Por eso la integración previa en el puerto 2226 no detectó el problema.

La corrección guarda nombres compatibles con OpenSSH y agrega un alias canónico a registros antiguos del puerto 22, conservando exactamente la clave confiada. La migración es idempotente, conserva las demás entradas y bloquea conflictos entre registros antiguos y actuales. Las claves cambiadas siguen requiriendo investigación y no se sustituyen automáticamente.

- Reproducción real: OpenSSH estricto con el archivo anterior de Fluent rechazaba la identidad; con su archivo habitual autenticaba correctamente. El alias con la misma clave resolvió el error.
- Prueba de lectura con el backend real en el servidor indicado por David, puerto 22 y llave: migración de un registro antiguo dentro de configuración aislada, autenticación y listado SSHFS correctos. Se verificaron las entradas personal/raíz y se retiró el montaje temporal. No se modificaron archivos remotos.
- **78 pruebas core correctas**, incluidas búsquedas `ssh-keygen -F` para DNS/IPv4/IPv6, confianza nueva en 22, separación de puertos, idempotencia y conflictos. Suite ejecutada con `RUST_TEST_THREADS=1`: la ejecución paralela tuvo un fallo intermitente en la prueba TCP de loopback preexistente.
- Checker frontend/assets, Clippy del cambio, check Rust, debug/release y **46 comprobaciones nativas** correctos. Escritorio, iconos, sesión y cierre continúan funcionando.
- Release normal instalada y abierta en SistemasGR: **12,246,640 bytes**, SHA256 `8e9c7d0da520f68c60e09de4a03a2d644df26e8eb76fee63fbba20027b092035`, sin arnés QA. Instalación conserva preferencias, sesión final, conexiones, confianza SSH corregida y configuración XDG.

Evidencias: [smoke.json](verificacion-0.3.3/smoke.json) e [install.json](verificacion-0.3.3/install.json).
