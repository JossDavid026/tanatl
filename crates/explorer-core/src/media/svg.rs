//! A deliberately bounded SVG subset, rasterized before it reaches WebKit.
use super::check_dimensions;
use image::{DynamicImage, RgbaImage};
use std::borrow::Cow;

const MAX_SVG_BYTES: usize = 2 * 1024 * 1024;
const MAX_SVG_NODES: u32 = 20_000;

// Many vector exporters include the SVG 1.1 PUBLIC declaration. It is only
// metadata: discard it without resolving its URL. Internal subsets/entities
// remain forbidden, as they can expand input far beyond our byte/node limits.
fn without_doctype(text: &str) -> Result<Cow<'_, str>, String> {
    let mut rest = text.trim_start_matches('\u{feff}');
    loop {
        rest = rest.trim_start();
        let terminator = if rest.starts_with("<?") {
            "?>"
        } else if rest.starts_with("<!--") {
            "-->"
        } else {
            break;
        };
        let end = rest
            .find(terminator)
            .ok_or("El encabezado SVG no es válido")?;
        rest = &rest[end + terminator.len()..];
    }
    if !rest.starts_with("<!DOCTYPE") {
        return Ok(Cow::Borrowed(text));
    }
    let start = text.len() - rest.len();
    let mut quote = None;
    for (index, character) in rest.char_indices().skip(9) {
        if let Some(delimiter) = quote {
            if character == delimiter {
                quote = None;
            }
        } else {
            match character {
                '\'' | '"' => quote = Some(character),
                '[' => return Err("Las entidades y DTD internas SVG están desactivadas".into()),
                '>' => {
                    let mut clean = String::with_capacity(text.len());
                    clean.push_str(&text[..start]);
                    clean.push_str(&rest[index + 1..]);
                    return Ok(Cow::Owned(clean));
                }
                _ => {}
            }
        }
    }
    Err("La declaración DOCTYPE del SVG no es válida".into())
}

pub(super) fn decode(input: &[u8], side: u32) -> Result<DynamicImage, String> {
    if input.len() > MAX_SVG_BYTES {
        return Err("El SVG supera el límite de 2 MiB".into());
    }
    let text = std::str::from_utf8(input).map_err(|_| "El SVG debe usar UTF-8")?;
    let text = without_doctype(text)?;
    let document = roxmltree::Document::parse_with_options(
        &text,
        roxmltree::ParsingOptions {
            allow_dtd: false,
            nodes_limit: MAX_SVG_NODES,
        },
    )
    .map_err(|e| format!("El SVG no es válido: {e}"))?;
    for node in document.descendants().filter(|node| node.is_element()) {
        if node.ancestors().take(66).count() > 64 {
            return Err("El SVG supera los 64 niveles de anidamiento".into());
        }
        // References and filters can expand a small document into unbounded
        // rendering work. The preview subset deliberately excludes them.
        if matches!(
            node.tag_name().name().to_ascii_lowercase().as_str(),
            "script"
                | "foreignobject"
                | "image"
                | "use"
                | "filter"
                | "animate"
                | "animatetransform"
                | "animatemotion"
                | "set"
        ) {
            return Err(
                "El SVG contiene elementos activos, referencias o filtros no compatibles".into(),
            );
        }
        for attribute in node.attributes() {
            let name = attribute.name().to_ascii_lowercase();
            if name.starts_with("on") || (name == "href" && !attribute.value().starts_with('#')) {
                return Err(
                    "Las referencias externas y los manejadores de eventos SVG están desactivados"
                        .into(),
                );
            }
        }
    }
    let mut options = resvg::usvg::Options::default();
    // Never use the default resolver: it is allowed to open arbitrary local
    // files. Embedded images are disabled as well, including nested SVG data.
    options.image_href_resolver.resolve_string = Box::new(|_, _| None);
    options.image_href_resolver.resolve_data = Box::new(|_, _, _| None);
    options.font_family = "DejaVu Sans".into();
    for font in [
        "/usr/share/fonts/TTF/DejaVuSans.ttf",
        "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
    ] {
        if let Ok(bytes) = super::read_input(std::path::Path::new(font), 8 * 1024 * 1024) {
            options.fontdb_mut().load_font_data(bytes);
            options.fontdb_mut().set_sans_serif_family("DejaVu Sans");
            break;
        }
    }
    let tree = resvg::usvg::Tree::from_xmltree(&document, &options)
        .map_err(|e| format!("No se pudo decodificar el SVG: {e}"))?;
    let size = tree.size();
    check_dimensions(size.width().ceil() as u32, size.height().ceil() as u32, 0)?;
    let scale = (side as f32 / size.width().max(size.height())).min(1.0);
    let width = (size.width() * scale).ceil().max(1.0) as u32;
    let height = (size.height() * scale).ceil().max(1.0) as u32;
    let mut pixmap = resvg::tiny_skia::Pixmap::new(width, height)
        .ok_or("No se pudo reservar memoria para la vista previa SVG")?;
    // Opaque white avoids passing premultiplied-alpha bytes as straight RGBA.
    pixmap.fill(resvg::tiny_skia::Color::WHITE);
    resvg::render(
        &tree,
        resvg::tiny_skia::Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    let rgba = RgbaImage::from_raw(width, height, pixmap.take())
        .ok_or("Los píxeles del SVG no son válidos")?;
    Ok(DynamicImage::ImageRgba8(rgba))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standard_svg_doctypes_render_without_loading_a_dtd() {
        for declaration in [
            r#"<!DOCTYPE svg PUBLIC "-//W3C//DTD SVG 1.1//EN" "http://www.w3.org/Graphics/SVG/1.1/DTD/svg11.dtd">"#,
            r#"<!DOCTYPE svg SYSTEM 'file:///definitely-not-a-real-dtd'>"#,
            "<!DOCTYPE svg>",
        ] {
            let svg = format!(
                r#"<?xml version="1.0" standalone="no"?>
<!-- Exported vector -->
{declaration}
<svg xmlns="http://www.w3.org/2000/svg" width="48" height="32"><rect width="48" height="32" fill="red"/></svg>"#
            );
            let image = decode(svg.as_bytes(), 200).unwrap();
            assert_eq!((image.width(), image.height()), (48, 32));
            assert_eq!(image.to_rgba8().get_pixel(20, 20).0, [255, 0, 0, 255]);
        }
    }

    #[test]
    fn doctype_entities_and_internal_subsets_remain_disabled() {
        for declaration in [
            r#"<!DOCTYPE svg [<!ENTITY a SYSTEM "file:///etc/passwd">]>"#,
            r#"<!DOCTYPE svg [<!ENTITY a "expanded">]>"#,
            r#"<!DOCTYPE svg [<!ENTITY % a SYSTEM "https://example.invalid/a">%a;]>"#,
        ] {
            let svg = format!(
                r#"{declaration}<svg xmlns="http://www.w3.org/2000/svg" width="48" height="32"><text>&a;</text></svg>"#
            );
            assert!(decode(svg.as_bytes(), 200).is_err());
        }
    }
}
