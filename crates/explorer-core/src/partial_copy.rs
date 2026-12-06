//! A private destination-side prefix for large individual copies. A checkpoint
//! lives until verification starts, cancellation, or explicit discard.
use crate::{
    storage,
    transfers::journal::{self, Identity},
};
use serde_json::{json, Value};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    os::{
        fd::AsRawFd,
        unix::fs::{MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
};

pub(crate) struct Checkpoint<'a> {
    pub dir: &'a Path,
    pub id: &'a str,
}

impl Checkpoint<'_> {
    fn key(&self) -> String {
        format!("{}-partial", self.id)
    }
    fn read(&self) -> io::Result<Value> {
        journal::load(self.dir, &self.key())
    }
    fn record_path(&self) -> PathBuf {
        self.dir.join(format!("{}.json", self.key()))
    }
    fn open(&self, record: &Value, destination: &Path) -> io::Result<(File, PathBuf)> {
        let name = record["directory"]
            .as_str()
            .filter(|n| n.starts_with(".tanatl-partial-") && !n.contains('/'))
            .ok_or_else(|| io::Error::other("Registro parcial inválido"))?;
        if record["destination"].as_str().map(Path::new) != Some(destination) {
            return Err(io::Error::other("El destino del parcial cambió"));
        }
        if record["version"] != 2 {
            return Err(io::Error::other(
                "Parcial antiguo sin identidad comprobable; revisa su ubicación",
            ));
        }
        let expected: Identity =
            serde_json::from_value(record["folderIdentity"].clone()).map_err(io::Error::other)?;
        let path = destination.join(name);
        let fd = crate::search::open_subdirectory(&journal::folder(destination)?, Path::new(name))?;
        let m = fd.metadata()?;
        if !expected.directory_matches(&Identity::fd(&fd)?)
            || m.uid() != rustix::process::geteuid().as_raw()
            || m.mode() & 0o077 != 0
        {
            return Err(io::Error::other(format!(
                "Revisa el directorio parcial {}",
                path.display()
            )));
        }
        Ok((fd, path))
    }
    pub fn discard(&self, destination: &Path) -> io::Result<()> {
        let record = self.read()?;
        if record.is_null() {
            return Ok(());
        }
        match self.open(&record, destination) {
            Ok((fd, path)) => {
                let payload = PathBuf::from(format!("/proc/self/fd/{}/data", fd.as_raw_fd()));
                let payload_id = match Identity::at(&fd, "data".as_ref()) {
                    Ok(id) => Some(id),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => None,
                    Err(e) => return Err(e),
                };
                if let Some(id) = payload_id {
                    let expected: Identity =
                        serde_json::from_value(record["payloadIdentity"].clone())
                            .map_err(io::Error::other)?;
                    if !expected.object(&id) {
                        return Err(io::Error::other(
                            "Contenido parcial sustituido; se conservó la entrada",
                        ));
                    }
                    fs::remove_file(payload)?;
                }
                fd.sync_all()?;
                let parent = journal::folder(destination)?;
                let name = path.file_name().unwrap();
                if !Identity::fd(&fd)?.directory_matches(&Identity::at(&parent, name)?) {
                    return Err(io::Error::other("Cambió la carpeta del parcial"));
                }
                rustix::fs::unlinkat(&parent, name, rustix::fs::AtFlags::REMOVEDIR)?;
                parent.sync_all()?;
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        fs::remove_file(self.record_path())?;
        File::open(self.dir)?.sync_all()
    }

    pub fn stage(
        &self,
        source: &Path,
        destination: &Path,
        stage: &Path,
        progress: &mut dyn FnMut(u64, &Path) -> io::Result<()>,
    ) -> io::Result<bool> {
        let mut input = crate::analysis::regular_file(source)?;
        let meta = input.metadata()?;
        let signature = json!([
            source,
            meta.ino(),
            meta.len(),
            meta.mtime(),
            meta.mtime_nsec(),
            meta.ctime(),
            meta.ctime_nsec()
        ]);
        let mut record = self.read()?;
        if !record.is_null() && record["source"] != signature {
            self.discard(destination)?;
            record = Value::Null;
        }
        if record.is_null() {
            let directory = tempfile::Builder::new()
                .prefix(".tanatl-partial-")
                .permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700))
                .tempdir_in(destination)?;
            let m = fs::metadata(directory.path())?;
            if m.uid() != rustix::process::geteuid().as_raw() || m.mode() & 0o077 != 0 {
                return Ok(false);
            }
            let data = File::create_new(directory.path().join("data"))?;
            data.sync_all()?;
            let folder = crate::search::open_directory(directory.path())?;
            folder.sync_all()?;
            journal::folder(destination)?.sync_all()?;
            record = json!({"version":2,"folderIdentity":Identity::fd(&folder)?,"payloadIdentity":Identity::fd(&data)?,"source":signature,"destination":destination,"directory":directory.path().file_name().unwrap().to_str(),"inode":m.ino()});
            storage::save(self.dir, &self.key(), &record).map_err(io::Error::other)?;
            let _ = directory.keep();
        }
        let (folder, _) = self.open(&record, destination)?;
        let partial = PathBuf::from(format!("/proc/self/fd/{}/data", folder.as_raw_fd()));
        let mut output = OpenOptions::new()
            .write(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(
                (rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32,
            )
            .open(&partial)?;
        let m = output.metadata()?;
        let expected: Identity =
            serde_json::from_value(record["payloadIdentity"].clone()).map_err(io::Error::other)?;
        if !expected.object(&Identity::fd(&output)?)
            || !m.is_file()
            || m.nlink() != 1
            || m.len() > meta.len()
        {
            return Err(io::Error::other(
                "El parcial cambió durante la transferencia",
            ));
        }
        input.seek(SeekFrom::Start(m.len()))?;
        output.seek(SeekFrom::Start(m.len()))?;
        progress(m.len(), source)?;
        let mut buf = vec![0; 128 * 1024];
        loop {
            let n = input.read(&mut buf)?;
            if n == 0 {
                break;
            }
            output.write_all(&buf[..n])?;
            progress(n as u64, source)?;
        }
        output.sync_all()?;
        rustix::fs::renameat_with(
            &folder,
            "data",
            rustix::fs::CWD,
            stage,
            rustix::fs::RenameFlags::NOREPLACE,
        )?;
        self.discard(destination)?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn interruption_keeps_prefix_and_next_run_reuses_only_matching_source() {
        let root = tempfile::tempdir().unwrap();
        let dest = root.path().join("destination");
        fs::create_dir(&dest).unwrap();
        let source = root.path().join("source");
        let data = vec![42; 8 * 1024 * 1024];
        fs::write(&source, &data).unwrap();
        let stage = dest.join("verified");
        for change in [false, true] {
            let cp = Checkpoint {
                dir: root.path(),
                id: "transfer-1",
            };
            let stop = cp.stage(&source, &dest, &stage, &mut |n, _| {
                if n > 0 {
                    Err(io::Error::other("desconexión de prueba"))
                } else {
                    Ok(())
                }
            });
            assert!(stop.is_err());
            assert!(!stage.exists());
            let expected = if change {
                vec![9; 3 * 1024 * 1024]
            } else {
                data.clone()
            };
            if change {
                fs::write(&source, &expected).unwrap();
            }
            let mut first = None;
            cp.stage(&source, &dest, &stage, &mut |n, _| {
                first.get_or_insert(n);
                Ok(())
            })
            .unwrap();
            assert_eq!(first, Some(if change { 0 } else { 128 * 1024 }));
            assert_eq!(fs::read(&stage).unwrap(), expected);
            assert!(!cp.record_path().exists());
            fs::remove_file(&stage).unwrap();
        }
    }
}
