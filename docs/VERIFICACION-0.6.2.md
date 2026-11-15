# Tanatl 0.6.2 — instalación y repositorio

Comprobado el 2026-11-15 en **IdeapadS81** (CachyOS/Wayland).

La versión publicada e instalada es `tanatl 0.6.2-1`. El código de la versión
corresponde al tag `v0.6.2`, commit `5cf1924e94471d2e3b10cb47f5b895e48802ce40`,
en la rama `fix/menu-barra-lateral`.

## Instalación comprobada

- `pacman -Q tanatl`: `tanatl 0.6.2-1`.
- `pacman -Qkk tanatl`: 28 archivos, ninguno alterado.
- `/usr/bin/tanatl` coincide byte por byte con el binario del paquete firmado
  descargado del repositorio principal y del espejo.
- Se abrió la aplicación instalada y se comprobó con AT-SPI que su panel de vista
  previa muestra un HEIC sintético válido de 320×180 píxeles.
- `getThumb`, `imageBytes` y `quickPreview` también leyeron ese HEIC correctamente,
  usando la sonda de explorer-core y directorios temporales de configuración/caché.

El archivo que motivó el reporte HEIC estaba vacío (0 bytes). No se modificó ni
se incluyó en Git. Hace falta obtener otra copia con contenido desde su origen;
este caso no requirió cambiar el decodificador.

## Distribución comprobada

Se descargaron por HTTPS la base, el paquete y sus firmas desde ambos servidores:

- Principal: `https://dvgos.dvguzman.com/x86_64/`.
- Espejo: `https://espejo-dvgos.dvguzman.com/x86_64/`.

Ambos anuncian `tanatl 0.6.2-1`, contienen los mismos bytes y sus firmas son válidas
con la llave pública DVG `E0FEECD6C3C160683FEDEE34269DE0E9473B2275`.

| Artefacto | SHA256 |
| --- | --- |
| `tanatl-0.6.2-1-x86_64.pkg.tar.zst` | `0cf39b99f00b531f3f0424089693c4e42eab697d25be3bb8e56317502caac58a` |
| `/usr/bin/tanatl` | `a5407214b65d7f092e202139279b4c698507dcce57d31d5ab1bb4da8f58327f8` |
| `dvg-os.db` al 2026-11-15 | `6b52d7a4c681072c673b76d78df5a3dd717aac1d7506b921a1aad37717fd7a13` |

La base completa cambia al publicar otras aplicaciones; el paquete Tanatl
conserva los bytes de la entrega del 2026-11-09. El PKGBUILD de DVG OS ya declara
`pkgver=0.6.2` y `pkgrel=1`. No fue necesario reconstruir, reinstalar ni volver a
publicar el mismo paquete. La aplicación quedó abierta desde `/usr/bin/tanatl`.

Esta revisión añade documentación de entrega. No cambia código, versión,
configuración del usuario ni firmas. El informe de pruebas de la publicación
original aprobó 117 pruebas core y 108 comprobaciones nativas; esas pruebas no
se repitieron para esta actualización documental.
