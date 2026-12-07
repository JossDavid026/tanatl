# Fundamentos de rendimiento de Tanatl

Este bloque parte de Tanatl 0.8.0. La etiqueta pública v0.8.0 apunta a `5b1a3e0` y la base de desarrollo a `44df28a`. Sus fuentes de aplicación coinciden. El bloque de rendimiento se distribuye en Tanatl 0.8.1.

## Auditoría inicial

| Área | Comportamiento observado en 0.8.0 | Decisión |
| --- | --- | --- |
| Arranque y ventanas | Tauri empaqueta `frontend/`. Los HTML de la raíz, `main.js` y `preload.js` proceden de Electron. El verificador todavía usa el contrato de preload. La ventana principal guarda la sesión y las secundarias restauran su carpeta. | Conservar las referencias y el formato de sesión. Compartir la política en el único `ExplorerCore` del proceso. |
| IPC y decodificación | El shell enviaba el trabajo bloqueante a trabajadores. Un mutex asíncrono y otro mutex estático serializaban decodificaciones incluso en ventanas independientes. El explorador consultaba primero las miniaturas en disco y luego pedía generar las ausentes, volviendo a comprobar la caché. | Admitir las lecturas pesadas con prioridades. Consultar la caché y decodificar cada miniatura en una sola llamada por lote. |
| Listados y DOM | Rust comparte con `Arc` los nombres ordenados durante la paginación. El renderer virtualiza las tres vistas a partir de 1 000 entradas, aunque también retenía una copia por grupo y una tabla de posición para cada ruta, aun sin agrupar. | Conservar las páginas y la virtualización. Reutilizar la lista sin agrupar y calcular la posición cuando se pide revelar un elemento. |
| Memoria multimedia | El coste incluye el proceso GTK/Tauri, WebKit y los decodificadores. El perfil de JavaScript usaba solo `hardwareConcurrency`. Cambiar de perfil descartaba toda la caché de URL de esa ventana. | Medir cada grupo de procesos y redimensionar la caché existente. Mantener los topes independientes para píxeles, entrada, GIF, PDF y subprocesos. |
| Búsquedas, índices y análisis | Las búsquedas y los análisis tienen cancelación por ventana pero competían por los recursos de todas las ventanas. El índice SQLite se construye en un archivo temporal y se publica al completar. El inventario recursivo conserva metadatos en memoria. | Aplicar admisión y cancelación también durante la espera. Dar paso al trabajo explícito cuando hay una actualización automática del índice. Mantener el límite actual de inventario. |
| Transferencias | `transfers.rs`, `file_operations.rs` y `partial_copy.rs` coordinan destino, conflictos, diario y reanudación. Un único trabajador ejecuta las mutaciones. | La cola informa de una transferencia en curso para reducir trabajo secundario. El paralelismo de lecturas se configura aparte de las mutaciones. |
| Vigilancia, red y nube | Las vistas activas registran carpetas con `notify`. SMB, SSHFS, NFS, rclone y el llavero tienen ciclos de vida y garantías propios. Los avisos locales pueden omitir cambios remotos. | Mantener esos flujos. Clasificar montajes por `mountinfo` para limitar lecturas remotas. La actualización automática de índices se reserva a árboles locales identificados. |
| Seguridad y ciclo de vida | Un lote de miniaturas podía seguir tras retirar un panel. La navegación de una ventana avanzaba la generación global de miniaturas de las demás. El nombre del temporal de caché se construía con PID y contador. | Invalidar el panel que se retira, liberar referencias y dejar de cancelar lotes ajenos. Publicar la miniatura usando un temporal exclusivo en la carpeta de caché. Conservar permisos de Tauri, CSP, llavero y comprobaciones de identidad SSH. |

El binario incluye los recursos estáticos de `frontend/`. La compilación usa Node para la herramienta de Tauri. En ejecución, GTK y WebKit presentan la interfaz. El núcleo utiliza `rusqlite` y los decodificadores existentes. El shell vigila las carpetas con `notify`. El puente mantiene los argumentos estructurados y la configuración de contenido local bajo CSP. El cambio reutiliza la capacidad IPC del explorador y conserva el formato de favoritos, preferencias y sesión.

## Política implementada

**Ajustes → Rendimiento** y **Herramientas → Rendimiento** abren la misma configuración. El identificador anterior `power` sigue correspondiendo a alto rendimiento. Una configuración antigua sin perfil o con un identificador desconocido inicia en Automático. El backend lee `settings.json` al arrancar y actualiza su política después de guardar correctamente los ajustes.

| Perfil | Trabajadores de CPU | Lecturas de almacenamiento | Lecturas remotas | Caché de URL entre ventanas del explorador | Precarga |
| --- | ---: | ---: | ---: | ---: | ---: |
| Ligero | 1 | 1 | 1 | 8 MiB | 0 px |
| Equilibrado | 3 | 2 | 2 | 24 MiB | 240 px |
| Alto rendimiento | 6 | 4 | 3 | 64 MiB | 600 px |
| Personalizado | 1–16 | 1–16 | 1–8 | 4–512 MiB | 0–1 500 px |

Automático elige Ligero con hasta dos CPU lógicas utilizables o hasta 4 GiB de RAM. Elige Alto rendimiento a partir de ocho CPU y 8 GiB, y Equilibrado en los demás casos. En Ligero se piden miniaturas al entrar en el área visible y se reduce la frecuencia de esos lotes.

Las cifras son techos. Cada lectura pesada ocupa un hueco de CPU y otro de almacenamiento. Una lectura en un montaje remoto también cuenta contra el límite de red. Esta versión observa la ocupación de sus propios cupos de red y la presión de E/S que informa Linux. La utilización total de la interfaz de red por otras aplicaciones queda fuera del cálculo. La cantidad de procesadores utilizables y la memoria disponible acotan el número efectivo de decodificadores. Una transferencia en curso reduce la concurrencia de lecturas y suspende la precarga. La cola de copias y movimientos conserva un escritor. Los controles de miniaturas automáticas y calidad de vista previa son independientes.

`crates/explorer-core/src/performance/linux.rs` lee topología, afinidad, memoria disponible, carga, presión PSI, alimentación y límites jerárquicos de cgroup v2. Clasifica el almacenamiento físico cuando sysfs permite identificarlo y distingue montajes remotos. Si falta un contador, queda sin valor. El proceso toma como máximo una muestra cada diez segundos cuando recibe trabajo o cuando una ventana visible actualiza su indicador. El gestor carece de hilo de monitorización. Con batería, presión o carga alta reduce el trabajo y necesita 45 segundos de observaciones estables antes de recuperar los límites normales.

