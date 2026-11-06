# SSHFS · 0.3.0 · 2026-11-06

El selector de conexiones ofrece **SMB/CIFS** y **SSHFS (SSH/SFTP)**. Se conserva el formulario elegido por David: servidor, credenciales, **Ver carpetas** y selección directa para montar/abrir. SSHFS usa puerto 22 de forma predeterminada, admite otro puerto y oculta los controles exclusivos de SMB.

La lista SSH incluye **Carpeta personal**, **Raíz del servidor** y hasta 256 subcarpetas inmediatas del usuario. Las rutas se pasan como argumentos, nunca como comandos del shell. Los nombres se escapan en la interfaz y las respuestas antiguas se descartan al cambiar la conexión.

## Verificación

- `npm test`: **75 pruebas core correctas** y checker frontend. Tres integraciones optativas permanecen ignoradas en la ejecución ordinaria.
- Integración SSHFS contra servidor OpenSSH/SFTP aislado en loopback: primera huella sin confianza, confirmación del token exacto una sola vez, autenticación, contraseña incorrecta, listado, montaje, escritura/lectura/borrado de archivo sintético, reutilización, carpeta con espacios, raíz y metadatos del montaje. Una llave válida distinta se rechaza y no sustituye la guardada. Llave predeterminada y agente SSH efímero también comprobados.
- **52 comprobaciones en la ventana real Tauri/WebKit**, con fixture SSH y descubrimiento SMB en LAN. Incluyen selector/puerto/controles ocultos, huella real, cancelar y reintentar confianza, contraseña incorrecta, selección y apertura de una carpeta remota, acceso guardado sin contraseña, cierre de Photos/Explorer, sesión final y lectura SSHFS después de cerrar la aplicación.
- `cargo check --locked --manifest-path src-tauri/Cargo.toml`, formato Rust, Clippy core con `--all-targets -- -D warnings`, compilaciones debug y release correctos.
- Captura nativa revisada en Xvfb. En ventanas bajas el formulario permite desplazarse para alcanzar todos los controles.
- No se autenticó ni escribió en el NAS de David. Los archivos y claves de las pruebas son sintéticos; la configuración de la aplicación se aisló en directorios temporales.

Evidencias: [smoke.json](verificacion-0.3.0/smoke.json), [build.json](verificacion-0.3.0/build.json) y [captura SSHFS](capturas-0.3.0/sshfs.png).

## Autenticación y persistencia

La contraseña se transmite por stdin y no se guarda en preferencias, metadatos, argumentos de procesos ni archivos temporales. Campo vacío utiliza llaves predeterminadas de `~/.ssh` o el agente SSH. Las llaves cifradas deben estar desbloqueadas en el agente; no se presenta un prompt de terminal.

Primera conexión: se obtiene la clave pública, se muestra su huella SHA256 y se espera la aceptación explícita. Un token de cinco minutos fija exactamente esa clave y endpoint. La conexión utiliza `StrictHostKeyChecking=yes`; una clave cambiada se bloquea sin aceptación automática. El archivo privado de Fluent es `sshfs/known_hosts` bajo su directorio de configuración, independiente del archivo de OpenSSH del usuario. No se lee `~/.ssh/config`, por lo que alias específicos, `ProxyJump` y otras opciones personalizadas no se aplican.

Montajes y metadatos sin contraseña viven en `sshfs/mounts` bajo la configuración privada. Permanecen montados al cerrar Fluent y se reutilizan en la siguiente apertura. Sólo se desmontan automáticamente montajes propios desconectados al intentar recuperarlos. Se admiten hasta 16 montajes gestionados y tres solicitudes SSH simultáneas. Los helpers tienen plazos y salida acotados; la inspección de FUSE ocurre fuera del hilo gráfico.

La enumeración utiliza un montaje temporal. Su limpieza sólo intenta retirar un directorio vacío, nunca borra recursivamente a través del montaje. El arnés de pruebas desmonta sus fixtures antes de eliminar sus directorios temporales.

Requiere `sshfs`, OpenSSH, `fusermount3`, FUSE disponible para el usuario y SFTP habilitado en el servidor. La búsqueda automática de equipos continúa siendo SMB/mDNS; SSHFS conecta al nombre/IP indicado.

## Binario verificado en SistemasGR

Release normal de **13,267,864 bytes**, SHA256 `8497ca048f43cf6eae01ab44df47fdf94da795210a085afe3c9f29b650cff679`, sin arnés QA. Esta evidencia corresponde al cambio SSHFS antes de la actualización visual posterior.
