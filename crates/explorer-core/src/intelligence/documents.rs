use std::{
    fs::File,
    io::{Cursor, Read, Seek, Write},
    path::Path,
    process::{Command, Stdio},
    sync::atomic::AtomicBool,
    time::Duration,
};

const MAX_TEXT: usize = 256 * 1024;
const MAX_XML: usize = 4 * 1024 * 1024;
pub(super) const FAMILY: &[&str] = &[
    "txt", "md", "markdown", "rs", "js", "ts", "py", "c", "h", "cpp", "go", "java", "css", "sh",
    "toml", "yaml", "yml", "json", "sql", "html", "htm", "pdf", "docx", "odt", "log",
];

pub(super) fn memory_input(bytes: &[u8]) -> Result<Stdio, String> {
    let fd = rustix::fs::memfd_create("tanatl-input", rustix::fs::MemfdFlags::CLOEXEC)
        .map_err(|e| e.to_string())?;
    let mut file = File::from(fd);
    file.write_all(bytes)
        .and_then(|_| file.rewind())
        .map_err(|e| e.to_string())?;
    Ok(Stdio::from(file))
}

pub(super) fn extract(ext: &str, bytes: &[u8], cancel: &AtomicBool) -> Result<String, String> {
    let text = match ext {
        "pdf" => pdf(bytes, cancel)?,
        "docx" | "odt" => xml_package(ext, bytes)?,
        "html" | "htm" => html(std::str::from_utf8(bytes).map_err(|e| e.to_string())?),
        _ => {
            let text = std::str::from_utf8(bytes).map_err(|e| e.to_string())?;
            if text.contains('\0') {
                return Err("El contenido no es texto UTF-8".into());
            }
            text.to_owned()
        }
    };
    let end = text.floor_char_boundary(text.len().min(MAX_TEXT));
    Ok(text[..end].to_owned())
}

pub(super) fn sensitive(text: &str) -> bool {
    text.lines().any(|line| {
        let line = line.trim();
        (line.starts_with("-----BEGIN ") && line.contains("PRIVATE KEY-----"))
            || line.split_once('=').is_some_and(|(key, value)| {
                !value.trim().is_empty()
                    && matches!(
                        key.trim().to_ascii_lowercase().as_str(),
                        "aws_access_key_id"
                            | "aws_secret_access_key"
                            | "password"
                            | "client_secret"
                            | "api_key"
                            | "access_token"
                    )
            })
    })
}

fn xml_package(ext: &str, bytes: &[u8]) -> Result<String, String> {
    let mut zip = zip::ZipArchive::new(Cursor::new(bytes)).map_err(|e| e.to_string())?;
    if zip.len() > 2048 {
        return Err("El documento supera el máximo de miembros ZIP".into());
    }
    let name = if ext == "docx" {
        "word/document.xml"
    } else {
        "content.xml"
    };
    let entry = zip.by_name(name).map_err(|e| e.to_string())?;
    if entry.size() > MAX_XML as u64 || entry.encrypted() {
        return Err("El contenido XML está cifrado o supera el límite".into());
    }
    let mut xml = String::new();
    entry
        .take(MAX_XML as u64 + 1)
        .read_to_string(&mut xml)
        .map_err(|e| e.to_string())?;
    if xml.len() > MAX_XML {
        return Err("El documento supera el límite de texto XML".into());
    }
    let options = roxmltree::ParsingOptions {
        allow_dtd: false,
        nodes_limit: 150_000,
    };
    let dom = roxmltree::Document::parse_with_options(&xml, options).map_err(|e| e.to_string())?;
    let namespace = if ext == "docx" {
        "http://schemas.openxmlformats.org/wordprocessingml/2006/main"
    } else {
        "urn:oasis:names:tc:opendocument:xmlns:text:1.0"
    };
    let mut output = String::new();
    for paragraph in dom.descendants().filter(|node| {
        node.has_tag_name((namespace, "p")) || (ext == "odt" && node.has_tag_name((namespace, "h")))
    }) {
        for item in paragraph.descendants().filter(|n| n.is_text()) {
            let relevant = ext == "odt"
                || item
                    .parent()
                    .is_some_and(|parent| parent.has_tag_name((namespace, "t")));
            if relevant {
                output.push_str(item.text().unwrap_or(""));
            }
        }
        output.push('\n');
        if output.len() >= MAX_TEXT {
            break;
        }
    }
    Ok(output)
}