`performance/mod.rs` administra permisos de ejecución mediante RAII. Entre solicitudes admisibles tienen preferencia las vistas previas explícitas, luego las búsquedas, análisis y miniaturas, y por último la precarga y el índice automático. Las solicitudes de igual prioridad conservan el orden de llegada. Cancelar una búsqueda en espera libera su posición. Una petición remota esperando su cupo permite avanzar a una lectura local. El listado de navegación, la cancelación y la resolución de conflictos siguen teniendo acceso independiente.

Al activar la actualización de índices en Alto rendimiento o Personalizado, Tanatl agrupa los cambios de una carpeta abierta y puede renovar su índice al volver a abrirla después de 24 horas. La carpeta debe tener un índice creado. El gestor de recursos comprueba el árbol de montajes, la carga y las operaciones que esperan su turno.

## Código y dependencias

- El núcleo integra la política en `lib.rs`, `storage.rs`, `media.rs`, `files.rs`, `analysis.rs`, `folder_index.rs`, `quick_preview.rs` y `transfers.rs`. `portable.rs` recibió cuatro ajustes de formato para la comprobación de rustfmt.
- El shell coordina las ventanas, la admisión y la cancelación en `src-tauri/src/main.rs` y `windows.rs`. El frontend utiliza el puente existente en `bridge.js`, la configuración en `power-tools.js` y el ciclo de vida de paneles y miniaturas en `explorer.html` y `virtual-folders.js`.
- `scripts/benchmark-folders.py` mide procesos en Wayland. `scripts/smoke.py`, `tests/smoke.js` y `scripts/check-frontend.mjs` verifican la ruta de usuario y las condiciones de regresión. Se reutilizan crates y dependencias de la aplicación. Para la comparativa hacen falta Hyprland, psutil y FFmpeg, que crea el video de prueba.

## Instalación y actualización

Para probar los cambios locales, ejecuta `npm ci`, `npm run build` y `./src-tauri/target/release/tanatl` desde el checkout con las dependencias de compilación descritas en el README. Cierra otras instancias antes de probar el ejecutable. En DVG OS, ejecuta `sudo pacman -Syu tanatl` para instalar o actualizar el paquete. Para el centro de tareas se necesita 0.9.0-1 o posterior. Cierra las ventanas de la versión anterior y abre Tanatl. La configuración está en **Ajustes → Rendimiento**.

## Hoja de ruta

| Bloque | Estado | Siguiente verificación o entrega |
| --- | --- | --- |
| Fundamentos | Implementado en la rama de desarrollo. Resultados y alcance en la sección de verificación. | Revisar mediciones en la Lenovo, en Plasma y en XFCE. Mantener los mismos escenarios para comparar nuevas revisiones. |
| Productividad | Centro de tareas y registro en 0.9.0. Búsqueda avanzada e índices incrementales en 0.10.0. Conversión y comparación visual en 0.11.0. | Probar las operaciones en la Lenovo y en montajes remotos. |
| Administración avanzada | Borradores versionados, diez plantillas y simulación de reglas integrados en la rama local. Existen acciones personalizadas, estado Git e integraciones de red y DVG. | Vincular la ejecución a la identidad de lo revisado, integrar los disparadores y continuar con Git y Conexiones. Comprobar los permisos y la detección de herramientas opcionales. |
| Funcionalidades inteligentes | Pendiente. La detección de duplicados exactos usa contenido y el índice SQLite busca nombres. | Separar similitud visual de igualdad exacta. Introducir búsqueda semántica solo con índice estable, modelos locales consentidos, exclusiones y borrado completo. |

La comparativa se puede repetir con tres muestras por aplicación y tamaño.

```sh
python3 scripts/benchmark-folders.py --sizes 100 1000 10000 50000 100000 --runs 3 --json /tmp/tanatl-memoria.json
```

`--apps tanatl` permite medir en un entorno que tenga únicamente Tanatl. Se pueden indicar ejecutables con `--tanatl`, `--thunar` y `--dolphin`. Cada ejecución tiene HOME, rutas XDG y un bus de sesión temporales. El generador crea PNG, PDF, MP4 y archivos pequeños con contenido. Se alterna el orden de los programas entre repeticiones. El tiempo de apertura termina cuando Hyprland informa que la ventana está mapeada. El muestreo del árbol informa RSS, PSS y USS para el proceso principal, WebKit y los auxiliares que observa. El pico RSS es el máximo de las muestras. Se registra CPU durante los cuatro primeros segundos tras aparecer la ventana y durante los dos siguientes. Los contadores inaccesibles dejan PSS o USS sin valor. Las mediciones de interfaz y operaciones se registran por separado en `.artifacts/smoke.json`, dentro de `timings`.

## Verificación y mediciones

En un Dell Pro 14 PC14255 con Ryzen 5 PRO 230 (6 núcleos, 12 hilos), 14,8 GiB de RAM y corriente eléctrica, se ejecutaron 45 aperturas en Hyprland/Wayland. Cada aplicación abrió cada tamaño tres veces. Se usó Linux 7.3.7-2-cachyos, WebKitGTK 2.54.4, Dolphin 26.08.3 y Thunar 4.20.10. Los archivos estaban en tmpfs. La mediana de tres ejecuciones describe este equipo y esta carga.

| Entradas | Tanatl, ventana (s) | Tanatl, RSS (MiB) | Tanatl, PSS (MiB) | Tanatl, USS (MiB) | Dolphin, PSS (MiB) | Thunar, PSS (MiB) |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 100 | 0,316 | 499,2 | 237,4 | 179,7 | 57,5 | 37,7 |
| 1 000 | 0,316 | 508,7 | 246,8 | 189,1 | 61,6 | 40,6 |
| 10 000 | 0,321 | 514,4 | 252,7 | 194,8 | 71,6 | 69,7 |
| 50 000 | 0,322 | 533,5 | 270,2 | 210,8 | 118,1 | 193,8 |
| 100 000 | 0,316 | 558,8 | 295,7 | 236,3 | 175,9 | 347,9 |

Con 100 000 entradas, las medianas del proceso principal y de WebKit fueron 96,8 y 198,7 MiB de PSS. RSS cuenta páginas compartidas en cada proceso, PSS las distribuye proporcionalmente y USS cuenta las privadas. El pico de RSS observado fue de 563,4 MiB. La CPU del árbol promedió 52,4 % durante la primera ventana de cuatro segundos y 12,4 % durante los últimos dos. En esta escala un núcleo ocupado equivale al 100 %. El listado puede seguir cargándose al tomar la muestra final. La tabla permite comparar el coste a cada tamaño y separar la memoria de las bibliotecas compartidas.

