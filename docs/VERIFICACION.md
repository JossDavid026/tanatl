# Verificación — 6 de noviembre de 2026

Código probado: `559cab2851a99f0865c1bc65f3440760eb379731`. Host **IdeapadS81**, AMD A4-9125, 2 núcleos lógicos, aproximadamente 14 GiB utilizables de RAM; KDE/Wayland y WebKitGTK 2.54.2. Ejecutable optimizado construido en **completa** (Debian 13) y ejecutado en esta laptop CachyOS.

## Consumo medido

Se incluyen el proceso Rust y todos sus descendientes WebKit. **PSS** reparte las páginas compartidas entre procesos; sumar RSS las cuenta repetidas veces. CPU es tiempo de procesador dividido entre tiempo real: **100 % equivale a un núcleo** (200 % a los dos de esta laptop).

Los siguientes valores son promedios de las últimas 15 muestras de un segundo tras cargar cada escena; la vista clara tuvo 8 muestras. Los datos completos, incluidas las fases de trabajo, están en `rendimiento-2026-11-06.json`.

| Escena estabilizada | PSS MiB | RSS agregado MiB | CPU de un núcleo |
| --- | ---: | ---: | ---: |
| DVG OS: dos paneles y miniaturas | 286.0 | 507.7 | 0.39 % |
| Claro: archivos y carpetas | 248.5 | 465.9 | 0.49 % |
| Oscuro: carpeta con 72 imágenes | 277.5 | 496.1 | 0.26 % |
| Explorer y visor de fotos abierto | 370.4 | 748.6 | 0.19 % |

En desplazamiento automático por una carpeta con **72 PNG**, el CPU promedió **45.51 % de un núcleo** y alcanzó un pico de **116.68 %** (aproximadamente 58 % de la capacidad total de ambos núcleos). Tras finalizar las miniaturas volvió al nivel de reposo indicado arriba. La memoria se mantuvo acotada durante la prueba. Las imágenes son copias de cuatro fondos DVG; el ensayo verifica navegación y carga diferida, no diversidad de todos los formatos posibles.

La captura usa un arnés opcional `qa` sobre código optimizado; el ejecutable instalado se construyó sin ese arnés. Es una medición puntual de esta configuración, no un requisito mínimo garantizado para todas las carpetas y equipos.

## Comprobaciones

- **30 pruebas Rust**: colisiones, enlaces, fallos parciales, movimientos atómicos, EXDEV real, persistencia, imágenes, límites, búsqueda y métricas.
- Interfaz: sintaxis, compatibilidad del puente, nombres hostiles, diálogos, cachés, carga diferida, orden de guardado, cancelación y fallos de copia/movimiento.
- **24 comprobaciones nativas Tauri/WebKit**: clic bajo CSP real, creación por diálogo, tres temas, archivos, movimiento, papelera, búsqueda, sesión y ventana Photos. El visor también se comprueba frente a formato no admitido y recuperación posterior, y se revisa el estilo calculado de su barra.
- Ejecutable release: bibliotecas locales resueltas, hash idéntico entre completa e instalación local; arnés QA ausente.

## Límites de esta etapa

Pendientes: conexión/descubrimiento SMB desde la interfaz, movimiento entre volúmenes, arrastre saliente, borrado permanente, miniaturas de vídeo y formatos adicionales. Los recursos ya montados se navegan como carpetas. GIF muestra el primer fotograma. La vista de foto se limita a 2048 px; los originales se conservan.

## Evidencia

- [DVG OS](capturas/01-dvg.png)
- [Claro](capturas/02-claro.png)
- [Oscuro con imágenes](capturas/03-imagenes.png)
- [Visor DVG](capturas/04-fotos-dvg.png)

SHA-256 del ejecutable sin QA: `059e9ac96f646b91718d1a4af02b7248715372b4a2adf85d86812acef498b1f0`.