fn html(source: &str) -> String {
    // The index stores text only. Ignore tags, comments and executable raw-text sections.
    let lower = source.to_ascii_lowercase();
    let mut rest = 0;
    let mut output = String::new();
    while rest < source.len() && output.len() < MAX_TEXT {
        let Some(next) = source[rest..].find('<').map(|i| rest + i) else {
            output.push_str(&source[rest..]);
            break;
        };
        output.push_str(&source[rest..next]);
        let tail = &lower[next..];
        if tail.starts_with("<!--") {
            rest = tail.find("-->").map_or(source.len(), |i| next + i + 3);
            continue;
        }
        let tag = tail[1..]
            .split(|c: char| !c.is_ascii_alphanumeric())
            .next()
            .unwrap_or("");
        let Some(end) = tag_end(source, next + 1) else {
            break;
        };
        rest = end + 1;
        if matches!(tag, "script" | "style" | "template") {
            let Some(close) = lower[rest..].find(&format!("</{tag}")).map(|i| rest + i) else {
                break;
            };
            rest = tag_end(source, close + 2).map_or(source.len(), |i| i + 1);
        }
        output.push(' ');
    }
    output
        .replace("&nbsp;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&amp;", "&")
}

fn tag_end(source: &str, start: usize) -> Option<usize> {
    let mut quote = None;
    for (offset, b) in source.as_bytes()[start..].iter().copied().enumerate() {
        if quote == Some(b) {
            quote = None;
        } else if quote.is_none() {
            if b == b'>' {
                return Some(start + offset);
            }
            if b == b'\'' || b == b'"' {
                quote = Some(b);
            }
        }
    }
    None
}

fn pdf(bytes: &[u8], cancel: &AtomicBool) -> Result<String, String> {
    if !Path::new("/usr/bin/pdftotext").is_file()
        || !Path::new("/usr/bin/bwrap").is_file()
        || !Path::new("/usr/bin/prlimit").is_file()
    {
        return Err("PDF requiere Poppler, bubblewrap y prlimit".into());
    }
    let mut command = Command::new("/usr/bin/bwrap");
    command.env_clear().args([
        "--unshare-all",
        "--die-with-parent",
        "--cap-drop",
        "ALL",
        "--ro-bind",
        "/usr",
        "/usr",
    ]);
    for path in ["/bin", "/lib", "/lib64", "/etc/ld.so.cache"] {
        if Path::new(path).exists() {
            command.args(["--ro-bind", path, path]);
        }
    }
    command.args([
        "--proc",
        "/proc",
        "--dev",
        "/dev",
        "--ro-bind-data",
        "0",
        "/document.pdf",
        "--remount-ro",
        "/",
        "--",
        "/usr/bin/prlimit",
        "--as=402653184",
        "--cpu=6",
        "--core=0",
        "--",
        "/usr/bin/pdftotext",
        "-enc",
        "UTF-8",
        "-l",
        "60",
        "/document.pdf",
        "-",
    ]);
    let result = crate::local_command::run_with_input(
        &mut command,
        Duration::from_secs(12),
        MAX_TEXT,
        cancel,
        memory_input(bytes)?,
    )?;
    if !result.status.success() {
        return Err("No se pudo extraer el PDF en el entorno aislado".into());
    }
    String::from_utf8(result.stdout).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packages_extract_only_the_named_paragraph_stream() {
        for (ext, path, xml) in [
            (
                "odt",
                "content.xml",
                r#"<root xmlns:t="urn:oasis:names:tc:opendocument:xmlns:text:1.0"><t:p>Red privada</t:p><otro>Fuera</otro></root>"#,
            ),
            (
                "docx",
                "word/document.xml",
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:p><w:r><w:t>Red privada</w:t></w:r><w:instrText>Fuera</w:instrText></w:p></w:document>"#,
            ),
        ] {
            let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
            zip.start_file(path, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(xml.as_bytes()).unwrap();
            zip.start_file("other.xml", zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(b"Fuera").unwrap();
            let bytes = zip.finish().unwrap().into_inner();
            assert_eq!(
                extract(ext, &bytes, &AtomicBool::new(false)).unwrap(),
                "Red privada\n"
            );
        }
    }

    #[test]
    #[ignore = "requires Poppler, prlimit and a working bubblewrap user namespace"]
    fn pdf_text_is_read_in_the_isolated_reader() {
        let stream = b"BT /F1 12 Tf 10 50 Td (Tanatl PDF) Tj ET";
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 120 120] /Resources << /Font << /F1 5 0 R >> >> /Contents 4 0 R >>".to_owned(),
            format!("<< /Length {} >>\nstream\n{}\nendstream",stream.len(),std::str::from_utf8(stream).unwrap()),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned(),
        ];
        let mut data = "%PDF-1.4\n".to_owned();
        let mut offsets = Vec::new();
        for (i, object) in objects.iter().enumerate() {
            offsets.push(data.len());
            data.push_str(&format!("{} 0 obj\n{object}\nendobj\n", i + 1));
        }
        let xref = data.len();
        data.push_str("xref\n0 6\n0000000000 65535 f \n");
        for offset in offsets {
            data.push_str(&format!("{offset:010} 00000 n \n"));
        }
        data.push_str(&format!(
            "trailer\n<< /Size 6 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n"
        ));
        assert!(extract("pdf", data.as_bytes(), &AtomicBool::new(false))
            .unwrap()
            .contains("Tanatl PDF"));
    }
}