En dos aperturas adicionales, tras 15 segundos de estabilización sin interacción, la CPU de Tanatl promedió 1,5 % (100 entradas) y 1,0 % (100 000) durante dos segundos. Puede repetirse con `--apps tanatl --sizes 100 100000 --runs 1 --settle-seconds 15`.

El benchmark comprueba en la sesión guardada que Tanatl abrió la carpeta prevista. Esto reveló una referencia obsoleta al antiguo perfil de JavaScript que interrumpía el arranque con preferencias nuevas. Se corrigió la inicialización y se descartaron los ensayos que solo habían abierto la carpeta personal. Cada muestra válida, los contadores por grupo y una referencia independiente del paquete publicado 0.8.0-1 se conservan en el [registro JSON](mediciones-recursos.json). La referencia tiene una sola ejecución por tamaño y aplicación (Tanatl y Dolphin). El árbol de procesos permite atribuir memoria al renderer y al principal. Dentro de WebKit, la medición agrega JavaScript, DOM, píxeles y bibliotecas.

### Pruebas de interfaz

En una ejecución con símbolos de depuración, el primer listado inicial se observó a los 321 ms desde el inicio del documento. Al navegar después a una carpeta de 100 000 entradas de prueba, la primera página llegó en 120 ms y el listado completo en 3083 ms. Las tres vistas permitieron llegar al último elemento con menos de 700 elementos de archivo en el DOM. La búsqueda de contenido de prueba tardó 452 ms, generar una miniatura de PNG tomó 21 ms y publicar una copia de 8 MiB tomó 421 ms, incluida la espera de la interfaz hasta ver el estado final. Estos tiempos corresponden a operaciones individuales en tmpfs.

En ese mismo recorrido el PSS del árbol pasó de 453,4 MiB a 514,5 MiB al abrir la segunda ventana. Al cerrarla fue 513,0 MiB y cinco segundos después, 508,5 MiB. La diferencia respecto del valor previo fue de 55,1 MiB. El núcleo conserva hasta 16 instantáneas acotadas de nombres y retira las vencidas al insertar otra. Para distinguir caché reutilizable de crecimiento sostenido hacen falta ciclos repetidos con el mismo contenido.

Con afinidad limitada a dos CPU lógicas, Automático eligió Ligero. La primera página de 12 000 entradas llegó en 67 ms y el listado completo en 470 ms. Ambas ejecuciones del smoke superaron 168 comprobaciones, incluida la persistencia de los límites personalizados, la vista previa manual y el reparto entre ventanas.

Pasaron 150 pruebas Rust del núcleo, 5 del shell Tauri, las comprobaciones del frontend, el formato Rust y las compilaciones de depuración y optimizada. Clippy informó dos sugerencias de ordenación ya presentes en la base. Seis pruebas de integración quedaron omitidas por requerir entornos aislados de SMB, SSHFS, OAuth o WebDAV. Quedan por medir el almacenamiento físico de la Lenovo, un NAS y los escritorios Plasma y XFCE. También queda por caracterizar qué memoria se conserva después de varios ciclos de apertura y cierre.

Para repetir las comprobaciones de interfaz desde la raíz, con una compilación de depuración y una sesión Wayland activa, ejecuta

```sh
TANATL_SMOKE_ENTRIES=100000 TANATL_SMOKE_MEMORY=1 npm run test:smoke
taskset -c 0,1 npm run test:smoke
```

El segundo comando supone que el sistema permite usar las CPU 0 y 1.


## Primera entrega de productividad · 0.9.0

El botón **Tareas** consulta la cola de transferencias existente y los trabajos de lectura admitidos por el gestor de recursos. La copia y el movimiento conservan su diario, verificación y recuperación. Una búsqueda, análisis o indexación conserva el vínculo con la ventana y la solicitud que lo inició. El centro asigna un identificador propio para que otra ventana pueda cancelar la operación correcta aunque ambas utilicen el mismo identificador local. La solicitud de cancelación pasa al trabajador y este confirma el estado final. Cerrar la vista del centro permite que la tarea siga ejecutándose. Cerrar el diálogo de análisis cancela su lectura. En SHA-256 y creación de índices, **Continuar en segundo plano** transfiere la operación al centro. Se puede cerrar la ventana de origen mientras quede otro explorador abierto. Al salir de la última ventana se pide confirmación para cancelar estas lecturas.

Los cambios de estado despiertan a las ventanas. Durante un trabajo activo se actualizan los contadores y el tiempo transcurrido. Al terminar el trabajo se detiene el sondeo. Se conservan hasta 48 búsquedas y análisis terminados en memoria por sesión, además de las transferencias que conserva su propio motor. La consulta por cada pulsación en el índice de nombres se excluye de este historial. Los resultados extensos se presentan en la herramienta de origen.

El registro de `crates/explorer-core/src/tool_registry.rs` define los identificadores, las categorías, las capacidades y los ejecutables opcionales. La interfaz carga `power-tools.js` al abrir por primera vez las herramientas. El registro comprueba los programas al consultar el catálogo y guarda las herramientas deshabilitadas en la configuración de Tanatl. Las aplicaciones externas se ejecutan a petición del usuario. Su ejecución posterior queda bajo el control de esas aplicaciones.

La prueba nativa crea un archivo disperso de 4 GiB en un directorio temporal, inicia su SHA-256 desde Herramientas y lo deja en segundo plano. Una segunda ventana inicia una búsqueda y cancela la huella en el centro. Se comprueban el estado final, la continuación de la búsqueda y la separación de eventos por ventana. También se verifica el resultado de un hash pequeño, el número exacto de bytes y que una herramienta desactivada desaparezca del menú y pueda volver a habilitarse. Las pruebas del ciclo de vida cubren identificadores repetidos entre ventanas, cierre de la ventana de origen, historial acotado y persistencia de las preferencias.

## Búsqueda avanzada e índices incrementales · 0.10.0

**Herramientas → Búsqueda avanzada** usa el mismo trabajador que la caja de búsqueda. Envía resultados por lotes a la ventana de origen y comparte los cupos de lectura del gestor de recursos para las raíces seleccionadas. El patrón de nombre admite comodines o una expresión regular acotada. El texto literal se busca bajo demanda en archivos regulares, con 128 MiB en total y 8 MiB por archivo como valores predeterminados. La barra de estado indica si el presupuesto dejó contenido sin revisar. Los enlaces de directorio no se recorren y la búsqueda puede cancelarse desde **Tareas**.

