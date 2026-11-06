//! Process groups and bounded pipes keep stalled SSH/FUSE helpers off the GUI thread.
use std::{
    io::{Read, Write},
    os::unix::process::CommandExt,
    process::{Child, Command, ExitStatus, Stdio},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

const OUTPUT_LIMIT: usize = 64 * 1024;
pub(super) const TIMEOUT: Duration = Duration::from_secs(15);

pub(super) struct Running {
    child: Option<Child>,
    output: Arc<Mutex<Vec<u8>>>,
    overflow: Arc<AtomicBool>,
    readers_done: Arc<AtomicUsize>,
}

impl Running {
    pub fn spawn(command: &mut Command, input: Option<&str>) -> Result<Self, String> {
        command
            .process_group(0)
            .env("LC_ALL", "C")
            .env("SSH_ASKPASS_REQUIRE", "never")
            .stdin(if input.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command.spawn().map_err(|_| "proto".to_string())?;
        if let Some(input) = input {
            if let Some(mut stdin) = child.stdin.take() {
                // Validated input is bounded to 4096 bytes; it fits in an anonymous pipe.
                if stdin
                    .write_all(input.as_bytes())
                    .and_then(|_| stdin.write_all(b"\n"))
                    .is_err()
                {
                    terminate(child);
                    return Err("auth".into());
                }
            }
        }
        let output = Arc::new(Mutex::new(Vec::new()));
        let overflow = Arc::new(AtomicBool::new(false));
        let readers_done = Arc::new(AtomicUsize::new(0));
        for pipe in [
            child
                .stdout
                .take()
                .map(|p| Box::new(p) as Box<dyn Read + Send>),
            child
                .stderr
                .take()
                .map(|p| Box::new(p) as Box<dyn Read + Send>),
        ]
        .into_iter()
        .flatten()
        {
            let output = output.clone();
            let overflow = overflow.clone();
            let readers_done = readers_done.clone();
            thread::spawn(move || {
                let mut pipe = pipe;
                let mut buffer = [0; 4096];
                while let Ok(count) = pipe.read(&mut buffer) {
                    if count == 0 {
                        break;
                    }
                    let mut captured = output.lock().unwrap_or_else(|e| e.into_inner());
                    let remaining = OUTPUT_LIMIT.saturating_sub(captured.len());
                    captured.extend_from_slice(&buffer[..count.min(remaining)]);
                    if count > remaining {
                        overflow.store(true, Ordering::Relaxed);
                    }
                }
                readers_done.fetch_add(1, Ordering::Release);
            });
        }
        Ok(Self {
            child: Some(child),
            output,
            overflow,
            readers_done,
        })
    }

    pub fn bytes(&self) -> Vec<u8> {
        self.output
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
    pub fn overflowed(&self) -> bool {
        self.overflow.load(Ordering::Relaxed)
    }
    pub fn poll(&mut self) -> std::io::Result<Option<ExitStatus>> {
        self.child
            .as_mut()
            .ok_or_else(|| std::io::Error::other("process already reaped"))?
            .try_wait()
    }
    pub fn stop(&mut self) {
        if let Some(child) = self.child.take() {
            terminate(child);
        }
    }
    pub fn detach(mut self) {
        if let Some(mut child) = self.child.take() {
            thread::spawn(move || {
                let _ = child.wait();
            });
        }
    }

    pub fn finish(mut self, timeout: Duration) -> Result<Vec<u8>, String> {
        let deadline = Instant::now() + timeout;
        loop {
            if self.overflowed() {
                self.stop();
                return Err("limit".into());
            }
            match self.poll() {
                Ok(Some(status)) => {
                    // Never join a pipe reader: a surviving descendant may retain its FD.
                    let drain_deadline = Instant::now() + Duration::from_millis(100);
                    while self.readers_done.load(Ordering::Acquire) != 2
                        && Instant::now() < drain_deadline
                    {
                        thread::sleep(Duration::from_millis(2));
                    }
                    if self.overflowed() {
                        self.stop();
                        return Err("limit".into());
                    }
                    return if status.success() {
                        Ok(self.bytes())
                    } else {
                        Err(classify(&self.bytes()))
                    };
                }
                Err(_) => {
                    self.stop();
                    return Err("offline".into());
                }
                _ if Instant::now() >= deadline => {
                    self.stop();
                    return Err("timeout".into());
                }
                _ => thread::sleep(Duration::from_millis(20)),
            }
        }
    }
}

pub(super) fn terminate(mut child: Child) {
    if let Some(pid) = rustix::process::Pid::from_raw(child.id() as i32) {
        let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
    }
    let _ = child.kill();
    // A helper blocked in FUSE can stay in uninterruptible sleep until its mount
    // is detached. Reap asynchronously so the caller can perform that cleanup.
    thread::spawn(move || {
        let _ = child.wait();
    });
}

pub(super) fn classify(output: &[u8]) -> String {
    let output = String::from_utf8_lossy(output).to_ascii_lowercase();
    if output.contains("host key verification failed")
        || output.contains("remote host identification has changed")
    {
        "hostkeychanged"
    } else if output.contains("permission denied") || output.contains("authentication failed") {
        "auth"
    } else if output.contains("no such file") {
        "noshare"
    } else if output.contains("fuse") || output.contains("mountpoint") {
        "fuse"
    } else {
        "offline"
    }
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn helper_timeout_kills_and_reaps_process_group_without_waiting_for_sleep() {
        let started = Instant::now();
        let process = Running::spawn(Command::new("sleep").arg("30"), None).unwrap();
        assert_eq!(
            process.finish(Duration::from_millis(60)).unwrap_err(),
            "timeout"
        );
        assert!(started.elapsed() < Duration::from_secs(2));
    }
    #[test]
    fn helper_output_is_bounded() {
        let process = Running::spawn(Command::new("yes").arg("bounded fixture"), None).unwrap();
        assert_eq!(process.finish(Duration::from_secs(2)).unwrap_err(), "limit");
    }
}
