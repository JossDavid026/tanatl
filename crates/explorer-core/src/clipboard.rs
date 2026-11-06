use crate::{files::run, ExplorerCore};
use serde_json::{json, Value};
use std::{
    io::Write,
    path::Path,
    process::{Command, Stdio},
};

const FILES_MIME: &str = "x-special/gnome-copied-files";

pub(crate) fn call(
    core: &ExplorerCore,
    method: &str,
    args: &[Value],
) -> Option<Result<Value, String>> {
    Some(match method {
        "clipSet" => {
            (|| {
                let value = args.first().ok_or("Faltan los datos del portapapeles")?;
                let paths = value
                    .get("paths")
                    .and_then(Value::as_array)
                    .ok_or("Las rutas del portapapeles deben ser una lista")?;
                let action = value
                    .get("action")
                    .and_then(Value::as_str)
                    .unwrap_or("copy");
                if !["cut", "copy", ""].contains(&action) {
                    return Err("La acción del portapapeles debe ser copiar o cortar".into());
                }
                let mut urls = Vec::new();
                for path in paths {
                    let path = path
                        .as_str()
                        .ok_or("Las rutas del portapapeles deben ser texto")?;
                    if path.contains('\0') || !Path::new(path).is_absolute() {
                        return Err("Las rutas del portapapeles deben ser absolutas y no contener bytes NUL".into());
                    }
                    urls.push(
                        url::Url::from_file_path(path)
                            .map_err(|_| "La ruta del portapapeles no es válida")?
                            .to_string(),
                    );
                }
                let mut data = json!({"paths":paths,"action":action,"scope":"app"});
                let system = (|| -> Result<(), String> {
                    let mut child = Command::new("wl-copy")
                        .args(["--type", FILES_MIME])
                        .stdin(Stdio::piped())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .spawn()
                        .map_err(|e| e.to_string())?;
                    let text = if urls.is_empty() {
                        String::new()
                    } else {
                        format!(
                            "{}\n{}",
                            if action == "cut" { "cut" } else { "copy" },
                            urls.join("\n")
                        )
                    };
                    let written = child
                        .stdin
                        .take()
                        .ok_or("No se pudo abrir el canal del portapapeles")?
                        .write_all(text.as_bytes());
                    let status = child.wait().map_err(|e| e.to_string())?;
                    written.map_err(|e| e.to_string())?;
                    if !status.success() {
                        return Err("wl-copy no pudo acceder al portapapeles de Wayland".into());
                    }
                    Ok(())
                })();
                if system.is_ok() {
                    data["scope"] = json!("system");
                }
                let scope = data["scope"].clone();
                *core
                    .clipboard
                    .lock()
                    .map_err(|_| "No se pudo acceder al portapapeles interno")? = data;
                Ok(json!({"ok":1,"scope":scope}))
            })()
        }
        "clipGet" => (|| {
            // A successful read with no file URIs clears stale internal file selections.
            if let Ok(text) =
                run(Command::new("wl-paste").args(["--no-newline", "--type", FILES_MIME]))
            {
                return Ok(parse(&text));
            }
            // A healthy clipboard containing plain text must not revive old in-app files.
            if run(Command::new("wl-paste").arg("--list-types")).is_ok() {
                return Ok(parse(""));
            }
            let mut fallback = core
                .clipboard
                .lock()
                .map_err(|_| "No se pudo acceder al portapapeles interno")?
                .clone();
            fallback["scope"] = json!("app");
            Ok(fallback)
        })(),
        _ => return None,
    })
}

fn parse(text: &str) -> Value {
    let mut action = "copy";
    let mut paths = Vec::new();
    for line in text.lines().map(str::trim).filter(|s| !s.is_empty()) {
        if line == "cut" || line == "copy" {
            action = line;
            continue;
        }
        if let Ok(url) = url::Url::parse(line) {
            if let Ok(path) = url.to_file_path() {
                paths.push(path);
            }
        }
    }
    json!({"paths":paths,"action":if paths.is_empty(){""}else{action},"scope":"system"})
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn clipboard_decodes_uris_without_executing_text() {
        let parsed = parse(
            "cut\r\nfile:///tmp/a%20b%20%C3%B1\nhttps://example.com/no\nfile://remote/path\n",
        );
        assert_eq!(parsed["paths"], json!(["/tmp/a b ñ"]));
        assert_eq!(parsed["action"], "cut");
        assert_eq!(parse("")["paths"], json!([]));
    }
}