**Índice de nombres** mantiene una clave por ruta y registra la identidad y las marcas de modificación de cada directorio. Una actualización comprueba los directorios conocidos y vuelve a enumerar solamente los nuevos o modificados. Una transacción aplica altas y bajas de nombres, incluidas las eliminaciones de subárboles. Un fallo o una cancelación conserva la versión visible anterior. Los índices de Tanatl 0.9.0 se pueden consultar y migran tras la primera actualización completa. Los índices guardan nombres en SQLite. El buscador de contenido lee los archivos por solicitud.

La actualización automática requiere habilitarla en **Ajustes → Rendimiento** y se aplica a índices locales ya creados. Reutiliza el observador de carpetas abiertas y las comprobaciones del gestor de recursos. Los cambios de subcarpetas que están cerradas se comprueban al actualizar manualmente o en la siguiente actualización automática de la raíz.

## Conversión y comparación visual · 0.11.0

El gestor de recursos admite una conversión a la vez. Cada lote procesa los archivos por orden y registra resultados, omisiones y errores en **Tareas**. FFmpeg comunica el avance cuando el contenedor declara la duración. ImageMagick y FFmpeg reciben el archivo abierto y opciones elegidas de un conjunto de formatos. El conversor escribe en un directorio temporal privado del destino. Cada salida se publica sin reemplazar archivos. Al cancelar un lote se limpia la salida en curso y permanecen los archivos que ya se publicaron.

El comparador procesa texto UTF-8 de hasta 256 KiB y 1 600 líneas por archivo. Alinea las líneas sin cambios, marca las añadidas, eliminadas o modificadas y conserva los números de línea. En imágenes y PDF, el mapa compara los píxeles de las vistas previas acotadas. Los duplicados exactos siguen un flujo aparte que agrupa por tamaño, filtra por muestras, calcula SHA-256 y coteja el contenido byte a byte. La detección de similitud perceptual corresponde al cuarto bloque.

## Multimedia adaptativa en desarrollo sobre 0.11.0

La rama parte del commit público `93ec5a27b817245318e9185649943c185d525732`. La copia anterior de Gitea, `d17eb83`, difiere únicamente en `.gitignore`. Tanatl conserva el número de versión.

| Componente | Comportamiento |
| --- | --- |
| Recursos | Cada archivo obtiene y libera su permiso. Ligero admite un trabajo con un hilo de codificación. Equilibrado permite dos hilos. Alto rendimiento admite hasta dos lotes si hay cupos. El cálculo descuenta los hilos y la memoria reservados y respeta almacenamiento, transferencias, batería y presión PSI. La navegación conserva su entrada independiente. |
| Hardware | Se prueban los codificadores CPU, VA-API, QSV y NVENC candidatos por dispositivo y códec. La caché dura cinco minutos y considera el presupuesto de memoria. La detección se inicia al elegir video. Cada dispositivo recibe una conversión a la vez. |
| Selección | El diálogo comprueba un fotograma por archivo con la resolución, el bitrate o calidad y el dispositivo elegidos. Descarta el resultado y admite cancelación. Se usa decodificación acelerada para H.264 y VP9 de ocho bits cuando se verifica la descarga de fotogramas. Los demás orígenes se decodifican por CPU. |
| Publicación | Se mantienen el temporal privado y la publicación sin reemplazo. Ante un fallo durante la conversión se pueden revisar los archivos fallidos con CPU. El nuevo intento necesita otra pulsación en **Iniciar conversión**. |
| Perfiles | Once plantillas y hasta cien perfiles personales. MP4 admite H.264, WebM usa VP9 y MKV permite elegir. La altura máxima de video respeta las dimensiones de origen. |
| Documentos | La instalación de LibreOffice y bubblewrap son opcionales. Cada archivo recibe un perfil nuevo, macros desactivadas, una CPU y un entorno sin red ni carpetas personales. La salida llega al temporal por stdout. Se permiten 64 MiB de entrada, 256 MiB descomprimidos, 128 MiB de salida, 90 segundos y una instancia. El presupuesto predeterminado es 1536 MiB. En LibreOffice se aplica a los datos privados con RLIMIT_DATA. RLIMIT_AS añade un margen fijo de 5120 MiB para los mapeos de bibliotecas y fuentes. FFmpeg conserva un techo de 1536 MiB de espacio virtual. El usuario puede reducir el presupuesto y el gestor lo ajusta a la memoria disponible. |

El núcleo reutiliza `conversion.rs`, `conversion/codecs.rs`, `performance/{mod,linux}.rs`, el catálogo y las preferencias. La detección está en `conversion/hardware.rs` y el aislamiento en `conversion/documents.rs`. El shell coordina las tareas en `src-tauri/src/main.rs`. La interfaz utiliza `file-conversion.js`, `file-tools.js`, `power-tools.js`, `transfers.js` y `bridge.js`. Se habilitó la API de afinidad de CPU del crate rustix existente.

### Medición local de codificación

`python3 scripts/benchmark-conversion.py` genera cuatro segundos de video de 1280 × 720 a 30 fps, alterna el orden de los presupuestos y verifica los 120 fotogramas y su altura con ffprobe. En IdeapadS81, con 12 CPU lógicas, FFmpeg n9.1 y temporales en tmpfs, se obtuvieron estos tiempos del proceso FFmpeg.

| Hilos de salida | Tres muestras en segundos | Mediana en segundos |
| ---: | --- | ---: |
| 1 | 1,069 · 1,067 · 1,068 | 1,068 |
| 2 | 0,517 · 0,516 · 0,516 | 0,516 |
| 4 | 0,516 · 0,516 · 0,516 | 0,516 |

La cola, la comprobación previa y la publicación del lote quedan fuera de esta medición. En la Radeon 760M se verificó la codificación H.264 por VA-API y la decodificación H.264/VP9. Una prueba real con video de 96 × 64 reveló el mínimo de 128 × 128 de ese codificador. De ahí la comprobación con un fotograma de cada origen. Queda pendiente la verificación física en Intel y NVIDIA, la Lenovo y montajes remotos.

En la verificación del Bloque A pasaron 171 pruebas del núcleo y 7 del shell Tauri. Seis integraciones con servicios externos quedaron omitidas. El smoke de Wayland pasó 187 comprobaciones con doce CPU y LibreOffice portátil, y 186 con dos CPU y sin LibreOffice en el PATH de escritorio. Se comprobó la conversión desde el menú contextual, el guardado de un perfil, la GPU manual y la publicación de video. Los registros de esta ejecución están en `.artifacts/multimedia-adaptativa/` de IdeapadS81. Las pruebas unitarias adicionales distinguen el fallo de dispositivo de una conversión CPU solicitada por separado y cancelan un proceso FFmpeg real.

