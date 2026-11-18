//! Browse the central directory without expanding the archive. Only the selected
//! regular image is materialized, in a private temporary file.
use crate::{media, search, string_arg};
use serde_json::{json, Value};
use std::{
    fs::{File, OpenOptions},
    io::{self, BufReader, Read},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};
use zip::{read::ZipFileEntry, unstable::read::ZipIterable};

fn revision(file: &File) -> Result<String, String> {
    let m = file.metadata().map_err(|e| e.to_string())?;
    if !m.is_file() {
        return Err("Selecciona un archivo ZIP regular.".into());
    }
    Ok(format!(
        "{}:{}:{}:{}:{}",
        m.dev(),
        m.ino(),
        m.len(),
        m.ctime(),
        m.ctime_nsec()
    ))
}

fn photo_name(entry: &ZipFileEntry<'_>) -> Option<String> {
    if !entry.is_file() {
        return None;
    }
    let name = entry.name().ok()?.replace('\\', "/");
    if name.len() > 4096
        || name.contains('\0')
        || name.starts_with('/')
        || name
            .split('/')
            .any(|part| part.is_empty() || part == ".." || part == ".")
    {
        return None;
    }
    let ext = Path::new(&name).extension()?.to_str()?.to_lowercase();
    search::is_image(&ext).then_some(name)
}

pub(crate) fn call(method: &str, args: &[Value]) -> Result<Value, String> {
    let path = Path::new(string_arg(args, 0)?);
    if !path.is_absolute() {
        return Err("Se necesita la ruta completa del ZIP.".into());
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(rustix::fs::OFlags::NONBLOCK.bits() as i32)
        .open(path)
        .map_err(|e| format!("No se pudo abrir el ZIP: {e}"))?;
    let version = revision(&file)?;
    let changed = "El ZIP cambió. Ciérralo y vuelve a abrirlo.";
    let mut archive = ZipIterable::try_new(BufReader::new(&file), Default::default())
        .map_err(|e| format!("No se pudo leer el ZIP: {e}"))?;
    if archive.len() > 50_000 {
        return Err(
            "El ZIP supera las 50 000 entradas. Ábrelo en el gestor de comprimidos.".into(),
        );
    }
    let members = archive.files().map_err(|e| e.to_string())?;
    if method == "zipPhotoList" {
        let mut images = Vec::new();
        let mut name_bytes = 0;
        for (index, entry) in members.enumerate() {
            let entry = entry.map_err(|e| format!("No se pudo leer el índice ZIP: {e}"))?;
            if let Some(name) = photo_name(&entry) {
                name_bytes += name.len();
                if images.len() >= 5000 || name_bytes > 2_000_000 {
                    return Err("La lista de fotos es demasiado extensa. Abre el ZIP en el gestor de comprimidos.".into());
                }
                images.push(json!({"index":index,"name":name}));
            }
        }
        if version != revision(&file)? {
            return Err(changed.into());
        }
        return Ok(json!({"ok":1,"version":version,"images":images}));
    }
    if string_arg(args, 1)? != version {
        return Err(changed.into());
    }
    let index = args
        .get(2)
        .and_then(Value::as_u64)
        .and_then(|n| usize::try_from(n).ok())
        .ok_or("Selecciona una foto del ZIP.")?;
    let entry = members
        .nth(index)
        .ok_or("La foto ya no está en el ZIP.")?
        .map_err(|e| e.to_string())?;
    let name = photo_name(&entry).ok_or("La entrada no es una imagen regular.")?;
    let member = Path::new(&name);
    if entry.encrypted() {
        return Err("Esta foto está cifrada. Abre el ZIP en el gestor de comprimidos.".into());
    }
    let size = entry.size();
    if size > media::MAX_INPUT_BYTES
        || entry.compressed_size() > media::MAX_INPUT_BYTES + 1024 * 1024
    {
        return Err("La foto supera los 64 MiB. Usa el gestor de comprimidos.".into());
    }
    let mut source = entry
        .with_reader(members.reader_mut(), Default::default())
        .map_err(|e| format!("No se pudo abrir la foto comprimida: {e}"))?
        .take(size + 1);
    let mut builder = tempfile::Builder::new();
    let suffix = format!(".{}", member.extension().unwrap().to_string_lossy());
    builder.prefix(".tanatl-foto-").suffix(&suffix);
    let destination = if method == "zipPhotoExtract" {
        let folder = Path::new(string_arg(args, 3)?);
        if !folder.is_absolute() {
            return Err("Selecciona una carpeta de destino.".into());
        }
        Some(folder)
    } else {
        None
    };
    let mut staging = match destination {
        Some(folder) => builder.tempfile_in(folder),
        None => builder.tempfile(),
    }
    .map_err(|e| format!("No se pudo preparar la foto: {e}"))?;
    if io::copy(&mut source, &mut staging).map_err(|e| format!("No se pudo leer la foto: {e}"))?
        != size
    {
        return Err("El tamaño de la foto no coincide con el índice del ZIP.".into());
    }
    if version != revision(&file)? {
        return Err(changed.into());
    }
    if let Some(folder) = destination {
        let target = folder.join(member.file_name().ok_or("Nombre de foto inválido")?);
        staging
            .persist_noclobber(&target)
            .map_err(|e| match e.error.kind() {
                io::ErrorKind::AlreadyExists => {
                    "Ya existe una foto con ese nombre en la carpeta de destino.".into()
                }
                _ => format!("No se pudo guardar la foto: {}", e.error),
            })?;
        Ok(json!({"ok":1,"path":target}))
    } else {
        Ok(json!({"ok":1,"image":media::preview_temporary(staging.path())?}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, io::Write};
    use zip::{write::SimpleFileOptions, CompressionMethod, ZipWriter};

    fn album(path: &Path, photo: &[u8]) {
        let mut zip = ZipWriter::new(File::create(path).unwrap());
        let stored = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        zip.start_file("Viaje/foto.png", stored).unwrap();
        zip.write_all(photo).unwrap();
        zip.add_symlink("enlace.png", "Viaje/foto.png", stored)
            .unwrap();
        zip.finish().unwrap();
    }
    #[test]
    fn changed_zip_requires_a_new_selection() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("fotos.zip");
        album(&path, b"Primera foto");
        let listing = call("zipPhotoList", &[json!(path)]).unwrap();
        assert_eq!(
            listing["images"],
            json!([{"index":0,"name":"Viaje/foto.png"}])
        );
        album(&path, b"Otra foto con el mismo nombre");
        let args = [
            json!(path),
            listing["version"].clone(),
            json!(0),
            json!(root.path()),
        ];
        assert!(call("zipPhotoExtract", &args).is_err());
        assert!(!root.path().join("foto.png").exists());
    }
    #[test]
    fn damaged_member_never_publishes_a_partial_file() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("fotos.zip");
        let original = b"Foto de prueba";
        album(&path, original);
        let mut bytes = fs::read(&path).unwrap();
        let offset = bytes
            .windows(original.len())
            .position(|b| b == original)
            .unwrap();
        bytes[offset] ^= 1;
        fs::write(&path, bytes).unwrap();
        let listing = call("zipPhotoList", &[json!(path)]).unwrap();
        let args = [
            json!(path),
            listing["version"].clone(),
            json!(0),
            json!(root.path()),
        ];
        assert!(call("zipPhotoExtract", &args).is_err());
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1);
    }
}
