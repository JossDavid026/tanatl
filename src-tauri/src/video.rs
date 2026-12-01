//! WebKitGTK plays and seeks through HTTP. Serve only explicitly selected files
//! over loopback, with a new, unguessable URL for each selection.
use gtk::gio;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    fs::{File, OpenOptions},
    io::{self, Read},
    os::unix::fs::{FileExt, OpenOptionsExt},
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    thread,
};
use tiny_http::{Header, Method, Request, Response, Server, StatusCode};

struct Video {
    token: String,
    file: File,
    length: u64,
    mime: String,
    closed: AtomicBool,
}

struct Stream {
    video: Arc<Video>,
    offset: u64,
    remaining: u64,
}

impl Read for Stream {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if self.video.closed.load(Ordering::Relaxed) {
            return Err(io::ErrorKind::ConnectionAborted.into());
        }
        let limit = self.remaining.min(buffer.len() as u64) as usize;
        let size = self.video.file.read_at(&mut buffer[..limit], self.offset)?;
        self.offset += size as u64;
        self.remaining -= size as u64;
        Ok(size)
    }
}

#[derive(Default)]
pub(crate) struct Videos {
    server: Mutex<Option<Arc<Server>>>,
    active: Arc<Mutex<HashMap<String, Arc<Video>>>>,
}

impl Videos {
    pub(crate) fn prepare(&self, label: String, path: &str) -> Result<Value, String> {
        let path = Path::new(path);
        if !path.is_absolute() {
            return Err("Selecciona una ruta de video válida.".into());
        }
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(path)
            .map_err(|e| format!("No se pudo abrir el video: {e}"))?;
        let metadata = file.metadata().map_err(|e| e.to_string())?;
        if !metadata.is_file() || metadata.len() == 0 {
            return Err("El video debe ser un archivo con contenido.".into());
        }
        let (mime, _) = gio::content_type_guess(Some(path), &[]);
        if !mime.starts_with("video/") && mime != "application/vnd.rn-realmedia" {
            return Err("No se pudo identificar el formato de video.".into());
        }
        let mut random = [0; 16];
        getrandom::fill(&mut random).map_err(|_| "No se pudo generar la URL del video.")?;
        let token = hex::encode(random);
        let address = self.address()?;
        let video = Arc::new(Video {
            token: token.clone(),
            file,
            length: metadata.len(),
            mime: mime.to_string(),
            closed: AtomicBool::new(false),
        });
        if let Some(old) = self.active.lock().unwrap().insert(label, video) {
            old.closed.store(true, Ordering::Relaxed);
        }
        Ok(json!({"ok":1,"id":token,"url":format!("http://{address}/{token}")}))
    }

    pub(crate) fn release(&self, label: &str, token: Option<&str>) {
        let mut active = self.active.lock().unwrap();
        if active
            .get(label)
            .is_some_and(|video| token.is_none_or(|token| video.token == token))
        {
            if let Some(video) = active.remove(label) {
                video.closed.store(true, Ordering::Relaxed);
            }
        }
    }

    fn address(&self) -> Result<String, String> {
        let mut server = self.server.lock().unwrap();
        if let Some(server) = server.as_ref() {
            return Ok(server.server_addr().to_string());
        }
        let listener = Arc::new(
            Server::http("127.0.0.1:0")
                .map_err(|e| format!("No se pudo iniciar el visor de video: {e}"))?,
        );
        let address = listener.server_addr().to_string();
        for _ in 0..3 {
            let listener = listener.clone();
            let active = self.active.clone();
            let address = address.clone();
            thread::spawn(move || {
                while let Ok(request) = listener.recv() {
                    serve(request, &address, &active);
                }
            });
        }
        *server = Some(listener);
        Ok(address)
    }
}

fn serve(request: Request, address: &str, active: &Mutex<HashMap<String, Arc<Video>>>) {
    let host = request
        .headers()
        .iter()
        .find(|header| header.field.equiv("Host"));
    let token = request.url().strip_prefix('/');
    if !host.is_some_and(|header| header.value.as_str() == address)
        || !matches!(request.method(), Method::Get | Method::Head)
    {
        let _ = request.respond(Response::empty(404));
        return;
    }
    let video = active
        .lock()
        .unwrap()
        .values()
        .find(|video| Some(video.token.as_str()) == token)
        .cloned();
    let Some(video) = video else {
        let _ = request.respond(Response::empty(404));
        return;
    };

    let total = video.length;
    let range = request
        .headers()
        .iter()
        .find(|header| header.field.equiv("Range"));
    let (status, start, end) = if let Some(range) = range {
        let Some((start, end)) = byte_range(range.value.as_str(), total) else {
            let response = Response::empty(416)
                .with_header(make_header("Content-Range", &format!("bytes */{total}")));
            let _ = request.respond(response);
            return;
        };
        (206, start, end)
    } else {
        (200, 0, total - 1)
    };
    let size = end - start + 1;
    let mut headers = vec![
        make_header("Content-Type", &video.mime),
        make_header("Accept-Ranges", "bytes"),
        make_header("Cache-Control", "no-store"),
        make_header("X-Content-Type-Options", "nosniff"),
    ];
    if status == 206 {
        headers.push(make_header(
            "Content-Range",
            &format!("bytes {start}-{end}/{total}"),
        ));
    }
    let stream = Stream {
        video,
        offset: start,
        remaining: size,
    };
    let _ = request.respond(Response::new(
        StatusCode(status),
        headers,
        stream,
        Some(size as usize),
        None,
    ));
}

fn make_header(name: &str, value: &str) -> Header {
    Header::from_bytes(name, value).expect("ASCII media response headers")
}

fn byte_range(header: &str, length: u64) -> Option<(u64, u64)> {
    let (start, end) = header.strip_prefix("bytes=")?.split_once('-')?;
    let last = length.checked_sub(1)?;
    let (start, end) = if start.is_empty() {
        let suffix = end.parse::<u64>().ok()?.min(length);
        (length - suffix, last)
    } else {
        (
            start.parse().ok()?,
            if end.is_empty() {
                last
            } else {
                end.parse::<u64>().ok()?.min(last)
            },
        )
    };
    (start <= end).then_some((start, end))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges_handle_seeks_suffixes_and_large_files() {
        const SIZE: u64 = 44 * 1024 * 1024 * 1024;
        assert_eq!(byte_range("bytes=200-", SIZE), Some((200, SIZE - 1)));
        assert_eq!(byte_range("bytes=-25", 500), Some((475, 499)));
        assert_eq!(byte_range("bytes=425-900", 500), Some((425, 499)));
        assert_eq!(byte_range("bytes=500-", 500), None);
        assert_eq!(byte_range("bytes=0-1,4-8", 500), None);
    }
}
