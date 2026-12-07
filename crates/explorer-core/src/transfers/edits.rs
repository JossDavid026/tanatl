//! In-place rule actions share the transfer lease, cancellation and ledger.
use super::*;
use crate::automation::{Edit, TAG_ATTRIBUTE};
use rustix::fs::{
    fgetxattr, fsetxattr, openat, renameat_with, Mode, OFlags, RenameFlags, XattrFlags,
};

pub(super) fn run(job: &Job) -> Result<(), String> {
    let (sources, destination, ledger) = {
        let mut data = job.data.lock().unwrap();
        data.state = "running";
        data.phase = "planning";
        let ledger = data.ledger.clone().ok_or("Falta el diario de la regla")?;
        let sources: Vec<_> = data
            .sources
            .iter()
            .filter(|p| !data.completed.contains(*p))
            .cloned()
            .collect();
        data.files_total = ledger.items.len() as u64;
        (sources, data.destination.clone(), ledger)
    };
    let operation = || -> io::Result<()> {
        if ledger.boot != journal::boot()? || !ledger.destination.recoverable() {
            return Err(io::Error::other(
                "Cambió el arranque o el destino de la regla",
            ));
        }
        checked_root(&ledger, &destination)?;
        let rule = ledger
            .rule
            .as_ref()
            .ok_or_else(|| io::Error::other("Falta la regla autorizada"))?;
        for source in sources {
            pause_point(job)?;
            {
                let mut data = job.data.lock().unwrap();
                data.source = Some(source.clone());
                data.current_path = Some(source.clone());
                data.can_cancel = true;
                data.phase = "verifying";
            }
            let item = &ledger.items[&source];
            let edit = ledger
                .edits
                .get(&source)
                .ok_or_else(|| io::Error::other("Falta el efecto simulado"))?;
            let entry = Entry {
                job,
                rule,
                source: &source,
                destination: &destination,
                item,
                edit,
            };
            let result = entry.apply(&ledger).map_err(|err| {
                io::Error::new(err.kind(), format!("{} · {err}", source.display()))
            })?;
            mark_done(job, &source, result).map_err(io::Error::other)?;
            let mut data = job.data.lock().unwrap();
            data.files_done = data
                .ledger
                .as_ref()
                .unwrap()
                .items
                .values()
                .filter(|i| i.outcome.is_some())
                .count() as u64;
        }
        Ok(())
    };
    if let Err(error) = operation() {
        return Err(
            if job.cancelled.load(Ordering::Acquire) && error.kind() == io::ErrorKind::Interrupted {
                error.to_string()
            } else {
                review(job, error)
            },
        );
    }
    finish_job(job)
}

struct Entry<'a> {
    job: &'a Job,
    rule: &'a crate::automation::Run,
    source: &'a Path,
    destination: &'a Path,
    item: &'a journal::Item,
    edit: &'a Edit,
}

