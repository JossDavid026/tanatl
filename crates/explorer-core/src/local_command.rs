//! Run an optional local CLI with bounded pipes, structured arguments and a deadline.
use std::{
    fs::File,
    io::{self, Read},
    os::{fd::OwnedFd, unix::process::CommandExt},
    process::{Command, ExitStatus, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

pub(crate) struct Output {
    pub status: ExitStatus,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}
fn pipe(fd: impl Into<OwnedFd>) -> io::Result<File> {
    let fd = File::from(fd.into());
    rustix::fs::fcntl_setfl(
        &fd,
        rustix::fs::fcntl_getfl(&fd)? | rustix::fs::OFlags::NONBLOCK,
    )?;
    Ok(fd)
}
fn drain(fd: &mut File, out: &mut Vec<u8>, cap: usize) -> io::Result<bool> {
    let mut buf = [0; 8192];
    for _ in 0..32 {
        match fd.read(&mut buf) {
            Ok(0) => return Ok(true),
            Ok(n) => {
                if n > cap.saturating_sub(out.len()) {
                    return Err(io::Error::other("La respuesta supera el límite de salida"));
                }
                out.extend_from_slice(&buf[..n]);
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(false)
}
pub(crate) fn run(
    cmd: &mut Command,
    timeout: Duration,
    limit: usize,
    cancel: &AtomicBool,
) -> Result<Output, String> {
    run_with_input(cmd, timeout, limit, cancel, Stdio::null())
}

pub(crate) fn run_with_input(
    cmd: &mut Command,
    timeout: Duration,
    limit: usize,
    cancel: &AtomicBool,
    input: Stdio,
) -> Result<Output, String> {
    if cancel.load(Ordering::Acquire) {
        return Err("Operación cancelada".into());
    }
    let mut child = cmd
        .stdin(input)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
        .map_err(|e| e.to_string())?;
    let group = rustix::process::Pid::from_raw(child.id() as i32);
    let start = Instant::now();
    let result = (|| -> io::Result<Output> {
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        let (mut a, mut b) = (
            pipe(child.stdout.take().unwrap())?,
            pipe(child.stderr.take().unwrap())?,
        );
        loop {
            let ae = drain(&mut a, &mut stdout, limit)?;
            let be = drain(&mut b, &mut stderr, 65536)?;
            if ae && be {
                if let Some(status) = child.try_wait()? {
                    return Ok(Output {
                        status,
                        stdout,
                        stderr,
                    });
                }
            }
            if cancel.load(Ordering::Acquire) {
                return Err(io::Error::other(
                    "Operación cancelada. Revisa el estado antes de reintentar",
                ));
            }
            if start.elapsed() >= timeout {
                return Err(io::Error::other(
                    "Se agotó el tiempo de espera. Revisa el estado antes de reintentar",
                ));
            }
            std::thread::sleep(Duration::from_millis(8));
        }
    })();
    if result.is_err() {
        if let Some(pid) = group {
            let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
        }
        let _ = child.wait();
    }
    result.map_err(|e| e.to_string())
}
