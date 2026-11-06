//! A deliberately bounded SVG subset, rasterized before it reaches WebKit.
use super::check_dimensions;
use image::{DynamicImage, RgbaImage};

const MAX_SVG_BYTES: usize = 2 * 1024 * 1024;
const MAX_SVG_NODES: u32 = 20_000;

pub(super) fn decode(input: &[u8], side: u32) -> Result<DynamicImage, String> {
    if input.len() > MAX_SVG_BYTES {
        return Err("SVG exceeds the 2 MiB limit".into());
    }
    let text = std::str::from_utf8(input).map_err(|_| "SVG must be UTF-8")?;
    let document = roxmltree::Document::parse_with_options(
        text,
        roxmltree::ParsingOptions {
            allow_dtd: false,
            nodes_limit: MAX_SVG_NODES,
        },
    )
    .map_err(|e| format!("Invalid SVG: {e}"))?;
    for node in document.descendants().filter(|node| node.is_element()) {
        if node.ancestors().take(66).count() > 64 {
            return Err("SVG nesting exceeds 64 levels".into());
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
            return Err("SVG contains unsupported active, referenced or filtered content".into());
        }
        for attribute in node.attributes() {
            let name = attribute.name().to_ascii_lowercase();
            if name.starts_with("on") || (name == "href" && !attribute.value().starts_with('#')) {
                return Err("SVG external references and event handlers are disabled".into());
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
    let tree = resvg::usvg::Tree::from_str(text, &options)
        .map_err(|e| format!("SVG decode failed: {e}"))?;
    let size = tree.size();
    check_dimensions(size.width().ceil() as u32, size.height().ceil() as u32, 0)?;
    let scale = (side as f32 / size.width().max(size.height())).min(1.0);
    let width = (size.width() * scale).ceil().max(1.0) as u32;
    let height = (size.height() * scale).ceil().max(1.0) as u32;
    let mut pixmap =
        resvg::tiny_skia::Pixmap::new(width, height).ok_or("Cannot allocate SVG preview")?;
    // Opaque white avoids passing premultiplied-alpha bytes as straight RGBA.
    pixmap.fill(resvg::tiny_skia::Color::WHITE);
    resvg::render(
        &tree,
        resvg::tiny_skia::Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    let rgba = RgbaImage::from_raw(width, height, pixmap.take()).ok_or("Invalid SVG pixels")?;
    Ok(DynamicImage::ImageRgba8(rgba))
}
