# Fluent Explorer 0.2.2 — 6 de noviembre de 2026

Find Servers no mostraba equipos aunque Avahi recibía sus anuncios. Con `--parsable`, Avahi seguía convirtiendo `_smb._tcp` en el nombre legible `Microsoft Windows Network`; el parser descartaba esas filas. Se agrega `--no-db-lookup` para conservar el identificador del protocolo. La reproducción se hizo con anuncios reales del NAS de David.

Los resultados ahora ofrecen botones para elegir servidor. Buscar no sustituye el host escrito. Seleccionar otro host o puerto borra el recurso y la contraseña del anterior; volver a elegir el mismo los conserva. Test Connection comprueba el puerto seleccionado sin enviar credenciales. Se validan nombres, direcciones y puertos, se eliminan duplicados entre interfaces y se prioriza IPv4 dentro de cada servidor. IPv6 link-local sin scope no se ofrece porque todavía no se admite al conectar.

El formulario aclara que Share Name es el recurso compartido. David confirmó que la conexión a su NAS funciona usando `home` o el nombre de otro recurso, en lugar del nombre del servidor.

También se corrige el diagnóstico de montaje: los mensajes localizados de GIO no coincidían con el clasificador de texto inglés. Ahora se usan los códigos de error para distinguir recurso inexistente, acceso denegado, backend no disponible y conectividad. Los fallos de autenticación mantienen su tratamiento. No se devuelve la salida cruda de los procesos ni se guardan contraseñas.

## Verificación

- `npm test`: **68 pruebas Rust correctas** y comprobaciones frontend; dos integraciones quedan omitidas por defecto.
- Integración de descubrimiento, activada con `FLUENT_DISCOVERY_EXPECT_HOST`: **1 prueba correcta** contra un servidor anunciado en la LAN.
- Ventana real Tauri/WebKit en Hyprland: **39 comprobaciones correctas**, incluidas búsqueda del servidor esperado, selección por clic bajo CSP, conservación del host hasta elegir y limpieza de credenciales al cambiarlo. Cierre de Explorer/Photos y guardado final de sesión siguen pasando. [Reporte](verificacion-0.2.2/smoke.json).
- Pruebas frontend de selección de puerto, nombres escapados, contraseña conservada al repetir servidor y resultados descartados al cerrar el diálogo.
- `cargo check`, formato y Clippy del core con `-D warnings`: correctos. Compilaciones debug y optimizada correctas.

La prueba LAN sólo lee anuncios, sin autenticarse ni escribir en el NAS. El resto usa archivos temporales; no se modifican documentos personales. La integración Samba completa de 0.2.0 no se repitió en esta corrección.

Para repetir la parte LAN, usar un servidor SMB que se anuncie por mDNS:

```sh
FLUENT_DISCOVERY_EXPECT_HOST=nas.local cargo test --manifest-path crates/explorer-core/Cargo.toml discovers_expected_local_smb_server -- --ignored
FLUENT_DISCOVERY_EXPECT_HOST=nas.local npm run test:smoke
```

La detección sigue limitada a anuncios mDNS accesibles desde la sesión. Un equipo sin anuncios o en otra red puede conectarse escribiendo su dirección. No se habilitaron servicios nuevos ni se agregó un barrido de puertos.

Referencias: manual instalado de `avahi-browse` (`--no-db-lookup`) y [códigos de error GIO](https://docs.gtk.org/gio/error.IOErrorEnum.html).