### LibreOffice estable y regresión de Calc

En IdeapadS81 se extrajo temporalmente la distribución oficial LibreOffice 26.8.3.1, revisión `861effc5289d539f15c4c18d1ba8579ffd78728b`. El SHA-256 del archivo descargado coincidió con `e7cd3538e85818ff9dd9bb65386769fde927011242aace5a144989f4000dcabf`. El árbol temporal se usó exclusivamente para pruebas. [Archivo y suma de The Document Foundation](https://download.documentfoundation.org/libreoffice/stable/26.8.3/deb/x86_64/LibreOffice_26.8.3_Linux_x86-64_deb.tar.gz.mirrorlist)

La compilación alfa `2c87e51eeaa2b413ff4ae097b2705eea1995d8e5` falló 3 veces en 24 aperturas de la misma hoja sintética con un techo virtual de 3072 MiB. El depurador situó la excepción en `RowInfo::allocCellInfo` al restaurar la vista de Calc. Tanatl identifica esa revisión concreta y explica la limitación para ODS y XLSX antes de iniciar la tarea. Writer e Impress siguen disponibles en ella.

En la distribución estable el antiguo límite virtual también impedía la exportación. Tres mediciones durante la apertura de una hoja registraron entre 4 573 024 y 4 574 408 KiB de mapeos de fuentes y entre 292 812 y 304 356 KiB residentes en el momento del mayor espacio virtual muestreado. Separar los límites permitió usar las fuentes del equipo y mantener un techo para las asignaciones privadas. En las pruebas aisladas se completaron las ocho rutas. Se repitió doce veces la prueba conjunta ODS, XLSX, ODP y PPTX a PDF. Las entradas de prueba son sintéticas. Ya no se lanza una instancia de LibreOffice fuera de la caja de aislamiento para generarlas.

## Administración avanzada en desarrollo

**Herramientas → Automatización → Reglas de archivos** abre un módulo bajo demanda. Se puede crear, editar, simular y quitar un borrador. Cada regla tiene un identificador, revisión, nombre, descripción, orígenes, exclusiones, condiciones, acción prevista, límite y prioridad. La configuración V1 utiliza la escritura atómica de Tanatl. Un número de revisión impide que una ventana sobrescriba las ediciones que otra acaba de guardar. Se admiten cien reglas y ocho orígenes por regla.

La simulación examina las entradas directas de cada origen seleccionado. Distingue archivos y carpetas, acepta AND u OR y combina nombre, extensión, MIME inferido, regex acotada, tamaño, fecha, antigüedad, etiqueta, ubicación, duplicados exactos, dimensiones de imagen y artista o álbum. Los duplicados se comprueban dentro de cada origen con el comparador de contenido existente. El límite de candidatos de 512 MiB por origen evita una lectura extensa inadvertida. Los metadatos de audio usan ffprobe bajo los límites del conversor. Los nombres obtenidos de etiquetas musicales se validan antes de formar un destino.

Las diez plantillas cubren Descargas, PDF, fotografías, música, antigüedad, imágenes para web, documentos a un NAS, archivos grandes, comprimidos y capturas. El usuario elige las carpetas. El informe muestra origen, acción, destino, carpetas por crear, conflictos con el disco o con otras salidas previstas, espacio conocido, tamaños desconocidos y omisiones. Las modificaciones recientes aparecen como advertencias. Un montaje remoto desconectado impide simular una copia al NAS. El simulador recorre los directorios por descriptor y rechaza enlaces simbólicos en las raíces o en las subcarpetas de destino.

La simulación puede cancelarse desde **Tareas**. Muestra hasta 500 operaciones y limita el recorrido a 20 000 entradas. La sesión conserva hasta 64 resúmenes en memoria. Al guardar explícitamente una regla, Tanatl puede conservar sus ocho resúmenes más recientes con esa configuración. Editar sus condiciones invalida los resúmenes anteriores. El historial distingue simulaciones de ejecuciones. Los originales y el destino se mantienen intactos durante la simulación.

El simulador también admite renombrar con prefijo en el mismo directorio, añadir una etiqueta, crear carpetas por nombre y prever archivos ZIP. Una etiqueta que ya existe cuenta como conflicto. Para simular el envío a la papelera se exige una confirmación específica. El sistema asignará el nombre definitivo en la papelera. Una acción personalizada debe existir en el registro de Tanatl. La simulación enumera los archivos que recibiría el programa y señala que sus efectos y espacio requerido son desconocidos.

El código se encuentra en `crates/explorer-core/src/automation.rs` y `frontend/automation.js`. Reutiliza la apertura por descriptor de `search.rs`, la detección de duplicados de `analysis.rs`, los metadatos de FFmpeg, el catálogo y el centro de tareas. Las pruebas de backend cubren simulación repetitiva, cancelación, archivos ocupados, enlaces, ediciones concurrentes, un destino remoto desconectado y nombres de artista no válidos. El smoke crea una regla desactivada, la abre en WebKit, simula una copia y comprueba que el archivo solo existe en el origen.

### Verificación de esta entrega en IdeapadS81

| Comprobación | Resultado |
| --- | --- |
| Núcleo y frontend | 178 pruebas del núcleo aprobadas en cada entorno de LibreOffice estable, alfa y ausente. Pasaron las comprobaciones de JavaScript en los tres. La suite omite seis integraciones que requieren servicios externos. El intento independiente de la prueba SSHFS de bucle local quedó bloqueado al crear el espacio de usuarios con `newuidmap`. |
| Shell y compilación | 7 pruebas Tauri aprobadas. Formato y Clippy con advertencias como errores aprobados para ambos manifiestos. Compilaciones de depuración y optimizada correctas. |
| Hyprland y WebKit | Con LibreOffice estable pasaron 192 comprobaciones con doce CPU y 100 000 entradas y 192 con afinidad de dos CPU y 12 000 entradas. Con la compilación alfa pasaron 192, incluida la explicación previa de Calc. Sin LibreOffice pasaron 190 con dos CPU. |
| Documentos con presupuesto reducido | La hoja sintética se exportó tres veces con 512 MiB de límite de datos privados, usando la distribución estable y una CPU. |
| Cobertura física pendiente | NVIDIA y Quick Sync en su hardware, una máquina física de dos núcleos, montajes remotos, KDE y XFCE. La matriz comparativa con Dolphin y Thunar y los ciclos de memoria de ventanas corresponden al bloque de consolidación. |

Las evidencias de esta entrega están en `.artifacts/multimedia-adaptativa/` de IdeapadS81. Los archivos `aceptacion-*.json` contienen las comprobaciones de escritorio y su configuración. Los registros `aceptacion-pruebas.log`, `aceptacion-build.log`, `estable-verificado.log` y `calc-estable-512-datos.log` recogen las pruebas del núcleo, las compilaciones y las repeticiones de LibreOffice.

**Continuidad desde 9327a49.** Las etapas siguientes documentan el diario, la ejecución de reglas de transferencia, el panel Git y el administrador de conexiones. Quedan acciones de automatización en modo de simulación, además de Inteligencia, similitud perceptual y consolidación de escritorio.


### Recuperación de transferencias y reglas

El diario v2 registra la selección original, el directorio de destino, el arranque, el montaje y la fase y hasta 64 transiciones fechadas por entrada. El gestor comparte la cola entre ventanas y toma un bloqueo exclusivo por directorio de diarios. Una segunda instancia puede explorar y muestra que la cola pertenece a la primera. Cada registro se publica por renombrado después de sincronizar el archivo y se sincroniza también el directorio.

Al reintentar, se comprueban dispositivo, inodo, tipo, tamaño, mtime, ctime y fecha de creación disponible. La comprobación del directorio tolera cambios de sus entradas. La reanudación exige archivos regulares locales con fecha de creación e identificador de montaje único en el mismo arranque. Las transferencias ordinarias publican un nombre libre con RENAME_NOREPLACE. Las copias de reglas sobre archivos regulares y la recuperación de una copia verificada pueden publicar el inodo abierto mediante linkat sin reemplazo. Una copia publicada durante una caída solo se reconoce al coincidir la identidad del directorio temporal y el destino con el enlace testigo privado y el SHA-256 del contenido verificado. Tareas identifica la ubicación del testigo que se conserva para revisión. Se relee el destino antes de retirar el origen de una copia entre volúmenes.

Los movimientos ambiguos, reemplazos, temporales pendientes, directorios, enlaces, volúmenes remotos y diarios antiguos pueden necesitar intervención. La acción de descartar el registro no restaura los archivos. Un hash igual en una entrada distinta resulta insuficiente. Un proceso con acceso de escritura todavía puede cambiar el contenido después de una verificación. Las pruebas de caída de proceso y de identidad se describen en TESTING.md. La versión de la aplicación sigue en 0.11.0.

### Ejecución manual de reglas

En Reglas de archivos, guarda la regla, simula la revisión guardada y confirma la copia o el movimiento de la selección mostrada. El servidor conserva la selección diez minutos. La autorización se consume una vez. Tareas muestra el nombre de la regla y admite pausa y cancelación. El historial conserva hasta cien ejecuciones, con un presupuesto de 4 MiB y preferencia por la más reciente. Muestra el origen, destino y resultado de cada entrada completada. Un movimiento requiere confirmación propia y usa copia verificada antes del retiro, incluso en el mismo volumen.

Esta etapa ejecuta copias y movimientos directos de archivos regulares locales con identidad verificable. Los archivos modificados en los últimos dos segundos y los conflictos detectados en la simulación se excluyen. Se vuelven a validar la revisión, las condiciones y el destino al empezar y antes de publicar. Una colisión posterior omite la entrada o deja la transferencia pendiente de revisión si ocurrió durante la publicación. Las reglas que dependen del conjunto de duplicados solo admiten simulación.

### Disparadores de copia local

Una regla guardada de copia directa puede habilitarse en el resultado de su simulación. Admite cambios de carpeta, apertura en un panel y un intervalo de 1 a 10 080 minutos mientras Tanatl está abierto. Los movimientos siguen requiriendo autorización manual por ejecución. Habilitar, editar o deshabilitar cambia la revisión. La autorización vincula los directorios y el montaje al arranque comprobado. Tras reiniciar el equipo se necesita renovar la autorización. Las salidas que alimentarían los orígenes de cualquier regla activa se rechazan, incluso si ambos directorios tienen nombres distintos pero comparten dispositivo e inodo.

El despachador utiliza notify con observación no recursiva, agrupa eventos durante tres segundos y duerme hasta la fecha más próxima. Solo existe mientras haya reglas habilitadas. Reutiliza el presupuesto de lotes, la prioridad de fondo y la detección de presión del gestor. Una transferencia activa o la presión de recursos aplazan el trabajo. Todos los archivos pasan por la misma cola y se publica sin reemplazar nombres ocupados. La antigüedad de la última escritura y dos lecturas de identidad reducen el riesgo de copiar archivos abiertos. Un escritor externo puede reanudar su actividad después de estas comprobaciones.

### Panel Git

Herramientas → Desarrollo → Panel Git carga una vista compartida por raíz de repositorio con estado porcelain v2, rama, upstream, ahead/behind, conflictos, ignorados, historial, ramas, remotos y stash. La apertura del panel solo lee referencias locales. Los eventos de las carpetas visibles invalidan la caché, que además caduca a los tres segundos. El panel muestra hasta mil entradas y cuarenta commits. El comparador de texto existente muestra índice y archivo de trabajo lado a lado para archivos UTF-8 pequeños.

Las acciones de inicializar, clonar, preparar, quitar del índice, crear commit o rama, cambiar de rama, guardar o aplicar stash, fetch, pull y push exigen confirmación. Se comprueban de nuevo la raíz, HEAD, la rama y la huella del estado y del índice. Las operaciones comparten el centro de tareas y usan Git con argumentos separados y salida acotada. Los remotos admitidos son HTTPS y SSH con los agentes y gestores de credenciales instalados. Pull incorpora la rama homónima por avance rápido. Push especifica una sola rama. Ante una cancelación o un conflicto se debe comprobar de nuevo el repositorio.

### Administrador de conexiones

Herramientas → Red → Administrador de conexiones reúne los equipos SMB y SSHFS existentes, los perfiles SFTP, NFS y WebDAV con TLS, los montajes activos, las transferencias y el acceso a Google Drive, Nextcloud y rclone. Guardar un perfil de sistema solo persiste sus datos de conexión, etiquetas, favorito y preferencias. Conectar solicita a GVfs que monte el recurso con los mecanismos de la sesión. El punto de montaje lo proporciona GVfs. Las operaciones largas aparecen en Tareas. Ante un fallo de conectividad identificado por GIO, la reconexión opcional espera 2, 4 y 8 segundos. El límite de KiB/s de un perfil de sistema se aplica a las nuevas transferencias de la cola que toquen su ruta montada. Los montajes detectados por el administrador se pueden abrir.

Consultar Tailscale comprueba las opciones del ejecutable instalado y lee su estado JSON en ese momento. La interfaz muestra nombres, IP de Tailnet, disponibilidad informada y última observación disponible. Comprobar conectividad revalida el ID y la dirección del equipo con una consulta nueva y envía un ping de Tailscale. Configurar SMB, SSHFS o SFTP requiere elegir el dispositivo y la acción. Una respuesta de ping acredita conectividad con el equipo. Cada servicio se comprueba al usar su perfil. El explorador no consulta la Tailnet al arrancar.

### Copias interrumpidas durante la propia recuperación

Si el temporal y su enlace testigo siguen intactos, se puede terminar una copia de archivo regular a un nombre libre. Tanatl comprueba otra vez origen, destino, regla y SHA-256, persiste la intención y publica mediante un enlace al descriptor abierto. Si la aplicación cae otra vez, un destino que coincide con el testigo se reconoce sin otra copia. Si el destino desapareció tras registrar la intención de enlazar, el caso queda en revisión. La recuperación conserva los testigos en la ruta indicada. El trabajo normal libera el enlace testigo tras persistir el resultado completado.

El motor sujeta por descriptor los directorios de preparación y retiro. La limpieza evita borrados recursivos por el nombre antiguo de un temporal. Los datos ajenos o parciales sin procedencia suficiente quedan para revisión. En automatizaciones se revisan además los descriptores de escritura visibles del usuario en /proc, en tandas acotadas a 350 ms y 32 768 descriptores. La simulación excluye las entradas observadas en escritura y las selecciones cuya comprobación alcanzó el límite. Antes del retiro se vuelve a comprobar el archivo bajo su nombre privado. Esta observación está limitada a los procesos visibles desde la sesión.

### Verificación del bloque de administración en IdeapadS81 · 6 de diciembre de 2026

| Ensayo | Resultado observado |
| --- | --- |
| Núcleo y frontend | 199 pruebas Rust aprobadas, 7 opcionales omitidas en la pasada general. Pasaron las comprobaciones del frontend y la paridad de los 68 métodos del puente. |
| Escritorio | 8 pruebas Rust aprobadas, incluida la copia por evento, apertura y vencimiento efectivo del temporizador de un minuto. |
| Recuperación | 12 pruebas aprobadas con temporales en Btrfs sobre NVMe y traslado entre Btrfs y tmpfs. Se ejecutó aparte la prueba de cambio de montaje mediante un bind sobre el mismo directorio. |
| Servicios de ensayo | Aprobadas dos pruebas opcionales con servidores rclone aislados en loopback. Se montó SSHFS, se interrumpió un movimiento y se comprobó que el reintento conservaba el origen. WebDAV verificó una sincronización bidireccional. |
| Ventana Wayland | 194 comprobaciones aprobadas con dos CPU disponibles por afinidad. El listado de 100 000 entradas sintéticas en tmpfs entregó la primera página en 98 ms y terminó en 2 689 ms. Son tiempos de esa ejecución. |
| Compilación | Formato y Clippy con advertencias como errores en ambos crates. Compilaciones de depuración y optimizada correctas. Versión de escritorio 0.11.0. |

De las siete pruebas opcionales del núcleo se ejecutaron por separado las de bind, SSHFS y WebDAV. Quedaron pendientes dos de autenticación en navegador y dos de SMB. También quedan por verificar la pérdida física de alimentación, la reutilización física de un inodo, ext4 y XFS nativos, las reconexiones SMB/NFS y el comportamiento en un equipo antiguo de dos núcleos. El reintento preserva la evidencia y exige intervención si el sistema de archivos o el estado del diario son ambiguos. Los permisos privados aíslan los temporales frente a otros usuarios. Un proceso con las credenciales del propietario todavía puede modificar archivos o directorios.

La validación con servidores Git autenticados, montajes GVfs y dispositivos Tailscale de ensayo sigue pendiente.

### Organización manual en subcarpetas

Las reglas guardadas pueden mover archivos regulares por extensión, año y mes de modificación, o artista y álbum. La simulación enumera las rutas, las subcarpetas por crear y los bytes necesarios para verificar una copia antes de retirar el origen, incluso en el mismo volumen. En **Reglas de archivos**, simula la revisión guardada y confirma el movimiento previsto. Los nombres ocupados se omiten. Los movimientos se autorizan por ejecución.

El diario v3 añade la subcarpeta autorizada de cada archivo y registra las identidades de todos los directorios intermedios. La cola conserva la lectura de los formatos anteriores. Al preparar una subcarpeta nueva, persiste la intención, crea un directorio privado, registra su identidad y lo renombra dentro del directorio fijado por descriptor. La publicación exige que el nombre esté libre. Si Tanatl cae después del renombrado, la identidad persistida permite reconocer esa carpeta. Si la caída dejó un temporal cuya identidad se desconoce, la cola pide revisión. Una carpeta aparecida o sustituida desde la simulación exige una selección nueva.

La ejecución vuelve a calcular la ruta a partir del origen y descarta montajes anidados bajo el destino. Reutiliza la verificación, la cancelación y el historial de la cola de transferencias. Si se interrumpe un movimiento después de publicar su archivo y queda ambiguo el retiro, exige revisión y conserva el origen o indica su ubicación privada. Si el diario ya registró el último resultado, recupera el historial al abrir Tanatl. Pueden quedar subcarpetas vacías después de una interrupción. La inspección por identidad no protege contra todas las escrituras simultáneas de otros procesos con los permisos del propietario.

En IdeapadS81 pasaron 203 pruebas del núcleo, 8 pruebas de escritorio y las comprobaciones de frontend. Las 15 pruebas de recuperación sobre Btrfs incluyeron interrupciones durante la preparación de carpetas y después de guardar el último resultado. De las 7 pruebas opcionales omitidas en la pasada general, se ejecutaron y aprobaron aparte las de cambio de montaje mediante bind, SSHFS y WebDAV. El smoke Wayland pasó 197 comprobaciones con afinidad de dos CPU. En esa ejecución, el listado de 100 000 entradas sintéticas en tmpfs mostró la primera página en 94 ms y terminó en 2 382 ms. Pasaron rustfmt y Clippy en ambos crates, además de las compilaciones de depuración y optimizada.

### Renombrado, etiquetas y carpetas por nombre

Una simulación guardada permite anteponer un prefijo una vez al nombre de un archivo regular local. Los nombres ya prefijados y los destinos ocupados se omiten. Se conserva el inodo, con sus permisos, propietario, tiempos de modificación y atributos extendidos. El cambio de nombre puede actualizar ctime. Las etiquetas crean el atributo `user.tanatl.tag` cuando está libre. Si el archivo tiene enlaces duros, la regla se detiene para evitar etiquetar otros nombres. Crear carpetas por nombre utiliza el nombre sin extensión y conserva la entrada de origen. Solo las copias directas pueden activarse con disparadores.

El diario v4 conserva el efecto validado por entrada. Usa el mismo bloqueo, cola, pausas, cancelación e historial de transferencias. Para renombrar exige un destino libre y registra SHA-256 e identidad antes del cambio de nombre. Para etiquetar usa el descriptor seleccionado y la opción de crear el atributo sin reemplazo. Para crear carpetas reutiliza el diario de directorios y su publicación sin reemplazo. En la recuperación, los efectos comprobados se reconocen en el mismo arranque. Si hay ambigüedad por sustitución de nombre o contenido, se pide intervención. La prueba de caídas abruptas verifica la intención, la publicación y el cierre de una parte de la selección, además de la admisión concurrente. Como en el resto del diario, un proceso con los mismos permisos puede modificar las rutas entre syscalls.

Comprimir, convertir, copiar a destinos remotos, enviar a la papelera y ejecutar acciones personalizadas siguen disponibles para simulación.

## Inteligencia local en Tanatl 0.11.0

El registro ofrece tres herramientas desactivadas por defecto. Cada una necesita una habilitación y una carpeta concreta. Los índices se crean y actualizan bajo demanda, con prioridad de fondo y seguimiento en Tareas. Reutilizan la caché SQLite de la aplicación, el bloqueo de escritura de índices y el gestor de recursos. Cada carpeta y herramienta tiene su propio archivo SQLite. Hay un máximo de 18 índices. No se modifica el índice de nombres ni se recorren archivos al habilitar una herramienta.

### Imágenes similares

Tanatl usa la orientación del decodificador, reduce la imagen a 32 × 32 y calcula dHash y pHash por DCT. Guarda las dos huellas y los metadatos, y vuelve a decodificar archivos cuya identidad cambió. La distancia máxima se aplica a cada huella. La puntuación de similitud es aproximada. La lista muestra hasta 150 pares agrupados por imagen de referencia, con rutas, dimensiones, bytes, miniatura bajo demanda y acceso al comparador visual existente. Las huellas perceptuales nunca autorizan movimientos ni borrados. La primera versión cubre JPEG, PNG, WebP, GIF, TIFF, BMP e ICO mediante el decodificador raster. Para imágenes animadas compara la representación inicial.

### Texto y documentos

La búsqueda textual usa SQLite FTS5 con tokenización Unicode. Indexa texto UTF‑8, Markdown, código y HTML procesado como datos. DOCX y ODT se leen desde su XML principal en ZIP sin descomprimir archivos en disco. El analizador rechaza DTD y acota tamaño y número de nodos. PDF usa Poppler en bubblewrap con aislamiento de red, recursos limitados y entrada en memoria. Lee hasta 60 páginas, requiere `pdftotext`, `prlimit` y un entorno de usuario compatible con bubblewrap. Los PDF de imagen requieren OCR, aún fuera de alcance. [Referencia de SQLite FTS5](https://sqlite.org/fts5.html)

La búsqueda revalida la identidad de cada archivo antes de devolver su ruta y su fragmento. Los archivos ocultos, rutas sensibles, montajes anidados, enlaces y nombres excluidos no se incluyen. Se descartan también formatos comunes de credenciales detectados en el texto. Las exclusiones explícitas son por nombre de archivo o carpeta. Al actualizar se retiran las entradas que ya no cumplen la selección. Las operaciones de indexado usan una transacción. Una cancelación mantiene disponible la última versión completa y la próxima actualización reutiliza sus entradas vigentes. **Eliminar índice** retira la base y sus archivos auxiliares de la caché.

### Embeddings locales

La búsqueda semántica envía fragmentos a una instancia Ollama en 127.0.0.1:11434. La interfaz lo indica antes de confirmar la creación del índice. Verifica que EmbeddingGemma o BGE‑M3 ya estén instalados como modelos GGUF y registra el nombre y su digest. Tanatl no descarga modelos y solicita liberar el modelo después de cada lote con `keep_alive=0`. La instancia local conserva el control de su memoria y debe ser de confianza. El cliente no sigue redirecciones ni utiliza proxies.

La comparación usa similitud coseno en memoria para hasta 128 documentos y ocho fragmentos por documento. La colección se invalida al cambiar el digest o el modelo. La dimensión se comprueba durante el indexado y la búsqueda. Los trabajos ceden ante presión de recursos o prioridad interactiva. FTS5 es independiente de los embeddings. La búsqueda semántica devuelve archivos y fragmentos, sin generar respuestas ni ejecutar instrucciones. El soporte multimodal de imágenes sigue pendiente. [API de embeddings de Ollama](https://docs.ollama.com/api/embed) · [Modelos instalados](https://docs.ollama.com/api/tags)

### Paleta de comandos

La paleta opcional reutiliza el registro y las acciones de Herramientas. Filtra comandos por nombre, categoría, descripción y palabras clave. Se puede abrir desde Herramientas o con Ctrl+Mayús+P una vez habilitada en el registro.

### Verificación en IdeapadS81 · 6 de diciembre de 2026

Pasaron 213 pruebas del núcleo, 8 de escritorio, las comprobaciones del frontend y 17 pruebas de recuperación ejecutadas con temporales en Btrfs. De las 9 pruebas opcionales omitidas en la pasada general, se ejecutaron por separado las de PDF aislado, API de embeddings simulada, cambio real de montaje mediante bind, SSHFS y WebDAV. Pasaron las cinco.

El smoke de Wayland pasó 207 comprobaciones con afinidad de dos CPU, incluidas las tres acciones locales, la paleta, FTS5 con un ODT y el comparador de una coincidencia perceptual. La carpeta de 100 000 entradas estaba en tmpfs. La primera página tardó 94 ms y el listado completo 2 739 ms en esa ejecución.

La verificación semántica comprobó el protocolo, el cambio de modelo y dimensión, la consulta y la eliminación con un servidor de loopback que devuelve vectores sintéticos. Quedan pendientes la precisión de un modelo instalado, los ensayos sostenidos en equipos antiguos, la búsqueda multimodal y los benchmarks comparativos.