impl Entry<'_> {
    fn check_rule(&self, applied: bool) -> io::Result<()> {
        self.rule.check_edit(
            self.job.config()?,
            self.source,
            self.destination,
            self.edit,
            applied,
            &self.job.cancelled,
        )
    }

    fn apply(&self, ledger: &Ledger) -> io::Result<Value> {
        let parent_path = self.source.parent().ok_or_else(changed)?;
        let name = self.source.file_name().ok_or_else(changed)?;
        let parent = journal::folder(parent_path)?;
        let selection = &self.item.selection;
        if !selection.entry.recoverable()
            || !selection.parent.recoverable()
            || !selection.parent.directory_matches(&Identity::fd(&parent)?)
        {
            return Err(changed());
        }
        let current = exists(&parent, name)?;
        match self.edit {
            Edit::Rename(new_name) => {
                let target = parent_path.join(new_name);
                if current.is_none() && self.item.digest.is_some() {
                    self.check_rule(true)?;
                    let mut published = open_regular(&parent, new_name.as_ref())?;
                    self.verify_bytes(&mut published, &parent, new_name.as_ref())?;
                    if exists(&parent, name)?.is_some()
                        || !selection
                            .parent
                            .directory_matches(&Identity::fd(&journal::folder(parent_path)?)?)
                    {
                        return Err(changed());
                    }
                    parent.sync_all()?;
                    return Ok(self.result("renamed", &target));
                }
                if current.as_ref() != Some(&selection.entry) {
                    return Err(changed());
                }
                self.check_rule(false)?;
                if exists(&parent, new_name.as_ref())?.is_some() {
                    return Ok(self.result("skipped", &target));
                }
                let mut file = open_regular(&parent, name)?;
                self.begin_file(&mut file, &parent, name)?;
                match renameat_with(&parent, name, &parent, new_name, RenameFlags::NOREPLACE) {
                    Ok(()) => {}
                    Err(rustix::io::Errno::EXIST)
                        if Identity::at(&parent, name)? == selection.entry =>
                    {
                        return Ok(self.result("skipped", &target))
                    }
                    Err(error) => return Err(error.into()),
                }
                parent.sync_all()?;
                inject_crash_at("EditPublicationGap");
                let actual = Identity::at(&parent, new_name.as_ref())?;
                if !selection.entry.same_content_record(&actual)
                    || Identity::fd(&file)? != actual
                    || !selection
                        .parent
                        .directory_matches(&Identity::fd(&journal::folder(parent_path)?)?)
                {
                    return Err(io::Error::other(format!(
                        "Revisa el nombre publicado {} y el origen",
                        target.display()
                    )));
                }
                Ok(self.result("renamed", &target))
            }
            Edit::Tag(label) => {
                let mut file = open_regular(&parent, name)?;
                if file.metadata()?.nlink() != 1 {
                    return Err(io::Error::other(
                        "La etiqueta afectaría a otros enlaces duros",
                    ));
                }
                let mut value = [0u8; 256];
                match fgetxattr(&file, TAG_ATTRIBUTE, &mut value[..]) {
                    Ok(n) if self.item.digest.is_some() && &value[..n] == label.as_bytes() => {
                        self.check_rule(true)?;
                        self.verify_bytes(&mut file, &parent, name)?;
                        file.sync_all()?;
                        return Ok(self.result("tagged", self.source));
                    }
                    Ok(_) if current.as_ref() == Some(&selection.entry) => {
                        self.check_rule(false)?;
                        return Ok(self.result("skipped", self.source));
                    }
                    Err(rustix::io::Errno::NODATA)
                        if current.as_ref() == Some(&selection.entry) => {}
                    _ => return Err(changed()),
                }
                self.check_rule(false)?;
                self.begin_file(&mut file, &parent, name)?;
                if file.metadata()?.nlink() != 1 {
                    return Err(changed());
                }
                fsetxattr(&file, TAG_ATTRIBUTE, label.as_bytes(), XattrFlags::CREATE)?;
                file.sync_all()?;
                inject_crash_at("EditPublicationGap");
                let actual = Identity::at(&parent, name)?;
                if actual != Identity::fd(&file)?
                    || !selection.entry.same_content_record(&actual)
                    || !selection
                        .parent
                        .directory_matches(&Identity::fd(&journal::folder(parent_path)?)?)
                {
                    return Err(changed());
                }
                Ok(self.result("tagged", self.source))
            }
            Edit::CreateFolder(leaf) => {
                let relative = Path::new(leaf);
                let root = checked_root(ledger, self.destination)?;
                let target = self.destination.join(relative);
                let mut data = self.job.data.lock().unwrap();
                let folders = data.ledger.as_ref().unwrap().folders.clone();
                if matches!(folders.get(relative), Some(layout::Folder::Missing))
                    && exists(&root, relative.as_os_str())?.is_some()
                    && current.as_ref() == Some(&selection.entry)
                {
                    self.check_rule(false)?;
                    return Ok(self.result("skipped", &target));
                }
                let published =
                    layout::walk(root.try_clone()?, relative, &folders, None)?.is_some();
                self.check_rule(published)?;
                if !published
                    && (current.as_ref() != Some(&selection.entry)
                        || !selection.agrees(&Selection::read(self.source)?))
                {
                    return Err(changed());
                }
                check_cancel(self.job)?;
                data.can_cancel = false;
                data.phase = "publishing";
                let mut persist = |path: &Path, folder| {
                    data.ledger
                        .as_mut()
                        .unwrap()
                        .folders
                        .insert(path.to_owned(), folder);
                    self.job.persist(&data).map_err(io::Error::other)
                };
                let child = layout::walk(root, relative, &folders, Some(&mut persist))?
                    .ok_or_else(changed)?;
                let reopened = journal::folder(&target)?;
                if !Identity::fd(&child)?.directory_matches(&Identity::fd(&reopened)?) {
                    return Err(changed());
                }
                Ok(self.result("created", &target))
            }
        }
    }

    fn verify_bytes(
        &self,
        file: &mut fs::File,
        parent: &fs::File,
        name: &std::ffi::OsStr,
    ) -> io::Result<()> {
        let before = Identity::fd(file)?;
        if !self.item.selection.entry.same_content_record(&before)
            || Some(journal::digest(file, || pause_point(self.job))?) != self.item.digest
            || Identity::fd(file)? != before
            || Identity::at(parent, name)? != before
        {
            return Err(changed());
        }
        Ok(())
    }

    fn begin_file(
        &self,
        file: &mut fs::File,
        parent: &fs::File,
        name: &std::ffi::OsStr,
    ) -> io::Result<()> {
        let expected = &self.item.selection.entry;
        if &Identity::fd(file)? != expected {
            return Err(changed());
        }
        let digest = journal::digest(file, || pause_point(self.job))?;
        if self.item.digest.is_some_and(|stored| stored != digest) {
            return Err(changed());
        }
        self.check_rule(false)?;
        file.sync_all()?;
        let mut data = self.job.data.lock().unwrap();
        check_cancel(self.job)?;
        data.can_cancel = false;
        data.phase = "publishing";
        let item = data
            .ledger
            .as_mut()
            .unwrap()
            .items
            .get_mut(self.source)
            .unwrap();
        item.digest = Some(digest);
        item.transition(Phase::ContentVerified);
        data.journal_status = Phase::ContentVerified;
        self.job.persist(&data).map_err(io::Error::other)?;
        inject_crash_at("EditIntent");
        if &Identity::fd(file)? != expected
            || &Identity::at(parent, name)? != expected
            || !self
                .item
                .selection
                .parent
                .directory_matches(&Identity::fd(&journal::folder(
                    self.source.parent().unwrap(),
                )?)?)
        {
            return Err(changed());
        }
        Ok(())
    }

    fn result(&self, action: &str, target: &Path) -> Value {
        json!({"ok":1,"source":self.source,"target":target,"action":action,"sourceRetained":action!="renamed"})
    }
}

fn exists(parent: &fs::File, name: &std::ffi::OsStr) -> io::Result<Option<Identity>> {
    match Identity::at(parent, name) {
        Ok(identity) => Ok(Some(identity)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn open_regular(parent: &fs::File, name: &std::ffi::OsStr) -> io::Result<fs::File> {
    let file = fs::File::from(openat(
        parent,
        name,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )?);
    if !Identity::fd(&file)?.regular_local() {
        return Err(changed());
    }
    Ok(file)
}

fn changed() -> io::Error {
    io::Error::other("Cambió la entrada, sus metadatos o su identidad. Revisa el resultado")
}
